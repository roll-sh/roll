import { describe, expect, it } from "vitest";
import type { Machine } from "./agents-api";
import type { Pool, PoolCreate } from "./bots-api";
import { poolOnNewSandbox, poolSandboxes, type RentDeps, type RentStep } from "./pool-host";
import type { NewSandbox, Sandbox, SandboxList, SandboxOffer } from "./sandboxes-api";

const price = { running: { price_usd: 0.02 }, stopped: { price_usd: 0.001 } };
const offer = (name: string, cpu: number, memory_gb: number): SandboxOffer => ({ name, cpu, memory_gb, disk_gb: 10, tier: "shared", hourly: price });
const list: SandboxList = { sandboxes: [], sizes: [offer("medium", 2, 4), offer("small", 1, 2), offer("large", 4, 8)], max: 5, unlimited: false, enabled: true, local: false };
const sandbox = { id: "sbx_1", name: "pool", machine: "mch_1" } as Sandbox;
const machine = (info: Machine["info"], status: "creating" | "running" | "failed" = "running"): Machine =>
  ({ id: "mch_1", name: "pool", online: !!info, info, sandbox: { size: "small", tier: "shared", status }, appearance: {}, created_at: 1, last_seen: null }) as Machine;
const hello = (pool?: string) => ({ hostname: "h", os: "linux", arch: "x86_64", version: "1", home: "/home/roll", providers: [], settings: null, seal_key: "k", pool });

/** A server whose new sandbox says hello on the third look, with `pool` (the image's proxy). */
function server(pool: string | undefined) {
  const made: NewSandbox[] = [];
  const pools: PoolCreate[] = [];
  let looks = 0;
  let t = 0;
  const deps: RentDeps = {
    list: async () => list,
    create: async (req) => (made.push(req), { sandbox, machine: machine(null, "creating") }),
    machines: async () => [++looks < 3 ? machine(null, "creating") : machine(hello(pool))],
    createPool: async (body) => (pools.push(body), { state: "ready", host: { kind: "sandbox", id: "mch_1", label: "pool" } } as Pool),
    sleep: async (ms) => void (t += ms),
    now: () => t,
  };
  return { deps, made, pools, looks: () => looks };
}

describe("a pool on a new sandbox", () => {
  it("rents the smallest size, waits for its hello, then makes the pool on it, saying each step", async () => {
    const s = server("v8.1.4");
    const steps: RentStep["step"][] = [];
    const pool = await poolOnNewSandbox(s.deps, (step) => steps.push(step.step));
    expect(s.made).toEqual([{ name: "pool", size: "small" }]);
    expect(s.looks()).toBe(3);
    expect(s.pools).toEqual([{ host: { kind: "sandbox", id: "sbx_1" } }]);
    expect(steps).toEqual(["renting", "starting", "making", "done"]);
    expect(pool.host.kind).toBe("sandbox");
  });

  it("makes no pool on a sandbox whose image has no proxy, and says why", async () => {
    const s = server(undefined);
    await expect(poolOnNewSandbox(s.deps, () => {})).rejects.toThrow(/without the pool's proxy/);
    expect(s.pools).toEqual([]);
  });

  it("lists only the org's sandboxes that carry the proxy as hosts to pick", () => {
    const hosts = poolSandboxes([machine(hello("v8.1.4")), { ...machine(hello()), id: "mch_2", name: "old" }, { ...machine(null), id: "mch_3", sandbox: null }]);
    expect(hosts.map((h) => [h.id, h.can])).toEqual([
      ["mch_1", true],
      ["mch_2", false],
    ]);
  });
});
