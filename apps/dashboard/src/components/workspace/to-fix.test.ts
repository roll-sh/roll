// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { waitingOf } from "@/lib/home-waiting";
import type { OpenAlert } from "@/lib/apps-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { ResourceView } from "@/lib/workspace-resources";
import type { ProjectFindings } from "@roll/secrets/types";
import { toDoNow } from "../resource/secrets/syncs";
import { allHeard, fixPills, remember, secretsOf, tellCards, tellSecrets, toFix } from "./to-fix";

// Who looks is only asked by the hook, which isn't under test here.
vi.mock("@/lib/viewer", () => ({ useViewer: () => ({ status: "anonymous" }), isViewerAdmin: () => false }));

const view = (kind: string, name: string, over: Partial<ResourceView> = {}) => ({ kind, ref: name, name, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [], facts: [], ...over }) as unknown as ResourceView;
const alert = (service: string, id: string, about: string, acked?: object) => ({ id, service, about, kind: "alert.errors", environment: "production", opened_at: 1, acked: acked ?? null }) as unknown as OpenAlert;

/** The header said "2", the sidebar "1 alert" and Home neither, of the same project. */
it("counts each broken card once, whoever says it's broken", () => {
  const views = [view("service", "web"), view("service", "api", { state: "failed", stateLabel: "Crashed" }), view("service", "mail"), view("queue", "receipts"), view("stream", "orders"), view("redis", "cache")];
  const shop = { id: "prj_shop", name: "shop", resources: [...views, { kind: "postgres", ref: "gone" }] } as unknown as WorkspaceProject;
  const ws = { inventory: new Map(views.map((v) => [`${v.kind}:${v.ref}`, v])), refused: new Set(["postgres"]), unread: new Set(), off: new Set() } as unknown as Parameters<typeof toFix>[1];
  const waits = waitingOf([alert("api", "alr_1", "api: errors at 12%"), alert("web", "alr_2", "web in production: p95 at 2.1 s"), alert("mail", "alr_3", "mail: errors at 2%", { by: "iris", at: 2 })], []);
  const looks = new Map<string, unknown>([["queue:receipts", { says: "Nobody reads receipt.pdf", tone: "bad" }], ["stream:orders", "lost"]]) as unknown as Parameters<typeof toFix>[3];

  // The app that's down and alerts too is one; somebody has mail's; nobody could check orders; who may not see the database isn't told it's gone.
  const fixes = toFix(shop, ws, waits, looks, { n: 3, all: true });
  expect(fixes.map((f) => `${f.name}: ${f.says}`)).toEqual(["api: Crashed", "web: p95 at 2.1 s", "receipts: Nobody reads receipt.pdf", "Secrets: 3 to fix"]);
  expect(fixPills(shop, { list: fixes, counted: true })).toMatchObject([{ n: 4, text: "4 to fix in shop", href: "/dashboard/projects/prj_shop" }]);
  expect(fixPills(shop, { list: fixes, counted: false })).toMatchObject([{ n: 1, more: true, text: "shop needs fixing" }]);
  expect(fixPills(shop, { list: [fixes[1]], counted: true })).toMatchObject([{ n: 1, text: "web in shop: p95 at 2.1 s", href: "/dashboard/projects/prj_shop?team=web/alr_2" }]);
  expect(fixPills(shop, { list: [], counted: true })).toEqual([]);
});

/** Shop said "none" on Home, 1 on a card's page and 3 on its canvas: what the canvas heard goes with the person until something newer is heard. */
it("keeps what a canvas heard, for that person alone", () => {
  const store = new Map<string, string>();
  vi.stubGlobal("localStorage", { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => store.set(k, v) });
  const views = [view("queue", "receipts"), view("stream", "orders")];
  const shop = { id: "prj_shop", name: "shop", resources: views } as unknown as WorkspaceProject;
  const ws = { inventory: new Map(views.map((v) => [`${v.kind}:${v.ref}`, v])) } as unknown as Parameters<typeof toFix>[1];
  const looks = (says: [string, unknown][]) => new Map(says) as unknown as Parameters<typeof tellCards>[0];
  const waits = waitingOf([], []);
  const none = { n: 0, all: false };
  const kept = () => JSON.parse(store.get("roll.to-fix") ?? "{}") as { who?: string; cards: string[]; secrets: [string, object][] };

  remember("usr_1");
  tellCards(looks([["queue:receipts", { says: "Nobody reads receipt.pdf", tone: "bad" }], ["stream:orders", { says: "Ready", tone: "good" }]]));
  tellSecrets("prj_shop", 7, 4, 100);
  // Which card, never what's wrong with it.
  expect(kept()).toEqual({ who: "usr_1", cards: ["queue:receipts"], heard: [["queue:receipts", expect.any(Number)], ["stream:orders", expect.any(Number)]], secrets: [["prj_shop", { n: 7, syncs: 4, at: 100 }]] });
  expect(toFix(shop, ws, waits, looks([]), none, new Set(kept().cards)).map((f) => `${f.name}: ${f.says}`)).toEqual(["receipts: Needs a look"]);
  // Nobody could ask it this time: that's nothing newer. Heard to be fine, it is.
  tellCards(looks([["queue:receipts", "lost"]]));
  expect(kept().cards).toEqual(["queue:receipts"]);
  expect(toFix(shop, ws, waits, looks([["queue:receipts", { says: "Running", tone: "good" }]]), none, new Set(kept().cards))).toEqual([]);
  // Somebody else in this browser starts with nothing.
  remember("usr_2");
  expect(kept()).toEqual({ who: "usr_2", cards: [], heard: [], secrets: [] });
});

