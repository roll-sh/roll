import { useMemo, useRef } from "react";
import { ArrowRight } from "lucide-react";
import type { Heard } from "@/lib/known";
import type { NumbersRange } from "@/lib/numbers-api";
import { searchOf } from "../address";
import { Chart, Ranges, type Follow, type Below } from "../chart";
import { none, numbersAhead, useNumbers, useUsual, useWindow, type OrNone, type Series } from "../numbers";
import { Spend } from "../spend";
import { goingOn } from "./backups-model";
import type { Desk } from "./desk";
import { liveRun, livesOf } from "./model";
import { effectOf, hoursOf, marksOf, numbersAt, readingsOf, readyOf, restsOf, unmeasured, useBill, type Effect } from "./numbers";
import { envName, memory } from "./words";

/** The one from before while the new one says the same: its records are read again and again, and the chart draws only what changed. */
function useSame<T>(value: T): T {
  const kept = useRef(value);
  if (kept.current !== value && JSON.stringify(kept.current) !== JSON.stringify(value)) kept.current = value;
  return kept.current;
}
/** What the live one runs with, its helpers beside it too. */
export function sizeOf(run: ReturnType<typeof liveRun>) {
  const beside = run.sidecars ?? [];
  return { cpu: beside.reduce((n, s) => n + (s.cpu ?? 0.25), run.cpu), memory: memory(beside.reduce((n, s) => n + (s.memory_mb ?? 128), run.memory_mb)) };
}

/** What went wrong a moment ago is a hair on a whole day: the chart opens close enough to see it, and stays there. */
function useClose({ app }: Desk): NumbersRange | undefined {
  const { env, deploys, alerts } = app;
  const kept = useRef<{ id: string; range?: NumbersRange }>(undefined);
  const id = `${app.id} ${app.name}`;
  if (kept.current?.id !== id && env.value && deploys.value) {
    const live = deploys.value.find((d) => d.id === env.value!.active?.id);
    const own = (alerts.value ?? []).filter((a) => a.service === app.id && a.environment === app.name).map((a) => a.opened_at);
    const began = Math.max(0, ...own, env.value.crash_loop || env.value.state === "crashed" ? (live?.finished_at ?? 0) : 0);
    const since = (Date.now() - began) / 3_600_000;
    kept.current = { id, range: since < 0.7 ? "1h" : since < 4.5 ? "6h" : undefined };
  }
  return kept.current?.id === id ? kept.current.range : undefined;
}
/** Its numbers for as long as somebody asks, or nothing before there's anything to count. */
export function useFigures(desk: Desk) {
  const { app, asked } = desk;
  const env = app.env.value;
  const began = env?.active ? env.created_at / 1000 : undefined;
  // A cron service's overview has its runs instead.
  const at = began && app.service.value && app.service.value.run.type !== "cron" ? numbersAt(app.id, app.name) : null;
  const close = useClose(desk);
  const day = useUsual(at, began);
  const usual = close ?? day;
  const window = useWindow(asked, usual);
  const heard = useNumbers(at, window);
  const alerts = app.service.value?.run.alerts;
  const first = useMemo(() => Math.min(...[...livesOf(app.deploys.value ?? []).values()].map((l) => l.from)), [app.deploys.value]);
  const value = useMemo<OrNone<Series> | undefined>(() => (heard.value && heard.value !== none ? readyOf(heard.value, alerts, first) : heard.value), [heard.value, alerts, first]);
  const of: Heard<OrNone<Series>> = { ...heard, value };
  return { at, usual, window, began, off: !at || value === none, of };
}
export type Figures = ReturnType<typeof useFigures>;

/** How long the chart is, in the top row. */
export function HowLong({ desk, figures: { at, usual, window, began, off } }: { desk: Desk; figures: Figures }) {
  if (off) return null;
  return <Ranges {...window} since={began} ahead={(range) => numbersAhead(at!, { range })} pick={({ range, to }) => desk.go({ to: null, at: null, ...(to === undefined && { range: range === usual ? null : range }) })} />;
}

