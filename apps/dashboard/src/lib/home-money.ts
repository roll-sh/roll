/**
 * What Home says of money, all of it from one set of figures, so whoever adds up the projects, the
 * products or the accounts gets the month's total. Every figure is cents before it's added.
 *
 * They come from `GET /v1/workspace/spend` (docs/workspace.md, "Spend"). A server without it has
 * them in two parts: each product's own month of what's in a project, and what billing counts, which
 * is the only part that's known by day.
 */
import { useCallback, useMemo } from "react";
import { billingApi } from "./billing-api";
import type { ContextBilling } from "./billing-summary";
import { EVERY_MS, ofEach, SPAN, sum } from "./home-numbers";
import { useKnown, type Heard } from "./known";
import type { Scope } from "./org-scope";
import { DAYS, monthIn } from "./spend-days";
import type { ResourceKind, SpendDays, WorkspaceProject } from "./workspace-api";
import { placedIn } from "./resource-key";
import { askedAlone, KIND_LABEL, KIND_PRODUCT, metered, monthEnds, monthOf, resourceKey } from "./workspace-resources";
import { loadSpend, loadWorkspace, type WorkspaceState } from "./workspace-store";

/** An account's days, `SPAN` of them in dollars, today the last. */
export interface Payer {
  account: string;
  label: string;
  days: number[];
  cents: number;
}
/** Cents, this month so far, unless it says days. */
export interface Money {
  month: number;
  /** What that comes to by the end of the month. Null while there's too little of any of it to go by. */
  ends: number | null;
  projects: ReadonlyMap<string, number>;
  /** What's in no project, and which products that is. */
  outside: { cents: number; products: string[] };
  /** The dearest first. */
  products: { product: string; cents: number }[];
  accounts: ReadonlyMap<string, number>;
  /** By day, the most first. Null where nothing is kept by day. */
  payers: Payer[] | null;
  /** The month by who pays, in `payers`' order. */
  split: { label: string; cents: number }[];
  /** Whose the sums are, in words, once somebody besides the viewer pays for some of it. */
  whose: string | null;
  /** The days are only of what billing counts: the projects' aren't in them. */
  partly: boolean;
  /** What's in the month and not in the days, by its product's name. */
  undated: string[];
  /** What's still on its way, and in none of the sums yet: its products, and the projects it's in. */
  late?: { products: string[]; projects: ReadonlySet<string> };
  /** What's missing in the sums, because it couldn't be read. */
  unread: string[];
  /** The projects some of that is in. */
  unsure: ReadonlySet<string>;
  /** And the products it's of. */
  blank: ReadonlySet<string>;
}
export interface Cell {
  account: string;
  project: string | null;
  product: string;
  cents: number;
}

export const inCents = (usd: number) => Math.round(usd * 100);
const today = () => Math.floor(Date.now() / 86_400_000);

const KIND = Object.fromEntries(Object.entries(KIND_PRODUCT).map(([kind, product]) => [product, kind])) as Record<string, ResourceKind | undefined>;
const KINDS = Object.keys(KIND_PRODUCT) as ResourceKind[];
/** The kind of resource a product makes; none for what isn't on a canvas. */
export const kindOfProduct = (product: string) => KIND[product];
export const productSaid = (product: string) => (KIND[product] ? KIND_LABEL[KIND[product]] : ({ machines: "Agents' computers", packages: "Packages" }[product] ?? product));

function added(cells: readonly Cell[]) {
  const [projects, products, accounts] = [new Map<string, number>(), new Map<string, number>(), new Map<string, number>()];
  const outside = { cents: 0, products: new Set<string>() };
  const add = (to: Map<string, number>, key: string, cents: number) => to.set(key, (to.get(key) ?? 0) + cents);
  for (const { account, project, product, cents } of cells) {
    if (!cents) continue;
    add(products, product, cents);
    add(accounts, account, cents);
    if (project) add(projects, project, cents);
    else {
      outside.cents += cents;
      outside.products.add(product);
    }
  }
  return {
    month: sum([...products.values()]),
    projects,
    accounts,
    outside: { cents: outside.cents, products: [...outside.products] },
    products: [...products].map(([product, cents]) => ({ product, cents })).sort((a, b) => b.cents - a.cents),
  };
}

