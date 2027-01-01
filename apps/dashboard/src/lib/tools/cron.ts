/**
 * Cron as Debian's cron reads it (https://manpages.debian.org/trixie/cron/crontab.5.en.html): the five
 * fields, in words, and the next times it runs in any zone, clock changes included.
 */
import { CRON_MACROS } from "@/lib/cron-text";

export const FIELDS = [
  { name: "minute", min: 0, max: 59 },
  { name: "hour", min: 0, max: 23 },
  { name: "day of the month", min: 1, max: 31 },
  { name: "month", min: 1, max: 12 },
  { name: "day of the week", min: 0, max: 7 },
] as const;

const MONTHS = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const p2 = (n: number) => String(n).padStart(2, "0");

export interface Field {
  raw: string;
  values: number[];
  /** Starts with `*`: cron then lets the other day field decide alone, and treats an hour or a minute as "any". */
  star: boolean;
}
export interface Cron {
  fields: Field[];
  /** The `@daily` it was written as. */
  macro?: string;
}
/** What's wrong, in which field, and the expression that was probably meant. */
export interface CronProblem {
  error: string;
  field?: number;
  fix?: string;
}

function value(raw: string, i: number): number | null {
  if (/^\d+$/.test(raw)) return Number(raw);
  const names = i === 3 ? MONTHS : i === 4 ? DAYS : null;
  const at = names ? names.findIndex((n) => n.slice(0, 3).toLowerCase() === raw.toLowerCase()) : -1;
  return at < 0 ? null : i === 3 ? at + 1 : at;
}

