import { ORDERS } from "./orders";

/** The week the page goes back through: seven days up to a Thursday at 17:00, in minutes. */
export const WEEK = 7 * 24 * 60;
const FROM = Date.UTC(2026, 11, 24, 17);
/** Wednesday 14:32, when every order went. */
export const OOPS = 5 * 24 * 60 + 21 * 60 + 32;
/** What the shop had sold before the week, and since the table was emptied. */
const BEFORE = 3904;
export const SINCE = 62;

const at = (m: number) => new Date(FROM + m * 60_000);
const two = (n: number) => String(n).padStart(2, "0");
const DAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

export const day = (m: number) => DAYS[at(m).getUTCDay()];
export const clock = (m: number) => `${two(at(m).getUTCHours())}:${two(at(m).getUTCMinutes())}`;
export const moment = (m: number) => (m >= WEEK ? "Now" : `${day(m)} ${clock(m)}`);
/** The moment as `--at` takes it, and as the name roll gives what a restore put aside. */
export const rfc3339 = (m: number) => at(m).toISOString().replace(".000", "");
export const NOW_UNIX = (FROM + WEEK * 60_000) / 1000;

/** Each day's midnight, as a share of the week. */
export const MIDNIGHTS = Array.from({ length: 7 }, (_, i) => 7 * 60 + i * 24 * 60);

/** How busy the shop is at that time of day: nobody buys socks at night, most do after dinner. */
const busy = (m: number) => {
  const h = (m / 60 + 17) % 24;
  return h < 7 ? 0.04 : 0.35 + 0.65 * Math.exp(-(((h - 20) / 3) ** 2));
};

/** The minute each order of the week came in, up to the one at `OOPS`, and those after it. */
const spread = (n: number, from: number, to: number) => {
  const steps = Array.from({ length: Math.ceil((to - from) / 5) }, (_, i) => from + i * 5);
  const all = steps.reduce((sum, m) => sum + busy(m), 0);
  const out: number[] = [];
  let sum = 0;
  for (const m of steps) {
    sum += (busy(m) / all) * n;
    while (out.length < Math.round(sum) && out.length < n) out.push(m);
  }
  return out;
};
const early = spread(ORDERS - BEFORE, 0, OOPS);
const late = spread(SINCE, OOPS, WEEK - 5);

/** How many orders the table held at a minute of the week. */
export const held = (m: number) => (m < OOPS ? BEFORE + early.filter((t) => t <= m).length : late.filter((t) => t <= m).length);