/** Shop said "1 to fix" until its canvas was opened, and "4 to fix" from then on. */
it("has no number before every card and the secrets were asked", () => {
  const views = [view("queue", "receipts"), view("stream", "orders", { state: "failed" }), view("redis", "cache")];
  const shop = { id: "prj_shop", name: "shop", resources: views } as unknown as WorkspaceProject;
  const ws = { inventory: new Map(views.map((v) => [`${v.kind}:${v.ref}`, v])) } as unknown as Parameters<typeof allHeard>[1];
  const now = Date.now();
  const canvas = (at: number) => new Map([["prj_shop", { n: 0, syncs: 0, at }]]);
  const none = { n: 0, all: false };
  expect(allHeard(shop, ws, { heard: new Map(), secrets: canvas(now) }, none)).toBe(false);
  expect(allHeard(shop, ws, { heard: new Map([["queue:receipts", now]]), secrets: new Map() }, none)).toBe(false);
  expect(allHeard(shop, ws, { heard: new Map([["queue:receipts", now]]), secrets: canvas(now) }, none)).toBe(true);
  // Secrets that need fixing are one card, however many there are.
  expect(allHeard(shop, ws, { heard: new Map([["queue:receipts", now]]), secrets: new Map() }, { n: 2, all: false })).toBe(true);
  // What this browser kept from yesterday is no number any more.
  expect(allHeard(shop, ws, { heard: new Map([["queue:receipts", now - 86_400_000]]), secrets: canvas(now) }, none)).toBe(false);
});

it("counts a project's secrets by whichever was heard last", () => {
  const at = (when: number, issues: string[]) => ({ at: when, value: [{ project: "prj_shop", project_name: "shop", findings: issues.map((key) => ({ issue: "leaked", level: "critical", environment: "production", path: "/", key, detail: "" })) }] as unknown as ProjectFindings[] });
  const canvas = { n: 3, syncs: 1, at: 100 };
  const of = (...[canvas, found, count]: [Parameters<typeof secretsOf>[1], Parameters<typeof secretsOf>[2], (typeof toDoNow)?]) => secretsOf("prj_shop", canvas, found, count, 300);
  expect(of(canvas, at(50, ["OLD"]), toDoNow)).toEqual({ n: 3, all: true });
  // One was put right since. The sync that fails is only known to the canvas, so it stays.
  expect(of(canvas, at(200, ["STRIPE_KEY"]), toDoNow)).toEqual({ n: 2, all: true });
  expect(of(canvas, { at: 200, value: [] })).toEqual({ n: 1, all: true });
  expect(of(canvas, { at: 0 })).toEqual({ n: 3, all: true });
  // Home said 3 of a project whose Secrets page said 7: the list knows no failing sync, and a canvas read long ago may know too few.
  expect(of(undefined, at(200, ["STRIPE_KEY"]), toDoNow)).toEqual({ n: 1, all: false });
  expect(secretsOf("prj_shop", canvas, at(200, ["STRIPE_KEY"]), toDoNow, 3_600_000).all).toBe(false);
  const shop = { id: "prj_shop", name: "shop", resources: [] } as unknown as WorkspaceProject;
  const pill = (secrets: Parameters<typeof toFix>[4]) => fixPills(shop, { list: toFix(shop, { inventory: new Map() } as unknown as Parameters<typeof toFix>[1], waitingOf([], []), new Map(), secrets), counted: true })[0].text;
  expect(pill({ n: 3, all: false })).toBe("Secrets in shop needs fixing");
  expect(pill({ n: 7, all: true })).toBe("Secrets in shop: 7 to fix");
});
