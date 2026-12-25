import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { Compare } from "./compare-place";
import type { Project, Secret } from "./data";

const row = (key: string, what: string, source_stamp: string) => ({ key, path: "/", type: "shared", what: [what], from_fp: null, to_fp: null, source_stamp });
const api = vi.hoisted(() => ({ promotePlan: vi.fn(), promote: vi.fn(async () => ({ change: { seq: 7 }, items: [], warnings: [] })) }));
const confirm = vi.hoisted(() => vi.fn());
vi.mock("./data", async (all) => ({ ...(await all<typeof import("./data")>()), useApi: () => api }));
vi.mock("./came", () => ({ useCame: () => ({ name: () => "" }) }));
vi.mock("./who", () => ({ useWho: () => () => "iris" }));
vi.mock("./used", async (all) => ({ ...(await all<typeof import("./used")>()), useServices: () => ({ value: [] }), useHasApps: () => true }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => ({ asked: {}, go: () => {} }) }));
vi.mock("@/components/secrets/people", () => ({ usePeople: () => ({}) }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: confirm }));

it("puts a value over another one only after a yes, and only as it was when it was looked at", async () => {
  api.promotePlan.mockResolvedValue({ from: "staging", to: "production", path: "/", request: false, rows: [row("NEW", "added", "stamp-new"), row("URL", "changed", "stamp-url")] });
  const cell = (fp: string) => ({ fp, version: 1, source: "own", link: null, updated_at: 1 });
  const envs = [
    { slug: "staging", name: "Staging", position: 0 },
    { slug: "production", name: "Production", position: 1, protected: true },
  ];
  const secrets = [
    { id: "/NEW", key: "NEW", path: "/", cells: { staging: cell("a"), production: null } },
    { id: "/URL", key: "URL", path: "/", cells: { staging: cell("b"), production: cell("c") } },
  ] as unknown as Secret[];
  const of = { envs, mine: envs, secrets, folders: [], asks: { value: [] }, opens: () => true, may: () => true, look: () => "open", open: () => {}, half: false, changed: () => {} } as unknown as Project;
  render(<Compare {...({ of, project: { id: "prj_1", name: "shop", resources: [] }, can: { manage: true } } as unknown as Parameters<typeof Compare>[0])} />);

  const tick = await screen.findByLabelText<HTMLInputElement>("Copy URL");
  expect([screen.getByLabelText<HTMLInputElement>("Copy NEW").checked, tick.checked]).toEqual([true, false]);
  fireEvent.click(tick);

  confirm.mockResolvedValueOnce(false);
  fireEvent.click(screen.getByText("Copy 2 to Production"));
  await waitFor(() => expect(confirm).toHaveBeenCalledWith(expect.stringContaining("URL has a value in Production already, and Staging's takes its place."), expect.anything()));
  await new Promise((r) => setTimeout(r));
  expect(api.promote).not.toHaveBeenCalled();

  confirm.mockResolvedValueOnce(true);
  fireEvent.click(screen.getByText("Copy 2 to Production"));
  await waitFor(() => expect(api.promote).toHaveBeenCalledOnce());
  // The server refuses one that isn't what was looked at any more.
  expect(api.promote).toHaveBeenCalledWith("production", "staging", expect.objectContaining({ path: "/", keys: ["NEW", "URL"], expect: { NEW: "stamp-new", URL: "stamp-url" } }));
});
