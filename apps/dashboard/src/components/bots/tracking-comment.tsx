import { ArrowUp, ChevronDown, Square } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Collapse } from "@/components/agents/animated-height";
import { Markdown } from "@/components/code/markdown";
import { Link } from "@/components/link";
import { botHref, newKey, viewerBots, type BotRequest, type Comment, type SessionView, type Turn } from "@/lib/bots-api";
import { activeTurn, answersRequest, duration, foldLine, latestTurn, live, planOf, planProgress, againLine, stateWord, stepLine, stepsOf, turnWhy, wordsAnswer, wordsPlaceholder } from "@/lib/bot-state";
import { ago } from "@/lib/time";
import { BotAvatar } from "./bot-avatar";
import { BotChip } from "./bot-chip";
import { Clock, useNow } from "./clock";
import { RunsOn } from "./runs-on";
import { Busy, PlanList, StepRow, ThreadAsk, TurnWhy } from "./session-parts";
import { useThreadQuestion, type ThreadQuestion } from "@/lib/bots-live";
import { StateGlyph } from "./state-glyph";

export interface ViewerSeat {
  handle: string | null;
  /** May write to the subject's repo: answers what names no one, messages, stops. */
  writer: boolean;
}

const SHOWN_STEPS = 3;

/** A reason as one plain line: its code marks dropped (the line truncates; the turn below shows it with its link). */
function whyLine(turn: Turn | null, handle: string): string | null {
  const why = turn ? turnWhy(turn, handle) : null;
  if (!why) return null;
  const now = Math.floor(Date.now() / 1000);
  const again = againLine(why, now);
  return (why.text + again).replace(/`([^`]*)`/g, "$1");
}

/** A thread's question as one line: its first question's words. */
const questionText = (q: ThreadQuestion) => (q.request.body.type === "questions" ? (q.request.body.questions[0]?.question ?? "It asks a question") : q.request.body.title);

/** What the collapsed line says the bot is doing now. */

function nowLine(s: SessionView, turn: Turn | null): { text: string; busy: boolean } {
  const step = s.live?.step ?? stepsOf(s, turn?.id).at(-1);
  const open = s.requests.find((r) => r.state === "open");
  switch (s.display) {
    case "working":
      if (step?.status === "running") {
        const l = stepLine(step);
        return { text: `${l.verb} ${l.arg}`, busy: true };
      }
      return { text: "Working", busy: true };
    case "thinking":
      return { text: turn?.state === "queued" ? "Waiting its turn" : turn?.state === "stopping" ? "Stopping" : "Thinking", busy: true };
    case "needs_you":
      return { text: open?.title ?? "Waiting for an answer", busy: false };
    case "blocked":
      return { text: whyLine(turn, s.handle) ?? "On hold", busy: false };
    case "failed":
      return { text: whyLine(turn, s.handle) ?? "It didn't finish", busy: false };
    case "done":
      return { text: turn ? foldLine(turn, stepsOf(s, turn.id).length) : "Done", busy: false };
    case "stopped":
      return { text: whyLine(turn, s.handle) ?? "Stopped", busy: false };
  }
}

/**
 * A bot's one comment on a pull request or an issue, kept up to date while it works (docs/code/bots.md
 * §10.2.5), drawn from its session: a line that says what it's doing now, with its state, a clock,
 * what it runs on and Stop; opened, the plan, the last three steps (present tense shimmering while
 * they run, the past tense settling in as they finish) and a composer. A finished turn folds its
 * steps into one line. A question is shown inline to the person it's for, and as "Waiting for …"
 * to everyone else. Without the session (it can't be read) it's the comment's own text.
 */
export function TrackingComment({
  comment,
  session,
  now,
  viewer,
  org,
  onChanged,
  teamHref,
}: {
  comment: Comment | null;
  session: SessionView | null;
  now: number;
  viewer: ViewerSeat;
  org: boolean;
  onChanged: () => void;
  /** A lead's comment on its goal: the team view. */
  teamHref?: string;
}) {
  const s = endedAsSaid(session, comment);
  const author = comment?.author.kind === "bot" ? comment.author : null;
  const owner = s?.owner ?? author?.owner ?? "";
  const handle = s?.handle ?? author?.handle ?? "";
  const turn = s ? (activeTurn(s.turns) ?? latestTurn(s.turns)) : null;
  const going = !!s && live(s.display);
  const mine = !!viewer.handle && !!turn?.asked_by && turn.asked_by.toLowerCase() === viewer.handle.toLowerCase();
  // Open while it works for the person who asked; one click away for everyone else.
  const [open, setOpen] = useState(going && mine);
  const t = useNow(going, now);
  // The thread's own question (the daemon's mirror), for a writer who can open the owner's agents.
  const asking = useThreadQuestion(owner, s?.thread_id ?? null, viewer.writer && turn?.state === "waiting" && !s?.requests.some((r) => r.state === "open"));

  if (!s || s.turns.length === 0) {
    return (
      <article id={comment?.id} className="rounded-xl border border-line bg-panel">
        <Head owner={owner} handle={handle} state={s?.display ?? "done"} sub={comment ? ago(comment.edited_at ?? comment.created_at, now) : null} teamHref={teamHref} />
        {comment?.body.trim() && <Markdown source={teamHref ? belowCard(comment.body) : comment.body} className="border-t border-line px-4 py-3" />}
      </article>
    );
  }

  const line = asking ? { text: questionText(asking), busy: false } : nowLine(s, turn);
  const plan = planOf(s);
  const progress = plan.length ? planProgress(plan) : null;
  const request = s.requests.find((r) => r.state === "open") ?? null;
  const from = turn?.started_at ?? turn?.created_at ?? s.created_at;
  return (
    <article id={comment?.id ?? s.id} className="rounded-xl border border-line bg-panel" aria-label={`@${handle}: ${stateWord(s.display, turn)}`}>
      <div className="flex min-w-0 items-center gap-2 py-2.5 pr-2.5 pl-4">
        <button
          type="button"
          onClick={() => setOpen((o) => !o)}
          aria-expanded={open}
          className="group -my-1 flex min-w-0 flex-1 items-center gap-2.5 rounded-lg py-1 text-left outline-none focus-visible:ring-2 focus-visible:ring-accent/70"
        >
          <BotAvatar owner={owner} handle={handle} size={20} state={s.display} />
          <span className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-0.5 text-[13px]">
            <span className="flex shrink-0 items-center gap-1.5">
              <span className="font-medium text-fg">@{handle}</span>
              <BotChip />
            </span>
            <StateGlyph state={s.display} label={stateWord(s.display, turn)} className="shrink-0 text-[12.5px]" />
            <span className="min-w-0 basis-full truncate text-[12.5px] text-muted sm:basis-auto sm:flex-1">
              <span className="mr-2 text-subtle max-sm:hidden" aria-hidden>
                ·
              </span>
              <Busy on={line.busy}>{line.text}</Busy>
            </span>
          </span>
          {progress && (
            <span className="shrink-0 font-mono text-[11.5px] text-subtle tabular-nums max-sm:hidden" title="Plan steps done">
              {progress.done}/{progress.total}
            </span>
          )}
          <Clock from={from} to={turn?.ended_at} running={going} now={now} className="shrink-0 text-subtle" />
          <ChevronDown aria-hidden className={`size-4 shrink-0 text-subtle transition-transform duration-200 ease-out group-hover:text-fg motion-reduce:transition-none ${open ? "rotate-180" : ""}`} />
        </button>
        {teamHref && (
          <Link href={teamHref} className="inline-flex h-7 shrink-0 items-center rounded-md px-1.5 text-[12px] text-accent outline-none hover:underline focus-visible:ring-2 focus-visible:ring-accent/70 max-sm:hidden">
            Team view
          </Link>
        )}
        {going && viewer.writer && <StopButton session={s} onChanged={onChanged} />}
      </div>

      {request && <RequestCard request={request} owner={owner} handle={handle} viewer={viewer} now={t} onChanged={onChanged} />}
      {!request && asking && (
        <div className="border-t border-line px-4 py-3.5">
          <ThreadAsk question={asking} handle={handle} bare />
        </div>
      )}

      <Collapse open={open}>
        <div className="space-y-4 border-t border-line px-4 pt-3.5 pb-4">
          <div className="flex flex-wrap items-center gap-2 text-[12px] text-subtle">
            <RunsOn credential={turn?.credential ?? null} home={turn?.home ?? null} handle={handle} org={org} requests={s.requests} />
            {s.branch && <span className="truncate font-mono text-[11.5px]">{s.branch}</span>}
            <span className="ml-auto flex items-center gap-3">
              {teamHref && (
                <Link href={teamHref} className="text-[12px] text-accent outline-none hover:underline focus-visible:underline sm:hidden">
                  Open the team view
                </Link>
              )}
              <Link href={botHref(owner, handle)} className="text-[12px] text-muted outline-none hover:text-fg focus-visible:underline">
                About @{handle}
              </Link>
            </span>
          </div>
          {going && plan.length > 0 && <PlanList plan={plan} moving={turn?.state === "running" || turn?.state === "dispatching"} />}
          <Turns session={s} going={going} />
          {viewer.writer && s.open && <SmallComposer session={s} going={going} onChanged={onChanged} />}
        </div>
      </Collapse>
    </article>
  );
}

function Head({ owner, handle, state, sub, teamHref }: { owner: string; handle: string; state: SessionView["display"]; sub: string | null; teamHref?: string }) {
  return (
    <div className="flex items-center gap-2.5 px-4 py-2.5 text-[13px]">
      <BotAvatar owner={owner} handle={handle} size={20} state={state} />
      <span className="font-medium">@{handle}</span>
      <BotChip />
      <StateGlyph state={state} className="text-[12.5px]" />
      <span className="ml-auto flex items-center gap-3">
        {teamHref && (
          <Link href={teamHref} className="text-[12px] text-accent outline-none hover:underline focus-visible:underline">
            Open the team view
          </Link>
        )}
        {sub && <span className="font-mono text-[11.5px] text-subtle">{sub}</span>}
      </span>
    </div>
  );
}

/**
 * The turns: earlier ones a line each (who asked, how it ended), the latest with its steps. Its
 * steps show while it runs (the last three, or all of them) and fold into "12 steps · 4m 12s"
 * when it ends, which opens again on a click.
 */
function Turns({ session: s, going }: { session: SessionView; going: boolean }) {
  const turns = [...s.turns].sort((a, b) => a.seq - b.seq);
  const last = turns.at(-1)!;
  const steps = stepsOf(s, last.id);
  const [all, setAll] = useState(false);
  const [unfolded, setUnfolded] = useState(false);
  // A turn that ends while watched folds; opening it again is the person's.
  const ended = !going;
  const was = useRef(ended);
  useEffect(() => {
    if (!was.current && ended) setUnfolded(false);
    was.current = ended;
  }, [ended]);
  const showSteps = !ended || unfolded;
  const shown = all ? steps : steps.slice(-SHOWN_STEPS);
  return (
    <div>
      {turns.length > 1 && (
        <ol className="mb-2 space-y-1">
          {turns.slice(0, -1).map((t) => (
            <li key={t.id} className="flex min-w-0 items-center gap-2 text-[12px] text-subtle">
              <span className="font-mono tabular-nums">{t.seq}</span>
              <span className="truncate">
                {t.asked_by ? `@${t.asked_by}` : "unattended"} · {t.state === "done" ? "done" : t.state}
                {t.ended_at && t.started_at ? ` · ${duration(t.ended_at - t.started_at)}` : ""}
              </span>
            </li>
          ))}
        </ol>
      )}
      {ended && steps.length > 0 && (
        <button
          type="button"
          onClick={() => setUnfolded((u) => !u)}
          aria-expanded={unfolded}
          className="group flex items-center gap-1.5 text-[12.5px] text-muted outline-none hover:text-fg focus-visible:underline"
        >
          <ChevronDown aria-hidden className={`size-3.5 transition-transform duration-200 ease-out motion-reduce:transition-none ${unfolded ? "" : "-rotate-90"}`} />
          {foldLine(last, steps.length)}
        </button>
      )}
      <Collapse open={showSteps}>
        {steps.length === 0 ? (
          going && <p className="text-[13px] text-muted"><Busy on>Reading the {s.subject.kind === "change" ? "pull request" : "issue"}…</Busy></p>
        ) : (
          <div className={ended ? "mt-1.5" : ""}>
            {steps.length > SHOWN_STEPS && (
              <button type="button" onClick={() => setAll((a) => !a)} className="mb-0.5 text-[12px] text-subtle outline-none hover:text-fg focus-visible:underline">
                {all ? "Show the last three" : `Show all ${steps.length} steps`}
              </button>
            )}
            <ol aria-live="polite">
              {shown.map((st) => (
                <StepRow key={st.id} step={st} />
              ))}
            </ol>
          </div>
        )}
      </Collapse>
      {last.state === "failed" || last.state === "refused" || last.state === "held" || (last.state === "stopped" && last.reason_text) ? (
        // A plan's limit carries on by itself: said still, not in red.
        <p className={`mt-2 text-[12.5px] leading-relaxed ${last.state === "failed" && last.reason !== "plan_limit" && last.reason !== "pool_limited" ? "text-danger" : "text-muted"}`}>
          {last.state === "held" && <span className="text-fg/80">On hold. </span>}
          {turnWhy(last, s.handle) ? <TurnWhy turn={last} owner={s.owner} handle={s.handle} /> : "It didn't finish."}
        </p>
      ) : null}
      {turns
        .filter((t) => t.state === "queued" && t.id !== last.id)
        .map((t) => (
          <p key={t.id} className="mt-2 inline-flex rounded-md border border-dashed border-line-2 px-2 py-0.5 text-[12px] text-muted">
            @{t.asked_by} · queued
          </p>
        ))}
    </div>
  );
}

/**
 * A goal's tracking comment carries roll's card of the goal on top, then `---`, then the lead's
 * line. Where the page shows the goal's strip, the card would say it twice: only the line is kept.
 */
export function belowCard(body: string): string {
  const parts = body.split(/\n-{3,}\n/);
  return parts.length > 1 ? parts.slice(1).join("\n---\n").trim() : body;
}

/**
 * A turn stopped while it was held keeps its hold's words on the turn ("…is offline. The turn
 * starts when it's back."); the tracking comment says how it ended ("Stopped by @ada… Nothing had
 * started."). The card says what the comment says.
 */
function endedAsSaid(s: SessionView | null, comment: Comment | null): SessionView | null {
  const said = comment?.tracking ? comment.body.trim() : "";
  const last = s ? latestTurn(s.turns) : null;
  if (!s || !said || last?.state !== "stopped") return s;
  return { ...s, turns: s.turns.map((t) => (t.id === last.id ? { ...t, reason_text: said } : t)) };
}

function StopButton({ session: s, onChanged }: { session: SessionView; onChanged: () => void }) {
  const [state, setState] = useState<"idle" | "stopping" | "error">("idle");
  const stopping = state === "stopping" || activeTurn(s.turns)?.state === "stopping";
  return (
    <button
      type="button"
      disabled={stopping}
      onClick={async () => {
        setState("stopping");
        try {
          await viewerBots.stop(s.owner, s.handle, s.id);
          onChanged();
        } catch {
          setState("error");
        }
      }}
      title={state === "error" ? "Couldn't stop it. Try again." : `Stop @${s.handle}: it keeps what it pushed`}
      className={`inline-flex h-7 shrink-0 items-center gap-1.5 rounded-lg border px-2 text-[12px] transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-60 ${state === "error" ? "border-danger/50 text-danger" : "border-line text-muted hover:border-line-2 hover:text-fg"}`}
    >
      <Square aria-hidden className="size-3.5" strokeWidth={1.5} />
      {stopping ? <Busy on>Stopping…</Busy> : "Stop"}
    </button>
  );
}

/** How long until a deadline: "in 3h 12m". */
const until = (deadline: number, now: number) => (deadline <= now ? "now" : `in ${duration(deadline - now)}`);

/**
 * A question, plan or approval the bot opened (docs/code/bots.md §2.1 `bot_requests`), inline: to
 * the person it's for (or any writer when it names no one), its options as buttons (the primary
 * one in the accent) with an optional note, or, with no options, a line to answer in their own
 * words; to everyone else, who it waits for.
 */
function RequestCard({ request: r, owner, handle, viewer, now, onChanged }: { request: BotRequest; owner: string; handle: string; viewer: ViewerSeat; now: number; onChanged: () => void }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const answer = async (option: string | null) => {
    const words = text.trim() || null;
    setBusy(option ?? "text");
    setError(null);
    try {
      await viewerBots.answer(owner, r.id, option ? { option, text: words } : { text: words });
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(null);
    }
  };
  if (!answersRequest(r, viewer)) {
    return (
      <div className="bot-arrive flex min-w-0 items-center gap-2 border-t border-line px-4 py-2.5 text-[12.5px] text-muted">
        <StateGlyph state="needs_you" word={false} className="shrink-0" />
        <span className="min-w-0 truncate">
          Waiting for <span className="text-fg/85">{r.for_user ? `@${r.for_user}` : "someone who can write here"}</span>
          <span className="text-subtle"> · {r.title}</span>
        </span>
        {r.deadline && <span className="ml-auto shrink-0 font-mono text-[11.5px] text-subtle">{until(r.deadline, now)}</span>}
      </div>
    );
  }
  return (
    <div className="bot-arrive border-t border-line px-4 py-3.5">
      <div className="flex items-start gap-2">
        <StateGlyph state="needs_you" word={false} className="mt-[3px] shrink-0" />
        <div className="min-w-0 flex-1">
          <p className="text-[13.5px] font-medium text-fg">{r.title}</p>
          {r.body && <Markdown source={r.body} className="mt-0.5 text-[13px] text-muted" />}
        </div>
        {r.deadline && <span className="shrink-0 font-mono text-[11.5px] text-subtle">{until(r.deadline, now)}</span>}
      </div>
      <div className="mt-3 flex flex-wrap items-center gap-2 pl-[22px]">
        {r.options.map((o) => (
          <button
            key={o.id}
            type="button"
            disabled={busy !== null}
            onClick={() => answer(o.id)}
            className={`inline-flex h-7 items-center rounded-lg px-2.5 text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 ${
              o.primary ? "bg-fg text-bg hover:opacity-90" : "border border-line text-fg/85 hover:border-line-2 hover:text-fg"
            }`}
          >
            {busy === o.id ? <Busy on>{o.label}…</Busy> : o.label}
          </button>
        ))}
      </div>
      <form
        className="mt-2.5 ml-[22px] flex items-center gap-1.5 rounded-lg border border-line bg-bg/40 pr-1 pl-2.5 transition-colors focus-within:border-line-2"
        onSubmit={(e) => {
          e.preventDefault();
          if (text.trim() && wordsAnswer(r)) void answer(null);
        }}
      >
        <input
          value={text}
          onChange={(e) => setText(e.target.value)}
          aria-label={`Answer @${handle} in words`}
          placeholder={wordsPlaceholder(r, handle)}
          className="h-8 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
        />
        <button type="submit" disabled={!text.trim() || busy !== null || !wordsAnswer(r)} aria-label="Send" className="grid size-6 max-sm:size-9 place-items-center rounded-md bg-fg text-bg transition disabled:opacity-30 outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <ArrowUp className="size-3.5" />
        </button>
      </form>
      {error && <p className="mt-2 ml-[22px] text-[12px] text-danger">{error}</p>}
    </div>
  );
}

/** A message to the bot from the card: a steer while it works (it reads it after the current step), a new turn once it's done. */
function SmallComposer({ session: s, going, onChanged }: { session: SessionView; going: boolean; onChanged: () => void }) {
  const [text, setText] = useState("");
  const [state, setState] = useState<"idle" | "sending" | "sent" | string>("idle");
  const send = async () => {
    const message = text.trim();
    if (!message) return;
    setState("sending");
    try {
      await viewerBots.message(s.owner, s.handle, s.id, { message, key: newKey() });
      setText("");
      setState("sent");
      onChanged();
    } catch (e) {
      setState(e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <div>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void send();
        }}
        className="flex items-center gap-1.5 rounded-lg border border-line bg-bg/40 pr-1 pl-2.5 transition-colors focus-within:border-line-2"
      >
        <input
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            if (state === "sent") setState("idle");
          }}
          aria-label={`Message @${s.handle}`}
          placeholder={going ? `Message @${s.handle} · it reads this after the current step` : `Ask @${s.handle} for more`}
          className="h-8 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle"
        />
        <button type="submit" disabled={!text.trim() || state === "sending"} aria-label="Send" className="grid size-6 max-sm:size-9 place-items-center rounded-md bg-fg text-bg transition disabled:opacity-30 outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
          <ArrowUp className="size-3.5" />
        </button>
      </form>
      {state === "sent" && <p className="bot-arrive mt-1.5 text-[12px] text-subtle">{going ? "Sent. It picks this up after the current step." : "Sent."}</p>}
      {state !== "idle" && state !== "sending" && state !== "sent" && <p className="mt-1.5 text-[12px] text-danger">{state}</p>}
    </div>
  );
}
