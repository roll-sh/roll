import { CARD_W } from "@/lib/workspace-resources";
import { GRID, gap, vacant, type Point, type Positions, type Size, type Sizes } from "./geometry";

/**
 * The workspace keeps a card's top left corner, on a canvas whose cards are `CARD_W` wide. They're drawn
 * this much larger, and so is the space between them: what somebody arranged keeps its shape.
 */
export const SCALE = 1.25;
const half = (CARD_W * SCALE) / 2;
export const drawnAt = (corner: Point, { h }: Size): Point => ({ x: corner.x * SCALE + half, y: corner.y * SCALE + h / 2 });
/** To a tenth: a step of the canvas's grid is 22.4 there. */
const tenth = (n: number) => Math.round(n * 10) / 10;
export const keptAs = (middle: Point, { h }: Size): Point => ({ x: tenth((middle.x - half) / SCALE), y: tenth((middle.y - h / 2) / SCALE) });

/** Where this person looks, in this browser only. */
export type View = Point & { k: number };
const key = (project: string) => `roll.canvas.${project}.view`;
export function viewOf(project: string): View | null {
  try {
    return JSON.parse(localStorage.getItem(key(project)) ?? "null") as View | null;
  } catch {
    return null;
  }
}
export function keepView(project: string, view: View | null) {
  try {
    if (view) localStorage.setItem(key(project), JSON.stringify(view));
    else localStorage.removeItem(key(project));
  } catch {
    // A private window keeps nothing: the canvas works, and starts over next time.
  }
}

export type Guide = [Point, Point];
const pull = 9;
/**
 * A dragged card (or several, as one) let go of the pointer a little where it lines up with a
 * neighbour: an edge with an edge, or the usual space between two cards.
 */
export function snap(ids: string[], from: Positions, by: Point, positions: Positions, sizes: Sizes, k: number): { by: Point; guides: Guide[] } {
  const box = (at: Positions, id: string) => {
    const { w, h } = sizes(id);
    return { l: at[id].x - w / 2, r: at[id].x + w / 2, t: at[id].y - h / 2, b: at[id].y + h / 2 };
  };
  const mine = ids.map((id) => box(from, id)).reduce((a, b) => ({ l: Math.min(a.l, b.l), r: Math.max(a.r, b.r), t: Math.min(a.t, b.t), b: Math.max(a.b, b.b) }));
  const me = { l: mine.l + by.x, r: mine.r + by.x, t: mine.t + by.y, b: mine.b + by.y };
  const near = 2 * (gap.x + 2 * half);
  const others = Object.keys(positions)
    .filter((id) => !ids.includes(id))
    .map((id) => box(positions, id))
    .filter((o) => o.r > me.l - near && o.l < me.r + near && o.b > me.t - near && o.t < me.b + near);
  type Hit = { d: number; at: number; o: (typeof others)[number]; line: boolean };
  const best = (hits: Hit[]) => hits.filter((h) => Math.abs(h.d) < pull / k).sort((a, b) => Math.abs(a.d) - Math.abs(b.d))[0] as Hit | undefined;
  const x = best(others.flatMap((o) => [
    { d: o.l - me.l, at: o.l, o, line: true },
    { d: o.r - me.r, at: o.r, o, line: true },
    { d: o.r + gap.x - me.l, at: 0, o, line: false },
    { d: o.l - gap.x - me.r, at: 0, o, line: false },
  ]));
  const y = best(others.flatMap((o) => [
    { d: o.t - me.t, at: o.t, o, line: true },
    { d: o.b - me.b, at: o.b, o, line: true },
    ...(o.l < me.r && o.r > me.l ? [{ d: o.b + GRID - me.t, at: 0, o, line: false }, { d: o.t - GRID - me.b, at: 0, o, line: false }] : []),
  ]));
  const to = { x: by.x + (x?.d ?? 0), y: by.y + (y?.d ?? 0) };
  const now = { l: mine.l + to.x, r: mine.r + to.x, t: mine.t + to.y, b: mine.b + to.y };
  const guides: Guide[] = [];
  if (x?.line) guides.push([{ x: x.at, y: Math.min(now.t, x.o.t) }, { x: x.at, y: Math.max(now.b, x.o.b) }]);
  if (y?.line) guides.push([{ x: Math.min(now.l, y.o.l), y: y.at }, { x: Math.max(now.r, y.o.r), y: y.at }]);
  return { by: to, guides };
}

/** The cards let go of, as they stand to each other, at the nearest place on the grid where all of them fit. */
export function land(ids: string[], positions: Positions, sizes: Sizes): Positions {
  const rest = Object.fromEntries(Object.entries(positions).filter(([id]) => !ids.includes(id)));
  const [first] = ids;
  if (ids.length === 1) return { ...positions, [first]: vacant(positions[first], sizes(first), rest, sizes) };
  const others = Object.entries(rest).map(([id, p]) => ({ ...p, ...sizes(id) }));
  // The first one's nearest spot on the grid when nothing is in the way; the rest follow it.
  const lined = Object.keys(rest).length ? vacant(positions[first], sizes(first), { [Object.keys(rest)[0]]: Object.values(rest)[0] }, sizes) : positions[first];
  const by = { x: lined.x - positions[first].x, y: lined.y - positions[first].y };
  const fits = (dx: number, dy: number) =>
    ids.every((id) => {
      const p = positions[id],
        { w, h } = sizes(id);
      return others.every((o) => Math.abs(p.x + dx - o.x) >= (w + o.w) / 2 + GRID || Math.abs(p.y + dy - o.y) >= (h + o.h) / 2 + GRID);
    });
  for (let ring = 0; ring < 80; ring++) {
    let best: Point | undefined;
    for (let i = -ring; i <= ring; i++)
      for (let j = -ring; j <= ring; j++) {
        if (Math.max(Math.abs(i), Math.abs(j)) !== ring || !fits(by.x + i * GRID, by.y + j * GRID)) continue;
        if (!best || Math.hypot(i, j) < Math.hypot(best.x, best.y)) best = { x: i, y: j };
      }
    if (best) return { ...positions, ...Object.fromEntries(ids.map((id) => [id, { x: positions[id].x + by.x + best.x * GRID, y: positions[id].y + by.y + best.y * GRID }])) };
  }
  return positions;
}
