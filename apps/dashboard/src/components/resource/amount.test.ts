import { expect, it } from "vitest";
import { readAmount } from "./amount";

const read = (typed: string, unit?: string) => {
  const it = readAmount(typed, unit);
  return "is" in it ? it.is : it.maybe;
};

it("reads a limit however it's written, where that can only mean one thing", () => {
  expect(["", " ", "250", "1,000", "1,000,000", "1.000.000", "1 000", "1'000", "1,000.50", "1.000,50", "12.5", "12,5", "0.125", ".5", "1234.567", "5."].map((t) => read(t))).toEqual([
    null, null, 250, 1000, 1_000_000, 1_000_000, 1000, 1000, 1000.5, 1000.5, 12.5, 12.5, 0.125, 0.5, 1234.567, 5,
  ]);
  expect([read("$1,000", "$"), read("20 $", "$ a month"), read("5 MB", "MB / sec"), read("30 days", "days")]).toEqual([1000, 20, 5, 30]);
});

it("never guesses: what may mean two things is both of them, and what isn't a number is none", () => {
  expect(["1.000", "12.500", "0,125", "1234,567", "1,0000", "10 00"].map((t) => read(t))).toEqual([[1000, 1], [12_500, 12.5], [0.125, 125], [1_234_567, 1234.567], [10_000, 1], [1000]]);
  expect(["1k", "5 GB", "-5", "1.0,5", "1e3", "abc", "1..5"].map((t) => read(t, "MB"))).toEqual(Array(7).fill([]));
});
