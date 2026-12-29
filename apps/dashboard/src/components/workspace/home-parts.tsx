import { useRouter } from "@tanstack/react-router";
import { ArrowRight, Check } from "lucide-react";
import { Suspense, useState, type ReactNode, type Ref } from "react";
import { Link } from "@/components/link";
import type { Step } from "@/lib/home-overview";
import { lastOf, placeScript, useEarly, usePlace } from "@/lib/kept-place";
import { Skeleton } from "../loading";

/** One line of what needs somebody, with the air around it (px): most who come have one. */
export const NOTES = 64;
const EARLY = import.meta.env.SSR ? placeScript("wants", NOTES) : "";
/** Those lines' place in the server's HTML, right behind their list, so nothing under it moves once the page's code is here. Gone by then. */
export function NotesPlace() {
  const nonce = useRouter().options?.ssr?.nonce;
  const early = useEarly();
  return early && <script nonce={nonce} suppressHydrationWarning dangerouslySetInnerHTML={{ __html: EARLY }} />;
}

/** A part of Home: its name, something beside it, and its rows straight on the page. */
export function Section({ title, aside, order = "", ref, children }: { title: string; aside?: ReactNode; /** Its place where the page is one column: an `order-…`. */ order?: string; ref?: Ref<HTMLElement>; children: ReactNode }) {
  return (
    <section ref={ref} className={`arrive min-w-0 ${order}`}>
      <div className="mb-2 flex min-h-8 items-center gap-4">
        <h2 className="text-[15px] font-[555] tracking-[-0.025em] whitespace-nowrap">{title}</h2>
        <span className="ml-auto flex min-w-0 items-center gap-2 text-[12.5px] text-muted">{aside}</span>
      </div>
      {children}
    </section>
  );
}

/**
 * A part whose rows, and the code that draws them (`children`), come after the rest of the page: `n` of them, undefined
 * while they're read and null when they couldn't be. Until they're here it's its name and as many grey rows as the last
 * time in this browser.
 */
export function Later({ part, title, n, row, children }: { part: string; title: string; n: number | null | undefined; /** How high a row is. */ row: string; children: ReactNode }) {
  const [before] = useState(() => lastOf(part) ?? "");
  const place = usePlace<HTMLDivElement>(part, n === undefined ? "grey" : n === null ? "lost" : n ? "here" : "none", String(n ?? before));
  const rows = n === undefined ? Number(before) : n;
  if (!rows) return null;
  const grey = (
    <Section title={title}>
      <ul aria-busy>
        {Array.from({ length: rows }, (_, i) => (
          <li key={i} className={`flex items-center gap-3 ${row}`}>
            <Skeleton className="h-3 w-28" />
            <Skeleton className="ml-auto h-3 w-9" />
          </li>
        ))}
      </ul>
    </Section>
  );
  return (
    <div ref={place} className="min-w-0">
      {n === undefined ? grey : <Suspense fallback={grey}>{children}</Suspense>}
    </div>
  );
}

