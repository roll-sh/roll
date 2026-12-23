/**
 * Home's charts, drawn with SVG and no library: a line a day to read along (`DayLines`), a small
 * one for a row (`RowLine`) and a ring of what makes up a whole (`Ring`). Their shapes stretch with
 * the page (the strokes don't), so nothing is measured and the server draws them too.
 */
import { useState, type CSSProperties, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { bandPath, linePath } from "@/lib/curve";

/** A path that glides to its next shape where the browser can (the same steps, other values). */
function Shape({ d, ...rest }: { d: string } & React.SVGProps<SVGPathElement>) {
  return <path d={d} vectorEffect="non-scaling-stroke" className="transition-[d] duration-300 ease-out motion-reduce:transition-none" style={{ d: `path("${d}")` } as CSSProperties} {...rest} />;
}

const clamp = (n: number, max: number) => Math.min(max, Math.max(0, n));
/** The step under the pointer in `box`, of `n` spread edge to edge. */
export const stepAt = (x: number, box: DOMRect, n: number) => clamp(Math.round(((x - box.left) / box.width) * (n - 1)), n - 1);

export interface Line {
  key: string;
  label: string;
  color: string;
  values: number[];
}

/**
 * Days as a curve, or a few stacked: each line sits on the one before it, so the top is the total.
 * The pointer, a finger or ←/→ reads one day. The last step is dashed: today isn't over. As tall as
 * its place, 176px at least.
 */
export function DayLines({ label, lines, ticks, format, tick = format, dayAt, headline }: { label: string; lines: Line[]; ticks: number[]; format: (n: number) => string; tick?: (n: number) => string; dayAt: (i: number) => string; headline: (i: number) => string }) {
  const [on, setOn] = useState<number | null>(null);
  const n = lines[0].values.length;
  const last = n - 1;
  const top = ticks[ticks.length - 1];
  const up = (v: number) => 100 - (v / top) * 100;
  let under = lines[0].values.map(() => 0);
  const layers = lines.map((l) => {
    const lower = under;
    under = under.map((u, i) => u + l.values[i]);
    return { ...l, lower: lower.map(up), upper: under.map(up) };
  });
  const move = (e: PointerEvent<HTMLElement>) => setOn(stepAt(e.clientX, e.currentTarget.getBoundingClientRect(), n));
  const keys = (e: KeyboardEvent) => {
    const to = { ArrowLeft: (on ?? n) - 1, ArrowRight: (on ?? last) + 1, Home: 0, End: last, Escape: null }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    setOn(to === null ? null : clamp(to, last));
  };
  const read = on ?? last;
  return (
    <div className="fade-in grid flex-1 grid-cols-[auto_minmax(0,1fr)] grid-rows-[minmax(176px,1fr)_auto] gap-x-3 text-[10.5px] text-subtle tabular-nums">
      <div aria-hidden className="relative">
        {/* As wide as the widest label. */}
        <span className="invisible">{ticks.map(tick).reduce((a, b) => (b.length > a.length ? b : a))}</span>
        {ticks.map((t) => (
          <span key={t} className="absolute right-0 translate-y-1/2 leading-none" style={{ bottom: `${(t / top) * 100}%` }}>
            {tick(t)}
          </span>
        ))}
      </div>
      <div
        role="group"
        aria-label={`${label}, a day at a time. Left and right move along it.`}
        tabIndex={0}
        onPointerMove={move}
        onPointerDown={move}
        onPointerLeave={() => setOn(null)}
        onKeyDown={keys}
        onBlur={() => setOn(null)}
        className="relative cursor-crosshair touch-pan-y rounded-sm outline-none focus-visible:ring-1 focus-visible:ring-line-2"
      >
        {ticks.map((t) => (
          <i key={t} aria-hidden className={`absolute inset-x-0 h-px ${t ? "bg-line" : "bg-line-2"}`} style={{ bottom: `${(t / top) * 100}%` }} />
        ))}
        <svg aria-hidden viewBox={`0 0 ${last} 100`} preserveAspectRatio="none" className="absolute inset-0 size-full overflow-visible">
          {layers.map((l, i) => (
            <g key={i}>
              <Shape d={bandPath(l.upper, l.lower)} fill={l.color} fillOpacity={layers.length > 1 ? 0.22 : 0.12} />
              <Shape d={linePath(l.upper, 0, last - 1)} fill="none" stroke={l.color} strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" />
              <Shape d={linePath(l.upper, last - 1, last)} fill="none" stroke={l.color} strokeWidth={2} strokeDasharray="3 4" strokeLinecap="round" />
            </g>
          ))}
        </svg>
        {on !== null && <i aria-hidden className="absolute inset-y-0 w-px -translate-x-1/2 bg-fg/25" style={{ left: `${(on / last) * 100}%` }} />}
        {layers.map((l) => (
          <i
            key={l.key}
            aria-hidden
            className="absolute size-2.5 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-sheet"
            style={{ left: `${(read / last) * 100}%`, top: `${l.upper[read]}%`, background: l.color }}
          />
        ))}
        {on !== null && (
          <div
            role="status"
            className="pop pointer-events-none absolute top-1 z-10 rounded-lg px-3 py-2 text-[12px] whitespace-nowrap text-muted"
            // Beside the line, on the side with room.
            style={on > last / 2 ? { right: `calc(${100 - (on / last) * 100}% + 10px)` } : { left: `calc(${(on / last) * 100}% + 10px)` }}
          >
            <p className="text-[11.5px] text-subtle">{dayAt(on)}</p>
            <p className="mt-0.5 text-[13px] font-medium text-fg">{headline(on)}</p>
            {lines.length > 1 &&
              lines.some((l) => l.values[on] > 0) &&
              [...lines].reverse().map((l) => (
                <p key={l.key} className="mt-1 flex items-center gap-2">
                  <i aria-hidden className="h-0.5 w-2.5 rounded-full" style={{ background: l.color }} />
                  {l.label}
                  <span className="ml-auto pl-4 text-fg">{format(l.values[on])}</span>
                </p>
              ))}
          </div>
        )}
      </div>
      <span />
      <div aria-hidden className="relative mt-2.5 h-4">
        {/* A label a week, back from today. */}
        {lines[0].values.map((_, i) =>
          (last - i) % 7 ? null : (
            <span key={i} className={`absolute whitespace-nowrap ${i === last ? "right-0" : "-translate-x-1/2"}`} style={i === last ? undefined : { left: `${(i / last) * 100}%` }}>
              {dayAt(i)}
            </span>
          ),
        )}
      </div>
    </div>
  );
}

/** A row's days as a small curve, on the scale the rows share (`top`); `on` marks the day read. */
export function RowLine({ values, top, color, on }: { values: number[]; top: number; color: string; on: number | null }) {
  const last = values.length - 1;
  const y = values.map((v) => 100 - (v / top) * 100);
  return (
    <span aria-hidden data-line className="relative block h-7">
      <svg viewBox={`0 0 ${last} 100`} preserveAspectRatio="none" className="fade-in absolute inset-0 size-full overflow-visible">
        <path d={bandPath(y, values.map(() => 100))} fill={color} fillOpacity={0.16} />
        <path d={linePath(y)} fill="none" stroke={color} strokeWidth={1.5} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
      </svg>
      {on !== null && (
        <>
          <i className="absolute -inset-y-2 w-px -translate-x-1/2 bg-fg/20" style={{ left: `${(on / last) * 100}%` }} />
          <i className="absolute size-2 -translate-x-1/2 -translate-y-1/2 rounded-full border-[1.5px] border-sheet" style={{ left: `${(on / last) * 100}%`, top: `${y[on]}%`, background: color }} />
        </>
      )}
    </span>
  );
}

export interface Slice {
  key: string;
  label: string;
  value: number;
  color: string;
}

/** A ring's colours, in order (told apart by the dataviz skill's checks, both modes); what's left over is grey. */
const SLICES = ["var(--accent)", "var(--viz-1)", "var(--viz-2)", "var(--viz-4)"];

/** The four largest in a colour each, and the rest as one. `parts` come largest first. */
export function slicesOf(parts: { key: string; label: string; value: number }[]): Slice[] {
  // One left over keeps its name.
  const named = parts.length === SLICES.length + 1 ? parts.length : SLICES.length;
  const rest = parts.slice(named);
  const out = parts.slice(0, named).map((p, i) => ({ ...p, color: SLICES[i] ?? "var(--viz-other)" }));
  return rest.length ? [...out, { key: "rest", label: `${rest.length} others`, value: rest.reduce((s, p) => s + p.value, 0), color: "var(--viz-other)" }] : out;
}

/** What makes up a whole; the middle says what (or the part that's `on`). */
export function Ring({ slices, size, on, onOn, children }: { slices: Slice[]; size: number; on: string | null; onOn: (key: string | null) => void; children: ReactNode }) {
  const width = 13;
  const radius = (size - width) / 2;
  const around = 2 * Math.PI * radius;
  const all = slices.reduce((s, p) => s + p.value, 0);
  const gap = slices.length > 1 ? 2.5 : 0;
  let from = 0;
  return (
    <div className="relative shrink-0" style={{ width: size, height: size }}>
      <svg aria-hidden width={size} height={size} className="fade-in -rotate-90">
        {slices.map((p) => {
          const long = (p.value / all) * around;
          const start = from;
          from += long;
          return (
            <circle
              key={p.key}
              cx={size / 2}
              cy={size / 2}
              r={radius}
              fill="none"
              stroke={p.color}
              strokeWidth={width}
              strokeDasharray={`${Math.max(1.5, long - gap)} ${around}`}
              strokeDashoffset={-start}
              pointerEvents="stroke"
              onPointerEnter={() => onOn(p.key)}
              onPointerLeave={() => onOn(null)}
              className={`transition-opacity duration-150 ${on && on !== p.key ? "opacity-30" : ""}`}
            />
          );
        })}
      </svg>
      <div className="pointer-events-none absolute inset-0 grid place-content-center text-center">{children}</div>
    </div>
  );
}
