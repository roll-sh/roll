import { bounds, columnsOf, GRID, SMALL, type Edge, type Graph, type Point, type Positions, type Sizes } from "./geometry";
import { linesOf } from "./lines";

/** What of the canvas the cards may take, at 100%. */
export type Room = { width: number; height: number };
const isApp = (kind: string) => kind === "service" || kind === "repo" || kind === "ci";

/** Whether two straight lines cross. */
function cross(ax: number, ay: number, bx: number, by: number, cx: number, cy: number, dx: number, dy: number) {
  if (Math.max(ax, bx) < Math.min(cx, dx) || Math.max(cx, dx) < Math.min(ax, bx) || Math.max(ay, by) < Math.min(cy, dy) || Math.max(cy, dy) < Math.min(ay, by)) return false;
  const c = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax),
    d = (bx - ax) * (dy - ay) - (by - ay) * (dx - ax);
  if (c * d >= 0) return false;
  return ((dx - cx) * (ay - cy) - (dy - cy) * (ax - cx)) * ((dx - cx) * (by - cy) - (dy - cy) * (bx - cx)) < 0;
}

/** Lines that cross, cards a line has to go round, and how long the lines are: as if each were straight. */
function tangle(at: Positions, edges: readonly Edge[], sizes: Sizes) {
  const cards = Object.keys(at).map((id) => ({ id, x: at[id].x, y: at[id].y, w: sizes(id).w / 2, h: sizes(id).h / 2 }));
  const by = new Map(cards.map((c) => [c.id, c]));
  const lines = edges.map(([a, z]) => {
    const [p, q] = [by.get(a)!, by.get(z)!];
    const way = Math.abs(p.x - q.x) >= p.w + q.w ? Math.sign(q.x - p.x) : 0;
    return { p, q, ax: p.x + way * p.w, ay: p.y, bx: q.x - way * q.w, by: q.y };
  });
  let crossing = 0,
    through = 0,
    long = 0;
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    long += Math.abs(l.p.x - l.q.x) + Math.abs(l.p.y - l.q.y);
    for (let j = i + 1; j < lines.length; j++) if (cross(l.ax, l.ay, l.bx, l.by, lines[j].ax, lines[j].ay, lines[j].bx, lines[j].by)) crossing++;
    for (const c of cards) if (c !== l.p && c !== l.q && (cross(l.ax, l.ay, l.bx, l.by, c.x - c.w, c.y - c.h, c.x + c.w, c.y + c.h) || cross(l.ax, l.ay, l.bx, l.by, c.x - c.w, c.y + c.h, c.x + c.w, c.y - c.h))) through++;
  }
  return lines.length ? (crossing * 0.06 + through * 0.04) * fewer(edges) + long / 10_000 / lines.length : 0;
}
/** Of many lines some always cross: there one more says less. */
const fewer = (edges: readonly Edge[]) => Math.min(1, 24 / Math.max(1, edges.length));

/** How many lines cross as they're drawn. */
export function crossed(at: Positions, edges: readonly Edge[], sizes: Sizes) {
  const lines = linesOf(edges, at, sizes).map((l) => l.points);
  const meet = (a: Point[], b: Point[]) => a.some((p, i) => i > 0 && b.some((q, j) => j > 0 && cross(a[i - 1].x, a[i - 1].y, p.x, p.y, b[j - 1].x, b[j - 1].y, q.x, q.y)));
  const box = lines.map((points) => [Math.min(...points.map((p) => p.x)), Math.max(...points.map((p) => p.x)), Math.min(...points.map((p) => p.y)), Math.max(...points.map((p) => p.y))]);
  let sum = 0;
  for (let i = 0; i < lines.length; i++)
    for (let j = i + 1; j < lines.length; j++) if (box[i][0] < box[j][1] && box[j][0] < box[i][1] && box[i][2] < box[j][3] && box[j][2] < box[i][3] && meet(lines[i], lines[j])) sum++;
  return sum;
}

/** The columns next to each other, with room for the lines where some pass. */
function place(columns: string[][], edges: readonly Edge[], sizes: Sizes): Positions {
  const at: Positions = {};
  const column = new Map(columns.flatMap((ids, i) => ids.map((id) => [id, i] as const)));
  let x = 0;
  columns.forEach((ids, i) => {
    const w = Math.max(...ids.map((id) => sizes(id).w));
    if (i) {
      const passing = edges.filter(([a, b]) => Math.min(column.get(a)!, column.get(b)!) < i && Math.max(column.get(a)!, column.get(b)!) >= i);
      x += GRID * (!passing.length ? 2 : passing.some(([a]) => column.get(a) === i - 1) ? 5 : 3);
    }
    Object.assign(at, stack(ids, x + w / 2, sizes));
    x += w;
  });
  return at;
}
/** One column, its middle at the others'. */
function stack(ids: string[], x: number, sizes: Sizes): Positions {
  let y = -Math.round(ids.reduce((sum, id) => sum + sizes(id).h + GRID, -GRID) / 2 / GRID) * GRID;
  return Object.fromEntries(
    ids.map((id) => {
      const { h } = sizes(id);
      y += h + GRID;
      return [id, { x, y: y - GRID - h / 2 }];
    }),
  );
}

