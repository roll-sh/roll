import { expect, it } from "vitest";
import { appLogsHref, hashLive, hashToState, initialState } from "./search-discover";
import { afterPoll, gapsAt, LIVE_BATCH, LIVE_BUSY_MS, LIVE_ERROR_MAX_MS, LIVE_IDLE_STOP_MS, LIVE_PAGES, LIVE_QUIET_MAX_MS, LIVE_SESSION_MS, mergeTail, newestTime, pollTail, startPace, tailBody, type TailHit, type TailPace } from "./search-tail";

const hit = (id: string, t: number, doc = 0): TailHit => ({ _index: "logs-a", _id: id, fields: { "@timestamp": [String(t)] }, sortText: `[${t},${doc}]` });
const view = { query: "status >= 500", filters: [{ field: "host", value: "web-1", negate: false }], range: { last: "15m" } };

it("follows a view: reads back an overlap behind the newest row up to now+30s on the cluster's clock, keeps each document once, newest first, at most the cap", () => {
  // The first poll is the range's newest; later ones start 10 s behind the newest row shown.
  const first = tailBody(view, "@timestamp", null) as Record<string, unknown>;
  expect(first).toMatchObject({ size: LIVE_BATCH, sort: [{ "@timestamp": { order: "desc" } }, { _doc: { order: "desc" } }], track_total_hits: false });
  // A document stamped in the future never becomes the cursor.
  expect(JSON.stringify(first)).toContain('{"range":{"@timestamp":{"lte":"now+30s"}}}');
  const later = JSON.stringify(tailBody(view, "@timestamp", 1_000_000));
  expect(later).toContain('{"range":{"@timestamp":{"gte":990000,"format":"epoch_millis"}}}');
  expect(later).toContain('"kql":{"query":"status >= 500"}');
  expect(later).toContain('"match_phrase":{"host":"web-1"}');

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

/** A window of `n` documents one millisecond apart, newest first, ending at `top`; pages of a
 * search answered from it by `search_after` (ties at an inclusive edge read again). */
function windowOf(n: number, top: number) {
  const docs = Array.from({ length: n }, (_, i) => hit(`d${i}`, top - i, i));
  const bodies: string[] = [];
  const search = async (body: Record<string, unknown> | string) => {
    const text = typeof body === "string" ? body : JSON.stringify(body);
    bodies.push(text);
    const after = /"search_after":\[(\d+),(\d+)\]/.exec(text);
    const start = after ? docs.findIndex((d) => Number(d.fields!["@timestamp"][0]) < Number(after[1]) || (Number(d.fields!["@timestamp"][0]) === Number(after[1]) && Number(/,(\d+)\]/.exec(d.sortText!)![1]) < Number(after[2]))) : 0;
    return start < 0 ? [] : docs.slice(start, start + LIVE_BATCH);
  };
  return { docs, bodies, search };
}

it("catches a busy window up page by page, and marks what it couldn't read as a gap", async () => {
  // 250 new lines since the last poll: three pages, nothing missing.
  const busy = windowOf(250, 20_000);
  const caught = await pollTail(view, "@timestamp", 19_990, false, busy.search);
  expect(caught.gap).toBeNull();
  expect(new Set(caught.hits.map((h) => h._id)).size).toBe(250);
  expect(busy.bodies[1]).toContain('"search_after":[19901,2147483647]');

  // A burst past the pages: the rest of the window is a gap, counted.
  const burst = windowOf(LIVE_PAGES * LIVE_BATCH + 500, 100_000);
  const counted: string[] = [];
  const r = await pollTail(view, "@timestamp", 99_000, false, burst.search, async (body) => {
    counted.push(JSON.stringify(body));
    return 500;
  });
  // Each later page starts at its edge again (the tie read twice, kept once).
  const read = LIVE_BATCH + (LIVE_PAGES - 1) * (LIVE_BATCH - 1);
  expect(r.hits).toHaveLength(read);
  expect(new Set(r.hits.map((h) => h._id)).size).toBe(read);
  expect(r.gap).toEqual({ from: 89_000, to: 100_000 - (read - 1), count: 500 });
  expect(counted[0]).toContain(`{"range":{"@timestamp":{"gte":89000,"lt":${100_000 - (read - 1)},"format":"epoch_millis"}}}`);
  // The gap goes above the first older row kept, and not at all once nothing older is kept.
  const rows = [hit("new", 99_900), hit("old", 50_000)];
  expect([...gapsAt(rows, [{ ...r.gap!, id: "g" }], "@timestamp").keys()]).toEqual(["logs-a/old"]);
  expect(gapsAt([hit("new", 99_900)], [{ ...r.gap!, id: "g" }], "@timestamp").size).toBe(0);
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
  expect(href.startsWith("/dashboard/search/srch_1#discover?")).toBe(true);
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
