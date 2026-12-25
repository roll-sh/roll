import { describe, expect, it } from "vitest";
import { tableOf, wholeOf } from "./answered";
import { doesOf, fits, lostIn, namedOut, needsOf, requestAt, requestOf, requestsIn, tokensOf, Unsendable } from "./requests";

const one = (text: string) => requestOf(requestsIn(text)[0]);
const KNOWN = [{ name: "products", docs: 48_210 }, { name: "orders-1", docs: 4 }, { name: "orders-2", docs: 6 }, { name: "orders-live", docs: 9, stream: true }, { name: ".security-7", docs: 6 }];
const does = (text: string) => doesOf([one(text)], KNOWN);

const PAD = `# yesterday's
GET /products/_search
{
  "query": { "match_all": {} }
}

// never by itself
DELETE /orders-*
`;

describe("several requests in one text", () => {
  it("are found by their first lines, and the caret says which one is meant", () => {
    const all = requestsIn(PAD);
    expect(all.map((r) => r.text.split("\n")[0])).toEqual(["GET /products/_search", "DELETE /orders-*"]);
    expect(requestAt(all, 0)).toBe(all[0]);
    expect(requestAt(all, PAD.indexOf("match_all"))).toBe(all[0]);
    expect(requestAt(all, PAD.length)).toBe(all[1]);
    expect(tokensOf(PAD, [all[0]]).map((t) => t.text).join("")).toBe(PAD);
  });
  it("are sent without their notes, and with a text over some lines as JSON has it", () => {
    expect(one('POST /_query\n{\n  # ten\n  "query": """\n    FROM products\n    | LIMIT 10\n  """\n}').body).toContain('"FROM products\\n    | LIMIT 10"');
    expect(() => one('GET /products/_search\n{ "size": 1,, }')).toThrow(Unsendable);
  });
});

describe("what a request does", () => {
  it("only calls it reading when it is", () => {
    for (const r of ["GET /_cat/indices", "POST /products/_search\n{}", 'POST /_query\n{ "query": "FROM products" }', "POST /_ingest/pipeline/x/_simulate\n{}", 'POST /_plugins/_sql\n{ "query": "SELECT 1" }']) expect(does(r).says, r).toBe("");
    for (const r of ["PUT /products/_doc/_search\n{}", 'POST /_plugins/_sql\n{ "query": "DELETE FROM products" }', "POST /_something/new\n{}"]) expect(does(r).says, r).not.toBe("");
  });
  it("says what goes, with how much that is", () => {
    expect(does("DELETE /products").says).toBe("deletes the index products with its 48.2k documents");
    expect(does("DELETE /products").lost).toMatchObject([{ asks: "delete the index products", documents: true, word: "products", of: [{ name: "products" }] }]);
    expect(does('POST /products/_delete_by_query\n{ "query": { "match_all": {} } }').lost[0]).toMatchObject({ asks: "delete every document of products", word: undefined });
    expect(does('POST /products/_delete_by_query\n{ "query": { "term": { "brand": "Fjell" } } }').lost[0]).toMatchObject({ asks: "delete what matches in products", part: true });
    expect(does("DELETE /_index_template/logs").lost).toEqual([{ asks: "delete the template logs", yes: "Delete", by: 0 }]);
  });
  it("counts what a pattern takes away, and has it typed", () => {
    expect(does("DELETE /orders-*").lost[0]).toMatchObject({ asks: "delete 2 indexes that begin with orders-", of: [{ name: "orders-1" }, { name: "orders-2" }], word: "orders-*", pattern: "orders-*" });
    expect(does("POST /orders-*/_delete_by_query\n{}").lost[0]).toMatchObject({ asks: "delete every document of 3 indexes that begin with orders-", word: "orders-*" });
    expect(does("POST /_all/_close").lost[0]).toMatchObject({ asks: "close all 3 indexes", word: "_all" });
    expect(does("DELETE /_data_stream/orders-*").lost[0]).toMatchObject({ asks: "delete 1 data stream that orders-* names", word: "orders-*" });
    expect(does('POST /_aliases\n{ "actions": [{ "remove_index": { "index": "products" } }] }').lost[0]).toMatchObject({ asks: "delete the index products", word: "products" });
    // One that names nothing right now may name something a moment later.
    expect(does("DELETE /web-*").lost[0]).toMatchObject({ of: [], word: "web-*" });
    expect(doesOf([one("DELETE /web-*")]).lost[0]).toMatchObject({ asks: "delete the indexes that begin with web-", of: undefined });
  });
  it("is written out by name, on lines the engine takes", () => {
    expect(namedOut(one("DELETE /orders-*?timeout=5s"), ["orders-1", "orders-2"])).toBe("DELETE /orders-1,orders-2?timeout=5s");
    const lines = namedOut(one("DELETE /orders-*"), Array.from({ length: 400 }, (_, i) => `orders-2025.01.01-${i}`)).split("\n\n");
    expect(lines.length).toBe(3);
    expect(lines.flatMap((l) => l.slice(8).split(",")).length).toBe(400);
  });
  it("counts a bulk's lines", () => {
    expect(does('POST /products/_bulk\n{ "index": { "_id": "1" } }\n{ "delete": "this is a document" }\n{ "delete": { "_id": "2" } }').says).toBe("writes 1 document to products and deletes 1 document from products");
  });
});

