/**
 * The demo's model gateway (docs/code/gateway.md), in memory: a gateway on `ai-server` with four
 * upstreams (one with an open circuit), routes and an alias, three machines using it, five weeks of
 * usage, and a request log that keeps ticking, failovers included. It answers the host's
 * `gateway.*` commands the way the daemon does and the plan routes the way the relay does
 * (joining asks the host for a client key sealed to the member, then sets the member's
 * `roll-gateway` endpoint with that box), so every part of the Gateway UI has something real to show.
 */

import {
  GATEWAY_LIMITS,
  GATEWAY_PORT,
  type Attempt,
  type Command,
  type EndpointInfo,
  type GatewayAccount,
  type GatewayClient,
  type GatewayInfo,
  type GatewayMe,
  type KeyLimits,
  type GatewaySigninStatus,
  type SubscriptionProvider,
  type GatewayPlan,
  type GatewaySettings,
  type LogEntry,
  type Machine,
  type MachineId,
  type Reply,
  type UpstreamHealth,
  type UsageRow,
  type WireFormat,
  PUBLIC_KEY_CONTEXT,
  SUBSCRIPTION_PROVIDERS,
} from "./agents-api";
import { checkSettings, loopbackUrl, memberEndpointName } from "./agents-gateway";
import { MOVE_OLD_KEY } from "./gateway-move";
import type { GatewayApi } from "./agents-gateway-api";
import { sealKey, sealTo } from "./agents-seal";
import { ApiError } from "./code-api";

export interface DemoGatewayHost {
  machines(): Map<MachineId, Machine>;
  /** Show the gateway in the host's `MachineConfig.gateway` (its `hello`). */
  setInfo(machine: MachineId, info: GatewayInfo | undefined, emit?: boolean): void;
  /** Lay (or remove) a member's `roll-gateway` endpoint, as `endpoint.set`/`endpoint.remove` do. */
  command(machine: MachineId, c: Command): Promise<Reply>;
  /** Projects and threads to attribute requests to. */
  work(): { machine: MachineId; project: string; thread: string }[];
  after(ms: number, fn: () => void): void;
}

/** A request the demo makes up: who asked, for what, through which upstreams. */
interface Shape {
  model: string;
  format: WireFormat;
  attempts: Omit<Attempt, "ms">[];
  /** Tokens in, out, cache read. */
  size: [number, number, number];
}

/** Micro-dollars per million tokens, roughly list prices (in, out, cache read): the demo's estimate. */
const PRICE: Record<string, [number, number, number]> = {
  "claude-opus-5-5": [5_000_000, 25_000_000, 500_000],
  "claude-sonnet-4-6": [3_000_000, 15_000_000, 300_000],
  "claude-haiku-4-5": [1_000_000, 5_000_000, 100_000],
  "gpt-5.5-codex": [1_250_000, 10_000_000, 125_000],
  "gpt-5.5": [1_250_000, 10_000_000, 125_000],
};

const cost = (upstreamModel: string, [i, o, c]: [number, number, number]) => {
  const key = Object.keys(PRICE).find((k) => upstreamModel.includes(k));
  if (!key) return 0;
  const [pi, po, pc] = PRICE[key];
  return Math.round((i * pi + o * po + c * pc) / 1e6);
};

const now = () => Date.now();
const HOUR = 3_600_000;

