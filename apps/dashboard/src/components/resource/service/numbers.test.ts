import { expect, it } from "vitest";
import type { AppEvent, Run, Service } from "@/lib/apps-api";
import type { Series } from "../numbers";
import { restAt } from "../trace";
import type { Deploy, Env } from "./data";
import { effectOf, readyOf, restsOf } from "./numbers";

const MINUTE = 60;
const numbers = (series: Series["series"], more: Partial<Series> = {}) =>
  ({ range: "1h", from: 0, to: 3 * MINUTE, step_s: MINUTE, totals: {}, series, awake: [1, 1, 1], ...more }) as Series;
const event = (kind: string, at: number, data: Record<string, unknown> = {}) => ({ seq: at, at: at * 1000, kind, service: "svc_1", environment: "production", deployment: "dep_1", data }) as AppEvent;

it("is red only where too many failed, and still counts every one that did", () => {
  const ready = readyOf(numbers({ requests: [10, 10, 10], errors: [0.01, 2, 0], instances: [1, 1, 0] }, { totals: { errors: 121 }, awake: [1, 1, 0.002] }));
  expect(ready.series.failing).toEqual([0, 2, 0]);
  expect(ready.totals.failing).toBe(121);
  // Counting a request that nobody answered isn't being awake.
  expect(ready.awake).toEqual([1, 1, 0]);
  // Files are served with nothing running, so a site never sleeps.
  const site = readyOf(numbers({ requests: [1, null, null], errors: [0, null, null] }, { awake: [0.1, 0, null] }));
  expect([site.awake, site.series.requests]).toEqual([[1, 1, null], [1, 0, null]]);
});

it("calls it down from the first crash until something else is live, and paused only while it was", () => {
  const known = {
    service: { id: "svc_1", run: { type: "web" } } as Service,
    run: { min_instances: 0 } as Run,
    deploys: [{ id: "dep_1", status: "active", ready_ms: 1, created_at: 0, finished_at: 1 }] as Deploy[],
    events: [
      event("audit.environment", 100, { changes: [{ key: "paused", before: false, after: true }] }),
      event("audit.environment", 200, { changes: [{ key: "paused", before: true, after: false }] }),
      event("instance.crashed", 1_000),
      event("instance.crashed", 1_060),
      event("crash_loop", 1_180),
      event("deploy.active", 1_500),
    ],
    now: 2_000_000,
  };
  const why = (env: Partial<Env>, at: number, events = known.events) => restAt(restsOf({ ...known, events, env: { name: "production", state: "running", ...env } as Env }), at)?.say;
  expect([50, 150, 250, 1_030, 1_400, 1_600].map((at) => why({}, at))).toEqual([undefined, "Paused", undefined, "Down", "Down", undefined]);
  // It still is, and the log of it may be gone.
  expect(why({ state: "crashed" }, 1_900, known.events.slice(0, 5))).toBe("Down");
  expect(why({ state: "crashed", crash_loop: { crashes: 3, last_at: 1_700_000, last_error: "" } }, 1_900, [])).toBe("Down");
});

it("says what a deploy did to it, and nothing where that wasn't measured", () => {
  const hour = (failed: number, p95: number | null) => numbers({ requests: [5, 5, 5], errors: [5 * failed, 5 * failed, 5 * failed] }, { totals: { latency_p95_ms: p95 } });
  expect(effectOf(hour(0, 160), hour(0.07, 170), 0, true)).toEqual({ text: "In its first hour 7% of the requests failed, none before.", worse: true });
  expect(effectOf(hour(0, 160), hour(0, 170), 0, true)).toMatchObject({ worse: false });
  // Connections have no latency, so it isn't said to be as fast.
  expect(effectOf(hour(0, null), hour(0, null), 0, true)).toBeUndefined();
});
