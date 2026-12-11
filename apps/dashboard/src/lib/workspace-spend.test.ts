import { expect, it } from "vitest";
import { spendOf, type WorkspaceState } from "./workspace-store";

/** A resource whose spend couldn't be read makes the sum a floor, never "$0.00" said as the whole;
 *  one not read yet is still on its way. */
it("tells a spend it couldn't read from one it hasn't read yet", () => {
  const ws = { spend: new Map<string, number | null>([["postgres:pg_1", 1.25], ["redis:rd_1", null]]) } as unknown as WorkspaceState;
  expect(spendOf(ws, [{ kind: "postgres", ref: "pg_1" }])).toEqual({ usd: 1.25, pending: false, unread: false });
  expect(spendOf(ws, [{ kind: "postgres", ref: "pg_1" }, { kind: "redis", ref: "rd_1" }])).toEqual({ usd: 1.25, pending: false, unread: true });
  expect(spendOf(ws, [{ kind: "bucket", ref: "b_1" }])).toEqual({ usd: 0, pending: true, unread: false });
});
