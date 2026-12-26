import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { CalendarClock } from "lucide-react";
import type { NumbersRange } from "@/lib/numbers-api";
import { usePageAddress } from "./address";
import { Ranges, type Mark } from "./chart";
import { numbersAhead, SPAN, useWindow, type OrNone, type Series } from "./numbers";
import { Past } from "./past";
import { lasted, momentAt, theLast } from "./trace";
import "./moment.css";

/** What something can go back to, both ends in it: whole seconds, as every server takes them. */
export type Span = { start: number; end: number };
export const into = ({ start, end }: Span, at: number) => Math.max(start, Math.min(end, Math.floor(at)));

/** As the browser's own field for a time wants it, in the time of whoever looks. */
export function local(s: number) {
  const d = new Date(s * 1000);
  return new Date(d.getTime() - d.getTimezoneOffset() * 60_000).toISOString().slice(0, 19);
}
/** The first moment a pasted text names: a line of a log, what a query answered, or the seconds since 1970. */
export function momentIn(text: string): number | null {
  const [, seconds] = /^\s*(\d{10})(?:\d{3})?\s*$/.exec(text) ?? [];
  if (seconds) return Number(seconds);
  const [, day, time, zone] = /(\d{4}-\d\d-\d\d)[T ](\d\d:\d\d(?::\d\d)?)(?:[.,]\d+)?\s?(Z\b|UTC\b|GMT\b|[+-]\d\d(?::?\d\d)?(?!\d))?/.exec(text) ?? [];
  if (!day) return null;
  const from = !zone ? "" : /^[A-Z]/.test(zone) ? "Z" : zone.replace(/^(...):?(\d\d)?$/, (_, h, m = "00") => `${h}:${m}`);
  const at = Date.parse(`${day}T${time}${from}`);
  return Number.isNaN(at) ? null : Math.floor(at / 1000);
}

/** Why a moment isn't taken, and the one to take instead. */
type Not = { says: string; at?: number };
type Field = {
  span: Span;
  value: number | null;
  /** Once it stands still, or it's left: a moment it can go back to, and `null` while what's written is none. */
  onChange: (at: number | null) => void;
  label: string;
  className?: string;
  /** It's opened to type in. */
  opened?: boolean;
  /** It was left with a moment that's taken, `key`: with Enter or Escape. */
  done?: (key: boolean) => void;
};
/** A moment somebody types or pastes, to the second. Nothing is made of it but what it says: one it can't go back to isn't taken. */
export function MomentField({ span: { start, end }, value, onChange, label, className, opened, done }: Field) {
  const here = useRef<HTMLInputElement>(null);
  const id = useId();
  const [not, say] = useState<Not>();
  const still = useRef<ReturnType<typeof setTimeout>>(undefined);
  /** Something is written in it that nobody has read yet. */
  const written = useRef(false);
  /** The last one that was one, for Escape. */
  const was = useRef(value ?? end);
  if (value !== null) was.current = value;
  useEffect(() => () => clearTimeout(still.current), []);
  // What the browser reads out of its field leaves seconds out that are 0.
  const holds = () => Date.parse(here.current!.value) / 1000;
  const put = (at: number) => {
    if (holds() !== Date.parse(local(at)) / 1000) here.current!.value = local(at);
    say(undefined);
  };
  // It moved from somewhere else. What somebody is in the middle of writing stays.
  useLayoutEffect(() => void (value !== null && !written.current && put(value)), [value]);

  const read = (left: boolean) => {
    clearTimeout(still.current);
    const at = holds();
    // Half of it is written: that's no mistake until it's left so.
    if (Number.isNaN(at) && !left) return false;
    written.current = false;
    const why: Not | undefined = Number.isNaN(at)
      ? { says: "It needs a day and a time" }
      : at < start
        ? { says: "The first moment it has is", at: start }
        : at > end
          ? { says: "The last moment it has is", at: end }
          : undefined;
    say(why);
    if (why) onChange(null);
    // Of an hour that a clock has twice, the one it was is kept.
    else if (value === null || not || at !== Date.parse(local(value)) / 1000) onChange(at);
    return !why;
  };
  const take = (at: number) => {
    put(at);
    onChange(at);
    here.current!.focus();
  };
  return (
    <>
      <input
        ref={here}
        type="datetime-local"
        step={1}
        className={className}
        aria-label={label}
        aria-invalid={!!not || undefined}
        aria-describedby={not && id}
        autoFocus={opened}
        defaultValue={value === null ? "" : local(value)}
        min={local(start)}
        max={local(end)}
        onInput={() => {
          written.current = true;
          clearTimeout(still.current);
          still.current = setTimeout(() => read(false), 600);
        }}
        onPaste={(e) => {
          const at = momentIn(e.clipboardData.getData("text"));
          if (at === null) return;
          e.preventDefault();
          e.currentTarget.value = local(at);
          read(true);
        }}
        onBlur={(e) => {
          // Only the window was left, as to copy a time from somewhere: it's still in here.
          if (document.activeElement === e.currentTarget) return;
          if (read(true)) done?.(false);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            if (read(true)) done?.(true);
          }
          if (e.key !== "Escape" || !(done || not)) return;
          e.preventDefault();
          e.stopPropagation();
          clearTimeout(still.current);
          written.current = false;
          put(was.current);
          if (not) onChange(was.current);
          done?.(true);
        }}
      />
      {not && (
        <small id={id} role="alert" className="rc-not">
          {not.says}{" "}
          {not.at !== undefined && (
            <button type="button" onClick={() => take(not.at!)}>
              {momentAt(not.at)}
            </button>
          )}
        </small>
      )}
    </>
  );
}

