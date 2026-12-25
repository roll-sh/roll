const lists = new Intl.ListFormat("en-GB");
/** "api, web and 3 more". */
export const few = (all: readonly string[], most = 3) => lists.format(all.length > most + 1 ? [...all.slice(0, most), `${all.length - most} more`] : all);
/** The same of what has more to it than its name. */
export function fewOf<T extends { name: string }>(all: readonly T[], most = 3): (string | T)[] {
  const shown = all.length > most + 1 ? all.slice(0, most) : all;
  let n = 0;
  return lists.formatToParts(shown === all ? all.map((a) => a.name) : [...shown.map((a) => a.name), `${all.length - most} more`]).map((p) => (p.type === "element" ? (shown[n++] ?? p.value) : p.value));
}
export const some = (n: number, one: string, many = one + "s") => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;
const from = new Intl.RelativeTimeFormat("en-US");
/** "in 45 hours", "3 days ago". Never more time than there is, but for the hour that makes seven days that just began still seven. */
export function near(ms: number): string {
  const minutes = Math.trunc((ms - Date.now()) / 60_000);
  if (Math.abs(minutes) < 90) return minutes ? from.format(minutes, "minute") : ms > Date.now() ? "in a moment" : "just now";
  const hours = Math.trunc(minutes / 60);
  return Math.abs(hours) < 49 ? from.format(hours, "hour") : from.format(Math.trunc((hours + (hours > 0 ? 1 : 0)) / 24), "day");
}
