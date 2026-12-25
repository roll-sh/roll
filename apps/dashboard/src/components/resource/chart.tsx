import { useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, type CSSProperties, type MouseEvent, type PointerEvent, type RefObject } from "react";
import { Moon } from "lucide-react";
import type { NumbersRange } from "@/lib/numbers-api";
import type { Heard } from "@/lib/known";
import { Here } from "./address";
import { counted, gapAt, isOld, measured, newest, none, rangesTo, sinceMade, type OrNone, type Range, type Series, type Window } from "./numbers";
import { Failed, Wait } from "./states";
import { bands, ceiling, clockAt, dateAt, dayOf, lasted, restAt, ticks, together, trace, type Band, type Rest, type Scale } from "./trace";
import "./chart.css";

type At = (series: string) => number | null;
/** One of a page's numbers: a tile beside the chart, and the chart while it's picked. */
export type Reading = {
  /** The series it's from. Where the server doesn't have it, the page goes without this one. */
  key: string;
  name: string;
  /** Its value from that series and others of the same moment, where it isn't the series itself. */
  from?: (at: At) => number | null;
  /** As it's read, and the unit after it: `["4.4", " / 8 GB"]`. */
  read: (value: number, at: At) => readonly [string, string?];
  /** The same beside the chart's lines. */
  axis?: (value: number) => string;
  /** Where the chart ends, as 100 for a share. The next round number when left out. */
  top?: number;
  scale?: Scale;
  /** It goes from one size to the next, with nothing between. */
  steps?: boolean;
  /** Its tile says the whole window's until the chart is pointed at. */
  whole?: boolean;
  /** Something is wrong at this value. */
  hot?: (value: number) => boolean;
  /** What goes wrong with it: a word in its tile, and red under its line wherever there was any. */
  wrong?: {
    key: string;
    /** "3 failed" */
    say: (n: number) => string;
    /** It's counted, so its tile says the whole window's. Else it says what's wrong now. */
    counted?: boolean;
  };
  /** A second line of the same kind, thinner, as p99 over p95. It's named with its value where the chart is pointed at. */
  also?: { key: string; name: string };
  /** Said where it ran and this has no value, instead of "Nothing to measure". */
  none?: string;
};
/** The second, lower chart under every reading, as a compute's size. */
export type Below = Reading & {
  /** After its value, as "$0.13/hr". With 0 it's after "Asleep", as "woke in 0.7 s". */
  aside?: (value: number) => string;
  /** What the page heard of it. It's never the figure while its line has a last step, unless it's asleep. A 0 is only a 0. */
  now?: number | "asleep";
};

const en = (digits: number) => new Intl.NumberFormat("en-US", { maximumFractionDigits: digits });
const [whole, short, fine] = [en(0), en(1), new Intl.NumberFormat("en-US", { maximumSignificantDigits: 2 })];
/** 1,240, 4.4, 0.075: as many digits as tell it from the next line of an axis. */
const plain = (v: number) => (v < 1 ? fine : v < 10 ? short : whole).format(v);
const units = ["B", "KB", "MB", "GB", "TB", "PB"];
/** "4.4" and "GB". `like`: in the unit that one is in. */
export function sizeOf(bytes: number, like = bytes): readonly [string, string] {
  const i = like >= 1 ? Math.min(units.length - 1, Math.floor(Math.log(like) / Math.log(1024))) : 0;
  const n = bytes / 1024 ** i;
  return [(n < 10 ? short : whole).format(n), units[i]];
}
/** How the usual ones are read: `{ key: "connections_max", name: "Connections", ...as.count }`. */
export const as = {
  count: { scale: "whole", read: (v) => [whole.format(v)] },
  /** A second: 0.4, 12, 1,240. */
  rate: { read: (v) => [plain(v)] },
  percent: { top: 100, read: (v) => [whole.format(v), "%"], hot: (v) => v >= 90 },
  bytes: { scale: "bytes", read: (v) => [sizeOf(v)[0], " " + sizeOf(v)[1]] },
  /** "15 ms", and "6.6 s" from a second on. */
  ms: { read: (v) => (v < 1000 ? [plain(v), " ms"] : [plain(v / 1000), " s"]) },
} satisfies Record<string, Omit<Reading, "key" | "name">>;

