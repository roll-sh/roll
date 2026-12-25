import { describe, expect, it } from "vitest";
import type { CardKind } from "../../resource/page";
import { bounds, SMALL, type Edge, type Graph, type Positions } from "./geometry";
import { arrange, crossed } from "./tidy";

const graph = (cards: string, uses: string): Graph => ({
  nodes: cards.split(" ").map((c) => ({ id: c.split(":")[0], kind: c.split(":")[1] as CardKind })),
  edges: uses.split(" ").map((e) => e.split(">") as unknown as Edge),
});
const shop = graph(
  "web:service api:service main:postgres cache:redis orders:stream assets:bucket catalog:search receipts:queue carts:nosql delivery:service shop:repo linear:mcp_upstream jobs:tasks Secrets:secrets",
  "web>api web>assets api>main api>cache api>orders api>assets api>receipts",
);
const twenty = graph(
  "repo:repo Secrets:secrets a:service b:service c:service d:service e:service f:service g:service h:service p:postgres r:redis u:bucket q:queue s:stream x:search n:nosql t:tasks p2:postgres r2:redis",
  "a>b a>u b>r c>q d>e d>x e>n e>t f>t g>h g>t g>r2 h>r h>r2",
);
const sizes = (id: string) => ({ w: 308, h: id === "main" ? 168 : 140 });
/** The canvas in a window of 1280x720. */
const room = { width: 1004, height: 578 };
const none = (g: Graph): Positions => Object.fromEntries(g.nodes.map((n, i) => [n.id, { x: 0, y: i * 168 }]));
const near = (a: Positions, b: Positions) => Object.keys(a).filter((id) => Math.hypot(a[id].x - b[id].x, a[id].y - b[id].y) > 1);

describe("Tidy", () => {
  it("puts the cards into as many columns as show all of them with their kind, apps left of what they use, few lines crossing", () => {
    for (const [g, most] of [[shop, 0], [twenty, 4]] as const) {
      const at = arrange(g, sizes, room, none(g));
      const all = bounds(at, sizes);
      expect(Math.min(room.width / all.width, room.height / all.height)).toBeGreaterThanOrEqual(SMALL);
      expect(crossed(at, g.edges, sizes)).toBeLessThanOrEqual(most);
      const app = (id: string) => g.nodes.find((n) => n.id === id)!.kind === "service";
      for (const [a, b] of g.edges) if (!app(b)) expect(at[a].x).toBeLessThan(at[b].x);
      const ids = Object.keys(at);
      expect(ids).toHaveLength(g.nodes.length);
      for (const a of ids) for (const b of ids) if (a < b) expect(Math.abs(at[a].x - at[b].x) >= 308 || Math.abs(at[a].y - at[b].y) >= 140).toBe(true);
    }
  });

  it("moves nothing that's in order, and straightens a card that's a little out of line", () => {
    const at = arrange(shop, sizes, room, none(shop));
    expect(near(arrange(shop, sizes, room, at), at)).toEqual([]);
    const nudged = { ...at, cache: { x: at.cache.x + 40, y: at.cache.y + 13 } };
    expect(near(arrange(shop, sizes, room, nudged), at)).toEqual([]);
  });
});
