/**
 * The bulk paste's preview: a `.env` file read the way the server reads it (`lib/dotenv.ts`, which
 * follows crates/roll-secrets-ref's `parse_dotenv` rule for rule), and what importing it would do
 * to the folder's current secrets. The import itself is the server's (`POST …/import`).
 */

import { readDotenv, type DotenvEntry } from "./dotenv";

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
