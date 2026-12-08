/**
 * The bot avatar's hexagon (docs/code/bots.md §10.1): pointy at the top and bottom, sides
 * vertical, as wide as a regular hexagon as tall as the box, its corners softened. A person is
 * round and an org a rounded square; this shape is a bot's alone, and its face is `bot-face.ts`. Geometry in pixels, so a 1px
 * hairline stays on the pixel grid at every size.
 */

const SQRT3_2 = Math.sqrt(3) / 2;

/** The hexagon's corners for a box `size` px tall, grown (or shrunk) so its sides sit `offset` px out. */
export function hexCorners(size: number, offset = 0): [number, number][] {
  const c = size / 2;
  // Circumradius: half the height. Growing every side's distance from the centre by `offset`
  // grows the radius by offset / cos(30°): the same gap all round.
  const r = c + offset / SQRT3_2;
  const w = r * SQRT3_2;
  return [
    [c, c - r],
    [c + w, c - r / 2],
    [c + w, c + r / 2],
    [c, c + r],
    [c - w, c + r / 2],
    [c - w, c - r / 2],
  ];
}

const f = (n: number) => Number(n.toFixed(3));

/**
 * The hexagon as an SVG path with each corner rounded by `round` px (a quadratic curve through the
 * corner, from and to points that far along its edges).
 */
export function hexPath(size: number, offset = 0, round = size * 0.085): string {
  const pts = hexCorners(size, offset);
  const n = pts.length;
  const along = (a: [number, number], b: [number, number], d: number): [number, number] => {
    const len = Math.hypot(b[0] - a[0], b[1] - a[1]);
    const t = Math.min(0.5, d / len);
    return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
  };
  let d = "";
  for (let i = 0; i < n; i++) {
    const p = pts[i];
    const from = along(p, pts[(i - 1 + n) % n], round);
    const to = along(p, pts[(i + 1) % n], round);
    d += `${i === 0 ? "M" : "L"}${f(from[0])} ${f(from[1])}Q${f(p[0])} ${f(p[1])} ${f(to[0])} ${f(to[1])}`;
  }
  return `${d}Z`;
}
