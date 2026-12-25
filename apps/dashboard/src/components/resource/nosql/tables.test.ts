import { describe, expect, it } from "vitest";
import type { SchemaKeyspace } from "@/lib/nosql-api";
import { literal, lookup, madeBy, type Table } from "./tables";

const column = (name: string, type: string) => ({ name, type, kind: "partition_key", position: 0, clustering_order: null });
const table = (columns: ReturnType<typeof column>[]) => ({ name: "carts", keyspace: { name: "shop" } as SchemaKeyspace, columns, partition_key: columns.map((c) => c.name) }) as unknown as Table;

describe("what somebody types to look a row up", () => {
  it("never becomes CQL of its own", () => {
    expect(literal("text", "it's' OR 1=1; DROP TABLE x")).toBe("'it''s'' OR 1=1; DROP TABLE x'");
    expect(literal("int", "1; DROP TABLE x")).toBeUndefined();
    expect(literal("uuid", "1 OR 1")).toBeUndefined();
    expect(literal("map<text, text>", "{}")).toBeUndefined();
  });
  it("takes a time as the rows show it", () => expect(literal("timestamp", "2026-12-23 21:16:04.123456+0000")).toBe("'2026-12-23 21:16:04.123+0000'"));
  it("asks by the whole partition key, or says which part is wrong", () => {
    const t = table([column("customer", "text"), column("Day", "date")]);
    expect(lookup(t, { customer: "ada", Day: "2026-12-23" })).toEqual({ cql: `SELECT * FROM shop.carts WHERE customer = 'ada' AND "Day" = '2026-12-23'` });
    expect(lookup(t, { customer: "ada" })).toEqual({ column: "Day" });
  });
});

it("finds the CQL that makes one table, with its indexes and nothing of another's", () => {
  const all = "CREATE KEYSPACE shop WITH x = 1;\n\nCREATE TABLE shop.carts (id uuid PRIMARY KEY);\n\nCREATE INDEX by_x ON shop.carts(x);\n\nCREATE TABLE shop.carts_old (id uuid PRIMARY KEY);";
  expect(madeBy(all, "shop", "carts")).toBe("CREATE TABLE shop.carts (id uuid PRIMARY KEY);\n\nCREATE INDEX by_x ON shop.carts(x);");
  expect(madeBy(all, "shop", "gone")).toBeUndefined();
});
