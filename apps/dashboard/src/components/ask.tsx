import { HorizonMark } from "@roll/brand";
import { ArrowUp, Check, CornerDownLeft } from "lucide-react";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { answerFor, suggestions } from "@/lib/ask";
import type { Jump } from "@/lib/jump";
import { askButton, askInput, askLine, goOnly, goOrAsk } from "./ask-line";
import { useMarkActions, useMarkState } from "./mark-state";
import type { Typed } from "./palette";

type Phase = "idle" | "thinking" | "answering" | "done";

const STEP_MS = 950;
const CHARS_PER_TICK = 2;
const TICK_MS = 16;

/** Drives the simulated assistant and the shared logo state: thinking → (stream) → success. */
export function useAsk() {
  const { setState, play } = useMarkActions();
  const [phase, setPhase] = useState<Phase>("idle");
  const [question, setQuestion] = useState("");
  const [steps, setSteps] = useState<string[]>([]);
  const [step, setStep] = useState(0);
  const [text, setText] = useState("");
  const timers = useRef<ReturnType<typeof setTimeout>[]>([]);

  const clear = useCallback(() => {
    timers.current.forEach(clearTimeout);
    timers.current = [];
  }, []);

  useEffect(() => clear, [clear]);

  const ask = useCallback(
    (q: string) => {
      const prompt = q.trim();
      if (!prompt) return;
      clear();
      const reply = answerFor(prompt);
      setQuestion(prompt);
      setSteps(reply.steps);
      setStep(0);
      setText("");
      setPhase("thinking");
      setState("thinking");

      reply.steps.forEach((_, i) => timers.current.push(setTimeout(() => setStep(i + 1), STEP_MS * (i + 1))));
      const streamAt = STEP_MS * (reply.steps.length + 0.4);
      timers.current.push(setTimeout(() => setPhase("answering"), streamAt));
      const ticks = Math.ceil(reply.answer.length / CHARS_PER_TICK);
      for (let i = 1; i <= ticks; i++) {
        timers.current.push(
          setTimeout(() => setText(reply.answer.slice(0, i * CHARS_PER_TICK)), streamAt + i * TICK_MS),
        );
      }
      timers.current.push(
        setTimeout(
          () => {
            setPhase("done");
            play([["success", 1600]]);
          },
          streamAt + ticks * TICK_MS + 80,
        ),
      );
    },
    [clear, play, setState],
  );

  const reset = useCallback(() => {
    clear();
    setPhase("idle");
    setQuestion("");
    setText("");
    setSteps([]);
    setState("idle");
  }, [clear, setState]);

  return { phase, question, steps, step, text, ask, reset };
}

/**
 * Who the palette's one line asks instead of roll (a bot picked from the list, docs/code/bots.md
 * §10.2.13): its chip sits before the text, Enter sends the line to it, and Escape or Backspace on
 * an empty line goes back to the list.
 */
export interface AskTo {
  /** What sits before the text: the bot's face and handle. */
  chip: ReactNode;
  /** "@rev": the field's name and placeholder. */
  name: string;
  /** Send the line; rejects with why it couldn't. */
  send: (text: string) => Promise<void>;
  clear: () => void;
  /** What the line starts with: the words typed after "@rev " before it was picked. */
  draft?: string;
}

/** What the list is kept to ("Postgres"): its chip sits before the text, and Backspace on an empty line lets go of it. */
export interface KeptTo {
  chip: ReactNode;
  /** The field's name and placeholder. */
  name: string;
  hint: string;
  clear: () => void;
  /** It was chosen in the list, so Escape goes back there too. Where the list opened with it, Escape closes. */
  chosen: boolean;
}

/**
 * Ask roll; in the dashboard's ⌘K palette, also go places: `jumps` lists the places a query names
 * (lib/jump.ts), ↑ ↓ pick one, Enter opens it, and the last row asks roll instead. A row may lead
 * with a picture (`icon`: a bot's face); with `to`, the line asks that bot instead of roll.
 */
