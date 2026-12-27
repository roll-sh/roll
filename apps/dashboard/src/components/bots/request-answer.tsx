import { ArrowUp } from "lucide-react";
import { useState, type KeyboardEvent, type ReactNode } from "react";
import { Markdown } from "@/components/code/markdown";
import { ApiError } from "@/lib/code-call";
import { viewerBots, type BotRequest, type RequestAnswer } from "@/lib/bots-api";
import { approvalOf, wordsAnswer, wordsPlaceholder } from "@/lib/bot-state";
import { manageOf } from "@/lib/bot-together";
import { TeammateHead } from "./teammate-head";
import { errorText } from "@/lib/error-text";
import { Busy } from "./session-parts";
import { dropInboxItem } from "@/lib/bots-inbox";
import { afterManage, afterPlaced, putTeamAnswer } from "@/lib/bots-team";
import { DecideThere, isPlatformAsk, OpenRequest, PlatformWords, useMayAnswer, WaitsFor } from "./platform-card";
import { optionsOf } from "@/lib/bot-platform";

/**
 * A bot's request answered in place, the one way everywhere it shows (Needs you, the session, the
 * chat, the tracking comment): its words (an approval says what the bot wants to run or change),
 * its choices, a line for words, and why an answer didn't go. Every answer goes through the bots
 * answer route; the provider's own question or approval (`thread_request`) is sent on to the
 * bot's thread from there.
 */

/** An answer that didn't go, in words: someone was first, it ran out, the bot's home is away, or it isn't this person's to answer. */
export function answerError(e: unknown): string {
  if (e instanceof ApiError) {
    const code = (e.body as { code?: string } | null)?.code;
    // The server's own words say what to do: answer again once the home is back, or that it's gone.
    if (code === "home_offline" || code === "not_sent" || code === "home_gone" || code === "bad_option" || code === "see_it_in_roll") return e.message;
    if (code === "answered") return "Someone answered it already.";
    if (e.status === 410) return "It expired before it was answered.";
    if (e.status === 404) return "It isn't yours to answer any more.";
  }
  return errorText(e);
}

export interface Answering {
  request: BotRequest;
  text: string;
  setText: (t: string) => void;
  /** The option being sent, `"text"` for words alone, or null. */
  busy: string | null;
  error: string | null;
  /** The refusal's code, when the server gave one (`fresh_factor_required`: decide it on the approvals page). */
  errorCode: string | null;
  answer: (option: string | null, said: string) => Promise<void>;
  /** A choice's number key on the focused card. */
  onKey: (e: KeyboardEvent<HTMLElement>) => void;
}

/** A reply from the chat box and one from a card both clear Needs you once accepted. */
export async function submitAnswer(owner: string, r: BotRequest, body: RequestAnswer) {
  const saved = await viewerBots.answer(owner, r.id, body);
  putTeamAnswer(saved);
  dropInboxItem(r.id);
  if (r.manage && body.option === "approve") void afterManage(owner, r.manage);
  const place = saved.answer?.place;
  if (place && "made" in place && place.made?.bot) void afterPlaced(place.made.bot);
  return saved;
}

/** The provider can report an exact match for a choice as its option id even when typed. */
export function answerText(r: BotRequest) {
  const label = r.options.find((o) => o.id === r.answer?.option)?.label;
  return [label, r.answer?.text].filter(Boolean).join(": ");
}

/** Sandbox decisions act on the machine directly. Show the observed state, including failures. */
export function sandboxOutcome(r: BotRequest): string | null {
  if (!r.sandbox || r.state === "open") return null;
  if (r.state === "expired") return "Expired. No change was made.";
  if (r.state === "withdrawn") return "Request withdrawn.";
  if (r.answer?.option !== "approve") return "Declined. No change was made.";
  const result = r.answer.sandbox;
  if (result?.error) return result.error;
  if (!result?.status) return "Approved. Check the sandbox for its current status.";
  const status = result.image_pending ? "image update in progress" : result.status.replaceAll("_", " ");
  return [r.sandbox === "create" && result.id, `${status} at approval`].filter(Boolean).join(" · ");
}

