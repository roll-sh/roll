/**
 * Model access in one click (docs/code/gateway.md, "One click"): the steps run in order against
 * fakes (rent, the sandbox's hello, the gateway started there, the plan saved with new sandboxes
 * on, every machine joined), what a machine card offers, and the gateway's accounts per provider
 * (what a machine that goes through it still needs).
 */
import { describe, expect, it, onTestFinished, vi } from "vitest";
import type { GatewayInfo, GatewayPlan, Machine } from "./agents-api";
import { AgentsClient } from "./agents-client";
import { DemoOwner } from "./agents-demo";
import { gatewayOn } from "./agents-gateway";
import { accessOffer, accountsNeeded, gatewayBehind, gatewayProviders, gatewaySigninsOn, HELLO_WAIT_MS, hostAccounts, hostProblem, hostSignins, MODEL_PROVIDERS, NEEDS_UPDATE, setUpModelAccess, signinBlocked, type AccessDeps, type AccessStep } from "./model-access";
import type { SandboxList, SandboxOffer } from "./sandboxes-api";
import { machine, machineConfig, provider } from "@/test/agents";

const ready = (over: Partial<Machine>): Machine => {
  const m = machine(over);
  return { ...m, info: { ...m.info!, seal_key: "seal", settings: machineConfig() } };
};
const until = async (what: string, ok: () => boolean, ms = 4000) => {
  const t0 = Date.now();
  while (!ok()) {
    if (Date.now() - t0 > ms) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 5));
  }
};
const size = (name: string, cpu: number) => ({ name, cpu, memory_gb: cpu * 2, disk_gb: 20, tier: "shared", hourly: {} }) as unknown as SandboxOffer;

function fakes(machines: Machine[]) {
  let plan: GatewayPlan | null = null;
  let polls = 0;
  const rented = ready({ id: "mch_new", name: "model-access", sandbox: { size: "small", tier: "shared", status: "running" } });
  const deps: AccessDeps = {
    list: async () => ({ sandboxes: [], sizes: [size("large", 8), size("small", 2)], max: 5, unlimited: false, enabled: true, local: false }) as SandboxList,
    create: vi.fn(async () => ({ sandbox: { id: "sbx_new", name: "model-access" }, machine: { ...rented, info: null } }) as never),
    // The new sandbox says hello on the third look.
    machines: async () => (++polls >= 3 ? [...machines, rented] : [...machines, { ...rented, online: false, info: null }]),
    configure: vi.fn(async () => {}),
    getPlan: async () => plan,
    savePlan: vi.fn(async (p: GatewayPlan) => (plan = { ...p, members: plan?.members ?? [] })),
    join: vi.fn(async (m: Machine) => {
      if (m.id === "mch_bad") throw new Error("the gateway's computer didn't answer");
      plan!.members = [...(plan!.members ?? []), { machine: m.id, url: "", client: `gwc_${m.id}`, joined_at: 1 }];
    }),
    sleep: async () => {},
    now: () => 1000,
  };
  return { deps, rented };
}

