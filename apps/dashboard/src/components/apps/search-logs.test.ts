import { expect, it } from "vitest";
import type { LogDrain } from "@/lib/apps-api";
import { drainsFor, logsTarget } from "./search-logs";

const drain = (o: Partial<LogDrain>): LogDrain => ({ id: "lgd_1", project: "prj_1", host: "logs.search.roll.sh", created_at: 0, sources: ["runtime"], environments: [], services: [], previews: false, headers: [], format: "search", cluster: "srch_logs", stream: "logs-roll.apps-shop", ...o });

it("opens a service's drained logs on the cluster and stream its drains name, and says when they don't name one", () => {
  const mine = drainsFor([drain({}), drain({ id: "lgd_2", services: ["svc_other"] }), drain({ id: "lgd_3", format: "ndjson" })], "svc_a", "production");
  expect(mine.map((d) => d.id)).toEqual(["lgd_1"]);
  const clusters = ["srch_catalog", "srch_logs"];
  expect(logsTarget(mine, clusters)).toEqual({ cluster: "srch_logs", stream: "logs-roll.apps-shop" });
  // Two clusters, or one no longer on the canvas: the search page; two streams: every one.
  expect(logsTarget([...mine, drain({ id: "lgd_4", cluster: "srch_catalog", stream: "logs-roll.apps-web" })], clusters)).toEqual({ cluster: null, stream: "logs-roll.apps-*" });
  expect(logsTarget(mine, ["srch_catalog"])).toEqual({ cluster: null, stream: "logs-roll.apps-shop" });
  expect(logsTarget([], clusters)).toBeNull();
});
