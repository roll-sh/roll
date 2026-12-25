/**
 * The last hour, day or week as small multiples (a minute a point, or buckets of minutes past
 * 360 points: sums for counts, peaks for gauges and latencies), drawn by the dataviz skill's rules: one measure per
 * chart (one axis each, never two scales), single series in neutral ink with no legend, the
 * latency chart's three percentiles in chart tokens `--viz-2…4` (the three that pass the skill's
 * validator against each other in both modes, not just as neighbours: 1 and 3 are both green) with a legend that
 * carries each latest value, hairline grid, a crosshair and a value-first tooltip on hover or
 * focus, and the same numbers as a table. Each deployment that went live in the window is a
 * dashed rule on every chart (Vercel's and Render's deploy markers): did this deploy move the
 * errors or the latency.
 */

import { useEffect, useState } from "react";
import { appsApi, formatMs, type Metrics as MetricsData, type Span, type AppMetrics } from "@/lib/apps-api";
import { formatBytes } from "@/lib/roll-api";
import { Connecting, panel } from "../ui";
import { clock } from "./shared";

const W = 300;
const H = 84;

interface Series {
  label: string;
  values: number[];
  color: string;
}

const count = (n: number) => (n >= 10_000 ? `${(n / 1000).toFixed(0)}k` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(Math.round(n * 100) / 100));
const cores = (n: number) => `${n.toFixed(n < 1 ? 2 : 1)}`;

/** A round top for the axis: 1, 2, 2.5, 5 × 10ⁿ. */
function niceMax(v: number) {
  if (v <= 0) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  return ([1, 2, 2.5, 5, 10].find((m) => m * p >= v) ?? 10) * p;
}

/** What a chart's headline says when nothing is hovered: the window's total (counts per minute) or its peak (gauges, latencies). */
export type Agg = "total" | "peak";

const RANGES = [
  { minutes: 60, label: "hour", short: "1h" },
  { minutes: 24 * 60, label: "day", short: "24h" },
  { minutes: 7 * 24 * 60, label: "week", short: "7d" },
  // Past a week rolld answers a point an hour (its hourly rollups, kept 90 days).
  { minutes: 30 * 24 * 60, label: "30 days", short: "30d" },
  { minutes: 90 * 24 * 60, label: "90 days", short: "90d" },
] as const;
type Range = (typeof RANGES)[number];

/** At most this many points a chart: a week of minutes in 28-minute buckets. */
const MAX_POINTS = 360;

const COUNTS = ["requests", "errors", "cold_starts", "egress_bytes", "over_capacity"] as const;
const PEAKS = ["p50_ms", "p95_ms", "p99_ms", "cpu", "memory_bytes", "instances", "cold_start_ms"] as const;

/** CPU or memory to draw: null when nothing in the whole range could be measured (Fargate), which isn't 0. */
const measured = (values: (number | null)[]) => (values.some((v) => v !== null) ? values.map((v) => v ?? 0) : null);

/** `m` in buckets of `size` minutes (each named by its first): counts summed, the rest their peak. */
export function bucketed(m: MetricsData, size: number): MetricsData {
  if (size <= 1) return m;
  const out = { ...m, minutes: [] as number[] } as MetricsData;
  for (const k of [...COUNTS, ...PEAKS]) (out as unknown as Record<string, number[]>)[k] = [];
  for (let i = 0; i < m.minutes.length; i += size) {
    out.minutes.push(m.minutes[i]);
    for (const k of COUNTS) out[k].push((m[k] ?? []).slice(i, i + size).reduce((a, v) => a + (v ?? 0), 0));
    for (const k of PEAKS) {
      const some = m[k].slice(i, i + size);
      (out[k] as (number | null)[]).push(some.length && some.every((v) => v === null) ? null : Math.max(0, ...some.map((v) => v ?? 0)));
    }
  }
  return out;
}

/** What a board's panel (`board.rs` METRICS) draws from a service's metrics, bucketed as this tab
 *  buckets them: its values, how its headline sums them, and its unit. */
