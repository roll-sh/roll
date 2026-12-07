import { ArrowUp, CornerDownLeft, Square } from "lucide-react";
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Markdown } from "@/components/code/markdown";
import type { MarkState } from "@roll/brand";
import { useMarkActions, useMarkBusy } from "@/components/mark-state";
import type { BotRequest, LiveStep, SessionView, Turn } from "@/lib/bots-api";
import { activeTurn, carriesOn, carryOnLine, duration, stepsOf } from "@/lib/bot-state";
import { activityOf } from "@/lib/bot-activity";
import { BotAvatar } from "./bot-avatar";
import { useFollowEnd } from "./follow";
import { DenialNote, RequestChoices, RequestWords, RequestWordsBox, useAnswer } from "./request-answer";
import { Busy, StepRow, TurnWhy } from "./session-parts";

/**
 * A chat with a bot, as its teammate panel shows it (docs/code/bots.md §10.2 B): the person's message, then the bot's work as it happens (its last steps,
 * shimmering while they run) and its answer streaming in with a caret, the way the AI thinking
 * UI does it (AGENTS.md): the mark thinks while it works and plays success when the answer is in.
 */

const GOING: ReadonlySet<Turn["state"]> = new Set(["queued", "dispatching", "running", "waiting", "stopping"]);

export function ChatTranscript({ session: s, empty, owner, handle, avatar, onChanged }: { session: SessionView | null; empty: ReactNode; owner: string; handle: string; avatar?: Parameters<typeof BotAvatar>[0]["avatar"]; onChanged?: () => void }) {
  const turns = s?.turns ?? [];
  const going = !!s && !!activeTurn(s.turns) && GOING.has(activeTurn(s.turns)!.state);
  useMarkBusy(going);
  useSuccessWhenDone(going);
  const end = useRef<HTMLDivElement>(null);
  const last = turns.at(-1);
  const asks = s?.requests.filter((r) => r.state === "open") ?? [];
  // The newest in view while the reader is at the end; scrolled up to read, it leaves them be.
  useFollowEnd(end, `${s?.id}:${turns.length}:${last?.state}:${last?.reply?.length ?? 0}:${s ? stepsOf(s).length : 0}:${asks.map((r) => r.id).join()}`, true);
  if (!turns.length)
    return (
      <>
        {empty}
        <div ref={end} />
      </>
    );
  return (
    <ol className="space-y-6">
      {turns.map((t) => (
        <li key={t.id} className="space-y-3">
          {/* roll's own carry-on after a plan's limit isn't a person's words: a line, not a bubble. */}
          {carriesOn(t) ? (
            <p className="bot-arrive text-center text-[12px] text-subtle">{carryOnLine(t)}</p>
          ) : (
            <div className="bot-arrive flex justify-end">
              <p className="max-w-[85%] rounded-2xl rounded-br-md border border-line bg-fg/[0.045] px-3.5 py-2 text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg">{t.message}</p>
            </div>
          )}
          {/* What was said while it worked: it read each between steps. */}
          {t.steers.map((m, i) => (
            <div key={i} className="bot-arrive flex justify-end">
              <p className="max-w-[85%] rounded-2xl rounded-br-md border border-line bg-fg/[0.045] px-3.5 py-2 text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg">{m.text}</p>
            </div>
          ))}
          <BotTurn turn={t} steps={s ? stepsOf(s, t.id) : []} owner={owner} handle={handle} avatar={avatar} asked={t === last && asks.length > 0} />
        </li>
      ))}
      {asks.map((r) => (
        <li key={r.id}>
          <ChatAsk request={r} owner={owner} handle={handle} onChanged={onChanged} />
        </li>
      ))}
      <div ref={end} />
    </ol>
  );
}

/** A request of the chat's session, answered in the chat with the same card as everywhere else. */
function ChatAsk({ request: r, owner, handle, onChanged }: { request: BotRequest; owner: string; handle: string; onChanged?: () => void }) {
  const x = useAnswer(r, owner, () => onChanged?.());
  return (
    <div role="group" aria-label={`@${handle} asks`} className="bot-arrive ml-9 rounded-xl border border-accent/30 bg-accent/[0.04] px-3.5 py-3">
      <RequestWords request={r} handle={handle} size="inline" />
      <div className="mt-3">
        <RequestChoices answering={x} size="inline" />
        <DenialNote request={r} />
      </div>
      <RequestWordsBox answering={x} handle={handle} className="mt-2.5" />
    </div>
  );
}