describe("model access in one click", () => {
  it("rents the smallest sandbox, waits for its hello, starts the gateway there, saves the plan and joins every machine", async () => {
    const mbp = ready({ id: "mch_mbp", name: "ada-mbp" });
    const bad = ready({ id: "mch_bad", name: "old-box" });
    const away = ready({ id: "mch_off", name: "travel", online: false });
    const { deps } = fakes([mbp, bad, away]);
    const steps: AccessStep[] = [];
    const { host, plan } = await setUpModelAccess(deps, {}, (s) => steps.push(s));

    expect(deps.create).toHaveBeenCalledWith({ name: "model-access", size: "small" });
    expect(host.id).toBe("mch_new");
    expect(deps.configure).toHaveBeenCalledWith(expect.objectContaining({ id: "mch_new" }), expect.objectContaining({ enabled: true }));
    // Pressing the button is reading the notice beside it; new sandboxes join on their own.
    expect(deps.savePlan).toHaveBeenCalledWith(expect.objectContaining({ host: "mch_new", new_sandboxes: true, acknowledged_at: 1000 }));
    expect(steps.map((s) => (s.step === "joined" ? `joined ${s.name}${s.error ? " (failed)" : s.skipped ? " (skipped)" : ""}` : s.step))).toEqual([
      "renting",
      "starting",
      "configuring",
      "saving",
      // The host first, then the others by name: one failing doesn't stop the rest.
      "joining",
      "joined model-access",
      "joining",
      "joined ada-mbp",
      "joining",
      "joined old-box (failed)",
      "joined travel (skipped)",
      "done",
    ]);
    expect(plan.members?.map((m) => m.machine)).toEqual(["mch_new", "mch_mbp"]);
  });

  /** A sandbox that didn't start in time stays rented: Try again waits for that one, never renting a second. */
  it("tries again on the sandbox it rented, never renting a second", async () => {
    const { deps } = fakes([]);
    let t = 0;
    deps.now = () => t;
    deps.sleep = async () => void (t += HELLO_WAIT_MS);
    const steps: AccessStep[] = [];
    await expect(setUpModelAccess(deps, {}, (s) => steps.push(s))).rejects.toThrow(/didn't connect/);
    expect(steps.find((s) => s.step === "starting")).toMatchObject({ id: "mch_new" });
    t = 0;
    deps.sleep = async () => {};
    const { host } = await setUpModelAccess(deps, { rented: "mch_new" }, () => {});
    expect(host.id).toBe("mch_new");
    expect(deps.create).toHaveBeenCalledTimes(1);
  });

  it("runs on a machine the person picked instead, a sandbox too, and never renting", async () => {
    const box = ready({ id: "mch_box", name: "build-box", sandbox: { size: "small", tier: "shared", status: "running" } });
    expect(hostProblem(box)).toBeNull();
    const { deps } = fakes([box]);
    const { host } = await setUpModelAccess(deps, { host: "mch_box" }, () => {});
    expect(host.id).toBe("mch_box");
    expect(deps.create).not.toHaveBeenCalled();
    expect(hostProblem(ready({ id: "mch_gone", sandbox: { size: "small", tier: "shared", status: "failed" } }))).toMatch(/isn't running/);
  });

  it("plays through in the demo (?demo=empty): rented, configured, every machine on it, a sign-in, and a new sandbox joining on its hello", async () => {
    const demo = new DemoOwner(0.01, false, true);
    onTestFinished(() => demo.dispose());
    const client = new AgentsClient("demo", demo, (fn) => queueMicrotask(fn));
    const release = client.hold();
    onTestFinished(release);
    const services = demo.services();
    const gw = services.gateway!;
    // The first sandbox, as the first-run screen rents it: its providers need a login.
    const { machine: first } = await services.sandboxes.create("demo", { name: "first", env: {} });
    await until("it to boot", () => !!client.data.machines.get(first.id)?.value.info);
    const machines = async () => [...client.data.machines.values()].map((r) => r.value);
    const deps: AccessDeps = {
      list: () => services.sandboxes.list("demo"),
      create: (req) => services.sandboxes.create("demo", req),
      machines,
      configure: async (h, settings) => void (await gatewayOn(client, h).configure(settings)),
      getPlan: () => gw.get("demo"),
      savePlan: (p) => gw.save("demo", p),
      join: (m) => gw.join("demo", { machine: m.id }),
      sleep: (ms) => new Promise((r) => setTimeout(r, ms / 100)),
      now: () => Date.now(),
    };
    const { host, plan } = await setUpModelAccess(deps, {}, () => {});
    expect(host.sandbox).toBeTruthy();
    // The first sandbox reaches the gateway on the other sandbox through roll's relay.
    expect(plan.members?.find((m) => m.machine === first.id)).toMatchObject({ relay: true, client: expect.any(String) });
    await until("its endpoint", () => client.data.machines.get(first.id)?.value.info?.providers.every((p) => p.auth === "ready") === true);

    // The host reports its sign-ins; a device flow finishes on its own in the demo.
    const on = client.data.machines.get(host.id)!.value;
    expect(hostSignins(on)).toContain("codex");
    const started = await gatewaySigninsOn(client, on).start("codex");
    expect(started.code).toBeTruthy();
    await until("the account", () => hostAccounts(client.data.machines.get(host.id)?.value).length === 1);

    // The account is the gateway's: the first sandbox's Codex is served, its Claude Code still needs one.
    const after = client.data.machines.get(host.id)!.value;
    expect(gatewayProviders(after).find((p) => p.provider.id === "codex")?.accounts).toHaveLength(1);
    expect(accountsNeeded(client.data.machines.get(first.id)!.value, await gw.get("demo"), after).map((p) => p.id)).not.toContain("codex");

    // A sandbox rented later joins on its hello: its card never shows the sign-in wall.
    const { machine: later } = await services.sandboxes.create("demo", { name: "later", env: {} });
    await until("it to join", () => client.data.machines.get(later.id)?.value.info?.providers.every((p) => p.auth === "ready") === true);
    expect((await gw.get("demo"))?.members?.some((m) => m.machine === later.id && m.relay)).toBe(true);
  });

  it("groups the gateway's accounts by provider, and says what a machine on it still needs", () => {
    const info = (over: Partial<GatewayInfo>): GatewayInfo => ({ settings: { enabled: true, port: 8790 }, keys: [], clients: [], run: { state: "running", addresses: [], since: 1 }, ...over });
    const gw = (i: GatewayInfo) => ({ ...ready({ id: "mch_gw", name: "model-access" }), info: { ...ready({}).info!, settings: machineConfig({}, { gateway: i }) } });
    const plan: GatewayPlan = { host: "mch_gw", members: [], acknowledged_at: 1, updated_at: 1 };
    const laptop = (providers: string[]) => {
      const m = ready({ id: "mch_mbp", name: "ada-mbp" });
      return { ...m, info: { ...m.info!, providers: [provider({ id: "claude", name: "Claude Code" }), provider({ id: "codex", name: "Codex" })], settings: machineConfig({}, { endpoints: [{ id: "roll-gateway", name: "roll gateway on model-access", kind: "gateway", base_url: "http://127.0.0.1:8790", providers, key: "sealed", models: [] }] }) } } as Machine;
    };

    // An older host: every provider still listed, each needing a gateway update; the API keys stay.
    const old = gw(info({}));
    expect(gatewayProviders(old).map((p) => p.provider.id)).toEqual(MODEL_PROVIDERS.map((p) => p.id));
    expect(gatewayProviders(old).every((p) => signinBlocked(old, p.provider) === NEEDS_UPDATE)).toBe(true);
    expect(gatewayBehind(old)).toBe(true);
    expect(accountsNeeded(laptop(["claude", "codex"]), plan, old).map((p) => p.id)).toEqual(["claude", "codex"]);

    // Two Claude accounts take turns; a ChatGPT key; the rest listed, Copilot the only other it can sign in to.
    const two = gw(
      info({
        signins: ["claude", "codex", "copilot"],
        accounts: [
          { id: "gwa_1", provider: "claude", email: "a@example.com", state: "ready", created_at: 1 },
          { id: "gwa_2", provider: "claude", email: "b@example.com", state: "cooling", created_at: 2 },
        ],
        settings: { enabled: true, port: 8790, upstreams: [{ id: "openai", name: "OpenAI", kind: "openai" }] },
        keys: [{ upstream: "openai", key: "sealed" }],
      }),
    );
    const rows = gatewayProviders(two);
    expect(rows.slice(0, 2).map((p) => [p.provider.id, p.accounts.length, p.key])).toEqual([
      ["claude", 2, false],
      ["codex", 0, true],
    ]);
    expect(rows.filter((p) => !signinBlocked(two, p.provider)).map((p) => p.provider.id)).toEqual(["claude", "codex", "copilot"]);
    expect(gatewayBehind(two)).toBe(true);
    expect(gatewayBehind(gw(info({ signins: MODEL_PROVIDERS.map((p) => p.id) })))).toBe(false);
    expect(accountsNeeded(laptop(["claude", "codex"]), plan, two)).toEqual([]);

    // Only what it sends through the gateway: a machine keeping Codex elsewhere doesn't need ChatGPT.
    const claudeOnly = gw(info({ signins: ["claude"], accounts: [{ id: "gwa_1", provider: "claude", state: "signed_out", created_at: 1 }] }));
    expect(accountsNeeded(laptop(["claude"]), plan, claudeOnly).map((p) => p.id)).toEqual(["claude"]);
    expect(accountsNeeded(laptop(["claude"]), null, claudeOnly)).toEqual([]);
  });

  it("offers set up, use, or says a new sandbox is joining", () => {
    const srv = ready({ id: "mch_srv", name: "ai-server" });
    const sbx = ready({ id: "mch_sbx", name: "sbx", sandbox: { size: "small", tier: "shared", status: "running" } });
    const laptop = ready({ id: "mch_mbp", name: "ada-mbp" });
    const plan: GatewayPlan = { host: "mch_srv", members: [], new_sandboxes: true, acknowledged_at: 1, updated_at: 1 };
    expect(accessOffer(laptop, null, [srv, laptop])).toEqual({ kind: "setup" });
    expect(accessOffer(laptop, plan, [srv, laptop])).toMatchObject({ kind: "use", name: "roll gateway on ai-server" });
    expect(accessOffer(sbx, plan, [srv, sbx])).toMatchObject({ kind: "joining" });
    // Its join failed: it's offered again, not left joining.
    expect(accessOffer(sbx, { ...plan, members: [{ machine: "mch_sbx", url: "", error: "no", joined_at: 1 }] }, [srv, sbx])).toMatchObject({ kind: "use" });
  });
});
