import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { EndpointProfile, Machine } from "@/lib/agents-api";
import type { Sandbox } from "@/lib/sandboxes-api";
import { AddMachineDialog } from "./add-machine";
import { MachineNode } from "./nodes";
import { resetSignIns } from "./sign-in";
import { SandboxPanel, type SandboxesState } from "./sandbox";
import { machine, machineConfig, provider, SEAL_KEY, T0 } from "@/test/agents";
import { agentsHarness, fakeServices, NO_CHARGES, PRICE, renderAgents, SIZE } from "@/test/agents-render";

afterEach(() => resetSignIns());

const sb = (over: Partial<Sandbox> = {}): Sandbox => ({
  id: "sbx_1",
  name: "box",
  machine: "mch_1",
  size: SIZE,
  hourly: PRICE,
  status: "running",
  desired: "running",
  stopped_reason: null,
  error: null,
  created_at: T0,
  updated_at: T0,
  last_active_at: T0,
  project: null,
  account: null,
  plan_limit: null,
  ...over,
});

function state(s: Sandbox, hours = 12.5): SandboxesState {
  return {
    list: { sandboxes: [s], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true },
    error: null,
    byMachine: new Map([[s.machine, s]]),
    usage: new Map([[s.id, { sandbox: s.id, name: s.name, size: "standard", ...NO_CHARGES, running_ms: hours * 3_600_000, running_hours: hours, price_usd: hours * 0.03 }]]),
    reload: vi.fn(),
  };
}

const sandboxMachine = (status: Sandbox["status"], over: Partial<Machine> = {}) =>
  machine({
    name: "box",
    info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider(), provider({ id: "codex", name: "Codex" })], settings: null },
    sandbox: { local: true, size: "standard", tier: "shared", status },
    ...over,
  });

