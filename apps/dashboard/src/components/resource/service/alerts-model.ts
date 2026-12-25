import type { HeartbeatState, NotifyTarget, OpenAlert, Run, Silence, UptimeCheckState } from "@/lib/apps-api";
import type { Hours } from "./settings-parts";
import type { CheckSeen } from "./data";
import { span } from "./words";

/** What a silence can be about (docs/apps/http-api.md, `…/silences`). */
export const QUIETS = ["alert.errors", "alert.latency", "alert.memory", "alert.cpu", "alert.capacity", "alert.route", "alert.metric", "alert.log", "alert.slo", "alert.anomaly", "alert.csp", "check.down", "check.slow", "heartbeat.missed", "crash_loop", "deploy.failed", "cron.failed"] as const;

export type Day = { from: number; to: number; /** What was wrong in it, the newest first. */ all: OpenAlert[]; /** The part of it something was wrong, 0 to 1. */ part: number };
const lengthOf = (spans: readonly (readonly [number, number])[]) => {
  let [sum, end] = [0, -Infinity];
  for (const [a, b] of [...spans].sort((x, y) => x[0] - y[0])) {
    sum += Math.max(0, b - Math.max(a, end));
    end = Math.max(end, b);
  }
  return sum;
};
const during = (all: readonly OpenAlert[], from: number, to: number, now: number) => all.filter((a) => a.opened_at < to && (a.closed_at ?? now) >= from);
/** How long something was wrong, once where two things were at the same time. */
export const wrongFor = (all: readonly OpenAlert[], from: number, to: number, now: number) => lengthOf(during(all, from, to, now).map((a) => [Math.max(a.opened_at, from), Math.min(a.closed_at ?? now, to)] as const));
/** The last `count` days as whoever looks has them, today last. The ones before it was made aren't there. */
export function daysOf(all: readonly OpenAlert[], made: number, now: number, count = 30): Day[] {
  const today = new Date(now).setHours(0, 0, 0, 0);
  // Counted by date: a day is an hour shorter or longer twice a year.
  const start = (back: number) => new Date(today).setDate(new Date(today).getDate() - back);
  return Array.from({ length: count }, (_, i) => count - 1 - i).flatMap((back) => {
    const [from, end] = [start(back), start(back - 1)];
    if (end <= made) return [];
    const to = Math.min(end, now);
    return [{ from, to, all: during(all, from, end, now).sort((a, b) => b.opened_at - a.opened_at), part: wrongFor(all, from, to, now) / Math.max(1, to - from) }];
  });
}

const PERIODS: Record<number, string> = { 60: "minute", 3600: "hour", 86_400: "day", 604_800: "week" };
/** "every minute", "every 5 minutes", "every day". */
export function every(s: number): string {
  if (PERIODS[s]) return `every ${PERIODS[s]}`;
  const [unit, name] = s % 86_400 === 0 ? [86_400, "days"] : s % 3600 === 0 ? [3600, "hours"] : s % 60 === 0 ? [60, "minutes"] : [1, "seconds"];
  return `every ${s / unit} ${name}`;
}
const quoted = (s: string) => `"${s}"`;
/** What a check asks for, in a line. */
export function asksOf(c: CheckSeen): string {
  if (c.tcp) return `Connects to its port${c.contains ? ` and looks for ${quoted(c.contains)}` : ""}`;
  if (c.browser) return `Opens ${c.path} in a browser`;
  return `${c.method ?? "GET"} ${c.host ? c.host + c.path : c.path}`;
}
/** What else has to hold, that isn't changed here. */
export const alsoOf = (c: CheckSeen): string[] => [
  ...(c.headers?.length ? [`Sends ${c.headers.join(", ")}`] : []),
  ...(c.body ? ["Sends a body"] : []),
  ...(c.assert ?? []).map((a) => ("json" in a ? `${a.json} is ${JSON.stringify(a.equals)}` : "header" in a ? `The header ${a.header} has ${quoted(a.matches)}` : `The answer doesn't have ${quoted(a.not_contains)}`)),
  ...(c.budgets ? [`At most ${[c.budgets.lcp_ms && `${c.budgets.lcp_ms} ms to the largest picture or text`, c.budgets.ttfb_ms && `${c.budgets.ttfb_ms} ms to the first byte`, c.budgets.cls !== undefined && `${c.budgets.cls} of movement`, c.budgets.kb && `${c.budgets.kb} KB`, c.budgets.requests && `${c.budgets.requests} requests`].filter(Boolean).join(", ")}`] : []),
  ...(c.recover_after && c.recover_after > 1 ? [`Up again after ${c.recover_after} good answers in a row`] : []),
];

