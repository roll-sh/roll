import type { AppEvent, Run, Service } from "@/lib/apps-api";
import { env as envPath, svc } from "@/lib/apps-services";
import type { Heard } from "@/lib/known";
import { formatCount } from "@/lib/format-count";
import { as, sizeOf, type Mark, type Reading } from "../chart";
import { useSpend, type Bill, type OrNone, type Series } from "../numbers";
import { paced } from "../pace";
import type { Rest } from "../trace";
import type { Deploy, Env } from "./data";
import { brokenOf, livesOf, pausesOf, titleOf } from "./model";
import { sentence } from "./words";

/** Where an environment's numbers are, without `/numbers`. */
export const numbersAt = envPath;
/** The app's month, with each environment's part of it. Previews are one, and have no name. */
export type AppBill = { environments: (Bill & { name: string | null; previews?: boolean })[] };
export const useBill = (id: string, month?: string): Heard<OrNone<(Bill & AppBill) | { month: string; metered: false; why: string }>> => useSpend<AppBill>(svc(id), month);

/** "0.4", "7", "100". */
const percent = (v: number) => (v > 0 && v < 0.05 ? "<0.1" : v < 10 ? v.toFixed(1).replace(".0", "") : String(Math.round(v)));
const cores = (v: number) => (v < 0.995 ? v.toFixed(2) : v < 9.95 ? v.toFixed(1) : String(Math.round(v))).replace(/\.0+$/, "");
/** The server tells somebody at these, where nobody set others. */
const USUAL = { failed: 5, near: 90 };
/** A minute is counted within two or three. */
const SOON = 5 * 60_000;

const cpu: Reading = {
  key: "cpu_cores",
  name: "CPU",
  read: (v, at) => {
    const most = at("cpu_limit_cores");
    return [cores(v), most ? ` / ${cores(most)}` : ""];
  },
  axis: cores,
  wrong: { key: "cpu_near", say: () => "high" },
};
const ram: Reading = {
  key: "memory_bytes",
  name: "Memory",
  scale: "bytes",
  read: (v, at) => {
    const limit = at("memory_limit_bytes");
    if (!limit) return as.bytes.read(v);
    const [most, unit] = sizeOf(limit);
    return [sizeOf(v, limit)[0], ` / ${most} ${unit}`];
  },
  axis: (v) => sizeOf(v).join(" "),
  wrong: { key: "memory_near", say: () => "high" },
};
/** It ran a while and the server has no number of what it used: some runtimes don't say. */
export function unmeasured({ awake, series }: Series): boolean {
  const none = (key: string) => !!series[key] && series[key].every((v) => v === null);
  return none("cpu_cores") && none("memory_bytes") && awake.filter(Boolean).length >= 3;
}
/** A server without `/numbers` keeps an hour's peak past a week, and no average (minutes.ts). */
const peaks = ({ step_s, series }: Series) => step_s >= 3600 && !series.cpu_limit_cores;
/** What it's asked first, how it answers, then what that takes. */
export function readingsOf(numbers: Series, { alerts, tcp, udp }: Pick<Run, "alerts" | "tcp" | "udp">): readonly Reading[] {
  const [failed, slow] = [alerts?.error_pct || USUAL.failed, alerts?.p95_ms];
  // Some runtimes don't say what an instance uses. Nothing is said of it then, and not that it's none.
  const said = (peaks(numbers) ? [{ ...cpu, name: "Peak CPU" }, { ...ram, name: "Peak memory" }] : [cpu, ram]).filter((r) => numbers.series[r.key]?.some((v) => v !== null) || !numbers.awake.some(Boolean));
  if (tcp || udp) return [paced(numbers, { key: "requests", name: "Connections" }), ...said];
  return [
    paced(numbers, { key: "requests", name: "Requests", wrong: { key: "failing", counted: true, say: () => "" } }),
    {
      key: "errors",
      name: "Failed",
      from: (at) => (at("requests") ? ((at("errors") ?? 0) / at("requests")!) * 100 : null),
      read: (v) => [percent(v), "%"],
      hot: (v) => v >= failed,
      // Said once, where it's also said how much of all it is.
      wrong: { key: "failing", counted: true, say: (n) => `${formatCount(n)} in all` },
    },
    { key: "latency_p95_ms", name: "Latency p95", ...as.ms, also: { key: "latency_p50_ms", name: "p50" }, ...(slow && { hot: (v) => v >= slow }) },
    ...said,
  ];
}
/** The answer, and in it where too many failed and where it came near what it may use. `first`: when it was first live, in ms. */
export function readyOf(numbers: Series, alerts?: Run["alerts"], first?: number): Series {
  const { requests, errors } = numbers.series;
  // Its first minute isn't counted yet. That nothing ran while it was built isn't what somebody waits to see.
  if (first && Math.abs(numbers.to * 1000 - first) < SOON && !requests?.some((v) => v !== null) && !numbers.series.instances?.some(Boolean)) {
    const none = numbers.awake.map(() => null);
    return { ...numbers, awake: none, series: { ...numbers.series, instances_max: none } };
  }
  // A busy app always has one that fails somewhere. Red is where somebody has to look; how many there were counts all of them.
  const failing = errors?.map((v, i) => (v && requests?.[i] && v / requests[i]! >= (alerts?.error_pct || USUAL.failed) / 100 ? v : v && 0));
  const totals = { ...numbers.totals, failing: numbers.totals.errors ?? null };
  // Files are served with nothing running, so where nobody came nothing slept.
  if (numbers.series.requests && !numbers.series.instances) {
    const none = (all: Series["awake"] = []) => all.map((v, i) => (v === null && numbers.awake[i] !== null ? 0 : v));
    return { ...numbers, totals, awake: numbers.awake.map((a) => (a === null ? null : 1)), series: { ...numbers.series, failing, requests: none(requests), errors: none(errors) } };
  }
  // Counting a request that nothing answered takes a moment, which isn't being awake.
  const awake = numbers.awake.map((a) => (a !== null && a < 0.005 ? 0 : a));
  const near = (of: string, limit: string, at: number) => {
    const [used, most] = [numbers.series[of], numbers.series[limit]];
    return used?.map((v, i) => (v === null ? null : Number(!!most?.[i] && v >= (most[i]! * at) / 100)));
  };
  return { ...numbers, totals, awake, series: { ...numbers.series, failing, cpu_near: near("cpu_cores", "cpu_limit_cores", alerts?.cpu_pct || USUAL.near), memory_near: near("memory_bytes", "memory_limit_bytes", alerts?.memory_pct || USUAL.near) } };
}

