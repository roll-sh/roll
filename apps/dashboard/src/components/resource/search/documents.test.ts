import { expect, it } from "vitest";
import { formatJson } from "@/lib/search-docs";
import { changesOf, merged } from "./conflict";
import { leaves, searchFor } from "./documents";

it("asks for the newest first within the range, and for what a change needs so that nobody else's is written over", () => {
  const asked = { words: " price:>40 ", sort: null, time: "updated", range: { last: "24h" as const } };
  const first = searchFor(asked, 0);
  expect(first.query).toMatchObject({ bool: { must: [{ query_string: { query: "price:>40" } }], filter: [{ range: { updated: {} } }] } });
  expect(first.sort).toEqual([{ updated: "desc" }]);
  expect(first.seq_no_primary_term).toBe(true);
  expect(searchFor(asked, 50).aggs).toBeUndefined();
});

it("offers as columns only what a document holds", () => {
  const f = (name: string, type: string) => ({ name, type });
  expect(leaves([f("name", "text"), f("name.keyword", "keyword"), f("size", "object"), f("size.width", "float")])).toEqual(["name", "size.width"]);
});

it("shows what somebody else changed meanwhile, and puts only that into what was typed", () => {
  const base = '{"name":"Mug","price":12,"size":{"w":8,"h":9},"sold":9007199254740993}';
  const yours = '{"name":"Mug, 30 cl","price":13,"size":{"w":8,"h":9},"sold":9007199254740993}';
  const theirs = '{"name":"Mug","price":14,"size":{"w":8,"h":10},"sold":9007199254740995,"new":true}';
  expect(changesOf(base, yours, theirs)).toEqual([
    { name: "price", theirs: "14", yours: "13", both: true },
    { name: "size.h", theirs: "10", yours: "9", both: false },
    { name: "sold", theirs: "9007199254740995", yours: "9007199254740993", both: false },
    { name: "new", theirs: "true", yours: undefined, both: false },
  ]);
  expect(formatJson(merged(base, yours, theirs), 0)).toBe('{"name":"Mug, 30 cl","price":13,"size":{"w":8,"h":10},"sold":9007199254740995,"new":true}');
});
