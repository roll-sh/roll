import { createContext, useCallback, useContext, useMemo, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { ahead, saving, setKnown, useKnown } from "@/lib/known";
import { branchTree, descendants, nosqlApi, type BranchReq, type NosqlActivity, type NosqlDb, type NosqlSchema, type NosqlUsage, type PatchNosqlReq } from "@/lib/nosql-api";
import { nosqlDb as pathOf } from "@/lib/nosql-databases";
import { ApiError, call } from "@/lib/roll-api";
import { freeSpot, spotWithin } from "@/lib/workspace-resources";
import { workspace, workspaceState } from "@/lib/workspace-store";
import { asksFor, usePageAddress } from "../address";
import { begun, reworded, wrong, type Doing } from "../doing";
import { numbersAhead, spendAhead, type Series } from "../numbers";
import { useOpenCard } from "../open";
import type { Can } from "../page";
import { clockAt, dateAt, momentAt, theLast } from "../trace";
import { unsaid } from "./activity";
import { useKeepsOpened } from "./keeps";
import { hideOne, withOne } from "./masking";

export { inWords, theLast } from "../trace";
export { pathOf };
const LIST = "/v1/nosql/databases";

/** Each branch is protected or open by itself, so what somebody may do is the one's that's picked. */
export const rightsOf = (can: Can, d: NosqlDb | undefined): Can => {
  if (d?.protected === undefined) return can;
  const mark = { name: d.protected ? "protected" : "open" };
  return { ...can.in(mark), in: (e) => can.in(e ?? mark) };
};

/** A database without what signs in to it: what's kept in memory never has a password (`accessOf` asks when somebody copies). */
const bare = (d: NosqlDb): NosqlDb => ({ ...d, http_token: "", credentials: { ...d.credentials, password: "" } });
const read = async (id: string) => bare(await nosqlApi.get(id));
const readAll = async () => (await nosqlApi.list()).map(bare);

/** Roll's own records only: the database isn't loaded, no row is read, and nothing is written in a log. */
export function databaseAhead(id: string) {
  ahead(pathOf(id), () => read(id));
  ahead(LIST, readAll);
  numbersAhead(pathOf(id));
  spendAhead(pathOf(id));
}
export const useDatabase = (id: string) => useKnown<NosqlDb>(pathOf(id), { every: 10_000, read: () => read(id) });

/** Its keyspaces and tables. Asking wakes a database that sleeps, so of one that does it's only what's known already, and of any other only once it has just said that it's awake. */
export const schemaPath = (id: string) => `${pathOf(id)}/schema`;
export const useSchema = (db: NosqlDb) =>
  useKnown<NosqlSchema>(schemaPath(db.id), {
    still: db.state !== "running",
    read: async () => {
      if ((await nosqlApi.get(db.id)).state !== "running") throw new Error("It fell asleep.");
      return nosqlApi.schema(db.id);
    },
  });
/**
 * Who is connected and what was slow, without what the statements say: that's asked for apart, and recorded.
 * It loads nothing, but the server counts it as use, which puts off its sleep: so it's only asked again by
 * itself (`live`) while somebody is connected, who keeps it awake anyway.
 */
export const useActivity = (id: string, live = false) => useKnown<NosqlActivity>(`${pathOf(id)}/activity?text=false`, { every: live ? 5000 : 0, read: async () => unsaid(await call<NosqlActivity>("GET", `${pathOf(id)}/activity?text=false`)) });

const DAY = 86_400;
/** What it's charged by, for a server that keeps no numbers: each of the last seven stretches of 24 hours, up to now. */
export function daysOf(upTo: readonly NosqlUsage[], created: number, now: number): Series {
  // Each answer is of the last n days, so a day is one less the one before it.
  const step = DAY - 1; // A second short of a day: they begin at this time of day, not at midnight, and the chart says so.
  const from = now - upTo.length * step;
  const day = (i: number, key: "reads" | "writes" | "active_seconds") => Math.max(0, upTo[i][key] - (i ? upTo[i - 1][key] : 0));
  const steps = upTo.map((_, n) => upTo.length - 1 - n);
  const awake = steps.map((i, n) => (from + (n + 1) * step <= created ? null : day(i, "active_seconds") ? 1 : 0));
  const each = (key: "reads" | "writes" | "active_seconds") => steps.map((i, n) => (awake[n] ? day(i, key) : null));
  return { range: "7d", step_s: step, from, to: now, awake, series: { reads_day: each("reads"), writes_day: each("writes"), awake_s: each("active_seconds") }, totals: {} };
}
export const useWeek = (d: NosqlDb, ask: boolean) =>
  useKnown<Series>(ask ? `${pathOf(d.id)}/usage` : null, {
    every: 300_000,
    read: async () => daysOf(await Promise.all([1, 2, 3, 4, 5, 6, 7].map((n) => nosqlApi.usage(d.id, n))), d.created_at, Math.floor(Date.now() / 1000)),
  });
/** This month so far, as its card on the canvas has it. The month is UTC's, as what's metered is. */
export function useMonth(id: string, ask: boolean) {
  const days = new Date().getUTCDate();
  return useKnown<NosqlUsage>(ask ? `${pathOf(id)}/usage?days=${days}` : null, { every: 300_000, read: () => nosqlApi.usage(id, days) });
}

/** The database with its password, for the moment it's copied or shown. */
export async function accessOf(id: string) {
  const d = await nosqlApi.get(id);
  // Whoever may not see it gets the answer without it.
  if (!d.credentials?.password || /^[•*]+$/.test(d.credentials.password)) throw new Error("Your role can't see its password.");
  return d;
}

/** Why nobody can open it, as the server says it. */
export const whyClosed = (d: NosqlDb) => `${why(d.closed || "something on it didn't finish").replace(/\.$/, "")}.`;

/** Half deleted, there may be nothing left that a reset could start from: it can only be deleted. */
export const resettable = (d: NosqlDb) => !!d.parent_id && !(d.state === "closed" && /^deleting/i.test(d.closed ?? ""));

export const why = (e: unknown) => {
  const said = e instanceof Error ? e.message : String(e);
  return said.charAt(0).toUpperCase() + said.slice(1);
};
/** Of a branch that holds what a database was before somebody took it back: of which one, until when. */
export function keptFrom(name: string) {
  const [, of, at] = /^(.+)-until-(\d{10})$/.exec(name) ?? [];
  return of ? { of, at: Number(at) } : null;
}
const minute = (s: number) => Math.floor(s / 60);
/** Until when that was: "Dec 23, 21:16", with its seconds where another of `all` was kept in the same minute. */
export const untilOf = (at: number, all: readonly NosqlDb[]) => (all.filter((d) => minute(keptFrom(d.name)?.at ?? 0) === minute(at)).length > 1 ? momentAt(at) : `${dateAt(at)}, ${clockAt(at)}`);
/** Names are at most 40 characters. */
export const keptName = (name: string, at: number) => `${name.slice(0, 23)}-until-${Math.floor(at)}`;
/** What a branch is called: the card's own is the main one, whatever the database's name is. */
export const calledIn = (all: readonly NosqlDb[], d: NosqlDb) => (d.id !== all[0].id ? d.name : all.slice(1).some((o) => o.name === "main") ? `${d.name} (main)` : "main");
/** What a question about one says before it's done, by its name on the server and what the page calls it. */
export const inFull = (all: readonly NosqlDb[], d: NosqlDb) => (d.id === all[0].id ? `${d.name}, the database's main branch` : d.name);
/** The first moment it can go back to. */
export const earliest = (d: NosqlDb, now = Date.now() / 1000) => Math.max(d.created_at, now - d.history_retention);
/** The card's own first, then each under the one it was made from. Those a part of a name finds stand alone. */
export function inTree(all: NosqlDb[], term = "") {
  const has = term.trim().toLowerCase();
  const rows = branchTree(all).map((r) => ({ ...r, depth: has ? 0 : r.depth }));
  return rows.filter((r) => `${r.db.name} ${calledIn(all, r.db)}`.includes(has)).sort((a, z) => Number(z.db.id === all[0].id) - Number(a.db.id === all[0].id));
}
const names = (of: readonly NosqlDb[]) => new Intl.ListFormat("en-US").format(of.map((d) => d.name));
/** Deletes one after the other, and takes each out of `left` once it's gone. What stops it says which are gone and which aren't. */
export async function removeEach(left: NosqlDb[]) {
  const gone: NosqlDb[] = [];
  while (left.length) {
    try {
      await nosqlApi.remove(left[0].id);
    } catch (e) {
      if (!gone.length) throw e;
      throw reworded(e, `Deleted ${names(gone)}, but not ${names(left)}. ${why(e).replace(/\.?$/, ".")}`);
    }
    const [d] = left.splice(0, 1);
    gone.push(d);
    setKnown<NosqlDb[]>(LIST, (was) => was.filter((o) => o.id !== d.id));
  }
}
/**
 * A page shows what's under its card, so those left when the one between goes need a card of their own, and
 * before it goes: one that can't have one is why nothing is deleted. Answers how to take them off again.
 */
async function cardsFor(project: string, those: readonly NosqlDb[]) {
  const made: NosqlDb[] = [];
  const takeOff = async () => {
    for (const d of made) await workspace.unplace(project, "nosql", d.id).catch(() => {});
  };
  for (const d of those) {
    const cards = workspaceState().projects.find((p) => p.id === project)?.resources ?? [];
    if (cards.some((r) => r.kind === "nosql" && r.ref === d.id)) continue;
    const { x, y } = (cards.length > 0 && spotWithin(cards)) || freeSpot([...cards]);
    try {
      await workspace.place(project, "nosql", d.id, x, y);
    } catch (e) {
      await takeOff();
      throw reworded(e, `Nothing is deleted: ${d.name} can't have a card of its own. ${why(e).replace(/\.?$/, ".")}`);
    }
    made.push(d);
  }
  return takeOff;
}
/** Those made from it, the last ones first: that's the order they can go in. */
export const below = (all: NosqlDb[], d: NosqlDb) => descendants(all, d.id).reverse();

/** The branch somebody is about to make: from which, and from when if that isn't now. */
export type Draft = { from: NosqlDb; at?: number };

export type Nosql = {
  /** The card's own. */
  root: NosqlDb;
  /** The one the page is about. */
  db: NosqlDb;
  /** The card's, and every branch made from it or from one of those. */
  all: NosqlDb[];
  pick: (d: NosqlDb) => void;
  parentOf: (d: NosqlDb) => NosqlDb | undefined;
  doing: Readonly<Record<string, Doing>>;
  draft: Draft | null;
  setDraft: (draft: Draft | null) => void;
  /** Answers why not, or nothing once it's there. */
  create: (from: NosqlDb, req: BranchReq) => Promise<string | undefined>;
  /** The branch just made. */
  fresh: string;
  wake: (d: NosqlDb) => Promise<void>;
  sleep: (d: NosqlDb) => Promise<void>;
  reset: (d: NosqlDb, at?: number) => Promise<void>;
  /** Back to a moment (unix seconds). What it holds now is kept as a branch first. */
  restore: (d: NosqlDb, at: number) => Promise<void>;
  /** The last one taken back here: to when, and the branch that has what it held. */
  restored: { id: string; at: number; kept: string } | null;
  remove: (d: NosqlDb) => Promise<void>;
  /** Gives a branch a password of its own: what opens the one it was made from doesn't open it any more. */
  part: (d: NosqlDb) => Promise<void>;
  /** Shows a change of its settings at once and sends it. Throws, with it shown as it was, when it isn't taken. */
  change: (d: NosqlDb, patch: Omit<PatchNosqlReq, "masking" | "masking_version">) => Promise<void>;
  /** Hides one column (null shows it again), shown at once like `change`, and leaves the others as they are by now. Answers what it was (`hideOne`). */
  hide: (d: NosqlDb, column: string, as: string | null, only?: string | null) => Promise<string | null>;
  /** Opens CQL with this in it, on the page's branch or another, and doesn't run it. */
  write: (cql: string, keyspace?: string, on?: NosqlDb) => void;
  written: { cql: string; keyspace?: string } | null;
  again: () => Promise<void>;
};
export const NosqlHere = createContext<Nosql | null>(null);
export function useNosql() {
  const here = useContext(NosqlHere);
  if (!here) throw new Error("useNosql is for the database's own page");
  return here;
}

/** Whether who opens what's stored is written down here, so it may be said. */
export function useRecorded() {
  const { db } = useNosql();
  const { can } = useOpenCard();
  return useKeepsOpened(can.contents ? pathOf(db.id) : null);
}

/**
 * The branches being reset from here. The server writes a branch's settings back as they were when its reset began, so a
 * change made meanwhile would be undone unseen: a column hidden then would be shown again. Until its reset leaves them
 * alone (the server patch `next`), nothing changes them before it's done.
 */
const resets = new Set<string>();
export const RESETTING = "Resetting";
const unlessReset = (d: NosqlDb) => {
  if (resets.has(d.id)) throw new Error(`${d.name} is being reset. You can change this once that's done.`);
};

/** Everything a page does to a database and its branches, in one place for its rows, "…", ⌘K and its keys. */
export function useBranches(root: NosqlDb | undefined, heard: () => Promise<void>): Nosql | null {
  const { asked, go } = usePageAddress();
  const { project } = useOpenCard();
  const list = useKnown<NosqlDb[]>(LIST, { every: 10_000, read: readAll });
  const [doing, set] = useState<Nosql["doing"]>({});
  const [draft, setDraft] = useState<Draft | null>(null);
  const [fresh, setFresh] = useState("");
  const [restored, setRestored] = useState<Nosql["restored"]>(null);
  const [written, setWritten] = useState<Nosql["written"]>(null);

  const all = useMemo(() => root && [root, ...descendants(list.value ?? [], root.id)], [root, list.value]);
  const picked = all?.find(asksFor(asked)) ?? root;
  // The list doesn't measure what's stored; the database's own answer does.
  const own = useKnown<NosqlDb>(picked && picked !== root ? pathOf(picked.id) : null, { every: 10_000, read: () => read(picked!.id) });
  const db = own.value?.id === picked?.id ? own.value : picked;
  const listAgain = list.again;
  const ownAgain = own.again;
  const again = useCallback(async () => void (await Promise.all([heard(), listAgain(), ownAgain()])), [heard, listAgain, ownAgain]);

  const say = useCallback(
    (id: string, doing?: Doing) =>
      set((was) => {
        const { [id]: _, ...rest } = was;
        return doing ? { ...rest, [id]: doing } : rest;
      }),
    [],
  );
  const act = useCallback(
    async (d: NosqlDb, says: string, run: () => Promise<unknown>) => {
      say(d.id, begun(says));
      try {
        await run();
        await again();
        say(d.id);
      } catch (e) {
        say(d.id, wrong(e, why(e), () => void act(d, says, run), () => (say(d.id), void again())));
        void again();
      }
    },
    [again, say],
  );

  return useMemo(() => {
    if (!root || !db || !all) return null;
    const parentOf = (d: NosqlDb) => all.find((p) => p.id === d.parent_id);
    return {
      root,
      db,
      all,
      doing,
      draft,
      fresh,
      restored,
      written,
      parentOf,
      again,
      setDraft,
      pick: (d) => go({ branch: d.id === root.id ? null : d.name }),
      write: (cql, keyspace, on) => {
        setWritten({ cql, keyspace });
        go({ place: "cql", item: null, ...(on && { branch: on.id === root.id ? null : on.name }) });
      },
      change: async (d, patch) => {
        unlessReset(d);
        const show = (next: Partial<NosqlDb>) => {
          setKnown<NosqlDb>(pathOf(d.id), (was) => ({ ...was, ...next }));
          setKnown<NosqlDb[]>(LIST, (was) => was.map((o) => (o.id === d.id ? { ...o, ...next } : o)));
        };
        const was = Object.fromEntries(Object.keys(patch).map((k) => [k, d[k as keyof PatchNosqlReq]]));
        const { settings, ...rest } = patch;
        show(rest);
        try {
          const now = await saving(pathOf(d.id), () => nosqlApi.update(d.id, patch));
          show({ ...rest, ...(settings && { settings: now.settings }) });
        } catch (e) {
          show(was);
          throw e;
        }
      },
      hide: async (d, column, as, only) => {
        unlessReset(d);
        const show = (next: (was: NosqlDb["masking"]) => NosqlDb["masking"]) => {
          const shown = (o: NosqlDb) => ({ ...o, masking: next(o.masking) });
          setKnown<NosqlDb>(pathOf(d.id), shown);
          setKnown<NosqlDb[]>(LIST, (was) => was.map((o) => (o.id === d.id ? shown(o) : o)));
        };
        const before = only === undefined ? (d.masking[column] ?? null) : only;
        show((was) => withOne(was, column, as));
        try {
          const { was, masking } = await saving(pathOf(d.id), () => hideOne(d.id, column, as, only));
          show(() => masking);
          return was;
        } catch (e) {
          show((was) => withOne(was, column, before));
          void again();
          throw e;
        }
      },
      create: async (from, req) => {
        try {
          const made = await nosqlApi.branch(from.id, req);
          await again();
          setFresh(made.id);
          setDraft(null);
        } catch (e) {
          return /already exists/.test(why(e)) ? "That name is in use, here or in another project." : why(e);
        }
      },
      wake: (d) =>
        act(d, "Waking", async () => {
          const schema = await nosqlApi.schema(d.id);
          setKnown<NosqlSchema>(schemaPath(d.id), () => schema);
        }),
      sleep: async (d) => {
        const n = d.connections;
        if (n && !(await confirmAction(`Put ${d.id === all[0].id ? `${inFull(all, d)},` : d.name} to sleep? ${n === 1 ? "The connection that's open is" : `The ${n} open connections are`} closed. The next one wakes it.`, { action: "Put to sleep", danger: false }))) return;
        await act(d, "Going to sleep", () => nosqlApi.unload(d.id));
      },
      reset: async (d, at) => {
        const from = parentOf(d);
        const when = at === undefined ? "as it is now" : `as it was on ${momentAt(at)}`;
        const sure = await confirmAction(`Reset ${d.name}? It becomes ${from ? calledIn(all, from) : "what it was made from"} ${when}. Everything written on ${d.name} is gone, and that can't be undone. Its address and password stay the same. Settings changed while it's being reset are undone.${at === undefined ? "" : " Passwords of roles you made go back to what they were at that time."}`, { action: `Reset ${d.name}`, danger: true });
        if (!sure) return;
        await act(d, RESETTING, async () => {
          resets.add(d.id);
          await nosqlApi.reset(d.id, at).finally(() => resets.delete(d.id));
        });
      },
      restore: async (d, at) => {
        const sure = await confirmAction(
          `Take ${d.id === all[0].id ? `${inFull(all, d)},` : d.name} back to ${momentAt(at)}? Everything written in the last ${theLast(Date.now() / 1000 - at)} is taken out of it, whoever wrote it. What it holds now is kept as a branch until somebody deletes it. Open connections are closed; its address and password stay the same. Passwords of roles you made go back to what they were at that time.`,
          { action: "Take it back", danger: false, word: d.name },
        );
        if (!sure) return;
        // What the server sets aside can't be opened again, so without this branch nothing is taken back.
        await act(d, "Going back", async () => {
          const kept = keptName(d.name, Date.now() / 1000);
          const copy = await nosqlApi.branch(d.id, { name: kept });
          try {
            await nosqlApi.restore(d.id, at);
          } catch (e) {
            const status = e instanceof ApiError ? e.status : 0;
            // Refused, so nothing happened and the copy is of no use. After anything else it may have gone back, and the copy is all there is.
            if (status >= 400 && status < 500) await nosqlApi.remove(copy.id).catch(() => {});
            else throw reworded(e, `Not taken back. ${why(e).replace(/\.?$/, ".")} What was in it when you tried is kept as a branch.`);
            throw e;
          }
          setRestored({ id: d.id, at, kept });
        });
      },
      part: async (d) => {
        const sure = await confirmAction(`Give ${d.name} its own password? The one it has now stops working. Whoever is connected is cut off and needs the new one. Its other users can't sign in until somebody gives them a password on ${d.name}.`, { action: "Give it its own", danger: true });
        if (sure) await act(d, "Changing its password", () => nosqlApi.ownLogins(d.id));
      },
      remove: async (d) => {
        const stay = all.filter((b) => b.parent_id === d.id);
        const was = keptFrom(d.name);
        const what = was ? `what ${was.of} held until ${untilOf(was.at, all)}` : inFull(all, d).replace(/,$/, "");
        const one = stay.length === 1;
        const those = stay.length ? ` ${names(stay)} ${one ? "was" : "were"} made from it and ${one ? "stays" : "stay"}${project.id ? `, ${one ? "with a card of its own" : "each with a card of its own"}` : ""}.` : "";
        if (!(await confirmAction(`Delete ${what}? Everything stored in it is gone at once, and that can't be undone.${those}`, { action: "Delete", danger: true }))) return;
        await act(d, "Deleting", async () => {
          const on = [d, ...below(all, d)].some((b) => b.id === db.id);
          const takeOff = project.id ? await cardsFor(project.id, stay) : undefined;
          try {
            await nosqlApi.remove(d.id);
          } catch (e) {
            await takeOff?.();
            throw e;
          }
          if (on) go({ branch: null, item: null }, true);
        });
      },
    };
  }, [root, db, all, doing, draft, fresh, restored, written, project.id, again, act, go]);
}
