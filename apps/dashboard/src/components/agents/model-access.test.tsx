/**
 * Model access (docs/code/gateway.md, "One click"): the one click runs without a dialog, one line
 * saying how it goes and, when it fails, Try again; connecting a provider offers its subscription
 * first, then its API key, then a custom endpoint, and on a host that reports no sign-ins every
 * provider still shows, saying it needs a gateway update, its subscription carrying the update
 * while the key stays. A key, and a pasted callback address, are
 * sealed to the gateway before they're sent and leave their field first; the sign-in never names
 * the machine the gateway runs on.
 */
import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Command, GatewayInfo, Machine, Reply } from "@/lib/agents-api";
import type { GatewayApi } from "@/lib/agents-gateway-api";
import { machine, machineConfig, provider, SEAL_KEY } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { macClick } from "@/test/mac-click";
import { MODEL_PROVIDERS } from "@/lib/model-access";
import { MachineModelAccess, ProviderList, resetOneClick } from "./model-access";

const gateway = (over: Partial<GatewayInfo> = {}): GatewayInfo => ({ settings: { enabled: true, port: 8790 }, keys: [], clients: [], run: { state: "running", addresses: ["127.0.0.1:8790"], since: 1 }, ...over });
const host = (info: GatewayInfo): Machine =>
  machine({ id: "mch_gw", name: "model-access", info: { hostname: "model-access", os: "linux", arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: machineConfig({}, { gateway: info }), seal_key: SEAL_KEY } });

afterEach(() => resetOneClick());

describe("model access in one click, quietly", () => {
  it("runs without a dialog, says the step it's on, and offers Try again when it fails", async () => {
    const laptop = machine({ id: "mch_mbp", name: "ada-mbp" });
    let fail: (e: Error) => void = () => {};
    const create = vi.fn(() => new Promise<never>((_, reject) => (fail = reject)));
    const gw: GatewayApi = { get: vi.fn(async () => null), save: vi.fn(), remove: vi.fn(), join: vi.fn(), leave: vi.fn(), move: vi.fn(), setPublic: vi.fn(), newKey: vi.fn(), revokeKey: vi.fn(), me: vi.fn(async () => null), signinStart: vi.fn(), signinStatus: vi.fn(), signinFinish: vi.fn(), signinCancel: vi.fn(), pauseAccount: vi.fn(), removeAccount: vi.fn() };
    const h = agentsHarness({ machines: [laptop], ctx: { services: fakeServices({ sandboxes: { create }, gateway: gw }) } });
    renderAgents(<MachineModelAccess machine={laptop} uses={false} />, h);
    // THE NOTICE is the button's own line: pressing it is the acknowledgement.
    expect(await screen.findByText(/roll rents a small sandbox for it, billed to you/)).toBeInTheDocument();
    macClick(screen.getByRole("button", { name: /Set up model access/ }));

    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent("Setting up model access…");
    await waitFor(() => expect(status).toHaveTextContent(/Renting a standard sandbox/));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByRole("button", { name: /Set up model access/ })).toBeNull();

    await act(async () => fail(new Error("You have no room for another sandbox.")));
    expect(await screen.findByRole("alert")).toHaveTextContent("You have no room for another sandbox.");
    macClick(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(create).toHaveBeenCalledTimes(2));
  });
});

