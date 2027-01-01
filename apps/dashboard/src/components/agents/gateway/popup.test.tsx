/**
 * The gateway's popup (docs/code/gateway.md, "The popup"): the canvas card opens it on Overview, over
 * the whole window (never inside the surface that opened it); a new key comes sealed to this browser,
 * is opened here and shown once; revoking a key asks first.
 */
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useMemo } from "react";
import { PUBLIC_KEY_CONTEXT, type Command, type GatewayInfo, type GatewayMe, type GatewayPlan, type Reply } from "@/lib/agents-api";
import { createGatewayApi, type GatewayApi } from "@/lib/agents-gateway-api";
import { guestLink } from "@/lib/gateway-connect";
import { sealTo } from "@/lib/agents-seal";
import { machine, machineConfig, provider, SEAL_KEY } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents } from "@/test/agents-render";
import { AccessNode, AccessProvider, useAccess } from "../access";
import { useAgents, useAgentsSnapshot } from "../use-agents";
import { GatewayMeHost } from "./me-host";
import { closeGatewayPopup, GatewayPopupHost } from "./popup";
import { closeGatewayMe, openGatewayPopup } from "./popup-state";
import type { GatewayShares, GatewaySharesApi, SharedGateway } from "@/lib/agents-gateway-api";
import { GatewayClaimPage } from "./claim-page";

vi.mock("@/lib/accounts-session", async (real) => ({ ...(await real<typeof import("@/lib/accounts-session")>()), signedInHandle: async () => "ana" }));

const KEY = `rgk_${"a7".repeat(29)}`;
const TOKEN = `rgl_${"t5".repeat(20)}`;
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
  const { client, services } = useAgents();
  const data = useAgentsSnapshot(client)!.data;
  const machines = useMemo(() => [...data.machines.values()].map((r) => r.value), [data.machines]);
  const a = useAccess(machines);
  // A transformed and clipped surface, which would trap anything inside.
  return (
    <AccessProvider value={a.ctx}>
      <div data-testid="surface" style={{ transform: "scale(0.985)", overflow: "hidden" }}>
        {a.cards.map((c) => (
          <div key={c.key} data-card>
            <AccessNode cardKey={c.key} />
          </div>
        ))}
        <GatewayPopupHost />
        <GatewayMeHost api={services?.gateway} agentsOwner={client.owner} load={() => import("./me")} />
      </div>
    </AccessProvider>
  );
}

