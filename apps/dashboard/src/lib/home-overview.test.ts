import { describe, expect, it } from "vitest";
import { changePills, firstOf, fleet, headline, mapBox, nextSteps, tally, urgentFirst } from "./home-overview";
import type { ResourceKind, WorkspaceProject } from "./workspace-api";
import { CARD_H, CARD_W, type ResourceState, type ResourceView } from "./workspace-resources";

const view = (kind: ResourceKind, ref: string, state: ResourceState = "online", extra: Partial<ResourceView> = {}): ResourceView => ({
  kind,
  ref,
  name: ref,
  sub: "",
  state,
  stateLabel: state === "failed" ? "Crashing" : "Running",
  meta: "",
  stats: [],
  href: "/",
  facts: [],
  ...extra,
});
const inventory = (...views: ResourceView[]) => new Map(views.map((v) => [`${v.kind}:${v.ref}`, v]));
const project = (id: string, ...resources: [ResourceKind, string][]): WorkspaceProject => ({
  id,
  name: id,
  description: "",
  icon: null,
  created_at: 1,
  resources: resources.map(([kind, ref], i) => ({ kind, ref, x: 48 + i * 264, y: 48, added_at: 1 })),
});

describe("Home's overview", () => {
  it("says what waits for a deploy in each project, and how many run", () => {
    const inv = inventory(view("service", "web", "failed"), view("service", "api", "online", { toDeploy: ["production", "staging"] }), view("redis", "cache", "idle"));
    const wants = changePills([project("shop", ["service", "api"], ["redis", "cache"]), project("blog", ["service", "web"])], inv);
    expect(wants.map((w) => [w.tone, w.text, w.href])).toEqual([["plain", "2 changes to deploy in shop", "/dashboard/projects/shop"]]);
    expect(tally(inv.values())).toEqual({ total: 3, running: 1, asleep: 1, failing: 1 });
  });

  it("counts every resource by product, products with none included", () => {
    const rows = fleet(inventory(view("redis", "a"), view("redis", "b", "idle"), view("bucket", "files")), new Set<ResourceKind>(["redis", "postgres", "bucket"]));
    expect(rows.map((r) => [r.kind, r.tally.total, r.tally.running, r.tally.asleep])).toEqual([
      ["postgres", 0, 0, 0],
      ["redis", 2, 1, 1],
      ["bucket", 1, 1, 0],
    ]);
  });

  it("says no number and calls nothing working while a product hasn't answered, nor when it couldn't be read", () => {
    const says = (n: number, late: string[] = [], lost: string[] = [], checking = false) => headline(n, { more: false, fresh: false, needed: true, checking, late, lost });
    expect([says(0), says(1), says(3)]).toEqual(["Everything is working", "One thing needs you", "3 things need you"]);
    expect([says(0, ["Streams"]), says(0, ["Streams", "Redis"]), says(3, ["Streams"])]).toEqual(["Still reading Streams", "Still reading the rest", "Something needs you"]);
    expect([says(0, [], ["Streams"]), says(3, [], ["Streams"])]).toEqual(["Streams couldn't be read", "3 things need you"]);
    expect([says(0, [], ["Streams", "Alerts"]), says(0, [], ["Streams", "Alerts", "Invites"])]).toEqual(["Streams and Alerts couldn't be read", "Streams, Alerts and 1 more couldn't be read"]);
    expect([says(0, [], [], true), says(3, [], [], true)]).toEqual(["Checking…", "Something needs you"]);
  });

  it("has the three most urgent at the top, and moves none of those that stand there", () => {
    const all = (["plain", "accent", "plain", "accent", "danger", "plain"] as const).map((tone, key) => ({ tone, key }));
    expect(firstOf(all).map((part) => part.map((w) => w.key))).toEqual([[0, 1, 2, 3, 4], [5]]);
    expect(firstOf(all.slice(0, 3))[1]).toEqual([]);
    // What's broken where they only look comes after what's theirs to do.
    const looks = [...[1, 2, 3].map((key) => ({ tone: "danger" as const, key, watched: true })), { tone: "plain" as const, key: 4 }, { tone: "accent" as const, key: 5 }].sort(urgentFirst);
    expect(firstOf(looks).map((part) => part.map((w) => w.key))).toEqual([[5, 4, 1], [2, 3]]);
  });

  it("ticks a setup step from what exists", () => {
    const done = (steps: ReturnType<typeof nextSteps>) => steps.filter((s) => s.done).map((s) => s.key);
    expect(done(nextSteps([], new Map(), false))).toEqual([]);
    expect(done(nextSteps([project("shop")], new Map(), false))).toEqual(["project"]);
    expect(done(nextSteps([project("shop", ["repo", "me/shop"])], inventory(view("repo", "me/shop")), true))).toEqual(["project", "repo", "agent"]);
    // An app has its code from somewhere.
    const shop = project("shop", ["service", "svc_a"]);
    expect(done(nextSteps([shop], inventory(view("service", "svc_a")), false))).toEqual(["project", "repo"]);
    // Known from the project, before its product's list is here.
    expect(done(nextSteps([shop], new Map(), false))).toEqual(["project", "repo"]);
    // Only looking at somebody's project is no start of one's own.
    expect(done(nextSteps([{ ...shop, role: "viewer" }], inventory(view("service", "svc_a")), false))).toEqual([]);
  });

  it("keeps every card inside a project's small map", () => {
    const cards = [
      { x: 48, y: 48 },
      { x: 2400, y: 900 },
    ];
    const box = mapBox(cards);
    for (const c of cards) {
      expect(c.x).toBeGreaterThanOrEqual(box.x);
      expect(c.y).toBeGreaterThanOrEqual(box.y);
      expect(c.x + CARD_W).toBeLessThanOrEqual(box.x + box.w);
      expect(c.y + CARD_H).toBeLessThanOrEqual(box.y + box.h);
    }
    // One card alone is never drawn the size of the map.
    expect(mapBox([{ x: 48, y: 48 }]).w).toBeGreaterThanOrEqual(CARD_W * 4);
  });
});
