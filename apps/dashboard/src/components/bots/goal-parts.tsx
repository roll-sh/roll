import type { Goal, GoalChild } from "@/lib/bots-api";
import { childState, goalSummary, spentShare } from "@/lib/bot-goal";
import { usd } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { RollingText } from "./clock";
import { StateGlyph } from "./state-glyph";

/**
 * What the team view and the goal strip on the issue's own page share (docs/code/bots.md §10.2.8):
 * the goal's state in a word, the team summed up, and the spend against the budget. One layout of
 * each, so the strip is the team view's header in small.
 */

export const GOAL_WORD: Record<Goal["state"], string> = { planning: "Planning", approved: "Approved", running: "Running", done: "Done", stopped: "Stopped" };
export const MOVING: ReadonlySet<Goal["state"]> = new Set(["planning", "approved", "running"]);

/** A part that hasn't started: its bot's face, waiting (dimmed, eyes at rest), in place of a state glyph. */
export function WaitingFace({ bot, size = 14 }: { bot: GoalChild["bot"]; size?: number }) {
  return bot ? (
    <BotAvatar owner={bot.owner} handle={bot.handle} avatar={bot.avatar} size={size} waiting />
  ) : (
    <span aria-hidden className="block size-3.5 shrink-0 rounded-full border border-dashed border-line-3" />
  );
}

/** "2 working · 1 needs you · 1 waiting · 1 done": each with its glyph, busiest first. */
export function TeamLine({ children: kids, className = "" }: { children: readonly GoalChild[]; className?: string }) {
  const summary = goalSummary(kids);
  const firstWaiting = kids.find((c) => childState(c) === "waiting")?.bot ?? null;
  return (
    <p role="status" className={`flex flex-wrap items-center gap-x-4 gap-y-1 ${className}`}>
      {summary.map((x) => (
        <span key={x.key} className="inline-flex items-center gap-1.5">
          {x.key === "waiting" ? <WaitingFace bot={firstWaiting} /> : <StateGlyph state={x.key === "unfinished" ? "blocked" : x.key} word={false} label={x.text} />}
          <span className={x.key === "needs_you" ? "text-fg" : "text-fg/80"}>{x.text}</span>
        </span>
      ))}
    </p>
  );
}

/** "Spent $14.10 of $60" with a hairline meter; the numbers roll as they change. */
export function Spent({ goal, className = "" }: { goal: Pick<Goal, "usd" | "budget_usd">; className?: string }) {
  const share = spentShare(goal);
  const text = usd(goal.usd);
  const budget = goal.budget_usd === null ? null : Number.isInteger(goal.budget_usd) ? `$${goal.budget_usd}` : usd(goal.budget_usd);
  return (
    <span className={`flex items-center gap-2.5 ${className}`}>
      <span>
        <span className="text-subtle">Spent </span>
        <span className="sr-only">
          {text}
          {budget ? ` of ${budget}` : ""}
        </span>
        <span aria-hidden className="font-mono tabular-nums">
          <RollingText text={text} />
        </span>
        {budget && (
          <span aria-hidden className="text-subtle">
            {" "}
            of <span className="font-mono tabular-nums">{budget}</span>
          </span>
        )}
      </span>
      {share !== null && (
        <span aria-hidden className="relative h-1 w-16 overflow-hidden rounded-full bg-fg/[0.08] sm:w-20">
          <span className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-300 ease-out motion-reduce:transition-none ${share >= 0.9 ? "bg-danger" : "bg-fg/50"}`} style={{ width: `${share * 100}%` }} />
        </span>
      )}
    </span>
  );
}
