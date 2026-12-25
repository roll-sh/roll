import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import type { NosqlDb } from "@/lib/nosql-api";
import { OpenCard } from "../open";
import { NosqlHere, useBranches, useDatabase } from "./data";
import { Tables } from "./tables-place";

vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: { table: "shop.carts" }, go: () => {}, link: () => "" }) }));

const db = { id: "n1", name: "shop", parent_id: null, masking: {}, settings: {}, state: "running", created_at: 1, credentials: {} } as unknown as NosqlDb;
const column = (name: string) => ({ name, type: "text", kind: "regular" });
const carts = { name: "carts", id: "t1", columns: [column("cart"), column("note")], partition_key: ["cart"], clustering_key: [], indexes: [], options: { comment: "", compaction: { class: "SizeTieredCompactionStrategy" }, compression: {}, default_time_to_live: 0, gc_grace_seconds: 864000 } };
let rows: string[][];
let schemas = 0;
beforeEach(() => {
  forgetKnown();
  vi.useFakeTimers({ toFake: ["Date"] });
  rows = [["c1", "first"], ["c2", "second"]];
  schemas = 0;
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }));
  vi.stubGlobal("fetch", async (url: string) => {
    const { pathname } = new URL(url, "http://roll.test");
    const say = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (pathname.endsWith("/databases")) return say([db]);
    if (pathname.endsWith("/n1")) return say(db);
    if (pathname.endsWith("/schema")) return schemas++, say({ keyspaces: [{ name: "shop", system: false, replication: { class: "SimpleStrategy", replication_factor: "1" }, durable_writes: true, tablets: null, tables: [carts], views: [], types: [], functions: [], aggregates: [] }], describe: null });
    if (pathname.endsWith("/cql")) return say({ kind: "rows", columns: carts.columns, rows, page_state: null, elapsed_ms: 1 });
    return say({ error: "no route" }, 404);
  });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function Page() {
  const heard = useDatabase("n1");
  const here = useBranches(heard.value, heard.again);
  return <NosqlHere value={here}>{here && <Tables />}</NosqlHere>;
}
const card = { card: { ref: "n1", name: "shop" }, can: { change: true, contents: true }, usedBy: [], project: { id: "p", resources: [] } } as never;

it("keeps a row open when somebody comes back to the tab, and the same one when its rows are read again", async () => {
  render(<OpenCard value={card}><Page /></OpenCard>);
  fireEvent.click(await screen.findByRole("button", { name: "Rows" }));
  fireEvent.click((await screen.findAllByTitle("Open row (Enter)"))[0]);
  const open = () => screen.getByRole("complementary", { name: "carts c1" });
  expect(open()).toHaveTextContent("first");
  // Its tables are read again then.
  const were = schemas;
  vi.setSystemTime(Date.now() + 60_000);
  await act(async () => void document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => expect(schemas).toBe(were + 1));
  await act(async () => {});
  expect(open()).toBeVisible();
  // Another one stands in its place by now.
  rows = [["c0", "new"], ["c1", "changed"], ["c2", "second"]];
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Read again" })));
  await waitFor(() => expect(open()).toHaveTextContent("changed"));
});
