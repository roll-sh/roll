import { expect, it } from "vitest";
import { counted, gapAt, measured, newest, sinceMade, type Series } from "./numbers";
import { bands, begins, ceiling, lasted, ticks, together, trace } from "./trace";

const numbers: Series = {
  range: "1h",
  step_s: 60,
  from: 0,
  to: 300,
  awake: [null, 0, 0, 1, 0.5],
  series: { connections: [null, null, null, 4, 2], latency_p95_ms: [null, null, null, null, 3] },
  totals: {},
};

it("tells asleep, not known and nothing to measure apart, and draws none of them as zero", () => {
  expect([0, 1, 3].map((i) => gapAt(numbers, i))).toEqual(["unknown", "asleep", "nothing"]);
  expect(bands(numbers).map((b) => [b.why, b.from, b.seconds])).toEqual([["unknown", 0, 60], ["asleep", 0.2, 120]]);
  // One line, from where the values begin, and never at the bottom.
  const { line } = trace(numbers.series.connections!, 4);
  expect(line.match(/M/g)).toHaveLength(1);
  expect(line).toMatch(/^M600\.0 0\.00/);
  expect(trace([1, null, 1], 2).line.match(/M/g)).toHaveLength(2);
  // Half a day isn't a fall: the line ends with yesterday.
  expect(trace([3, 4, 1], 4, false, true)).toEqual(trace([3, 4, null], 4));
});

it("leaves out what the server doesn't count, and opens the first it does", () => {
  expect(counted(numbers, [{ key: "queries" }, { key: "latency_p95_ms" }, { key: "connections" }]).map((r) => r.key)).toEqual(["latency_p95_ms", "connections"]);
});

it("ends an axis at a number its lines divide into round ones", () => {
  expect([0, 3, 9, 47, 101, 1130].map((n) => ceiling(n, "whole"))).toEqual([4, 4, 12, 60, 120, 1200]);
  expect([0.3, 7].map((n) => ceiling(n))).toEqual([0.32, 8]);
  expect(ceiling(4.4 * 1024 ** 3, "bytes")).toBe(8 * 1024 ** 3);
  expect([0, 0.25, 0.78, 2, 3].map((n) => ceiling(n, "doubles"))).toEqual([0.5, 0.5, 1, 2, 4]);
});

it("begins a little before the thing was made, and counts nothing there", () => {
  const month: Series = { ...numbers, step_s: 100, to: 3000, awake: Array(30).fill(1), series: { reads: Array.from({ length: 30 }, (_, i) => (i < 22 ? 0 : i)) } };
  const young = sinceMade(month, 2250);
  expect([young.from, young.awake, young.series.reads]).toEqual([2000, [null, null, 1, 1, 1, 1, 1, 1, 1, 1], [null, null, 22, 23, 24, 25, 26, 27, 28, 29]]);
  // The same again when it's asked twice, all of it for an old one, and never so short that there's no line.
  expect(sinceMade(young, 2250)).toEqual(young);
  expect([sinceMade(month, -5), sinceMade(month, 9999)]).toEqual([month, month]);
  expect(begins(0, 3000, 2950, 100)).toBe(2500);
});

it("puts at most seven times under a chart, and at least one, however long it is", () => {
  const hours = [1, 1.4, 3, 6, 9, 24, 30, 60, 96, 168, 300, 720, 2160];
  const many = hours.map((h) => ticks(1_766_000_000 - h * 3600, 1_766_000_000).length);
  expect(many.filter((n) => n < 1 || n > 7)).toEqual([]);
});

it("makes marks that would cover each other one", () => {
  const at = (s: number) => ({ at: s });
  expect(together([at(100), at(10), at(11), at(900)], 0, 300).map((g) => g.marks.length)).toEqual([2, 1]);
});

it("a length never says sixty minutes", () => {
  expect([86_400 + 3582, 3 * 3600 + 900, 45 * 60, 86_400].map(lasted)).toEqual(["1d 1h", "3h 15m", "45m", "1d"]);
});

it("a number is its last reading, and none while it sleeps", () => {
  const late = [4, 7, 9, null, null];
  expect(newest({ ...numbers, awake: [1, 1, 1, 1, 1] }, late)).toBe(2);
  expect(newest({ ...numbers, awake: [1, 1, 1, 1, 0] }, late)).toBe(4);
});

it("says nobody measured where it ran and there's no number, and not of the last minutes", () => {
  const ran = (searches: (number | null)[], awake = searches.map(() => 1)) => measured({ ...numbers, step_s: 200, awake, series: { searches, stored: searches.map(() => 5) } }, ["searches"]).awake;
  expect(ran([1, null, 0, 2, null])).toEqual([1, null, 1, 1, 1]);
  expect(ran([1, 2, null, null, null])).toEqual([1, 1, null, null, null]);
  expect(ran([1, null, 2, null, null], [1, 0, 1, 0, 0])).toEqual([1, 0, 1, 0, 0]);
  expect(ran([null, null])).toEqual([null, null]);
});

it("ends a stretch where the reason nothing ran changes, so three hours asleep and a crash aren't one", () => {
  const at = 1_000_000;
  const numbers = { awake: [1, 0, 0, 0, 0, 1], step_s: 60, from: at };
  const rests = [{ from: at + 200, to: at + 300, say: "Down", bad: true }];
  expect(bands(numbers, 0, rests).map((b) => [b.rest?.say, b.seconds])).toEqual([[undefined, 120], ["Down", 120]]);
  // Still down: it has no end.
  expect(bands({ ...numbers, awake: [0, 0] }, 0, [{ from: at + 60, say: "Paused" }]).map((b) => b.rest?.say)).toEqual([undefined, "Paused"]);
});
