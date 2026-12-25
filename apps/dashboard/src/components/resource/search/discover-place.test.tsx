import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { appLogsHref } from "@/lib/search-discover";
import type { Can } from "../page";
import { placesOf } from "../places";
import { SearchHere, useBranches } from "./data";
import { Discover } from "./discover-place";

vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ project: { id: "", resources: [] } }) }));

const of = (id: string) => ({ id, name: "catalog", flavor: "elasticsearch", created_at: 1, stored_bytes: 1, parent_id: null, status: { state: "loaded" } }) as unknown as SearchCluster;
let reads: string[] = [];
beforeEach(() => {
  reads = [];
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const path = decodeURIComponent(new URL(url, "http://roll.test").pathname);
    const say = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    // What the engine is asked for in its own words is an admin's. That's how the fields are listed.
    if (path.endsWith("/request")) return say(403, { error: "not allowed" });
    if (path.includes("/indices/") && path.endsWith("/search")) {
      reads.push(path.split("/indices/")[1]);
      return say(200, { took: 1, hits: { total: { value: 1 }, hits: [{ _index: "logs", _id: "a", _source: { "@timestamp": new Date().toISOString(), message: "Order 4711 was paid" }, sort: [1] }] } });
    }
    return say(200, /\/sc_\w+$/.test(path) ? of(path.split("/").at(-1)!) : init.method === "GET" || !init.method ? [] : {});
  }) as unknown as typeof fetch;
});

const may = (change: boolean, contents: boolean): Can => {
  const rights = { change, manage: false, contents };
  const can: Can = { ...rights, anywhere: rights, ask: { change: false, manage: false, contents: false }, in: () => can };
  return can;
};
function Page({ can, id }: { can: Can; id: string }) {
  const here = useBranches(of(id), async () => {}, can);
  return here && <SearchHere.Provider value={here}><Discover /></SearchHere.Provider>;
}

it.each([
  ["a developer", "sc_dev", may(true, true)],
  ["a viewer", "sc_view", may(false, false)],
])("%s reads what a service's logs link looks for, also when the fields are refused", async (_, id, can) => {
  expect(placesOf("search", can).map((p) => p.id)).toContain("discover");
  const href = appLogsHref({ cluster: id, stream: "logs-roll.apps-d1", service: "svc_a", environment: "production" }).replace("&live=1", "");
  window.history.replaceState(null, "", href);
  render(<Page can={can} id={id} />);
  const show = await screen.findByText("Show the documents");
  expect(reads).toEqual([]);
  fireEvent.click(show);
  await waitFor(() => expect(screen.getAllByText("Order 4711 was paid")[0]).toBeInTheDocument());
  expect(new Set(reads)).toEqual(new Set(["logs-roll.apps-d1/search"]));
});

it("says what to open when nothing says which field is the time", async () => {
  window.history.replaceState(null, "", "/dashboard/open/search/sc_none?place=discover#discover?view=logs-shop");
  render(<Page can={may(false, false)} id="sc_none" />);
  fireEvent.click(await screen.findByText("Show the documents"));
  expect(await screen.findByText("Open a saved search instead")).toBeInTheDocument();
  expect(screen.queryByText(/not allowed/)).toBe(null);
  expect(reads).toEqual([]);
});
