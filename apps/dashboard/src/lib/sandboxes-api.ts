/**
 * roll-hosted sandboxes: the typed client for `/v1/code/agents/{owner}/sandboxes`
 * (docs/code/http-api.md, "Sandboxes"; docs/code/agents.md, "Sandboxes").
 *
 * A sandbox is also a machine: it shows up in the agents state and stream with `Machine.sandbox`
 * set, and its status changes arrive there as `machine` events. This client lists, creates,
 * starts, stops and deletes sandboxes and reads what they were charged. A sandbox costs what its
 * provider charges roll plus roll's markup (docs/code/agents.md, "Metering"), and every price
 * comes with that breakdown. The env given at create (provider keys) is sent once and never comes
 * back. On roll's machines a sandbox is billed to its namespace's account and held to that
 * account's plan: a refusal by the plan is a `PlanLimit`, named with a link to the account's billing.
 */

import { ApiError } from "./code-call";
import { billingPage } from "./billing-api";
import { getToken, requestSignIn, withSession } from "./code-token";
import { array, decode, int, literal, nullable, num, obj, str, withDefault, type Decoder } from "./decode";
import { machineD, sandboxPriceD, sandboxTierD, type Machine, type Millis, type SandboxPrice, type SandboxStatus, type SandboxTier, type StopReason } from "./agents-api";
import { ROLL_API } from "./roll-api";
import type { WorkspaceProject } from "./workspace-api";

/** A size on offer. */
export interface SandboxSize {
  name: string;
  cpu: number;
  memory_gb: number;
  disk_gb: number;
  /** What it runs as: `vm` only on roll's machines. */
  tier: SandboxTier;
}

/** A size on offer and what an hour of it is charged now. */
export interface SandboxOffer extends SandboxSize {
  hourly: SandboxPrice;
}

/** What the sandbox should be: what the owner asked for, or asleep (stopped while idle; the next command wakes it). */
export type SandboxDesired = "running" | "stopped" | "asleep" | "deleted";

export interface Sandbox {
  /** `sbx_…`. */
  id: string;
  name: string;
  /** The machine (`mch_…`) it runs as, on the canvas. */
  machine: string;
  backend: string;
  size: SandboxSize;
  /** What an hour of it is charged, as of the server's last look (`null` until then). */
  hourly: SandboxPrice | null;
  /** The same as its machine's `sandbox.status`. */
  status: SandboxStatus;
  desired: SandboxDesired;
  /** Why a `stopped` one is stopped: asleep (`idle`) or its owner's stop. */
  stopped_reason: StopReason | null;
  /** The backend's last complaint (a capacity error being retried, why it failed). */
  error: string | null;
  created_at: Millis;
  updated_at: Millis;
  /** When its machine last did something; it sleeps an idle window after. */
  last_active_at: Millis | null;
  /** The workspace project it was made for (its namespace pays, on roll's machines). */
  project: string | null;
  /** roll's machines: the billing account its machine is in (`org_…`, `usr_…`, `roll`). */
  account: string | null;
  /** The plan limit behind `error`, when it was one. */
  plan_limit: PlanLimit | null;
}

/**
 * A plan limit that refused a sandbox on roll's machines (docs/code/http-api.md, "PlanLimit"):
 * machines' quota on its account, or roll billing's spend cap.
 */
export interface PlanLimit {
  /** `limit_reached`, `rate_limited` (429s: tried again), `size_not_allowed`, `account_suspended` (403s) or `spend_cap_reached` (402). */
  code: string;
  /** Which: `awake`, `machines`, `vm_memory_gb`, `creates_per_minute`, `creates_per_day`, `tiers`, `max_shared`, `max_vm`, `max_disk_gb` or `spend_cap`. */
  limit: string | null;
  /** Whose plan: `org_…` or `usr_…`. */
  account: string | null;
  /** A 429's Retry-After, in seconds. */
  retry_after: number | null;
}

export interface SandboxList {
  sandboxes: Sandbox[];
  /** The first is the default. */
  sizes: SandboxOffer[];
  /** roll's markup on what the provider charges, in percent. */
  markup_percent: number;
  /** Sandboxes one owner may have. */
  max: number;
  /** `null`: sandboxes are off on this server (creating one is a 503). */
  backend: string | null;
}