const paid = (payers: Payer[]) => payers.filter((p) => p.cents > 0).sort((a, b) => b.cents - a.cents);

type Label = (account: string) => string;
const OTHERS = "Others";
/** Who pays for the month, and whether that has to be said: an org's own view is of the org alone. */
function whoPays(accounts: ReadonlyMap<string, number>, payers: Payer[] | null, scope: Scope, label: Label): Pick<Money, "split" | "whose"> {
  const by = new Map<string, number>();
  for (const [account, cents] of accounts) by.set(label(account), (by.get(label(account)) ?? 0) + cents);
  const order = [...new Set([...(payers ?? []).map((p) => p.label), ...by.keys()])];
  const split = order.flatMap((label) => (by.get(label) ? [{ label, cents: by.get(label)! }] : []));
  // Without a name for anybody (an open daemon) there's nothing to tell apart.
  const [teams, others] = [order.some((l) => l !== "You" && l !== OTHERS), order.length > 1 && order.includes(OTHERS)];
  return { split, whose: scope !== "personal" || !(teams || others) ? null : teams ? (others ? "you, your teams and others" : "you and your teams") : "you and others" };
}

type Months = Pick<WorkspaceState, "spend" | "forecast" | "inventory" | "off" | "refused">;
/** Whether anything in them has a bill of its own. */
export const billable = (projects: readonly WorkspaceProject[]) => projects.some((p) => p.resources.some((r) => metered(r.kind)));
/**
 * Whether the days can have costs in them, before they're here: a plan counted something, or what's in a
 * project has a bill, which no plan counts yet. Without the one answer (`days` null) only a plan's are known by day.
 */
export const mayHaveCost = (days: SpendDays | null | undefined, projects: readonly WorkspaceProject[], billing: ContextBilling) =>
  billing.status !== "ready" || !!inCents(Number(billing.summary.usage_usd)) || (days !== null && billable(projects));
type Placed = { kind: ResourceKind; ref: string };
/** Whether what it costs is asked for here. */
const costs = (ws: Months, r: Placed) => metered(r.kind) && !ws.off?.has(r.kind) && !ws.refused?.has(r.kind);
/** Whether its month is on its way still. */
const coming = (ws: Months, r: Placed) => costs(ws, r) && !ws.spend.has(resourceKey(r));
const plus = (a: number | null, b: number | null) => (a === null || b === null ? null : a + b);
/** What's in these projects, by what its own page says of the month: of all kinds, or only of some. */
function ownMonths(ws: Months, projects: readonly WorkspaceProject[], of: (kind: ResourceKind) => boolean = () => true) {
  const cells: Cell[] = [];
  const unread: string[] = [];
  const unsure = new Set<string>();
  const blank = new Set<string>();
  const now = monthOf(new Date());
  let ends: number | null = 0;
  for (const p of projects)
    for (const r of p.resources) {
      if (!of(r.kind)) continue;
      const usd = ws.spend.get(resourceKey(r));
      // Nothing is missing of what has no bill, or whose product is off here.
      if (ws.off?.has(r.kind) || (usd === undefined && !metered(r.kind))) continue;
      if (usd != null) {
        cells.push({ account: p.owner ?? "", project: p.id, product: KIND_PRODUCT[r.kind], cents: inCents(usd) });
        ends = plus(ends, monthEnds(usd, now, ws.inventory.get(resourceKey(r))?.capped ? usd : (ws.forecast?.get(resourceKey(r)) ?? null)));
      } else {
        unread.push(ws.inventory.get(resourceKey(r))?.name ?? KIND_LABEL[r.kind]);
        unsure.add(p.id);
        blank.add(KIND_PRODUCT[r.kind]);
      }
    }
  return { cells, unread: [...new Set(unread)], unsure, blank, ends };
}