/** A fixed-seed random, so the demo's week looks the same on every load. */
function rng(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

export class DemoGateway {
  private plan: GatewayPlan | null = null;
  private host: MachineId | null = null;
  /** `&old-gateway`: the machine whose roll predates sign-ins and moves (the seeded host), so a move away from it carries nothing sealed. */
  private old: MachineId | null = null;
  private settings: GatewaySettings | null = null;
  private keys = new Map<string, "sealed" | "reference" | "none">();
  private clients: GatewayClient[] = [];
  private health = new Map<string, UpstreamHealth>();
  private seen = new Map<string, number>();
  private log: LogEntry[] = [];
  private usage: (UsageRow & { model: string; machine: string; project: string; thread: string; upstream: string; client: string; account: string })[] = [];
  private seq = 0;
  private since = 0;
  private ticking = false;
  private random = rng(7);

  constructor(private h: DemoGatewayHost) {}

  // ── the seed ──

  /** The demo's gateway on `host`, used by `members` (the providers each lets use it; unset: all). */
  seed(host: MachineId, members: { machine: MachineId; providers?: string[] }[]) {
    const t = now();
    const tailnet = [100, 88, 12, 7].join(".");
    const bridge = [172, 18, 0, 1].join(".");
    this.host = host;
    this.old = oldHost() ? host : null;
    this.settings = {
      enabled: true,
      port: GATEWAY_PORT,
      listen: [tailnet, bridge],
      upstreams: [
        { id: "anthropic", name: "Anthropic", kind: "anthropic" },
        { id: "bedrock", name: "Amazon Bedrock", kind: "bedrock", region: "us-east-1", models: ["anthropic.claude-*", "us.anthropic.claude-*"], key_ref: "op://Dev/Bedrock/credential" },
        { id: "openai", name: "OpenAI", kind: "openai" },
        { id: "gpu-box", name: "GPU box (Ollama)", kind: "openai_compatible", base_url: `http://${[100, 88, 12, 40].join(".")}:11434/v1`, models: ["qwen3-coder*"], responses: true, allow_private: true },
      ],
      routes: [
        { model: "claude-opus-5-5", targets: [{ upstream: "anthropic" }, { upstream: "bedrock", model: "us.anthropic.claude-opus-5-5" }] },
        { model: "claude-sonnet-4-6", targets: [{ upstream: "anthropic" }, { upstream: "bedrock", model: "us.anthropic.claude-sonnet-4-6" }] },
        { model: "fast", targets: [{ upstream: "anthropic", model: "claude-haiku-4-5" }, { upstream: "bedrock", model: "us.anthropic.claude-haiku-4-5" }] },
      ],
      prices: [{ model: "qwen3-coder*", input: 0, output: 0, cache_read: 0, cache_write: 0 }],
      log_bodies: true,
    };
    this.keys = new Map([
      ["anthropic", "sealed"],
      ["bedrock", "reference"],
      ["openai", "sealed"],
      ["gpu-box", "none"],
    ]);
    this.since = t - 26 * HOUR;
    this.plan = {
      host,
      urls: [
        { label: "Tailscale", url: "http://ai-server.tail4c1d.ts.net:8790" },
        { label: "Docker sandboxes", url: `http://${bridge}:8790` },
      ],
      members: [],
      new_sandboxes: true,
      fallback: true,
      acknowledged_at: t - 26 * HOUR,
      updated_at: t - 26 * HOUR,
      // Its public address: one per gateway, a key per person or computer (docs/code/gateway.md, "The public address").
      public: { slug: DEMO_SLUG, on: true, url: `https://${DEMO_SLUG}.gateway.roll.sh` },
    };
    const day = 24 * HOUR;
    this.clients.push(
      { id: "gwc_demo0laptop00", name: "Matthew's laptop", public: true, last4: "Lm4a", tools: ["Claude Code", "Codex"], created_by: MATTHEW.id, created_at: t - 40 * day },
      { id: "gwc_demo0linhome0", name: "Lin (home)", public: true, last4: "07c2", tools: ["Claude Code"], created_by: LIN.id, limits: { expires_at: Date.UTC(new Date(t).getUTCFullYear() + 1, 0, 1) }, created_at: t - 30 * day },
      { id: "gwc_demo0ci000000", name: "CI", public: true, last4: "e3b8", created_by: MATTHEW.id, limits: { models: ["claude-*"], daily_tokens: 200_000 }, created_at: t - 2 * day },
    );
    if (!oldHost())
      this.accounts = [
        // Each is whoever connected it's ("Your model access"): Matthew's Claude ×2 and ChatGPT, Ada's Gemini, Lin's Copilot.
        { id: "gwa_demo_claude1", provider: "claude", email: "matthew@acme.dev", label: "Max", state: "ready", created_at: t - 60 * day, added_by: MATTHEW.id },
        { id: "gwa_demo_claude2", provider: "claude", email: "work@acme.dev", label: "Max", state: "cooling", cooling_until: t + 4 * 60_000, created_at: t - 50 * day, added_by: MATTHEW.id },
        { id: "gwa_demo_codex01", provider: "codex", email: "matthew@acme.dev", label: "Pro", state: "ready", created_at: t - 45 * day, added_by: MATTHEW.id },
        { id: "gwa_demo_gemini1", provider: "gemini-cli", email: "ada@acme.dev", label: "AI Pro", state: "ready", created_at: t - 20 * day, added_by: ADA.id },
        { id: "gwa_demo_copilot", provider: "copilot", email: "lin@acme.dev", state: "ready", created_at: t - 6 * day, added_by: LIN.id },
      ];
    for (const [i, { machine: m, providers }] of members.entries()) {
      const c: GatewayClient = { id: `gwc_demo${(i + 1).toString(16).padStart(11, "0")}`, name: this.h.machines().get(m)?.name ?? m, machine: m, created_at: t - 26 * HOUR + i * 60_000 };
      this.clients.push(c);
      // A local Docker sandbox reaches the host's bridge; the others its tailnet name.
      const url = m === host ? loopbackUrl(GATEWAY_PORT) : this.plan.urls![this.h.machines().get(m)?.sandbox?.local ? 1 : 0].url;
      this.plan.members!.push({ machine: m, url, ...(providers ? { providers } : {}), client: c.id, joined_at: c.created_at });
    }
    for (const u of this.settings.upstreams ?? []) this.health.set(u.id, { upstream: u.id, circuit: "closed", failures: 0, requests_hour: 0, last_ok_at: t - 20_000 });
    // The GPU box is off: five refused connections in a row opened its circuit.
    this.health.set("gpu-box", { upstream: "gpu-box", circuit: "open", failures: 5, open_until: t + 4 * 60_000, last_error: "connect: connection refused", last_error_at: t - 70_000, requests_hour: 3 });
    this.history(t);
    this.publish(false);
  }

  /** The members' endpoint, as the relay sets it when they join. */
  endpointFor(machine: MachineId): EndpointInfo | null {
    const member = this.plan?.members?.find((m) => m.machine === machine);
    const host = this.host && this.h.machines().get(this.host);
    if (!member || !host || !this.plan) return null;
    const providers = member.providers?.length ? member.providers : (this.h.machines().get(machine)?.info?.settings?.providers ?? []).map((p) => p.id);
    return {
      id: GATEWAY_LIMITS.endpointId,
      name: memberEndpointName(host.name),
      kind: "gateway",
      base_url: member.url,
      ...(providers.length ? { providers } : {}),
      ...(this.plan.fallback ? { fallback: true } : {}),
      key: "sealed",
      models: [...(this.settings?.routes ?? []).map((r) => ({ id: r.model })), { id: "gpt-5.5-codex" }, { id: "gpt-5.5" }, { id: "qwen3-coder" }],
      checked_at: now(),
    };
  }

  /** What the gateway's machine reports. */
  private info(): GatewayInfo | undefined {
    if (!this.settings) return undefined;
    const ups = this.settings.upstreams ?? [];
    const addresses = this.settings.enabled ? [`${[127, 0, 0, 1].join(".")}:${this.settings.port}`, `[::1]:${this.settings.port}`, ...(this.settings.listen ?? []).map((a) => `${a}:${this.settings!.port}`)] : [];
    return {
      settings: this.settings,
      keys: ups.map((u) => ({ upstream: u.id, key: u.key_ref ? "reference" : (this.keys.get(u.id) ?? "none") })),
      clients: [...this.clients],
      run: this.settings.enabled ? { state: "running", addresses, since: this.since } : { state: "stopped" },
      // `&old-gateway`: a host from before subscription sign-ins, which takes API keys only.
      ...(this.host === this.old ? {} : { signins: [...DEMO_SIGNINS] }),
      accounts: [...this.accounts],
    };
  }

  private publish(emit = true) {
    if (this.host) this.h.setInfo(this.host, this.info(), emit);
  }

  // ── made-up traffic ──

  private shapes(): Shape[] {
    const r = this.random;
    const big = (): [number, number, number] => [Math.round(4_000 + r() * 30_000), Math.round(300 + r() * 2_500), Math.round(20_000 + r() * 90_000)];
    const small = (): [number, number, number] => [Math.round(1_000 + r() * 6_000), Math.round(100 + r() * 600), Math.round(r() * 8_000)];
    return [
      { model: "claude-opus-5-5", format: "messages", attempts: [{ upstream: "anthropic", model: "claude-opus-5-5", status: 200 }], size: big() },
      { model: "claude-opus-5-5", format: "messages", attempts: [{ upstream: "anthropic", model: "claude-opus-5-5", status: 200 }], size: big() },
      { model: "claude-sonnet-4-6", format: "messages", attempts: [{ upstream: "anthropic", model: "claude-sonnet-4-6", status: 200 }], size: big() },
      { model: "fast", format: "messages", attempts: [{ upstream: "anthropic", model: "claude-haiku-4-5", status: 200 }], size: small() },
      { model: "gpt-5.5-codex", format: "responses", attempts: [{ upstream: "openai", model: "gpt-5.5-codex", status: 200 }], size: big() },
      { model: "gpt-5.5", format: "chat", attempts: [{ upstream: "openai", model: "gpt-5.5", status: 200 }], size: small() },
      // Failover: Anthropic is overloaded, Bedrock takes over before the first byte.
      {
        model: "claude-sonnet-4-6",
        format: "messages",
        attempts: [
          { upstream: "anthropic", model: "claude-sonnet-4-6", status: 529, error: "overloaded" },
          { upstream: "bedrock", model: "us.anthropic.claude-sonnet-4-6", status: 200 },
        ],
        size: big(),
      },
    ];
  }

  /** One request through the gateway at `at` (of `pick`'s shape, else a random one). */
  private request(at: number, live: boolean, pick?: Shape): LogEntry {
    const r = this.random;
    // Requests come from the members: their threads, and now and then a session outside any.
    const members = new Set(this.clients.map((c) => c.machine));
    const work = [...this.h.work().filter((x) => members.has(x.machine)), ...[...members].filter((m): m is string => !!m).map((machine) => ({ machine, project: "", thread: "" }))];
    const w = work[Math.floor(r() * work.length)] ?? { machine: this.host ?? "", project: "", thread: "" };
    const shapes = this.shapes();
    let shape = pick ?? shapes[Math.floor(r() * shapes.length)];
    // Now and then someone asks for the GPU box's model while it's off: nothing else serves it.
    if (!pick && r() < (live ? 0.08 : 0.02)) shape = { model: "qwen3-coder", format: "chat", attempts: [], size: [0, 0, 0] };
    const attempts: Attempt[] = shape.attempts.map((a) => ({ ...a, ms: a.status === 200 ? Math.round(400 + r() * 900) : Math.round(60 + r() * 200) }));
    const last = attempts[attempts.length - 1];
    const ok = last?.status === 200;
    const [input, output, cached] = shape.size;
    // A quarter of the requests come through the public address, on its keys (CI's was never used).
    const keys = this.clients.filter((c) => c.public && c.id !== "gwc_demo0ci000000");
    const viaKey = keys.length && r() < 0.25 ? keys[Math.floor(r() * keys.length)] : undefined;
    const client = viaKey ?? this.clients.find((c) => c.machine === w.machine);
    const e: LogEntry = {
      seq: ++this.seq,
      at,
      ...(viaKey ? { client: viaKey.id } : client ? { client: client.id, machine: w.machine } : {}),
      ...(!viaKey && w.project ? { project: w.project } : {}),
      ...(!viaKey && w.thread ? { thread: w.thread } : {}),
      format: shape.format,
      model: shape.model,
      stream: shape.format !== "chat" || r() < 0.5,
      status: last ? last.status : 503,
      ms: attempts.reduce((a, x) => a + x.ms, 0) + (ok ? Math.round(output * 12) : 0),
      ...(ok ? { first_byte_ms: attempts.reduce((a, x) => a + x.ms, 0) } : {}),
      attempts,
      input_tokens: ok ? input : 0,
      output_tokens: ok ? output : 0,
      cache_read_tokens: ok ? cached : 0,
      cache_write_tokens: ok ? Math.round(input * 0.1) : 0,
      cost_micros: ok ? cost(last.model, shape.size) : 0,
      ...(last ? (ok ? {} : { error: last.error ?? `${last.status}` }) : { error: "no upstream can take qwen3-coder now: GPU box (Ollama)'s circuit is open" }),
      ...(this.settings?.log_bodies && live ? { has_body: true } : {}),
    };
    // Usage, as the gateway rolls it up by the hour.
    const upstream = ok ? last.upstream : (attempts[0]?.upstream ?? "");
    // The subscription account that answered: Claude's two take turns, ChatGPT's answers GPT.
    const provider = upstream === "anthropic" ? "claude" : upstream === "openai" ? "codex" : "";
    const answering = this.accounts.filter((a) => a.provider === provider);
    const account = ok && answering.length ? answering[r() < 0.62 ? 0 : answering.length - 1].id : "";
    this.usage.push({
      at: Math.floor(at / HOUR) * HOUR,
      key: "",
      model: e.model,
      client: e.client ?? "",
      account,
      machine: e.machine ?? "",
      project: e.project ?? "",
      thread: e.thread ?? "",
      upstream,
      requests: 1,
      errors: ok ? 0 : 1,
      input_tokens: e.input_tokens,
      output_tokens: e.output_tokens,
      cache_read_tokens: e.cache_read_tokens,
      cache_write_tokens: e.cache_write_tokens,
      cost_micros: e.cost_micros,
    });
    for (const a of attempts) {
      const hh = this.health.get(a.upstream);
      if (!hh) continue;
      hh.requests_hour += live ? 1 : 0;
      if (a.status === 200) Object.assign(hh, { last_ok_at: at, p50_ms: hh.p50_ms ? Math.round(hh.p50_ms * 0.9 + a.ms * 0.1) : a.ms });
      else Object.assign(hh, { last_error: `${a.status} ${a.error ?? ""}`.trim(), last_error_at: at });
    }
    if (e.client) this.seen.set(e.client, at);
    return e;
  }

  /** Five weeks of requests (a month and the weeks before it to compare with), a few a minute in the working hours, fewer at night and at weekends. */
  private history(t: number) {
    const start = t - 35 * 24 * HOUR;
    for (let at = start; at < t - 60_000; ) {
      const hour = new Date(at).getUTCHours();
      const weekend = [0, 6].includes(new Date(at).getUTCDay());
      const busy = (hour >= 7 && hour <= 19 ? 1 : 0.25) * (weekend ? 0.45 : 1);
      at += Math.round((90_000 + this.random() * 240_000) / busy);
      if (at >= t - 60_000) break;
      const e = this.request(at, false);
      if (t - at < 2 * HOUR) this.log.push(e);
    }
    // The log always has a failover to show (at night the last two hours hold few requests).
    if (!this.log.some((e) => e.attempts.length > 1 && e.status === 200)) {
      const failover = this.shapes().find((x) => x.attempts.length > 1);
      if (failover) this.log.push(this.request(t - 25 * 60_000, false, failover));
    }
    for (const hh of this.health.values()) if (hh.upstream !== "gpu-box") hh.requests_hour = Math.round(40 + this.random() * 120);
    this.log.sort((a, b) => b.seq - a.seq);
    this.health.get("anthropic")!.p50_ms = 640;
    this.health.get("bedrock")!.p50_ms = 910;
    this.health.get("openai")!.p50_ms = 520;
  }

  /** New requests every couple of seconds while anyone looks (the timers stop with the demo). */
  private tick() {
    if (this.ticking) return;
    this.ticking = true;
    const next = () =>
      this.h.after(1800 + Math.round(this.random() * 1600), () => {
        if (!this.settings?.enabled) return void (this.ticking = false);
        this.log.unshift(this.request(now(), true));
        if (this.log.length > 2000) this.log.length = 2000;
        next();
      });
    next();
  }

  // ── the host's commands ──

  async handle(machine: MachineId, c: Extract<Command, { type: `gateway.${string}` }>): Promise<Reply> {
    const bad = (message: string): Reply => ({ type: "error", code: "invalid", message });
    const missing: Reply = { type: "error", code: "not_found", message: "the gateway isn't set up on this machine" };
    if (c.type === "gateway.configure") {
      const checked = checkSettings(c.settings);
      if ("error" in checked) return bad(checked.error);
      if (this.host && this.host !== machine) return bad("the gateway runs on another machine: remove it there first");
      const was = this.settings?.enabled;
      this.host = machine;
      this.settings = checked.settings;
      for (const u of checked.settings.upstreams ?? []) if (!this.health.has(u.id)) this.health.set(u.id, { upstream: u.id, circuit: "closed", failures: 0, requests_hour: 0 });
      if (checked.settings.enabled && !was) this.since = now();
      this.publish();
      if (checked.settings.enabled) this.tick();
      return { type: "ok" };
    }
    if (machine !== this.host || !this.settings) return missing;
    switch (c.type) {
      // roll's relay sends it from roll secrets; the demo has no relay.
      case "gateway.upstream_key":
        return bad("gateway.upstream_key comes from roll's relay only");
      // A move's: the relay sends them in `POST …/gateway/move` (the demo's `api().move`).
      case "gateway.export":
      case "gateway.import":
        return bad(`${c.type} comes from roll's relay only`);
      case "gateway.restart": {
        // Stopped and started again with what it had: open circuits close, counts start over.
        await new Promise<void>((r) => this.h.after(600, r));
        for (const u of this.settings.upstreams ?? []) this.health.set(u.id, { upstream: u.id, circuit: "closed", failures: 0, requests_hour: 0 });
        this.since = now();
        this.publish();
        if (this.settings.enabled) this.tick();
        return { type: "ok" };
      }
      case "gateway.signin.start":
      case "gateway.signin.finish":
      case "gateway.signin.status":
      case "gateway.signin.cancel":
      case "gateway.account.remove":
      case "gateway.account.pause":
        return this.signin(c);
      case "gateway.key": {
        if (!this.settings.upstreams?.some((u) => u.id === c.upstream)) return { type: "error", code: "not_found", message: `no upstream ${c.upstream}` };
        // The demo can't open a sealed key (only the daemon can): it notes that one is set.
        if (c.key?.type === "set") this.keys.set(c.upstream, "sealed");
        else if (c.key?.type === "clear") this.keys.set(c.upstream, "none");
        this.publish();
        return { type: "ok" };
      }
      case "gateway.client.issue": {
        const t = now();
        const key = demoKey(this.random);
        const client: GatewayClient = {
          id: `gwc_${Math.floor(this.random() * 2 ** 48).toString(16).padStart(16, "0").slice(0, 16)}`,
          name: c.name,
          ...(c.machine ? { machine: c.machine } : {}),
          ...(c.public ? { public: true, last4: key.slice(-4), ...(c.by ? { created_by: c.by } : {}) } : {}),
          ...(c.limits && Object.keys(c.limits).length ? { limits: c.limits } : {}),
          created_at: t,
        };
        this.clients = [...this.clients.filter((x) => !c.machine || x.machine !== c.machine), client];
        // Minted, sealed to whoever will use it (a machine's `roll-gateway` endpoint, or the browser
        // that asked for a public key), dropped: the gateway keeps its hash.
        const sealed = c.public ? await sealTo(c.seal_key, PUBLIC_KEY_CONTEXT, key) : await sealKey(c.seal_key, GATEWAY_LIMITS.endpointId, key);
        this.publish();
        return { type: "gateway_client", client, sealed, ...(c.public ? { key_hash: "0".repeat(64) } : {}) };
      }
      case "gateway.client.limits": {
        const at = this.clients.findIndex((x) => x.id === c.client);
        if (at < 0) return { type: "error", code: "not_found", message: `no client ${c.client}` };
        const limits: KeyLimits = { ...(c.limits.models?.length ? { models: c.limits.models } : {}), ...(c.limits.expires_at ? { expires_at: c.limits.expires_at } : {}), ...(c.limits.daily_tokens ? { daily_tokens: c.limits.daily_tokens } : {}) };
        const { limits: _old, ...rest } = this.clients[at];
        this.clients[at] = { ...rest, ...(c.name ? { name: c.name } : {}), ...(Object.keys(limits).length ? { limits } : {}) };
        this.clients = [...this.clients];
        this.publish();
        return { type: "ok" };
      }
      case "gateway.client.revoke": {
        if (!this.clients.some((x) => x.id === c.client)) return { type: "error", code: "not_found", message: `no client ${c.client}` };
        this.clients = this.clients.filter((x) => x.id !== c.client);
        this.publish();
        return { type: "ok" };
      }
      case "gateway.test": {
        const ups = (this.settings.upstreams ?? []).filter((u) => !c.upstream || u.id === c.upstream);
        if (c.upstream && !ups.length) return { type: "error", code: "not_found", message: `no upstream ${c.upstream}` };
        await new Promise<void>((r) => this.h.after(500, r));
        return {
          type: "gateway_tested",
          checks: ups.map((u) => {
            const key = u.key_ref ? "reference" : this.keys.get(u.id);
            if (u.id === "gpu-box") return { upstream: u.id, ok: false, ms: 3, models: 0, error: "GPU box (Ollama) didn't answer: connect: connection refused" };
            if (key === "none" && u.kind !== "openai_compatible") return { upstream: u.id, ok: false, ms: 0, models: 0, error: `${u.name} has no key` };
            return { upstream: u.id, ok: true, ms: Math.round(120 + this.random() * 300), models: u.models?.length ?? Math.round(8 + this.random() * 30) };
          }),
        };
      }
      case "gateway.remove": {
        this.settings = null;
        this.clients = [];
        this.keys.clear();
        this.health.clear();
        this.log = [];
        this.usage = [];
        const host = this.host;
        this.host = null;
        this.h.setInfo(host, undefined);
        return { type: "ok" };
      }
      case "gateway.status": {
        const info = this.info()!;
        return {
          type: "gateway_status",
          run: info.run,
          upstreams: (this.settings.upstreams ?? []).map((u) => ({ ...(this.health.get(u.id) ?? { upstream: u.id, circuit: "closed" as const, failures: 0, requests_hour: 0 }) })),
          clients_seen: [...this.seen.entries()].map(([client, at]) => ({ client, at })),
          models: [...(this.settings.routes ?? []).map((r) => r.model), "gpt-5.5", "gpt-5.5-codex", "qwen3-coder"],
          accounts: [...this.accounts],
        };
      }
      case "gateway.usage": {
        const step = c.bucket === "hour" ? HOUR : 24 * HOUR;
        const by = c.by ?? "model";
        const sums = new Map<string, UsageRow>();
        for (const u of this.usage) {
          if (u.at < c.from || u.at >= c.to) continue;
          if (c.clients?.length && !c.clients.includes(u.client)) continue;
          const at = Math.floor(u.at / step) * step;
          const key = u[by];
          const k = `${at}\u0000${key}`;
          const s = sums.get(k) ?? { at, key, requests: 0, errors: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost_micros: 0 };
          s.requests += u.requests;
          s.errors += u.errors;
          s.input_tokens += u.input_tokens;
          s.output_tokens += u.output_tokens;
          s.cache_read_tokens += u.cache_read_tokens;
          s.cache_write_tokens += u.cache_write_tokens;
          s.cost_micros += u.cost_micros;
          sums.set(k, s);
        }
        const rows = [...sums.values()].sort((a, b) => a.at - b.at || a.key.localeCompare(b.key));
        const truncated = rows.length > GATEWAY_LIMITS.usageRows;
        return { type: "gateway_usage", by, bucket: c.bucket ?? "day", from: c.from, to: c.to, rows: rows.slice(-GATEWAY_LIMITS.usageRows), ...(truncated ? { truncated } : {}) };
      }
      case "gateway.log": {
        const limit = Math.min(c.limit || GATEWAY_LIMITS.logPage, GATEWAY_LIMITS.logPage);
        const keep = (e: LogEntry) =>
          (c.after === undefined || e.seq > c.after) && (c.before === undefined || e.seq < c.before) && (!c.errors || e.status >= 400 || !!e.error || e.attempts.length > 1);
        return { type: "gateway_log", entries: this.log.filter(keep).slice(0, limit) };
      }
      case "gateway.log.body": {
        const e = this.log.find((x) => x.seq === c.seq);
        if (!e?.has_body) return { type: "error", code: "not_found", message: "no body was kept for that request" };
        const request = JSON.stringify({ model: e.model, max_tokens: 32000, stream: e.stream, messages: [{ role: "user", content: "Fix the flaky queue test in crates/code-control/tests/queue.rs" }] }, null, 2);
        const response =
          e.format === "messages"
            ? `event: message_start\ndata: {"type":"message_start","message":{"model":"${e.model}","usage":{"input_tokens":${e.input_tokens}}}}\n\nevent: content_block_delta\ndata: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"I'll look at the lease check first."}}\n\n`
            : `data: {"type":"response.output_text.delta","delta":"I'll look at the lease check first."}\n\n`;
        return { type: "gateway_log_body", seq: e.seq, request, response };
      }
    }
  }

  // ── the plan, as the relay keeps it ──

  api(): GatewayApi {
    const owner = () => this.start();
    const plan = () => (this.plan ? structuredClone(this.plan) : null);
    const need = () => {
      if (!this.plan) throw new ApiError("no gateway plan", 404, null);
      return this.plan;
    };
    const api: GatewayApi = {
      get: async () => (owner(), plan()),
      save: async (_o, next) => {
        owner();
        if (!this.h.machines().has(next.host)) throw new ApiError(`no machine ${next.host}`, 422, null);
        if (this.plan && this.plan.host !== next.host && (this.plan.members ?? []).length) throw new ApiError("remove the machines first: they use the gateway on its current computer", 409, null);
        this.plan = { ...next, members: this.plan?.members ?? [], updated_at: now() };
        return plan()!;
      },
      remove: async () => {
        owner();
        if ((this.plan?.members ?? []).length) throw new ApiError("remove the machines first", 409, null);
        this.plan = null;
      },
      join: async (_o, join) => {
        owner();
        const p = need();
        const m = this.h.machines().get(join.machine);
        if (!m) throw new ApiError(`no machine ${join.machine}`, 404, null);
        // As the relay decides: a hosted sandbox, any machine of a gateway on a sandbox, or a plan
        // with no address joins through a port the relay forwards to the host (`relay`).
        const host = this.h.machines().get(p.host);
        const mustRelay = (!!m.sandbox && !m.sandbox.local) || !!host?.sandbox;
        const relay = join.machine !== p.host && (mustRelay || (!join.url && !(p.urls ?? []).length));
        const earlier = p.members?.find((x) => x.machine === join.machine);
        const url = relay
          ? earlier?.relay
            ? earlier.url
            : loopbackUrl(RELAY_PORT + (p.members ?? []).filter((x) => x.relay).length)
          : (join.url ?? (join.machine === p.host ? loopbackUrl(this.settings?.port ?? GATEWAY_PORT) : p.urls?.[0]?.url));
        if (!url) throw new ApiError("the plan has no URL for members to use", 422, null);
        const record = (error?: string, client?: string) => {
          const members = (p.members ?? []).filter((x) => x.machine !== join.machine);
          p.members = [...members, { machine: join.machine, url, ...(join.providers?.length ? { providers: join.providers } : {}), ...(client ? { client } : {}), ...(relay ? { relay } : {}), joined_at: now(), ...(error ? { error } : {}) }];
        };
        if (!m.online || !m.info?.seal_key) return record("the machine isn't connected");
        const issued = await this.h.command(p.host, { type: "gateway.client.issue", name: m.name, machine: m.id, seal_key: m.info.seal_key });
        if (issued.type !== "gateway_client") return record(issued.type === "error" ? issued.message : "the gateway's computer didn't answer");
        record(undefined, issued.client.id);
        const spec = this.endpointFor(m.id)!;
        const { key: _k, models: _m, checked_at: _c, ...endpoint } = spec;
        // The box passes on unchanged: only ciphertext crosses the relay.
        const set = await this.h.command(m.id, { type: "endpoint.set", endpoint, key: { type: "set", sealed: issued.sealed } });
        if (set.type === "error") record(set.message, issued.client.id);
      },
      leave: async (_o, machine) => {
        owner();
        const p = need();
        const member = p.members?.find((x) => x.machine === machine);
        if (!member) throw new ApiError(`${machine} doesn't use the gateway`, 404, null);
        p.members = (p.members ?? []).filter((x) => x.machine !== machine);
        // Best effort, as the relay does: the endpoint goes, then the key is revoked.
        await this.h.command(machine, { type: "endpoint.remove", endpoint: GATEWAY_LIMITS.endpointId }).catch(() => {});
        if (member.client) await this.h.command(p.host, { type: "gateway.client.revoke", client: member.client }).catch(() => {});
      },
      move: async (_o, to) => {
        owner();
        const p = need();
        const m = this.h.machines().get(to);
        if (!m) throw new ApiError(`no machine ${to}`, 404, null);
        if (to === p.host) throw new ApiError(`the gateway runs on ${m.name} already`, 400, null);
        if (!m.online || !m.info?.seal_key) throw new ApiError(`${m.name} isn't connected`, 503, null);
        const from = p.host;
        // The old machine seals its keys and sign-ins to the new one, which opens them and starts.
        await new Promise<void>((r) => this.h.after(1400, r));
        const left = (this.settings?.upstreams ?? [])
          .filter((u) => u.key_ref?.startsWith("op://"))
          .map((u) => ({ what: `${u.name}'s key`, why: `a 1Password reference: sign in to 1Password on ${m.name}` }));
        // A roll too old to export: its settings move, nothing sealed does (the relay names each key).
        if (from === this.old) {
          for (const [id, k] of this.keys) {
            if (k !== "sealed") continue;
            left.push({ what: `${this.settings?.upstreams?.find((u) => u.id === id)?.name ?? id}'s key`, why: MOVE_OLD_KEY });
            this.keys.delete(id);
          }
          this.old = null;
        }
        this.h.setInfo(from, undefined);
        this.host = to;
        if (this.settings) this.settings = { ...this.settings, listen: [] };
        // The public keys move with it (the address stays the same); members get new ones as they join again.
        this.clients = this.clients.filter((c) => c.public);
        // Its usage and log stay with the old machine's gateway, which forgets them.
        this.log = [];
        this.usage = [];
        this.seen.clear();
        for (const u of this.settings?.upstreams ?? []) this.health.set(u.id, { upstream: u.id, circuit: "closed", failures: 0, requests_hour: 0 });
        this.since = now();
        const members = [...(p.members ?? [])].sort((a, b) => Number(a.machine !== to) - Number(b.machine !== to));
        this.plan = { ...p, host: to, urls: [], members: [], acknowledged_at: now(), updated_at: now() };
        this.publish();
        if (this.settings?.enabled) this.tick();
        // Every member joins again: through roll, unless it's the gateway's own machine now.
        for (const x of members) await api.join("demo", { machine: x.machine, ...(x.providers ? { providers: x.providers } : {}) });
        return { plan: plan()!, ...(left.length ? { left } : {}), wiped: true };
      },
      setPublic: async (_o, on) => {
        owner();
        const p = need();
        const slug = p.public?.slug ?? DEMO_SLUG;
        p.public = { slug, on, url: `https://${slug}.gateway.roll.sh` };
        p.updated_at = now();
        return plan()!;
      },
      newKey: async (_o, req) => {
        owner();
        const p = need();
        if (!req.name.trim() || req.name.length > 64 || /[\r\n]/.test(req.name)) throw new ApiError("a key's name is 1 to 64 characters, one line", 400, null);
        if (!p.public) p.public = { slug: DEMO_SLUG, on: true, url: `https://${DEMO_SLUG}.gateway.roll.sh` };
        const mine = this.clients.filter((c) => c.public && c.created_by === viewer().id).length;
        if (!viewer().manages && mine >= GATEWAY_LIMITS.personKeys) throw new ApiError(`you have ${GATEWAY_LIMITS.personKeys} keys already: revoke one first`, 409, null);
        const issued = await this.h.command(p.host, { type: "gateway.client.issue", name: req.name.trim(), seal_key: req.seal_key, public: true, ...(req.limits ? { limits: req.limits } : {}), by: viewer().id });
        if (issued.type !== "gateway_client") throw new ApiError(issued.type === "error" ? issued.message : "the gateway's computer didn't answer", 409, null);
        return { client: issued.client, sealed: issued.sealed, url: p.public.url ?? `https://${p.public.slug}.gateway.roll.sh` };
      },
      revokeKey: async (_o, client) => {
        owner();
        const p = need();
        const c = this.clients.find((x) => x.id === client);
        if (c && !viewer().manages && c.created_by !== viewer().id) throw new ApiError("only whoever made it, or acme's admins, revoke a key", 403, null);
        await this.h.command(p.host, { type: "gateway.client.revoke", client }).catch(() => {});
      },
      // "Your model access", as the relay answers it: the viewer's own, checked against the host's records.
      me: async () => (owner(), this.me()),
      signinStart: async (_o, provider, flow) => {
        need();
        const mine = this.accounts.filter((a) => a.added_by === viewer().id).length;
        if (!viewer().manages && mine >= GATEWAY_LIMITS.personAccounts) throw new ApiError(`you've connected ${GATEWAY_LIMITS.personAccounts} accounts already: remove one first`, 409, null);
        return answer(this.signin({ type: "gateway.signin.start", provider, ...(flow ? { flow } : {}), added_by: viewer().id }), "gateway_signin");
      },
      signinStatus: async (_o, id) => (this.ownSignin(id), answer(this.status(id), "gateway_signin_status")),
      signinFinish: async (_o, id, sealed) => (this.ownSignin(id), answer(this.signin({ type: "gateway.signin.finish", id, sealed }), "gateway_signin_status")),
      signinCancel: async (_o, id) => void (this.ownSignin(id), this.signin({ type: "gateway.signin.cancel", id })),
      pauseAccount: async (_o, account, paused) => {
        this.ownAccount(account);
        answer(this.signin({ type: "gateway.account.pause", account, paused }), "ok");
        return this.accounts.find((a) => a.id === account)!;
      },
      removeAccount: async (_o, account) => {
        this.ownAccount(account);
        answer(this.signin({ type: "gateway.account.remove", account }), "ok");
      },
    };
    return api;
  }

  /** Start the ticking log once anyone reads the gateway. */
  start() {
    if (this.settings?.enabled) this.tick();
  }

  /** A new sandbox said hello: it joins, as the relay's `member_hello` does with `new_sandboxes` on. */
  async joinNew(machine: MachineId) {
    if (!this.plan?.new_sandboxes || !this.settings?.enabled || machine === this.plan.host) return;
    if (this.plan.members?.some((m) => m.machine === machine)) return;
    await this.api().join("demo", { machine });
  }

  // ── subscription sign-ins on the host (`gateway.signin.*`; docs/code/gateway.md, "One click") ──

  private accounts: GatewayAccount[] = [];
  private signins = new Map<string, { provider: SubscriptionProvider; device: boolean; state: GatewaySigninStatus["state"]; account?: string; added_by?: string }>();

  private status(id: string): Reply {
    const s = this.signins.get(id);
    if (!s) return { type: "error", code: "not_found", message: `no sign-in ${id}` };
    return { type: "gateway_signin_status", id, state: s.state, ...(s.account ? { account: s.account } : {}), ...(s.added_by ? { added_by: s.added_by } : {}) };
  }

  private signedIn(id: string) {
    const s = this.signins.get(id);
    if (!s || s.state !== "waiting") return;
    const who = s.added_by === LIN.id ? "lin" : s.added_by === ADA.id ? "ada" : "matthew";
    const account: GatewayAccount = { id: `gwa_demo${this.accounts.length + 1}`, provider: s.provider, email: `${who}+${s.provider}@acme.dev`, state: "ready", created_at: now(), ...(s.added_by ? { added_by: s.added_by } : {}) };
    this.accounts = [...this.accounts, account];
    this.signins.set(id, { ...s, state: "done", account: account.id });
    this.publish();
  }

  /** The demo opens nothing: a device flow finishes on its own after a few seconds, a pasted address at once. */
  private signin(c: SigninCommand): Reply {
    switch (c.type) {
      case "gateway.signin.start": {
        const provider = c.provider;
        if (!DEMO_SIGNINS.includes(provider)) return { type: "error", code: "invalid", message: `this gateway can't sign in to ${provider}` };
        const id = `gsi_demo${this.signins.size + 1}`;
        const device = provider !== "claude" && c.flow !== "browser";
        this.signins.set(id, { provider, device, state: "waiting", ...(c.added_by ? { added_by: c.added_by } : {}) });
        if (device) this.h.after(5000, () => this.signedIn(id));
        return { type: "gateway_signin", id, provider, flow: device ? "device" : "browser", url: `https://example.com/demo-sign-in/${provider}`, ...(device ? { code: "DEMO-4F2K" } : {}), expires_at: now() + 15 * 60_000 };
      }
      case "gateway.signin.status":
        return this.status(c.id);
      case "gateway.signin.finish": {
        // The pasted address arrives sealed to the host: the demo can't open it, and needn't.
        this.signedIn(c.id);
        return this.status(c.id);
      }
      case "gateway.signin.cancel":
        this.signins.delete(c.id);
        return { type: "ok" };
      case "gateway.account.remove":
        this.accounts = this.accounts.filter((a) => a.id !== c.account);
        this.publish();
        return { type: "ok" };
      case "gateway.account.pause": {
        const a = this.accounts.find((x) => x.id === c.account);
        if (!a) return { type: "error", code: "not_found", message: `no account ${c.account}` };
        // Paused: no request goes to it, and it stays signed in; resumed, it's in the turn again.
        const { cooling_until: _c, ...rest } = a;
        this.accounts = this.accounts.map((x) => (x.id === c.account ? (c.paused ? { ...rest, state: "paused" } : { ...rest, state: "ready" }) : x));
        this.publish();
        return { type: "ok" };
      }
    }
  }

  /** A sign-in that isn't the viewer's is a 404 to them (unless they manage the gateway), as on the relay. */
  private ownSignin(id: string) {
    const s = this.signins.get(id);
    if (!s || (!viewer().manages && s.added_by !== viewer().id)) throw new ApiError(`sign-in ${id}`, 404, null);
  }

  /** An account someone else connected is a 403 to the viewer (unless they manage the gateway). */
  private ownAccount(id: string) {
    const a = this.accounts.find((x) => x.id === id);
    if (!a) throw new ApiError(`account ${id}`, 404, null);
    if (!viewer().manages && a.added_by !== viewer().id) throw new ApiError("only whoever connected it, or acme's admins, change an account", 403, null);
  }

  /** The viewer's page: theirs in full, everyone else's only as totals (`GET …/gateway/me`). */
  private me(): GatewayMe | null {
    if (!this.plan || !this.settings || !this.host) return null;
    const v = viewer();
    const day = 24 * HOUR;
    const to = Math.ceil(now() / day) * day;
    const from = to - 7 * day;
    const keys = this.clients.filter((c) => c.public && c.created_by === v.id);
    const ids = new Set(keys.map((k) => k.id));
    const accounts = this.accounts.filter((a) => a.added_by === v.id);
    const u = { from, to, tokens: 0, requests: 0, cost_micros: 0, api_key_cost_micros: 0, last_week_requests: 0, everyone_tokens: 0, accounts_tokens: 0 };
    const byModel = new Map<string, number>();
    const byAccount = new Map<string, number>();
    for (const r of this.usage) {
      if (r.at < from - 7 * day || r.at >= to) continue;
      const tokens = r.input_tokens + r.output_tokens + r.cache_read_tokens + r.cache_write_tokens;
      const week = r.at >= from;
      if (week) {
        u.everyone_tokens += tokens;
        if (r.account) {
          u.accounts_tokens += tokens;
          byAccount.set(r.account, (byAccount.get(r.account) ?? 0) + tokens);
        }
      }
      if (!ids.has(r.client)) continue;
      if (!week) {
        u.last_week_requests += r.requests;
        continue;
      }
      u.tokens += tokens;
      u.requests += r.requests;
      u.cost_micros += r.cost_micros;
      if (!r.account) u.api_key_cost_micros += r.cost_micros;
      byModel.set(r.model, (byModel.get(r.model) ?? 0) + tokens);
    }
    const host = this.h.machines().get(this.host);
    const pub = this.plan.public?.on ? this.plan.public.url : undefined;
    return {
      owner: "acme",
      person: v.id,
      name: v.name,
      role: v.role,
      manages: v.manages,
      host: host?.name ?? this.host,
      ...(host?.info?.seal_key ? { seal_key: host.info.seal_key } : {}),
      signins: oldHost() ? [] : [...DEMO_SIGNINS],
      live: !!host?.online && !!this.settings.enabled,
      ...(pub ? { url: pub } : {}),
      accounts,
      others: this.accounts.filter((a) => a.added_by !== v.id).map((a) => ({ provider: a.provider, state: a.state })),
      keys,
      keys_seen: [...this.seen.entries()].filter(([c]) => ids.has(c)).map(([client, at]) => ({ client, at })),
      usage: {
        ...u,
        models: [...byModel.entries()].filter(([, t]) => t > 0).sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, 8).map(([key, tokens]) => ({ key, tokens })),
        accounts: accounts.map((a) => ({ key: a.id, tokens: byAccount.get(a.id) ?? 0 })),
      },
    };
  }
}

