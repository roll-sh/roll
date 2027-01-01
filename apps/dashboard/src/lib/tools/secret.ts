/** Secrets made in the browser with `crypto.getRandomValues`, and how hard each is to guess. */
import { draw, SYMBOLS } from "@/lib/secrets-generate";

export type Kind = "password" | "hex" | "base64" | "base64url" | "uuid4" | "uuid7";
export interface Recipe {
  kind: Kind;
  /** Characters of a password, bytes of a key. */
  size: number;
  symbols: boolean;
  /** Leave out characters that are hard to tell apart. */
  clear: boolean;
}

const LETTERS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
export const alphabet = ({ symbols, clear }: Pick<Recipe, "symbols" | "clear">) => {
  const all = LETTERS + (symbols ? SYMBOLS : "");
  return clear ? all.replace(/[0O1lI]/g, "") : all;
};

const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
const uuid = (b: Uint8Array) => hex(b).replace(/^(.{8})(.{4})(.{4})(.{4})/, "$1-$2-$3-$4-");

export function make(r: Recipe, now = Date.now()): string {
  if (r.kind === "password") return draw(alphabet(r), r.size);
  const b = crypto.getRandomValues(new Uint8Array(r.kind.startsWith("uuid") ? 16 : r.size));
  if (r.kind === "hex") return hex(b);
  if (r.kind === "uuid4" || r.kind === "uuid7") {
    // RFC 9562: the version in the top of byte 6, the variant in the top of byte 8; v7 starts with 48 bits of milliseconds.
    if (r.kind === "uuid7") for (let i = 0; i < 6; i++) b[i] = Math.floor(now / 2 ** (8 * (5 - i))) % 256;
    b[6] = (b[6]! & 0x0f) | (r.kind === "uuid4" ? 0x40 : 0x70);
    b[8] = (b[8]! & 0x3f) | 0x80;
    return uuid(b);
  }
  const s = btoa(String.fromCharCode(...b));
  return r.kind === "base64" ? s : s.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

/** Random bits in it: what somebody guessing has to get right. */
export function bits(r: Recipe): number {
  if (r.kind === "uuid4") return 122;
  if (r.kind === "uuid7") return 74;
  return r.kind === "password" ? r.size * Math.log2(alphabet(r).length) : r.size * 8;
}

/** Guesses a second when somebody has the hash of it and a rack of graphics cards. An assumption, and said as one. */
export const GUESSES = 1e12;
/** How long half of all possibilities take at `GUESSES` a second. */
export function timeToGuess(b: number): string {
  const s = 2 ** (b - 1) / GUESSES;
  if (s < 1) return "less than a second";
  const units: [number, string][] = [[60, "second"], [60, "minute"], [24, "hour"], [365.25, "day"], [Infinity, "year"]];
  let n = s;
  for (const [size, name] of units) {
    if (n >= size) {
      n /= size;
      continue;
    }
    if (name === "year" && n >= 1e6) {
      const e = Math.floor(Math.log10(n));
      const words: [number, string][] = [[6, "million"], [9, "billion"], [12, "trillion"]];
      const w = words.findLast(([p]) => e >= p)!;
      return e < 15 ? `${Math.round(n / 10 ** w[0]).toLocaleString("en-US")} ${w[1]} years` : `a 1 with ${e} zeros after it, in years`;
    }
    const r = n < 10 ? Math.round(n * 10) / 10 : Math.round(n);
    return `${r.toLocaleString("en-US")} ${name}${r === 1 ? "" : "s"}`;
  }
  return "";
}
export const strength = (b: number) => (b < 50 ? "weak" : b < 72 ? "fine for a login" : b < 112 ? "strong" : "strong enough for any key");

/** The same made in a terminal. */
export function inTerminal(r: Recipe): string {
  if (r.kind === "hex") return `openssl rand -hex ${r.size}`;
  if (r.kind === "base64") return `openssl rand -base64 ${r.size}${r.size > 48 ? " | tr -d '\\n'" : ""}`;
  if (r.kind === "base64url") return `openssl rand -base64 ${r.size} | tr '+/' '-_' | tr -d '=\\n'`;
  if (r.kind === "uuid4") return "uuidgen | tr A-Z a-z";
  if (r.kind === "uuid7") return "python3.14 -c 'import uuid; print(uuid.uuid7())'";
  // A - in the middle of tr's list would be a range, so it goes last.
  const set = alphabet(r);
  const chars = r.clear || r.symbols ? set.replace("-", "") + (set.includes("-") ? "-" : "") : "A-Za-z0-9";
  return `LC_ALL=C tr -dc '${chars}' </dev/urandom | head -c ${r.size}`;
}
