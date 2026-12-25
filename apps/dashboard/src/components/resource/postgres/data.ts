import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useMarkBusy } from "@/components/mark-state";
import { formatCount } from "@/lib/format-count";
import { ahead, setKnown, useKnown } from "@/lib/known";
import { appsApi } from "@/lib/apps-api";
import { api, ApiError, maskUri, type Branch, type EndpointState, type PostgresSpend, type Project } from "@/lib/roll-api";
import { asksFor, usePageAddress, type Asked } from "../address";
import { begun, reworded, wrong, type Doing } from "../doing";
import { countedSince, inHand, nowOf, numbersAhead, numbersSoon, spendAhead, useSpend, windowOf } from "../numbers";
import { clockAt, dateAt, momentAt, theLast } from "../trace";
import { why } from "../why";
import { deployAgain, runsOn, type At } from "./holders";

export const pathOf = (ref: string) => `/v1/projects/${encodeURIComponent(ref)}`;
export const branchPath = (ref: string, branch: string) => `${pathOf(ref)}/branches/${encodeURIComponent(branch)}`;
const masked = (uri: string | null) => uri && maskUri(uri);

/** The database and its branches, its passwords left out: what's kept in memory never has one (`uriOf` asks when somebody copies). */
async function read(ref: string): Promise<Project> {
  const p = await api.project(ref);
  return { ...p, branches: p.branches.map((b) => ({ ...b, connection_uri: masked(b.connection_uri), app_connection_uri: masked(b.app_connection_uri) })) };
}
export const useDatabase = (ref: string) => useKnown<Project>(pathOf(ref), { every: 5000, read: () => read(ref) });
/** All three only read roll's own records: no compute is started and no SQL is run. */
export function databaseAhead(ref: string, asked?: Asked) {
  ahead(pathOf(ref), async () => {
    // An address has the branch's name or its id, and the server takes both: its numbers come with the database, not after it.
    const name = asked?.branch ?? "main";
    const soon = asked && !asked.place && numbersSoon(branchPath(ref, name), windowOf(asked));
    const p = await read(ref);
    const named = soon && p.branches.find((b) => b.name === name || b.id === name);
    const main = mainOf(p);
    if (named) soon(branchPath(ref, named.id));
    else if (main) numbersAhead(branchPath(ref, main.id));
    return p;
  });
  spendAhead(pathOf(ref));
}
export const useBill = (ref: string, month?: string) => useSpend<Pick<PostgresSpend, "branches">>(pathOf(ref), month);
export const mainOf = (p: Project): Branch | undefined => p.branches.find((b) => !b.parent_id) ?? p.branches[0];

/** Whether any change of what's in a branch asks first. The main one, until branches have a mark for it. */
export const isProtected = (p: Project, b: Branch) => b.id === mainOf(p)?.id;

/** Where code signs in to a branch: as the branch's own role where it has one, and always there where nobody gets the superuser. */
export const signsIn = (p: Project, b: Branch) => b.app_connection_uri ?? (p.tenant_superuser ? b.connection_uri : null);
/** A branch's connection string with its password, asked for the moment it's copied or shown and kept nowhere. Makes the branch's role when it has none. */
export async function uriOf(ref: string, branch: string): Promise<string> {
  const p = await api.project(ref);
  const b = p.branches.find((b) => b.id === branch);
  if (!b) throw new Error("This branch is gone.");
  const uri = signsIn(p, b) ?? (await api.appRole(ref, branch)).app_connection_uri;
  // Whoever may not see it gets the answer without it.
  if (!/:(?!redacted@)[^@/]+@/.test(uri ?? "")) throw new Error("Your role can't see its password.");
  return uri;
}

/** What's going on with a branch's password, in `doing`: apart from the branch, which works on. */
export const passwordOf = (b: Pick<Branch, "id">) => `password ${b.id}`;
/** Somebody has it whom this page can't see. The server names them by their ids, and how its API is called. */
const elsewhere = (e: unknown) => (e instanceof ApiError && [400, 409].includes(e.status) && /log in with|credential is also/.test(e.message) ? new Error("It's the same as before: an app outside this project signs in with it, and would be cut off.") : e);

/** The branch somebody is naming, by where it comes from. `empty`: its tables without their rows. `at`: as it was then. */
export type Draft = { from: Branch; empty?: true; at?: number };

