import { describe, expect, it } from "vitest";
import { ruleShape } from "@/lib/search-relevance";
import { freeSet, givingOf, inFields, meansSaid, ruleOf, setsOf, type Giving } from "./searches";

const made = (analysis: object, properties: object) => JSON.stringify({ products: { settings: { index: { analysis } }, mappings: { properties } } });

describe("a word and what it means", () => {
  it("is one rule, whatever is in the word", () => {
    expect(ruleOf("raincoat", " rain jacket , anorak,")).toBe("raincoat, rain jacket, anorak");
    expect(ruleOf("raincoat", " , ")).toBe("");
    expect(meansSaid("raincoat", " rain jacket , anorak,", false)).toBe("raincoat means rain jacket or anorak.");
    for (const word of ["a, b", "a => b", "a\\"]) expect(ruleShape(ruleOf(word, "c"))).toMatchObject({ kind: "equivalent", terms: [expect.any(String), "c"] });
  });
  it("goes in a list that searches read, not in one that's only there", () => {
    const filter = { same: { type: "synonym_graph", synonyms_set: "shop" }, old: { type: "synonym_graph", synonyms_set: "old" }, stem: { type: "stemmer" } };
    expect(setsOf(made({ filter, analyzer: { search: { filter: ["lowercase", "same"] } } }, {}))).toEqual(["shop"]);
    expect(setsOf(made({}, {}))).toEqual([]);
  });
});

describe("a first list of synonyms", () => {
  const title = { type: "text", fields: { keyword: { type: "keyword" } } };
  it("takes no list that's there", () => {
    expect(freeSet("products", [])).toBe("products");
    expect(freeSet("products", ["products", "products-2"])).toBe("products-3");
  });
  it("is followed by every field that's cut up as text is, which stay as they were otherwise", () => {
    const fields = { brand: { type: "keyword" }, title, about: { type: "text", analyzer: "english" }, seller: { type: "nested", properties: { name: { type: "text" }, id: { type: "keyword" } } } };
    const g = givingOf("products", made({}, fields), "shop.words") as Giving;
    expect(g.fields).toEqual(["title", "seller.name"]);
    expect(g.mapping).toEqual({ properties: { title: { ...title, search_analyzer: "shop_words_search" }, seller: { type: "nested", properties: { name: { type: "text", search_analyzer: "shop_words_search" } } } } });
    expect(g.settings["index.analysis.filter.shop_words_same.synonyms_set"]).toBe("shop.words");
    expect(g.back).toEqual(Object.fromEntries(Object.keys(g.settings).map((k) => [k, null])));
    expect(inFields(g.fields)).toBe("searches in title and seller.name");
  });
  it("leaves the index's own settings of that name alone", () => {
    const g = givingOf("products", made({ filter: { shop_same: { type: "stop" } } }, { title }), "shop") as Giving;
    expect(Object.keys(g.settings).every((k) => k.includes(".shop-2_"))).toBe(true);
  });
  it("says why it can't be done", () => {
    const no = (text: string) => (givingOf("products", text, "shop") as { no: string }).no;
    expect(no(made({}, { text: { type: "text", analyzer: "english" } }))).toMatch(/a way of its own/);
    expect(no(made({ analyzer: { default: { type: "english" } } }, { title }))).toMatch(/a way of its own/);
    expect(no(made({}, {}))).toMatch(/no text yet/);
    expect(no(made({ filter: { same: { synonyms_set: "words" } }, analyzer: { find: { filter: ["same"] } } }, { title: { ...title, search_analyzer: "find" } }))).toMatch(/follow words already/);
    expect(no(JSON.stringify({ ".ds-logs-1": { data_stream: "logs", mappings: { properties: { title } } } }))).toMatch(/data stream/);
  });
});
