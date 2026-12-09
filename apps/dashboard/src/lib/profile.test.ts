import { describe, expect, it } from "vitest";
import { contributedTo, dayValue, inRepos, level, milestones, profileDays, streaks, tokens } from "./profile";

const days = (counts: number[]) => profileDays({ start: 20000, landings: counts, agent_landings: [], changes: [], reviews: [] });

describe("a profile's year", () => {
  it("reads the kinds a day at a time, and a layer counts its own", () => {
    const [d] = profileDays({ start: 7, landings: [2], agent_landings: [3], changes: [1], reviews: [4] });
    expect(d.day).toBe(7);
    expect(dayValue(d, "all")).toBe(10);
    // Landings are theirs and their agents'; the agents' layer is the agents' alone.
    expect(dayValue(d, "landings")).toBe(5);
    expect(dayValue(d, "agents")).toBe(3);
    expect(dayValue(d, "reviews")).toBe(4);
  });

  it("sizes a day against the busiest one, and nothing is nothing", () => {
    expect([0, 1, 5, 9, 10].map((v) => level(v, 10))).toEqual([0, 1, 2, 4, 4]);
    expect(level(3, 0)).toBe(0);
  });

  it("keeps a streak alive through a today that hasn't had its contribution yet", () => {
    expect(streaks(days([1, 0, 2, 1, 1, 0]), true)).toEqual({ current: 3, longest: 3, today: false, active: 4 });
    expect(streaks(days([1, 0, 2, 1, 1, 3]), true)).toMatchObject({ current: 4, today: true });
    // Yesterday empty too: it's over.
    expect(streaks(days([4, 4, 0, 0]), true)).toMatchObject({ current: 0, longest: 2 });
    // A past year has no current streak.
    expect(streaks(days([1, 1, 1]), false)).toMatchObject({ current: 0, longest: 3 });
  });
});

describe("milestones", () => {
  it("shows the highest step reached of each ladder and names the closest one ahead", () => {
    const { earned, next } = milestones({ landings: 60, agent_landings: 3, changes: 9, reviews: 0 }, 8);
    expect(earned.map((m) => m.id)).toEqual(["merge-10", "streak-7", "change-1", "agent-1"]);
    // 9 of 10 changes is closer than 63 of 100 landings; reviews haven't started.
    expect(next).toMatchObject({ id: "change-10", have: 9, need: 10 });
  });

  it("has nothing for someone who hasn't started", () => {
    expect(milestones({ landings: 0, agent_landings: 0, changes: 0, reviews: 0 }, 0)).toEqual({ earned: [], next: null });
  });
});

describe("activity by repo", () => {
  it("never names a repo the reader can't see", () => {
    expect(inRepos([{ repo: "a/b", count: 2 }])).toBe("in a/b");
    expect(inRepos([{ repo: "a/b", count: 2 }, { repo: "a/c", count: 1 }, { repo: null, count: 9 }])).toBe("in 2 repositories and private ones");
    expect(inRepos([{ repo: null, count: 9 }])).toBe("in private repositories");
    const months = [{ month: "2026-12", landings: [{ repo: "a/b", count: 2 }, { repo: null, count: 50 }], changes: [{ repo: "a/c", count: 5 }], reviews: [{ repo: "a/b", count: 4 }] }];
    expect(contributedTo(months)).toEqual([{ repo: "a/b", count: 6 }, { repo: "a/c", count: 5 }]);
  });

  it("says token counts the way people do", () => {
    expect([912, 4_200, 912_000, 38_200_000, 2_400_000_000].map(tokens)).toEqual(["912", "4.2K", "912K", "38.2M", "2.4B"]);
  });
});
