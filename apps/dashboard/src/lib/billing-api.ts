/**
 * Client for rolld's billing (`crates/roll-billing/src/api.rs`, docs/billing.md, "API"): a monthly
 * plan per org whose price comes back as included usage across every product, pay as you go at
 * list price above it, up to a spend cap. A person's own namespace is their personal org
 * (`/v1/billing/me`). Change both together.
 *
 * Amounts are decimal strings in dollars with nine places (`"20.000000000"`), exact to the
 * nano-dollar: format them for display, never add them as floats. Without Stripe on this roll
 * every route answers 503 `billing_off`.
 */

import { call } from "./roll-api";

export const PLAN_IDS = ["free", "pro", "team", "scale", "enterprise"] as const;
/**
 * The default plans; an operator's own roll may name others (`ROLL_BILLING_PLANS`). A summary may
 * also say `internal`: roll's own accounts' plan, never listed or sold ({@link InternalWhy}).
 */
export type PlanId = (typeof PLAN_IDS)[number] | (string & {});

/** The paid plans a person buys through Stripe Checkout. */
export const CHECKOUT_PLANS = ["pro", "team", "scale"] as const;
export type CheckoutPlan = (typeof CHECKOUT_PLANS)[number];

/** Dollars, nine decimal places: `"23.100000000"`. */
export type Usd = string;

/** A month, `YYYY-MM` (UTC), or `current` / `last`. */
export type Period = string;

/** The largest machine of a tier. */
export interface MaxSize {
  vcpus: number;
  memory_gb: number;
}

/** An account's limits on roll's machines (unset: unlimited). */
export interface Quotas {
  awake?: number;
  machines?: number;
  /** Memory of awake VMs, in GB. */
  vm_memory_gb?: number;
  tiers?: ("shared" | "vm")[];
  max_shared?: MaxSize;
  max_vm?: MaxSize;
  /** The largest disk, in GB: at most 256 (a machine's memory can hold it lower: 64 GB, or 16 GB per GB past 4 GB). */
  max_disk_gb?: number;
  creates_per_minute?: number;
  creates_per_day?: number;
  /** Idle machines sleep after this long (free: 300). */
  idle_sleep_secs?: number;
}

/** What the spend cap is when the account sets none. */
export type CapDefault =
  /** Overage up to twice the plan's price. */
  | "twice_price"
  /** No overage: it stops at its included usage (free). */
  | "included"
  /** None unless set (enterprise). */
  | "none";

/** What a plan's CI has: roll's checks and GitHub Actions jobs together. */
export interface CiLimits {
  /** A month, of a 2 vCPU check. */
  free_minutes: number;
  /** Working at once; none: no limit. */
  vcpus?: number | null;
}

export interface Plan {
  id: PlanId;
  name: string;
  price_usd: Usd;
  included_usd: Usd;
  /** Disk that asleep or stopped machines keep for free, in GB kept all month; past it, list price. */
  asleep_free_gb: number;
  cap: CapDefault;
  /** Bought through Checkout; the rest are the operator's to set. */
  checkout: boolean;
  quotas: Quotas;
  ci: CiLimits;
}

/** An hour's list prices. */
export interface TierRates {
  vcpu_usd: Usd;
  memory_gb_usd: Usd;
  disk_gb_usd: Usd;
}

/** `GET /v1/billing/plans`: public. */
export interface PlansAndPrices {
  plans: Plan[];
  machines: {
    per: string;
    shared: TierRates;
    vm: TierRates;
    /** On vCPU and memory, by the machine's memory. */
    premium: { up_to_memory_gb: number; factor: string }[];
    minimum_per_start_minutes: number;
    minimum_from_memory_gb: number;
  };
  ci: { per: string; vcpu_usd: Usd; memory_gb_per_vcpu: number };
}

/**
 * Why an account is roll's own (plan `internal`: free, never charged, no cap, no plan limits):
 * roll's own org, an admin's own namespace, an org the operator made, or the operator's mark.
 */
export type InternalWhy = "roll" | "admin" | "operator" | "marked";

/** An org beside another's on a bill (docs/orgs.md, "Affiliated organisations"); nulls: ones the reader may not know of, together. */
export interface BilledOrg {
  account: string | null;
  name: string | null;
  display_name: string | null;
}

