/**
 * The bulk paste's preview: a `.env` file read the way the server reads it (`lib/dotenv.ts`, which
 * follows crates/roll-secrets-ref's `parse_dotenv` rule for rule), and what importing it would do
 * to the folder's current secrets. The import itself is the server's (`POST …/import`).
 */

import { readDotenv, type DotenvEntry } from "./dotenv";
import type { Secret } from "./secrets-api";

export type { DotenvEntry };

const VALUE_MAX = 64 * 1024;

/**
 * The entries in order (a key set twice keeps its first place and its last value), the lines that
 * can't be read (1-based, and why), and `dotenv`: the text to import, without those lines, so one
 * bad line skips itself instead of blocking the rest.
 */
export function parseDotenv(text: string): { entries: DotenvEntry[]; errors: string[]; dotenv: string } {
  const out: DotenvEntry[] = [];
  const at = new Map<string, number>();
  const errors: string[] = [];
  const drop = new Set<number>();
  for (const read of readDotenv(text)) {
    if ("error" in read) {
      errors.push(`line ${read.line}: ${read.error}`);
      drop.add(read.line);
      continue;
    }
    if (new TextEncoder().encode(read.value).length > VALUE_MAX) {
      errors.push(`line ${read.line}: a value is at most 64 KiB`);
      for (let l = read.line; l <= read.endLine; l++) drop.add(l);
      continue;
    }
    const i = at.get(read.key);
    if (i === undefined) {
      at.set(read.key, out.length);
      out.push(read);
    } else out[i] = read;
  }
  // Line breaks as written (`\r\n` stays): only the bad lines go.
  const dotenv = drop.size ? text.split("\n").filter((_, i) => !drop.has(i + 1)).join("\n") : text;
  return { entries: out, errors, dotenv };
}

/**
 * A JSON export (Doppler's `secrets download`, Infisical's `export --format=json`), read as the
 * server's `from_json` reads it: an object of `KEY: value`, or an array of `{key, value,
 * comment?}`. Only the keys and comments matter here: the server imports the JSON itself. Null
 * when the text isn't JSON of either shape.
 */
export function parseJsonExport(text: string): { entries: DotenvEntry[]; json: unknown } | null {
  const t = text.trim();
  if (!t.startsWith("{") && !t.startsWith("[")) return null;
  let json: unknown;
  try {
    json = JSON.parse(t);
  } catch {
    return null;
  }
  const entry = (key: string, i: number, comment = ""): DotenvEntry => ({ line: i + 1, endLine: i + 1, key, value: "", comment, from: 0, to: 0 });
  if (Array.isArray(json)) {
    if (!json.every((x) => x && typeof x === "object" && typeof x.key === "string")) return null;
    return { entries: json.map((x, i) => entry(x.key, i, typeof x.comment === "string" ? x.comment : "")), json };
  }
  if (json && typeof json === "object") return { entries: Object.keys(json).map((k, i) => entry(k, i)), json };
  return null;
}

/**
 * What an entry does on import: `new` adds the key (`over` names where the key showed up from
 * before, when it was imported or inherited and the folder gets its own value), `replace` writes a
 * new version of the folder's own key (with `overwrite`), `skip` leaves it (without).
 */
export type ImportRow = { key: string; line: number; action: "new" | "replace" | "skip"; over?: string };

/** The preview of importing `entries` into a folder whose secrets are `current`, as the server decides it. */
export function previewImport(entries: DotenvEntry[], current: Secret[], overwrite: boolean): ImportRow[] {
  const own = new Set(current.filter((s) => s.source.kind === "own").map((s) => s.key));
  const inherited = new Map(
    current
      .filter((s) => s.source.kind !== "own")
      .map((s) => [s.key, s.source.kind === "import" ? `imported from ${s.source.environment}${s.source.path === "/" ? "" : s.source.path}` : `from ${s.source.kind === "base" ? s.source.environment : ""}`] as const),
  );
  return entries.map((e) => {
    if (own.has(e.key)) return { key: e.key, line: e.line, action: overwrite ? "replace" : "skip" };
    const over = inherited.get(e.key);
    return over ? { key: e.key, line: e.line, action: "new", over } : { key: e.key, line: e.line, action: "new" };
  });
}
