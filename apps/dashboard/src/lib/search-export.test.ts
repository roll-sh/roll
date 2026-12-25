import { expect, it } from "vitest";
import { initialState, type DiscoverState } from "./search-discover";
import { csvField, exportHeader, exportLine, exportPages, type ExportHit } from "./search-export";

const view: DiscoverState = { ...initialState("elasticsearch"), view: "logs-*", timeField: "@timestamp", query: "level: error", range: { last: "15m" }, columns: ["message", "http.status"] };

it("pages an export with search_after from the cluster's own sort text, at an inclusive edge, in a range pinned on the cluster's clock, to the cap", async () => {
  const bodies: string[] = [];
  // Three documents tie on their time: a page edge among them must neither skip nor repeat one.
  const at = [5, 5, 5, 4, 4, 3, 2];
  const docs: ExportHit[] = at.map((t, i) => ({ _index: "logs-a", _id: String(i), sortText: `[${t}000,${i}]`, source: "{}" }));
  const search = async (body: Record<string, unknown> | string) => {
    const text = typeof body === "string" ? body : JSON.stringify(body);
    bodies.push(text);
    const after = /"search_after":\[(\d+),(-?\d+)\]/.exec(text);
    const size = Number(/"size":(\d+)/.exec(text)![1]);
    // Time newest first, then `_doc` ascending.
    const rest = after ? docs.filter((d) => {
      const [t, n] = JSON.parse(d.sortText!) as number[];
      return t < Number(after[1]) || (t === Number(after[1]) && n > Number(after[2]));
    }) : docs;
    return { hits: rest.slice(0, size), value: after ? {} : { aggregations: { pin: { buckets: [{ from: 1_000, to: 9_000 }] } } } };
  };
  const pages: string[][] = [];
  for await (const p of exportPages(view, search, { page: 3 })) pages.push(p.map((h) => h._id));
  expect(pages.flat()).toEqual(["0", "1", "2", "3", "4", "5", "6"]);
  // The first page reads the view's own range up to the cluster's now and asks what those were.
  expect(bodies[0]).toContain('{"range":{"@timestamp":{"gte":"now-15m"}}},{"range":{"@timestamp":{"lte":"now"}}}');
  expect(bodies[0]).toContain('"date_range":{"field":"@timestamp","format":"epoch_millis","ranges":[{"from":"now-15m","to":"now"}]}');
  expect(bodies[0]).toContain('"_source":["message","http.status"]');
  // Later pages read between the cluster's numbers, from the last time again (`_doc` -1): the ties
  // already written are dropped, and a page of nothing but them goes on strictly after the last.
  expect(bodies[1]).toContain('"search_after":[5000,-1]');
  // Past them from one below the last `_doc`: another shard's document of that number isn't skipped.
  expect(bodies[2]).toContain('"search_after":[5000,1]');
  for (const b of bodies.slice(1)) expect(b).toContain('{"range":{"@timestamp":{"gte":1000,"lte":9000,"format":"epoch_millis"}}}');

  // The cap stops it mid-page, and a cancel between pages.
  const capped: number[] = [];
  for await (const p of exportPages(view, search, { page: 3, max: 4 })) capped.push(p.length);
  expect(capped.reduce((a, b) => a + b, 0)).toBe(4);
  let n = 0;
  for await (const _ of exportPages(view, search, { page: 3, stop: () => n++ > 0 })) void _;
  expect(n).toBe(2);
});

it("writes both of two documents that share an id under two routings, where a page ends between them", async () => {
  const docs: ExportHit[] = ["north", "south", "west"].map((r, i) => ({ _index: "orders", _id: "1", _routing: r, sortText: `[5000,${i}]`, source: "{}" }));
  const written = async (s: DiscoverState) => {
    const all: (string | undefined)[] = [];
    const search = async (body: Record<string, unknown> | string) => {
      const b = (typeof body === "string" ? JSON.parse(body) : body) as { search_after?: number[]; from?: number; size: number };
      const rest = b.search_after ? docs.filter((_, i) => i > b.search_after![1]) : docs.slice(b.from ?? 0);
      return { hits: rest.slice(0, b.size), value: {} };
    };
    for await (const p of exportPages(s, search, { page: 1 })) all.push(...p.map((h) => h._routing));
    return all;
  };
  expect(await written(view)).toEqual(["north", "south", "west"]);
  expect(await written({ ...view, timeField: null })).toEqual(["north", "south", "west"]);
});

it("writes the visible columns as CSV a spreadsheet won't run, or as NDJSON with the values as the document has them", () => {
  const h: ExportHit = { _index: "logs-a", _id: "1", source: '{"message":"=HYPERLINK(\\"x\\"), \\"quoted\\"","http":{"status":500},"user":"a"}', fields: { "@timestamp": ["1764849600123"] } };
  // A byte order mark, so Excel reads UTF-8; `@timestamp` as it is, a header that reads as a call guarded.
  expect(exportHeader("csv", ["@timestamp", "message", "http.status"])).toBe("\uFEFF@timestamp,message,http.status\r\n");
  expect(exportHeader("csv", ["@SUM(1+1)"])).toBe("\uFEFF'@SUM(1+1)\r\n");
  expect(exportLine("csv", h, view)).toBe(`2025-12-04T12:00:00.123Z,"'=HYPERLINK(""x""), ""quoted""",500\r\n`);
  expect(exportLine("ndjson", h, view)).toBe('{"@timestamp":"2025-12-04T12:00:00.123Z","message":"=HYPERLINK(\\"x\\"), \\"quoted\\"","http.status":500}\n');
  // No columns: the whole document, one line.
  expect(exportLine("ndjson", { ...h, source: '{\n  "a": 1\n}' }, { ...view, columns: [] })).toBe('{"a":1}\n');
  expect(exportLine("csv", { ...h, source: '{"message":"-x","http":{"status":-1}}' }, view)).toBe("2025-12-04T12:00:00.123Z,'-x,-1\r\n");
  expect(csvField("plain")).toBe("plain");
});
