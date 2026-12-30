/**
 * Model access in one click (docs/code/gateway.md, "One click"): roll's gateway on a small sandbox
 * rented for it (or a machine the person picks), every machine of the owner on it, new sandboxes
 * joining on their own. Accounts come later, a provider at a time, when the person wants one.
 *
 * - **The steps** (`setUpModelAccess`), run quietly: rent the smallest sandbox, wait for its
 *   daemon's hello (its seal key), start the gateway there (`gateway.configure`), save the plan
 *   (`new_sandboxes` on; pressing the button is reading the notice beside it, `ONE_CLICK_LINE`),
 *   then join each machine. The page shows one line with the step (`stepWords`). A machine that
 *   can't reach the host's network joins through a port roll's relay forwards (the relay decides:
 *   `GatewayMember.relay`); a machine whose providers are on another endpoint keeps them there.
 * - **Your accounts** (`gatewayProviders`): the gateway's, which every machine on it uses. Per
 *   provider (`MODEL_PROVIDERS`): its subscription sign-ins (several take turns), its API key, or
 *   another upstream that serves it. `accountsNeeded` is what a machine's agents send through the
 *   gateway with nothing there to serve it.
 * - **Sign-ins** (`gatewaySigninsOn`): only what the host reports (`GatewayInfo.signins`). Every
 *   provider is listed whatever it reports; one an older host can't sign in to says it needs a
 *   gateway update (`signinBlocked`, `gatewayBehind`), and its API key stays. A pasted callback
 *   address carries the provider's one-time code, so it's sealed here to the host
 *   (`roll-gateway-signin:<id>`) before it goes anywhere.
 * - **What a machine card offers** (`accessOffer`): set it up, use the owner's gateway, or say the
 *   sandbox is joining it.
 */

import { GATEWAY_LIMITS, GATEWAY_PORT, reachable, type Command, type GatewayAccount, type GatewayPlan, type GatewaySettings, type GatewaySignin, type GatewaySigninStatus, type Machine, type MachineId, type ProviderId, type Reply, type SigninFlow, type SubscriptionProvider, type UpstreamKind } from "./agents-api";
import type { AgentsClient } from "./agents-client";
import type { GatewayApi } from "./agents-gateway-api";
import { joinProviders } from "./agents-gateway";
import { sealGatewaySignin } from "./agents-seal";
import { smallestSize } from "./pool-host";
import { formatHourly, type CreatedSandbox, type NewSandbox, type SandboxList } from "./sandboxes-api";

/** The line beside every "Set up model access": THE NOTICE, and pressing it is reading it (`acknowledged_at`). */
export const ONE_CLICK_LINE = "roll rents a small sandbox for it, billed to you. Your machines' AI requests go out from it.";

// ── what a machine card offers ──

export type AccessOffer =
  /** No gateway yet: "Set up model access". */
  | { kind: "setup" }
  /** The owner has one this machine isn't on: "Use <gateway>". */
  | { kind: "use"; host: Machine | undefined; name: string }
  /** A new sandbox the relay is joining (`new_sandboxes`): no sign-in wall meanwhile. */
  | { kind: "joining"; name: string };

/** The gateway's name as machines see it. */
export const gatewayName = (host: Pick<Machine, "name"> | undefined) => (host ? `roll gateway on ${host.name}` : "roll gateway");

/** What `machine`'s "nothing can run yet" state offers, given the owner's plan. */
export function accessOffer(machine: Machine, plan: GatewayPlan | null, machines: readonly Machine[]): AccessOffer {
  if (!plan) return { kind: "setup" };
  const host = machines.find((m) => m.id === plan.host);
  const name = gatewayName(host);
  const member = plan.members?.find((m) => m.machine === machine.id);
  if (machine.sandbox && plan.new_sandboxes && !member?.error && !member?.client) return { kind: "joining", name };
  return { kind: "use", host, name };
}

// ── the one click ──

export type AccessStep =
  | { step: "renting"; size: string; /** What an hour of it costs, as shown (`$0.03/h`, `free`), when the offer says. */ price?: string }
  | { step: "starting"; name: string; /** The rented sandbox's machine: a retry waits for it instead of renting another. */ id: MachineId }
  | { step: "configuring"; host: string; id: MachineId }
  | { step: "saving" }
  | { step: "joining"; machine: MachineId; name: string }
  | { step: "joined"; machine: MachineId; name: string; error?: string; skipped?: string }
  | { step: "done"; host: Machine; plan: GatewayPlan };

