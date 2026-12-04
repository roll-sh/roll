import { describe, expect, it } from "vitest";
import type { ElevationPolicy } from "./workspace-api";
import { askFromLink, confirmFromLink, describeElevation, elevationChoices } from "./workspace-elevation";

const policy = (p: Partial<ElevationPolicy> = {}): ElevationPolicy => ({ enabled: true, approvals: 1, protected_approvals: 2, approvers: ["role:admin", "role:owner"], max_for: "8h", roles: ["developer", "admin"], ...p });

describe("the request sheet offers what the project's policy allows", () => {
  it("offers nothing while the policy is off, nor to someone who already holds it", () => {
    expect(elevationChoices(policy({ enabled: false }), "developer")).toEqual({ roles: [], lengths: [] });
    expect(elevationChoices(policy(), "admin").roles).toEqual([]);
    expect(elevationChoices(policy(), undefined).roles, "the operator has every rule").toEqual([]);
  });

  it("offers roles above their own (a developer's own role in another environment too), up to the longest length", () => {
    expect(elevationChoices(policy(), "viewer")).toEqual({ roles: ["developer", "admin"], lengths: ["15m", "1h", "4h", "8h"] });
    expect(elevationChoices(policy({ roles: ["admin"], max_for: "1h" }), "developer")).toEqual({ roles: ["admin"], lengths: ["15m", "1h"] });
    expect(elevationChoices(policy(), "developer").roles).toEqual(["developer", "admin"]);
  });

  it("fills the sheet from roll access request's link, within the policy", () => {
    const choices = elevationChoices(policy({ max_for: "1h" }), "developer");
    expect(askFromLink("?elevate=admin&env=production&for=1h&reason=rotate+the+key", choices)).toEqual({ role: "admin", environment: "production", for: "1h", reason: "rotate the key" });
    expect(askFromLink("?elevate=owner&for=1d", choices)).toMatchObject({ role: "developer", for: "1h" });
    expect(askFromLink("?tab=members", choices)).toBeNull();
  });

  it("opens a confirm link's own unconfirmed ask, and says one line for any other id", () => {
    const list = [{ id: "apr_fake1", state: "unconfirmed" as const }, { id: "apr_fake2", state: "pending" as const }];
    expect(confirmFromLink("?confirm=apr_fake1", list)).toEqual({ confirm: "apr_fake1" });
    expect(confirmFromLink("?confirm=apr_fake2", list)).toHaveProperty("note");
    expect(confirmFromLink("?confirm=apr_someoneelse", list)).toHaveProperty("note");
    expect(confirmFromLink("?tab=members", list)).toBeNull();
  });

  it("reads an elevation as the header says it", () => {
    expect(describeElevation({ role: "admin", environment: "production", until: 1 }, "acme", () => "14:00")).toBe("admin on acme (production) until 14:00");
  });
});

describe("a refusal offers the elevation it names", () => {
  it("reads a 403's request and opens the request sheet filled in", async () => {
    const { offerHref, offerOf } = await import("./elevation-offer");
    const o = offerOf({ error: "your role can't reveal", request: { project: "prj_abc", role: "developer", action: "reveal", environments: ["production"], url: "https://x" } });
    expect(o).toEqual({ project: "prj_abc", role: "developer", action: "reveal", environments: ["production"] });
    expect(offerHref(o!)).toBe("/dashboard/projects/prj_abc/members?elevate=developer&env=production");
    expect(offerOf({ request: { project: "../x", role: "owner", action: "reveal" } })).toBeNull();
    expect(offerOf({ error: "no" })).toBeNull();
  });
});
