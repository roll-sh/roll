/** A bot's hexagon has two tips and vertical sides. Dimensions are in a 100 × 100 box. */
export type HexProfile = readonly [halfWidth: number, top: number, upperSide: number, lowerSide: number, bottom: number, round: number];

/** The regular hexagon, also used to crop uploaded pictures. */
export const REGULAR: HexProfile = [25 * Math.sqrt(3), 0, 25, 75, 100, 8.5];

/**
 * Move each edge out by the same number of pixels, including on a head with a shallow top
 * and a steep chin. The intersection of a sloping edge and the centre line moves further
 * than the edge itself, by 1 / cos(angle). This keeps the gap to the status ring even.
 */
export function hexCorners(size: number, offset = 0, profile = REGULAR): [number, number][] {
  const [width, top, upper, lower, bottom] = profile;
  const unit = size / 100;
  const c = size / 2;
  const w = width * unit + offset;
  const up = (upper - top) / width;
  const down = (bottom - lower) / width;
  const y0 = top * unit - offset * Math.hypot(1, up);
  const y1 = y0 + w * up;
  const y3 = bottom * unit + offset * Math.hypot(1, down);
  const y2 = y3 - w * down;
  return [[c, y0], [c + w, y1], [c + w, y2], [c, y3], [c - w, y2], [c - w, y1]];
}

const f = (n: number) => Number(n.toFixed(3));

/** Round each corner with a quadratic curve through it, stopping short of the next corner. */
export function hexPath(size: number, offset = 0, profile = REGULAR): string {
  const pts = hexCorners(size, offset, profile);
  const round = (size * profile[5]) / 100 + Math.max(0, offset) * 0.5;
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
