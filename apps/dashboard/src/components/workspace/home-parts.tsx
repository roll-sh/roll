import { ArrowRight, Check } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "@/components/link";
import type { Step } from "@/lib/home-overview";
import { Skeleton } from "../loading";

/** A part of Home: its name, something beside it, and its rows straight on the page. */
export function Section({ title, aside, order = "", children }: { title: string; aside?: ReactNode; /** Its place where the page is one column: an `order-…`. */ order?: string; children: ReactNode }) {
  return (
    <section className={`arrive min-w-0 ${order}`}>
      <div className="mb-2 flex min-h-8 items-center gap-4">
        <h2 className="text-[15px] font-[555] tracking-[-0.025em] whitespace-nowrap">{title}</h2>
        <span className="ml-auto flex min-w-0 items-center gap-2 text-[12.5px] text-muted">{aside}</span>
      </div>
      {children}
    </section>
  );
}

/** How much of the largest one it is. `kind`: in its colour. */
export function Part({ part, color = "var(--fg)" }: { part: number; color?: string }) {
  return (
    <span aria-hidden className="h-1 min-w-0 flex-1 overflow-hidden rounded-full bg-fg/[0.07]">
      <i className="block h-full rounded-full" style={{ width: `${Math.max(1.5, part * 100)}%`, background: `color-mix(in oklab, ${color} 70%, transparent)` }} />
    </span>
  );
}

export function Again({ run }: { run: () => Promise<void> }) {
  return (
    <button type="button" onClick={() => void run()} className="cursor-pointer rounded text-accent hover:underline">
      Try again
    </button>
  );
}

/** Home's numbers while they, or their code (`home-numbers.tsx`, loaded on its own), are read. */
export function NumbersSkeleton() {
  return (
    <div aria-hidden className="flex h-[302px] gap-12 pt-12">
      <div className="hidden w-[200px] shrink-0 flex-col gap-5 @2xl:flex">
        {[120, 150, 110, 160].map((w) => (
          <Skeleton key={w} className="h-4" style={{ width: w }} />
        ))}
      </div>
      <div className="flex flex-1 flex-col justify-between pb-16">
        {[0, 1, 2, 3, 4].map((i) => (
          <i key={i} className="h-px bg-line" />
        ))}
      </div>
    </div>
  );
}

type Act = { label: string; href?: string; run?: () => void };
const Do = ({ act: a, className, children }: { act: Act; className: string; children: ReactNode }) =>
  a.href ? (
    <Link href={a.href} className={className}>
      {children}
    </Link>
  ) : (
    <button type="button" onClick={a.run} className={`cursor-pointer ${className}`}>
      {children}
    </button>
  );

/**
 * The first things a workspace does, ticked from what's there; the first one not done is the one to
 * do. `whole`: nothing else is on the page yet, so each says what it is. Else they're one line.
 */
export function NextSteps({ steps, act, whole }: { steps: Step[]; act: Record<Step["key"], Act>; whole: boolean }) {
  const next = steps.find((s) => !s.done)?.key;
  const mark = (s: Step) => (
    <span aria-hidden className={`grid size-[18px] shrink-0 place-items-center rounded-full border ${s.done ? "border-transparent text-ok" : s.key === next ? "border-accent" : "border-line-3"}`}>
      {s.done && <Check className="size-3.5" strokeWidth={2} />}
    </span>
  );
  if (!whole)
    return (
      <ol aria-label="Get set up" className="arrive flex flex-wrap items-center gap-x-7 gap-y-2 text-[13px]">
        {steps.map((s) => (
          <li key={s.key} title={s.done ? undefined : s.detail}>
            {s.done ? (
              <span className="flex h-8 items-center gap-1.5 text-subtle">
                {mark(s)} {s.title}
                <span className="sr-only">, done</span>
              </span>
            ) : (
              <Do act={act[s.key]} className={`-mx-2 flex h-8 items-center gap-2 rounded-lg px-2 transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg ${s.key === next ? "font-medium text-fg" : "text-muted"}`}>
                {mark(s)} {s.title}
                {s.key === next && <ArrowRight className="size-3.5 text-accent" strokeWidth={1.5} />}
              </Do>
            )}
          </li>
        ))}
      </ol>
    );
  return (
    <ol aria-label="Get set up" className="arrive -order-3">
      {steps.map((s) => (
        <li key={s.key} className="flex min-h-[68px] items-center gap-4 border-t border-line py-3 first:border-0">
          {mark(s)}
          <span className="min-w-0 flex-1">
            <span className={`block text-[14.5px] ${s.done ? "text-subtle" : "font-medium"}`}>{s.title}</span>
            {!s.done && <span className="mt-0.5 block text-[13px] text-muted">{s.detail}</span>}
          </span>
          {s.key === next && (
            <Do act={act[s.key]} className="flex h-9 shrink-0 items-center rounded-lg bg-fg px-3.5 text-[13px] font-medium text-bg transition-opacity duration-150 hover:opacity-90">
              {act[s.key].label}
            </Do>
          )}
        </li>
      ))}
    </ol>
  );
}
