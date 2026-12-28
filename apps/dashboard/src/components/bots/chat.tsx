import { ArrowUp, CalendarClock, ChevronRight, CircleAlert, Eye, LoaderCircle, Square, X } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Link } from "@/components/link";
import { useDraft } from "@/lib/drafts";
import { saidFrom, type Here } from "@/lib/here";
import { Markdown } from "@/components/code/markdown";
import { CopyButton, useCopy } from "@/components/ui";
import { useReducedMotion, type MarkState } from "@roll/brand";
import { useMarkActions, useMarkBusy } from "@/components/mark-state";
import type { Avatar, BotRequest, Chat, LiveStep, PlanItem, Turn } from "@/lib/bots-api";
import { activeTurn, cardWhat, carriesOn, carryOnLine, hitLimit, isNote, parkedCards, stepsOf, turnGoing, workedLine } from "@/lib/bot-state";
import { foldSteps, type LogEntry } from "@/lib/bot-worklog";
import { Collapse } from "@/components/agents/animated-height";
import { activityOf } from "@/lib/bot-activity";
import { manageOutcome, turnStart } from "@/lib/bot-together";
import { BotAvatar } from "./bot-avatar";
import { AgentsRan, AgentsStrip, AnswersBack, Exchanges, FromBot, ProgressCard, Receipts } from "./chat-together";
import { useFollowEnd } from "./follow";
import { answerText, confirmedAnswer, DenialNote, RequestChoices, RequestWords, RequestWordsBox, sandboxOutcome, useAnswer } from "./request-answer";
import { Busy, PlanList, StepRow, TurnWhy } from "./session-parts";
import { Clock } from "./clock";
import { AskWords, isPlatformAsk, PlatformCard } from "./platform-card";
import { ConfirmCard, ConnectCard, PlaceCard, ProfileSecretCard } from "./space-cards";
import { GithubImportCard, ImportOutcome } from "./github-cards";
import { OrgCard, OrgOutcome } from "./org-card";
import { askLine, askOutcome, askText } from "@/lib/bot-platform";

/**
 * The viewer's one conversation with a bot (docs/code/bots.md §10.2), as a messenger shows it: what
 * they said on the right, the bot's work as it happens (its last steps, shimmering while they run)
 * and its answer streaming in with a caret on the left, roll's own lines (a routine's ask, a
 * carry-on, where they started fresh, a new day) quiet in the middle, and what the bot asks as a
 * card where it asks it. Each kind of line is one component (`LINES`): a new one is one more entry.
 * The mark thinks while it works and plays success when the answer is in (AGENTS.md).
 */

export type ChatLine =
  | { kind: "day"; key: string; at: number }
  | { kind: "fresh"; key: string; at: number }
  | { kind: "turn"; key: string; turn: Turn }
  | { kind: "ask"; key: string; request: BotRequest };

/**
 * The transcript's lines from a chat: its turns in order, a day line where the day changes, a
 * "started fresh" line after the turn each marker follows, and open cards at the end. The
 * question the composer answers is already part of the bot's message.
 */
export function chatLines(c: Pick<Chat, "turns" | "requests" | "fresh">, question?: BotRequest | null): ChatLine[] {
  const out: ChatLine[] = [];
  const marks = [...c.fresh].sort((a, b) => a.after - b.after);
  let m = 0;
  let day = "";
  const first = c.turns[0]?.seq ?? Infinity;
  // A marker from before the page shown belongs to an older page.
  while (m < marks.length && marks[m].after < first - 1) m++;
  for (const t of c.turns) {
    while (m < marks.length && marks[m].after < t.seq) {
      out.push({ kind: "fresh", key: `fresh:${marks[m].after}`, at: marks[m].at });
      m++;
    }
    const d = new Date(t.created_at * 1000).toDateString();
    if (d !== day) {
      out.push({ kind: "day", key: `day:${d}`, at: t.created_at });
      day = d;
    }
    out.push({ kind: "turn", key: t.id, turn: t });
  }
  for (; m < marks.length; m++) out.push({ kind: "fresh", key: `fresh:${marks[m].after}`, at: marks[m].at });
  for (const r of c.requests) if (r.state === "open" && r.id !== question?.id) out.push({ kind: "ask", key: r.id, request: r });
  return out;
}

