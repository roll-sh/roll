import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { ahead, sameEyes, saving, setKnown, useKnown } from "@/lib/known";
import type { NumbersRange } from "@/lib/numbers-api";
import { ApiError, call } from "@/lib/roll-api";
import { esRaw, esReason, indexPath, searchApi, ResetRefused, type DeletedSearchCluster, type SearchCluster, type SearchClusterPatch, type SearchIndex, type SearchInfo, type SearchUsage } from "@/lib/search-api";
import { earliestMoment } from "@/lib/search-history";
import type { AnalyticsRange, SearchAnalytics } from "@/lib/search-analytics";
import { clusterPath as pathOf } from "@/lib/search-clusters";
import type { MetricsRange, SearchMetrics } from "@/lib/search-performance";
import { workspaceApi, type Member } from "@/lib/workspace-api";
import { workspace } from "@/lib/workspace-store";
import { asksFor, usePageAddress } from "../address";
import { inWords, theLast } from "../nosql/data";
import { useKeepsOpened } from "../nosql/keeps";
import { begun, wrong, type Doing } from "../doing";
import { showNotice } from "@/lib/notice";
import { useHere } from "../here";
import type { Span } from "../moment";
import type { Can } from "../page";
import { useOpenCard } from "../open";
import { numbersAhead, SPAN, spendAhead, type Series } from "../numbers";
import { clockAt, dateAt, momentAt } from "../trace";
import { typedUnsaid } from "./unsaid";
import { forgetDocuments } from "./unsaved";

export { pathOf };
export const LIST = "/v1/search/clusters";

/** Its password is only in the answer that makes it or a new one, and never kept. */
export const bare = ({ password: _, ...c }: SearchCluster): SearchCluster => c;
const read = async (id: string) => bare(await searchApi.get(id));
const readAll = async () => (await searchApi.list()).map(bare);

/** Roll's own records only: the cluster isn't loaded, no document is read, what people typed isn't asked for, and nothing is written in a log. */
export function clusterAhead(id: string) {
  ahead(pathOf(id), () => read(id));
  ahead(LIST, readAll);
  numbersAhead(pathOf(id));
  spendAhead(pathOf(id));
  ahead(typedPath(id, "24h"), () => typedAt(typedPath(id, "24h")));
}
export const useCluster = (id: string) => useKnown<SearchCluster>(pathOf(id), { every: 10_000, read: () => read(id) });
/** Those that were deleted and can still be brought back. */
export const DELETED = LIST + "?deleted=true";
export const useDeleted = () => useKnown<DeletedSearchCluster[]>(DELETED, { read: searchApi.deleted });
export const useInfo = () => useKnown<SearchInfo>("/v1/search", { read: searchApi.info }).value;

export const indexesPath = (id: string) => `${pathOf(id)}/indices`;
/** Its indexes. Asking wakes a cluster that sleeps, so of one that does it's only what's known already, and of any other only once it has just said that it's awake. */
export const useIndexes = (c: SearchCluster) =>
  useKnown<SearchIndex[]>(indexesPath(c.id), {
    still: c.status.state !== "loaded",
    read: async () => {
      if ((await searchApi.get(c.id)).status.state !== "loaded") throw new Error("It fell asleep.");
      return searchApi.indices(c.id);
    },
  });

/** What one is made of: its fields and settings, as the engine writes them, and none of its documents. Asked only of a cluster that's awake, as its indexes are. */
export const madePath = (id: string, index: string) => `${indexesPath(id)}/${encodeURIComponent(index)}`;
export const useMade = (c: SearchCluster, index: string | undefined) =>
  useKnown<string>(index === undefined ? null : madePath(c.id, index), {
    still: c.status.state !== "loaded",
    read: async () => {
      if ((await searchApi.get(c.id)).status.state !== "loaded") throw new Error("It fell asleep.");
      return (await esRaw(c.id, "GET", indexPath(index!))).text;
    },
  });

/** How often people searched and found nothing, without what they typed: that's asked for apart, and recorded. */
export const typedPath = (id: string, range: AnalyticsRange, index?: string) => `${pathOf(id)}/analytics?range=${range}${index ? `&index=${encodeURIComponent(index)}` : ""}&text=false`;
const typedAt = async (path: string) => typedUnsaid(await call<SearchAnalytics>("GET", path));
export const useTyped = (id: string, range: AnalyticsRange, index?: string) => useKnown<SearchAnalytics>(typedPath(id, range, index), { every: 60_000, read: () => typedAt(typedPath(id, range, index)) });

