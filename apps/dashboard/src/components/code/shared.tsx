import {
  CircleCheck,
  CircleDashed,
  CircleX,
  FileClock,
  GitMerge,
  GitMergeConflict,
  GitPullRequest,
  GitPullRequestClosed,
  ListOrdered,
  LoaderCircle,
  Lock,
  ShieldQuestion,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { mayPulse, prependBatch, prune, windowRate } from "@/lib/live-rate";
import {
  subscribe,
  type Blocker,
  type Change,
  type ChangeState,
  type Check,
  type CheckStatus,
  type LandedEvent,
  type Origin,
  type QueueEvent,
  type QueueInfo,
  type Visibility,
} from "@/lib/code-api";
import { HOSTS, hostName, originText } from "@/lib/hosts";
import { blockerCopy, type BlockerAction } from "@/lib/queue-blockers";
import { shouldPlayLanding } from "@/lib/queue-live";
import { useMarkState } from "../mark-state";

import { HostIcon } from "./host-mark";
import { BotChip, ViaBot } from "../bots/bot-chip";

export { POLL_MS, Field, Segmented, useAction, type Run } from "../redis/shared";
export { GitHubMark } from "./host-mark";

/** `public` / `private` (with a lock), next to repo names. */
/** roll code's panels on the agents ladder (docs/code/agents-design.md): a sheet, its top edge lit. */
export const sheet = "min-w-0 rounded-xl border border-line-2 bg-sheet inset-shadow-highlight";

/** A sheet with a short title row; `hint` is one line under the title. */
export function Sheet({
  title,
  hint,
  aside,
  className = "",
  children,
}: {
  title: ReactNode;
  hint?: ReactNode;
  aside?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  return (
    <section className={`${sheet} flex flex-col ${className}`}>
      <div className="flex min-h-11 items-center justify-between gap-3 border-b border-line px-5 py-2.5">
        <div className="min-w-0">
          <h2 className="text-[13px] font-semibold tracking-[-0.015em]">{title}</h2>
          {hint && <p className="mt-0.5 text-[12px] leading-snug text-subtle">{hint}</p>}
        </div>
        {aside}
      </div>
      {children}
    </section>
  );
}

/** One part of a rail's sheet (a change's checks, its review): a quiet label, then what it holds. */
export function Part({ title, aside, children }: { title: ReactNode; aside?: ReactNode; children: ReactNode }) {
  return (
    <section className="px-4 py-4">
      <div className="flex min-h-5 items-center justify-between gap-3">
        <h2 className="text-[12px] font-medium text-muted">{title}</h2>
        {aside}
      </div>
      <div className="mt-3">{children}</div>
    </section>
  );
}

export function VisibilityBadge({ visibility }: { visibility: Visibility }) {
  return (
    <span className="inline-flex items-center gap-1 rounded-full border border-line px-2 py-0.5 text-[11px] font-normal tracking-normal text-muted">
      {visibility === "private" && <Lock className="size-3.5" />}
      {visibility}
    </span>
  );
}

/** How the mirror to GitHub is doing, as a dot. */
export function MirrorDot({ state }: { state: string }) {
  const cls =
    state === "ok" ? "bg-ok" : state === "error" ? "bg-danger" : state === "pending" ? "bg-accent animate-pulse motion-reduce:animate-none" : "border border-line-2";
  return <span className={`inline-block size-2 shrink-0 rounded-full ${cls}`} />;
}

const changeStyle: Record<ChangeState, { icon: typeof GitMerge; cls: string; label: string }> = {
  open: { icon: GitPullRequest, cls: "text-fg", label: "open" },
  queued: { icon: GitPullRequest, cls: "text-accent", label: "queued" },
  landed: { icon: GitMerge, cls: "text-ok", label: "landed" },
  conflict: { icon: GitMergeConflict, cls: "text-danger", label: "conflict" },
  closed: { icon: GitPullRequestClosed, cls: "text-subtle", label: "closed" },
};

export function ChangeStateIcon({ state }: { state: ChangeState }) {
  const s = changeStyle[state];
  const Icon = s.icon;
  return <Icon className={`size-4 shrink-0 ${s.cls} ${state === "queued" ? "animate-pulse motion-reduce:animate-none" : ""}`} aria-label={s.label} />;
}

export function ChangeStateBadge({ state }: { state: ChangeState }) {
  const s = changeStyle[state];
  return (
    <span className={`inline-flex items-center gap-1.5 rounded-full border border-line px-2 py-0.5 text-[12px] ${s.cls}`}>
      <ChangeStateIcon state={state} />
      {state === "queued" ? <span className="shimmer">{s.label}</span> : s.label}
    </span>
  );
}

export function CheckIcon({ status }: { status: CheckStatus }) {
  if (status === "success") return <CircleCheck className="size-3.5 shrink-0 text-ok" aria-label="passed" />;
  if (status === "failure") return <CircleX className="size-3.5 shrink-0 text-danger" aria-label="failed" />;
  if (status === "running")
    return <LoaderCircle className="size-3.5 shrink-0 animate-spin text-accent motion-reduce:animate-none" aria-label="running" />;
  return <CircleDashed className="size-3.5 shrink-0 text-subtle" aria-label={status} />;
}

/** `3 ✓ · 1 ✗ · 2 running` in one line. */
export function ChecksSummary({ checks }: { checks: Check[] }) {
  if (!checks.length) return <span className="font-mono text-[11px] text-subtle">no checks</span>;
  const n = (s: CheckStatus[]) => checks.filter((c) => s.includes(c.status)).length;
  const ok = n(["success", "skipped"]);
  const bad = n(["failure", "cancelled"]);
  const run = n(["running", "queued"]);
  return (
    <span className="inline-flex items-center gap-2 font-mono text-[11px]">
      {ok > 0 && (
        <span className="inline-flex items-center gap-1 text-ok">
          <CircleCheck className="size-3.5" /> {ok}
        </span>
      )}
      {bad > 0 && (
        <span className="inline-flex items-center gap-1 text-danger">
          <CircleX className="size-3.5" /> {bad}
        </span>
      )}
      {run > 0 && (
        <span className="inline-flex items-center gap-1 text-accent">
          <LoaderCircle className="size-3.5 animate-spin motion-reduce:animate-none" /> {run}
        </span>
      )}
    </span>
  );
}

const entryWords: Record<QueueInfo["state"], string> = {
  waiting: "waiting",
  testing: "testing",
  bisecting: "bisecting",
  landing: "landing",
  ejected: "ejected",
  landed: "landed",
};

/** `queue · #3 · urgent` while queued, or how its last time in the queue ended. */
export function QueuePill({ queue }: { queue: QueueInfo }) {
  const busy = queue.state === "testing" || queue.state === "bisecting" || queue.state === "landing";
  const tone = queue.state === "ejected" ? "text-danger" : queue.state === "landed" ? "text-ok" : busy ? "text-accent" : "text-muted";
  return (
    <span className={`inline-flex items-center gap-1.5 rounded-full border border-line px-2 py-0.5 text-[12px] ${tone}`}>
      <ListOrdered className="size-3.5" />
      {busy ? <span className="shimmer">{entryWords[queue.state]}</span> : entryWords[queue.state]}
      {queue.position != null && <span className="font-mono text-[11px] text-subtle">#{queue.position}</span>}
      {queue.lane === "urgent" && <span className="font-mono text-[11px] text-subtle">urgent</span>}
    </span>
  );
}

const blockerIcon: Record<string, LucideIcon> = {
  draft: FileClock,
  untrusted: ShieldQuestion,
  checks: CircleDashed,
};

/**
 * Why a change can't be queued or land yet, one row per blocker. `action` renders the button that
 * clears one (mark ready, approve the run) where the viewer is allowed to.
 */
export function BlockerList({ blockers, action, extra }: { blockers: Blocker[]; action?: (kind: BlockerAction) => ReactNode; extra?: (b: Blocker) => ReactNode }) {
  if (!blockers.length) return null;
  return (
    <ul className="space-y-2.5">
      {blockers.map((b, i) => {
        const copy = blockerCopy(b);
        const Icon = blockerIcon[b.kind] ?? CircleX;
        const button = copy.action && action?.(copy.action);
        return (
          <li key={`${b.kind}-${i}`} className="flex items-start gap-2.5">
            <Icon className="mt-0.5 size-3.5 shrink-0 text-subtle" />
            <div className="min-w-0 flex-1">
              <p className="text-[13px]">{copy.title}</p>
              {copy.detail && <p className="text-[12px] text-subtle">{copy.detail}</p>}
              {button && <div className="mt-2">{button}</div>}
              {extra?.(b)}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

/** `gitlab#123` (linked when we know the URL), a preview note's Linear issue, or `native`. */
export function SourceBadge({ source, url }: { source: string; url: string | null }) {
  const [prefix, number] = source.split("#");
  const host = number !== undefined && prefix in HOSTS ? prefix : null;
  const body = (
    <>
      {host && <HostIcon kind={host} className="size-3" />}
      {/* A preview note's Linear issue: its id there isn't for reading (the item's body links it). */}
      {host ? `#${number}` : source.startsWith("linear#") ? "Linear" : source}
    </>
  );
  const cls = "inline-flex items-center gap-1 rounded border border-line px-1.5 py-px font-mono text-[10px] text-subtle";
  const title = host ? `Issue #${number} on ${hostName(host)}` : undefined;
  return url ? (
    <a href={url} target="_blank" rel="noreferrer" title={title} className={`${cls} hover:border-line-2 hover:text-fg`} onClick={(e) => e.stopPropagation()}>
      {body}
    </a>
  ) : (
    <span title={title} className={cls}>
      {body}
    </span>
  );
}

/** Where a change came from on the repo's host: `origin`, or (from a server before it) GitHub's number. */
export function changeOrigin(c: Pick<Change, "origin" | "github_pr" | "github_url">): Origin | null {
  if (c.origin) return c.origin;
  return c.github_pr != null ? { host: "github", number: c.github_pr, url: c.github_url } : null;
}

/**
 * Who opened a change. One from a host's merge request is by an account on that host, never a roll
 * user, so it's named with its host ("ada on GitLab"); any other is by its author.
 */
export function ChangeAuthor({ change: c, className }: { change: Pick<Change, "author" | "origin" | "bot">; className?: string }) {
  // A bot opened it: always said, with the chip; a person's own bot in an org as theirs (§4.7).
  if (c.bot?.via) return <ViaBot via={c.bot.via} className={className} />;
  if (c.bot?.handle)
    return (
      <span className="inline-flex items-center gap-1.5">
        <span className={className}>@{c.bot.handle}</span>
        <BotChip />
      </span>
    );
  const on = c.origin?.author ? c.origin : null;
  if (!on) return <span className={className}>{c.author}</span>;
  return (
    <span title={`An account on ${hostName(on.host)}, not a roll user`}>
      <span className={className}>{on.author}</span> on {hostName(on.host)}
    </span>
  );
}

/** A change's merge request in a list: its host's icon and number, in the same quiet badge as a work item's issue. */
export function OriginBadge({ origin }: { origin: Origin }) {
  return (
    <OriginLink
      origin={{ ...origin, url: null }}
      className="rounded border border-line px-1.5 py-px font-mono text-[10px] text-subtle"
      iconClassName="size-3"
    />
  );
}

/** A change's merge request on its host, as the host writes it (`!12` on GitLab), linked when there's a URL. */
export function OriginLink({ origin, className = "", iconClassName = "size-3.5" }: { origin: Origin; className?: string; iconClassName?: string }) {
  const host = HOSTS[origin.host];
  const text = originText(origin);
  const title = host ? `${host.change.replace(/^./, (x) => x.toUpperCase())} ${text} on ${hostName(origin.host)}` : text;
  const body = (
    <>
      <HostIcon kind={origin.host} className={iconClassName} /> {text}
    </>
  );
  return origin.url ? (
    <a href={origin.url} target="_blank" rel="noreferrer" title={title} className={`inline-flex items-center gap-1 hover:text-fg ${className}`} onClick={(e) => e.stopPropagation()}>
      {body}
    </a>
  ) : (
    <span title={title} className={`inline-flex items-center gap-1 ${className}`}>
      {body}
    </span>
  );
}

/** A clock that re-renders its users every second (lease countdowns, "ago"). */
export function useNow(intervalMs = 1000) {
  const [now, setNow] = useState(() => Date.now() / 1000);
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now() / 1000), intervalMs);
    return () => clearInterval(t);
  }, [intervalMs]);
  return now;
}

export function formatLease(secondsLeft: number) {
  if (secondsLeft <= 0) return "expired";
  if (secondsLeft < 60) return `${Math.ceil(secondsLeft)}s`;
  if (secondsLeft < 3600) return `${Math.floor(secondsLeft / 60)}m ${Math.floor(secondsLeft % 60)}s`;
  return `${Math.floor(secondsLeft / 3600)}h ${Math.floor((secondsLeft % 3600) / 60)}m`;
}

const FEED_ROWS = 40;
const RATE_WINDOW_S = 5;
/** At 40k merges a day the feed never stops; the marks celebrate at most this often. */
const MARK_EVERY_MS = 8000;
/** A busy queue lands a batch every few seconds; the mark rises for it at most this often. */
const QUEUE_MARK_EVERY_MS = 12_000;

export interface RatePoint {
  t: number;
  merges: number;
}

/**
 * A repo's live event feed. Landed events are buffered and flushed four times a second, so a
 * burst of thousands of merges costs a handful of renders; the rate is sampled every second over
 * a short moving window. Other events (changes, work, checks, previews, reviews, threads, pushes) just tell
 * the page to refetch (`onOther`), debounced.
 * The shared mark plays `success` for landings, throttled and only when it isn't busy.
 */
export function useRepoEvents(
  repo: string | null,
  opts: { fallbackRate?: number; onOther?: () => void; onQueue?: (e: QueueEvent) => void; /** `false`: no merge-rate samples (a page that never shows them re-rendered every second for them). */ rate?: false } = {},
) {
  const sampling = opts.rate !== false;
  const { state, play } = useMarkState();
  const [feed, setFeed] = useState<LandedEvent[]>([]);
  const [rate, setRate] = useState<RatePoint[]>([]);
  const [open, setOpen] = useState(false);

  const live = useRef({ state, play, fallback: opts.fallbackRate, onOther: opts.onOther, onQueue: opts.onQueue, open: false });
  useEffect(() => {
    live.current = { state, play, fallback: opts.fallbackRate, onOther: opts.onOther, onQueue: opts.onQueue, open };
  });

  useEffect(() => {
    if (!repo) return;
    const buffer: LandedEvent[] = [];
    const recent: number[] = [];
    let lastMark = 0;
    let lastQueueMark = 0;
    let other: ReturnType<typeof setTimeout> | undefined;
    const bump = () => {
      clearTimeout(other);
      other = setTimeout(() => live.current.onOther?.(), 400);
    };

    const unsubscribe = subscribe(repo, {
      landed: (e) => {
        buffer.push(e);
        recent.push(Date.now());
      },
      change: bump,
      work: bump,
      check: bump,
      preview: bump,
      review: bump,
      thread: bump,
      push: bump,
      queue: (e) => {
        live.current.onQueue?.(e);
        bump();
        // A batch landing is a deploy: the marks rise, then celebrate. Throttled, and only from idle.
        const { state: s, play: p } = live.current;
        if (shouldPlayLanding(e, s, Date.now(), lastQueueMark, QUEUE_MARK_EVERY_MS)) {
          lastQueueMark = Date.now();
          p([
            ["deploying", 1600],
            ["success", 1000],
          ]);
        }
      },
      open: setOpen,
    });

    const flush = setInterval(() => {
      if (!buffer.length) return;
      const batch = buffer.splice(0);
      setFeed((f) => prependBatch(f, batch, FEED_ROWS));
      const { state: s, play: p } = live.current;
      if (s === "idle" && mayPulse(Date.now(), lastMark, MARK_EVERY_MS)) {
        lastMark = Date.now();
        p([["success", 1200]]);
      }
    }, 250);

    const sample = setInterval(() => {
      if (!sampling) return;
      const now = Date.now();
      prune(recent, now, RATE_WINDOW_S);
      const merges = live.current.open || live.current.fallback == null ? windowRate(recent.length, RATE_WINDOW_S) : live.current.fallback;
      setRate((r) => [...r, { t: now / 1000, merges }].slice(-300));
    }, 1000);

    return () => {
      unsubscribe();
      clearInterval(flush);
      clearInterval(sample);
      clearTimeout(other);
      setFeed([]);
      setRate([]);
      setOpen(false);
    };
  }, [repo, sampling]);

  const current = rate.length ? rate[rate.length - 1].merges : (opts.fallbackRate ?? 0);
  return { feed, rate, current, open };
}

export { sortChanges } from "@/lib/code-api";
