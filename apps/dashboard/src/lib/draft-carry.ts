/**
 * A pending review's line comments, carried to a new revision of the change (as the server
 * carries threads, `review/lines.rs`): a comment's lines go where the same lines, together, are
 * now, else it's outdated (kept to copy, never sent).
 */
import type { DraftComment, PendingReview } from "./review";

/** Files over this aren't read to carry comments (theirs are outdated). */
export const CARRY_MAX_BYTES = 2_000_000;

/**
 * Lines `start..=end` (1-based) of `old` in `now`: where the same lines stand together, the one
 * nearest where the lines both files have once each (anchors) put them; null when they don't.
 */
export function carryLines(old: string, now: string, start: number, end: number): [number, number] | null {
  if (old === now) return [start, end];
  const a = old.replace(/\r\n/g, "\n").split("\n");
  const b = now.replace(/\r\n/g, "\n").split("\n");
  if (start < 1 || end < start || end > a.length) return null;
  const block = a.slice(start - 1, end);
  const found: number[] = [];
  for (let j = 0; j + block.length <= b.length; j++) if (b[j] === block[0] && block.every((l, k) => b[j + k] === l)) found.push(j + 1);
  if (found.length <= 1) return found.length ? [found[0], found[0] + (end - start)] : null;
  // Several places hold those lines: the one where the nearest anchor above says they went.
  const count = (xs: string[]) => xs.reduce((m, x) => m.set(x, (m.get(x) ?? 0) + 1), new Map<string, number>());
  const [ca, cb] = [count(a), count(b)];
  let shift = 0;
  for (let i = start - 2; i >= 0; i--) {
    if (ca.get(a[i]) === 1 && cb.get(a[i]) === 1) {
      shift = b.indexOf(a[i]) - i;
      break;
    }
  }
  const want = start + shift;
  const best = found.reduce((x, y) => (Math.abs(y - want) < Math.abs(x - want) ? y : x));
  return [best, best + (end - start)];
}

/** A file's text at a revision (`""` when `text` is false: only whether it's there): null when it
 *  isn't there, `"big"` past [`CARRY_MAX_BYTES`]. */
export type Read = (rev: string, path: string, text: boolean) => Promise<string | null | "big">;

/** Where each revision's comments are read: its head (the new side) and its base (the old). */
export type RevisionAt = (revision: number) => { head: string; base: string } | null;

/**
 * `p`'s comments written on older revisions than `revision`, each moved from its own revision's
 * file to `revision`'s: the new side between heads, the old side between bases (a merge of the
 * default branch moves it). A comment whose revision `at` can't say is left for a later pass;
 * none is left when every older one moved. A read that fails (not a missing file) throws: nothing
 * is marked for it.
 */
export async function carryDrafts(p: PendingReview, revision: number, at: RevisionAt, read: Read): Promise<{ pending: PendingReview; done: boolean }> {
  const to = at(revision);
  if (!to) return { pending: p, done: false };
  const texts = new Map<string, Promise<string | null | "big">>();
  const once = (rev: string, path: string, text = true) => {
    const key = `${rev}\0${path}\0${text}`;
    let t = texts.get(key);
    if (!t) texts.set(key, (t = read(rev, path, text)));
    return t;
  };
  let done = true;
  const comments = await Promise.all(
    p.comments.map(async (c): Promise<DraftComment> => {
      const from = c.revision ?? p.revision;
      if (c.outdated || from >= revision) return c;
      const was = at(from);
      if (!was) {
        done = false;
        return c;
      }
      const old = (c.side ?? "new") === "old";
      const [a, b] = old ? [was.base, to.base] : [was.head, to.head];
      if (a === b) return { ...c, revision };
      // On the whole file: where the file still is (its bytes never read).
      if (c.line === 0) return (await once(b, c.path, false)) === null ? { ...c, outdated: true } : { ...c, revision };
      const now = await once(b, c.path);
      if (now === null || now === "big") return { ...c, outdated: true };
      const then = await once(a, c.path);
      const moved = then === null || then === "big" ? null : carryLines(then, now, c.start_line ?? c.line, c.line);
      if (!moved) return { ...c, outdated: true };
      const [s, e] = moved;
      return { ...c, line: e, ...(c.start_line != null ? { start_line: s } : {}), revision };
    }),
  );
  return { pending: { ...p, comments, revision: done ? revision : p.revision }, done };
}
