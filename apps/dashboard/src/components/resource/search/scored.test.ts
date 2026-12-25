import { describe, expect, it } from "vitest";
import { defaultConfig } from "@/lib/search-playground";
import { configurationOf, madeFrom, outcome, ratedIn, scoreOf, verdict, withRated } from "./scored";

const offer = { text: ["name"], semanticText: [], denseVector: ["about"] };

describe("a way of searching that's scored", () => {
  it("is what it sends, without what scoring refuses", () => {
    expect(configurationOf("now", defaultConfig("keyword", offer, []), "products")).toEqual({ name: "now", request: { query: { multi_match: { query: "{{query}}", fields: ["name"] } } } });
    const own = { ...defaultConfig("raw", offer, []), raw: 'POST /products/_search\n{"size":3,"aggs":{"a":{}},"query":{"match":{"name":"{{query}}"}}}' };
    expect(configurationOf("now", own, "products")).toEqual({ name: "now", request: { query: { match: { name: "{{query}}" } } } });
    expect(configurationOf("change", { ...own, raw: '{"template":{"id":"shop"}}' }, "products")).toEqual({ name: "change", template: { id: "shop" } });
  });
  it("says why it can't be", () => {
    const said = (cfg: Parameters<typeof configurationOf>[1]) => {
      try {
        configurationOf("now", cfg, "products");
        return "";
      } catch (e) {
        return (e as Error).message;
      }
    };
    expect(said(defaultConfig("semantic", offer, [{ kind: "knn", field: "about", inferenceId: "e5" }]))).toContain("about");
    expect(said({ ...defaultConfig("raw", offer, []), raw: 'POST /products/_search\n{"query":{"match_all":{}}}' })).toContain("{{query}}");
  });
});

describe("rated searches", () => {
  it("take new ratings over old ones and keep the rest", () => {
    const all = ratedIn("query,_id,rating\ncoat,1,3\ncoat,2,1\nmug,9,3\n");
    expect(withRated(all, " coat ", [{ _id: "2", rating: 0 }, { _id: "5", rating: 3 }])).toEqual([
      { query: "coat", ratings: [{ _id: "1", rating: 3 }, { _id: "2", rating: 0 }, { _id: "5", rating: 3 }] },
      { query: "mug", ratings: [{ _id: "9", rating: 3 }] },
    ]);
  });
  it("made from clicks go after a while, the others stay", () => {
    expect(madeFrom({ name: "a", index: "roll-judgments-a", source: "clicks", built_at: 0, clicks: { index: "products" } }).says).toBe("From clicks in products");
    expect(madeFrom({ name: "a", index: "roll-judgments-a", source: "clicks", built_at: 86_400_000 }).until).toBe(31 * 86_400_000);
    expect(madeFrom({ name: "a", index: "roll-judgments-a", source: "manual", built_at: 5 }).until).toBeUndefined();
  });
});

describe("what a result says", () => {
  it("never calls a difference that isn't sure", () => {
    expect(verdict({ p_value: 0.2, state: "not_yet_significant", difference: 0.04 }, "clicks").says).toBe("No clear difference yet");
    expect(verdict({ p_value: 0.01, state: "significant", difference: -0.04 }, "clicks")).toEqual({ says: "Fewer clicks", sure: "fewer" });
    expect(verdict(undefined, "clicks").sure).toBeUndefined();
  });
  it("reads a score out of 100", () => {
    expect(scoreOf(0.8241)).toBe("82.4");
    const c = { baseline: "now", candidate: "change", better: 1, worse: 2, unchanged: 0, better_queries: [], worse_queries: [] };
    expect(outcome({ ...c, difference: -0.0312 })).toBe("The change is worse by 3.1.");
    expect(outcome({ ...c, difference: 0 })).toContain("Even");
  });
});
