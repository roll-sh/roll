import type { Analytics, AppSeries, CspGroup, Metrics, ProfileFrame, RouteStat, SloIndicator, SloReport, SplitStat, Vital, VitalName, Vitals } from "@/lib/apps-api";
import { formatCount } from "@/lib/format-count";
import { as, sizeOf } from "../chart";
import type { Series } from "../numbers";

/*
 * What the Numbers place says, from the answers it's read from. Everything here is a count or a time
 * somebody else measured: where nobody did, it's said so, and never a 0.
 */

export const time = (ms: number) => as.ms.read(ms).join("");
export const bytes = (n: number) => sizeOf(n).join(" ");
const plural = (n: number, one: string, many = one + "s") => `${formatCount(n)} ${n === 1 ? one : many}`;
/** "0.4%", "14%", "<0.1%". */
export const share = (part: number, of: number) => {
  const v = of ? (part / of) * 100 : 0;
  return v && v < 0.1 ? "<0.1%" : `${v < 10 ? v.toFixed(1).replace(".0", "") : Math.round(v)}%`;
};
/** "1 in 7", as people say a share that isn't tiny. */
export function oneIn(part: number, of: number): string {
  const v = of ? part / of : 0;
  if (v >= 0.95) return "nearly all";
  if (v > 0.5) return "more than half";
  if (v >= 0.4) return "half";
  return v ? `1 in ${formatCount(Math.round(1 / v))}` : "none";
}

/* Routes */
export type RouteSort = "slow" | "failed" | "asked";
/** Fewer requests than this say nothing about how fast one is. */
const ENOUGH = 5;
/** Somebody is told from here on, where nobody set another share (docs/apps/http-api.md, `run.alerts`). */
export const FAILS = 5;
/** What the server folds the rest into. */
const isRest = (r: RouteStat) => r.route === "*" && r.method === "*";
export const routeName = (r: Pick<RouteStat, "method" | "route">) => (isRest(r as RouteStat) ? "Everything else" : `${r.method} ${r.route}`);
const order: Record<RouteSort, (a: RouteStat, b: RouteStat) => number> = {
  slow: (a, b) => Number(b.requests >= ENOUGH) - Number(a.requests >= ENOUGH) || b.p95_ms - a.p95_ms,
  failed: (a, b) => b.errors - a.errors || b.client_errors - a.client_errors,
  asked: (a, b) => b.requests - a.requests,
};
export const sortRoutes = (all: readonly RouteStat[], by: RouteSort): RouteStat[] => [...all].sort((a, b) => Number(isRest(a)) - Number(isRest(b)) || order[by](a, b));
/** The one that fails so often that somebody has to look: the most failures first. */
export const failing = (all: readonly RouteStat[], pct = FAILS) => sortRoutes(all, "failed").find((r) => !isRest(r) && r.errors >= 3 && (r.errors / r.requests) * 100 >= pct);

