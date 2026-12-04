import { expect, it } from "vitest";
import { initialState, type DiscoverState } from "./search-discover";
import { csvField, exportHeader, exportLine, exportPages, type ExportHit } from "./search-export";

const STARTED = Date.UTC(2026, 11, 4, 12, 0, 0);
const view: DiscoverState = { ...initialState("elasticsearch"), view: "logs-*", timeField: "@timestamp", query: "level: error", range: { last: "15m" }, columns: ["message", "http.status"] };

it("pages an export with search_after from the cluster's own sort text, in a range pinned at its start, to the cap", async () => {
  const bodies: (Record<string, unknown> | string)[] = [];
  // 7 documents, 3 a page; the sort values are past 2^53, so only their text is exact.
  const docs: ExportHit[] = Array.from({ length: 7 }, (_, i) => ({ _index: "logs-a", _id: String(i), sortText: `[1733313600000000${i},${i}]`, source: "{}" }));
  const search = async (body: Record<string, unknown> | string) => {
    bodies.push(body);
    const text = typeof body === "string" ? body : JSON.stringify(body);
    const after = /"search_after":\[1733313600000000(\d),/.exec(text);
    const from = after ? Number(after[1]) + 1 : 0;
    const size = (typeof body === "string" ? JSON.parse(body.replace(/"search_after":\[[^\]]*\],/, "")) : body).size as number;
    return docs.slice(from, from + size);
  };
  const pages: string[][] = [];
  for await (const p of exportPages(view, search, { started: STARTED, page: 3 })) pages.push(p.map((h) => h._id));
  expect(pages).toEqual([["0", "1", "2"], ["3", "4", "5"], ["6"]]);
  expect(typeof bodies[0]).toBe("object");
  expect(bodies[1]).toContain('"search_after":[17333136000000002,2]');
  // Every page reads the same window: from 15 minutes before the start to the start.
  for (const b of bodies) expect(typeof b === "string" ? b : JSON.stringify(b)).toContain(`{"range":{"@timestamp":{"gte":${STARTED - 15 * 60_000},"lt":${STARTED},"format":"epoch_millis"}}}`);
  expect(JSON.stringify(bodies[0])).toContain('"_source":["message","http.status"]');

  // The cap stops it mid-page, and a cancel between pages.
  const capped: number[] = [];
  for await (const p of exportPages(view, search, { started: STARTED, page: 3, max: 4 })) capped.push(p.length);
  expect(capped).toEqual([3, 1]);
  let n = 0;
  for await (const _ of exportPages(view, search, { started: STARTED, page: 3, stop: () => n++ > 0 })) void _;
  expect(n).toBe(2);
});

it("writes the visible columns as CSV a spreadsheet won't run, or as NDJSON with the values as the document has them", () => {
  const h: ExportHit = { _index: "logs-a", _id: "1", source: '{"message":"=HYPERLINK(\\"x\\"), \\"quoted\\"","http":{"status":500},"user":"a"}', fields: { "@timestamp": ["1764849600123"] } };
  expect(exportHeader("csv", ["@timestamp", "message", "http.status"])).toBe("@timestamp,message,http.status\r\n");
  expect(exportLine("csv", h, view)).toBe(`2025-12-04T12:00:00.123Z,"'=HYPERLINK(""x""), ""quoted""",500\r\n`);
  expect(exportLine("ndjson", h, view)).toBe('{"@timestamp":"2025-12-04T12:00:00.123Z","message":"=HYPERLINK(\\"x\\"), \\"quoted\\"","http.status":500}\n');
  // No columns: the whole document, one line.
  expect(exportLine("ndjson", { ...h, source: '{\n  "a": 1\n}' }, { ...view, columns: [] })).toBe('{"a":1}\n');
  expect(exportLine("csv", { ...h, source: '{"message":"-x","http":{"status":-1}}' }, view)).toBe("2025-12-04T12:00:00.123Z,'-x,-1\r\n");
  expect(csvField("plain")).toBe("plain");
});
