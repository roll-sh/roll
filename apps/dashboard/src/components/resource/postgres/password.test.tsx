import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { appsApi } from "@/lib/apps-api";
import { api, type Branch, type Project } from "@/lib/roll-api";
import type { Grid } from "@/lib/secrets-api";
import { passwordOf, useBranches } from "./data";
import { holdersOf } from "./holders";

const main = { id: "br_main", name: "main", parent_id: null } as Branch;
const link = (field: string, branch?: string) => ({ link: { kind: "postgres", ref: "prj_1", field, mode: "live", options: branch ? { branch } : {} } });
const grids = [
  { path: "/", rows: [{ key: "DATABASE_URL", cells: { production: link("url"), staging: link("url", "staging") } }, { key: "DB_HOST", cells: { production: link("host") } }] },
  { path: "/services/svc_job", rows: [{ key: "REPORTS_URL", cells: { production: link("url", "main") } }] },
] as unknown as Grid[];
const env = (name: string, more = {}) => ({ name, active: { id: "dep_1", revision: null, created_at: 0 }, ephemeral: false, ...more });

it("names everybody who has a branch's password: by link, by secret, and as an environment's own data", () => {
  const apps = [
    { id: "svc_web", name: "web", envs: [env("production"), env("staging", { data: { mode: "branch", branches: [{ kind: "postgres", ref: "prj_1", branch: "br_staging", masked: false }], left_out: [], failed: [] } })] },
    { id: "svc_job", name: "job", envs: [env("production")] },
    { id: "svc_mail", name: "mail", envs: [env("production", { redeploy_on_secrets: true }), env("staging", { active: null })] },
  ];
  const of = holdersOf("prj_1", main, [{ id: "svc_web", name: "web" }], apps, grids);
  // web is linked, so the change deploys it itself. A host is no password.
  expect(of).toMatchObject({ own: [], secrets: ["DATABASE_URL", "REPORTS_URL"], late: [{ app: "job", env: "production" }], follow: [{ app: "mail", env: "production" }] });
  const staging = holdersOf("prj_1", { id: "br_staging", name: "staging" }, [], apps, grids);
  expect(staging).toMatchObject({ own: [{ app: "web", env: "staging" }], secrets: ["DATABASE_URL"] });
});

vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked: {}, go: () => {} }) }));
beforeEach(() => void vi.restoreAllMocks());

it("goes on where it stopped when a service wasn't deployed, and never makes a second password", async () => {
  const made = vi.spyOn(api, "newPassword").mockResolvedValue({});
  const deployed = vi.spyOn(appsApi, "redeploy").mockRejectedValueOnce(new Error("deploys are stopped")).mockResolvedValue({} as never);
  const db = { id: "prj_1", name: "shop", branches: [main] } as Project;
  const { result } = renderHook(() => useBranches("prj_1", db, async () => {}));
  await act(() => result.current!.renew(main, { late: [{ id: "svc_job", app: "job", env: "production" }] }));
  const wrong = result.current!.doing[passwordOf(main)];
  expect(wrong.failed).toBe("The password is new, but job wasn't deployed with it. Deploys are stopped.");
  expect(result.current!.renewed).toBeNull();
  act(() => (wrong as { again: () => void }).again());
  await waitFor(() => expect(result.current!.renewed?.branch).toBe("br_main"));
  expect(made).toHaveBeenCalledTimes(1);
  expect(deployed).toHaveBeenCalledTimes(2);
});
