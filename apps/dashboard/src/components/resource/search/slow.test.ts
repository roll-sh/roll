import { expect, it } from "vitest";
import { again, because, limitOf, limitTo, lineOf, msOf, slowOf } from "./slow";

const line = (took: string, source?: unknown, more = {}) => ({ "@timestamp": "2026-12-24T03:27:36.664Z", "log.level": "WARN", "log.logger": "index.search.slowlog.query", "elasticsearch.index.name": "products", "elasticsearch.shard.id": 0, "elasticsearch.slowlog.took": took, "elasticsearch.slowlog.took_millis": 0, ...(source !== undefined && { "elasticsearch.slowlog.source": typeof source === "string" ? source : JSON.stringify(source) }), ...more });

it("puts the same search together whatever it looks for, and is found again once its text is there", () => {
  const texts = [line("1.2s", { query: { match: { name: "wool" } } }), line("800ms", { query: { match: { name: "mug" } } }), line("2s", { query: { match: { brand: "Fjell" } } })];
  const shown = slowOf(texts);
  expect(shown.map((s) => [s.longest, s.each.length])).toEqual([[2000, 1], [1200, 2]]);
  const hidden = slowOf(texts.map(({ "elasticsearch.slowlog.source": _, ...l }) => l as ReturnType<typeof line>));
  expect(hidden).toHaveLength(1);
  expect(hidden[0].each.map((o) => o.id)).toEqual(expect.arrayContaining(shown.map((s) => s.id)));
  expect(lineOf('{"query":{"match":{"name":"wool"}},"size":5}')).toBe('query: { match: { name: "wool" } }, size: 5');
  expect(msOf("129.9micros")).toBeCloseTo(0.1299);
});

it("says why a search is slow only where it shows", () => {
  const why = (q: unknown) => because("query", JSON.stringify(q));
  expect(why({ query: { bool: { must: [{ wildcard: { name: { value: "*coat" } } }] } } })).toContain("every word in name");
  expect(why({ query: { query_string: { query: "brand:*ell" } } })).toContain("how they end");
  expect(why({ query: { query_string: { query: "*" } } })).toBe("");
  expect(why({ query: { wildcard: { name: "coat*" } } })).toBe("");
  expect(why({ from: 3000, query: { match_all: {} } })).toContain("3,000");
  expect(why({ size: 0, aggs: { b: { terms: { field: "brand", size: 5000 } } } })).toContain("5,000 groups");
  expect(why({ query: { match: { name: "wool" } } })).toBe("");
  expect(because("query", '{"query":{"wildcard":{"na')).toBe("");
});

it("never writes a document again, nor half a search", () => {
  const [write] = slowOf([line("300ms", { name: "Mug" }, { "log.logger": "index.indexing.slowlog.index", "elasticsearch.slowlog.id": "a/1" })]);
  expect(again(write, write.each[0])).toBe("GET /products/_doc/a%2F1\n");
  const [cut] = slowOf([line("300ms", '{"query":{"terms":{"brand":["a","b')]);
  expect(again(cut, cut.each[0])).toBeUndefined();
});

it("reads and sets one limit for each kind", () => {
  const made = (index: object) => JSON.stringify({ products: { settings: { index } } });
  expect(limitOf(made({ search: { slowlog: { threshold: { query: { warn: "2s", info: "500ms" }, fetch: { warn: "-1" } } } } }), "search")).toBe(500);
  expect(limitOf(made({}), "write")).toBeUndefined();
  expect(limitTo("write", 200)).toEqual({ "index.indexing.slowlog.threshold.index.warn": "200ms", "index.indexing.slowlog.threshold.index.info": null, "index.indexing.slowlog.threshold.index.debug": null, "index.indexing.slowlog.threshold.index.trace": null });
});
