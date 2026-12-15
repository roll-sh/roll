import type { ChangeRevision } from "@/lib/code-api";

/** Revisions picked on a pull request's page: one (what that push changed) or a range. */
export type RevisionPick = { from: number; to: number };

/** Clicking a revision picks it; shift-click extends the pick to a range (as a line's). */
export function pickRevision(prev: RevisionPick | null, rev: number, extend: boolean): RevisionPick {
  if (!extend || !prev) return { from: rev, to: rev };
  const anchor = rev < prev.from ? prev.to : prev.from;
  return { from: Math.min(anchor, rev), to: Math.max(anchor, rev) };
}

/**
 * The trees a pick compares: from the head before its first revision (from revision 1, the last's
 * base) to its last's head. `baseMoved`: the two sit on different bases (a rebase or a merged default branch
 * between them), so the diff holds what the base changed too. Null when a revision isn't loaded.
 */
export function revisionSpan(revs: readonly ChangeRevision[], pick: RevisionPick): { from: string; to: string; baseMoved: boolean } | null {
  const at = (n: number) => revs.find((r) => r.revision === n);
  const first = at(pick.from);
  const last = at(pick.to);
  const before = pick.from > 1 ? at(pick.from - 1) : null;
  if (!first || !last || (pick.from > 1 && !before)) return null;
  // From the first revision: everything the last one holds, on its own base (a rebase since
  // revision 1 isn't the change's).
  if (!before) return { from: last.base, to: last.head, baseMoved: false };
  return { from: before.head, to: last.head, baseMoved: before.base !== last.base };
}

/** A pick as "revision 3" or "revisions 2–4". */
export const pickLabel = (p: RevisionPick) => (p.from === p.to ? `revision ${p.from}` : `revisions ${p.from}–${p.to}`);

/** Whether a revision sits on another base than the one before it (a rebase, a merged main). */
export function rebased(revisions: readonly ChangeRevision[], r: ChangeRevision) {
  const before = revisions.find((x) => x.revision === r.revision - 1);
  return !!before && before.base !== r.base;
}
