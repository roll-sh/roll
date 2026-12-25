/**
 * Numbers over time and a month's spend: two answers of one shape on every product
 * (docs/numbers.md). Each product's own client has the calls.
 */
export type NumbersRange = "1h" | "6h" | "24h" | "7d" | "30d";

/** What a reading is answered as: its average, and its largest. */
export type Gauge<N extends string> = N | `${N}_max`;
/** What a time is answered as. */
export type Latency<N extends string> = `${N}_p50_ms` | `${N}_p95_ms` | `${N}_p99_ms`;

export interface Numbers<Series extends string> {
  range: NumbersRange;
  /** Coarser than the range's own when the finer numbers are past their days. */
  step_s: number;
  /** Unix seconds. Asking again with this `to` gives the same window. */
  from: number;
  to: number;
  /** Part of each step it was awake: 0 is asleep, null isn't known. Awake with a null value: there
   *  was nothing to measure. */
  awake: (number | null)[];
  /** A value per step, oldest first; what's counted is a second. A name that isn't there isn't
   *  measured here: leave it out, it isn't zero. */
  series: Partial<Record<Series, (number | null)[]>>;
  /** The whole window: what's counted as a count, a reading's average and largest, percentiles. */
  totals: Partial<Record<Series, number | null>>;
}

export interface Spend<Part extends string> {
  /** YYYY-MM, UTC. */
  month: string;
  metered: true;
  total_usd: number;
  /** The month's end at the rate so far; null until there's a full day to go by: show none. */
  projected_usd: number | null;
  /** Every day of the month so far, YYYY-MM-DD. */
  days: { day: string; usd: number }[];
  parts: { key: Part; usd: number }[];
}
/** roll doesn't meter it: show no spend. */
export interface NotMetered {
  month: string;
  metered: false;
  why: string;
}

export const numbersQuery = (range: NumbersRange, to?: number) => `?range=${range}${to === undefined ? "" : `&to=${to}`}`;
export const spendQuery = (month?: string) => (month ? `?month=${month}` : "");
