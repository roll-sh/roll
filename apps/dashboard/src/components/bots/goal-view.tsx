import { ArrowUpRight, ChevronRight, CircleDashed, CornerDownRight, GitMerge, GitPullRequest } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { AppShell } from "@/components/app-shell";
import { Markdown } from "@/components/code/markdown";
import { Link } from "@/components/link";
import { useMarkBusy } from "@/components/mark-state";
import { viewerBots, type BotRow, type Goal, type GoalChild, type Plan } from "@/lib/bots-api";
import { childState, goalBoard, goalSummary, laneState, type GoalBoard } from "@/lib/bot-goal";
import { duration } from "@/lib/bot-state";
import { ago, formatDateTime } from "@/lib/time";
import { errorText, Failed, ghost, Rows, sheet, solid, Tag, usd, useLoad, useWho } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { botAppHref } from "./bots-list";
import { useNow } from "./clock";
import { Busy } from "./session-parts";
import { StateGlyph } from "./state-glyph";

const GOAL_WORD: Record<Goal["state"], string> = { planning: "Planning", approved: "Approved", running: "Running", done: "Done", stopped: "Stopped" };
const MOVING: ReadonlySet<Goal["state"]> = new Set(["planning", "approved", "running"]);

const workHref = (repo: string, n: number) => `/${repo}/work/${n}`;
const list = (ns: readonly (number | string)[]) => (ns.length < 2 ? ns.join("") : `${ns.slice(0, -1).join(", ")} and ${ns.at(-1)}`);