export interface ChatContext {
  owner: string;
  handle: string;
  avatar?: Avatar;
  chat: Pick<Chat, "turns" | "requests" | "logs" | "live">;
  /** The plan of the turn under way (`turn`), shown on its side while it works. */
  plan: { turn: string | null; items: PlanItem[] };
  /** What a routine's turn says it is ("Every weekday at 9:00"), by its message. */
  routine: (message: string) => string | null;
  /** Where a manager's goal (by its issue's number) and the issues roll's lines name go; null where it isn't known. */
  goalHref?: (n: number) => string | null;
  issueHref?: (n: number, goal: number | null) => string | null;
  /** The turn a link landed on: it shows a faint wash as it scrolls into view. */
  landed?: string | null;
  question?: BotRequest | null;
  onAnswered?: (saved: BotRequest) => void;
  onChanged?: () => void;
}

const LINES: { [K in ChatLine["kind"]]: (p: { line: Extract<ChatLine, { kind: K }>; ctx: ChatContext }) => ReactNode } = {
  day: ({ line }) => <Quiet>{dayWord(line.at)}</Quiet>,
  fresh: ({ line }) => (
    <div role="separator" aria-label="Started fresh" className="flex items-center gap-3 py-1 text-[11.5px] text-subtle">
      <span className="h-px flex-1 bg-line" />
      <span>Started fresh · {timeWord(line.at)}</span>
      <span className="h-px flex-1 bg-line" />
    </div>
  ),
  turn: ({ line, ctx }) => <TurnLines turn={line.turn} ctx={ctx} />,
  ask: ({ line, ctx }) => <ChatAsk request={line.request} ctx={ctx} />,
};

export function ChatTranscript({ ctx, fresh, empty, start }: { ctx: ChatContext; fresh: Chat["fresh"]; empty: ReactNode; start: ReactNode }) {
  const s = ctx.chat;
  const t = activeTurn(s.turns);
  const going = !!t && turnGoing(t);
  useMarkBusy(going);
  useSuccessWhenDone(going);
  const end = useRef<HTMLDivElement>(null);
  const last = s.turns.at(-1);
  const asks = s.requests.filter((r) => r.state === "open");
  // The newest in view while the reader is at the end; scrolled up to read, it leaves them be.
  useFollowEnd(end, `${last?.id}:${last?.state}:${last?.reply?.length ?? 0}:${last ? stepsOf(s, last.id).length : 0}:${asks.map((r) => r.id).join()}:${fresh.length}`, true, ctx.landed);
  if (!s.turns.length && !fresh.length && !asks.length)
    return (
      <>
        {empty}
        <div ref={end} />
      </>
    );
  const lines = chatLines({ turns: s.turns, requests: s.requests, fresh }, ctx.question);
  return (
    <>
      {start}
      <ol className="bot-transcript space-y-6">
        {lines.map((l) => {
          const Line = LINES[l.kind] as (p: { line: ChatLine; ctx: ChatContext }) => ReactNode;
          const turn = l.kind === "turn" ? l.turn.id : undefined;
          return (
            <li key={l.key} id={l.kind === "ask" ? `request-${l.request.id}` : undefined} data-turn={turn} className={turn && turn === ctx.landed ? "bot-landed -mx-2 rounded-xl px-2 py-1" : undefined}>
              <Line line={l} ctx={ctx} />
            </li>
          );
        })}
      </ol>
      <div ref={end} />
    </>
  );
}

/** roll's own line in the middle of the conversation. */
function Quiet({ children, icon }: { children: ReactNode; icon?: ReactNode }) {
  return <p className="bot-arrive flex items-center justify-center gap-1.5 text-center text-[11.5px] text-subtle">{icon}{children}</p>;
}

const sameDay = (a: Date, b: Date) => a.toDateString() === b.toDateString();
function dayWord(at: number): string {
  const d = new Date(at * 1000);
  const now = new Date();
  if (sameDay(d, now)) return "Today";
  if (sameDay(d, new Date(now.getTime() - 86_400_000))) return "Yesterday";
  return d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short", ...(d.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }) });
}
const timeWord = (at: number) => {
  const d = new Date(at * 1000);
  const t = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return sameDay(d, new Date()) ? t : `${d.toLocaleDateString(undefined, { day: "numeric", month: "short" })}, ${t}`;
};

/** The person's words, and under them the page they were on when they wrote them. */
function Mine({ children }: { children: string }) {
  const { text, from } = saidFrom(children);
  return (
    <div className="bot-arrive flex flex-col items-end" role="group" aria-label="You said">
      <p className="max-w-[85%] rounded-2xl rounded-br-md bg-fg/[0.07] px-3.5 py-2 text-[14px] leading-relaxed wrap-anywhere whitespace-pre-wrap text-fg">{text}</p>
      {from && (
        <Link href={from.href} title={from.what} className="mt-1 max-w-[85%] truncate rounded px-1 text-[11.5px] text-subtle outline-none transition-colors hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60">
          on {from.name}
        </Link>
      )}
    </div>
  );
}

