/**
 * roll CI's run records in words a person reads (docs/code/ci-runs.md): what was decided about a
 * check and why, how it ended, how long it took, what it cost, and who may cancel or rerun it.
 * No React, so it's unit-tested (`ci-runs.test.ts`).
 */

import { ApiError, type CheckDecision, type DecisionKind, type Money, type Run, type RunStage, type RunStatus } from "./code-api";

const plural = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString("en-US")} ${n === 1 ? one : many}`;

/** A reason from the API without the label we already show (`skipped: nothing under…` → `nothing under…`). */
function bare(reason: string, kind: string): string {
  const r = reason.trim();
  const prefix = new RegExp(`^${kind.replace("_", "[ _]")}s?\\s*(?:to\\b[^:]*)?:\\s*`, "i");
  return r.replace(prefix, "");
}

const STAGE_WORD: Record<string, string> = { change: "the change", queue: "the merge queue", main: "the default branch", probe: "a probe" };

export interface DecisionWords {
  /** A few words: "ran", "skipped", "reused from run 12", "deferred to the merge queue", "retried". */
  label: string;
  /** The API's reason, in full, without repeating the label. */
  detail: string;
  /** The run whose pass stands for this one (reused, tested tree). */
  fromRun: number | null;
}

/** What roll CI decided about a check, from a change's check (`CheckDecision`) or a run (`Run.decision`). */
export function decisionWords(d: CheckDecision | Run["decision"], opts: { retried?: boolean } = {}): DecisionWords {
  const isRun = "retry_of" in d;
  const fromRun = isRun ? (d.from?.run ?? null) : (d.from_run ?? null);
  const retried = opts.retried || (isRun ? d.retry_of !== null : !!d.retried);
  const stage = isRun ? (d.from?.stage ?? null) : (d.stage ?? null);
  const reason = d.reason ?? "";
  switch (d.kind as DecisionKind) {
    case "run":
      if (isRun && d.rerun_by) return { label: `rerun by ${d.rerun_by}`, detail: bare(reason, "run"), fromRun: null };
      if (retried)
        return {
          label: "retried",
          detail: isRun && d.retry_of !== null ? `It failed in run ${d.retry_of} and its history says it's flaky, so it ran once more.` : "It failed, its history says it's flaky, and it ran once more.",
          fromRun: null,
        };
      return { label: !isRun && d.audit ? "ran to test roll's answer" : "ran", detail: bare(reason, "run"), fromRun: null };
    case "skipped":
      return { label: "skipped", detail: bare(reason, "skipped"), fromRun };
    case "reused":
      // No file its run used changed (docs/code/proofs.md).
      if (/^still valid:/i.test(reason)) return { label: "still valid", detail: bare(reason, "still valid"), fromRun };
      return { label: fromRun !== null ? `reused from run ${fromRun}` : "reused a pass", detail: bare(reason, "reused"), fromRun };
    case "tested_tree":
      return { label: fromRun !== null ? `same tree passed in run ${fromRun}` : "same tree already passed", detail: bare(reason, "tested_tree"), fromRun };
    case "deferred":
      return { label: `deferred to ${STAGE_WORD[stage ?? "queue"] ?? stage}`, detail: bare(reason, "deferred"), fromRun: null };
    case "blocked":
      return { label: "blocked", detail: bare(reason, "blocked"), fromRun: null };
    case "removed":
      return { label: "removed", detail: bare(reason, "removed") || "roll.toml no longer declares it.", fromRun: null };
    default:
      return { label: String(d.kind), detail: reason, fromRun };
  }
}

export type Tone = "ok" | "danger" | "busy" | "muted";

/** How a run ended (or where it is), in a few words, with its tone. */
export function outcomeWords(run: Pick<Run, "status" | "outcome">): { label: string; tone: Tone } {
  const o = run.outcome;
  if (!o) {
    if (run.status === "queued") return { label: "waiting to start", tone: "busy" };
    if (run.status === "running") return { label: "running", tone: "busy" };
    return { label: run.status, tone: "muted" };
  }
  switch (o.kind) {
    case "passed":
      return { label: "passed", tone: "ok" };
    case "failed":
      return { label: o.exit_code !== null ? `failed (exit ${o.exit_code})` : "failed", tone: "danger" };
    case "timed_out":
      return { label: "timed out", tone: "danger" };
    case "out_of_memory":
      return { label: "ran out of memory", tone: "danger" };
    case "couldnt_run":
      if (o.whose === "roll") return { label: "roll couldn't run it", tone: "danger" };
      return { label: o.about ? `couldn't run: its roll.toml's ${o.about === "table" ? "table" : o.about}` : "couldn't run: its roll.toml", tone: "danger" };
    case "cancelled":
      return { label: o.stopped_by === "roll" ? "cancelled by roll" : o.stopped_by ? `cancelled by ${o.stopped_by}` : "cancelled", tone: "muted" };
    case "lost":
      return { label: "lost (its node went away)", tone: "danger" };
    case "not_run":
      return { label: "not run", tone: "muted" };
    default:
      return { label: String(o.kind), tone: "muted" };
  }
}

/** Whether a run is still going (the log may grow, cancel may apply). */
export const isLive = (r: Pick<Run, "status">) => r.status === "queued" || r.status === "running";