/** What the older route keeps, which has other stretches: the one that holds each range. */
const HOLDS: Partial<Record<NumbersRange, MetricsRange>> = { "1h": "1h", "6h": "24h", "24h": "24h", "7d": "14d" };
/** Its answer in the shape every chart reads. A step it leaves out had no request. */
export function numbersOf(m: SearchMetrics, range: NumbersRange, created: number): Series {
  const from = Math.max(m.from, m.to - SPAN[range]);
  const count = Math.round((m.to - from) / m.step_s);
  const at = new Map(m.points.map((p) => [p.at, p]));
  const steps = Array.from({ length: count }, (_, i) => from + i * m.step_s);
  const made = (t: number) => t + m.step_s > created;
  const each = (value: (p: SearchMetrics["points"][number]) => number | null, without: number | null) =>
    steps.map((t) => {
      const p = at.get(t);
      return p ? value(p) : made(t) ? without : null;
    });
  const failed = (k: "search" | "index") => (p: SearchMetrics["points"][number]) => (p[k]["4xx"] + p[k]["5xx"] + p[k].rejected) / m.step_s;
  const sum = (values: (number | null)[]) => Math.round(values.reduce<number>((n, v) => n + (v ?? 0), 0) * m.step_s);
  const series = {
    searches: each((p) => p.search.rate, 0),
    search_errors: each(failed("search"), 0),
    latency_p95_ms: each((p) => p.search.p95_ms, null),
    latency_p99_ms: each((p) => p.search.p99_ms, null),
    writes: each((p) => p.index.rate, 0),
    write_errors: each(failed("index"), 0),
  };
  return {
    range,
    step_s: m.step_s,
    from,
    to: m.to,
    awake: steps.map((t) => (made(t) ? 1 : null)),
    series,
    totals: { searches: sum(series.searches), search_errors: sum(series.search_errors), writes: sum(series.writes), write_errors: sum(series.write_errors) },
  };
}
/** For a server that keeps no numbers in the common shape. The longest it has is a week of them. */
export function useMetrics(c: SearchCluster, range: NumbersRange, ask: boolean) {
  const holds = HOLDS[range] ?? "14d";
  const path = `${pathOf(c.id)}/metrics?range=${holds}`;
  const heard = useKnown<SearchMetrics>(ask ? path : null, { every: 60_000 });
  const of = heard.value;
  const value = useMemo(() => of && numbersOf(of, HOLDS[range] ? range : "7d", c.created_at), [of, range, c.created_at]);
  return { ...heard, value };
}
/** This month so far, as its card on the canvas has it. The month is UTC's, as what's metered is. */
export function useMonth(id: string, ask: boolean) {
  const days = new Date().getUTCDate();
  return useKnown<SearchUsage>(ask ? `${pathOf(id)}/usage?days=${days}` : null, { every: 300_000 });
}

