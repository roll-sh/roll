/**
 * What keeps the canvas still while things on it come and go (docs/code/agents.md, "A fleet").
 * Agents run commands on sandboxes, put them to sleep, restart them and replace them many times a
 * minute: laid out again from scratch each time, one change moved every card after it. So:
 *
 * - room, once taken, is kept a while after it's no longer needed (`hold`);
 * - each of a fleet's machines has a seat it stays in; one that leaves leaves it open for the one
 *   that replaces it (`seatTiles`);
 * - the view moves only when what's shown no longer fits it (`stillFramed`).
 *
 * Pure: the caller keeps what's returned, says what time it is, and asks again at `dueAt`.
 */

import type { Rect, View } from "./agents-layout";

/** How long room that's no longer needed is kept: a restart or a replacement takes less. */
export const HOLD_MS = 20_000;
/** …and where a fleet's columns start, under the machines with projects: requests come and go there all day, and it moves every tile. */
export const TOP_HOLD_MS = 5 * 60_000;

/** A length that grows at once and shrinks only after `HOLD_MS` of needing less (`since`). */
export interface Held {
  v: number;
  since?: number;
}

export function hold(was: Held | undefined, need: number, now: number, ms = HOLD_MS): Held {
  if (!was || need > was.v) return { v: need };
  if (need === was.v) return was.since === undefined ? was : { v: need };
  if (was.since === undefined) return { v: was.v, since: now };
  return now - was.since >= ms ? { v: need } : was;
}

/** One of a fleet's machines, as it's seated. */
export interface Tile {
  key: string;
  /** Its name: a sandbox made again under the same name gets its seat back. */
  name: string;
  h: number;
}

export interface Seat {
  key: string;
  name: string;
  h: Held;
  /** When it left the canvas: the seat stays open for `HOLD_MS`. */
  left?: number;
}

/** Who sits where: each column's seats from the top, and where each column starts. */
export interface Seats {
  columns: readonly (readonly Seat[])[];
  tops: readonly Held[];
}

/** Each column's bottom. */
const bottoms = (columns: readonly (readonly Seat[])[], tops: readonly Held[], gap: number) => columns.map((c, i) => c.reduce((y, s) => y + s.h.v + gap, tops[i].v));

/** The tiles in reading order: by where they start, then from the left. Filled again in it, they land where they were. */
export function readingOrder(seats: Seats, gap: number): string[] {
  const all = seats.columns.flatMap((col, c) => {
    let y = seats.tops[c].v;
    return col.map((s) => {
      const at = { key: s.key, y, c, here: s.left === undefined };
      y += s.h.v + gap;
      return at;
    });
  });
  return all
    .filter((s) => s.here)
    .sort((a, b) => a.y - b.y || a.c - b.c)
    .map((s) => s.key);
}

/** Every tile on the shortest column in turn (the leftmost of equals): alike ones read in rows. */
function fill(tiles: readonly Tile[], tops: readonly number[], gap: number): Seats {
  const columns: Seat[][] = tops.map(() => []);
  const ends = [...tops];
  for (const t of tiles) {
    const c = ends.indexOf(Math.min(...ends));
    columns[c].push({ key: t.key, name: t.name, h: { v: t.h } });
    ends[c] += t.h + gap;
  }
  return { columns, tops: tops.map((v) => ({ v })) };
}

/**
 * Where a fleet's tiles sit. `tops`: where each column can start now. With no seats yet they fill
 * the columns in the order given; `again` (Fit), or on another number of columns, in the order they
 * read in now. Otherwise everyone keeps their seat: a new machine takes the seat of the one with its
 * name that left, else the one open the longest, else the end of the shortest column. A seat nobody
 * took in `HOLD_MS` goes to the last tile, so one card moves, not everything after the gap.
 */
