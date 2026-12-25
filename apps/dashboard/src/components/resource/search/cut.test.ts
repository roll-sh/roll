import { expect, it } from "vitest";
import { cutsOf, spotsOf, verdict, type Token } from "./cut";

const spots = (...words: (string | string[])[]) => spotsOf(words.flatMap((w, position) => [w].flat().map((token): Token => ({ token, position, start_offset: 0, end_offset: 1, type: "word" }))));

it("says whether what's typed finds a text, with synonyms and with a value kept whole", () => {
  const kept = spots("linen", "shirt", "in", "blue");
  expect(verdict(kept, spots("shirt"), false)?.found).toBe(true);
  // Either of two at one place is enough.
  expect(verdict(kept, spots(["tee", "shirt"], "blue"), false)?.says).toContain("every word");
  expect(verdict(kept, spots("shirts"), false)).toEqual({ found: false, says: expect.stringContaining("The text says shirt,") });
  expect(verdict(kept, spots("blue", "coat"), false)?.says).toContain("1 of 2");
  expect(verdict(spots("Linen shirt"), spots("linen shirt"), true)?.says).toContain("Only upper and lower case differ");
  expect(verdict(kept, [], false)?.found).toBe(false);
});

it("knows what cuts a search where that isn't what cuts the document", () => {
  const { fields } = cutsOf(
    JSON.stringify({
      a: {
        mappings: { properties: { sku: { type: "keyword" }, note: { type: "text", index: false }, name: { type: "text", search_analyzer: "with_synonyms", fields: { raw: { type: "keyword" } } }, by: { properties: { bio: { type: "text" } } } } },
        settings: { index: { analysis: { analyzer: { default_search: {} } } } },
      },
    }),
    "a",
  );
  expect(fields.map((f) => [f.name, f.searched])).toEqual([["name", "with_synonyms"], ["by.bio", "default_search"], ["sku", undefined], ["name.raw", undefined]]);
});
