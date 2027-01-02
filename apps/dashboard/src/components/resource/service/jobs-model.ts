import { CRON_MACROS } from "@/lib/cron-text";
import type { CronRun, Environment, Job, RunStatus, Scheduled } from "@/lib/apps-api";

/** One time something ran and ended: a command somebody ran, one of a schedule's, or a cron service's own. */
export type Ran = Pick<CronRun, "id" | "deployment" | "status" | "exit_code" | "started_at" | "finished_at"> & Partial<Pick<CronRun, "attempt"> & Pick<Job, "command" | "tasks" | "retries" | "parallelism" | "actor">>;

const WENT: Record<RunStatus, string> = { running: "Running", succeeded: "Done", failed: "Failed", skipped: "Left out", timed_out: "Ran out of time", canceled: "Stopped" };
export const isBad = (r: Pick<Ran, "status">) => r.status === "failed" || r.status === "timed_out";
/** "Done", "Failed, exit 1". */
export const wentOf = (r: Pick<Ran, "status"> & { exit_code?: number | null }) => WENT[r.status] + (r.status === "failed" && r.exit_code != null ? `, exit ${r.exit_code}` : "");
export const toneOf = (r: Pick<Ran, "status"> | undefined) => (r && isBad(r) ? "failed" : r?.status === "running" ? "starting" : "idle");

export type State = NonNullable<Environment["schedules"]>[number];
export type Row = {
  name: string;
  /** As the service's settings have it. One that isn't there comes from the code, or was taken away and still runs. */
  set?: Scheduled;
  /** As the live deployment runs it. One that isn't there starts with the next deploy. */
  state?: State;
  /** Its runs, the newest first. An older server keeps no name with them: there it's what ran its command. */
  runs: readonly Job[];
};
/** Every schedule, as it's set and as it runs. What runs keeps its place when it's changed or taken away. */
export function rowsOf(set: readonly Scheduled[], states: readonly State[], jobs: readonly Job[]): Row[] {
  const of = (name: string, command: string | undefined) => jobs.filter((j) => (j.schedule ? j.schedule === name : !j.actor && !!command && j.command === command.trim()));
  return [
    ...states.map((state): Row => {
      const s = set.find((x) => x.name === state.name);
      return { name: state.name, set: s, state, runs: of(state.name, s ? s.command : jobs.find((j) => j.id === state.last?.job)?.command) };
    }),
    ...set.filter((s) => !states.some((x) => x.name === s.name)).map((s): Row => ({ name: s.name, set: s, runs: of(s.name, s.command) })),
  ];
}
/** The ones no schedule runs. */
export const byHand = (jobs: readonly Job[], rows: readonly Row[]) => jobs.filter((j) => !rows.some((r) => r.runs.includes(j)));

const FIVE = /^\S+(\s+\S+){4}$/;
const LONGEST = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
/** The numbers a part stands for, if it's written in numbers. */
function numbers(part: string, most: number) {
  const all = part.split(",").map((p) => {
    const m = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(p);
    if (!m) return;
    const from = m[1] === "*" ? 1 : +m[1];
    const to = m[2] ? +m[2] : m[1] === "*" || m[3] ? most : from;
    return Array.from({ length: most }, (_, i) => i + 1).filter((n) => n >= from && n <= to && (n - from) % +(m[3] ?? 1) === 0);
  });
  return all.every((a) => a) ? all.flatMap((a) => a!) : undefined;
}
/** Whether its months never have its days, as far as that shows here. */
export function neverComes(schedule: string) {
  const [, , day, month, week] = schedule.trim().split(/\s+/);
  if (week !== "*") return false;
  const [days, months] = [numbers(day, 31), numbers(month, 12)];
  return !!days?.length && !!months?.length && !months.some((m) => days.some((d) => d <= LONGEST[m - 1]));
}
/** What's wrong with how often it runs, as far as that shows here. */
export const wrongTimes = (v: string) =>
  /^@(yearly|annually|monthly|weekly|daily|midnight|hourly)$/.test(v) ? undefined : !FIVE.test(v) ? "Write it in five parts, as 0 9 * * 1, or as @daily" : neverComes(v) ? "No date is like that, so it would never run" : undefined;
/** Whether a moment is one of a schedule's. What's live may still run as it was set before. A part that isn't read here is taken to fit. */
export function fits(schedule: string, timeZone = "UTC", ms: number) {
  const parts = (CRON_MACROS[schedule] ?? schedule).trim().split(/\s+/);
  const said = Object.fromEntries(new Intl.DateTimeFormat("en-US", { timeZone, hourCycle: "h23", minute: "numeric", hour: "numeric", day: "numeric", month: "numeric", weekday: "short" }).formatToParts(ms).map((p) => [p.type, p.value]));
  const is = (part: string, n: number, first: number) =>
    part.split(",").some((p) => {
      const m = /^(\*|\d+)(?:-(\d+))?(?:\/(\d+))?$/.exec(p);
      if (!m) return true;
      const from = m[1] === "*" ? first : +m[1];
      const to = m[2] ? +m[2] : m[1] === "*" || m[3] ? Infinity : from;
      return n >= from && n <= to && (n - from) % +(m[3] ?? 1) === 0;
    });
  const weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"].indexOf(said.weekday);
  const [day, week] = [is(parts[2], +said.day, 1), is(parts[4], weekday, 0) || is(parts[4], weekday || 7, 0)];
  return is(parts[0], +said.minute, 0) && is(parts[1], +said.hour, 0) && is(parts[3], +said.month, 1) && (parts[2] === "*" || parts[4] === "*" ? day && week : day || week);
}
/** Whether what's live still runs as it was set before. An older server doesn't say, so there the next time due tells. */
export const asBefore = (set: Scheduled, live: State) =>
  live.schedule ? live.schedule !== set.schedule || (live.timezone ?? "UTC") !== (set.timezone ?? "UTC") : !!live.next_run_at && !fits(set.schedule, set.timezone, live.next_run_at);
export const wrongZone = (timeZone: string) => {
  try {
    new Intl.DateTimeFormat("en-US", { timeZone });
  } catch {
    return "Write it as Europe/Berlin";
  }
};
export const wrongName = (v: string, taken: readonly string[]) => (!/^[a-z0-9-]{1,32}$/.test(v) ? "A name has a to z, 0 to 9 and dashes" : taken.includes(v) ? "Another one is called that" : undefined);

/** A path of the app that's called, and not a program that lies at one. */
export const looksLikePath = (typed: string) => /^\/[^\s]*$/.test(typed.trim());
/** What a schedule is called until somebody says: the last word that says what it does. */
export function nameFrom(typed: string, taken: readonly string[]) {
  const words = typed.trim().replace(/\?.*$/, "").split(/[\s/]+/).filter((w) => /^[a-z]/i.test(w));
  const base = (words.at(-1) ?? "").replace(/\.\w+$/, "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 28) || "job";
  for (let i = 1; ; i++) {
    const name = i === 1 ? base : `${base}-${i}`;
    if (!taken.includes(name)) return name;
  }
}
