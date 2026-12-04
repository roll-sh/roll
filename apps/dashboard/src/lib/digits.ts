/**
 * `12345` → "12,345", as en-US writes it, without a formatter. The first `toLocaleString` with a
 * locale builds an Intl formatter and loads the locale's data, a cost every page paid at start
 * through the workspace's resource lines (spend from $1,000, object counts, search's counts).
 * Whole numbers; a fraction keeps up to three digits, as `toLocaleString` shows it (truncated, not
 * rounded: callers round first).
 */
export function groupDigits(n: number): string {
  const [whole, fraction] = String(n).split(".");
  const grouped = whole.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return fraction ? `${grouped}.${fraction.slice(0, 3)}` : grouped;
}