export type Said = { title: string; text?: string; bad?: boolean };
/** The answer to what they're sorted by, in a sentence. */
export function sayRoutes(all: readonly RouteStat[], by: RouteSort): Said {
  const named = sortRoutes(all, by).filter((r) => !isRest(r));
  const [first, next] = named;
  if (by === "failed") {
    const n = all.reduce((a, r) => a + r.errors, 0);
    if (!n) return { title: "Nothing failed", text: "Every request of the last hour got an answer." };
    return { title: `${routeName(first)} fails the most`, text: `${plural(first.errors, "request")} of ${formatCount(first.requests)} in the last hour, ${oneIn(first.errors, first.requests)}.${next?.errors ? ` Then ${routeName(next)} with ${formatCount(next.errors)}.` : " No other route failed."}`, bad: (first.errors / first.requests) * 100 >= FAILS };
  }
  const total = all.reduce((a, r) => a + r.requests, 0);
  if (by === "asked") return { title: `${routeName(first)} is asked the most`, text: `${plural(first.requests, "request")} in the last hour, ${share(first.requests, total)} of all of them.` };
  if (first.requests < ENOUGH) return { title: "Too few requests to compare", text: `${plural(total, "request")} in the last hour.` };
  const others = next && next.requests >= ENOUGH ? ` The next one is ${routeName(next)} with ${time(next.p95_ms)}.` : "";
  return { title: `${routeName(first)} is the slowest`, text: `1 in 20 takes longer than ${time(first.p95_ms)}.${others}` };
}
export const findRoutes = (all: readonly RouteStat[], find: string) => {
  const words = find.trim().toLowerCase().split(/\s+/).filter(Boolean);
  return words.length ? all.filter((r) => words.every((w) => routeName(r).toLowerCase().includes(w))) : all;
};
/** A name without what its parameters are called, so a trace's `GET /items/{id}` is the log's `GET /items/:id`. */
const shape = (name: string) => name.replace(/:[\w-]+|\{[^}]*\}|\[[^\]]*\]|<[^>]*>/g, "*").replace(/\/$/, "").toLowerCase();
/** What of a route stands in every request for it, to look for in the log: `/orders/` of `/orders/:id`. */
export const pathOf = (r: RouteStat) => (r.method === "*" ? "" : r.route.split(/[:{[<*]/)[0].replace(/^\/$/, ""));
export const sameRoute = (trace: string, r: RouteStat) => shape(trace) === shape(routeName(r));

/* Instances */
/** The one that's much slower than the others, or fails while they don't. */
export function oddOne(all: readonly SplitStat[]): { it: SplitStat; why: string; fails?: boolean } | undefined {
  const heard = all.filter((s) => s.requests >= 20);
  if (heard.length < 2) return undefined;
  for (const it of [...heard].sort((a, b) => b.p95_ms - a.p95_ms)) {
    const rest = heard.filter((s) => s !== it);
    const usual = rest.map((s) => s.p95_ms).sort((a, b) => a - b)[rest.length >> 1];
    if (it.p95_ms >= 100 && it.p95_ms >= 2 * usual) return { it, why: `1 in 20 of its requests takes longer than ${time(it.p95_ms)}. For the others it's ${time(usual)}.` };
    const fails = (s: SplitStat) => (s.errors / s.requests) * 100;
    if (fails(it) >= FAILS && rest.every((s) => fails(s) < 1)) return { it, fails: true, why: `${share(it.errors, it.requests)} of its requests fail. The others answer.` };
  }
  return undefined;
}
/** `ins_7kq2` as it's read out. */
export const instanceName = (id: string) => id.replace(/^ins_/, "");

/* Over time */
/** The most steps a chart draws; more of them can't be told apart. */
const STEPS = 360;
/**
 * `…/metrics` as the chart reads numbers, for a server that has none of these in `/numbers`. It says 0
 * where nothing was measured, so what can't be a real 0 is left out: a latency without a request, what
 * an instance used while none ran.
 */
export function seriesOf(m: Metrics): Series {
  const own = m.step ?? 1;
  const by = Math.max(1, Math.ceil(m.minutes.length / STEPS));
  const step_s = own * by * 60;
  const n = Math.ceil(m.minutes.length / by);
  const each = <T,>(f: (from: number, to: number) => T) => Array.from({ length: n }, (_, i) => f(i * by, Math.min(m.minutes.length, (i + 1) * by)));
  const sum = (v: readonly number[], a: number, b: number) => v.slice(a, b).reduce((x, y) => x + y, 0);
  const most = (v: readonly number[], a: number, b: number) => Math.max(0, ...v.slice(a, b));
  const awake = each((a, b) => (most(m.instances, a, b) || sum(m.requests, a, b) ? 1 : 0));
  /** A second of it. */
  const rate = (v: readonly number[]) => each((a, b) => (awake[a / by] ? sum(v, a, b) / ((b - a) * own * 60) : null));
  const slow = (v: readonly number[]) => each((a, b) => (sum(m.requests, a, b) ? most(v, a, b) : null));
  const all = (v: readonly number[]) => v.reduce((a, b) => a + b, 0);
  const woke = m.cold_start_ms.filter((_, i) => m.cold_starts[i]);
  const from = (m.minutes[0] ?? 0) * 60;
  return {
    range: "24h",
    step_s,
    from,
    to: from + n * step_s,
    awake,
    series: {
      requests: rate(m.requests),
      latency_p95_ms: slow(m.p95_ms),
      latency_p99_ms: slow(m.p99_ms),
      cold_starts: rate(m.cold_starts),
      cold_start_p95_ms: each((a, b) => (sum(m.cold_starts, a, b) ? most(m.cold_start_ms, a, b) : null)),
      over_capacity: rate(m.over_capacity),
      egress_bytes: rate(m.egress_bytes),
    },
    totals: { requests: all(m.requests), latency_p99_ms: null, cold_starts: all(m.cold_starts), cold_start_p95_ms: woke.length ? Math.max(...woke) : null, over_capacity: all(m.over_capacity), egress_bytes: all(m.egress_bytes) },
  } as Series;
}
/** Every step with its numbers as they were counted, for a spreadsheet. A step without one stays empty. */
export function csvOf(n: Series): string {
  const keys = Object.keys(n.series).filter((k) => n.series[k]);
  const rows = n.awake.map((_, i) => [new Date((n.from + i * n.step_s) * 1000).toISOString(), ...keys.map((k) => n.series[k]![i] ?? "")].join(","));
  return [["time", ...keys].join(","), ...rows].join("\n") + "\n";
}

/* Visitors */
export function visitsOf(a: Analytics): Series {
  const step_s = a.step * 60;
  // The answer's last step begins right now, so nobody can be in it yet.
  const steps = a.series.slice(0, Math.max(1, Math.floor(a.minutes / a.step)));
  const from = Math.floor((steps[0]?.t ?? 0) / 1000);
  return {
    range: "24h",
    step_s,
    from,
    to: from + steps.length * step_s,
    awake: steps.map(() => 1),
    series: { visitors: steps.map((s) => s.visitors), views: steps.map((s) => s.views) },
    totals: { visitors: a.visitors, views: a.page_views },
  } as Series;
}
const regions = typeof Intl !== "undefined" && "DisplayNames" in Intl ? new Intl.DisplayNames(["en"], { type: "region" }) : undefined;
export function countryName(code: string): string {
  try {
    return (/^[A-Z]{2}$/.test(code) && regions?.of(code)) || code;
  } catch {
    return code;
  }
}

/* Page speed */
/** Google's own thresholds: good up to the first, poor past the second (crates/apps-control/src/vitals.rs). */
export const VITALS: readonly { id: VitalName; name: string; short: string; good: number; poor: number }[] = [
  { id: "lcp", name: "The main part of the page is there", short: "Shows", good: 2500, poor: 4000 },
  { id: "inp", name: "It reacts to a tap or a key", short: "Reacts", good: 200, poor: 500 },
  { id: "cls", name: "Things jump around while it loads", short: "Jumps", good: 0.1, poor: 0.25 },
  { id: "fcp", name: "Something shows at all", short: "First", good: 1800, poor: 3000 },
  { id: "ttfb", name: "The server starts to answer", short: "Answers", good: 800, poor: 1800 },
];
export const vitalRead = (id: VitalName, v: number) => (id === "cls" ? v.toFixed(2).replace(/^0\.00$/, "0") : time(v));
export const RATING: Record<Vital["rating"], string> = { good: "Good", "needs-improvement": "Could be better", poor: "Poor" };
const worse = { good: 0, "needs-improvement": 1, poor: 2 } as const;
/** How the three that count for a page stand, by the worst of them. */
export function saySpeed({ metrics }: Pick<Vitals, "metrics">): Said {
  const core = VITALS.slice(0, 3).flatMap((v) => (metrics[v.id] ? [{ ...v, is: metrics[v.id]! }] : []));
  const [bad] = [...core].sort((a, b) => worse[b.is.rating] - worse[a.is.rating]);
  if (!bad) return { title: "Nothing measured yet" };
  const read = vitalRead(bad.id, bad.is.p75);
  if (bad.is.rating === "good") return { title: "Pages are fast", text: `For 3 in 4 people the page is there within ${vitalRead("lcp", metrics.lcp?.p75 ?? 0)}.` };
  const title = { lcp: "Pages take a while to show", inp: "Pages are slow to react", cls: "Things jump around while pages load", fcp: "", ttfb: "" }[bad.id];
  const text = bad.id === "cls" ? `1 in 4 people see more than ${read} of movement. Up to ${bad.good} is good.` : `1 in 4 people wait longer than ${read}. Up to ${vitalRead(bad.id, bad.good)} is good.`;
  return { title, text, bad: bad.is.rating === "poor" };
}

/* What browsers blocked */
const KIND: Record<string, string> = { script: "Script", style: "Styles", img: "Image", font: "Font", connect: "Request", frame: "Frame", media: "Video or sound", worker: "Worker", manifest: "Manifest", object: "Plugin", form: "Form", child: "Frame", base: "Base address" };
/** `script-src-elem` is allowed by `script-src` where a policy doesn't tell them apart. */
const parent = (directive: string) => directive.replace(/-(elem|attr)$/, "");
export function blockedName(g: Pick<CspGroup, "directive" | "blocked">): string {
  const what = KIND[g.directive.split("-")[0]] ?? sentence(g.directive);
  if (g.blocked === "inline") return `${what} written into the page`;
  if (g.blocked === "eval") return "Code made while it runs";
  if (g.blocked === "data:") return `${what} in the page's own data`;
  return g.blocked === "other" ? what : `${what} from ${g.blocked.replace(/^https?:\/\//, "")}`;
}
/** What the app's policy needs for it, where naming it is a safe way to let it in. */
export function allowOf({ directive, blocked }: Pick<CspGroup, "directive" | "blocked">): string | undefined {
  return /^(https?|wss?):\/\/|^(data|blob):$/.test(blocked) ? `${parent(directive)} ${blocked}` : undefined;
}

/* Its goal */
/** "99.96%", as many digits as tell it from its goal; it never rounds up to 100. */
export const kept = (v: number) => `${v === 100 ? "100" : (Math.floor(v * 1000) / 1000).toFixed(3).replace(/\.?0+$/, "")}%`;
export function sayGoal(r: SloReport): Said {
  const { slo, availability: a, latency: l, burning } = r;
  if (!slo) return { title: "It has no goal" };
  const days = slo.window_days ?? 28;
  if (!a || a.sli === null) return { title: `Its goal is ${slo.objective}%`, text: "Nobody asked it anything yet, so there's nothing to count." };
  const lost = [a, l].filter((x): x is SloIndicator => !!x && (x.budget_left ?? 1) < 0);
  const quick = burning && `In the last ${burning.window === "1h" ? "hour" : "six hours"} ${burning.indicator === "latency" ? "too many were slow" : "requests failed"} ${Math.round(burning.burn_rate)} times as fast as the goal allows.`;
  if (lost.length) return { title: "It missed its goal", text: quick || `${kept((lost[0].sli ?? 0))} of the requests ${lost[0] === l ? "were fast enough" : "got an answer"} in the last ${days} days. The goal is ${slo.objective}%.`, bad: true };
  if (quick) return { title: "It's using up its room fast", text: quick, bad: true };
  return { title: "It keeps its goal", text: `${kept(a.sli)} of the requests got an answer in the last ${days} days. The goal is ${slo.objective}%.` };
}
/** How many more may still go wrong before the goal is missed. */
export const roomOf = (i: SloIndicator, objective: number) => Math.max(0, Math.floor(i.total * (1 - objective / 100)) - i.bad);

/* Its disk */
type Volume = NonNullable<Metrics["volume"]>;
const GB = 1024 ** 3;
export function diskOf(v: Volume, used?: { bytes: number }) {
  const bytes = used?.bytes ?? v.points.at(-1)?.bytes;
  return bytes === undefined ? undefined : { bytes, size: v.size_gb * GB, part: bytes / (v.size_gb * GB), days: v.full_in_days };
}
/** "in about 12 days"; past a year nobody plans by it. */
export function fullIn(days: number | null): string | undefined {
  if (days === null || days > 365) return undefined;
  return days < 1 ? "within a day" : days < 1.5 ? "in about a day" : days < 60 ? `in about ${Math.round(days)} days` : `in about ${Math.round(days / 30)} months`;
}
export function sayDisk(v: Volume, used?: { bytes: number }): Said {
  const d = diskOf(v, used);
  if (!d) return { title: "Its disk isn't measured yet", text: "It's measured every hour while it runs." };
  const full = fullIn(d.days);
  const of = `${bytes(d.bytes)} of ${bytes(d.size)} used.`;
  if (d.part >= 0.99) return { title: "Its disk is full", text: of, bad: true };
  return { title: full ? `Its disk is full ${full}` : "Its disk has room", text: full ? `${of} That's at the pace of the last week.` : of, bad: d.part >= 0.9 || (d.days ?? 99) < 7 };
}
/** An hour without a point wasn't measured. */
export function diskSeries(v: Volume): Series {
  const first = v.points[0]?.hour ?? 0;
  const n = v.points.length ? v.points.at(-1)!.hour - first + 1 : 0;
  const values: (number | null)[] = Array(n).fill(null);
  for (const p of v.points) values[p.hour - first] = p.bytes;
  return { range: "7d", step_s: 3600, from: first * 3600, to: (first + n) * 3600, awake: values.map((x) => (x === null ? null : 1)), series: { bytes: values }, totals: { bytes: values.at(-1) ?? null } } as Series;
}

/* Its own */
export const seriesId = (s: AppSeries) => [s.name, ...s.attrs.map((a) => `${a.key}=${a.value}`)].join(" ");
/** "orders placed": as it's named, without what holds the words together. */
export const metricName = (name: string) => name.replace(/[._]+/g, " ");
const UNITS: Record<string, string> = { "1": "", "{request}": "", s: "s", ms: "ms", By: "B", "%": "%" };
export function readOwn(s: Pick<AppSeries, "unit" | "shows">, v: number): readonly [string, string] {
  const unit = UNITS[s.unit] ?? s.unit;
  const after = s.shows === "per_second" ? "/s" : "";
  if (unit === "ms" || unit === "s") {
    const [n, u = ""] = as.ms.read(unit === "s" ? v * 1000 : v);
    return [n, u + after];
  }
  if (unit === "B") {
    const [n, u] = sizeOf(v);
    return [n, ` ${u}${after}`];
  }
  return [as.rate.read(v)[0]!, (unit && ` ${unit}`) + after];
}
export function ownSeries(s: AppSeries, step_minutes: number): Series {
  const step = step_minutes * 60_000;
  const from = s.points[0]?.[0] ?? 0;
  const n = s.points.length ? Math.round((s.points.at(-1)![0] - from) / step) + 1 : 0;
  const values: (number | null)[] = Array(n).fill(null);
  for (const [t, v] of s.points) values[Math.round((t - from) / step)] = v;
  return { range: "24h", step_s: step / 1000, from: from / 1000, to: (from + n * step) / 1000, awake: values.map((v) => (v === null ? null : 1)), series: { value: values }, totals: { value: null } } as Series;
}

/* What its code spends time on */
/** "roundLikeShop" and "src/price.ts:74". */
export function frameName(name: string): { name: string; at?: string } {
  const cut = name.match(/^(.+?)\s+((?:[\w@.~-]+[/:])*[\w@.~-]+(?::\d+)+|node:\S+)$/);
  return cut ? { name: cut[1], at: cut[2] } : { name };
}
/** By itself, wherever it's called from: the most first. */
export function hottest(root: ProfileFrame, n = 6): { name: string; self: number }[] {
  const all = new Map<string, number>();
  const walk = (f: ProfileFrame) => {
    if (f !== root && f.name !== "other") all.set(f.name, (all.get(f.name) ?? 0) + f.self);
    f.children.forEach(walk);
  };
  walk(root);
  return [...all].map(([name, self]) => ({ name, self })).sort((a, b) => b.self - a.self).filter((f) => f.self > 0).slice(0, n);
}
export type Bar = { frame: ProfileFrame; depth: number; x: number; width: number; path: string };
/** What's too narrow to see isn't drawn, and nothing deeper than anybody reads. */
const NARROW = 0.002;
const DEEP = 40;
/** Every frame of a flame where it's drawn, as parts of its width. */
export function flameOf(root: ProfileFrame): Bar[] {
  const all: Bar[] = [];
  const lay = (frame: ProfileFrame, depth: number, x: number, path: string) => {
    const width = root.total ? frame.total / root.total : 0;
    if (width < NARROW || depth > DEEP) return;
    all.push({ frame, depth, x, width, path });
    let next = x;
    frame.children.forEach((c, i) => {
      lay(c, depth + 1, next, `${path}.${i}`);
      next += root.total ? c.total / root.total : 0;
    });
  };
  lay(root, 0, 0, "0");
  return all;
}

const sentence = (s: string) => s && s[0].toUpperCase() + s.slice(1);