describe("a sandbox machine on the canvas", () => {
  it("stops, starts and deletes from its card's ⋯ (deleting only after asking), and its settings have the same, labelled", async () => {
    const s = sb();
    const stop = vi.fn(async () => sb({ status: "stopped", desired: "stopped" }));
    const remove = vi.fn(async () => null);
    const services = fakeServices({ sandboxes: { stop, remove } });
    const st = state(s);
    const h = agentsHarness({ ctx: { services, sandboxes: st } });
    const { rerender } = renderAgents(<MachineNode machine={sandboxMachine("running")} />, h);
    const menu = async () => {
      await userEvent.click(screen.getByRole("button", { name: "More for this machine" }));
      return screen.findByRole("menu");
    };
    expect(within(await menu()).getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["Add a project", "Stop", "Rename…", "Settings", "Delete sandbox"]);
    await userEvent.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Stop" }));
    expect(stop).toHaveBeenCalledWith("acme", "sbx_1");
    await waitFor(() => expect(st.reload).toHaveBeenCalled());

    // Stopped: start it again.
    const start = vi.fn(async () => sb());
    h.ctx.services = fakeServices({ sandboxes: { start, remove } });
    h.ctx.sandboxes = state(sb({ status: "stopped", desired: "stopped", stopped_reason: "owner" }));
    const stopped = sandboxMachine("stopped", { online: false, last_seen: Date.now() - 3 * 3_600_000, sandbox: { local: true, size: "standard", tier: "shared", status: "stopped", stopped_reason: "owner" } });
    rerender(<MachineNode machine={stopped} />);
    await userEvent.click(within(await menu()).getByRole("menuitem", { name: "Start" }));
    expect(start).toHaveBeenCalledWith("acme", "sbx_1");

    await userEvent.click(within(await menu()).getByRole("menuitem", { name: "Delete sandbox" }));
    expect(remove).not.toHaveBeenCalled();
    await userEvent.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Delete it and its disk?" }));
    expect(remove).toHaveBeenCalledWith("acme", "sbx_1");

    // Its settings: the same, as labelled buttons.
    remove.mockClear();
    rerender(<SandboxPanel machine={sandboxMachine("stopped", { online: false })} controls />);
    await userEvent.click(screen.getByRole("button", { name: "Delete sandbox" }));
    await userEvent.click(screen.getByRole("button", { name: "Keep it" }));
    expect(remove).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("button", { name: "Delete sandbox" }));
    await userEvent.click(screen.getByRole("button", { name: "Delete it and its disk" }));
    expect(remove).toHaveBeenCalledWith("acme", "sbx_1");
  });

  it("signs a provider in on a stopped sandbox: the command is sent, and wakes it", async () => {
    const m = sandboxMachine("stopped", {
      online: false,
      last_seen: Date.now() - 3_600_000,
      info: { hostname: "box", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider({ auth: "missing" })], settings: null },
      sandbox: { local: true, size: "standard", tier: "shared", status: "stopped", stopped_reason: "owner" },
    });
    const h = agentsHarness({ machines: [m], reply: () => ({ type: "created", id: "trm_9" }), ctx: { services: fakeServices(), sandboxes: state(sb({ status: "stopped", desired: "stopped" })) } });
    renderAgents(<MachineNode machine={m} />, h);
    await userEvent.click(within(screen.getByRole("list", { name: "Providers" })).getByRole("button"));
    expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), expect.objectContaining({ type: "terminal.open", command: "claude auth login" }));
    expect(await screen.findByRole("group", { name: /^Sign in to/ })).toBeInTheDocument();
  });

  it("puts signing a provider in first: Codex's device code in the card, its terminal only when asked for", async () => {
    const m = sandboxMachine("running", {
      info: {
        hostname: "box",
        os: "linux",
        arch: "x86_64",
        version: "0.1.0",
        home: "/home/roll",
        providers: [provider({ auth: "missing" }), provider({ id: "codex", name: "Codex", auth: "missing" })],
        settings: null,
      },
    });
    const h = agentsHarness({ machines: [m], reply: () => ({ type: "created", id: "trm_9" }), ctx: { services: fakeServices(), sandboxes: state(sb()) } });
    renderAgents(<MachineNode machine={m} />, h);
    const login = screen.getByRole("group", { name: "Log in to a provider" });
    await userEvent.click(within(login).getByRole("button", { name: "Sign in to Codex" }));
    expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "terminal.open", command: "codex login --device-auth", cols: 100, rows: 26 });
    const out = "1. Open this link in your browser and sign in to your account\r\n   https://auth.openai.com/codex/device\r\n\r\n2. Enter this one-time code (expires in 15 minutes)\r\n   DIWY-D7JO4\r\n";
    act(() => h.client.enqueue({ type: "delta", machine: "mch_1", delta: { type: "terminal", terminal: "trm_9", data: btoa(out) } }));
    const card = await screen.findByRole("group", { name: "Sign in to Codex" });
    expect(within(card).getByText("DIWY-D7JO4")).toBeInTheDocument();
    expect(within(card).getByRole("link", { name: "Open OpenAI sign-in" })).toHaveAttribute("href", "https://auth.openai.com/codex/device");
    expect(h.focus).not.toHaveBeenCalled();
    await userEvent.click(within(card).getByRole("button", { name: "Show terminal" }));
    expect(h.focus).toHaveBeenCalledWith("x:trm_9");
    // Logged in somewhere the daemon didn't see (the daemon checks again when a terminal exits).
    await userEvent.click(within(login).getByRole("button", { name: /check again/i }));
    expect(h.command).toHaveBeenLastCalledWith("mch_1", expect.any(String), { type: "provider.refresh" });
  });
});

