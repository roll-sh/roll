import { describe, expect, it } from "vitest";
import { earliestMoment } from "./search-history";

describe("earliestMoment", () => {
  it("is the latest of the window's start, the cluster's creation, its last restore and what the server kept, never past now", () => {
    const now = 1_000_000;
    expect(earliestMoment({ created_at: 0, history_window_s: 3600 }, now)).toBe(now - 3600);
    expect(earliestMoment({ created_at: now - 60, history_window_s: 3600 }, now)).toBe(now - 60);
    expect(earliestMoment({ created_at: 0, restored_at: now - 120, history_window_s: 3600 }, now)).toBe(now - 120);
    expect(earliestMoment({ created_at: 0, restored_at: null, history_window_s: 0 }, now)).toBe(now);
    expect(earliestMoment({ created_at: 0, history_window_s: 86_400, restorable_from: now - 5 }, now)).toBe(now - 5);
  });
});
