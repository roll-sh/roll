/**
 * The merge queue's view logic, kept pure so it can be tested: lanes, wait times, headlines,
 * blocker copy and what a land answer means. The contract is docs/code/http-api.md "Merge queue".
 */

import type { Blocker, CodeInfo, LandPolicy, LandResult, Queue, QueueBatch, QueueEntry, QueueEvent, QueueState, Repo, RepoStats } from "./code-api";
import { shortId } from "./code-names";

// ── permissions ──

export { canManageRepo, canWrite, isAdmin } from "./code-perms";

// ── blockers and live summaries (their own small modules: the repo pages load them) ──

export { blockerCopy, type BlockerAction, type BlockerCopy } from "./queue-blockers";
export { queueBusy, shouldPlayLanding, summaryFromEvent, summaryFromStats, type QueueSummary } from "./queue-live";
import { queueBusy } from "./queue-live";

// ── landing ──

/** The land button's verb under a repo's policy. */
export function landVerb(policy: LandPolicy | "required_checks") {
  return policy === "post_merge" ? "Land" : "Add to queue";
}

export interface LandSummary {
  tone: "ok" | "accent" | "danger";
  text: string;
}

/** One line for what a land, enqueue or bypass answered. */
export function landSummary(r: LandResult): LandSummary {
  switch (r.status) {
    case "landed":
      return { tone: "ok", text: `Landed as ${shortId(r.changeset)}` };
    case "queued":
      return { tone: "accent", text: r.position ? `Queued at position ${r.position}` : "Queued" };
    case "conflict": {
      const n = r.paths.length;
      return { tone: "danger", text: `Conflicts in ${n} file${n === 1 ? "" : "s"}` };
    }
    case "blocked": {
      const n = r.blockers.length;
      return { tone: "danger", text: n ? `Can't queue yet: ${n} blocker${n === 1 ? "" : "s"}` : r.error };
    }
  }
}

// ── the queue ──

export interface Lanes {
  /** In the batch being tested, in landing order. */
  batch: QueueEntry[];
  urgent: QueueEntry[];
  normal: QueueEntry[];
}

/** Entries split into the batch in flight and the two waiting lanes, keeping the queue's order. */
export function queueLanes(q: Pick<Queue, "batch" | "entries">): Lanes {
  const inBatch = new Set(q.batch?.changes ?? []);
  const order = new Map((q.batch?.changes ?? []).map((id, i) => [id, i]));
  const batch = q.entries.filter((e) => inBatch.has(e.change)).sort((a, b) => (order.get(a.change) ?? 0) - (order.get(b.change) ?? 0));
  const rest = q.entries.filter((e) => !inBatch.has(e.change));
  return { batch, urgent: rest.filter((e) => e.lane === "urgent"), normal: rest.filter((e) => e.lane !== "urgent") };
}

/** How long an entry waited: until now while queued, until it left otherwise. */
export function waitSeconds(e: Pick<QueueEntry, "enqueued_at" | "finished_at">, now: number) {
  return Math.max(0, (e.finished_at ?? now) - e.enqueued_at);
}

/** `12s`, `4m`, `1h 3m`. */
export function formatWait(s: number) {
  if (!Number.isFinite(s) || s < 0) return "—";
  if (s < 60) return `${Math.floor(s)}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  return m ? `${h}h ${m}m` : `${h}h`;
}

const doing: Record<QueueBatch["state"], (n: number) => string> = {
  testing: (n) => (n === 1 ? "Testing 1 pull request" : `Testing ${n} together`),
  bisecting: (n) => `Finding which of ${n} broke it`,
  landing: (n) => `Landing ${n}`,
};

/** The queue in a few words, for the page's heading. */
export function queueHeadline(q: Pick<Queue, "state" | "paused" | "batch" | "stats">) {
  const waiting = q.stats.depth - (q.batch?.changes.length ?? 0);
  const tail = waiting > 0 ? `, ${waiting} waiting` : "";
  if (q.batch) return `${doing[q.batch.state](q.batch.changes.length)}${tail}${q.paused ? ", then it pauses" : ""}`;
  if (q.paused) return `Paused${tail}`;
  return waiting > 0 ? `${waiting} waiting` : "Nothing is waiting";
}

/** Whether the queue is doing something worth the accent (and the mark). */

export interface BatchSegment {
  change: string;
  number: number | null;
  title: string;
  /** In the prefix the running test covers. */
  tested: boolean;
}

/**
 * The batch as a row of segments in landing order. While bisecting, the server tests a prefix of
 * it (`testing_prefix`): `split` is where that prefix ends, and the segments after it wait.
 */
export function batchSegments(batch: QueueBatch, entries: QueueEntry[]): { segments: BatchSegment[]; split: number | null } {
  const byChange = new Map(entries.map((e) => [e.change, e]));
  const n = batch.changes.length;
  const prefix = batch.testing_prefix;
  const split = batch.state === "bisecting" && prefix != null && prefix > 0 && prefix < n ? prefix : null;
  const segments = batch.changes.map((change, i) => {
    const e = byChange.get(change);
    return { change, number: e?.number ?? null, title: e?.title ?? change, tested: split == null || i < split };
  });
  return { segments, split };
}

/** Audit actions in words. */
export function auditLabel(action: string) {
  switch (action) {
    case "queue_bypass":
      return "landed past the queue";
    case "queue_pause":
      return "paused the queue";
    case "queue_resume":
      return "resumed the queue";
    case "queue_lane":
      return "moved a pull request to another lane";
    case "approve_run":
      return "approved a run";
    case "review_bypass":
      return "landed past review";
    case "review_dismiss":
      return "dismissed a review";
    case "review_settings":
      return "changed review settings";
    case "review_app_create":
      return "registered a review app";
    case "review_app_update":
      return "updated a review app";
    case "review_app_rotate":
      return "rotated a review app's credentials";
    case "review_app_delete":
      return "deleted a review app";
    case "preview_bypass":
      return "landed past its previews rules";
    default:
      return action.replace(/_/g, " ");
  }
}
