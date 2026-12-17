import { describe, expect, it } from "vitest";
import type { Lasting } from "@roll/secrets/types";
import { askOf } from "./reveal-ask";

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
  });
});
