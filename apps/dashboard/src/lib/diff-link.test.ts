import { describe, expect, it } from "vitest";
import { diffHash, parseDiffHash } from "./diff-link";

describe("diff links", () => {
  it("name a file, a line or a range on either side, and read back what they name", () => {
    const path = "src/a:b c.ts";
    const old = { path, side: "old" as const, start: 7, end: 9 };
    expect(diffHash(path)).toBe("#diff-src%2Fa%3Ab%20c.ts");
    expect(diffHash(path, old)).toBe("#diff-src%2Fa%3Ab%20c.ts:L7-L9");
    expect(parseDiffHash(diffHash(path, old))).toEqual({ path, line: old });
    expect(parseDiffHash(diffHash(path))).toEqual({ path, line: null });
    // A range written backwards, and one with the side once (`R3-5`).
    expect(parseDiffHash("#diff-a.ts:R9-R3")?.line).toEqual({ path: "a.ts", side: "new", start: 3, end: 9 });
    expect(parseDiffHash("#diff-a.ts:R3-5")?.line).toEqual({ path: "a.ts", side: "new", start: 3, end: 5 });
    // Not a diff link, or one that doesn't decode.
    expect(parseDiffHash("#L12")).toBeNull();
    expect(parseDiffHash("#diff-%E0%A4%A")).toBeNull();
  });
});
