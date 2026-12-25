import { expect, test } from "vitest";
import { zoneOf } from "./zone";

test("says the zone a column's times are written in, whoever wrote them, and nothing when it can't be sure", () => {
  expect(zoneOf(["2026-12-23 10:42:07.123+00", null, "2026-12-24 05:25:06.000000+0000", "2026-12-23T22:03:55.000Z", "2026-12-23T22:03:55+00:00"])).toBe("UTC");
  expect(zoneOf(["2026-07-23 10:42:07+02"])).toBe("UTC+2");
  expect(zoneOf(["2026-07-23T10:42:07+05:30", "2026-07-23 10:42:07+0530"])).toBe("UTC+5:30");
  expect(zoneOf(["2026-07-23 10:42:07-10"])).toBe("UTC-10");
  // Summer and winter, no zone, only a day, nothing at all.
  expect(zoneOf(["2026-07-23 10:42:07+02", "2026-12-23 10:42:07+01"])).toBe("");
  expect(zoneOf(["2026-12-23 10:42:07"])).toBe("");
  expect(zoneOf(["2026-12-23 10:42:07Z", "2026-12-23 10:42:07"])).toBe("");
  expect(zoneOf(["2026-12-23", null])).toBe("");
  expect(zoneOf([])).toBe("");
});