/** A route that answers in the engine's own words, also when it refuses. */
export async function engine<T>(method: string, path: string, body?: unknown): Promise<T> {
  try {
    return await call<T>(method, path, body);
  } catch (e) {
    if (e instanceof ApiError && typeof (e.body as { error?: unknown } | null)?.error === "object") throw new ApiError(esReason(e.body, e.status), e.status, e.code, e.body);
    throw e;
  }
}
export const why = (e: unknown) => {
  // The engine puts the kind of its error first, which is for programs.
  const said = (e instanceof Error ? e.message : String(e)).replace(/^[a-z_]+_exception: (?=.)/, "");
  const [, from] = /^Forbidden due to traffic filtering: (\S+) isn't/.exec(said) ?? [];
  if (from) return `You're at ${from}, and only the networks in its settings get in.`;
  return said.charAt(0).toUpperCase() + said.slice(1);
};
/** What went wrong is said at the top of a page that may be scrolled far down, where the button was. */
export const intoView = (e: HTMLElement | null) => e?.scrollIntoView({ block: "nearest" });
/** The copy that going back leaves: what a cluster held until then. The server makes and names it. */
export const isUndo = (c: SearchCluster) => /-undo-[a-z0-9]+$/.test(c.name) && c.parent_at !== null;
const minute = (s: number) => Math.floor(s / 60);
/** Until when that was: "Dec 23, 21:16", with its seconds where another of `all` was kept in the same minute. */
export const untilOf = (at: number, all: readonly SearchCluster[]) => (all.filter((c) => isUndo(c) && minute(c.parent_at!) === minute(at)).length > 1 ? momentAt(at) : moment(at));
/** Somebody by their id, as the project knows them. Nothing for one who isn't in it any more. */
export function usePeople() {
  const { project } = useOpenCard();
  const { value } = useKnown<Member[]>(project.id ? `/v1/workspace/projects/${encodeURIComponent(project.id)}/members` : null, { read: () => workspaceApi.members(project.id) });
  return (id: string | null | undefined) => (id && value?.find((m) => m.user === id)?.handle) || "";
}
/** Who made each. */
export function useMaker() {
  const people = usePeople();
  return (c: SearchCluster) => people(c.made_by ?? c.owner);
}
/** What a branch is called: the card's own is the main one, whatever its name is. */
export const calledIn = (all: readonly SearchCluster[], c: SearchCluster) => (c.id !== all[0].id ? c.name : all.slice(1).some((o) => o.name === "main") ? `${c.name} (main)` : "main");
/** What a question about one says before it's done, by its name on the server and what the page calls it. */
export const inFull = (all: readonly SearchCluster[], c: SearchCluster) => (c.id === all[0].id ? `${c.name}, the cluster's main branch,` : c.name);
/** What it can go back to, also in a minute (somebody has to read the question first), or null when it keeps no history. */
export const reachOf = (c: SearchCluster, now = Date.now() / 1000): Span | null =>
  c.history_window_s && c.restorable_from !== null ? { start: Math.ceil(earliestMoment(c, now + 60)), end: Math.floor(now) } : null;
/** The one with this id and every branch made from it, also those of a branch that's deleted by now. An older server doesn't say what a line began with, so it's followed through the ones that can still be brought back. */
export function family<T extends { id: string; parent_id: string | null; root_id?: string | null }>(root: string, of: readonly T[], gone: readonly { id: string; parent_id: string | null }[]) {
  const parents = new Map([...gone, ...of].map((c) => [c.id, c.parent_id]));
  const within = (id: string | null | undefined, steps = 0): boolean => id === root || (!!id && steps < 100 && within(parents.get(id), steps + 1));
  return of.filter((c) => c.root_id === root || within(c.id));
}
/** Its own first, then each under the one it was made from, or under the first when that's deleted. Those a part of a name finds stand alone. */
export function inTree(all: readonly SearchCluster[], term = "") {
  const has = term.trim().toLowerCase();
  const here = new Set(all.map((c) => c.id));
  const rows: { cluster: SearchCluster; depth: number }[] = [];
  const put = (c: SearchCluster, depth: number) => {
    rows.push({ cluster: c, depth: has ? 0 : depth });
    for (const b of all) if (b !== all[0] && (b.parent_id === c.id || (!depth && !here.has(b.parent_id!)))) put(b, depth + 1);
  };
  if (all.length) put(all[0], 0);
  return rows.filter((r) => `${r.cluster.name} ${calledIn(all, r.cluster)}`.toLowerCase().includes(has));
}
/** What's in one, without its own bookkeeping: that begins with a dot. */
export const ownOf = (c: SearchCluster) => {
  // OpenSearch has one of its own from the start, which the server counts.
  const indexes = (c.status.indices ?? c.indices) - (c.flavor === "opensearch" ? 1 : 0);
  return { indexes: Math.max(0, indexes), docs: c.status.docs ?? c.docs };
};

/** The branch somebody is about to make: from which, and from when if that isn't now. */
export type Draft = { from: SearchCluster; at?: number };

/** Each branch is protected or open by itself, so what somebody may do is the one's that's picked. */
export const markOf = (c: SearchCluster) => ({ name: c.protected ? "protected" : "open" });
/** Whoever sees a cluster may read what's in it: the server asks no more for it. Its keys and passwords are an admin's (`manage`). */
export const rightsOf = (can: Can, c: SearchCluster): Can => ({ ...can.in(markOf(c)), contents: true });

