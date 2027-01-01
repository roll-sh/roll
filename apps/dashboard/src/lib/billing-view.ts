/**
 * What the billing pages read out of rolld's answers (`lib/billing-api.ts`, docs/billing.md): the
 * month so far and where it's heading, spend by product and by resource, a statement as CSV, the
 * plans side by side. Amounts stay exact: dollars with nine places are parsed to nano-dollars as
 * BigInt, never floats, and only rounded to the cent for reading (`formatUsd`).
 */

import { formatUsd, type BilledOrg, type BillingSummary, type Plan, type Quotas, type Statement, type StatementLine, type Usd } from "./billing-api";

/** $1 in nano-dollars. */
const NANOS = 1_000_000_000n;

/** `"23.100000000"` → 23_100_000_000n, exactly. */
export function nanos(amount: Usd | null | undefined): bigint {
  if (!amount) return 0n;
  const neg = amount.startsWith("-");
  const [whole = "0", frac = ""] = (neg ? amount.slice(1) : amount).split(".");
  const n = BigInt(whole || "0") * NANOS + BigInt(frac.padEnd(9, "0").slice(0, 9) || "0");
  return neg ? -n : n;
}

/** 23_100_000_000n → `"23.100000000"`, as the API writes it. */
export function usdOf(n: bigint): Usd {
  const neg = n < 0n;
  const a = neg ? -n : n;
  return `${neg ? "-" : ""}${a / NANOS}.${(a % NANOS).toString().padStart(9, "0")}`;
}

/** For a meter or a ratio, where a float is fine (never for an amount shown). */
export const ratio = (part: bigint, whole: bigint) => (whole > 0n ? Number((part * 1_000_000n) / whole) / 1_000_000 : 0);

/** A month (`YYYY-MM`, UTC) as its first and next month's first instant. */
export function monthBounds(period: string): { start: number; end: number } {
  const [y, m] = period.split("-").map(Number);
  return { start: Date.UTC(y, m - 1, 1), end: Date.UTC(y, m, 1) };
}

/** `"2026-11"` → "November 2026". */
export function monthName(period: string, style: "long" | "short" = "long"): string {
  const { start } = monthBounds(period);
  return new Date(start).toLocaleDateString("en-US", { month: style, year: "numeric", timeZone: "UTC" });
}

/** The `n` months before `period`, newest first. */
export function monthsBefore(period: string, n: number): string[] {
  const [y, m] = period.split("-").map(Number);
  return Array.from({ length: n }, (_, i) => {
    const d = new Date(Date.UTC(y, m - 2 - i, 1));
    return `${d.getUTCFullYear()}-${String(d.getUTCMonth() + 1).padStart(2, "0")}`;
  });
}

/** Where this month stands and where it's heading at the rate so far. */
export interface MonthView {
  usage: bigint;
  included: bigint;
  /** What's left of the included usage (never below zero). */
  left: bigint;
  overage: bigint;
  /** The overage allowed past the included usage; `null`: no cap. */
  cap: bigint | null;
  /** How far through the month, 0–1. */
  through: number;
  /** Usage by the month's end at the rate so far, held at included + cap (where machines sleep). */
  projected: bigint;
  /** The rate so far would pass included + cap this month: `projected` is held there. */
  held: boolean;
  /** Overage by the month's end at that rate, held to the cap. */
  projectedOverage: bigint;
  /** When usage reaches included + cap at that rate, if it does this month. */
  capAt: number | null;
  /** The day the month ends (its last day). */
  ends: number;
}

export function monthView(s: Pick<BillingSummary, "period" | "usage_usd" | "included_usd" | "overage_usd" | "cap_usd">, now: number): MonthView {
  const { start, end } = monthBounds(s.period);
  const span = end - start;
  const gone = Math.min(span, Math.max(1, now - start));
  const usage = nanos(s.usage_usd);
  const included = nanos(s.included_usd);
  const cap = s.cap_usd == null ? null : nanos(s.cap_usd);
  const limit = cap == null ? null : included + cap;
  const rate = (usage * BigInt(span)) / BigInt(gone);
  const held = limit != null && rate > limit;
  const projected = held ? limit : rate;
  const projectedOverage = projected > included ? projected - included : 0n;
  let capAt: number | null = null;
  if (limit != null && usage > 0n) {
    // At the rate so far (usage per ms of the month gone), when usage meets the limit.
    const at = start + Number((limit * BigInt(gone)) / usage);
    if (at < end) capAt = Math.max(at, now);
  }
  return {
    usage,
    included,
    left: usage < included ? included - usage : 0n,
    overage: nanos(s.overage_usd),
    cap,
    through: gone / span,
    projected,
    held,
    projectedOverage,
    capAt,
    ends: end - 1,
  };
}

/** An org on a bill, as a person reads it: one they may not know of has no name. */
export const orgSaid = (o: Pick<BilledOrg, "account" | "name" | "display_name">) => o.display_name || o.name || (o.account ? "An organisation that's gone" : "Others");

