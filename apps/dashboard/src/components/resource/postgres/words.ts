import { money } from "../spend";
import { lasted } from "../trace";

/** "$4.18" in a column, where "less than $0.01" has no room. */
export const cents = (usd: number) => (usd > 0 && usd < 0.005 ? "<$0.01" : usd ? money(usd) : "$0");
/** "3h ago", from unix seconds. */
export function since(at: number) {
  const s = Date.now() / 1000 - at;
  return s < 60 ? "just now" : lasted(s).split(" ")[0] + " ago";
}
/** "7 days", "36 hours", from seconds. */
export function span(seconds: number) {
  const hours = Math.round(seconds / 3600);
  const [n, unit] = hours >= 48 || hours === 24 ? [Math.round(hours / 24), "day"] : [hours, "hour"];
  return `${n} ${unit}${n === 1 ? "" : "s"}`;
}
