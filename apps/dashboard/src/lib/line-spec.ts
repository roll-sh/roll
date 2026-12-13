/**
 * Lines asked for by hand: `12` or `12-20` in a file's Go to line box (`l`), and a trailing `:12`
 * (or `:12-20`) after a path in the file finder, as editors take it. Pure, so it's unit-tested.
 */

export type Lines = [number, number];

/** `12` or `12-20` (spaces and a `L` allowed, either order) → a range inside 1…max; null otherwise. */
export function parseLines(typed: string, max: number): Lines | null {
  const m = /^\s*L?(\d+)\s*(?:[-–:]\s*L?(\d+))?\s*$/i.exec(typed);
  if (!m || max < 1) return null;
  const a = Number(m[1]);
  const b = m[2] ? Number(m[2]) : a;
  if (a < 1 && b < 1) return null;
  const clamp = (n: number) => Math.min(max, Math.max(1, n));
  return [clamp(Math.min(a, b)), clamp(Math.max(a, b))];
}

/** A finder query with its line apart: `src/app.ts:12` → `src/app.ts` and `12`. */
export function splitLine(typed: string): { query: string; lines: string | null } {
  const m = /^(.*?):(\d+(?:-\d+)?)\s*$/.exec(typed);
  return m && m[1].trim() ? { query: m[1], lines: m[2] } : { query: typed, lines: null };
}

/** The address's hash for a range: `#L12`, `#L12-L20`. */
export const linesHash = ([a, b]: Lines) => (a === b ? `#L${a}` : `#L${a}-L${b}`);
