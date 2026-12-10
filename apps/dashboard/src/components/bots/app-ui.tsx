import { Check } from "lucide-react";
import { Children, useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { useSession } from "@/lib/accounts-session";
import { missing, unreadable } from "@/lib/bots-api";
import { useViewer } from "@/lib/viewer";
import type { Avatar, DisplayState } from "@/lib/bots-api";
import { BotAvatar } from "./bot-avatar";

/**
 * The bots app's shared parts (`/dashboard/bots…`, docs/code/bots.md §10.2): a page's sheets and their
 * sections, the choice list every setting uses (each choice says in a sentence what it means,
 * §10.3), tabs that live in the address, and the loader every page reads through, which tells a
 * roll without bots (`absent`) from a failure.
 */

/** A sheet on the agents ladder: its top edge lit (docs/code/agents-design.md). */
export const sheet = "min-w-0 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";
export const H1 = "text-[22px] leading-tight font-semibold tracking-[-0.04em]";
export const H2 = "text-[14px] font-semibold tracking-[-0.02em]";
export const LEAD = "text-[13px] leading-relaxed text-pretty text-muted";
export const ghost =
  "inline-flex h-7 max-sm:h-9 items-center gap-1.5 rounded-lg border border-line px-2.5 text-[12.5px] text-fg/85 transition-colors duration-150 hover:border-line-2 hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-40";
export const solid =
  "inline-flex h-7 max-sm:h-9 items-center gap-1.5 rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity duration-150 hover:opacity-85 outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-40";
export const field =
  "w-full rounded-lg border border-line bg-bg/40 px-2.5 py-1.5 text-[13px] outline-none transition-colors duration-150 placeholder:text-subtle focus:border-line-2";

/** Money as the dashboard writes it: `$41.20`, `$0` for nothing. */
export const usd = (n: number | null | undefined) => (n === null || n === undefined ? "—" : n === 0 ? "$0" : `$${n.toFixed(n >= 100 ? 0 : 2)}`);

/** An error's words. */
export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** A section of a sheet: a title and its one-line lead, then what it holds. */
export function Section({ title, lead, aside, id, children, className = "" }: { title: ReactNode; lead?: ReactNode; aside?: ReactNode; id?: string; children: ReactNode; className?: string }) {
  return (
    <section id={id} className={`scroll-mt-16 ${className}`}>
      <div className="mb-3 flex items-end justify-between gap-3">
        <div className="min-w-0">
          <h2 className={H2}>{title}</h2>
          {lead && <p className="mt-1 max-w-[62ch] text-[12.5px] leading-snug text-pretty text-muted">{lead}</p>}
        </div>
        {aside}
      </div>
      {children}
    </section>
  );
}

export interface ChoiceOption<V extends string> {
  value: V;
  label: ReactNode;
  /** What choosing it means, in a sentence (§10.3's wording). */
  means: ReactNode;
  /** Shown under the sentence while it's the choice: a picker, a note. */
  more?: ReactNode;
  disabled?: boolean;
  /** Why it can't be chosen. */
  why?: string;
  badge?: ReactNode;
}

/**
 * One choice of several, each a row with its sentence: a radio group the arrows walk, the chosen
 * row lit with a hairline and the accent's ring on its dot (an active state). What a choice opens
 * (`more`) unfolds under it.
 */
export function ChoiceList<V extends string>({ name, value, options, onChange, label }: { name: string; value: V; options: ChoiceOption<V>[]; onChange: (v: V) => void; label: string }) {
  return (
    <div role="radiogroup" aria-label={label} className="overflow-hidden rounded-xl border border-line">
      {options.map((o, i) => {
        const on = o.value === value;
        return (
          <label
            key={o.value}
            className={`group relative flex gap-3 px-3.5 py-3 transition-colors duration-150 ${i ? "border-t border-line" : ""} ${o.disabled ? "cursor-not-allowed opacity-55" : "cursor-pointer"} ${on ? "bg-fg/[0.035]" : "hover:bg-fg/[0.02]"}`}
            title={o.disabled ? o.why : undefined}
          >
            <input type="radio" name={name} value={o.value} checked={on} disabled={o.disabled} onChange={() => onChange(o.value)} className="peer sr-only" />
            <span
              aria-hidden
              className={`mt-[3px] grid size-3.5 shrink-0 place-items-center rounded-full border transition-colors duration-150 peer-focus-visible:ring-2 peer-focus-visible:ring-accent/70 ${on ? "border-accent" : "border-line-3 group-hover:border-subtle"}`}
            >
              <span className={`size-1.5 rounded-full bg-accent transition-transform duration-150 ease-out motion-reduce:transition-none ${on ? "scale-100" : "scale-0"}`} />
            </span>
            <span className="min-w-0 flex-1">
              <span className="flex items-center gap-2 text-[13px] font-medium text-fg">
                {o.label}
                {o.badge}
              </span>
              <span className="mt-0.5 block text-[12.5px] leading-snug text-pretty text-muted">{o.disabled && o.why ? o.why : o.means}</span>
              {on && o.more && <span className="bot-arrive mt-2.5 block">{o.more}</span>}
            </span>
          </label>
        );
      })}
    </div>
  );
}

/**
 * A line of facts with a dot between each, that wraps without leaving a dot at a line's start or
 * end: every item carries its dot before it, and the row hangs one dot's width out to the left of
 * a box that clips, so the dot of whatever starts a line is cut off.
 */
export function DotLine({ children, className = "" }: { children: ReactNode; className?: string }) {
  const items = Children.toArray(children);
  return (
    <span className={`block overflow-hidden py-0.5 ${className}`}>
      <span className="-ml-4 flex flex-wrap items-center gap-y-1.5">
        {items.map((c, i) => (
          <span key={i} className="inline-flex max-w-full min-w-0 items-center before:w-4 before:shrink-0 before:text-center before:text-line-3 before:content-['·']">
            {c}
          </span>
        ))}
      </span>
    </span>
  );
}

/** A small label: `Default`, `Paused`, `Yours`. */
export function Tag({ children, tone = "muted", className = "" }: { children: ReactNode; tone?: "muted" | "accent" | "danger"; className?: string }) {
  const t = tone === "accent" ? "border-accent/35 text-accent" : tone === "danger" ? "border-danger/40 text-danger" : "border-line text-muted";
  return <span className={`inline-flex h-[18px] shrink-0 items-center rounded-[5px] border px-1.5 text-[10.5px] font-medium tracking-[0.01em] ${t} ${className}`}>{children}</span>;
}

/** Tabs that live in the address (`?tab=`), so a tab is a link someone can send. */
export function Tabs<T extends string>({ tabs, current, href, label }: { tabs: { id: T; label: ReactNode; count?: number | null }[]; current: T; href: (t: T) => string; label: string }) {
  return (
    // The first tab's words line up with the heading above (its padding hangs out to the left), and
    // the row leaves room under it for the current tab's line: a box that scrolls sideways clips
    // what hangs below it.
    <nav aria-label={label} className="scroll-fade-x -mx-3.5 flex gap-0.5 overflow-x-auto px-1 pb-1.5 [scrollbar-width:none]">
      {tabs.map((t) => {
        const on = t.id === current;
        return (
          <Link
            key={t.id}
            href={href(t.id)}
            aria-current={on ? "page" : undefined}
            className={`relative inline-flex h-8 max-sm:h-9 shrink-0 items-center gap-1.5 rounded-md px-2.5 text-[13px] outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "text-fg" : "text-muted hover:bg-fg/[0.04] hover:text-fg"}`}
          >
            {t.label}
            {!!t.count && <span className="font-mono text-[11px] text-subtle tabular-nums">{t.count}</span>}
            <span aria-hidden className={`absolute inset-x-2.5 -bottom-1.5 h-px bg-fg transition-opacity duration-150 ${on ? "opacity-100" : "opacity-0"}`} />
          </Link>
        );
      })}
    </nav>
  );
}

/** "Saved" for a moment after a save, with a check. */
export function SavedNote({ at }: { at: number | null }) {
  const [shown, setShown] = useState(false);
  useEffect(() => {
    if (!at) return;
    setShown(true);
    const t = window.setTimeout(() => setShown(false), 1800);
    return () => window.clearTimeout(t);
  }, [at]);
  return (
    <span aria-live="polite" className={`inline-flex items-center gap-1 text-[12px] text-muted transition-opacity duration-200 ${shown ? "opacity-100" : "opacity-0"}`}>
      <Check aria-hidden className="size-3.5" />
      Saved
    </span>
  );
}

export type Load<T> =
  | { status: "loading"; data: null; error: null }
  | { status: "ready"; data: T; error: string | null }
  /** This roll serves no such route (or the caller can't read it): say so, never an error. */
  | { status: "absent"; data: null; error: null }
  | { status: "error"; data: null; error: string };

/**
 * Read something, again on `reload()` and every `every` ms while the tab shows. A failed read
 * after a good one keeps the good one (with `error` set); a route this roll doesn't serve is
 * `absent`.
 */
export function useLoad<T>(read: (() => Promise<T | null>) | null, deps: unknown[], every?: number): Load<T> & { reload: () => Promise<void>; set: (t: T) => void } {
  const [s, setS] = useState<Load<T>>({ status: "loading", data: null, error: null });
  const ref = useRef(read);
  ref.current = read;
  const gen = useRef(0);
  const reload = useCallback(async () => {
    const r = ref.current;
    if (!r) return;
    const mine = ++gen.current;
    try {
      const v = await r();
      if (mine !== gen.current) return;
      setS(v === null ? { status: "absent", data: null, error: null } : { status: "ready", data: v, error: null });
    } catch (e) {
      if (mine !== gen.current) return;
      if (unreadable(e) || missing(e)) setS({ status: "absent", data: null, error: null });
      else setS((p) => (p.status === "ready" ? { ...p, error: errorText(e) } : { status: "error", data: null, error: errorText(e) }));
    }
  }, []);
  useEffect(() => {
    if (!read) return;
    setS({ status: "loading", data: null, error: null });
    void reload();
    if (!every) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && void reload(), every);
    return () => window.clearInterval(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, !!read, every]);
  const set = useCallback((t: T) => setS({ status: "ready", data: t, error: null }), []);
  return { ...s, reload, set };
}

/** A quiet placeholder block while a sheet loads. */
export function Rows({ n = 3, className = "" }: { n?: number; className?: string }) {
  return (
    <div aria-hidden className={`space-y-2 ${className}`}>
      {Array.from({ length: n }, (_, i) => (
        <div key={i} className="h-12 animate-pulse rounded-lg bg-fg/[0.035] motion-reduce:animate-none" style={{ animationDelay: `${i * 90}ms` }} />
      ))}
    </div>
  );
}

/**
 * A first run (nothing here yet): a bot's face, large (from 96 px its eyes follow the pointer), what
 * will be here in a sentence or two, and the one thing to do next. No other picture.
 */
export function FirstRun({ face, size = 96, state, title, children, action, className = "" }: { face: { owner: string; handle: string; avatar?: Avatar | null }; size?: number; state?: DisplayState; title: ReactNode; children: ReactNode; action?: ReactNode; className?: string }) {
  return (
    <div className={`${sheet} bot-arrive flex flex-col items-center px-6 py-10 text-center sm:py-12 ${className}`}>
      <BotAvatar owner={face.owner} handle={face.handle} avatar={face.avatar} size={size} state={state} />
      <p className="mt-5 text-[15px] font-semibold tracking-[-0.02em] text-balance">{title}</p>
      <p className="mt-1.5 max-w-md text-[13px] leading-relaxed text-pretty text-muted">{children}</p>
      {action && <div className="mt-5 flex flex-wrap items-center justify-center gap-2">{action}</div>}
    </div>
  );
}

/** Where this roll has no bots yet: said once, plainly, with nothing to press. */
export function NoBotsHere({ what = "Bots" }: { what?: string }) {
  return (
    <div className={`${sheet} px-6 py-10 text-center`}>
      <p className="text-[14px] font-medium">{what} aren&apos;t on this roll yet</p>
      <p className="mx-auto mt-1.5 max-w-sm text-[12.5px] leading-relaxed text-muted">This roll doesn&apos;t serve roll bots. When it does, they show here.</p>
    </div>
  );
}

/** A read that failed: the words and a retry. */
export function Failed({ what, error, onRetry }: { what: string; error: string; onRetry: () => void }) {
  return (
    <div className={`${sheet} flex flex-wrap items-center justify-between gap-3 px-5 py-4`} role="alert">
      <p className="min-w-0 text-[13px]">
        <span className="font-medium">Couldn&apos;t read {what}.</span> <span className="text-muted">{error}</span>
      </p>
      <button type="button" onClick={onRetry} className={ghost}>
        Try again
      </button>
    </div>
  );
}

/** Who's here, waiting while the session is still being read: `loading`, or their handle, or null (nobody). */
export function useWho(): { status: "loading" | "in" | "out"; handle: string | null } {
  const viewer = useViewer();
  const session = useSession();
  if (viewer.status === "signed_in") return { status: viewer.handle ? "in" : "loading", handle: viewer.handle };
  if (viewer.status === "checking" || session.status === "loading") return { status: "loading", handle: null };
  return { status: "out", handle: null };
}

/** A bot's month against its budget: from 80 %, then spent (work on a key waits). */
export function BudgetAlert({ spent, budget, fallback = false, handle, href }: { spent: number; budget: number; fallback?: boolean; handle: string; href?: string }) {
  const over = spent >= budget;
  const of = fallback ? `${usd(budget)} (the default on a key)` : usd(budget);
  return (
    <div role="status" className={`flex flex-wrap items-center gap-3 rounded-xl border px-4 py-2.5 text-[13px] ${over ? "border-danger/40 bg-danger/[0.05]" : "border-line-2 bg-fg/[0.03]"}`}>
      <span className="min-w-0 flex-1">
        <span className="font-medium">{over ? `@${handle} has spent its ${of} for this month.` : `@${handle} has spent ${Math.round((spent / budget) * 100)}% of its budget.`}</span>{" "}
        <span className="text-muted">{over ? "Work on a key waits until the 1st, or until its budget is raised." : `${usd(spent)} of ${of}. At 100% work on a key waits.`}</span>
      </span>
      {href && (
        <Link href={href} className={ghost}>
          {over ? "Raise the budget" : "Budget"}
        </Link>
      )}
    </div>
  );
}
