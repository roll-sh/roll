import { describe, expect, it } from "vitest";
import type { NosqlSchema } from "@/lib/nosql-api";
import { csvOf, does, lostAt, onlyReads, spacesFor, tokens } from "./cql-words";

describe("what CQL can change", () => {
  it("only calls it reading when every statement is", () => {
    expect(onlyReads("SELECT * FROM a; -- drop table b\nDESCRIBE TABLE a; USE shop;")).toBe(true);
    expect(onlyReads("SELECT * FROM a; INSERT INTO a (id) VALUES (1);")).toBe(false);
    expect(onlyReads("BEGIN BATCH INSERT INTO a (id) VALUES (1); APPLY BATCH;")).toBe(false);
    expect(onlyReads("/* select */ TRUNCATE a")).toBe(false);
  });
  it("says what can't be taken back, and nothing that's only in a text", () => {
    expect(does("DROP TABLE IF EXISTS shop.carts; TRUNCATE shop.old").lost).toBe("drop the table shop.carts and delete every row of shop.old");
    expect(does("DROP KEYSPACE shop").lost).toBe("drop the keyspace shop with every table in it");
    expect(does("ALTER TABLE shop.carts DROP note").lost).toBe("drop note from every row of shop.carts");
    expect(does("INSERT INTO a (b) VALUES ('; DROP TABLE a')")).toMatchObject({ all: "writes to a", lost: "" });
  });
  it("says what each other change does, also in a batch", () => {
    expect(does("SELECT * FROM a; DELETE note FROM shop.carts WHERE id = 1; ALTER TABLE b ADD c text; CREATE INDEX ON b (c)").all).toBe("deletes from shop.carts, changes the table b, and makes an index on b");
    expect(does("BEGIN UNLOGGED BATCH USING TIMESTAMP 5 INSERT INTO a (id) VALUES (1); UPDATE \"B\" SET c = 1 WHERE id = 1 APPLY BATCH;").all).toBe('writes to a and writes to "B"');
    expect(does("SOMETHING new").all).toBe("may change something");
  });
});

it("finds the place a message is about", () => {
  expect(lostAt("SELECT *\nFORM a", "line 2:0 no viable alternative at input 'FORM'")).toEqual({ from: 9, to: 13 });
  expect(lostAt("SELECT nme FROM a", "Undefined column name nme in table shop.a")).toEqual({ from: 7, to: 10 });
});

it("says which keyspace has a table that was named without one", () => {
  const schema = { keyspaces: [{ name: "shop", tables: [{ name: "carts" }], views: [] }, { name: "events", tables: [], views: [] }] } as unknown as NosqlSchema;
  expect(spacesFor("SELECT * FROM carts", "No keyspace has been specified. USE a keyspace, or explicitly specify keyspace.tablename", schema)).toEqual(["shop"]);
  expect(spacesFor("SELECT * FROM events.carts", "unconfigured table carts", schema)).toEqual([]);
});

it("writes a file no spreadsheet runs", () => {
  const columns = [{ name: "note", type: "text" }, { name: "total", type: "bigint" }];
  const rows = [["a, b", "-5"], ['say "hi"', "1"], ["two\nlines", null], ["=1+1", "2"], ["+1", "3"], ["-1", "4"], ["@x", "5"]];
  expect(csvOf(columns, rows)).toBe('\uFEFFnote,total\r\n"a, b",-5\r\n"say ""hi""",1\r\n"two\nlines",\r\n\'=1+1,2\r\n\'+1,3\r\n\'-1,4\r\n\'@x,5\r\n');
});

it("loses no letter of what was typed", () => {
  const text = `SELECT "a", 'it''s' FROM b -- c\nWHERE d = 61906ddf-4b1c-4f0e-9a11-0057e3468a27 $$x`;
  expect(tokens(text).map((t) => t.text).join("")).toBe(text);
});
