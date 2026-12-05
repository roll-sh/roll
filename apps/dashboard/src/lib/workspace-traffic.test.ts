import { describe, expect, it } from "vitest";
import type { TrafficEdge } from "./apps-api";
import { trafficLines } from "./workspace-resources";

const edge = (from: string, to: string, bytes_in: number, bytes_out: number, more: Partial<TrafficEdge> = {}): TrafficEdge => ({ from, to, environment: "production", conns: 1, bytes_in, bytes_out, resets: 0, ...more });

describe("trafficLines", () => {
  it("merges both ways of a pair into one line on the canvas's cards, and drops what it can't draw", () => {
    const placed = new Set(["service:web", "service:api", "service:worker", "postgres:main"]);
    const envOf = (s: string) => (s === "worker" ? "staging" : "production");
    const lines = trafficLines(
      [
        edge("web", "api", 1000, 4000),
        // The answer's way round: added to the same line, drawn from the busier side's caller.
        edge("api", "web", 10, 20, { conns: 2, resets: 1 }),
        // Itself, a card not on the canvas, and an environment its card doesn't show.
        edge("api", "api", 5, 5),
        edge("web", "gone", 5, 5),
        edge("web", "worker", 5, 5),
        // The worker's own environment: no link, so its line is dashed.
        edge("api", "worker", 300, 0, { environment: "staging" }),
      ],
      [["service:api", "service:web"]],
      placed,
      envOf,
      300,
    );
    expect(lines).toEqual([
      { from: "service:web", to: "service:api", declared: true, conns: 3, bytesIn: 1010, bytesOut: 4020, resets: 1, rate: 5030 / 300 },
      { from: "service:api", to: "service:worker", declared: false, conns: 1, bytesIn: 300, bytesOut: 0, resets: 0, rate: 1 },
    ]);
  });
});