function field(raw: string, i: number): Field | string {
  const { name, min, max } = FIELDS[i]!;
  const out = new Set<number>();
  if (/[LW#]/i.test(raw.replace(/[a-z]{3}/gi, ""))) return `“${raw}” is from Quartz. Cron itself has no L, W or #.`;
  for (const part of raw.split(",")) {
    const [range, step, more] = part.split("/");
    if (!range || more !== undefined || step === "") return `“${part || raw}” isn’t a ${name}. Write a number, a range like ${min}-${min + 4}, a list, or */5.`;
    const by = step === undefined ? 1 : /^\d+$/.test(step) ? Number(step) : 0;
    if (!by) return `“/${step}” isn’t a step. Write a number of 1 or more after the slash.`;
    let from: number;
    let to: number;
    if (range === "*" || range === "?") [from, to] = [min, i === 4 ? 6 : max];
    else {
      const ends = range.split("-");
      const a = value(ends[0]!, i);
      const b = ends.length > 1 ? value(ends[1]!, i) : step === undefined ? a : max;
      if (a === null || b === null || ends.length > 2) return `“${range}” isn’t a ${name}.`;
      if (a < min || b > max || a > max) return `${a < min || a > max ? a : b} is outside the ${name}, which goes from ${min} to ${max}.`;
      if (a > b) return `The range ${range} runs backwards. Write the smaller end first, or split it in two with a comma.`;
      [from, to] = [a, b];
    }
    for (let v = from; v <= to; v += by) out.add(i === 4 ? v % 7 : v);
  }
  return { raw, values: [...out].sort((a, b) => a - b), star: raw[0] === "*" || raw[0] === "?" };
}

export function parseCron(text: string): Cron | CronProblem {
  const s = text.trim();
  if (!s) return { error: "Write five fields: minute, hour, day of the month, month, day of the week." };
  if (s.startsWith("@")) {
    const five = CRON_MACROS[s.toLowerCase()];
    if (five) return { ...(parseCron(five) as Cron), macro: s.toLowerCase() };
    return { error: s.toLowerCase() === "@reboot" ? "@reboot runs once, when cron starts. It has no times to show." : `${s.split(/\s/)[0]} isn’t one of cron’s names. Those are @hourly, @daily, @weekly, @monthly, @yearly and @reboot.` };
  }
  const parts = s.split(/\s+/);
  if (parts.length === 6 || parts.length === 7) {
    const fix = parts.slice(1, 6).join(" ");
    return { error: `Cron has five fields and this has ${parts.length}. Spring and Quartz put seconds first.`, fix: "error" in parseCron(fix) ? undefined : fix };
  }
  if (parts.length !== 5) return { error: `Cron has five fields and this has ${parts.length}.` };
  const fields: Field[] = [];
  for (const [i, raw] of parts.entries()) {
    const f = field(raw, i);
    if (typeof f === "string") return { error: f, field: i };
    fields.push(f);
  }
  return { fields };
}

const list = (xs: readonly string[]) => (xs.length < 2 ? (xs[0] ?? "") : `${xs.slice(0, -1).join(", ")} and ${xs.at(-1)}`);
const nth = (d: number) => `${d}${d % 10 > 3 || (d > 10 && d < 14) ? "th" : ["th", "st", "nd", "rd"][d % 10]}`;
/** The step of evenly spaced values that fill a field from `first` on. */
function stepOf(v: readonly number[], size: number): number | null {
  if (v.length < 2) return null;
  const by = v[1]! - v[0]!;
  return v.every((x, i) => x === v[0]! + i * by) && v.at(-1)! + by >= size + v[0]! - (size % by ? by : 0) ? by : null;
}
const inRow = (v: readonly number[]) => v.length > 2 && v.every((x, i) => x === v[0]! + i);

/** "From Monday to Friday", "on Sunday". */
function runs(v: readonly number[], names: (n: number) => string): string {
  return inRow(v) ? `${names(v[0]!)} to ${names(v.at(-1)!)}` : list(v.map(names));
}

/** What an expression says, as one sentence. */
export function cronWords({ fields }: Cron): string {
  const [min, hour, dom, mon, dow] = fields as [Field, Field, Field, Field, Field];
  const anyMin = min.values.length === 60;
  const anyHour = hour.values.length === 24;
  const first = `${p2(hour.values[0]!)}:${p2(min.values[0]!)}`;
  const last = `${p2(hour.values.at(-1)!)}:${p2(min.values.at(-1)!)}`;
  const count = min.values.length * hour.values.length;
  const every = anyMin ? 1 : min.values[0] === 0 ? stepOf(min.values, 60) : null;
  const hours = anyHour ? 1 : stepOf(hour.values, 24);
  let time: string;
  let often = true;
  if (every && anyHour) time = every === 1 ? "Every minute" : 60 % every ? `Every ${every} minutes, starting again at each full hour` : `Every ${every} minutes`;
  else if (every && (inRow(hour.values) || hour.values.length === 1)) time = `Every ${every === 1 ? "minute" : `${every} minutes`} from ${first} to ${last}`;
  else if (min.values.length === 1 && anyHour) time = min.values[0] === 0 ? "Every hour, on the hour" : `Every hour, at ${min.values[0]} minute${min.values[0] === 1 ? "" : "s"} past`;
  else if (count <= 4) {
    time = `At ${list(hour.values.flatMap((h) => min.values.map((m) => `${p2(h)}:${p2(m)}`)))}`;
    often = false;
  } else if (min.values.length === 1 && inRow(hour.values)) time = `Every hour from ${first} to ${last}`;
  else if (min.values.length === 1 && hours && hour.values[0]! < hours) time = 24 % hours ? `Every ${hours} hours from ${first} to ${last}` : `Every ${hours} hours, starting at ${first}`;
  else if (anyHour) time = `Every hour, at ${list(min.values.map(String))} minutes past`;
  else if (min.values.length === 1) time = `At ${list(hour.values.map((h) => `${p2(h)}:${p2(min.values[0]!)}`))}`;
  else time = `At minute ${anyMin ? "0 to 59" : runs(min.values, String)} of the hours ${runs(hour.values, (h) => p2(h))}`;

  const anyDom = dom.values.length === 31;
  const anyDow = dow.values.length === 7;
  const week = dow.values[0] === 0 && !inRow(dow.values) ? [...dow.values.slice(1), 0] : dow.values;
  const onDom = `on the ${inRow(dom.values) ? `${nth(dom.values[0]!)} to the ${nth(dom.values.at(-1)!)}` : list(dom.values.map(nth))}`;
  const onDow = inRow(dow.values) ? `from ${runs(dow.values, (d) => DAYS[d]!)}` : `on ${list(week.map((d) => DAYS[d]!))}`;
  const months = mon.values.length === 12 ? "" : ` in ${runs(mon.values, (m) => MONTHS[m - 1]!)}`;
  let days = "";
  if (!anyDom && !anyDow) days = dom.star || dow.star ? `, ${onDom}, but only when that’s ${onDow.replace(/^(from|on) /, "")}` : `, ${onDom} of the month and also ${onDow}`;
  else if (!anyDom) days = `, ${onDom}${months ? "" : " of every month"}`;
  else if (!anyDow) days = `, ${onDow}`;
  else if (!often) days = ", every day";
  return `${time}${days}${months}.`;
}

// Time zones

const formats = new Map<string, Intl.DateTimeFormat>();
/** The wall clock's reading in `zone` at an instant, as if it were UTC. */
export function wall(ms: number, zone: string): number {
  let f = formats.get(zone);
  if (!f) formats.set(zone, (f = new Intl.DateTimeFormat("en-US", { timeZone: zone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" })));
  const p: Record<string, number> = {};
  for (const { type, value: v } of f.formatToParts(ms)) p[type] = Number(v);
  return Date.UTC(p.year!, p.month! - 1, p.day, p.hour, p.minute, p.second);
}
const offset = (ms: number, zone: string) => wall(ms, zone) - Math.floor(ms / 1000) * 1000;
export const isZone = (zone: string) => {
  try {
    new Intl.DateTimeFormat("en", { timeZone: zone });
    return true;
  } catch {
    return false;
  }
};

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

/** The instants a wall clock reads `local`: none in the hour a clock skips, two in the one it repeats. */
function instants(local: number, zone: string): { at: number[]; /** Where the clock jumped over it. */ gap?: number } {
  const before = offset(local - DAY, zone);
  const after = offset(local + DAY, zone);
  const at = [...new Set([before, after])].map((o) => local - o).filter((u) => wall(u, zone) === local).sort((a, b) => a - b);
  if (at.length) return { at };
  let lo = local - Math.max(before, after);
  let hi = local - Math.min(before, after);
  while (hi - lo > MIN) {
    const mid = Math.floor((lo + hi) / 2 / MIN) * MIN;
    if (offset(mid, zone) === after) hi = mid;
    else lo = mid;
  }
  return { at: [], gap: hi };
}

export interface Run {
  at: number;
  /** The time it asks for doesn't exist that day (`skipped`), or comes twice (`twice`). */
  change?: "skipped" | "twice";
  /** What the expression asks for, when the clock has no such time: "02:30". */
  asked?: string;
}

/**
 * The next `count` runs after `from`. At a clock change it does what Debian's cron does: a job at a set
 * time that the clock skips runs right after the change, one whose time comes twice runs the first time
 * only, and a job with `*` in its hour or minute follows the new time at once.
 */
export function nextRuns(cron: Cron, zone: string, from: number, count: number): Run[] {
  const [min, hour, dom, mon, dow] = cron.fields as [Field, Field, Field, Field, Field];
  const loose = min.star || hour.star;
  const out: Run[] = [];
  const start = wall(from, zone);
  let day = Math.floor(start / DAY) * DAY;
  // 29 February can be eight years away (2096 to 2104).
  for (let i = 0; i < 366 * 9 && out.length < count; i++, day += DAY) {
    const d = new Date(day);
    if (!mon.values.includes(d.getUTCMonth() + 1)) continue;
    const a = dom.values.includes(d.getUTCDate());
    const b = dow.values.includes(d.getUTCDay());
    if (!(dom.star || dow.star ? a && b : a || b)) continue;
    const fixed = offset(day - DAY, zone);
    const calm = fixed === offset(day + 2 * DAY, zone);
    const today: Run[] = [];
    for (const h of hour.values) {
      for (const m of min.values) {
        const local = day + h * HOUR + m * MIN;
        if (local < start - 3 * HOUR) continue;
        if (calm) {
          today.push({ at: local - fixed });
          continue;
        }
        const { at, gap } = instants(local, zone);
        if (gap !== undefined) {
          if (!loose) today.push({ at: gap, change: "skipped", asked: `${p2(h)}:${p2(m)}` });
        } else if (loose) today.push(...at.map((t) => ({ at: t })));
        else today.push(at.length > 1 ? { at: at[0]!, change: "twice" } : { at: at[0]! });
      }
      if (calm && today.length > count + 180) break;
    }
    today.sort((x, y) => x.at - y.at);
    for (const r of today) if (r.at > from && r.at !== out.at(-1)?.at && out.length < count) out.push(r);
  }
  return out;
}

/** A moment as the zone's clock and calendar show it. Made by hand: servers and browsers spell dates differently. */
export function stamp(ms: number, zone: string): { day: string; time: string; year: number } {
  const d = new Date(wall(ms, zone));
  return { day: `${DAYS[d.getUTCDay()]!.slice(0, 3)} ${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]!.slice(0, 3)}`, time: `${p2(d.getUTCHours())}:${p2(d.getUTCMinutes())}`, year: d.getUTCFullYear() };
}

/** "In 3 hours", from whole minutes. */
export function away(ms: number): string {
  const m = Math.round(ms / MIN);
  const said = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;
  if (m < 1) return "now";
  if (m < 60) return `in ${said(m, "minute")}`;
  if (m < 48 * 60) return `in ${said(Math.floor(m / 60), "hour")}${m < 600 && m % 60 ? ` ${m % 60} min` : ""}`;
  const d = Math.round(m / 1440);
  return d < 60 ? `in ${said(d, "day")}` : d < 730 ? `in ${said(Math.round(d / 30.44), "month")}` : `in ${said(Math.round(d / 365.25), "year")}`;
}

/** The next time the zone's clock changes, within a year. */
export function nextChange(zone: string, from: number): { at: number; /** Minutes forward (or back). */ by: number } | null {
  for (let d = 0; d < 366; d++) {
    const a = from + d * DAY;
    const [x, y] = [offset(a, zone), offset(a + DAY, zone)];
    if (x === y) continue;
    let [lo, hi] = [a, a + DAY];
    while (hi - lo > MIN) {
      const mid = Math.floor((lo + hi) / 2 / MIN) * MIN;
      if (mid <= lo) break;
      if (offset(mid, zone) === y) hi = mid;
      else lo = mid;
    }
    return { at: hi, by: (y - x) / MIN };
  }
  return null;
}

/** What to look at before using it: days that don't exist, and the rules people trip over. */
export function cronNotes({ fields }: Cron): string[] {
  const [min, hour, dom, mon, dow] = fields as [Field, Field, Field, Field, Field];
  const out: string[] = [];
  if (dom.values.length < 31 && dow.values.length < 7) {
    out.push(
      dom.star || dow.star
        ? "A day field that starts with * makes cron want both days to match. Kubernetes runs it when either does."
        : "With both day fields set, cron runs when either one matches. It doesn’t wait for a day that is both.",
    );
  }
  const longest = Math.max(...mon.values.map((m) => [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m - 1]!));
  if (dow.values.length === 7 && dom.values.every((d) => d > longest)) out.push("That day doesn’t exist in that month, so it never runs.");
  else if (dow.values.length === 7 && dom.values.length < 31 && dom.values[0]! > 28) out.push(`Months without a ${nth(dom.values[0]!)} are left out. Cron doesn’t move the run to the last day.`);
  const uneven = (f: Field, size: number) => /^\*\/(\d+)$/.exec(f.raw)?.[1] && size % Number(/^\*\/(\d+)$/.exec(f.raw)![1]) !== 0;
  if (uneven(min, 60)) out.push(`${min.raw} starts again at every full hour, so the last gap is shorter than the others.`);
  if (uneven(hour, 24)) out.push(`${hour.raw} starts again at midnight, so the last gap of the day is shorter.`);
  if (min.values.length === 60 && hour.values.length < 24) out.push("The minute is *, so it runs every minute of that hour. Put 0 first to run once.");
  return out;
}

/** What the next clock change does to it, or null when the zone has none or the job doesn't notice. */
export function atChange(cron: Cron, zone: string, from: number): string | null {
  const next = nextChange(zone, from);
  if (!next) return null;
  const when = stamp(next.at, zone);
  const turn = `The clocks go ${next.by > 0 ? "forward" : "back"} on ${when.day} ${when.year}.`;
  const hit = nextRuns(cron, zone, next.at - DAY, 60).find((r) => r.change);
  if (!hit) return `${turn} ${cron.fields[0]!.star || cron.fields[1]!.star ? "This job follows the new time at once." : "This job isn’t due in the hour that changes."}`;
  return hit.change === "skipped" ? `${turn} ${hit.asked} doesn’t exist that day, so cron runs it at ${stamp(hit.at, zone).time}. Kubernetes leaves it out.` : `${turn} ${stamp(hit.at, zone).time} comes twice that day, and cron runs it the first time only.`;
}
