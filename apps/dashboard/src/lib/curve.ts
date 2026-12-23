/**
 * A smooth line through one value a step: a monotone cubic (Fritsch and Carlson's), so it never
 * goes past the values it joins (a day of nothing touches the floor, never under it).
 */

/** The slope at each value. */
function slopes(v: readonly number[]): number[] {
  const n = v.length;
  const d = v.slice(1).map((y, i) => y - v[i]);
  const at = (i: number) => {
    if (i === 0) return d[0] ?? 0;
    if (i === n - 1) return d[n - 2];
    const [a, b] = [d[i - 1], d[i]];
    // A peak or a flat stretch is level; elsewhere the harmonic mean, which can't overshoot.
    return a * b <= 0 ? 0 : (2 * a * b) / (a + b);
  };
  return v.map((_, i) => at(i));
}

const r = (n: number) => Math.round(n * 1000) / 1000;

/** The curve's pieces from step `from` to `to`, after a move or a line to the first (`back`: drawn right to left). */
function pieces(v: readonly number[], from: number, to: number, back = false): string {
  const m = slopes(v);
  const out: string[] = [];
  for (let i = from; i < to; i++) out.push(`C${r(i + 1 / 3)} ${r(v[i] + m[i] / 3)} ${r(i + 2 / 3)} ${r(v[i + 1] - m[i + 1] / 3)} ${i + 1} ${r(v[i + 1])}`);
  if (!back) return out.join("");
  const rev: string[] = [];
  for (let i = to - 1; i >= from; i--) rev.push(`C${r(i + 2 / 3)} ${r(v[i + 1] - m[i + 1] / 3)} ${r(i + 1 / 3)} ${r(v[i] + m[i] / 3)} ${i} ${r(v[i])}`);
  return rev.join("");
}

/** The line, x a step a value. */
export const linePath = (v: readonly number[], from = 0, to = v.length - 1) => `M${from} ${r(v[from])}${pieces(v, from, to)}`;

/** What's between two curves. */
export const bandPath = (upper: readonly number[], lower: readonly number[]) =>
  `${linePath(upper)}L${lower.length - 1} ${r(lower[lower.length - 1])}${pieces(lower, 0, lower.length - 1, true)}Z`;