export interface AccessDeps {
  /** The owner's sandbox offer (sizes). */
  list: () => Promise<SandboxList>;
  create: (req: NewSandbox) => Promise<CreatedSandbox>;
  /** The owner's machines as the relay has them now. */
  machines: () => Promise<Machine[]>;
  /** `gateway.configure` on the host. */
  configure: (host: Machine, settings: GatewaySettings) => Promise<void>;
  getPlan: () => Promise<GatewayPlan | null>;
  savePlan: (plan: GatewayPlan) => Promise<GatewayPlan>;
  join: (machine: Machine) => Promise<void>;
  sleep: (ms: number) => Promise<void>;
  now: () => number;
}

/** How long a new sandbox has to say hello, and how often it's looked at meanwhile. */
export const HELLO_WAIT_MS = 5 * 60_000;
export const HELLO_EVERY_MS = 2_000;

/** A machine that can take the gateway: connected with a roll that opens sealed keys. */
const ready = (m: Machine | undefined): m is Machine => !!m?.info?.seal_key && !!m.info.settings;

/** Why a machine can't run the gateway, or `null`. A sandbox can: members reach it through roll. */
export function hostProblem(m: Machine): string | null {
  if (m.sandbox && (m.sandbox.status === "failed" || m.sandbox.status === "deleting")) return "This sandbox isn't running.";
  if (!m.info) return "Not connected yet.";
  if (!m.info.seal_key || !m.info.settings) return "Update roll on it first.";
  if (!reachable(m)) return "Offline.";
  return null;
}

/** Why `m` won't join now (said, not an error), or `null`. */
function notJoining(m: Machine): string | null {
  if (!m.info) return "joins once it connects";
  if (!m.info.seal_key) return "update roll on it first";
  if (!reachable(m)) return "offline: join it from its card later";
  if (!m.info.providers.length) return "no agent installed on it yet";
  if (joinProviders(m, new Set())?.length === 0) return "keeps the endpoint it uses";
  return null;
}

/**
 * Rent a sandbox (or take `host`, or wait again for `rented`, the one an earlier try rented), start the gateway there, save the plan with new sandboxes
 * joining, and join every machine; `onStep` at each step. Throws with what went wrong, in words;
 * a machine that doesn't join is a step's `error`, not a failure of the whole.
 */
export async function setUpModelAccess(deps: AccessDeps, opts: { host?: MachineId; rented?: MachineId }, onStep: (s: AccessStep) => void, cancelled: () => boolean = () => false): Promise<{ host: Machine; plan: GatewayPlan }> {
  const earlier = await deps.getPlan();
  if (earlier && opts.host && earlier.host !== opts.host && earlier.members?.length) throw new Error("Your gateway runs elsewhere and machines use it: use that one, or remove its machines first.");
  let host: Machine | undefined;
  if (opts.host) {
    host = (await deps.machines()).find((m) => m.id === opts.host);
    if (!host) throw new Error("That machine is gone.");
    const why = hostProblem(host);
    if (why) throw new Error(`${host.name} can't run it: ${why}`);
  } else {
    host = await rentHost(deps, opts.rented, onStep, cancelled, "model access can be set up on it once it's up");
  }
  onStep({ step: "configuring", host: host.name, id: host.id });
  const settings: GatewaySettings = { ...(host.info?.settings?.gateway?.settings ?? { port: GATEWAY_PORT }), enabled: true };
  await deps.configure(host, settings);
  onStep({ step: "saving" });
  const same = earlier?.host === host.id ? earlier : null;
  let plan = await deps.savePlan({
    host: host.id,
    ...(same?.urls?.length ? { urls: same.urls } : {}),
    new_sandboxes: true,
    ...(same?.fallback ? { fallback: true } : {}),
    acknowledged_at: deps.now(),
    updated_at: 0,
  });
  for (const m of (await deps.machines()).sort((a, b) => Number(b.id === host.id) - Number(a.id === host.id) || a.name.localeCompare(b.name))) {
    if (cancelled()) break;
    if (plan.members?.some((x) => x.machine === m.id && x.client && !x.error)) continue;
    const skipped = notJoining(m);
    if (skipped) {
      onStep({ step: "joined", machine: m.id, name: m.name, skipped });
      continue;
    }
    onStep({ step: "joining", machine: m.id, name: m.name });
    try {
      await deps.join(m);
      onStep({ step: "joined", machine: m.id, name: m.name });
    } catch (e) {
      onStep({ step: "joined", machine: m.id, name: m.name, error: e instanceof Error ? e.message : String(e) });
    }
  }
  plan = (await deps.getPlan()) ?? plan;
  onStep({ step: "done", host, plan });
  return { host, plan };
}