/** What people typed, once somebody asked for it. It stays open in every place of the page, and is gone with it. */
export type Typed = {
  /** The branches somebody opened it for. */
  on: readonly string[];
  show: (id: string) => void;
  words: (id: string, range: AnalyticsRange, index?: string) => SearchAnalytics | undefined;
  /** Reads it, which is recorded, unless that was just done. Throws, and shows none any more, when it can't be read. */
  read: (id: string, range: AnalyticsRange, index?: string) => Promise<void>;
};
/** Read again when a place opens and it's older (ms). */
const OLD = 5 * 60_000;
function useOpened(): Typed {
  const [on, set] = useState<readonly string[]>([]);
  const [all, keep] = useState<Readonly<Record<string, { at: number; a: SearchAnalytics }>>>({});
  const has = useRef(all);
  has.current = all;
  const going = useRef(new Map<string, Promise<void>>());
  return useMemo(() => {
    const key = (id: string, range: AnalyticsRange, index = "") => [id, range, index].join(" ");
    return {
      on,
      show: (id) => set((was) => (was.includes(id) ? was : [...was, id])),
      words: (id, range, index) => all[key(id, range, index)]?.a,
      read: (id, range, index) => {
        const k = key(id, range, index);
        if (Date.now() - (has.current[k]?.at ?? 0) < OLD) return Promise.resolve();
        const now =
          going.current.get(k) ??
          searchApi
            .analytics(id, index ?? null, range)
            .then(
              (a) => keep((was) => ({ ...was, [k]: { at: Date.now(), a } })),
              (e) => {
                set((was) => was.filter((o) => o !== id));
                throw e;
              },
            )
            .finally(() => going.current.delete(k));
        going.current.set(k, now);
        return now;
      },
    };
  }, [on, all]);
}

export type Search = {
  /** The card's own. */
  root: SearchCluster;
  /** The one the page is about. */
  cluster: SearchCluster;
  /** What this person may do with it. */
  can: Can;
  /** The card's, and every branch made from it or from one of those. */
  all: SearchCluster[];
  pick: (c: SearchCluster) => void;
  doing: Readonly<Record<string, Doing>>;
  wake: (c: SearchCluster) => Promise<void>;
  sleep: (c: SearchCluster) => Promise<void>;
  parentOf: (c: SearchCluster) => SearchCluster | undefined;
  draft: Draft | null;
  setDraft: (draft: Draft | null) => void;
  /** Answers why not, or nothing once it's there. */
  create: (from: SearchCluster, name: string, at?: number) => Promise<string | undefined>;
  /** The branch just made, and its password: it was in that answer only, and is forgotten with the page. */
  fresh: { id: string; password?: string } | null;
  /** Its password, once it was looked at. Another one's stays. */
  forget: (id?: string) => void;
  /** Back to a moment (unix seconds). The server keeps what it holds now as a branch for a while. */
  back: (c: SearchCluster, at: number) => Promise<void>;
  /** What it held before it went back, in it again. */
  putBack: (copy: SearchCluster) => Promise<void>;
  /** The last one that went back here: to when, and the branch that has what it held. */
  went: { id: string; at: number; kept?: string; /** It was put back to what it held until then. */ undone?: boolean } | null;
  remove: (c: SearchCluster) => Promise<void>;
  /** Of its branches, those that were deleted and can still be brought back. */
  deleted: readonly DeletedSearchCluster[];
  /** Answers why not. */
  bringBack: (id: string, name?: string) => Promise<string | undefined>;
  /** Shows a change of its settings at once and sends it. Throws, with it shown as it was, when it isn't taken. */
  change: (c: SearchCluster, patch: SearchClusterPatch) => Promise<void>;
  again: () => Promise<void>;
  /** What another place wrote for the console. It's only put there: somebody runs it. */
  written: { text: string } | null;
  write: (text: string) => void;
  typed: Typed;
};
export const SearchHere = createContext<Search | null>(null);
export function useSearch() {
  const here = useContext(SearchHere);
  if (!here) throw new Error("useSearch is for the cluster's own page");
  return here;
}

/** What people typed in a stretch of time, where somebody asked for it: here, or in another place of the page. */
export function useWords(range: AnalyticsRange, index?: string) {
  const { cluster: c, can, typed } = useSearch();
  const on = can.contents && typed.on.includes(c.id);
  const [wrong, say] = useState<{ of: string; why: string }>();
  useEffect(() => {
    if (!on) return;
    say(undefined);
    typed.read(c.id, range, index).catch((e) => say({ of: c.id, why: why(e) }));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `typed` changes with every answer
  }, [on, c.id, range, index]);
  const shown = on ? typed.words(c.id, range, index) : undefined;
  return { shown, reading: on && !shown, wrong: wrong?.of === c.id ? wrong.why : "", show: () => typed.show(c.id) };
}

