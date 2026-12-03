import { describe, expect, it } from "vitest";
import { CARD_H, CARD_W, freeSpot, spotAt } from "./workspace-resources";

const overlaps = (a: { x: number; y: number }, b: { x: number; y: number }) => Math.abs(a.x - b.x) < CARD_W && Math.abs(a.y - b.y) < CARD_H;

describe("where a new card goes on the canvas", () => {
  it("lands where the canvas was right-clicked, or clear of the card already there", () => {
    expect(spotAt([], { x: 410.4, y: 96.6 })).toEqual({ x: 410, y: 97 });
    const there = [{ x: 400, y: 80 }];
    const at = spotAt(there, { x: 420, y: 100 });
    expect(at.x).toBe(420);
    expect(overlaps(at, there[0]!)).toBe(false);
  });

  it("takes the next free cell of the grid when no spot was asked for", () => {
    const first = freeSpot([]);
    const second = freeSpot([first]);
    expect(overlaps(first, second)).toBe(false);
    // Cards placed on the tighter grid of before (264 × 140 apart) still clear each other.
    expect(overlaps({ x: 48, y: 48 }, { x: 312, y: 48 })).toBe(false);
    expect(overlaps({ x: 48, y: 48 }, { x: 48, y: 188 })).toBe(false);
  });
});
