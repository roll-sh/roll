import { expect, it } from "vitest";
import { listsOf, lostWith, suggestionsOf } from "./searches-kept";

it("names what goes with an index's searches, and only what's made from them", () => {
  const indexes = ["shop-suggestions-1766500000000", "shop-suggestions-old", "shoes-suggestions-1766500000000", "shop"].map((index) => ({ index, docs: 312 }));
  const suggestions = suggestionsOf(indexes, ["shop"]);
  const lists = listsOf(
    [
      { name: "summer", index: "roll-judgments-summer", source: "clicks", ratings: 240, clicks: { index: "shop" } },
      { name: "ours", index: "roll-judgments-ours", source: "manual", ratings: 9 },
      { name: "shoes", index: "roll-judgments-shoes", source: "clicks", ratings: 3, clicks: { index: "shoes" } },
    ],
    ["shop"],
  );
  expect(lostWith({ searches: 1204, suggestions, lists })).toBe(
    "This is deleted: 1,204 searches of the last 30 days, the suggestions made from them (shop-suggestions, 312) and the rating list made from clicks (summer, 240 ratings). Apps that ask for shop-suggestions get an error from then on. It can't be undone.",
  );
  // What couldn't be read is still named.
  expect(lostWith({})).toBe("This is deleted: what was kept until now, the suggestions made from them and the rating lists made from clicks. It can't be undone.");
  expect(lostWith({ searches: 0, suggestions: [], lists: [] })).toBe("Nothing was kept in the last 30 days.");
});
