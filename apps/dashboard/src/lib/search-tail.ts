/**
 * Discover's Live mode: a KQL or DQL view followed as documents arrive, newest at the top.
 *
 * A poll ([`pollTail`]) reads the view's query, filters and range newest first, a page of
 * [`LIVE_BATCH`] at a time, from the cursor's overlap ([`LIVE_OVERLAP_MS`] before the newest row
 * shown, never below the oldest row kept once 500 are) up to `now+5s` on the cluster's clock. The
 * ahead bound stays under the overlap, so a host whose clock runs fast can't lift the cursor past
 * everyone else's lines. Answers are merged by `_index/_id`.
 *
 * Pages go on with `search_after` while they come back full, at most [`LIVE_PAGES`]:
 * - Above the cursor (newer than the newest row shown) every line is new; what the pages don't
 *   reach is a gap ([`TailGap`]), counted without the lines already shown, which the table shows
 *   as a row rather than rows that look contiguous.
 * - Below it only late lines can be new (a drain's batch lands after its lines' own times, and no
 *   tiebreaker follows arrival: `_doc` is per shard, `_shard_doc` needs a point in time, which
 *   never sees new documents). That part is read again only when the cluster holds more of it
 *   than the rows do (one `size: 0` count), and what isn't read there isn't a gap: lines later
 *   than the overlap are the documented limit.
 * - A page edge among lines of one time restarts that time once from its top (ties read twice,
 *   kept once), then goes strictly by `_doc` through it, so a thousand lines of one millisecond
 *   are read in order or marked, never skipped.
 *
 * The interval adapts ([`afterPoll`]): every 1.5 s while documents arrive, slower each quiet poll
 * (to 10 s), slower still after errors (to 30 s). Nothing polls while the tab is hidden or Live is
 * paused; it catches up from the cursor when back. Live stops after 15 minutes with nothing new,
 * and after an hour of following asks whether anyone is still watching: its polls keep the
 * cluster from sleeping.
 */
import { edgeAfter, tieOf, timeValue, viewQuery, type DiscoverState } from "./search-discover";

/** The rows Live keeps: older ones go as new ones come. */
export const LIVE_ROWS = 500;
/** A page of a poll. */
export const LIVE_BATCH = 100;
/** The most pages one poll reads (about 400 documents): past it, what's above the cursor is a gap.
 * Fewer than [`LIVE_ROWS`], so the rows from before a burst stay under its gap row. */
export const LIVE_PAGES = 4;
/** How far behind the newest document shown a poll reads again (late arrivals). */
export const LIVE_OVERLAP_MS = 10_000;
/** The newest a poll reads, on the cluster's clock: under the overlap. */
export const LIVE_AHEAD = "now+5s";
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
 * `floor` on when something was shown (the first poll reads the range's newest), newest first
 * with `_doc` to page by; `after` (a sort text) for a later page. `nanos`: the time field is
 * `date_nanos` in some of the view's indices.
 */
export function tailBody(s: Filters, tf: string, floor: number | null, nanos = false, after: string | null = null): Record<string, unknown> | string {
  const from = floor !== null && Number.isFinite(floor) ? [{ range: { [tf]: { gte: ms(floor), format: "epoch_millis" } } }] : [];
  const body = {
    query: viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { lte: LIVE_AHEAD } } }, ...from]),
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

/** Lines newer than the rows from before a poll that the poll couldn't read: between `from` and
 * `to`, both included, `count` of them not shown (at most [`GAP_COUNT_MAX`]; `null` when not
 * counted). */
export interface TailGap {
  from: number;
  to: number;
  count: number | null;
}

/** How many documents of the view fall in `[from, to]`: `size: 0`, counted to [`GAP_COUNT_MAX`]. */
export function rangeCountBody(s: Filters, tf: string, from: number, to: number): Record<string, unknown> {
  return { size: 0, track_total_hits: GAP_COUNT_MAX, query: viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { gte: ms(from), lte: ms(to), format: "epoch_millis" } } }]) };
}

/**
 * One poll after the rows `shown` (newest first, as kept): the pages its window needs (see the
 * module's notes), their hits, and the gap left above the cursor when the pages ran out before
 * it. `count` answers a `size: 0` search: without it nothing is counted and every page is read.
 */
