import type { RedisReply } from "@/lib/redis-api";
import { sizeOf } from "../chart";

const whole = new Intl.NumberFormat("en-US");
export const counted = (n: number, one: string) => `${whole.format(n)} ${one}${n === 1 ? "" : "s"}`;
/** "100 of 48,210", or how many there are once all of them are shown. */
export const partOfAll = (shown: number, all: number, one: string) => (shown < all ? `${whole.format(shown)} of ${counted(all, one)}` : counted(shown, one));
export const bytes = (n: number) => sizeOf(n).join(" ");
export const limitOf = (mb: number) => (mb >= 1024 ? `${+(mb / 1024).toFixed(1)} GB` : `${mb} MB`);

const kinds: Record<string, readonly [string, string]> = {
  string: ["Text", "Text"],
  hash: ["Hash", "Hashes"],
  list: ["List", "Lists"],
  set: ["Set", "Sets"],
  zset: ["Sorted set", "Sorted sets"],
  stream: ["Stream", "Streams"],
};
export const types = Object.keys(kinds);
export const kindOf = (type: string) => kinds[type]?.[0] ?? type;
export const kindsOf = (type: string) => kinds[type]?.[1] ?? type;

/** "in 40s", "in 12m", "in 6d", "never": when a key goes by itself. */
export function leaves(ms: number | null) {
  if (ms === null) return "Never";
  const s = Math.max(1, Math.round(ms / 1000));
  return "in " + (s < 120 ? s + "s" : s < 3600 ? Math.round(s / 60) + "m" : s < 172_800 ? Math.round(s / 3600) + "h" : Math.round(s / 86_400) + "d");
}

export const units = [[1, "seconds"], [60, "minutes"], [3600, "hours"], [86_400, "days"]] as const;
/** What somebody typed, "1.5" of a unit, in whole seconds; nothing where it's no time. */
export function secondsOf(typed: string, unit: number) {
  const n = /^\s*\d+([.,]\d+)?\s*$/.test(typed) ? Math.round(Number(typed.replace(",", ".")) * unit) : 0;
  return n >= 1 && Number.isSafeInteger(n * 1000) ? n : undefined;
}

/** What goes when memory is full (`maxmemory-policy`), apart from whether it takes only keys that expire. */
export type Drop = "lru" | "lfu" | "random" | "ttl" | "no";
export const drops: readonly (readonly [Drop, string])[] = [
  ["no", "Refuse writes"],
  ["lru", "Drop the least recently used"],
  ["lfu", "Drop the least often used"],
  ["random", "Drop any"],
  ["ttl", "Drop what expires soonest"],
];
export function dropOf(policy: string): { drop: Drop; only: boolean } {
  if (policy === "noeviction") return { drop: "no", only: false };
  const [of, drop] = policy.split("-");
  return { drop: drop as Drop, only: of === "volatile" };
}
export const policyOf = (drop: Drop, only: boolean) => (drop === "no" ? "noeviction" : drop === "ttl" ? "volatile-ttl" : `${only ? "volatile" : "allkeys"}-${drop}`);

/** A pattern that finds what somebody typed anywhere in a name; one with a `*` or `?` is taken as it is. */
export const patternOf = (typed: string) => (!typed ? "" : /[*?[\]\\]/.test(typed) ? typed : `*${typed}*`);
/** A pattern for the keys that start with exactly this. */
export const startsWith = (start: string) => start.replace(/[*?[\]\\]/g, "\\$&") + "*";

const quoted = (s: string) => JSON.stringify(s);
/** A reply as redis-cli writes it, one entry a line. At most `most` lines. */
export function written(reply: RedisReply, most = 2000): { text: string; more: number } {
  if (typeof reply === "string") return { text: reply, more: 0 };
  const lines: string[] = [];
  let all = 0;
  const put = (r: RedisReply, before: string, under: string) => {
    if (Array.isArray(r) && r.length) {
      const wide = String(r.length).length;
      r.forEach((x, i) => put(x, (i ? under : before) + `${String(i + 1).padStart(wide)}) `, under + " ".repeat(wide + 2)));
      return;
    }
    if (all++ >= most) return;
    lines.push(before + (r === null ? "(nil)" : Array.isArray(r) ? "(empty)" : typeof r === "string" ? quoted(r) : typeof r === "number" ? `(integer) ${r}` : String(r)));
  };
  put(reply, "", "");
  return { text: lines.join("\n"), more: Math.max(0, all - most) };
}
/** Laid out where it's JSON with something in it, else nothing. */
export function laidOut(text: string) {
  if (!/^\s*[[{]/.test(text)) return null;
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return null;
  }
}
