import type { Change, ChangeHistoryEvent, ChangeRevision, Review } from "@/lib/code-api";
import { rebased, revisionSpan } from "@/lib/revisions";

/**
 * What happened to a pull request besides its comments, for its conversation (GitHub's timeline):
 * each push after the first, each review, what its history kept (labels, title, draft, the queue,
 * closing and reopening) and its landing.
 */
export type ChangeEvent =
  | { kind: "push"; id: string; at: number; revision: number; head: string; summary: string; rebased: boolean; showable: boolean; by: ChangeRevision["by"] }
  | { kind: "review"; id: string; at: number; review: Review }
  | { kind: "landed"; id: string; at: number; as: string; by?: string }
  | { kind: "closed"; id: string; at: number; by?: string }
  | { kind: "history"; id: string; at: number; event: ChangeHistoryEvent };

export function changeEvents(
  c: Pick<Change, "state" | "landed_as" | "updated_at" | "ended_at" | "ended_by">,
  revisions: readonly ChangeRevision[],
  reviews: readonly Review[] | null | undefined,
  history: readonly ChangeHistoryEvent[] = [],
): ChangeEvent[] {
  const out: ChangeEvent[] = [];
  for (const h of history) out.push({ kind: "history", id: `history-${h.seq}`, at: h.at, event: h });
  // The first revision is the pull request being opened; oldest first (a sort keeps ties in order).
  for (const r of [...revisions].sort((a, b) => a.revision - b.revision)) {
    if (r.revision < 2) continue;
    // Its changes are a click away only where the push before it is read (a long list's first page).
    const showable = revisionSpan(revisions, { from: r.revision, to: r.revision }) !== null;
    out.push({ kind: "push", id: `push-${r.revision}`, at: r.created_at, revision: r.revision, head: r.head, summary: r.summary ?? "", rebased: rebased(revisions, r), showable, by: r.by });
  }
  for (const r of reviews ?? []) out.push({ kind: "review", id: `event-${r.id}`, at: r.created_at, review: r });
  // When it ended, kept apart from `updated_at` (which edits and a mirror's webhooks move); a change
  // that ended before that was kept has only its last update.
  const ended = c.ended_at ?? c.updated_at;
  if (c.state === "landed" && c.landed_as) out.push({ kind: "landed", id: "landed", at: ended, as: c.landed_as, by: c.ended_by });
  // A close its history keeps says itself (each close and reopen, in turn).
  else if (c.state === "closed" && !history.some((h) => h.kind === "closed")) out.push({ kind: "closed", id: "closed", at: ended, by: c.ended_by });
  return out.sort((a, b) => a.at - b.at);
}
