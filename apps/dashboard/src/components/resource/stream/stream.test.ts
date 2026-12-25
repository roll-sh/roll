import { describe, expect, it } from "vitest";
import { written } from "./connect";
import { endingAt, furthest, groupOf, hoursOf, sinceMade, type Group } from "./data";
import { notOpened } from "./parts";
import { cameAlong, goesByTime, movesBy, saysMoves, standing, streamOpens, stuckOf, type Goal } from "./words";

const now = Date.UTC(2026, 11, 23, 20, 0);
const secs = now / 1000;
type Read = { lag: number; ago: number; partition?: number };
const group = (reads: readonly Read[], readers = 1): Group =>
  groupOf({
    group_id: "analytics",
    group: { state: "Stable", members: Array.from({ length: readers }, (_, i) => ({ member_id: "m" + i, client_id: "analytics-" + i, client_host: "/10.0.0." + i, assigned: [["page.viewed", reads.map((r, p) => r.partition ?? p)]] })) },
    http_consumers: [],
    offsets: reads.map((r, i) => ({ topic: "page.viewed", partition: r.partition ?? i, committed_offset: 1000, high_watermark: 1000 + r.lag, lag: r.lag, committed_at: secs - r.ago })),
    lag: reads.reduce((n, r) => n + r.lag, 0),
  });

describe("how a group stands", () => {
  it("is wrong only where there's something to read and nobody reads it", () => {
    expect(standing(group([{ lag: 0, ago: 9000 }]), now)).toMatchObject({ says: "Caught up" });
    expect(standing(group([{ lag: 221, ago: 2 }]), now)).toEqual({ says: "Reading, 221 left", why: "It's reading, with 221 messages left" });
    expect(standing(group([{ lag: 603, ago: 3 * 3600 }], 0), now)).toMatchObject({ says: "603 behind", bad: true });
    expect(standing(group([{ lag: 21_000, ago: 3000 }, { lag: 0, ago: 1 }]), now)).toMatchObject({ bad: true, why: expect.stringContaining("Partition 0 hasn't been read since") });
  });
  it("lets an app start again, and doesn't miss one that nobody has used for days", () => {
    expect(standing(group([{ lag: 40, ago: 60 }], 0), now).bad).toBeUndefined();
    expect(standing(group([{ lag: 48_000, ago: 19 * 86_400 }], 0), now)).toMatchObject({ says: "Not in use" });
  });
  it("names the partitions that aren't read", () => {
    expect(stuckOf(group([{ lag: 500, ago: 900, partition: 4 }, { lag: 20, ago: 900, partition: 5 }, { lag: 900, ago: 10, partition: 7 }]), now)).toEqual([{ topic: "page.viewed", partitions: [4], last: secs - 900 }]);
  });
});

it("says one number for how far behind it is: what the list says now, without who left days ago", () => {
  const left = group([{ lag: 48_000, ago: 19 * 86_400 }], 0);
  const all = { list: [{ group_id: "left", lag: 48_000 }, { group_id: "analytics", lag: 900 }], whole: { left, analytics: group([{ lag: 900, ago: 900 }]) } } as unknown as Parameters<typeof furthest>[0];
  expect(furthest(all, now)).toBe(900);
  expect(furthest({ list: all!.list.slice(0, 1), whole: { left } }, now)).toBeUndefined();
  const was = { awake: [1, 1], series: { lag: [10, 700], stored_bytes: [5, 6] } } as unknown as Parameters<typeof endingAt>[0];
  expect(endingAt(was, { lag: 900, waiting: 3 }).series).toEqual({ lag: [10, 900], stored_bytes: [5, 6] });
  expect(endingAt(was, { lag: undefined })).toBe(was);
});

describe("what it was charged for, by the hour", () => {
  it("is a second's worth, and an hour nothing came in is none", () => {
    const at = secs + 1800;
    const { series, from, step_s } = hoursOf({ usage: [{ hour: secs, bytes_in: 1800, bytes_out: 0, records_in: 3600 }, { hour: secs - 3600, bytes_in: 7200, bytes_out: 3600, records_in: 3600 }], storage: [{ at: secs + 12, local_bytes: 5, remote_bytes: 90 }] }, "24h", at);
    expect(step_s).toBe(3600);
    expect(from).toBe(secs - 23 * 3600);
    // The hour that isn't over is divided by what there was of it.
    expect(series.messages_in!.slice(-3)).toEqual([0, 1, 2]);
    expect(series.bytes_in!.slice(-2)).toEqual([2, 1]);
    expect(series.stored_bytes!.slice(-2)).toEqual([null, 90]);
  });
  it("is nothing for the hours before it was made, not none", () => {
    const was = hoursOf({ usage: [], storage: [] }, "24h", secs + 1800);
    const now = sinceMade(was, secs - 3600 + 60);
    expect([now.series.messages_in!.slice(-3), now.awake.slice(-3)]).toEqual([[null, 0, 0], [null, 1, 1]]);
    expect(sinceMade(was, secs - 90 * 86_400)).toBe(was);
  });
});

it("names the places for a key that isn't made, and hides one that is", () => {
  const s = { bootstrap: "orders.example:9092", security_protocol: "SASL_SSL", http: "https://orders.example/v1/streams/st", topic_list: [] };
  expect(written("env", s, null)).toContain("KAFKA_PASSWORD=KEY_SECRET");
  expect(written("node", s, { username: "u", secret: "hidden-one" }, false)).not.toContain("hidden-one");
  expect(written("node", s, { username: "u", secret: "hidden-one" })).toContain("hidden-one");
});

