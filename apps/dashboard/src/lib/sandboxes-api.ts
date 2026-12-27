/**
 * roll-hosted sandboxes: the typed client for `/v1/code/agents/{owner}/sandboxes`
 * (docs/code/http-api.md, "Sandboxes"; docs/code/agents.md, "Sandboxes").
 *
 * A sandbox is also a machine: it shows up in the agents state and stream with `Machine.sandbox`
 * set, and its status changes arrive there as `machine` events. This client lists, creates,
 * starts, stops, updates and deletes sandboxes and reads what they were charged. A price is one number:
 * never where a sandbox runs, what it costs roll or a markup. The env given at create (provider
 * keys) is sent once and never comes back. On roll's machines a sandbox is billed to its namespace's account and held to that
 * account's plan: a refusal by the plan is a `PlanLimit`, named with a link to the account's billing.
 */

import { ApiError } from "./code-call";
import { billingPage } from "./billing-api";
import { getToken, requestSignIn, withSession } from "./code-token";
import { array, bool, decode, int, literal, nullable, num, obj, str, withDefault, type Decoder } from "./decode";
import { machineD, sandboxPriceD, sandboxTierD, type Machine, type MachineColor, type MachineLifetime, type Millis, type SandboxPrice, type SandboxStatus, type SandboxTier, type StopReason } from "./agents-api";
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
  size: SandboxSize;
  /** What an hour of it is charged, as of the server's last look (`null` until then). */
  hourly: SandboxPrice | null;
  /** The same as its machine's `sandbox.status`. */
  status: SandboxStatus;
  desired: SandboxDesired;
  update_available: boolean;
  image_pending: boolean;
  image_failed: boolean;
  /** Why a `stopped` one is stopped: asleep (`idle`) or its owner's stop. */
  stopped_reason: StopReason | null;
  /** What went wrong last, in roll's words (a capacity error being retried, why it failed). */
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
  /** The sandbox (`sbx_…`) it was made as a copy of. */
  copy_of?: string | null;
  /** How large its disk gets by itself as it runs low (`size.disk_gb` is what it is now); `null` where it can't change. */
  disk_max_gb?: number | null;
  /** The largest disk its size and plan allow. */
  disk_limit_gb?: number | null;
  /** Minutes with nothing going on until it sleeps; `null`: never by itself. */
  idle_minutes?: number | null;
  /** When a temporary one is deleted unless it's used again; `null`: it's kept. */
  expires_at?: number | null;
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
  /** Sandboxes one owner may have. */
  max: number;
  /** roll's own account: no limit worth showing (`max` is only what an owner may have of machines). */
  unlimited: boolean;
  /** Sleeping disk the owner's plan has for free, in GB kept all month (past it, `hourly.stopped`); none where roll billing doesn't charge for sandboxes. */
  asleep_free_gb?: number | null;
  /** `false`: sandboxes are off on this server (creating one is a 503). */
  enabled: boolean;
  /** They run in this server's own Docker, so they reach its network (a gateway there). */
  local: boolean;
  /** A new one can start as a copy of another (`NewSandbox.copy_of`). */
  copies?: boolean;
}

export interface NewSandbox {
  name?: string;
  /** A size's name; the default size when left out. */
  size?: string;
  /** Start with the files, tools, projects and variables of this one (`sbx_…`), at its size. */
  copy_of?: string;
  /** Passed to the sandbox only (e.g. `ANTHROPIC_API_KEY`); never returned. */
  env?: Record<string, string>;
  /** A workspace project of the owner's own namespace (`prj_…`): its namespace pays. */
  project?: string;
  /** Its role, colour, tags and lifetime from the start (docs/code/agents.md, "Roles"). */
  role?: string;
  color?: MachineColor;
  tags?: string[];
  temporary?: MachineLifetime;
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
  /** Stopped or asleep: charged only for keeping its disk. */
  stopped_ms: number;
  stopped_hours: number;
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
  size: sizeD,
  hourly: withDefault(nullable(sandboxPriceD), () => null),
  status: literal("creating", "starting", "running", "stopped", "failed", "deleting"),
  update_available: withDefault(bool, () => false),
  image_pending: withDefault(bool, () => false),
  image_failed: withDefault(bool, () => false),
  desired: literal("running", "stopped", "asleep", "deleted"),
  stopped_reason: withDefault(nullable(literal("idle", "owner")), () => null),
  error: withDefault(nullable(str), () => null),
  created_at: int,
  updated_at: int,
  last_active_at: withDefault(nullable(int), () => null),
  disk_max_gb: withDefault(nullable(int), () => null),
  disk_limit_gb: withDefault(nullable(int), () => null),
  idle_minutes: withDefault(nullable(int), () => null),
  expires_at: withDefault(nullable(int), () => null),
  project: withDefault(nullable(str), () => null),
  account: withDefault(nullable(str), () => null),
  plan_limit: withDefault(nullable(planLimitD), () => null),
  copy_of: withDefault(nullable(str), () => null),
});

export const sandboxListD = obj<SandboxList>({
  sandboxes: array(sandboxD),
  sizes: array(offerD),
  max: int,
  unlimited: withDefault(bool, () => false),
  asleep_free_gb: withDefault(nullable(int), () => null),
  enabled: withDefault(bool, () => false),
  local: withDefault(bool, () => false),
  copies: withDefault(bool, () => false),
});

const createdD = obj<CreatedSandbox>({ sandbox: sandboxD, machine: machineD });

