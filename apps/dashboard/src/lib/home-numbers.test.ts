import { expect, test } from "vitest";
import type { OwnerProfile } from "./code-api";
import { linePath } from "./curve";
import { axis, dollarAxis, numbersOf, SPAN, spendOfDays, sum, valueOf, weekChange } from "./home-numbers";

const today = 20_000;
/** A profile whose usage and landings are the last days of `runs` and `landed`. */
const profile = (runs: number[] | null, landed: number[] = [], byAgents: number[] = []) => {
  const year = (v: number[]) => [...Array<number>(365 - v.length).fill(0), ...v];
  return {
    contributions: { start: today - 364, landings: year(landed), agent_landings: year(byAgents), changes: [], reviews: [] },
    usage: runs && {
      days: [...Array<number>(SPAN - runs.length).fill(0), ...runs].map((n) => ({ runs: n, input_tokens: n * 10, output_tokens: n, cached_tokens: 0 })),
      models: [{ model: "m", tokens: runs.reduce((a, b) => a + b, 0) }],
    },
  } as unknown as OwnerProfile;
};

test("Home adds up everyone's agents by day, and counts only the viewer's landings", () => {
  const me = profile([1, 2], [3], [4]);
  const n = numbersOf([me, profile([5]), profile(null, [100])], me, today);
  expect(n.days).toHaveLength(SPAN);
  expect(n.days.slice(-2)).toEqual([
    { day: today - 1, runs: 1, tokens: 11, landed: 0, byAgents: 0 },
    { day: today, runs: 7, tokens: 77, landed: 3, byAgents: 4 },
  ]);
  expect(sum(n.days.map((d) => valueOf(d, "landed")))).toBe(7);
  expect(n.models).toEqual([{ model: "m", tokens: 8 }]);
});

test("a full week compares with the one before it, today in neither, and with nothing before it says nothing", () => {
  const of = (days: number[]) => weekChange([...Array<number>(SPAN - days.length).fill(0), ...days]);
  expect(of([10, 0, 0, 0, 0, 0, 0, 15, 99])).toBe(50);
  expect(of([15, 0])).toBeNull();
});

test("spend is a line for each account that spent, the most first, on the same days, and says when one couldn't be read", () => {
  const read = (account: string, start: number, usd: string[]) => ({ account, start, usd });
  const s = spendOfDays(
    [
      { label: "You", days: read("usr_a", today - SPAN + 1, [...Array<string>(SPAN - 1).fill("0"), "1.5"]) },
      { label: "quiet", days: read("org_q", today - SPAN + 1, Array<string>(SPAN).fill("0.000000000")) },
      // Read just before midnight: a day behind.
      { label: "acme", days: read("org_a", today - SPAN, [...Array<string>(SPAN - 1).fill("0"), "4"]) },
      { label: "gone", days: null },
    ],
    today,
  );
  expect(s.payers.map((p) => [p.label, ...p.days.slice(-2)])).toEqual([["acme", 4, 0], ["You", 0, 1.5]]);
  expect(s.partial).toBe(true);
});

test("the chart's axis is whole round steps that reach the top", () => {
  expect([1, 7, 40, 100].map(axis)).toEqual([[0, 1], [0, 5, 10], [0, 20, 40], [0, 50, 100]]);
  expect([0.42, 3.1].map(dollarAxis)).toEqual([[0, 0.2, 0.4, 0.6], [0, 2, 4]]);
});

test("a chart's curve passes through every day and never dips past one", () => {
  const days = [0, 0, 9, 1, 1, 0, 6];
  const nums = linePath(days).match(/-?[\d.]+/g)!.map(Number);
  // M x y, then C with two handles and an end, x y each.
  const ys = nums.filter((_, i) => i % 2);
  expect([ys[0], ...ys.slice(1).filter((_, i) => i % 3 === 2)]).toEqual(days);
  expect(Math.min(...ys)).toBe(0);
  expect(Math.max(...ys)).toBe(9);
});
