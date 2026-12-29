/**
 * An owner's block picture, as GitHub's are: their name's hash as one solid figure on a five by
 * five grid, mirrored left to right, in one of ten colours. The same name gives the same picture
 * everywhere, in every size.
 */

const N = 5;
const HALF = 3;
/** Ten hues told apart at 14px, none of them orange. */
const HUES = [14, 98, 128, 155, 190, 225, 258, 292, 322, 350];

export interface Blocks {
  /** Whether each cell is filled, row by row. */
  cells: boolean[];
  hue: number;
}

/** FNV-1a, then mulberry32: small, deterministic, the same on the server and in the browser. */
export function random(seed: string): () => number {
  let h = 0x811c9dc5;
  for (let i = 0; i < seed.length; i++) h = Math.imul(h ^ seed.charCodeAt(i), 0x01000193);
  return () => {
    h = (h + 0x6d2b79f5) | 0;
    let t = Math.imul(h ^ (h >>> 15), 1 | h);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Whether the filled cells are one piece: a figure is remembered, scattered blocks aren't. */
function onePiece(cells: boolean[]): boolean {
  const first = cells.indexOf(true);
  const seen = new Set([first]);
  const todo = [first];
  for (let at = todo.pop(); at !== undefined; at = todo.pop()) {
    const x = at % N;
    for (const next of [x > 0 ? at - 1 : -1, x < N - 1 ? at + 1 : -1, at - N, at + N]) {
      if (!cells[next] || seen.has(next)) continue;
      seen.add(next);
      todo.push(next);
    }
  }
  return seen.size === cells.filter(Boolean).length;
}

/** Reads as a figure: neither sparse nor a full square, touching every side, in one piece. */
function reads(cells: boolean[]): boolean {
  const filled = cells.filter(Boolean).length;
  const rows = Array.from({ length: N }, (_, y) => cells.slice(y * N, (y + 1) * N));
  return filled >= 9 && filled <= 17 && rows[0].includes(true) && rows[N - 1].includes(true) && rows.some((r) => r[0]) && onePiece(cells);
}

/** The picture of `name`: the first figure its hash draws that reads as one (about one draw in sixteen does). */
export function blocksOf(name: string): Blocks {
  const next = random(name.toLowerCase());
  const hue = HUES[Math.floor(next() * HUES.length)];
  for (;;) {
    const cells = Array.from({ length: N }, () => {
      const half = Array.from({ length: HALF }, () => next() < 0.5);
      return [half[0], half[1], half[2], half[1], half[0]];
    }).flat();
    if (reads(cells)) return { cells, hue };
  }
}

/** The figure as one SVG path, a rectangle per run of cells, on a grid five units wide. */
export function blocksPath(cells: boolean[]): string {
  let d = "";
  for (let y = 0; y < N; y++) {
    for (let x = 0; x < N; x++) {
      if (!cells[y * N + x]) continue;
      const from = x;
      while (x + 1 < N && cells[y * N + x + 1]) x++;
      d += `M${from} ${y}h${x - from + 1}v1H${from}z`;
    }
  }
  return d;
}
