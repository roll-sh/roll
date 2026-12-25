import { expect, test } from "vitest";
import type { Metrics, RouteStat, SloReport, SplitStat } from "@/lib/apps-api";
import { failing, oddOne, sayDisk, sayGoal, sayRoutes, pathOf, sameRoute, sortRoutes, visitsOf } from "./figures";
import { seriesOf } from "./minutes";

const route = (method: string, path: string, requests: number, p95_ms: number, errors = 0) => ({ method, route: path, requests, errors, client_errors: 0, p50_ms: 10, p95_ms, max_ms: p95_ms }) as RouteStat;

test("the slowest route is one that was asked often enough to say, never the rest folded together", () => {
  const all = [route("*", "*", 900, 9000), route("GET", "/once", 1, 8000), route("GET", "/", 500, 80), route("POST", "/checkout", 40, 2100, 1)];
  expect(sortRoutes(all, "slow").map((r) => r.route)).toEqual(["/checkout", "/", "/once", "*"]);
  expect(sayRoutes(all, "slow").title).toBe("POST /checkout is the slowest");
  expect(sayRoutes([route("GET", "/", 2, 80)], "slow").title).toBe("Too few requests to compare");
});

test("a route fails when it's many of its requests, not when it's one", () => {
  expect(failing([route("GET", "/", 1000, 10, 9), route("GET", "/once", 1, 10, 1)])).toBeUndefined();
  expect(failing([route("GET", "/", 1000, 10, 9), route("POST", "/refunds", 84, 10, 12)])?.route).toBe("/refunds");
  expect(sayRoutes([route("GET", "/", 10, 10)], "failed").title).toBe("Nothing failed");
});

test("a trace is its route's, whatever its parameters are called", () => {
  expect(sameRoute("GET /items/{id}", route("GET", "/items/:item", 1, 1))).toBe(true);
  expect([pathOf(route("GET", "/items/:item", 1, 1)), pathOf(route("POST", "/checkout", 1, 1)), pathOf(route("GET", "/", 1, 1)), pathOf(route("*", "*", 1, 1))]).toEqual(["/items/", "/checkout", "", ""]);
  expect(sameRoute("GET /items", route("GET", "/items/:item", 1, 1))).toBe(false);
});

test("an instance stands out beside others, by its time or by failing alone", () => {
  const one = (instance: string, p95_ms: number, errors = 0, requests = 1000) => ({ instance, requests, errors, client_errors: 0, p50_ms: 1, p95_ms, max_ms: 1 }) as SplitStat;
  expect(oddOne([one("a", 1200)])).toBeUndefined();
  expect(oddOne([one("a", 190), one("b", 210)])).toBeUndefined();
  // Twice as slow as next to nothing is still fast.
  expect(oddOne([one("a", 4), one("b", 9)])).toBeUndefined();
  expect(oddOne([one("a", 190), one("b", 1200)])?.it.instance).toBe("b");
  expect(oddOne([one("a", 190), one("b", 200, 200)])).toMatchObject({ it: { instance: "b" }, fails: true });
  expect(oddOne([one("a", 190), one("b", 9000, 0, 3)])).toBeUndefined();
});

test("what wasn't measured isn't a 0, and a minute that isn't over isn't a low one", () => {
  const m = { step: 1, minutes: [10, 11, 12], requests: [60, 0, 0], errors: [0, 0, 0], p50_ms: [1, 0, 0], p95_ms: [2, 0, 0], p99_ms: [3, 0, 0], cpu: [1, 1, 0], memory_bytes: [1, 1, 0], instances: [1, 1, 0], cold_starts: [0, 0, 0], cold_start_ms: [0, 0, 0], egress_bytes: [0, 0, 0], over_capacity: [0, 0, 0] } as unknown as Metrics;
  const { awake, series, totals } = seriesOf(m);
  expect(awake).toEqual([1, 1, 0]);
  expect(series.requests).toEqual([1, 0, null]);
  expect(series.latency_p99_ms).toEqual([3, null, null]);
  expect(series.cold_start_p95_ms).toEqual([null, null, null]);
  expect(totals.cold_start_p95_ms).toBeNull();
  const live = seriesOf({ ...m, requests: [60, 60, 3], instances: [1, 1, 1], memory_bytes: [0, 512, 512] });
  expect([live.series.requests, live.series.memory_bytes, live.series.cpu_cores]).toEqual([[1, 1, null], [null, 512, 512], [null, 1, 0]]);
  // Down, it's asked and nothing runs.
  expect(seriesOf({ ...m, requests: [60, 60, 0], instances: [1, 0, 0] })).toMatchObject({ awake: [1, 0, 0], series: { requests: [1, 1, null] } });
  // One that's over ends where it ended.
  expect(seriesOf({ ...m, requests: [60, 60, 3] }, { to: 12 * 60 })).toMatchObject({ to: 720, series: { requests: [1, 1] } });
});

test("visitors end with the last whole step: the one that begins now has nobody in it yet", () => {
  const at = (i: number) => ({ t: i * 3_600_000, views: 5, visitors: 2 });
  expect(visitsOf({ minutes: 180, step: 60, series: [at(1), at(2), at(3), { t: 4 * 3_600_000, views: 0, visitors: 0 }], visitors: 5, page_views: 15 } as never).series.visitors).toEqual([2, 2, 2]);
});

test("a disk says when it's full only while it's filling up", () => {
  const of = (gb: number, full_in_days: number | null) => ({ size_gb: 10, points: [{ hour: 1, bytes: gb * 1024 ** 3 }], full_in_days });
  expect(sayDisk(of(7, 8.2)).title).toBe("Its disk is full in about 8 days");
  expect(sayDisk(of(7, null))).toMatchObject({ title: "Its disk has room", bad: false });
  expect(sayDisk(of(9.95, null))).toMatchObject({ title: "Its disk is full", bad: true });
  expect(sayDisk({ size_gb: 10, points: [], full_in_days: null }).title).toBe("Its disk isn't measured yet");
});

test("a goal nobody tested isn't kept or missed", () => {
  const of = (sli: number | null, budget_left: number | null, burning: SloReport["burning"] = null): SloReport => ({ slo: { objective: 99.9 }, availability: { total: 1000, bad: 1, sli, budget_left }, latency: null, burning });
  expect(sayGoal(of(null, null)).title).toBe("Its goal is 99.9%");
  expect(sayGoal(of(99.95, 0.5)).title).toBe("It keeps its goal");
  expect(sayGoal(of(99.95, 0.5, { indicator: "availability", burn_rate: 16.2, window: "1h" }))).toMatchObject({ title: "It's using up its room fast", bad: true });
  expect(sayGoal(of(99.8, -1)).title).toBe("It missed its goal");
});