/** Where an account stands this month: what an org's members read. */
export interface BillingSummary {
  /** `org_…`, or `usr_…` for a person's own. */
  account: string;
  kind: "org" | "person" | "other";
  /** Another org pays for it: the plan is that one's, and only this one's usage is here. */
  paid_for: boolean;
  /** That one, when the reader may know of it. */
  paid_by: BilledOrg | null;
  /** What each org on its bill used: its own first. Empty when it pays for no other. */
  orgs: (BilledOrg & { usage_usd: Usd })[];
  plan: PlanId;
  plan_name: string;
  price_usd: Usd;
  /** What was paid for this month: a plan bought or changed during it comes with its share. */
  included_usd: Usd;
  /** Its plan's free sleeping disk, in GB kept all month. */
  asleep_free_gb: number;
  period: string;
  usage_usd: Usd;
  included_applied_usd: Usd;
  /** Never past the cap. */
  overage_usd: Usd;
  /** Overage allowed past the included usage; `null`: no cap (enterprise). Free's is `"0…"`. */
  cap_usd: Usd | null;
  /** The plan's default cap, not one the account set. */
  cap_default: boolean;
  /** At the cap: machines suspended, other paid usage answers 402 `spend_cap_reached`. */
  capped: boolean;
  /** On free: what the same person's other accounts without a plan used of the month they share. */
  elsewhere_usd?: Usd;
  /** Overage charged so far this month, and how much of it adds up before it is (`null`: no subscription). */
  charged_usd: Usd;
  charged_every_usd: Usd | null;
  /** A Stripe subscription: change plan in the portal, not Checkout. */
  subscribed: boolean;
  /** Since when an invoice isn't paid. */
  past_due_since: number | null;
  /** Held to free's limits: an invoice isn't paid, or the plan only starts next month (`starts`). */
  on_free_limits: boolean;
  /** Bought too late in a month to be charged for it: the month (`YYYY-MM`) the plan starts. */
  starts: string | null;
  /** VMs of 64 GB and up allowed (a paid invoice, or the operator's approval). */
  big_vms: boolean;
  /** The operator set its price, included usage or quotas. */
  custom: boolean;
  /** roll's own, and why: plan `internal`, its usage shown and none of it charged. */
  internal: InternalWhy | null;
  /** The operator's mark: on, off (billed like a customer's), `null`: who the account is decides. */
  internal_mark: boolean | null;
  /** The plan's CI, and the minutes used this month (of a 2 vCPU check, the free ones first). */
  ci: CiLimits & { used_minutes: number };
}

/** What was used a day at list price, before the plan's included usage: 30 days (UTC), today the last. */
export interface BillingDays {
  account: string;
  /** The first day's unix day. */
  start: number;
  usd: Usd[];
}

export interface StatementLine {
  /** `machines`, … */
  product: string;
  resource: string;
  description: string;
  quantity: number;
  unit: string;
  amount_usd: Usd;
  /** What was free of it (sleeping disk within the plan's), already off `amount_usd`. */
  free_usd: Usd;
  /** Whose it is, when this account pays for another org's. */
  org?: string | null;
  /** Another org paid for it: in none of this account's totals. */
  paid?: boolean;
}

/** A month's statement, exact to the nano-dollar. */
export interface Statement {
  account: string;
  period: string;
  plan: PlanId;
  /** `settled`: frozen an hour after the month ended, the rest of its overage charged. */
  state: "open" | "settled";
  lines: StatementLine[];
  /** What each org on it used, as in the summary. */
  orgs?: (BilledOrg & { usage_usd: Usd })[];
  /** What others paid for, in no other total. */
  paid_usd?: Usd;
  /** The plan's free sleeping disk that month, and what it took off the lines. */
  asleep_free_gb: number;
  asleep_free_usd: Usd;
  usage_usd: Usd;
  price_usd: Usd;
  included_usd: Usd;
  included_applied_usd: Usd;
  overage_usd: Usd;
  cap_usd: Usd | null;
  capped: boolean;
  /** The overage charged, in whole cents (free: never). */
  overage_due_usd: Usd;
  total_due_usd: Usd;
  /** The overage charged so far: as it adds up, and the rest when the month is settled. */
  charged_usd: Usd;
  /** Once settled, with something due: charged to the payment method, or `manual` without one. */
  invoice: { state: "charged" | "manual" } | null;
}