describe("connecting a provider", () => {
  it("offers the subscription first, and seals a pasted address for the gateway", async () => {
    const sent: Command[] = [];
    const gw = host(gateway({ signins: ["claude", "codex"] }));
    const reply = (c: Command): Reply => {
      sent.push(c);
      if (c.type === "gateway.signin.start") return { type: "gateway_signin", id: "gsi_1", provider: "claude", flow: "browser", url: "https://example.com/sign-in", expires_at: Date.now() + 60_000 };
      if (c.type === "gateway.signin.finish") return { type: "gateway_signin_status", id: "gsi_1", state: "done" };
      return { type: "ok" };
    };
    const h = agentsHarness({ machines: [gw], reply, ctx: { services: fakeServices() } });
    renderAgents(<ProviderList host={gw} />, h);
    macClick(screen.getByRole("button", { name: "Connect Claude" }));
    const pop = await screen.findByRole("dialog", { name: "Connect Claude" });
    const ways = within(within(pop).getByRole("list", { name: "Ways to connect" }))
      .getAllByRole("button")
      .map((b) => b.textContent ?? "");
    expect(ways[0]).toMatch(/^Sign in with your Claude subscription.*Recommended/);
    expect(ways[1]).toMatch(/^Use an Anthropic API key/);
    expect(ways[2]).toMatch(/^Custom endpoint/);
    // The accounts are the gateway's: the sign-in never names its machine.
    expect(pop).not.toHaveTextContent("model-access");

    macClick(within(pop).getByRole("button", { name: /Sign in with your Claude subscription/ }));
    const pasted = await within(pop).findByLabelText("The address your browser landed on");
    fireEvent.change(pasted, { target: { value: "http://localhost:54545/callback?code=one-time-code" } });
    macClick(within(pop).getByRole("button", { name: "Add it" }));
    expect(await within(pop).findByText(/Claude account added/)).toBeInTheDocument();
    expect(sent.map((c) => c.type)).toEqual(["gateway.signin.start", "gateway.signin.finish"]);
    expect(sent[0]).toMatchObject({ provider: "claude" });
    expect(sent[1]).toMatchObject({ id: "gsi_1", sealed: expect.anything() });
    expect(JSON.stringify(sent)).not.toContain("one-time-code");
    expect(pop).not.toHaveTextContent("model-access");
  });

  it("on a host too old to sign in, still lists every provider, carries the update, and takes an API key", async () => {
    const sent: Command[] = [];
    const gw = host(gateway());
    const h = agentsHarness({ machines: [gw], reply: (c) => (sent.push(c), { type: "ok" }), ctx: { services: fakeServices() } });
    renderAgents(<ProviderList host={gw} />, h);
    // Every provider, whatever the host reports, each saying what it needs; a custom endpoint last.
    const tiles = screen.getAllByRole("listitem").map((li) => li.textContent);
    expect(tiles).toEqual([...MODEL_PROVIDERS.map((p) => `${p.name}Needs a gateway update`), "Custom endpointAny URL and key"]);
    macClick(screen.getByRole("button", { name: "Connect Antigravity" }));
    const pop = await screen.findByRole("dialog", { name: "Connect Antigravity" });
    const sub = within(pop).getByRole("button", { name: /Sign in with your Antigravity subscription/ });
    expect(sub).toBeEnabled();
    expect(sub).toHaveTextContent("Needs a gateway update");
    // On the person's own machine, the update is the command to run there.
    macClick(sub);
    expect(await within(pop).findByText(/Update roll on model-access/)).toBeInTheDocument();
    expect(within(pop).getByText(/install\.sh \| sh$/)).toBeInTheDocument();
    fireEvent.keyDown(pop, { key: "Escape" });

    macClick(screen.getByRole("button", { name: "Connect Claude" }));
    const claude = await screen.findByRole("dialog", { name: "Connect Claude" });
    expect(within(claude).getByRole("button", { name: /Sign in with your Claude subscription/ })).toHaveTextContent("Needs a gateway update");

    macClick(within(claude).getByRole("button", { name: /Use an Anthropic API key/ }));
    const field = await within(claude).findByLabelText("Anthropic API key");
    fireEvent.change(field, { target: { value: "sk-ant-typed-here" } });
    macClick(within(claude).getByRole("button", { name: "Add key" }));
    expect(field).toHaveValue("");
    await waitFor(() => expect(sent.map((c) => c.type)).toEqual(["gateway.configure", "gateway.key"]));
    expect(sent[0]).toMatchObject({ settings: { upstreams: [{ id: "anthropic", kind: "anthropic" }] } });
    expect(JSON.stringify(sent)).not.toContain("sk-ant-typed-here");
  });
});
