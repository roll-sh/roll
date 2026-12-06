import { useReducedMotion } from "@roll/brand";
import { Circle, CircleCheck, Eye, FileText, Globe, LoaderCircle, MessageSquare, Pencil, Search, Terminal, Upload, Dot, type LucideIcon } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import type { LiveSession, LiveStep, StepKind } from "@/lib/bots-api";
import { planProgress, stepLine } from "@/lib/bot-state";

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

const PLAN_ICON: Record<LiveSession["plan"][number]["status"], { icon: LucideIcon; className: string }> = {
  pending: { icon: Circle, className: "text-subtle" },
  in_progress: { icon: LoaderCircle, className: "text-accent animate-[spin_1.6s_linear_infinite] motion-reduce:animate-none" },
  completed: { icon: CircleCheck, className: "text-muted" },
  cancelled: { icon: Circle, className: "text-subtle/60" },
};

/** The plan as a checklist that ticks off in place: a ring to do, the turning circle on the one in progress, a check when done, struck through when dropped. */
export function PlanList({ plan }: { plan: LiveSession["plan"] }) {
  const p = planProgress(plan);
  return (
    <div>
      <p className="mb-1.5 flex items-baseline justify-between text-[12px] text-subtle">
        <span className="font-medium">Plan</span>
        <span className="font-mono tabular-nums">
          {p.done} / {p.total}
        </span>
      </p>
      <ol className="space-y-[3px]">
        {plan.map((item, i) => {
          const { icon: I, className } = PLAN_ICON[item.status];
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
