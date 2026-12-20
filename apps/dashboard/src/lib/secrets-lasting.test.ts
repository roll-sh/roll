import { describe, expect, it } from "vitest";
import { lastingNotes } from "./secrets-lasting";

const DAY = 86_400_000;
const NOW = 1_800_000_000_000;
const row = (r: Partial<Parameters<typeof lastingNotes>[0]>) => ({ lasting: { registration: "value-reference" as const, name: "DB", environment: "production", paths: ["/"], to: "staging:/" }, unused: false, expired: false, ...r });

describe("lastingNotes", () => {
  it("says when a row was last used, and flags one with no use", () => {
    expect(lastingNotes(row({ last_used_at: NOW - 3 * DAY }), NOW)).toMatchObject({ used: "last used 3d ago", unused: false, ends: null });
    expect(lastingNotes(row({ unused: true }), NOW)).toMatchObject({ used: "never used", unused: true });
  });

  it("says when its approval ends, and that it's expired once past", () => {
    expect(lastingNotes(row({ expires_at: NOW + 12 * DAY }), NOW)).toMatchObject({ ends: "expires in 12d", expired: false });
    expect(lastingNotes(row({ expires_at: NOW - DAY, expired: true }), NOW)).toMatchObject({ ends: "expired", expired: true });
  });

  it("says nothing of use for a promote, made once", () => {
    expect(lastingNotes(row({ lasting: { registration: "promote", name: "x", environment: "production", paths: ["/"], to: "staging" }, unused: true }), NOW)).toMatchObject({ used: null, unused: false });
  });
});
