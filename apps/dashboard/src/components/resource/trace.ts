import type { Series } from "./numbers";

/** How a reading's axis ends: at whole numbers, at round sizes in memory, at a size twice the one before (0.5, 1, 2), or at any round number. */
export type Scale = "whole" | "bytes" | "doubles";

const round = [1, 1.2, 1.6, 2, 2.4, 3.2, 4, 6, 8, 10];
/** A round number at or above the largest one, which four lines divide into round ones too. */
export function ceiling(peak: number, scale?: Scale): number {
  if (scale === "doubles") return 2 ** Math.max(-1, Math.ceil(Math.log2(peak || 0.5)));
  if (!(peak > 0)) return scale === "whole" ? 4 : scale === "bytes" ? 1024 : 1;
  if (scale === "bytes") {
    const unit = 1024 ** Math.floor(Math.log(peak) / Math.log(1024));
    const steps = [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024];
    return unit * steps.find((n) => n * unit >= peak)!;
  }
  const size = 10 ** Math.floor(Math.log10(peak));
  for (const k of [size, size * 10])
    for (const n of round) {
      const top = +(n * k).toPrecision(6);
      if (top >= peak && (scale !== "whole" || top % 4 === 0)) return top;
    }
  return peak;
}

type Values = readonly (number | null)[];
/**
 * The line and what's under it, 1000 wide and 100 high. A value stands for its whole step, and a step
 * without one is a gap: never a line down to zero, nor one across. With `going` the last step isn't
 * over, so the line ends before it: half a day isn't a fall.
 */
export function trace(all: Values, top: number, steps?: boolean, going?: boolean) {
  const values = going && all.length ? all.with(-1, null) : all;
  const at = (i: number) => ((i / values.length) * 1000).toFixed(1);
  const y = (v: number) => (100 - 100 * Math.min(1, Math.max(0, v / top))).toFixed(2);
  let line = "";
  let area = "";
  for (let i = 0; i < values.length; i++) {
    if (values[i] === null) continue;
    const start = i;
    let run = `M${at(i)} ${y(values[i]!)}`;
    for (; i < values.length && values[i] !== null; i++) run += steps ? `V${y(values[i]!)}H${at(i + 1)}` : `L${at(i + 0.5)} ${y(values[i]!)}`;
    if (!steps) run += `H${at(i)}`;
    line += run;
    area += `${run}V100H${at(start)}Z`;
  }
  return { line, area };
}

const days = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric", timeZone: "UTC" });
/** The day a step of a whole one stands for. Servers count days in UTC, wherever somebody reads it. */
export const dayOf = (s: number) => days.format(s * 1000);

/** A time nothing ran for another reason than sleep (unix seconds), as a crash. `to` left out: it still is. */
export type Rest = { from: number; to?: number; say: string; bad?: boolean };
/** Why nothing ran at a moment. The last one that covers it; nothing: it slept. */
export const restAt = (rests: readonly Rest[] | undefined, at: number) => rests?.findLast((r) => r.from <= at && at < (r.to ?? Infinity));

/** A stretch of the chart, as parts of its width. */
export type Band = { why: "asleep" | "unknown" | "before"; from: number; width: number; seconds: number; rest?: Rest };
/** When it slept or didn't run, when nobody knows, and when it wasn't there yet. It ends where the reason changes. */
export function bands({ awake, step_s, from: first = 0 }: Pick<Series, "awake" | "step_s"> & { from?: number }, since = 0, rests?: readonly Rest[]): Band[] {
  const found: Band[] = [];
  const at = (i: number): Pick<Band, "why" | "rest"> | null => {
    if (awake[i] === null) return { why: first + (i + 1) * step_s <= since ? "before" : "unknown" };
    return awake[i] === 0 ? { why: "asleep", rest: restAt(rests, first + (i + 0.5) * step_s) } : null;
  };
  for (let i = 0; i < awake.length; i++) {
    const it = at(i);
    if (!it) continue;
    const start = i;
    for (let next; i + 1 < awake.length && (next = at(i + 1)) && next.why === it.why && next.rest?.say === it.rest?.say; ) i++;
    const n = i + 1 - start;
    found.push({ ...it, from: start / awake.length, width: n / awake.length, seconds: n * step_s });
  }
  return found;
}

