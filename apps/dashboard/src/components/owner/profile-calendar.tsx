import type { CSSProperties, KeyboardEvent, ReactNode } from "react";
import { tip } from "@/components/hover";
import { dayLabel, dayParts, dayValue, LAYERS, level, MON, plural, streaks, type Layer, type ProfileDayCount } from "@/lib/profile";

/** How much of its colour a day's cell takes by level; none is the empty cell. */
const FILL = [0, 36, 58, 80, 100];

/** A cell at a level: its kind's colour (`--c`, set on the calendar) over the empty cell's. */
const cell = (l: number): CSSProperties => ({ background: `color-mix(in srgb, var(--c) ${FILL[l]}%, color-mix(in srgb, var(--fg) 7%, transparent))` });

/** A few choices in a row, one of them on. */
export function Seg<T extends string | number>({
  label,
  items,
  value,
  onChange,
}: {
  label: string;
  items: { key: T; label: string; color?: string | null }[];
  value: T;
  onChange: (key: T) => void;
}) {
  return (
    <div role="group" aria-label={label} className="inline-flex gap-0.5 rounded-lg border border-line p-0.5">
      {items.map((it) => (
        <button
          key={it.key}
          type="button"
          aria-pressed={it.key === value}
          onClick={() => onChange(it.key)}
          className={`flex h-6 items-center gap-1.5 rounded-md px-2 text-[12px] whitespace-nowrap outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-accent/70 ${
            it.key === value ? "bg-panel-2 text-fg" : "text-muted hover:text-fg"
          }`}
        >
          {it.color && <i aria-hidden className="size-1.5 rounded-full" style={{ background: it.color }} />}
          {it.label}
        </button>
      ))}
    </div>
  );
}

function Stat({ name, value, unit }: { name: string; value: ReactNode; unit: string }) {
  return (
    <div>
      <p className="text-[12px] text-muted">{name}</p>
      <p className="mt-1 font-mono text-[21px] leading-none font-semibold tracking-[-0.04em] tabular-nums">
        {value}
        <span className="ml-1.5 font-sans text-[12px] font-normal tracking-normal text-muted">{unit}</span>
      </p>
    </div>
  );
}

/**
 * A year of contributions, a square a day (a column a week, Sunday at the top, UTC): the fuller
 * the day against the busiest one, the more of the colour its square takes (the accent, or a
 * layer's kind's colour); today's is outlined. Hovering a day says what it held, pressing it picks
 * it (the activity under the calendar then shows that day), and the arrow keys walk the days. The
 * layers choose what's counted; the years reach back. Under it, the streaks and the busiest day of
 * what's shown.
 */
