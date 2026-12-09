import { useReducedMotion } from "@roll/brand";
import { CircleCheck, CircleDot, CirclePause, CircleStop, CircleX, LoaderCircle, MessageCircleQuestion, type LucideIcon } from "lucide-react";
import { useLayoutEffect, useRef, useState } from "react";
import type { DisplayState } from "@/lib/bots-api";
import { STATES } from "@/lib/bot-state";

const GLYPH: Record<DisplayState, { icon: LucideIcon; color: string }> = {
  thinking: { icon: LoaderCircle, color: "text-accent" },
  working: { icon: CircleDot, color: "text-accent" },
  needs_you: { icon: MessageCircleQuestion, color: "text-accent" },
  blocked: { icon: CirclePause, color: "text-muted" },
  done: { icon: CircleCheck, color: "text-muted" },
  failed: { icon: CircleX, color: "text-danger" },
  stopped: { icon: CircleStop, color: "text-muted" },
};

const WORD: Record<DisplayState, string> = {
  thinking: "text-fg/85",
  working: "text-fg/85",
  needs_you: "text-fg",
  blocked: "text-muted",
  done: "text-muted",
  failed: "text-danger",
  stopped: "text-muted",
};

function Icon({ state, className = "" }: { state: DisplayState; className?: string }) {
  const { icon: I, color } = GLYPH[state];
  // Thinking turns once every 1.6 s; Working's dot breathes. Nothing else moves.
  const motion = state === "thinking" ? "animate-[spin_1.6s_linear_infinite] motion-reduce:animate-none" : state === "working" ? "pulse-dot" : "";
  return <I aria-hidden className={`size-3.5 shrink-0 ${color} ${motion} ${className}`} strokeWidth={1.5} />;
}

/**
 * A session's state as one glyph of seven (docs/code/bots.md §1: lucide, 14 px, 1.5 stroke), with
 * its word beside it, or as its accessible name when `word` is off. Only Thinking and Working
 * move, and only they and Needs you use the accent. A change of state crossfades over 200 ms;
 * with reduced motion it swaps, and Thinking's circle holds still.
 */
export function StateGlyph({ state, word = true, label, className = "" }: { state: DisplayState; word?: boolean; label?: string; className?: string }) {
  const reduced = useReducedMotion();
  const [was, setWas] = useState<DisplayState | null>(null);
  const last = useRef(state);
  // Before paint: set after it, the new glyph showed whole for a frame, then vanished and faded in,
  // and the old one appeared a frame late.
  useLayoutEffect(() => {
    if (last.current === state) return;
    const from = last.current;
    last.current = state;
    if (reduced) return;
    setWas(from);
    const t = window.setTimeout(() => setWas(null), 220);
    return () => window.clearTimeout(t);
  }, [state, reduced]);
  const text = label ?? STATES[state].label;
  return (
    <span className={`inline-flex items-center gap-1.5 ${word ? "min-w-0" : "shrink-0"} ${className}`} role={word ? undefined : "img"} aria-label={word ? undefined : text}>
      <span className="relative grid size-3.5 shrink-0 place-items-center">
        {was && was !== state && <Icon key={`out-${was}`} state={was} className="bot-glyph-out absolute inset-0" />}
        <Icon key={state} state={state} className={was ? "bot-glyph-in" : ""} />
      </span>
      {word && <span className={`truncate transition-colors duration-200 ease-out motion-reduce:transition-none ${WORD[state]}`}>{text}</span>}
    </span>
  );
}
