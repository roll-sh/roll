import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Machine } from "@/lib/agents-api";
import { ApiError } from "@/lib/code-call";
import type { Sandbox } from "@/lib/sandboxes-api";
import { AddMachinePaths, connectCommand } from "./add-machine";
import { type SandboxesState } from "./sandbox";
import { machine } from "@/test/agents";
import { agentsHarness, fakeServices, PRICE, renderAgents, SIZE } from "@/test/agents-render";

const LARGE = { name: "large", cpu: 4, memory_gb: 8, disk_gb: 40, tier: "shared" as const, hourly: { ...PRICE, running: { price_usd: 0.06 } } };

function state(over: Partial<SandboxesState> = {}): SandboxesState {
  return {
    list: { sandboxes: [], sizes: [SIZE, LARGE], max: 3, unlimited: false, enabled: true, local: true },
    error: null,
    byMachine: new Map(),
    usage: new Map(),
    reload: vi.fn(),
    ...over,
  };
}

const booting: Machine = machine({ id: "mch_new", name: "scratch", online: false, info: null, sandbox: { local: true, size: "large", tier: "shared", status: "creating" } });
const sandbox = { id: "sbx_1", name: "scratch", machine: "mch_new", size: LARGE, hourly: LARGE.hourly, status: "creating", desired: "running", stopped_reason: null, error: null, created_at: 0, updated_at: 0, last_active_at: 0, project: null, account: null, plan_limit: null } satisfies Sandbox;

