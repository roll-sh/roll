import { expect, it } from "vitest";
import { appLogsHref, hashLive, hashToState, initialState } from "./search-discover";
import { afterPoll, LIVE_BATCH, LIVE_BUSY_MS, LIVE_ERROR_MAX_MS, LIVE_IDLE_STOP_MS, LIVE_QUIET_MAX_MS, LIVE_SESSION_MS, mergeTail, newestTime, startPace, tailBody, type TailHit, type TailPace } from "./search-tail";

const hit = (id: string, t: number): TailHit => ({ _index: "logs-a", _id: id, fields: { "@timestamp": [String(t)] } });
const view = { query: "status >= 500", filters: [{ field: "host", value: "web-1", negate: false }], range: { last: "15m" } };

it("follows a view: reads from its floor up to now+5s on the cluster's clock without the rows shown, keeps each document once, newest first, at most the cap", () => {
  // The first poll is the range's newest; later ones start 10 s behind the newest row shown.
  const first = tailBody(view, "@timestamp", null);
  expect(first).toMatchObject({ size: LIVE_BATCH, sort: [{ "@timestamp": { order: "desc" } }], track_total_hits: false });
  // Nothing past now+5s, under the overlap: a fast clock can't lift the cursor past the others.
  expect(JSON.stringify(first)).toContain('{"range":{"@timestamp":{"lte":"now+5s"}}}');
  const later = JSON.stringify(tailBody(view, "@timestamp", 990_000));
  expect(later).toContain('{"range":{"@timestamp":{"gte":990000,"format":"epoch_millis"}}}');
  expect(later).toContain('"kql":{"query":"status >= 500"}');
  expect(later).toContain('"match_phrase":{"host":"web-1"}');
  // The rows shown are left out by id: each page is the newest lines not shown yet.
  // One clause per index: `b/a1` isn't `a/a1`.
  expect(JSON.stringify(tailBody(view, "@timestamp", 990_000, false, [hit("a1", 1), hit("a2", 2), { _index: "logs-b", _id: "a1" }]))).toContain(
    '"must_not":[{"bool":{"filter":[{"term":{"_index":"logs-a"}},{"ids":{"values":["a1","a2"]}}]}},{"bool":{"filter":[{"term":{"_index":"logs-b"}},{"ids":{"values":["a1"]}}]}}]',
  );

  let rows = mergeTail([], [hit("3", 3000), hit("2", 2000), hit("1", 1000)], "@timestamp").rows;
  // The overlap reads 2 and 3 again, and a late line (2.5 s) lands where its time puts it.
  const m = mergeTail(rows, [hit("4", 4000), hit("3", 3000), hit("late", 2500), hit("2", 2000)], "@timestamp");
  expect(m.fresh.map((h) => h._id)).toEqual(["4", "late"]);
  expect(m.rows.map((h) => h._id)).toEqual(["4", "3", "late", "2", "1"]);
  expect(newestTime(m.rows, "@timestamp")).toBe(4000);
  // Bounded: the oldest go.
  rows = mergeTail(m.rows, [hit("5", 5000), hit("6", 6000)], "@timestamp", 4).rows;
  expect(rows.map((h) => h._id)).toEqual(["6", "5", "4", "3"]);
});

it("polls fast while documents arrive, slower when quiet or failing, stops after 15 quiet minutes, and asks after an hour", () => {
  let p: TailPace = startPace(0);
  const quiet: number[] = [];
  for (let i = 0; i < 8; i++) {
    p = afterPoll(p, "quiet", 1000 * i) as TailPace;
    quiet.push(p.delay);
  }
  expect(quiet[0]).toBeGreaterThan(LIVE_BUSY_MS);
  expect(quiet.at(-1)).toBe(LIVE_QUIET_MAX_MS);
  expect(afterPoll(p, "new", 9000)).toMatchObject({ delay: LIVE_BUSY_MS, lastNew: 9000 });
  let e: TailPace = startPace(0);
  for (let i = 0; i < 6; i++) e = afterPoll(e, "error", 1000) as TailPace;
  expect(e.delay).toBe(LIVE_ERROR_MAX_MS);
  expect(afterPoll(startPace(0), "quiet", LIVE_IDLE_STOP_MS)).toEqual({ stop: "quiet" });
  // A busy stream still pauses after an hour.
  expect(afterPoll({ ...startPace(0), lastNew: LIVE_SESSION_MS - 1 }, "new", LIVE_SESSION_MS)).toEqual({ stop: "watching" });
});

it("links an app's service to Discover on its drain's stream, filtered to it, live", () => {
  const href = appLogsHref({ cluster: "srch_1", stream: "logs-roll.apps-d1", service: "svc_a", environment: "production", deployment: "dep_9" });
  expect(href.startsWith("/dashboard/open/search/srch_1?place=discover#discover?")).toBe(true);
  const hash = href.slice(href.indexOf("#"));
  expect(hashLive(hash)).toBe(true);
  expect(hashToState(hash, initialState("elasticsearch"), ["kql", "esql"])).toMatchObject({
    view: "logs-roll.apps-d1",
    timeField: "@timestamp",
    range: { last: "15m" },
    filters: [
      { field: "roll.service_id", value: "svc_a", negate: false },
      { field: "service.environment", value: "production", negate: false },
      { field: "roll.deployment", value: "dep_9", negate: false },
    ],
  });
});
