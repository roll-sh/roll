import { expect, it } from "vitest";
import type { AuditEvent } from "./access-api";
import { didOf, laneOf, sumOf } from "./access-lanes";

let n = 0;
const row = (at: number, over: Partial<AuditEvent> = {}): AuditEvent => ({ id: `a${n++}`, at, grant_id: "tok_1", grant_name: "Codex", source: "api", tool: null, method: "GET", route: "/v1/projects/{id}", product: "postgres", action: "read", resource: "prj_1", decision: "allow", approval: null, status: 200, args: null, ip: null, duration_ms: 1, ...over });
const make = (at: number, over: Partial<AuditEvent> = {}) => row(at, { method: "POST", route: "/v1/projects", action: "write", resource: "new in prj_9", status: 201, ...over });

/** The page's first line counts what changed: never a look, a refusal or a call that failed. */
it("counts as a change only what changed something", () => {
  const rows = [
    row(1),
    row(2, { status: 404 }),
    make(3),
    make(4, { status: 500 }),
    make(5, { decision: "deny", status: 403 }),
    make(6, { decision: "ask", status: 403 }),
    row(7, { method: "PATCH", action: "write" }),
    row(8, { method: "DELETE", action: "delete" }),
    row(9, { action: "reveal" }),
  ];
  expect(rows.map(didOf)).toEqual(["looked", "looked", "made", "looked", "refused", "asked", "changed", "deleted", "opened"]);
  expect(sumOf(rows, "day")).toEqual({ title: "3 changes in the last day", parts: ["1 made", "1 changed", "1 deleted", "1 secret opened", "1 refused", "3 looks"] });
});

/** Marks that would lie over each other are one, also where the lane's end pushes them back; every row is in exactly one. */
it("puts what stands too close into one mark", () => {
  const rows = [make(100), make(120), make(600), make(985), make(999), row(300), row(300), row(50, { at: -5 })];
  const { bars, beads } = laneOf(rows, 0, 1000, 1000, (e) => e.product!);
  expect(beads.map((b) => b.rows.map((e) => e.at))).toEqual([[999, 985], [600], [120, 100]]);
  expect(beads[0].at).toBeCloseTo(0.983);
  expect(bars.map((b) => b.count)).toEqual([2]);
});
