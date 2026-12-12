/**
 * Model access on the canvas (docs/code/agents.md, "Endpoints" › "On the canvas"): a card for each
 * way the owner's machines reach models (an endpoint profile or an endpoint set on a machine, the
 * model gateway, the org's CLIProxyAPI pool) and a line from each machine to what it goes through.
 * Pure: the lines come from what the machines report (`MachineConfig.endpoints`), the gateway
 * plan's members and the pool's machines, never from what the page guesses; a connect or disconnect still on its way is a
 * `Pending` that shows until the machine's record agrees.
 */

import { GATEWAY_LIMITS, POOL_ENDPOINT, type EndpointInfo, type EndpointProfile, type EndpointSpec, type GatewayPlan, type Machine, type MachineId, type ProviderId } from "./agents-api";
import { incompatible, KIND_LABEL } from "./agents-endpoints";
import type { Graph, GraphNode } from "./agents-graph";
import type { Pool, PoolAccount, PoolMachine } from "./bots-api";

/** What a card stands for. `cliproxy` is an endpoint of that kind (a profile or one machine's). */
export type AccessKind = "endpoint" | "cliproxy" | "gateway" | "pool";

/** The org's pool as the canvas shows it (bots-api `Pool`, the part it reads; `machines` an admin's). */
export type PoolSummary = Pick<Pool, "state" | "host" | "pool_for"> & {
  accounts: readonly Pick<PoolAccount, "provider">[];
  machines?: readonly Pick<PoolMachine, "machine" | "providers" | "error">[];
};

/** The providers the pool serves (its accounts are Claude and ChatGPT ones). */
export const POOL_PROVIDERS: readonly ProviderId[] = ["claude", "codex"];

export interface AccessCard {
  /** Its canvas key: `a:e:<endpoint id>`, `a:gateway`, `a:pool`. */
  key: string;
  kind: AccessKind;
  /** "CLIProxyAPI", "Gateway", "Endpoint": the small label over its name. */
  label: string;
  name: string;
  /** One short line: where it is, its upstreams or accounts. */
  detail: string;
  /** An endpoint's spec as machines are given it (no key): the profile's, else a machine's. */
  spec?: EndpointSpec;
  /** It's one of the owner's endpoint profiles. */
  profile: boolean;
  /** The owner's machine it runs on (the gateway's computer, the pool's host). */
  host?: MachineId;
  /** Why machines can't be connected to it here (the pool while it serves bots only). */
  readOnly?: string;
  /** The pool's host is a sandbox (it wakes for what goes through it). */
  sandbox?: boolean;
}

/**
 * `on`: the machine reports it. `pending`: asked for, not reported yet. `leaving`: a disconnect on
 * its way. `failed`: the gateway couldn't join the machine (`error`).
 */
export type LinkState = "on" | "pending" | "leaving" | "failed";

export interface AccessLink {
  /** `<machine key>><card key>`, `#host` after a host's. */
  key: string;
  machine: MachineId;
  card: string;
  /** `uses`: its providers go through the card. `hosts`: the card runs on it. */
  kind: "uses" | "hosts";
  providers: ProviderId[];
  state: LinkState;
  error?: string;
}

/** A connect or disconnect the page sent and the machine hasn't reported yet. */
export interface Pending {
  op: "connect" | "disconnect";
  providers: ProviderId[];
  at: number;
}

export interface AccessInput {
  machines: readonly Machine[];
  /** The owner's endpoint profiles (`null`: not loaded or not here). */
  profiles: readonly EndpointProfile[] | null;
  plan: GatewayPlan | null;
  pool: PoolSummary | null;
  /** By link key. */
  pending?: ReadonlyMap<string, Pending>;
}

export interface Access {
  cards: AccessCard[];
  links: AccessLink[];
}

