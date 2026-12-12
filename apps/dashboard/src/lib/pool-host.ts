/**
 * Where an org's pool runs (docs/code/bots.md §6.3): one of its machines, one of its sandboxes
 * whose daemon says it carries the proxy (`MachineInfo.pool`: the sandbox image's pinned
 * CLIProxyAPI), or a sandbox rented for it. Renting one is three steps, said as they happen:
 * the sandbox is rented (the smallest size, billed to the org), its daemon says hello, and the
 * pool is made on it. The server decides whether the sandbox can host it; this only waits for it
 * to say.
 */

import type { Machine } from "./agents-api";
import type { Pool, PoolCreate } from "./bots-api";
import type { CreatedSandbox, NewSandbox, Sandbox, SandboxList, SandboxOffer } from "./sandboxes-api";

/** A sandbox of the org's, as a host for its pool. */
export interface PoolSandbox {
  /** Its machine (`mch_…`). */
  id: string;
  label: string;
  /** Its daemon said it carries the proxy. */
  can: boolean;
  /** Why it can't, when it can't. */
  why: string | null;
}

/** The org's sandboxes as pool hosts: those whose daemon carries the proxy can be picked. */
export function poolSandboxes(machines: readonly Machine[]): PoolSandbox[] {
  return machines
    .filter((m) => m.sandbox && m.sandbox.status !== "deleting" && m.sandbox.status !== "failed")
    .map((m) => ({
      id: m.id,
      label: m.name,
      can: !!m.info?.pool,
      why: m.info?.pool ? null : m.info ? "Its image has no pool proxy: rent a new sandbox for the pool instead." : "It hasn't connected yet.",
    }));
}

/** The smallest size on offer: fewest CPUs, then memory, then disk. */
export function smallestSize(sizes: readonly SandboxOffer[]): SandboxOffer | undefined {
  return [...sizes].sort((a, b) => a.cpu - b.cpu || a.memory_gb - b.memory_gb || a.disk_gb - b.disk_gb)[0];
}

export type RentStep =
  | { step: "renting"; size: string }
  | { step: "starting"; sandbox: Sandbox }
  | { step: "making"; sandbox: Sandbox }
  | { step: "done"; pool: Pool };

export interface RentDeps {
  list: () => Promise<SandboxList>;
  create: (req: NewSandbox) => Promise<CreatedSandbox>;
  machines: () => Promise<Machine[]>;
  createPool: (body: PoolCreate) => Promise<Pool>;
  sleep: (ms: number) => Promise<void>;
  now: () => number;
}

/** How long a new sandbox has to say hello, and how often it's looked at meanwhile. */
export const HELLO_WAIT_MS = 5 * 60_000;
export const HELLO_EVERY_MS = 2_000;

/**
 * Rent the smallest sandbox (or wait again for `again`, the one an earlier try rented, while it's
 * alive: never a second), wait for its daemon's hello, then make the pool on it; `onStep` at each step. Throws with what went wrong, in words: the sandbox stays (in Sandboxes) unless it
 * failed, so the pool can be made on it once it's up.
 */
export async function poolOnNewSandbox(deps: RentDeps, onStep: (s: RentStep) => void, cancelled: () => boolean = () => false, again?: Sandbox): Promise<Pool> {
  let sandbox: Sandbox;
  let machine: { id: string };
  const prior = again ? (await deps.machines()).find((m) => m.id === again.machine) : undefined;
  if (again && prior && prior.sandbox?.status !== "failed" && prior.sandbox?.status !== "deleting") {
    sandbox = again;
    machine = prior;
  } else {
    const list = await deps.list();
    if (!list.enabled) throw new Error("Sandboxes aren't on for this roll server.");
    const size = smallestSize(list.sizes);
    if (!size) throw new Error("This roll server offers no sandbox sizes.");
    onStep({ step: "renting", size: size.name });
    ({ sandbox, machine } = await deps.create({ name: "pool", size: size.name }));
  }
  onStep({ step: "starting", sandbox });
  const until = deps.now() + HELLO_WAIT_MS;
  for (;;) {
    if (cancelled()) throw new Error(`Stopped waiting: ${sandbox.name} stays in Sandboxes, and the pool can be made on it once it's up.`);
    const m = (await deps.machines()).find((x) => x.id === machine.id);
    if (m?.sandbox?.status === "failed" || m?.sandbox?.status === "deleting") throw new Error(`${sandbox.name} didn't start. Delete it from Sandboxes and try again.`);
    if (m?.info) {
      if (!m.info.pool) throw new Error(`${sandbox.name} came up without the pool's proxy: this roll server's sandbox image is older than pools on sandboxes.`);
      break;
    }
    if (deps.now() >= until) throw new Error(`${sandbox.name} didn't connect within ${HELLO_WAIT_MS / 60_000} minutes: it stays in Sandboxes, and the pool can be made on it once it's up.`);
    await deps.sleep(HELLO_EVERY_MS);
  }
  onStep({ step: "making", sandbox });
  const pool = await deps.createPool({ host: { kind: "sandbox", id: sandbox.id } });
  onStep({ step: "done", pool });
  return pool;
}
