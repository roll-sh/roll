// Tests of search analytics' dashboard logic: enabled indices, the series and the prefills (vitest).
import assert from "node:assert/strict";
import { test } from "vitest";
import { experimentStatus, analyticsQuery, fillPoints, percent } from "./search-analytics";

test("the indices with analytics on come from their flat settings", () => {
  assert.equal(analyticsQuery("my index", "7d"), "range=7d&index=my+index");
  assert.equal(analyticsQuery(null, "24h"), "range=24h");
});

test("the series has a point per step, zero where nothing was recorded", () => {
  const pts = fillPoints({ from: 3600, step_s: 3600, points: [{ at: 7200, searches: 4, no_hits: 1, clicks: 2 }] }, 3 * 3600 + 5);
  assert.deepEqual(
    pts.map((p) => [p.at, p.searches]),
    [
      [3600, 0],
      [7200, 4],
      [10800, 0],
    ],
  );
  assert.equal(percent(0.04), "4%");
  assert.equal(percent(0.6833), "68%");
  assert.equal(percent(0.004), "<1%");
  assert.equal(percent(0), "0%");
  assert.equal(percent(null), "—");
});

test("an experiment's comparison says whether it's called yet", () => {
  // Promoted wins over ended; an end still ahead is running; one the application lacks is unknown.
  assert.deepEqual(experimentStatus({ id: "a", ends_at: 1, promoted: { variant: "b", at: 1 } }, 5), { kind: "promoted", variant: "b" });
  assert.deepEqual(experimentStatus({ id: "a", ends_at: 9 }, 5), { kind: "running" });
  assert.deepEqual(experimentStatus({ id: "a", ends_at: 5 }, 5), { kind: "ended" });
  assert.deepEqual(experimentStatus(undefined, 5), { kind: "unknown" });
});
