import { expect, it } from "vitest";
import { postgres } from "../postgres/dialect";
import { Refused } from "./dialect";
import * as words from "./words";
import type { Table } from "./tables";

const { onlyReads } = postgres;
const changes = (sql: string) => words.changes(postgres, sql);
const fates = (sql: string) => words.fates(postgres, sql);
const goes = (sql: string) => words.goes(postgres, sql);
const lostAt = (sql: string, message: string) => words.lostAt(postgres, sql, message);
const meant = (sql: string, what: "table" | "column", at: ReturnType<typeof lostAt>, of: readonly Table[]) => words.meant(postgres, sql, new Refused("", "", what), at, of);
const asks = (sql: string, branch: string, known: Parameters<typeof words.asks>[3]) => words.asks(postgres, sql, branch, known);
const table = (name: string, columns: string[], schema = "public"): Table => ({ id: name, schema, name, kind: "table", rows: 1, bytes: 1, columns: columns.map((c) => [c, "text"] as const), column_count: columns.length, key: [] });
const tables = [table("orders", ["id", "email", "placed_at"]), table("customers", ["id", "name", "Plan"]), table("events", ["at"], "analytics")];
const next = (sql: string) => words.complete(postgres, sql, sql.length, tables)?.all.map((n) => n.text);

it("tells SQL that only reads from SQL that can change something", () => {
  for (const sql of [
    "select 1",
    "-- why\nselect * from orders where note = 'delete me';",
    "with a as (select 1) select * from a",
    "explain select 1; show all",
    "explain (generic_plan) delete from orders where id = $1",
    "/* why /* really */ */ (select 1)",
    "select E'it\\'s; delete', $a$ drop $a$, \"update\" from t where id = $1",
  ])
    expect(onlyReads(sql), sql).toBe(true);
  for (const sql of [
    "",
    "delete from orders",
    "select 1; drop table orders",
    "with d as (delete from orders returning *) select * from d",
    "explain analyze delete from orders",
    "explain (analyze, buffers) update orders set id = 1",
    "select * into copy from orders",
    "copy orders to program 'cat'",
    "call tidy()",
    "do $$ begin delete from orders; end $$",
    "commit",
    "select 1; commit; delete from orders",
    "select pg_terminate_backend(1)",
    "select \"dblink_exec\"('x', 'y')",
    // Where a quote or a comment ends is where Postgres ends it.
    "select E'\\''; commit; delete from orders; --'",
    "select E'a'\n'\\''; commit; delete from orders; --'",
    "select 1 as a$b$; commit; delete from orders; select 1 as a$b$",
    "select 1 as é$b$; commit; delete from orders; select 1 as é$b$",
    "select 1 as \u00a0$b$; commit; delete from orders; select 1 as \u00a0$b$",
    "/* /* */ ' */ select 1; delete from orders; --'",
    "select 1 -- x\rdelete from orders",
  ])
    expect(onlyReads(sql), sql).toBe(false);
});

it("offers what could come next", () => {
  expect(next("select * from o")).toEqual(["orders"]);
  expect(next("select * from orders where pl")).toEqual(["placed_at"]);
  expect(next("select * from orders o join customers c on o.")).toEqual(["id", "email", "placed_at"]);
  expect(next("select * from customers c where c.p")).toEqual(['"Plan"']);
  expect(next("select * from an")).toEqual(["analytics.events"]);
  expect(next("SELECT * FROM orders WH")).toEqual(["WHERE", "WHEN"]);
  expect(next("select * from orders where email = 'o")).toBeUndefined();
  expect(next("select * from orders")).toBeUndefined();
});

it("finds the word Postgres didn't know, and the one that was meant", () => {
  const sql = "select emial from orders";
  const at = lostAt(sql, 'Column "emial" does not exist');
  expect(at).toEqual({ from: 7, to: 12 });
  expect(meant(sql, "column", at, tables)).toBe("email");
  expect(lostAt("select a, a from b", 'Column "a" does not exist')).toBeNull();
  expect(meant("select * from ordrs", "table", { from: 14, to: 19 }, tables)).toBe("orders");
  expect(meant("select * from invoices", "table", { from: 14, to: 22 }, tables)).toBeNull();
});

it("knows what a script without its commit leaves behind", () => {
  expect(fates("delete from orders; select 1")).toEqual(["kept", "kept"]);
  expect(fates("insert into a values (1); begin; delete from orders -- commit;")).toEqual(["open", "open", "open"]);
  expect(fates("BEGIN; delete from orders; savepoint a; rollback to a; COMMIT; delete from a")).toEqual(Array(6).fill("kept"));
  expect(fates("start transaction; delete from orders; rollback; insert into a values ('begin')")).toEqual(["back", "back", "back", "kept"]);
});

it("says what a statement changes", () => {
  expect(changes("select 1; delete from orders where id = 4; DROP TABLE if exists analytics.events")).toBe("deletes rows of orders and drops the table analytics.events");
  expect(changes("update \"Order Items\" set qty = 0")).toBe('changes every row of "Order Items"');
  expect(changes("with old as (select 1) insert into orders select * from old")).toBe("adds rows to orders");
  expect(changes("create unique index concurrently orders_email on orders (email)")).toBe("creates the index orders_email");
  expect(changes("select 'drop table orders'")).toBe("");
  expect(changes("vacuum")).toBe("");
});

it("asks before rows go: how many, what finds them, and what's true about bringing them back", () => {
  const sql = "delete from only app.sessions s -- old\nwhere expires_at < now()\n  and id in (select id from x where a = 'returning') returning id";
  expect(goes(sql)).toEqual({ of: "app.sessions", finds: "where expires_at < now()\n  and id in (select id from x where a = 'returning')", count: "select count(*) from only app.sessions s where expires_at < now()\n  and id in (select id from x where a = 'returning')" });
  expect(goes('truncate table "Order Items" restart identity')).toEqual({ of: '"Order Items"', finds: "", count: 'select count(*) from "Order Items"' });
  // More than its own table decides, or more goes than its own rows.
  for (const more of ["delete from a using b where a.id = b.id", "truncate a cascade", "truncate a, b", "delete from a; select 1", "with x as (select 1) delete from a", "update a set b = 1"]) expect(goes(more), more).toBeNull();

  expect(asks("delete from sessions where id < 9", "main", { rows: 1214, back: "7 days" })).toEqual({ says: "Delete 1,214 rows of sessions? Backups can bring them back for 7 days.", finds: "where id < 9" });
  expect(asks("delete from sessions", "main", { rows: 3, back: null }).says).toBe("Delete all 3 rows of sessions? They can't be brought back.");
  expect(asks("delete from sessions where id = 9", "main", { rows: 1, back: null }).says).toBe("Delete 1 row of sessions? It can't be brought back.");
  expect(asks("delete from sessions where id = 9", "main", { rows: 0, back: null }).says).toBe("Delete the rows of sessions this finds? There are none right now.");
  // What isn't known isn't said.
  expect(asks("truncate sessions", "main", { rows: null }).says).toBe("Delete every row of sessions?");
  expect(asks("drop table a", "main", { back: "7 days" }).says).toBe("Run it on main? It drops the table a. For 7 days, backups can bring back what was there.");
  expect(asks("insert into a values (1)", "main", { back: null }).says).toBe("Run it on main? It adds rows to a.");
});
