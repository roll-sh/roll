/** Reads what a visitor types ("every weekday at 7") into what `roll tasks` is told. */

const HOURS = ["twelve", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven"];
const PAST: Record<number, string | undefined> = { 5: "five", 10: "ten", 15: "quarter", 20: "twenty", 25: "twenty-five" };
const NUMBERS: Record<string, number> = { one: 1, two: 2, three: 3, four: 4, five: 5, six: 6, seven: 7, eight: 8, nine: 9, ten: 10, eleven: 11, twelve: 12, fifteen: 15, twenty: 20, thirty: 30 };
const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
/** What may follow a day's first three letters. */
const ENDS = ["day", "day", "sday|s", "nesday", "rsday|rs|r", "day", "urday"];
const DAY = 1440;

export const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
const uncap = (s: string) => s[0].toLowerCase() + s.slice(1);
export const hourName = (hour: number) => HOURS[hour % 12];
export const hhmm = (min: number) => `${String(Math.floor(min / 60) % 24).padStart(2, "0")}:${String(Math.round(min) % 60).padStart(2, "0")}`;
const wrap = (min: number) => ((Math.round(min) % DAY) + DAY) % DAY;

/** A time of day the way it's said: "half past six", or 18:07 where nobody says it. */
export function inWords(minutes: number): string {
  const m = wrap(minutes);
  const hour = Math.floor(m / 60);
  const min = m % 60;
  if (min === 0) return hour === 0 ? "midnight" : hour === 12 ? "noon" : hourName(hour);
  if (min === 30) return `half past ${hourName(hour)}`;
  if (min < 30 && PAST[min]) return `${PAST[min]} past ${hourName(hour)}`;
  if (PAST[60 - min]) return `${PAST[60 - min]} to ${hourName(hour + 1)}`;
  return hhmm(m);
}

interface Said {
  /** Its two lines in the sky, and the whole of it in a sentence. */
  a: string;
  b: string;
  says: string;
}
/** Over and over, `hours` apart in the picture (never closer than a quarter of an hour). */
export interface Interval extends Said {
  kind: "interval";
  hours: number;
  cron: string;
}
/** At a time of day, on the days its cron names. */
export interface Daily extends Said {
  kind: "daily";
  min: number;
  dom: string;
  dow: string;
  cron: string;
}
/** Once, `delay` from now. */
export interface Once extends Said {
  kind: "once";
  min: number;
  delay: string;
}
export type Job = Interval | Daily | Once;

const spell = (min: number) => `${min >= 60 ? `${Math.floor(min / 60)}h` : ""}${min % 60 ? `${min % 60}m` : ""}`;

/** How long from now until the clock says `min`. */
function until(min: number, now: Date): number {
  return (min - now.getHours() * 60 - now.getMinutes() + DAY) % DAY || DAY;
}

const daily = (min: number, a: string, dom: string, dow: string): Daily => {
  const at = `at ${inWords(min)}`;
  return { kind: "daily", min, dom, dow, a, b: `${at}.`, says: `${uncap(a)} ${at}`, cron: `${min % 60} ${Math.floor(min / 60)} ${dom} * ${dow}` };
};

/** The same job at another time of day. */
export function retimed(job: Daily | Once, minutes: number, now = new Date()): Daily | Once {
  const min = wrap(minutes);
  if (job.kind === "daily") return daily(min, job.a, job.dom, job.dow);
  const at = `at ${inWords(min)}`;
  return { kind: "once", min, a: "Just once", b: `${at}.`, says: `once ${at}`, delay: spell(until(min, now)) };
}

const HOW_OFTEN = /\bevery (?:(\d+) ?)?(minutes?|mins?|hours?|half(?: an)? hour|quarter(?: of an)? hour)\b/;
const IN_A_WHILE = /\bin (?:(\d+|an?) (minutes?|mins?|hours?)|half an hour)\b/;
/** What cron can't say, or can't without a day: better no answer than a wrong one. */
const BEYOND = /\bother\b|\bfortnight|\b(year|quarter)(ly|s)?\b(?! (past|to)\b)|\bevery \d+ (days?|weeks?|months?)\b/;
const HALF = "am|pm|a\\.m|p\\.m";

/** `skyMin` is the time the page's own clock shows, which is where "in 3 hours" counts from. Null: no time found. */
export function understand(raw: string, skyMin = 0, now = new Date()): Job | null {
  const s = ` ${raw.toLowerCase().replace(/[’']/g, "'").replace(/o'clock/g, "").replace(/[,.!?](?=\s|$)/g, " ")} `
    .replace(/twenty[- ]five/g, "25")
    .replace(/forty[- ]five/g, "45")
    .replace(/\b(one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|fifteen|twenty|thirty)\b/g, (w) => String(NUMBERS[w]))
    .replace(/\s+/g, " ");

  const often = HOW_OFTEN.exec(s);
  if (often || /\bhourly\b/.test(s)) {
    const n = Number(often?.[1] ?? 1);
    const unit = often?.[2] ?? "hour";
    const min = unit.startsWith("half") ? 30 : unit.startsWith("quarter") ? 15 : unit.startsWith("h") ? n * 60 : n;
    if (min < 1 || min > 720) return null;
    const label = min === 60 ? "hour" : min % 60 === 0 ? `${min / 60} hours` : min === 1 ? "minute" : `${min} minutes`;
    return { kind: "interval", hours: Math.max(min, 15) / 60, a: "Every", b: `${label}.`, says: `every ${label}`, cron: `@every ${min % 60 ? `${min}m` : `${min / 60}h`}` };
  }

  const later = IN_A_WHILE.exec(s);
  if (later) {
    const n = !later[1] ? 30 : later[1].startsWith("a") ? 1 : Number(later[1]);
    const min = later[2]?.startsWith("h") ? n * 60 : n;
    if (min < 1 || min > DAY) return null;
    const label = !later[1] ? "half an hour" : min % 60 ? `${min} minute${min > 1 ? "s" : ""}` : `${min / 60} hour${min > 60 ? "s" : ""}`;
    return { kind: "once", min: wrap(skyMin + min), a: "In", b: `${label}.`, says: `once, in ${label}`, delay: spell(min) };
  }

  if (BEYOND.test(s)) return null;
  const min = timeIn(s);
  if (min === null) return null;

  const days = DAYS.map((d, i) => [i, new RegExp(`\\b${d.slice(0, 3).toLowerCase()}(?:${ENDS[i]})?s?\\b`)] as const).filter(([, r]) => r.test(s)).map(([i]) => i);
  if (/\bweekdays?\b|\bwork(ing )?days?\b/.test(s)) return daily(min, "Every weekday", "*", "MON-FRI");
  if (/\bweekends?\b/.test(s)) return daily(min, "Every weekend", "*", "SAT,SUN");
  if (/\bmonth(ly)?\b/.test(s)) {
    if (/\blast\b/.test(s)) return daily(min, "Every month’s end", "L", "*");
    const d = Math.min(31, Math.max(1, Number(/\b(\d{1,2})(?:st|nd|rd|th)\b/.exec(s)?.[1] ?? 1)));
    const th = d % 10 > 3 || (d > 10 && d < 14) ? "th" : ["th", "st", "nd", "rd"][d % 10];
    return daily(min, d === 1 ? "Every first" : `Every ${d}${th}`, String(d), "*");
  }
  if (days.length) {
    const short = days.map((d) => DAYS[d].slice(0, 3));
    return daily(min, days.length === 1 ? `Every ${DAYS[days[0]]}` : short.join(", "), "*", short.join(",").toUpperCase());
  }
  if (/\bweek(ly)?\b/.test(s)) return null;
  if (/\b(tomorrow|today|tonight|once)\b/.test(s) || !/\b(every|each|daily|nightly|mornings|evenings|nights)\b/.test(s)) {
    const wait = until(min, now) + (/\btomorrow\b/.test(s) && min > now.getHours() * 60 + now.getMinutes() ? DAY : 0);
    const a = /\btomorrow\b/.test(s) ? "Tomorrow" : /\btonight\b/.test(s) ? "Tonight" : "Just once";
    const at = `at ${inWords(min)}`;
    return { kind: "once", min, a, b: `${at}.`, says: `${uncap(a)} ${at}`, delay: spell(wait) };
  }
  return daily(min, /\bmorning/.test(s) ? "Every morning" : /\bevening/.test(s) ? "Every evening" : /\bnight/.test(s) ? "Every night" : "Every day", "*", "*");
}

/** The time of day in a sentence, in minutes. */
function timeIn(s: string): number | null {
  if (/\bnoon\b|\bmidday\b/.test(s)) return 720;
  if (/\bmidnight\b/.test(s)) return 0;
  let hour: number;
  let min = 0;
  let half: string | undefined;
  const spoken = new RegExp(`\\b(half|quarter|\\d{1,2}) (past|to) (\\d{1,2}) ?(${HALF})?`).exec(s);
  const digits =
    new RegExp(`\\b(\\d{1,2})[:.h](\\d{2}) ?(${HALF})?`).exec(s) ?? new RegExp(`\\bat (\\d{1,2})() ?(${HALF})?\\b`).exec(s) ?? new RegExp(`\\b(\\d{1,2})() ?(${HALF})\\b`).exec(s);
  if (spoken) {
    const n = spoken[1] === "half" ? 30 : spoken[1] === "quarter" ? 15 : Number(spoken[1]);
    hour = Number(spoken[3]);
    min = spoken[2] === "to" ? -n : n;
    half = spoken[4];
    // A quarter to one is after noon unless it says otherwise.
    if (min < 0 && hour === 1 && !half) hour = 13;
  } else if (digits) {
    hour = Number(digits[1]);
    min = Number(digits[2] || 0);
    half = digits[3];
  } else if (/\bmornings?\b/.test(s)) hour = 9;
  else if (/\bafternoons?\b/.test(s)) hour = 14;
  else if (/\bevenings?\b/.test(s)) hour = 19;
  else if (/\bnights?\b|\btonight\b/.test(s)) hour = 22;
  else return null;
  if (hour > 24 || Math.abs(min) > 59) return null;
  hour %= 24;
  if (half) hour = (hour % 12) + (half.startsWith("p") ? 12 : 0);
  else if (hour > 0 && hour < 12 && (/\b(afternoon|evening)s?\b/.test(s) || (/\b(nights?|tonight)\b/.test(s) && hour >= 6))) hour += 12;
  return wrap(hour * 60 + min);
}

/** What makes it with roll's CLI. */
export const command = (job: Job, zone: string): string =>
  job.kind === "once"
    ? `roll tasks publish https://example.com/hook --delay ${job.delay}`
    : `roll tasks schedules create '${job.cron}' --url https://example.com/hook${job.kind === "interval" ? "" : ` --tz ${zone}`}`;
