/**
 * What a working bot is doing, in a word its head can act out (docs/code/bots.md §10.1): its eyes
 * run along lines while it reads, it looks around while it searches, it nods over the keys while
 * it edits, leans in while a command runs, and its mouth moves while it writes. Pure, from the
 * live step (`SessionLive.step`), so a caller passes `activity={activityOf(live?.step)}`.
 */

import type { LiveStep } from "./bots-api";

export type Activity = "reading" | "searching" | "editing" | "running" | "writing";

/**
 * The activity a live step shows, or null for the plain busy pose: no step (it's thinking, or
 * between steps), a step that has ended, or one whose kind says nothing a face can act out (a
 * review that isn't reading, `other`). Its report (roll's `report` tool) is writing.
 */
export function activityOf(step: Pick<LiveStep, "kind" | "arg" | "status"> | null | undefined): Activity | null {
  if (!step || step.status !== "running") return null;
  switch (step.kind) {
    case "read":
    case "web":
    case "review":
      return "reading";
    case "search":
      return "searching";
    case "edit":
      return "editing";
    case "command":
    case "test":
    case "push":
      return "running";
    case "comment":
      return "writing";
    default:
      return /^(mcp__roll__)?report$/i.test(step.arg) ? "writing" : null;
  }
}
