import { expect, test } from "vitest";
import type { NosqlActivity } from "@/lib/nosql-api";
import { because, clientsOf, slowOf, unsaid, warningsOf } from "./activity";

test("clients are counted by app and machine, not by connection", () => {
  const one = { driver_name: "python-driver", driver_version: "3.29.1", username: "scylla", ssl_enabled: true };
  const found = clientsOf([{ ...one, address: "10.0.3.14:51422", keyspace: "shop" }, { ...one, address: "10.0.3.14:51423", keyspace: "events" }, { ...one, address: "[fd00::1]:40210", keyspace: null, ssl_enabled: false }]);
  expect(found.map((c) => [c.from, c.open, c.keyspaces, c.bare])).toEqual([["10.0.3.14", 2, ["shop", "events"], false], ["fd00::1", 1, [], true]]);
});

test("a statement that was slow twice is one line, and those that don't say what they are go by their table", () => {
  const row = { table_names: ["shop.carts"], date: "2026-12-23 21:00:00.000Z", username: "scylla", source_ip: "10.0.3.14" };
  const shape = "SELECT * FROM shop.carts WHERE id = ?";
  const found = slowOf([{ ...row, session_id: "a", duration: 600_000, shape }, { ...row, session_id: "b", duration: 900_000, shape, date: "2026-12-23 20:00:00.000Z" }, { ...row, session_id: "c", duration: 700_000 }]);
  expect(found.map((s) => [s.id, s.longest, s.each.length, s.last])).toEqual([["b", 900, 2, 1_798_059_600], ["c", 700, 1, 1_798_059_600]]);
  const bare = [{ ...row, session_id: "a", duration: 600_000 }, { ...row, session_id: "b", duration: 900_000 }];
  expect(slowOf(bare)).toHaveLength(1);
  const texts = (a: string, b: string) => new Map([["a", { cql: a, values: [] }], ["b", { cql: b, values: [] }]]);
  expect(slowOf(bare, texts("SELECT * FROM shop.carts", "SELECT id FROM shop.carts"))).toHaveLength(2);
  expect(slowOf(bare, texts("SELECT * FROM shop.carts WHERE note = 'a'", "SELECT * FROM shop.carts WHERE note = 'b'"))).toHaveLength(1);
  // What the page itself asks for isn't somebody's slow query.
  expect(slowOf([{ ...row, table_names: ["system.clients"], session_id: "d", duration: 900_000 }])).toHaveLength(0);
});

test("it says why only where the statement shows it", () => {
  expect(because("SELECT * FROM a WHERE product_id = ? ALLOW FILTERING")).toContain("An index on product_id");
  expect(because("select count(*) from a")).toContain("reads every row");
  expect(because("SELECT * FROM a")).toContain("whole table");
  expect(because("SELECT * FROM a WHERE note = 'allow filtering'")).toBe("");
  expect(because("SELECT * FROM a LIMIT 5")).toBe("");
  expect(because("INSERT INTO a (id) VALUES (1)")).toBe("");
});

test("what the page keeps has no word of a statement, whatever the server sends", () => {
  const slow = { session_id: "a", duration: 600_000, table_names: ["shop.carts"], command: "SELECT 's3cret'", parameters: { "param[0]": "s3cret" } };
  const kept = unsaid({ slow_queries: [slow], warnings: [{ at_ms: 1000, role: "app", statement: "s3cret", warning: "s3cret" }] } as unknown as NosqlActivity);
  expect(JSON.stringify(kept)).not.toContain("s3cret");
  expect(slowOf(kept.slow_queries)).toMatchObject([{ longest: 600, tables: ["shop.carts"] }]);
  expect(warningsOf(kept.warnings)).toMatchObject([{ at: 1, user: "app", statement: "" }]);
});