/** An account in the operator's list. */
export interface BillingAccount {
  account: string;
  kind: "org" | "person" | "other";
  plan: PlanId;
  subscribed: boolean;
  past_due_since: number | null;
  suspended: boolean;
  internal: InternalWhy | null;
}

/** The operator's terms for an account: fields given change, `null` goes back to the plan's. */
export interface AccountTerms {
  plan?: PlanId;
  price_usd?: Usd | number | null;
  included_usd?: Usd | number | null;
  quotas?: Quotas | null;
  cap_usd?: Usd | number | null;
  big_vms?: boolean;
  /** vCPUs its CI may use at once. */
  ci_vcpus?: number | null;
  /** roll's own: on, off, or `null` back to who the account is. */
  internal?: boolean | null;
  /** Lets it off the invoices it hasn't paid. */
  unpaid?: false;
}

/** Whose billing: an org (name or `org_…`), or the signed-in person's own (`"me"`). */
export type BillingOwner = { org: string } | "me";

const base = (o: BillingOwner) => (o === "me" ? "/v1/billing/me" : `/v1/orgs/${encodeURIComponent(o.org)}/billing`);

/** The page Checkout and the portal come back to. */
export const billingPage = (o: BillingOwner) => (o === "me" ? "/dashboard/settings/billing" : `/dashboard/orgs/${encodeURIComponent(o.org)}/billing`);

export const billingApi = {
  /** Plans, their quotas and machines' list prices. */
  plans: () => call<PlansAndPrices>("GET", "/v1/billing/plans"),
  /** Any member of the org (a person: their own). */
  summary: (o: BillingOwner) => call<BillingSummary>("GET", base(o)),
  days: (o: BillingOwner) => call<BillingDays>("GET", `${base(o)}/days`),
  /** An org's owners and admins. */
  statement: (o: BillingOwner, period: Period = "current") => call<Statement>("GET", `${base(o)}/statements/${encodeURIComponent(period)}`),
  /** An amount, or `null` for the plan's default (twice its price). 409 on free: it has none. */
  setCap: (o: BillingOwner, cap_usd: Usd | number | null) => call<BillingSummary>("PUT", `${base(o)}/cap`, { cap_usd }),
  /**
   * Stripe Checkout for a paid plan: go to `url`. A signed-in session's only; 409 when the account
   * already has a subscription (change it in the portal), owes an invoice, or the plan has no
   * Stripe price here.
   */
  checkout: (o: BillingOwner, plan: CheckoutPlan) => call<{ url: string }>("POST", `${base(o)}/checkout`, { plan }),
  /** Stripe's billing portal: payment methods, invoices, plan changes. A signed-in session's only. */
  portal: (o: BillingOwner) => call<{ url: string }>("POST", `${base(o)}/portal`),
  /** The operator's. */
  accounts: () => call<BillingAccount[]>("GET", "/v1/billing/accounts"),
  account: (account: string) => call<BillingSummary>("GET", `/v1/billing/accounts/${encodeURIComponent(account)}`),
  setTerms: (account: string, terms: AccountTerms) => call<BillingSummary>("PATCH", `/v1/billing/accounts/${encodeURIComponent(account)}`, terms),
  accountStatement: (account: string, period: Period = "current") =>
    call<Statement>("GET", `/v1/billing/accounts/${encodeURIComponent(account)}/statements/${encodeURIComponent(period)}`),
};

/**
 * `"23.105000000"` as `$23.11`: rounded half up to the cent for reading (statements keep every
 * digit), without going through a float.
 */
export function formatUsd(amount: Usd | null | undefined): string {
  if (amount == null) return "—";
  // A credit, as a month's free CI minutes.
  if (amount.startsWith("-")) return `−${formatUsd(amount.slice(1))}`;
  const [whole = "0", frac = ""] = amount.split(".");
  const nanos = BigInt(whole) * 1_000_000_000n + BigInt(frac.padEnd(9, "0").slice(0, 9) || "0");
  const cents = (nanos + 5_000_000n) / 10_000_000n;
  const dollars = cents / 100n;
  const rest = (cents % 100n).toString().padStart(2, "0");
  return `$${dollars.toLocaleString("en-US")}.${rest}`;
}
