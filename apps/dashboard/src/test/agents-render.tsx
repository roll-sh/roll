/** Render agents canvas components with a real `AgentsClient` over a fake transport. */
import { memoryLookup } from "@/lib/lookup-api";
import { render } from "@testing-library/react";
import type { ReactElement } from "react";
import { createMemoryHistory, type RouterHistory } from "@tanstack/react-router";
import { bindAgentsHistory } from "@/lib/agents-surface";
import { beforeEach, vi, type Mock } from "vitest";
import type { Command, EndpointProfile, Machine, MachineId, Mirrored, Reply, SandboxPrice } from "@/lib/agents-api";
import { AgentsClient, type AgentsTransport } from "@/lib/agents-client";
import { memoryCanvas, memoryEndpoints, memorySettings, type AgentsServices } from "@/lib/agents-services";
import { NO_INTEGRATIONS } from "@/lib/integrations-api";
import { DISCONNECTED, memoryLinear } from "@/lib/linear-api";
import type { SandboxCharges, SandboxOffer } from "@/lib/sandboxes-api";
import { AgentsContext, type AgentsCtx } from "@/components/agents/use-agents";
import { machine as machineFixture, M1, mirrored, thread as threadFixture } from "./agents";

export let agentsHistory: RouterHistory;
beforeEach(() => {
  agentsHistory = createMemoryHistory({ initialEntries: ["/dashboard"] });
  return bindAgentsHistory(agentsHistory);
});

export interface AgentsHarness {
  client: AgentsClient;
  /** Every command sent, with its machine. */
  command: Mock<(machine: MachineId, id: string, command: Command) => Promise<Reply>>;
  ctx: AgentsCtx;
  openThread: Mock<(thread: string) => void>;
  close: Mock<() => void>;
  focus: Mock<(key: string) => void>;
}

export function agentsHarness(
  opts: {
    machines?: Machine[];
    entities?: Mirrored[];
    follow?: string[];
    reply?: (c: Command) => Reply;
    ctx?: Partial<AgentsCtx>;
    /** A `created` reply to thread.create/fork comes after its thread's record, as the daemon's
     * does (else the dashboard waits up to 2 s for it). false: the test sends the record itself. */
    records?: boolean;
    /** The state load (default: an empty state at once). */
    state?: AgentsTransport["state"];
  } = {},
): AgentsHarness {
  let cursor = 10_000;
  const command = vi.fn(async (m: MachineId, _id: string, c: Command): Promise<Reply> => {
    const r = opts.reply?.(c) ?? { type: "ok" };
    if (opts.records !== false && r.type === "created" && (c.type === "thread.create" || c.type === "thread.fork") && !client.data.threads.has(r.id)) {
      const from = c.type === "thread.fork" ? client.data.threads.get(c.thread)?.value : undefined;
      const project = c.type === "thread.create" ? c.project : (from?.project ?? "prj_1");
      client.enqueue({ type: "entity", ...mirrored("thread", threadFixture({ ...from, id: r.id, project, title: (c.type === "thread.create" && (c.title ?? c.prompt)) || "New thread" }), ++cursor, m) });
    }
    return r;
  });
  const transport: AgentsTransport = {
    state: opts.state ?? (async () => ({ cursor: 0, machines: [], entities: [] })),
    stream: () => () => {},
    command,
  };
  const client = new AgentsClient("acme", transport, (fn) => fn());
  // Load the records through the same path the stream uses.
  client.follow("test", opts.follow ?? []);
  for (const m of opts.machines ?? [machineFixture()]) client.enqueue({ type: "machine", cursor: 1, machine: m });
  for (const e of opts.entities ?? []) client.enqueue({ type: "entity", ...e });
  const openThread = vi.fn();
  const close = vi.fn();
  const focus = vi.fn();
  const ctx: AgentsCtx = { client, owner: "acme", demo: false, openThread, close, focus, ...opts.ctx };
  return { client, command, ctx, openThread, close, focus };
}

