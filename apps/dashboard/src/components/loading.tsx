import { useState, type CSSProperties, type ReactNode } from "react";
import { useMarkBusy } from "./mark-state";
import { inWords } from "@/lib/error-text";

export { NavProgress } from "./nav-progress";

/**
 * The dashboard's one loading system (docs/dashboard-polish.md, "Loading"):
 *
 * - A navigation keeps the page on screen; after 150 ms the header's bottom edge carries a calm
 *   accent sweep and every Horizon mark thinks (`nav-progress.tsx`).
 * - A page's data: {@link Loaded} holds the place with a skeleton shaped like what's coming, faded
 *   in only after 150 ms (a fast load shows nothing), then the content arrives with `.arrive`
 *   (200 ms fade and 4 px rise). Content that was already there when the page opened (a cached
 *   store) just shows.
 * - Skeletons are built from {@link Skeleton} blocks in the page's own layout, or the shared shapes
 *   below for the shapes most pages share (a list panel, a grid of cards, a page heading).
 *
 * Reduced motion: skeletons don't breathe, nothing fades or sweeps; the mark shows its static
 * frame for the state.
 */

/** One placeholder block. Size it with classes (`h-3 w-24`) to the thing it stands for. */
export function Skeleton({ className = "", style }: { className?: string; style?: CSSProperties }) {
  return <span aria-hidden className={`skeleton block rounded-[5px] ${className}`} style={style} />;
}

/**
 * `children` once `ready`; until then `skeleton` in its place, faded in only if the wait passes
 * 150 ms, with the marks thinking. The wrapper is a plain `div` (`className` lays it out), so the
 * skeleton and the content take the same box.
 */
export function Loaded({ ready, skeleton, children, className = "" }: { ready: boolean; skeleton: ReactNode; children: ReactNode; className?: string }) {
  // Content there from the first render (a cached store) shows as is; content that was waited for arrives.
  const [waited] = useState(!ready);
  useMarkBusy(!ready);
  if (!ready)
    return (
      <div aria-busy="true" className={`skeleton-in ${className}`}>
        <span className="sr-only" role="status">
          Loading
        </span>
        {skeleton}
      </div>
    );
  return <div className={`${waited ? "arrive" : ""} ${className}`}>{children}</div>;
}

/** Widths that vary row to row like real names do, the same on every render (no layout jitter). */
const WIDTHS = [46, 32, 58, 38, 52, 28, 44, 36];

/** A list panel's rows (Home's "Not in a project", a product's databases): a tile, a name and a
 *  line under it, something on the right. `tile={false}` for rows without one. */
export function SkeletonList({ rows = 4, tile = true, className = "" }: { rows?: number; tile?: boolean; className?: string }) {
  return (
    <div className={`divide-y divide-line rounded-xl border border-line-2 bg-sheet inset-shadow-highlight ${className}`}>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex h-[46px] items-center gap-2.5 px-3">
          {tile && <Skeleton className="size-6 shrink-0 rounded-md" />}
          <span className="flex min-w-0 flex-1 flex-col gap-1.5">
            <Skeleton className="h-2.5" style={{ width: `${WIDTHS[i % WIDTHS.length]}%` }} />
            <Skeleton className="h-2 opacity-70" style={{ width: `${WIDTHS[(i + 3) % WIDTHS.length] / 2}%` }} />
          </span>
          <Skeleton className="h-2 w-12" />
        </div>
      ))}
    </div>
  );
}

/** Rows of text inside a panel that's already drawn (a tab's table, a section's list). */
export function SkeletonLines({ rows = 3 }: { rows?: number }) {
  return (
    <div className="flex flex-col gap-3 py-1">
      {Array.from({ length: rows }, (_, i) => (
        <span key={i} className="flex items-center gap-3">
          <Skeleton className="h-2.5" style={{ width: `${WIDTHS[i % WIDTHS.length]}%` }} />
          <Skeleton className="ml-auto h-2 w-14 opacity-70" />
        </span>
      ))}
    </div>
  );
}