/** A receipt for these exact words, including the follow-up for a report question. */
export function confirmedAnswer(requests: readonly BotRequest[] | undefined, id: string, text: string) {
  const saved = requests?.find((r) => r.id === id);
  return saved?.state === "answered" && (saved.thread_request || saved.answer?.turn) && answerText(saved) === text ? saved : null;
}

/** Cards answered only by their own buttons: never a number key or a bare option. */
const ownButtons = (r: BotRequest) => !!(r.sandbox || r.platform || r.profile_secret || r.profile_connect || r.github || r.place || r.profile_confirm || r.org);

/** What a choice says, on its button and in the record of the answer: a call's is Yes or No. */
export const choiceLabel = (r: BotRequest, o: BotRequest["options"][number]) => (r.platform ? (o.id === "approve" ? "Yes" : o.id === "decline" ? "No" : o.label) : o.label);

/** Answering `r` as `owner`'s bot: `onAnswered` gets what was sent, in words ("Approve", "Keep it: “why”"). */
export function useAnswer(r: BotRequest, owner: string, onAnswered: (said: string, saved: BotRequest) => void, onFailed?: () => void): Answering {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [errorCode, setErrorCode] = useState<string | null>(null);
  const answer = async (option: string | null, said: string) => {
    if (busy) return;
    const words = text.trim() || null;
    setBusy(option ?? "text");
    setError(null);
    setErrorCode(null);
    try {
      const saved = await submitAnswer(owner, r, option ? { option, text: words } : { text: words });
      onAnswered(sandboxOutcome(saved) ?? (words && option ? `${said}: “${words}”` : said), saved);
    } catch (e) {
      onFailed?.();
      setError(answerError(e));
      setErrorCode(e instanceof ApiError ? ((e.body as { code?: string } | null)?.code ?? null) : null);
      setBusy(null);
    }
  };
  const onKey = (e: KeyboardEvent<HTMLElement>) => {
    // A card whose answers are its own buttons (a yes to a call, a secret, a pick) never takes a key.
    if (ownButtons(r) || e.target instanceof HTMLInputElement || e.metaKey || e.ctrlKey || e.altKey) return;
    const n = Number(e.key);
    const o = Number.isInteger(n) && n >= 1 ? r.options[n - 1] : undefined;
    if (!o) return;
    e.preventDefault();
    void answer(o.id, choiceLabel(r, o));
  };
  return { request: r, text, setText, busy, error, errorCode, answer, onKey };
}

/** What a yes is for is all in sight: a long line in a code block wraps, never scrolls away. */
const whole = "[&_pre]:whitespace-pre-wrap";

/**
 * What it asks. An approval is worded as what it is: what the bot wants to run (the command in
 * mono) or change (its files), and why it says it needs to; a bot's change to another bot that
 * needs the person's yes (§4.4) names the bot it would change, with its head, and what changes;
 * anything else, and a change these words don't know, is the server's title and body.
 */
