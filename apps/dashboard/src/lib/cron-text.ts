/** A cron expression in words: its own module, so a bot's chat on every dashboard page doesn't load the automations' UI. */

const DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
export const pad = (n: number) => String(n).padStart(2, "0");

/** The `@` names croner takes, as the five fields they stand for. */
export const CRON_MACROS: Record<string, string> = {
  "@yearly": "0 0 1 1 *",
  "@annually": "0 0 1 1 *",
  "@monthly": "0 0 1 * *",
  "@weekly": "0 0 * * 0",
  "@daily": "0 0 * * *",
  "@midnight": "0 0 * * *",
  "@hourly": "0 * * * *",
};

/** A cron expression in words when it's a common shape ("Weekdays at 09:00"), else `null`. */
export function cronText(cron: string): string | null {
  const name = cron.trim().toLowerCase();
  if (name === "@yearly" || name === "@annually") return "Yearly on 1 January at 00:00";
  if (CRON_MACROS[name]) return cronText(CRON_MACROS[name]);
  const f = cron.trim().split(/\s+/);
  // Six fields lead with seconds: only a whole minute (0) reads as the five after it.
  if (f.length === 6 && f[0] !== "0") {
    const every = /^\*\/(\d+)$/.exec(f[0])?.[1];
    return every && f.slice(1).every((x) => x === "*") ? `Every ${every} seconds` : f[0] === "*" && f.slice(1).every((x) => x === "*") ? "Every second" : null;
  }
  const p = f.length === 6 ? f.slice(1) : f;
  if (p.length !== 5) return null;
  const [min, hour, dom, mon, dow] = p;
  const num = (s: string) => (/^\d+$/.test(s) ? Number(s) : null);
  const step = (s: string) => /^\*\/(\d+)$/.exec(s)?.[1];
  if (dom !== "*" || mon !== "*") {
    if (num(min) !== null && num(hour) !== null && num(dom) !== null && mon === "*" && dow === "*") return `Monthly on day ${dom} at ${pad(num(hour)!)}:${pad(num(min)!)}`;
    return null;
  }
  if (step(min) && hour === "*" && dow === "*") return `Every ${step(min)} minutes`;
  if (min === "*" && hour === "*" && dow === "*") return "Every minute";
  if (num(min) !== null && hour === "*" && dow === "*") return num(min) === 0 ? "Every hour" : `Every hour at :${pad(num(min)!)}`;
  if (num(min) !== null && step(hour) && dow === "*") return `Every ${step(hour)} hours`;
  const m = num(min);
  const h = num(hour);
  if (m === null || h === null) return null;
  const at = `${pad(h)}:${pad(m)}`;
  if (dow === "*") return `Daily at ${at}`;
  if (dow === "1-5" || dow === "MON-FRI") return `Weekdays at ${at}`;
  if (dow === "0,6" || dow === "6,0" || dow === "SAT,SUN") return `Weekends at ${at}`;
  if (num(dow) !== null && num(dow)! <= 7) return `${DAYS[num(dow)! % 7]}s at ${at}`;
  return null;
}
