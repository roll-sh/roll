/**
 * A lead's goal laid out as the team view draws it (docs/code/bots.md §5.7, §10.2.8): each child
 * in a column by how far down its chain of blockers it sits, one lane per bot, the blockers as
 * edges; and the line that sums the team up ("2 working · 1 needs you").
 */

import type { DisplayState, GoalChild } from "./bots-api";

/** A child's place on the board: what it follows, and whether it's still waiting for it. */
export interface GoalEdge {
  from: number;
  to: number;
  /** The dependent still waits for it (its blocker isn't done). */
  open: boolean;
}
export interface GoalLane {
  /** The bot's handle, or "" for children no bot has yet. */
  handle: string;
  child: GoalChild;
  /** Its children by column; a cell can hold more than one. */
  cells: GoalChild[][];
}
export interface GoalBoard {
  columns: number;
  lanes: GoalLane[];
  edges: GoalEdge[];
  /** Every child, in the order a list reads it: by column, then lane. */
  order: GoalChild[];
}

const follows = (c: GoalChild) => c.after ?? c.blocked_by;

/** Lay the children out: a child's column is one past its furthest blocker's (cycles break at the repeat). */
export function goalBoard(children: readonly GoalChild[]): GoalBoard {
  const by = new Map(children.map((c) => [c.work.number, c]));
  const depth = new Map<number, number>();
  const level = (c: GoalChild, seen: Set<number>): number => {
    const known = depth.get(c.work.number);
    if (known !== undefined) return known;
    if (seen.has(c.work.number)) return 0;
    seen.add(c.work.number);
    const ups = follows(c)
      .map((n) => by.get(n))
      .filter((x): x is GoalChild => !!x);
    const d = ups.length ? 1 + Math.max(...ups.map((u) => level(u, seen))) : 0;
    depth.set(c.work.number, d);
    return d;
  };
  for (const c of children) level(c, new Set());
  const columns = children.length ? 1 + Math.max(...depth.values()) : 0;

  const lanes: GoalLane[] = [];
  for (const c of children) {
    const handle = c.bot?.handle ?? "";
    let lane = lanes.find((l) => l.handle === handle);
    if (!lane) {
      lane = { handle, child: c, cells: Array.from({ length: columns }, () => []) };
      lanes.push(lane);
    }
    lane.cells[depth.get(c.work.number)!].push(c);
  }

  const edges: GoalEdge[] = [];
  for (const c of children)
    for (const n of follows(c)) {
      const from = by.get(n);
      if (from) edges.push({ from: n, to: c.work.number, open: c.blocked_by.includes(n) || from.display !== "done" });
    }

  const order = Array.from({ length: columns }, (_, col) => lanes.flatMap((l) => l.cells[col])).flat();
  return { columns, lanes, edges, order };
}

/** What a child is doing, for the summary: its session's state, or `waiting` before it starts. */
export type ChildState = DisplayState | "waiting";
export const childState = (c: GoalChild): ChildState => c.display ?? "waiting";

const SUMMARY: [ChildState[], string][] = [
  [["working", "thinking"], "working"],
  [["needs_you"], "needs you"],
  [["blocked"], "blocked"],
  [["failed"], "failed"],
  [["waiting"], "waiting"],
  [["done"], "done"],
];

/** "2 working · 1 needs you · 1 failed · 1 waiting · 1 done": only what's there, busiest first. */
export function goalSummary(children: readonly GoalChild[]): { key: ChildState; count: number; text: string }[] {
  return SUMMARY.map(([states, word]) => ({ key: states[0], count: children.filter((c) => states.includes(childState(c))).length, word }))
    .filter((x) => x.count > 0)
    .map(({ key, count, word }) => ({ key, count, text: `${count} ${word}` }));
}

/** The busiest state among a lane's children, for its avatar. */
export function laneState(children: readonly GoalChild[]): DisplayState | undefined {
  const states = children.map(childState);
  for (const s of ["needs_you", "working", "thinking", "blocked", "failed"] as const) if (states.includes(s)) return s;
  return states.length && states.every((s) => s === "done") ? "done" : undefined;
}
