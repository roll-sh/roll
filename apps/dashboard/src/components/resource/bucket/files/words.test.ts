import { expect, test } from "vitest";
import { nearly } from "./words";

test("a word no name has leads to the folder it's nearly, or to its number", () => {
  const folders = ["exports", "invoices", "lookbook"];
  expect(["invioces", "lookbok", "INV20877", "inv 20877", "20877", "hoodie", "ab"].map((t) => nearly(t, folders))).toEqual(["invoices", "lookbook", "20877", "20877", undefined, undefined, undefined]);
});
