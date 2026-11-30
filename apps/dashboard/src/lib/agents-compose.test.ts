// @vitest-environment jsdom
import { afterEach, describe, expect, it } from "vitest";
import { composeGoal, goalDraftKey, onGoal } from "./agents-compose";

afterEach(() => localStorage.clear());

describe("a goal from Home", () => {
  it("goes to the owner's prompt bar when one is on screen, and nowhere else", () => {
    const got: string[] = [];
    const off = onGoal("ada", (text) => got.push(text));
    composeGoal("ada", "Fix the flaky test");
    composeGoal("grace", "Not ada's");
    off();
    expect(got).toEqual(["Fix the flaky test"]);
    expect(localStorage.getItem(goalDraftKey("ada"))).toBeNull();
  });

  it("waits in the saved draft with no bar on screen, keeping where it goes and what it runs on", () => {
    localStorage.setItem(goalDraftKey("ada"), JSON.stringify({ text: "old", kind: "agent", project: "prj_1", picked: true, id: "cmd_old" }));
    composeGoal("ada", "Fix the flaky test");
    expect(JSON.parse(localStorage.getItem(goalDraftKey("ada")) ?? "null")).toEqual({ text: "Fix the flaky test", kind: "agent", project: "prj_1", picked: true });
  });
});
