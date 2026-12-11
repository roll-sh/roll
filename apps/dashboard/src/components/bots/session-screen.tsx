import { ArrowUpRight, ChevronRight, CircleCheck, CircleX, FileDiff, GitBranch, ListChecks, Square, SquareTerminal } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { AppShell } from "@/components/app-shell";
import { Markdown } from "@/components/code/markdown";
import { Link } from "@/components/link";
import { useMarkBusy } from "@/components/mark-state";
import { newKey, subjectHref, subjectTitle, viewerBots, type BotRow, type InboxItem, type LiveStep, type PublicBot, type SessionView, type Turn } from "@/lib/bots-api";
import { activeTurn, carriesOn, carryOnLine, foldLine, planOf, planProgress, sessionSteps, stateWord, stepsOf } from "@/lib/bot-state";
import { changedFiles, foldSteps, keptLine, type LogEntry } from "@/lib/bot-worklog";
import { ago, formatDateTime } from "@/lib/time";
import { errorText, Failed, Rows, sheet, Tag, useLoad, useWho } from "./app-ui";
import { newer, useBotStream } from "@/lib/bots-live";
import { activityOf } from "@/lib/bot-activity";
import { BotAvatar } from "./bot-avatar";
import { botAppHref } from "@/lib/bots-panel";
import { Composer, useSuccessWhenDone } from "./chat";
import { Clock, useNow } from "./clock";
import { InboxCard } from "./needs-you";
import { RunsOn } from "./runs-on";
import { Busy, PlanList, StepRow, TurnWhy } from "./session-parts";
import { StateGlyph } from "./state-glyph";
import { useFollowEnd } from "./follow";
import { BotsCrumb } from "./expanded";

/** How many of a turn's work log entries show before "Show N earlier steps". */
const RECENT = 12;

const GOING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);

/** How a turn came in: "@ada mentioned it", or with no person, "Its schedule started it". */
const ORIGIN: Record<Turn["origin"], [person: string, none: string]> = {
  mention: ["mentioned it", "A mention started it"],
  delegate: ["gave it an issue", "An issue was given to it"],
  review: ["asked for a review", "A review request started it"],
  check: ["'s check failed", "A failed check started it"],
  chat: ["asked in a chat", "A chat started it"],
  palette: ["asked from the command palette", "The command palette started it"],
  schedule: ["scheduled it", "Its schedule started it"],
  webhook: ["sent a webhook", "A webhook started it"],
  slack: ["asked in Slack", "A Slack message started it"],
  discord: ["asked in Discord", "A Discord message started it"],
  lead: ["asked through its lead", "Its lead gave it this"],
  sweep: ["asked through its lead's sweep", "Its lead's sweep gave it this"],
  carry_on: ["", ""],
  exchange: ["", "Another bot asked it"],
  bot: ["", "Its teammates' answers came back"],
  progress: ["", "roll's line about its goal"],
};

const originLine = (t: Turn) => {
  if (carriesOn(t)) return carryOnLine(t);
  if (t.origin === "exchange" && t.relayed_by) return `@${t.relayed_by} asked it`;
  const [person, none] = ORIGIN[t.origin];
  if (!t.asked_by || !person) return none;
  return person.startsWith("'") ? `@${t.asked_by}${person}` : `@${t.asked_by} ${person}`;
};

/** For a request card: the bot as the inbox names it. */
const asPublic = (b: BotRow): PublicBot => ({
  id: b.id,
  owner: b.owner,
  handle: b.handle,
  display_name: b.display_name,
  role: b.role,
  avatar: b.avatar,
  can_lead: b.can_lead,
  personal: b.personal,
  made_by: b.created_by,
  provider: b.provider,
  model: b.model,
  home: { kind: b.home.kind === "role" ? "machine" : b.home.kind, label: b.home.label },
  display: b.display,
  stats: { sessions: 0, done: 0, changes: 0, last_at: null },
  created_at: b.created_at,
});

