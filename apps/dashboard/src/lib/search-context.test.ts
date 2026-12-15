import { expect, it } from "vitest";
import { contextRows } from "./search-context";

it("shows a file's matches with their surroundings, runs that touch joined, a gap between the rest", () => {
  const m = (line: number, before: string[], after: string[]) => ({ path: "a", line, text: `L${line}`, before, after });
  const rows = contextRows([m(3, ["L1", "L2"], ["L4", "L5"]), m(6, ["L4", "L5"], ["L7", "L8"]), m(20, ["L18", "L19"], [])]);
  expect(rows.map((r) => (r.gap ? "…" : `${r.line}${r.hit ? "*" : ""}`))).toEqual(["1", "2", "3*", "4", "5", "6*", "7", "8", "…", "18", "19", "20*"]);
  // Without context: one row a match, as before.
  expect(contextRows([{ path: "a", line: 3, text: "x" }, { path: "a", line: 9, text: "y" }]).every((r) => !r.gap)).toBe(true);
});
