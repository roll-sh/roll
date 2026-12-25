import { useEffect, useLayoutEffect, useMemo, useRef, type KeyboardEvent, type PointerEvent } from "react";
import { Bands, type Mark } from "./chart";
import { measured, none, type OrNone, type Series } from "./numbers";
import { bands, clockAt, dateAt, momentAt, ticks, together, trace } from "./trace";
import "./past.css";

type Props = {
  /** The stretch that's shown, in unix seconds. */
  from: number;
  to: number;
  /** What it can go back to in it. */
  start: number;
  end: number;
  at: number;
  /** Once the pointer lets go, or a key: `at` follows. */
  choose: (at: number) => void;
  /** With every move, for what's written beside it. */
  tell: (at: number) => void;
  numbers?: OrNone<Series>;
  marks: readonly Mark[];
  now: boolean;
  /** What's before the first moment it can go back to. */
  before?: string;
  /** Its numbers that say best when it was used, and their names: the first the server has is drawn. The last says that it goes in steps. */
  by: readonly (readonly [key: string, name: string, steps?: boolean])[];
};
/** A finger is no closer than a minute. What's typed is, and a key goes on from there. */
const minute = (s: number) => Math.round(s / 60) * 60;

/** A branch's past, to put a finger on. Moving through it draws nothing again: one line, and what's written about it. */
export function Past({ from, to, start, end, at, choose, tell, numbers, marks, now, before = "Not kept", by }: Props) {
  const root = useRef<HTMLDivElement>(null);
  const slider = useRef<HTMLDivElement>(null);
  const x = (t: number) => ((t - from) / (to - from)) * 100;
  const least = Math.max(from, start);
  const most = Math.min(to, end);
  const within = (t: number) => Math.max(least, Math.min(most, t));
  const there = useRef(at);

  const line = useMemo(() => {
    if (!numbers || numbers === none) return null;
    const found = by.find(([key]) => numbers.series[key]?.some((v) => v !== null));
    if (!found) return null;
    const [key, name, steps] = found;
    const values = numbers.series[key]!;
    // Before the first moment it can go back to, that's what there is to say.
    const first = Math.max(0, (least - from) / (to - from));
    const holes = bands(measured(numbers, [key])).flatMap((b) => {
      const [start, end] = [Math.max(first, b.from), b.from + b.width];
      return end > start ? [{ ...b, from: start, width: end - start, seconds: (end - start) * (to - from) }] : [];
    });
    return { name, holes, ...trace(values, Math.max(...values.map((v) => v ?? 0), 0.01) * 1.12, steps) };
  }, [numbers, by, from, to, least]);
  const days = useMemo(() => ticks(from, to), [from, to]);

  const show = (t: number) => {
    there.current = t;
    root.current!.style.setProperty("--at", x(t) + "%");
    const el = slider.current!;
    el.setAttribute("aria-valuenow", String(t));
    el.setAttribute("aria-valuetext", momentAt(t));
    tell(t);
  };
  useLayoutEffect(() => show(at));

  const point = (e: PointerEvent) => {
    const { left, width } = root.current!.getBoundingClientRect();
    show(within(minute(from + ((e.clientX - left) / width) * (to - from))));
  };
  // Held down, a key goes on without an address for each step.
  const settle = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(settle.current), []);
  const keys = (e: KeyboardEvent) => {
    const by = { ArrowLeft: -60, ArrowRight: 60, ArrowDown: -60, ArrowUp: 60, PageDown: -86_400, PageUp: 86_400 }[e.key];
    const next = by ? within(there.current + by * (e.shiftKey ? 60 : 1)) : e.key === "Home" ? least : e.key === "End" ? most : null;
    if (next === null) return;
    e.preventDefault();
    show(next);
    clearTimeout(settle.current);
    settle.current = setTimeout(() => choose(there.current), 250);
  };
  return (
    <div
      className="rc-past"
      data-flat={numbers === none || undefined}
      ref={root}
      onPointerDown={(e) => {
        if (e.button || (e.target as Element).closest("button")) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        point(e);
      }}
      onPointerMove={(e) => e.currentTarget.hasPointerCapture(e.pointerId) && point(e)}
      onLostPointerCapture={() => choose(there.current)}
    >
      {line && <small>{line.name}</small>}
      <svg viewBox="0 0 1000 100" preserveAspectRatio="none" aria-hidden>
        {line && (
          <>
            <path d={line.area} fill="currentColor" fillOpacity=".1" />
            <path d={line.line} fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
          </>
        )}
      </svg>
      {line && <Bands of={line.holes} />}
      {least > from && (
        <div className="rc-kept-from" style={{ width: Math.min(100, x(least)) + "%" }}>
          {x(least) > 14 && <span>{before}</span>}
        </div>
      )}
      {/* Beside the marks, not around them: what's in a slider isn't there for a screen reader. */}
      <div role="slider" tabIndex={0} ref={slider} style={{ left: Math.max(0, x(least)) + "%" }} aria-label="The moment to go back to" aria-valuemin={least} aria-valuemax={most} onKeyDown={keys} />
      <div className="rc-later" />
      <div className="rc-then">
        <i />
      </div>
      {together(marks.filter((m) => m.at > least && m.at < to), from, to).map(({ x, marks: here }) => (
        <button
          key={here[0].at}
          type="button"
          className="rc-mark"
          style={{ left: x * 100 + "%" }}
          aria-label={`Go to just before ${here.length > 1 ? `${here.length} things on` : `${here[0].label},`} ${dateAt(here[0].at)}, ${clockAt(here[0].at)}`}
          onClick={() => {
            // What it was right before that.
            const t = within(Math.floor(here[0].at / 60) * 60 - 60);
            show(t);
            choose(t);
          }}
        >
          <span data-side={x > 0.5 ? "left" : "right"}>
            {here.slice(0, 4).map((m) => (
              <b key={m.at + m.label}>{m.label}</b>
            ))}
            <small>
              {dateAt(here[0].at)}, {clockAt(here[0].at)}. Goes to just before it
            </small>
          </span>
        </button>
      ))}
      {days.map((t) => (
        <span key={t.x} className="rc-tick" data-late={t.x > 0.84 || undefined} style={{ left: t.x * 100 + "%" }}>
          {t.label}
        </span>
      ))}
      <span className="rc-tick" data-last>
        {now ? "Now" : clockAt(to)}
      </span>
    </div>
  );
}
