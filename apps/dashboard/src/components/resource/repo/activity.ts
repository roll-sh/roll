import { clockAt, dateAt } from "../trace";
import type { Pull } from "./data";
import type { Landing, Lane } from "./landings";
import { day, spans, type Span } from "./words";

/** One bar: a stretch of the window, by the calendar of whoever looks. */
export type Bar = {
  from: number;
  to: number;
  landed: Landing[];
  /** Seconds from opening a pull request to landing it, the middle one of those that landed. */
  took: number | null;
  /** Who landed something. */
  people: number;
  deploys: number;
  failed: number;
};

const middle = (all: number[]) => {
  if (!all.length) return null;
  const sorted = all.toSorted((a, b) => a - b);
  const half = sorted.length >> 1;
  return sorted.length % 2 ? sorted[half] : (sorted[half - 1] + sorted[half]) / 2;
};

/** Hours of a day, quarters of the days of a week, days of a month. The first and the last can be cut by the window. */
function cuts(from: number, end: number, span: Span) {
  const hours = span === "24h" ? 1 : span === "7d" ? 6 : 24;
  const at = new Date(from * 1000);
  at.setHours(Math.floor(at.getHours() / hours) * hours, 0, 0, 0);
  const found = [from];
  for (at.setHours(at.getHours() + hours); at.getTime() / 1000 < end; at.setHours(at.getHours() + hours)) found.push(at.getTime() / 1000);
  return [...found, end];
}

/** What happened in a window, a bar at a time, and the whole of it. */
export function activityOf({ landings, pulls, lanes, span, end }: { landings: readonly Landing[]; pulls: readonly Pull[]; lanes: readonly Lane[]; span: Span; end: number }) {
  const from = end - spans[span];
  const opened = new Map(pulls.map((p) => [p.id, p.created_at]));
  const sum = (from: number, to: number): Bar => {
    const inside = (at: number) => at > from && at <= to;
    const landed = landings.filter((l) => inside(l.at));
    return {
      from,
      to,
      landed,
      took: middle(landed.flatMap((l) => (l.exact && l.pull && opened.has(l.pull.id) ? [Math.max(0, l.at - opened.get(l.pull.id)!)] : []))),
      people: new Set(landed.map((l) => l.who)).size,
      deploys: lanes.reduce((n, lane) => n + lane.runs.filter((r) => inside(r.from)).length, 0),
      failed: lanes.reduce((n, lane) => n + lane.failed.filter((f) => inside(f.at)).length, 0),
    };
  };
  const at = cuts(from, end, span);
  return { bars: at.slice(1).map((to, i) => sum(at[i], to)), whole: sum(from, end) };
}

/** Who landed how much of it, the most first. */
export function whoOf(landed: readonly Landing[]) {
  const by = new Map<string, { who: string; bot?: Landing["bot"]; landing: Landing; n: number }>();
  for (const l of landed) {
    const one = by.get(l.who);
    if (one) one.n++;
    else by.set(l.who, { who: l.who, bot: l.bot, landing: l, n: 1 });
  }
  return [...by.values()].sort((a, b) => b.n - a.n);
}

/** "Dec 24, 13:00 to 14:00", or the day where a bar is one. */
export const stretch = ({ from, to }: Pick<Bar, "from" | "to">, span: Span) => (span === "30d" ? dateAt(to - 1) : `${dateAt(from)}, ${clockAt(from)} to ${clockAt(to)}`);

/** Lines for an axis of time, which goes by minutes, hours and days and not by tens. */
export function timeCeiling(peak: number) {
  const steps = [4 * 60, 8 * 60, 20 * 60, 3600, 2 * 3600, 4 * 3600, 8 * 3600, 12 * 3600, day, 2 * day, 4 * day, 8 * day, 20 * day, 40 * day];
  return steps.find((s) => s >= peak) ?? Math.ceil(peak / (40 * day)) * 40 * day;
}