const HOUR = 3600;
const DAY = 86400;
const clock = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
const exact = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });
const date = new Intl.DateTimeFormat("en-US", { month: "short", day: "numeric" });
export const clockAt = (s: number) => clock.format(s * 1000);
export const dateAt = (s: number) => date.format(s * 1000);
/** A moment somebody goes back to: "Dec 24, 07:43", with its seconds when it has any. */
export const momentAt = (s: number) => `${dateAt(s)}, ${(Math.floor(s) % 60 ? exact : clock).format(s * 1000)}`;
/** How far apart the times under a chart may be: seven of them fit. */
const APART = [600, 1800, HOUR, 2 * HOUR, 4 * HOUR, 12 * HOUR, DAY, 2 * DAY, 5 * DAY, 15 * DAY];
/** The round hours, or days, of a window, in the time of whoever looks. */
export function ticks(from: number, to: number) {
  const span = to - from;
  const every = APART.find((s) => span / s <= 7) ?? APART.at(-1)!;
  const at = new Date(from * 1000);
  at.setMinutes(0, 0, 0);
  if (every > HOUR) at.setHours(0);
  const found: { x: number; label: string }[] = [];
  const next = () => (every >= DAY ? at.setDate(at.getDate() + every / DAY) : at.setMinutes(at.getMinutes() + every / 60));
  for (; at.getTime() / 1000 < to; next()) {
    const s = at.getTime() / 1000;
    const x = (s - from) / span;
    if (x >= 0.015 && x <= 0.93) found.push({ x, label: every >= DAY || (every > 4 * HOUR && !at.getHours()) ? dateAt(s) : clockAt(s) });
  }
  return found;
}
/**
 * Where a window begins that something was made in: a little before that, so it's seen to begin, and never
 * so near its end that there's no line yet. In whole steps of it.
 */
export function begins(from: number, to: number, since = 0, step = 1) {
  const all = Math.round((to - from) / step);
  const made = Math.floor((since - from) / step);
  if (made <= 0 || made >= all) return from;
  return from + step * Math.max(0, Math.min(made - Math.ceil((all - made) / 4), all - Math.ceil(all / 6)));
}

/** "3h 15m", "2d 4h", from whole minutes. */
export function lasted(seconds: number) {
  const minutes = Math.round(seconds / 60);
  const parts = [
    [Math.floor(minutes / 1440), "d"],
    [Math.floor((minutes % 1440) / 60), "h"],
    [minutes % 60, "m"],
  ] as const;
  return parts.filter(([n]) => n).slice(0, 2).map(([n, unit]) => n + unit).join(" ");
}

/** A stretch of time as a sentence has it: "7 days", "3 hours and 20 minutes". */
export function inWords(seconds: number, most = 2) {
  const minutes = Math.max(1, Math.round(seconds / 60));
  const parts = ([[Math.floor(minutes / 1440), "day"], [Math.floor((minutes % 1440) / 60), "hour"], [minutes % 60, "minute"]] as const).filter(([n]) => n).slice(0, most);
  return parts.map(([n, unit]) => `${n} ${unit}${n === 1 ? "" : "s"}`).join(" and ");
}
/** The same after "the last": "7 days", "hour", "42 seconds". */
export const theLast = (seconds: number, most?: number) => (seconds < 120 ? `${Math.max(2, Math.round(seconds))} seconds` : inWords(seconds, most).replace(/^1 (?=\w+$)/, ""));

/** Marks that would stand on each other are one. */
export function together<M extends { at: number }>(marks: readonly M[], from: number, to: number) {
  const found: { x: number; marks: M[] }[] = [];
  for (const m of [...marks].sort((a, b) => a.at - b.at)) {
    const x = (m.at - from) / (to - from);
    if (x < 0 || x > 1) continue;
    const last = found.at(-1);
    if (last && x - last.x < 0.016) last.marks.push(m);
    else found.push({ x, marks: [m] });
  }
  return found;
}
