/**
 * Tag names in version order, newest first (GitHub's tag list): a version's numbers by value
 * (`v1.10` after `v1.9`), a release after its pre-releases (`v1.0.0` after `v1.0.0-rc2`), build
 * metadata ignored; names that aren't versions after every version, in name order.
 */

const VERSION = /^v?(\d+(?:\.\d+)*)(?:-([0-9A-Za-z.-]+))?(?:\+[0-9A-Za-z.-]+)?$/i;
const NAMES = new Intl.Collator("en", { numeric: true, sensitivity: "base" });

/** Negative when `a` is newer (sorts first). */
export function newestVersionFirst(a: string, b: string): number {
  const x = VERSION.exec(a);
  const y = VERSION.exec(b);
  if (!x || !y) return x ? -1 : y ? 1 : NAMES.compare(a, b);
  const xs = x[1].split(".").map(Number);
  const ys = y[1].split(".").map(Number);
  for (let i = 0; i < Math.max(xs.length, ys.length); i++) {
    const d = (ys[i] ?? 0) - (xs[i] ?? 0);
    if (d) return d;
  }
  // The same numbers: the release first, then its pre-releases, newest first.
  if (!x[2] || !y[2]) return x[2] ? 1 : y[2] ? -1 : 0;
  return NAMES.compare(y[2], x[2]);
}