/** What the month will be of, as far as the projects say it: its products, who pays, and what it's without. */
export interface Expected {
  products: string[];
  whose: string | null;
  split: string[];
  /** The products of what's in no project. */
  outside: string[];
  unread: string[];
}
/** That, before anything of what it costs is known. `computers`: the account whose agents' computers cost something. */
export function expected(ws: Months, projects: readonly WorkspaceProject[], scope: Scope, label: Label, computers?: string | null): Expected {
  const all = projects.flatMap((p) => p.resources.map((r) => ({ p, r })));
  // Each as if it cost a cent: who they are is all that's said of them.
  const sums = added([...all.flatMap(({ p, r }) => (costs(ws, r) ? [{ account: p.owner ?? "", project: p.id, product: KIND_PRODUCT[r.kind], cents: 1 }] : [])), ...(computers ? [{ account: computers, project: null, product: "machines", cents: 1 }] : [])]);
  const { split, whose } = whoPays(sums.accounts, null, scope, label);
  return { products: sums.products.map((p) => p.product), whose, split: split.map((s) => s.label), outside: sums.outside.products, unread: [...new Set(all.flatMap(({ r }) => (metered(r.kind) && ws.refused?.has(r.kind) ? [KIND_LABEL[r.kind]] : [])))] };
}

/** From the one answer: this month's part of its days, and the last 30 of them. `own`: what it's without for now. */
export function moneyByDay(spend: SpendDays, scope: Scope, label: Label, own?: ReturnType<typeof ownMonths>, off?: ReadonlySet<ResourceKind>): Money {
  const rows = spend.rows.filter((r) => scope === "personal" || r.account === scope);
  const from = monthIn(spend);
  // By what each is called: everybody whose name isn't known is one line, "Others".
  const by = new Map<string, { account: string; days: number[] }>();
  for (const { account, usd } of rows) {
    const was = by.get(label(account)) ?? { account, days: Array<number>(SPAN).fill(0) };
    by.set(label(account), { ...was, days: was.days.map((had, i) => had + (usd[DAYS - SPAN + i] ?? 0)) });
  }
  const cells = rows.map(({ account, project, product, usd }) => ({ account, project, product, cents: inCents(sum(usd.slice(from))) }));
  const all = added([...cells, ...(own?.cells ?? [])]);
  const ends = plus(monthEnds(added(cells).month, monthOf(new Date((spend.start + DAYS - 1) * 86_400_000))), own ? own.ends && own.ends * 100 : 0);
  const alone = askedAlone(spend);
  // What nobody is billed for isn't missing, nor a product that's off here.
  const unread = spend.unread.filter((p) => !KIND[p] || (metered(KIND[p]) && !off?.has(KIND[p]) && !(own && alone(KIND[p]))));
  const payers = paid([...by].map(([label, { account, days }]) => ({ account, label, days, cents: inCents(sum(days)) })));
  return {
    ...all,
    ends: ends && Math.round(ends),
    payers,
    ...whoPays(all.accounts, payers, scope, label),
    partly: false,
    undated: [...new Set(own?.cells.flatMap((c) => (c.cents ? [productSaid(c.product)] : [])))],
    unread: [...unread.map(productSaid), ...(own?.unread ?? [])],
    unsure: own?.unsure ?? new Set(),
    blank: new Set([...unread, ...(own?.blank ?? [])]),
  };
}

