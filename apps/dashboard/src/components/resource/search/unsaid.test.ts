import { expect, it } from "vitest";
import type { SearchAnalytics } from "@/lib/search-analytics";
import type { SearchSlowLog } from "@/lib/search-performance";
import { slowOf } from "./slow";
import { slowUnsaid, typedUnsaid } from "./unsaid";

it("keeps no word of what people searched for or wrote, whatever the server sends", () => {
  const line = { "@timestamp": "2026-12-24T03:27:36.664Z", "log.logger": "index.search.slowlog.query", "elasticsearch.index.name": "products", "elasticsearch.slowlog.took": "1.2s", "elasticsearch.slowlog.took_millis": 1200, "elasticsearch.slowlog.source": '{"q":"s3cret"}', "elasticsearch.slowlog.id": "s3cret", "elasticsearch.slowlog.routing": "s3cret", added_later: "s3cret" };
  const slow = slowUnsaid({ entries: [line], max_entries: 100 } as unknown as SearchSlowLog);
  expect(slowOf(slow.entries)).toMatchObject([{ index: "products", longest: 1200 }]);
  const row = { query: "s3cret", searches: 3, no_hits: 1 };
  const typed = typedUnsaid({ totals: { searches: 9, users: ["s3cret"] }, points: [], top: [row], no_results: [row], low_ctr: [row], suggestions: ["s3cret"] } as unknown as SearchAnalytics);
  expect(typed.top[0]).toMatchObject({ searches: 3 });
  expect(typed.totals.searches).toBe(9);
  expect(JSON.stringify([slow, typed])).not.toContain("s3cret");
});
