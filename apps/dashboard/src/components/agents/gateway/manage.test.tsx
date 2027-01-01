/**
 * Managing the gateway from its card's "…" (docs/code/gateway.md, "Managing it"): Move to… lists
 * the owner's machines (one that can't take it says why) and a new sandbox, and runs without a
 * dialog, one line saying how it goes, what it left to do once it's done, and Try again when it
 * failed, the gateway staying where it was. Removing asks first, saying what's deleted, then
 * offers to delete the sandbox one click rented for it. A gateway on a sandbox whose roll is too
 * old for sign-ins updates in one click: a new sandbox, what didn't move counted, the old one
 * offered for deletion, its other work said first.
 */
import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Command, GatewayInfo, GatewayMoved, GatewayPlan } from "@/lib/agents-api";
import type { GatewayApi, GatewayShares, GatewaySharesApi } from "@/lib/agents-gateway-api";
import { MOVE_OLD_KEY } from "@/lib/gateway-move";
import { MODEL_PROVIDERS } from "@/lib/model-access";
import type { Sandbox } from "@/lib/sandboxes-api";
import { machine, machineConfig, mirrored, provider, SEAL_KEY, thread } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, SIZE } from "@/test/agents-render";
import { GatewayMenu, ManageLine, MoveToOrg, resetGatewayManage, UpdateGatewayLine } from "./manage";

const running: GatewayInfo = { settings: { enabled: true, port: 8790 }, keys: [], clients: [], run: { state: "running", addresses: ["127.0.0.1:8790"], since: 1 } };
const info = (name: string, gateway?: GatewayInfo) => ({ hostname: name, os: "linux" as const, arch: "x86_64", version: "0.1.0", home: "/home/roll", providers: [provider()], settings: machineConfig({}, gateway ? { gateway } : {}), seal_key: SEAL_KEY });
const HOST = machine({ id: "mch_gw", name: "model-access", sandbox: { size: "small", tier: "shared", status: "running" }, info: info("model-access", running) });
const LAPTOP = machine({ id: "mch_mbp", name: "ada-mbp", info: info("ada-mbp") });
const OLD = machine({ id: "mch_old", name: "old-box" });
const PLAN: GatewayPlan = { host: HOST.id, members: [{ machine: LAPTOP.id, url: "http://127.0.0.1:41875", relay: true, client: "gwc_1", joined_at: 1 }], new_sandboxes: true, acknowledged_at: 1, updated_at: 1 };

function setup(gw: Partial<GatewayApi>, over: NonNullable<Parameters<typeof fakeServices>[0]> = {}) {
  const sent: Command[] = [];
  const api: GatewayApi = { get: vi.fn(async () => PLAN), save: vi.fn(), remove: vi.fn(async () => {}), join: vi.fn(), leave: vi.fn(async () => {}), move: vi.fn(), setPublic: vi.fn(), newKey: vi.fn(), revokeKey: vi.fn(), ...gw } as GatewayApi;
  const h = agentsHarness({ machines: [HOST, LAPTOP, OLD], reply: (c) => (sent.push(c), { type: "ok" }), ctx: { services: fakeServices({ gateway: api, ...over }) } });
  renderAgents(
    <>
      <GatewayMenu plan={PLAN} host={HOST} machines={[HOST, LAPTOP, OLD]} />
      <ManageLine />
    </>,
    h,
  );
  return { api, sent };
}

async function pick(...path: string[]) {
  await userEvent.click(screen.getByRole("button", { name: "Manage the gateway" }));
  let menu = await screen.findByRole("menu", { name: "Manage the gateway" });
  for (const [i, name] of path.entries()) {
    await userEvent.click(within(menu).getByRole("menuitem", { name: new RegExp(`^${name}`) }));
    if (i < path.length - 1) menu = await screen.findByRole("menu", { name });
  }
}

afterEach(() => {
  resetGatewayManage();
  vi.restoreAllMocks();
});