/** What billing has of one account. */
export interface Billed {
  account: string;
  label: string;
  days: number[];
  month: number;
}
const COMPUTERS = "agents' computers";
type Bills = readonly (Billed | string)[] | null | "lost";
const known = (billed: Bills) => (billed && billed !== "lost" ? billed.filter((b) => typeof b !== "string") : null);
/** What the chart shows. */
export type ByDay = Pick<Money, "payers" | "whose" | "partly" | "undated">;
/** All there is by day on a server without the one answer: what billing counts. It's known before what each product says of its month is. */
export function billedByDay(billed: Bills, scope: Scope, label: Label): ByDay {
  const all = known(billed);
  const payers = all && paid(all.map(({ account, label, days }) => ({ account, label, days, cents: inCents(sum(days)) })));
  return { payers, whose: whoPays(new Map(payers?.map((p) => [p.account, p.cents])), payers, scope, label).whose, partly: true, undated: [] };
}
/** From its two parts, on a server without the one answer. `billed`: null where billing is off, `lost` when none of it could be read; one account that couldn't be is only its name. */
export function moneyInParts(ws: Months, projects: readonly WorkspaceProject[], billed: Bills, scope: Scope, label: Label): Money {
  const waits = projects.flatMap((p) => p.resources.flatMap((r) => (coming(ws, r) ? [{ project: p.id, product: KIND_PRODUCT[r.kind], key: resourceKey(r) }] : [])));
  const late = new Set(waits.map((w) => w.key));
  const { cells, unread, unsure, blank, ends: end } = ownMonths(ws, late.size ? projects.map((p) => ({ ...p, resources: p.resources.filter((r) => !late.has(resourceKey(r))) })) : projects);
  let ends = end;
  const all = billed === "lost" ? null : billed;
  if (billed === "lost") unread.push(COMPUTERS);
  for (const b of known(billed) ?? []) {
    cells.push({ account: b.account, project: null, product: "machines", cents: inCents(b.month) });
    // Billing says what was used, not where the month ends.
    if (b.month) ends = null;
  }
  for (const b of all ?? []) if (typeof b === "string") unread.push(b === "You" ? `your ${COMPUTERS}` : `${b}'s ${COMPUTERS}`);
  const sums = added(cells);
  const byDay = billedByDay(billed, scope, label);
  return {
    ...sums,
    ends: ends === null ? null : inCents(ends),
    ...byDay,
    ...whoPays(sums.accounts, byDay.payers, scope, label),
    late: waits.length ? { products: [...new Set<string>(waits.map((w) => w.product))], projects: new Set(waits.map((w) => w.project)) } : undefined,
    unread,
    unsure,
    blank,
  };
}

/** Whether something's month is still on its way, of what isn't in the one answer. */
const reading = (ws: WorkspaceState, projects: readonly WorkspaceProject[]) => projects.some((p) => p.resources.some((r) => askedAlone(ws.days ?? null)(r.kind) && coming(ws, r)));

/** What a figure is without: what couldn't be read, then what only the people who run this roll see for now (`closed`). */
export function without(unread: readonly string[], closed?: ReadonlySet<ResourceKind>) {
  const theirs = new Set([...(closed ?? [])].map((k) => KIND_LABEL[k]));
  return [false, true].map((is) => unread.filter((name) => theirs.has(name) === is));
}

/** One project's part of the month, as Home says it. Undefined until all of it is known, `lost` when it couldn't be read. `unread` isn't in it. */
export function moneyOf(ws: WorkspaceState, project: WorkspaceProject): { cents: number; ends: number | null; unread: string[] } | "lost" | undefined {
  if (ws.days) {
    if (ws.status !== "ready" || reading(ws, [project])) return undefined;
    const inIt = new Set<string>(project.resources.map((r) => KIND_PRODUCT[r.kind]));
    const of = { ...ws.days, rows: ws.days.rows.filter((r) => r.project === project.id), unread: ws.days.unread.filter((product) => inIt.has(product)) };
    const { month, ends, unread } = moneyByDay(of, "personal", (account) => account, ownMonths(ws, [project], askedAlone(of)), ws.off);
    return { cents: month, ends, unread };
  }
  if (ws.days === undefined) return ws.daysFailed ? "lost" : undefined;
  if (ws.status !== "ready" || reading(ws, [project])) return undefined;
  const { month, ends, unread } = moneyInParts(ws, [project], null, "personal", (account) => account);
  return { cents: month, ends, unread };
}