/**
 * A session full screen (`/dashboard/bots/{owner}/{handle}/sessions/{id}`, docs/code/bots.md §10.2.6):
 * what it's on, its state, how long and what it cost; the plan, sticky beside the work as it ticks
 * off; every turn with its work log folded the way T3 Code folds one (a run of reads is a sentence;
 * a command opens to its raw output) and its answer; a composer that stays live while it works
 * (a message steers it: it reads it at its next step); Stop, which says
 * "Stopping…" until the bot confirms and then what it kept. Beside it, what it changed, its
 * terminal and its checks.
 */
export function SessionScreen({ owner, handle, id }: { owner: string; handle: string; id: string }) {
  const who = useWho();
  const s = useLoad(who.status === "in" ? () => viewerBots.session(owner, handle, id) : null, [owner, handle, id, who.status]);
  const bot = useLoad(who.status === "in" ? () => viewerBots.appBot(owner, handle) : null, [owner, handle, who.status]);
  const v = s.data;
  const active = v ? activeTurn(v.turns) : null;
  const going = !!active && GOING.has(active.state);
  // It moves on its owner's stream, whole (each step, each turn, a held turn starting); while the
  // stream is down it's read again, every 3 s while it works and 30 s otherwise. A reload keeps
  // what's shown.
  const reload = s.reload;
  const set = s.set;
  const live = useBotStream(v ? [v.owner] : [], (ev) => {
    if (ev.type === "bot_session" && v && ev.session.id === v.id && newer(v, ev.session)) set(ev.session);
    if (ev.type === "bot" && bot.data && ev.bot.id === bot.data.id && newer(bot.data, ev.bot)) bot.set(ev.bot);
  });
  useEffect(() => {
    if (s.status !== "ready" || live) return;
    const t = window.setInterval(() => document.visibilityState === "visible" && void reload(), going ? 3000 : 30_000);
    return () => window.clearInterval(t);
  }, [going, live, s.status, reload]);
  useMarkBusy(going);
  useSuccessWhenDone(going);

  const crumb = (
    <BotsCrumb
      parts={[
        <Link key="bot" href={botAppHref(owner, handle)} className="hover:text-fg">
          @{handle}
        </Link>,
        v ? subjectTitle(v.subject) : "Session",
      ]}
    />
  );
  if (who.status === "out")
    return (
      <AppShell crumb={crumb}>
        <div className={`${sheet} mx-auto max-w-3xl px-6 py-8 text-[13px] text-muted`}>Sign in to see this session.</div>
      </AppShell>
    );
  return (
    <AppShell crumb={crumb} wide>
      {s.status === "loading" || who.status === "loading" ? (
        <Rows n={5} />
      ) : s.status === "absent" ? (
        <div className={`${sheet} px-6 py-10 text-center`}>
          <p className="text-[14px] font-medium">No session here</p>
          <p className="mx-auto mt-1.5 max-w-sm text-[12.5px] leading-relaxed text-muted">There&apos;s no such session, you can&apos;t see it, or this roll doesn&apos;t run bots yet.</p>
        </div>
      ) : s.status === "error" ? (
        <Failed what="the session" error={s.error} onRetry={() => void s.reload()} />
      ) : (
        v && <Screen session={v} bot={bot.data} going={going} onChanged={(n) => (n ? s.set(n) : void s.reload())} />
      )}
    </AppShell>
  );
}

type Panel = "changes" | "terminal" | "checks";