/** roll's own account (plan `internal`): free, its usage shown and none of it charged. */
export const isInternal = (s: Pick<BillingSummary, "internal">) => s.internal != null;

/** The plan as a person reads it: "Internal · free" for roll's own, else the plan's name. */
export const planLabel = (s: Pick<BillingSummary, "internal" | "plan_name">) => (isInternal(s) ? `${s.plan_name} · free` : s.plan_name);

/** Why an account is roll's own, in a person's words. */
export const INTERNAL_WHY: Record<NonNullable<BillingSummary["internal"]>, string> = {
  roll: "roll's own organisation",
  admin: "an admin's own account",
  operator: "an organisation roll's operator made",
  marked: "marked roll's own by its operator",
};

/** The 7 days a past-due account keeps its plan (docs/billing.md, "Past due"). */
export const PAST_DUE_GRACE_MS = 7 * 24 * 3_600_000;

/** How long a past-due account has before it falls to free's limits: "4 days", "11 hours", or null once over. */
export function graceLeft(pastDueSince: number | null, now: number): string | null {
  if (pastDueSince == null) return null;
  const left = pastDueSince + PAST_DUE_GRACE_MS - now;
  if (left <= 0) return null;
  const hours = Math.ceil(left / 3_600_000);
  if (hours >= 48) return `${Math.floor(hours / 24)} days`;
  return hours === 1 ? "1 hour" : `${hours} hours`;
}

export interface SpendRow {
  key: string;
  product: string;
  /** The product's id of what was used; a product's total has its own name. */
  resource: string;
  /** What its costliest line says, for a resource. */
  description: string;
  amount: bigint;
}

/** Products and what they were spent on, each the dearest first. */
export function spendBy(lines: StatementLine[]): { products: SpendRow[]; resources: SpendRow[] } {
  const products = new Map<string, SpendRow>();
  const resources = new Map<string, SpendRow>();
  // A machine is said by the line that cost most, not by its free hours asleep.
  const most = new Map<string, bigint>();
  for (const l of lines) {
    const amount = nanos(l.amount_usd);
    const p = products.get(l.product) ?? { key: l.product, product: l.product, resource: l.product, description: l.product, amount: 0n };
    p.amount += amount;
    products.set(l.product, p);
    const key = `${l.product}/${l.resource}`;
    const r = resources.get(key) ?? { key, product: l.product, resource: l.resource, description: l.description.replace(/ \(late\)$/, ""), amount: 0n };
    r.amount += amount;
    if (amount > (most.get(key) ?? 0n)) {
      most.set(key, amount);
      r.description = l.description.replace(/ \(late\)$/, "");
    }
    resources.set(key, r);
  }
  const byAmount = (a: SpendRow, b: SpendRow) => (b.amount > a.amount ? 1 : b.amount < a.amount ? -1 : 0) || a.key.localeCompare(b.key);
  return { products: [...products.values()].sort(byAmount), resources: [...resources.values()].sort(byAmount) };
}

/**
 * What a line is of, by the name people gave it. A bill has the products' ids: a machine's name is
 * its sandbox's (`names`), a repository's is in its CI line's words, packages are billed by their
 * owner, and SQLite's and MySQL's databases all together. Null: only the id is known.
 */
export function nameOf(l: Pick<StatementLine, "product" | "resource" | "description">, names: ReadonlyMap<string, string>): string | null {
  const known = names.get(l.resource);
  if (known) return known;
  if (l.product === "ci") return l.resource ? l.description.replace(/^checks of /, "").replace(/ \(late\)$/, "") : "Free minutes";
  if (l.product === "packages") return l.resource;
  return l.resource === l.product ? "All databases" : null;
}

/** A statement line's quantity: hours to two places, anything else as given. */
export function quantity(l: Pick<StatementLine, "quantity" | "unit">): string {
  const n = l.unit === "hours" ? l.quantity.toFixed(2) : String(Math.round(l.quantity * 1000) / 1000);
  return `${n} ${l.unit}`;
}

/** Whether a month's statement has anything to show: settled, or lines in it. */
export const hasStatement = (s: Statement) => s.state === "settled" || s.lines.length > 0;

const csvCell = (v: string | number) => {
  const s = String(v);
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
};

/**
 * A statement as CSV, every amount exactly as the API gives it (nine places): its lines, then the
 * totals rows, so the file adds up the way the page does.
 */
export function statementCsv(s: Statement): string {
  const rows: (string | number)[][] = [["period", "organisation", "product", "resource", "description", "quantity", "unit", "amount_usd"]];
  const names = new Map((s.orgs ?? []).map((o) => [o.account, o.name ?? o.account ?? ""]));
  const of = (l: StatementLine) => (l.org ? (names.get(l.org) ?? l.org) : "");
  // What another org paid for is in none of the totals: its lines are left out.
  for (const l of s.lines) if (!l.paid) rows.push([s.period, of(l), l.product, l.resource, l.description, l.quantity, l.unit, l.amount_usd]);
  const total = (what: string, amount: Usd | null) => rows.push([s.period, "", "", "", what, "", "", amount ?? ""]);
  total("usage", s.usage_usd);
  total(`plan (${s.plan})`, s.price_usd);
  total("included usage applied", s.included_applied_usd);
  total("overage", s.overage_usd);
  total("overage due (whole cents)", s.overage_due_usd);
  total("total due", s.total_due_usd);
  return rows.map((r) => r.map(csvCell).join(",")).join("\r\n") + "\r\n";
}

