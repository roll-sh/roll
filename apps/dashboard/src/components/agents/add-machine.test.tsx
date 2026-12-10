import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Machine } from "@/lib/agents-api";
import { ApiError } from "@/lib/code-call";
import type { Sandbox } from "@/lib/sandboxes-api";
import { AddMachinePaths } from "./add-machine";
import { type SandboxesState } from "./sandbox";
import { machine } from "@/test/agents";
import { agentsHarness, fakeServices, PRICE, renderAgents, SIZE } from "@/test/agents-render";

const LARGE = { name: "large", cpu: 4, memory_gb: 8, disk_gb: 40, tier: "shared" as const, hourly: { ...PRICE, running: { cost_usd: 0.05, price_usd: 0.06 } } };

function state(over: Partial<SandboxesState> = {}): SandboxesState {
  return {
    list: { sandboxes: [], sizes: [SIZE, LARGE], markup_percent: 20, max: 3, backend: "docker" },
    error: null,
    byMachine: new Map(),
    usage: new Map(),
    reload: vi.fn(),
    ...over,
  };
}

const booting: Machine = machine({ id: "mch_new", name: "scratch", online: false, info: null, sandbox: { backend: "docker", size: "large", tier: "shared", status: "creating" } });
const sandbox = { id: "sbx_1", name: "scratch", machine: "mch_new", backend: "docker", size: LARGE, hourly: LARGE.hourly, status: "creating", desired: "running", stopped_reason: null, error: null, created_at: 0, updated_at: 0, last_active_at: 0, project: null, account: null, plan_limit: null } satisfies Sandbox;

describe("AddMachinePaths", () => {
  it("rents the chosen size with only the keys given, and the machine is on the canvas at once", async () => {
    const create = vi.fn(async () => ({ sandbox, machine: booting }));
    const services = fakeServices({ sandboxes: { create } });
    const st = state();
    const h = agentsHarness({ machines: [], ctx: { services, sandboxes: st } });
    const onCreated = vi.fn();
    renderAgents(<AddMachinePaths onCreated={onCreated} />, h);
    await userEvent.click(screen.getByRole("radio", { name: /large/ }));
    // The price comes with what it's made of: the server's cost and roll's markup.
    expect(screen.getByLabelText("Price breakdown")).toHaveTextContent("6¢ an hour: this server's 5¢ plus roll's 20% (1¢). Asleep, nothing.");
    await userEvent.type(screen.getByRole("textbox", { name: "Sandbox name" }), "scratch");
    await userEvent.click(screen.getByRole("button", { name: /Add provider API keys/ }));
    await userEvent.type(screen.getByLabelText("Anthropic API key"), " sk-ant-test ");
    await userEvent.click(screen.getByRole("button", { name: "Rent for 6¢/h" }));
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(booting));
    expect(create).toHaveBeenCalledWith("acme", { name: "scratch", size: "large", env: { ANTHROPIC_API_KEY: "sk-ant-test" } });
    expect(h.client.data.machines.get("mch_new")?.value.sandbox?.status).toBe("creating");
    expect(st.reload).toHaveBeenCalled();
  });

  it("says so when sandboxes are off, the caller can't rent, or the owner is at the limit", () => {
    const h = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [], sizes: [SIZE], markup_percent: 20, max: 3, backend: null } }) } });
    const { unmount } = renderAgents(<AddMachinePaths />, h);
    expect(screen.getByText("Sandboxes aren't on for this roll server.")).toBeInTheDocument();
    unmount();

    const agent = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: null, error: { message: "Only the owner can rent sandboxes.", forbidden: true } }) } });
    const second = renderAgents(<AddMachinePaths />, agent);
    expect(screen.getByText("Only the owner can rent sandboxes.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    second.unmount();

    // The server failing isn't "only the owner" (a 500 said so): what went wrong, and Try again.
    const broken = state({ list: null, error: { message: "Couldn't load sandboxes: internal error", forbidden: false } });
    const third = renderAgents(<AddMachinePaths />, agentsHarness({ ctx: { services: fakeServices(), sandboxes: broken } }));
    expect(screen.getByRole("alert")).toHaveTextContent("Couldn't load sandboxes: internal error");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(broken.reload).toHaveBeenCalled();
    third.unmount();

    const full = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [sandbox, sandbox, sandbox], sizes: [SIZE], markup_percent: 20, max: 3, backend: "docker" } }) } });
    renderAgents(<AddMachinePaths />, full);
    expect(screen.getByRole("button", { name: "Rent for 3¢/h" })).toBeDisabled();
    expect(screen.getByText(/Delete one to rent another/)).toBeInTheDocument();
  });

  it("shows roll's own machines at their list price, with no markup to break down, and says what a VM is", async () => {
    const list = { ...PRICE, markup_percent: 0 };
    const shared = { ...SIZE, hourly: { ...list, running: { cost_usd: 0.006849, price_usd: 0.006849 }, stopped: { cost_usd: 0.000986, price_usd: 0.000986 } } };
    const vm = { ...SIZE, name: "vm", tier: "vm" as const, hourly: { ...list, running: { cost_usd: 0.016438, price_usd: 0.016438 }, stopped: { cost_usd: 0.000986, price_usd: 0.000986 } } };
    const h = agentsHarness({ ctx: { services: fakeServices(), sandboxes: state({ list: { sandboxes: [], sizes: [shared, vm], markup_percent: 0, max: 3, backend: "machines" } }) } });
    renderAgents(<AddMachinePaths />, h);
    expect(screen.getByLabelText("Price breakdown")).toHaveTextContent("0.68¢ an hour, roll's own machines' list price. Asleep, 0.1¢ an hour for its disk.");
    expect(screen.queryByText(/\+ 0%/)).toBeNull();
    const option = screen.getByRole("radio", { name: /^vm/ });
    expect(option.closest("label")).toHaveTextContent("Docker runs natively");
    await userEvent.click(option);
    expect(screen.getByLabelText("Price breakdown")).toHaveTextContent("1.64¢ an hour, roll's own machines' list price.");
  });

  it("says a reached spend cap with its limit and a link to the org's billing, and makes nothing", async () => {
    const plan_limit = { code: "spend_cap_reached", limit: "spend_cap", account: "org_acme" };
    const create = vi.fn(async () => {
      throw new ApiError("this month's spend cap is reached", 402, { error: "this month's spend cap is reached", code: "spend_cap_reached", plan_limit });
    });
    const h = agentsHarness({ machines: [], ctx: { services: fakeServices({ sandboxes: { create } }), sandboxes: state() } });
    renderAgents(<AddMachinePaths />, h);
    await userEvent.click(screen.getByRole("button", { name: /^Rent for/ }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("This month's spend cap is reached. Raise the cap, or wait for next month.");
    expect(within(alert).getByRole("link", { name: "Raise the cap" })).toHaveAttribute("href", "/dashboard/orgs/org_acme/billing");
    expect(h.client.data.machines.size).toBe(0);
  });
});