/** A line the lead wrote, with its `code` spans. */
function Said({ text }: { text: string }) {
  return (
    <>
      {text.split(/(`[^`]+`)/).map((part, i) =>
        part.startsWith("`") && part.endsWith("`") && part.length > 2 ? (
          <code key={i} className="rounded bg-fg/[0.06] px-1 font-mono text-[0.92em]">
            {part.slice(1, -1)}
          </code>
        ) : (
          part
        ),
      )}
    </>
  );
}

/**
 * A lead's goal, the team view (`/app/bots/{owner}/{lead}/goals/{work}`, docs/code/bots.md §5.7,
 * §10.2.8): the plan, sticky open while it waits for approval and folded to a line once approved;
 * the team summed up ("2 working · 1 needs you") with what it has spent; and the tree: one lane
 * per bot, each part in a column past what it follows, the blockers drawn as edges. Each part says
 * its state, spend, pull request and the lead's line about it. On a phone the tree is a list in the
 * order the work runs.
 */
export function GoalView({ owner, handle, work }: { owner: string; handle: string; work: string }) {
  const who = useWho();
  const g = useLoad(who.status === "in" ? () => viewerBots.goal(work) : null, [work, who.status]);
  const bots = useLoad(who.status === "in" ? () => viewerBots.bots(owner) : null, [owner, who.status]);
  const goal = g.data;
  const moving = !!goal && MOVING.has(goal.state);
  const reload = g.reload;
  useEffect(() => {
    if (g.status !== "ready" || !moving) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && void reload(), 5000);
    return () => window.clearInterval(t);
  }, [g.status, moving, reload]);
  useMarkBusy(!!goal && goal.children.some((c) => c.display === "working" || c.display === "thinking"));

  const crumb = (
    <span className="flex min-w-0 items-center gap-1.5">
      <Link href="/app/bots" className="shrink-0 text-muted hover:text-fg">
        Bots
      </Link>
      <span className="text-line-3">/</span>
      <Link href={botAppHref(owner, handle)} className="shrink-0 text-muted hover:text-fg">
        @{handle}
      </Link>
      <span className="text-line-3">/</span>
      <span className="truncate">{goal ? `Goal #${goal.work.number}` : "Goal"}</span>
    </span>
  );
  if (who.status === "out")
    return (
      <AppShell crumb={crumb}>
        <div className={`${sheet} mx-auto max-w-3xl px-6 py-8 text-[13px] text-muted`}>Sign in to see this goal.</div>
      </AppShell>
    );
  return (
    <AppShell crumb={crumb} wide>
      {g.status === "loading" || who.status === "loading" ? (
        <Rows n={5} />
      ) : g.status === "absent" ? (
        <div className={`${sheet} px-6 py-10 text-center`}>
          <p className="text-[14px] font-medium">No goal here</p>
          <p className="mx-auto mt-1.5 max-w-sm text-[12.5px] leading-relaxed text-muted">This issue isn&apos;t a lead&apos;s goal, you can&apos;t see it, or this roll doesn&apos;t run leads yet.</p>
        </div>
      ) : g.status === "error" ? (
        <Failed what="the goal" error={g.error} onRetry={() => void g.reload()} />
      ) : (
        goal && <Screen goal={goal} bots={bots.data ?? []} viewer={who.handle} onChanged={() => void g.reload()} />
      )}
    </AppShell>
  );
}

function Screen({ goal, bots, viewer, onChanged }: { goal: Goal; bots: BotRow[]; viewer: string | null; onChanged: () => void }) {
  const board = useMemo(() => goalBoard(goal.children), [goal.children]);
  const summary = goalSummary(goal.children);
  const running = goal.children.some((c) => c.display === "working" || c.display === "thinking");
  const now = useNow(running, Math.floor(Date.now() / 1000));
  const lead = goal.lead;
  const spent = goal.budget_usd ? Math.min(1, goal.usd / goal.budget_usd) : null;
  return (
    <div className="space-y-5">
      <header className={`${sheet} flex flex-wrap items-center gap-x-5 gap-y-3 px-5 py-4`}>
        <BotAvatar owner={lead.owner} handle={lead.handle} avatar={lead.avatar} size={40} state={laneState(goal.children)} />
        <div className="min-w-0 flex-1">
          <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12.5px] text-muted">
            <span>
              Goal led by{" "}
              <Link href={botAppHref(lead.owner, lead.handle)} className="font-medium text-fg hover:underline">
                @{lead.handle}
              </Link>
            </span>
            <span>on</span>
            <Link href={workHref(goal.work.repo, goal.work.number)} className="inline-flex items-center gap-1 hover:text-fg">
              Issue <span className="font-mono text-[12px]">{goal.work.repo}#{goal.work.number}</span>
              <ArrowUpRight className="size-3.5" />
            </Link>
            <Tag tone={goal.state === "stopped" ? "danger" : "muted"} className="sm:hidden">
              {GOAL_WORD[goal.state]}
            </Tag>
          </p>
          <h1 className="mt-0.5 text-[18px] leading-snug font-semibold tracking-[-0.03em] text-balance">{goal.work.title}</h1>
        </div>
        <span className="hidden sm:block">
          <Tag tone={goal.state === "stopped" ? "danger" : "muted"}>{GOAL_WORD[goal.state]}</Tag>
        </span>
      </header>

      <PlanCard goal={goal} bots={bots} viewer={viewer} onChanged={onChanged} />

      {goal.children.length === 0 && goal.plan?.approved_by && (goal.state === "approved" || goal.state === "running") && (
        <p className={`${sheet} rise px-5 py-4 text-[13px] text-muted`}>
          <Busy on>@{lead.handle} is opening the issues and handing them out.</Busy> They show here as it does.
        </p>
      )}

      {goal.children.length > 0 && (
        <section aria-label="The team" className="space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2">
            <p role="status" className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px]">
              {summary.map((x) => (
                <span key={x.key} className="inline-flex items-center gap-1.5">
                  {x.key === "waiting" ? <CircleDashed aria-hidden className="size-3.5 text-subtle" strokeWidth={1.5} /> : <StateGlyph state={x.key} word={false} />}
                  <span className={x.key === "needs_you" ? "text-fg" : "text-fg/80"}>{x.text}</span>
                </span>
              ))}
            </p>
            <div className="flex items-center gap-2.5 text-[12.5px]">
              <span className="text-subtle">Spent</span>
              <span className="font-mono tabular-nums">
                {usd(goal.usd)}
                {goal.budget_usd !== null && <span className="text-subtle"> of {usd(goal.budget_usd)}</span>}
              </span>
              {spent !== null && (
                <span aria-hidden className="relative h-1 w-20 overflow-hidden rounded-full bg-fg/[0.08]">
                  <span className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-300 ease-out ${spent >= 0.9 ? "bg-danger" : "bg-fg/50"}`} style={{ width: `${spent * 100}%` }} />
                </span>
              )}
            </div>
          </div>

          {goal.digest && (
            <div className={`${sheet} flex gap-3 px-4 py-3`}>
              <span className="mt-0.5 shrink-0">
                <BotAvatar owner={lead.owner} handle={lead.handle} avatar={lead.avatar} size={20} />
              </span>
              <p className="min-w-0 text-[13px] leading-relaxed text-fg/85">
                <span className="text-subtle">
                  @{lead.handle} ·{" "}
                  <time dateTime={new Date(goal.updated_at * 1000).toISOString()} title={formatDateTime(goal.updated_at)}>
                    {ago(goal.updated_at, now)}
                  </time>
                </span>
                <br />
                <Said text={goal.digest} />
              </p>
            </div>
          )}

          <Board board={board} repo={goal.work.repo} owner={lead.owner} now={now} />
          <PartList board={board} repo={goal.work.repo} now={now} />
        </section>
      )}
    </div>
  );
}

/* ── the plan ───────────────────────────────────────────────────────────── */

/**
 * The plan card (§10.2.8): open while it waits for approval, with Approve and Ask for changes for
 * whoever it waits for; once approved, one line ("Plan v2 approved by @ana · 6 issues · $18
 * reserved") that opens to read it again.
 */
function PlanCard({ goal, bots, viewer, onChanged }: { goal: Goal; bots: BotRow[]; viewer: string | null; onChanged: () => void }) {
  const p = goal.plan;
  const pending = !!p && !p.approved_by;
  const [open, setOpen] = useState(pending);
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState<"approve" | "changes" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [sent, setSent] = useState(false);
  const words = useRef<HTMLTextAreaElement>(null);
  const was = useRef(pending);
  useEffect(() => {
    // It folds itself once approved (here or elsewhere), and opens if a new revision waits.
    if (was.current !== pending) setOpen(pending);
    was.current = pending;
  }, [pending]);
  if (!p) return null;
  const req = goal.request;
  const mine = !!req && (!req.for_user || req.for_user === viewer);
  const waitsFor = req?.for_user && req.for_user !== viewer ? `@${req.for_user}` : null;
  const revise = req?.options.find((o) => !o.primary)?.id ?? "revise";

  const approve = async () => {
    setBusy("approve");
    setError(null);
    try {
      await viewerBots.approvePlan(goal.work.id, p.rev);
      onChanged();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };
  const askChanges = async () => {
    const text = words.current?.value.trim();
    if (!req || !text) return;
    setBusy("changes");
    setError(null);
    try {
      await viewerBots.answer(goal.lead.owner, req.id, { option: revise, text });
      if (words.current) words.current.value = "";
      setAsking(false);
      setSent(true);
      onChanged();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(null);
    }
  };

  const line = `Plan v${p.rev}${p.approved_by ? ` approved by @${p.approved_by}` : ""} · ${p.children.length} ${p.children.length === 1 ? "issue" : "issues"}${p.budget_usd !== null ? ` · ${usd(p.budget_usd)} ${p.approved_by ? "reserved" : "estimated"}` : ""}`;
  return (
    <section aria-label="The plan" className={`${sheet} ${pending ? "lg:sticky lg:top-14 lg:z-10" : ""}`}>
      <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} className="flex w-full items-center gap-2 px-5 py-3.5 text-left">
        <ChevronRight className={`size-4 shrink-0 text-subtle transition-transform duration-200 ease-out ${open ? "rotate-90" : ""}`} />
        <span className="min-w-0 flex-1 text-[13.5px] font-medium sm:truncate">{line}</span>
        {pending && <StateGlyph state="needs_you" label={waitsFor ? `Waits for ${waitsFor}` : sent ? "Changes asked" : "Waits for your approval"} className="shrink-0 text-[12.5px]" />}
      </button>
      <Collapse open={open}>
        <div className="space-y-4 border-t border-line px-5 pt-4 pb-5">
          <div className="max-w-3xl text-[13.5px] leading-relaxed">
            <Markdown source={p.text} />
          </div>
          <ol className="divide-y divide-line rounded-lg border border-line">
            {p.children.map((c, i) => (
              <PlanPart key={i} n={i + 1} part={c} bots={bots} owner={goal.lead.owner} />
            ))}
          </ol>
          <p className="text-[12px] text-subtle">
            Written by @{p.written_by} · {ago(p.created_at, Math.floor(Date.now() / 1000))}
            {p.revisions.length > 1 && <> · {p.revisions.length} revisions</>}
            {p.budget_usd !== null && pending && <> · {usd(p.budget_usd)} is set aside when it&apos;s approved, for the parts that run on keys</>}
          </p>
          {pending && mine && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center gap-2">
                <button type="button" onClick={() => void approve()} disabled={!!busy} className={solid}>
                  {busy === "approve" ? "Approving…" : `Approve plan v${p.rev}`}
                </button>
                <button type="button" onClick={() => setAsking((a) => !a)} aria-expanded={asking} disabled={!!busy} className={ghost}>
                  Ask for changes
                </button>
                {sent && !asking && <span className="text-[12.5px] text-muted">Sent. @{goal.lead.handle} writes the next revision.</span>}
              </div>
              <Collapse open={asking}>
                <div className="space-y-2 pt-1">
                  <label htmlFor="plan-changes" className="text-[12.5px] text-muted">
                    What should @{goal.lead.handle} change?
                  </label>
                  <textarea
                    id="plan-changes"
                    ref={words}
                    rows={3}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                        e.preventDefault();
                        void askChanges();
                      }
                    }}
                    className="block w-full max-w-2xl resize-y rounded-lg border border-line-2 bg-canvas px-3 py-2 text-[13px] leading-relaxed outline-none placeholder:text-subtle focus:border-line-3"
                    placeholder="Do the changelog entry first, and have @rev review the guide too."
                  />
                  <button type="button" onClick={() => void askChanges()} disabled={!!busy} className={ghost}>
                    {busy === "changes" ? "Sending…" : "Send"}
                  </button>
                </div>
              </Collapse>
            </div>
          )}
          {pending && !req && <p className="text-[12.5px] text-muted">No one has been asked to approve it yet.</p>}
          {error && (
            <p role="alert" className="text-[12.5px] text-danger">
              {error}
            </p>
          )}
        </div>
      </Collapse>
    </section>
  );
}

function PlanPart({ n, part, bots, owner }: { n: number; part: Plan["children"][number]; bots: BotRow[]; owner: string }) {
  const bot = bots.find((b) => b.id === part.bot || b.handle === part.bot);
  return (
    <li className="flex gap-3 px-3.5 py-3">
      <span className="mt-px grid size-5 shrink-0 place-items-center rounded-full border border-line-2 font-mono text-[10.5px] text-subtle">{n}</span>
      <div className="min-w-0 flex-1 space-y-1.5">
        <p className="text-[13px] font-medium">{part.title}</p>
        <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px] text-muted">
          <span className="inline-flex items-center gap-1.5">
            {bot && <BotAvatar owner={owner} handle={bot.handle} avatar={bot.avatar} size={16} />}@{bot?.handle ?? part.bot}
          </span>
          {part.after.length > 0 && (
            <span className="inline-flex items-center gap-1 text-subtle">
              <CornerDownRight className="size-3.5" />
              after {part.after.length === 1 ? "part" : "parts"} {list(part.after)}
            </span>
          )}
        </p>
        {part.acceptance.length > 0 && (
          <ul className="space-y-1 text-[12.5px] text-fg/80">
            {part.acceptance.map((a) => (
              <li key={a.id} className="flex items-baseline gap-2">
                <span aria-hidden className="size-1 shrink-0 translate-y-[-2px] rounded-full bg-fg/40" />
                <span className="min-w-0">
                  <Said text={a.text} />
                  {a.check && <span className="ml-1.5 font-mono text-[11px] text-subtle">check: {a.check}</span>}
                </span>
              </li>
            ))}
          </ul>
        )}
      </div>
    </li>
  );
}

/* ── the tree ───────────────────────────────────────────────────────────── */

/** Where a part's card links: its session, else its issue. */
const partHref = (c: GoalChild, repo: string) => (c.session && c.bot ? `${botAppHref(c.bot.owner, c.bot.handle)}/sessions/${c.session}` : workHref(repo, c.work.number));

/** A part's last line: its pull request, what it waits for, or how long it has run. */
function PartFoot({ c, now }: { c: GoalChild; now: number }) {
  const st = childState(c);
  if (c.change) {
    const landed = c.change.state === "landed" || c.change.state === "merged";
    const Icon = landed ? GitMerge : GitPullRequest;
    const checks = c.change.checks;
    return (
      <span className="inline-flex min-w-0 items-center gap-1.5">
        <Icon className="size-3.5 shrink-0" strokeWidth={1.5} />
        <span className="font-mono">#{c.change.number}</span>
        <span className="truncate">{landed ? "landed" : checks === "passing" ? "checks pass" : checks === "failing" ? <span className="text-danger">checks fail</span> : checks === "pending" ? "checks running" : "open"}</span>
      </span>
    );
  }
  if (st === "waiting") return c.blocked_by.length ? <span>after {list(c.blocked_by.map((n) => `#${n}`))}</span> : <span>Not started</span>;
  if (c.quiet_since) return <span>Quiet for {duration(now - c.quiet_since)}</span>;
  if (c.started_at && c.ended_at) return <span>{st === "done" ? "Done" : "Ran"} in {duration(c.ended_at - c.started_at)}</span>;
  if (c.started_at) return <span className="font-mono tabular-nums">{duration(now - c.started_at)}</span>;
  return null;
}

function PartState({ c }: { c: GoalChild }) {
  const st = childState(c);
  return st === "waiting" ? (
    <span className="inline-flex items-center gap-1.5 text-subtle">
      <CircleDashed aria-hidden className="size-3.5" strokeWidth={1.5} />
      Waiting
    </span>
  ) : (
    <StateGlyph state={st} />
  );
}

function PartCard({ c, repo, now, hot, onHot, mount }: { c: GoalChild; repo: string; now: number; hot: number | null; onHot: (n: number | null) => void; mount: (n: number, el: HTMLElement | null) => void }) {
  const dim = hot !== null && hot !== c.work.number;
  return (
    <div ref={(el) => mount(c.work.number, el)} onMouseEnter={() => onHot(c.work.number)} onMouseLeave={() => onHot(null)} onFocus={() => onHot(c.work.number)} onBlur={() => onHot(null)}>
      <Link
        href={partHref(c, repo)}
        className={`block rounded-lg border bg-canvas px-3 py-2.5 transition-[border-color,background-color,opacity] duration-150 ease-out hover:bg-fg/[0.03] ${
          hot === c.work.number ? "border-line-3" : "border-line-2"
        } ${dim ? "opacity-70" : ""}`}
      >
        <span className="flex items-center justify-between gap-2 text-[12px]">
          <PartState c={c} />
          <span className="font-mono tabular-nums text-subtle">{c.usd ? usd(c.usd) : ""}</span>
        </span>
        <span className="mt-1.5 line-clamp-2 block text-[13px] leading-snug">
          <span className="font-mono text-[12px] text-subtle">#{c.work.number}</span> {c.work.title}
        </span>
        {c.digest && (
          <span className="mt-1 line-clamp-2 block text-[12px] leading-snug text-muted">
            <Said text={c.digest} />
          </span>
        )}
        <span className="mt-2 flex items-center text-[11.5px] text-subtle">
          <PartFoot c={c} now={now} />
        </span>
      </Link>
    </div>
  );
}

type Line = { from: number; to: number; open: boolean; d: string };

/**
 * The tree on a wide screen: a lane per bot, a column per step down the chain of blockers, and the
 * blockers drawn between the cards (dashed while the part still waits for it). Hovering a part
 * brings its edges forward.
 */
function Board({ board, repo, owner, now }: { board: GoalBoard; repo: string; owner: string; now: number }) {
  const wrap = useRef<HTMLDivElement>(null);
  const cards = useRef(new Map<number, HTMLElement>());
  const [lines, setLines] = useState<Line[]>([]);
  const [size, setSize] = useState({ w: 0, h: 0 });
  const [hot, setHot] = useState<number | null>(null);
  const mount = useCallback((n: number, el: HTMLElement | null) => {
    if (el) cards.current.set(n, el);
    else cards.current.delete(n);
  }, []);
  const measure = useCallback(() => {
    const root = wrap.current;
    if (!root) return;
    const at = root.getBoundingClientRect();
    const next: Line[] = [];
    for (const e of board.edges) {
      const a = cards.current.get(e.from)?.getBoundingClientRect();
      const b = cards.current.get(e.to)?.getBoundingClientRect();
      if (!a || !b) continue;
      const x1 = a.right - at.left;
      const y1 = a.top + a.height / 2 - at.top;
      const x2 = b.left - at.left;
      const y2 = b.top + b.height / 2 - at.top;
      const bend = Math.max(16, (x2 - x1) / 2);
      next.push({ ...e, d: `M${x1} ${y1} C${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}` });
    }
    setLines(next);
    setSize({ w: root.scrollWidth, h: root.scrollHeight });
  }, [board.edges]);
  useLayoutEffect(() => {
    measure();
    const root = wrap.current;
    if (!root || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(root);
    return () => ro.disconnect();
  }, [measure]);

  const cols = `9.5rem repeat(${board.columns}, minmax(14rem, 1fr))`;
  return (
    <div className={`${sheet} scroll-fade-x hidden overflow-x-auto md:block`}>
      <div ref={wrap} className="relative min-w-max px-4 py-1 lg:min-w-0">
        <svg aria-hidden width={size.w} height={size.h} className="pointer-events-none absolute inset-0 overflow-visible">
          {lines.map((l) => {
            const lit = hot !== null && (l.from === hot || l.to === hot);
            const end = l.d.split(" ").slice(-2).map(Number);
            return (
              <g key={`${l.from}-${l.to}`} className={`transition-[color,opacity] duration-150 ease-out ${lit ? "text-fg/70" : l.open ? "text-fg/35" : "text-line-3"} ${hot !== null && !lit ? "opacity-40" : ""}`}>
                <path d={l.d} fill="none" strokeWidth={1.25} strokeDasharray={l.open ? "3 3" : undefined} stroke="currentColor" />
                <circle cx={end[0] - 2.5} cy={end[1]} r={2.5} fill="currentColor" />
              </g>
            );
          })}
        </svg>
        {board.lanes.map((lane) => {
          const kids = lane.cells.flat();
          return (
            <div key={lane.handle || "-"} className="grid items-center gap-x-12 border-b border-line py-3 last:border-b-0" style={{ gridTemplateColumns: cols }}>
              <div className="flex min-w-0 items-center gap-2.5">
                {lane.child.bot ? (
                  <>
                    <BotAvatar owner={lane.child.bot.owner || owner} handle={lane.child.bot.handle} avatar={lane.child.bot.avatar} size={28} state={laneState(kids)} />
                    <span className="min-w-0">
                      <Link href={botAppHref(lane.child.bot.owner || owner, lane.child.bot.handle)} className="block truncate text-[13px] font-medium hover:underline">
                        @{lane.child.bot.handle}
                      </Link>
                      <span className="block text-[11.5px] text-subtle">
                        {kids.length} {kids.length === 1 ? "part" : "parts"}
                      </span>
                    </span>
                  </>
                ) : (
                  <span className="text-[12.5px] text-subtle">No bot yet</span>
                )}
              </div>
              {lane.cells.map((cell, i) => (
                <div key={i} className="relative z-[1] space-y-2">
                  {cell.map((c) => (
                    <PartCard key={c.work.number} c={c} repo={repo} now={now} hot={hot} onHot={setHot} mount={mount} />
                  ))}
                </div>
              ))}
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** The tree on a phone: every part in the order the work runs, what it follows under it. */
function PartList({ board, repo, now }: { board: GoalBoard; repo: string; now: number }) {
  return (
    <ol className={`${sheet} divide-y divide-line md:hidden`}>
      {board.order.map((c) => (
        <li key={c.work.number}>
          <Link href={partHref(c, repo)} className="block space-y-1.5 px-4 py-3 transition-colors duration-150 hover:bg-fg/[0.03]">
            <Row>
              <PartState c={c} />
              <span className="font-mono text-[12px] tabular-nums text-subtle">{c.usd ? usd(c.usd) : ""}</span>
            </Row>
            <span className="line-clamp-2 block text-[13.5px] leading-snug">
              <span className="font-mono text-[12px] text-subtle">#{c.work.number}</span> {c.work.title}
            </span>
            {c.digest && (
              <span className="line-clamp-2 block text-[12.5px] leading-snug text-muted">
                <Said text={c.digest} />
              </span>
            )}
            <span className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[12px] text-subtle">
              {c.bot && (
                <span className="inline-flex items-center gap-1.5 text-muted">
                  <BotAvatar owner={c.bot.owner} handle={c.bot.handle} avatar={c.bot.avatar} size={16} />@{c.bot.handle}
                </span>
              )}
              <PartFoot c={c} now={now} />
              {(c.after ?? []).length > 0 && childState(c) !== "waiting" && (
                <span className="inline-flex items-center gap-1">
                  <CornerDownRight className="size-3.5" />
                  after {list((c.after ?? []).map((n) => `#${n}`))}
                </span>
              )}
            </span>
          </Link>
        </li>
      ))}
    </ol>
  );
}

const Row = ({ children }: { children: ReactNode }) => <span className="flex items-center justify-between gap-2 text-[12px]">{children}</span>;
