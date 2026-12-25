/**
 * Search analytics (`GET /v1/search/clusters/{id}/analytics`): what an index is searched for,
 * which searches find nothing and which results nobody clicks, and the Relevance tab's actions
 * that answer them (a synonym, a query rule).
 */

export const ANALYTICS_RANGES = ["24h", "7d", "30d"] as const;
export type AnalyticsRange = (typeof ANALYTICS_RANGES)[number];

/** The index setting that turns analytics on (roll's own; off by default). */
export const ANALYTICS_SETTING = "index.roll.analytics.enabled";

export interface QueryRow {
  query: string;
  searches: number;
  no_hits: number;
  /** Hits per search that found any. */
  avg_hits?: number | null;
  avg_latency_ms?: number | null;
  clicks?: number;
  /** Clicks per search (0–1); null without searches. */
  ctr?: number | null;
  /** 1-based, over the clicks that said where. */
  avg_position?: number | null;
  /** `roll_conversion` events for the query, per search, and their value. */
  conversions?: number;
  conversion_rate?: number | null;
  value?: number;
}

export interface SearchAnalytics {
  range: AnalyticsRange;
  index: string | null;
  from: number;
  step_s: number;
  indices: string[];
  points: { at: number; searches: number; no_hits: number; clicks: number }[];
  totals: { searches: number; no_hits: number; no_hit_rate: number | null; clicks: number; ctr: number | null; conversions?: number; conversion_rate?: number | null; value?: number };
  top: QueryRow[];
  no_results: QueryRow[];
  low_ctr: QueryRow[];
  /** A/B tests on search applications, since each started (roll's: relevance-experiments.md). */
  experiments?: ExperimentResult[];
}

/** A variant's rate against the baseline's (a two-proportion z-test). */
export interface Comparison {
  p_value: number | null;
  state: "significant" | "not_yet_significant" | "not_enough_data";
  /** The variant's rate minus the baseline's; null: an arm has no trials. */
  difference?: number | null;
  /** The difference's 95% interval (Newcombe's, from the two Wilson intervals). */
  interval?: [number, number] | null;
}

export interface VariantResult {
  name: string;
  /** Trials: one visitor's query in an hour. */
  searches: number;
  clicks: number;
  conversions: number;
  value: number;
  ctr: number | null;
  conversion_rate: number | null;
  /** The rates' 95% Wilson intervals; null: no trials. */
  ctr_interval?: [number, number] | null;
  conversion_rate_interval?: [number, number] | null;
  /** Trials whose first search found nothing. */
  no_hits?: number;
  no_hit_rate?: number | null;
  /** The searches' 95th percentile, as a bucket's bound (under 1, 2, 4… ms); null: none timed. */
  p95_latency_ms?: number | null;
  /** Absent on the baseline itself. */
  vs_baseline?: { ctr: Comparison; conversion_rate: Comparison };
}

export interface ExperimentResult {
  application: string;
  experiment: string;
  /** The variant named `control`, else the first by name. */
  baseline: string;
  variants: VariantResult[];
}

/** A share in percentage points with its sign, to one decimal: "+2.4", "−0.8", "0.0". */
function points(v: number): string {
  const p = Math.round(v * 1000) / 10;
  if (p === 0) return "0.0";
  return `${p > 0 ? "+" : "\u2212"}${Math.abs(p).toFixed(1)}`;
}

/** An experiment as its application keeps it (`GET _application/search_application/{name}`). */
export interface StoredExperiment {
  id: string;
  ends_at?: number;
  promoted?: { variant: string; at: number };
}

/** Where an experiment stands: promoted (which variant), ended, or running. */
export function experimentStatus(e: StoredExperiment | undefined, now: number): { kind: "promoted"; variant: string } | { kind: "ended" } | { kind: "running" } | { kind: "unknown" } {
  if (!e) return { kind: "unknown" };
  if (e.promoted) return { kind: "promoted", variant: e.promoted.variant };
  if (e.ends_at != null && e.ends_at <= now) return { kind: "ended" };
  return { kind: "running" };
}

/** The promote route of one experiment (roll's: relevance-experiments.md, "Promoting a winner"). */
export function promotePath(application: string, experiment: string): string {
  return `/_application/search_application/${encodeURIComponent(application)}/_roll/experiments/${encodeURIComponent(experiment)}/_promote`;
}

export type AnalyticsList = "top" | "no_results" | "low_ctr";

/** A share as a whole percent; a share above zero but under 1% is "<1%", never "0%". */
export function percent(v: number | null | undefined): string {
  if (v == null) return "—";
  const p = v * 100;
  if (p > 0 && p < 1) return "<1%";
  return `${Math.round(p)}%`;
}

/** The analytics route's query string. */
export function analyticsQuery(index: string | null, range: AnalyticsRange): string {
  const q = new URLSearchParams({ range });
  if (index) q.set("index", index);
  return q.toString();
}

/** One per hour (or day) of the range, zero where nothing was recorded, oldest first. */
export function fillPoints(a: Pick<SearchAnalytics, "from" | "step_s" | "points">, now = Date.now() / 1000): SearchAnalytics["points"] {
  const by = new Map(a.points.map((p) => [p.at, p]));
  const out: SearchAnalytics["points"] = [];
  for (let at = a.from; at <= now; at += a.step_s) out.push(by.get(at) ?? { at, searches: 0, no_hits: 0, clicks: 0 });
  return out;
}
