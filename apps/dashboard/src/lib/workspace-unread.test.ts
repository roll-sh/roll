import { expect, it, vi } from "vitest";
import { RESOURCE_KINDS } from "./workspace-api";
import { loadInventory, missing } from "./workspace-resources";

const every = ["postgres", "redis", "sqlite", "mysql", "streams", "storage", "nosql", "search", "queues", "tasks", "code", "apps"];
/** What its card says, for every kind, where these products are on and each list answers so. */
async function said(products: string[], status: number, body: unknown = { error: "no" }) {
  vi.stubGlobal("fetch", async (url: string) => (String(url).endsWith("/v1/info") ? Response.json({ products }) : Response.json(body, { status })));
  const inv = await loadInventory().finally(() => vi.unstubAllGlobals());
  return { inv, cards: Object.fromEntries(RESOURCE_KINDS.map((kind) => [kind, missing({ kind, ref: "x" }, inv).stateLabel])) };
}
const all = (says: string) => Object.fromEntries(RESOURCE_KINDS.map((kind) => [kind, says]));

/** A card nobody could read is never shown as deleted: "Take its card off" would lose it for everybody. */
it.each([
  [403, "Admins only"],
  [503, "Not read"],
  [404, "Switched off"],
])("says what a list that answered %i means, for every kind", async (status, says) => {
  expect((await said(every, status)).cards).toEqual(all(says));
});

it("says that a product roll doesn't name is off, and doesn't offer its kind", async () => {
  // The MCP gateway is on wherever access is, so it isn't named.
  const { inv, cards } = await said(["redis"], 503);
  expect(cards).toEqual({ ...all("Switched off"), redis: "Not read", mcp_upstream: "Not read" });
  expect([...inv.kinds]).toEqual(["redis"]);
  expect([...(await said(every, 404)).inv.kinds]).toEqual([]);
});

it("says that something is missing only when its product answered without it", async () => {
  const { cards, inv } = await said(["redis"], 200, []);
  // Only who'd see it if it were there hears that it's gone.
  expect(cards.redis).toBe("Can't be opened");
  expect([missing({ kind: "redis", ref: "x", home: "here" }, inv).stateLabel, missing({ kind: "redis", ref: "x" }, inv, undefined, true).stateLabel]).toEqual(["Missing", "Missing"]);
});

it("offers what is only tried out to whom its own door lets in", async () => {
  const kinds = async (door: number) => {
    vi.stubGlobal("fetch", async (url: string) => (String(url).endsWith("/v1/info") ? Response.json({ products: ["redis"], trial: ["sqlite"] }) : String(url).endsWith("/v1/sqlite") ? Response.json({}, { status: door }) : Response.json([])));
    return [...(await loadInventory().finally(() => vi.unstubAllGlobals())).kinds];
  };
  expect([await kinds(200), await kinds(404)]).toEqual([["redis", "sqlite"], ["redis"]]);
});

// The last one here: what's closed stays closed for whoever looks.
it("asks once for a product that's only for roll's admins, and each time where somebody's access may change", async () => {
  await said(["queues", "redis"], 403, { error: "no", code: "operator_only" });
  const asked = vi.fn(async (_: string) => Response.json({ error: "no" }, { status: 403 }));
  vi.stubGlobal("fetch", async (url: string) => (String(url).endsWith("/v1/info") ? Response.json({ products: ["queues", "nosql"] }) : asked(String(url))));
  const inv = await loadInventory().finally(() => vi.unstubAllGlobals());
  expect([missing({ kind: "queue", ref: "x" }, inv).stateLabel, missing({ kind: "nosql", ref: "x" }, inv).stateLabel]).toEqual(["Admins only", "Admins only"]);
  expect(asked.mock.calls.filter(([url]) => url.includes("/v1/queues"))).toEqual([]);
  expect(asked.mock.calls.some(([url]) => url.includes("/v1/nosql"))).toBe(true);
});