/** The sandbox steps' deps: the offer, renting, and the owner's machines. */
export type RentDeps = Pick<AccessDeps, "list" | "create" | "machines" | "sleep" | "now">;

/**
 * The smallest sandbox (named "model-access"), rented and waited for until its daemon says hello
 * with a seal key; or `rented`, the one an earlier try rented, waited for again (never a second).
 * `later` ends what a stop or a timeout says ("… once it's up").
 */
export async function rentHost(
  deps: RentDeps,
  rented: MachineId | undefined,
  onStep: (s: Extract<AccessStep, { step: "renting" | "starting" }>) => void,
  cancelled: () => boolean,
  later: string,
): Promise<Machine> {
  let sandbox: { name: string };
  let machine: { id: MachineId };
  const again = rented ? (await deps.machines()).find((m) => m.id === rented && m.sandbox && m.sandbox.status !== "failed" && m.sandbox.status !== "deleting") : undefined;
  if (again) {
    sandbox = { name: again.name };
    machine = again;
  } else {
    const list = await deps.list();
    if (!list.enabled) throw new Error("Sandboxes aren't on for this roll server: pick one of your machines instead.");
    const size = smallestSize(list.sizes);
    if (!size) throw new Error("This roll server offers no sandbox sizes: pick one of your machines instead.");
    const price = size.hourly?.running ? formatHourly(size.hourly) : "";
    onStep({ step: "renting", size: size.name, ...(price ? { price } : {}) });
    ({ sandbox, machine } = await deps.create({ name: RENTED_NAME, size: size.name }));
  }
  onStep({ step: "starting", name: sandbox.name, id: machine.id });
  const until = deps.now() + HELLO_WAIT_MS;
  for (;;) {
    if (cancelled()) throw new Error(`Stopped waiting: ${sandbox.name} stays in Sandboxes, and ${later}.`);
    const m = (await deps.machines()).find((x) => x.id === machine.id);
    if (m?.sandbox?.status === "failed" || m?.sandbox?.status === "deleting") throw new Error(`${sandbox.name} didn't start. Delete it from Sandboxes and try again.`);
    if (ready(m)) return m;
    if (deps.now() >= until) throw new Error(`${sandbox.name} didn't connect within ${HELLO_WAIT_MS / 60_000} minutes: it stays in Sandboxes, and ${later}.`);
    await deps.sleep(HELLO_EVERY_MS);
  }
}

/** The name of the sandbox one click rents for the gateway. */
export const RENTED_NAME = "model-access";

/** The step running, in a few words: the detail beside "Setting up model access…". */
export function stepWords(s: AccessStep): string {
  switch (s.step) {
    case "renting":
      return `Renting a ${s.size} sandbox${s.price ? ` (${s.price} while it runs)` : ""}`;
    case "starting":
      return `Waiting for ${s.name} to start`;
    case "configuring":
      return "Starting the gateway";
    case "saving":
      return "Saving it";
    case "joining":
      return `Connecting ${s.name}`;
    case "joined":
      return "Connecting your machines";
    case "done":
      return "Done";
  }
}

// ── sign-ins on the gateway's host ──

/** The names of the subscriptions a host may report. */
const SIGNIN_NAMES: Record<SubscriptionProvider, string> = {
  claude: "Claude",
  codex: "ChatGPT",
  copilot: "GitHub Copilot",
  kimi: "Kimi",
  "kimi-ai": "Kimi (kimi.ai)",
  xai: "Grok",
  meta: "Meta AI",
  "gemini-cli": "Gemini",
  antigravity: "Antigravity",
  devin: "Devin",
};

export const signinName = (provider: SubscriptionProvider) => SIGNIN_NAMES[provider] ?? provider;

