import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { DiscoverTab } from "./discover";

const esJson = vi.hoisted(() => vi.fn());
const esRaw = vi.hoisted(() => vi.fn());
const saved = vi.hoisted(() => ({ savedSearch: vi.fn(), savedSearches: vi.fn(), saveSearch: vi.fn(), updateSavedSearch: vi.fn(), deleteSavedSearch: vi.fn() }));
vi.mock("@/lib/search-api", async (orig) => {
  const real = await orig<typeof import("@/lib/search-api")>();
  return { ...real, esJson, esRaw, searchApi: { ...real.searchApi, ...saved } };
});
// The viewer is in Budapest (the test runs in UTC).
vi.mock("@/lib/search-discover", async (orig) => {
  const real = await orig<typeof import("@/lib/search-discover")>();
  return { ...real, viewerZone: () => "Europe/Budapest", shownZone: () => "Europe/Budapest" };
});

// Live polls again at once, not after 1.5 s: its tests wait on what arrives, never on the clock.
vi.mock("@/lib/search-tail", async (orig) => {
  const real = await orig<typeof import("@/lib/search-tail")>();
  return { ...real, afterPoll: (...a: Parameters<typeof real.afterPoll>) => {
    const next = real.afterPoll(...a);
    return "stop" in next ? next : { ...next, delay: 10 };
  } };
});

const cluster = { id: "c1", name: "logs", flavor: "elasticsearch" } as unknown as SearchCluster;

afterEach(() => {
  window.location.hash = "";
  vi.clearAllMocks();
});

it("shows a view's fields, its documents over time and its rows in the viewer's zone, and a field's top values as filters", async () => {
  const user = userEvent.setup();
  const hits = [
    { _index: "logs-web", _id: "1", _source: { "@timestamp": "2026-11-26T11:59:00Z", host: "web-1", message: "GET /cart 500" }, fields: { "@timestamp": [String(Date.UTC(2026, 10, 26, 11, 59))] } },
    { _index: "logs-web", _id: "2", _source: { "@timestamp": "2026-11-26T11:58:00Z", host: "web-2", message: "GET / 200" } },
  ];
  esJson.mockImplementation(async (_id: string, method: string, path: string) => {
    if (path.startsWith("/_resolve/index/")) return { indices: [{ name: "logs-web" }], aliases: [], data_streams: [] };
    if (path.startsWith("/logs-web/_field_caps")) {
      return { fields: { "@timestamp": { date: { type: "date", aggregatable: true } }, host: { keyword: { type: "keyword", aggregatable: true } }, message: { text: { type: "text", aggregatable: false } } } };
    }
    if (method === "POST" && path === "/logs-web/_search") return { aggregations: { sample: { doc_count: 2, top: { buckets: [{ key: "web-1", doc_count: 1 }, { key: "web-2", doc_count: 1 }] } } } };
    throw new Error(`unexpected ${method} ${path}`);
  });
  esRaw.mockImplementation(async () => {
    const value = { took: 3, hits: { total: { value: 2, relation: "eq" }, hits }, aggregations: { over_time: { buckets: [{ key: Date.UTC(2026, 10, 26, 11, 58), doc_count: 1 }, { key: Date.UTC(2026, 10, 26, 11, 59), doc_count: 1 }] } } };
    return { value, text: JSON.stringify(value) };
  });
  window.location.hash = "#discover?view=logs-web&col=host";
  render(<DiscoverTab cluster={cluster} onOpenConsole={vi.fn()} />);

  const fields = await screen.findByRole("complementary", { name: "Fields" });
  expect(await within(fields).findByText("message")).toBeInTheDocument();
  expect(await screen.findByText("web-2")).toBeInTheDocument();
  expect(screen.getByRole("list", { name: "Documents over time" }).children).toHaveLength(2);
  // The search is the view's: KQL and the range, by the field picked as its time field.
  const [, , path, body] = esRaw.mock.calls.at(-1)!;
  expect(path).toBe("/logs-web/_search");
  expect(body.query.bool.filter[1]).toEqual({ range: { "@timestamp": { gte: "now-24h" } } });
  expect(window.location.hash).toContain("tf=%40timestamp");

  // Times are the viewer's zone's, and switch to UTC.
  expect(screen.getByText("2026-11-26 12:59:00.000")).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: "Times in Europe/Budapest: show them in UTC" }));
  expect(screen.getByText("2026-11-26 11:59:00.000")).toBeInTheDocument();
  expect(localStorage.getItem("roll.search.discover.zone")).toBe("utc");

  // − leaves a value out with a filter pill (Kibana's), not an edit of the query.
  await user.click(within(fields).getByRole("button", { name: "host (keyword)" }));
  await user.click(await within(fields).findByRole("button", { name: "Filter out host: web-2" }));
  expect(screen.getByRole("list", { name: "Filters" })).toHaveTextContent("NOT host: web-2");
  expect(screen.getByRole("textbox", { name: "Query" })).toHaveValue("");
  await vi.waitFor(() => expect(esRaw.mock.calls.at(-1)![3].query.bool.must_not).toEqual([{ match_phrase: { host: "web-2" } }]));
  expect(window.location.hash).toContain("f=");
});