function setup(over: Partial<GatewayApi> = {}) {
  const api: GatewayApi = { get: vi.fn(async () => PLAN), save: vi.fn(), remove: vi.fn(), join: vi.fn(), leave: vi.fn(), move: vi.fn(), setPublic: vi.fn(), newKey: vi.fn(), revokeKey: vi.fn(async () => {}), me: vi.fn(async () => null), signinStart: vi.fn(), signinStatus: vi.fn(), signinFinish: vi.fn(), signinCancel: vi.fn(), pauseAccount: vi.fn(), removeAccount: vi.fn(), ...over };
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

/** "Your model access" as the relay answers it: `manages` decides the switch. */
const me = (manages: boolean): GatewayMe => ({
  owner: "acme",
  person: manages ? "usr_matthew" : "usr_lin",
  name: manages ? "Matthew" : "Lin",
  role: manages ? "admin" : "member",
  manages,
  host: "model-access",
  signins: ["claude"],
  live: true,
  url: PLAN.public!.url!,
  accounts: manages ? info.accounts! : [],
  others: manages ? [] : [{ provider: "claude", state: "ready" }],
  keys: [],
  keys_seen: [],
});

afterEach(() => {
  closeGatewayPopup();
  closeGatewayMe();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  history.replaceState(null, "", "/");
});

const shares = (over: Partial<GatewaySharesApi>): GatewaySharesApi => ({ list: vi.fn(async () => ({ shares: [], orgs: [] })), put: vi.fn(), remove: vi.fn(), shared: vi.fn(async () => null), leave: vi.fn(), machines: vi.fn(async () => []), move: vi.fn(), ...over });

describe("one person's gateway in their organizations", () => {
  it("is a switch per organization, off again only after asking; one with its own can't be turned on", async () => {
    const off: GatewayShares = { shares: [], orgs: [{ id: "own_1", name: "roll", uses: null }, { id: "own_2", name: "warm", uses: { id: "own_2", name: "warm" } }] };
    const on: GatewayShares = { shares: [{ org: { id: "own_1", name: "roll" }, sandboxes: true, since: 1, active: true, machines: [{ id: "mch_b", name: "box", joined: true, error: null }], bots: 3 }], orgs: [off.orgs[1]] };
    let now = off;
    const api = shares({ list: vi.fn(async () => now), put: vi.fn(async () => (now = on)), remove: vi.fn(async () => void (now = off)) });
    setup({ shares: api });
    const dialog = await open();
    await userEvent.click(await within(dialog).findByRole("tab", { name: /^Organizations/ }));
    expect(within(dialog).getByRole("switch", { name: "Use it in warm" })).toHaveAttribute("data-disabled");
    await userEvent.click(within(dialog).getByRole("switch", { name: "Use it in roll" }));
    expect(api.put).toHaveBeenCalledWith("acme", "roll");
    expect(await within(dialog).findByText("Used by 3 bots and 1 sandbox")).toBeInTheDocument();

    const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValue(true);
    await userEvent.click(within(dialog).getByRole("switch", { name: "Use it in roll" }));
    expect(api.remove).not.toHaveBeenCalled();
    await userEvent.click(within(dialog).getByRole("switch", { name: "Use it in roll" }));
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(api.remove).toHaveBeenCalledWith("acme", "roll");
    await waitFor(() => expect(within(dialog).getByRole("switch", { name: "Use it in roll" })).not.toBeChecked());
  });

  it("is offered in an organization without one, which then says whose it runs on and can stop", async () => {
    let on: SharedGateway | null = null;
    const api = shares({
      list: vi.fn(async () => ({ shares: [], orgs: [{ id: "own_1", name: "acme", uses: null }] })),
      shared: vi.fn(async () => on),
      put: vi.fn(async () => ((on = { from: { id: "own_a", name: "ana" }, sandboxes: true, since: 1, machines: [], bots: 0, providers: [{ provider: "claude", ready: true }, { provider: "codex", ready: false }] }), { shares: [], orgs: [] })),
      leave: vi.fn(async () => void (on = null)),
    });
    setup({ get: vi.fn(async (o: string) => (o === "ana" ? PLAN : null)), shares: api });
    openGatewayPopup();
    const dialog = await screen.findByRole("dialog", { name: "Model gateway" });
    await userEvent.click(await within(dialog).findByRole("button", { name: "Use it here" }));
    expect(api.put).toHaveBeenCalledWith("ana", "acme");
    expect(await within(dialog).findByText("Runs on your model access")).toBeInTheDocument();
    const panel = within(dialog).getByRole("region", { name: "Model access" });
    expect(panel).toHaveTextContent("Claude");
    expect(panel).not.toHaveTextContent("ChatGPT");
    expect(within(dialog).queryByRole("button", { name: "Set up model access" })).toBeNull();

    vi.spyOn(window, "confirm").mockReturnValue(true);
    await userEvent.click(within(panel).getByRole("button", { name: "Stop using it" }));
    expect(api.leave).toHaveBeenCalledWith("acme");
    expect(await within(dialog).findByRole("button", { name: "Use it here" })).toBeInTheDocument();
  });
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
    expect(newKey).toHaveBeenCalledWith("acme", { name: "Lin's laptop", seal_key: expect.stringMatching(/^[\w-]{87}$/) });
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

  it("shares a one-time link, cancels it and adjusts a claimed guest's own limits", async () => {
    const user = userEvent.setup();
    const link = { name: "Alex", id: "gwl_1", expires_at: Date.now() + DAY };
    const claimed = { ...link, name: "CI", id: "gwl_2", client_id: "gwc_ci" };
    let pending = false;
    const call = vi.fn(async (method: string) => {
      if (method === "GET") return pending ? [link, claimed] : [claimed];
      pending = method === "POST";
      return pending ? { token: TOKEN, link } : null;
    });
    const { api, h } = setup({ get: async () => ({ ...PLAN, public: pending ? PLAN.public : undefined }), guestLinks: createGatewayApi(call).guestLinks });
    const dialog = await open("Connect");
    await user.click(within(dialog).getByRole("button", { name: "Guest links" }));
    await user.click(within(dialog).getByRole("button", { name: "Create link" }));
    const form = await screen.findByRole("dialog", { name: "Create a guest link" });
    await user.type(within(form).getByLabelText("Guest name"), "Alex");
    await user.click(within(form).getByText("Key limits"));
    await user.click(within(form).getByText("Claude only"));
    await user.type(within(form).getByLabelText("Tokens a day"), "12,000");
    await user.click(within(form).getByRole("button", { name: "Turn on and create link" }));
    const url = guestLink(location.origin, "acme", TOKEN);
    expect(await screen.findByText(url)).toBeInTheDocument();
    expect(call).toHaveBeenCalledWith("POST", "/v1/code/agents/acme/gateway/links", { name: "Alex", limits: { models: ["claude-*"], daily_tokens: 12000 }, enable_public: true });
    expect(api.setPublic).not.toHaveBeenCalled();
    expect(api.newKey).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Copy link" }));
    expect(await navigator.clipboard.readText()).toBe(url);
    await user.click(screen.getByRole("button", { name: "Done" }));
    await waitFor(() => expect(document.body.innerHTML).not.toContain(TOKEN));
    vi.spyOn(window, "confirm").mockReturnValue(true);
    await user.click(within(dialog).getByRole("button", { name: "Revoke access for Alex" }));
    await waitFor(() => expect(call).toHaveBeenCalledWith("DELETE", "/v1/code/agents/acme/gateway/links/gwl_1"));
    expect(within(dialog).queryByText("Alex")).not.toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Limits for CI" }));
    const edit = await screen.findByRole("dialog", { name: "CI" });
    const budget = within(edit).getByLabelText("Tokens a day");
    await user.clear(budget);
    await user.type(budget, "50,000");
    await user.click(within(edit).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(h.command).toHaveBeenCalledWith(HOST.id, expect.any(String), {
      type: "gateway.client.limits", client: "gwc_ci", limits: { models: ["claude-*"], daily_tokens: 50000 },
    }));
  });
});

it("claims only on a click, without credentials, retries an offline host and opens the key only in this browser", async () => {
  const user = userEvent.setup();
  const url = guestLink(location.origin, "acme", TOKEN);
  history.replaceState(null, "", url);
  const post = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
    const { seal_key } = JSON.parse(String(init?.body));
    return Response.json({ url: PLAN.public!.url, limits: { daily_tokens: 12000 }, sealed: await sealTo(seal_key, PUBLIC_KEY_CONTEXT, KEY) });
  });
  post.mockResolvedValueOnce(new Response(null, { status: 503 }));
  vi.stubGlobal("fetch", post);
  const page = render(<GatewayClaimPage owner="acme" />);
  expect(post).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Get my key" }));
  await user.click(await screen.findByRole("button", { name: "Try again" }));
  expect(await screen.findByText(KEY)).toBeInTheDocument();
  expect(location.hash).toBe("");
  expect(screen.getByText("roll connect")).toBeInTheDocument();
  expect(screen.getByText(PLAN.public!.url!)).toBeInTheDocument();
  expect(post).toHaveBeenCalledTimes(2);
  for (const [endpoint, init] of post.mock.calls) {
    expect(String(endpoint)).toMatch(/\/v1\/code\/agents\/acme\/gateway\/links\/claim$/);
    expect(init).toMatchObject({ method: "POST", cache: "no-store", credentials: "omit", redirect: "error" });
    expect(init?.headers).toEqual({ "content-type": "application/json" });
    expect(JSON.parse(String(init?.body))).toEqual({ token: TOKEN, seal_key: expect.stringMatching(/^[\w-]{87}$/) });
  }
  await user.click(screen.getByRole("button", { name: "Copy your key" }));
  expect(await navigator.clipboard.readText()).toBe(KEY);
  await user.click(screen.getByRole("button", { name: "Done and hide key" }));
  expect(document.body.innerHTML).not.toContain(KEY);
  page.unmount();
  history.replaceState(null, "", url);
  post.mockResolvedValueOnce(new Response(null, { status: 404 }));
  render(<GatewayClaimPage owner="acme" />);
  await user.click(screen.getByRole("button", { name: "Get my key" }));
  await waitFor(() => expect(location.hash).toBe(""));
  expect(screen.queryByRole("button", { name: "Get my key" })).not.toBeInTheDocument();
  expect(document.body.innerHTML).not.toContain(KEY);
});

