import { useReducedMotion } from "@roll/brand";
import { useSyncExternalStore } from "react";
import { clock } from "@/lib/bot-state";

// One ticker for every running clock on the page: a second's interval while any clock is shown
// and the tab is visible, none otherwise.
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setInterval> | undefined;
let now = Math.floor(Date.now() / 1000);
const tick = () => {
  now = Math.floor(Date.now() / 1000);
  listeners.forEach((l) => l());
};
const run = () => {
  clearInterval(timer);
  timer = undefined;
  if (listeners.size && (typeof document === "undefined" || document.visibilityState !== "hidden")) {
    tick();
    timer = setInterval(tick, 1000);
  }
};
let watching = false;
function subscribe(l: () => void) {
  listeners.add(l);
  if (!watching && typeof document !== "undefined") {
    watching = true;
    document.addEventListener("visibilitychange", run);
  }
  if (listeners.size === 1) run();
  return () => {
    listeners.delete(l);
    if (!listeners.size) run();
  };
}

/** The time now in Unix seconds, ticking once a second while `running`; `fallback` (the page's `now`) on the server. */
export function useNow(running: boolean, fallback: number): number {
  const live = useSyncExternalStore(
    running ? subscribe : noop,
    () => (running ? now : 0),
    () => 0,
  );
  return running && live ? live : fallback;
}
const noop = () => () => {};

/**
 * An elapsed time in Geist Mono (`0:05`, `4:12`): counting from `from` while `running`, held at
 * `to` once it stopped. The digits roll as they change.
 */
export function Clock({ from, to, running, now: fallback, className = "" }: { from: number; to?: number | null; running: boolean; now: number; className?: string }) {
  const t = useNow(running, fallback);
  const end = running ? t : (to ?? fallback);
  const text = clock(end - from);
  return (
    <span className={`font-mono text-[12px] tabular-nums ${className}`} aria-label={`${text} elapsed`}>
      <RollingText text={text} />
    </span>
  );
}

const DIGITS = "0123456789";

/**
 * Text whose digits roll to their new value (a vertical slide, 200 ms, out-expo) instead of
 * jumping; everything else in it stays put. Reduced motion: it's set.
 */
export function RollingText({ text }: { text: string }) {
  const reduced = useReducedMotion();
  if (reduced) return <span aria-hidden>{text}</span>;
  return (
    <span aria-hidden className="inline-flex">
      {[...text].map((ch, i) =>
        DIGITS.includes(ch) ? (
          <span key={`${text.length - i}`} className="relative inline-block h-[1.2em] overflow-hidden leading-[1.2em]">
            <span className="invisible">0</span>
            <span className="bot-digit absolute inset-x-0 top-0 flex flex-col" style={{ transform: `translateY(-${Number(ch) * 1.2}em)` }}>
              {[...DIGITS].map((d) => (
                <span key={d} className="block h-[1.2em] text-center">
                  {d}
                </span>
              ))}
            </span>
          </span>
        ) : (
          // The same box as a digit's, so a colon or a separator sits on the digits' line.
          <span key={`${text.length - i}`} className="inline-block h-[1.2em] leading-[1.2em] whitespace-pre">
            {ch}
          </span>
        ),
      )}
    </span>
  );
}

/** A count in Geist Mono that rolls when it changes (a stat, a "3 / 8"). */
export function RollingNumber({ value, className = "" }: { value: number; className?: string }) {
  const text = value.toLocaleString("en-US");
  return (
    <span className={`font-mono tabular-nums ${className}`}>
      <span className="sr-only">{text}</span>
      <RollingText text={text} />
    </span>
  );
}

/**
 * How long until `at` (Unix seconds), counting down once a second in Geist Mono: "0:32". At zero
 * it says "now" (what's waiting goes on as soon as the server sees the time has come).
 */
export function Countdown({ at, className = "" }: { at: number; className?: string }) {
  const t = useNow(true, Math.floor(Date.now() / 1000));
  const left = at - t;
  if (left <= 0) return <span className={className}>now</span>;
  const text = clock(left);
  return (
    <span className={`font-mono text-[0.95em] tabular-nums ${className}`} aria-label={`in ${text}`}>
      in <RollingText text={text} />
    </span>
  );
}