export function panelSeries(m: MetricsData, metric: string): { minutes: number[]; values: number[]; agg: Agg; format: (v: number) => string } | null {
  const b = bucketed(m, Math.ceil(m.minutes.length / MAX_POINTS));
  const pct = (v: number) => `${v.toFixed(v < 10 ? 1 : 0)}%`;
  const of = (values: number[], agg: Agg, format: (v: number) => string) => ({ minutes: b.minutes, values, agg, format });
  const [cpu, memory] = [measured(b.cpu), measured(b.memory_bytes)];
  switch (metric) {
    case "error_pct":
      return of(b.requests.map((r, i) => (r ? ((b.errors[i] ?? 0) * 100) / r : 0)), "peak", pct);
    case "requests":
    case "errors":
    case "cold_starts":
    case "over_capacity":
      return of(b[metric] ?? [], "total", count);
    case "egress_bytes":
      return of(b.egress_bytes ?? [], "total", (v) => formatBytes(v));
    case "p50_ms":
    case "p95_ms":
    case "p99_ms":
      return of(b[metric], "peak", formatMs);
    case "cpu":
      return cpu && of(cpu, "peak", cores);
    case "memory_bytes":
      return memory && of(memory, "peak", (v) => formatBytes(v));
    case "instances":
      return of(b.instances, "peak", count);
    default:
      return null;
  }
}

/** One of the app's own series (`app:<name>`) as a board panel draws it: its first series by that
 *  name, a point a bucket. */
export function appPanelSeries(a: AppMetrics, name: string): { minutes: number[]; values: number[]; agg: Agg; format: (v: number) => string } | null {
  const s = a.series.find((x) => x.name === name);
  if (!s) return null;
  return { minutes: s.points.map(([t]) => Math.floor(t / 60_000)), values: s.points.map(([, v]) => v), agg: "peak", format: count };
}

/** One series in the Metrics tab's chart (a project's board). */
export function BoardChart({ title, minutes, values, agg, format, rangeMinutes }: { title: string; minutes: number[]; values: number[]; agg: Agg; format: (v: number) => string; rangeMinutes: number }) {
  const range = RANGES.find((r) => r.minutes === rangeMinutes) ?? RANGES[0];
  const headline = agg === "total" ? values.reduce((s, v) => s + v, 0) : Math.max(0, ...values);
  return <Chart title={title} minutes={minutes} series={[{ label: title, values, color: "var(--soft)" }]} format={format} summary={`${agg} ${format(headline)} in the ${range.label}`} agg={agg} range={range} marks={[]} />;
}

/** A deployment going live, on the charts: `i` the point it fell in. */
export interface Mark {
  i: number;
  at: number;
  /** Its commit's first 7, or its id. */
  short: string;
  label: string;
}

