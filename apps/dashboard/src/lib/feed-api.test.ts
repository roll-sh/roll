import { describe, expect, it } from "vitest";
import type { Owner, Repo } from "./code-api";
import { feedHref, feedTabs, gained, happened, hides, names, personReason, readFeedView, reasonText, trendingPath, when, why, withPage, type Feed, type FeedItem } from "./feed-api";

const person = (name: string, display_name = ""): Owner => ({ name, kind: "user", display_name, bio: null, url: null, created_at: 0, repos_count: 0 });
const repo = (full_name: string) => ({ id: full_name, full_name }) as Repo;
const item = (over: Partial<FeedItem>): FeedItem => ({ id: "fi_1", at: 0, kind: "starred", actors: [], repos: [], owners: [], count: 1, changes: [], release: null, reason: { kind: "following", detail: "ada" }, ...over });

describe("Explore's view", () => {
  it("opens on the person's feed on their Home, and on Trending for everyone else", () => {
    expect(feedTabs("home")).toEqual(["for-you", "trending", "people"]);
    expect(readFeedView({}, "home")).toEqual({ tab: "for-you", window: "week", language: "" });
    expect(readFeedView({}, "public")).toEqual({ tab: "trending", window: "week", language: "" });
    // The feed is a person's: there's none on the public page.
    expect(readFeedView({ tab: "for-you" }, "public").tab).toBe("trending");
    expect(readFeedView({ tab: "nope", window: "year", language: 3 }, "home")).toEqual({ tab: "for-you", window: "week", language: "" });
  });

  it("keeps what's the default out of the address, and reads back what it wrote", () => {
    expect(feedHref({ tab: "for-you", window: "week", language: "" }, "home")).toBe("/dashboard/explore");
    expect(feedHref({ tab: "trending", window: "week", language: "" }, "public")).toBe("/explore");
    const view = { tab: "trending", window: "month", language: "C++" } as const;
    const href = feedHref(view, "home");
    expect(href).toBe("/dashboard/explore?tab=trending&window=month&language=C%2B%2B");
    expect(readFeedView(Object.fromEntries(new URLSearchParams(href.split("?")[1])), "home")).toEqual(view);
    // A public link opened signed in shows the same thing on their Home.
    expect(feedHref(readFeedView({ window: "month" }, "public"), "home")).toBe("/dashboard/explore?tab=trending&window=month");
    // A language narrows Trending only, and the feed has no window.
    expect(feedHref({ tab: "people", window: "day", language: "Rust" }, "public")).toBe("/explore?tab=people&window=day");
    expect(feedHref({ tab: "for-you", window: "day", language: "Rust" }, "home")).toBe("/dashboard/explore");
    expect(trendingPath("day", "C#")).toBe("/v1/code/trending?window=day&language=C%23");
  });
});

describe("a feed item, in words", () => {
  it("names who did it", () => {
    expect(names([])).toBe("");
    expect(names([person("ada", "Ada Byron")])).toBe("Ada Byron");
    expect(names([person("ada"), person("grace")])).toBe("ada and grace");
    expect(names([person("ada"), person("grace"), person("linus")])).toBe("ada, grace and 1 other");
    expect(names([person("a"), person("b"), person("c"), person("d")])).toBe("a, b and 2 others");
  });

  it("says what happened, ending in the repo or person when there's one", () => {
    expect(happened(item({ repos: [repo("a/b")] }))).toEqual({ verb: "starred", named: true });
    // Three are shown, however many there are.
    expect(happened(item({ repos: [repo("a/b"), repo("a/c"), repo("a/d")], count: 12 }))).toEqual({ verb: "starred 12 repositories", named: false });
    expect(happened(item({ kind: "landed", actors: [person("ada")], repos: [repo("a/b")], count: 4 }))).toEqual({ verb: "landed 4 changes in", named: true });
    // A repo's own day has nobody in front of the verb.
    expect(happened(item({ kind: "landed", repos: [repo("a/b")] }))).toEqual({ verb: "1 pull request landed in", named: true });
    expect(happened(item({ kind: "released", repos: [repo("a/b")], release: { tag: "v1.2.0", name: "" } }))).toEqual({ verb: "New release in", named: true });
    expect(happened(item({ kind: "opened", actors: [person("ada")], repos: [repo("a/b")] })).verb).toBe("opened 1 pull request in");
    expect(happened(item({ kind: "followed", owners: [person("grace")] }))).toEqual({ verb: "followed", named: true });
    expect(happened(item({ kind: "followed", owners: [person("grace"), person("linus")], count: 2 }))).toEqual({ verb: "followed 2 people", named: false });
    expect(happened(item({ kind: "suggested", repos: [repo("a/b")], reason: { kind: "recent", detail: "" } })).verb).toBe("Recently active on roll");
  });

  it("dates a person's landings by the day, which is all that's known of them", () => {
    const now = 1_766_000_000 - (1_766_000_000 % 86_400) + 7_200;
    const landed = (at: number) => item({ kind: "landed", actors: [person("ada")], at });
    expect(when(landed(now), now)).toBe("today");
    expect(when(landed(now - 7_201), now)).toBe("yesterday");
    expect(when(landed(now - 7_201 - 86_400), now)).toBe("2d ago");
    expect(when(item({ at: now - 7_201 }), now)).toBe("2h ago");
  });

  it("says why it's there, unless the sentence did", () => {
    expect(why(item({ actors: [person("ada")] }))).toBeNull();
    expect(why(item({ kind: "suggested", reason: { kind: "language", detail: "Rust" } }))).toBeNull();
    expect(why(item({ kind: "landed", repos: [repo("a/b")], reason: { kind: "starred", detail: "a/b" } }))).toBe("You starred it");
    expect(why(item({ kind: "released", reason: { kind: "following", detail: "acme" } }))).toBe("You follow acme");
    expect(reasonText({ kind: "similar", detail: "rollhq/clsx" })).toBe("Popular with people who starred rollhq/clsx");
    expect(personReason({ kind: "following", detail: "linus" })).toBe("Followed by linus");
    expect(gained(1204)).toBe("+1,204");
  });

  it("hides what it's about, and lists each thing once over its pages", () => {
    expect(hides(item({ repos: [repo("a/b"), repo("a/c")] }))).toEqual([{ repo: "a/b" }, { repo: "a/c" }]);
    expect(hides(item({ kind: "followed", owners: [person("grace")] }))).toEqual([{ owner: "grace" }]);
    const page = (ids: string[], next: string | null): Feed => ({ items: ids.map((id) => item({ id })), next, as_of: 1, cold: false });
    const both = withPage(page(["a", "b"], "1.2"), page(["b", "c"], null));
    expect([both.items.map((i) => i.id), both.next]).toEqual([["a", "b", "c"], null]);
  });
});
