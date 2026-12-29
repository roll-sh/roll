/** A landing blocker in words (the merge queue's view, `lib/queue.ts`), on its own: every repo page shows them. */

import type { Blocker } from "./code-api";

/** `ready`: mark it ready · `approve`: approve running it · `review`: go to the review composer. */
export type BlockerAction = "ready" | "approve" | "review" | "visual" | null;

export interface BlockerCopy {
  title: string;
  /** The server's own words, which name the specifics (which checks, which state). */
  detail: string;
  /** What would clear it from the page, if anything. */
  action: BlockerAction;
}

/** Plain, actionable copy per blocker kind; unknown kinds read by their message. */
export function blockerCopy(b: Blocker): BlockerCopy {
  switch (b.kind) {
    case "state":
      return { title: "Not open", detail: b.message, action: null };
    case "draft":
      return { title: "Draft", detail: "Mark it ready when it's done, then queue it.", action: "ready" };
    case "untrusted":
      return {
        title: "Needs approval to run",
        detail: "It came from outside the repo's writers. A writer approves running this revision; a new revision needs approving again.",
        action: "approve",
      };
    case "checks":
      return { title: "Checks haven't passed", detail: b.message, action: null };
    case "needs_approval":
      return { title: "Needs approval", detail: b.message, action: "review" };
    case "needs_codeowner":
      return { title: "Needs a code owner's approval", detail: b.message, action: "review" };
    case "rules_unread":
      return { title: "A landing rule couldn't be read", detail: b.message, action: null };
    case "paths_unknown":
      return { title: "Too far from the default branch", detail: b.message, action: null };
    case "changes_requested":
      return { title: "Changes requested", detail: b.message, action: null };
    case "unresolved_threads":
      return { title: "Unresolved threads", detail: b.message, action: null };
    case "review_pending":
      return { title: "Review pending", detail: b.message, action: null };
    case "review_required":
      return { title: "Review required", detail: b.message, action: null };
    case "base_branch":
      return { title: "Merged on its host", detail: b.message, action: null };
    case "visual":
      return { title: "Visual change to accept", detail: b.message, action: "visual" };
    case "secret_leak":
      return { title: "Adds a secret's value", detail: b.message, action: null };
    case "secret_unstored":
      return { title: "Adds a credential roll secrets doesn't hold", detail: b.message, action: null };
    case "secret_unread":
      return { title: "roll secrets couldn't be asked", detail: b.message, action: null };
    case "strict":
      return { title: "Protected paths: every check must pass first", detail: b.message, action: null };
    default:
      return { title: b.message, detail: "", action: null };
  }
}
