import { describe, expect, it } from "vitest";
import { activityOf } from "./bot-activity";
import type { StepKind } from "./bots-api";

const step = (kind: StepKind, arg = "x", status: "running" | "done" | "failed" = "running") => ({ kind, arg, status });

describe("activityOf", () => {
  it("names what a running step's head acts out, and nothing for the plain busy pose", () => {
    expect(activityOf(step("read"))).toBe("reading");
    expect(activityOf(step("web"))).toBe("reading");
    expect(activityOf(step("search"))).toBe("searching");
    expect(activityOf(step("edit"))).toBe("editing");
    expect(activityOf(step("command"))).toBe("running");
    expect(activityOf(step("test"))).toBe("running");
    expect(activityOf(step("comment"))).toBe("writing");
    expect(activityOf(step("roll", "list_repos"))).toBe("reading");
    expect(activityOf(step("roll", "ask_bot @rev"))).toBe("writing");
    expect(activityOf(step("other", "todo"))).toBeNull();
    expect(activityOf(step("read", "x", "done"))).toBeNull();
    expect(activityOf(null)).toBeNull();
  });
});