describe("AddMachinePaths", () => {
  it("rents the chosen size with only the keys given, and the machine is on the canvas at once", async () => {
    const create = vi.fn(async () => ({ sandbox, machine: booting }));
    const services = fakeServices({ sandboxes: { create } });
    const st = state();
    const h = agentsHarness({ machines: [], ctx: { services, sandboxes: st } });
    const onCreated = vi.fn();
    renderAgents(<AddMachinePaths onCreated={onCreated} />, h);
    // One card a power, the first picked; the price bar follows the pick.
    expect(screen.getByRole("radio", { name: /^Standard/ })).toBeChecked();
    await userEvent.click(screen.getByRole("radio", { name: /^Large/ }));
    expect(screen.getByRole("radio", { name: /^Large/ })).toBeChecked();
    expect(screen.getByLabelText("Price")).toHaveTextContent("$43.80 a month if it never sleeps · asleep free");
    // A name and keys are folded away: most people leave them.
    expect(screen.queryByRole("textbox", { name: "Sandbox name" })).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: /Name and API keys/ }));
    await userEvent.type(screen.getByRole("textbox", { name: "Sandbox name" }), "scratch");
    await userEvent.type(screen.getByLabelText("Anthropic API key"), " sk-ant-test ");
    await userEvent.click(screen.getByRole("button", { name: "Rent sandbox" }));
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(booting));
    expect(create).toHaveBeenCalledWith("acme", { name: "scratch", size: "large", env: { ANTHROPIC_API_KEY: "sk-ant-test" } });
    expect(h.client.data.machines.get("mch_new")?.value.sandbox?.status).toBe("creating");
    expect(st.reload).toHaveBeenCalled();
  });

  it("says so when sandboxes are off, the caller can't rent, or the owner is at the limit", () => {
    const h = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [], sizes: [SIZE], max: 3, unlimited: false, enabled: false, local: false } }) } });
    const { unmount } = renderAgents(<AddMachinePaths />, h);
    // Your computer comes first then; the sandbox's tab says why.
    expect(screen.getByRole("tab", { name: /Your computer/ })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: /Rent a sandbox/ })).toHaveTextContent("Not on this server");
    fireEvent.click(screen.getByRole("tab", { name: /Rent a sandbox/ }));
    expect(screen.getByText("Sandboxes aren't on for this roll server.")).toBeInTheDocument();
    unmount();

    const agent = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: null, error: { message: "Only the owner can rent sandboxes.", forbidden: true } }) } });
    const second = renderAgents(<AddMachinePaths />, agent);
    fireEvent.click(screen.getByRole("tab", { name: /Rent a sandbox/ }));
    expect(screen.getByText("Only the owner can rent sandboxes.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    second.unmount();

    // The server failing isn't "only the owner" (a 500 said so): what went wrong, and Try again.
    const broken = state({ list: null, error: { message: "Couldn't load sandboxes: internal error", forbidden: false } });
    const third = renderAgents(<AddMachinePaths />, agentsHarness({ ctx: { services: fakeServices(), sandboxes: broken } }));
    fireEvent.click(screen.getByRole("tab", { name: /Rent a sandbox/ }));
    expect(screen.getByRole("alert")).toHaveTextContent("Couldn't load sandboxes: internal error");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(broken.reload).toHaveBeenCalled();
    third.unmount();

    const full = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [sandbox, sandbox, sandbox], sizes: [SIZE], max: 3, unlimited: false, enabled: true, local: true } }) } });
    renderAgents(<AddMachinePaths />, full);
    expect(screen.getByRole("button", { name: "Rent sandbox" })).toBeDisabled();
    expect(screen.getByText(/Delete one to rent another/)).toBeInTheDocument();
  });

  it("shows a price an hour, a month never asleep and asleep, never what it's made of, and makes it dedicated with one switch", async () => {
    const shared = { ...SIZE, hourly: { running: { price_usd: 0.008416 }, stopped: { price_usd: 0.001184 } } };
    const vm = { ...SIZE, name: "vm", tier: "vm" as const, hourly: { running: { price_usd: 0.016438 }, stopped: { price_usd: 0.000986 } } };
    const h = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [], sizes: [shared, vm], max: 3, unlimited: false, enabled: true, local: false } }) } });
    const { container } = renderAgents(<AddMachinePaths />, h);
    expect(screen.getByRole("radio", { name: /^Standard/ })).toHaveTextContent("$0.0084/h");
    expect(screen.getByLabelText("Price")).toHaveTextContent("$0.0084an hour while it works$6.14 a month if it never sleeps · asleep $0.0012 an hour");
    // No supplier, cost or markup anywhere on it (the person's request).
    expect(container.textContent).not.toMatch(/%|\+ |agent37|markup|list price|provider's/i);
    // Never "VM" or "shared": the one question is whether it gets a machine of its own.
    expect(container.textContent).not.toMatch(/\bVM\b|shared/);
    await userEvent.click(screen.getByRole("switch"));
    expect(screen.getByRole("switch")).toBeChecked();
    expect(screen.getByRole("radio", { name: /^Standard/ })).toHaveTextContent("$0.0164/h");
    expect(screen.getByLabelText("Price")).toHaveTextContent("$12.00 a month if it never sleeps");
    await userEvent.click(screen.getByRole("button", { name: "Rent sandbox" }));
  });

  it("says a reached spend cap with its limit and a link to the org's billing, and makes nothing", async () => {
    const plan_limit = { code: "spend_cap_reached", limit: "spend_cap", account: "org_acme" };
    const create = vi.fn(async () => {
      throw new ApiError("this month's spend cap is reached", 402, { error: "this month's spend cap is reached", code: "spend_cap_reached", plan_limit });
    });
    const h = agentsHarness({ machines: [], ctx: { services: fakeServices({ sandboxes: { create } }), sandboxes: state() } });
    renderAgents(<AddMachinePaths />, h);
    await userEvent.click(screen.getByRole("button", { name: "Rent sandbox" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("This month's spend cap is reached. Raise the cap, or wait for next month.");
    expect(within(alert).getByRole("link", { name: "Raise the cap" })).toHaveAttribute("href", "/dashboard/orgs/org_acme/billing");
    expect(h.client.data.machines.size).toBe(0);
  });

  it("shows one command with a fresh install code, then the computer it connects, and opens it", async () => {
    const code = "rli_0123456789abcdef0123456789abcdef";
    const installCode = vi.fn(async () => ({ code, machine: "mch_home", expires_at: Date.now() + 900_000 }));
    const h = agentsHarness({ machines: [], ctx: { services: fakeServices({ machines: { installCode } }), sandboxes: state() } });
    const onCreated = vi.fn();
    renderAgents(<AddMachinePaths onCreated={onCreated} />, h);
    // Made when its tab is first opened, not before.
    expect(installCode).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole("tab", { name: /Your computer/ }));
    const command = await screen.findByLabelText("Command");
    expect(installCode).toHaveBeenCalledWith("acme");
    expect(command).toHaveTextContent(`/install.sh | sh -s -- ${code}`);
    expect(screen.getByRole("status")).toHaveTextContent("Waiting for your computer");
    await userEvent.click(screen.getByRole("button", { name: "Windows" }));
    expect(screen.getByLabelText("Command")).toHaveTextContent(`$env:ROLL_AGENT_CODE="${code}"`);
    expect(screen.getByLabelText("Command")).toHaveTextContent("/install.ps1 | iex");

    // Another machine coming online isn't it; the code's machine is.
    act(() => h.client.enqueue({ type: "machine", cursor: 1, machine: machine({ id: "mch_other", name: "other", online: true }) }));
    expect(screen.queryByText(/is connected/)).toBeNull();
    const home = machine({ id: "mch_home", name: "ada-mbp", online: true });
    act(() => h.client.enqueue({ type: "machine", cursor: 2, machine: home }));
    expect(await screen.findByText("ada-mbp is connected")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Open ada-mbp" }));
    expect(onCreated).toHaveBeenCalledWith(expect.objectContaining({ id: "mch_home" }));
  });

  it("builds the command for each system, with the roll to connect to when it isn't the CLI's default", () => {
    expect(connectCommand("unix", "https://roll.sh", "rli_x", "https://api.roll.sh")).toBe("curl -fsSL https://roll.sh/install.sh | sh -s -- rli_x --api https://api.roll.sh");
    expect(connectCommand("windows", "https://roll.sh", "rli_x", "")).toBe('$env:ROLL_AGENT_CODE="rli_x"; irm https://roll.sh/install.ps1 | iex');
    expect(connectCommand("windows", "http://localhost:3000", "rli_x", "http://10.0.0.2:7070")).toBe(
      '$env:ROLL_AGENT_CODE="rli_x"; $env:ROLL_API_URL="http://10.0.0.2:7070"; $env:ROLL_INSTALL_ORIGIN="http://localhost:3000"; irm http://localhost:3000/install.ps1 | iex',
    );
  });
});