type SigninCommand = Extract<
  Command,
  { type: "gateway.signin.start" | "gateway.signin.finish" | "gateway.signin.status" | "gateway.signin.cancel" | "gateway.account.remove" | "gateway.account.pause" }
>;

/** The demo's people on acme's gateway: Matthew manages it (`?demo`), Lin is a member (`?demo=member`), Ada another member. */
const MATTHEW = { id: "own_matthew", name: "Matthew", role: "admin", manages: true } as const;
const ADA = { id: "own_ada", name: "Ada", role: "member", manages: false } as const;
const LIN = { id: "own_lin", name: "Lin", role: "member", manages: false } as const;
const viewer = () => (typeof location !== "undefined" && new URLSearchParams(location.search).get("demo") === "member" ? LIN : MATTHEW);

/** A host's reply as the relay answers it: its error as an `ApiError`, else the reply of `type`. */
function answer<T extends Reply["type"]>(r: Reply, type: T): Extract<Reply, { type: T }> {
  if (r.type === "error") throw new ApiError(r.message, r.code === "not_found" ? 404 : 400, null);
  if (r.type !== type) throw new ApiError(`the gateway's computer answered ${r.type}`, 502, null);
  return r as Extract<Reply, { type: T }>;
}

/** The subscriptions the demo's gateway reports it can sign in to. */
const DEMO_SIGNINS: readonly SubscriptionProvider[] = SUBSCRIPTION_PROVIDERS;

/** The page asked for a gateway host that predates sign-ins (`&old-gateway`: a sandbox; `&old-gateway=machine`: the person's own). */
export const oldHost = () => typeof location !== "undefined" && new URLSearchParams(location.search).has("old-gateway");

/** The demo's public address: `<owner>-<four letters>`. */
const DEMO_SLUG = "acme-x7k2";

/** A made-up `rgk_` key, shaped like a real one (52 random base32 characters and a checksum): it opens nothing. */
function demoKey(random: () => number): string {
  const abc = "abcdefghijklmnopqrstuvwxyz234567";
  let body = "";
  for (let i = 0; i < 58; i++) body += abc[Math.floor(random() * abc.length)];
  return `rgk_${body}`;
}

/** The first port a member's daemon listens on for the relay's forward (the daemon picks any free one). */
const RELAY_PORT = 41875;
