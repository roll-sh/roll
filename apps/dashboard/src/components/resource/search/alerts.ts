import type { AlertDelivery, AlertMetric, AlertRule } from "@/lib/search-alerts";
import { money } from "../spend";
import { took } from "../nosql/ran";

/** What somebody can be told about, in the page's words: no React, nothing asked for. */
export const WATCHED: readonly { id: string; of: AlertMetric; op: ">" | "<"; name: string; unit: string; usual: number; /** It's looked at over a stretch of time, not for the month. */ over: boolean }[] = [
  { id: "p99_ms", of: "p99_ms", op: ">", name: "The slowest 1% take over", unit: "ms", usual: 500, over: true },
  { id: "p95_ms", of: "p95_ms", op: ">", name: "The slowest 5% take over", unit: "ms", usual: 300, over: true },
  { id: "error_rate", of: "error_rate", op: ">", name: "More fail than", unit: "%", usual: 1, over: true },
  { id: "throttle_rate", of: "throttle_rate", op: ">", name: "More are rejected than", unit: "%", usual: 1, over: true },
  { id: "request_rate", of: "request_rate", op: ">", name: "It's asked more than", unit: "times a second", usual: 100, over: true },
  { id: "quiet", of: "request_rate", op: "<", name: "It's asked less than", unit: "times a second", usual: 0.1, over: true },
  { id: "month_cost_usd", of: "month_cost_usd", op: ">", name: "This month costs more than", unit: "$", usual: 20, over: false },
  { id: "spend_cap_pct", of: "spend_cap_pct", op: ">", name: "Of this month's limit it used", unit: "%", usual: 80, over: false },
];
export const OVER = [["1m", "in a minute"], ["5m", "in 5 minutes"], ["15m", "in 15 minutes"], ["1h", "in an hour"], ["24h", "in a day"]] as const;

const part = (v: number) => `${Number(v.toFixed(v < 1 ? 2 : 1))}%`;
const window = (w: string | null) => {
  if (!w) return "";
  const [, n, unit] = /^(\d+)([mh])$/.exec(w) ?? [];
  const known = OVER.find(([v]) => v === w)?.[1];
  return ` ${known ?? (n ? `in ${n} ${unit === "m" ? "minutes" : "hours"}` : `in ${w}`)}`;
};
/** What a rule waits for. */
export function inWords({ metric, op, threshold: n, window: w }: Pick<AlertRule, "metric" | "op" | "threshold" | "window">): string {
  const more = op.startsWith(">");
  const least = op.endsWith("=") ? (more ? "at least " : "at most ") : more ? "more than " : "less than ";
  const says: Record<AlertMetric, string> = {
    p99_ms: `The slowest 1% take ${least}${took(n)}`,
    p95_ms: `The slowest 5% take ${least}${took(n)}`,
    error_rate: `${least}${part(n)} of requests fail`,
    throttle_rate: `${least}${part(n)} of requests are rejected`,
    request_rate: `It's asked ${least}${Number(n.toFixed(2))} times a second`,
    month_cost_usd: `This month costs ${least}${money(n)}`,
    spend_cap_pct: `It used ${least}${part(n)} of this month's limit`,
  };
  const said = says[metric] + window(w);
  return said.charAt(0).toUpperCase() + said.slice(1);
}
/** What it was when it was last looked at. Nothing when nobody asked it anything. */
export function valueOf(metric: AlertMetric, v: number | null): string {
  if (v === null) return "";
  if (metric === "p99_ms" || metric === "p95_ms") return took(v);
  if (metric === "month_cost_usd") return money(v);
  return metric === "request_rate" ? `${Number(v.toFixed(2))} a second` : part(v);
}
/** What became of the newest thing that was sent. */
export function arrived(d: AlertDelivery | undefined): { says: string; bad?: boolean } {
  if (!d) return { says: "Nothing was sent yet" };
  if (d.status === "delivered") return { says: "The test arrived" };
  if (d.status === "failed" || d.last_error) return { says: `The test didn't arrive${d.last_error ? `: ${d.last_error.replace(/\.$/, "")}` : ""}.${d.status === "pending" ? " Trying again." : ""}`, bad: true };
  return { says: d.status === "pending" ? "The test is on its way" : "Something newer was sent instead" };
}