export interface NewSandbox {
  name?: string;
  /** A size's name; the default size when left out. */
  size?: string;
  /** Passed to the sandbox only (e.g. `ANTHROPIC_API_KEY`); never returned. */
  env?: Record<string, string>;
  /** A workspace project of the owner's own namespace (`prj_…`): its namespace pays. */
  project?: string;
}

/**
 * The workspace project a sandbox for `repo` is made for: the one project that holds the repo,
 * when the repo is the sandbox owner's own (the server takes only a project of the owner's
 * namespace). None when no project holds it, or more than one does.
 */
export function sandboxProjectFor(projects: readonly Pick<WorkspaceProject, "id" | "resources">[], owner: string, repo: { owner: string; repo: string }): string | undefined {
  if (repo.owner !== owner) return undefined;
  const ref = `${repo.owner}/${repo.repo}`;
  const holding = projects.filter((p) => p.resources.some((r) => r.kind === "repo" && r.ref === ref));
  return holding.length === 1 ? holding[0].id : undefined;
}

export interface CreatedSandbox {
  sandbox: Sandbox;
  machine: Machine;
}

/** A month's time and what it came to, in US dollars. */
export interface SandboxCharges {
  running_ms: number;
  running_hours: number;
  /** Stopped or asleep: charged only what the provider charges to keep its disk. */
  stopped_ms: number;
  stopped_hours: number;
  /** What the provider charged roll; `null` when part of the month was charged at roll's old prices. */
  cost_usd: number | null;
  /** roll's markup: the price less the cost. */
  markup_usd: number | null;
  price_usd: number;
}

export interface SandboxUsageRow extends SandboxCharges {
  sandbox: string;
  /** `null` for a row whose sandbox record is gone. */
  name: string | null;
  size: string;
}

export interface SandboxUsage {
  owner: string;
  /** `YYYY-MM` (UTC). */
  month: string;
  markup_percent: number;
  sandboxes: SandboxUsageRow[];
  totals: SandboxCharges;
}

export const planLimitD = obj<PlanLimit>({
  code: str,
  limit: withDefault(nullable(str), () => null),
  account: withDefault(nullable(str), () => null),
  retry_after: withDefault(nullable(int), () => null),
});

const sizeD = obj<SandboxSize>({ name: str, cpu: int, memory_gb: int, disk_gb: int, tier: sandboxTierD });
const offerD = obj<SandboxOffer>({ name: str, cpu: int, memory_gb: int, disk_gb: int, tier: sandboxTierD, hourly: sandboxPriceD });

export const sandboxD = obj<Sandbox>({
  id: str,
  name: str,
  machine: str,
  backend: str,
  size: sizeD,
  hourly: withDefault(nullable(sandboxPriceD), () => null),
  status: literal("creating", "starting", "running", "stopped", "failed", "deleting"),
  desired: literal("running", "stopped", "asleep", "deleted"),
  stopped_reason: withDefault(nullable(literal("idle", "owner")), () => null),
  error: withDefault(nullable(str), () => null),
  created_at: int,
  updated_at: int,
  last_active_at: withDefault(nullable(int), () => null),
  project: withDefault(nullable(str), () => null),
  account: withDefault(nullable(str), () => null),
  plan_limit: withDefault(nullable(planLimitD), () => null),
});

export const sandboxListD = obj<SandboxList>({
  sandboxes: array(sandboxD),
  sizes: array(offerD),
  markup_percent: int,
  max: int,
  backend: withDefault(nullable(str), () => null),
});

const createdD = obj<CreatedSandbox>({ sandbox: sandboxD, machine: machineD });

const charges = {
  running_ms: int,
  running_hours: num,
  stopped_ms: int,
  stopped_hours: num,
  cost_usd: nullable(num),
  markup_usd: nullable(num),
  price_usd: num,
};

export const sandboxUsageD = obj<SandboxUsage>({
  owner: str,
  month: str,
  markup_percent: int,
  sandboxes: array(obj<SandboxUsageRow>({ sandbox: str, name: withDefault(nullable(str), () => null), size: str, ...charges })),
  totals: obj<SandboxCharges>(charges),
});

/** Dollars as hundredths of a cent, the precision an hourly rate is shown at. */
const cents = (usd: number) => Math.round(usd * 10_000) / 100;

