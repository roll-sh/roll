import { expect, it, vi } from "vitest";
import { loadSpend, loadWorkspace, spendOf, workspaceState, type WorkspaceState } from "./workspace-store";

/** A resource whose spend couldn't be read makes the sum a floor, never "$0.00" said as the whole;
 *  one not read yet is still on its way. */
it("tells a spend it couldn't read from one it hasn't read yet", () => {
  const ws = { spend: new Map<string, number | null>([["postgres:pg_1", 1.25], ["redis:rd_1", null]]) } as unknown as WorkspaceState;
  expect(spendOf(ws, [{ kind: "postgres", ref: "pg_1" }])).toEqual({ usd: 1.25, pending: false, unread: false });
  expect(spendOf(ws, [{ kind: "postgres", ref: "pg_1" }, { kind: "redis", ref: "rd_1" }])).toEqual({ usd: 1.25, pending: false, unread: true });
  expect(spendOf(ws, [{ kind: "bucket", ref: "b_1" }])).toEqual({ usd: 0, pending: true, unread: false });
});

/** What a cost takes to work out held up the lists behind it, and with them every card. */
it("asks what things cost once the projects and every list are here, not before", async () => {
  const asked: string[] = [];
  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  vi.stubGlobal("fetch", async (url: string) => {
    const path = new URL(url, "http://x").pathname;
    asked.push(path);
    if (path === "/v1/workspace/projects") return Response.json([{ id: "prj_a", name: "a", resources: [{ kind: "bucket", ref: "files", x: 0, y: 0 }] }]);
    if (path === "/v1/storage/buckets/files/usage") return Response.json({ cost: { total_usd: 3 } });
    if (path === "/v1/storage/buckets") return held.then(() => Response.json([]));
    return new Response(null, { status: 404 });
  });
  vi.resetModules();
  const store = await import("./workspace-store");
  const read = store.loadWorkspace();
  await vi.waitFor(() => expect(asked).toEqual(expect.arrayContaining(["/v1/workspace/projects", "/v1/storage/buckets"])));
  await new Promise((r) => setTimeout(r, 20));
  const costs = () => asked.filter((p) => /spend|usage/.test(p));
  expect(costs()).toEqual([]);
  // Home asks billing for its days as soon as this is known.
  expect(store.workspaceState().days).toBeUndefined();
  answer();
  await read;
  expect(store.workspaceState().status).toBe("ready");
  await vi.waitFor(() => expect(store.workspaceState().spend.get("bucket:files")).toBe(3));
  expect(costs()[0]).toBe("/v1/workspace/spend");
  vi.unstubAllGlobals();
});

/** One answer has what everything cost: a card's month is this month's part of it, and nothing asks per resource. */
it("takes every card's month from the one answer, what it's without for now from its own page, and asks each product only where there is none", async () => {
  vi.useFakeTimers({ now: Date.UTC(2026, 11, 3, 12), toFake: ["Date"] });
  const asked: string[] = [];
  let whole = true;
  let bills = true;
  const start = Math.floor(Date.now() / 86_400_000) - 30;
  vi.stubGlobal("fetch", async (url: string) => {
    const path = new URL(url, "http://x").pathname;
    asked.push(path);
    if (path === "/v1/workspace/projects") return Response.json([{ id: "prj_a", name: "a", resources: [{ kind: "redis", ref: "rdb_1", x: 0, y: 0 }, { kind: "nosql", ref: "ndb_1", x: 0, y: 0 }, { kind: "bucket", ref: "files", x: 0, y: 0 }] }]);
    if (path === "/v1/workspace/spend" && whole) return Response.json({ start, unread: ["nosql", "storage"], rows: [{ account: "", project: "prj_a", product: "redis", ref: "rdb_1", usd: [...Array(28).fill(9), 1, 1, 0.5] }] });
    if (path === "/v1/storage/buckets/files/usage") return Response.json({ cost: { total_usd: 3 } });
    if (path === "/v1/storage/buckets/files/spend" && !bills) return Response.json({ error: "not_found" }, { status: 404 });
    if (path === "/v1/storage/buckets/files/spend") return Response.json({ month: "2026-12", metered: true, total_usd: 1, projected_usd: 8.5, days: [], parts: [] });
    return Response.json({ error: "no" }, { status: path === "/v1/workspace/spend" ? 404 : 500 });
  });
  await loadWorkspace();
  await vi.waitFor(() => expect(spendOf(workspaceState(), [{ kind: "redis", ref: "rdb_1" }]).usd).toBe(2.5));
  expect(workspaceState().spend.get("nosql:ndb_1")).toBeNull();
  // A bucket's page and its card say one thing, of the month's end too.
  const files = () => [workspaceState().spend.get("bucket:files"), workspaceState().forecast?.get("bucket:files")];
  await vi.waitFor(() => expect(files()).toEqual([1, 8.5]));
  expect(asked.filter((p) => p.endsWith("/usage"))).toEqual([]);

  whole = false;
  await loadSpend(true);
  expect(workspaceState().days).toBeNull();
  expect(asked).toContain("/v1/redis/databases/rdb_1/usage");
  expect(files()).toEqual([1, 8.5]);
  // A server from before pages had their month: what it was used says it, as it always did.
  bills = false;
  await loadSpend(true);
  expect(files()[0]).toBe(3);
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