/** A cluster with one index, `logs-web`, its fields, and `esRaw` answering `hits` for every search. */
function fakeCluster(hits: (body: Record<string, unknown>, path: string) => unknown[]) {
  esJson.mockImplementation(async (_id: string, _method: string, path: string) => {
    if (path.startsWith("/_resolve/index/")) return { indices: [{ name: "logs-web" }, { name: "logs-api" }], aliases: [], data_streams: [] };
    if (path.includes("/_field_caps")) return { fields: { "@timestamp": { date: { type: "date", aggregatable: true } }, host: { keyword: { type: "keyword", aggregatable: true } } } };
    return {};
  });
  esRaw.mockImplementation(async (_id: string, _method: string, path: string, sent: Record<string, unknown> | string) => {
    const body = typeof sent === "string" ? JSON.parse(sent) : sent;
    const value = { took: 1, hits: { total: { value: 1, relation: "eq" }, hits: hits(body, path) }, aggregations: { over_time: { buckets: [] } } };
    return { value, text: JSON.stringify(value) };
  });
}

const doc = (id: string, at: number, host: string) => ({ _index: "logs-web", _id: id, _source: { "@timestamp": new Date(at).toISOString(), host }, fields: { "@timestamp": [String(at)] }, sort: [at, Number(id)] });
const T = Date.UTC(2026, 10, 26, 12, 0, 0);

