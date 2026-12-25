import { expect, it } from "vitest";
import { emptyDraft, type QueryRule } from "@/lib/search-relevance";
import { missing, nameProblem, readersOf, readsOf, sides, whenOf, withRule } from "./words";

const rule = (rule_id: string, more: Partial<QueryRule> = {}): QueryRule => ({ rule_id, type: "pinned", criteria: [{ type: "exact", metadata: "query_string", values: ["raincoat"] }], actions: { ids: ["p-1"] }, ...more });

it("which index reads which list, and which keeps what's searched for", () => {
  const all = readsOf({
    products: { settings: { "index.analysis.filter.same.synonyms_set": "shop", "index.roll.analytics.enabled": "true", "index.roll.suggestions.enabled": "true" } },
    reviews: { settings: { "index.analysis.filter.same.type": "synonym_graph" } },
    "products-suggestions-1700000000000": { settings: { "index.roll.suggestions.source": "products", "index.roll.analytics.enabled": "true" } },
    ".mine": { settings: {} },
  });
  expect(all.map((r) => [r.index, r.keeps, r.suggests])).toEqual([["products", true, true], ["reviews", false, false]]);
  expect(readersOf(all, "shop")).toEqual(["products"]);
});

it("a rule in words, and an escaped comma is part of a word", () => {
  expect(sides("a\\,b, c => d")).toEqual({ from: ["a,b", "c"], to: ["d"] });
  expect(whenOf(rule("a"))).toBe("raincoat");
  expect(whenOf(rule("a", { criteria: [{ type: "always" }] }))).toBe("Every search");
  expect(whenOf(rule("a", { criteria: [{ type: "prefix", metadata: "query_string", values: ["rain"] }, { type: "exact", metadata: "country", values: ["se", "no"] }] }))).toBe("starts with rain, and country is exactly se or no");
});

it("a changed rule keeps its place, and a new one goes last", () => {
  const all = [rule("a", { priority: 0 }), rule("b", { priority: 1 })];
  expect(withRule(all, rule("a", { type: "exclude" }))[0]).toMatchObject({ type: "exclude", priority: 0 });
  expect(withRule(all, rule("c")).at(-1)).toMatchObject({ rule_id: "c", priority: 2 });
  expect(withRule([rule("a")], rule("b")).at(-1)).not.toHaveProperty("priority");
});

it("a rule isn't sent before it says for what and what", () => {
  const d = emptyDraft("a");
  expect(missing(d)).toMatch(/searches for/);
  d.criteria[0].values = "raincoat";
  expect(missing(d)).toMatch(/comes first/);
  expect(missing({ ...d, ids: "p-1" })).toBeUndefined();
});

it("a new list never takes a name that's there, or one that apps couldn't write in an address", () => {
  expect(nameProblem("best", ["best", "summer"])).toBe("There's already one called best.");
  expect(nameProblem("Best of", [])).toMatch(/Small letters/);
  expect(nameProblem("winter", ["best", "summer"])).toBeUndefined();
});
