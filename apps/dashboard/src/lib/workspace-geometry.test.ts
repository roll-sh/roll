import { describe, expect, it } from "vitest";
import { CARD_H, CARD_W, freeSpot, spotAt, untangle } from "./workspace-resources";

const overlaps = (a: { x: number; y: number }, b: { x: number; y: number }) => Math.abs(a.x - b.x) < CARD_W && Math.abs(a.y - b.y) < CARD_H;

describe("where a new card goes on the canvas", () => {
  it("lands where the canvas was right-clicked, or clear of the card already there", () => {
    expect(spotAt([], { x: 410.4, y: 96.6 })).toEqual({ x: 410, y: 97 });
    // Left of the first card and above it too.
    expect(spotAt([], { x: -300, y: -80 })).toEqual({ x: -300, y: -80 });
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

/** Resources added without a spot (the API, the CLI, an agent: all at 0, 0) are drawn apart, and a
 *  card that was placed keeps its spot. */
it("draws cards that cover each other apart, keeping placed ones where they are", () => {
  const drawn = untangle([{ x: 600, y: 400 }, { x: 0, y: 0 }, { x: 0, y: 0 }, { x: 0, y: 0 }, { x: 640, y: 420 }]);
  expect(drawn[0]).toEqual({ x: 600, y: 400 });
  expect(drawn[1]).toEqual(freeSpot([{ x: 600, y: 400 }]));
  for (let i = 0; i < drawn.length; i++)
    for (let j = i + 1; j < drawn.length; j++) expect(Math.abs(drawn[i].x - drawn[j].x) >= CARD_W || Math.abs(drawn[i].y - drawn[j].y) >= CARD_H).toBe(true);
});
