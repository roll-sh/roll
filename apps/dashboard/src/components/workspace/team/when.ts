import { dayOf, stamp } from "../../resource/service/words";

const clock = (ms: number) => stamp(ms).split(", ").at(-1)!;
/** That hour, so many days on. */
export const at = (days: number, hour: number, from: number) => {
  const d = new Date(from);
  d.setDate(d.getDate() + days);
  d.setHours(hour, 0, 0, 0);
  return +d;
};
/** "18:00", "tomorrow, 09:00", "Monday, 09:00". */
export function whenOf(ms: number, now = Date.now()) {
  if (dayOf(ms) === dayOf(now)) return clock(ms);
  if (dayOf(ms) === dayOf(at(1, 12, now))) return `tomorrow, ${clock(ms)}`;
  return ms > now && ms < at(7, 0, now) ? `${new Intl.DateTimeFormat("en-US", { weekday: "long" }).format(ms)}, ${clock(ms)}` : stamp(ms);
}