/** `850 ms`, `12.4 s`, `3m 05s`, `1h 02m`. */
export function formatMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "—";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s < 10 ? s.toFixed(1) : Math.round(s)} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${String(Math.floor(s % 60)).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, "0")}m`;
}

/** How long it took: preparing plus running (the time it's charged for), once it started. */
export function runDuration(r: Pick<Run, "timings">): number | null {
  const t = r.timings;
  if (!t || (t.preparing_ms === null && t.running_ms === null)) return null;
  return (t.preparing_ms ?? 0) + (t.running_ms ?? 0);
}

/** Dollars from nano-dollars, as precise as a small amount needs: `$0.0045`, `$1.24`, `$0`. */
export function formatNanos(nanos: number): string {
  if (nanos === 0) return "$0";
  const usd = nanos / 1e9;
  if (Math.abs(usd) >= 1) return `$${usd.toFixed(2)}`;
  if (Math.abs(usd) >= 0.01) return `$${usd.toFixed(3)}`;
  // Sub-cent amounts keep two significant digits, so a 300 ms run doesn't read as $0.00.
  const digits = Math.min(9, Math.max(4, -Math.floor(Math.log10(Math.abs(usd))) + 1));
  return `$${usd.toFixed(digits).replace(/0+$/, "")}`;
}

/** A run that was free because its runner has no rates set (docs/code/ci-runs.md, "Metering"). */
export const noRates = (r: Pick<Run, "cost">) => r.cost?.free_kind === "no_rates";

/**
 * Which actions to offer on a run, for a viewer who `writes` to the repo. The API decides in the
 * end; this keeps the buttons off where it would only refuse:
 * - cancel: a change's own run that hasn't ended (never the merge queue's or the default branch's);
 * - rerun: a change's run that has ended, on a change still open; a fork's only once a writer
 *   approved its head (the API answers 403 otherwise, and asking for a rerun approves nothing).
 */
export function runActions(r: Pick<Run, "stage" | "status" | "change" | "trusted">, writes: boolean, change?: { open: boolean; approved?: boolean }): { cancel: boolean; rerun: boolean; needsApproval: boolean } {
  if (!writes || r.stage !== "change" || !r.change) return { cancel: false, rerun: false, needsApproval: false };
  const live = isLive(r);
  const open = change?.open ?? true;
  const needsApproval = !r.trusted && change?.approved === false;
  return { cancel: live, rerun: !live && open && !needsApproval, needsApproval: !live && open && needsApproval };
}

/** What the API's refusal of a cancel or rerun means, in words; null for an error to show as it is. */
export function actionRefusal(e: unknown, action: "cancel" | "rerun"): string | null {
  if (!(e instanceof ApiError)) return null;
  if (action === "cancel") {
    if (e.status === 409) return "It can't be cancelled: it already ended, or it's the merge queue's or the default branch's run (pause the queue or dequeue the change instead).";
    if (e.status === 403) return "Only people who can write to this repository can cancel its runs.";
    if (e.status === 404) return "There's no such run any more.";
    return null;
  }
  if (e.status === 409) return "It can't run again: only a change's checks rerun, and only while the change is open (not landed or closed).";
  if (e.status === 403)
    return e.message && /approv/i.test(e.message)
      ? "This change comes from a fork: a writer has to approve its head (Approve run) before its checks run again. Asking for a rerun approves nothing."
      : "Only people who can write to this repository can rerun its checks.";
  if (e.status === 404) return "The change's head no longer declares this check in its roll.toml.";
  if (e.status === 422) return "Checks don't run on this server (no runner is set up).";
  return null;
}

export const STATUSES: RunStatus[] = ["queued", "running", "success", "failure", "skipped", "cancelled"];
export const STATUS_LABEL: Record<RunStatus, string> = { queued: "Waiting", running: "Running", success: "Passed", failure: "Failed", skipped: "Skipped", cancelled: "Cancelled" };
export const STAGES: RunStage[] = ["change", "queue", "main", "probe", "look"];
export const STAGE_LABEL: Record<RunStage, string> = { change: "On a pull request", queue: "In the queue", main: "After landing", probe: "Testing the base", look: "Second look" };

/** What a run was for, in a few words: "pull request #12", "in the queue with #3, #4", "after #3 landed". */
export function runFor(r: Pick<Run, "stage" | "change" | "changes">): string {
  const nums = r.changes.map((n) => `#${n}`).join(", ");
  if (r.stage === "change") return r.change?.number ? `pull request #${r.change.number}` : nums ? `pull request ${nums}` : "a pull request";
  if (r.stage === "queue") return nums ? `in the queue with ${nums}` : "in the queue";
  if (r.stage === "look") return nums ? `second look at ${nums}` : "a second look";
  if (r.stage === "main") return nums ? `after ${nums} landed` : "on the default branch";
  return "to test the base";
}

/** A CI tab filter from the page's search params, as the API takes it (unknown values dropped). */
export function runFilter(search: Record<string, unknown>): { check?: string; status?: RunStatus; stage?: RunStage; change?: string; before?: number } {
  const s = (k: string) => (typeof search[k] === "string" && (search[k] as string).trim() ? (search[k] as string).trim() : undefined);
  const status = s("status");
  const stage = s("stage");
  const before = Number(s("before"));
  return {
    ...(s("check") ? { check: s("check") } : {}),
    ...(status && (STATUSES as string[]).includes(status) ? { status: status as RunStatus } : {}),
    ...(stage && (STAGES as string[]).includes(stage) ? { stage: stage as RunStage } : {}),
    ...(s("change") ? { change: s("change")!.replace(/^#/, "") } : {}),
    ...(Number.isInteger(before) && before > 0 ? { before } : {}),
  };
}

export { plural };
