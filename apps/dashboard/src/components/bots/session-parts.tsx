import { useReducedMotion } from "@roll/brand";
import { Circle, CircleCheck, CircleDot, Eye, FileText, Globe, LoaderCircle, MessageSquare, Pencil, Search, Terminal, Upload, Dot, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { RequestCard } from "@/components/agents/request-card";
import { Link } from "@/components/link";
import type { LiveStep, PlanItem, StepKind, Turn } from "@/lib/bots-api";
import { againLine, budgetHref, planProgress, stepLine, turnWhy } from "@/lib/bot-state";
import type { ThreadQuestion } from "@/lib/bots-live";
import { Countdown } from "./clock";

const STEP_ICON: Record<StepKind, LucideIcon> = {
  read: FileText,
  search: Search,
  edit: Pencil,
  command: Terminal,
  test: Terminal,
  push: Upload,
  comment: MessageSquare,
  review: Eye,
  web: Globe,
  other: Dot,
};

/**
 * A step as a row (docs/code/bots.md §10.2.5): its icon, its verb and what it acted on. While it
 * runs, the present tense shimmers; when it finishes, the past tense settles in where the shimmer
 * was, with what it came to on the right (danger when it failed).
 */
export function StepRow({ step }: { step: LiveStep }) {
  const line = stepLine(step);
  const Icon = STEP_ICON[step.kind] ?? Dot;
  const running = step.status === "running";
  // It finished while on screen: the past tense arrives (never on first render).
  const was = useRef(step.status);
  const [settled, setSettled] = useState(false);
  useEffect(() => {
    if (was.current === "running" && step.status !== "running") setSettled(true);
    was.current = step.status;
  }, [step.status]);
  return (
    <li className="bot-arrive flex min-w-0 items-center gap-2.5 py-[5px] text-[13px]">
      <Icon aria-hidden className={`size-3.5 shrink-0 ${running ? "text-fg/70" : "text-subtle"}`} strokeWidth={1.5} />
      <span key={running ? "now" : "then"} className={`flex min-w-0 flex-1 items-baseline gap-1.5 ${settled ? "bot-settle" : ""}`}>
        <span className={`shrink-0 ${running ? "shimmer" : "text-fg/80"}`}>{line.verb}</span>
        <span className={`min-w-0 truncate ${line.code ? "font-mono text-[12px]" : ""} text-muted`} title={step.arg}>
          {line.arg}
        </span>
      </span>
      {line.result && <span className={`shrink-0 text-[12px] ${step.status === "failed" ? "text-danger" : "text-subtle"}`}>{line.result}</span>}
    </li>
  );
}

const PLAN_ICON: Record<PlanItem["status"], { icon: LucideIcon; className: string }> = {
  pending: { icon: Circle, className: "text-subtle" },
  in_progress: { icon: LoaderCircle, className: "text-accent animate-[spin_1.6s_linear_infinite] motion-reduce:animate-none" },
  completed: { icon: CircleCheck, className: "text-muted" },
  cancelled: { icon: Circle, className: "text-subtle/60" },
};

const STILL = { icon: CircleDot, className: "text-muted" };

/** The plan as a checklist that ticks off in place: a ring to do, the turning circle on the one in progress, a check when done, struck through when dropped. */
export function PlanList({ plan, moving = true }: { plan: PlanItem[]; moving?: boolean }) {
  const p = planProgress(plan);
  return (
    <div>
      <p className="mb-1.5 flex items-baseline justify-between text-[12px] text-subtle">
        <span className="font-medium">Plan</span>
        <span className="font-mono tabular-nums" aria-label={`${p.done} of ${p.total} done`}>
          {p.done}
          <span className="px-[1px] text-subtle/60">/</span>
          {p.total}
        </span>
      </p>
      <ol className="space-y-[3px]">
        {plan.map((item, i) => {
          // The one in progress turns only while the bot works on it: waiting, held or ended, it's a still ring.
          const { icon: I, className } = item.status === "in_progress" && !moving ? STILL : PLAN_ICON[item.status];
          return (
            <li key={i} className="flex items-start gap-2.5 text-[13px] leading-[1.4]">
              <I aria-hidden className={`mt-[2px] size-3.5 shrink-0 transition-colors duration-200 ${className}`} strokeWidth={1.5} />
              <span
                className={
                  item.status === "completed" ? "text-muted" : item.status === "cancelled" ? "text-subtle line-through" : item.status === "in_progress" ? "text-fg" : "text-fg/75"
                }
              >
                <span className="sr-only">{item.status === "completed" ? "Done: " : item.status === "in_progress" ? "Now: " : item.status === "cancelled" ? "Dropped: " : ""}</span>
                {item.text}
              </span>
            </li>
          );
        })}
      </ol>
    </div>
  );
}

/** A line of text that shimmers while it's the thing going on, still otherwise (reduced motion: still, muted). */
export function Busy({ on, children, className = "" }: { on: boolean; children: ReactNode; className?: string }) {
  const reduced = useReducedMotion();
  return <span className={`${on && !reduced ? "shimmer" : on ? "text-muted" : ""} ${className}`}>{children}</span>;
}

/**
 * Why a turn holds, didn't run or stopped, in plain words (`turnWhy`), with when a held one starts
 * again in the viewer's own time, "Raise the budget" on a turn held on its budget (editing it wakes
 * the turn at once; no request is opened for a budget), and "Set it up" when its asker has no plan.
 */
export function TurnWhy({ turn, owner, handle, className = "", carried = false }: { turn: Pick<Turn, "state" | "reason" | "reason_text" | "resume_at">; owner: string; handle: string; className?: string; carried?: boolean }) {
  const why = turnWhy(turn, handle);
  if (!why) return null;
  // A limit's turn that already carried on (a newer turn is its carrying on) says so, not that it will.
  if (carried) why.text = why.text.replace(/ It carries on (when that resets|in an hour)\.$/, " It carried on once that reset.");
  const now = Math.floor(Date.now() / 1000);
  // Within the hour it counts down ("It carries on in 0:32"); further off, it says when.
  const soon = why.resume_at != null && why.resume_at > now && why.resume_at - now <= 3600;
  return (
    <span className={className}>
      {why.text}
      {soon ? (
        <span className="text-subtle" title={againLine(why, now).trim()}>
          {" "}
          It {why.verb} <Countdown at={why.resume_at!} className="text-fg/80" />.
        </span>
      ) : (
        againLine(why, now) && <span className="text-subtle">{againLine(why, now)}</span>
      )}
      {why.raise && (
        <>
          {" "}
          <Link href={budgetHref(owner, handle)} className="whitespace-nowrap text-accent hover:underline">
            Raise the budget
          </Link>
        </>
      )}
      {why.plan && (
        <>
          {" "}
          <Link href={`/app/bots/settings?owner=${encodeURIComponent(owner)}&tab=you`} className="whitespace-nowrap text-accent hover:underline">
            Set it up
          </Link>
        </>
      )}
    </span>
  );
}

/**
 * The question a bot's thread asks mid-turn (the daemon's mirror, `useThreadQuestion`), answered in
 * place with the agents surface's own card: picking an option sends it straight to the bot's thread.
 */
export function ThreadAsk({ question, handle, bare = false }: { question: ThreadQuestion; handle: string; bare?: boolean }) {
  return (
    <div role="group" aria-label={`@${handle} asks`} className={`bot-arrive ${bare ? "" : "rounded-xl border border-accent/30 bg-accent/[0.04] px-3.5 py-3"}`}>
      <p className="mb-2 text-[11.5px] text-subtle">@{handle} asks · it waits for an answer</p>
      <RequestCard request={question.request} onRespond={question.respond} />
    </div>
  );
}