/** Something that happened, as a deploy: a mark at its moment, with its name when it's pointed at. */
export type Mark = { at: number; label: string; /** Where it's shown in full. */ href?: string; bad?: boolean };
/** Points everything beside the chart at the same moment (unix seconds), or at none. */
export type Follow = RefObject<(at: number | null) => void>;

type Props = {
  of: Heard<OrNone<Series>>;
  readings: readonly Reading[];
  /** The open one, by its key; the first the server has when it's another. */
  metric?: string;
  /** `null` is the first. */
  pick: (metric: string | null) => void;
  below?: Below;
  /** The window's end, when it's over. */
  to?: number;
  /** The moment the address is about. It stays marked while nothing else is pointed at. */
  at?: number;
  /** When it was made (unix seconds): there's nothing before that, so the chart begins there. */
  since?: number;
  /** Whether it runs now, where `below` doesn't say it. One that runs shows what was last measured, and since when that is. */
  runs?: boolean;
  marks?: readonly Mark[];
  /** When nothing ran for another reason than sleep. Everything else with `awake` 0 slept. */
  rests?: readonly Rest[];
  follow?: Follow;
  /** The other way: whatever is beside it points the chart at a moment. */
  sync?: Follow;
};

/** A page's numbers and their chart. Nothing at all on a server that keeps none for this kind. */
export function Chart(props: Props) {
  const { error, again } = props.of;
  const whole = props.of.value;
  const value = useMemo(() => (whole && whole !== none ? sinceMade(whole, props.since) : whole), [whole, props.since]);
  // A range that's on its way: the last one stays until it's here.
  const last = useRef<Series | null>(null);
  if (value && value !== none) last.current = value;
  // It woke, fell asleep or got another size. The line's last step is what it has now, so that's asked again.
  const { now, steps } = props.below ?? {};
  const stands = steps || typeof now !== "number" ? now : Math.sign(now);
  const stood = useRef(stands);
  useEffect(() => {
    if (stood.current === stands) return;
    stood.current = stands;
    if (!props.to) void again();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- only when it changes
  }, [stands]);
  if (value === none) return null;
  const numbers = value ?? (error ? null : last.current);
  if (error && !numbers)
    return (
      <div className="rc-chart" data-empty>
        <Failed what="its numbers" error={error} again={again} />
      </div>
    );
  if (!numbers)
    return (
      <div className="rc-chart" data-empty>
        <Wait>
          <Shape />
        </Wait>
      </div>
    );
  if (!counted(numbers, props.readings).length) return null;
  return <Drawn {...props} numbers={numbers} waiting={!value} late={error ? again : undefined} />;
}

/** The chart before there's anything on it. */
const Shape = () => (
  <div className="rc-shape">
    {[0, 1, 2, 3, 4].map((i) => (
      <i key={i} />
    ))}
  </div>
);

const why = { asleep: "Asleep", unknown: "Not measured", nothing: "Nothing to measure", before: "Before it was made" } as const;