/**
 * An hourly rate as shown: cents to the hundredth below a dollar (`0.84¢`, `22.54¢`), which tells
 * the sizes apart and keeps a breakdown's parts adding up; dollars from a dollar (`$1.20`); `free`
 * at nothing.
 */
export function formatRate(usd: number): string {
  if (usd <= 0) return "free";
  if (usd >= 1) return `$${usd.toFixed(2)}`;
  const c = cents(usd);
  return c > 0 ? `${c}¢` : "<0.01¢";
}

/** What a sandbox is charged per running hour, as shown: `0.84¢/h`, or `free`. */
export function formatHourly(price: SandboxPrice | null | undefined): string {
  if (!price) return "";
  return price.running.price_usd > 0 ? `${formatRate(price.running.price_usd)}/h` : "free";
}

/** Who charges roll for a backend's sandboxes, possessive, as a breakdown names them: `agent37's`. */
export function providerOf(backend: string | null | undefined): string {
  if (backend === "machines") return "roll's own machines'";
  if (backend === "fargate") return "AWS's";
  if (backend === "docker") return "this server's";
  return backend ? `${backend}'s` : "the provider's";
}

/** What a size's tier means, in a few words. */
export function tierNote(tier: SandboxTier): string {
  return tier === "vm" ? "VM: its own kernel, Docker runs natively" : "container on a shared kernel";
}

/**
 * What a running hour is made of: the provider's cost and roll's markup, in the cents the price
 * shows, so they add up to it (`0.7¢` + `0.14¢` = `0.84¢`). `null` for a free one, and for one
 * with no markup (the price is the list price: nothing to break down).
 */
export function breakdown(price: SandboxPrice | null | undefined): { cost: string; markup: string } | null {
  if (!price || price.running.price_usd <= 0 || price.markup_percent === 0) return null;
  const { cost_usd, price_usd } = price.running;
  if (price_usd >= 1) return { cost: formatRate(cost_usd), markup: formatRate(price_usd - cost_usd) };
  const markup = Math.round((cents(price_usd) - cents(cost_usd)) * 100) / 100;
  return { cost: formatRate(cost_usd), markup: markup > 0 ? `${markup}¢` : "0¢" };
}

/**
 * A running hour's breakdown in one line, for a tooltip: "agent37's 0.7¢ + roll's 20% (0.14¢)";
 * with no markup, whose price it is: "roll's own machines' list price".
 */
export function formatBreakdown(price: SandboxPrice | null | undefined, backend: string | null | undefined): string {
  if (price && price.markup_percent === 0 && price.running.price_usd > 0) return `${providerOf(backend)} list price`;
  const b = breakdown(price);
  return b && price ? `${providerOf(backend)} ${b.cost} + roll's ${price.markup_percent}% (${b.markup})` : "";
}

/** A 429: roll tries again by itself. A 403 or 402 holds until the plan (or the cap) changes. */
export const planLimitTransient = (l: PlanLimit) => l.code === "limit_reached" || l.code === "rate_limited";

/** Each limit as the person reads it: what was reached. */
const LIMITS: Record<string, string> = {
  awake: "The plan's limit on sandboxes awake at once is reached",
  machines: "The plan's limit on sandboxes is reached",
  vm_memory_gb: "The plan's limit on VM memory awake at once is reached",
  creates_per_minute: "The plan's limit on sandboxes made a minute is reached",
  creates_per_day: "The plan's limit on sandboxes made a day is reached",
  tiers: "The plan doesn't include VM sandboxes",
  max_shared: "This size is larger than the plan allows",
  max_vm: "This VM size is larger than the plan allows",
  max_disk_gb: "This size's disk is larger than the plan allows",
  spend_cap: "This month's spend cap is reached",
};

/** `45 s`, `2 min`. */
const wait = (s: number) => (s < 90 ? `${s} s` : `${Math.round(s / 60)} min`);

/**
 * A plan limit in words: which limit, and what happens or what to do. "The plan's limit on
 * sandboxes awake at once is reached. roll tries again in 30 s."
 */