export function renderAgents(ui: ReactElement, h: AgentsHarness) {
  return render(ui, { wrapper: ({ children }) => <AgentsContext.Provider value={h.ctx}>{children}</AgentsContext.Provider> });
}

/**
 * Services with every call a mock; `over` replaces some. Sandboxes: one size, none rented, docker.
 * The canvas and the owner's settings are kept in memory (revisions and conflicts as the relay does
 * them), behind mocks.
 */
export function fakeServices(
  over: Omit<Partial<AgentsServices>, "sandboxes" | "canvas" | "settings" | "machines" | "integrations" | "endpoints"> & {
    sandboxes?: Partial<AgentsServices["sandboxes"]>;
    canvas?: Partial<AgentsServices["canvas"]>;
    settings?: Partial<AgentsServices["settings"]>;
    machines?: Partial<AgentsServices["machines"]>;
    integrations?: Partial<AgentsServices["integrations"]>;
    /** Profiles to start with (kept in memory with the relay's rules), or calls to replace. */
    endpoints?: Partial<AgentsServices["endpoints"]> & { seed?: EndpointProfile[] };
  } = {},
): AgentsServices {
  const { sandboxes, canvas, settings, machines, integrations, endpoints, ...rest } = over;
  const kept = memoryCanvas();
  const prefs = memorySettings();
  const { seed, ...endpointCalls } = endpoints ?? {};
  const profiles = memoryEndpoints(seed);
  return {
    sandboxes: {
      list: vi.fn(async () => ({ sandboxes: [], sizes: [SIZE], max: 5, unlimited: false, enabled: true, local: true })),
      create: vi.fn(),
      start: vi.fn(),
      stop: vi.fn(),
      update: vi.fn(),
      disk: vi.fn(),
      sharePort: vi.fn(),
      remove: vi.fn(async () => null),
      usage: vi.fn(async () => ({ owner: "acme", month: "2026-11", sandboxes: [], totals: NO_CHARGES })),
      ...sandboxes,
    },
    repos: vi.fn(async () => []),
    createProject: vi.fn(),
    takeWork: vi.fn(async () => null),
    releaseWork: vi.fn(async () => {}),
    machines: {
      rename: vi.fn(async (_o: string, id: MachineId, name: string) => ({ ...machineFixture(), id, name })),
      style: vi.fn(async (_o: string, id: MachineId) => ({ ...machineFixture(), id })),
      remove: vi.fn(async () => {}),
      installCode: vi.fn(async () => ({ code: "rli_0123456789abcdef0123456789abcdef", machine: "mch_new", expires_at: Date.now() + 900_000 })),
      ...machines,
    },
    canvas: { load: vi.fn(kept.load), save: vi.fn(kept.save), ...canvas },
    settings: { load: vi.fn(prefs.load), save: vi.fn(prefs.save), ...settings },
    integrations: {
      list: vi.fn(async () => NO_INTEGRATIONS),
      install: vi.fn(),
      update: vi.fn(),
      remove: vi.fn(async () => {}),
      ...integrations,
    },
    linear: memoryLinear(DISCONNECTED),
    lookup: memoryLookup({}),
    endpoints: { list: vi.fn(profiles.list), save: vi.fn(profiles.save), remove: vi.fn(profiles.remove), ...endpointCalls },
    ...rest,
  };
}

/** $0.03 an hour running; nothing asleep. */
export const PRICE: SandboxPrice = { running: { price_usd: 0.03 }, stopped: { price_usd: 0 } };
export const SIZE: SandboxOffer = { name: "standard", cpu: 2, memory_gb: 4, disk_gb: 20, tier: "shared", hourly: PRICE };
export const NO_CHARGES: SandboxCharges = { running_ms: 0, running_hours: 0, stopped_ms: 0, stopped_hours: 0, price_usd: 0 };

export { M1 };
