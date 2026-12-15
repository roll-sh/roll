/**
 * A file's search matches with the lines around them (the API's `before`/`after`), as the rows a
 * result shows: runs of lines, each match marked, a gap between runs that don't touch.
 */
import type { SearchMatch } from "./code-api";

export type ContextRow = { gap: true } | { gap?: false; line: number; text: string; hit: boolean };

export function contextRows(matches: SearchMatch[]): ContextRow[] {
  const rows = new Map<number, { text: string; hit: boolean }>();
  for (const m of matches) {
    (m.before ?? []).forEach((t, i) => rows.has(m.line - (m.before!.length - i)) || rows.set(m.line - (m.before!.length - i), { text: t, hit: false }));
    rows.set(m.line, { text: m.text, hit: true });
    (m.after ?? []).forEach((t, i) => rows.has(m.line + i + 1) || rows.set(m.line + i + 1, { text: t, hit: false }));
  }
  // Results without context read as before: one row a match, no gaps.
  const withContext = matches.some((m) => m.before?.length || m.after?.length);
  const out: ContextRow[] = [];
  let last = -1;
  for (const line of [...rows.keys()].sort((a, b) => a - b)) {
    if (withContext && last !== -1 && line > last + 1) out.push({ gap: true });
    out.push({ line, ...rows.get(line)! });
    last = line;
  }
  return out;
}
