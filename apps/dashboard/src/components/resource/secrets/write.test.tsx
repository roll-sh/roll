import { renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Project } from "./data";
import { SecretsError } from "@/lib/secrets-api";
import { useWrite } from "./write";

const api = vi.hoisted(() => ({ batch: vi.fn(), changes: vi.fn(), rollback: vi.fn(), openRequest: vi.fn(), secret: vi.fn() }));
const notice = vi.hoisted(() => vi.fn());
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));
vi.mock("@/components/secrets/people", () => ({ usePeople: () => ({ me: "usr_1", dir: { people: new Map([["usr_2", { name: "iris" }]]) } }) }));
const may = vi.hoisted(() => vi.fn());
vi.mock("@/lib/project-can", async (all) => ({ ...(await all<typeof import("@/lib/project-can")>()), canNow: may }));
vi.mock("@/lib/notice", async (all) => ({ ...(await all<typeof import("@/lib/notice")>()), showNotice: notice }));

it("Undo moves a secret back, which going back to before alone doesn't", async () => {
  api.batch.mockResolvedValue({ change: { seq: 7 } });
  api.changes.mockResolvedValue([{ seq: 7 }]);
  const of = { envs: [{ slug: "staging", name: "Staging" }], changed: () => {} } as unknown as Project;
  const { result } = renderHook(() => useWrite("prj_1", of));
  const undo = async (replace?: boolean) => {
    await result.current.write([{ env: "staging", path: "/", ops: [{ op: "move", key: "A", to: "/payments", replace }] }], { done: "Moved A", failed: "Couldn't move A" });
    await notice.mock.lastCall![0].action.run();
    await vi.waitFor(() => expect(notice).toHaveBeenLastCalledWith({ text: "Undone" }));
    expect(api.batch).toHaveBeenLastCalledWith("staging", { message: "undone", ops: [{ op: "move", key: "A", path: "/payments", to: "/" }] });
  };
  await undo();
  expect(api.rollback).not.toHaveBeenCalled();
  // What was replaced there comes back too.
  await undo(true);
  expect(api.rollback).toHaveBeenCalledWith("staging", { to: 6, message: "undone" });
});

it("offers no Undo for what somebody added and may not delete", async () => {
  const of = { envs: [{ slug: "staging", name: "Staging" }], changed: () => {} } as unknown as Project;
  const { result } = renderHook(() => useWrite("prj_1", of));
  const undo = async (what: string, type: string, can: string[]) => {
    may.mockReturnValue({ resources: { secrets: { can, ask: [] } } });
    api.batch.mockReset().mockResolvedValue({ change: { seq: 7 }, items: [{ key: "A", path: "/", type, what: [what] }] });
    await result.current.write([{ env: "staging", path: "/", ops: [{ op: "set", key: "A", value: "example-new" }] }], { done: "Saved A", failed: "Couldn't save A" });
    return !!notice.mock.lastCall![0].action;
  };
  const developer = ["read", "reveal", "write"];
  expect([await undo("added", "shared", developer), await undo("changed", "shared", developer), await undo("added", "personal", developer), await undo("added", "shared", [...developer, "delete"])]).toEqual([false, true, true, true]);
});

const production = { envs: [{ slug: "production", name: "Production" }], changed: () => {} } as unknown as Project;
const saving = [{ env: "production", path: "/", ops: [{ op: "set" as const, key: "A", value: "example-new", if_version: 1 }] }];
const saved = { done: "Saved A", failed: "Couldn't save A" };

it("asks for a yes where one is needed, and says that nothing was saved yet", async () => {
  api.batch.mockReset().mockRejectedValue(new SecretsError("production is protected", 409, "approval_required"));
  api.openRequest.mockResolvedValue({ id: "req_1" });
  const { result } = renderHook(() => useWrite("prj_1", production));
  expect(await result.current.write(saving, saved)).toBe("asked");
  expect(api.batch).toHaveBeenCalledTimes(1);
  expect(api.openRequest).toHaveBeenCalledWith("production", expect.objectContaining({ ops: saving[0].ops }));
  expect(notice.mock.lastCall![0].text).toBe("Waiting for approval in Production");
});

it("never writes over what somebody else saved first, and says who it was", async () => {
  api.batch.mockReset().mockRejectedValue(new SecretsError("A changed since you read it", 409, "stale"));
  api.openRequest.mockClear();
  api.secret.mockResolvedValue({ updated_by: "usr_2", version: 2, updated_at: Date.now() });
  const { result } = renderHook(() => useWrite("prj_1", production));
  expect(await result.current.write(saving, saved)).toBe(false);
  expect(api.batch).toHaveBeenCalledTimes(1);
  expect(api.openRequest).not.toHaveBeenCalled();
  expect(notice.mock.lastCall![0]).toMatchObject({ error: true, text: expect.stringMatching(/^Couldn't save A\. Iris changed it in Production .*Look at it first\.$/) });
});
