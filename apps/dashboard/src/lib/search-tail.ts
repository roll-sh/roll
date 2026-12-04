/**
 * Discover's Live mode: a KQL or DQL view followed as documents arrive, newest at the top.
 *
 * A poll ([`pollTail`]) reads the view's query, filters and range from [`LIVE_OVERLAP_MS`]
 * before the newest document already shown, up to `now+30s` on the cluster's clock (so a
 * document stamped in the future can't become the cursor), newest first, a page of
 * [`LIVE_BATCH`] at a time. A full page reads on with `search_after` toward the window's start,
 * at most [`LIVE_PAGES`] pages; the window not read by then is a gap ([`TailGap`]), which the table
 * shows as a row rather than rows that look contiguous. Answers are merged by `_index/_id`.
 *
 * A strict cursor (`search_after` past the newest document's time and a tiebreaker) would be
 * smaller, but it misses documents: a log drain's batch lands up to seconds after its lines' own
 * times (roll apps' drains send every 250 ms, Filebeat and Vector batch too), and a live search
 * has no tiebreaker that follows arrival (`_doc` is per shard, `_shard_doc` needs a point in
 * time, and a point in time never sees new documents). Reading the overlap again catches late
 * lines, as long as the window is read to its start: that's what the pages are for.
 *
 * The interval adapts ([`afterPoll`]): every 1.5 s while documents arrive, slower each quiet poll
 * (to 10 s), slower still after errors (to 30 s). Nothing polls while the tab is hidden or Live is
 * paused; it catches up from the cursor when back. Live stops after 15 minutes with nothing new,
 * and after an hour of following asks whether anyone is still watching: its polls keep the
 * cluster from sleeping.
 */
import { edgeAfter, timeValue, viewQuery, type DiscoverState } from "./search-discover";

/** The rows Live keeps: older ones go as new ones come. */
export const LIVE_ROWS = 500;
/** A page of a poll. */
export const LIVE_BATCH = 100;
/** The most pages one poll reads (about 400 documents): past it, the rest of the window is a gap.
 * Fewer than [`LIVE_ROWS`], so the rows from before a burst stay under its gap row. */
export const LIVE_PAGES = 4;
/** How far behind the newest document shown a poll reads again (late arrivals). */
export const LIVE_OVERLAP_MS = 10_000;
/** The newest a poll reads, on the cluster's clock. */
export const LIVE_AHEAD = "now+30s";
/** The interval while documents arrive. */
export const LIVE_BUSY_MS = 1_500;
/** The longest interval while nothing arrives, and after errors. */
export const LIVE_QUIET_MAX_MS = 10_000;
export const LIVE_ERROR_MAX_MS = 30_000;
/** Live stops after this long with nothing new. */
export const LIVE_IDLE_STOP_MS = 15 * 60_000;
/** Live pauses after following this long ("Still watching?"). */
export const LIVE_SESSION_MS = 60 * 60_000;
/** Counted at most, for a gap. */
export const GAP_COUNT_MAX = 10_000;

/** `_doc`'s largest value: `search_after` from it, newest first, reads every tie again. */
const DOC_MAX = 2_147_483_647;

/** What Live needs of a hit: who it is, its time (epoch milliseconds in `fields`), its sort text. */
export interface TailHit {
  _index: string;
  _id: string;
  sortText?: string;
  fields?: Record<string, unknown[]>;
}

export const hitKey = (h: TailHit) => `${h._index}/${h._id}`;

/** A hit's time in epoch milliseconds (`-Infinity` without one: it sorts last). */
export function hitTime(h: TailHit, tf: string): number {
  const t = Number(h.fields?.[tf]?.[0]);
  return Number.isFinite(t) ? t : -Infinity;
}

type Filters = Pick<DiscoverState, "query" | "filters" | "range">;

const ms = (t: number) => Math.floor(t);

/**
 * The body of one page of a poll: the view's own query and range, up to [`LIVE_AHEAD`], from
 * `newest - LIVE_OVERLAP_MS` on when something was shown (the first poll reads the range's
 * newest), newest first with `_doc` to page by; `after` (a sort text) for a later page. `nanos`:
 * the time field is `date_nanos` in some of the view's indices.
 */
export function tailBody(s: Filters, tf: string, newest: number | null, nanos = false, after: string | null = null): Record<string, unknown> | string {
  const floor = newest !== null && Number.isFinite(newest) ? [{ range: { [tf]: { gte: ms(newest - LIVE_OVERLAP_MS), format: "epoch_millis" } } }] : [];
  const body = {
    query: viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { lte: LIVE_AHEAD } } }, ...floor]),
    size: LIVE_BATCH,
    sort: [{ [tf]: { order: "desc", unmapped_type: "date", ...(nanos ? { numeric_type: "date_nanos" } : {}) } }, { _doc: { order: "desc" } }],
    fields: timeValue(tf),
    track_total_hits: false,
  };
  if (after === null) return body;
  // `search_after` goes first, so the first `"search_after":0` is its own; a function, so a `$`
  // in the sort text is never read as a replacement pattern.
  return JSON.stringify({ search_after: 0, ...body }).replace('"search_after":0', () => `"search_after":${after}`);
}