export function RequestWords({ request: r, handle, owner, size = "card" }: { request: BotRequest; handle: string; owner?: string; size?: "card" | "inline" }) {
  const head = size === "card" ? "text-[14px] leading-snug" : "text-[13.5px]";
  if (isPlatformAsk(r)) return <PlatformWords request={r} size={size} />;
  if (r.sandbox)
    return (
      <>
        <p className={`${head} font-medium text-pretty wrap-anywhere text-fg`}>{r.title}</p>
        <p className="mt-1 text-[13px] leading-relaxed whitespace-pre-line text-muted">{r.body}</p>
      </>
    );
  const m = manageOf(r);
  if (m)
    return (
      <div className="flex items-start gap-3">
        {owner && (
          <span className="mt-0.5 shrink-0">
            <TeammateHead owner={owner} handle={m.target} size={28} />
          </span>
        )}
        <div className="min-w-0">
          <p className={`${head} font-medium text-pretty text-fg`}>{m.title}</p>
          {m.change && <p className="mt-0.5 text-[13px] text-muted">{m.change}</p>}
          <Markdown source={r.body || "Nothing changes unless you approve."} className={`mt-1 text-muted ${whole}`} />
        </div>
      </div>
    );
  // Only the bot's thread asks to run or change something; any other approval's title says what it is.
  const a = r.thread_request ? approvalOf(r) : null;
  if (!a)
    return (
      <>
        <p className={`${head} font-medium text-pretty text-fg`}>{r.title}</p>
        {r.body && <Markdown source={r.body} className={`mt-1 text-muted ${whole}`} />}
      </>
    );
  const asks = a.command ? `@${handle} wants to run` : a.files.length ? `@${handle} wants to change ${a.files.length === 1 ? "a file" : `${a.files.length} files`}` : `@${handle} asks to go ahead`;
  return (
    <>
      <p className={`${head} font-medium text-pretty text-fg`}>{asks}</p>
      {a.command ? (
        <pre className="scroll-fade-x mt-2 max-h-40 overflow-auto rounded-lg border border-line bg-bg/60 px-3 py-2 font-mono text-[12px] leading-relaxed whitespace-pre text-fg/90">{a.command}</pre>
      ) : a.files.length ? (
        <ul className="mt-2 space-y-0.5 rounded-lg border border-line bg-bg/60 px-3 py-2 font-mono text-[12px] text-fg/90">
          {a.files.map((f) => (
            <li key={f} className="truncate" title={f}>
              {f}
            </li>
          ))}
        </ul>
      ) : (
        <Markdown source={a.what} className="mt-1 text-[13px] text-muted" />
      )}
      {a.why && <p className="mt-1.5 text-[12.5px] text-muted">Why: {a.why}</p>}
    </>
  );
}

const DENIALS: ReadonlySet<string> = new Set(["decline", "cancel"]);

/**
 * Its choices as buttons, the primary one filled. An approval's go-aheads come first ("Approve" the
 * one press), its denials after a gap and told apart: "Deny" lets it try another way, "Deny and
 * stop" ends its turn (in danger). `after` sits at the row's end (links to the session or plan).
 */
export function RequestChoices({ answering: x, keys = false, after, size = "card" }: { answering: Answering; keys?: boolean; after?: ReactNode; size?: "card" | "inline" }) {
  const r = x.request;
  // A platform card only its own person answers (or an admin, the operator's own).
  const may = useMayAnswer(r);
  if (!may) return <div className="flex flex-wrap items-center gap-2"><WaitsFor request={r} />{after}</div>;
  const h = size === "card" ? "h-8 px-3" : "h-7 px-2.5";
  // A bot's change to bots is a yes or a no: Approve is the one press, and Decline ends nothing.
  const manage = !!manageOf(r) || !!r.sandbox || !!r.platform || !!r.place || !!r.profile_secret || !!r.profile_connect || !!r.profile_confirm || !!r.github || !!r.org;
  const approval = r.kind === "approval" && !manage;
  const label = (o: BotRequest["options"][number]) => choiceLabel(r, o);
  const button = (o: BotRequest["options"][number], i: number) => {
    const stop = (approval && o.id === "cancel") || (r.sandbox === "delete" && o.id === "approve");
    return (
      <button
        key={o.id}
        type="button"
        disabled={x.busy !== null}
        onClick={() => void x.answer(o.id, label(o))}
        title={approval && o.id === "decline" ? "It doesn't run this, and tries another way" : approval && stop ? "It doesn't run this, and its turn ends" : undefined}
        className={`inline-flex ${h} items-center gap-2 rounded-lg text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-50 max-sm:min-h-9 ${
          stop ? "border border-danger/40 text-danger hover:border-danger/70" : o.primary || (manage && o.id === "approve") ? "bg-fg text-bg hover:opacity-90" : "border border-line text-fg/85 hover:border-line-2 hover:text-fg"
        }`}
      >
        {x.busy === o.id ? <Busy on>{label(o)}…</Busy> : label(o)}
        {keys && !ownButtons(r) && r.options.length > 1 && i < 9 && (
          <kbd aria-hidden className={`hidden font-mono text-[10.5px] font-normal opacity-0 transition-opacity duration-150 group-focus-within/card:opacity-60 sm:inline ${o.primary ? "text-bg" : "text-subtle"}`}>
            {i + 1}
          </kbd>
        )}
      </button>
    );
  };
  // A profile secret is saved from its own field, never by a bare "Save".
  // A connection is answered by signing in on its own card, never by a bare "Connected".
  const go = optionsOf(r).map((o, i) => [o, i] as const).filter(([o]) => (!approval || !DENIALS.has(o.id)) && !(r.profile_secret && o.id === "saved") && !(r.profile_connect && o.id === "connected"));
  const no = approval ? r.options.map((o, i) => [o, i] as const).filter(([o]) => DENIALS.has(o.id)) : [];
  return (
    <div className="flex flex-wrap items-center gap-2">
      {isPlatformAsk(r) && <OpenRequest request={r} className={`inline-flex ${h} items-center rounded-lg text-[12.5px] font-medium transition outline-none focus-visible:ring-2 focus-visible:ring-accent/70 max-sm:min-h-9`} />}
      {go.map(([o, i]) => button(o, i))}
      {no.length > 0 && (
        <span role="group" aria-label="Deny" className="flex flex-wrap items-center gap-2 sm:ml-2 sm:border-l sm:border-line sm:pl-4">
          {no.map(([o, i]) => button(o, i))}
        </span>
      )}
      {after}
    </div>
  );
}