const DAY = 86_400;
/** The range that holds all of its history, or as much as a range can. */
const wide = (seconds: number): NumbersRange => (["1h", "6h", "24h", "7d"] as const).find((r) => seconds <= SPAN[r]) ?? "30d";
/** "3h 12m", and in the last two minutes "42s": it's what was just done that somebody wants back. */
const since = (seconds: number) => (seconds < 120 ? `${Math.round(seconds)}s` : lasted(seconds));

/**
 * The moment in the address, and the stretch around it that's on screen. `gone` is for the page's own
 * sentence: how long ago that is, after "the last". While `off`, what's typed is no moment to go back to.
 */
export function useMoment({ start, end }: Span) {
  const { asked, go } = usePageAddress();
  const most = wide(end - start);
  // What went wrong was mostly today. A wider one is a click away.
  const usual = SPAN[most] < DAY ? most : "24h";
  const window = useWindow(asked, usual);
  const [off, turn] = useState(false);
  const now = Math.floor(Date.now() / 1000);
  const span = SPAN[window.range];
  const to = window.to ?? now;
  const from = to - span;
  // A quarter of an hour ago, so pressing it untouched takes little back, and in a young one not yet when it was still empty.
  const at = into({ start, end }, window.at ?? Math.floor((end - Math.min(900, (end - start) / 4)) / 60) * 60);
  /** Near an edge with more behind it, the stretch moves along; else it stays where it is. */
  const choose = (t: number) => {
    turn(false);
    const x = (t - from) / span;
    const moves = x < 0 || x > 1 || (x < 0.03 && from > start) || (x > 0.97 && to < now - 60);
    const next = moves ? Math.min(now, Math.max(start + span, t + span / 2)) : window.to;
    go({ at: String(t), to: next && next < now - 60 ? String(Math.floor(next)) : null }, true);
  };
  const said = useRef<HTMLElement>(null);
  const ago = useRef<HTMLElement>(null);
  const gone = useRef<HTMLElement>(null);
  const tell = (t: number) => {
    const s = Math.max(1, Date.now() / 1000 - t);
    if (said.current) said.current.textContent = momentAt(t);
    if (ago.current) ago.current.textContent = since(s) + " ago";
    if (gone.current) gone.current.textContent = theLast(s);
  };
  // Here and not under the line: the page's sentence comes after it, and is there only once all of it is.
  useLayoutEffect(() => tell(at));
  return { start, end, most, usual, window, now, from, to, at, choose, off, turn, said, ago, gone, tell };
}

type Props = {
  of: ReturnType<typeof useMoment>;
  /** Whose numbers, where it has any. */
  path?: string;
  /** Why it can't go back further. */
  before?: string;
  numbers?: OrNone<Series>;
  /** What says best when it was used: the first the server has is drawn. */
  by: readonly (readonly [key: string, name: string, steps?: boolean])[];
  marks: readonly Mark[];
};
/** The moment to go back to: said, typed, pasted, or put a finger on. */
export function Timeline({ of: { start, end, most, usual, window, now, from, to, at, choose, off, turn, said, ago, tell }, path, before, numbers, by, marks }: Props) {
  const { go } = usePageAddress();
  const [typing, type] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  return (
    <>
      <header className="rc-when">
        {typing ? (
          <MomentField
            opened
            label="The moment to go back to"
            span={{ start, end }}
            value={at}
            onChange={(t) => (t === null ? turn(true) : choose(t))}
            done={(key) => {
              type(false);
              // Whoever closed it with a key is still here: the next Escape would leave the page otherwise.
              if (key) requestAnimationFrame(() => button.current?.focus({ preventScroll: true }));
            }}
          />
        ) : (
          <button ref={button} title="Type or paste a time" onClick={() => type(true)}>
            <strong ref={said} />
            <CalendarClock />
          </button>
        )}
        {!off && <small ref={ago} />}
        {(most !== "1h" || window.to) && (
          <Ranges
            range={window.range}
            to={window.to}
            most={most}
            ahead={path === undefined ? undefined : (r) => numbersAhead(path, { range: r })}
            pick={({ range: r, to: until }) => {
              if (until === null) return go({ to: null, at: null }, true);
              const middle = Math.min(now, at + SPAN[r!] / 2);
              go({ range: r === usual ? null : r, at: String(at), to: middle < now - 60 && at < now - SPAN[r!] * 0.97 ? String(Math.floor(middle)) : null }, true);
            }}
          />
        )}
      </header>
      <Past
        from={from}
        to={to}
        start={start}
        end={end}
        at={at}
        choose={(t) => {
          type(false);
          choose(t);
        }}
        tell={tell}
        numbers={numbers}
        marks={marks}
        now={!window.to}
        before={before}
        by={by}
      />
    </>
  );
}