const charges = {
  running_ms: int,
  running_hours: num,
  stopped_ms: int,
  stopped_hours: num,
  price_usd: num,
};

export const sandboxUsageD = obj<SandboxUsage>({
  owner: str,
  month: str,
  sandboxes: array(obj<SandboxUsageRow>({ sandbox: str, name: withDefault(nullable(str), () => null), size: str, ...charges })),
  totals: obj<SandboxCharges>(charges),
});

/**
 * An hourly rate as shown, always in dollars: two places from a dollar (`$1.20`), and below one as
 * many as tell the sizes apart, at least two significant digits (`$0.0084`, `$0.2254`, `$0.00036`),
 * trailing zeros dropped down to cents (`$0.03`); `free` at nothing.
 */
export function formatRate(usd: number): string {
  if (usd <= 0) return "free";
  if (usd >= 1) return `$${usd.toFixed(2)}`;
  const places = Math.min(8, Math.max(4, 1 - Math.floor(Math.log10(usd))));
  const digits = usd.toFixed(places).replace(/0+$/, "");
  const [whole, frac = ""] = digits.split(".");
  return `$${whole}.${frac.padEnd(2, "0")}`;
}

/** What a sandbox is charged per running hour, as shown: `$0.0084/h`, or `free`. */
export function formatHourly(price: SandboxPrice | null | undefined): string {
  if (!price) return "";
  return price.running.price_usd > 0 ? `${formatRate(price.running.price_usd)}/h` : "free";
}

/** What a size's tier means, in a few words: only a dedicated one says anything (never "shared"). */
export function tierNote(tier: SandboxTier): string {
  return tier === "vm" ? "dedicated: a machine of its own, Docker runs inside" : "";
}

/** What it's charged asleep (stopped or idle), for keeping its disk: `$0.0012/h`, or `null` when nothing. */
export function formatAsleep(price: SandboxPrice | null | undefined): string | null {
  return price && price.stopped.price_usd > 0 ? `${formatRate(price.stopped.price_usd)}/h` : null;
}

/** A 429: roll tries again by itself. A 403 or 402 holds until the plan (or the cap) changes. */
export const planLimitTransient = (l: PlanLimit) => l.code === "limit_reached" || l.code === "rate_limited";

/** Each limit as the person reads it: what was reached. */
const LIMITS: Record<string, string> = {
  awake: "The plan's limit on sandboxes awake at once is reached",
  machines: "The plan's limit on sandboxes is reached",
  vm_memory_gb: "The plan's limit on dedicated sandboxes' memory awake at once is reached",
  creates_per_minute: "The plan's limit on sandboxes made a minute is reached",
  creates_per_day: "The plan's limit on sandboxes made a day is reached",
  tiers: "The plan doesn't include dedicated sandboxes",
  max_shared: "This size is larger than the plan allows",
  max_vm: "This dedicated size is larger than the plan allows",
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

/** A sandbox another can start as a copy of: made, and not failed or on its way out. */
export const canCopy = (s: Sandbox) => s.desired !== "deleted" && s.status !== "creating" && s.status !== "failed" && s.status !== "deleting";

/** Names for `count` copies of `name`: `build-2`, `build-3`… counting on from it, past the ones taken. */
export function copyNames(name: string, count: number, taken: Iterable<string>): string[] {
  const used = new Set(taken);
  const [, stem, n] = /^(.*?)(?:-(\d{1,6}))?$/s.exec(name)!;
  const out: string[] = [];
  for (let i = Math.max(2, Number(n ?? 1) + 1); out.length < count; i++) {
    const next = `${stem}-${i}`;
    if (!used.has(next)) out.push(next);
  }
  return out;
}

export function sandboxUpdateNote(s: Sandbox): string | null {
  if (!s.update_available) return null;
  if (s.status === "running" && s.desired === "running") return "Restarts the sandbox and gateway. Processes stop. Files in home and on disk volumes stay. Temporary files are lost.";
  if (s.status === "stopped" && s.desired === "asleep") return "Discards saved memory and temporary files. The sandbox and gateway restart on wake. Files in home and on disk volumes stay.";
  if (s.status === "stopped" && s.desired === "stopped") return "Updates on the next start. Files in home and on disk volumes stay. Temporary files are lost.";
  return null;
}

export function sandboxUpdateStatus(s: Sandbox): string | null {
  if (s.image_failed) return "Update failed. The sandbox kept its previous image.";
  if (s.image_pending) return s.status === "stopped" ? "Updating on next start" : "Updating…";
  return s.update_available ? "Update available" : null;
}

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
    update: async (owner: string, id: string) => (await call(sandboxD, "POST", `${base(owner)}/${enc(id)}/update`))!,
    /** A larger disk now, and how large it may get by itself; what isn't given stays. */
    disk: async (owner: string, id: string, to: { gb?: number; max_gb?: number }) => (await call(sandboxD, "POST", `${base(owner)}/${enc(id)}/disk`, to))!,
    /** Whether anyone with its address may open `port`, or only the owner's people. */
    sharePort: async (owner: string, id: string, port: number, to: boolean) => (await call(sandboxD, "PUT", `${base(owner)}/${enc(id)}/ports/${port}`, { public: to }))!,
    /** A one-use ticket to `to`, a page of a sandbox's preview, as whoever is signed in: the URL that opens it. */
    visit: async (to: string, state: string) => (await call(obj<{ url: string }>({ url: str }), "POST", "/v1/code/sandboxes/visit", { to, state }))!,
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