/**
 * One turn: what started it (the person's words, a routine, a carry-on, another bot's message, the
 * answers coming back), what was said while it ran, and the bot's side. roll's line about a
 * manager's goal is the whole turn.
 */
function TurnLines({ turn: t, ctx }: { turn: Turn; ctx: ChatContext }) {
  const first = t.message.split("\n").find((l) => l.trim())?.trim() ?? "";
  const start = carriesOn(t) ? ({ kind: "carry_on" } as const) : turnStart(t);
  const requests = ctx.chat.requests.filter((r) => r.turn === t.id);
  const replies = requests.filter((r) => r.kind === "question" && r.state === "answered" && r.answer);
  const asked = requests.some((r) => r.state === "open");
  if (start.kind === "progress") return <ProgressCard message={t.reply?.trim() || t.message} at={t.ended_at ?? t.created_at} goalHref={ctx.goalHref ?? (() => null)} issueHref={ctx.issueHref ?? (() => null)} />;
  return (
    <div className="space-y-3">
      {start.kind === "carry_on" ? (
        <Quiet>{carryOnLine(t)}</Quiet>
      ) : start.kind === "routine" ? (
        <Quiet icon={<CalendarClock aria-hidden className="size-3.5 shrink-0" />}>
          <span>
            {ctx.routine(t.message) ?? "A routine"} · <span className="text-muted">{first.length > 90 ? `${first.slice(0, 90)}…` : first}</span>
          </span>
        </Quiet>
      ) : start.kind === "exchange" ? (
        <FromBot owner={ctx.owner} from={start.from} message={t.message} />
      ) : start.kind === "answers" ? (
        <AnswersBack owner={ctx.owner} from={start.from} />
      ) : (
        <Mine>{t.message}</Mine>
      )}
      {/* What was said while it worked: it read each between steps. */}
      {t.steers.map((m, i) => (
        <Mine key={i}>{m.text}</Mine>
      ))}
      {replies
        .filter((r) => r.thread_request)
        .map((r) => (
          <div key={r.id} className="space-y-3">
            <div className="flex items-start gap-3 text-[13.5px] leading-relaxed">
              <span className="mt-0.5 shrink-0">
                <BotAvatar owner={ctx.owner} handle={ctx.handle} avatar={ctx.avatar} size={24} />
              </span>
              <Markdown source={r.body || r.title} className="min-w-0 text-fg/90" />
            </div>
            <Mine>{answerText(r)}</Mine>
          </div>
        ))}
      <BotTurn turn={t} ctx={ctx} steps={stepsOf(ctx.chat, t.id)} plan={ctx.plan.turn === t.id ? ctx.plan.items : []} asked={asked} answered={replies.length > 0} />
      {/* A report's answer normally appears as the next turn. Keep it here until that turn arrives. */}
      {replies
        .filter((r) => r.answer?.turn !== undefined && !ctx.chat.turns.some((turn) => turn.id === r.answer?.turn))
        .map((r) => (
          <div key={r.id} className="space-y-1">
            <Mine>{answerText(r)}</Mine>
            {r.answer?.turn === null ? <Unsent request={r} handle={ctx.handle} /> : <Quiet>Queued</Quiet>}
          </div>
        ))}
      {/* A yes or a no to its change to bots: no turn follows, so the line is the record. */}
      {requests.map(manageOutcome).map((line, i) => line && <Quiet key={i}>{line}</Quiet>)}
      {/* A platform call it asked about: the line, and how it was answered. */}
      {requests.map((r) => {
        const said = isPlatformAsk(r) ? askOutcome(r) : null;
        return (
          said &&
          isPlatformAsk(r) && (
            <div key={r.id} role="status" className="bot-arrive ml-9 space-y-0.5 border-l-2 border-line-2 pl-3 text-[13px]">
              <AskWords line={askLine(r)} className="text-muted" />
              <p className="pl-[22px] text-[12px] text-subtle">{said}</p>
            </div>
          )
        );
      })}
      {requests.map((r) => r.github && <ImportOutcome key={r.id} request={{ ...r, github: r.github }} />)}
      {requests.map((r) => r.org && <OrgOutcome key={r.id} request={{ ...r, org: r.org }} handle={ctx.handle} />)}
      {requests.map((r) => {
        const outcome = sandboxOutcome(r);
        return outcome && (
          <div key={r.id} role="status" className="ml-9 border-l-2 border-line-2 pl-3 text-[13px] wrap-anywhere">
            <p className="font-medium">{r.title.replace(/\?$/, "")}</p>
            <p className={r.answer?.sandbox?.error ? "text-danger" : "text-muted"}>{outcome}</p>
          </div>
        );
      })}
    </div>
  );
}

