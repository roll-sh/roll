import type { SearchAnalytics } from "@/lib/search-analytics";
import type { SearchSlowLog } from "@/lib/search-performance";

/**
 * The numbers of an answer without what people searched for or wrote. A server that knows `text=false`
 * leaves it out itself (search-control `opened::queries`, the same fields); one that doesn't sends it
 * unasked, and what the page keeps never has it.
 */
const FACTS = new Set(["@timestamp", "log.level", "log.logger", "elasticsearch.index.name", "elasticsearch.shard.id", ...["took", "took_millis", "total_hits", "search_type", "total_shards"].map((f) => `elasticsearch.slowlog.${f}`)]);
export const slowUnsaid = (a: SearchSlowLog): SearchSlowLog => ({
  ...a,
  entries: a.entries.map((l) => Object.fromEntries(Object.entries(l).filter(([k]) => FACTS.has(k))) as typeof l),
});

const wordless = <T extends object>(rows: T[]) => rows.map((r) => ({ ...r, query: undefined }) as unknown as T);
export const typedUnsaid = (a: SearchAnalytics): SearchAnalytics => ({
  ...a,
  top: wordless(a.top),
  no_results: wordless(a.no_results),
  low_ctr: wordless(a.low_ctr),
  ...("suggestions" in a && { suggestions: [] }),
  totals: { ...a.totals, ...("users" in a.totals && { users: [] }) },
});
