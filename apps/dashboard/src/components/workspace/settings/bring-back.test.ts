import { afterEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/code-call";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";

const said = vi.hoisted(() => ({ restore: vi.fn(), reads: 0, notices: [] as { text: string; error?: boolean; action?: { label: string } }[] }));
vi.mock("@/lib/apps-api", async (real) => {
  const all = await real<typeof import("@/lib/apps-api")>();
  return { ...all, appsApi: { ...all.appsApi, restoreService: said.restore } };
});
vi.mock("@/lib/notice", async (real) => ({ ...(await real<object>()), showNotice: (n: (typeof said.notices)[number]) => said.notices.push(n) }));
vi.mock("@/lib/workspace-store", async (real) => ({ ...(await real<object>()), loadWorkspace: async () => void said.reads++ }));

const { bringBack } = await import("./bring-back");
const { workspace, workspaceState } = await import("@/lib/workspace-store");

const shop = { id: "prj_1", name: "shop", resources: [] } as unknown as WorkspaceProject;
const address = { get: () => "?place=settings", open: vi.fn(), close: vi.fn() } as unknown as Address;
const web = { key: "service:svc_1", kind: "service", ref: "svc_1", name: "web", at: 0, until: 1 } as const;
afterEach(() => {
  said.reads = 0;
  said.notices = [];
  workspace.unstage("prj_1");
});

it("an app that's back without its card has one that says why and puts it there, and isn't said to be on the canvas", async () => {
  said.restore.mockResolvedValue({ id: "svc_1", name: "web", workspace_error: "restored, but not put in the workspace project: roll failed while putting it there" });
  await bringBack(web, shop, "web", address);
  expect(workspaceState().staged.prj_1).toMatchObject([{ kind: "service", name: "web", phase: "failed", ref: "svc_1", error: "roll failed while putting it there" }]);
  expect(said.notices).toMatchObject([{ text: "web is back, but it couldn't be put on the canvas", error: true, action: { label: "Show it" } }]);
});

it("one whose project was deleted meanwhile says so, and the project is read again, whose page has its way back", async () => {
  said.restore.mockRejectedValue(new ApiError("web's project was deleted: bring the project back first", 409, {}));
  await expect(bringBack(web, shop, "web", address)).rejects.toThrow("bring the project back first");
  expect([said.reads, workspaceState().staged.prj_1 ?? [], said.notices]).toEqual([1, [], []]);
});
