import { expect, it } from "vitest";
import { parseTable, TABLE_ROWS } from "./csv";

it("reads CSV and TSV as rows, quoting as RFC 4180 has it, bounded", () => {
  expect(parseTable('name,note\r\nada,"says ""hi"", twice"\nbob,"two\nlines"\n', "a.csv").rows).toEqual([
    ["name", "note"],
    ["ada", 'says "hi", twice'],
    ["bob", "two\nlines"],
  ]);
  expect(parseTable("﻿a\tb\n1\t2", "x.TSV").rows).toEqual([["a", "b"], ["1", "2"]]);
  const big = parseTable(Array.from({ length: TABLE_ROWS + 5 }, (_, i) => `${i}`).join("\n"), "n.csv");
  expect([big.rows.length, big.truncated]).toEqual([TABLE_ROWS, true]);
});
