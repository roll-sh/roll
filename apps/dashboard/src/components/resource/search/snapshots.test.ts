import { expect, it } from "vitest";
import { slmRows, smRows, type SlmPolicyInfo, type SmDoc } from "@/lib/search-snapshots";
import { cronOf, keepSays, keepsLess, noBucket, outlived, placeBody, placeOf, planSays, planStands, planWrong, reached, slmBody, slmPlan, smBody, smPlan, usual, whenOf, whenSays, whereIs } from "./snapshots";

const NOW = Date.parse("2026-12-24T12:00:00Z");

it("reads a schedule and writes the same one back, for both engines", () => {
  for (const [cron, says] of [
    ["0 30 1 * * ?", "Every day at 01:30 UTC"],
    ["0 0 2 ? * SUN", "Every Sunday at 02:00 UTC"],
    ["0 15 * * * ?", "Every hour"],
  ] as const) {
    expect(whenSays(whenOf(cron, true))).toBe(says);
    expect(cronOf(whenOf(cron, true), true)).toBe(cron);
  }
  expect(whenSays(whenOf("0 0 2 ? * 2", true))).toBe("Every Monday at 02:00 UTC");
  expect(whenSays(whenOf("0 2 * * 1", false), "Europe/Budapest")).toBe("Every Monday at 02:00 Europe/Budapest");
  expect(cronOf(whenOf("0 2 * * 1", false), false)).toBe("0 2 * * 1");
  // What the form can't show stays as it is.
  for (const own of ["0 0/30 * * * ?", "30m", "0 0 2 1 * ?"]) expect(cronOf(whenOf(own, true), true)).toBe(own);
  expect(whenSays(whenOf("30m", true))).toBe("Every 30 minutes");
});

const info = (more: Partial<SlmPolicyInfo> = {}): SlmPolicyInfo => ({ policy: { name: "<daily-snap-{now/d}>", schedule: "0 12 2 * * ?", repository: "found-snapshots", config: { indices: ["*"], partial: true, include_global_state: true }, retention: { expire_after: "14d", min_count: 1 } }, ...more });
const plan = (i: SlmPolicyInfo) => slmPlan(slmRows({ daily: i })[0]!);

it("says how a schedule does, and why one fails", () => {
  expect(planSays(plan(info({ last_success: { snapshot_name: "a", time: NOW - 3_600_000 } })), NOW).says).toBe("Taken 1h ago");
  const failed = plan(info({ last_success: { snapshot_name: "a", time: 1 }, last_failure: { snapshot_name: "b", time: NOW - 60_000, details: JSON.stringify({ reason: "x", caused_by: { reason: "the bucket is gone" } }) } }));
  expect(planSays(failed, NOW).bad).toBe(true);
  expect(failed.last?.wrong).toBe("the bucket is gone");
  const from = plan(info({ last_failure: { snapshot_name: "b", time: NOW, details: "this policy was inherited from the parent cluster when the branch was made: it doesn't run" } }));
  expect(planSays(from, NOW)).toEqual({ says: "Not on this branch" });
});

it("never saves into a place that's only read", () => {
  const [own, theirs, rolls] = [placeOf("own", { type: "s3", settings: { bucket: "b" } }), placeOf("theirs", { type: "s3", settings: { bucket: "t", readonly: "true" } }), placeOf("rolls", { type: "s3", settings: { client: "roll" } })];
  const failed = plan(info({ last_failure: { snapshot_name: "b", time: NOW, details: "cannot create snapshot in a readonly repository" } }));
  expect(planStands(failed, theirs, true, NOW)).toEqual({ says: "Its bucket is only read", bad: true });
  expect(planStands(failed, own, false, NOW)).toEqual(planSays(failed, NOW));
  expect([usual([theirs, rolls, own]), usual([theirs, rolls]), usual([theirs, rolls, own], "rolls"), usual([theirs, rolls, own], "theirs")]).toEqual(["own", "rolls", "rolls", "own"]);
});

