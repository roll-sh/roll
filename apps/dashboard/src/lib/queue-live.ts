/** The merge queue's live summary (the repo header's strip), on its own: every repo page shows it. */

import type { QueueEvent, QueueState, RepoStats } from "./code-api";

export function queueBusy(state: QueueState) {
  return state === "testing" || state === "bisecting" || state === "landing";
}

export interface QueueSummary {
  depth: number;
  state: QueueState;
  /** Changes in the batch in flight; null when nothing is being tested. */
  batchSize: number | null;
}

export function summaryFromEvent(e: QueueEvent): QueueSummary {
  return { depth: e.depth, state: e.state, batchSize: e.batch ? e.batch.changes.length : null };
}

/** The summary a page can show before the first queue event: the repo's own stats. */
export function summaryFromStats(stats: Pick<RepoStats, "queue_depth" | "queue_batch">): QueueSummary {
  const batch = stats.queue_batch ?? 0;
  return { depth: stats.queue_depth, state: batch > 0 ? "testing" : "idle", batchSize: batch > 0 ? batch : null };
}

/** The public strip's queue words, e.g. "12 in queue · landing batch of 8"; null when there's nothing to say. */
export function queueStripText(s: QueueSummary | null) {
  if (!s) return null;
  const parts: string[] = [];
  if (s.depth > 0) parts.push(`${s.depth} in queue`);
  if (s.batchSize && queueBusy(s.state)) parts.push(`${s.state} batch of ${s.batchSize}`);
  return parts.length ? parts.join(" · ") : null;
}

/**
 * Whether a queue event should play `deploying` on the shared mark: only while a batch lands, only
 * when the mark is idle, and at most once per `everyMs`, so a busy queue never flashes.
 */
export function shouldPlayLanding(e: Pick<QueueEvent, "state">, markState: string, now: number, last: number, everyMs: number) {
  return e.state === "landing" && markState === "idle" && now - last >= everyMs;
}