it("opens a saved search from the URL, and saves the view as a new one or over the one opened", async () => {
  const user = userEvent.setup();
  fakeCluster(() => [doc("1", T, "web-1")]);
  const errors = { id: "ss_1", name: "errors", search: { view: "logs-api", time_field: "@timestamp", mode: "kql", query: "status >= 500", filters: [], range: { last: "1h" }, columns: ["host"], sort: null }, made_by: "ana", created_at: 1, updated_at: 1 };
  saved.savedSearch.mockResolvedValue(errors);
  saved.savedSearches.mockResolvedValue({ saved_searches: [errors] });
  saved.updateSavedSearch.mockImplementation(async (_c: string, id: string, change: { search: unknown }) => ({ ...errors, id, search: change.search }));
  saved.saveSearch.mockImplementation(async (_c: string, name: string, search: unknown) => ({ ...errors, id: "ss_2", name, search }));
  window.location.hash = "#discover?saved=ss_1";
  render(<DiscoverTab cluster={cluster} onOpenConsole={vi.fn()} />);

  expect(await screen.findByRole("textbox", { name: "Query" })).toHaveValue("status >= 500");
  await vi.waitFor(() => expect(screen.getByRole("combobox", { name: "View" })).toHaveValue("logs-api"));
  expect(saved.savedSearch).toHaveBeenCalledWith("c1", "ss_1");
  await vi.waitFor(() => expect(window.location.hash).toMatch(/^#discover\?saved=ss_1&view=logs-api/));
  await user.click(screen.getByRole("button", { name: "Saved searches" }));
  expect(await screen.findByRole("button", { name: "Open errors" })).toBeInTheDocument();
  // Unchanged, there's nothing to save over it.
  expect(screen.getByRole("button", { name: "Save to errors" })).toBeDisabled();

  await user.clear(screen.getByRole("textbox", { name: "Query" }));
  await user.type(screen.getByRole("textbox", { name: "Query" }), "status >= 400{Enter}");
  await user.click(screen.getByRole("button", { name: "Save to errors" }));
  expect(saved.updateSavedSearch).toHaveBeenCalledWith("c1", "ss_1", { search: expect.objectContaining({ view: "logs-api", query: "status >= 400", range: { last: "1h" } }) });

  await user.type(screen.getByRole("textbox", { name: "Saved search name" }), "4xx and 5xx{Enter}");
  expect(saved.saveSearch).toHaveBeenCalledWith("c1", "4xx and 5xx", expect.objectContaining({ query: "status >= 400", columns: ["host"] }));
  expect(screen.getByRole("button", { name: "Saved searches" })).toHaveTextContent("4xx and 5xx");
});

it("shows a document among the ones just before and after it in time, with the filters and not the query", async () => {
  const user = userEvent.setup();
  fakeCluster((body, path) => {
    if (path === "/logs-web/_search" && (body.query as { ids?: unknown }).ids) return [doc("5", T, "anchor-host")];
    if (body.search_after) {
      const asc = JSON.stringify(body.sort).includes('"asc"');
      const [at] = body.search_after as number[];
      // Five newer a second apart (newer-1 … newer-5, then 6 … 10), one older.
      const n = (k: number) => (at - T) / 1000 + k;
      return asc ? [1, 2, 3, 4, 5].map((k) => doc(String(100 + n(k)), at + 1000 * k, `newer-${n(k)}`)) : [doc("4", T - 1000, "older-host")];
    }
    return [doc("5", T, "anchor-host")];
  });
  window.location.hash = `#discover?view=logs-web&col=host&q=status+%3E%3D+500&f=${encodeURIComponent('["host","anchor-host",false]')}`;
  render(<DiscoverTab cluster={cluster} onOpenConsole={vi.fn()} />);

  await user.click(await screen.findByText("anchor-host", { selector: "td" }));
  await user.click(await screen.findByRole("button", { name: "Surrounding documents" }));
  const around = await screen.findByRole("region", { name: "Surrounding documents" });
  await within(around).findByText("older-host");
  const rows = () => within(around).getAllByRole("row").slice(1).map((r) => r.textContent?.replace(/^.*\.\d{3}/, ""));
  expect(rows()).toEqual(["newer-5", "newer-4", "newer-3", "newer-2", "newer-1", "anchor-host", "older-host"]);
  expect(within(around).getAllByRole("row").find((r) => r.getAttribute("aria-current"))).toHaveTextContent("anchor-host");
  // Both sides search after the anchor's own sort values, exactly as sent, over every time.
  const after = () => esRaw.mock.calls.map((c) => c[3]).filter((b) => typeof b === "string" && b.includes("search_after"));
  expect(after()).toHaveLength(2);
  expect(after().every((b) => b.startsWith(`{"search_after":[${T},5],`))).toBe(true);
  expect(after().map((b) => JSON.parse(b).query)).toEqual([0, 1].map(() => ({ bool: { filter: [{ exists: { field: "@timestamp" } }, { match_phrase: { host: "anchor-host" } }] } })));

  // Five more newer asks that side alone, after the newest shown.
  await user.click(within(around).getByRole("button", { name: "5 more newer" }));
  await within(around).findByText("newer-10");
  expect(after()).toHaveLength(3);
  expect(after()[2]).toContain(`"search_after":[${T + 5000},105]`);
  expect(rows().slice(0, 2)).toEqual(["newer-10", "newer-9"]);
  expect(rows()).toHaveLength(12);

  await user.click(within(around).getByRole("button", { name: "Documents" }));
  expect(screen.queryByRole("region", { name: "Surrounding documents" })).not.toBeInTheDocument();
});

it("draws a field over the whole query and range, with its statistics, from the sidebar", async () => {
  const user = userEvent.setup();
  fakeCluster(() => [doc("1", T, "web-1")]);
  const answers = esJson.getMockImplementation()!;
  esJson.mockImplementation(async (id: string, method: string, path: string, body: { aggs?: Record<string, unknown> }) => {
    if (body?.aggs?.bars) {
      return { hits: { total: { value: 200 } }, aggregations: { bars: { sum_other_doc_count: 20, buckets: [{ key: "web-1", doc_count: 120 }, { key: "web-2", doc_count: 30 }] }, distinct: { value: 4 }, missing: { doc_count: 30 } } };
    }
    if (body?.aggs?.sample) return { aggregations: { sample: { doc_count: 1, top: { buckets: [{ key: "web-1", doc_count: 1 }] } } } };
    return answers(id, method, path, body);
  });
  const onOpenConsole = vi.fn();
  window.location.hash = "#discover?view=logs-web";
  render(<DiscoverTab cluster={cluster} onOpenConsole={onOpenConsole} />);

  const fields = await screen.findByRole("complementary", { name: "Fields" });
  await user.click(await within(fields).findByRole("button", { name: "host (keyword)" }));
  await user.click(await within(fields).findByRole("button", { name: "Visualize" }));
  const chart = await screen.findByRole("region", { name: "Chart of host" });
  expect(await within(chart).findByRole("list", { name: "Top values of host" })).toHaveTextContent("web-1120 60%");
  expect(chart).toHaveTextContent("200 documents · present in 85% · 4 distinct");
  // The request goes to the cluster, and opens in the console.
  await user.click(within(chart).getByRole("button", { name: "Request" }));
  await user.click(within(chart).getByRole("button", { name: /Console/ }));
  expect(onOpenConsole.mock.calls[0][0]).toMatch(/^POST \/logs-web\/_search\n[\s\S]*"cardinality"/);
});

it("follows a view live from the URL: new documents arrive at the top, read with an overlap and no histogram", async () => {
  // The first poll finds web-1; every later one (from 10 s behind it) web-2 too, and web-1 again.
  fakeCluster((body) => (JSON.stringify(body).includes(`"gte":${T - 10_000}`) ? [doc("2", T + 1000, "web-2"), doc("1", T, "web-1")] : [doc("1", T, "web-1")]));
  window.location.hash = "#discover?view=logs-web&tf=%40timestamp&range=15m&col=host&live=1";
  render(<DiscoverTab cluster={cluster} onOpenConsole={vi.fn()} />);

  expect(await screen.findByText("web-1")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: /Live/ })).toHaveAttribute("aria-pressed", "true");
  expect(await screen.findByText("web-2")).toBeInTheDocument();
  const rows = screen.getAllByRole("row").slice(1);
  expect(rows.map((r) => r.textContent)).toEqual([expect.stringContaining("web-2"), expect.stringContaining("web-1")]);
  expect(rows[0]).toHaveClass("rise");
  // Polls only: no page of the range with its histogram; a later one reads from 10 s behind the
  // newest row, leaving the rows shown out by id.
  const bodies = esRaw.mock.calls.map((c) => JSON.stringify(c[3]));
  expect(bodies.every((b) => !b.includes('"aggs"'))).toBe(true);
  expect(bodies.some((b) => b.includes(`{"range":{"@timestamp":{"gte":${T - 10_000},"format":"epoch_millis"}}}`) && b.includes('{"term":{"_index":"logs-web"}},{"ids":{"values":["1"]}}'))).toBe(true);
  // web-2 shows as soon as the poll that read it returns; the next poll (1.5 s on) leaves out both.
  await waitFor(() => expect(JSON.stringify(esRaw.mock.calls.at(-1)?.[3])).toContain('{"term":{"_index":"logs-web"}},{"ids":{"values":["2","1"]}}'), { timeout: 3_000 });
  expect(window.location.hash).toContain("live=1");
});