function Unsent({ request, handle }: { request: BotRequest; handle: string }) {
  const { copied, copy } = useCopy();
  return (
    <div className="flex items-center justify-end gap-1 text-[12px] text-muted">
      This reply didn’t reach @{handle}.
      <CopyButton id={request.id} label="Copy reply" text={answerText(request)} copied={copied} onCopy={copy} />
    </div>
  );
}

/**
 * A current question takes words from the message box. Other cards have their own input. A
 * question its turn's reply already says (a report that asks) is said once: the card keeps only
 * its title and what answers it.
 */
function ChatAsk({ request: r, ctx, reply = ctx.chat.turns.find((t) => t.id === r.turn)?.reply }: { request: BotRequest; ctx: ChatContext; reply?: string | null }) {
  const { owner, handle, onChanged, onAnswered } = ctx;
  const x = useAnswer(r, owner, (_, saved) => (onAnswered ? onAnswered(saved) : onChanged?.()), onChanged);
  const said = r.kind === "question" && !!reply?.trim() && (r.body.trim() || r.title) === reply.trim();
  if (ctx.question?.id === r.id) {
    // A report already says the question. Only show words and choices still missing.
    if (said && !r.options.length) return null;
    return (
      <div role="group" aria-label={`@${handle} asks`} className="space-y-2 text-[13.5px] leading-relaxed">
        {!said && <Markdown source={r.body.trim() || r.title} className="text-fg/90" />}
        {r.options.length > 0 && <RequestChoices answering={x} size="inline" />}
        {x.error && <p role="alert" className="text-[12px] text-danger">{x.error}</p>}
      </div>
    );
  }
  if (isPlatformAsk(r)) return <PlatformCard request={r} handle={handle} answering={x} />;
  if (r.profile_confirm) return <ConfirmCard request={r} handle={handle} answering={x} />;
  if (r.place) return <PlaceCard request={r} handle={handle} answering={x} />;
  // A GitHub import; anything else GitHub sends that this dashboard doesn't know is the generic card below.
  if (r.github?.action === "import") return <GithubImportCard request={{ ...r, github: r.github }} handle={handle} answering={x} />;
  if (r.profile_connect) return <ConnectCard request={{ ...r, profile_connect: r.profile_connect }} handle={handle} answering={x} />;
  if (r.org) return <OrgCard request={{ ...r, org: r.org }} handle={handle} owner={owner} onAnswered={(saved) => (onAnswered ? onAnswered(saved) : onChanged?.())} />;
  if (r.profile_secret) return <ProfileSecretCard request={{ ...r, profile_secret: r.profile_secret }} handle={handle} owner={owner} answering={x} onSaved={(saved) => (onAnswered ? onAnswered(saved) : onChanged?.())} />;
  return (
    <div role="group" aria-label={`@${handle} asks`} className="bot-arrive ml-9 rounded-xl border border-line bg-fg/[0.02] px-3.5 py-3">
      <RequestWords request={said ? { ...r, body: "" } : r} handle={handle} owner={owner} size="inline" />
      {r.options.length > 0 && (
        <div className="mt-3">
          <RequestChoices answering={x} size="inline" />
          <DenialNote request={r} />
        </div>
      )}
      <RequestWordsBox answering={x} handle={handle} className="mt-2.5" />
    </div>
  );
}