export type Database = {
  db: Project;
  main: Branch;
  /** The one the page is about. */
  branch: Branch;
  pick: (branch: Branch) => void;
  doing: Readonly<Record<string, Doing>>;
  draft: Draft | null;
  setDraft: (draft: Draft | null) => void;
  /** The branch just made: copying its connection string is one more Enter away. */
  fresh: string;
  setFresh: (id: string) => void;
  /** Answers why not, or nothing once it's there. */
  create: (name: string, draft: Draft) => Promise<string | undefined>;
  wake: (branch: Branch) => Promise<void>;
  /** It said that it sleeps, which wasn't known here yet. */
  slept: (branch: Branch) => void;
  sleep: (branch: Branch) => Promise<void>;
  /** Asleep and awake again, with the size its limits give it. */
  restart: (branch: Branch) => Promise<void>;
  reset: (branch: Branch) => Promise<void>;
  /** Back to a moment (unix seconds). What it held until then is kept as a branch. */
  restore: (branch: Branch, at: number) => Promise<void>;
  /** The last one brought back here, and the branch that holds what it was. */
  restored: { branch: string; at: number; kept: string } | null;
  remove: (branch: Branch) => Promise<void>;
  /** A new password. The server makes it with the deploy of `through`, the service that's linked; `late` are deployed after it. */
  renew: (branch: Branch, how: { through?: { id: string; name: string }; late: readonly At[] }) => Promise<void>;
  /** The branch that got one last, and what its services do about it. */
  renewed: { branch: string; says: string } | null;
  /** Opens SQL with this in it, and doesn't run it. */
  write: (sql: string) => void;
  written: { sql: string } | null;
  /** Reads the database again, after something changed it. */
  again: () => Promise<void>;
};
export const DatabaseHere = createContext<Database | null>(null);
export function useDb() {
  const db = useContext(DatabaseHere);
  if (!db) throw new Error("useDb is for the database's own page");
  return db;
}

/** Of a branch a restore kept: what it was, until when. The server calls it `main_old_1766524560`, and so does code that connects. */
export function keptFrom(b: Branch) {
  const [, of, at] = /^(.+)_old_(\d{10})$/.exec(b.name) ?? [];
  return b.parent_id && of ? { of, at: Number(at) } : null;
}
/** What a restore made of what was there: the server calls it so. */
export const keptOf = (db: Project, b: Branch) =>
  db.branches.flatMap((k) => {
    const was = k.parent_id === b.id && keptFrom(k);
    return was && was.of === b.name ? [{ branch: k, at: was.at }] : [];
  });
/** A restore brought it back and it never started since, so nobody can use it. Not one that somebody else is doing right now: that's asleep for a moment too. */
export function notBack(db: Project, b: Branch) {
  const kept = b.pending_recovery && b.endpoint?.state === "suspended" ? keptOf(db, b) : [];
  return kept.length > 0 && kept.every((k) => Date.now() / 1000 - k.at > 30);
}
const minute = (s: number) => Math.floor(s / 60);
/** Until when that was: "Dec 23, 21:16", with its seconds where another of `all` was kept in the same minute. */
export const untilOf = (at: number, all: readonly Branch[]) => (all.filter((b) => minute(keptFrom(b)?.at ?? 0) === minute(at)).length > 1 ? momentAt(at) : `${dateAt(at)}, ${clockAt(at)}`);
/** The same as one name: "main until Dec 23, 21:16". */
export function calledBranch(b: Branch, all: readonly Branch[]) {
  const kept = keptFrom(b);
  return kept ? `${kept.of} until ${untilOf(kept.at, all)}` : b.name;
}
/** Who is cut off when it stops: the pooler runs in its compute, so its clients too. Empty when that's nobody. */
async function closesOf(ref: string, b: Branch) {
  const direct = b.endpoint!.connections;
  const said = await nowOf(branchPath(ref, b.id), "pooled_clients", "connections");
  const pooled = Math.round(said ?? 0);
  const all = [direct && (direct === 1 ? "1 connection" : `${formatCount(direct)} connections`), pooled && (pooled === 1 ? "1 client of the pooled URL" : `about ${formatCount(pooled)} clients of the pooled URL`)].filter(Boolean).join(" and ");
  if (said === null) return `${all ? `${all} ${direct === 1 ? "is" : "are"} closed, and whoever else` : "Whoever"} is connected is cut off.`;
  return all && `${all.replace(/^a/, "A")} ${direct + pooled === 1 ? "is" : "are"} closed.`;
}
type Users = { usedBy: readonly { name: string }[]; services: readonly string[] };
/** What a question says is at stake with a branch: how much was written since a moment, who uses it and who is cut off. What isn't known by then is left out. */
async function atStake(ref: string, b: Branch, since: number | Promise<number | null>, { usedBy, services }: Users) {
  const [rows, users, closes] = await Promise.all([
    inHand(Promise.resolve(since).then((at) => at && countedSince(branchPath(ref, b.id), "rows_changed", at))),
    b.parent_id ? inHand(runsOn(ref, b, services)) : usedBy.map((u) => u.name),
    b.endpoint && b.endpoint.state !== "suspended" ? closesOf(ref, b) : "",
  ]);
  const n = Math.round(rows ?? 0);
  const uses = users?.length && `${new Intl.ListFormat("en-US").format(users)} ${users.length === 1 ? "uses" : "use"} it.`;
  return { rows: n ? `: about ${formatCount(n < 100 ? n : Number(n.toPrecision(3)))} ${n === 1 ? "row" : "rows"}` : "", who: [uses, closes].filter(Boolean).join(" ") };
}
export const parentOf = (db: Project, b: Branch) => db.branches.find((p) => p.id === b.parent_id);

