import { describe, expect, it } from "vitest";
import { ApiError, type Run } from "./code-api";
import { actionRefusal, decisionWords, formatNanos, outcomeWords, runActions } from "./ci-runs";

const dec = (d: Partial<Run["decision"]>): Run["decision"] => ({ kind: "run", reason: "", from: null, retry_of: null, rerun_by: null, ...d });

describe("what roll CI decided, in words", () => {
  it("says why a check didn't run, without repeating the label", () => {
    expect(decisionWords({ kind: "skipped", reason: "skipped: nothing under `src/**` changed since main" })).toEqual({
      label: "skipped",
      detail: "nothing under `src/**` changed since main",
      fromRun: null,
    });
    expect(decisionWords(dec({ kind: "reused", reason: "reused: the same inputs passed", from: { changeset: "cs_1", stage: "change", run: 12 } })).label).toBe("reused from run 12");
    expect(decisionWords({ kind: "reused", reason: "r", from_run: 7 }).label).toBe("reused from run 7");
    expect(decisionWords({ kind: "deferred", reason: "deferred to the merge queue: slow", stage: "queue" })).toMatchObject({ label: "deferred to the merge queue", detail: "slow" });
    expect(decisionWords({ kind: "tested_tree", reason: "x", from_run: 3 }).label).toBe("same tree passed in run 3");
  });

  it("tells a flaky retry and a person's rerun from a plain run", () => {
    expect(decisionWords(dec({ retry_of: 4 })).label).toBe("retried");
    expect(decisionWords({ kind: "run", reason: "", retried: true }).label).toBe("retried");
    expect(decisionWords(dec({ rerun_by: "ada" })).label).toBe("rerun by ada");
    expect(decisionWords(dec({ reason: "run: src changed" })).label).toBe("ran");
  });

  it("names how a run ended", () => {
    const o = (kind: NonNullable<Run["outcome"]>["kind"], x: Partial<NonNullable<Run["outcome"]>> = {}) => ({
      status: "failure" as const,
      outcome: { kind, exit_code: null, whose: null, about: null, stopped_by: null, ...x },
    });
    expect(outcomeWords(o("failed", { exit_code: 2 }))).toEqual({ label: "failed (exit 2)", tone: "danger" });
    expect(outcomeWords(o("couldnt_run", { whose: "roll" })).label).toBe("roll couldn't run it");
    expect(outcomeWords(o("couldnt_run", { whose: "spec", about: "image" })).label).toBe("couldn't run: its roll.toml's image");
    expect(outcomeWords(o("cancelled", { stopped_by: "ada" })).label).toBe("cancelled by ada");
    expect(outcomeWords({ status: "queued", outcome: null })).toEqual({ label: "waiting to start", tone: "busy" });
  });
});

describe("cancel and rerun", () => {
  const run = (x: Partial<Run>) => ({ stage: "change" as const, status: "failure" as const, change: { id: "chg_1", number: 1 }, trusted: true, ...x });

  it("are offered only to writers, only on a change's own runs", () => {
    expect(runActions(run({ status: "running" }), true)).toMatchObject({ cancel: true, rerun: false });
    expect(runActions(run({}), true)).toMatchObject({ cancel: false, rerun: true });
    expect(runActions(run({}), false)).toMatchObject({ cancel: false, rerun: false });
    expect(runActions(run({ stage: "queue", status: "running" }), true)).toMatchObject({ cancel: false, rerun: false });
    expect(runActions(run({ stage: "main" }), true)).toMatchObject({ cancel: false, rerun: false });
    expect(runActions(run({}), true, { open: false })).toMatchObject({ rerun: false });
  });

  it("hold a fork's rerun until a writer approves its head, and explain the API's refusals", () => {
    expect(runActions(run({ trusted: false }), true, { open: true, approved: false })).toEqual({ cancel: false, rerun: false, needsApproval: true });
    expect(runActions(run({ trusted: false }), true, { open: true, approved: true }).rerun).toBe(true);
    const err = (status: number, msg = "") => new ApiError(msg, status, null);
    expect(actionRefusal(err(403, "change #3 holds code from outside the repo: a writer approves its head first"), "rerun")).toMatch(/approve its head/);
    expect(actionRefusal(err(409), "cancel")).toMatch(/merge queue/);
    expect(actionRefusal(err(422), "rerun")).toMatch(/don't run on this server/);
    expect(actionRefusal(new Error("x"), "rerun")).toBeNull();
  });
});

it("shows sub-cent costs with the digits that matter", () => {
  expect(formatNanos(4_493)).toBe("$0.0000045");
  expect(formatNanos(1_240_000_000)).toBe("$1.24");
  expect(formatNanos(0)).toBe("$0");
  expect(formatNanos(54_000_000)).toBe("$0.054");
});
