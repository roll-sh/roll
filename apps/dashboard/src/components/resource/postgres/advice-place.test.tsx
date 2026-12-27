import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { OpenCard } from "../open";
import { Advice } from "./advice-place";
import { DatabaseHere, useBranches, useDatabase } from "./data";

const { go } = vi.hoisted(() => ({ go: vi.fn() }));
vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked: {}, go }) }));

function Page() {
  const heard = useDatabase("prj_1");
  const db = useBranches("prj_1", heard.value, heard.again);
  return (
    <OpenCard value={{ card: { ref: "prj_1", name: "shop-db" }, can: { change: true, contents: true }, usedBy: [], project: { id: "p", resources: [] } } as never}>
      <DatabaseHere value={db}>
        {db && <Advice />}
        <pre>{db?.written?.sql}</pre>
      </DatabaseHere>
    </OpenCard>
  );
}
const now = Date.now() / 1000;
const rows = [
  ["about", { now, since: now - 30 * 86_400, total: 1 }],
  ["table", { schema: "public", name: "orders", view: false, partition: false, rows: 50_000, bytes: 90e6, live: 50_000, dead: 0, uses: 900, cleaned: null, off: false, key: true, id: true, indexes: [], links: [{ schema: "public", name: "customers", columns: ["customer_id"] }] }],
].map(([kind, fact]) => [kind, JSON.stringify(fact)]);
/** What a compute answers, asleep or not. SQL wakes one, as the server's route does. */
const server = { state: "running", known: "running", ran: [] as string[], woken: [] as string[] };
beforeEach(() => {
  forgetKnown();
  Object.assign(server, { state: "running", known: "running", ran: [], woken: [] });
  vi.stubGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input instanceof Request ? input.url : input), "http://roll");
    const say = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (url.pathname === "/v1/projects/prj_1") return say({ id: "prj_1", name: "shop-db", branches: [{ id: "br_main", name: "main", parent_id: null, connection_uri: null, app_connection_uri: null, endpoint: { id: "ep_1", state: server.known, connections: 0 } }] });
    if (!url.pathname.startsWith("/v1/endpoints/ep_1")) return say({ error: "no route" }, 404);
    if (server.state !== "running") {
      if (url.searchParams.get("wake") === "false") return (server.known = "suspended"), say({ error: "endpoint ep_1 is asleep; ask without wake=false to wake it", code: "asleep" }, 409);
      server.woken.push(`${init?.method} ${url.pathname}`);
      server.state = server.known = "running";
    }
    if (url.pathname.endsWith("/start")) return say({ took_ms: 1 });
    if (!url.pathname.endsWith("/query")) return say({ columns: [], rows: [] });
    server.ran.push(JSON.parse(String(init?.body)).sql);
    return say({ results: [{ columns: ["kind", "fact"], rows, affected: 2 }], took_ms: 1 });
  });
});

it("never wakes a database that sleeps before somebody presses for it", async () => {
  // It fell asleep since the page heard of it.
  server.state = "suspended";
  render(<Page />);
  const wake = await screen.findByRole("button", { name: "Wake main" });
  expect(server.woken).toEqual([]);
  await act(async () => void fireEvent.click(wake));
  expect(await screen.findByText("1 thing to improve")).toBeVisible();
  expect(server.woken).toEqual(["POST /v1/endpoints/ep_1/start"]);
});

it("puts a fix in SQL and runs nothing", async () => {
  render(<Page />);
  fireEvent.click(await screen.findByRole("button", { name: "Open in SQL" }));
  expect(screen.getByText("create index concurrently orders_customer_id_idx on public.orders (customer_id);")).toBeVisible();
  expect(go).toHaveBeenCalledWith({ place: "sql" });
  expect(server.ran.filter((sql) => /create index/.test(sql))).toEqual([]);
});
