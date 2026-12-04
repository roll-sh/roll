import { expect, it } from "vitest";
import type { LogDrain } from "@/lib/apps-api";
import { drainsFor, logsTarget } from "./search-logs";

const drain = (o: Partial<LogDrain>): LogDrain => ({ id: "lgd_1", project: "prj_1", host: "logs.search.roll.sh", created_at: 0, sources: ["runtime"], environments: [], services: [], previews: false, headers: [], format: "search", metrics_stream: "metrics-roll.apps.otel-shop", ...o });

it("finds a service's drained logs by the drain's host, never by asking a cluster, and says when it can't tell", () => {
  const mine = drainsFor([drain({}), drain({ id: "lgd_2", services: ["svc_other"] }), drain({ id: "lgd_3", format: "ndjson" })], "svc_a", "production");
  expect(mine.map((d) => d.id)).toEqual(["lgd_1"]);
  const clusters = [
    { id: "srch_catalog", url: "https://catalog.search.roll.sh" },
    { id: "srch_logs", url: "https://logs.search.roll.sh" },
  ];
  expect(logsTarget(mine, clusters)).toEqual({ cluster: "srch_logs", stream: "logs-roll.apps-shop" });
  // Clusters sharing one address (no per-cluster host names): no guess, the search page.
  expect(logsTarget(mine.map((d) => ({ ...d, host: "127.0.0.1" })), [{ id: "a", url: "http://127.0.0.1:9200" }, { id: "b", url: "http://127.0.0.1:9200" }])).toEqual({ cluster: null, stream: "logs-roll.apps-shop" });
  expect(logsTarget([], clusters)).toBeNull();
});
