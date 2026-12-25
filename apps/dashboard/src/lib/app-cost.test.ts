import { expect, it } from "vitest";
import { costSaid } from "./app-cost";

it("never says less than an app can cost, and nothing frightening to somebody on Free", () => {
  const quote = { month: { least: 0, most: 63.12 }, scales_to_zero: true };
  expect(costSaid(quote, false).parts).toEqual(["$0 asleep", "at most $64 a month"]);
  expect(costSaid(quote, false, 2).parts[1]).toBe("at most $127 a month");
  expect(costSaid({ month: { least: 7.6, most: 7.6 }, scales_to_zero: false }, false).parts).toEqual(["at most $7.60 a month"]);
  expect(costSaid(quote, true)).toEqual({ parts: ["$0 on Free"], more: "Free is never charged. On a paid plan: $0 asleep, at most $64 a month." });
});