export function seatTiles(was: Seats | null, tiles: readonly Tile[], tops: readonly number[], gap: number, now: number, again = false): Seats {
  if (!was) return fill(tiles, tops, gap);
  if (again || was.columns.length !== tops.length) {
    const at = new Map(readingOrder(was, gap).map((k, i) => [k, i]));
    return fill([...tiles].sort((a, b) => (at.get(a.key) ?? Infinity) - (at.get(b.key) ?? Infinity) || 0), tops, gap);
  }
  const here = new Map(tiles.map((t) => [t.key, t]));
  const starts = was.tops.map((t, c) => hold(t, tops[c], now, TOP_HOLD_MS));
  const columns: Seat[][] = was.columns.map((col) =>
    col.map((s) => {
      const t = here.get(s.key);
      return t ? { key: t.key, name: t.name, h: hold(s.h, t.h, now) } : { ...s, left: s.left ?? now };
    }),
  );
  const seated = new Set(columns.flat().map((s) => s.key));
  const open = () => columns.flatMap((col, c) => col.flatMap((s, i) => (s.left === undefined ? [] : [{ c, i, s, left: s.left }])));
  for (const t of tiles) {
    if (seated.has(t.key)) continue;
    const seats = open();
    const seat = seats.find((o) => o.s.name === t.name) ?? seats.sort((a, b) => a.left - b.left)[0];
    if (seat) columns[seat.c][seat.i] = { key: t.key, name: t.name, h: hold(seat.s.h, t.h, now) };
    else {
      const ends = bottoms(columns, starts, gap);
      columns[ends.indexOf(Math.min(...ends))].push({ key: t.key, name: t.name, h: { v: t.h } });
    }
  }
  // Seats open too long: the last tile (the lowest, the rightmost of equals) moves into each.
  for (;;) {
    const gone = open().find((o) => now - o.left >= HOLD_MS);
    if (!gone) break;
    const ends = bottoms(columns, starts, gap);
    // The lowest column with somebody at its end; an open seat at the end just goes.
    const last = columns.map((col, c) => ({ c, s: col.at(-1), end: ends[c] })).filter((x) => x.s && x.s.left === undefined).sort((a, b) => b.end - a.end || b.c - a.c)[0];
    const col = columns[gone.c];
    if (gone.i === col.length - 1 || !last) {
      col.splice(gone.i, 1);
      continue;
    }
    columns[last.c].pop();
    col[gone.i] = { ...last.s! };
  }
  return { columns, tops: starts };
}

/** `a` and `b` in each other's seats (a card dragged onto another): nobody else moves. */
export function swapSeats(seats: Seats, a: string, b: string): Seats {
  const of = (k: string) => seats.columns.flat().find((s) => s.key === k);
  const [x, y] = [of(a), of(b)];
  if (!x || !y || x === y) return seats;
  return { ...seats, columns: seats.columns.map((col) => col.map((s) => (s === x ? y : s === y ? x : s))) };
}

/** When something held is due to go (ms), if anything is. */
export function dueAt(held: Iterable<Held>, seats: Seats | null): number | null {
  let due = Infinity;
  const at = (since: number | undefined, ms = HOLD_MS) => since !== undefined && (due = Math.min(due, since + ms));
  for (const h of held) at(h.since);
  for (const h of seats?.tops ?? []) at(h.since, TOP_HOLD_MS);
  for (const s of seats?.columns.flat() ?? []) {
    at(s.h.since);
    at(s.left);
  }
  return due === Infinity ? null : due;
}

/** A shift this small (screen px) isn't worth moving the view for; a phone's zoom bar moving to the top (48) is. */
const SHIFT = 40;

/**
 * Whether the view (`goal`) still frames what's on the canvas (`r`, world) well enough to stay
 * where it is, given what Fit would make of it now (`next`): everything still shows and it would
 * hardly get bigger; or, framed from the top, Fit would land about where the view already is.
 */
export function stillFramed(goal: View, next: View & { all: boolean }, r: Rect, w: number, h: number): boolean {
  const zoom = next.k / goal.k;
  if (next.all) {
    const inside = r.x * goal.k + goal.x >= 8 && r.y * goal.k + goal.y >= 8 && (r.x + r.w) * goal.k + goal.x <= w - 8 && (r.y + r.h) * goal.k + goal.y <= h - 8;
    return inside && zoom < 1.2;
  }
  return Math.abs(zoom - 1) < 0.1 && Math.abs(next.x - goal.x) < SHIFT && Math.abs(next.y - goal.y) < SHIFT;
}