/** Everything a page does to a database's branches, in one place for its rows, "…", ⌘K and its keys. */
export function useBranches(ref: string, db: Project | undefined, again: () => Promise<void>, users: Users = { usedBy: [], services: [] }): Database | null {
  const { asked, go } = usePageAddress();
  const [doing, set] = useState<Record<string, Doing>>({});
  const [draft, setDraft] = useState<Draft | null>(null);
  const [fresh, setFresh] = useState("");
  const [written, setWritten] = useState<Database["written"]>(null);
  const [restored, setRestored] = useState<Database["restored"]>(null);
  const [renewed, setRenewed] = useState<Database["renewed"]>(null);
  const path = pathOf(ref);
  // The logo moves along, as everywhere something is being done.
  useMarkBusy(Object.values(doing).some((d) => d.says));

  const say = useCallback(
    (id: string, doing?: Doing) =>
      set((was) => {
        const { [id]: _, ...rest } = was;
        return doing ? { ...rest, [id]: doing } : rest;
      }),
    [],
  );
  /** Shown at once; when it's refused the branch says so, and what was there is back. */
  const act = useCallback(
    async (b: Branch, says: string, run: () => Promise<unknown>, done?: () => void, at = b.id) => {
      say(at, begun(says));
      try {
        await run();
        done?.();
        await again();
        say(at);
      } catch (e) {
        say(at, wrong(e, why(e), () => void act(b, says, run, done, at), () => (say(at), void again())));
        void again();
      }
    },
    [again, say],
  );
  const setState = useCallback(
    (id: string, state: EndpointState) =>
      setKnown<Project>(path, (p) => ({ ...p, branches: p.branches.map((b) => (b.id === id && b.endpoint ? { ...b, endpoint: { ...b.endpoint, state, ...(state === "suspended" && { cu: 0, connections: 0 }) } } : b)) })),
    [path],
  );

  const main = db && mainOf(db);
  const branch = db?.branches.find(asksFor(asked)) ?? main;
  const here = useRef(branch);
  here.current = branch;
  const who = useRef(users);
  who.current = users;
  // What was said about a branch that's gone since.
  useEffect(() => {
    if (db && fresh && !db.branches.some((b) => b.id === fresh)) setFresh("");
  }, [db, fresh]);

  return useMemo(() => {
    if (!db || !main || !branch) return null;
    const joined = (...all: readonly string[]) => all.filter(Boolean).join(" ");
    /** Since when what's written on a branch is its own: where its history starts, which is again at a reset. */
    const begins = (b: Branch) => api.history(ref, b.id).then((h) => h.start);
    const nameOf = (id: string | null) => db.branches.find((b) => b.id === id)?.name ?? "its parent";
    return {
      db,
      main,
      branch,
      doing,
      draft,
      setDraft,
      fresh,
      setFresh,
      again,
      written,
      write: (sql) => {
        setWritten({ sql });
        go({ place: "sql" });
      },
      pick: (b) => go({ branch: b.id === main.id ? null : b.name }),
      create: async (name, { from, empty, at }) => {
        if (db.branches.some((b) => b.name === name)) return "Name in use";
        try {
          const { branch: made } = await api.createBranch(ref, name, from.id, { ...(empty && { schema_only: true }), ...(at !== undefined && { at }) });
          await again();
          setFresh(made.id);
        } catch (e) {
          return why(e);
        }
      },
      wake: (b) => act(b, "Waking", () => api.start(b.endpoint!.id)),
      slept: (b) => setState(b.id, "suspended"),
      sleep: async (b) => {
        const closes = await closesOf(ref, b);
        if (closes && !(await confirmAction(`Put ${b.name} to sleep? ${closes} The next connection wakes it.`, { action: "Put to sleep", danger: false }))) return;
        await act(b, "Going to sleep", () => api.suspend(b.endpoint!.id), () => setState(b.id, "suspended"));
      },
      restart: async (b) => {
        const closes = await closesOf(ref, b);
        if (!(await confirmAction(`Restart ${b.name}? It takes a few seconds.${closes && ` ${closes} They can connect again right after.`}`, { action: "Restart", danger: false }))) return;
        // Trying again only starts it: somebody may have connected since, and nobody asked them.
        let stopped = false;
        await act(b, "Restarting", async () => {
          if (!stopped) await api.suspend(b.endpoint!.id);
          stopped = true;
          await api.start(b.endpoint!.id).catch((e) => {
            throw reworded(e, `It's asleep and didn't start. ${why(e)} The next connection tries again.`);
          });
        });
      },
      reset: async (b) => {
        const stake = await atStake(ref, b, begins(b), who.current);
        if (!(await confirmAction(joined(`Reset ${b.name} to ${nameOf(b.parent_id)}? Everything written on ${b.name} itself is gone${stake.rows}.`, stake.who, "Its connection string stays the same."), { danger: true }))) return;
        await act(b, "Resetting", () => api.reset(ref, b.id));
      },
      restored,
      restore: async (b, at) => {
        const stake = await atStake(ref, b, at, who.current);
        const sure = await confirmAction(
          joined(
            `Restore ${b.name} to ${momentAt(at)}? Everything written in the last ${theLast(Date.now() / 1000 - at)} is taken back, whoever wrote it${stake.rows}.`,
            stake.who,
            "What it holds now is kept as a branch, and its connection string stays the same.",
          ),
          { action: `Restore ${b.name}`, danger: true, word: isProtected(db, b) ? b.name : undefined },
        );
        if (!sure) return;
        setRestored(null);
        await act(b, "Restoring", async () => {
          // Where what it held is, when it's neither restored nor as it was: under the name this page has for it.
          const { backup_branch } = await api.restore(ref, b.id, at).catch((e) => {
            throw reworded(e, why(e).replace(/(\S+)_old_(\d{10})/g, (_, of, at) => `“${of} until ${momentAt(Number(at))}”`));
          });
          setRestored({ branch: b.id, at, kept: backup_branch.id });
        });
      },
      renewed,
      renew: async (b, { through, late }) => {
        setRenewed(null);
        // Trying again goes on where it stopped, and never makes a second one.
        let [made, left, says] = [false, late, ""];
        await act(
          b,
          through ? `Deploying ${through.name} with the new password` : "Changing it",
          async () => {
            if (!made && through) {
              const { live } = await appsApi.rotateLink(through.id, "postgres", ref).catch((e) => Promise.reject(elsewhere(e)));
              says = live ? `${through.name} runs with the new one.` : `${through.name} is still being deployed with the new one.`;
            } else if (!made) await api.newPassword(ref, b.id).catch((e) => Promise.reject(elsewhere(e)));
            made = true;
            const not = await deployAgain(left);
            left = not;
            if (not.length) throw new Error(`The password is new, but ${not[0].app} wasn't deployed with it. ${why(not[0].error)}`);
          },
          () => setRenewed({ branch: b.id, says }),
          passwordOf(b),
        );
      },
      remove: async (b) => {
        const kept = keptFrom(b);
        const stake = await atStake(ref, b, begins(b), who.current);
        const what = kept ? `what ${kept.of} held until ${untilOf(kept.at, db.branches)}?` : `${b.name}? Everything written on ${b.name} itself goes with it${stake.rows}.`;
        if (!(await confirmAction(joined(`Delete ${what}`, stake.who, "That can't be undone.")))) return;
        await act(
          b,
          "Deleting",
          () => api.deleteBranch(ref, b.id),
          () => {
            setKnown<Project>(path, (p) => ({ ...p, branches: p.branches.filter((o) => o.id !== b.id) }));
            if (here.current?.id === b.id) go({ branch: null }, true);
          },
        );
      },
    };
  }, [db, main, branch, doing, draft, fresh, written, restored, renewed, again, act, go, ref, path, setState]);
}
