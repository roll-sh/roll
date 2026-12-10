/**
 * Model access on the canvas (docs/code/agents.md, "Endpoints" › "On the canvas"): the cards and
 * lines come from what machines report and the gateway plan's members, never from a guess.
 */
import { describe, expect, it } from "vitest";
import type { EndpointInfo, EndpointProfile, GatewayPlan } from "./agents-api";
import { deriveAccess, endpointCard, GATEWAY_CARD, linkKey, POOL_CARD, withAccess } from "./agents-access";
import type { Graph, GraphNode } from "./agents-graph";
import { machine, machineConfig } from "@/test/agents";

const PROXY: EndpointProfile = { id: "cliproxy", name: "CLIProxyAPI", kind: "cliproxy", base_url: "http://100.64.0.7:8317", providers: ["claude"], updated_at: 1 };
const on = (e: Partial<EndpointInfo> & Pick<EndpointInfo, "id" | "name" | "kind" | "base_url">): EndpointInfo => ({ key: "sealed", models: [], ...e });
const withEndpoints = (id: string, name: string, endpoints: EndpointInfo[]) => machine({ id, name, info: { ...machine().info!, settings: machineConfig({}, { endpoints }) } });

const MBP = withEndpoints("mch_mbp", "ada-mbp", [on({ ...PROXY, providers: ["acp:gemini"] }), on({ id: "roll-gateway", name: "Model gateway", kind: "gateway", base_url: "http://ai-server:8790", providers: ["claude", "codex"] })]);
const BOX = withEndpoints("mch_box", "build-box", [on({ ...PROXY, providers: ["claude"] }), on({ id: "spare", name: "Spare", kind: "openai", base_url: "https://spare.example/v1" })]);
const SRV = withEndpoints("mch_srv", "ai-server", []);
const PLAN: GatewayPlan = { host: "mch_srv", urls: [{ label: "Tailscale", url: "http://ai-server:8790" }], members: [{ machine: "mch_mbp", url: "http://ai-server:8790", joined_at: 1 }, { machine: "mch_box", url: "", error: "no route", joined_at: 1 }], acknowledged_at: 1, updated_at: 1 };

describe("deriving model access", () => {
  it("makes a card per profile, the gateway and the pool, and a line per machine's reported endpoint", () => {
    const a = deriveAccess({ machines: [SRV, BOX, MBP], profiles: [PROXY], plan: PLAN, pool: { state: "ready", host: { kind: "machine", id: "mch_srv", label: "ai-server" }, pool_for: "bots", accounts: [{ provider: "claude" }] } });
    expect(a.cards.map((c) => [c.key, c.kind, c.host ?? null, !!c.readOnly])).toEqual([
      ["a:e:cliproxy", "cliproxy", null, false],
      // Set on a machine with no profile: a card of its own.
      ["a:e:spare", "endpoint", null, false],
      [GATEWAY_CARD, "gateway", "mch_srv", false],
      [POOL_CARD, "pool", "mch_srv", true],
    ]);
    expect(a.links.map((l) => [l.key, l.kind, l.state, l.providers.join(",")])).toEqual([
      [linkKey("mch_mbp", endpointCard("cliproxy")), "uses", "on", "acp:gemini"],
      // The machine's own record says it uses the gateway.
      [linkKey("mch_mbp", GATEWAY_CARD), "uses", "on", "claude,codex"],
      [linkKey("mch_box", endpointCard("cliproxy")), "uses", "on", "claude"],
      // A plan member whose machine hasn't reported it: failed here (its error), not drawn as on.
      [linkKey("mch_box", GATEWAY_CARD), "uses", "failed", ""],
      // Hosts: a dotted line from where each runs.
      [linkKey("mch_srv", GATEWAY_CARD, "hosts"), "hosts", "on", ""],
      [linkKey("mch_srv", POOL_CARD, "hosts"), "hosts", "on", ""],
    ]);
    // An endpoint no provider uses carries nothing: no line to Spare.
    expect(a.links.some((l) => l.card === "a:e:spare")).toBe(false);
  });

  it("takes machines on the pool once it lets them: a machine's roll-pool endpoint is its line, a pool machine not reported yet pending or failed", () => {
    const onPool = withEndpoints("mch_box", "build-box", [on({ id: "roll-pool", name: "acme's pool", kind: "cliproxy", base_url: "http://127.0.0.1:41873", providers: ["codex"] })]);
    const pool = {
      state: "ready" as const,
      host: { kind: "sandbox" as const, id: "mch_srv", label: "ai-server" },
      pool_for: "bots_and_members" as const,
      accounts: [],
      machines: [{ machine: "mch_box", providers: ["codex"], error: null }, { machine: "mch_mbp", providers: ["claude"], error: "it's offline" }],
    };
    const a = deriveAccess({ machines: [SRV, onPool, withEndpoints("mch_mbp", "ada-mbp", [])], profiles: [], plan: null, pool });
    expect(a.cards.map((c) => [c.key, c.readOnly ?? null, c.sandbox ?? null, c.detail])).toEqual([[POOL_CARD, null, true, "0 accounts · bots and machines"]]);
    expect(a.links.map((l) => [l.key, l.state, l.providers.join(",")])).toEqual([
      [linkKey("mch_box", POOL_CARD), "on", "codex"],
      [linkKey("mch_mbp", POOL_CARD), "failed", "claude"],
      [linkKey("mch_srv", POOL_CARD, "hosts"), "on", ""],
    ]);
  });

  it("shows what was asked as pending until the record says so, and a disconnect as leaving", () => {
    const pending = new Map([
      [linkKey("mch_srv", endpointCard("cliproxy")), { op: "connect" as const, providers: ["claude" as const], at: 1 }],
      [linkKey("mch_box", endpointCard("cliproxy")), { op: "disconnect" as const, providers: ["claude" as const], at: 1 }],
    ]);
    const a = deriveAccess({ machines: [SRV, BOX], profiles: [PROXY], plan: null, pool: null, pending });
    expect(Object.fromEntries(a.links.map((l) => [l.key, l.state]))).toEqual({ [linkKey("mch_box", "a:e:cliproxy")]: "leaving", [linkKey("mch_srv", "a:e:cliproxy")]: "pending" });
  });

  it("adds the cards as roots of a graph with machines, and none to one without", () => {
    const node = (key: string): GraphNode => ({ key, kind: "machine", id: key.slice(2), machine: key.slice(2), parent: null, children: [], busy: false, relation: null });
    const graph: Graph = { roots: ["m:mch_mbp"], nodes: new Map([["m:mch_mbp", node("m:mch_mbp")]]), edges: [] };
    const { cards } = deriveAccess({ machines: [MBP], profiles: [PROXY], plan: null, pool: null });
    const g = withAccess(graph, cards);
    expect(g.roots).toEqual(["m:mch_mbp", "a:e:cliproxy", GATEWAY_CARD]);
    expect(g.nodes.get(GATEWAY_CARD)?.kind).toBe("access");
    const empty: Graph = { roots: [], nodes: new Map(), edges: [] };
    expect(withAccess(empty, cards)).toBe(empty);
  });
});
