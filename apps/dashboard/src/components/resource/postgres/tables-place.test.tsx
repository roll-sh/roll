import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import type { Project } from "@/lib/roll-api";
import { OpenCard } from "../open";
import { DatabaseHere, useBranches, useDatabase } from "./data";
import { Tables } from "./sql";

const { asked } = vi.hoisted(() => ({ asked: {} as Record<string, string> }));
vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked, go: (to: Record<string, string>) => void Object.assign(asked, to) }) }));

function Page() {
  const heard = useDatabase("prj_1");
  const db = useBranches("prj_1", heard.value, heard.again);
  return (
    <OpenCard value={{ card: { ref: "prj_1", name: "shop-db" }, can: { change: true, contents: true }, usedBy: [], project: { id: "p", resources: [] } } as never}>
      <DatabaseHere value={db}>{db && <Tables />}</DatabaseHere>
    </OpenCard>
  );
}
const table = (name: string) => ({ id: name, schema: "public", name, kind: "table", rows: 3, bytes: 8192, columns: [{ name: "id", type: "bigint", nullable: false }], column_count: 1, key: ["id"] });

/** What a compute answers, asleep or not. Whatever may wake it does. */
const server = { state: "running", known: "running", busy: false, kept: false, total: 1, woken: [] as string[], asks: [] as string[] };
beforeEach(() => {
  forgetKnown();
  Object.assign(server, { state: "running", known: "running", busy: false, kept: false, total: 1, woken: [], asks: [] });
  for (const key of Object.keys(asked)) delete asked[key];
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }));
  vi.stubGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input instanceof Request ? input.url : input), "http://roll");
    const say = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (url.pathname === "/v1/projects/prj_1") return say({ id: "prj_1", name: "shop-db", branches: [{ id: "br_main", name: "main", parent_id: null, connection_uri: null, app_connection_uri: null, endpoint: { id: "ep_1", state: server.known, connections: 0 } }] } as unknown as Project);
    if (!url.pathname.startsWith("/v1/endpoints/ep_1")) return say({ error: "no route" }, 404);
    server.asks.push(url.pathname + url.search);
    const schema = url.pathname.includes("/schema");
    if (server.state !== "running" && !(server.kept && schema && url.searchParams.get("wake") === "false" && url.searchParams.get("definitions") !== "true")) {
      if (url.searchParams.get("wake") === "false") return (server.known = "suspended"), say({ error: "endpoint ep_1 is asleep; ask without wake=false to wake it", code: "asleep" }, 409);
      server.woken.push(`${init?.method} ${url.pathname}`);
      server.state = server.known = "running";
    }
    if (url.pathname.endsWith("/start")) return say({ took_ms: 1 });
    if (server.busy) return say({ error: "the database is busy", code: "busy" }, 503);
    const name = url.searchParams.get("name");
    const as_of = server.state === "running" ? null : 1_790_000_000;
    if (url.pathname.endsWith("/query")) return say({ results: [{ columns: ["id"], rows: [["7"]], affected: 0 }], took_ms: 1 });
    if (url.pathname.endsWith("/schema")) return say(name ? { tables: [table(name)], total: 1, more: false, as_of } : { tables: [table("orders")], total: server.total, more: server.total > 1, as_of });
    return say({ ...table("t"), as_of, indexes: [{ name: "orders_pkey", columns: ["id"], unique: true, primary: true, partial: false, bytes: 8192, used: 1 }], index_count: 1, references: [], references_count: 0, referenced_by: [], referenced_by_count: 0 });
  });
});

it("never wakes a database that sleeps before somebody presses for it", async () => {
  // It fell asleep since the page heard of it.
  server.state = "suspended";
  render(<Page />);
  const wake = await screen.findByRole("button", { name: "Wake main" });
  expect(screen.getByRole("status")).toHaveTextContent("main is asleep");
  expect(server.woken).toEqual([]);
  await act(async () => void fireEvent.click(wake));
  expect(await screen.findByRole("option", { name: /orders/ })).toBeVisible();
  expect(server.woken).toEqual(["POST /v1/endpoints/ep_1/start"]);
});

it("shows the tables of a database that sleeps, and wakes it only for rows", async () => {
  Object.assign(server, { state: "suspended", known: "suspended", kept: true });
  const page = render(<Page />);
  fireEvent.click(await screen.findByRole("option", { name: /orders/ }));
  page.rerender(<Page />);
  // Its columns, not its rows, which it would have to wake for.
  expect(await screen.findByText("orders_pkey")).toBeVisible();
  expect(screen.getByRole("cell", { name: /bigint/ })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Wake main" })).toBeNull();
  asked.view = "";
  fireEvent.click(screen.getByRole("button", { name: "Rows" }));
  page.rerender(<Page />);
  const wake = await screen.findByRole("button", { name: "Wake main" });
  expect(server.woken).toEqual([]);
  expect(server.asks.some((ask) => ask.includes("/query"))).toBe(false);
  await act(async () => void fireEvent.click(wake));
  expect(await screen.findByTitle("Open row (Enter)")).toBeVisible();
  expect(server.woken).toEqual(["POST /v1/endpoints/ep_1/start"]);
});

it("says that a database is busy, never that it's empty", async () => {
  server.busy = true;
  render(<Page />);
  expect(await screen.findByText("shop-db is busy")).toBeVisible();
  expect(screen.queryByText("No tables yet")).toBeNull();
  server.busy = false;
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(await screen.findByRole("option", { name: /orders/ })).toBeVisible();
});

it("says how many tables aren't in its list, and opens one of those by its name", async () => {
  server.total = 6007;
  const page = render(<Page />);
  expect(await screen.findByText("The largest 1 of 6,007")).toBeVisible();
  asked.table = "old_log";
  page.rerender(<Page />);
  expect(await screen.findByRole("button", { name: "Table old_log" })).toBeVisible();
  await waitFor(() => expect(server.asks).toContain("/v1/endpoints/ep_1/schema?wake=false&name=old_log"));
});

it.each([undefined, "id"])("keeps a row open when its tables are read again, sorted by %s", async (sort) => {
  Object.assign(asked, { table: "orders" }, sort && { sort });
  render(<Page />);
  fireEvent.click(await screen.findByRole("button", { name: "Rows" }));
  fireEvent.click(await screen.findByTitle("Open row (Enter)"));
  expect(screen.getByRole("complementary", { name: "orders 7" })).toBeVisible();
  const lists = () => server.asks.filter((ask) => ask.includes("/schema?")).length;
  const were = lists();
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Read again" })));
  await waitFor(() => expect(lists()).toBe(were + 1));
  await act(async () => {});
  expect(screen.getByRole("complementary", { name: "orders 7" })).toBeVisible();
});
