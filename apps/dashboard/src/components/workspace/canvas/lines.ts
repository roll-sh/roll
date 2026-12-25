import { GRID, type Edge, type Point, type Positions, type Sizes } from "./geometry";
import { rounded, route, sampled, type Box, type Stretch } from "./route";

/** One connection, drawn by itself: from its own point on what uses to its own point on what's used. */
export type Line = {
  key: string;
  edge: Edge;
  d: string;
  from: Point;
  to: Point;
  /** Which way it runs into the card it ends at. */
  heading: Point;
  /** Points along it, close together. */
  points: Point[];
};
export const keyOf = ([a, b]: Edge) => a + " " + b;
type Side = "left" | "right" | "top" | "bottom";
const opposite = { left: "right", right: "left", top: "bottom", bottom: "top" } as const;
const out: Record<Side, Point> = { left: { x: -1, y: 0 }, right: { x: 1, y: 0 }, top: { x: 0, y: -1 }, bottom: { x: 0, y: 1 } };
const edgeOf = (c: Box, side: Side) => ({ x: c.x + (out[side].x * c.w) / 2, y: c.y + (out[side].y * c.h) / 2 });

/** The curve between two points, and points along it. */
function curve(from: Point, p: Point, to: Point, q: Point, bow = 44) {
  const reach = p.x === q.x && p.y === q.y ? bow : (Math.abs(p.x ? to.x - from.x : to.y - from.y) || 1) * 0.55;
  const c = { x: from.x + p.x * reach, y: from.y + p.y * reach },
    e = { x: to.x + q.x * reach, y: to.y + q.y * reach };
  const points = Array.from({ length: 41 }, (_, j) => {
    const t = j / 40,
      r = 1 - t;
    const mix = (k: "x" | "y") => r ** 3 * from[k] + 3 * r * r * t * c[k] + 3 * r * t * t * e[k] + t ** 3 * to[k];
    return { x: mix("x"), y: mix("y") };
  });
  return { d: `M${from.x},${from.y}C${c.x},${c.y} ${e.x},${e.y} ${to.x},${to.y}`, points };
}

/**
 * Every connection's line. It goes straight across when nothing is in the way and round the cards
 * when something is. While cards are `moving`, the lines that move with them are only curves
 * and the rest stay as they were in `last`. No end lands on one of the lines `beside` them.
 */
export function linesOf(edges: readonly Edge[], positions: Positions, sizes: Sizes, moving: readonly string[] = [], last: Line[] = [], beside: Line[] = []): Line[] {
  const all: Box[] = Object.keys(positions).map((id) => ({ id, ...positions[id], ...sizes(id) }));
  const boxes = new Map(all.map((c) => [c.id, c]));
  const clear = (points: Point[], edge: Edge) =>
    all.every((c) => {
      const room = edge.includes(c.id) ? -3 : GRID / 2;
      return points.every((p) => Math.abs(p.x - c.x) >= c.w / 2 + room || Math.abs(p.y - c.y) >= c.h / 2 + room);
    });
  const plans = edges
    .filter(([a, b]) => boxes.has(a) && boxes.has(b))
    .map((edge) => {
      const a = boxes.get(edge[0])!,
        b = boxes.get(edge[1])!;
      const above = Math.abs(a.x - b.x) < (a.w + b.w) / 2;
      const usual: Side = above ? (b.y > a.y ? "bottom" : "top") : b.x > a.x ? "right" : "left";
      const plan = { edge, a, b, side: usual, enters: opposite[usual] as Side };
      if (moving.length) return plan;
      const straight = ([side, enters]: Side[]) => clear(curve(edgeOf(a, side), out[side], edgeOf(b, enters), out[enters]).points, edge);
      if (straight([usual, opposite[usual]])) return plan;
      const around = ([["right", "right"], ["left", "left"]] as Side[][]).find((sides) => above && straight(sides));
      if (around) return { ...plan, side: around[0], enters: around[1] };
      const length = (way?: Point[]) => way?.reduce((sum, p, i) => sum + (i ? Math.hypot(p.x - way[i - 1].x, p.y - way[i - 1].y) + 60 : 0), 0) ?? Infinity;
      const ways = (["right", "left"] as const)
        .flatMap((side) => (["left", "right"] as const).map((enters) => ({ side, enters, cost: length(route(edgeOf(a, side), out[side], edgeOf(b, enters), out[enters], all, [])) })))
        .sort((u, v) => u.cost - v.cost);
      return ways[0].cost < Infinity ? { ...plan, side: ways[0].side, enters: ways[0].enters } : plan;
    });

  // Every line's end gets a point of its own, in the order of what it leads to, so a card's lines don't cross.
  const ports = new Map<string, { plan: number; end: 0 | 1; order: number }[]>();
  plans.forEach(({ edge, a, b, side, enters }, plan) => {
    const across = side === "top" || side === "bottom";
    for (const [end, id, at, other] of [
      [0, edge[0], side, b],
      [1, edge[1], enters, a],
    ] as const) {
      const key = id + ":" + at;
      ports.set(key, [...(ports.get(key) ?? []), { plan, end, order: across ? other.x : other.y }]);
    }
  });
  const points = plans.map(() => [] as Point[]);
  for (const list of ports.values()) {
    list.sort((p, q) => p.order - q.order);
    list.forEach(({ plan, end }, i) => {
      const { a, b, side, enters } = plans[plan];
      const card = end ? b : a,
        at = end ? enters : side;
      const length = out[at].x ? card.h : card.w;
      const step = Math.min(24, (length - 48) / list.length);
      const shift = (i - (list.length - 1) / 2) * step;
      const { x, y } = edgeOf(card, at);
      // Into a card beside its logo, so the arrow points at what it is.
      // Between two cards one over the other, straight down where they overlap.
      const middle = (Math.max(a.x - a.w / 2, b.x - b.w / 2) + Math.min(a.x + a.w / 2, b.x + b.w / 2)) / 2;
      const p = out[at].y ? { x: middle + shift, y } : { x, y: end ? card.y - card.h / 2 + 31 + i * step : y + shift };
      while (p.y < card.y + card.h / 2 - 12 && beside.some((l) => [l.from, l.to].some((o) => Math.abs(o.x - p.x) < 2 && Math.abs(o.y - p.y) < 12))) p.y += 12;
      points[plan][end] = p;
    });
  }

  const taken: Stretch[] = [];
  return plans.map(({ edge, side, enters }, i) => {
    const [from, to] = points[i];
    const p = out[side],
      q = out[enters];
    const key = keyOf(edge);
    const line = { key, edge, from, to, heading: { x: -q.x || 0, y: -q.y || 0 } };
    const kept = moving.length > 0 && !edge.some((id) => moving.includes(id)) && last.find((l) => l.key === key);
    if (kept) return kept;
    const direct = curve(from, p, to, q, 44 + 10 * (i % 4));
    if (moving.length || clear(direct.points, edge)) return { ...line, ...direct };
    const way = route(from, p, to, q, all, taken);
    if (!way) return { ...line, ...direct };
    way.forEach((c, j) => j && taken.push([way[j - 1], c]));
    return { ...line, d: rounded(way), points: sampled(way) };
  });
}