it("marks a burst Live couldn't read in full with a gap row that opens the range as ordinary Discover", async () => {
  const user = userEvent.setup();
  fakeCluster(() => []);
  // After web-1, a burst: the next poll's 4 pages all full, a millisecond apart from a minute later
  // down; then nothing new, so the gap row holds still while it's read.
  let burstPages = 0;
  esRaw.mockImplementation(async (_id: string, _m: string, _path: string, sent: Record<string, unknown> | string) => {
    const text = typeof sent === "string" ? sent : JSON.stringify(sent);
    const body = JSON.parse(text) as { size: number };
    let hits: unknown[];
    let total = 1;
    if (body.size === 0) [hits, total] = [[], 2400];
    else if (!text.includes(`"gte":${T - 10_000}`)) hits = [doc("1", T, "web-1")];
    else {
      // The newest 100 not left out by id.
      const out = new Set([...text.matchAll(/"ids":\{"values":(\[[^\]]*\])\}/g)].flatMap((m) => JSON.parse(m[1]) as string[]));
      hits = [];
      if (burstPages++ < 4) for (let at = T + 60_000; hits.length < 100; at--) if (!out.has(String(at))) hits.push(doc(String(at), at, "burst"));
    }
    const value = { took: 1, hits: { total: { value: total, relation: "eq" }, hits } };
    return { value, text: JSON.stringify(value) };
  });
  window.location.hash = "#discover?view=logs-web&tf=%40timestamp&range=15m&col=host&live=1";
  render(<DiscoverTab cluster={cluster} onOpenConsole={vi.fn()} />);

  expect(await screen.findByText("web-1")).toBeInTheDocument();
  // 2,400 in the range, less web-1 and the burst's oldest line read, both shown.
  const gap = (await screen.findByText(/Lines not shown \(2,398 in that range\) between/)).closest("tr")!;
  // It sits between the burst's oldest row read and web-1 (DOM steps: role queries over 400 rows are slow).
  expect(gap.previousElementSibling).toHaveTextContent("burst");
  expect(gap.nextElementSibling).toHaveTextContent("web-1");

  await user.click(within(gap).getByRole("button", { name: "Open in Discover" }));
  // From the newest row before the burst (the cursor) to the burst's oldest line read, inclusive.
  await vi.waitFor(() => expect(window.location.hash).toMatch(new RegExp(`range=${T}-\\d+`)));
  expect(window.location.hash).not.toContain("live=1");
});
