import { expect, it } from "vitest";
import { counted, moved, onlySearch, shown, type Answered } from "./compare";

it("sends searches and nothing else", () => {
  onlySearch({ method: "POST", path: "/products/_search" });
  onlySearch({ method: "GET", path: "/logs-*/_search?size=3" });
  for (const [method, path] of [["DELETE", "/products"], ["POST", "/products/_delete_by_query"], ["POST", "/_search"], ["POST", "/products/_doc"], ["PUT", "/products/_doc/1"]]) expect(() => onlySearch({ method, path }), path).toThrow("Only a search");
});

it("names the words that counted, of the best field only", () => {
  const w = (term: string, value: number) => ({ value, description: `weight(${term} in 12) [PerFieldSimilarity], result of:`, details: [{ value, description: "score(freq=1.0), computed as boost * idf * tf from:", details: [] }] });
  const e = { value: 3, description: "max of:", details: [{ value: 3, description: "sum of:", details: [w("name:linen", 2), w("Synonym(name:coat name:jacket)", 1)] }, w("description:linen", 0.5)] };
  expect(counted(e)).toEqual([{ field: "name", word: "linen", counts: 2 }, { field: "name", word: "coat or jacket", counts: 1 }]);
});

it("shows what was found in the name in the name", () => {
  const hit = { _index: "p", _id: "1", _score: 1, _source: { name: "Linen shirt", text: "Soft linen" }, highlight: { name: ["<em>Linen</em> shirt"], text: ["Soft <em>linen</em>"] } };
  expect(shown(hit, ["name", "text"])).toEqual({ title: "<em>Linen</em> shirt", says: [{ field: "text", text: "Soft <em>linen</em>" }] });
  // Found by its meaning, it's still called by its name.
  expect(shown({ ...hit, highlight: { about: ["Soft linen"] } }, ["about"]).title).toBe("Linen shirt");
});

it("says a document is only here for as far as was looked", () => {
  const side = (mode: string, hits: number) => ({ cfg: { mode }, hits: Array(hits).fill({}), inputs: { query: "rain", size: 10, vectors: {} } }) as unknown as Answered;
  const says = (other: Answered, here = side("keyword", 10)) => moved({ kind: "new" }, here, other)![1];
  expect(says(side("semantic", 10))).toBe("Not in the first 10 by meaning");
  expect(says(side("semantic", 4))).toBe("Not found by meaning");
  expect(says(side("keyword", 10))).toBe("Not in the first 10 on the other side");
});
