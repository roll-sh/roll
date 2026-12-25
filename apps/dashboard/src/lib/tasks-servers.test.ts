import { beforeEach, expect, it, vi } from "vitest";
import { ApiError, call, callQuiet } from "./roll-api";
import { tasksServersApi } from "./tasks-servers";

vi.mock("./roll-api", async (original) => ({ ...(await original<object>()), call: vi.fn(), callQuiet: vi.fn() }));
const no = (status: number, code?: string, body?: unknown) => new ApiError("no", status, code, body);
beforeEach(() => {
  vi.mocked(call).mockReset();
  vi.mocked(callQuiet).mockReset();
});

it("lists, makes and deletes Tasks servers on a roll from before there was a list of them", async () => {
  vi.mocked(callQuiet).mockImplementation(async (path) => (path === "/_roll/tenants" ? { tenants: ["default", "shop"], log: {} } : Promise.reject(no(404))));
  vi.mocked(call).mockImplementation(async (_, path) => (path.startsWith("/_roll/tenants") ? { id: "jobs", path: "/t/jobs/v1/tasks", token: "rt_secret" } : Promise.reject(no(404))));
  expect(await tasksServersApi.list()).toEqual([
    { id: "default", name: "default", protected: false, path: "/v1/tasks" },
    { id: "shop", name: "shop", protected: false, path: "/t/shop/v1/tasks" },
  ]);
  expect(await tasksServersApi.create("jobs", "prj_1")).toEqual({ id: "jobs", name: "jobs", protected: false, path: "/t/jobs/v1/tasks" });
  expect(call).toHaveBeenLastCalledWith("POST", "/_roll/tenants", { id: "jobs" });
  await tasksServersApi.remove("jobs");
  expect(call).toHaveBeenLastCalledWith("DELETE", "/_roll/tenants/jobs");
});

it("takes no for an answer where roll has the list, or whoever asks isn't its admin", async () => {
  for (const said of [no(404, undefined, { error: "no project prj_1" }), no(403, "operator_only"), no(500)]) {
    vi.mocked(callQuiet).mockReset().mockRejectedValue(said);
    vi.mocked(call).mockReset().mockRejectedValue(said);
    await expect(tasksServersApi.list()).rejects.toBe(said);
    await expect(tasksServersApi.create("jobs")).rejects.toBe(said);
    await expect(tasksServersApi.remove("jobs")).rejects.toBe(said);
    expect([callQuiet, call].map((f) => vi.mocked(f).mock.calls.length)).toEqual([1, 2]);
  }
});