export type Stands = { tone?: "online" | "failed" | "starting"; says: string };
/** How a check stands. One bad answer isn't down yet: it's said, and nobody is told. */
export function standsOf(s: UptimeCheckState | undefined, now: number): Stands {
  if (!s || s.up === null || !s.last_at) return s?.failures ? { tone: "starting", says: "Failed once" } : { says: "Not asked yet" };
  if (s.up === false) return { tone: "failed", says: s.down_since ? `Down for ${span(now - s.down_since)}` : "Down" };
  if (s.failures) return { tone: "starting", says: s.failures === 1 ? "Failed just now" : `Failed ${s.failures} times` };
  const took = s.ms === null ? "Answers" : `${s.ms.toLocaleString("en-US")} ms`;
  if (s.slow) return { tone: "starting", says: `Slow, ${took}` };
  return { tone: "online", says: took };
}
export function beatOf(s: HeartbeatState | undefined, now: number): Stands {
  if (s?.missed) return { tone: "failed", says: s.last_ping_at ? `Silent for ${span(now - s.last_ping_at)}` : "Never came" };
  if (!s?.last_ping_at) return { says: "Waits for the first" };
  return { tone: "online", says: `${span(now - s.last_ping_at)} ago` };
}

const DAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const minuteOf = (at: string) => {
  const [day, time] = at.toLowerCase().split(" ");
  const [h, m] = time.split(":").map(Number);
  return DAYS.indexOf(day.slice(0, 3)) * 1440 + h * 60 + m;
};
/** Where a moment is in the week of a time zone, in minutes. */
function weekMinute(now: number, timezone = "UTC"): number {
  const parts = Object.fromEntries(new Intl.DateTimeFormat("en-US", { timeZone: timezone, weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).formatToParts(now).map((p) => [p.type, p.value]));
  return minuteOf(`${parts.weekday} ${parts.hour}:${parts.minute}`);
}
const within = (at: number, { from, to }: Hours) => {
  const [a, b] = [minuteOf(from), minuteOf(to)];
  return a <= b ? at >= a && at < b : at >= a || at < b;
};
/** Whether nobody is told because of it right now. */
export const isOn = (s: Silence, now: number) => s.until > now && (!s.every || s.every.windows.some((w) => within(weekMinute(now, s.every!.timezone), w)));

/** Who hears that something is wrong here: a place that's told of it, for this app, in this environment. */
export const hears = (t: NotifyTarget, app: string, env: { name: string; ephemeral: boolean }) =>
  (!t.services.length || t.services.includes(app)) && (!t.environments.length || t.environments.includes(env.name)) && (!env.ephemeral || t.previews) && t.events.some((e) => (QUIETS as readonly string[]).includes(e));

type Alerts = NonNullable<Run["alerts"]>;
export const USUAL: Alerts = { memory_pct: 90, error_pct: 5, p95_ms: 0, capacity_pct: 10, log_count: 10, cpu_pct: 0 };
/** How near it came in the time that's shown, the highest there was. Undefined where nothing was measured. */
export function mostOf(of: readonly (number | null)[] | undefined, by?: readonly (number | null)[]): number | undefined {
  let most: number | undefined;
  of?.forEach((v, i) => {
    if (v === null || (by && !by[i])) return;
    const n = by ? (v / by[i]!) * 100 : v;
    if (most === undefined || n > most) most = n;
  });
  return most;
}
/** The same for a share of requests: twenty in five minutes is the least the server judges. */
export const mostFailed = (errors: readonly (number | null)[] | undefined, requests: readonly (number | null)[] | undefined, step_s: number) => mostOf(errors, requests?.map((r) => (r !== null && r * step_s >= Math.max(20, (20 * step_s) / 300) ? r : null)));

const METRIC = /^[A-Za-z_:][\w:.-]{0,199}$/;
/** What's wrong with the name of one of its own numbers. */
export const wrongMetric = (name: string) => (METRIC.test(name) ? undefined : "The name as the app sends it, such as queue_depth");
export const NAME = /^[a-z0-9-]{1,32}$/;
/** A name nobody typed: `api-health` of `/api/health`, and then `api-health-2`. */
export function nameFor(path: string, taken: readonly string[]): string {
  const base = path.toLowerCase().replace(/[?#].*$/, "").replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 28) || "home";
  for (let i = 1; ; i++) {
    const name = i === 1 ? base : `${base}-${i}`;
    if (!taken.includes(name)) return name;
  }
}
/** How long it stays quiet, in minutes. 0 is every week. */
export const FOR = [
  [30, "30 minutes"],
  [120, "2 hours"],
  [480, "8 hours"],
  [1440, "1 day"],
  [10_080, "1 week"],
  [0, "Every week"],
] as const;
