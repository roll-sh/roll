import { ArrowRight } from "lucide-react";
import { Link } from "@/components/link";
import { viewerBots, type Goal } from "@/lib/bots-api";
import { goalHref, laneState, planLine, planWaits } from "@/lib/bot-goal";
import { useLoad } from "./app-ui";
import { useRepoBotEvents } from "../repo/live";
import { usePollWhenDown } from "@/lib/bots-live";
import { useEffect, useRef } from "react";
import { LiveBotAvatar } from "./live-avatar";
import { GOAL_WORD, MOVING, Spent, TeamLine } from "./goal-parts";
import { StateGlyph } from "./state-glyph";

/**
 * An issue's goal, if it's a lead's (docs/code/bots.md §5.7): read as the viewer, and again when the
 * repo's stream says the goal or one of its parts moved (a bot's turn or request, an issue); every
 * 30 s only while that stream is down. Nothing (not an error) when the issue isn't a goal, the
 * viewer can't see it, or this roll runs no leads.
 */
export function useGoal(work: string, on: boolean): Goal | null {
  const g = useLoad(on ? () => viewerBots.goal(work) : null, [work, on]);
  const goal = g.status === "ready" ? g.data : null;
  const ids = new Set([work, ...(goal?.children.map((c) => c.work.id) ?? [])]);
  const soon = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const { reload } = g;
  const up = useRepoBotEvents((e) => {
    const id = e.kind === "comment" ? e.data.subject.id : e.kind === "work" ? e.data.id : e.data.session.subject.id;
    if (!ids.has(id) || e.kind === "comment") return;
    clearTimeout(soon.current);
    soon.current = setTimeout(() => void reload(), 150);
  });
  useEffect(() => () => clearTimeout(soon.current), []);
  usePollWhenDown(!on || g.status !== "ready" || !!up, () => void reload());
  return goal;
}

/**
 * The goal on its issue's own page, above the comments (docs/code/bots.md §10.2.8): who leads it
 * and its state, the team summed up ("2 working · 1 needs you"), what it has spent of its budget,
 * the plan in a line, and the way to the team view. The team view's header in small: the same
 * parts (`goal-parts.tsx`), no second layout.
 */
export function GoalStrip({ goal: g, viewer }: { goal: Goal; viewer: string | null }) {
  const lead = g.lead;
  const href = goalHref(lead.owner, lead.handle, g.work.id);
  const waits = planWaits(g, viewer);
  const noParts = g.children.length === 0;
  return (
    <section aria-label="This issue is a goal" className="bot-arrive overflow-hidden rounded-xl border border-line bg-panel">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-4 py-3">
        <LiveBotAvatar owner={lead.owner} handle={lead.handle} avatar={lead.avatar} size={24} state={laneState(g.children)} />
        <p className="min-w-0 flex-1 text-[13px]">
          <span className="text-muted">A goal led by </span>
          <span className="font-medium">@{lead.handle}</span>
          <span className="ml-2 inline-flex h-[18px] translate-y-[-1px] items-center rounded-[5px] border border-line px-1.5 align-middle text-[10.5px] font-medium text-muted">{GOAL_WORD[g.state]}</span>
        </p>
        <Link href={href} className="inline-flex h-7 max-sm:h-9 shrink-0 items-center gap-1 rounded-md px-1.5 text-[12.5px] text-accent outline-none hover:underline focus-visible:ring-2 focus-visible:ring-accent/70 max-sm:-ml-1.5 max-sm:basis-full">
          Open the team view
          <ArrowRight className="size-3.5" />
        </Link>
      </div>
      <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2 border-t border-line px-4 py-2.5 text-[12.5px]">
        {noParts ? (
          <p className="text-muted">{g.plan?.approved_by && MOVING.has(g.state) ? `@${lead.handle} is opening the parts as issues and handing them out.` : `No parts yet. @${lead.handle} opens them as issues once the plan is approved.`}</p>
        ) : (
          <TeamLine className="text-[12.5px]">{g.children}</TeamLine>
        )}
        <Spent goal={g} />
      </div>
      {g.plan && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-line px-4 py-2.5 text-[12.5px]">
          <span className="min-w-0 text-muted">{planLine(g.plan)}</span>
          {waits && <StateGlyph state={waits.state} label={waits.text} className="shrink-0" />}
        </div>
      )}
    </section>
  );
}