it("changes only what's on the form", () => {
  const p = plan(info());
  expect(slmBody({ ...p, keeps: { ...p.keeps, age: "30d" } }, info().policy)).toEqual({ ...info().policy, retention: { expire_after: "30d", min_count: 1 } });
  const doc = { _id: "x", _seq_no: 4, _primary_term: 1, sm_policy: { name: "nightly", creation: { schedule: { cron: { expression: "0 2 * * *", timezone: "UTC" } }, time_limit: "1h" }, snapshot_config: { repository: "b", indices: "*", date_format: "yyyy" } } } as SmDoc;
  const row = smRows({ policies: [doc] }, null)[0]!;
  const body = smBody({ ...smPlan(row), keeps: { age: "", least: "", most: "14" } }, doc.sm_policy);
  expect(body).toMatchObject({ creation: { time_limit: "1h" }, deletion: { condition: { max_count: 14 } }, snapshot_config: { date_format: "yyyy" } });
  expect(planWrong({ ...p, id: "Nightly" }, [], true)).toContain("small letters");
  expect(planWrong({ ...p, keeps: { age: "", least: "9", most: "3" } }, [], true)).toContain("fewer");
});

it("counts the copies that go when fewer are kept", () => {
  const was = { age: "30d", least: "", most: "" };
  const copies = [1, 5, 9, 40].map((days) => ({ state: "SUCCESS", startMs: NOW - days * 86_400_000 }));
  expect([{ ...was, age: "7d" }, { ...was, most: "9" }, { ...was, age: "90d" }, { ...was, least: "3" }].map((k) => keepsLess(was, k))).toEqual([true, true, false, false]);
  expect(keepsLess({ ...was, least: "3" }, was)).toBe(true);
  expect(outlived(copies, { ...was, age: "7d" }, 0, NOW)).toBe(2);
  expect(outlived(copies, { age: "7d", least: "3", most: "" }, 0, NOW)).toBe(1);
  expect(outlived(copies, { age: "", least: "", most: "1" }, 1, NOW)).toBe(3);
  // OpenSearch always keeps the newest.
  expect([0, 1].map((usual) => outlived([copies[3]!], { ...was, age: "7d" }, usual, NOW))).toEqual([1, 0]);
});

it("says how long copies are kept", () => {
  expect(keepSays({ age: "14d", least: "1", most: "" })).toBe("Kept 14 days");
  expect(keepSays({ age: "30d", least: "5", most: "50" })).toBe("Kept 30 days, 50 at most, the last 5 always");
  expect(keepSays({ age: "", least: "", most: "14" })).toBe("The last 14 are kept");
  expect(keepSays({ age: "", least: "", most: "" })).toBe("Kept for good");
});

it("tells roll's own place from a bucket, and never writes where it should only read", () => {
  expect(placeOf("found-snapshots", { type: "s3", settings: { bucket: "roll", client: "roll" } }).roll).toBe(true);
  const r2 = placeOf("copies", { type: "s3", settings: { bucket: "b", base_path: "/shop/", endpoint: "https://x.example.com", readonly: "true", chunk_size: "1gb" } });
  expect(whereIs(r2)).toBe("b/shop at x.example.com");
  expect(placeBody("s3", { bucket: "b", access_key: "AK", secret_key: "s", region: " " }, true, r2).settings).toEqual({ bucket: "b", base_path: "/shop/", endpoint: "https://x.example.com", chunk_size: "1gb", access_key: "AK", secret_key: "s", path_style_access: "true", readonly: "true" });
  expect(placeBody("s3", {}, false, r2).settings.readonly).toBe("false");
  expect(placeBody("s3", { bucket: "b" }, false).settings).toEqual({ bucket: "b" });
});

it("shows what patterns reach, as the engine reads them", () => {
  const names = ["logs-app", "logs-web", "products"];
  expect(reached([], names)).toEqual(names);
  expect(reached(["logs-*", "-logs-web"], names)).toEqual(["logs-app"]);
  expect(reached(["shop"], names)).toEqual([]);
});

it("says why a bucket can't be used without the engine's names for where it looked", () => {
  const engine = "[shop] path [copies/roll] is not accessible on master node: [shop] reading the Elasticsearch repository: ";
  expect(noBucket(`${engine}SignatureDoesNotMatch (403): The request signature we calculated does not match`, "files")).toBe("The secret key doesn't go with this access key.");
  expect(noBucket(`${engine}AccessDenied (403): Access Denied`, "files")).toBe("This key doesn't open files, or there's no bucket of that name.");
  expect(noBucket(`${engine}SomethingElse: no`, "files")).toBe("reading the Elasticsearch repository: SomethingElse: no");
});
