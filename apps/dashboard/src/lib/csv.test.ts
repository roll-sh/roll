import { expect, it } from "vitest";
import { parseTable, TABLE_ROWS } from "./csv";

it("reads CSV and TSV as rows, quoting as RFC 4180 has it, bounded", () => {
  expect(parseTable('name,note\r\nada,"says ""hi"", twice"\nbob,"two\nlines"\n', "a.csv")?.rows).toEqual([
    ["name", "note"],
    ["ada", 'says "hi", twice'],
    ["bob", "two\nlines"],
  ]);
  expect(parseTable("﻿a\tb\n1\t2", "x.TSV")?.rows).toEqual([["a", "b"], ["1", "2"]]);
  const big = parseTable(Array.from({ length: TABLE_ROWS + 5 }, (_, i) => `${i}`).join("\n"), "n.csv");
  expect([big?.rows.length, big?.truncated]).toEqual([TABLE_ROWS, true]);
  // Columns cut at exactly the last row still say so; blank lines aren't rows.
  const wide = parseTable(Array.from({ length: TABLE_ROWS }, () => Array.from({ length: 60 }, (_, c) => c).join(",")).join("\n"), "w.csv");
  expect(wide?.truncated).toBe(true);
  expect(parseTable("a,b\n\n1,2\n\n", "b.csv")?.rows).toEqual([["a", "b"], ["1", "2"]]);
  // A quote that never closes: not a table (read as text).
  expect(parseTable('a,"b\n1,2\n', "q.csv")).toBeNull();
});

it("reads a semicolon CSV (a spreadsheet's, where a comma is the decimal point) as its columns", () => {
  expect(parseTable("name;price\nTea;2,50\n", "prices.csv")?.rows).toEqual([["name", "price"], ["Tea", "2,50"]]);
  expect(parseTable('a,b;c\n"x;y",z\n', "mixed.csv")?.rows).toEqual([["a", "b;c"], ["x;y", "z"]]);
});