function Screen({ session: s, bot, going, onChanged }: { session: SessionView; bot: BotRow | null; going: boolean; onChanged: (s?: SessionView) => void }) {
  const now = useNow(going, Math.floor(Date.now() / 1000));
  const turns = useMemo(() => [...s.turns].sort((a, b) => a.seq - b.seq), [s.turns]);
  const last = turns.at(-1) ?? null;
  const steps = last ? stepsOf(s, last.id) : [];
  // What it changed, ran and tested, across every turn that has a log.
  const all = useMemo(() => sessionSteps(s), [s]);
  const plan = planOf(s);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [panel, setPanel] = useState<Panel>("changes");
  // Stopping holds until the bot confirms: its turn is no longer going. The turn then says what it kept.
  useEffect(() => {
    if (!going) setStopping(false);
  }, [going]);
  const first = turns[0];
  const from = first?.started_at ?? first?.created_at ?? s.created_at;
  const to = going ? null : (last?.ended_at ?? s.updated_at);
  const usd = turns.reduce((a, t) => a + (t.usage.usd ?? 0), 0);
  // A turn on a key has a cost, $0 until its usage comes in (a held one has none yet).
  const onKey = turns.some((t) => t.usage.usd !== null || t.credential?.mode === "endpoint");
  const tokens = turns.reduce((a, t) => a + t.usage.tokens, 0);
  const subject = subjectHref(s.subject);
  const writable = s.open;
  const stop = async () => {
    setStopping(true);
    setError(null);
    try {
      onChanged(await viewerBots.stop(s.owner, s.handle, s.id));
    } catch (e) {
      setStopping(false);
      setError(errorText(e));
    }
  };
  const send = async (message: string) => {
    await viewerBots.message(s.owner, s.handle, s.id, { message, key: newKey() });
    onChanged();
  };
  const asks = s.requests.filter((r) => r.state === "open");
  const moving = active(turns)?.state === "running" || active(turns)?.state === "dispatching";
  const end = useRef<HTMLDivElement>(null);
  useFollowEnd(end, `${turns.length}:${last?.state}:${steps.length}:${steps.at(-1)?.status}:${last?.reply?.length ?? 0}:${last?.steers.length ?? 0}:${asks.map((r) => r.id).join()}`);
  const files = changedFiles(all);
  const outputs = all.filter((x) => x.output && (x.kind === "command" || x.kind === "test" || x.kind === "push"));
  const checks = all.filter((x) => x.kind === "test");

  return (
    <div className="space-y-5">
      <header className={`${sheet} flex flex-wrap items-center gap-x-5 gap-y-3 px-5 py-4`}>
        <BotAvatar owner={s.owner} handle={s.handle} avatar={bot?.avatar} size={40} state={s.display} activity={activityOf(s.live?.step)} />
        {/* At least this wide before the numbers move to a row of their own, so the title reads; on a phone, beside the avatar. */}
        <div className="min-w-0 flex-1 basis-[min(calc(100%_-_3.75rem),24rem)]">
          <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12.5px] text-muted">
            <Link href={botAppHref(s.owner, s.handle)} className="font-medium text-fg hover:underline">
              {bot?.display_name ?? `@${s.handle}`}
            </Link>
            <span>on</span>
            {subject ? (
              <Link href={subject} className="inline-flex items-center gap-1 hover:text-fg">
                {s.subject.kind === "change" ? "Pull request" : "Issue"} <span className="font-mono text-[12px]">{s.subject.repo}#{s.subject.number}</span>
                <ArrowUpRight className="size-3.5" />
              </Link>
            ) : (
              <span>{s.subject.kind === "chat" ? "a chat" : "a test chat"}</span>
            )}
            {s.branch && (
              <span className="hidden min-w-0 items-center gap-1 font-mono text-[11.5px] text-subtle sm:inline-flex" title={s.branch}>
                <GitBranch className="size-3.5 shrink-0" />
                <span className="truncate">{s.branch}</span>
              </span>
            )}
          </p>
          <h1 className="mt-0.5 line-clamp-2 text-[18px] leading-tight font-semibold tracking-[-0.03em] text-pretty" title={subjectTitle(s.subject)}>
            {subjectTitle(s.subject)}
          </h1>
        </div>
        <dl className="flex flex-wrap items-center gap-x-5 gap-y-2 text-[12.5px]">
          <div>
            <dt className="sr-only">State</dt>
            <dd>
              <StateGlyph state={s.display} label={stopping ? "Stopping" : stateWord(s.display, active(turns))} />
            </dd>
          </div>
          <div className="flex items-baseline gap-1.5">
            <dt className="text-subtle">Time</dt>
            <dd>
              <Clock from={from} to={to} running={going} now={now} className="text-fg/85" />
            </dd>
          </div>
          <div className="flex items-baseline gap-1.5">
            <dt className="text-subtle">Cost</dt>
            <dd className={`text-fg/85 ${onKey ? "font-mono tabular-nums" : ""}`} title={`${tokens.toLocaleString()} tokens`}>
              {onKey ? `$${usd.toFixed(2)}` : "on a plan"}
            </dd>
          </div>
          {last && (
            <div>
              <dt className="sr-only">Runs on</dt>
              <dd>
                <RunsOn credential={last.credential} home={last.home} handle={s.handle} org={!bot?.personal} requests={s.requests} />
              </dd>
            </div>
          )}
        </dl>
        {going && writable && (
          <button
            type="button"
            disabled={stopping}
            onClick={() => void stop()}
            className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-line-2 px-3 text-[12.5px] font-medium text-fg/90 transition-colors duration-150 hover:border-danger/50 hover:text-danger disabled:opacity-60"
          >
            <Square className="size-3.5" />
            {stopping ? <Busy on>Stopping…</Busy> : "Stop"}
          </button>
        )}
      </header>

      <Collapse open={!!error}>
        <p role="alert" className="rounded-xl border border-danger/40 px-4 py-2.5 text-[13px] text-danger">
          {error}
        </p>
      </Collapse>

      <div className="grid gap-5 lg:grid-cols-[minmax(0,1fr)_360px]">
        <div className="min-w-0 space-y-5">
          {plan.length > 0 && (
            <div className={`${sheet} px-4 py-3.5 lg:hidden`}>
              <PlanList plan={plan} moving={moving} />
            </div>
          )}
          <ol className="space-y-5">
            {turns.map((t, i) => (
              <TurnBlock key={t.id} turn={t} carried={!!turns[i + 1] && carriesOn(turns[i + 1]) && turns[i + 1].started_at != null} branch={s.branch} steps={stepsOf(s, t.id)} latest={t === last} asked={t === last && asks.length > 0} now={now} handle={s.handle} owner={s.owner} avatar={bot?.avatar} />
            ))}
          </ol>
          {asks.map((r) => {
              const item: InboxItem | null = bot ? { owner: s.owner, bot: asPublic(bot), request: r, subject: s.subject } : null;
              return item ? <InboxCard key={r.id} item={item} now={now} here onAnswered={() => onChanged()} /> : null;
            })}
          <div ref={end} aria-hidden />
          {writable && (
            <div className="pointer-events-none sticky bottom-0 z-10 -mb-6 bg-canvas pt-2 pb-4 before:absolute before:inset-x-0 before:-top-8 before:h-8 before:bg-linear-to-t before:from-canvas before:to-transparent md:pb-6">
              <div className="pointer-events-auto">
              <Composer
                running={going}
                label={`Message @${s.handle}`}
                draft={s.id}
                placeholder={going ? `Message @${s.handle}: it reads it at its next step` : `Ask @${s.handle} to do more here`}
                disabled={!!bot && (bot.estop || bot.state !== "active")}
                onSend={send}
              />
              </div>
            </div>
          )}
          {!s.open && <p className="text-center text-[12.5px] text-subtle">This session ended{s.ended ? ` (${s.ended})` : ""}. Mention @{s.handle} again to start another.</p>}
        </div>

        <aside className="min-w-0">
          <div className="space-y-4 lg:sticky lg:top-4">
            {plan.length > 0 && (
              <div className={`${sheet} hidden px-4 py-3.5 lg:block`}>
                <PlanList plan={plan} moving={moving} />
                {going && planProgress(plan).current !== null && <div aria-hidden className="mt-3 h-px overflow-hidden bg-line"><div className="h-full bg-accent/70 transition-[width] duration-500 ease-out" style={{ width: `${(planProgress(plan).done / Math.max(1, planProgress(plan).total)) * 100}%` }} /></div>}
              </div>
            )}
            <div className={`${sheet} overflow-hidden`}>
              <div role="tablist" aria-label="What it did" className="flex border-b border-line px-1.5">
                {(
                  [
                    ["changes", "Changes", FileDiff, files.length],
                    ["terminal", "Terminal", SquareTerminal, outputs.length],
                    ["checks", "Checks", ListChecks, checks.length],
                  ] as const
                ).map(([k, label, Icon, n]) => (
                  <button
                    key={k}
                    type="button"
                    role="tab"
                    aria-selected={panel === k}
                    onClick={() => setPanel(k)}
                    className={`relative inline-flex h-9 items-center gap-1.5 px-2.5 text-[12.5px] transition-colors duration-150 ${panel === k ? "text-fg" : "text-muted hover:text-fg"}`}
                  >
                    <Icon className="size-3.5" />
                    {label}
                    {n > 0 && <span className="font-mono text-[10.5px] text-subtle tabular-nums">{n}</span>}
                    <span aria-hidden className={`absolute inset-x-2 -bottom-px h-px bg-fg transition-opacity duration-150 ${panel === k ? "opacity-100" : "opacity-0"}`} />
                  </button>
                ))}
              </div>
              <div role="tabpanel" className="max-h-[60vh] overflow-y-auto">
                {panel === "changes" ? (
                  <Changes files={files} subject={subject} kind={s.subject.kind} />
                ) : panel === "terminal" ? (
                  <Terminal steps={outputs} />
                ) : (
                  <Checks steps={checks} />
                )}
              </div>
            </div>
          </div>
        </aside>
      </div>
    </div>
  );
}