/** Everything a page does to a cluster and its branches, in one place for its rows, "…", ⌘K and its keys. */
export function useBranches(root: SearchCluster | undefined, heard: () => Promise<void>, may: Can): Search | null {
  const { asked, go } = usePageAddress();
  const { project } = useOpenCard();
  const list = useKnown<SearchCluster[]>(LIST, { every: 10_000, read: readAll });
  const [doing, set] = useState<Search["doing"]>({});
  const [draft, setDraft] = useState<Draft | null>(null);
  const [fresh, setFresh] = useState<Search["fresh"]>(null);
  const forget = useCallback((id?: string) => setFresh((f) => (f && (!id || f.id === id) ? { id: f.id } : f)), []);
  const here = useHere(() => forget());
  const [went, setWent] = useState<Search["went"]>(null);
  const [written, setWritten] = useState<Search["written"]>(null);
  const typed = useOpened();
  const kept = useInfo()?.deleted_retention_s;
  const gone = useDeleted();
  const all = useMemo(() => root && inTree([root, ...family(root.id, list.value ?? [], gone.value ?? []).filter((c) => c.id !== root.id)]).map((r) => r.cluster), [root, list.value, gone.value]);
  const deleted = useMemo(() => (root && gone.value ? family(root.id, [...gone.value], list.value ?? []) : []), [root, list.value, gone.value]);
  const picked = all?.find(asksFor(asked)) ?? root;
  const own = useKnown<SearchCluster>(picked && picked !== root ? pathOf(picked.id) : null, { every: 10_000, read: () => read(picked!.id) });
  const cluster = own.value?.id === picked?.id ? own.value : picked;
  const listAgain = list.again;
  const ownAgain = own.again;
  const goneAgain = gone.again;
  const again = useCallback(async () => void (await Promise.all([heard(), listAgain(), ownAgain()])), [heard, listAgain, ownAgain]);

  const say = useCallback(
    (id: string, now?: Doing) =>
      set((was) => {
        const { [id]: _, ...rest } = was;
        return now ? { ...rest, [id]: now } : rest;
      }),
    [],
  );
  const act = useCallback(
    async (c: SearchCluster, says: string, run: () => Promise<unknown>) => {
      say(c.id, begun(says));
      try {
        await run();
        await again();
        say(c.id);
      } catch (e) {
        const waits = e instanceof ResetRefused && e.reset === "pending";
        say(c.id, waits ? { failed: "It's written down, and happens by itself the next time it wakes. Nobody has to press again." } : wrong(e, why(e), () => void act(c, says, run), () => (say(c.id), void again())));
        void again();
      }
    },
    [again, say],
  );

  return useMemo(() => {
    if (!root || !cluster || !all) return null;
    const parentOf = (c: SearchCluster) => all.find((p) => p.id === c.parent_id);
    const STAYS = "Its address, users, keys, templates and settings stay as they are now.";
    /** What was known of its indexes isn't so any more. */
    const reset = async (c: SearchCluster, to: Parameters<typeof searchApi.reset>[1]) => {
      const now = await searchApi.reset(c.id, to);
      setKnown<SearchIndex[] | undefined>(indexesPath(c.id), () => undefined);
      return now;
    };
    return {
      root,
      cluster,
      parentOf,
      draft,
      setDraft,
      fresh,
      forget,
      went,
      written,
      typed,
      write: (text) => {
        setWritten({ text });
        go({ place: "console" });
      },
      deleted,
      can: rightsOf(may, cluster),
      all,
      doing,
      again,
      pick: (c) => go({ branch: c.id === root.id ? null : c.name }),
      wake: (c) =>
        act(c, "Waking", async () => {
          const indexes = await searchApi.indices(c.id);
          setKnown<SearchIndex[]>(indexesPath(c.id), () => indexes);
        }),
      sleep: async (c) => {
        const n = c.status.in_flight;
        if (n && !(await confirmAction(`Put ${c.name} to sleep? ${n === 1 ? "A request is" : `${n} requests are`} running, and it waits for them. The next one wakes it.`, { action: "Put to sleep", danger: false }))) return;
        await act(c, "Going to sleep", async () => {
          if (!(await searchApi.unload(c.id)).unloaded) throw new Error("It's still answering requests, so it stays awake.");
        });
      },
      create: async (from, name, at) => {
        const same = sameEyes();
        try {
          const made = await searchApi.branch(from.id, name, at);
          if (!same()) return;
          await listAgain();
          const shows = here();
          setFresh({ id: made.id, password: shows ? made.password : undefined });
          if (!shows && made.password) showNotice({ text: `The branch ${name} was made after you left, so its password was never shown. Its settings give it a new one.`, error: true, stays: true });
          setDraft(null);
        } catch (e) {
          return /already exists|is taken|isn't free/.test(why(e)) ? "That name is in use, here or in another project." : why(e);
        }
      },
      back: async (c, at) => {
        const holds = Math.max(c.history_window_s, 3600);
        const sure = await confirmAction(
          `Take ${inFull(all, c)} back to ${momentAt(at)}? What was added, changed or deleted in the last ${theLast(Date.now() / 1000 - at)} is undone, whoever did it. What it holds now is kept as a branch for ${inWords(holds)}. ${STAYS}`,
          { action: "Take it back", danger: false, word: c.name },
        );
        if (sure)
          await act(c, "Going back", async () => {
            const { undo } = await reset(c, { at });
            setWent({ id: c.id, at, kept: undo?.id });
          });
      },
      putBack: async (copy) => {
        const c = parentOf(copy);
        if (!c) return;
        const sure = await confirmAction(`Put back what ${inFull(all, c)} held until ${untilOf(copy.parent_at!, all)}? What was added, changed or deleted in it since then is gone, and no copy of that is kept. ${STAYS}`, { action: "Put it back", danger: true, word: c.name });
        if (sure)
          await act(c, "Putting it back", async () => {
            await reset(c, { from: copy.id });
            setWent({ id: c.id, at: copy.parent_at!, undone: true });
          });
      },
      remove: async (c) => {
        const under = all.filter((b) => b.parent_id === c.id).map((b) => b.name);
        const stay = under.length ? ` ${under.length === 1 ? `The branch made from it, ${under[0]}, stays.` : `The ${under.length} branches made from it stay.`}` : "";
        const of = isUndo(c) && parentOf(c);
        const what = of ? `what ${of.name} held until ${untilOf(c.parent_at!, all)}` : inFull(all, c).replace(/,$/, "");
        const until = kept ? `Its address stops answering at once. It can be brought back for ${inWords(kept)}, and what it stores is charged until then.` : "Everything stored in it is gone at once, and that can't be undone.";
        if (!(await confirmAction(`Delete ${what}? ${until}${stay}`, { action: "Delete", danger: true }))) return;
        await act(c, "Deleting", async () => {
          await searchApi.remove(c.id);
          forgetDocuments(c.id);
          // The server gives a branch a card of its own, which would say "Missing" from now on.
          if (project.resources.some((r) => r.kind === "search" && r.ref === c.id)) await workspace.unplace(project.id, "search", c.id).catch(() => {});
          await goneAgain();
          if (c.id === cluster.id) go({ branch: null, item: null }, true);
        });
      },
      bringBack: async (id, name) => {
        try {
          const back = await searchApi.restore(id, name);
          await listAgain();
          await goneAgain();
          setFresh({ id: back.id });
        } catch (e) {
          return why(e);
        }
      },
      change: async (c, patch) => {
        const show = (next: Partial<SearchCluster>) => {
          setKnown<SearchCluster>(pathOf(c.id), (was) => ({ ...was, ...next }));
          setKnown<SearchCluster[]>(LIST, (was) => was.map((o) => (o.id === c.id ? { ...o, ...next } : o)));
        };
        const was = Object.fromEntries(Object.keys(patch).map((k) => [k, c[k as keyof SearchCluster]]));
        show(patch as Partial<SearchCluster>);
        try {
          show(bare(await saving(pathOf(c.id), () => searchApi.update(c.id, patch))));
        } catch (e) {
          show(was);
          throw e;
        }
      },
    };
  }, [root, cluster, may, all, doing, draft, fresh, forget, here, went, written, typed, deleted, kept, project, again, listAgain, goneAgain, act, go]);
}
/** When an undo copy or a branch was as it is: "Dec 23, 18:50". */
export const moment = (at: number) => `${dateAt(at)}, ${clockAt(at)}`;
/** Said beside whatever shows what's stored, or what people typed, where the server does it. */
export function useRecorded() {
  const { cluster, can } = useSearch();
  return useKeepsOpened(can.contents ? pathOf(cluster.id) : null) ? "roll writes down who opened them and when." : undefined;
}
