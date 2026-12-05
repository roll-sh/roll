import { HorizonMark } from "@roll/brand";
import { ArrowUp, Check, CornerDownLeft } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { answerFor, suggestions } from "@/lib/ask";
import type { Jump } from "@/lib/jump";
import { useMarkActions, useMarkState } from "./mark-state";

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
 * Ask roll; in the dashboard's ⌘K palette, also go places: `jumps` lists the places a query names
 * (lib/jump.ts), ↑ ↓ pick one, Enter opens it, and the last row asks roll instead.
 */
export function AskPanel({
  autoFocus = false,
  jumps,
  onJump,
  onEscape,
}: {
  autoFocus?: boolean;
  jumps?: (query: string) => Jump[];
  onJump?: (jump: Jump) => void;
  /** The palette closes on Escape, list open or not (the dialog's own Escape waits while the list is open). */
  onEscape?: () => void;
}) {
  const { state } = useMarkState();
  const { phase, question, steps, step, text, ask, reset } = useAsk();
  const [value, setValue] = useState("");
  const [active, setActive] = useState(0);
  const list = useId();
  const busy = phase === "thinking" || phase === "answering";
  const found = jumps && phase === "idle" ? jumps(value) : [];
  // Nothing typed: the places are the recent ones, with nothing to ask yet.
  const empty = !value.trim();
  // The places, then "Ask roll" as the last row.
  const rows = found.length ? found.length + (empty ? 0 : 1) : 0;
  const pick = Math.min(active, Math.max(rows - 1, 0));

  const submit = (q: string) => {
    if (busy) return;
    ask(q);
    setValue("");
  };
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
          if (pick < found.length) onJump?.(found[pick]);
          else submit(value);
        }}
        className="flex items-center gap-3 rounded-2xl border border-line-2 bg-panel/80 py-2 pr-2 pl-3 shadow-[0_8px_40px_-12px_rgba(0,0,0,0.6)] backdrop-blur focus-within:border-subtle"
      >
        <HorizonMark state={state} size={28} interactive={false} />
        <input
          autoFocus={autoFocus}
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setActive(0);
          }}
          onKeyDown={(e) => {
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
            setActive((pick + (e.key === "ArrowDown" ? 1 : rows - 1)) % rows);
          }}
          {...(jumps ? { role: "combobox", "aria-expanded": rows > 0, "aria-controls": list, "aria-activedescendant": rows ? `${list}-${pick}` : undefined, "aria-label": "Go to or ask" } : {})}
          placeholder={busy ? "roll is thinking…" : jumps ? "Go to a project, a resource or a page, or ask roll" : "Ask roll anything about your infrastructure"}
          disabled={busy}
          className="min-w-0 flex-1 bg-transparent text-[15px] outline-none placeholder:text-subtle disabled:opacity-60"
        />
        <button
          type="submit"
          disabled={busy || !value.trim()}
          aria-label="Ask"
          className="grid size-8 place-items-center rounded-lg bg-fg text-bg transition disabled:opacity-25"
        >
          <ArrowUp className="size-4" strokeWidth={2.5} />
        </button>
      </form>

      {rows > 0 ? (
        <>
          <ul id={list} role="listbox" aria-label={empty ? "Recent" : "Places"} className="rise mt-3 rounded-2xl border border-line bg-panel/80 p-1.5 text-left backdrop-blur">
            {empty && <li role="presentation" className="px-3 pt-1.5 pb-1 text-[11px] font-medium text-muted">Recent</li>}
            {[...found.map((j) => ({ key: j.id, label: j.label, hint: j.hint, go: () => onJump?.(j) })), ...(empty ? [] : [{ key: "ask", label: `Ask roll “${value.trim()}”`, hint: "", go: () => submit(value) }])].map((r, i) => (
              <li
                key={r.key}
                id={`${list}-${i}`}
                role="option"
                aria-selected={i === pick}
                onMouseEnter={() => setActive(i)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={r.go}
                className={`flex cursor-pointer items-center justify-between gap-3 rounded-lg px-3 py-2 text-[13.5px] ${i === pick ? "bg-fg/[0.06] text-fg" : "text-muted"}`}
              >
                <span className="min-w-0 truncate">{r.label}</span>
                <span className="flex shrink-0 items-center gap-2 text-[12px] text-muted">
                  {r.hint}
                  {i === pick && <CornerDownLeft className="size-3.5" aria-hidden />}
                </span>
              </li>
            ))}
          </ul>
          {empty && pills}
        </>
      ) : phase === "idle" ? (
        pills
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