/** What it's asked and what that takes, with every deploy where it went live. */
export function Figure({ desk, figures: { window, began, of }, follow }: { desk: Desk; figures: Figures; follow: Follow }) {
  const { app, asked, go, project } = desk;
  const env = app.env.value!;
  const service = app.service.value!;
  const deploys = app.deploys.value;
  const events = app.events.value;
  const pending = app.pending.value;
  // While another range is on its way the chart keeps the last one, and so what's read from it.
  const last = useRef<Series>(undefined);
  if (of.value && of.value !== none) last.current = of.value;
  const numbers = last.current;
  const run = useSame(useMemo(() => liveRun({ service, env, events: events ?? [], pending }, deploys?.find((d) => d.id === env.active?.id)?.created_at ?? 0), [service, env, events, pending, deploys]));
  const readings = useMemo(() => (numbers ? readingsOf(numbers, run) : []), [numbers, run]);
  const marks = useSame(
    useMemo(
      () => deploys && marksOf(deploys, events ?? [], env.name, (item) => `/dashboard/projects/${project.id}${searchOf({ card: `service:${app.id}`, env: asked.env, place: "deployments", item })}`),
      [deploys, events, env.name, project.id, app.id, asked.env],
    ),
  );
  const rests = useSame(useMemo(() => restsOf({ service, env, run, deploys: deploys ?? [], events: events ?? [], now: Date.now() }), [service, env, run, deploys, events]));

  const up = env.instances.filter((i) => i.state === "running").length;
  // Not while a restore puts its files in place: nothing wakes until they're there.
  const cold = goingOn(env.volume_work) === "restore" ? undefined : env.last_cold_start?.ms;
  const waking = env.state === "waking" || env.state === "deploying";
  const below = useMemo<Below>(() => {
    const most = Math.max(1, run.max_instances, run.min_instances);
    const peak = Math.max(most, ...(numbers?.series.instances_max ?? []).map((v) => v ?? 0));
    const size = sizeOf(run);
    const woke = cold && `woke in ${(cold / 1000).toFixed(1)} s`;
    return {
      key: "instances_max",
      name: "Instances",
      steps: true,
      // As high as it may go, so what's drawn also says how near to that it is.
      top: peak,
      axis: (v) => (Number.isInteger(v) ? String(v) : ""),
      read: (v) => [String(v)],
      // While a deploy takes over, both versions run.
      aside: (v) => (v === 0 ? (env.state === "crashed" ? "" : woke || "") : most === 1 ? `${size.cpu} CPU, ${size.memory}` : v > most ? "" : `of up to ${most}`),
      // What runs is the line's end, so the two always agree. Only that nothing does is heard here first.
      now: up || waking ? undefined : "asleep",
    };
  }, [run, numbers, cold, env.state, waking, up]);
  const picked = asked.metric ?? "requests";
  // The chart says that it's slow. Which route or which instance is the next question, and it has its answer.
  const next: readonly [string, Record<string, string>] =
    picked === "errors" ? ["Which routes fail", { sort: "failed" }] : picked === "latency_p95_ms" ? ["Which routes are slow", {}] : up > 1 && (picked === "cpu_cores" || picked === "memory_bytes") ? ["Which instance", { show: "instances" }] : ["All numbers", {}];
  return (
    <div className="ap-figure">
      <Chart key={env.name} of={of} readings={readings} below={below} metric={asked.metric} pick={(metric) => go({ metric }, true)} to={window.to} at={window.at} since={began} runs={!!up || waking} marks={marks} rests={rests} follow={follow} />
      <button type="button" className="ap-dig" onClick={() => go({ place: "numbers", ...next[1] })}>
        {next[0]}
        <ArrowRight />
      </button>
      {numbers && unmeasured(numbers) && <p className="ap-blind">roll can't measure its CPU and memory here.</p>}
    </div>
  );
}

/** What the live one did to it, once there's enough to say so. */
export function useEffectOf({ app }: Desk): Effect | undefined {
  const env = app.env.value;
  const live = app.deploys.value && livesOf(app.deploys.value).get(env?.active?.id ?? "");
  const first = !!app.deploys.value && livesOf(app.deploys.value).size < 2;
  const from = live && !first && !env?.crash_loop ? live.from : undefined;
  const hours = useMemo(() => (from ? hoursOf(from) : undefined), [from]);
  const at = hours ? numbersAt(app.id, app.name) : null;
  const before = useNumbers(at, hours?.before ?? { range: "1h" }).value;
  const after = useNumbers(at, hours?.after ?? { range: "1h" }).value;
  return useMemo(() => (hours && before && after && before !== none && after !== none ? effectOf(before, after, hours.from, hours.over) : undefined), [hours, before, after]);
}

const PARTS = { compute: "Compute", out: "Traffic out", builds: "Builds", stored: "Stored" };
/** What the whole app cost this month, or only the environment that's chosen. */
export function Cost({ desk: { app, asked, go }, follow }: { desk: Desk; follow: Follow }) {
  const heard = useBill(app.id, asked.month);
  const env = app.env.value!;
  const several = app.service.value!.environments.length > 1;
  const own = several && asked.spend === "environment";
  const bill = heard.value === none ? null : heard.value;
  const shown = useMemo(() => {
    if (!bill?.metered) return undefined;
    if (!own) return bill;
    const part = bill.environments.find((e) => (env.ephemeral ? e.previews : e.name === env.name));
    // One that used nothing isn't in the answer.
    return part ? { ...bill, ...part, name: undefined } : { ...bill, total_usd: 0, projected_usd: 0, days: bill.days.map((d) => ({ ...d, usd: 0 })), parts: bill.parts.map((p) => ({ ...p, usd: 0 })) };
  }, [bill, own, env.name, env.ephemeral]);
  if (bill === null || (bill && !bill.metered)) return null;
  // One that never ran has no bill to look at yet.
  if (bill && !asked.month && !bill.total_usd && !bill.environments.length) return null;
  return (
    <Spend
      bill={shown}
      month={asked.month}
      late={heard.error && !bill ? heard.again : undefined}
      of={own ? `Only ${env.ephemeral ? "previews" : envName(env.name)}` : several ? "All environments" : ""}
      other={several ? () => go({ spend: own ? null : "environment" }, true) : undefined}
      parts={PARTS}
      since={app.service.value!.created_at / 1000}
      pick={(month) => go({ month }, true)}
      follow={follow}
    />
  );
}
