import { describe, expect, it } from "vitest";
import { goalChild } from "@/test/bots";
import { goalBoard, goalSummary } from "./bot-goal";

describe("a goal's team view", () => {
  // #4 and #3 start at once; #41 follows #4; #42 follows #3 and #41. #4 is done, #3 isn't.
  const children = [
    goalChild(4, "fixer", { display: "done" }),
    goalChild(3, "rev"),
    goalChild(41, "docs", { after: [4], display: "needs_you" }),
    goalChild(42, "fixer", { after: [3, 41], blocked_by: [3, 41], display: null, started_at: null }),
  ];

  it("puts each part a column past what it follows, one lane per bot, with its blockers as edges", () => {
    const board = goalBoard(children);
    expect(board.columns).toBe(3);
    expect(board.lanes.map((l) => [l.handle, l.cells.map((c) => c.map((x) => x.work.number))])).toEqual([
      ["fixer", [[4], [], [42]]],
      ["rev", [[3], [], []]],
      ["docs", [[], [41], []]],
    ]);
    expect(board.edges).toEqual([
      { from: 4, to: 41, open: false },
      { from: 3, to: 42, open: true },
      { from: 41, to: 42, open: true },
    ]);
    expect(board.order.map((c) => c.work.number)).toEqual([4, 3, 41, 42]);
  });

  it("sums the team up busiest first, saying only what's there", () => {
    expect(goalSummary(children).map((x) => x.text)).toEqual(["1 working", "1 needs you", "1 waiting", "1 done"]);
  });
});