function BotTurn({ turn: t, ctx, steps, plan, asked, answered }: { turn: Turn; ctx: ChatContext; steps: LiveStep[]; plan: PlanItem[]; asked: boolean; answered: boolean }) {
  const { owner, handle, avatar } = ctx;
  const going = turnGoing(t);
  // The agents it started: live while it runs, what the turn kept after.
  const agents = going && ctx.plan.turn === t.id ? (ctx.chat.live?.agents ?? []) : [];
  const ran = going ? [] : (t.agents ?? []).map((a) => a.thread);
  const watching = agents.some((a) => a.state === "running");
  // A stop's report is its line below; it isn't said twice.
  const reply = t.state === "stopped" && t.reply?.trim() === t.reason_text?.trim() ? null : (t.reply ?? null);
  // The caret blinks only while words are arriving, and never once the turn is over.
  const arriving = useArriving(going ? reply : null);
  const step = going ? (steps.findLast((s) => s.status === "running" && !isNote(s)) ?? null) : null;
  // What it waits on: its clock stops where that came in.
  const open = ctx.chat.requests.findLast((r) => r.turn === t.id && r.state === "open");
  // A chat's turns run in order: this one waits for the one on hold, which says why.
  const behind = t.state === "queued" && ctx.chat.turns.some((x) => x.state === "held" && x.seq < t.seq);
  // Steps it parked on a yes (§5.14): each card, linked below in the chat; a yes wakes it.
  const parked = parkedCards(t, ctx.chat.requests);
  return (
    <div className="flex gap-3">
      <span className="mt-0.5 shrink-0">
        <BotAvatar owner={owner} handle={handle} avatar={avatar} size={24} state={t.state === "waiting" && going ? "needs_you" : going ? (step ? "working" : "thinking") : undefined} activity={going ? (activityOf(step) ?? (watching ? "running" : arriving ? "writing" : null)) : null} />
      </span>
      <div className="min-w-0 flex-1 space-y-2">
        {!going && <WorkedFor turn={t} steps={steps} ran={ran} />}
        {going && plan.length > 0 && (
          <div className="rounded-xl border border-line bg-fg/[0.02] px-3 py-2.5">
            <PlanList plan={plan} moving={t.state === "running"} />
          </div>
        )}
        {going && <LiveLog steps={steps} />}
        <AgentsStrip agents={agents} />
        <Exchanges list={t.exchanges ?? []} />
        {reply && (
          <div className={`text-[13.5px] leading-relaxed ${going ? "" : "bot-settle"}`}>
            {/* The caret ends the last line it's writing, not a line of its own (`caret-tail`). */}
            <Markdown source={reply} className={`text-fg/90 ${arriving ? "caret-tail" : ""}`} />
          </div>
        )}
        {parked.length > 0 && (
          <p className="text-[13px] leading-relaxed text-muted">
            Waits on your yes:{" "}
            {parked.map((r, i) => (
              <span key={r.id}>
                {i > 0 && ", "}
                <a href={`#request-${r.id}`} className="text-accent hover:underline">
                  {isPlatformAsk(r) ? askText(askLine(r)) : cardWhat(r.title)}
                </a>
              </span>
            ))}
            . @{handle} finishes once you answer.
          </p>
        )}
        {ctx.question?.turn === t.id && <ChatAsk key={ctx.question.id} request={ctx.question} ctx={ctx} reply={reply} />}
        {going && (t.state === "waiting" ? !answered && <WaitingLine turn={t} asks={open ?? null} /> : !asked && (behind ? <p className="text-[13px] leading-relaxed text-muted">Starts after the message on hold above.</p> : <LiveLine turn={t} step={step} writing={arriving} />))}
        <Receipts owner={owner} handle={handle} actions={t.actions ?? []} onChanged={ctx.onChanged} />
        {t.state === "waiting" && going && answered && <p className="text-[13px] text-muted">Resuming…</p>}
        {t.state === "failed" &&
          (hitLimit(t) ? (
            <p className="text-[13px] leading-relaxed text-muted">{t.reason_text ? <TurnWhy turn={t} owner={owner} handle={handle} /> : "It failed."}</p>
          ) : (
            <p className="flex items-start gap-2 text-[13px] leading-relaxed text-muted">
              <CircleAlert aria-hidden className="mt-[3px] size-3.5 shrink-0 text-danger" />
              <span className="min-w-0">{t.reason_text ? <TurnWhy turn={t} owner={owner} handle={handle} /> : "It failed."}</span>
            </p>
          ))}
        {t.state === "refused" && <p className="text-[13px] leading-relaxed text-muted">{t.reason_text || t.reason ? <TurnWhy turn={t} owner={owner} handle={handle} /> : "It didn't run."}</p>}
        {t.state === "stopped" &&
          (t.reason_text ? (
            <p className="text-[13px] leading-relaxed text-muted">
              <TurnWhy turn={t} owner={owner} handle={handle} />
            </p>
          ) : (
            !reply && <p className="text-[13px] text-muted">Stopped.</p>
          ))}
        {t.state === "held" && (
          <p className="text-[13px] leading-relaxed text-muted">
            <span className="text-fg/80">On hold. </span>
            <TurnWhy turn={t} owner={owner} handle={handle} />
          </p>
        )}
      </div>
    </div>
  );
}

/**
 * While a turn runs, its work log grows as T3 Code's does (`components/chat/WorkLog.tsx`): each step
 * a row as it starts, shimmering while it runs and settling when it's done, what it thought and
 * said between steps as quiet notes, the latest few in view and the rest behind "N earlier". When
 * the turn ends it folds into "Worked for" (`WorkedFor`).
 */
