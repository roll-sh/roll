import { expect, it } from "vitest";
import { mysql } from "../mysql/dialect";
import { sqlite } from "../sqlite/dialect";
import { rowSql, rowsSql, writtenSql, type Table, type View } from "./tables";
import { lostAt } from "./words";

type Rows = { all: () => object[]; get: () => object };
/** Node's own SQLite, which its types here don't know yet. */
const { DatabaseSync } = process.getBuiltinModule("node:sqlite" as "node:fs") as unknown as { DatabaseSync: new (path: string) => { exec: (sql: string) => void; prepare: (sql: string) => Rows } };

const all: View = { term: "", filters: [], sort: [] };

it("asks SQLite for a table's rows in SQL that SQLite takes", () => {
  const db = new DatabaseSync(":memory:");
  db.exec(`create table "or""ders" (id integer primary key, email text, note, file blob, created_at text);
    insert into "or""ders" values (1, 'o''neil@a.b', 5, x'0aff', '2026-01-01'), (2, 'half 50%_off', 'five', null, '2026-01-02'), (3, null, null, null, null)`);
  const orders: Table = { id: 'or"ders', schema: "", name: 'or"ders', kind: "table", rows: null, columns: [["id", "INTEGER"], ["email", "TEXT"], ["note", ""], ["file", "BLOB"], ["created_at", "TEXT"]], column_count: 5, key: ["id"] };
  const rows = (view: Partial<View>) => db.prepare(rowsSql(sqlite, orders, { ...all, ...view }, 9)).all().map((r) => Object.values(r));
  // The newest first, and bytes as SQL writes them.
  expect(rows({})).toEqual([["3", null, null, null, null], ["2", "half 50%_off", "five", null, "2026-01-02"], ["1", "o'neil@a.b", "5", "x'0aff'", "2026-01-01"]]);
  const ids = (view: Partial<View>) => rows(view).map(([id]) => id);
  expect(ids({ term: "50%_" })).toEqual(["2"]);
  expect(ids({ filters: [{ column: "email", op: "contains", value: "o'neil" }] })).toEqual(["1"]);
  // A column of no type has numbers and texts beside each other.
  expect(ids({ filters: [{ column: "note", op: "=", value: "5" }] })).toEqual(["1"]);
  expect(ids({ filters: [{ column: "note", op: "=", value: "five" }] })).toEqual(["2"]);
  expect(ids({ filters: [{ column: "file", op: "=", value: "x'0aff'" }] })).toEqual(["1"]);
  // One without a value is different too.
  expect(ids({ filters: [{ column: "email", op: "≠", value: "o'neil@a.b" }] })).toEqual(["3", "2"]);
  expect(Object.values(db.prepare(rowSql(sqlite, orders, ["2"])).get())[1]).toBe("half 50%_off");
  expect(db.prepare(writtenSql(sqlite, orders, { ...all, term: "x" })).all()).toEqual([]);
});

it("quotes for MySQL as MySQL reads it", () => {
  const orders: Table = { id: "app.orders", schema: "app", name: "orders", kind: "table", rows: null, columns: [["id", "bigint unsigned"], ["na`me", "varchar(20)"], ["file", "blob"]], column_count: 3, key: ["id"] };
  const sql = rowsSql(mysql, orders, { ...all, filters: [{ column: "na`me", op: "=", value: "x' or 1=1 --\\" }] }, 9);
  expect(sql).toContain("where t.`na``me` = 'x'' or 1=1 --\\\\'");
  expect(sql).toContain("from `app`.`orders` t");
  expect(rowsSql(mysql, orders, { ...all, term: "50%" }, 9)).toContain("like '%50\\\\%%'");
  expect(writtenSql(mysql, { ...orders, schema: "shop", name: "order" }, all)).toBe("select *\nfrom shop.`order`\norder by id desc\nlimit 100;");
});

it.each([
  [sqlite, ["select replace(a, 'x', 'delete') from t", "pragma table_info(t)", "with a as (select 1) select * from a", "explain delete from t"], ["with a as (select 1) delete from t", "pragma user_version = 5", "pragma user_version(5)", "vacuum", "select 1; drop table t", ""]],
  [mysql, ["select `update` from t", "show tables", "desc t", "explain delete from t", "select \"a; delete from t\""], ["select 1 /*! into outfile 'x' */", "explain analyze delete from t", "with a as (select 1) update t set a = 1", "select a into @b from t", "select 1 # why\n; delete from t", "call tidy()"]],
] as const)("tells SQL that only reads from SQL that can change something in $name", (dialect, reads, writes) => {
  for (const sql of reads) expect(dialect.onlyReads(sql), sql).toBe(true);
  for (const sql of writes) expect(dialect.onlyReads(sql), sql).toBe(false);
});

it("finds where each got lost, in the statement it was about", () => {
  const found = (d: typeof sqlite, sql: string, message: string, from?: number) => {
    const at = lostAt(d, sql, message, from);
    return at && [at.from, sql.slice(at.from, at.to)];
  };
  expect(found(sqlite, "selct 1", 'near "selct": syntax error')).toEqual([0, "selct"]);
  expect(found(sqlite, "select * from a; select * from a", "no such table: a", 17)).toEqual([31, "a"]);
  expect(found(sqlite, "select (1", "incomplete input")).toEqual([9, ""]);
  expect(found(mysql, "select * form t", "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'form t' at line 1")).toEqual([9, "form"]);
  expect(found(mysql, "select nme from users", "Unknown column 'nme' in 'field list'")).toEqual([7, "nme"]);
  expect(found(mysql, "select * from ordrs", "Table 'app.ordrs' doesn't exist")).toEqual([14, "ordrs"]);
});