/** A grid of cards (Home's projects): an icon, a name, a line, a footer. */
export function SkeletonCards({ count = 3, className = "" }: { count?: number; className?: string }) {
  return (
    <div className={`grid gap-2.5 sm:grid-cols-2 lg:grid-cols-3 ${className}`}>
      {Array.from({ length: count }, (_, i) => (
        <div key={i} className="rounded-xl border border-line-2 bg-sheet p-3 inset-shadow-highlight">
          <div className="flex items-center gap-2.5">
            <Skeleton className="size-8 shrink-0 rounded-md" />
            <span className="flex flex-1 flex-col gap-1.5">
              <Skeleton className="h-2.5" style={{ width: `${WIDTHS[i % WIDTHS.length]}%` }} />
              <Skeleton className="h-2 w-1/4 opacity-70" />
            </span>
          </div>
          <div className="mt-3 flex h-[21.75px] gap-1">
            <Skeleton className="h-full w-12" />
            <Skeleton className="h-full w-10" />
          </div>
          <div className="mt-3 flex h-[25.5px] items-end justify-between border-t border-line pb-1">
            <Skeleton className="h-2 w-14" />
            <Skeleton className="h-2 w-10" />
          </div>
        </div>
      ))}
    </div>
  );
}

/** A page's title and the line under it, at the size pages use (20 px heading, 12.5 px text). */
export function SkeletonHeading({ className = "" }: { className?: string }) {
  return (
    <div className={`flex flex-col gap-2 py-1 ${className}`}>
      <Skeleton className="h-4 w-40" />
      <Skeleton className="h-2.5 w-72 max-w-full opacity-70" />
    </div>
  );
}

/** `ui.tsx`'s `Stats`, empty: the same grid and line heights (value, label, hint). */
export function SkeletonStats({ count = 4 }: { count?: number }) {
  return (
    <div className={`grid grid-cols-2 gap-6 ${count >= 4 ? "lg:grid-cols-4" : "lg:grid-cols-3"}`}>
      {Array.from({ length: count }, (_, i) => (
        <div key={i} className="min-w-0">
          <span className="flex h-[34px] items-center">
            <Skeleton className="h-6" style={{ width: `${WIDTHS[i % WIDTHS.length]}%` }} />
          </span>
          <span className="mt-1.5 flex h-[18px] items-center">
            <Skeleton className="h-2.5 w-20" />
          </span>
          <span className="flex h-[18px] items-center">
            <Skeleton className="h-2 w-28 max-w-full opacity-70" />
          </span>
        </div>
      ))}
    </div>
  );
}

/** A titled panel of rows, as the product pages draw their lists (`px-5` rows of a name and a line
 *  under it, a 15 px title over a rule). */
export function SkeletonPanel({ rows = 3, className = "" }: { rows?: number; className?: string }) {
  return (
    <section className={`min-w-0 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight ${className}`}>
      <div className="flex min-h-13 items-center justify-between border-b border-line px-5">
        <span className="flex h-[22.5px] items-center">
          <Skeleton className="h-3 w-24" />
        </span>
        <Skeleton className="h-2 w-6 opacity-70" />
      </div>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="flex items-center gap-4 border-b border-line px-5 py-3.5 last:border-0">
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="flex h-[19.5px] items-center">
              <Skeleton className="h-2.5" style={{ width: `${WIDTHS[i % WIDTHS.length]}%` }} />
            </span>
            <span className="flex h-[16.5px] items-center">
              <Skeleton className="h-2 opacity-70" style={{ width: `${WIDTHS[(i + 3) % WIDTHS.length] / 2}%` }} />
            </span>
          </span>
          <Skeleton className="h-2 w-12" />
        </div>
      ))}
    </section>
  );
}