function LiveLog({ steps }: { steps: LiveStep[] }) {
  const [all, setAll] = useState(false);
  const entries = foldSteps(steps);
  if (!entries.length) return null;
  const hidden = all ? 0 : Math.max(0, entries.length - LIVE_ROWS);
  return (
    <div>
      {hidden > 0 && (
        <button type="button" onClick={() => setAll(true)} className="-ml-1 mb-0.5 flex items-center gap-1 rounded-md px-1 text-[12.5px] text-subtle transition-colors duration-150 hover:text-fg">
          <ChevronRight aria-hidden className="size-3.5" strokeWidth={1.5} />
          {hidden} earlier
        </button>
      )}
      <ul aria-label="What it's doing" className="border-l border-line pl-3">
        {entries.slice(hidden).map((e) => (e.kind === "step" ? <StepRow key={e.step.id} step={e.step} /> : <StepGroup key={e.id} entry={e} />))}
      </ul>
    </div>
  );
}
/** The rows a running turn's work log shows before "N earlier". */
const LIVE_ROWS = 6;

/**
 * Under the work log, T3's one live line: what it's doing in a word (working on a step, else
 * thinking or writing), calm and shimmering, and how long it has worked, counting.
 */
function LiveLine({ turn: t, step, writing }: { turn: Turn; step: LiveStep | null; writing: boolean }) {
  const reduced = useReducedMotion();
  const words = t.state === "queued" ? "Queued" : t.state === "dispatching" ? "Starting" : t.state === "stopping" ? "Stopping" : step ? "Working" : writing ? "Writing" : "Thinking";
  const since = t.started_at ?? t.created_at;
  return (
    <p className="bot-arrive flex h-6 min-w-0 items-center gap-2 text-[13px] text-muted" aria-live="polite">
      <span className={`size-1.5 shrink-0 rounded-full bg-accent ${reduced ? "" : "pulse-dot"}`} aria-hidden />
      <span key={words} className={`fade-in min-w-0 truncate ${reduced ? "" : "shimmer"}`}>
        {words}
      </span>
      <Clock from={since} running now={since} className="shrink-0 !text-[11.5px] text-subtle" />
    </p>
  );
}

/**
 * A turn waiting for the person isn't working: the live line says so, still, and its clock stays
 * at how long it worked before it asked (none until its question is in).
 */
function WaitingLine({ turn: t, asks }: { turn: Turn; asks: BotRequest | null }) {
  const from = t.started_at ?? t.created_at;
  const since = asks?.created_at ?? null;
  return (
    <p className="bot-arrive flex h-6 min-w-0 items-center gap-2 text-[13px] text-muted" aria-live="polite">
      <span className="size-1.5 shrink-0 rounded-full bg-accent" aria-hidden />
      <span className="fade-in min-w-0 truncate">{!asks || asks.kind === "question" ? "Waiting for your reply" : "Waiting for you"}</span>
      {since !== null && <Clock from={from} to={since} running={false} now={since} className="shrink-0 !text-[11.5px] text-subtle" />}
    </p>
  );
}

/**
 * A finished turn's work folded into one line above its answer, as T3 folds a run ("Worked for
 * 12s"): it opens to the steps, its height animating (`Collapse`; still under reduced motion).
 */
