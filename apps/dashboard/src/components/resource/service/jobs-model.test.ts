import { expect, test } from "vitest";
import type { Job } from "@/lib/apps-api";
import { asBefore, byHand, fits, nameFrom, neverComes, rowsOf, type State } from "./jobs-model";

const job = (id: string, command: string) => ({ id, command, status: "succeeded" }) as Job;
const state = (name: string, last?: string) => ({ name, next_run_at: 1, last: last ? { job: last, status: "succeeded", started_at: 1 } : null }) as State;
const digests = { name: "digests", schedule: "0 7 * * *", command: "node digests.js" };

test("a schedule that was taken away stays with its runs until the deploy, and one that's new waits for it", () => {
  const jobs = [job("j3", "npm run seed"), job("j2", "node carts.js"), job("j1", "node digests.js")];
  const rows = rowsOf([digests, { name: "report", schedule: "@daily", command: "node report.js" }], [state("carts", "j2"), state("digests", "j1")], jobs);
  expect(rows.map((r) => [r.name, !!r.set, !!r.state, r.runs.map((j) => j.id)])).toEqual([
    ["carts", false, true, ["j2"]],
    ["digests", true, true, ["j1"]],
    ["report", true, false, []],
  ]);
  expect(byHand(jobs, rows).map((j) => j.id)).toEqual(["j3"]);
});

test("the next run is told from what was set before, in the schedule's own time zone", () => {
  // A Thursday, 07:00 in Berlin.
  const at = Date.UTC(2026, 11, 24, 6, 0);
  expect(fits("0 7 * * *", "Europe/Berlin", at)).toBe(true);
  expect(fits("0 7 * * *", undefined, at)).toBe(false);
  expect(fits("0 8 * * *", "Europe/Berlin", at)).toBe(false);
  expect(fits("0 */6 * * 1-5", undefined, at)).toBe(true);
  expect(fits("*/15 7 * * 0,6", "Europe/Berlin", at)).toBe(false);
  expect(fits("0 6 1 * 4", undefined, at)).toBe(true);
  expect(fits("@hourly", undefined, at)).toBe(true);
  // Names aren't read, so they're no reason to say it changed.
  expect(fits("0 7 * DEC MON-FRI", "Europe/Berlin", at)).toBe(true);
});

test("a schedule has a name the server takes, and one of its own", () => {
  expect(nameFrom("node dist/clean-sessions.js", [])).toBe("clean-sessions");
  expect(nameFrom("/api/cron/Refresh_Prices?all=1", ["refresh-prices"])).toBe("refresh-prices-2");
  expect(nameFrom("./123", [])).toBe("job");
});

test("a server that names the schedule tells its runs from the same command run by hand, and what's live from what was set since", () => {
  const jobs = [{ ...job("j4", "node digests.js"), actor: "usr_ada" }, { ...job("j3", "node old.js"), schedule: "digests" }, job("j2", "node digests.js")];
  const live = { ...state("digests", "j3"), schedule: "0 7 * * *", timezone: "UTC" };
  const rows = rowsOf([digests], [live], jobs);
  expect(rows[0].runs.map((j) => j.id)).toEqual(["j3", "j2"]);
  expect(byHand(jobs, rows).map((j) => j.id)).toEqual(["j4"]);
  expect(asBefore(digests, live)).toBe(false);
  expect(asBefore({ ...digests, timezone: "Europe/Berlin" }, live)).toBe(true);
  expect(asBefore({ ...digests, schedule: "0 8 * * *" }, live)).toBe(true);
});

test("a schedule whose months never have its days", () => {
  for (const s of ["0 0 30 2 *", "0 0 31 2,4,6,9,11 *", "0 0 30-31 2 *", "0 0 30/1 2 *"]) expect(neverComes(s), s).toBe(true);
  for (const s of ["0 0 29 2 *", "0 0 31 * *", "0 0 30 2 MON", "0 0 30,1 2 *", "0 0 L 2 *", "0 0 31 FEB *", "@daily", "*/5 * * * *"]) expect(neverComes(s), s).toBe(false);
});
