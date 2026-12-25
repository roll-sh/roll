/**
 * Discover's Live mode: a KQL or DQL view followed as documents arrive, newest at the top.
 *
 * A poll ([`pollTail`]) reads the view's query, filters and range, newest first, a page of
 * [`LIVE_BATCH`] at a time, from the cursor's overlap ([`LIVE_OVERLAP_MS`] before the newest row
 * shown; once 500 rows are kept, nothing older than the oldest of them) up to `now+5s` on the
 * cluster's clock. The ahead bound stays under the overlap, so a host whose clock runs fast can't
 * lift the cursor past everyone else's lines.
 *
 * Every page leaves out the rows already shown, by index, id and routing (a `must_not` clause per
 * index and routing: `_index`, `_routing` and `ids`, so another document of the same id still
 * shows; at most 500 ids plus the 300 read earlier in the poll, about 20 KB without routings), so
 * each page is simply "the newest lines not shown yet":
 * new lines above the cursor and late ones below it alike, with no cursor to page by (no
 * `search_after`, no `_doc`, whose numbers are per shard and change when segments merge). A drain's
 * batch lands after its lines' own times, and nothing a search can sort by follows arrival, so
 * reading the whole overlap again, minus what's shown, is how late lines are caught.
 *
 * A poll reads at most [`LIVE_PAGES`] pages. One whose last page is still full has left lines
 * unread in its window: that's a gap ([`TailGap`]), counted as the window's lines less the ones
 * shown, which the table shows as a row where the lines are missing rather than rows that look
 * contiguous. A gap's count is taken again when later polls show lines inside it, so it shrinks
 * and goes.
 *
 * The interval adapts ([`afterPoll`]): every 1.5 s while documents arrive, slower each quiet poll
 * (to 10 s), slower still after errors (to 30 s). Nothing polls while the tab is hidden or Live is
 * paused; it catches up from the cursor when back. Live stops after 15 minutes with nothing new,
 * and after an hour of following asks whether anyone is still watching: its polls keep the
 * cluster from sleeping.
 */
import { timeValue, viewQuery, type DiscoverState } from "./search-discover";

/** The rows Live keeps: older ones go as new ones come. */
export const LIVE_ROWS = 500;
/** A page of a poll. */
export const LIVE_BATCH = 100;
/** The most pages one poll reads (400 documents): past it, the window's unread lines are a gap.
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

/** What Live needs of a hit: who it is, and its time (epoch milliseconds in `fields`). */
export interface TailHit {
  _index: string;
  _id: string;
  _routing?: string;
  fields?: Record<string, unknown[]>;
}

/** What makes a document: an index may hold one id once under each routing. */
type Which = Pick<TailHit, "_index" | "_id" | "_routing">;

export const hitKey = (h: Which) => JSON.stringify([h._index, h._id, h._routing]);

/** A hit's time in epoch milliseconds (`-Infinity` without one: it sorts last). */
export function hitTime(h: TailHit, tf: string): number {
  const t = Number(h.fields?.[tf]?.[0]);
  return Number.isFinite(t) ? t : -Infinity;
}

type Filters = Pick<DiscoverState, "query" | "filters" | "range">;

const ms = (t: number) => Math.floor(t);

/**
 * The body of one page of a poll: the view's own query and range, up to [`LIVE_AHEAD`], from
 * `floor` on when something was shown (the first poll reads the range's newest), the documents in
 * `exclude` left out (one clause per index and routing: an id repeated in another of the view's
 * indices, or under another routing, is another document; one shown without a routing hides those
 * of its id that have one), newest first. `nanos`: the time field is `date_nanos` in some of the view's
 * indices. roll bounds an `ids` query's values by the index's `max_result_window` (10,000 unless
 * lowered): Live sends at most 800.
 */
export function tailBody(s: Filters, tf: string, floor: number | null, nanos = false, exclude: Which[] = []): Record<string, unknown> {
  const from = floor !== null && Number.isFinite(floor) ? [{ range: { [tf]: { gte: ms(floor), format: "epoch_millis" } } }] : [];
  const view = viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { lte: LIVE_AHEAD } } }, ...from]);
  const notShown = [...Map.groupBy(exclude, (h) => JSON.stringify([h._index, h._routing])).values()].map((hs) => ({
    bool: { filter: [{ term: { _index: hs[0]._index } }, ...(hs[0]._routing === undefined ? [] : [{ term: { _routing: hs[0]._routing } }]), { ids: { values: hs.map((h) => h._id) } }] },
  }));
  return {
    query: notShown.length ? { bool: { filter: [view], must_not: notShown } } : view,
    size: LIVE_BATCH,
    sort: [{ [tf]: { order: "desc", unmapped_type: "date", ...(nanos ? { numeric_type: "date_nanos" } : {}) } }],
    fields: timeValue(tf),
    track_total_hits: false,
  };
}

