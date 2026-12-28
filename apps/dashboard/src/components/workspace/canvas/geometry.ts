import type { CardKind } from "../../resource/page";

export type Point = { x: number; y: number };
/** Where each card's middle is, by its key. */
export type Positions = Record<string, Point>;
/** What uses something, and what it uses. */
export type Edge = readonly [string, string];
export type Graph = { nodes: readonly { id: string; kind: CardKind }[]; edges: readonly Edge[] };
export type Size = { w: number; h: number };
export type Sizes = (id: string) => Size;
/** The dots' own spacing: cards are whole steps of it, and stand on it. */
export const GRID = 28;
export const gap = { x: GRID * 5, y: GRID };
/** Under this size a card has room for its name, how it is and its number, and no more: not for what kind it is (canvas.css). */
export const SMALL = 0.5;
const distance = (a: Point, b: Point) => Math.abs(a.x - b.x) + Math.abs(a.y - b.y);

type Segment = [Point, Point];
function cross([a, b]: Segment, [c, d]: Segment) {
  const side = (p: Point, q: Point, r: Point) => Math.sign((q.x - p.x) * (r.y - p.y) - (q.y - p.y) * (r.x - p.x));
  return side(a, b, c) * side(a, b, d) < 0 && side(c, d, a) * side(c, d, b) < 0;
}
export const crossings = (all: Segment[]) => all.reduce((sum, s, i) => sum + all.slice(i + 1).filter((t) => cross(s, t)).length, 0);

/** What uses something stands in the column before it, and each column in the order that crosses the fewest lines. */
export function columnsOf({ nodes, edges }: Graph): string[][] {
  const rank = new Map(nodes.map((n) => [n.id, 0]));
  for (let pass = 0; pass < nodes.length; pass++) for (const [a, b] of edges) if (rank.get(b)! <= rank.get(a)!) rank.set(b, Math.min(nodes.length, rank.get(a)! + 1));
  const last = Math.max(0, ...rank.values());
  // Something that uses what's far to the right moves next to it, so its line passes no column.
  for (let pass = 0; pass <= last; pass++)
    for (const n of nodes) {
      const used = edges.filter((e) => e[0] === n.id).map((e) => rank.get(e[1])!);
      if (used.length) rank.set(n.id, Math.max(rank.get(n.id)!, Math.min(...used) - 1));
    }
  for (const n of nodes) if (last && n.kind !== "service" && n.kind !== "repo" && n.kind !== "ci" && !edges.some((e) => e.includes(n.id))) rank.set(n.id, last);
  let columns = Array.from({ length: last + 1 }, (_, level) => nodes.filter((n) => rank.get(n.id) === level).map((n) => n.id));

  const at = (order: string[][]) => new Map(order.flatMap((ids, x) => ids.map((id, i) => [id, { x, y: i - (ids.length - 1) / 2 }] as const)));
  const count = (order: string[][]) => {
    const p = at(order);
    return crossings(edges.map(([a, b]) => [p.get(a)!, p.get(b)!]));
  };
  let best = columns,
    fewest = count(columns);
  for (let sweep = 0; sweep < 8 && fewest; sweep++) {
    const p = at(columns);
    // By what each card is used by, then by what it uses, in turn.
    columns = columns.map((ids) => {
      const mean = (id: string) => {
        const others = edges.filter((e) => e[sweep % 2 ? 0 : 1] === id).map((e) => p.get(e[sweep % 2 ? 1 : 0])!.y);
        return others.length ? others.reduce((sum, y) => sum + y, 0) / others.length : p.get(id)!.y;
      };
      return ids.map((id) => ({ id, y: mean(id) })).sort((a, b) => a.y - b.y).map((c) => c.id);
    });
    const crossed = count(columns);
    if (crossed < fewest) [best, fewest] = [columns, crossed];
  }
  return best;
}

/** The cards one after the other: what uses something comes before it. */
export const inOrder = (graph: Graph) => columnsOf(graph).flat();

export function bounds(points: Positions, sizes: Sizes) {
  const all = Object.entries(points).map(([id, p]) => ({ ...p, ...sizes(id) }));
  if (!all.length) return { x: 0, y: 0, width: 0, height: 0 };
  const left = Math.min(...all.map((c) => c.x - c.w / 2)),
    right = Math.max(...all.map((c) => c.x + c.w / 2)),
    top = Math.min(...all.map((c) => c.y - c.h / 2)),
    bottom = Math.max(...all.map((c) => c.y + c.h / 2));
  return { x: (left + right) / 2, y: (top + bottom) / 2, width: right - left, height: bottom - top };
}

/** The free places in a column: above it, below it, and any gap that's large enough. */
export function places(x: number, size: Size, positions: Positions, sizes: Sizes): Point[] {
  const column = Object.entries(positions)
    .map(([id, p]) => ({ ...p, ...sizes(id) }))
    .filter((c) => Math.abs(c.x - x) < (c.w + size.w) / 2 + GRID)
    .sort((a, b) => a.y - b.y);
  if (!column.length) return [];
  const tops = [column[0].y - column[0].h / 2 - GRID - size.h, ...column.map((c) => c.y + c.h / 2 + GRID)];
  const free = (top: number) => column.every((c) => top >= c.y + c.h / 2 + GRID || top + size.h <= c.y - c.h / 2 - GRID);
  return tops.filter(free).map((top) => ({ x, y: top + size.h / 2 }));
}

/** The nearest free place on the grid, looked for in growing rings. */
export function vacant(target: Point, size: Size, positions: Positions, sizes: Sizes, except = ""): Point {
  const others = Object.entries(positions)
    .filter(([id]) => id !== except)
    .map(([id, p]) => ({ ...p, ...sizes(id) }));
  // In line with the cards that are there: the grid starts at the first one's corner.
  const first = others[0] ?? { x: target.x, y: target.y, ...size };
  const line = (v: number, span: number, from: number) => Math.round((v - span / 2 - from) / GRID) * GRID + from + span / 2;
  const start = { x: line(target.x, size.w, first.x - first.w / 2), y: line(target.y, size.h, first.y - first.h / 2) };
  const free = (a: Point) =>
    others.every((b) => Math.abs(a.x - b.x) >= (size.w + b.w) / 2 + GRID || Math.abs(a.y - b.y) >= (size.h + b.h) / 2 + GRID);
  for (let ring = 0; ring < 60; ring++) {
    let best: Point | undefined;
    for (let i = -ring; i <= ring; i++)
      for (let j = -ring; j <= ring; j++) {
        if (Math.max(Math.abs(i), Math.abs(j)) !== ring) continue;
        const at = { x: start.x + i * GRID, y: start.y + j * GRID };
        if (free(at) && (!best || distance(at, start) < distance(best, start))) best = at;
      }
    if (best) return best;
  }
  return target;
}

export function neighbor(positions: Positions, id: string, key: string) {
  const origin = positions[id];
  if (!origin) return Object.keys(positions)[0];
  const horizontal = key === "ArrowLeft" || key === "ArrowRight";
  const sign = key === "ArrowLeft" || key === "ArrowUp" ? -1 : 1;
  const options = Object.entries(positions)
    .map(([name, p]) => {
      const x = p.x - origin.x,
        y = p.y - origin.y;
      const ahead = sign * (horizontal ? x : y),
        across = Math.abs(horizontal ? y : x);
      return { name, score: ahead <= 0 ? Infinity : ahead + across * 1.65 };
    })
    .sort((a, b) => a.score - b.score);
  return Number.isFinite(options[0].score) ? options[0].name : id;
}
