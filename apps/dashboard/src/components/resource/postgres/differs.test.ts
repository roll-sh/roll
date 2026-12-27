import { expect, it } from "vitest";
import type { Tables } from "../sql/host";
import { tablesOf } from "./dialect";
import { differs } from "./differs";

const of = (all: Record<string, string[]>, total = Object.keys(all).length): Tables => ({
  tables: tablesOf(Object.entries(all).map(([name, columns], i) => ({ id: String(i), schema: "public", name, kind: "table", rows: 0, bytes: 0, columns: columns.map((name) => ({ name, type: "text", nullable: true })), column_count: columns.length, key: [] }) as never)),
  total,
});

it("tells the tables and columns only one of two branches has, and nothing when a list was cut off", () => {
  const main = of({ orders: ["id", "note"], coupons: ["code"] });
  expect(differs(of({ orders: ["id", "gift"], cards: ["id"] }), main)).toEqual({ only: ["orders.gift", "cards"], lacks: ["orders.note", "coupons"] });
  expect(differs(main, main)).toEqual({ only: [], lacks: [] });
  expect(differs(main, of({ orders: ["id"] }, 4000))).toBeNull();
});