/** Ways to stand in columns of at most `rows`, what uses something to the left of it. */
function* shapes({ nodes, edges }: Graph): Generator<string[][]> {
  const joined = new Set(edges.flat());
  const linked = nodes.filter((n) => joined.has(n.id));
  const loose = (app: boolean) => nodes.filter((n) => !joined.has(n.id) && isApp(n.kind) === app).map((n) => n.id);
  const apps = new Set(nodes.filter((n) => isApp(n.kind)).map((n) => n.id));
  // An app that uses another stands left of it, or all the apps stand together.
  const down = edges.filter(([a, b]) => !apps.has(a) || !apps.has(b));
  const ways = !linked.length ? [[]] : [columnsOf({ nodes: linked, edges }), ...(down.length && down.length < edges.length ? [columnsOf({ nodes: linked, edges: down })] : [])];
  for (const ranks of ways)
    for (let rows = 1; rows <= nodes.length; rows++) {
      // Every second one a column further, so a line to it passes between two cards.
      const split = ranks.map((ids) => {
        const n = Math.ceil(ids.length / rows);
        return Array.from({ length: n }, (_, c) => ids.filter((_, i) => i % n === c));
      });
      const fill = (ids: string[], into: string[][]) => {
        for (const c of into) c.push(...ids.splice(0, Math.max(0, rows - c.length)));
        return Array.from({ length: Math.ceil(ids.length / rows) }, (_, i) => ids.slice(i * rows, (i + 1) * rows));
      };
      const left = fill(loose(true), split[0] ?? []);
      const right = fill(loose(false), split.length > 1 ? [...split.at(-1)!].reverse() : ranks.length ? [] : left);
      yield [...left, ...split.flat(), ...right];
    }
}

/** The same columns, each in the order that tangles least: two cards change places as long as it helps. */
function sorted(columns: string[][], edges: readonly Edge[], sizes: Sizes) {
  let at = place(columns, edges, sizes),
    least = tangle(at, edges, sizes);
  const joined = new Set(edges.flat());
  for (let round = 0, better = least > 0; better && round < 5; round++) {
    better = false;
    for (const ids of columns)
      for (let i = 0; i < ids.length; i++)
        for (const j of new Set([i + 1, i + 2, ids.length - 1])) {
          if (j <= i || j >= ids.length || (!joined.has(ids[i]) && !joined.has(ids[j]))) continue;
          [ids[i], ids[j]] = [ids[j], ids[i]];
          const next = { ...at, ...stack(ids, at[ids[i]].x, sizes) };
          const sum = tangle(next, edges, sizes);
          if (sum < least - 1e-9) [at, least, better] = [next, sum, true];
          else [ids[i], ids[j]] = [ids[j], ids[i]];
        }
  }
  return { at, tangled: least };
}

/** The columns the cards stand in now, more or less. */
function standing(now: Positions, sizes: Sizes) {
  const columns: string[][] = [];
  for (const id of Object.keys(now).sort((a, b) => now[a].x - now[b].x)) {
    const last = columns.at(-1);
    if (last && now[id].x - now[last[0]].x < sizes(id).w / 2) last.push(id);
    else columns.push([id]);
  }
  return columns.map((ids) => ids.sort((a, b) => now[a].y - now[b].y));
}

/**
 * Every card in a place of its own: apps on the left, what they use to their right, in as many
 * columns as show all of it largest with the fewest lines crossing. Columns somebody made that are as good stay, straightened.
 */
export function arrange(graph: Graph, sizes: Sizes, room: Room, now: Positions): Positions {
  const { edges } = graph;
  /** Small is bad, and too small to read much worse. */
  const small = (at: Positions) => {
    const b = bounds(at, sizes);
    const k = Math.min(1, room.width / b.width, room.height / b.height);
    return 1 - k + Math.max(0, Math.log2(SMALL / k));
  };
  const drawn = (at: Positions, sum: number) => ({ at, sum: sum + crossed(at, edges, sizes) * 0.05 * fewer(edges) });
  const best = [...shapes(graph)]
    .map((columns) => {
      const at = place(columns, edges, sizes);
      // Before its cards are in order, half of what's tangled says enough.
      return { columns, sum: small(at) + tangle(at, edges, sizes) / 2 };
    })
    .sort((a, b) => a.sum - b.sum)
    .slice(0, graph.nodes.length > 60 ? 2 : 4)
    .map(({ columns }) => {
      const { at, tangled } = sorted(columns, edges, sizes);
      return { at, sum: small(at) + tangled };
    })
    .sort((a, b) => a.sum - b.sum)
    .slice(0, 2)
    .map(({ at, sum }) => drawn(at, sum))
    .reduce((a, b) => (b.sum < a.sum ? b : a));
  const own = place(standing(now, sizes), edges, sizes);
  return drawn(own, small(own) + tangle(own, edges, sizes)).sum <= best.sum + 0.05 ? own : best.at;
}