/** How much of the largest one it is: nothing of nothing, and else enough to be seen. `color`: its kind's. */
export function Part({ part, color = "var(--fg)" }: { part: number; color?: string }) {
  return (
    <span aria-hidden className="h-1 min-w-0 flex-1 overflow-hidden rounded-full bg-fg/[0.07]">
      <i className="block h-full rounded-full" style={{ width: `${part && Math.max(1.5, part * 100)}%`, background: `color-mix(in oklab, ${color} 70%, transparent)` }} />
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

/** The numbers' place in one Home, by whose it is. */
export const daysOf = (scope: string) => `${scope}/days`;
/** Home's numbers while they, or their code (`home-numbers.tsx`, loaded on its own), are read: as high as they'll be, with the readings most have (two rows of them on a phone). `payers`: who the first of them is split by. */
export function NumbersSkeleton({ ref, readings = 3, payers = [] }: { ref?: Ref<HTMLElement>; readings?: number; payers?: readonly string[] }) {
  return (
    <section ref={ref} aria-label="Last 30 days" aria-busy className="[container:rb/inline-size]">
      <h2 className="mb-3 flex min-h-8 items-center text-[15px] font-[555] tracking-[-0.025em]">Last 30 days</h2>
      <div className="grid grid-cols-1 gap-6 pb-[26px] @min-[676px]:h-[236px] @min-[676px]:grid-cols-[clamp(204px,17.2cqw,258px)_minmax(0,1fr)] @min-[676px]:gap-[clamp(30px,3.6cqw,66px)] @min-[676px]:pt-2.5 @min-[676px]:pr-13 @min-[676px]:pb-[31px]">
        <div className="grid grid-cols-2 content-start gap-x-[3px] gap-y-2 @min-[676px]:-mt-2 @min-[676px]:grid-cols-1 @min-[676px]:gap-1">
          {Array.from({ length: readings }, (_, i) => (
            <span key={i} className="flex h-[52px] flex-col justify-center gap-2 @min-[676px]:h-10 @min-[676px]:flex-row @min-[676px]:items-center @min-[676px]:justify-between">
              <Skeleton className="h-3 w-16" />
              <Skeleton className="h-3.5 w-12" />
            </span>
          ))}
        </div>
        <div aria-hidden className="mr-[41px] flex h-[180px] flex-col justify-between @min-[676px]:mr-0 @min-[676px]:h-auto">
          {[0, 1, 2, 3, 4].map((i) => (
            <i key={i} className="h-px bg-line" />
          ))}
        </div>
      </div>
      <p aria-hidden className="mt-4 flex flex-wrap gap-x-6 gap-y-1 text-[12.5px] text-muted">
        {payers.map((label) => (
          <span key={label}>
            {label} <Skeleton className="ml-1 inline-block h-3 w-10 align-[-1px]" />
          </span>
        ))}
        <span className="ml-auto max-sm:ml-0">
          <Skeleton className="inline-block h-3 w-[227px] align-[-1px]" />
        </span>
      </p>
    </section>
  );
}
/** Those, before the code that draws the real ones is here. */
export const NumbersComing = ({ scope }: { scope: string }) => <NumbersSkeleton ref={usePlace(daysOf(scope), "grey", lastOf(daysOf(scope)))} />;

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
 * do. `whole`: nothing else is on the page yet, so each says what it is. Else they're one line, `grey` until
 * it's known which are done.
 */
export function NextSteps({ steps, act, whole, grey }: { steps: Step[]; act: Record<Step["key"], Act>; whole: boolean; grey?: boolean }) {
  const next = steps.find((s) => !s.done)?.key;
  const mark = (s: Step) => (
    <span aria-hidden className={`grid size-[18px] shrink-0 place-items-center rounded-full border ${s.done ? "border-transparent text-ok" : s.key === next ? "border-accent" : "border-line-3"}`}>
      {s.done && <Check className="size-3.5" strokeWidth={2} />}
    </span>
  );
  if (!whole)
    return (
      <ol aria-label="Get set up" aria-busy={grey} className="arrive flex flex-wrap items-center gap-x-7 gap-y-2 text-[13px]">
        {steps.map((s) => (
          <li key={s.key} title={s.done || grey ? undefined : s.detail}>
            {grey ? (
              // As wide as it will be, so it breaks where it will.
              <span className="grid h-8 items-center *:[grid-area:1/1]">
                <span className={`invisible flex items-center ${s.done ? "gap-1.5" : "gap-2"} ${s.key === next ? "font-medium" : ""}`}>
                  {mark(s)} {s.title}
                  {s.key === next && <ArrowRight className="size-3.5" />}
                </span>
                <Skeleton className="h-3" />
              </span>
            ) : s.done ? (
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

/**
 * Those as one line, which has its place while it isn't known yet whether one of them is open (`waits`): where the last
 * visit in this browser had it, or where one is whatever is still being read (`sure`). The first visit only has its
 * room, which stays for that one when every step turns out to be done (`over`). `lost`: what's missing couldn't be read,
 * so the line goes by the rest.
 */
export function StepsLine({ part, waits, sure, lost, over = false, ...line }: { part: string; waits: boolean; sure: boolean; lost: boolean; over?: boolean; steps: Step[]; act: Record<Step["key"], Act> }) {
  const [before] = useState(() => lastOf(part));
  const [held] = useState(waits && !over && before === undefined);
  const there = !over && (!waits || sure || before === "there");
  const place = usePlace<HTMLDivElement>(part, !there || (waits && lost) ? "lost" : waits ? "grey" : "here", "there");
  if (!there && !held) return null;
  return (
    <div ref={place} aria-hidden={!there || undefined} data-room={there ? undefined : "all"} className={there ? "" : "invisible"}>
      <NextSteps key={String(there)} {...line} whole={false} grey={!there || (waits && !lost)} />
    </div>
  );
}
