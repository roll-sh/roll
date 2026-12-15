import type { Change, ChangeRevision, Review } from "@/lib/code-api";

/**
 * What happened to a pull request besides its comments, for its conversation (GitHub's timeline):
 * each push after the first, each review, and its landing or closing. Labels, draft and the queue
 * keep only their latest state, so they aren't here.
 */
export type ChangeEvent =
  | { kind: "push"; id: string; at: number; revision: number; head: string; summary: string; rebased: boolean }
  | { kind: "review"; id: string; at: number; review: Review }
  | { kind: "landed"; id: string; at: number; as: string }
  | { kind: "closed"; id: string; at: number };

export function changeEvents(c: Pick<Change, "state" | "landed_as" | "updated_at">, revisions: readonly ChangeRevision[], reviews: readonly Review[] | null | undefined): ChangeEvent[] {
  const out: ChangeEvent[] = [];
  // The first revision is the pull request being opened; oldest first (a sort keeps ties in order).
  const sorted = [...revisions].sort((a, b) => a.revision - b.revision);
  sorted.forEach((r, i) => {
    // On another base than the push before it: a rebase (or a merged default branch).
    const rebased = i > 0 && sorted[i - 1].revision === r.revision - 1 && sorted[i - 1].base !== r.base;
    if (r.revision > 1) out.push({ kind: "push", id: `push-${r.revision}`, at: r.created_at, revision: r.revision, head: r.head, summary: r.summary ?? "", rebased });
  });
  for (const r of reviews ?? []) out.push({ kind: "review", id: `event-${r.id}`, at: r.created_at, review: r });
  // A landed or closed pull request changes no more: its last update is when.
  if (c.state === "landed" && c.landed_as) out.push({ kind: "landed", id: "landed", at: c.updated_at, as: c.landed_as });
  else if (c.state === "closed") out.push({ kind: "closed", id: "closed", at: c.updated_at });
  return out.sort((a, b) => a.at - b.at);
}