describe("the new-sandbox dialog's endpoint", () => {
  const KEY = "sk-sandbox-never-shown-71";
  const PROFILE: EndpointProfile = { id: "cliproxy", name: "CLIProxyAPI", kind: "cliproxy", base_url: "http://proxy.local:8317", providers: ["claude", "codex", "acp:gemini"], sandbox_default: true, updated_at: T0 };
  const booting = machine({ id: "mch_new", name: "scratch", online: false, info: null, sandbox: { local: true, size: "standard", tier: "shared", status: "creating" } });
  const up = machine({
    ...booting,
    online: true,
    sandbox: { local: true, size: "standard", tier: "shared", status: "running" },
    info: { ...machine().info!, hostname: "scratch", seal_key: SEAL_KEY, providers: [provider(), provider({ id: "codex", name: "Codex" })], settings: machineConfig() },
  });

  function rent(seed: EndpointProfile[] = [PROFILE]) {
    const create = vi.fn(async () => ({ sandbox: sb({ machine: "mch_new", name: "scratch", status: "creating" }), machine: booting }));
    const services = fakeServices({ sandboxes: { create }, endpoints: { seed } });
    const h = agentsHarness({ machines: [machine()], ctx: { services, sandboxes: { ...state(sb()), list: { sandboxes: [], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true } } } });
    const onCreated = vi.fn();
    const view = renderAgents(<AddMachineDialog onClose={vi.fn()} onCreated={onCreated} />, h);
    return { h, onCreated, create, view };
  }
  const sets = (h: ReturnType<typeof agentsHarness>) => h.command.mock.calls.filter((c) => c[2].type === "endpoint.set");

  it("picks the sandbox default, then applies it with the sealed key once the machine's seal key arrives", async () => {
    const { h, onCreated, create } = rent();
    const rentBox = screen.getByRole("tabpanel", { name: "Rent a sandbox" });
    // The default endpoint is picked, named on the fold that holds it.
    expect(await within(rentBox).findByRole("button", { name: /Name, API keys and endpoint\s*· CLIProxyAPI/ })).toBeInTheDocument();
    await userEvent.click(within(rentBox).getByRole("button", { name: /Name, API keys and endpoint/ }));
    expect(await within(rentBox).findByRole("combobox", { name: "Endpoint" })).toHaveTextContent("CLIProxyAPI");
    const key = within(rentBox).getByLabelText("Endpoint key");
    expect(key).toHaveAttribute("type", "password");
    expect(key).toHaveAttribute("autocomplete", "off");
    await userEvent.type(key, KEY);
    await userEvent.click(within(rentBox).getByRole("button", { name: "Rent sandbox" }));
    await waitFor(() => expect(create).toHaveBeenCalled());
    // The sandbox env never carries the endpoint's key.
    expect(JSON.stringify(create.mock.calls)).not.toContain(KEY);

    // Waiting for its daemon: progress, nothing sent, the dialog stays.
    expect(await screen.findByText("Setting up CLIProxyAPI…")).toBeInTheDocument();
    expect(screen.getByText("Wait for scratch to connect")).toHaveClass("shimmer");
    expect(sets(h)).toEqual([]);
    expect(onCreated).not.toHaveBeenCalled();
    expect(document.body.innerHTML).not.toContain(KEY);

    // Its hello brings the seal key: applied with the key sealed to it, then the dialog is done.
    h.client.enqueue({ type: "machine", cursor: 5, machine: up });
    await waitFor(() => expect(sets(h)).toHaveLength(1));
    const [[to, , command]] = sets(h);
    expect(to).toBe("mch_new");
    expect(command).toEqual({
      type: "endpoint.set",
      endpoint: { id: "cliproxy", name: "CLIProxyAPI", kind: "cliproxy", base_url: "http://proxy.local:8317", providers: ["claude", "codex"] },
      key: { type: "set", sealed: expect.objectContaining({ v: 1 }) },
    });
    expect(JSON.stringify(h.command.mock.calls)).not.toContain(KEY);
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(up));
  });

  it("says which plan limit holds a sandbox back, when it's tried again, and where the plan is", () => {
    const limit = { code: "limit_reached", limit: "awake", account: "usr_ada", retry_after: 30 };
    const s = sb({ status: "creating", error: "the plan's limit on machines awake at once is reached (awake)", plan_limit: limit });
    renderAgents(<MachineNode machine={sandboxMachine("creating")} />, agentsHarness({ ctx: { services: fakeServices(), sandboxes: state(s) } }));
    const panel = screen.getByRole("group", { name: "Sandbox" });
    expect(panel).toHaveTextContent("The plan's limit on sandboxes awake at once is reached. roll tries again in 30 s.");
    expect(within(panel).getByRole("link", { name: "See the plan" })).toHaveAttribute("href", "/dashboard/settings/billing");
    expect(panel).not.toHaveTextContent("Booting");
  });
});