/** Why a gateway's account isn't working, for its row and in a word; null when nothing is wrong with it. */
export function accountTrouble(a: GatewayAccount): { says: string; word: string } | null {
  if (a.state === "failed") return { says: a.error ?? "It stopped working: sign in again", word: "failed" };
  if (a.state === "signed_out") return { says: a.error ?? "Signed out: sign in again", word: "signed out" };
  // A plan that ended still signs in.
  if (a.refused_since && a.state !== "paused") return { says: `${signinName(a.provider)} turns down every request. Its plan may have ended`, word: "refused" };
  return null;
}

/** The subscriptions `host` can sign in to; `null`: a host that takes API keys only (a roll from before sign-ins). */
export function hostSignins(host: Machine | undefined): SubscriptionProvider[] | null {
  const s = host?.info?.settings?.gateway?.signins;
  return s && s.length ? s : null;
}

/** The accounts signed in on `host`. */
export const hostAccounts = (host: Machine | undefined): GatewayAccount[] => host?.info?.settings?.gateway?.accounts ?? [];

// ── your accounts, per provider ──

/** A provider whose models the gateway serves: its plan's sign-in first, then its API key. */
export interface ModelProvider {
  id: SubscriptionProvider;
  name: string;
  /** The API key that serves it (sealed in the browser to the gateway). */
  key?: "anthropic" | "openai";
  /** Other upstream kinds that serve its agents' requests (a Claude plan and Bedrock both serve Claude Code). */
  serves: readonly UpstreamKind[];
  /** The agents (a machine's providers) whose requests it serves. */
  agents: readonly ProviderId[];
}

export const MODEL_PROVIDERS: readonly ModelProvider[] = [
  { id: "claude", name: "Claude", key: "anthropic", serves: ["anthropic", "bedrock", "vertex", "anthropic_compatible"], agents: ["claude"] },
  { id: "codex", name: "ChatGPT", key: "openai", serves: ["openai", "azure_openai", "openai_compatible"], agents: ["codex"] },
  { id: "gemini-cli", name: "Gemini", serves: [], agents: [] },
  { id: "copilot", name: "GitHub Copilot", serves: [], agents: [] },
  { id: "xai", name: "Grok", serves: [], agents: [] },
  { id: "kimi", name: "Kimi", serves: [], agents: [] },
  { id: "kimi-ai", name: "Kimi (kimi.ai)", serves: [], agents: [] },
  { id: "meta", name: "Meta AI", serves: [], agents: [] },
  { id: "antigravity", name: "Antigravity", serves: [], agents: [] },
  { id: "devin", name: "Devin", serves: [], agents: [] },
];

/** The API key's provider in words ("Anthropic", "OpenAI"). */
export const KEY_NAMES: Record<NonNullable<ModelProvider["key"]>, string> = { anthropic: "Anthropic", openai: "OpenAI" };

export interface ProviderAccounts {
  provider: ModelProvider;
  /** Its subscription accounts: every machine on the gateway uses them, taking turns. */
  accounts: GatewayAccount[];
  /** Its API key is set. */
  key: boolean;
  /** Other upstreams that serve it, by name (Bedrock, a proxy…). */
  others: string[];
}

/** The gateway has something that serves it now (a signed-out or paused account doesn't). */
export const served = (p: ProviderAccounts) => p.key || p.others.length > 0 || p.accounts.some((a) => a.state !== "signed_out" && a.state !== "paused");

/**
 * The gateway's accounts per provider: every provider in `MODEL_PROVIDERS`, whatever the host
 * reports (one it can't sign in to says so, `signinBlocked`), with the accounts and keys it reports.
 */
export function gatewayProviders(host: Machine | undefined): ProviderAccounts[] {
  const info = host?.info?.settings?.gateway;
  const accounts = info?.accounts ?? [];
  const ups = (info?.settings.upstreams ?? []).filter((u) => !u.disabled);
  const keyOf = (id: string) => info?.keys.find((k) => k.upstream === id)?.key ?? "none";
  return MODEL_PROVIDERS.map((p) => ({
    provider: p,
    accounts: accounts.filter((a) => a.provider === p.id),
    key: !!p.key && ups.some((u) => u.kind === p.key && u.id === p.key && keyOf(u.id) !== "none"),
    others: ups
      .filter((u) => p.serves.includes(u.kind) && !(u.kind === p.key && u.id === p.key) && (keyOf(u.id) !== "none" || u.kind.endsWith("_compatible")))
      .map((u) => u.name),
  }));
}

/** What a provider the gateway's roll can't sign in to says, on its tile and in its chooser. */
export const NEEDS_UPDATE = "Needs a gateway update";