export function planLimitText(l: PlanLimit): string {
  const what =
    (l.limit && LIMITS[l.limit]) ||
    (l.code === "account_suspended" ? "The account is suspended (its spend cap, or a payment that failed)" : l.code === "spend_cap_reached" ? LIMITS.spend_cap : "The plan refused it");
  const then = planLimitTransient(l)
    ? `roll tries again ${l.retry_after ? `in ${wait(l.retry_after)}` : "shortly"}.`
    : l.limit === "spend_cap" || l.code === "spend_cap_reached"
      ? "Raise the cap, or wait for next month."
      : l.code === "account_suspended"
        ? "Resolve it in billing, then start it again."
        : "Change the plan, then make it again.";
  return `${what}. ${then}`;
}

/** The billing page of the account whose plan it is: an org's, or the person's own; `null` for roll's own. */
export function planLimitBilling(l: PlanLimit): string | null {
  if (l.account?.startsWith("org_")) return billingPage({ org: l.account });
  if (l.account?.startsWith("usr_")) return billingPage("me");
  return null;
}

/** The plan limit an API error carries (a create's 402 `spend_cap_reached`), if it's one. */
export function planLimitOf(e: unknown): PlanLimit | null {
  if (!(e instanceof ApiError) || ![402, 403, 429].includes(e.status)) return null;
  const raw = (e.body as { plan_limit?: unknown } | null)?.plan_limit;
  if (!raw) return null;
  try {
    return decode(planLimitD, raw);
  } catch {
    return null;
  }
}

/** A sandbox the owner can start (stopped or asleep, and not on its way out). */
export const canStart = (s: Sandbox) => s.desired !== "deleted" && s.status === "stopped";
/** A sandbox the owner can stop (an asleep one already is). */
export const canStop = (s: Sandbox) => s.desired === "running" && (s.status === "running" || s.status === "creating" || s.status === "starting");

const enc = encodeURIComponent;
const base = (owner: string) => `/v1/code/agents/${enc(owner)}/sandboxes`;

export function createSandboxesApi(
  apiBase: string,
  token?: string | (() => string | undefined),
  onUnauthorized?: () => void,
  doFetch: typeof fetch = (...a) => fetch(...a),
) {
  const call = async <T>(d: Decoder<T> | null, method: string, path: string, body?: unknown): Promise<T | null> => {
    const t = typeof token === "function" ? token() : token;
    const headers: Record<string, string> = t ? { authorization: `Bearer ${t}` } : {};
    if (body !== undefined) headers["content-type"] = "application/json";
    const res = await doFetch(
      `${apiBase}${path}`,
      withSession({
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        cache: "no-store",
      }),
    );
    const raw = await res.text();
    let data: unknown = null;
    try {
      data = raw ? JSON.parse(raw) : null;
    } catch {
      data = raw;
    }
    if (!res.ok) {
      if (res.status === 401) onUnauthorized?.();
      const message = (data as { error?: string } | null)?.error ?? `${res.status} ${res.statusText}`;
      throw new ApiError(message, res.status, data);
    }
    return d && data !== null ? decode(d, data) : null;
  };

  return {
    list: async (owner: string) => (await call(sandboxListD, "GET", base(owner)))!,
    /**
     * 402 when the account that pays has reached its spend cap (`planLimitOf` reads it); 422 at
     * the owner's limit or without a server secret; 503 when sandboxes are off.
     */
    create: async (owner: string, req: NewSandbox = {}) => (await call(createdD, "POST", base(owner), req))!,
    start: async (owner: string, id: string) => (await call(sandboxD, "POST", `${base(owner)}/${enc(id)}/start`))!,
    stop: async (owner: string, id: string) => (await call(sandboxD, "POST", `${base(owner)}/${enc(id)}/stop`))!,
    /** `null` once it's gone (204); the sandbox, `deleting`, while the backend is still at it (202). */
    remove: (owner: string, id: string) => call(sandboxD, "DELETE", `${base(owner)}/${enc(id)}`),
    /** Running time and price per sandbox in `month` (`YYYY-MM`; this UTC month by default). */
    usage: async (owner: string, month?: string) =>
      (await call(sandboxUsageD, "GET", `${base(owner)}/usage${month ? `?month=${enc(month)}` : ""}`))!,
  };
}

export type SandboxesApi = ReturnType<typeof createSandboxesApi>;

export const sandboxesApi = createSandboxesApi(ROLL_API, getToken, requestSignIn);
