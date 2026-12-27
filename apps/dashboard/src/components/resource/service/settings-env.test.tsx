import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { appsApi } from "@/lib/apps-api";
import { Its } from "./settings-env";
import type { Settings } from "./settings-save";

vi.mock("../people", () => ({ AskAdmins: () => null }));
vi.mock("@/lib/previews-api", async (original) => ({
  ...(await original<object>()),
  previewsApi: { settings: async () => ({ data: "branch", resources: {}, masking: {}, empty_environments: [{ resource: "postgres:prj_1", name: "orders", may_copy: true }] }) },
}));
vi.mock("../../workspace/team/people", async (original) => ({ ...(await original<object>()), useProjectPeople: () => ({ people: [{ handle: "iris", ways: [{ role: "admin" }] }], unseen: [] }) }));
vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn(async () => []) }));

const its = (env: object) =>
  ({ service: { id: "svc_1", name: "shop", run: { type: "web" }, source: { kind: "image" }, links: [{ kind: "postgres", ref: "prj_1", vars: ["DATABASE_URL"] }], environments: [] }, env: { name: "staging", ...env }, may: { deploy: true, manage: true, values: true }, desk: { project: { id: "prj_1", resources: [] }, app: { id: "svc_1", name: "staging" }, asked: {} }, kept: {} }) as unknown as Settings;

it("says that an environment writes into Production's database, for as long as it has no copy", () => {
  const { rerender } = render(<Its s={its({})} />);
  screen.getByText(/^Production's own\. What's tried here changes what customers see\./);
  screen.getByText("Production's own");
  rerender(<Its s={its({ data: { branches: [{ kind: "postgres", ref: "prj_1", masked: true }], failed: [], left_out: [] } })} />);
  expect(screen.queryByText(/What's tried here changes what customers see/)).toBeNull();
  screen.getByText(/Nothing Staging does reaches what customers see/);
  screen.getByText("A copy, with people's data masked");
  rerender(<Its s={its({ data: { branches: [{ kind: "postgres", ref: "prj_1", masked: true, masks_kept: ["users.email"] }], failed: [], left_out: [] } })} />);
  screen.getByText("A copy, with people's data masked. Hidden as in the database itself: users.email.");
});

it("gives an environment a full copy of what's protected only after a yes, and an empty one otherwise", async () => {
  const put = vi.spyOn(appsApi, "putEnvironment").mockResolvedValue({} as never);
  const yes = vi.spyOn(window, "confirm").mockReturnValue(false);
  render(<Its s={{ ...its({}), desk: { project: { id: "prj_1", resources: [] }, again: async () => {} } } as unknown as Settings} />);
  const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
  await screen.findByText("With copies: empty, because it's protected");
  press("Copy everything in it");
  expect(yes.mock.lastCall![0]).toContain("Copy everything in orders to Staging? Who can open the copy: iris");
  press("Give it copies");
  await waitFor(() => expect(put).toHaveBeenLastCalledWith("svc_1", "staging", { data: "branch" }));
  yes.mockReturnValue(true);
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>("button", { name: "Copy everything in it" }).disabled).toBe(false));
  press("Copy everything in it");
  await screen.findByText(/^With copies: everything in it, with/);
  press("Give it copies");
  await waitFor(() => expect(put).toHaveBeenLastCalledWith("svc_1", "staging", { data: "branch", copies: ["postgres:prj_1"] }));
});
