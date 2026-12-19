import { describe, expect, it } from "vitest";
import type { Lasting } from "@roll/secrets/types";
import { askOf, lastingLine } from "./reveal-ask";

const lasting: Lasting = { registration: "sync", name: "vercel", environment: "prod", paths: ["/api"], to: "vercel.com" };

describe("askOf", () => {
  it("asks for a reveal from an environment's route", () => {
    const ask = askOf("/v1/secrets/projects/p1/environments/prod/secrets/DB_URL?path=%2Fapi", { code: "reveal_approval_required" });
    expect(ask).toEqual({ project: "p1", env: "prod", path: "/api", keys: ["DB_URL"] });
  });

  it("asks for lasting access from a project-level route, in the environment the refusal names", () => {
    const ask = askOf("/v1/secrets/projects/p1/syncs", { code: "lasting_approval_required", lasting });
    expect(ask).toEqual({ project: "p1", env: "prod", path: "/", lasting });
    expect(askOf("/v1/secrets/projects/p1/syncs", { code: "lasting_approval_required" })).toBeNull();
    // Applying someone else's change request: only its author can ask, so the applier is offered nothing.
    expect(askOf("/v1/secrets/projects/p1/environments/staging/requests/req_1/apply", { code: "author_lasting_approval_required", lasting })).toBeNull();
  });

  it("asks for lasting access from another product's route, in the project the refusal or the page names", () => {
    const refused = { error: "roll://prod/S3_KEY: …", code: "lasting_approval_required", lasting, project: "p2" };
    expect(askOf("/v1/search/clusters/srch_logs/es/_snapshot/backups", refused)).toEqual({ project: "p2", env: "prod", path: "/", lasting });
    const unnamed = { code: "lasting_approval_required", lasting };
    expect(askOf("/v1/code/owners/acme/reviewer", unnamed, "p3")).toEqual({ project: "p3", env: "prod", path: "/", lasting });
    expect(askOf("/v1/code/owners/acme/reviewer", unnamed)).toBeNull();
    expect(askOf("/v1/mcp/upstreams", { code: "reveal_approval_required" }, "p3")).toBeNull();
  });

  it("asks for lasting access from roll previews' rules, in the project of the refusal or its route", () => {
    const rule: Lasting = { registration: "preview", name: "secrets.base", environment: "production", paths: ["/"], to: "every trusted preview of the project (secrets.allow_production)" };
    const refused = { error: "secrets.base: …", code: "lasting_approval_required", lasting: rule, project: "p4" };
    expect(askOf("/v1/previews/projects/p4/settings", refused)).toEqual({ project: "p4", env: "production", path: "/", lasting: rule });
    expect(askOf("/v1/previews/projects/p4/settings", { code: "lasting_approval_required", lasting: rule })?.project).toBe("p4");
    expect(lastingLine(rule)).toBe("preview secrets.base: reads production:/ for every trusted preview of the project (secrets.allow_production)");
  });
});
