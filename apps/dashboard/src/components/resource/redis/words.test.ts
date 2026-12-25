import { describe, expect, it } from "vitest";
import { dropOf, drops, patternOf, policyOf, secondsOf, startsWith, written } from "./words";

describe("what's typed and what's sent", () => {
  it("finds a name's part, and takes a pattern as it is", () => {
    expect([patternOf(""), patternOf("cart"), patternOf("cart:*")]).toEqual(["", "*cart*", "cart:*"]);
    expect(startsWith("a*b:")).toBe("a\\*b:*");
  });
  it("takes a time somebody typed in whole seconds, and nothing that is none", () => {
    expect([secondsOf("90", 1), secondsOf("1.5", 3600), secondsOf("1,5", 60), secondsOf(" 2 ", 86_400)]).toEqual([90, 5400, 90, 172_800]);
    expect([secondsOf("", 60), secondsOf("0", 60), secondsOf("-5", 60), secondsOf("1e9", 1), secondsOf("soon", 1), secondsOf("9".repeat(20), 1)]).toEqual(Array(6).fill(undefined));
  });
  it("says every eviction policy there is and gets it back", () => {
    for (const p of ["noeviction", "allkeys-lru", "allkeys-lfu", "allkeys-random", "volatile-lru", "volatile-lfu", "volatile-random", "volatile-ttl"]) {
      const { drop, only } = dropOf(p);
      expect(policyOf(drop, only)).toBe(p);
      expect(drops.some(([d]) => d === drop)).toBe(true);
    }
  });
  it("writes a list in a list the way redis-cli does, and says what it left out", () => {
    expect(written(["0", ["a", null, 3], []]).text).toBe('1) "0"\n2) 1) "a"\n   2) (nil)\n   3) (integer) 3\n3) (empty)');
    expect(written(["a", "b", "c"], 2)).toEqual({ text: '1) "a"\n2) "b"', more: 1 });
  });
});
