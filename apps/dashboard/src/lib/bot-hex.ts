/** A bot's hexagon has two tips and vertical sides. Dimensions are in a 100 × 100 box. */
export type HexProfile = readonly [halfWidth: number, top: number, upperSide: number, lowerSide: number, bottom: number, round: number];

/** The regular hexagon, also used to crop uploaded pictures. */
export const REGULAR: HexProfile = [25 * Math.sqrt(3), 0, 25, 75, 100, 8.5];

/** Round each corner with a quadratic curve through it, stopping short of the next corner. */
export function hexPath(size: number, profile = REGULAR): string {
  const [w, top, upper, lower, bottom, round] = profile;
  const pts: [number, number][] = [[50, top], [50 + w, upper], [50 + w, lower], [50, bottom], [50 - w, lower], [50 - w, upper]];
  const f = (n: number) => Number(((n * size) / 100).toFixed(3));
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
