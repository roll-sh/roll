import { describe, expect, it } from "vitest";
import {
  recoveryProgress, RESTORE_DEFAULTS, restoreRequest, slmRows, snapshotRows,
} from "./search-snapshots";

describe("snapshots", () => {
  it("lists every repository's snapshots newest first, with their size and failures", () => {
    const rows = snapshotRows({
      r1: [
        { snapshot: "old", uuid: "a", state: "SUCCESS", start_time_in_millis: 1, duration_in_millis: 5 },
        {
          snapshot: "new",
          uuid: "b",
          state: "PARTIAL",
          start_time_in_millis: 9,
          duration_in_millis: 200,
          index_details: { a: { size_in_bytes: 100 }, b: { size_in_bytes: 23 } },
          failures: [{ index: "b", shard_id: 0, reason: "IndexShardSnapshotFailedException" }],
          metadata: { policy: "nightly" },
        },
      ],
    });
    expect(rows.map((r) => [r.name, r.sizeBytes, r.policy])).toEqual([
      ["new", 123, "nightly"],
      ["old", null, null],
    ]);
    expect(rows[0].failures).toEqual(["b[0]: IndexShardSnapshotFailedException"]);
  });
});

describe("restore", () => {
  it("sends only what differs from the defaults", () => {
    const r = restoreRequest("r1", "s 1", { indices: ["logs-a", "logs-b"], rename: { pattern: "(.+)", replacement: "restored-$1" }, includeAliases: false, includeGlobalState: false, partial: true });
    expect(r).toEqual({
      path: "/_snapshot/r1/s%201/_restore",
      body: { indices: "logs-a,logs-b", rename_pattern: "(.+)", rename_replacement: "restored-$1", include_aliases: false, partial: true },
    });
    expect(restoreRequest("r1", "s1", RESTORE_DEFAULTS).body).toEqual({});
  });

  it("follows the restored shards' bytes until every one is done", () => {
    const shard = (stage: string, got: number) => ({ stage, index: { size: { total_in_bytes: 100, recovered_in_bytes: got } } });
    expect(recoveryProgress({ a: { shards: [shard("INDEX", 50), shard("DONE", 100)] }, b: { shards: [shard("DONE", 100)] } })).toEqual([
      { index: "a", percent: 75, done: false },
      { index: "b", percent: 100, done: true },
    ]);
  });
});

describe("snapshot lifecycle policies", () => {
  it("marks a policy failing while its last failure is newer than its last success", () => {
    const policy = { name: "<n-{now/d}>", schedule: "1h", repository: "r1" };
    const rows = slmRows({
      ok: { policy, last_success: { snapshot_name: "a", time: 5 }, last_failure: { snapshot_name: "b", time: 3 } },
      bad: { policy, last_success: { snapshot_name: "a", time: 5 }, last_failure: { snapshot_name: "b", time: 7 } },
    });
    expect(rows.map((r) => [r.id, r.failing])).toEqual([
      ["bad", true],
      ["ok", false],
    ]);
  });
});
