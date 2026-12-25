import { useEffect, useMemo, useState } from "react";
import type { Analytics, AppMetrics, CspReports, Metrics, Profiles, ProfileType, RouteStats, SloReport, TraceSummary, Vitals } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { useKnown, type Heard } from "@/lib/known";
import type { NumbersRange } from "@/lib/numbers-api";
import { callQuiet } from "@/lib/roll-api";
import { none, SPAN, useNumbers, useWindow, windowOf, type OrNone, type Series } from "../numbers";
import { goingOn } from "./backups-model";
import type { Desk } from "./desk";
import { diskOf, failing, kept, oddOne, RATING, saySpeed, seriesOf, sortRoutes, time } from "./figures";

export type SubjectId = "routes" | "instances" | "time" | "visitors" | "speed" | "blocked" | "goal" | "disk" | "own" | "profiles";
export type Figure = { text: string; bad?: boolean; /** It's no figure: off, none, not measured. */ quiet?: boolean };
export type Subject = { id: SubjectId; name: string; figure?: Figure; /** Its figure and those after it are of this time. */ of?: string };

/** What an answer is asked with, for how long somebody looks at. */
const minutesOf = (range: NumbersRange, least = 5, most = 10_080) => Math.min(most, Math.max(least, SPAN[range] / 60));
const get = <T,>(path: string) => ({ read: () => callQuiet<T>(path) });
/** Longer than a week nobody kept visitors, page speed or the app's own numbers. */
export const WEEK: NumbersRange = "7d";
const LONG: Record<NumbersRange, string> = { "1h": "Last hour", "6h": "Last 6 hours", "24h": "Last 24 hours", "7d": "Last 7 days", "30d": "Last 30 days" };

export type Figures = ReturnType<typeof useAllFigures>;
/**
 * Everything the Numbers place reads. What's open is asked first and again while somebody looks; the
 * rest is asked once after it, for the figure beside its name. None of it wakes the app.
 */