const active = (turns: Turn[]) => activeTurn(turns) ?? turns.at(-1) ?? null;

function TurnBlock({ turn: t, carried, branch, steps, latest, asked, now, handle, owner, avatar }: { turn: Turn; carried: boolean; branch: string | null; steps: LiveStep[]; latest: boolean; asked: boolean; now: number; handle: string; owner: string; avatar?: BotRow["avatar"] }) {
  const going = GOING.has(t.state);
  // A plan's limit isn't the bot failing: it carries on by itself after the reset, so it's said still, not in red.
  const limited = t.state === "failed" && (t.reason === "plan_limit" || t.reason === "pool_limited");
  const failed = t.state === "failed" && !limited;
  const entries = useMemo(() => foldSteps(steps), [steps]);
  // The latest turn's log is open; an older one folds once a newer turn starts, unless the reader opened it.
  const [opened, setOpen] = useState<boolean | null>(null);
  const open = opened ?? latest;
  const [all, setAll] = useState(false);
  const hidden = all ? 0 : Math.max(0, entries.length - RECENT);
  return (
    <li className="space-y-3">
      <div className="flex items-start gap-3">
        <span className="mt-0.5 grid size-6 shrink-0 place-items-center rounded-full border border-line-2 font-mono text-[10.5px] text-subtle">{t.seq}</span>
        <div className="min-w-0 flex-1">
          <p className={`text-[12px] text-subtle ${carriesOn(t) ? "mt-[3px]" : ""}`}>
            {originLine(t)} ·{" "}
            <time dateTime={new Date(t.created_at * 1000).toISOString()} title={formatDateTime(t.created_at)}>
              {ago(t.created_at, now)}
            </time>
          </p>
          {/* roll's own words to the bot when it carries on aren't a person's message: the line above says it. */}
          {!carriesOn(t) && (
            <div className="mt-1 rounded-xl border border-line bg-fg/[0.03] px-3.5 py-2.5 text-[13.5px] leading-relaxed">
              <Markdown source={t.message} />
            </div>
          )}
        </div>
      </div>
      <div className="flex gap-3">
        <span className="mt-0.5 shrink-0">
          <BotAvatar owner={owner} handle={handle} avatar={avatar} size={24} state={t.state === "waiting" ? "needs_you" : going ? (steps.at(-1)?.status === "running" ? "working" : "thinking") : undefined} activity={going ? (activityOf(steps.at(-1)) ?? (t.state === "running" && t.reply ? "writing" : null)) : null} />
        </span>
        <div className="min-w-0 flex-1 space-y-2">
          {entries.length > 0 && !latest && (
            <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} className="inline-flex items-center gap-1 text-[12.5px] text-muted hover:text-fg pointer-coarse:min-h-9">
              <ChevronRight className={`size-3.5 transition-transform duration-200 ${open ? "rotate-90" : ""}`} />
              {foldLine(t, steps.length)}
            </button>
          )}
          {latest && !going && entries.length > 0 && (
            <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} className="inline-flex items-center gap-1 text-[12.5px] text-muted hover:text-fg pointer-coarse:min-h-9">
              <ChevronRight className={`size-3.5 transition-transform duration-200 ${open ? "rotate-90" : ""}`} />
              {foldLine(t, steps.length)}
            </button>
          )}
          <Collapse open={going || open}>
            {entries.length > 0 && (
              <ol aria-label="Work log" className="border-l border-line pl-3">
                {hidden > 0 && (
                  <li>
                    <button type="button" onClick={() => setAll(true)} className="py-1 text-[12.5px] text-muted hover:text-fg pointer-coarse:min-h-9">
                      Show {hidden} earlier {hidden === 1 ? "step" : "steps"}
                    </button>
                  </li>
                )}
                {/* One flat list, so a message moving from "on its way" to where it was read keeps its row. */}
                {withSteers(entries, hidden, t.steers).map((x) =>
                  x.kind === "steer" ? <Steer key={`s${x.steer.at}:${x.steer.text}`} steer={x.steer} read={x.read || !going} /> : <Entry key={x.kind === "group" ? `g${x.id}` : x.step.id} entry={x} />,
                )}
              </ol>
            )}
          </Collapse>
          {entries.length === 0 && t.steers.map((m) => <Steer key={`s${m.at}:${m.text}`} steer={m} read={!going} />)}
          {t.reply &&
            // A stop's report is the line below; it isn't said twice.
            !(t.state === "stopped" && t.reply.trim() === t.reason_text?.trim()) &&
            (t.state === "running" ? (
              <p className="caret text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg/90">{t.reply}</p>
            ) : (
              <div className="text-[13.5px] leading-relaxed">
                <Markdown source={t.reply} />
              </div>
            ))}
          {/* Waiting on someone isn't work: it says so, still (the question's card below says it when it's there). */}
          {t.state === "waiting" ? (
            !asked && <p className="text-[13px] text-muted">Waiting for an answer</p>
          ) : (
            going &&
            !t.reply && (
              <p className="text-[13px]">
                <Busy on>{t.state === "queued" ? "Queued…" : t.state === "stopping" ? "Stopping…" : steps.length ? "Working…" : "Thinking…"}</Busy>
              </p>
            )
          )}
          {(t.state === "held" || t.state === "refused" || t.state === "failed") && (
            <p role="status" className={`text-[12.5px] leading-relaxed ${failed ? "text-danger" : "text-muted"}`}>
              <span className={`font-medium ${failed ? "" : "text-fg/85"}`}>{t.state === "held" ? "On hold." : t.state === "refused" ? "Didn't run." : limited ? "Paused at the limit." : "Failed."}</span>{" "}
              <TurnWhy turn={t} owner={owner} handle={handle} carried={carried} />
            </p>
          )}
          {!going && t.state === "done" && t.reason && t.reason_text && <Markdown source={t.reason_text} className="!text-[12.5px] !text-muted" />}
          {!going && t.state === "stopped" && (
            <p role="status" className="text-[12.5px] leading-relaxed text-muted">
              {t.reason_text ? <TurnWhy turn={t} owner={owner} handle={handle} /> : <span className="font-medium text-fg/85">Stopped.</span>} {latest ? keptAfter(keptLine(steps, branch), t.reason_text) : null}
            </p>
          )}
        </div>
      </div>
    </li>
  );
}

