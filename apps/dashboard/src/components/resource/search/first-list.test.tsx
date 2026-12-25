import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import type { Can } from "../page";
import { SearchHere, useBranches } from "./data";
import { Searches } from "./searches-place";

vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ project: { id: "", resources: [] } }) }));

const c = { id: "sc_1", name: "catalog", flavor: "elasticsearch", created_at: 1, stored_bytes: 1, parent_id: null, status: { state: "loaded" } } as unknown as SearchCluster;
const row = { query: "raincoat", searches: 9, no_hits: 9, avg_hits: null, ctr: 0 };
const typed = { range: "7d", from: Math.floor(Date.now() / 1000), step_s: 3600, indices: ["products"], points: [], totals: { searches: 9, no_hits: 9, no_hit_rate: 1, clicks: 0, ctr: null }, top: [], no_results: [row], low_ctr: [] };
/** What was sent that changes something, and the lists that are there. */
let sent: string[] = [];
let lists: Record<string, unknown> = {};
/** The fields can't be changed. */
let refuses = false;
let opened = 0;

function answer(method: string, path: string, query: string, body: unknown): [number, unknown] {
  const set = /\/synonyms\/([^/]+)$/.exec(path)?.[1];
  if (method !== "GET" && !path.endsWith("/search")) sent.push(`${method} ${path.replace("/v1/search/clusters/sc_1", "")}${query}`);
  if (set) return (method === "PUT" ? (lists[set] = body) : delete lists[set], [200, {}]);
  if (path.endsWith("/synonyms")) return [200, { results: Object.keys(lists).map((synonyms_set) => ({ synonyms_set })) }];
  if (path.endsWith("/mapping") && refuses) return [400, { error: { type: "x", reason: "Its fields can't change now" } }];
  if (path.endsWith("/search")) return [200, { hits: { total: { value: 61 } } }];
  if (path.endsWith("/analytics")) return ((opened += query.includes("text=false") ? 0 : 1), [200, typed]);
  if (path.endsWith("/indices/products")) return [200, { products: { mappings: { properties: { name: { type: "text" } } } } }];
  if (path.endsWith("/indices") || path.endsWith("/clusters")) return [200, []];
  return [200, path.endsWith("/sc_1") ? c : {}];
}
beforeEach(() => {
  [sent, lists, refuses, opened] = [[], { products: {} }, false, 0];
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const u = new URL(url, "http://roll.test");
    const [status, body] = answer(init.method ?? "GET", u.pathname, u.search, init.body && JSON.parse(String(init.body)));
    return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  }) as unknown as typeof fetch;
});

const rights = { change: true, manage: false, contents: true };
const can: Can = { ...rights, anywhere: rights, ask: rights, in: () => can };
function Page({ away }: { away?: boolean }) {
  const here = useBranches(c, async () => {}, can);
  return here && <SearchHere.Provider value={here}>{!away && <Searches />}</SearchHere.Provider>;
}
async function says(means: string) {
  fireEvent.click(await screen.findByText("raincoat"));
  fireEvent.change(await screen.findByLabelText("It means"), { target: { value: means } });
  fireEvent.click(screen.getByText("Save"));
}

it("gives an index its first list of synonyms in one press, and takes all of it back when a step is refused", async () => {
  const { rerender } = render(<Page />);
  fireEvent.click(await screen.findByText("Show the words"));
  await screen.findByText("raincoat");
  // Going to another place and back asks for the words neither from the person nor from the server again.
  rerender(<Page away />);
  rerender(<Page />);
  await screen.findByText("raincoat");
  expect(opened).toBe(1);

  refuses = true;
  await says("rain jacket");
  expect(await screen.findByRole("alert")).toHaveTextContent("Its fields can't change now");
  const [made, settings, mapping] = ["PUT /synonyms/products-2", "PUT /indices/products/settings?reopen=true", "PUT /indices/products/mapping"];
  expect(sent).toEqual([made, settings, mapping, settings, "DELETE /synonyms/products-2"]);
  expect(Object.keys(lists)).toEqual(["products"]);

  [sent, refuses] = [[], false];
  fireEvent.click(screen.getByText("Save"));
  await waitFor(() => expect(screen.getByText("It finds 61 now.")).toBeInTheDocument());
  expect(sent).toEqual([made, settings, mapping]);
  expect(lists["products-2"]).toEqual({ synonyms_set: [{ id: expect.any(String), synonyms: "raincoat, rain jacket" }] });
});