export function Contributions({
  days,
  live,
  layers,
  layer,
  onLayer,
  years,
  year,
  onYear,
  picked,
  onPick,
  busy,
  kinds,
}: {
  days: ProfileDayCount[];
  /** Whether the days end today (a past year has no today and no current streak). */
  live: boolean;
  /** Whether there's more than landings to choose from. */
  layers: boolean;
  layer: Layer;
  onLayer: (l: Layer) => void;
  years: number[];
  /** A calendar year, or null for the last 365 days. */
  year: number | null;
  onYear: (y: number | null) => void;
  /** The picked unix day. */
  picked: number | null;
  onPick: (day: number | null) => void;
  /** Another year is on its way. */
  busy: boolean;
  /** The layers to offer, where some never apply (a bot's landings are never "by an agent"). */
  kinds?: Layer[];
}) {
  const words = LAYERS.find((l) => l.key === layer) ?? LAYERS[0];
  const values = days.map((d) => dayValue(d, layer));
  const max = Math.max(1, ...values);
  const sum = values.reduce((s, v) => s + v, 0);
  const offset = days.length ? new Date(days[0].day * 86400 * 1000).getUTCDay() : 0;
  const cols = Math.max(1, Math.ceil((offset + days.length) / 7));
  const run = streaks(days, live);
  const top = values.reduce((best, v, i) => (v > values[best] ? i : best), 0);

  // A name over the week each month starts in, leaving the last weeks' room alone.
  const months: { col: number; name: string }[] = [];
  days.forEach((d, i) => {
    const date = new Date(d.day * 86400 * 1000);
    const col = Math.floor((offset + i) / 7);
    if (date.getUTCDate() === 1 && col < cols - 2) months.push({ col, name: MON[date.getUTCMonth()] });
  });
  if (days.length && (months[0]?.col ?? cols) >= 4) months.unshift({ col: 0, name: MON[new Date(days[0].day * 86400 * 1000).getUTCMonth()] });

  // One day is in the tab order (the picked one, or the last); the arrows move among them.
  const home = days.findIndex((d) => d.day === picked);
  const tabbed = home >= 0 ? home : days.length - 1;
  const walk = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = { ArrowLeft: -7, ArrowRight: 7, ArrowUp: -1, ArrowDown: 1 }[e.key];
    const at = Number((e.target as HTMLElement).dataset.i);
    if (!step || Number.isNaN(at)) return;
    const to = e.currentTarget.querySelector<HTMLElement>(`[data-i="${at + step}"]`);
    if (!to) return;
    e.preventDefault();
    to.focus();
  };

  return (
    <div className="rounded-xl border border-line bg-panel px-4 pt-5 pb-4 sm:px-[22px]">
      <div className="flex flex-wrap items-center gap-x-4 gap-y-3">
        <h2 className="text-[14.5px] tracking-[-0.02em]">
          <span className="font-mono font-semibold tabular-nums">{sum.toLocaleString("en-US")}</span>{" "}
          <span className="text-muted">
            {sum === 1 ? words.one : words.many} {year === null ? "in the last year" : `in ${year}`}
          </span>
        </h2>
        {layers && <Seg label="What to count" items={kinds ? LAYERS.filter((l) => kinds.includes(l.key)) : LAYERS} value={layer} onChange={onLayer} />}
        {years.length > 0 && (
          <span className="sm:ml-auto">
            <Seg
              label="Year"
              items={[{ key: 0, label: "Last year" }, ...years.slice(0, 4).map((y) => ({ key: y, label: String(y) }))]}
              value={year ?? 0}
              onChange={(y) => onYear(y || null)}
            />
          </span>
        )}
      </div>

      {/* Scales with its column down to a floor, then scrolls, resting on today. */}
      <div dir="rtl" className="scroll-fade-x mt-[18px] max-w-full overflow-x-auto [scrollbar-width:none]">
        <div dir="ltr" className="grid grid-cols-[30px_minmax(0,1fr)] gap-x-1.5" style={{ minWidth: cols * 13 + 36 }}>
          <span />
          <div aria-hidden className="relative h-[18px] font-mono text-[11px] text-subtle">
            {months.map((m) => (
              <span key={m.col} className="absolute top-0" style={{ left: `${(m.col / cols) * 100}%` }}>
                {m.name}
              </span>
            ))}
          </div>
          <div aria-hidden className="grid grid-rows-7 font-mono text-[11px] text-subtle">
            {["", "Mon", "", "Wed", "", "Fri", ""].map((d, i) => (
              <span key={i} className="flex items-center">
                {d}
              </span>
            ))}
          </div>
          <div
            role="group"
            aria-label={`${words.many} a day`}
            onKeyDown={walk}
            className={`grid grid-flow-col grid-rows-7 gap-[3px] transition-opacity duration-200 motion-reduce:transition-none ${busy ? "opacity-40" : ""}`}
            style={{ gridTemplateColumns: `repeat(${cols}, minmax(0, 1fr))`, "--c": words.color ?? "var(--accent)" } as CSSProperties}
          >
            {Array.from({ length: offset }, (_, i) => (
              <span key={`pad${i}`} />
            ))}
            {days.map((d, i) => {
              const v = values[i];
              const today = live && i === days.length - 1;
              const on = d.day === picked;
              const l = level(v, max);
              const title = `${v ? plural(v, words.one, words.many) : `No ${words.many}`} on ${dayLabel(d.day)}`;
              const sub = dayParts(d);
              return (
                <button
                  key={d.day}
                  type="button"
                  data-i={i}
                  tabIndex={i === tabbed ? 0 : -1}
                  aria-pressed={on}
                  aria-label={sub ? `${title}: ${sub}` : title}
                  {...tip(title, sub)}
                  onClick={() => onPick(on ? null : d.day)}
                  style={cell(l)}
                  className={`aspect-square rounded-[3px] outline-none transition-[background-color,opacity,box-shadow] duration-150 hover:ring-1 hover:ring-fg/60 focus-visible:ring-2 focus-visible:ring-fg motion-reduce:transition-none ${
                    on ? "ring-2 ring-fg" : today ? "ring-1 ring-fg/70 ring-inset" : ""
                  } ${picked !== null && !on ? "opacity-40" : ""}`}
                />
              );
            })}
          </div>
        </div>
      </div>

      <div className="mt-3 flex items-center gap-3 text-[12px] text-subtle sm:pl-9">
        <span className="max-sm:hidden">Pick a day to see what happened</span>
        <span aria-hidden className="ml-auto flex items-center gap-1.5" style={{ "--c": words.color ?? "var(--accent)" } as CSSProperties}>
          Less
          {FILL.map((_, l) => (
            <i key={l} style={cell(l)} className="size-[11px] rounded-[3px]" />
          ))}
          More
        </span>
      </div>

      <div className="mt-[18px] grid grid-cols-2 gap-x-3 gap-y-5 border-t border-line pt-4 sm:grid-cols-4">
        <Stat name="Current streak" value={live ? run.current : "–"} unit={live ? (run.current === 1 ? "day" : "days") : ""} />
        <Stat name="Longest streak" value={run.longest} unit={run.longest === 1 ? "day" : "days"} />
        <Stat name="Active days" value={run.active} unit={`of ${days.length}`} />
        <Stat name="Busiest day" value={sum ? values[top].toLocaleString("en-US") : "–"} unit={sum ? dayLabel(days[top].day, false) : ""} />
      </div>
    </div>
  );
}
