import { describe, expect, it } from "vitest";
import type { CompareRow, PromoteRow } from "@roll/secrets/types";
import { defaultTicks } from "./secrets-promote";

const row = (key: string, status: CompareRow["status"]): CompareRow => ({ key, status, from: 1, to: status === "only_from" ? null : 1 });
const planned = (key: string, what: string, per_environment?: string): PromoteRow => ({ key, path: "/", type: "shared", what: [what], from_fp: null, to_fp: null, per_environment, source_stamp: "fake-stamp" });

describe("defaultTicks", () => {
  const rows = [row("NEW_FLAG", "only_from"), row("LOG_LEVEL", "different"), row("DATABASE_URL", "different"), row("SESSION_SECRET", "different"), row("PORT", "same"), row("ONLY_THERE", "only_to")];

  it("leaves keys that differ by design unticked, and ticks the rest the plan changes", () => {
    const plan = [planned("NEW_FLAG", "added"), planned("LOG_LEVEL", "changed"), planned("DATABASE_URL", "changed", "an address"), planned("SESSION_SECRET", "changed", "a credential")];
    expect([...defaultTicks(rows, plan)].sort()).toEqual(["LOG_LEVEL", "NEW_FLAG"]);
  });

  it("ticks only the keys the target lacks without a plan, and exactly the named ones that differ when named", () => {
    expect([...defaultTicks(rows, null)]).toEqual(["NEW_FLAG"]);
    expect([...defaultTicks(rows, null, ["SESSION_SECRET", "PORT", "ONLY_THERE"])]).toEqual(["SESSION_SECRET"]);
  });
});
