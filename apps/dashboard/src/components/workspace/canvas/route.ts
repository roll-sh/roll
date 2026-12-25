import { GRID, type Point, type Size } from "./geometry";

export type Box = Point & Size & { id: string };
export type Stretch = [Point, Point];

/** How far from a card a line may run. Halfway between two cards that are close, and further off where there's room. */
const lanes = [GRID / 2, GRID / 2 - 6, GRID / 2 + 6, GRID];
/** Nearer than this along a card, a line looks as if it were the card's. */
const clear = GRID - 1;
const turn = 60,
  shared = 500;
const [BLOCKED, BESIDE, TAKEN] = [1, 2, 4];
/** Where the first number over `v` is. */
function after(list: number[], v: number) {
  let [from, to] = [0, list.length];
  while (from < to) {
    const mid = (from + to) >> 1;
    if (list[mid] > v) to = mid;
    else from = mid + 1;
  }
  return from;
}

/** A way round the cards, along the gaps between them: few turns, and never on a stretch another line already took. */
export function route(from: Point, p: Point, to: Point, q: Point, cards: Box[], used: Stretch[]): Point[] | undefined {
  const start = { x: from.x + p.x * lanes[0], y: from.y + p.y * lanes[0] },
    end = { x: to.x + q.x * lanes[0], y: to.y + q.y * lanes[0] };
  const line = (values: number[]) => [...new Set(values.map(Math.round))].sort((a, b) => a - b);
  const xs = line([start.x, end.x, ...cards.flatMap((c) => lanes.flatMap((l) => [c.x - c.w / 2 - l, c.x + c.w / 2 + l]))]);
  const ys = line([start.y, end.y, ...cards.flatMap((c) => [lanes[0], lanes[1], lanes[3]].flatMap((l) => [c.y - c.h / 2 - l, c.y + c.h / 2 + l]))]);
  const at = (x: number, y: number, way: number) => (y * xs.length + x) * 2 + way;
  const near = (list: number[], v: number) => list.indexOf(Math.round(v));
  const first = [near(xs, start.x), near(ys, start.y)],
    last = [near(xs, end.x), near(ys, end.y)];

  // What each step along the grid runs into, marked once: a card, a card close beside it, a line that's there already.
  const marks = new Uint8Array(xs.length * ys.length * 2);
  const mark = (way: number, l: number, r: number, t: number, b: number, bit: number) => {
    const [i, j] = [after(xs, l), after(ys, t)];
    for (let y = way ? Math.max(0, j - 1) : j; y < ys.length - way && ys[y] < b; y++)
      for (let x = way ? i : Math.max(0, i - 1); x < xs.length - 1 + way && xs[x] < r; x++) marks[at(x, y, way)] |= bit;
  };
  for (const { x, y, w, h } of cards)
    for (const way of [0, 1]) {
      mark(way, x - w / 2 - 5, x + w / 2 + 5, y - h / 2 - 5, y + h / 2 + 5, BLOCKED);
      const [i, j] = way ? [clear, 0] : [0, clear];
      mark(way, x - w / 2 - i, x + w / 2 + i, y - h / 2 - j, y + h / 2 + j, BESIDE);
    }
  for (const [u, v] of used) {
    if (Math.abs(u.y - v.y) < 1) mark(0, Math.min(u.x, v.x), Math.max(u.x, v.x), u.y - 5, u.y + 5, TAKEN);
    if (Math.abs(u.x - v.x) < 1) mark(1, u.x - 5, u.x + 5, Math.min(u.y, v.y), Math.max(u.y, v.y), TAKEN);
  }

  const best = new Float64Array(xs.length * ys.length * 2).fill(Infinity);
  const back = new Int32Array(best.length).fill(-1);
  const open: [number, number][] = [];
  const push = (cost: number, key: number) => {
    let i = open.push([cost, key]) - 1;
    for (let up = (i - 1) >> 1; i && open[up][0] > open[i][0]; i = up, up = (i - 1) >> 1) [open[up], open[i]] = [open[i], open[up]];
  };
  const pop = () => {
    const top = open[0],
      end = open.pop()!;
    if (open.length) {
      open[0] = end;
      for (let i = 0; ; ) {
        const l = i * 2 + 1;
        let small = i;
        if (l < open.length && open[l][0] < open[small][0]) small = l;
        if (l + 1 < open.length && open[l + 1][0] < open[small][0]) small = l + 1;
        if (small === i) break;
        [open[small], open[i]] = [open[i], open[small]];
        i = small;
      }
    }
    return top;
  };
  const begin = at(first[0], first[1], p.x ? 0 : 1),
    goal = at(last[0], last[1], q.x ? 0 : 1);
  best[begin] = 0;
  push(0, begin);
  while (open.length) {
    const [cost, key] = pop();
    if (cost > best[key]) continue;
    if (key === goal) break;
    const way = key % 2,
      cell = key >> 1,
      x = cell % xs.length,
      y = (cell - x) / xs.length;
    const other = at(x, y, 1 - way);
    if (cost + turn < best[other]) {
      best[other] = cost + turn;
      back[other] = key;
      push(best[other], other);
    }
    for (const d of [-1, 1]) {
      const nx = way ? x : x + d,
        ny = way ? y + d : y;
      if (nx < 0 || ny < 0 || nx >= xs.length || ny >= ys.length) continue;
      const mark = marks[at(Math.min(x, nx), Math.min(y, ny), way)];
      const next = at(nx, ny, way);
      const far = way ? Math.abs(ys[ny] - ys[y]) : Math.abs(xs[nx] - xs[x]);
      if (mark & BLOCKED) continue;
      const sum = cost + far + (mark & TAKEN ? shared : 0) + (mark & BESIDE ? far * 0.6 : 0);
      if (sum >= best[next]) continue;
      best[next] = sum;
      back[next] = key;
      push(sum, next);
    }
  }
  if (best[goal] === Infinity) return;
  const way: Point[] = [to];
  for (let key = goal; key !== -1; key = back[key]) {
    const cell = key >> 1;
    way.push({ x: xs[cell % xs.length], y: ys[Math.floor(cell / xs.length)] });
  }
  way.push(from);
  // Only its corners.
  const steps = way.reverse().filter((c, i, all) => !i || Math.hypot(c.x - all[i - 1].x, c.y - all[i - 1].y) > 1);
  return steps.filter((c, i, all) => {
    const a = all[i - 1],
      b = all[i + 1];
    return !a || !b || Math.abs((c.x - a.x) * (b.y - c.y) - (c.y - a.y) * (b.x - c.x)) > 1;
  });
}

/** The way drawn with round corners. */
export function rounded(way: Point[]) {
  let d = `M${way[0].x},${way[0].y}`;
  for (let i = 1; i < way.length; i++) {
    const [a, c, b] = [way[i - 1], way[i], way[i + 1]];
    if (!b) return d + `L${c.x},${c.y}`;
    const before = Math.hypot(c.x - a.x, c.y - a.y),
      after = Math.hypot(b.x - c.x, b.y - c.y);
    const r = Math.min(14, before / 2, after / 2);
    d += `L${c.x + ((a.x - c.x) / before) * r},${c.y + ((a.y - c.y) / before) * r}Q${c.x},${c.y} ${c.x + ((b.x - c.x) / after) * r},${c.y + ((b.y - c.y) / after) * r}`;
  }
  return d;
}
/** Points along a way, close together. */
export const sampled = (way: Point[]) =>
  way.flatMap((a, i) => {
    const b = way[i + 1];
    if (!b) return [a];
    const n = Math.max(1, Math.ceil(Math.hypot(b.x - a.x, b.y - a.y) / 8));
    return Array.from({ length: n }, (_, j) => ({ x: a.x + ((b.x - a.x) * j) / n, y: a.y + ((b.y - a.y) * j) / n }));
  });