/** `roll-<account>-<period>.csv`. */
export const csvName = (s: Pick<Statement, "account" | "period">) => `roll-${s.account}-${s.period}.csv`;

/** One row of the plans compared: a label and each plan's value as read. */
export interface PlanRow {
  label: string;
  values: string[];
}

const size = (s: { vcpus: number; memory_gb: number } | undefined) => (s ? `${s.vcpus} vCPU / ${s.memory_gb} GB` : "—");
const count = (n: number | undefined) => (n == null ? "Unlimited" : n.toLocaleString("en-US"));
/** The largest disk on roll's machines, whatever the plan; a machine's memory can hold it lower (64 GB, or 16 GB per GB past 4 GB). */
export const MAX_DISK_GB = 256;
const disk = (gb: number | undefined) => `${Math.min(gb ?? MAX_DISK_GB, MAX_DISK_GB)} GB`;
const memory = (gb: number | undefined) => (gb == null ? "Unlimited" : gb === 0 ? "—" : gb >= 1024 && gb % 1024 === 0 ? `${gb / 1024} TB` : `${gb} GB`);

/** What a plan's spend cap is by default, in words. */
export function capWords(p: Pick<Plan, "cap" | "price_usd">): string {
  if (p.cap === "included") return "Stops at included";
  if (p.cap === "none") return "None unless set";
  return formatUsd(usdOf(nanos(p.price_usd) * 2n));
}

/** What asleep or stopped machines keep for free: `40 GB of disk`. */
const asleepFree = (p: Pick<Plan, "asleep_free_gb">) => (p.asleep_free_gb > 0 ? `${count(p.asleep_free_gb)} GB of disk` : "—");

/** This month's CI against the plan's free minutes: `1,240 of 4,000`; what's past them is charged. */
export const ciMinutes = ({ ci }: Pick<BillingSummary, "ci">) => {
  const used = count(Math.round(ci.used_minutes));
  return ci.free_minutes > 0 ? `${used} of ${count(ci.free_minutes)}` : used;
};

/** Enterprise's terms are the operator's, per contract: shown as words, not its placeholder numbers. */
export const contract = (p: Pick<Plan, "id" | "checkout">) => p.id === "enterprise";

/** The plans side by side, in the order given (free, pro, team, scale, enterprise). */
export function planRows(plans: Plan[]): PlanRow[] {
  const q = (f: (q: Quotas) => string) => plans.map((p) => (contract(p) ? "Per contract" : f(p.quotas)));
  return [
    { label: "Price", values: plans.map((p) => (contract(p) ? "Talk to us" : `${formatUsd(p.price_usd)} / month`)) },
    { label: "Included usage", values: plans.map((p) => (contract(p) ? "Per contract" : formatUsd(p.included_usd))) },
    { label: "Free while asleep", values: plans.map((p) => (contract(p) ? "Per contract" : asleepFree(p))) },
    { label: "Free CI minutes", values: plans.map((p) => (contract(p) ? "Per contract" : `${count(p.ci.free_minutes)} / month`)) },
    { label: "CI at once", values: plans.map((p) => (contract(p) ? "Per contract" : p.ci.vcpus == null ? "Unlimited" : `${count(p.ci.vcpus)} vCPU`)) },
    { label: "Spend cap by default", values: plans.map((p) => (contract(p) ? "None unless set" : capWords(p))) },
    { label: "Affiliated organisations", values: plans.map((p) => (contract(p) ? "Per contract" : `Up to ${count(p.affiliated_orgs)}`)) },
    { label: "Machines awake", values: q((x) => count(x.awake)) },
    { label: "Machines", values: q((x) => count(x.machines)) },
    { label: "Creates", values: q((x) => (x.creates_per_minute == null ? "Unlimited" : `${x.creates_per_minute} / min · ${count(x.creates_per_day)} / day`)) },
    { label: "Largest shared", values: q((x) => size(x.max_shared)) },
    { label: "Largest VM", values: q((x) => (x.tiers && !x.tiers.includes("vm") ? "—" : size(x.max_vm))) },
    { label: "Largest disk", values: q((x) => disk(x.max_disk_gb)) },
    { label: "VM memory awake", values: q((x) => memory(x.vm_memory_gb)) },
    { label: "Idle machines sleep", values: q((x) => (x.idle_sleep_secs == null ? "When you say" : `After ${Math.round(x.idle_sleep_secs / 60)} min`)) },
  ];
}