function Drawn({ numbers: got, waiting, readings, metric, pick, below, to, at: about, since, runs: known, marks, rests, follow, sync, late }: Props & { numbers: Series; waiting: boolean; /** The newest couldn't be read: tries that again. */ late?: () => Promise<void> }) {
  const runs = known ?? (below?.now === undefined ? undefined : below.now !== "asleep");
  const keys = readings.map((r) => r.key).join();
  const numbers = useMemo(() => (runs === undefined ? got : measured(got, keys.split(","))), [got, keys, runs]);
  const shown = counted(numbers, readings);
  const open = shown.find((r) => r.key === metric) ?? shown[0];
  const under = below && numbers.series[below.key] ? below : undefined;
  const count = numbers.awake.length;
  /** The last step is a day that isn't over: less than the one before is no fall. */
  const going = !to && numbers.step_s >= 86_400;
  const root = useRef<HTMLDivElement>(null);
  const cursor = useRef<number | null>(null);
  /** The step of the address's own moment. */
  const asked = useRef<number | null>(null);
  const id = useId();

  /** How much went wrong with one in a step, or in all of them. */
  const wrong = (r: Reading, i?: number) => {
    const { key, counted } = r.wrong ?? {};
    const of = key && numbers.series[key];
    if (!of) return 0;
    if (!counted) return of[i ?? newest(numbers, of, runs)] ?? 0;
    return i === undefined ? (numbers.totals[key] ?? 0) : of[i] ? Math.max(1, Math.round(of[i] * numbers.step_s)) : 0;
  };
  const said = (i: number, r: Reading) => {
    if (since && numbers.from + (i + 1) * numbers.step_s <= since) return why.before;
    const gap = gapAt(numbers, i);
    return (gap === "asleep" && restAt(rests, numbers.from + (i + 0.5) * numbers.step_s)?.say) || (gap === "nothing" && r.none) || why[gap];
  };
  const drawn = useMemo(() => {
    const at = (i: number): At => (key) => numbers.series[key]?.[i] ?? null;
    const values = (r: Reading) => (r.from ? numbers.awake.map((_, i) => (numbers.series[r.key]![i] === null ? null : r.from!(at(i)))) : numbers.series[r.key]!);
    const chart = (r: Reading, n: number) => {
      const of = values(r);
      // How much there is, below, is as true today as on any day: only what's counted has a day that isn't over.
      const counting = going && !n;
      const more = r.also && numbers.series[r.also.key];
      const top = r.top ?? ceiling(Math.max(0, ...[...of, ...(more ?? [])].map((v) => v ?? 0)), r.scale);
      return { r, of, top, today: counting ? of.at(-1)! : null, ...trace(of, top, r.steps, counting), more: more && { of: more, ...trace(more, top, r.steps, counting) } };
    };
    const ill = (open.wrong && numbers.series[open.wrong.key]) || [];
    return { at, values: shown.map(values), ill: stretches(ill), charts: [open, ...(under ? [under] : [])].map(chart), bands: bands(numbers, since, rests), ticks: ticks(numbers.from, numbers.to) };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `shown` and `under` follow from these
  }, [numbers, open, under, readings, since, rests, going]);

  /** Everything the pointer changes, without drawing the page again for each of its moves. */
  const show = useRef<(i: number | null) => void>(() => {});
  useLayoutEffect(() => {
    const el = root.current!;
    const [tiles, dots, words] = [el.querySelectorAll("[data-reading]"), el.querySelectorAll<HTMLElement>(".rc-dot:not([data-today])"), el.querySelectorAll(".rc-tiles em")];
    const thin = el.querySelector<HTMLElement>(".rc-dot2");
    const todays = el.querySelectorAll<HTMLElement>(".rc-today");
    const marker = el.querySelector<HTMLElement>(".rc-marker")!;
    const slider = el.querySelector("[role=slider]")!;
    const size = el.querySelector("[data-size]");
    const say = (node: Element | null | undefined, text: string) => {
      if (node && node.textContent !== text) node.textContent = text;
    };
    const time = (i: number) => {
      const s = numbers.from + i * numbers.step_s;
      return numbers.step_s >= 86_400 ? dayOf(s) + (going && i === count - 1 ? ", so far" : "") : `${dateAt(s)}, ${clockAt(s)}`;
    };
    const step = (at: number | null | undefined) => {
      const i = at ? Math.floor((at - numbers.from) / numbers.step_s) : -1;
      return i < 0 || i >= count ? null : i;
    };
    const stays = step(about);
    const rest = rests?.findLast((r) => r.to === undefined)?.say ?? why.asleep;
    const sleeps = !to && runs === false;
    /** How old the last one is, where that's worth a word. */
    const aged = (i: number) => {
      if (to || !isOld(numbers, i)) return "";
      const s = numbers.from + i * numbers.step_s;
      return numbers.to - s < 86_400 ? `at ${clockAt(s)}` : `on ${numbers.step_s >= 86_400 ? dayOf(s) : dateAt(s)}`;
    };
    for (const it of todays) {
      const { offsetWidth: wide, offsetHeight: high } = it.parentElement!;
      const { of, more, top, today } = drawn.charts[0];
      it.hidden = false;
      const right = (wide * 0.5) / count > it.offsetWidth + 12;
      it.toggleAttribute("data-right", right);
      // Where the line runs through it, it stands over the line, or under it where the chart ends above.
      const y = (v: number) => (1 - Math.min(1, v / top)) * high;
      const first = Math.max(0, Math.floor(count - 1 - ((it.offsetWidth + 9) * count) / wide));
      const line = [of, more?.of ?? []].flatMap((all) => all.slice(first, -1)).flatMap((v) => (v === null ? [] : [y(v)]));
      const [at, half, up, low] = [y(today!), it.offsetHeight / 2 + 3, Math.min(...line), Math.max(...line)];
      const clear = right || low < at - half || up > at + half;
      it.style.setProperty("--lift", (clear ? 0 : (up > 2 * half ? up - half : low + half) - at) + "px");
    }
    show.current = (there) => {
      const pointed = there ?? stays;
      const asleep = sleeps && pointed === null;
      // It slept in just now: the last step is of the time it was still awake.
      const over = asleep && !!numbers.awake[count - 1];
      const moved = pointed !== cursor.current;
      cursor.current = pointed;
      const i = pointed ?? count - 1;
      const where = (values: readonly (number | null)[]) => pointed ?? newest(numbers, values, runs);
      // It runs and nothing of it is measured yet: no number says so better than a row of dashes.
      const yet = pointed === null && runs && drawn.values.every((all) => all[where(all)] === null);
      shown.forEach((r, n) => {
        const own = where(drawn.values[n]);
        const all = pointed === null && r.whole ? (numbers.totals[r.key] ?? null) : null;
        const v = all ?? (over ? null : drawn.values[n][own]);
        const old = pointed === null && all === null && v !== null ? aged(own) : "";
        // An old number says its age first: with only "3 failed" beside it, it would read as now's.
        const bad = old || (over && !r.wrong?.counted) ? 0 : wrong(r, pointed ?? undefined);
        const today = !bad && all === null && going && r === open && own === count - 1;
        const word = bad ? r.wrong!.say(bad) : old;
        // There's none now, and what went wrong in the window says enough.
        const [text, unit = ""] = v !== null ? r.read(v, drawn.at(own)) : [yet || (bad && word && pointed === null) ? "" : "–"];
        say(tiles[n].children[0], text);
        say(tiles[n].children[1], unit);
        tiles[n].toggleAttribute("data-hot", v !== null && !old && !!r.hot?.(v));
        tiles[n].toggleAttribute("data-old", !!old);
        say(words[n].children[0], today ? "so far " : word);
        say(words[n].children[1], today ? "today" : "");
        words[n].toggleAttribute("data-now", !!bad && !r.wrong!.counted);
      });
      const x = (i + 0.5) / count;
      drawn.charts.forEach(({ of, top }, n) => {
        const own = where(of);
        const v = over ? null : of[own];
        // Today has its own.
        dots[n].hidden = v === null || (going && !n && own === count - 1);
        if (v !== null) Object.assign(dots[n].style, { left: ((own + 0.5) / count) * 100 + "%", top: 100 - Math.min(1, v / top) * 100 + "%" });
      });
      for (const it of todays) it.hidden = pointed !== null && pointed !== count - 1;
      if (under) {
        const own = where(drawn.charts[1].of);
        // The line has no last step while it sleeps, and what's stored is there all the same.
        const heard = pointed === null && !to && typeof under.now === "number" ? under.now : null;
        const off = asleep && under.now === "asleep";
        const old = pointed === null ? aged(own) : "";
        const line = drawn.charts[1].of[own];
        const v = off ? 0 : old ? (heard ?? line) : (line ?? heard);
        if (off) say(size?.children[0], rest);
        else say(size?.children[0], v === null ? said(own, under).replace(why.before, "–") : under.read(v, drawn.at(own)).join(""));
        say(size?.children[1], v === null ? "" : old && heard === null ? old : (under.aside?.(v) ?? ""));
      }
      const own = where(drawn.charts[0].of);
      const v = over ? null : drawn.charts[0].of[own];
      const gap = over ? rest : v === null ? said(own, open) : "";
      const bad = pointed === null ? 0 : wrong(open, pointed);
      const other = drawn.charts[0].more?.of[own] ?? null;
      const both = other === null || v === null ? [] : [open.name + " " + open.read(v, drawn.at(own)).join(""), open.also!.name + " " + open.read(other, drawn.at(own)).join("")];
      if (thin) {
        thin.hidden = pointed === null || other === null;
        if (other !== null) Object.assign(thin.style, { left: x * 100 + "%", top: 100 - Math.min(1, other / drawn.charts[0].top) * 100 + "%" });
      }
      const also = [gap, ...both, bad ? open.wrong!.say(bad) : ""].filter(Boolean).join(" · ");
      marker.hidden = pointed === null;
      if (pointed !== null) {
        marker.style.left = x * 100 + "%";
        const label = marker.firstElementChild as HTMLElement;
        label.style.transform = `translateX(${-x * 100}%)`;
        say(label, time(i) + (also && " · " + also));
      }
      slider.setAttribute("aria-valuenow", String(i));
      slider.setAttribute("aria-valuetext", `${time(gap ? i : own)}, ${[gap || (both.length ? both.join(", ") : open.read(v!, drawn.at(own)).join("")), bad ? open.wrong!.say(bad) : ""].filter(Boolean).join(", ")}`);
      if (moved) follow?.current(pointed === null ? null : numbers.from + i * numbers.step_s);
    };
    // Only where somebody pointed does it stay at a step: the address's moment can be another one now, or none.
    show.current(cursor.current === null || cursor.current === asked.current ? null : Math.min(cursor.current, count - 1));
    asked.current = stays;
    // What's beside it may only listen now.
    if (stays !== null) requestAnimationFrame(() => cursor.current === stays && follow?.current(numbers.from + stays * numbers.step_s));
    if (!sync) return;
    sync.current = (at) => show.current(step(at));
    return () => {
      sync.current = () => {};
    };
  });

  const point = (e: PointerEvent) => {
    const { x, width } = e.currentTarget.getBoundingClientRect();
    show.current(Math.max(0, Math.min(count - 1, Math.floor(((e.clientX - x) / width) * count))));
  };
  const nothing = numbers.awake.every((a) => a === null);
  /** Nobody measured what it did then, and its size is known. */
  const upper = ({ why, from, width }: Band) => why === "unknown" && !!under && drawn.charts[1].of.slice(Math.round(from * count), Math.round((from + width) * count)).some((v) => v !== null);
  return (
    <div className="rc-chart" ref={root} data-waiting={waiting || undefined}>
      <div className="rc-readings">
        <div className="rc-tiles">
          {shown.map((r) => (
            <button key={r.key} aria-pressed={r === open} onClick={() => pick(r === shown[0] ? null : r.key)}>
              <span>{r.name}</span>
              <em>
                <i />
                <i />
              </em>
              <strong data-reading>
                <b data-page-number={r === open || undefined} />
                <small />
              </strong>
            </button>
          ))}
        </div>
        {under && (
          <div className="rc-size">
            <span>{under.name}</span>
            <div data-size>
              <strong />
              <small />
            </div>
          </div>
        )}
      </div>
      <div className="rc-plot" data-two={!!under || undefined} onPointerMove={point} onPointerDown={point} onPointerLeave={() => show.current(null)}>
        <div
          role="slider"
          tabIndex={0}
          aria-label={[open.name, ...(under ? [under.name] : [])].join(" and ") + " over time"}
          aria-valuemin={0}
          aria-valuemax={count - 1}
          aria-valuenow={count - 1}
          onBlur={() => show.current(null)}
          onKeyDown={(e) => {
            const by = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
            if (!by) return;
            e.preventDefault();
            show.current(Math.max(0, Math.min(count - 1, (cursor.current ?? count - 1) + by * (e.shiftKey ? 12 : 1))));
          }}
        />
        {drawn.ticks.map((t) => (
          <span key={t.x} className="rc-tick" data-late={t.x > 0.79 || undefined} style={{ left: t.x * 100 + "%" }}>
            {t.label}
          </span>
        ))}
        <span className="rc-tick" data-last>
          {to ? clockAt(numbers.to) : going ? "Today" : "Now"}
        </span>
        {drawn.charts.map(({ r, top, line, area, more, today }, n) => {
          const lines = n ? 2 : 4;
          return (
            <div key={n} className="rc-lane">
              {Array.from({ length: lines + 1 }, (_, i) => {
                const v = top * (1 - i / lines);
                return (
                  <div key={i} className="rc-line" style={{ top: (i / lines) * 100 + "%" }}>
                    <span>{v ? (r.axis?.(v) ?? r.read(v, () => null).join("")) : "0"}</span>
                  </div>
                );
              })}
              <svg viewBox="0 0 1000 100" preserveAspectRatio="none" aria-hidden data-page-drawing={n ? undefined : ""}>
                {more && <path d={more.line} fill="none" stroke="currentColor" strokeOpacity={0.5} strokeWidth={1} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />}
                <path d={area} fill="currentColor" fillOpacity={n ? 0.075 : 0.105} />
                <path d={line} fill="none" stroke="currentColor" strokeWidth={n ? 1.25 : 1.55} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
              </svg>
              {n === 0 && drawn.ill.map(([from, to]) => <i key={from} className="rc-ill" style={{ left: (from / count) * 100 + "%", width: ((to - from) / count) * 100 + "%" }} />)}
              {more && <i className="rc-dot2" hidden />}
              <i className="rc-dot" hidden />
              {today !== null && (
                <>
                  <i className="rc-dot" data-today style={{ left: ((count - 0.5) / count) * 100 + "%", top: 100 - Math.min(1, today / top) * 100 + "%" }} />
                  <span className="rc-today" style={{ "--x": ((count - 0.5) / count) * 100 + "%", top: 100 - Math.min(1, today / top) * 100 + "%" } as CSSProperties}>
                    Today {r.read(today, drawn.at(count - 1)).join("")}
                  </span>
                </>
              )}
            </div>
          );
        })}
        {!nothing && <Bands of={drawn.bands} since={since} upper={upper} />}
        {nothing && (
          <p className="rc-none">
            <b>{to ? "Not measured then" : since && since < numbers.from ? "Not measured lately" : "No measurement yet"}</b>
            {!to && !(since && since < numbers.from) && "The first one takes about a minute."}
          </p>
        )}
        {late && (
          <p className="rc-late" role="status">
            Couldn't read the newest
            <button onClick={() => void late()}>Try again</button>
          </p>
        )}
        <div className="rc-marker" hidden>
          <span />
        </div>
        {marks && <Marks marks={marks} numbers={numbers} of={id} />}
      </div>
    </div>
  );
}

