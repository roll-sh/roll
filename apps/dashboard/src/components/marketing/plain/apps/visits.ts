import { APP_HOUR } from "@/lib/marketing";
import { HOURS_A_MONTH } from "@/lib/sandbox-sizes";

/** The week somebody draws: how many people are there at once, in steps of three hours from Monday at midnight. */
export const HOURS = 3;
export const SLOTS = (7 * 24) / HOURS;
export const DAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
/** One running app takes this many at once before roll starts another, and it starts three at most unless told otherwise. */
export const EACH = 50;
export const MOST = 3;
export const FULL = EACH * MOST;
/** Minutes an app waits for another visitor before it stops. */
const LINGERS = 10;

export const running = (people: number) => Math.min(MOST, Math.ceil(people / EACH));

/** What a month of that week costs, in dollars, with never fewer than `least` running. */
export function month(week: readonly number[], least = 0) {
  const hours = week.reduce((sum, people, i) => {
    const n = Math.max(least, running(people));
    const stops = n > least && week[(i + 1) % week.length] === 0;
    return sum + n * HOURS + (stops ? ((n - least) * LINGERS) / 60 : 0);
  }, 0);
  return (hours / (7 * 24)) * HOURS_A_MONTH * APP_HOUR;
}
export const dollars = (usd: number) => `$${usd.toFixed(2)}`;

const each = (of: (day: number, hour: number) => number) => Array.from({ length: SLOTS }, (_, i) => of(Math.floor((i * HOURS) / 24), (i * HOURS) % 24));

export const WEEKS: readonly { name: string; week: number[] }[] = [
  { name: "A gelato shop", week: each((d, h) => (h < 12 || h >= 21 ? 0 : [18, 34, 26][(h - 12) / 3] + (d >= 5 ? 14 : (d % 3) * 3))) },
  { name: "Office hours", week: each((d, h) => (d < 5 && h >= 9 && h < 18 ? 42 + ((d * 7 + h) % 5) * 4 : 0)) },
  { name: "One big day", week: each((d, h) => (d !== 3 ? 0 : h < 6 ? 0 : [20, 90, 145, 150, 120, 60][(h - 6) / 3])) },
  { name: "Always busy", week: each((d, h) => 70 + 55 * Math.sin(((h - 9) / 24) * 2 * Math.PI) + (d >= 5 ? 20 : 0)) },
];
