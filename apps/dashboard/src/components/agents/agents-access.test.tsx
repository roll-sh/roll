/**
 * Connecting machines to model access on the canvas (docs/code/agents.md, "Endpoints" › "On the
 * canvas"): the connect popover sends `endpoint.set` with the key sealed to the machine, the line's
 * Disconnect sends `endpoint.remove`, and connecting to the gateway is its join. Lines come from
 * what the machine reports afterwards.
 */
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { useMemo } from "react";
import type { Command, EndpointInfo, EndpointProfile, GatewayPlan, Machine, Reply } from "@/lib/agents-api";
import { setEndpoint } from "@/lib/agents-endpoints";
import type { GatewayApi } from "@/lib/agents-gateway-api";
import { accessChanged, type PoolSummary } from "@/lib/agents-access";
import type { PoolService } from "@/lib/agents-services";
import { machine, machineConfig, provider, SEAL_KEY } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, type AgentsHarness } from "@/test/agents-render";
import { AccessNode, AccessProvider, useAccess } from "./access";
import { useAgents, useAgentsSnapshot } from "./use-agents";

const KEY = "sk-or-do-not-show-7c1e";
const OPENROUTER: EndpointProfile = { id: "openrouter", name: "OpenRouter", kind: "openai", base_url: "https://openrouter.ai/api/v1", providers: ["codex"], updated_at: 1 };
const providers = [provider(), provider({ id: "codex", name: "Codex", models: [] })];

const sentOf = <T extends Command["type"]>(h: AgentsHarness, type: T) =>
  h.command.mock.calls.map((c) => c[2]).filter((c): c is Extract<Command, { type: T }> => c.type === type);

/** The canvas's access, as it draws it: its lines (with their Disconnect) and cards, and the popover. */
function Access() {
  const { client } = useAgents();
  const data = useAgentsSnapshot(client)!.data;
  const machines = useMemo(() => [...data.machines.values()].map((r) => r.value), [data.machines]);
  const a = useAccess(machines);
  return (
    <AccessProvider value={a.ctx}>
      <ul aria-label="Lines">
        {a.links.map((l) => (
          <li key={l.key} data-state={l.state}>
            {l.key} {l.label} {l.detail}
            {l.cut && <button onClick={() => a.onDisconnect(l.key)}>Disconnect {l.key}</button>}
          </li>
        ))}
      </ul>
      {a.cards.map((c) => (
        <div key={c.key} data-card data-key={c.key}>
          <AccessNode cardKey={c.key} />
          <button onClick={() => a.ctx.connect("mch_mbp", c.key)}>Connect ada-mbp to {c.name}</button>
        </div>
      ))}
      {a.layer}
    </AccessProvider>
  );
}

/** ada-mbp, whose daemon keeps endpoints as `endpoint.set`/`remove` say and says `hello` again. */
function setup(over: { endpoints?: EndpointInfo[]; gateway?: GatewayApi; pool?: PoolService; host?: Machine } = {}) {
  let m = machine({ id: "mch_mbp", name: "ada-mbp", info: { ...machine().info!, seal_key: SEAL_KEY, providers, settings: machineConfig({}, { endpoints: over.endpoints ?? [] }) } });
  let cursor = 10;
  const hello = (list: EndpointInfo[]) => {
    m = { ...m, info: { ...m.info!, settings: { ...m.info!.settings!, endpoints: list } } };
    h.client.enqueue({ type: "machine", cursor: ++cursor, machine: m });
  };
  const h: AgentsHarness = agentsHarness({
    machines: over.host ? [m, over.host] : [m],
    reply: (c: Command): Reply => {
      const list = m.info?.settings?.endpoints ?? [];
      if (c.type === "endpoint.set") hello(setEndpoint(list, { ...c.endpoint, key: c.key?.type === "set" ? "sealed" : "none", models: [] }));
      if (c.type === "endpoint.remove") hello(list.filter((e) => e.id !== c.endpoint));
      return { type: "ok" };
    },
    ctx: { services: fakeServices({ endpoints: { seed: [OPENROUTER] }, ...(over.gateway ? { gateway: over.gateway } : {}), ...(over.pool ? { pool: over.pool } : {}) }) },
  });
  renderAgents(<Access />, h);
  return h;
}

