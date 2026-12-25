import { expect, it } from "vitest";
import { inZone, markOf, usualColumns } from "./discover";

it("shows a moment in one zone, whichever language answered with it", () => {
  expect(inZone("2026-12-24T04:03:10.000Z", "Europe/Berlin")).toBe("2026-12-24 05:03:10.000");
  expect(inZone("2026-12-24 04:03:10", "Europe/Berlin")).toBe("2026-12-24 05:03:10.000");
  // Seconds since 1970 aren't milliseconds: the engine's own way of writing it stays.
  expect(inZone("1798084990", "Europe/Berlin")).toBe("1798084990");
});

it("shows a log by its level, its service and what it says, and anything else by what it holds", () => {
  const log = [new Map([["@timestamp", "1"], ["agent.id", "a"], ["http.request.method", "GET"], ["message", "slow"], ["service.name", "web"], ["log.level", "warn"]])];
  expect(usualColumns(log, "@timestamp", [])).toEqual(["log.level", "service.name", "message"]);
  expect(usualColumns(log, "@timestamp", [], true)).toEqual(["message", "log.level", "service.name"]);
  expect(usualColumns(log, "@timestamp", ["agent.id"])).toEqual(["agent.id"]);
  expect(usualColumns([new Map([["at", "1"], ["total", "12"], ["status", "paid"]])], "at", [])).toEqual(["status", "total"]);
});

it("marks only what isn't fine", () => {
  expect(["info", "WARN", "error", "30", "50"].map(markOf("log.level"))).toEqual([undefined, "warn", "bad", undefined, "bad"]);
  expect(["200", "404", "502"].map(markOf("http.response.status_code"))).toEqual([undefined, undefined, "bad"]);
  expect(markOf("service.name")("error")).toBeUndefined();
});