function BotTurn({ turn: t, steps, owner, handle, avatar, asked }: { turn: Turn; steps: LiveStep[]; owner: string; handle: string; avatar?: Parameters<typeof BotAvatar>[0]["avatar"]; asked: boolean }) {
  const going = GOING.has(t.state);
  // A stop's report is its line below; it isn't said twice.
  const reply = t.state === "stopped" && t.reply?.trim() === t.reason_text?.trim() ? null : (t.reply ?? null);
  const streaming = t.state === "running" && !!reply;
  const shown = going ? steps.slice(-3) : [];
  return (
    <div className="flex gap-3">
      <span className="mt-0.5 shrink-0">
          <BotAvatar owner={owner} handle={handle} avatar={avatar} size={24} state={t.state === "waiting" ? "needs_you" : going ? (steps.at(-1)?.status === "running" ? "working" : "thinking") : undefined} activity={going ? (activityOf(steps.at(-1)) ?? (t.state === "running" && t.reply ? "writing" : null)) : null} />
        </span>
      <div className="min-w-0 flex-1 space-y-2">
        {going && !reply && t.state !== "waiting" && (
          <p className="text-[13px]">
            <Busy on>{t.state === "queued" ? "Queued…" : t.state === "stopping" ? "Stopping…" : steps.length ? "Working…" : "Thinking…"}</Busy>
          </p>
        )}
        {shown.length > 0 && (
          <ul className="border-l border-line pl-3">
            {shown.map((st) => (
              <StepRow key={st.id} step={st} />
            ))}
          </ul>
        )}
        {!going && steps.length > 0 && t.started_at && (
          <p className="text-[12px] text-subtle">
            {steps.length} {steps.length === 1 ? "step" : "steps"} · {duration((t.ended_at ?? t.started_at) - t.started_at)}
          </p>
        )}
        {reply &&
          (streaming ? (
            <p className="caret text-[13.5px] leading-relaxed whitespace-pre-wrap text-fg/90">{reply}</p>
          ) : (
            <div className="bot-settle text-[13.5px] leading-relaxed">
              <Markdown source={reply} className="text-fg/90" />
            </div>
          ))}
        {t.state === "waiting" && !asked && <p className="text-[13px] text-muted">Waiting for an answer</p>}
        {t.state === "failed" && <p className="text-[13px] leading-relaxed text-danger">{t.reason_text ? <TurnWhy turn={t} owner={owner} handle={handle} /> : "It failed."}</p>}
        {t.state === "refused" && <p className="text-[13px] leading-relaxed text-muted">{t.reason_text || t.reason ? <TurnWhy turn={t} owner={owner} handle={handle} /> : "It didn't run."}</p>}
        {t.state === "stopped" && (t.reason_text ? <p className="text-[13px] leading-relaxed text-muted"><TurnWhy turn={t} owner={owner} handle={handle} /></p> : !reply && <p className="text-[13px] text-muted">Stopped.</p>)}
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
 * The composer (docs/code/bots.md §10.2.5): live while the bot runs. Enter sends; while it works on
 * your turn the message steers it (it reads it at its next step), and on someone else's it waits
 * for its own turn. Shift+Enter is a new line. Stop sits beside it while it runs and says
 * "Stopping…" until the run says it stopped. There's no interrupt: a stop ends the session.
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
}) {
  const [text, setText] = useState("");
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
  return (
    <div>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void go();
        }}
        className="flex items-end gap-2 rounded-xl border border-line-2 bg-panel px-3 py-2 shadow-[0_1px_0_var(--line)] transition-colors duration-150 focus-within:border-line-3"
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
          className="max-h-[200px] min-h-[24px] min-w-0 flex-1 resize-none bg-transparent py-[3px] text-[13.5px] leading-relaxed outline-none placeholder:text-subtle disabled:opacity-50"
        />
        {running && onStop && (
          <button
            type="button"
            onClick={onStop}
            disabled={stopping}
            className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line px-2 text-[12px] text-muted transition-colors duration-150 hover:border-line-2 hover:text-fg disabled:opacity-70"
          >
            <Square aria-hidden className="size-3.5" />
            {stopping ? <Busy on>Stopping…</Busy> : "Stop"}
          </button>
        )}
        <button type="submit" disabled={!text.trim() || sending || disabled} aria-label="Send" className="grid size-7 max-sm:size-9 shrink-0 place-items-center rounded-lg bg-fg text-bg transition-opacity duration-150 disabled:opacity-25 outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <ArrowUp className="size-4" />
        </button>
      </form>
      <div className="mt-1.5 flex min-h-[18px] items-center justify-between gap-3 px-1 text-[11.5px] text-subtle">
        <span aria-live="polite" className={error ? "text-danger" : ""}>
          {error ?? note ?? ""}
        </span>
        <span className="hidden items-center gap-2 sm:flex">
          <span className="inline-flex items-center gap-1">
            <CornerDownLeft className="size-3.5" aria-hidden /> sends · <kbd className="font-mono">⇧</kbd>
            <CornerDownLeft className="size-3.5" aria-hidden /> new line
          </span>
        </span>
      </div>
    </div>
  );
}