type Known = { service: Service; env: Env; run: Run; deploys: readonly Deploy[]; events: readonly AppEvent[]; now: number };
/** How long the log of who changed what goes back. What's older and still so was so all the time. */
const LOG = 7 * 86_400;
/** The server looks this far back for the crashes that make a loop of them. */
const LOOP = 600_000;
/** Why nothing ran, where it wasn't asleep, in unix seconds; still so without `to`. The last one that covers a moment is right. */
export function restsOf({ service, env, run, deploys, events, now }: Known): Rest[] {
  const all: Rest[] = [];
  if (service.run.type === "cron") all.push({ from: 0, say: "Between runs" });
  else if (run.min_instances > 0) all.push({ from: 0, say: "Nothing ran" });
  const lives = [...livesOf(deploys).values()].map((l) => l.from / 1000);
  // Its deployments come a hundred at a time, and older ones may have answered.
  if (deploys.length < 100) all.push({ from: 0, to: lives.length ? Math.min(...lives) : undefined, say: "Nothing was live" });
  const own = events.filter((e) => e.environment === env.name).sort((a, b) => a.at - b.at);
  const pauses = pausesOf(events, env.name).map((p) => ({ ...p, at: p.at / 1000 }));
  // Its hours pause it without a word in the log.
  if (env.pause_schedule) all.push({ from: 0, say: "Paused or asleep" });
  else if (env.paused && !pauses.at(-1)?.on) all.push({ from: now / 1000 - LOG, say: "Paused" });
  for (const [i, p] of pauses.entries()) if (p.on) all.push({ from: p.at, to: pauses[i + 1]?.at, say: "Paused" });
  const files = env.volume_work;
  if (files?.kind === "restore") all.push({ from: files.started_at / 1000, to: files.finished_at ? files.finished_at / 1000 : undefined, say: "Restoring" });
  let down: number | undefined;
  let fell: number[] = [];
  const ended = (at?: number) => {
    if (down !== undefined) all.push({ from: down, to: at, say: "Down", bad: true });
    down = undefined;
  };
  for (const e of own) {
    if (e.kind === "instance.crashed") fell.push(e.at);
    // It's called down after a few crashes. It was already at the first of them.
    else if (e.kind === "crash_loop") down ??= (fell.find((at) => at > e.at - LOOP) ?? e.at) / 1000;
    else if (e.kind === "deploy.active") {
      ended(e.at / 1000);
      fell = [];
    }
  }
  if (env.crash_loop || env.state === "crashed") {
    down ??= (fell[0] ?? env.crash_loop?.last_at ?? now) / 1000;
    ended();
  }
  return all;
}