const line = (key: string) => within(screen.getByRole("list", { name: "Lines" })).queryByText(new RegExp(`^${key.replace(/[>]/g, "\\$&")}`));

describe("model access on the canvas", () => {
  it("connects through the popover with the key sealed to the machine, nowhere in the clear, and the line follows the record", async () => {
    const h = setup();
    await userEvent.click(await screen.findByRole("button", { name: "Connect ada-mbp to OpenRouter" }));
    const pop = await screen.findByRole("dialog", { name: "Connect ada-mbp to OpenRouter" });
    // Only what OpenRouter can serve: Claude Code speaks another API.
    expect(within(pop).getByRole("checkbox", { name: "Codex" })).toBeChecked();
    expect(within(pop).getByRole("checkbox", { name: "Claude Code" })).toBeDisabled();
    const key = within(pop).getByLabelText("Key");
    expect(key).toHaveAttribute("type", "password");
    expect(key).toHaveAttribute("autocomplete", "off");
    await userEvent.type(key, KEY);
    await userEvent.click(within(pop).getByRole("button", { name: "Connect" }));

    await waitFor(() => expect(sentOf(h, "endpoint.set")).toHaveLength(1));
    const [set] = sentOf(h, "endpoint.set");
    expect(set.endpoint).toEqual({ id: "openrouter", name: "OpenRouter", kind: "openai", base_url: "https://openrouter.ai/api/v1", providers: ["codex"] });
    expect(set.key).toEqual({ type: "set", sealed: { v: 1, epk: expect.stringMatching(/^[\w-]{43}$/), nonce: expect.any(String), ct: expect.any(String) } });
    expect(JSON.stringify(h.command.mock.calls)).not.toContain(KEY);
    // The machine said so: the line is on (quiet: what it carries shows on hover), and the key is nowhere on the page.
    await waitFor(() => expect(line("m:mch_mbp>a:e:openrouter")).toHaveTextContent("codex"));
    expect(line("m:mch_mbp>a:e:openrouter")?.closest("li")).toHaveAttribute("data-state", "on");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(document.body.innerHTML).not.toContain(KEY);
  });

  it("disconnects from the line: endpoint.remove, and the line goes once the machine says so", async () => {
    const h = setup({ endpoints: [{ ...OPENROUTER, key: "sealed", models: [] }] });
    await userEvent.click(await screen.findByRole("button", { name: "Disconnect m:mch_mbp>a:e:openrouter" }));
    await waitFor(() => expect(sentOf(h, "endpoint.remove")).toEqual([{ type: "endpoint.remove", endpoint: "openrouter" }]));
    await waitFor(() => expect(line("m:mch_mbp>a:e:openrouter")).toBeNull());
  });

  it("connects to the gateway by joining it, the line pending until the machine reports it", async () => {
    const host = machine({ id: "mch_srv", name: "ai-server", info: { ...machine().info!, seal_key: SEAL_KEY, providers, settings: machineConfig() } });
    let plan: GatewayPlan = { host: "mch_srv", urls: [{ label: "Tailscale", url: "http://ai-server.tail.ts.net:8790" }], members: [], acknowledged_at: 1, updated_at: 1 };
    const gateway: GatewayApi = {
      get: vi.fn(async () => plan),
      save: vi.fn(),
      remove: vi.fn(),
      join: vi.fn(async (_o, j) => void (plan = { ...plan, members: [{ machine: j.machine, url: j.url ?? "", joined_at: 1, ...(j.providers ? { providers: j.providers } : {}) }] })),
      leave: vi.fn(),
      move: vi.fn(),
      setPublic: vi.fn(),
      newKey: vi.fn(),
      revokeKey: vi.fn(),
      me: vi.fn(async () => null), signinStart: vi.fn(), signinStatus: vi.fn(), signinFinish: vi.fn(), signinCancel: vi.fn(), pauseAccount: vi.fn(), removeAccount: vi.fn(),
    };
    const h = setup({ gateway, host });
    await userEvent.click(await screen.findByRole("button", { name: "Connect ada-mbp to Model gateway" }));
    const pop = await screen.findByRole("dialog", { name: "Connect ada-mbp to Model gateway" });
    // The notice, wherever a machine uses the gateway; and no key: the gateway issues its own.
    expect(pop.textContent).toContain("go out from ai-server");
    expect(within(pop).queryByLabelText("Key")).toBeNull();
    await userEvent.click(within(pop).getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(gateway.join).toHaveBeenCalledWith(h.ctx.owner, { machine: "mch_mbp", url: "http://ai-server.tail.ts.net:8790" }));
    expect(sentOf(h, "endpoint.set")).toEqual([]);
    await waitFor(() => expect(line("m:mch_mbp>a:gateway")?.closest("li")).toHaveAttribute("data-state", "pending"));
  });

  it("joins the org's pool once it takes machines: no key, the notice, a line per machine on it, and Disconnect leaves", async () => {
    const host = machine({ id: "mch_pool", name: "pool", sandbox: { size: "s", tier: "shared", status: "running" }, info: { ...machine().info!, seal_key: SEAL_KEY, pool: "v8.1.4", providers, settings: machineConfig() } });
    let pool: PoolSummary = { state: "ready", host: { kind: "sandbox", id: "mch_pool", label: "pool" }, pool_for: "bots", accounts: [{ provider: "claude" }], machines: [] };
    const service: PoolService = {
      get: vi.fn(async () => pool),
      join: vi.fn(async (_o, j) => void (pool = { ...pool, machines: [{ machine: j.machine, providers: j.providers ?? [], error: null }] })),
      leave: vi.fn(async () => void (pool = { ...pool, machines: [] })),
    };
    const h = setup({ host, pool: service });
    // Bots only: the card says so, and nothing connects.
    expect(await screen.findByText(/^Bots only\./)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Connect ada-mbp to Org pool" }));
    expect(screen.queryByRole("dialog")).toBeNull();

    // An admin lets machines use it: the card takes them.
    pool = { ...pool, pool_for: "bots_and_members" };
    accessChanged();
    await waitFor(() => expect(screen.queryByText(/^Bots only\./)).toBeNull());
    await userEvent.click(screen.getByRole("button", { name: "Connect ada-mbp to Org pool" }));
    const pop = await screen.findByRole("dialog", { name: "Connect ada-mbp to Org pool" });
    expect(within(pop).queryByLabelText("Key")).toBeNull();
    expect(pop.querySelector("[data-pool-notice]")?.textContent).toContain("go through the org's pool on pool");
    expect(within(pop).getByRole("checkbox", { name: "Claude Code" })).toBeChecked();
    await userEvent.click(within(pop).getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(service.join).toHaveBeenCalledWith(h.ctx.owner, { machine: "mch_mbp", providers: ["claude", "codex"] }));
    expect(sentOf(h, "endpoint.set")).toEqual([]);
    // The pool's record has it before the machine reports its endpoint: pending, with Disconnect.
    await waitFor(() => expect(line("m:mch_mbp>a:pool")?.closest("li")).toHaveAttribute("data-state", "pending"));
    await userEvent.click(screen.getByRole("button", { name: "Disconnect m:mch_mbp>a:pool" }));
    await waitFor(() => expect(service.leave).toHaveBeenCalledWith(h.ctx.owner, "mch_mbp"));
    await waitFor(() => expect(line("m:mch_mbp>a:pool")).toBeNull());
  });
});
