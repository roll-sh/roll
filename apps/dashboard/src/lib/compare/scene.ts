import { APP_HOUR, APPS_FREE_USD } from "../marketing";

/**
 * The sums behind a comparison page's picture: one made-up day (or month, or team) put to both
 * companies' own rules, theirs above the line and roll's below it. Nothing here is a measurement;
 * the rules and prices are the records' (`records.ts`).
 */

export const DAYS_A_MONTH = 365 / 12;

/** When something is on: always, until a while after the last visit, or only while it answers. */
export type Rule = { kind: "always" } | { kind: "sleeps"; after: number } | { kind: "moment" };

export interface DayPlan {
  /** What the company calls it. */
  name: string;
  rule: Rule;
  /** What the same day costs when every day of the month is like it. */
  money: (month: { visits: number; hours: number }) => string;
  /** What's worth knowing about it, in a line. */
  note: string;
}

export interface DayScene {
  kind: "day";
  /** What somebody does: visits, commands, searches, requests. */
  unit: string;
  /** How many of them one visit makes. */
  each: number;
  theirs: DayPlan[];
  ours: DayPlan;
  /** Whose plan answers, one after another, where that's what the page is about. */
  turns?: { name: string; colour: string }[];
}

export interface MonthScene {
  kind: "month";
  /** Dollars an hour, by who and what. */
  theirs: { name: string; hour: number; note: string }[];
  ours: { name: string; hour: number; note: string }[];
}

export interface TeamScene {
  kind: "team";
  unit: string;
  theirs: { name: string; free: number; each: number; note: string }[];
  ours: { note: string };
}

export type Scene = DayScene | MonthScene | TeamScene;

/** How many visits an hour of the day gets, against the busiest one. */
const BUSY = [0.1, 0.05, 0.03, 0.03, 0.04, 0.1, 0.25, 0.5, 0.75, 0.92, 1, 0.95, 0.85, 0.8, 0.82, 0.85, 0.8, 0.78, 0.82, 0.95, 0.98, 0.75, 0.45, 0.22];
const TOTAL = BUSY.reduce((a, b) => a + b);

/** The minutes of the day `count` visits come at: always the same ones, and more at ten than at three in the morning. */
export function visitsOf(count: number): number[] {
  // mulberry32: the same numbers every time, and unlike even steps they bunch up, as people do.
  let seed = 11;
  const next = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32;
  };
  return Array.from({ length: count }, () => {
    let at = next() * TOTAL;
    let hour = 0;
    while (at > BUSY[hour]!) at -= BUSY[hour++]!;
    return Math.floor((hour + at / BUSY[hour]!) * 60);
  }).sort((a, b) => a - b);
}

/** From which minute to which it's on. A visit itself counts as one minute. */
export function awakeOn(visits: number[], rule: Rule): [number, number][] {
  if (rule.kind === "always") return [[0, 1440]];
  const spans: [number, number][] = [];
  for (const at of visits) {
    const until = Math.min(1440, at + (rule.kind === "sleeps" ? rule.after : 1));
    const last = spans.at(-1);
    if (last && at <= last[1]) last[1] = until;
    else spans.push([at, until]);
  }
  return spans;
}

export const hoursOf = (spans: [number, number][]) => spans.reduce((sum, [from, to]) => sum + to - from, 0) / 60;
export const isOn = (spans: [number, number][], minute: number) => spans.some(([from, to]) => minute >= from && minute < to);

/** "24 hours", "5 h 40 min": how long it's on. */
export function saidHours(hours: number): string {
  if (hours > 23.9) return "24 hours";
  const minutes = Math.round(hours * 60);
  return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${String(minutes % 60).padStart(2, "0")}`;
}
export const saidTime = (minute: number) => `${String(Math.floor(minute / 60)).padStart(2, "0")}:${String(Math.floor(minute % 60)).padStart(2, "0")}`;

export const dollars = (usd: number) => (usd >= 100 ? `$${Math.round(usd).toLocaleString("en-US")}` : usd >= 10 && usd % 1 < 0.005 ? `$${Math.round(usd)}` : `$${usd.toFixed(2)}`);

/** What a month of an app costs on roll.sh today: nothing until the account's allowance is used, and then it waits for the next month. */
export function appMonth(hours: number): string {
  const day = APPS_FREE_USD / ((hours / DAYS_A_MONTH) * APP_HOUR);
  return day >= DAYS_A_MONTH ? "$0 a month" : `$0, paused after day ${Math.floor(day)}`;
}

/** Monthly visits by the slider's place, 0 to 100: a few a day at one end, one every few seconds at the other. */
export const visitsAt = (place: number) => Math.max(4, Math.round(4 * 1500 ** (place / 100)));
/** Where the slider starts: a small site, a few dozen visits a day. */
export const START_AT = 30;