/** Why there's no line somewhere, in words where there's room for them. `upper`: only the chart at the top has none. */
export function Bands({ of, since, upper }: { of: readonly Band[]; since?: number; upper?: (b: Band) => boolean }) {
  // The last time it was down says so also where that's too narrow for its words.
  const down = of.findLast((b) => b.rest?.bad);
  return of.map((b) => (
    <div
      key={b.from}
      className="rc-band"
      data-why={b.why}
      data-bad={b.rest?.bad || undefined}
      data-upper={upper?.(b) || undefined}
      data-beside={b !== down ? undefined : b.from > 1 - b.from - b.width ? "left" : "right"}
      style={{ left: b.from * 100 + "%", width: b.width * 100 + "%" }}
    >
      <div>
        {b.why === "asleep" && !b.rest && <Moon size={14} />}
        <span>{b.why === "before" ? `Made ${dateAt(since!)}, ${clockAt(since!)}` : (b.rest?.say ?? why[b.why])}</span>
        {b.why === "asleep" && <small>{lasted(b.seconds)}</small>}
      </div>
    </div>
  ));
}

/** Every stretch of steps that has any: its first, and the one after its last. */
function stretches(values: readonly (number | null)[]) {
  const all: [number, number][] = [];
  values.forEach((v, i) => {
    if (!v) return;
    const last = all.at(-1);
    if (last?.[1] === i) last[1]++;
    else all.push([i, i + 1]);
  });
  return all;
}

