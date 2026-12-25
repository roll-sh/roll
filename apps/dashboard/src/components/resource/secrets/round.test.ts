import { expect, it } from "vitest";
import { roundOf, type Mark } from "./round";

const DAY = 86_400_000;
const mark = (spot: string, began: string, is: Mark["is"], at: number): Mark => ({ spot, began, is, at });

it("a place that got the value before this one isn't taken for done", () => {
  const marks = [mark("staging", "2026-12-24 04:40", "done", 1), mark("production", "2026-12-24 04:40", "done", 2), mark("production", "2026-12-24 04:47", "waits", 3)];
  const round = roundOf(marks, 4)!;
  expect([...round.by.keys()]).toEqual(["production"]);
  expect(round.live).toBe(true);
});

it("is found while something waits, and a week after the last place got it", () => {
  expect(roundOf([mark("a", "2026-12-01 10:00", "waits", 0)], 90 * DAY)?.live).toBe(true);
  expect(roundOf([mark("a", "2026-12-01 10:00", "done", 0)], 6 * DAY)?.live).toBe(false);
  expect(roundOf([mark("a", "2026-12-01 10:00", "done", 0)], 8 * DAY)).toBeUndefined();
});
