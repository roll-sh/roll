import { expect, it } from "vitest";
import { found } from "./find";

/** A long list's search (members, issues, flows) matches what was typed in any of a row's texts,
 *  in any case; nothing typed shows every row, and a missing text never matches. */
it("finds a row by any of its texts", () => {
  expect(found("", "anything")).toBe(true);
  expect(found("ADA", "ada", "ada@example.com")).toBe(true);
  expect(found("  example.com ", "bea", "bea@example.com")).toBe(true);
  expect(found("#12", "Fix the login", "#12")).toBe(true);
  expect(found("cart", "checkout", undefined, null)).toBe(false);
});
