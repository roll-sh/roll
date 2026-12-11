/**
 * The gateway's popup (docs/code/gateway.md, "The popup"): the canvas card opens it on Overview, over
 * the whole window (never inside the surface that opened it); a new key comes sealed to this browser,
 * is opened here and shown once; revoking a key asks first.
 */
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useMemo } from "react";
import { PUBLIC_KEY_CONTEXT, type Command, type GatewayInfo, type GatewayPlan, type Reply } from "@/lib/agents-api";
import type { GatewayApi } from "@/lib/agents-gateway-api";
import { sealTo } from "@/lib/agents-seal";
import { machine, machineConfig, provider, SEAL_KEY } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { AccessNode, AccessProvider, useAccess } from "../access";
import { useAgents, useAgentsSnapshot } from "../use-agents";
import { closeGatewayPopup, GatewayPopupHost } from "./popup";

const KEY = `rgk_${"a7".repeat(29)}`;
const DAY = 86_400_000;
const info: GatewayInfo = {
  settings: { enabled: true, port: 8790 },
  keys: [],
  clients: [
    { id: "gwc_ci", name: "CI", public: true, last4: "e3b8", limits: { models: ["claude-*"], daily_tokens: 200_000 }, created_at: 1 },
    { id: "gwc_srv", name: "model-access", machine: "mch_gw", created_at: 1 },
  ],
  run: { state: "running", addresses: ["127.0.0.1:8790"], since: Date.now() - 6 * DAY },
  accounts: [{ id: "gwa_1", provider: "claude", email: "matthew@example.com", label: "Max", state: "ready", created_at: 1 }],
};
const HOST = machine({ id: "mch_gw", name: "model-access", info: { ...machine().info!, seal_key: SEAL_KEY, providers: [provider()], settings: machineConfig({}, { gateway: info }) } });
const PLAN: GatewayPlan = { host: HOST.id, members: [], acknowledged_at: 1, updated_at: 1, public: { slug: "acme-x7k2", on: true, url: "https://acme-x7k2.gateway.roll.sh" } };

function Canvas() {
  const { client } = useAgents();
  const data = useAgentsSnapshot(client)!.data;
  const machines = useMemo(() => [...data.machines.values()].map((r) => r.value), [data.machines]);
  const a = useAccess(machines);
  // The surface as the agents popup has it: transformed and clipped, which would trap anything inside.
  return (
    <AccessProvider value={a.ctx}>
      <div data-testid="surface" style={{ transform: "scale(0.985)", overflow: "hidden" }}>
        {a.cards.map((c) => (
          <div key={c.key} data-card>
            <AccessNode cardKey={c.key} />
          </div>
        ))}
        <GatewayPopupHost />
      </div>
    </AccessProvider>
  );
}

function setup(over: Partial<GatewayApi> = {}) {
  const api: GatewayApi = { get: vi.fn(async () => PLAN), save: vi.fn(), remove: vi.fn(), join: vi.fn(), leave: vi.fn(), move: vi.fn(), setPublic: vi.fn(), newKey: vi.fn(), revokeKey: vi.fn(async () => {}), ...over };
  const reply = (c: Command): Reply => {
    if (c.type === "gateway.status") return { type: "gateway_status", run: info.run, upstreams: [], clients_seen: [], models: [], accounts: info.accounts! };
    if (c.type === "gateway.usage") return { type: "gateway_usage", by: c.by ?? "model", bucket: c.bucket ?? "day", from: c.from, to: c.to, rows: [{ at: c.to - DAY, key: c.by === "account" ? "gwa_1" : "", requests: 40, errors: 1, input_tokens: 1000, output_tokens: 500, cache_read_tokens: 3000, cache_write_tokens: 0, cost_micros: 1_000_000 }] };
    return { type: "ok" };
  };
  const h = agentsHarness({ machines: [HOST], reply, ctx: { services: fakeServices({ gateway: api }) } });
  renderAgents(<Canvas />, h);
  return { api, h };
}

/** Open the popup from the card and go to `tab`. */
async function open(tab?: string) {
  await userEvent.click(await screen.findByText("Model gateway"));
  const dialog = await screen.findByRole("dialog", { name: "Model gateway" });
  if (tab) await userEvent.click(within(dialog).getByRole("tab", { name: new RegExp(`^${tab}`) }));
  return dialog;
}

afterEach(() => {
  closeGatewayPopup();
  vi.restoreAllMocks();
});

describe("the gateway's popup", () => {
  it("opens from the canvas card on Overview over the whole window: where it runs, this week, its accounts", async () => {
    setup();
    const dialog = await open();
    // The window's, not the surface's: portaled to <body>, outside the transformed surface.
    expect(screen.getByTestId("surface").contains(dialog)).toBe(false);
    expect(document.body.contains(dialog)).toBe(true);
    expect(within(dialog).getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
    expect(dialog).toHaveTextContent("Running");
    expect(dialog).toHaveTextContent("on model-access");
    expect(dialog).toHaveTextContent("Public");
    expect(dialog).toHaveTextContent("Requests go out from model-access: providers see its network and IP address.");
    expect(await within(dialog).findByText("Healthy")).toBeInTheDocument();
    await waitFor(() => expect(dialog).toHaveTextContent("tokens · 40 requests"));
    expect(within(dialog).getByRole("region", { name: "Accounts" })).toHaveTextContent("Claude · matthew@…");
  });

  it("makes a key sealed to this browser and shows it once", async () => {
    const newKey = vi.fn(async (_o: string, req: { name: string; seal_key: string }) => ({
      client: { id: "gwc_new", name: req.name, public: true, last4: KEY.slice(-4), created_at: 2 },
      sealed: await sealTo(req.seal_key, PUBLIC_KEY_CONTEXT, KEY),
      url: PLAN.public!.url!,
    }));
    setup({ newKey });
    const dialog = await open("Connect");
    expect(dialog).toHaveTextContent("https://acme-x7k2.gateway.roll.sh");
    await userEvent.click(within(dialog).getByRole("button", { name: "New key" }));
    await userEvent.type(await screen.findByLabelText("Who or what it's for"), "Lin's laptop");
    await userEvent.click(screen.getByRole("button", { name: "Make the key" }));

    expect(await screen.findByText("Lin's laptop is ready")).toBeInTheDocument();
    // Only this browser's one-time public key went out; the key came back sealed and is opened here.
    expect(newKey).toHaveBeenCalledWith("acme", { name: "Lin's laptop", seal_key: expect.stringMatching(/^[\w-]{43}$/) });
    expect(screen.getByText(KEY)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Done" }));
    await waitFor(() => expect(document.body.innerHTML).not.toContain(KEY));
  });

  it("revokes a key only after asking", async () => {
    const asked: string[] = [];
    const confirm = vi.spyOn(window, "confirm").mockImplementation((q) => (asked.push(String(q)), false));
    const { api } = setup();
    const dialog = await open("Connect");
    const revoke = async () => {
      await userEvent.click(within(dialog).getByRole("button", { name: "CI's key" }));
      await userEvent.click(await screen.findByRole("menuitem", { name: "Revoke" }));
    };
    await revoke();
    await waitFor(() => expect(asked).toEqual([expect.stringMatching(/^Revoke CI's key\? Its next request is refused; every other key keeps working\./)]));
    expect(api.revokeKey).not.toHaveBeenCalled();
    confirm.mockReturnValue(true);
    await revoke();
    await waitFor(() => expect(api.revokeKey).toHaveBeenCalledWith("acme", "gwc_ci"));
  });
});