/** Every deploy that went live, where it did. */
export function marksOf(deploys: readonly Deploy[], events: readonly AppEvent[], env: string, href: (id: string) => string): Mark[] {
  const broken = brokenOf(events, env);
  const lives = livesOf(deploys);
  return deploys.flatMap((d) => {
    const live = lives.get(d.id);
    if (!live) return [];
    const { title, how } = titleOf(d, deploys);
    return [{ at: live.from / 1000, label: how === "back" ? `Rolled back to ${title}` : title, href: href(d.id), bad: broken.has(d.id) }];
  });
}

const HOUR = 3600;
/** The hour before one went live, and its first hour, as `/numbers` is asked for them. The second is this hour while it isn't over. */
export function hoursOf(live: number, now = Date.now()) {
  const minute = Math.floor(live / 60_000) * 60;
  const over = now / 1000 > minute + 60 + HOUR + 90;
  return { from: minute + 60, over, before: { range: "1h", to: minute } as const, after: over ? ({ range: "1h", to: minute + 60 + HOUR } as const) : ({ range: "1h" } as const) };
}
export type Effect = { text: string; worse: boolean };
/** A few requests say nothing about it. */
const ENOUGH = 50;
const share = (v: number) => `${v < 0.1 ? "under 0.1" : percent(v)}%`;
const time = (ms: number) => as.ms.read(ms).join("");
/** What a deploy did to it: its first hour beside the hour before. Nothing where there's too little to say so. */
export function effectOf(before: Series, after: Series, from: number, over: boolean): Effect | undefined {
  const sum = (n: Series, key: string, since: number) => (n.series[key] ?? []).reduce<number>((all, v, i) => all + (n.from + i * n.step_s >= since ? (v ?? 0) * n.step_s : 0), 0);
  const middle = (n: Series, key: string, since: number) => {
    const all = (n.series[key] ?? []).filter((v, i): v is number => v !== null && n.from + i * n.step_s >= since).sort((a, b) => a - b);
    return all.length ? all[all.length >> 1] : null;
  };
  const [was, is] = [sum(before, "requests", 0), sum(after, "requests", over ? 0 : from)];
  const parts: ((when: string) => string)[] = [];
  let worse = false;
  const say = (text: (when: string) => string, bad: boolean) => {
    // What got worse is what somebody has to see. What got better beside it isn't the news.
    if (worse && !bad) return;
    if (bad && !worse) parts.length = 0;
    worse ||= bad;
    parts.push(text);
  };
  const enough = was >= ENOUGH && is >= ENOUGH;
  const each = (n: Series, since: number) => {
    const [bytes, many] = [middle(n, "memory_bytes", since), middle(n, "instances", since)];
    return bytes && many ? bytes / many : null;
  };
  if (enough) {
    const [a, b] = [(sum(before, "errors", 0) / was) * 100, (sum(after, "errors", over ? 0 : from) / is) * 100];
    if (Math.abs(b - a) >= 1 && Math.max(a, b) >= 2 * Math.min(a, b)) say((when) => `${when} ${b ? share(b) : "none"} of the requests failed, ${a ? share(a) : "none"} before`, b > a);
    // A percentile of percentiles isn't one: the whole hour's where it's over, and about it until then.
    const [p, q] = [before.totals.latency_p95_ms, over ? after.totals.latency_p95_ms : middle(after, "latency_p95_ms", from)];
    if (p && q && Math.abs(q - p) >= 20 && Math.max(p, q) >= 1.4 * Math.min(p, q)) say((when) => `${when} latency p95 was ${over ? "" : "about "}${time(q)}, ${time(p)} before`, q > p);
  }
  // Only what was measured both times is said to be as before.
  const same = enough && !!before.totals.latency_p95_ms && !!after.totals.latency_p95_ms;
  const [m, n] = [each(before, 0), each(after, over ? 0 : from)];
  if (m && n && n >= 1.3 * m) say((when) => `${when} each instance used ${sizeOf(n).join(" ")} of memory, ${sizeOf(m).join(" ")} before`, true);
  if (parts.length) return { text: parts.map((p, i) => sentence(p(i ? "" : over ? "In its first hour" : "So far").trim()) + ".").join(" "), worse };
  return same ? { text: over ? "In its first hour it was as fast as before, and no more requests failed." : "So far it's as fast as before, and no more requests fail.", worse } : undefined;
}