/** A small head where a line meets what's used. */
export function arrow({ to, heading: h }: Line) {
  const back = { x: to.x - h.x * 6, y: to.y - h.y * 6 };
  return `M${back.x + h.y * 4},${back.y + h.x * 4}L${to.x - h.x},${to.y - h.y}L${back.x - h.y * 4},${back.y - h.x * 4}`;
}

export type Label = { line: Line; text: string; x: number; y: number; w: number; h: number };
const labelHeight = 18;
/**
 * Each line's variable, in the gap over or under the card it leads to (or comes from, for the card
 * asked about): never on a card, on another label or on a line that isn't its own. `k`: how near the
 * canvas is, so the text is as large on the screen; from too far away the gaps can't hold it.
 */
export function labelsOf(shown: { line: Line; text: string; card: string }[], lines: Line[], positions: Positions, sizes: Sizes, k: number): Label[] {
  const grow = 1 / Math.min(1, k);
  const h = labelHeight * grow;
  if (h > GRID + 1) return [];
  const placed: Label[] = [];
  for (const { line, text, card } of shown) {
    const c = { ...positions[card], ...sizes(card) };
    const w = (text.length * 6.05 + 14) * grow;
    const over = c.y - c.h / 2 - GRID / 2,
      under = c.y + c.h / 2 + GRID / 2;
    // On the side the line is on.
    const source = card === line.edge[0];
    const left = c.x - c.w / 2 + w / 2,
      right = c.x + c.w / 2 - w / 2;
    const [near, far] = source === line.heading.x >= 0 ? [right, left] : [left, right];
    const spots = [near, far, (left + right) / 2].flatMap((x) => [{ x, y: over }, { x, y: under }]);
    const hits = ({ x, y }: Point) =>
      lines.filter((l) => l !== line && l.points.some((p) => Math.abs(p.x - x) < w / 2 + 5 && Math.abs(p.y - y) < h / 2 + 4)).length +
      placed.filter((o) => Math.abs(o.x - x) < (o.w + w) / 2 + 4 && Math.abs(o.y - y) < h + 4).length +
      Object.entries(positions).filter(([id, p]) => Math.abs(p.x - x) < (sizes(id).w + w) / 2 - 1 && Math.abs(p.y - y) < (sizes(id).h + h) / 2 - 1).length;
    const at = spots.map((s, i) => ({ ...s, cost: hits(s) * 10 + i })).sort((a, b) => a.cost - b.cost)[0];
    placed.push({ line, text, x: at.x, y: at.y, w, h });
  }
  return placed;
}
