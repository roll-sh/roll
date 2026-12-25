import { blockerCopy } from "@/lib/queue-blockers";
import { clockAt, dateAt } from "../trace";
import type { Pull } from "./data";

export { why as whyOf } from "../why";

export const day = 86_400;
export const spans = { "24h": day, "7d": 7 * day, "30d": 30 * day };
export type Span = keyof typeof spans;
export const lasting: Record<Span, string> = { "24h": "24 hours", "7d": "7 days", "30d": "30 days" };

/** The time today, and the day with it before that. */
export const when = (at: number, now: number) => (dateAt(at) === dateAt(now) ? clockAt(at) : `${dateAt(at)}, ${clockAt(at)}`);

/** "web, api and worker". */
export const listed = (all: readonly string[]) => (all.length > 1 ? `${all.slice(0, -1).join(", ")} and ${all.at(-1)}` : (all[0] ?? ""));

/** What's wrong in a file as the server's TOML reader says it: which line, what's there, and why. */
export function tomlWrong(error: string): { line?: number; code?: string; why: string } {
  const why = error.split("\n").at(-1)!.replace(/, expected struct \w+/, ". It has to be a section of its own").replace(/^./, (c) => c.toUpperCase());
  const line = Number(error.match(/ at line (\d+)/)?.[1]) || undefined;
  return { line, code: error.match(/^\d+ \| (.*)$/m)?.[1], why: why + (/[.!?]$/.test(why) ? "" : ".") };
}

/** Round hours or days between two times, and where they stand. */
export function ticksOf(from: number, to: number, span: Span): { at: number; says: string }[] {
  const start = new Date(from * 1000);
  const step = span === "24h" ? 4 : span === "7d" ? 24 : 24 * 5;
  start.setHours(span === "24h" ? Math.ceil((start.getHours() + 1) / 4) * 4 : 24, 0, 0, 0);
  const ticks = [];
  // By the calendar and not by seconds: a day can have 23 or 25 hours.
  for (; start.getTime() / 1000 < to - (to - from) * 0.065; start.setHours(start.getHours() + step)) {
    const at = start.getTime() / 1000;
    ticks.push({ at, says: span === "24h" ? clockAt(at) : dateAt(at) });
  }
  return ticks;
}

export type Standing = { says: string; tone?: "bad" | "busy" | "good"; can?: "land" | "review" | "unqueue" };
const nth = (n: number) => (n === 1 ? "Next in the queue" : `${n}${["th", "st", "nd", "rd"][n % 100 > 10 && n % 100 < 14 ? 0 : n % 10] ?? "th"} in the queue`);
/** Where an open pull request stands and what somebody can do about it, the first thing in its way first. `asked`: whether for a review of whoever looks, nothing where that isn't known. */
export function standingOf(c: Pull, asked: boolean | undefined, main: string): Standing {
  if (c.state === "queued") return { says: c.queue?.batch ? "Being tested to land" : c.queue?.position ? nth(c.queue.position) : "In the queue", tone: "busy", can: "unqueue" };
  if (c.state === "conflict" || c.conflict) return { says: `Conflicts with ${main}`, tone: "bad" };
  if (asked) return { says: "Asks for your review", can: "review" };
  if (c.draft) return { says: "Draft" };
  const failed = c.checks.find((k) => k.status === "failure");
  if (failed) return { says: `${failed.name} fails`, tone: "bad" };
  if (c.checks.some((k) => k.status === "running" || k.status === "queued")) return { says: c.auto_land ? "Lands once its checks pass" : "Checks are running", tone: "busy" };
  const first = c.blockers?.[0];
  if (first) return { says: blockerCopy(first).title };
  return { says: "Ready to land", tone: "good", can: asked === undefined ? undefined : "land" };
}