/** What the two denials do, said once under them when both are offered. */
export function DenialNote({ request: r }: { request: BotRequest }) {
  if (r.kind !== "approval" || !r.options.some((o) => o.id === "decline") || !r.options.some((o) => o.id === "cancel")) return null;
  return <p className="mt-2 text-[11.5px] text-subtle">Deny: it tries another way. Deny and stop: its turn ends.</p>;
}

/** The line for words: an answer on its own, or a note with a choice (an approval's or whose plan pays). */
export function RequestWordsBox({ answering: x, handle, className = "" }: { answering: Answering; handle: string; className?: string }) {
  const r = x.request;
  // A yes or a no to a bot's change to bots, a sandbox or a platform call takes no words.
  if (manageOf(r) || r.sandbox || r.platform || r.place || r.profile_secret || r.profile_connect || r.profile_confirm || r.github || r.org)
    return x.error ? (
      <p role="alert" className="mt-2 text-[12px] text-danger">
        {x.error}
        {r.platform && <DecideThere approval={r.platform.approval} code={x.errorCode} />}
      </p>
    ) : null;
  return (
    <>
      <form
        className={`flex items-center gap-1.5 rounded-lg border border-line bg-bg/40 pr-1 pl-2.5 transition-colors focus-within:border-line-2 ${className}`}
        onSubmit={(e) => {
          e.preventDefault();
          const words = x.text.trim();
          if (words && wordsAnswer(r)) void x.answer(null, `“${words}”`);
        }}
      >
        <input
          value={x.text}
          onChange={(e) => x.setText(e.target.value)}
          aria-label={`Answer @${handle} in words`}
          placeholder={wordsPlaceholder(r, handle)}
          className="h-8 min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-subtle max-sm:h-9"
        />
        {wordsAnswer(r) && (
          <button type="submit" disabled={!x.text.trim() || x.busy !== null} aria-label="Send" className="grid size-6 place-items-center rounded-md bg-fg text-bg transition outline-none focus-visible:ring-2 focus-visible:ring-accent/60 disabled:opacity-30 max-sm:size-9">
            {x.busy === "text" ? <span className="size-1.5 animate-pulse rounded-full bg-bg motion-reduce:animate-none" /> : <ArrowUp className="size-3.5" />}
          </button>
        )}
      </form>
      {x.error && (
        <p role="alert" className="mt-2 text-[12px] text-danger">
          {x.error}
        </p>
      )}
    </>
  );
}
