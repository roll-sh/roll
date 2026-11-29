import { describe, expect, it } from "vitest";
import { attention, fleet, mapBox, nextSteps, spendByKind, summary, tally } from "./home-overview";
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
  it("says what's failing before what waits for a deploy, each in its project", () => {
    const inv = inventory(view("service", "web", "failed"), view("service", "api", "online", { toDeploy: ["production", "staging"] }), view("redis", "cache", "idle"));
    const wants = attention([project("shop", ["service", "api"], ["redis", "cache"]), project("blog", ["service", "web"])], inv);
    expect(wants.map((w) => [w.tone, w.text, w.href])).toEqual([
      ["danger", "web in blog: crashing", "/dashboard/projects/blog"],
      ["accent", "2 changes to deploy in shop", "/dashboard/projects/shop"],
    ]);
    expect(summary([project("shop"), project("blog")], tally(inv.values()))).toBe("2 projects · 3 resources · 1 running, 1 scaled to zero, 1 failing");
  });

  it("counts every resource by product, products with none included", () => {
    const rows = fleet(inventory(view("redis", "a"), view("redis", "b", "idle"), view("bucket", "files")), new Set<ResourceKind>(["redis", "postgres", "bucket"]));
    expect(rows.map((r) => [r.kind, r.tally.total, r.tally.running, r.tally.asleep])).toEqual([
      ["postgres", 0, 0, 0],
      ["redis", 2, 1, 1],
      ["bucket", 1, 1, 0],
    ]);
  });

  it("adds the month's spend up by product, only for what's in a project", () => {
    const spend = new Map<string, number | null>([
      ["redis:a", 2],
      ["redis:b", 3.5],
      ["bucket:files", 9],
      ["nosql:loose", 100],
      ["stream:s", null],
    ]);
    expect(spendByKind([project("shop", ["redis", "a"], ["bucket", "files"], ["stream", "s"]), project("blog", ["redis", "b"])], spend)).toEqual([
      { kind: "bucket", usd: 9 },
      { kind: "redis", usd: 5.5 },
      { kind: "stream", usd: 0 },
    ]);
  });

  it("ticks a setup step from what exists", () => {
    const done = (steps: ReturnType<typeof nextSteps>) => steps.filter((s) => s.done).map((s) => s.key);
    expect(done(nextSteps([], new Map(), null))).toEqual([]);
    expect(done(nextSteps([project("shop")], new Map(), false))).toEqual(["project"]);
    expect(done(nextSteps([project("shop", ["repo", "me/shop"])], inventory(view("repo", "me/shop")), true))).toEqual(["project", "resource", "repo", "agent"]);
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
