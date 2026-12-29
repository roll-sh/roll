import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { OpenCard } from "../open";
import { DatabaseHere, useBranches, useDatabase } from "./data";
import { Queries } from "./queries-place";

vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("../address", () => ({ asksFor: () => () => false, usePageAddress: () => ({ asked: {}, go: () => {} }) }));

function Page() {
  const heard = useDatabase("prj_1");
  const db = useBranches("prj_1", heard.value, heard.again);
  return (
    <OpenCard value={{ card: { ref: "prj_1", name: "shop-db" }, can: { change: true, contents: true }, usedBy: [], project: { id: "", resources: [] } } as never}>
      <DatabaseHere value={db}>{db && <Queries />}</DatabaseHere>
    </OpenCard>
  );
}
/** A compute as roll answers for it: what it said as it fell asleep is known, but for the text that could hold a value. */
const server = { state: "running", known: "running", woken: [] as string[] };
beforeEach(() => {
  forgetKnown();
  Object.assign(server, { state: "running", known: "running", woken: [] });
  vi.stubGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input instanceof Request ? input.url : input), "http://roll");
    const say = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (url.pathname === "/v1/projects/prj_1") return say({ id: "prj_1", name: "shop-db", branches: [{ id: "br_main", name: "main", parent_id: null, connection_uri: null, app_connection_uri: null, endpoint: { id: "ep_1", state: server.known, connections: 0 } }] });
    if (!url.pathname.startsWith("/v1/endpoints/ep_1")) return say({ error: "no route" }, 404);
    if (server.state !== "running" && url.searchParams.get("wake") !== "false") {
      server.woken.push(`${init?.method} ${url.pathname}`);
      server.state = server.known = "running";
    }
    if (url.pathname.endsWith("/start")) return say({ took_ms: 1 });
    const [awake, text] = [server.state === "running", url.searchParams.get("text") === "true"];
    const about = { as_of: awake ? null : 1_790_000_000, text_hidden: !text };
    if (url.pathname.endsWith("/activity"))
      return say({ ...about, columns: ["pid", "user", "app", "state", "blocked_by", "transaction_s", "query_s", "query", "query_start", "ours"], rows: [["7", "app", null, "idle in transaction", "{}", "9", "9", null, "1", "t"]] });
    return say({
      ...about,
      columns: ["query", "role", "calls", "mean_ms", "total_ms", "rows", "cache_hit_pct", "id"],
      rows: [
        [text ? "select * from orders where id = $1" : null, "app", "40", "12.5", "500", "40", "99.0", "a1b2c3d4e5f60718"],
        [text && awake ? "comment on table orders is 'ada'" : null, "app", "1", "3", "3", "0", null, "b7c8d9e0f1a2b3c4"],
      ],
    });
  });
});

it("shows what was slow on a database that sleeps, and wakes it only for a new reading", async () => {
  // It fell asleep since the page heard of it.
  server.state = "suspended";
  render(<Page />);
  expect(await screen.findByTitle("40 calls")).toBeVisible();
  expect(await screen.findByText("orders")).toBeVisible();
  // It could hold a value, so its text isn't known.
  expect(screen.getByText("Query b7c8d9")).toBeVisible();
  expect(await screen.findByText(/main is asleep\. This is what was slow as of /)).toBeVisible();
  // Who was connected as it fell asleep isn't any more.
  expect(screen.getByText("Nothing at the moment")).toBeVisible();
  expect(screen.queryByRole("button", { name: "Wake main" })).toBeNull();
  expect(server.woken).toEqual([]);
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Wake it to read again" })));
  expect(await screen.findByText("open 9.0 s")).toBeVisible();
  expect(server.woken).toEqual(["POST /v1/endpoints/ep_1/start"]);
});
