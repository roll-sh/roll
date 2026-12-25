import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import { DISK_FEATURE, USAGE_FEATURE } from "@/lib/agents-api";
import { resetProjectDialogs } from "@/lib/agents-project-dialogs";
import { diskSteps } from "@/lib/sandbox-disk";
import type { Sandbox } from "@/lib/sandboxes-api";
import { machine, provider } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, SIZE } from "@/test/agents-render";
import { MachineUsage } from "./machine-usage";
import { ProjectDialogs } from "./project-actions";

afterEach(() => resetProjectDialogs());

const GB = 1024 ** 3;

it("offers steps from the size it has up to the largest it may be", () => {
  expect(diskSteps(20, 100)).toEqual([20, 32, 64, 100]);
  expect(diskSteps(32, 32)).toEqual([32]);
});

it("keeps quiet while a disk still grows, and makes one at its limit larger", async () => {
  const box = (max_gb: number) =>
    machine({
      name: "build",
      sandbox: { size: "standard", tier: "shared", status: "running", disk: { gb: 32, max_gb } },
      info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: null, features: [USAGE_FEATURE, DISK_FEATURE] },
    });
  const m = box(32);
  const sb: Sandbox = { id: "sbx_1", name: "build", machine: m.id, size: { ...SIZE, disk_gb: 32 }, disk_max_gb: 32, disk_limit_gb: 128, hourly: { running: { price_usd: 0.02 }, stopped: { price_usd: 0.0032 } }, status: "running", desired: "running", stopped_reason: null, project: null, account: null, plan_limit: null, error: null, update_available: false, image_pending: false, image_failed: false, created_at: 1, updated_at: 1, last_active_at: null };
  const disk = vi.fn(async () => sb);
  const list = { sandboxes: [sb], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: false };
  const h = agentsHarness({ machines: [m], ctx: { services: fakeServices({ sandboxes: { disk } }), sandboxes: { list, error: null, byMachine: new Map([[m.id, sb]]), usage: new Map(), reload: vi.fn() } } });
  const { rerender } = renderAgents(<MachineUsage machine={box(100)} />, h);
  act(() => h.client.enqueue({ type: "usage", machine: m.id, usage: { cpu: 5, disk: { used: 30 * GB, total: 32 * GB }, cleared: { at: Date.now() - 7_200_000, bytes: 5 * GB } } }));
  expect(screen.queryByText(/left/)).toBeNull();

  rerender(
    <>
      <MachineUsage machine={m} />
      <ProjectDialogs />
    </>,
  );
  expect(screen.getByText("Disk almost full, 2 GB left")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "More room" }));
  const dialog = await screen.findByRole("dialog", { name: "Disk on build" });
  expect(within(dialog).getByText(/Cleared 5.0 GB of build files by itself 2 h ago/)).toBeInTheDocument();
  expect(within(dialog).getByRole("button", { name: "Save" })).toBeDisabled();
  await userEvent.click(within(dialog).getByRole("combobox", { name: "Grows by itself" }));
  await userEvent.click(await screen.findByRole("option", { name: "Up to 100 GB" }));
  await userEvent.click(within(dialog).getByRole("button", { name: "Save" }));
  await waitFor(() => expect(disk).toHaveBeenCalledWith("acme", sb.id, { max_gb: 100 }));
});