/** Why `provider` can't be signed in to on the gateway now (`NEEDS_UPDATE`), or `null`. The API key stays. */
export function signinBlocked(host: Machine | undefined, provider: ModelProvider): string | null {
  return hostSignins(host)?.includes(provider.id) ? null : NEEDS_UPDATE;
}

/** The gateway's roll can't sign in to every provider: "Update the gateway" (`lib/gateway-move.ts`). */
export function gatewayBehind(host: Machine | undefined): boolean {
  if (!host?.info?.settings?.gateway) return false;
  const s = hostSignins(host);
  return MODEL_PROVIDERS.some((p) => !s?.includes(p.id));
}

/**
 * A machine only needs the general setup prompt on an empty gateway. The launcher knows
 * which provider will run, so check just that one. An offline host's last report can still
 * list its accounts, but isn't evidence that anything is missing.
 */
export function accountsNeeded(machine: Machine, plan: GatewayPlan | null | undefined, host: Machine | undefined, selected?: ProviderId): ModelProvider[] {
  if (!host?.online || plan?.host !== host.id || !host.info?.settings?.gateway) return [];
  const ep = machine.info?.settings?.endpoints?.find((e) => e.kind === "gateway" || e.id === GATEWAY_LIMITS.endpointId);
  if (!ep) return [];
  const installed = (machine.info?.providers ?? []).filter((p) => p.installed).map((p) => p.id);
  const via = ep.providers?.length ? ep.providers.filter((p) => installed.includes(p)) : installed;
  const rows = gatewayProviders(host);
  if (selected === undefined && rows.some(served)) return [];
  return rows
    .filter((p) => p.provider.agents.some((a) => via.includes(a) && (selected === undefined || a === selected)) && !served(p))
    .map((p) => p.provider);
}

/**
 * The gateway's sign-in commands (`gateway.signin.*`, `gateway.account.remove`) on its host. They
 * are sent only to a host that reports `signins`.
 */
export function gatewaySigninsOn(client: AgentsClient, host: Machine) {
  const run = <T extends Reply["type"]>(command: Command, type: T) => client.run<Reply>(host.id, command, type as Reply["type"]) as Promise<Extract<Reply, { type: T }>>;
  return {
    start: async (provider: SubscriptionProvider, flow?: SigninFlow): Promise<GatewaySignin> => run({ type: "gateway.signin.start", provider, ...(flow ? { flow } : {}) }, "gateway_signin"),
    status: async (id: string): Promise<GatewaySigninStatus> => run({ type: "gateway.signin.status", id }, "gateway_signin_status"),
    /** The pasted address (or bare code), sealed to the host here: the plain text goes nowhere else. */
    finish: async (id: string, pasted: string): Promise<GatewaySigninStatus> => {
      const key = host.info?.seal_key;
      if (!key) throw new Error(`${host.name} can't open sealed sign-ins: update roll there.`);
      const sealed = await sealGatewaySignin(key, id, pasted);
      return run({ type: "gateway.signin.finish", id, sealed }, "gateway_signin_status");
    },
    cancel: async (id: string) => void (await run({ type: "gateway.signin.cancel", id }, "ok")),
    removeAccount: async (account: string) => void (await run({ type: "gateway.account.remove", account }, "ok")),
  };
}

export type GatewaySignins = ReturnType<typeof gatewaySigninsOn>;

/** What a subscription's sign-in needs: the host's commands (`gatewaySigninsOn`), or the relay's routes (`gatewaySigninsAt`). */
export type SigninDriver = Pick<GatewaySignins, "start" | "status" | "finish" | "cancel">;

/**
 * A person's own sign-ins on `owner`'s gateway, through the relay's routes ("Your model access"):
 * the account is theirs. The pasted address is sealed here to the gateway's machine (`sealKey`).
 */
export function gatewaySigninsAt(api: GatewayApi, owner: string, sealKey: string | undefined, host: string): SigninDriver {
  return {
    start: (provider, flow) => api.signinStart(owner, provider, flow),
    status: (id) => api.signinStatus(owner, id),
    finish: async (id, pasted) => {
      if (!sealKey) throw new Error(`${host} can't open sealed sign-ins: update roll there.`);
      return api.signinFinish(owner, id, await sealGatewaySignin(sealKey, id, pasted));
    },
    cancel: async (id) => void (await api.signinCancel(owner, id)),
  };
}
