import { fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { Project } from "./data";
import { FolderPanel, useDeleteFolder } from "./folder";

const api = vi.hoisted(() => ({ folderPolicies: vi.fn(async () => []), exports: vi.fn(), setExports: vi.fn(async () => null), folders: vi.fn(), imports: vi.fn(async () => []), listSyncs: vi.fn(async () => ({ syncs: [] })), deleteFolder: vi.fn(async () => ({ change: { seq: 7 } })) }));
const askWhere = vi.hoisted(() => vi.fn());
const notice = vi.hoisted(() => vi.fn());
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));
vi.mock("./in-folder", () => ({ TakenIn: () => null, useTaken: () => ({}) }));
vi.mock("@/lib/workspace-store", async (all) => ({ ...(await all<typeof import("@/lib/workspace-store")>()), useWorkspace: () => ({ projects: ["prj_1", "prj_docs", "prj_billing"].map((id) => ({ id, name: id.slice(4) })) }) }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: async () => true }));
vi.mock("./where", () => ({ askWhere }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: () => null, go: () => {} }) }));
vi.mock("@/lib/notice", async (all) => ({ ...(await all<typeof import("@/lib/notice")>()), showNotice: notice }));

it("a project that was taken out of the list a moment ago stays out, also after Undo", async () => {
  const given = (...ids: string[]) => ids.map((project) => ({ project }));
  api.exports.mockResolvedValueOnce(given("prj_docs", "prj_billing")).mockResolvedValue(given("prj_docs"));
  const of = { envs: [{ slug: "production", name: "Production" }], folders: ["/payments"], secrets: [], changed: () => {} } as unknown as Project;
  render(<FolderPanel of={of} project={{ id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [] }} path="/payments" close={() => {}} />);
  fireEvent.click(await screen.findByLabelText("Stop giving it to docs from Production"));
  await waitFor(() => expect(api.setExports).toHaveBeenCalledWith("production", "/payments", []));

  api.exports.mockResolvedValue([]);
  await waitFor(() => expect(notice).toHaveBeenCalled());
  notice.mock.calls[0][0].action.run();
  await waitFor(() => expect(api.setExports).toHaveBeenLastCalledWith("production", "/payments", ["prj_docs"]));
});

it("a folder isn't deleted before a yes, which says what goes and from which environments", async () => {
  api.exports.mockResolvedValue([]);
  api.folders.mockResolvedValue({ folders: [{ path: "/payments" }] });
  const envs = ["development", "staging", "production"].map((slug) => ({ slug, name: slug[0].toUpperCase() + slug.slice(1) }));
  const cell = { source: "own", version: 1 };
  const of = { envs, folders: ["/payments"], secrets: [{ id: "/payments/A", key: "A", path: "/payments", cells: { staging: cell, production: cell } }], changed: () => {} } as unknown as Project;
  const { result } = renderHook(() => useDeleteFolder({ of, project: { id: "prj_1", name: "shop", description: "", icon: null, created_at: 0, resources: [] } }));
  askWhere.mockResolvedValueOnce(undefined);
  expect(await result.current("/payments")).toBe(false);
  expect(askWhere.mock.calls[0][0].says(envs)).toContain("A goes with it, from Staging and Production.");
  expect(api.deleteFolder).not.toHaveBeenCalled();

  askWhere.mockResolvedValueOnce(["staging"]);
  await result.current("/payments");
  expect(api.deleteFolder.mock.calls).toEqual([["staging", "/payments"]]);
});
