/**
 * A pending review's line comments, carried to a new revision of the change (as the server
 * carries threads, `review/lines.rs`): a comment's lines go where they are now when every one of
 * them is unchanged and still together, else it's outdated (kept to copy, never sent).
 */
import { diffLines } from "./diff";
import type { DraftComment, PendingReview } from "./review";

/** Lines `start..=end` (1-based) of `old` in `now`, or null when any of them changed. */
export function carryLines(old: string, now: string, start: number, end: number): [number, number] | null {
  if (old === now) return [start, end];
  const at = new Map<number, number>();
  for (const l of diffLines(old, now)) if (l.kind === "ctx" && l.old != null && l.new != null) at.set(l.old, l.new);
  let prev: number | null = null;
  for (let l = start; l <= end; l++) {
    const m = at.get(l);
    if (m == null || (prev != null && m !== prev + 1)) return null;
    prev = m;
  }
  const s = at.get(start)!;
  return [s, s + (end - start)];
}

/**
 * `p`'s comments on the new side moved from the file at `from` to the file at `to` (`read(rev,
 * path)` the file's text, null when it isn't there), at revision `revision`. The old side's stay:
 * it's the merge base, which a new revision seldom moves (the API refuses a line that isn't there).
 */
export async function carryDrafts(p: PendingReview, revision: number, from: string, to: string, read: (rev: string, path: string) => Promise<string | null>): Promise<PendingReview> {
  const texts = new Map<string, Promise<[string | null, string | null]>>();
  const both = (path: string) => {
    let t = texts.get(path);
    if (!t) texts.set(path, (t = Promise.all([read(from, path), read(to, path)])));
    return t;
  };
  const comments = await Promise.all(
    p.comments.map(async (c): Promise<DraftComment> => {
      if (c.outdated || (c.side ?? "new") !== "new") return c;
      const [old, now] = await both(c.path);
      if (now == null) return { ...c, outdated: true };
      // On the whole file: where the file still is.
      if (c.line === 0) return c;
      const moved = old == null ? null : carryLines(old, now, c.start_line ?? c.line, c.line);
      if (!moved) return { ...c, outdated: true };
      const [s, e] = moved;
      return { ...c, line: e, ...(c.start_line != null ? { start_line: s } : {}) };
    }),
  );
  return { ...p, revision, comments };
}