/** The window a poll couldn't read to its start: lines between `from` and `to` may be missing
 * (`count` of them in the view, at most [`GAP_COUNT_MAX`]; `null` when not counted). */
export interface TailGap {
  from: number;
  to: number;
  count: number | null;
}

/** How many documents of the view fall in `[from, to)`: `size: 0`, counted to [`GAP_COUNT_MAX`]. */
export function gapCountBody(s: Filters, tf: string, from: number, to: number): Record<string, unknown> {
  return { size: 0, track_total_hits: GAP_COUNT_MAX, query: viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { gte: ms(from), lt: ms(to), format: "epoch_millis" } } }]) };
}

/**
 * One poll: the window's newest page, then, while pages come back full, the next older one (from
 * the last hit's time with every tie read again, deduplicated; strictly after it when a whole page
 * was ties already read), up to [`LIVE_PAGES`]. Its hits, and the gap left when the pages ran out
 * before the window's start (counted with `count`, when given).
 */
export async function pollTail<H extends TailHit>(
  s: Filters,
  tf: string,
  newest: number | null,
  nanos: boolean,
  search: (body: Record<string, unknown> | string) => Promise<H[]>,
  count?: (body: Record<string, unknown>) => Promise<number>,
): Promise<{ hits: H[]; gap: TailGap | null }> {
  let page = await search(tailBody(s, tf, newest, nanos));
  // The first poll reads the range's newest: nothing is shown below it to leave a gap above.
  if (newest === null || !Number.isFinite(newest)) return { hits: page, gap: null };
  const seen = new Set(page.map(hitKey));
  const hits = [...page];
  let pages = 1;
  while (page.length >= LIVE_BATCH && pages < LIVE_PAGES) {
    const last = page[page.length - 1].sortText;
    if (!last) break;
    let next = await search(tailBody(s, tf, newest, nanos, edgeAfter(last, DOC_MAX) ?? last));
    pages++;
    let fresh = next.filter((h) => !seen.has(hitKey(h)));
    if (fresh.length === 0 && next.length >= LIVE_BATCH && pages < LIVE_PAGES) {
      next = await search(tailBody(s, tf, newest, nanos, last));
      pages++;
      fresh = next.filter((h) => !seen.has(hitKey(h)));
    }
    for (const h of fresh) {
      seen.add(hitKey(h));
      hits.push(h);
    }
    page = next;
    if (fresh.length === 0) break;
  }
  if (page.length < LIVE_BATCH) return { hits, gap: null };
  const from = newest - LIVE_OVERLAP_MS;
  const to = hits.reduce((m, h) => Math.min(m, hitTime(h, tf)), Infinity);
  if (!Number.isFinite(to) || to <= from) return { hits, gap: null };
  const n = count ? await count(gapCountBody(s, tf, from, to)).catch(() => null) : null;
  return { hits, gap: { from, to, count: n } };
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

/**
 * Where each gap goes in the rows: before the first row older than its `to`. A gap with no older
 * row kept (everything below it has gone) isn't shown.
 */
export function gapsAt<H extends TailHit>(rows: H[], gaps: (TailGap & { id: string })[], tf: string): Map<string, (TailGap & { id: string })[]> {
  const at = new Map<string, (TailGap & { id: string })[]>();
  for (const g of gaps) {
    const row = rows.find((h) => hitTime(h, tf) < g.to);
    if (!row) continue;
    const k = hitKey(row);
    at.set(k, [...(at.get(k) ?? []), g]);
  }
  return at;
}

/** Live's pace: the next poll's delay, when something new last came, and when following began. */
export interface TailPace {
  delay: number;
  lastNew: number;
  since: number;
}

export const startPace = (now: number): TailPace => ({ delay: LIVE_BUSY_MS, lastNew: now, since: now });

/**
 * The pace after a poll that found something `new`, nothing (`quiet`), or failed (`error`); or why
 * Live stops: nothing new for [`LIVE_IDLE_STOP_MS`] (`quiet`), or following for
 * [`LIVE_SESSION_MS`] (`watching`: it asks first).
 */
export function afterPoll(p: TailPace, outcome: "new" | "quiet" | "error", now: number): TailPace | { stop: "quiet" | "watching" } {
  if (now - p.since >= LIVE_SESSION_MS) return { stop: "watching" };
  if (outcome === "new") return { ...p, delay: LIVE_BUSY_MS, lastNew: now };
  if (now - p.lastNew >= LIVE_IDLE_STOP_MS) return { stop: "quiet" };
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
