import { expect, it, vi } from "vitest";
import type * as Api from "@/lib/roll-api";
import { ApiError } from "@/lib/roll-api";
import { countedSince, none, nowOf, numbersAhead, numbersOf, rangesTo, windowOf } from "./numbers";

const answer = vi.hoisted(() => vi.fn());
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof Api>()), callQuiet: answer }));

it("leaves the numbers out while the server has no such route, and says so of one that's gone", async () => {
  const of = (e: ApiError) => {
    answer.mockRejectedValueOnce(e);
    return numbersOf("/v1/redis/databases/rdb_1", { range: "24h" });
  };
  expect(await of(new ApiError("404 Not Found", 404, undefined, null))).toBe(none);
  await expect(of(new ApiError("no such database", 404, undefined, { error: "no such database" }))).rejects.toThrow("no such database");
});

it("says nobody is cut off only when the last minute counted none", async () => {
  const now = (series: Record<string, (number | null)[]>) => {
    answer.mockResolvedValueOnce({ awake: [1, 1, 1], series });
    return nowOf("/v1/projects/p/branches/b", "pooled_clients", "connections");
  };
  expect(await now({ pooled_clients: [4, 2, 0] })).toBe(0);
  expect(await now({ pooled_clients: [0, 4, 52] })).toBe(52);
  // Not read yet, or it couldn't be: what was there before says nothing of now.
  expect(await now({ pooled_clients: [0, 0, null] })).toBeNull();
  expect(await now({})).toBeNull();
  expect(await now({ connections: [null, null, null, null, 3] })).toBeNull();
  // Its connections were read for minutes and these never: it has no pooler, so nobody is on it.
  expect(await now({ connections: [null, 1, 3, 3, 3] })).toBe(0);
  answer.mockRejectedValueOnce(new Error("The server didn't answer"));
  expect(await nowOf("/v1/projects/p/branches/b", "pooled_clients")).toBeNull();
});

it("says how much was counted since a moment only when it was counted all of that time", async () => {
  const to = Math.floor(Date.now() / 1000);
  // Ten steps of a minute, and the moment is six minutes ago.
  const since = (awake: (number | null)[], rows: (number | null)[]) => {
    answer.mockResolvedValueOnce({ from: to - 600, to, step_s: 60, awake, series: { rows_changed: rows } });
    return countedSince("/v1/projects/p/branches/b", "rows_changed", to - 360);
  };
  const on = Array(10).fill(1);
  expect(await since(on, Array(10).fill(2))).toBe(720);
  // Counting began before it, it slept for a while, and the last minute is on its way.
  expect(await since([1, 1, 1, 1, 1, 0, 0, 1, 1, 1], [null, null, null, 1, 1, null, null, 1, 1, null])).toBe(180);
  // Six steps are too young to be missing: the same with older ones.
  answer.mockResolvedValueOnce({ from: to - 6000, to, step_s: 600, awake: on, series: { rows_changed: [null, null, null, null, 1, 1, 1, 1, 1, 1] } });
  expect(await countedSince("/v1/projects/p/branches/b", "rows_changed", to - 4000)).toBeNull();
  answer.mockResolvedValueOnce({ from: to - 600, to, step_s: 60, awake: on, series: { rows_changed: Array(10).fill(1) } });
  expect(await countedSince("/v1/projects/p/branches/b", "rows_changed", to - 4000)).toBeNull();
});

it("has 90 days only on a page that asks for them, and only of what's older than 30", () => {
  const now = Math.floor(Date.now() / 1000);
  const days = (n: number) => now - n * 86_400;
  expect(rangesTo("90d", days(60))).toEqual(["1h", "6h", "24h", "7d", "30d", "90d"]);
  expect(rangesTo("90d", days(20)).at(-1)).toBe("30d");
  expect(rangesTo("30d", days(60)).at(-1)).toBe("30d");
  expect(windowOf({ range: "90d" }, "24h", "90d").range).toBe("90d");
  // Remembered, or in a link, on a page without them: the longest it has. A range nobody knows is the usual one.
  expect([windowOf({ range: "90d" }).range, windowOf({ range: "1y" }, "6h", "90d").range]).toEqual(["30d", "6h"]);
  // The server has nothing from before them, so they never end earlier than now.
  expect(windowOf({ range: "90d", to: String(days(50)) }, "24h", "90d").to).toBeUndefined();
  answer.mockClear();
  numbersAhead("/v1/apps/services/svc_1/environments/production", { range: "90d" });
  expect(answer).not.toHaveBeenCalled();
});
