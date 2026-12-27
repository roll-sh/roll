import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { USAGE_FEATURE } from "@/lib/agents-api";
import type { Sandbox } from "@/lib/sandboxes-api";
import { machine, provider } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, SIZE } from "@/test/agents-render";
import { SandboxPorts } from "./sandbox-ports";

it("opens what runs on a sandbox, and shares one port with anyone", async () => {
  const box = (public_ports?: number[], online = true) =>
    machine({
      name: "build",
      online,
      sandbox: { size: "standard", tier: "shared", status: online ? "running" : "stopped", preview: "https://sbx-7f3k-{port}.roll.site", public_ports },
      info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: null, features: [USAGE_FEATURE] },
    });
  const m = box();
  const sb: Sandbox = { id: "sbx_1", name: "build", machine: m.id, size: SIZE, hourly: null, status: "running", desired: "running", stopped_reason: null, project: null, account: null, plan_limit: null, error: null, update_available: false, image_pending: false, image_failed: false, created_at: 1, updated_at: 1, last_active_at: null };
  const sharePort = vi.fn(async () => sb);
  const list = { sandboxes: [sb], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: false };
  const h = agentsHarness({ machines: [m], ctx: { services: fakeServices({ sandboxes: { sharePort } }), sandboxes: { list, error: null, byMachine: new Map([[m.id, sb]]), usage: new Map(), reload: vi.fn() } } });
  const { rerender } = renderAgents(<SandboxPorts machine={m} />, h);
  expect(screen.queryByRole("list")).toBeNull();
  act(() => h.client.enqueue({ type: "usage", machine: m.id, usage: { cpu: 5, ports: [{ port: 3000, name: "vite" }, { port: 8080 }] } }));
  expect(screen.getByRole("link", { name: "Open vite, port 3000" })).toHaveAttribute("href", "https://sbx-7f3k-3000.roll.site");

  await userEvent.click(screen.getByRole("button", { name: "Port 3000 is private" }));
  await userEvent.click(await screen.findByRole("menuitem", { name: "Make public" }));
  await waitFor(() => expect(sharePort).toHaveBeenCalledWith(h.ctx.owner, "sbx_1", 3000, true));
  rerender(<SandboxPorts machine={box([3000, 9000], false)} />);
  expect(screen.getByRole("button", { name: "Port 3000 is public" })).toBeInTheDocument();
  // Asleep: what it last said, and what's shared; opening one wakes it.
  expect(screen.getAllByRole("link").map((l) => l.textContent)).toEqual(["vite3000", "8080", "9000"]);
});
