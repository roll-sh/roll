import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/code-call";
import { forgetKnown } from "@/lib/known";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import type { useGone } from "./gone";

const restore = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (real) => {
  const all = await real<typeof import("@/lib/search-api")>();
  return { ...all, searchApi: { ...all.searchApi, restore } };
});
vi.mock("@/lib/workspace-store", async (real) => ({ ...(await real<object>()), loadWorkspace: async () => {}, useWorkspace: () => ({ projects: [], inventory: new Map(), kinds: new Set(["search"]) }) }));

const { Deleted } = await import("./deleted");

afterEach(() => {
  cleanup();
  forgetKnown();
  vi.unstubAllGlobals();
  restore.mockReset();
});

// The second is an older server's.
it.each(["That name isn't free: restore it under another with {\"name\": \"…\"}", "the name shop is taken by another search cluster: restore it under another with {\"name\": \"…\"}"])("a deleted search whose name isn't free comes back under a new one: %s", async (why) => {
  vi.stubGlobal("fetch", async () => new Response("{}", { status: 404, headers: { "content-type": "application/json" } }));
  restore.mockRejectedValueOnce(new ApiError(why, 409, {})).mockRejectedValueOnce(new ApiError(why, 409, {})).mockResolvedValue({ id: "srch_1", name: "shop-3" });
  const project = { id: "prj_1", name: "shop", role: "admin", resources: [] } as unknown as WorkspaceProject;
  const gone = { all: [{ key: "search:srch_1", kind: "search", ref: "srch_1", name: "shop", at: Date.now() - 60_000, until: Date.now() + 86_400_000 }], failed: false, known: true, again: async () => [] } as unknown as ReturnType<typeof useGone>;
  render(<Deleted project={project} may kept={undefined as never} gone={gone} address={{ get: () => "", open: vi.fn(), close: vi.fn() } as unknown as Address} />);
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  const name = await screen.findByDisplayValue("shop-2");
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  expect(await screen.findByText("The name shop-2 isn't free")).toBeInTheDocument();
  fireEvent.change(name, { target: { value: "shop-3" } });
  fireEvent.click(screen.getByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(restore.mock.calls).toEqual([["srch_1"], ["srch_1", "shop-2"], ["srch_1", "shop-3"]]));
});