export const GATEWAY_CARD = "a:gateway";
export const POOL_CARD = "a:pool";
export const endpointCard = (id: string) => `a:e:${id}`;
export const linkKey = (machine: MachineId, card: string, kind: AccessLink["kind"] = "uses") => `m:${machine}>${card}${kind === "hosts" ? "#host" : ""}`;

/** Whether an endpoint is the gateway's (the relay sets it when a machine joins). */
export const isGatewayEndpoint = (e: Pick<EndpointInfo, "id" | "kind">) => e.kind === "gateway" || e.id === GATEWAY_LIMITS.endpointId;

/** Whether an endpoint is the org's pool's (the relay sets it when an admin puts the machine on it). */
export const isPoolEndpoint = (e: Pick<EndpointInfo, "id">) => e.id === POOL_ENDPOINT;

/**
 * What a machine on the pool is told, wherever it uses it (`PoolNotice`): whose accounts its
 * requests run on and where they go out from. `who`: the machine itself, or the machines named.
 */
export function poolNoticeText(host: string | null, who: "this" | readonly string[], sandbox: boolean | null): string {
  const at = host ?? "the pool's machine";
  const subject = who === "this" ? "This machine's" : who.length ? `${who.join(", ").replace(/, ([^,]*)$/, " and $1")}'s` : "Machines'";
  // Unknown here (`null`: the pool's machine isn't read on this page): nothing said about it being away.
  const away = sandbox === null ? "" : sandbox ? ` ${at} wakes for them when it's asleep.` : ` While ${at} is offline, they fail.`;
  return `${subject} Claude Code and Codex requests go through the org's pool on ${at}: they run on the accounts the org's members added to it, and go out from ${at}'s network.${away}`;
}

/** The spec part of a machine's endpoint (never its key state, models or check). */
function specOfInfo(e: EndpointInfo): EndpointSpec {
  const out: EndpointSpec = { id: e.id, name: e.name, kind: e.kind, base_url: e.base_url };
  if (e.url_env) out.url_env = e.url_env;
  if (e.key_env) out.key_env = e.key_env;
  if (e.key_ref) out.key_ref = e.key_ref;
  if (e.fallback) out.fallback = true;
  return out;
}

