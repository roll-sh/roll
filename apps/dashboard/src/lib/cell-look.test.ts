import { expect, test } from "vitest";
import { lookOf, timeOf, tonesOf } from "./cell-look";

test("a column is shown as what it holds", () => {
  const paid = ["paid", "paid", "shipped", "paid", "refunded", "paid"];
  expect(lookOf("status", "text", paid)).toBe("word");
  expect(lookOf("name", "text", ["Ana", "Ben", "Cy", "Di"])).toBe("text");
  expect(lookOf("order_id", "bigint", [])).toBe("id");
  expect(lookOf("total", "numeric(10,2)", [])).toBe("number");
  expect(lookOf("interval", "interval", [])).toBe("text");
  expect(lookOf("tags", "text[]", [])).toBe("data");
  // A query's answer has no types.
  expect(lookOf("count", "", ["12", null, "9.5"])).toBe("number");
  expect(lookOf("at", "", ["2026-12-23 10:42:07+00"])).toBe("time");
  // A refund is how an order can end, not a failure.
  expect([...tonesOf(paid)]).toEqual([["paid", "good"], ["refunded", "a"], ["shipped", "b"]]);
  expect(tonesOf(["failed", "paid"]).get("failed")).toBe("bad");
});

test("a time keeps the zone it's written in, and says its year only when it isn't this one", () => {
  expect(timeOf("2026-12-23 23:42:07.1234+00", 2026)).toEqual({ day: "Dec 23", time: "23:42:07" });
  expect(timeOf("2024-02-01", 2026)).toEqual({ day: "Feb 1, 2024", time: "" });
  expect(timeOf("infinity", 2026)).toBeNull();
});