it("takes what rolld takes, and an admin for whatever isn't known", () => {
  for (const [r, needs] of [
    ["GET /orders/_search?q=ana", ["contents"]],
    ["POST /orders,web-*,-web-old/_search", ["contents"]],
    ["POST /_query", ["contents"]],
    ["GET /orders/_mapping", []],
    ["PUT /orders/_doc/1", ["change"]],
    ["POST /orders/_update/1", ["change", "contents"]],
    ['POST /_bulk\n{ "delete": { "_index": "a", "_id": "1" } }', ["change", "manage", "contents"]],
    ["DELETE /orders", ["manage"]],
    ["GET /_security/api_key", ["manage", "contents"]],
    ["GET /orders,.security-7/_search", ["manage", "contents"]],
    ["GET /%2Esecurity-7/_search", ["manage", "contents"]],
    ["GET /orders/_search/", ["manage", "contents"]],
    ["DELETE /*", ["manage", "contents"]],
    ["PUT /orders/_settings", ["manage", "contents"]],
    ["GET /_cat/indices", ["manage", "contents"]],
  ] as const)
    expect(needsOf(one(r)), r).toEqual(needs);
});

it("finds what a pattern names", () => {
  expect(KNOWN.map((k) => k.name).filter((n) => fits("*,-orders-2", n))).toEqual(["products", "orders-1", "orders-live"]);
  expect(fits("*a*a*a*a*a*a*a*a*b", "a".repeat(5000))).toBe(false);
});

it("finds the place the engine names", () => {
  const text = 'GET /_cat/indices\n\nGET /products/_search\n{\n  "query": {\n    "mach": { "name": "x" }\n  }\n}';
  const r = requestOf(requestsIn(text)[1]);
  const { from, to } = lostIn(text, r, '{"error":{"root_cause":[{"type":"parsing_exception","reason":"unknown query [mach]","line":3,"col":13}]}}')!;
  expect(text.slice(from, to)).toBe("{");
  expect(text.slice(0, from).split("\n").length).toBe(6);
});

describe("an answer as rows", () => {
  it("has every document's fields, and no number loses a digit", () => {
    const t = tableOf('{"hits":{"total":{"value":10000,"relation":"gte"},"hits":[{"_index":"a","_id":"1","_score":1.5,"_source":{"n":12345678901234567890,"tags":["x","y"]}},{"_index":"a","_id":"2","_score":1.2,"_source":{"b":{"c":null}}}]}}')!;
    expect(t.columns.map((c) => c.name)).toEqual(["_id", "_score", "n", "tags", "b.c"]);
    expect(t.rows).toEqual([["1", "1.5", "12345678901234567890", "x, y", null], ["2", "1.2", null, null, null]]);
    expect(t).toMatchObject({ total: 10000, atLeast: true });
  });
  it("reads counts, ES|QL and lists", () => {
    expect(tableOf('{"hits":{"hits":[]},"aggregations":{"brand":{"buckets":[{"key":"Fjell","doc_count":3,"avg":{"value":9.50}}]}}}')).toMatchObject({ rows: [["Fjell", "3", "9.50"]], of: "groups" });
    expect(tableOf('{"columns":[{"name":"n","type":"long"}],"values":[[9007199254740993]]}')!.rows).toEqual([["9007199254740993"]]);
    expect(tableOf('[{"health":"green","index":"a"}]')!.columns.map((c) => c.name)).toEqual(["index", "health"]);
    expect(tableOf('{"acknowledged":true}')).toBeNull();
  });
});

it("reads what came whole of an answer that was cut off", () => {
  const body = JSON.stringify({ took: 3, hits: { total: { value: 9, relation: "eq" }, hits: [1, 2, 3].map((n) => ({ _id: `p${n}`, _source: { name: `a "],{" ${n}`, tags: ["x", "y"], price: 12 } })) }, aggregations: { by: { buckets: [{ key: "a", doc_count: 2 }] } } });
  const cutAt = (piece: string) => wholeOf(body.slice(0, body.indexOf(piece) + 2));
  // In the third one's tags: two are whole.
  expect(tableOf(cutAt('"y"],"price":12}}]'))!.rows.map((r) => r[0])).toEqual(["p1", "p2"]);
  // After the list, it's whole.
  expect(tableOf(cutAt("aggregations"))!.rows).toHaveLength(3);
  // The first one never came.
  expect(JSON.parse(cutAt('"_source"'))).toEqual({ took: 3, hits: { total: { value: 9, relation: "eq" } } });
  expect(wholeOf('"nothing')).toBe('"nothing');
});