/** `100.64.0.7:8317`, `openrouter.ai`: a base URL's host, for a card's line. */
export function urlHost(url: string): string {
  return url.replace(/^https?:\/\//, "").split(/[/?#]/)[0] || url;
}

/** "claude · codex": providers as a line says them (an ACP agent without its `acp:`). */
export const providerWords = (ps: readonly ProviderId[]) => ps.map((p) => p.replace(/^acp:/, "")).join(" · ");

function endpointCardOf(spec: EndpointSpec, profile: boolean): AccessCard {
  const key = spec.key_ref?.startsWith("roll://") ? "roll secrets key" : spec.key_ref ? "1Password key" : "key on each machine";
  return {
    key: endpointCard(spec.id),
    kind: spec.kind === "cliproxy" ? "cliproxy" : "endpoint",
    label: spec.kind === "cliproxy" ? KIND_LABEL.cliproxy : "Endpoint",
    name: spec.name,
    detail: spec.kind === "custom" ? `${urlHost(spec.base_url)} · custom` : `${urlHost(spec.base_url)} · ${key}`,
    spec,
    profile,
  };
}

/** The cards and lines for the owner's machines. */
export function deriveAccess({ machines, profiles, plan, pool, pending }: AccessInput): Access {
  const cards = new Map<string, AccessCard>();
  for (const p of profiles ?? []) {
    const { sandbox_default: _d, updated_at: _u, ...spec } = p;
    cards.set(endpointCard(p.id), endpointCardOf(spec, true));
  }
  // Endpoints set on a machine without a profile: a card of their own (the same id on several
  // machines is one endpoint applied to them), named as the first machine has it.
  const sorted = [...machines].sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
  const reported = new Map<string, AccessLink>();
  let gatewayUsed = false;
  let poolUsed = false;
  for (const m of sorted) {
    for (const e of m.info?.settings?.endpoints ?? []) {
      const gateway = isGatewayEndpoint(e);
      const onPool = !gateway && isPoolEndpoint(e);
      const card = gateway ? GATEWAY_CARD : onPool ? POOL_CARD : endpointCard(e.id);
      if (!gateway && !onPool && !cards.has(card)) cards.set(card, endpointCardOf(specOfInfo(e), false));
      if (gateway) gatewayUsed = true;
      if (onPool) poolUsed = true;
      // An endpoint no provider uses carries nothing: no line.
      if (!e.providers?.length) continue;
      const key = linkKey(m.id, card);
      reported.set(key, { key, machine: m.id, card, kind: "uses", providers: [...e.providers], state: "on" });
    }
  }
  const byId = new Map(machines.map((m) => [m.id, m]));
  if (plan || gatewayUsed) {
    const host = plan ? byId.get(plan.host) : undefined;
    const ups = host?.info?.settings?.gateway?.settings?.upstreams ?? [];
    const names = ups.filter((u) => !u.disabled).map((u) => u.name);
    cards.set(GATEWAY_CARD, {
      key: GATEWAY_CARD,
      kind: "gateway",
      label: "Gateway",
      name: "Model gateway",
      detail: names.length ? `${names.slice(0, 2).join(", ")}${names.length > 2 ? ` +${names.length - 2}` : ""} · ${names.length > 1 ? "failover" : "API keys"}` : host ? "Your API keys" : "Set up in Gateway settings",
      profile: false,
      ...(plan ? { host: plan.host } : {}),
    });
  }
  if (pool || poolUsed) {
    const open = pool?.pool_for === "bots_and_members";
    const n = pool?.accounts.length ?? 0;
    cards.set(POOL_CARD, {
      key: POOL_CARD,
      kind: "pool",
      label: KIND_LABEL.cliproxy,
      name: "Org pool",
      detail: pool ? `${n} ${n === 1 ? "account" : "accounts"} · ${pool.state === "ready" ? (open ? "bots and machines" : "bots only") : pool.state}` : "The org's pool",
      profile: false,
      ...(pool ? { host: pool.host.id, sandbox: pool.host.kind === "sandbox" } : {}),
      ...(open ? {} : { readOnly: "The pool serves the org's bots only: an admin lets machines use it in its settings." }),
    });
  }

  const links: AccessLink[] = [];
  const seen = new Set<string>();
  const add = (l: AccessLink) => {
    if (seen.has(l.key) || !byId.has(l.machine) || !cards.has(l.card)) return;
    seen.add(l.key);
    links.push(l);
  };
  for (const [key, l] of reported) {
    const p = pending?.get(key);
    add(p?.op === "disconnect" ? { ...l, state: "leaving" } : l);
  }
  // The gateway's members that no record says use it yet: joining, or joining failed.
  for (const mem of plan?.members ?? []) {
    const key = linkKey(mem.machine, GATEWAY_CARD);
    if (reported.has(key)) continue;
    add({ key, machine: mem.machine, card: GATEWAY_CARD, kind: "uses", providers: mem.providers ?? [], state: mem.error ? "failed" : "pending", ...(mem.error ? { error: mem.error } : {}) });
  }
  // The same for the machines an admin put on the pool.
  for (const mem of pool?.machines ?? []) {
    const key = linkKey(mem.machine, POOL_CARD);
    if (reported.has(key)) continue;
    add({ key, machine: mem.machine, card: POOL_CARD, kind: "uses", providers: mem.providers, state: mem.error ? "failed" : "pending", ...(mem.error ? { error: mem.error } : {}) });
  }
  for (const [key, p] of pending ?? []) {
    if (p.op !== "connect" || reported.has(key)) continue;
    const [machine, card] = key.slice(2).split(">");
    add({ key, machine, card, kind: "uses", providers: p.providers, state: "pending" });
  }
  // Where a card runs: a dotted line from its host, unless the host uses it too (its line says both).
  for (const c of cards.values()) {
    if (!c.host || seen.has(linkKey(c.host, c.key))) continue;
    add({ key: linkKey(c.host, c.key, "hosts"), machine: c.host, card: c.key, kind: "hosts", providers: [], state: "on" });
  }
  return { cards: [...cards.values()], links };
}

const listeners = new Set<() => void>();

/** Profiles or the gateway plan changed somewhere else (settings): the canvas reads them again. */
export function accessChanged() {
  for (const f of listeners) f();
}

export function onAccessChange(f: () => void): () => void {
  listeners.add(f);
  return () => void listeners.delete(f);
}

/** Whether what the machine reports has caught up with `p` (so the pending entry can go). */
export function settled(p: Pending, link: AccessLink | undefined): boolean {
  if (p.op === "disconnect") return !link || link.state === "failed";
  return !!link && (link.state === "on" || link.state === "failed");
}

/**
 * The canvas graph with the access cards: roots after the machines (`agents-layout.ts` places them
 * in a column of their own left of the machines, `placeAccess`), shown while any machine is.
 */
export function withAccess(graph: Graph, cards: readonly AccessCard[]): Graph {
  if (!cards.length || ![...graph.nodes.values()].some((n) => n.kind === "machine")) return graph;
  const nodes = new Map(graph.nodes);
  const roots = [...graph.roots];
  for (const c of cards) {
    const n: GraphNode = { key: c.key, kind: "access", id: c.key.slice(2), machine: c.host ?? "", parent: null, children: [], busy: false, relation: null };
    nodes.set(c.key, n);
    roots.push(c.key);
  }
  return { roots, nodes, edges: graph.edges };
}

/** One provider row in the connect popover. */
export interface ProviderChoice {
  id: ProviderId;
  name: string;
  /** Ticked when it opens. */
  on: boolean;
  /** Why it can't go through the card here. */
  why: string | null;
  /** The other endpoint it uses now (connecting moves it). */
  now?: string;
}

/** The providers a machine has, as the connect popover offers them for `card`. */
export function connectChoices(card: AccessCard, machine: Machine, link?: AccessLink): ProviderChoice[] {
  const pool = card.kind === "pool";
  const kind = card.kind === "gateway" ? "gateway" : pool ? "cliproxy" : (card.spec?.kind ?? "custom");
  const ownId = card.kind === "gateway" ? GATEWAY_LIMITS.endpointId : pool ? POOL_ENDPOINT : card.spec?.id;
  const endpoints = machine.info?.settings?.endpoints ?? [];
  const listed = (machine.info?.providers ?? []).filter((p) => p.installed || link?.providers.includes(p.id));
  return listed.map((p) => {
    const other = endpoints.find((e) => e.id !== ownId && e.providers?.includes(p.id));
    const why =
      (pool && !POOL_PROVIDERS.includes(p.id) ? "The pool serves Claude Code and Codex" : null) ??
      incompatible(p.id, kind) ??
      (card.kind !== "gateway" && other && isGatewayEndpoint(other) ? "Uses the gateway here: change it in Gateway settings" : null);
    const wanted = link ? link.providers.includes(p.id) : card.kind === "gateway" || pool ? !other : card.spec?.providers?.length ? card.spec.providers.includes(p.id) : true;
    return { id: p.id, name: p.name, on: !why && wanted, why, ...(other && !why ? { now: other.name } : {}) };
  });
}

/** Whether connecting `machine` to an endpoint card asks for a key: none stored for it there, none by reference, and the kind takes one. */
export function asksKey(card: AccessCard, machine: Machine): boolean {
  const spec = card.spec;
  if (!spec || spec.key_ref) return false;
  if (spec.kind === "custom" && !spec.key_env) return false;
  const there = machine.info?.settings?.endpoints?.find((e) => e.id === spec.id);
  return !there || there.key === "none";
}