export async function pollTail<H extends TailHit>(
  s: Filters,
  tf: string,
  shown: H[],
  nanos: boolean,
  search: (body: Record<string, unknown> | string) => Promise<H[]>,
  count?: (body: Record<string, unknown>) => Promise<number>,
): Promise<{ hits: H[]; gap: TailGap | null }> {
  const newest = newestTime(shown, tf);
  // The first poll reads the range's newest: nothing is shown below it to leave a gap above.
  if (newest === null) return { hits: await search(tailBody(s, tf, null, nanos)), gap: null };
  // Below the oldest row kept, a late line would go with the 500 cap anyway.
  const oldestKept = shown.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  const floor = shown.length >= LIVE_ROWS ? Math.max(newest - LIVE_OVERLAP_MS, oldestKept) : newest - LIVE_OVERLAP_MS;
  const known = new Map(shown.map((h) => [hitKey(h), hitTime(h, tf)]));
  const seen = new Set<string>();
  const hits: H[] = [];
  // Lines known (shown or read now) with times in `[from, to]`.
  const held = (from: number, to: number) => {
    let n = 0;
    for (const t of known.values()) if (t >= from && t <= to) n++;
    return n;
  };
  let after: string | null = null;
  // The time whose top a page restarted at: past it, its ties go strictly by `_doc`.
  let restarted: string | null = null;
  let checked = false;
  for (let pages = 1; ; pages++) {
    const page = await search(tailBody(s, tf, floor, nanos, after));
    for (const h of page) {
      const k = hitKey(h);
      if (seen.has(k)) continue;
      seen.add(k);
      hits.push(h);
      known.set(k, hitTime(h, tf));
    }
    if (page.length < LIVE_BATCH) return { hits, gap: null };
    const last = page[page.length - 1];
    const lastTime = hitTime(last, tf);
    if (lastTime < newest && !checked) {
      // Below the cursor: read on only when the cluster holds lines there the rows don't.
      checked = true;
      if (count) {
        const n = await count(rangeCountBody(s, tf, floor, lastTime)).catch(() => Infinity);
        if (n <= held(floor, lastTime)) return { hits, gap: null };
      }
    }
    if (pages >= LIVE_PAGES || !last.sortText) break;
    const tie = tieOf(last.sortText);
    const top = page[0].sortText ? tieOf(page[0].sortText) : null;
    // A page that ends among the ties of a time that began on it restarts at that time's top,
    // once; a page of one time, or a time restarted already, goes strictly on.
    if (restarted !== tie && top !== tie) {
      restarted = tie;
      after = edgeAfter(last.sortText, DOC_MAX) ?? last.sortText;
    } else after = last.sortText;
  }
  // The pages ran out. Above the cursor that's a gap: from the newest row from before, to the
  // oldest line read, counted without the lines known there. Below it, best effort.
  const to = hits.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  if (!Number.isFinite(to) || to <= newest) return { hits, gap: null };
  if (!count) return { hits, gap: { from: newest, to, count: null } };
  const n = await count(rangeCountBody(s, tf, newest, to)).catch(() => null);
  if (n === null) return { hits, gap: { from: newest, to, count: null } };
  const missing = n - held(newest, to);
  return { hits, gap: missing > 0 ? { from: newest, to, count: missing } : null };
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

/** A gap as the table keeps it: with an id that's its own. */
export type ShownGap = TailGap & { id: string };

/**
 * The gaps with one more: merged into one it overlaps or touches (their counts added, their
 * ranges joined, its id kept), so a burst read over several polls is one row, never a stack.
 */
export function addGap(gaps: ShownGap[], gap: TailGap, id: string): ShownGap[] {
  const near = gaps.filter((g) => g.from <= gap.to && gap.from <= g.to);
  if (near.length === 0) return [...gaps, { ...gap, id }];
  const merged = near.reduce<ShownGap>(
    (m, g) => ({ id: m.id, from: Math.min(m.from, g.from), to: Math.max(m.to, g.to), count: m.count === null || g.count === null ? null : m.count + g.count }),
    { ...gap, id: near[0].id },
  );
  return [...gaps.filter((g) => !near.includes(g)), merged];
}

/** The gaps worth a row: those with a row kept below them (one with nothing older kept has gone
 * with the 500 cap). */
export const keepGaps = <H extends TailHit>(gaps: ShownGap[], rows: H[], tf: string) => {
  const oldest = rows.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  return gaps.filter((g) => oldest < g.to);
};

/**
 * Where each gap goes in the rows: before the first row older than its `to`. A gap with no older
 * row kept (everything below it has gone) isn't shown.
 */
export function gapsAt<H extends TailHit>(rows: H[], gaps: ShownGap[], tf: string): Map<string, ShownGap[]> {
  const at = new Map<string, ShownGap[]>();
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