/** Lines a poll couldn't read: between `from` and `to`, both included, `count` of them not shown
 * (at most [`GAP_COUNT_MAX`]; `null` when not counted). */
export interface TailGap {
  from: number;
  to: number;
  count: number | null;
}

/** How many documents of the view fall in `[from, to]`: `size: 0`, counted to [`GAP_COUNT_MAX`]. */
export function rangeCountBody(s: Filters, tf: string, from: number, to: number): Record<string, unknown> {
  return { size: 0, track_total_hits: GAP_COUNT_MAX, query: viewQuery({ ...s, timeField: tf }, [{ range: { [tf]: { gte: ms(from), lte: ms(to) } } }]) };
}

/** How many of `rows` have times in `[from, to]`. */
const within = (rows: TailHit[], tf: string, from: number, to: number) => rows.reduce((n, h) => (hitTime(h, tf) >= from && hitTime(h, tf) <= to ? n + 1 : n), 0);

/** The lines of the view in `[from, to]` not among `rows` (the cluster's count less theirs), or
 * `null` when the count failed. */
async function missingIn<H extends TailHit>(s: Filters, tf: string, from: number, to: number, rows: H[], count: (body: Record<string, unknown>) => Promise<number>): Promise<number | null> {
  const n = await count(rangeCountBody(s, tf, from, to)).catch(() => null);
  return n === null ? null : Math.max(0, n - within(rows, tf, from, to));
}

/**
 * One poll after the rows `shown` (newest first, as kept): pages of the window's newest lines not
 * shown yet, and the gap left when the pages ran out before the window did (see the module's
 * notes). `count` answers a `size: 0` search (a gap's count); without it a gap isn't counted.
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
  // Once the rows are full, a line older than the oldest kept would go with the cap at once.
  const oldestKept = shown.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  const floor = shown.length >= LIVE_ROWS ? Math.max(newest - LIVE_OVERLAP_MS, oldestKept + 1) : newest - LIVE_OVERLAP_MS;
  const known = new Set(shown.map(hitKey));
  const exclude: Which[] = shown.filter((h) => hitTime(h, tf) >= floor);
  const hits: H[] = [];
  for (let pages = 1; pages <= LIVE_PAGES; pages++) {
    const page = await search(tailBody(s, tf, floor, nanos, exclude));
    for (const h of page) {
      const k = hitKey(h);
      if (known.has(k)) continue;
      known.add(k);
      hits.push(h);
      exclude.push(h);
    }
    if (page.length < LIVE_BATCH) return { hits, gap: null };
  }
  // Still full: the window's lines not read yet are older than the oldest read. Lines older than
  // the oldest row kept once these are in would go with the 500 cap anyway (and rows the cap
  // drops now were shown): the gap starts no lower.
  const to = hits.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  const kept = mergeTail(shown, hits, tf).rows;
  const from = Math.max(floor, kept.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity));
  if (!Number.isFinite(to) || from > to) return { hits, gap: null };
  if (!count) return { hits, gap: { from, to, count: null } };
  const missing = await missingIn(s, tf, from, to, kept, count);
  return { hits, gap: missing === 0 ? null : { from, to, count: missing } };
}

/**
 * The gaps after a poll that showed `fresh`: a gap with a new row inside it is counted again
 * against the rows now kept, and goes when nothing in it is missing any more.
 */
export async function recountGaps<H extends TailHit>(gaps: ShownGap[], rows: H[], fresh: H[], s: Filters, tf: string, count?: (body: Record<string, unknown>) => Promise<number>): Promise<ShownGap[]> {
  if (!count || fresh.length === 0) return gaps;
  const out: ShownGap[] = [];
  for (const g of gaps) {
    if (within(fresh, tf, g.from, g.to) === 0) {
      out.push(g);
      continue;
    }
    const missing = await missingIn(s, tf, g.from, g.to, rows, count);
    if (missing === null) out.push(g);
    else if (missing > 0) out.push({ ...g, count: missing });
  }
  return out;
}

/**
 * A poll's answer merged into the rows: the ones not already there (by [`hitKey`]) are `fresh`,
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

/** The gaps worth a row: those whose whole range is still among the rows kept (the oldest kept
 * row is no newer than the gap's start). Once the 500 cap cuts into a gap, it goes: rows it
 * counted as shown would have left, and its count with them. */
export const keepGaps = <H extends TailHit>(gaps: ShownGap[], rows: H[], tf: string) => {
  const oldest = rows.reduce((n, h) => Math.min(n, hitTime(h, tf)), Infinity);
  return gaps.filter((g) => oldest <= g.from);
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