function Marks({ marks, numbers, of }: { marks: readonly Mark[]; numbers: Series; of: string }) {
  const here = useContext(Here);
  const had = useRef(false);
  const go = (e: MouseEvent<HTMLElement>, href?: string) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey) return;
    // A finger's first touch says what it is.
    if (!href || !had.current) return e.preventDefault();
    e.preventDefault();
    here?.address.visit({ href });
  };
  return together(marks, numbers.from, numbers.to).map(({ x, marks }, i) => {
    const [only] = marks;
    const As = marks.length === 1 && only.href ? "a" : "button";
    const time = `${dateAt(only.at)}, ${clockAt(only.at)}`;
    return (
      <As
        key={only.at}
        className="rc-mark"
        data-bad={marks.some((m) => m.bad) || undefined}
        style={{ left: x * 100 + "%" }}
        aria-describedby={of + i}
        aria-label={marks.length === 1 ? only.label : `${marks.length} at ${time}`}
        {...(As === "a" ? { href: only.href } : { type: "button" as const })}
        onPointerDown={(e) => (had.current = e.pointerType !== "touch" || document.activeElement === e.currentTarget)}
        onKeyDown={() => (had.current = true)}
        onClick={(e: MouseEvent<HTMLElement>) => {
          e.currentTarget.focus();
          go(e, only.href);
        }}
      >
        <span id={of + i} data-side={x > 0.5 ? "left" : "right"}>
          {marks.slice(0, 4).map((m) => (
            <b key={m.at + m.label}>{m.label}</b>
          ))}
          <small>{marks.length > 4 ? `and ${marks.length - 4} more, ${time}` : time}</small>
        </span>
      </As>
    );
  });
}

type RangesProps = Window<Range> & {
  /** The longest there is. */
  most?: Range;
  /** When it was made (unix seconds): a range that would show no more than the one before isn't offered. */
  since?: number;
  pick: (change: { range?: Range; to?: null }) => void;
  /** Asks for one that's pointed at. */
  ahead?: (range: Range) => void;
};
/** How long the chart is. A window that ended says when, and goes back to now. */
export function Ranges({ range, to, pick, ahead, most = "30d", since }: RangesProps) {
  const has = rangesTo(most, since);
  const all = rangesTo(most).filter((r) => r === range || has.includes(r));
  if (!to && all.length === 1) return null;
  return (
    <div className="rc-ranges" role="group" aria-label="Range">
      {to && (
        <button className="rc-back" onClick={() => pick({ to: null })}>
          Until {dateAt(to)}, {clockAt(to)}
          <b>Back to now</b>
        </button>
      )}
      {all.map((r) => (
        <button key={r} aria-pressed={r === range} onPointerEnter={() => ahead?.(r)} onFocus={() => ahead?.(r)} onClick={() => pick({ range: r })}>
          {r}
        </button>
      ))}
    </div>
  );
}
