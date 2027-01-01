/** A cron expression from a sentence. What cron can't say gets a reason, never a near miss. */
import { understand } from "@/components/marketing/tasks-day/job";

export type Written = { cron: string } | { why: string };

const MONTH = ["jan(?:uary)?", "feb(?:ruary)?", "mar(?:ch)?", "apr(?:il)?", "may", "june?", "july?", "aug(?:ust)?", "sept?(?:ember)?", "oct(?:ober)?", "nov(?:ember)?", "dec(?:ember)?"];
const TIME = String.raw`(?:\d{1,2}(?:[:.]\d{2})? ?(?:am|pm)?|noon|midday|midnight)`;
const numeric: Record<string, string> = { "MON-FRI": "1-5", "SAT,SUN": "0,6" };
const NAMES = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
const days = (dow: string) => numeric[dow] ?? dow.replace(/[A-Z]{3}/g, (d) => String(NAMES.indexOf(d)));

/** Minutes after midnight. */
function clock(t: string): number | null {
  if (/noon|midday/.test(t)) return 720;
  if (t === "midnight") return 0;
  const m = /^(\d{1,2})(?:[:.](\d{2}))? ?(am|pm)?$/.exec(t.trim());
  if (!m) return null;
  const h = m[3] ? (Number(m[1]) % 12) + (m[3] === "pm" ? 12 : 0) : Number(m[1]);
  return h > 24 || Number(m[2] ?? 0) > 59 ? null : (h % 24) * 60 + Number(m[2] ?? 0);
}

export function fromWords(raw: string): Written {
  let s = ` ${raw.toLowerCase().trim().replace(/\ba\.m\.?/g, "am").replace(/\bp\.m\.?/g, "pm").replace(/\s+/g, " ")} `;
  if (!s.trim()) return { why: "Say how often and when, like “every weekday at 9”." };
  if (/\b(except|but not|unless|apart from|excluding)\b/.test(s)) return { why: "Cron has no “except”. Name the days or hours it should run instead." };
  if (/\bevery other\b|\bfortnight|\bbiweekly\b|\bevery (?:2|two|3|three) weeks\b/.test(s)) return { why: "Cron can’t count weeks. Run it every week and let the script skip every second one." };
  if (/\b\d+ ?seconds?\b|\bevery second\b/.test(s)) return { why: "Cron’s shortest gap is a minute." };
  if (/\bfirst (mon|tue|wed|thu|fri|sat|sun)/.test(s)) return { why: "Cron can’t say “the first Monday”. Run it on days 1 to 7 and let the script check the weekday." };

  const months = MONTH.flatMap((m, i) => (new RegExp(String.raw`\b(?:in|of|every|and|,) ?${m}\b|\b\d{1,2}(?:st|nd|rd|th)? ${m}\b|\b${m} \d{1,2}(?:st|nd|rd|th)?\b`).test(s) ? [i + 1] : []));
  const date = new RegExp(String.raw`\b(\d{1,2})(?:st|nd|rd|th)? (?:of )?(?:${MONTH.join("|")})\b|\b(?:${MONTH.join("|")}) (\d{1,2})(?:st|nd|rd|th)?\b`).exec(s);
  if (/\byear(ly)?\b|\bannual/.test(s) && !date) return { why: "Say the day of the year too, like “every year on 1 March at 9”." };

  const window = new RegExp(String.raw`\b(?:between|from) (${TIME}) (?:and|to|until|till|-) (${TIME})(?= |$)`).exec(s);
  const often = /\bevery (?:(\d+) ?)?(minutes?|mins?|hours?)\b|\b(hourly)\b|\bevery (half(?: an)? hour|quarter(?: of an)? hour)\b/.exec(s);
  const month = months.length ? months.join(",") : "*";

  if (often) {
    const min = often[4] ? (often[4].startsWith("h") ? 30 : 15) : Number(often[1] ?? 1) * (often[3] || often[2]!.startsWith("h") ? 60 : 1);
    if (min < 1 || (min < 60 ? 60 % min : min % 60 || 24 % (min / 60))) {
      return { why: min < 60 ? `Every ${min} minutes doesn’t fit an hour. Cron starts again at each full hour, so pick 5, 10, 12, 15, 20 or 30.` : "That doesn’t fit a day. Cron starts again at midnight, so pick 1, 2, 3, 4, 6, 8 or 12 hours." };
    }
    let hour = min <= 60 ? "*" : `*/${min / 60}`;
    if (window) {
      let [a, b] = [clock(window[1]!), clock(window[2]!)];
      if (a === null || b === null) return { why: "I can’t read those hours. Try “from 9:00 to 17:00”." };
      // "From 9 to 5" is a working day.
      if (b <= a && b < 720 && !/am|pm/.test(window[2]!)) b += 720;
      if (a % 60 || b % 60 || b <= a) return { why: "Cron’s hours are whole and can’t pass midnight. Split it into two lines." };
      // The last run is at the closing hour itself only when it runs once an hour.
      const to = b / 60 - (min < 60 ? 1 : 0);
      hour = `${a / 60}-${to}${min > 60 ? `/${min / 60}` : ""}`;
    }
    const on = understand(`${s.replace(often[0], "").replace(window?.[0] ?? "", "")} every day at 9`);
    const [dom, dow] = on?.kind === "daily" ? [on.dom, days(on.dow)] : ["*", "*"];
    return { cron: `${min < 60 ? (min === 1 ? "*" : `*/${min}`) : 0} ${hour} ${dom} ${month} ${dow}` };
  }

  if (/\bhours?\b.*\bbefore\b/.test(s)) return { why: "Say the time itself, like “at 18:00”." };
  // Several times of day: one line when they share their minutes.
  const several = new RegExp(String.raw`\bat (${TIME}(?:(?:,| and|, and) (?:at )?${TIME})+)(?= |,|$)`).exec(s);
  let hours: string | null = null;
  if (several) {
    const at = several[1]!.split(/,? and (?:at )?|, ?(?:at )?/).map((t) => clock(t.trim()));
    if (at.some((t) => t === null)) return { why: "I can’t read those times. Try “at 9:00 and 17:00”." };
    if (new Set(at.map((t) => t! % 60)).size > 1) return { why: "Those times have different minutes, so cron needs a line for each." };
    hours = [...new Set(at.map((t) => Math.floor(t! / 60)))].sort((a, b) => a - b).join(",");
    s = s.replace(several[1]!, `${Math.floor(at[0]! / 60)}:${String(at[0]! % 60).padStart(2, "0")}`);
  }
  if (date) s = s.replace(date[0], " ");
  const plain = !/\b(every|each|daily|nightly|weekly|monthly|weekdays?|weekends?|mornings|evenings|nights)\b/.test(s);
  const job = understand(plain || date ? `every day ${s}` : s);
  if (!job) return { why: /\bweek(ly)?\b/.test(s) ? "Say which day of the week, like “every Monday at 9”." : "I can’t find a time in that. Try “every weekday at 9” or “every 15 minutes”." };
  if (job.kind !== "daily") return { why: "Cron repeats. For something that runs once, use the at command." };
  if (job.dom === "L") return { why: "Cron has no last day of the month. Run it on days 28 to 31 and let the script check that tomorrow is the 1st." };
  return { cron: `${job.min % 60} ${hours ?? Math.floor(job.min / 60)} ${date ? Number(date[1] ?? date[2]) : job.dom} ${month} ${days(job.dow)}` };
}
