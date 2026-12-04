/**
 * Discover's Live mode: a KQL or DQL view followed as documents arrive, newest at the top.
 *
 * Each poll is one small search: the view's query, filters and range, plus the time field from
 * [`LIVE_OVERLAP_MS`] before the newest document already shown, newest first, at most
 * [`LIVE_BATCH`]. The answer is merged by `_index/_id`, so documents read twice are dropped.
 *
 * A strict cursor (`search_after` past the newest document's time and a tiebreaker) would be
 * smaller, but it misses documents: a log drain's batch lands up to seconds after its lines' own
 * times (roll apps' drains send every 250 ms, Filebeat and Vector batch too), and a live search
 * has no tiebreaker that follows arrival (`_doc` is per shard, `_shard_doc` needs a point in
 * time, and a point in time never sees new documents). Reading the overlap again catches late
 * lines and costs a range of a few seconds.
 *
 * The interval adapts ([`afterPoll`]): every 1.5 s while documents arrive, slower each quiet poll
 * (to 10 s), slower still after errors (to 30 s), none while the tab is hidden, and Live stops
 * after 15 minutes with nothing new (a poll keeps a cluster awake: it would never sleep).
 */
import { timeValue, viewQuery, type DiscoverState } from "./search-discover";

/** The rows Live keeps: older ones go as new ones come. */
export const LIVE_ROWS = 500;
/** The most documents one poll reads. */
export const LIVE_BATCH = 100;
/** How far behind the newest document shown a poll reads again (late arrivals). */
export const LIVE_OVERLAP_MS = 10_000;
/** The interval while documents arrive. */
export const LIVE_BUSY_MS = 1_500;
/** The longest interval while nothing arrives, and after errors. */
export const LIVE_QUIET_MAX_MS = 10_000;
export const LIVE_ERROR_MAX_MS = 30_000;
/** Live stops after this long with nothing new. */
export const LIVE_IDLE_STOP_MS = 15 * 60_000;

/** What Live needs of a hit: who it is, and its time (epoch milliseconds in `fields`). */
export interface TailHit {
  _index: string;
  _id: string;
  fields?: Record<string, unknown[]>;
}

export const hitKey = (h: TailHit) => `${h._index}/${h._id}`;

/** A hit's time in epoch milliseconds (`-Infinity` without one: it sorts last). */
export function hitTime(h: TailHit, tf: string): number {
  const t = Number(h.fields?.[tf]?.[0]);
  return Number.isFinite(t) ? t : -Infinity;
}

/**
 * The body of one poll: the view's own query and range, from `newest - LIVE_OVERLAP_MS` on when
 * something was shown (the first poll reads the range's newest), newest first. `nanos`: the time
 * field is `date_nanos` in some of the view's indices.
 */
export function tailBody(s: Pick<DiscoverState, "query" | "filters" | "range">, tf: string, newest: number | null, nanos = false): Record<string, unknown> {
  const from = newest !== null && Number.isFinite(newest) ? [{ range: { [tf]: { gte: Math.floor(newest - LIVE_OVERLAP_MS), format: "epoch_millis" } } }] : [];
  return {
    query: viewQuery({ ...s, timeField: tf }, from),
    size: LIVE_BATCH,
    sort: [{ [tf]: { order: "desc", unmapped_type: "date", ...(nanos ? { numeric_type: "date_nanos" } : {}) } }],
    fields: timeValue(tf),
    track_total_hits: false,
  };
}

/**
 * A poll's answer merged into the rows: the ones not already there (by `_index/_id`) are `fresh`,
 * and the rows stay newest first (a late arrival goes where its time puts it), at most `max`.
 */
export function mergeTail<H extends TailHit>(rows: H[], got: H[], tf: string, max = LIVE_ROWS): { rows: H[]; fresh: H[] } {
  const known = new Set(rows.map(hitKey));
  const fresh: H[] = [];
  for (const h of got) {
    const k = hitKey(h);
    if (known.has(k)) continue;
    known.add(k);
    fresh.push(h);
  }
  if (fresh.length === 0) return { rows, fresh };
  // Stable: rows of one time keep the order they were shown in, new ones above them.
  const merged = [...fresh, ...rows].sort((a, b) => hitTime(b, tf) - hitTime(a, tf));
  const kept = merged.slice(0, max);
  const left = new Set(kept);
  return { rows: kept, fresh: fresh.filter((h) => left.has(h)) };
}

/** The newest time among the rows (`null`: none has one). */
export function newestTime(rows: TailHit[], tf: string): number | null {
  let n = -Infinity;
  for (const h of rows) n = Math.max(n, hitTime(h, tf));
  return Number.isFinite(n) ? n : null;
}

/** Live's pace: the next poll's delay, and when something new last came. */
export interface TailPace {
  delay: number;
  lastNew: number;
}

export const startPace = (now: number): TailPace => ({ delay: LIVE_BUSY_MS, lastNew: now });

/**
 * The pace after a poll that found something `new`, nothing (`quiet`), or failed (`error`); `null`
 * once nothing new has come for [`LIVE_IDLE_STOP_MS`] (Live stops).
 */
export function afterPoll(p: TailPace, outcome: "new" | "quiet" | "error", now: number): TailPace | null {
  if (outcome === "new") return { delay: LIVE_BUSY_MS, lastNew: now };
  if (now - p.lastNew >= LIVE_IDLE_STOP_MS) return null;
  if (outcome === "quiet") return { ...p, delay: Math.min(Math.round(p.delay * 1.5), LIVE_QUIET_MAX_MS) };
  return { ...p, delay: Math.min(Math.max(p.delay, 2_000) * 2, LIVE_ERROR_MAX_MS) };
}

/** Why Live can't follow a view, or `null` when it can. */
export function liveProblem(s: Pick<DiscoverState, "mode" | "timeField" | "range" | "sort">): string | null {
  if (s.mode === "esql" || s.mode === "ppl") return "Live follows KQL and DQL views (a piped query is one table)";
  if (!s.timeField) return "Live follows a view by its time field: pick one";
  if ("gte" in s.range) return "Live follows a range up to now, not a fixed one";
  return null;
}
