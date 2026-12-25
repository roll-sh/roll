import { expect, test } from "vitest";
import { offers } from "./names-field";
import { lookOf, looksFor, looksWhen, tells, typedOf, untold, watchBody, watchSays, watchWrong, type Row, type Typed } from "./watches";

const typed: Typed = { id: "log-errors", kind: "errors", of: ["logs-*"], by: "@timestamp", words: "level:error", more: 20_000, per: "5m", again: "1h", to: "https://hooks.slack.com/services/T0/B0/x" };
/** As the server gives one back: the address in parts, what's secret of it taken out. */
const kept = (t: Typed): Row => {
  const watch = watchBody(t) as any;
  if (watch.actions.tell) watch.actions.tell.webhook = { scheme: "https", host: "hooks.slack.com", port: 443, method: "post", path: "::es_redacted::", headers: watch.actions.tell.webhook.headers, body: watch.actions.tell.webhook.body };
  return { _id: t.id, watch, status: {} };
};

test("one of roll's own is read back as it was typed, without its address", () => {
  expect(typedOf(kept(typed))).toEqual({ ...typed, to: "" });
  const quiet: Typed = { ...typed, id: "no-orders", kind: "silence", words: "", more: 0, again: "", per: "1h" };
  expect(typedOf(kept(quiet))).toEqual({ ...quiet, to: "" });
  expect(looksFor(kept(quiet))).toBe("Nothing new in logs-* for an hour");
});

test("one changed by hand isn't offered to the form, which would undo that", () => {
  const w = kept(typed) as any;
  w.watch.input.search.request.body.query.bool.filter.push({ term: { host: "a" } });
  expect(typedOf(w)).toBeUndefined();
  expect(looksFor(w)).toBe("A search in logs-*");
});

test("changing one keeps the address it has, and Slack gets its words the way it wants them", () => {
  const was = kept(typed);
  const next = watchBody({ ...typedOf(was)!, more: 5 }, was.watch) as any;
  expect(next.actions.tell.webhook).toMatchObject({ host: "hooks.slack.com", path: "::es_redacted::" });
  expect(JSON.parse(next.actions.tell.webhook.body)).toEqual({ text: "log-errors: {{ctx.payload.hits.total}} documents in logs-* match level:error in the last 5 minutes" });
  expect(next.input.search.request.body.track_total_hits).toBe(true);
});

test("any other is said in words too", () => {
  const w = { trigger: { schedule: { daily: { at: ["09:00"] } } }, actions: { a: { email: { to: "ops@acme.dev" } }, b: { index: { index: "alerts" } } } };
  expect([looksWhen(w), tells(w)]).toEqual(["Every day at 09:00 UTC", ["ops@acme.dev", "the index alerts"]]);
});

test("how one is doing: what went wrong before what it saw", () => {
  const now = Date.parse("2026-12-24T10:00:00Z"), at = "2026-12-24T09:58:00Z";
  const says = (status: object) => watchSays({ status, watch: { actions: { tell: { webhook: {} } } } }, now).says;
  expect(says({ state: { active: false }, last_checked: at })).toBe("Paused");
  expect(says({ last_checked: at, last_met_condition: at, actions: { tell: { last_execution: { successful: false } } } })).toBe("Couldn't send, 2m ago");
  expect(says({ last_checked: at, last_met_condition: at, actions: { tell: { ack: { state: "acked" } } } })).toBe("Still going on, muted");
  expect(says({ last_checked: at, last_met_condition: at })).toBe("Still going on, seen 2m ago");
  expect(says({ last_checked: at })).toBe("All quiet, 2m ago");
});

test("a look says how many it found and what came of it", () => {
  const run = (state: string, met: boolean, status?: string) => ({ state, trigger_event: { triggered_time: "2026-12-24T09:58:00Z" }, result: { condition: { met }, input: { payload: { hits: { total: 14 } } }, actions: status ? [{ id: "log", status: "success" }, { id: "tell", status, reason: "received [404] status code" }] : [] } });
  expect(lookOf("1", run("executed", true, "success"), ["tell"])).toMatchObject({ found: 14, told: true, says: "Told" });
  expect(lookOf("1", run("throttled", true, "throttled"), ["tell"])).toMatchObject({ told: false, says: "Going on, told already" });
  expect(lookOf("1", run("executed", true, "failure"), ["tell"])).toMatchObject({ bad: true, says: "Couldn't send: the address answered 404, so it may be gone" });
  // The engine keeps the reason with the look and not with the watch.
  const inside = { state: "executed", result: { condition: { met: true }, actions: [{ id: "tell", status: "failure", reason: "host [10.0.0.5] is a private address, which watches may not connect to unless [roll.watcher.allow_private_hosts] is set" }] } };
  expect(lookOf("1", inside, ["tell"]).says).toBe("Couldn't send: 10.0.0.5 is inside a private network, so roll can't get to it");
  expect(untold({ actions: { tell: { last_execution: { successful: false } } } } as unknown as Row["status"], lookOf("1", inside, ["tell"]))).toMatch(/^10\.0\.0\.5 is inside/);
  expect(lookOf("1", { state: "failed", messages: ["failed to execute watch input"], result: { input: { error: { reason: "no such index" } } } }, []).says).toBe("Couldn't look: no such index");
});

test("the form refuses what the server would, and what would never look at anything", () => {
  expect(watchWrong(typed, [])).toBe("");
  expect(watchWrong({ ...typed, by: "" }, [])).toMatch(/has a date/);
  expect(watchWrong({ ...typed, to: "http://a.dev" }, [])).toMatch(/https/);
});

test("indexes are offered for the name being typed, and a pattern is left alone", () => {
  const names = ["app-logs", "logs-1", "logs-2", "orders"];
  expect(offers("orders, log", 11, names)).toEqual({ from: 8, to: 11, names: ["logs-1", "logs-2", "app-logs"] });
  expect(offers("log, orders", 2, names)).toMatchObject({ from: 0, to: 3 });
  expect(offers("logs-1, ", 8, names).names).toEqual(["app-logs", "logs-2", "orders"]);
  expect([offers("logs-*", 6, names).names, offers("orders", 6, names).names]).toEqual([[], []]);
});
