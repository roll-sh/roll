import type { LineSelection } from "@/lib/review";

/**
 * Links into a diff: `#diff-<path>` is a file, `#diff-<path>:R12` a line of its new side (`L` the
 * old side's) and `:R12-R18` a range. The path is URI-encoded, so the last `:` is the line's.
 */
export function diffHash(path: string, line?: LineSelection | null): string {
  const base = `#diff-${encodeURIComponent(path)}`;
  if (!line) return base;
  const s = line.side === "old" ? "L" : "R";
  return line.end > line.start ? `${base}:${s}${line.start}-${s}${line.end}` : `${base}:${s}${line.start}`;
}

/** A diff link's file and lines, or null when the hash isn't one (or doesn't decode). */
export function parseDiffHash(hash: string): { path: string; line: LineSelection | null } | null {
  if (!hash.startsWith("#diff-")) return null;
  const m = /^(.+?)(?::([LR])(\d+)(?:-\2?(\d+))?)?$/.exec(hash.slice(6));
  if (!m) return null;
  let path: string;
  try {
    path = decodeURIComponent(m[1]);
  } catch {
    return null;
  }
  if (!m[2]) return { path, line: null };
  const a = Number(m[3]);
  const b = m[4] ? Number(m[4]) : a;
  if (a < 1 || b < 1) return { path, line: null };
  return { path, line: { path, side: m[2] === "L" ? "old" : "new", start: Math.min(a, b), end: Math.max(a, b) } };
}
