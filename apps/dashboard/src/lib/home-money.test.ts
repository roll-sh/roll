import { expect, test } from "vitest";
import type { ContextBilling } from "./billing-summary";
import { billedByDay, expected, mayHaveCost, moneyByDay, moneyInParts, moneyOf, type Billed } from "./home-money";
import { SPAN, sum } from "./home-numbers";
import type { SpendDays, WorkspaceProject } from "./workspace-api";
import type { ResourceView } from "./workspace-resources";
import type { WorkspaceState } from "./workspace-store";

/** 24 December 2026, and the 31 days that end with it. */
const day = Date.UTC(2026, 11, 24) / 86_400_000;
const start = day - 30;
const every = (usd: number) => Array<number>(31).fill(usd);
const label = (a: string) => (a === "usr_a" ? "You" : a);
const spend: SpendDays = {
  start,
  rows: [
    { account: "usr_a", project: "prj_shop", product: "postgres", ref: "a", usd: every(0.104) },
    { account: "usr_a", project: "prj_shop", product: "apps", ref: "b", usd: every(0.333) },
    { account: "usr_a", project: "prj_blog", product: "apps", ref: "b", usd: every(0.017) },
    { account: "org_b", project: null, product: "machines", ref: null, usd: every(1.239) },
  ],
  unread: ["nosql"],
};
const add = (of: Iterable<number>) => sum([...of]);

test("Home's projects, products and accounts each add up to the month's total, to the cent", () => {
  const m = moneyByDay(spend, "personal", label);
  // The 1st to the 24th: 2.50 + 7.99 + 0.41 + 29.74.
  expect(m.month).toBe(4064);
  expect(add(m.projects.values()) + m.outside.cents).toBe(m.month);
  expect(add(m.products.map((p) => p.cents))).toBe(m.month);
  expect(add(m.accounts.values())).toBe(m.month);
  expect(m.projects.get("prj_shop")).toBe(1049);
  expect(m.outside).toEqual({ cents: 2974, products: ["machines"] });
  expect(m.unread).toEqual(["NoSQL"]);
});

test("the chart keeps its place for costs that no plan has counted yet", () => {
  const plan = (usd: string) => ({ status: "ready", summary: { usage_usd: usd } }) as ContextBilling;
  const has = (...kinds: string[]) => [{ id: "prj_shop", resources: kinds.map((kind) => ({ kind, ref: "a" })) }] as unknown as WorkspaceProject[];
  // Only databases: their plan has counted nothing, and what they cost is on its way.
  expect(mayHaveCost(undefined, has("postgres"), plan("0"))).toBe(true);
  expect(mayHaveCost(undefined, has("repo"), plan("0"))).toBe(false);
  // A server that says only what plans count by day.
  expect(mayHaveCost(null, has("postgres"), plan("0"))).toBe(false);
  expect(mayHaveCost(null, has("postgres"), plan("0.5"))).toBe(true);
});

test("the chart and the month say whose they are, split the same way, and only where that has to be said", () => {
  const m = moneyByDay(spend, "personal", label);
  expect([m.whose, m.split]).toEqual(["you and your teams", [{ label: "org_b", cents: 2974 }, { label: "You", cents: 1090 }]]);
  expect(add(m.split.map((s) => s.cents))).toBe(m.month);
  expect(m.split.map((s) => s.label)).toEqual(m.payers!.map((p) => p.label));
  const only = (account: string, scope: "personal" | "org_b" = "personal", name = label) => moneyByDay({ ...spend, rows: spend.rows.filter((r) => r.account === account) }, scope, name).whose;
  expect([only("usr_a"), only("org_b"), only("org_b", "org_b"), only("usr_a", "personal", () => "Others")]).toEqual([null, "you and your teams", null, null]);
  expect(moneyByDay(spend, "personal", (a) => (a === "usr_a" ? "You" : "Others")).whose).toBe("you and others");
});

test("the chart's 30 days are by who pays, and an organisation's Home has only its own", () => {
  const m = moneyByDay(spend, "personal", label);
  expect(m.payers!.map((p) => [p.label, p.days.length, p.cents])).toEqual([
    ["org_b", SPAN, 3717],
    ["You", SPAN, 1362],
  ]);
  const org = moneyByDay(spend, "org_b", label);
  expect([org.month, org.projects.size, org.payers!.length]).toEqual([2974, 0, 1]);
});

