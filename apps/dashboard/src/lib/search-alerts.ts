/**
 * roll search's health alerts (`/v1/search/clusters/{id}/alerts`, docs/search/README.md, "Health
 * alerts"): rules over a cluster's request metrics and this month's cost, kept by roll, and what
 * the Performance tab says about them.
 */


export type AlertMetric = "p99_ms" | "p95_ms" | "error_rate" | "throttle_rate" | "request_rate" | "month_cost_usd" | "spend_cap_pct";

export type AlertTarget = { type: "webhook"; url: string } | { type: "slack" | "discord"; install: string; channel: string };

export interface AlertRule {
  id: string;
  name: string;
  metric: AlertMetric;
  op: ">" | ">=" | "<" | "<=";
  threshold: number;
  /** `5m`, `2h`; null for `month_cost_usd` and `spend_cap_pct` (the month so far). */
  window: string | null;
  /** A webhook shows its origin only, never its path or secret. */
  targets: AlertTarget[];
  /** `maker_lost`: whoever made it may no longer read the cluster (a person removed, a token
   * revoked, expired or idle), so it isn't evaluated or sent until they may again (`reason`). */
  state: "ok" | "firing" | "maker_lost";
  reason?: string | null;
  /** Unix seconds of the last change (the creation at first). */
  since: number;
  /** The last evaluation's value; null when the window had nothing to measure. */
  value: number | null;
  evaluated_at: number | null;
  created_at: number;
}

export interface AlertDelivery {
  id: string;
  /** The target's place in the rule's `targets`. */
  target: number;
  event: "search.alert.firing" | "search.alert.resolved" | "search.alert.test";
  /** `superseded`: a newer state of the rule was queued while this one was still owed, so it isn't
   * tried again (it may have been tried already, or be in flight). */
  status: "pending" | "delivered" | "failed" | "superseded";
  attempts: number;
  /** Unix seconds of the next try (pending only). */
  next_at: number | null;
  last_status: number | null;
  last_error: string | null;
  created_at: number;
  delivered_at: number | null;
}
