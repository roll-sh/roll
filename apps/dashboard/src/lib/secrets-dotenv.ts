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
 * The entries in order (a key set twice keeps its first place and its last value), or the first
 * bad line (1-based) and why, with the entries before it.
 */
export function parseDotenv(text: string): { entries: DotenvEntry[]; error: string | null } {
  const out: DotenvEntry[] = [];
  for (const read of readDotenv(text)) {
    if ("error" in read) return { entries: out, error: `line ${read.line}: ${read.error}` };
    if (new TextEncoder().encode(read.value).length > VALUE_MAX) return { entries: out, error: `line ${read.line}: a value is at most 64 KiB` };
    const at = out.findIndex((e) => e.key === read.key);
    if (at >= 0) out[at] = read;
    else out.push(read);
  }
  return { entries: out, error: null };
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
