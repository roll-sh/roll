import { ArrowUp, CalendarClock, CircleAlert, Square } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { useDraft } from "@/lib/drafts";
import { Markdown } from "@/components/code/markdown";
import type { MarkState } from "@roll/brand";
import { useMarkActions, useMarkBusy } from "@/components/mark-state";
import type { Avatar, BotRequest, Chat, LiveStep, PlanItem, Turn } from "@/lib/bots-api";
import { activeTurn, carriesOn, carryOnLine, duration, hitLimit, stepsOf } from "@/lib/bot-state";
import { activityOf } from "@/lib/bot-activity";
import { manageOutcome, turnStart } from "@/lib/bot-together";
import { BotAvatar } from "./bot-avatar";
import { AgentsRan, AgentsStrip, AnswersBack, Exchanges, FromBot, ProgressCard, Receipts } from "./chat-together";
import { useFollowEnd } from "./follow";
import { DenialNote, RequestChoices, RequestWords, RequestWordsBox, useAnswer } from "./request-answer";
import { Busy, PlanList, StepRow, TurnWhy } from "./session-parts";

/**
 * The viewer's one conversation with a bot (docs/code/bots.md §10.2), as a messenger shows it: what
 * they said on the right, the bot's work as it happens (its last steps, shimmering while they run)
 * and its answer streaming in with a caret on the left, roll's own lines (a routine's ask, a
 * carry-on, where they started fresh, a new day) quiet in the middle, and what the bot asks as a
 * card where it asks it. Each kind of line is one component (`LINES`): a new one is one more entry.
 * The mark thinks while it works and plays success when the answer is in (AGENTS.md).
 */

const GOING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);

export type ChatLine =
  | { kind: "day"; key: string; at: number }
  | { kind: "fresh"; key: string; at: number }
  | { kind: "turn"; key: string; turn: Turn }
  | { kind: "ask"; key: string; request: BotRequest };

/**
 * The transcript's lines from a chat: its turns in order, a day line where the day changes, a
 * "started fresh" line after the turn each marker follows, and its open requests at the end.
 */
export function chatLines(c: Pick<Chat, "turns" | "requests" | "fresh">): ChatLine[] {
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
  for (const r of c.requests) if (r.state === "open") out.push({ kind: "ask", key: r.id, request: r });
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
  onChanged?: () => void;
}

const LINES: { [K in ChatLine["kind"]]: (p: { line: Extract<ChatLine, { kind: K }>; ctx: ChatContext; last: boolean }) => ReactNode } = {
  day: ({ line }) => <Quiet>{dayWord(line.at)}</Quiet>,
  fresh: ({ line }) => (
    <div role="separator" aria-label="Started fresh" className="flex items-center gap-3 py-1 text-[11.5px] text-subtle">
      <span className="h-px flex-1 bg-line" />
      <span>Started fresh · {timeWord(line.at)}</span>
      <span className="h-px flex-1 bg-line" />
    </div>
  ),
  turn: ({ line, ctx, last }) => <TurnLines turn={line.turn} ctx={ctx} asked={last && ctx.chat.requests.some((r) => r.state === "open")} />,
  ask: ({ line, ctx }) => <ChatAsk request={line.request} owner={ctx.owner} handle={ctx.handle} onChanged={ctx.onChanged} />,
};

