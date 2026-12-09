import { describe, expect, it } from "vitest";
import { step } from "@/test/bots";
import { changedFiles, foldSteps, keptLine } from "./bot-worklog";

describe("a turn's work log", () => {
  it("folds runs of reads, edits and searches into one sentence, and leaves commands on their own", () => {
    const steps = [
      step({ id: "1", kind: "read", arg: "a.ts" }),
      step({ id: "2", kind: "read", arg: "b.ts", count: 3 }),
      step({ id: "3", kind: "test", arg: "pnpm test", result: "1 failed", status: "failed" }),
      step({ id: "4", kind: "edit", arg: "a.ts", status: "running" }),
      step({ id: "5", kind: "edit", arg: "c.ts", status: "done" }),
      step({ id: "6", kind: "search", arg: "retry" }),
    ];
    const log = foldSteps(steps);
    expect(log.map((e) => (e.kind === "group" ? e.text : e.step.id))).toEqual(["Read 4 files", "3", "Editing 2 files", "6"]);
  });

  it("says what a stopped turn kept: what it pushed stays, unpushed edits don't", () => {
    expect(keptLine([step({ kind: "edit", arg: "a.ts" }), step({ kind: "push", arg: "bot/rev/9" })], null)).toBe("It kept what it pushed to bot/rev/9 (1 file edited). Nothing after its last push was kept.");
    expect(keptLine([step({ kind: "edit", arg: "a.ts" }), step({ kind: "edit", arg: "b.ts" })], "x")).toBe("It hadn't pushed: the 2 files it edited weren't kept.");
    expect(changedFiles([step({ kind: "edit", arg: "a.ts", lines: { added: 3, removed: 1 } }), step({ kind: "edit", arg: "a.ts", lines: { added: 2, removed: 0 } })])).toMatchObject([{ path: "a.ts", added: 5, removed: 1 }]);
  });
});