test("a project's settings say what Home does, and what of it couldn't be read", () => {
  const shop = { id: "prj_shop", name: "shop", resources: [{ kind: "postgres", ref: "a" }, { kind: "nosql", ref: "n" }] } as unknown as WorkspaceProject;
  const ws = (more: Partial<WorkspaceState>) => ({ status: "ready", spend: new Map(), inventory: new Map(), ...more }) as WorkspaceState;
  expect(moneyOf(ws({ days: spend }), shop)).toEqual({ cents: 1049, ends: 1355, unread: ["NoSQL"] });
  // The one answer can be without Postgres for now: then it's what its own page says, once that's here.
  const without = { days: { ...spend, rows: spend.rows.slice(1), unread: ["postgres", "nosql", "queues"] } };
  expect(moneyOf(ws(without), shop)).toBeUndefined();
  expect(moneyOf(ws({ ...without, spend: new Map([["postgres:a", 1.5]]), forecast: new Map([["postgres:a", 2]]) }), shop)).toEqual({ cents: 799 + 150, ends: 1032 + 200, unread: ["NoSQL"] });
  // A server without the one answer: nothing until everything in it was read.
  expect(moneyOf(ws({ days: null, spend: new Map([["postgres:a", 1.5]]) }), shop)).toBeUndefined();
  const read = { days: null, spend: new Map<string, number | null>([["postgres:a", 1.5], ["nosql:n", null]]) };
  expect(moneyOf(ws({ ...read, forecast: new Map([["postgres:a", 9.25]]) }), shop)).toEqual({ cents: 150, ends: 925, unread: ["NoSQL"] });
  // Nor does it guess the month's end, or leave out in silence what this person may not read.
  expect(moneyOf(ws({ days: null, refused: new Set(["nosql"]), spend: new Map([["postgres:a", 1.5]]) }), shop)).toEqual({ cents: 150, ends: null, unread: ["NoSQL"] });
  // Nothing is missing of a product that's off here.
  expect(moneyOf(ws({ days: null, off: new Set(["nosql"]), spend: new Map([["postgres:a", 1.5]]) }), shop)).toMatchObject({ cents: 150, unread: [] });
  // Stopped by its limit: it ends at what it has cost.
  const web = { id: "prj_shop", resources: [{ kind: "service", ref: "w" }] } as unknown as WorkspaceProject;
  const stopped = { days: null, spend: new Map([["service:w", 11.82]]), forecast: new Map([["service:w", 15.27]]), inventory: new Map([["service:w", { capped: true } as ResourceView]]) };
  expect(moneyOf(ws(stopped), web)).toMatchObject({ cents: 1182, ends: 1182 });
  // Made today: too early to say where the month ends.
  expect(moneyOf(ws({ ...read, forecast: new Map([["postgres:a", null]]) }), shop)).toMatchObject({ cents: 150, ends: null });
  expect(moneyOf(ws({ daysFailed: true }), shop)).toBe("lost");
});

test("a month of 31 days still has its first day on its last", () => {
  const last = Date.UTC(2026, 11, 31) / 86_400_000;
  expect(moneyByDay({ start: last - 30, rows: [{ account: "usr_a", project: null, product: "machines", ref: null, usd: [5, ...Array<number>(30).fill(0)] }], unread: [] }, "personal", label).month).toBe(500);
});

test("on a server without days for everything, the projects' months and what billing counts still add up", () => {
  const project = (id: string, refs: string[]) => ({ id, name: id, owner: "usr_a", resources: refs.map((ref) => ({ kind: "postgres", ref })) }) as unknown as WorkspaceProject;
  const ws = {
    spend: new Map<string, number | null>([["postgres:a", 1.006], ["postgres:b", 2.004], ["postgres:c", null]]),
    inventory: new Map([["postgres:c", { name: "crm" } as ResourceView]]),
  };
  const mine: Billed = { account: "usr_a", label: "You", days: [...Array<number>(SPAN - 1).fill(0), 3], month: 3 };
  const m = moneyInParts(ws, [project("shop", ["a", "b"]), project("sales", ["c"])], [mine, "acme"], "personal", label);
  expect(m.month).toBe(101 + 200 + 300);
  expect(add(m.projects.values()) + m.outside.cents).toBe(m.month);
  expect(m.partly).toBe(true);
  expect([m.unread, [...m.unsure]]).toEqual([["crm", "acme's agents' computers"], ["sales"]]);
  // What's still on its way is in no sum, and the chart doesn't wait for it.
  const soon = moneyInParts({ ...ws, spend: new Map([["postgres:a", 1]]) }, [project("shop", ["a"]), project("sales", ["b"])], [mine], "personal", label);
  expect([soon.month, soon.unread, soon.late]).toEqual([400, [], { products: ["postgres"], projects: new Set(["sales"]) }]);
  expect(billedByDay([mine], "personal", label).payers).toMatchObject([{ label: "You", cents: 300 }]);
  // Billing off: no days, and the rest as it was.
  expect(moneyInParts(ws, [project("shop", ["a"])], null, "personal", label)).toMatchObject({ month: 101, payers: null });
});

test("what stands on Home until the costs are known is what the projects say: what has a bill, who pays, and what this person isn't told", () => {
  const p = (owner: string, ...kinds: string[]) => ({ id: owner, owner, resources: kinds.map((kind) => ({ kind, ref: kind })) }) as unknown as WorkspaceProject;
  const ws = { off: new Set(["search"]), refused: new Set(["bucket"]), spend: new Map(), inventory: new Map() } as unknown as WorkspaceState;
  const named = (a: string) => (a === "usr_a" ? "You" : "acme");
  expect(expected(ws, [p("usr_a", "postgres", "repo", "search"), p("org_b", "postgres", "bucket")], "personal", named)).toEqual({ products: ["postgres"], whose: "you and your teams", split: ["You", "acme"], outside: [], unread: ["Bucket"] });
  expect(expected(ws, [p("usr_a", "repo")], "personal", named, "usr_a")).toEqual({ products: ["machines"], whose: null, split: ["You"], outside: ["machines"], unread: [] });
});
