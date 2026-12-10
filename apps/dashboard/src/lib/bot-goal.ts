/**
 * A lead's goal laid out as the team view draws it (docs/code/bots.md §5.7, §10.2.8): each child
 * in a column by how far down its chain of blockers it sits, one lane per bot, the blockers as
 * edges; and the line that sums the team up ("2 working · 1 needs you").
 */

import type { DisplayState, Goal, GoalChild, Plan } from "./bots-api";

/** The team view of a lead's goal: `/dashboard/bots/{owner}/{lead}/goals/{work}`. */
export const goalHref = (owner: string, lead: string, work: string) => `/dashboard/bots/${encodeURIComponent(owner)}/${encodeURIComponent(lead)}/goals/${encodeURIComponent(work)}`;

const money = (n: number) => (n === 0 ? "$0" : `$${n.toFixed(n >= 100 || Number.isInteger(n) ? 0 : 2)}`);

/** The plan in a line (§10.2.8): "Plan v2 approved by @ana · 6 issues · $18 reserved". */
export function planLine(p: Plan): string {
  const n = p.children.length;
  const budget = p.budget_usd !== null ? ` · ${money(p.budget_usd)} ${p.approved_by ? "reserved" : "estimated"}` : "";
  return `Plan v${p.rev}${p.approved_by ? ` approved by @${p.approved_by}` : ""} · ${n} ${n === 1 ? "issue" : "issues"}${budget}`;
}

/**
 * Who an unapproved plan waits for: the viewer (theirs to approve), someone else, or no one asked
 * yet; null once it's approved, or with no plan.
 */
export function planWaits(g: Pick<Goal, "plan" | "request" | "changes_asked" | "lead">, viewer: string | null): { who: "you" | "other" | "lead" | "none"; state: DisplayState; text: string } | null {
  if (!g.plan || g.plan.approved_by) return null;
  const req = g.request;
  if (!req && g.changes_asked) return { who: "lead", state: "working", text: `${g.changes_asked.by === viewer ? "You" : `@${g.changes_asked.by}`} asked for changes · @${g.lead.handle} is writing v${g.plan.rev + 1}` };
  if (!req) return { who: "none", state: "blocked", text: "No one has been asked to approve it yet" };
  if (req.for_user && req.for_user !== viewer) return { who: "other", state: "needs_you", text: `Waits for @${req.for_user}` };
  return { who: "you", state: "needs_you", text: "Waits for your approval" };
}

/** Spend against the budget, 0–1; null without a budget. */
export const spentShare = (g: Pick<Goal, "usd" | "budget_usd">) => (g.budget_usd ? Math.min(1, g.usd / g.budget_usd) : null);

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


/** Lay the children out: a child's column is one past its furthest blocker's (cycles break at the repeat). */
export function goalBoard(children: readonly GoalChild[]): GoalBoard {
  const by = new Map(children.map((c) => [c.work.number, c]));
  const depth = new Map<number, number>();
  const level = (c: GoalChild, seen: Set<number>): number => {
    const known = depth.get(c.work.number);
    if (known !== undefined) return known;
    if (seen.has(c.work.number)) return 0;
    seen.add(c.work.number);
    const ups = c.after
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
    for (const n of c.after) if (by.has(n)) edges.push({ from: n, to: c.work.number, open: c.blocked_by.includes(n) });

  const order = Array.from({ length: columns }, (_, col) => lanes.flatMap((l) => l.cells[col])).flat();
  return { columns, lanes, edges, order };
}

/**
 * What a child is doing, for the summary: `done` only when the goal counts it done (landed through
 * the queue, green, independently reviewed); `unfinished` when its bot finished but it isn't
 * (`digest` says what's missing); else its session's state, or `waiting` before it starts.
 */
export type ChildState = DisplayState | "waiting" | "unfinished";
export const childState = (c: GoalChild): ChildState => (c.done ? "done" : c.display === "done" ? "unfinished" : (c.display ?? "waiting"));

const SUMMARY: [ChildState[], string][] = [
  [["working", "thinking"], "working"],
  [["needs_you"], "needs you"],
  [["blocked"], "blocked"],
  [["failed"], "failed"],
  [["unfinished"], "not done yet"],
  [["waiting"], "waiting"],
  [["done"], "done"],
];

/** "2 working · 1 needs you · 1 failed · 1 not done yet · 1 waiting · 1 done": only what's there, busiest first. */
export function goalSummary(children: readonly GoalChild[]): { key: ChildState; count: number; text: string }[] {
  return SUMMARY.map(([states, word]) => ({ key: states[0], count: children.filter((c) => states.includes(childState(c))).length, word }))
    .filter((x) => x.count > 0)
    .map(({ key, count, word }) => ({ key, count, text: `${count} ${word}` }));
}

/** The busiest state among a lane's children, for its avatar. */
export function laneState(children: readonly GoalChild[]): DisplayState | undefined {
  const states = children.map((c) => (childState(c) === "unfinished" ? "blocked" : childState(c)));
  for (const s of ["needs_you", "working", "thinking", "blocked", "failed"] as const) if (states.includes(s)) return s;
  return states.length && states.every((s) => s === "done") ? "done" : undefined;
}
