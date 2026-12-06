/**
 * An owner's dot portrait: their name's hash as a grid of dots mirrored left to right, each dot
 * one of three weights or a faint one. The same name gives the same face everywhere, in every
 * size: the grid is always drawn nine wide, and a smaller picture shows its middle.
 */

export interface PortraitDot {
  /** Centre and radius, in a box one unit wide. */
  x: number;
  y: number;
  r: number;
  opacity: number;
}

const FULL = 9;
/** Radius (as a share of the grid's step) and opacity, by weight. */
export const WEIGHTS: [number, number][] = [
  [0.09, 0.22],
  [0.09, 0.22],
  [0.2, 0.6],
  [0.3, 0.85],
  [0.38, 1],
];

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

/** The dots of `name`'s portrait on an `n`-wide grid (5, 7 or 9); `round` leaves out what a circle would cut. */
export function portraitDots(name: string, n: 5 | 7 | 9, round: boolean): PortraitDot[] {
  const next = random(name.toLowerCase());
  const half = (FULL + 1) / 2;
  const weights = Array.from({ length: FULL }, () => Array.from({ length: half }, () => Math.floor(next() * WEIGHTS.length)));
  const skip = (FULL - n) / 2;
  const step = 1 / (n + 1.4);
  const edge = (1 - step * (n - 1)) / 2;
  const dots: PortraitDot[] = [];
  for (let y = 0; y < n; y++) {
    for (let x = 0; x < n; x++) {
      const column = x + skip;
      const [r, opacity] = WEIGHTS[weights[y + skip][Math.min(column, FULL - 1 - column)]];
      const cx = edge + x * step;
      const cy = edge + y * step;
      if (round && Math.hypot(cx - 0.5, cy - 0.5) > 0.5 - step * 0.55) continue;
      dots.push({ x: cx, y: cy, r: r * step, opacity });
    }
  }
  return dots;
}