type Of = {
  ws: WorkspaceState;
  /** Every project the page lists. */
  projects: WorkspaceProject[];
  scope: Scope;
  /** The viewer's own account, and each org's name by its id. */
  account: string | null;
  orgs: readonly { id: string; name: string }[];
  /** Whose billing counts here, and which of them is the viewer. */
  owners: readonly string[];
  me: string | null;
  billing: ContextBilling;
};
/** Null when there's nothing to say of money here at all. `expects`: what stands there until it's known. `byDay`: the chart's, which can be here before the rest. `lost`: it couldn't be read. */
export function useMoney({ ws, projects, scope, account, orgs, owners, me, billing }: Of): Pick<Heard<Money | null>, "value" | "at" | "again"> & { byDay: ByDay | null | undefined; lost: boolean; expects: Expected } {
  const { days } = ws;
  // Not after billing has said that it's on: where it's off, this says so too.
  const on = days === null && !(billing.status === "none" && billing.why === "off");
  const parts = useKnown<(Billed | string)[] | null>(owners.length && on ? `home/billed ${owners.join()}|${me ?? ""}` : null, {
    every: EVERY_MS,
    read: async () => {
      const read = await ofEach(owners, async (o) => {
        const whose = o === me ? "me" : { org: o };
        const [days, summary] = await Promise.all([billingApi.days(whose), billingApi.summary(whose)]);
        const last = today();
        return { account: days.account, label: o === me ? "You" : o, days: Array.from({ length: SPAN }, (_, i) => Number(days.usd[last - SPAN + 1 + i - days.start] ?? 0)), month: Number(summary.usage_usd) };
      });
      return read && read.map((b, i) => b ?? (owners[i] === me ? "You" : owners[i]));
    },
  });
  const failed = !!parts.error && parts.value === undefined;
  const billed: Bills | undefined = failed ? "lost" : !on ? null : parts.value;
  const label = useCallback<Label>((a) => (a === account ? "You" : (orgs.find((o) => o.id === a)?.name ?? OTHERS)), [account, orgs]);
  const value = useMemo(() => {
    if (days) {
      if (ws.status !== "ready" || reading(ws, projects)) return undefined;
      const [alone, placed] = [askedAlone(days), placedIn(ws.projects)];
      const own = ownMonths(ws, projects, alone);
      // What's in no project has no card to ask for.
      const loose = new Set(scope === "personal" ? [...ws.inventory.values()].flatMap((v) => (alone(v.kind) && !v.parent && !placed.has(resourceKey(v)) ? [KIND_LABEL[v.kind]] : [])) : []);
      return moneyByDay(days, scope, label, { ...own, unread: loose.size ? [...own.unread, `${[...loose].join(" and ")} outside your projects`] : own.unread }, ws.off);
    }
    if (days === undefined || ws.status !== "ready" || billed === undefined) return undefined;
    return moneyInParts(ws, projects, billed, scope, label);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `projects` is made anew each time from `ws.projects` and the scope
  }, [days, scope, label, ws, billed]);
  const byDay = useMemo(() => {
    if (days === null) return billed !== undefined && owners.length > 0 ? billedByDay(billed, scope, label) : undefined;
    // With nothing left to ask a product for, the days are all there is to it.
    return days && !KINDS.some(askedAlone(days)) ? moneyByDay(days, scope, label) : value;
  }, [days, value, billed, owners.length, scope, label]);
  // Without the projects nobody asks what they cost.
  const stuck = ws.status === "error" && days !== null && byDay === undefined;
  // What a plan counts is the agents' computers alone, on a server without the one answer.
  const computers = days === null && billing.status === "ready" && inCents(Number(billing.summary.usage_usd)) ? billing.summary.account : null;
  // eslint-disable-next-line react-hooks/exhaustive-deps -- as for `value`
  const expects = useMemo(() => expected(ws, projects, scope, label, computers), [ws, scope, label, computers]);
  return {
    expects,
    value: value && (value.month || value.payers?.length || value.unread.length || value.late) ? value : value && null,
    byDay,
    at: days ? (days.start + DAYS) * 86_400_000 : parts.at,
    again: () => (stuck ? loadWorkspace() : failed ? parts.again() : loadSpend(true)),
    lost: failed || stuck || (days === undefined && !!ws.daysFailed),
  };
}