describe("the gateway card's menu", () => {
  it("moves the gateway in one click, quietly, and says what's left to do", async () => {
    let done: (m: GatewayMoved) => void = () => {};
    const move = vi.fn(() => new Promise<GatewayMoved>((r) => (done = r)));
    setup({ move });
    await userEvent.click(screen.getByRole("button", { name: "Manage the gateway" }));
    const menu = await screen.findByRole("menu", { name: "Manage the gateway" });
    expect(within(menu).getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["Move to…", "Restart", "Stop", "Settings", "Remove model access…"]);
    await userEvent.click(within(menu).getByRole("menuitem", { name: /^Move to/ }));
    const targets = await screen.findByRole("menu", { name: "Move to…" });
    const rows = within(targets).getAllByRole("menuitem");
    expect(rows.map((r) => r.textContent)).toEqual(["ada-mbp", "old-boxUpdate roll on it first.", "A new sandboxroll rents a small one, billed to you."]);
    expect(targets).toHaveTextContent("Your machines' AI requests go out from the one you pick.");
    expect(rows[1]).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(rows[0]);

    expect(move).toHaveBeenCalledWith("acme", LAPTOP.id);
    const status = await screen.findByRole("status");
    expect(status).toHaveTextContent("Moving the gateway…");
    expect(status).toHaveTextContent("Moving its accounts and keys to ada-mbp");
    expect(screen.queryByRole("dialog")).toBeNull();

    await act(async () => done({ plan: { ...PLAN, host: LAPTOP.id }, left: [{ what: "Claude (ada@example.com)", why: "signed out: sign in again" }], wiped: false }));
    const after = await screen.findByText("The gateway runs on ada-mbp now.");
    expect(after.parentElement).toHaveTextContent("Claude (ada@example.com): signed out: sign in again");
    expect(after.parentElement).toHaveTextContent("model-access forgets the gateway as it next connects.");
  });

  it("keeps the gateway where it was when the move fails, with Try again", async () => {
    const move = vi.fn(async () => {
      throw new Error("ada-mbp: the gateway's box: not for this machine");
    });
    setup({ move });
    await pick("Move to…", "ada-mbp");
    expect(await screen.findByRole("alert")).toHaveTextContent("not for this machine");
    expect(screen.getByText(/It keeps running on model-access, with everything it had/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(move).toHaveBeenCalledTimes(2));
    expect(move).toHaveBeenLastCalledWith("acme", LAPTOP.id);
  });

  it("removes model access only after asking, then offers the sandbox rented for it", async () => {
    const asked: string[] = [];
    vi.spyOn(window, "confirm").mockImplementation((q) => (asked.push(String(q)), true));
    const remove = vi.fn(async () => null);
    const list = vi.fn(async () => ({ sandboxes: [{ id: "sbx_1", machine: HOST.id }], sizes: [], max: 5, unlimited: false, enabled: true, local: true }));
    const { api, sent } = setup({}, { sandboxes: { list: list as never, remove } });
    await pick("Remove model access");
    await waitFor(() => expect(remove).toHaveBeenCalledWith("acme", "sbx_1"));
    expect(asked[0]).toMatch(/^Remove model access\? ada-mbp stops using it.*model-access stops the gateway and signs out of every account on it/);
    expect(asked[1]).toMatch(/^Delete the sandbox model-access too\?/);
    expect(api.leave).toHaveBeenCalledWith("acme", LAPTOP.id);
    expect(sent.map((c) => c.type)).toEqual(["gateway.remove"]);
    expect(api.remove).toHaveBeenCalledWith("acme");
  });

  it("removes nothing when the person keeps it", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(false);
    const { api, sent } = setup({});
    await pick("Remove model access");
    await waitFor(() => expect(window.confirm).toHaveBeenCalled());
    expect(api.leave).not.toHaveBeenCalled();
    expect(api.remove).not.toHaveBeenCalled();
    expect(sent).toEqual([]);
  });

  it("updates a gateway too old for sign-ins on a new sandbox, says what didn't move, and offers the old one", async () => {
    const asked: string[] = [];
    vi.spyOn(window, "confirm").mockImplementation((q) => (asked.push(String(q)), true));
    const fresh = machine({ id: "mch_new", name: "model-access-2", sandbox: { size: "small", tier: "shared", status: "running" }, info: info("model-access-2") });
    let h: ReturnType<typeof agentsHarness> | undefined;
    const create = vi.fn(async () => {
      h!.client.enqueue({ type: "machine", cursor: 2, machine: fresh });
      return { sandbox: { id: "sbx_2", name: "model-access" }, machine: { id: fresh.id } } as never;
    });
    const list = vi.fn(async () => ({ sandboxes: [{ id: "sbx_1", machine: HOST.id }], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true }));
    const remove = vi.fn(async () => null);
    const move = vi.fn(async (): Promise<GatewayMoved> => ({ plan: { ...PLAN, host: fresh.id }, left: [{ what: "Anthropic's key", why: MOVE_OLD_KEY }, { what: "OpenAI's key", why: MOVE_OLD_KEY }], wiped: true }));
    const api = { get: vi.fn(async () => PLAN), move } as unknown as GatewayApi;
    h = agentsHarness({ machines: [HOST, LAPTOP], entities: [mirrored("thread", thread({ id: "thr_1" }), 3, HOST.id)], ctx: { services: fakeServices({ gateway: api, sandboxes: { list: list as never, create, remove } }) } });
    renderAgents(
      <>
        <UpdateGatewayLine host={HOST} />
        <ManageLine />
      </>,
      h,
    );
    await userEvent.click(screen.getByRole("button", { name: "Update the gateway" }));

    expect(await screen.findByText("The gateway is up to date, on model-access-2.")).toBeInTheDocument();
    expect(asked[0]).toMatch(/model-access keeps its 1 thread: only the gateway moves/);
    expect(create).toHaveBeenCalledTimes(1);
    expect(move).toHaveBeenCalledWith("acme", fresh.id);
    expect(screen.getByText("2 API keys need adding again: Anthropic and OpenAI.")).toBeInTheDocument();
    await waitFor(() => expect(remove).toHaveBeenCalledWith("acme", "sbx_1"));
    expect(asked[1]).toMatch(/^Delete the sandbox model-access too\? .*its 1 thread goes with it/);
  });

  it("moves it to an organization after asking, on a sandbox rented there, and offers the old one", async () => {
    const asked: string[] = [];
    vi.spyOn(window, "confirm").mockImplementationOnce((q) => (asked.push(String(q)), false)).mockImplementation((q) => (asked.push(String(q)), true));
    const fresh = machine({ id: "mch_org", name: "model-access", sandbox: { size: "small", tier: "shared", status: "running" }, info: info("model-access") });
    const create = vi.fn(async () => ({ sandbox: { id: "sbx_2", name: "model-access" }, machine: { id: fresh.id } }) as never);
    const list = vi.fn(async () => ({ sandboxes: [{ id: "sbx_1", machine: HOST.id }], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true }));
    const remove = vi.fn(async () => null);
    const shares = { machines: vi.fn(async () => [fresh]), move: vi.fn(async (): Promise<GatewayMoved> => ({ plan: { ...PLAN, host: fresh.id, members: [] }, wiped: true })) } as unknown as GatewaySharesApi;
    const all: GatewayShares = {
      shares: [{ org: { id: "own_1", name: "warm" }, sandboxes: true, since: 1, active: true, machines: [], bots: 0 }],
      orgs: [{ id: "own_2", name: "crew", uses: null }, { id: "own_3", name: "own", uses: { id: "own_3", name: "own" } }],
    };
    const h = agentsHarness({ machines: [HOST, LAPTOP], ctx: { services: fakeServices({ gateway: { get: vi.fn(async () => PLAN), shares } as unknown as GatewayApi, sandboxes: { list: list as never, create, remove } }) } });
    renderAgents(
      <>
        <MoveToOrg all={all} />
        <ManageLine />
      </>,
      h,
    );
    const choose = async () => {
      await userEvent.click(screen.getByRole("button", { name: "Move it to an organization" }));
      const menu = await screen.findByRole("menu", { name: "Move it to an organization" });
      expect(within(menu).getAllByRole("menuitem").map((i) => i.textContent)).toEqual(["crew", "warm"]);
      await userEvent.click(within(menu).getByRole("menuitem", { name: "crew" }));
    };
    await choose();
    await waitFor(() => expect(asked).toHaveLength(1));
    expect(asked[0]).toMatch(/^Move your model access to crew\? .*billed to crew.*Your own space stops using it, and so does warm\./);
    expect(create).not.toHaveBeenCalled();

    await choose();
    expect(await screen.findByText("crew has its own model access now: yours moved there.")).toBeInTheDocument();
    expect(create).toHaveBeenCalledWith("crew", { name: "model-access", size: SIZE.name });
    expect(shares.move).toHaveBeenCalledWith("acme", "crew", fresh.id);
    await waitFor(() => expect(remove).toHaveBeenCalledWith("acme", "sbx_1"));
  });

  it("says a newer gateway is out, and updates it in place when asked", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    const current = { ...HOST, info: info("model-access", { ...running, signins: MODEL_PROVIDERS.map((p) => p.id) }) };
    const sb = { id: "sbx_1", machine: HOST.id, name: "model-access", status: "running", desired: "running", update_available: true, image_pending: false, image_failed: false } as Sandbox;
    const update = vi.fn(async () => sb);
    const reload = vi.fn();
    const h = agentsHarness({
      machines: [current],
      ctx: { services: fakeServices({ sandboxes: { update } }), sandboxes: { list: null, error: null, byMachine: new Map([[HOST.id, sb]]), usage: new Map(), reload } as never },
    });
    renderAgents(<UpdateGatewayLine host={current} />, h);
    expect(screen.getByText(/installs by itself while the gateway sleeps/)).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Update now" }));
    await waitFor(() => expect(update).toHaveBeenCalledWith("acme", "sbx_1"));
    expect(reload).toHaveBeenCalled();
  });

  it("moves an old sandbox's gateway to a new sandbox as the update", async () => {
    const create = vi.fn(() => new Promise<never>(() => {}));
    setup({}, { sandboxes: { create } });
    await pick("Move to…", "A new sandbox");
    expect(await screen.findByRole("status")).toHaveTextContent("Updating the gateway…");
    expect(create).toHaveBeenCalledWith("acme", expect.objectContaining({ name: "model-access" }));
  });
});
