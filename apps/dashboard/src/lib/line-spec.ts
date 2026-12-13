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

/**
 * A finder query with its line apart, as stack traces, compilers and grep write it:
 * `src/app.ts:12`, `:12-20`, `:12:5` (a column, dropped), `:12:` (grep -n), `#L12` or `#L12-L20`.
 */
export function splitLine(typed: string): { query: string; lines: string | null } {
  const m = /^(.*?)(?::(\d+)(?:-(\d+))?(?::\d*)?|#L(\d+)(?:-L?(\d+))?)\s*$/.exec(typed);
  if (!m || !m[1].trim()) return { query: typed, lines: null };
  const [a, b] = m[2] ? [m[2], m[3]] : [m[4], m[5]];
  return { query: m[1], lines: b ? `${a}-${b}` : a };
}

/** The address's hash for a range: `#L12`, `#L12-L20`. */
export const linesHash = ([a, b]: Lines) => (a === b ? `#L${a}` : `#L${a}-L${b}`);