it("asks before a limit counts again for a topic that kept every key, and only then", () => {
  expect(goesByTime({ policy: "compact", keeps: 7 * 86_400_000, most: -1 })).toContain("Keys that weren't written in the last 7 days are deleted.");
  expect(goesByTime({ policy: "compact", keeps: -1, most: 5e9 })).toContain("where a partition holds more than");
  expect(goesByTime({ policy: "compact", keeps: -1, most: -1 })).toBeUndefined();
  expect(goesByTime({ policy: "compact,delete", keeps: 86_400_000, most: -1 })).toBeUndefined();
});

describe("what moving a group means", () => {
  // Partition 0 has read to 900 of 1000, partition 1 to 1000 of 1000, both an hour ago. The oldest are gone up to 100.
  const parts = [900, 1000].map((read, partition) => ({ partition, read, end: 1000, lag: 1000 - read, last: secs - 3600 }));
  const ends = (newest: number) => parts.map(({ partition }) => ({ partition, log_start_offset: 100, high_watermark: 1000, max_timestamp: newest }));
  const says = (goal: Goal, newest = now) => saysMoves(movesBy(goal, parts, ends(newest)), goal);
  it("counts to the ends, and past the newest message", () => {
    expect(says({ to: "latest" })).toBe("Skips 100 messages, nobody in this group will read them.");
    expect(says({ to: "earliest" })).toBe("Reads 1,700 messages again.");
    expect(says({ to: "time", ms: now }, now - 1)).toBe("Skips 100 messages, nobody in this group will read them.");
  });
  it("says both where partitions go both ways, and no number it doesn't have", () => {
    const back = says({ to: "time", ms: now - 7200_000 });
    expect(back).toMatch(/reads messages again.*skips what's in between/);
    expect(back).not.toMatch(/\d/);
    expect(saysMoves(movesBy({ to: "time", ms: now - 60_000 }, parts.slice(0, 1), ends(now)), { to: "time", ms: 0 })).toMatch(/^Skips what it hasn't read/);
    expect(saysMoves({ skips: 1, again: 30, on: 0, back: 0, either: 0 }, null)).toBe("Skips 1 message, nobody in this group will read it. Reads 30 messages again.");
  });
  it("doesn't count what's gone already", () => {
    const old = [{ partition: 0, read: 20, end: 1000, lag: 980 }];
    expect(saysMoves(movesBy({ to: "earliest" }, old, ends(now)), { to: "earliest" })).toBe("It's there already, so nothing is skipped or read again.");
  });
});

it("asks about each key when a stream is protected, and says which apps go on, which stop and what stays open", () => {
  const key = { username: "k1", label: "", created_at: 1000, made_by: "usr_3" };
  const say = (more: object) => streamOpens({ keys: [key] as never, ...more }, (id) => "/v1/streams/" + id, "st_1", (by, ms) => `${by} ${ms}`);
  const all = say({ services: [{ name: "web" }, { name: "web" }], services_stop: [{ name: "mailer" }], services_elsewhere: 2, open_branches: [{ id: "st_2", name: "try" }], open_branches_elsewhere: 1 });
  expect(all.goes).toEqual([{ name: "k1", end: "/v1/streams/st_1/keys/k1", says: "usr_3 1000000" }]);
  expect(all.also).toEqual(["web goes on getting its messages.", "mailer stops getting its messages, because whoever set that up can't open it any more.", "2 apps of other projects go on getting them too.", "1 branch of it in other projects stays open."]);
  expect(all.open).toEqual([{ name: "try", at: "/v1/streams/st_2" }]);
  // What couldn't be read isn't nothing.
  expect(say({ services: null }).unheard).toBe("Couldn't read which apps get its messages.");
});
it("says which keys came along with a stream from another project", () => {
  const key = (label: string, before?: boolean) => ({ username: "rk_" + label, label, created_at: 1000, before });
  expect(cameAlong([key("own"), key("later", false)])).toBeUndefined();
  expect(cameAlong([key("old", true), key("own")])?.says).toBe("The key old is from before this stream was moved to this project. Whoever has it still gets in.");
  expect(cameAlong([key("a", true), key("b", true)])?.says).toMatch(/^2 keys are from before .* has them still gets in\.$/);
});
it("numbers the readers of somebody who isn't told which apps they are", () => {
  const { readers } = groupOf({ group_id: "g", group: { state: "Stable", members: [{ member_id: "a", assigned: [] }, { member_id: "b", assigned: [] }] }, http_consumers: [], offsets: [], lag: 0 } as unknown as Parameters<typeof groupOf>[0]);
  expect(readers.map((r) => [r.name, r.from])).toEqual([["Reader 1", undefined], ["Reader 2", undefined]]);
});

it("takes the server's answer to a move, which says nothing of who reads", () => {
  const now = groupOf({ group_id: "g", offsets: [{ topic: "orders", partition: 0, committed_offset: 42, high_watermark: 60, lag: 18 }], lag: 18 } as unknown as Parameters<typeof groupOf>[0]);
  expect(now).toMatchObject({ id: "g", lag: 18, readers: [], on: [{ topic: "orders", lag: 18, parts: [{ partition: 0, read: 42 }] }] });
});

it("says that somebody may not open messages only when that's the answer", () => {
  expect(notOpened(403)).toBe("You may not open these.");
  for (const other of [401, 404, 429, 500, 503, undefined]) expect(notOpened(other)).not.toContain("may not");
  // A server that keeps no list of who opened them says 503 for other reasons.
  expect(notOpened(503, "It's starting.")).toBe("They couldn't be loaded. It's starting.");
  expect(notOpened(503, "", true)).toContain("couldn't write down");
});
