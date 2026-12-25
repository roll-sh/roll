import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import type { Can } from "../page";
import { placesOf } from "../places";
import { rightsOf, SearchHere, useBranches } from "./data";
import { Indexes } from "./indexes-place";
import { Tools } from "./tools-place";

vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: { index: "products" }, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ project: { id: "", resources: [] } }) }));

const c = { id: "sc_1", name: "catalog", flavor: "elasticsearch", created_at: 1, stored_bytes: 1, parent_id: null, protected: true, status: { state: "loaded" } } as unknown as SearchCluster;
const index = { index: "products", uuid: "u", health: "green", status: "open", primaries: 1, replicas: 0, docs: 1, deleted_docs: 0, size_bytes: 9, primary_size_bytes: 9 };
let asked: string[] = [];
beforeEach(() => {
  asked = [];
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const path = new URL(url, "http://roll.test").pathname.replace("/v1/search/clusters", "");
    asked.push(`${init.method ?? "GET"} ${path}`);
    const body =
      path === "/sc_1/indices" ? [index]
      : path === "/sc_1/indices/products" ? { products: { mappings: { properties: { name: { type: "text" } } }, settings: { index: {} } } }
      : path.endsWith("/products/search") ? { took: 1, hits: { total: { value: 1 }, hits: [{ _index: "products", _id: "a1", _source: { name: "Wool socks" } }] } }
      : path === "/sc_1" ? c
      : path === "" ? [c]
      : {};
    return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  }) as unknown as typeof fetch;
});

// What the server says of a viewer, and of a developer where it's protected: they read, and nothing else.
const none = { change: false, manage: false, contents: false };
const viewer: Can = { ...none, anywhere: none, ask: none, in: () => viewer };
function Page({ place }: { place: "indexes" | "tools" }) {
  const here = useBranches(c, async () => {}, viewer);
  return here && <SearchHere.Provider value={here}>{place === "indexes" ? <Indexes /> : <Tools />}</SearchHere.Provider>;
}

it("a viewer reads an index's documents once they ask for them, and is offered nothing the server refuses", async () => {
  expect(rightsOf(viewer, c)).toMatchObject({ change: false, manage: false, contents: true });
  render(<Page place="indexes" />);
  fireEvent.click(await screen.findByRole("button", { name: "Documents" }).then((b) => (expect(asked.filter((a) => a.endsWith("/products/search"))).toEqual([]), b)));
  expect(await screen.findByText("Wool socks")).toBeInTheDocument();
  expect(asked).toContain("POST /sc_1/indices/products/search");
  for (const name of [/^Add/, /Console/, /^More for/]) expect(screen.queryByRole("button", { name })).toBe(null);
});

it("a viewer finds Compare under Tools, and neither the tools nor the Console that only admins may use", async () => {
  const places = placesOf("search", viewer).map((p) => p.id);
  expect(places).toContain("tools");
  expect(places).not.toContain("console");
  render(<Page place="tools" />);
  expect(await screen.findByText("Compare")).toBeInTheDocument();
  for (const name of ["Connectors", "Pipelines", "Models", "Watcher", "Snapshots"]) expect(screen.queryByText(name)).toBe(null);
});
