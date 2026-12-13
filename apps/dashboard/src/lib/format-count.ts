/** A count as people read it: 9,999, 12.3k, 4.56M, 1.20B; "—" for none. A module of its own, so a
 *  page that shows a count doesn't load the product client it once lived in (`redis-api`). */
export function formatCount(n: number | null | undefined) {
  if (n == null) return "—";
  if (n < 10_000) return n.toLocaleString("en-US");
  if (n < 1e6) return `${(n / 1e3).toFixed(1)}k`;
  if (n < 1e9) return `${(n / 1e6).toFixed(n < 1e7 ? 2 : 1)}M`;
  return `${(n / 1e9).toFixed(2)}B`;
}
