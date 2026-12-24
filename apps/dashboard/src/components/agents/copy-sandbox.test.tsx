import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { resetProjectDialogs } from "@/lib/agents-project-dialogs";
import type { NewSandbox, Sandbox, SandboxList } from "@/lib/sandboxes-api";
import { ApiError } from "@/lib/code-api";
import { machine } from "@/test/agents";
import { SIZE, agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { MachineNode } from "./nodes";
import { ProjectDialogs } from "./project-actions";

afterEach(() => resetProjectDialogs());

it("makes copies of a sandbox from its ⋯, named on from it, and says how many were made when one isn't", async () => {
  const m = machine({ name: "build", sandbox: { size: SIZE.name, tier: "shared", status: "running" } });
  const taken = machine({ id: "mch_taken", name: "build-2" });
  const sb: Sandbox = { id: "sbx_1", name: "build", machine: m.id, size: SIZE, hourly: { running: { price_usd: 0.02 }, stopped: { price_usd: 0 } }, status: "running", desired: "running", stopped_reason: null, project: "prj_1", account: null, plan_limit: null, error: null, update_available: false, image_pending: false, image_failed: false, created_at: 1, updated_at: 1, last_active_at: null };
  const asked: NewSandbox[] = [];
  const create = vi.fn(async (_: string, req: NewSandbox = {}) => {
    if (asked.length === 2) throw new ApiError("no more today", 422, null);
    asked.push(req);
    return { sandbox: sb, machine: m };
  });
  const list: SandboxList = { sandboxes: [sb], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: false, copies: true };
  const h = agentsHarness({
    machines: [m, taken],
    ctx: { startNew: vi.fn(), services: fakeServices({ sandboxes: { create } }), sandboxes: { list, error: null, byMachine: new Map([[m.id, sb]]), usage: new Map(), reload: vi.fn() } },
  });
  renderAgents(
    <>
      <MachineNode machine={m} />
      <ProjectDialogs />
    </>,
    h,
  );
  await userEvent.click(screen.getByRole("button", { name: "More for this machine" }));
  await userEvent.click(within(await screen.findByRole("menu")).getByRole("menuitem", { name: "Make copies…" }));
  const dialog = await screen.findByRole("dialog", { name: "Copy build" });
  const more = within(dialog).getByRole("button", { name: "One more" });
  // Four more fit under the limit of five.
  for (let i = 0; i < 3; i++) await userEvent.click(more);
  expect(more).toBeDisabled();
  expect(dialog).toHaveTextContent("build-3 … build-6");
  expect(dialog).toHaveTextContent("$0.08/h while they run");
  await userEvent.click(within(dialog).getByRole("button", { name: "Make 4 copies" }));
  expect(await within(dialog).findByRole("alert")).toHaveTextContent("2 of 4 made. The next one wasn't: no more today");
  expect(asked).toEqual([
    { name: "build-3", copy_of: "sbx_1", project: "prj_1" },
    { name: "build-4", copy_of: "sbx_1", project: "prj_1" },
  ]);
  create.mockImplementation(async () => ({ sandbox: sb, machine: m }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Make 2 copies" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
});
