import { describe, expect, it } from "vitest";
import { esReason, perIndexRoute } from "./search-api";

describe("perIndexRoute", () => {
  it("maps an index's requests onto its per-index routes, with the query string", () => {
    expect(perIndexRoute("POST", "/logs/_search")).toEqual({ method: "POST", path: "/indices/logs/search" });
    expect(perIndexRoute("GET", "/logs/_mapping")).toEqual({ method: "GET", path: "/indices/logs/mapping" });
    expect(perIndexRoute("PUT", "/logs/_doc/a%2Fb?refresh=wait_for")).toEqual({ method: "PUT", path: "/indices/logs/docs/a%2Fb?refresh=wait_for" });
    expect(perIndexRoute("POST", "/logs/_doc?refresh=wait_for")).toEqual({ method: "POST", path: "/indices/logs/docs?refresh=wait_for" });
    expect(perIndexRoute("DELETE", "/logs")).toEqual({ method: "DELETE", path: "/indices/logs" });
    expect(perIndexRoute("GET", "/logs/_analyze")).toEqual({ method: "POST", path: "/indices/logs/analyze" });
  });

  it("leaves cluster APIs and anything else to the console", () => {
    for (const [m, p] of [["GET", "/_cat/indices"], ["POST", "/_bulk"], ["GET", "/logs/_stats"], ["POST", "/logs/_doc/1/_update"], ["GET", "/"]]) {
      expect(perIndexRoute(m, p)).toBeNull();
    }
  });
});

describe("esReason", () => {
  it("adds the innermost cause when the outer reason is only a wrapper", () => {
    const wrapped = {
      error: {
        type: "x_content_parse_exception",
        reason: "[1:2] [query_rule] failed to parse field [criteria]",
        caused_by: { type: "x_content_parse_exception", reason: "Failed to build", caused_by: { type: "illegal_argument_exception", reason: "Input [x] is not valid for CriteriaType [gte]" } },
      },
    };
    expect(esReason(wrapped, 400)).toBe("x_content_parse_exception: [1:2] [query_rule] failed to parse field [criteria]: Input [x] is not valid for CriteriaType [gte]");
    const said = { error: { type: "mapper_parsing_exception", reason: "Failed to parse mapping: analyzer [a] is bad", caused_by: { type: "mapper_exception", reason: "analyzer [a] is bad" } } };
    expect(esReason(said, 400)).toBe("mapper_parsing_exception: Failed to parse mapping: analyzer [a] is bad");
    const shards = { error: { type: "search_phase_execution_exception", reason: "all shards failed", root_cause: [{ type: "parsing_exception", reason: "line 1:9: mismatched input" }] } };
    expect(esReason(shards, 400)).toBe("parsing_exception: line 1:9: mismatched input");
  });
});