/** What it kept, without what the stop's own words already said ("Nothing was pushed."). */
function keptAfter(kept: string, said: string | null): string {
  if (!said || !/pushed/i.test(said)) return kept;
  return kept.replace(/^It hadn't pushed: t/, "T").replace(/^It hadn't changed anything\.$/, "");
}

const startOf = (e: LogEntry) => (e.kind === "group" ? e.steps[0].started_at : e.step.started_at);

type Steered = { kind: "steer"; steer: Turn["steers"][number]; read: boolean };

/**
 * The log's shown entries with what was said while it worked, each where it was said: before the
 * first entry that began after it (read there), or at the end while it waits for the next step.
 */
function withSteers(entries: LogEntry[], hidden: number, steers: Turn["steers"]): (LogEntry | Steered)[] {
  const out: (LogEntry | Steered)[] = [];
  const left = [...steers].sort((a, b) => a.at - b.at);
  entries.forEach((e, i) => {
    while (left.length && left[0].at < startOf(e)) {
      const m = left.shift()!;
      if (i >= hidden) out.push({ kind: "steer", steer: m, read: true });
    }
    if (i >= hidden) out.push(e);
  });
  for (const m of left) out.push({ kind: "steer", steer: m, read: false });
  return out;
}

/**
 * A message said while it worked, where it was said in the work log: until its next step it's on
 * its way ("reads it at its next step"); after, it's what steered the steps below it.
 */