function WorkedFor({ turn: t, steps, ran }: { turn: Turn; steps: LiveStep[]; ran: string[] }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  if (!t.started_at || (steps.length === 0 && ran.length === 0)) return null;
  const entries = foldSteps(steps);
  return (
    <div>
      <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12.5px] text-subtle">
        {steps.length > 0 ? (
          <button type="button" onClick={() => setOpen((o) => !o)} aria-expanded={open} aria-controls={id} className="-ml-1 flex items-center gap-1 rounded-md px-1 transition-colors duration-150 hover:text-fg">
            {workedLine(t)}
            <ChevronRight aria-hidden className={`size-3.5 transition-transform duration-200 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          </button>
        ) : (
          <span>{workedLine(t)}</span>
        )}
        <AgentsRan threads={ran} />
      </p>
      <Collapse open={open}>
        <ul id={id} className="mt-1.5 border-l border-line pl-3">
          {entries.map((e) => (e.kind === "step" ? <StepRow key={e.step.id} step={e.step} /> : <StepGroup key={e.id} entry={e} />))}
        </ul>
      </Collapse>
    </div>
  );
}

/** Steps of one kind in a row as one sentence ("Read 4 files"), each file under it. */
function StepGroup({ entry }: { entry: Extract<LogEntry, { kind: "group" }> }) {
  return (
    <li className="bot-arrive py-[5px] text-[13px]">
      <span className={entry.failed ? "text-danger" : entry.running ? "shimmer" : "text-fg/80"}>{entry.text}</span>
      <span className="ml-1.5 truncate text-muted">{entry.steps.map((s) => s.arg).join(", ")}</span>
    </li>
  );
}

/** Whether `text` grew in the last moment: words are arriving. */
function useArriving(text: string | null): boolean {
  const [arriving, setArriving] = useState(false);
  const last = useRef(text);
  useEffect(() => {
    const grew = !!text && text !== last.current && text.length >= (last.current?.length ?? 0);
    last.current = text;
    if (!text) return setArriving(false);
    if (!grew) return;
    setArriving(true);
    const t = window.setTimeout(() => setArriving(false), ARRIVING_MS);
    return () => window.clearTimeout(t);
  }, [text]);
  return arriving && !!text;
}
const ARRIVING_MS = 1500;

/**
 * Loads the page before the first turn shown when the reader scrolls up near it, keeping what they
 * were reading where it was. Nothing loads until the reader has been at the end once: a chat opens
 * at its newest message, and the top of it showing for a moment on the way there isn't a reader
 * scrolling back. A page too short to scroll loads the one before it straight away.
 */
export function useOlderOnScroll(box: React.RefObject<HTMLElement | null>, more: boolean, load: () => Promise<boolean>, firstTurn: string | undefined) {
  const before = useRef<{ height: number; top: number; first: string | undefined } | null>(null);
  const seenEnd = useRef(false);
  const check = useRef<() => void>(() => {});
  check.current = () => {
    const root = box.current;
    if (!root || !more || before.current) return;
    if (root.scrollHeight - root.scrollTop - root.clientHeight < 48) seenEnd.current = true;
    if (!seenEnd.current || root.scrollTop > 240) return;
    before.current = { height: root.scrollHeight, top: root.scrollTop, first: firstTurn };
    void load().then((ok) => {
      if (!ok) before.current = null;
    });
  };
  useEffect(() => {
    const root = box.current;
    if (!root) return;
    const on = () => check.current();
    root.addEventListener("scroll", on, { passive: true });
    return () => root.removeEventListener("scroll", on);
  }, [box]);
  useLayoutEffect(() => {
    const b = before.current;
    const root = box.current;
    if (b && root && b.first !== firstTurn) {
      root.scrollTop = root.scrollHeight - b.height + b.top;
      before.current = null;
    }
    // After a page (or the first one), still near the top: the one before it.
    const t = window.setTimeout(() => check.current(), 0);
    return () => window.clearTimeout(t);
  }, [firstTurn, box, more]);
}

/** The mark plays success once when the work it was thinking about ends (a no-op outside the provider). */
export function useSuccessWhenDone(going: boolean) {
  let play: ((steps: [MarkState, number][], then?: MarkState) => void) | null = null;
  try {
    // eslint-disable-next-line react-hooks/rules-of-hooks
    play = useMarkActions().play;
  } catch {
    play = null;
  }
  const was = useRef(going);
  useEffect(() => {
    if (was.current && !going) play?.([["success", 900]]);
    was.current = going;
  }, [going, play]);
}

type MessageDraft = {
  text: string;
  sending?: { text: string; question?: string; steer: boolean; result: Promise<string | null> };
};

/**
 * The composer (docs/code/bots.md §10.2.5): one pill at the foot of the conversation, live while the
 * bot runs. Enter sends; while it works on your turn the message steers it (it reads it at its next
 * step). Shift+Enter is a new line. Stop sits in it while a turn runs and says "Stopping…" until
 * the run says it stopped; the chat stays.
 */
export function Composer({
  running,
  question,
  requests,
  onSend,
  onStop,
  stopping = false,
  placeholder,
  disabled = false,
  label,
  autoFocus = false,
  fill,
  draft,
  here,
  onForget,
}: {
  running: boolean;
  question?: string;
  requests?: readonly BotRequest[];
  onSend: (text: string) => Promise<void> | void;
  onStop?: () => void;
  stopping?: boolean;
  placeholder: string;
  disabled?: boolean;
  label: string;
  autoFocus?: boolean;
  /** Text a suggestion puts in it (a new `at` each time), focused with the caret at its end. */
  fill?: { text: string; at: number } | null;
  /** What it's a message to: a message typed and not sent is still there when the panel or page comes back. */
  draft?: string;
  /** The page it's told about with the next message; `onForget` sends without it. */
  here?: Here | null;
  onForget?: () => void;
}) {
  const own = useId();
  const [{ text, sending }, setDraft] = useDraft<MessageDraft>(`bot-message:${draft ?? own}`, () => ({ text: "" }));
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!fill) return;
    setDraft((d) => ({ ...d, text: fill.text }));
    const a = area.current;
    if (!a) return;
    a.focus({ preventScroll: true });
    requestAnimationFrame(() => a.setSelectionRange(fill.text.length, fill.text.length));
  }, [fill]);
  useEffect(() => {
    const a = area.current;
    if (!a) return;
    a.style.height = "auto";
    a.style.height = `${Math.min(a.scrollHeight, 200)}px`;
  }, [text]);
  // Keep the pending reply with the draft. If the panel closes or expands before the bot
  // confirms it, the composer that reopens can still clear just the text that was sent.
  const confirmed = !!(sending?.question && confirmedAnswer(requests, sending.question, sending.text.trim()));
  useEffect(() => {
    if (!sending) return;
    let open = true;
    // The live conversation can confirm delivery before the HTTP response arrives.
    const result = confirmed ? Promise.resolve(null) : sending.result;
    void result.then((error) => {
      if (!open) return;
      setDraft((d) => ({ text: error === null && d.text === sending.text ? "" : d.text }));
      setError(error);
      setNote(error === null && sending.steer ? "Sent. It reads it after this step." : null);
    });
    return () => {
      open = false;
    };
  }, [sending, confirmed, setDraft]);
  const go = () => {
    const message = text.trim();
    if (!message || sending || disabled) return;
    setError(null);
    const send = async () => {
      try {
        await onSend(message);
        return null;
      } catch (e) {
        return e instanceof Error ? e.message : String(e);
      }
    };
    setDraft({ text, sending: { text, question, steer: running && !question, result: send() } });
  };
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
    e.preventDefault();
    go();
  };
  const said = error ?? note;
  return (
    <div>
      {here && !disabled && !question && (
        <p className="fade-in mb-1.5 flex min-w-0 items-center gap-1.5 px-4 text-[11.5px] text-subtle">
          <Eye aria-hidden className="size-3.5 shrink-0" />
          <span className="min-w-0 truncate" title={here.what}>
            Knows you&apos;re on <span className="text-muted">{here.name}</span>
          </span>
          <button type="button" onClick={onForget} aria-label={`Don't mention ${here.name}`} title="Don't mention it" className="grid size-5 shrink-0 place-items-center rounded-md outline-none transition-colors hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60">
            <X aria-hidden className="size-3.5" />
          </button>
        </p>
      )}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
        className="flex items-end gap-2 rounded-[22px] border border-line-2 bg-panel py-1.5 pr-1.5 pl-4 inset-shadow-highlight transition-colors duration-150 focus-within:border-line-3"
      >
        <textarea
          ref={area}
          rows={1}
          value={text}
          autoFocus={autoFocus}
          disabled={disabled}
          onChange={(e) => {
            setDraft({ text: e.target.value, sending });
            setNote(null);
          }}
          onKeyDown={onKeyDown}
          aria-label={label}
          placeholder={placeholder}
          className="max-h-[200px] min-h-[24px] min-w-0 flex-1 resize-none self-center bg-transparent py-[5px] text-[13.5px] leading-relaxed outline-none placeholder:text-subtle disabled:opacity-50"
        />
        {running && onStop && (
          <button
            type="button"
            onClick={onStop}
            disabled={stopping}
            className="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full border border-line-2 px-3 text-[12px] text-muted transition-colors duration-150 hover:border-line-3 hover:text-fg disabled:opacity-70"
          >
            <Square aria-hidden className="size-3.5" />
            {stopping ? <Busy on>Stopping…</Busy> : "Stop"}
          </button>
        )}
        <button type="submit" disabled={!text.trim() || !!sending || disabled} aria-label="Send" aria-busy={!!sending} className="grid size-8 shrink-0 place-items-center rounded-full bg-fg text-bg transition-opacity duration-150 disabled:opacity-25 aria-busy:opacity-80 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 max-sm:size-9">
          {sending ? <LoaderCircle aria-hidden className="size-4 animate-[spin_1.6s_linear_infinite] motion-reduce:animate-none" /> : <ArrowUp aria-hidden className="size-4" />}
        </button>
      </form>
      {said && (
        <p aria-live="polite" className={`mt-1.5 px-4 text-[11.5px] ${error ? "text-danger" : "text-subtle"}`}>
          {said}
        </p>
      )}
    </div>
  );
}