export function AskPanel({
  autoFocus = false,
  jumps,
  onAsk,
  onJump,
  onEscape,
  icon,
  to = null,
  kept = null,
  heading = "Recent",
  typed,
  onHere,
  settled = () => true,
}: {
  autoFocus?: boolean;
  /** What was typed before this was here: it starts with that. */
  typed?: RefObject<Typed>;
  /** It has the keyboard now. */
  onHere?: () => void;
  /** Whether what a query names is known: until then Enter waits, or it would open something else. */
  settled?: (query: string) => boolean;
  jumps?: (query: string) => Jump[];
  onJump?: (jump: Jump) => void;
  /** The palette closes on Escape, list open or not (the dialog's own Escape waits while the list is open). */
  onEscape?: () => void;
  /** What leads a row, if anything: rows without one keep its room so the names line up. */
  icon?: (jump: Jump) => ReactNode;
  /** Over what's listed before anything is typed. */
  heading?: string;
  /** Ask this one instead of roll. */
  to?: AskTo | null;
  /** List only these, and ask nobody. */
  kept?: KeptTo | null;
  /** Where a question goes (the palette: the agents), or `null` where there's nobody to ask: it only
   *  goes places then. Without it the panel is the landing page's demonstration and answers from its
   *  script; the dashboard never shows that. */
  onAsk?: ((q: string) => void) | null;
}) {
  const { state } = useMarkState();
  const { phase, question, steps, step, text, ask, reset } = useAsk();
  const [value, setValue] = useState(to?.draft ?? "");
  const [active, setActive] = useState(0);
  const [sending, setSending] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  const list = useId();
  // Enter was pressed before what it opens was known.
  const [entered, setEntered] = useState(false);
  const toName = to?.name ?? kept?.name ?? null;
  const asked = useRef(toName);
  // As its field takes the focus from the one that stood here, so no letter falls between them.
  useLayoutEffect(() => {
    const before = typed?.current;
    if (before?.text) {
      setValue(before.text);
      setEntered(before.enter);
    }
    if (before) typed.current = { text: "", enter: false };
    onHere?.();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, as it takes over
  }, []);
  useEffect(() => {
    // A new one to ask (or back to the list): a fresh line (or what was typed for it), the caret in it.
    if (asked.current !== toName) setValue(to?.draft ?? "");
    asked.current = toName;
    setFailed(null);
    setActive(0);
    input.current?.focus();
    // The chip coming or going re-lays the line out; keep the caret in it once that's done.
    const f = requestAnimationFrame(() => input.current?.focus());
    return () => cancelAnimationFrame(f);
  }, [toName]);
  const busy = phase === "thinking" || phase === "answering" || sending;
  const found = jumps && phase === "idle" && !to ? jumps(value) : [];
  // Nothing typed: the places are the recent ones, with nothing to ask yet. A line that starts
  // with @ is looking for a bot: roll isn't asked that either.
  const empty = !value.trim();
  const forBot = value.trim().startsWith("@");
  // The places, then "Ask roll" as the last row (in the palette, even when no place matches: what was
  // typed goes to the agents, never to a scripted answer).
  const asks = onAsk !== null && !empty && !forBot && !kept;
  const rows = found.length || (onAsk && asks) ? found.length + (asks ? 1 : 0) : 0;
  const pick = Math.min(active, Math.max(rows - 1, 0));

  const submit = (q: string) => {
    if (busy || kept) return;
    if (to) {
      if (!q.trim()) return;
      setSending(true);
      setFailed(null);
      to.send(q.trim()).then(
        () => setSending(false),
        (e: unknown) => {
          setSending(false);
          setFailed(e instanceof Error ? e.message : String(e));
          requestAnimationFrame(() => input.current?.focus());
        },
      );
      return;
    }
    if (onAsk !== undefined) {
      if (q.trim()) onAsk?.(q.trim());
      return;
    }
    ask(q);
    setValue("");
  };
  const go = () => {
    // One picked with the arrows is meant as it stands.
    if (!to && !empty && !active && !settled(value)) return setEntered(true);
    setEntered(false);
    if (pick < found.length) onJump?.(found[pick]);
    else submit(value);
  };
  const ready = settled(value);
  useEffect(() => {
    if (entered && ready) go();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once what it waits for is here
  }, [entered, ready]);
  const leads = icon ? found.map(icon) : [];
  const anyLead = leads.some(Boolean);
  const pills = (
    <div className="mt-3 flex flex-wrap justify-center gap-2">
      {suggestions.map((s) => (
        <button
          key={s}
          onClick={() => submit(s)}
          className="rounded-full border border-line bg-panel/80 px-3 py-1 text-[13px] text-muted backdrop-blur transition hover:border-line-2 hover:text-fg"
        >
          {s}
        </button>
      ))}
    </div>
  );

  return (
    <div className="w-full max-w-xl">
      <form
        onSubmit={(e) => {
          e.preventDefault();
          go();
        }}
        className={askLine}
      >
        <HorizonMark state={state} size={28} interactive={false} />
        {(to ?? kept) && <span className="pop-in flex shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-fg/[0.04] py-0.5 pr-2 pl-1 text-[13px]">{(to ?? kept)?.chip}</span>}
        <input
          ref={input}
          autoFocus={autoFocus}
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setEntered(false);
            setActive(0);
          }}
          onKeyDown={(e) => {
            const back = to ?? kept;
            if (back && ((e.key === "Escape" && (to || kept?.chosen)) || (e.key === "Backspace" && !value)) && !sending) {
              e.preventDefault();
              // Escape here goes back one step, to the list; the dialog around it mustn't close too.
              e.stopPropagation();
              back.clear();
              return;
            }
            if (e.key === "Escape" && onEscape) {
              e.preventDefault();
              onEscape();
              return;
            }
            // Nothing typed, a recent place picked: Enter opens it (the send button is off, so the
            // form wouldn't submit).
            if (e.key === "Enter" && empty && pick < found.length) {
              e.preventDefault();
              onJump?.(found[pick]);
              return;
            }
            if (!rows || (e.key !== "ArrowDown" && e.key !== "ArrowUp")) return;
            e.preventDefault();
            const next = (pick + (e.key === "ArrowDown" ? 1 : rows - 1)) % rows;
            setActive(next);
            document.getElementById(`${list}-${next}`)?.scrollIntoView?.({ block: "nearest" });
          }}
          {...(to ? { "aria-label": `Ask ${to.name}` } : jumps ? { role: "combobox", "aria-expanded": rows > 0, "aria-controls": list, "aria-activedescendant": rows ? `${list}-${pick}` : undefined, "aria-label": (kept ?? (onAsk === null ? goOnly : goOrAsk)).name } : {})}
          placeholder={to ? `Ask ${to.name} to…` : kept ? kept.hint : busy ? "roll is thinking…" : onAsk === null ? goOnly.hint : jumps ? goOrAsk.hint : "Ask roll anything about your infrastructure"}
          disabled={busy}
          className={askInput}
        />
        <button
          type="submit"
          disabled={busy || !value.trim()}
          aria-label={onAsk === null || kept ? "Go" : "Ask"}
          className={`${askButton} transition disabled:opacity-25`}
        >
          <ArrowUp className="size-4" strokeWidth={2.5} />
        </button>
      </form>

      {entered && (
        <p role="status" className="shimmer mt-3 px-3 text-[12.5px] text-muted">
          One moment…
        </p>
      )}
      {to ? (
        <div aria-live="polite" className="mt-3 min-h-5 px-3 text-left text-[12.5px]">
          {sending ? (
            <p className="shimmer text-muted">Starting a chat with {to.name}…</p>
          ) : failed ? (
            <p role="alert" className="text-danger">
              {failed}
            </p>
          ) : (
            <p className="text-subtle">
              Enter starts a chat and opens it · Esc goes back
            </p>
          )}
        </div>
      ) : rows > 0 ? (
        <>
          <ul id={list} role="listbox" aria-label={kept ? kept.name : empty ? heading : forBot ? "Bots" : "Places"} className="rise mt-3 max-h-[min(56dvh,30rem)] overflow-y-auto overscroll-contain rounded-2xl border border-line bg-panel/80 p-1.5 text-left backdrop-blur">
            {empty && !kept && <li role="presentation" className="px-3 pt-1.5 pb-1 text-[11px] font-medium text-muted">{heading}</li>}
            {!empty && !found.length && onAsk && (
              <li role="presentation" className="px-3 pt-1.5 pb-1 text-[11.5px] text-subtle">
                No place matches “{value.trim()}”.
              </li>
            )}
            {[...found.map((j, i) => ({ key: j.id, label: j.label, sub: "bot" in j ? j.bot.display_name : "", hint: j.hint, lead: leads[i] ?? null, go: () => onJump?.(j) })), ...(!asks ? [] : [{ key: "ask", label: onAsk ? `Ask the agents “${value.trim()}”` : `Ask roll “${value.trim()}”`, sub: "", hint: "", lead: null, go: () => submit(value) }])].map((r, i) => (
              <li
                key={r.key}
                id={`${list}-${i}`}
                role="option"
                aria-selected={i === pick}
                // Not as it scrolls by under a pointer that stands still.
                onMouseMove={() => i !== pick && setActive(i)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={r.go}
                className={`flex cursor-pointer items-center justify-between gap-3 rounded-lg px-3 py-2 text-[13.5px] ${i === pick ? "bg-fg/[0.06] text-fg" : "text-muted"}`}
              >
                <span className="flex min-w-0 items-center gap-2.5">
                  {anyLead && <span className="grid size-4 shrink-0 place-items-center">{r.lead}</span>}
                  <span className="truncate">{r.label}</span>
                  {r.sub && <span className="truncate text-[12.5px] text-subtle">{r.sub}</span>}
                </span>
                <span className="flex shrink-0 items-center gap-2 text-[12px] text-muted">
                  {r.hint}
                  {i === pick && <CornerDownLeft className="size-3.5" aria-hidden />}
                </span>
              </li>
            ))}
          </ul>
          {empty && onAsk === undefined && pills}
        </>
      ) : phase === "idle" ? (
        onAsk === undefined ? (
          pills
        ) : (
          !empty && !forBot && <p className="rise mt-3 rounded-2xl border border-line bg-panel/80 px-4 py-3 text-left text-[12.5px] text-subtle backdrop-blur">{kept ? "Nothing" : "No place"} matches “{value.trim()}”.</p>
        )
      ) : (
        <div className="rise mt-3 rounded-2xl border border-line bg-panel/80 p-4 text-left backdrop-blur">
          <p className="text-[13px] text-subtle">{question}</p>
          <ol className="mt-3 space-y-1.5">
            {steps.map((s, i) =>
              i > step ? null : (
                <li key={s} className="rise flex items-center gap-2 text-[13px]">
                  {i < step ? (
                    <Check className="size-3.5 text-ok" strokeWidth={3} />
                  ) : (
                    <span className="size-1.5 rounded-full bg-accent" />
                  )}
                  <span className={i < step ? "text-muted" : "shimmer"}>{s}</span>
                </li>
              ),
            )}
          </ol>
          {text && (
            <p className={`mt-3 text-[15px] leading-relaxed ${phase === "answering" ? "caret" : ""}`}>{text}</p>
          )}
          {phase === "done" && (
            <button onClick={reset} className="mt-3 text-[13px] text-subtle hover:text-fg">
              Ask something else
            </button>
          )}
        </div>
      )}
    </div>
  );
}