describe("your model access", () => {
  it("switches a manager between You and Whole gateway; a member sees only You", async () => {
    const { api } = setup({ me: vi.fn(async () => me(true)) });
    await userEvent.click(await screen.findByRole("button", { name: "Your model access" }));
    let mine = await screen.findByRole("dialog", { name: "Your model access" });
    await waitFor(() => expect(mine).toHaveTextContent("Claude · matthew@example.com"));
    expect(api.me).toHaveBeenCalledWith("acme");
    await userEvent.click(within(mine).getByRole("button", { name: "Whole gateway" }));
    const whole = await screen.findByRole("dialog", { name: "Model gateway" });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Your model access" })).toBeNull());
    // And back: the gateway's header has You.
    await userEvent.click(within(whole).getByRole("button", { name: "You" }));
    mine = await screen.findByRole("dialog", { name: "Your model access" });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Model gateway" })).toBeNull());

    closeGatewayMe();
    vi.mocked(api.me).mockImplementation(async () => me(false));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Your model access" })).toBeNull());
    await userEvent.click(screen.getByRole("button", { name: "Your model access" }));
    mine = await screen.findByRole("dialog", { name: "Your model access" });
    await waitFor(() => expect(mine).toHaveTextContent("And 1 account others connected"));
    expect(mine).not.toHaveTextContent("matthew@");
    expect(within(mine).queryByRole("button", { name: "Whole gateway" })).toBeNull();
  });
});
