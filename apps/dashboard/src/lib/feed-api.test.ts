import { describe, expect, it } from "vitest";
import type { Owner, Repo } from "./code-api";
import { feedHref, feedTabs, gained, happened, names, personReason, readFeedView, reasonText, trendingPath, type FeedItem } from "./feed-api";

const person = (name: string, display_name = ""): Owner => ({ name, kind: "user", display_name, bio: null, url: null, created_at: 0, repos_count: 0 });
const repo = (full_name: string) => ({ id: full_name, full_name }) as Repo;
const item = (over: Partial<FeedItem>): FeedItem => ({ id: "fi_1", at: 0, kind: "starred", actors: [], repos: [], owners: [], count: 0, reason: { kind: "following", detail: "ada" }, ...over });

describe("the feed page's view", () => {
  it("opens on the viewer's first tab: For you signed in, Trending for everyone else", () => {
    expect(feedTabs(true)).toEqual(["for-you", "trending", "people"]);
    expect(readFeedView({}, true)).toEqual({ tab: "for-you", window: "week", language: "" });
    expect(readFeedView({}, false)).toEqual({ tab: "trending", window: "week", language: "" });
    // The feed is a person's: asked for signed out, it's Trending.
    expect(readFeedView({ tab: "for-you" }, false).tab).toBe("trending");
    expect(readFeedView({ tab: "nope", window: "year" }, true)).toEqual({ tab: "for-you", window: "week", language: "" });
  });

  it("keeps what's the default out of the address, and reads back what it wrote", () => {
    expect(feedHref({ tab: "for-you", window: "week", language: "" }, true)).toBe("/feed");
    expect(feedHref({ tab: "trending", window: "week", language: "" }, false)).toBe("/feed");
    const view = { tab: "trending", window: "month", language: "C++" } as const;
    const href = feedHref(view, true);
    expect(href).toBe("/feed?tab=trending&window=month&language=C%2B%2B");
    expect(readFeedView(Object.fromEntries(new URLSearchParams(href.split("?")[1])), true)).toEqual(view);
    // A language narrows Trending only.
    expect(feedHref({ tab: "people", window: "day", language: "Rust" }, false)).toBe("/feed?tab=people&window=day");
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
    expect(happened(item({ kind: "starred", repos: [repo("a/b")] }))).toEqual({ verb: "starred", named: true });
    expect(happened(item({ kind: "starred", repos: [repo("a/b"), repo("a/c")] }))).toEqual({ verb: "starred 2 repositories", named: false });
    expect(happened(item({ kind: "landed", actors: [person("ada")], repos: [repo("a/b")], count: 4 }))).toEqual({ verb: "landed 4 pull requests in", named: true });
    // A repo's own day has nobody in front of the verb.
    expect(happened(item({ kind: "landed", repos: [repo("a/b")], count: 1 }))).toEqual({ verb: "1 pull request landed in", named: true });
    expect(happened(item({ kind: "opened", actors: [person("ada")], repos: [repo("a/b")], count: 1 })).verb).toBe("opened 1 pull request in");
    expect(happened(item({ kind: "followed", owners: [person("grace")] }))).toEqual({ verb: "followed", named: true });
    expect(happened(item({ kind: "followed", owners: [person("grace"), person("linus")] }))).toEqual({ verb: "followed 2 people", named: false });
  });

  it("says why it's there", () => {
    expect(reasonText({ kind: "following", detail: "ada" })).toBe("You follow ada");
    expect(reasonText({ kind: "similar", detail: "rollhq/clsx" })).toBe("Popular with people who starred rollhq/clsx");
    expect(reasonText({ kind: "trending", detail: "" })).toBe("Trending");
    expect(reasonText({ kind: "trending", detail: "Rust" })).toBe("Trending in Rust");
    expect(personReason({ kind: "following", detail: "linus" })).toBe("Followed by linus");
    expect(gained(1204)).toBe("+1,204");
  });
});