export function useAllFigures(desk: Desk) {
  const { app, asked, rights } = desk;
  const service = app.service.value;
  const env = app.env.value;
  const run = service && { ...service.run, ...env?.run };
  const at = app.at && env?.active ? app.at : null;
  const http = run?.type === "web" && !run.tcp && !run.udp;
  const window = useWindow(asked);
  const short = window.range === "30d" ? WEEK : window.range;
  const minutes = minutesOf(short, 60);

  // What's asked of the last hour, of as long as somebody picks, and of what the goal counts.
  const hour: SubjectId[] = [...(http ? (["routes"] as const) : []), ...(run?.type === "cron" ? [] : (["instances"] as const)), ...(run?.volume ? (["disk"] as const) : [])];
  const picked: SubjectId[] = ["time", ...(http ? (["visitors", "speed", "blocked"] as const) : []), "own", "profiles"];
  const ids: SubjectId[] = !run ? [] : [...hour, ...picked, ...(http ? (["goal"] as const) : [])];
  const open = ids.find((i) => i === asked.show) ?? ids[0];
  // The answer somebody waits for isn't behind nine others.
  const [rest, setRest] = useState(false);
  const every = (mine: boolean, ms: number) => (mine ? ms : 0);
  const still = (mine: boolean) => !mine && !rest;
  /** `null` where there's nothing to ask it for. */
  const path = (which: string, on: unknown = true) => (at && on ? `${at}/${which}` : null);

  const routesAt = path("routes?minutes=60", run && run.type !== "cron");
  const looks = open === "routes" || open === "instances";
  const routes = useKnown<RouteStats>(routesAt, { every: every(looks, 30_000), still: still(looks), ...get<RouteStats>(routesAt!) });
  const metricsAt = path("metrics?minutes=60", run && run.type !== "cron");
  const parts = open === "instances" || open === "disk";
  const metrics = useKnown<Metrics>(metricsAt, { every: every(parts, 60_000), still: still(parts), ...get<Metrics>(metricsAt!) });
  const visitorsAt = path(`analytics?minutes=${minutes}`, http);
  const visitors = useKnown<Analytics>(visitorsAt, { every: every(open === "visitors", 60_000), still: still(open === "visitors"), ...get<Analytics>(visitorsAt!) });
  const speedAt = path(`vitals?minutes=${minutes}`, http && env?.vitals);
  const speed = useKnown<Vitals>(speedAt, { every: every(open === "speed", 60_000), still: still(open === "speed"), ...get<Vitals>(speedAt!) });
  const blockedAt = path(`csp-reports?minutes=${minutes}`, http && env?.csp_reports);
  const blocked = useKnown<CspReports>(blockedAt, { every: every(open === "blocked", 60_000), still: still(open === "blocked"), ...get<CspReports>(blockedAt!) });
  const goalAt = path("slo", http && run?.slo);
  const goal = useKnown<SloReport>(goalAt, { every: every(open === "goal", 60_000), still: still(open === "goal"), ...get<SloReport>(goalAt!) });
  const measures = !!(env?.traces || run?.metrics || run?.log_metrics?.length);
  const ownAt = path(`app-metrics?minutes=${minutesOf(short)}`, measures);
  const own = useKnown<AppMetrics>(ownAt, { every: every(open === "own", 60_000), still: still(open === "own"), ...get<AppMetrics>(ownAt!) });

  const first = { routes, instances: routes, time: undefined, visitors, speed, blocked, goal, disk: metrics, own, profiles: undefined }[open ?? "time"];
  const heard = !!run && (!first || !!first.value || !!first.error || !at);
  useEffect(() => {
    if (!heard) return;
    const id = setTimeout(() => setRest(true), 150);
    return () => clearTimeout(id);
  }, [heard]);

  const up = env?.instances.filter((i) => i.state === "running").length ?? 0;
  const pct = run?.alerts?.error_pct;
  const subjects = useMemo(() => {
    const of = (id: SubjectId): Figure | undefined => {
      const quiet = (text: string) => ({ text, quiet: true });
      switch (id) {
        case "routes": {
          const all = routes.value?.routes;
          if (!all) return routes.error ? quiet("Not read") : undefined;
          if (!all.length) return quiet("No requests");
          const bad = all.filter((r) => failing([r], pct)).length;
          return bad ? { text: bad === 1 ? "1 fails" : `${bad} fail`, bad: true } : { text: time(sortRoutes(all, "slow")[0].p95_ms) };
        }
        case "instances": {
          const odd = up > 1 && oddOne(routes.value?.instances ?? []);
          if (odd) return { text: odd.fails ? "1 fails" : "1 is slow", bad: odd.fails };
          return up ? { text: String(up) } : quiet(env?.paused ? "Paused" : goingOn(env?.volume_work) === "restore" ? "Restoring" : env?.state === "crashed" ? "Down" : "Asleep");
        }
        case "visitors":
          return visitors.value && (visitors.value.page_views ? { text: formatCount(visitors.value.visitors) } : quiet("None"));
        case "speed": {
          if (!env?.vitals) return quiet("Off");
          if (!speed.value) return undefined;
          const { lcp, inp, cls } = speed.value.metrics;
          const worst = [lcp, inp, cls].flatMap((v) => (v ? [v.rating] : [])).sort((a, b) => Object.keys(RATING).indexOf(b) - Object.keys(RATING).indexOf(a))[0];
          return worst ? { text: RATING[worst], bad: !!saySpeed(speed.value).bad } : quiet("Not measured");
        }
        case "blocked": {
          if (!env?.csp_reports) return quiet("Off");
          const n = blocked.value?.groups.reduce((a, g) => a + g.count, 0);
          return n === undefined ? undefined : n ? { text: formatCount(n) } : quiet("Nothing");
        }
        case "goal": {
          if (!run?.slo) return quiet("Not set");
          const r = goal.value;
          if (!r?.availability) return undefined;
          return r.availability.sli === null ? quiet("Not measured") : { text: kept(r.availability.sli), bad: !!r.burning || r.availability.budget_left! < 0 || (r.latency?.budget_left ?? 1) < 0 };
        }
        case "disk": {
          const d = metrics.value?.volume && diskOf(metrics.value.volume, env?.volume_used ?? undefined);
          return d ? { text: `${Math.round(d.part * 100)}%`, bad: d.part >= 0.9 || (d.days ?? 99) < 7 } : metrics.value && quiet("Not measured");
        }
        case "own": {
          if (!measures) return quiet("Off");
          const n = own.value && new Set(own.value.series.map((s) => s.name)).size;
          return n === undefined ? undefined : n ? { text: formatCount(n) } : quiet("None");
        }
        case "profiles":
          return quiet(run?.profiling ? "On" : "Off");
        case "time":
          return undefined;
      }
    };
    const names: Record<SubjectId, string> = { routes: "Routes", instances: "Instances", time: "Over time", visitors: "Visitors", speed: "Page speed", blocked: "Blocked by browsers", goal: "Goal", disk: "Disk", own: "Your app's own numbers", profiles: "Profiles" };
    return ids.map((id, i): Subject => ({ id, name: names[id], figure: at ? of(id) : undefined, of: i === 0 && hour.length ? "Last hour" : id === "time" ? LONG[short] : id === "goal" ? `Last ${run?.slo?.window_days ?? 28} days` : undefined }));
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `ids` and `run` follow from the service and its environment
  }, [service, env, at, up, short, routes, visitors, speed, blocked, goal, metrics, own]);

  return { at, run, http, open, subjects, range: window.range, short, may: rights, routes, metrics, visitors, speed, blocked, goal, own, measures };
}

/** Its numbers over time: from `/numbers`, and those that isn't asked for there yet from `/metrics`. */
export function useOverTime(desk: Desk, at: string | null) {
  const window = useWindow(desk.asked);
  const heard = useNumbers(at, window);
  const known = heard.value;
  const lacks = known === none || (known && !known.series.latency_p99_ms && !known.series.cold_starts);
  // It only goes back from now, so a window that's over isn't there.
  const path = at && lacks && !window.to ? `${at}/metrics?minutes=${SPAN[window.range] / 60}` : null;
  const old = useKnown<Metrics>(path, { every: 60_000, ...get<Metrics>(path!) });
  const made = useMemo(() => old.value && seriesOf(old.value), [old.value]);
  const of: Heard<OrNone<Series>> = lacks ? { ...old, value: made ?? (known !== none && window.to ? known : undefined) } : heard;
  return { window, of };
}
/** What the slowest requests of the last hour did, where the app says so. */
export function useTraces(at: string | null, on: boolean) {
  const path = at && on ? `${at}/traces?minutes=60` : null;
  return useKnown<{ traces: TraceSummary[]; cut: boolean }>(path, { every: 60_000, ...get<{ traces: TraceSummary[]; cut: boolean }>(path!) });
}
export function useProfiles(at: string | null, type: ProfileType, range: NumbersRange, deployment?: string) {
  const path = at && `${at}/profiles?type=${type}&minutes=${minutesOf(range)}${deployment ? `&deployment=${encodeURIComponent(deployment)}` : ""}`;
  return useKnown<Profiles>(path, { every: 120_000, ...get<Profiles>(path!) });
}
export { windowOf };
