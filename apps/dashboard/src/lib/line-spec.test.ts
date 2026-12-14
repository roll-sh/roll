import { describe, expect, it } from "vitest";
import { linesHash, parseLines, splitLine } from "./line-spec";

describe("lines asked for by hand", () => {
  it("reads a line or a range inside the file, and a path's trailing line in the finder", () => {
    expect(parseLines("12", 100)).toEqual([12, 12]);
    expect(parseLines(" L20-L12 ", 100)).toEqual([12, 20]);
    expect(parseLines("90-400", 100)).toEqual([90, 100]);
    expect(parseLines("0", 100)).toBeNull();
    expect(parseLines("twelve", 100)).toBeNull();
    expect(splitLine("src/app.ts:12")).toEqual({ query: "src/app.ts", lines: "12" });
    expect(splitLine("app:3-9")).toEqual({ query: "app", lines: "3-9" });
    expect(splitLine("src/app.ts:12:5")).toEqual({ query: "src/app.ts", lines: "12" });
    expect(splitLine("src/app.ts:12:")).toEqual({ query: "src/app.ts", lines: "12" });
    expect(splitLine("app#L3-L9")).toEqual({ query: "app", lines: "3-9" });
    expect(splitLine(":12")).toEqual({ query: ":12", lines: null });
    expect(splitLine("app")).toEqual({ query: "app", lines: null });
    expect(linesHash([3, 9])).toBe("#L3-L9");
  });
});