export function ChatTranscript({ ctx, fresh, empty, start }: { ctx: ChatContext; fresh: Chat["fresh"]; empty: ReactNode; start: ReactNode }) {
  const s = ctx.chat;
  const t = activeTurn(s.turns);
  const going = !!t && GOING.has(t.state);
  useMarkBusy(going);
  useSuccessWhenDone(going);
  const end = useRef<HTMLDivElement>(null);
  const last = s.turns.at(-1);
  const asks = s.requests.filter((r) => r.state === "open");
  // The newest in view while the reader is at the end; scrolled up to read, it leaves them be.
  useFollowEnd(end, `${last?.id}:${last?.state}:${last?.reply?.length ?? 0}:${last ? stepsOf(s, last.id).length : 0}:${asks.map((r) => r.id).join()}:${fresh.length}`, true, ctx.landed);
  if (!s.turns.length && !fresh.length)
    return (
      <>
        {empty}
        <div ref={end} />
      </>
    );
  const lines = chatLines({ turns: s.turns, requests: s.requests, fresh });
  const lastTurn = lines.findLast((l) => l.kind === "turn");
  return (
    <>
      {start}
      <ol className="space-y-6">
        {lines.map((l) => {
          const Line = LINES[l.kind] as (p: { line: ChatLine; ctx: ChatContext; last: boolean }) => ReactNode;
          const turn = l.kind === "turn" ? l.turn.id : undefined;
          return (
            <li key={l.key} data-turn={turn} className={turn && turn === ctx.landed ? "bot-landed -mx-2 rounded-xl px-2 py-1" : undefined}>
              <Line line={l} ctx={ctx} last={l === lastTurn} />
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

function Mine({ children }: { children: ReactNode }) {
  return (
    <div className="bot-arrive flex justify-end" role="group" aria-label="You said">
      <p className="max-w-[85%] rounded-2xl rounded-br-md bg-fg/[0.07] px-3.5 py-2 text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg">{children}</p>
    </div>
  );
}

/**
 * One turn: what started it (the person's words, a routine, a carry-on, another bot's message, the
 * answers coming back), what was said while it ran, and the bot's side. roll's line about a
 * manager's goal is the whole turn.
 */
function TurnLines({ turn: t, ctx, asked }: { turn: Turn; ctx: ChatContext; asked: boolean }) {
  const first = t.message.split("\n").find((l) => l.trim())?.trim() ?? "";
  const start = carriesOn(t) ? ({ kind: "carry_on" } as const) : turnStart(t);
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
      <BotTurn turn={t} ctx={ctx} steps={stepsOf(ctx.chat, t.id)} plan={ctx.plan.turn === t.id ? ctx.plan.items : []} asked={asked} />
      {/* A yes or a no to its change to bots: no turn follows, so the line is the record. */}
      {ctx.chat.requests.map((r) => (r.turn === t.id ? manageOutcome(r) : null)).map((line, i) => line && <Quiet key={i}>{line}</Quiet>)}
    </div>
  );
}

/** A request of the chat, answered in the chat with the same card as everywhere else. */
function ChatAsk({ request: r, owner, handle, onChanged }: { request: BotRequest; owner: string; handle: string; onChanged?: () => void }) {
  const x = useAnswer(r, owner, () => onChanged?.());
  return (
    <div role="group" aria-label={`@${handle} asks`} className="bot-arrive ml-9 rounded-xl border border-accent/30 bg-accent/[0.04] px-3.5 py-3">
      <RequestWords request={r} handle={handle} owner={owner} size="inline" />
      <div className="mt-3">
        <RequestChoices answering={x} size="inline" />
        <DenialNote request={r} />
      </div>
      <RequestWordsBox answering={x} handle={handle} className="mt-2.5" />
    </div>
  );
}

function BotTurn({ turn: t, ctx, steps, plan, asked }: { turn: Turn; ctx: ChatContext; steps: LiveStep[]; plan: PlanItem[]; asked: boolean }) {
  const { owner, handle, avatar } = ctx;
  const going = GOING.has(t.state);
  // The agents it started: live while it runs, what the turn kept after.
  const agents = going && ctx.plan.turn === t.id ? (ctx.chat.live?.agents ?? []) : [];
  const ran = going ? [] : (t.agents ?? []).map((a) => a.thread);
  const watching = agents.some((a) => a.state === "running");
  // A stop's report is its line below; it isn't said twice.
  const reply = t.state === "stopped" && t.reply?.trim() === t.reason_text?.trim() ? null : (t.reply ?? null);
  const streaming = t.state === "running" && !!reply;
  const shown = going ? steps.slice(-3) : [];
  return (
    <div className="flex gap-3">
      <span className="mt-0.5 shrink-0">
        <BotAvatar owner={owner} handle={handle} avatar={avatar} size={24} state={t.state === "waiting" ? "needs_you" : going ? (steps.at(-1)?.status === "running" ? "working" : "thinking") : undefined} activity={going ? (activityOf(steps.at(-1)) ?? (watching ? "running" : t.state === "running" && t.reply ? "writing" : null)) : null} />
      </span>
      <div className="min-w-0 flex-1 space-y-2">
        {going && !reply && t.state !== "waiting" && (
          <p className="text-[13px]">
            <Busy on>{t.state === "queued" ? "Queued…" : t.state === "stopping" ? "Stopping…" : steps.length ? "Working…" : "Thinking…"}</Busy>
          </p>
        )}
        {going && plan.length > 0 && (
          <div className="rounded-xl border border-line bg-fg/[0.02] px-3 py-2.5">
            <PlanList plan={plan} moving={t.state === "running"} />
          </div>
        )}
        <AgentsStrip agents={agents} />
        {shown.length > 0 && (
          <ul className="border-l border-line pl-3">
            {shown.map((st) => (
              <StepRow key={st.id} step={st} />
            ))}
          </ul>
        )}
        {!going && (steps.length > 0 || ran.length > 0) && t.started_at && (
          <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-subtle">
            {steps.length > 0 && (
              <span>
                {steps.length} {steps.length === 1 ? "step" : "steps"} · {duration((t.ended_at ?? t.started_at) - t.started_at)}
              </span>
            )}
            <AgentsRan threads={ran} />
          </p>
        )}
        <Exchanges list={t.exchanges ?? []} />
        {reply &&
          (streaming ? (
            <p className="caret text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg/90">{reply}</p>
          ) : (
            <div className="bot-settle text-[13.5px] leading-relaxed">
              <Markdown source={reply} className="text-fg/90" />
            </div>
          ))}
        <Receipts owner={owner} handle={handle} actions={t.actions ?? []} onChanged={ctx.onChanged} />
        {t.state === "waiting" && !asked && <p className="text-[13px] text-muted">Waiting for an answer</p>}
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

/**
 * The composer (docs/code/bots.md §10.2.5): one pill at the foot of the conversation, live while the
 * bot runs. Enter sends; while it works on your turn the message steers it (it reads it at its next
 * step). Shift+Enter is a new line. Stop sits in it while a turn runs and says "Stopping…" until
 * the run says it stopped; the chat stays.
 */
export function Composer({
  running,
  onSend,
  onStop,
  stopping = false,
  placeholder,
  disabled = false,
  label,
  autoFocus = false,
  fill,
  draft,
}: {
  running: boolean;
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
}) {
  const own = useId();
  const [text, setText] = useDraft(`bot-message:${draft ?? own}`, () => "");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const area = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    if (!fill) return;
    setText(fill.text);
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
  const go = async () => {
    const message = text.trim();
    if (!message || sending || disabled) return;
    setSending(true);
    setError(null);
    try {
      await onSend(message);
      setText("");
      setNote(running ? "Sent. It reads it after this step." : null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  };
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key !== "Enter" || e.shiftKey || e.nativeEvent.isComposing) return;
    e.preventDefault();
    void go();
  };
  const said = error ?? note;
  return (
    <div>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void go();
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
            setText(e.target.value);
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
        <button type="submit" disabled={!text.trim() || sending || disabled} aria-label="Send" className="grid size-8 shrink-0 place-items-center rounded-full bg-fg text-bg transition-opacity duration-150 disabled:opacity-25 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 max-sm:size-9">
          <ArrowUp className="size-4" />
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
