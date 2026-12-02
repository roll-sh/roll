import type { CompareRow, PromoteRow } from "@roll/secrets/types";

/**
 * The keys a promote starts with ticked. Named keys (a selection the promote began from) are taken
 * as they are. Otherwise every key the plan would add or change, except those the server says
 * probably differ by design (`per_environment`: the target's own credential, a link, a
 * credential's or an address's name). Without a plan (the caller may not reveal the source),
 * only the keys the target lacks.
 */
export function defaultTicks(rows: CompareRow[], plan: PromoteRow[] | null, named?: string[]): Set<string> {
  if (named?.length) return new Set(named.filter((k) => rows.some((r) => r.key === k && r.status !== "same" && r.status !== "only_to")));
  if (!plan) return new Set(rows.filter((r) => r.status === "only_from").map((r) => r.key));
  return new Set(plan.filter((r) => !r.per_environment).map((r) => r.key));
}

/** "adds 2 and overwrites 3", for the confirmation, from the rows being promoted. */
export function promoteSummary(rows: PromoteRow[]): string {
  const added = rows.filter((r) => r.what.includes("added")).length;
  const changed = rows.length - added;
  const parts = [added ? `adds ${added} ${added === 1 ? "key" : "keys"}` : "", changed ? `overwrites ${changed} ${changed === 1 ? "key" : "keys"}` : ""].filter(Boolean);
  return parts.join(" and ");
}