function Chart({
  title,
  minutes,
  series,
  format,
  summary,
  agg,
  range,
  limit,
  marks,
}: {
  title: string;
  minutes: number[];
  series: Series[];
  format: (v: number) => string;
  summary: string;
  agg: Agg;
  range: Range;
  /** A ceiling the values run against (the memory limit): a dashed line, inside the axis. */
  limit?: number;
  marks: Mark[];
}) {
  const [hover, setHover] = useState<number | null>(null);
  const deployed = hover === null ? 0 : marks.filter((k) => k.i === hover).length;
  const n = minutes.length;
  const top = niceMax(Math.max(0, limit ?? 0, ...series.flatMap((s) => s.values)));
  const x = (i: number) => (n <= 1 ? W : (i / (n - 1)) * W);
  // The top 14px hold the axis label above the top gridline.
  const y = (v: number) => H - 2 - (v / top) * (H - 16);
  const path = (vs: number[]) => vs.map((v, i) => `${i ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)}`).join("");
  const at = hover ?? n - 1;

  const pick = (clientX: number, rect: DOMRect) => {
    if (!n) return;
    const i = Math.round(((clientX - rect.left) / rect.width) * (n - 1));
    setHover(Math.max(0, Math.min(n - 1, i)));
  };

  return (
    <figure className={`${panel} p-4`}>
      <figcaption className="flex items-baseline justify-between gap-2">
        <span className="text-[12px] text-muted">{title}</span>
        <span className="font-mono text-[11px] text-subtle tabular-nums">{hover !== null && minutes[hover]
            ? `${clock(minutes[hover] * 60_000, range.minutes > 60 * 24).slice(0, range.minutes > 60 * 24 ? 12 : 5)}${deployed ? ` · ${deployed > 1 ? `${deployed} deploys` : "deploy"}` : ""}`
            : `${agg} · last ${range.label}`}</span>
      </figcaption>
      <div className="mt-1 flex flex-wrap items-baseline gap-x-3">
        {series.map((s) => (
          <span key={s.label} className="inline-flex items-baseline gap-1.5">
            {series.length > 1 && <i className="inline-block size-2 rounded-[3px]" style={{ background: s.color }} aria-hidden />}
            <span className="font-mono text-[17px] font-semibold tracking-[-0.03em] tabular-nums">
              {!n ? "—" : hover !== null ? format(s.values[at] ?? 0) : format(agg === "total" ? s.values.reduce((a, v) => a + v, 0) : Math.max(0, ...s.values))}
            </span>
            {series.length > 1 && <span className="text-[11px] text-subtle">{s.label}</span>}
          </span>
        ))}
        {limit != null && <span className="text-[11px] text-subtle">of {format(limit)}</span>}
      </div>
      <div
        className="relative mt-2 text-fg outline-none"
        tabIndex={0}
        role="img"
        aria-label={`${title}: ${summary}${marks.length ? `; ${marks.length} deploy${marks.length > 1 ? "s" : ""} went live` : ""}`}
        onPointerMove={(e) => pick(e.clientX, e.currentTarget.getBoundingClientRect())}
        onPointerLeave={() => setHover(null)}
        onBlur={() => setHover(null)}
        onKeyDown={(e) => {
          if (e.key === "ArrowLeft") setHover((h) => Math.max(0, (h ?? n - 1) - 1));
          if (e.key === "ArrowRight") setHover((h) => Math.min(n - 1, (h ?? n - 1) + 1));
        }}
      >
        <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className="block h-[84px] w-full overflow-visible">
          <line x1={0} x2={W} y1={y(top)} y2={y(top)} stroke="var(--line)" vectorEffect="non-scaling-stroke" />
          <line x1={0} x2={W} y1={y(top / 2)} y2={y(top / 2)} stroke="var(--line)" vectorEffect="non-scaling-stroke" />
          <line x1={0} x2={W} y1={y(0)} y2={y(0)} stroke="var(--line-2)" vectorEffect="non-scaling-stroke" />
          {marks.map((k) => (
            <line key={k.at} x1={x(k.i)} x2={x(k.i)} y1={y(top)} y2={H} stroke="var(--muted)" strokeOpacity={0.6} strokeDasharray="2 3" vectorEffect="non-scaling-stroke" />
          ))}
          {series.map((s) => (
            <path key={s.label} d={path(s.values)} fill="none" stroke={s.color} strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
          ))}
          {limit != null && <line x1={0} x2={W} y1={y(limit)} y2={y(limit)} stroke="var(--muted)" strokeDasharray="3 3" vectorEffect="non-scaling-stroke" />}
          {hover !== null && <line x1={x(hover)} x2={x(hover)} y1={0} y2={H} stroke="var(--line-3)" vectorEffect="non-scaling-stroke" />}
        </svg>
        <span className="pointer-events-none absolute top-0 left-0 -translate-y-0.5 font-mono text-[10px] leading-none text-subtle">{format(top)}</span>
      </div>
    </figure>
  );
}

/** Errors and latency by route (Vercel's Observability): the last hour's access log, ids folded. */
/** One trace's spans as a waterfall (opened from Traces, or from a request's log line). */
export function TraceWaterfall({ service, env, trace }: { service: string; env: string; trace: string }) {
  const [spans, setSpans] = useState<Span[] | null>(null);
  useEffect(() => {
    let alive = true;
    setSpans(null);
    appsApi.trace(service, env, trace).then(
      (t) => alive && setSpans(t.spans),
      () => alive && setSpans([]),
    );
    return () => {
      alive = false;
    };
  }, [service, env, trace]);
  const start = spans && spans.length ? Math.min(...spans.map((s) => s.start)) : 0;
  const total = spans && spans.length ? Math.max(1, Math.max(...spans.map((s) => s.end)) - start) : 1;
  return (
    <div className="space-y-1">
      {spans === null && <Connecting shape="lines" rows={3} label="Reading its spans…" />}
      {spans?.length === 0 && <p className="text-[12px] text-muted">No spans for it (yet): an app's own spans come with its SDK.</p>}
      {spans?.map((s) => (
        <div key={s.span} className="grid grid-cols-[minmax(0,14rem)_1fr_4rem] items-center gap-2 text-[11.5px]">
          <span className={`truncate font-mono ${s.error ? "text-danger" : "text-muted"}`} title={s.name}>
            {s.name}
          </span>
          <span className="relative h-2 rounded-sm bg-line">
            <span className={`absolute inset-y-0 rounded-sm ${s.error ? "bg-danger" : "bg-accent"}`} style={{ left: `${((s.start - start) / total) * 100}%`, width: `${Math.max(0.5, ((s.end - s.start) / total) * 100)}%` }} />
          </span>
          <span className="text-right font-mono text-subtle">{formatMs((s.end - s.start) / 1e6)}</span>
        </div>
      ))}
    </div>
  );
}