/**
 * What a product's page loads into, by its shape: `list` (Redis, NoSQL, search: the figures, then
 * the list) or `detail` (one database: its name, its tabs, its figures, two panels).
 */
export function SkeletonPage({ shape }: { shape: "list" | "detail" }) {
  if (shape === "list")
    return (
      <div>
        <SkeletonStats />
        <SkeletonCards className="mt-8" />
      </div>
    );
  return (
    <div>
      {/* The tile, the name and its state line, then the tabs over their rule (components/product.tsx). */}
      <div className="flex items-center gap-4 pt-1 pb-7">
        <Skeleton className="size-13 rounded-[14px]" />
        <span className="flex flex-col gap-2.5">
          <Skeleton className="h-5 w-40" />
          <Skeleton className="h-2.5 w-56 max-w-full opacity-70" />
        </span>
      </div>
      <div className="flex h-10 items-center gap-6 border-b border-line-2 px-3">
        {[56, 40, 64, 48, 52].map((w) => (
          <Skeleton key={w} className="h-2.5" style={{ width: w }} />
        ))}
      </div>
      <div className="mt-6">
        <SkeletonStats />
      </div>
      <div className="mt-8 grid gap-4 md:grid-cols-2">
        <SkeletonPanel rows={3} />
        <SkeletonPanel rows={2} />
      </div>
    </div>
  );
}

/**
 * A page's first read failed: what didn't load and why, in words, and Try again, in the place the
 * skeleton held. The one way pages fail (docs/dashboard-polish.md, "Failing").
 */
export function LoadFailed({ what, error, onRetry, className = "" }: { what: string; error: string; onRetry?: () => void; className?: string }) {
  const says = inWords(error).replace(/^(?!roll )[a-z]+('[a-z]+)?[ ,]/, (w) => w[0].toUpperCase() + w.slice(1)).replace(/([^.!?])$/, "$1.");
  return (
    <div role="alert" className={`arrive rounded-xl border border-line-2 bg-sheet px-4 py-3.5 text-[13px] inset-shadow-highlight ${className}`}>
      <p className="font-medium text-fg">{what} didn&apos;t load</p>
      <p className="mt-0.5 text-muted">{says}</p>
      {onRetry && (
        <button type="button" onClick={onRetry} className="mt-3 inline-flex h-7 items-center rounded-md border border-line-2 px-2.5 text-[12px] font-medium text-fg transition-colors hover:bg-fg/[0.05]">
          Try again
        </button>
      )}
    </div>
  );
}

/** A project's icon and name in the header while the projects load. */
export function SkeletonCrumb() {
  return (
    <span aria-hidden className="skeleton-in flex items-center gap-2 py-0.5 pl-0.5">
      <Skeleton className="size-5 rounded-md" />
      <Skeleton className="h-2.5 w-24" />
    </span>
  );
}

/**
 * A page's content while its first answer is on the way: the shared skeleton (components/loading.tsx)
 * in the content's shape, faded in only if the wait passes 150 ms, with the marks thinking.
 * `shape`: `rows` a list panel (the default); `list` a product's figures and list (Redis, NoSQL,
 * search); `detail` one database's page; `lines` rows inside a panel or form that's already drawn.
 */
export function Connecting({
  rows = 3,
  shape = "rows",
  label = "Loading",
}: {
  rows?: number;
  shape?: "rows" | "list" | "detail" | "lines";
  /** What a screen reader hears ("Loading rules…"). */
  label?: string;
}) {
  useMarkBusy(true);
  return (
    <div aria-busy="true" className={`skeleton-in ${shape === "lines" ? "" : shape === "detail" ? "mt-2" : "mt-6"}`}>
      <span className="sr-only" role="status">
        {label}
      </span>
      {shape === "lines" ? <SkeletonLines rows={rows} /> : shape === "rows" ? <SkeletonList rows={rows} /> : <SkeletonPage shape={shape} />}
    </div>
  );
}
