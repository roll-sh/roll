import type { WorkState } from "@/lib/code-api";

/** An issue's priority in words: 0 to 3, as the server has it. */
export const PRIORITIES = ["Urgent", "High", "Normal", "Low"] as const;
export const priorityName = (p: number) => PRIORITIES[Math.min(3, Math.max(0, p))];

/** The mark alone: three bars, as many filled as it matters, and a red one for what can't wait. */
export function PriorityIcon({ priority, className = "" }: { priority: number; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" aria-hidden className={`size-4 shrink-0 ${priority <= 0 ? "text-danger" : "text-muted"} ${className}`}>
      {priority <= 0 ? (
        <path fillRule="evenodd" fill="currentColor" d="M4.5 1.5h7a3 3 0 0 1 3 3v7a3 3 0 0 1-3 3h-7a3 3 0 0 1-3-3v-7a3 3 0 0 1 3-3Zm2.75 3v4.25h1.5V4.5h-1.5Zm0 5.5v1.5h1.5V10h-1.5Z" />
      ) : (
        [0, 1, 2].map((i) => <rect key={i} x={2 + i * 4.5} y={9.5 - i * 3.5} width="3" height={4 + i * 3.5} rx="1" fill="currentColor" opacity={i < 4 - priority ? 1 : 0.3} />)
      )}
    </svg>
  );
}

export function PriorityMark({ priority, className }: { priority: number; className?: string }) {
  const says = `${priorityName(priority)} priority`;
  return (
    <span title={says} className="inline-flex shrink-0">
      <PriorityIcon priority={priority} className={className} />
      <span className="sr-only">{says}</span>
    </span>
  );
}

const FULL: Record<WorkState, { part: number; tone: string }> = {
  open: { part: 0, tone: "text-subtle" },
  claimed: { part: 0.5, tone: "text-accent" },
  review: { part: 0.75, tone: "text-(--viz-2)" },
  done: { part: 1, tone: "text-ok" },
  closed: { part: 1, tone: "text-subtle" },
};

/** How far an issue is: a circle that fills. */
export function StateIcon({ state }: { state: WorkState }) {
  const { part, tone } = FULL[state];
  const round = 2 * Math.PI * 2;
  return (
    <svg viewBox="0 0 16 16" aria-hidden className={`size-4 shrink-0 ${tone}`} fill="none" stroke="currentColor">
      {part === 1 ? (
        <>
          <circle cx="8" cy="8" r="6.75" fill="currentColor" stroke="none" />
          <path d={state === "done" ? "m5.25 8.25 1.9 1.9 3.6-4" : "m6 6 4 4m0-4-4 4"} className="stroke-canvas" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </>
      ) : (
        <>
          <circle cx="8" cy="8" r="6" strokeWidth="1.5" />
          {part > 0 && <circle cx="8" cy="8" r="2" strokeWidth="4" strokeDasharray={`${part * round} ${round}`} transform="rotate(-90 8 8)" />}
        </>
      )}
    </svg>
  );
}
