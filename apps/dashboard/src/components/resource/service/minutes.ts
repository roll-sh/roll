import { useMemo } from "react";
import type { Metrics } from "@/lib/apps-api";
import { useKnown, type Heard } from "@/lib/known";
import { callQuiet } from "@/lib/roll-api";
import { none, SPAN, useNumbers, type Range, type Series, type Window } from "../numbers";

/** The most steps a chart draws; more of them can't be told apart. The one over 360 is the hour that's running: 90 days are 2161 of them. */
const STEPS = 361;
type Counts = readonly (number | null)[];
const real = (v: Counts) => v.filter((n): n is number => n !== null);
const sum = (v: Counts) => real(v).reduce((a, b) => a + b, 0);
const most = (v: Counts) => Math.max(0, ...real(v));

/**
 * `…/metrics` as the chart reads numbers, for a server that has none of these in `/numbers`. It says 0
 * where nothing was measured, so what can't be a real 0 is left out: a latency without a request, what
 * an instance used while none ran, and a minute that isn't over. `site`: files, served with nothing running.
 */
export function seriesOf(m: Metrics, { to, site }: { /** Nothing from here on. */ to?: number; site?: boolean } = {}): Series {
  const own = (m.step ?? 1) * 60;
  const end = to === undefined ? m.minutes.length : Math.max(1, m.minutes.filter((at) => at * 60 < to).length);
  const by = Math.max(1, Math.ceil(end / STEPS));
  const n = Math.ceil(end / by);
  // The first step is the short one, so the last ends now.
  const short = n * by - end;
  const each = <T,>(f: (from: number, to: number, i: number) => T) => Array.from({ length: n }, (_, i) => f(Math.max(0, i * by - short), (i + 1) * by - short, i));
  const ran = each((a, b) => most(m.instances.slice(a, b)));
  // Asked while nothing ran, as when it's down, isn't being awake, but what came is counted.
  const came = each((a, b, i) => ran[i] || sum(m.requests.slice(a, b)));
  const awake = (site ? came : ran).map((v) => (v ? 1 : 0));
  /** A second of it. The answer's last minute has only begun. */
  const rate = (v: Counts) =>
    each((a, b, i) => {
      const over = to === undefined ? Math.min(b, end - 1) : b;
      return came[i] && over > a ? sum(v.slice(a, over)) / ((over - a) * own) : null;
    });
  const slow = (v: Counts) => each((a, b) => (sum(m.requests.slice(a, b)) ? most(v.slice(a, b)) : null));
  /** Whatever runs uses some memory: without any, nobody measured it. A point past a week is its hour's peak. */
  const used = (v: Counts) =>
    each((a, b) => {
      const all = real(v.slice(a, b).filter((_, i) => m.memory_bytes[a + i]));
      return !all.length ? null : own > 60 ? most(all) : sum(all) / all.length;
    });
  const cut = (v: Counts) => v.slice(0, end);
  const woke = m.cold_start_ms.filter((_, i) => i < end && m.cold_starts[i]);
  const from = (m.minutes[0] ?? 0) * 60 - short * own;
  return {
    range: "24h",
    step_s: own * by,
    from,
    to: from + n * by * own,
    awake,
    series: {
      requests: rate(m.requests),
      errors: rate(m.errors),
      latency_p50_ms: slow(m.p50_ms),
      latency_p95_ms: slow(m.p95_ms),
      latency_p99_ms: slow(m.p99_ms),
      ...(!site && { cpu_cores: used(m.cpu), memory_bytes: used(m.memory_bytes), instances: ran, instances_max: ran }),
      cold_starts: rate(m.cold_starts),
      cold_start_p95_ms: each((a, b) => (sum(m.cold_starts.slice(a, b)) ? most(m.cold_start_ms.slice(a, b)) : null)),
      over_capacity: rate(m.over_capacity),
      egress_bytes: rate(m.egress_bytes),
    },
    totals: { requests: sum(cut(m.requests)), errors: sum(cut(m.errors)), latency_p99_ms: null, cold_starts: sum(cut(m.cold_starts)), cold_start_p95_ms: woke.length ? Math.max(...woke) : null, over_capacity: sum(cut(m.over_capacity)), egress_bytes: sum(cut(m.egress_bytes)) },
  } as Series;
}

/** The same window from `/metrics`, which only goes back from now: of one that's over it's what came before its end. */
export function useMinutes(at: string | null, { range, to }: Window<Range>, site?: boolean): Heard<Series> {
  const minutes = useMemo(() => (to === undefined ? SPAN[range] / 60 : Math.ceil((Date.now() / 1000 - to + SPAN[range]) / 60)), [range, to]);
  const path = at && `${at}/metrics?minutes=${minutes}`;
  const heard = useKnown<Metrics>(path, { every: to !== undefined ? 0 : SPAN[range] > SPAN["24h"] ? 300_000 : 60_000, read: () => callQuiet<Metrics>(path!) });
  const value = useMemo(() => heard.value && seriesOf(heard.value, { to, site }), [heard.value, to, site]);
  return { ...heard, value };
}
/** An environment's numbers, whichever of the two its server has. */
export function useSeries(at: string | null, window: Window<Range>, site?: boolean): Heard<Series> {
  const heard = useNumbers(at, window);
  const old = useMinutes(heard.value === none ? at : null, window, site);
  return heard.value === none ? old : { ...heard, value: heard.value };
}
