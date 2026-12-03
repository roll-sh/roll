import { describe, expect, it } from "vitest";
import type { Finding } from "./secrets-api";
import { toFix } from "./secrets-health";

const f = (issue: Finding["issue"], level: Finding["level"], dismissed = false): Finding => ({
  issue,
  level,
  environment: "production",
  path: "/",
  key: issue.toUpperCase(),
  detail: "",
  ...(dismissed && { dismissed: { reason: "false_positive", by: "usr_a", at: 1 } }),
});

describe("toFix", () => {
  it("counts open critical and serious findings, never warnings or dismissed ones", () => {
    const found = [f("leaked", "critical"), f("exposed", "serious"), f("exposed", "serious", true), f("leaked", "critical", true), f("stale", "warning")];
    expect(toFix(found).map((x) => `${x.issue}:${x.level}`)).toEqual(["leaked:critical", "exposed:serious"]);
  });
});
