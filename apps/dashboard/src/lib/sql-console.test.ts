import { expect, it } from "vitest";
import { destructive, redactSql, scriptOf, statements, toCsv } from "./sql-console";

/** The console's history never keeps a password, asks before what can't be taken back (and only
 *  that), and a result downloads as CSV a spreadsheet reads. */
it("keeps no password, asks before a drop or an unbounded delete, and writes CSV", () => {
  expect(redactSql("create role app login password 'hunter2';")).toBe("create role app login password '…';");
  expect(redactSql("alter user ada with encrypted password 'it''s';")).toBe("alter user ada with encrypted password '…';");
  expect(redactSql("select dblink('host=db password=s3cret user=x')")).toBe("select dblink('host=db password=… user=x')");
  expect(redactSql("-- postgres://ada:pw@host/db")).toBe("-- postgres://ada:…@host/db");
  expect(redactSql("select 1")).toBe("select 1");

  expect(destructive("select 1; drop table users;")).toEqual(["drops table"]);
  expect(destructive("truncate orders")).toEqual(["truncates a table"]);
  expect(destructive("delete from orders")).toEqual(["deletes every row of a table"]);
  expect(destructive("delete from orders where id = 1; update t set a = 1 where b = 2")).toEqual([]);
  expect(destructive("update t set a = 1")).toEqual(["updates every row of a table"]);
  // In a string, a comment or a dollar-quoted body, it's not a statement.
  expect(destructive("select 'drop table x'; -- drop table y\nselect $$drop table z$$")).toEqual([]);

  expect(toCsv(["id", "note"], [["1", 'a "b", c'], ["2", null]])).toBe('id,note\r\n1,"a ""b"", c"\r\n2,\r\n');
});

it("ends a statement where SQLite and MySQL end it", () => {
  const cut = (sql: string, syntax: "sqlite" | "mysql") => scriptOf(sql, syntax).map((s) => s.sql);
  // A trigger's own statements are part of it, also with a `case` in one.
  const trigger = "create temp trigger t after insert on a begin update b set n = case when n then 1 else 2 end; delete from c; end";
  expect(cut(`${trigger}; select 1;`, "sqlite")).toEqual([trigger, "select 1"]);
  const routine = "create procedure p() begin if a then begin select 1; end; end if; while b do set b = 0; end while; end";
  expect(cut(`${routine}; select 2`, "mysql")).toEqual([routine, "select 2"]);
  // What's a quote and what's a comment differs.
  expect(cut("select [a;b], `c;d`, 'e\\'; select 1 /* never closed; ", "sqlite")).toEqual(["select [a;b], `c;d`, 'e\\'", "select 1 /* never closed;"]);
  expect(cut("select 'e\\'; x', \"it's; y\"; # a comment; here\nselect 1--1; -- done;", "mysql")).toEqual(["select 'e\\'; x', \"it's; y\"", "# a comment; here\nselect 1--1".split("\n")[1]]);
  expect(statements("begin; delete from a; commit", "sqlite")).toEqual(["begin", "delete from a", "commit"]);
  // Where each begins, for a message about one of them.
  expect(scriptOf("-- why\nselect 1;\n  select 2", "sqlite").map((s) => s.from)).toEqual([7, 19]);
  expect(redactSql("alter user a identified by 'hunter2'")).toBe("alter user a identified by '…'");
});