function Steer({ steer: m, read }: { steer: Turn["steers"][number]; read: boolean }) {
  return (
    <li className="bot-arrive my-1.5 -ml-3 border-l border-accent/60 py-0.5 pl-3">
      <p className="text-[11.5px] text-subtle">
        {m.by ? `@${m.by}` : "A message"} · {read ? "steered it here" : <Busy on>it reads this at its next step</Busy>}
      </p>
      <p className="mt-0.5 text-[13px] leading-relaxed whitespace-pre-wrap text-fg/90">{m.text}</p>
    </li>
  );
}

/** One entry of the work log: a group that opens to its steps (open while live), or a step that opens to its raw output. */
function Entry({ entry: e }: { entry: LogEntry }) {
  const [open, setOpen] = useState(false);
  if (e.kind === "group") {
    const shown = e.running || open;
    return (
      <li className="bot-arrive">
        <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={shown} className="flex w-full min-w-0 items-center gap-2.5 py-[5px] text-left text-[13px]">
          <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-200 ${shown ? "rotate-90" : ""}`} />
          <span className={e.running ? "shimmer" : "text-fg/80"}>{e.text}</span>
          {e.failed && <span className="text-[12px] text-danger">· one failed</span>}
        </button>
        <Collapse open={shown}>
          <ol className="ml-[7px] border-l border-line pl-3">
            {(e.running ? e.steps.slice(-3) : e.steps).map((x) => (
              <StepRow key={x.id} step={x} />
            ))}
          </ol>
        </Collapse>
      </li>
    );
  }
  const x = e.step;
  if (!x.output && !x.lines) return <StepRow step={x} />;
  return (
    <li className="bot-arrive">
      <button type="button" onClick={() => setOpen(!open)} aria-expanded={open} aria-label={`${open ? "Hide" : "Show"} the output of ${x.arg}`} className="group/out -ml-4 flex w-[calc(100%+1rem)] min-w-0 items-center gap-0.5 text-left">
        <ChevronRight className={`size-3.5 shrink-0 text-subtle opacity-60 transition-[rotate,opacity] duration-200 group-hover/out:opacity-100 ${open ? "rotate-90" : ""}`} />
        <ol className="min-w-0 flex-1">
          <StepRow step={x} />
        </ol>
        {x.lines && (
          <span className="ml-2 shrink-0 font-mono text-[11.5px]">
            <span className="text-ok">+{x.lines.added}</span> <span className="text-danger">−{x.lines.removed}</span>
          </span>
        )}
      </button>
      <Collapse open={open && !!x.output}>
        <pre className="scroll-fade-x mt-1 mb-2 max-h-72 overflow-auto rounded-lg border border-line bg-bg/60 px-3 py-2 font-mono text-[11.5px] leading-relaxed whitespace-pre text-fg/80">{x.output}</pre>
      </Collapse>
    </li>
  );
}

function Changes({ files, subject, kind }: { files: ReturnType<typeof changedFiles>; subject: string | null; kind: string }) {
  if (!files.length) return <p className="px-4 py-6 text-center text-[12.5px] text-muted">Nothing changed yet.</p>;
  return (
    <div>
      <ul className="divide-y divide-line">
        {files.map((f) => (
          <li key={f.path} className="flex items-center gap-2 px-4 py-2 text-[12.5px]">
            <FileDiff className="size-3.5 shrink-0 text-subtle" />
            <span className="min-w-0 flex-1 truncate font-mono text-[12px]" title={f.path}>
              {f.path}
            </span>
            {f.known && (
              <span className="shrink-0 font-mono text-[11.5px]">
                <span className="text-ok">+{f.added}</span> <span className="text-danger">−{f.removed}</span>
              </span>
            )}
          </li>
        ))}
      </ul>
      {subject && kind === "change" && (
        <Link href={`${subject}/files`} className="flex items-center justify-between border-t border-line px-4 py-2.5 text-[12.5px] text-muted hover:text-fg">
          The pull request&apos;s files
          <ArrowUpRight className="size-3.5" />
        </Link>
      )}
    </div>
  );
}

function Terminal({ steps }: { steps: LiveStep[] }) {
  const end = useRef<HTMLDivElement>(null);
  useEffect(() => end.current?.scrollIntoView({ block: "nearest" }), [steps.length]);
  if (!steps.length) return <p className="px-4 py-6 text-center text-[12.5px] text-muted">No commands yet.</p>;
  return (
    <div className="bg-bg/50 px-3 py-2.5 font-mono text-[11.5px] leading-relaxed">
      {steps.map((x) => (
        <pre key={x.id} className={`border-b border-line/60 py-2 whitespace-pre-wrap last:border-0 ${x.status === "failed" ? "text-danger/90" : "text-fg/80"}`}>
          {x.output}
        </pre>
      ))}
      <div ref={end} />
    </div>
  );
}

function Checks({ steps }: { steps: LiveStep[] }) {
  if (!steps.length) return <p className="px-4 py-6 text-center text-[12.5px] text-muted">It hasn&apos;t run tests yet.</p>;
  return (
    <ul className="divide-y divide-line">
      {steps.map((x) => (
        <li key={x.id} className="flex items-center gap-2.5 px-4 py-2.5 text-[12.5px]">
          {x.status === "running" ? (
            <span aria-hidden className="pulse-dot size-2 shrink-0 rounded-full bg-accent" />
          ) : x.status === "failed" ? (
            <CircleX className="size-3.5 shrink-0 text-danger" />
          ) : (
            <CircleCheck className="size-3.5 shrink-0 text-ok" />
          )}
          <span className="min-w-0 flex-1 truncate font-mono text-[12px]">{x.arg}</span>
          <span className={`shrink-0 ${x.status === "failed" ? "text-danger" : "text-subtle"}`}>{x.status === "running" ? <Busy on>running</Busy> : x.result}</span>
        </li>
      ))}
      {steps.some((x) => x.status === "failed") && (
        <li className="px-4 py-2.5">
          <Tag tone="danger">A run failed</Tag>
        </li>
      )}
    </ul>
  );
}
