import { expect, it } from "vitest";
import { destructive, redactSql, toCsv } from "./sql-console";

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
