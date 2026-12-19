import { describe, expect, it } from "vitest";
import { namesViewer, parseChangeQuery, parseWorkQuery, workMatches } from "./change-query";
import { sortIn, withSort } from "./list-sort";

describe("parseChangeQuery", () => {
  it("reads GitHub's qualifiers and leaves the rest to the title", () => {
    expect(parseChangeQuery('fix login author:ana label:"needs review" review-requested:@me is:draft is:pr')).toEqual({
      q: "fix login",
      author: "ana",
      label: "needs review",
      review_requested: "@me",
      draft: true,
    });
    expect(parseChangeQuery("-is:draft")).toEqual({ draft: false });
    // A colon in a title isn't a qualifier, nor is one the list doesn't know.
    expect(parseChangeQuery("fix: login milestone:v2")).toEqual({ q: "fix: login milestone:v2" });
    expect(parseChangeQuery("  ")).toEqual({});
    // A negation the list can't ask stays words, never its opposite; the underscore spelling too.
    expect(parseChangeQuery("-label:bug review_requested:ana")).toEqual({ q: "-label:bug", review_requested: "ana" });
    expect(parseChangeQuery("assignee:@me no:assignee")).toEqual({ assignee: "none" });
  });

  it("knows a search that names the viewer", () => {
    expect(namesViewer("review-requested:@ME")).toBe(true);
    expect(namesViewer("assignee:@me")).toBe(true);
    expect(namesViewer("author:ana @me")).toBe(false);
    expect(namesViewer('author:"@me" label:bug')).toBe(true);
    expect(namesViewer("-author:@me")).toBe(false);
  });
});

describe("issue searches", () => {
  const item = (o: Partial<Parameters<typeof workMatches>[0]> = {}) => ({ title: "Flaky login test", number: 7, labels: ["Bug"], author: { name: "ana" }, assignee: null, ...o });

  it("reads assignee, no:assignee, author and label", () => {
    expect(parseWorkQuery("login assignee:@me label:bug is:issue")).toEqual({ q: "login", assignee: "@me", label: "bug" });
    expect(parseWorkQuery("no:assignee author:ana")).toEqual({ assignee: "none", author: "ana" });
  });

  it("matches what the board already has, @me as the viewer", () => {
    expect(workMatches(item(), parseWorkQuery("label:BUG author:Ana no:assignee login"), "bo")).toBe(true);
    expect(workMatches(item(), parseWorkQuery("#7"), null)).toBe(true);
    expect(workMatches(item({ assignee: { name: "bo" } }), parseWorkQuery("assignee:@me"), "bo")).toBe(true);
    expect(workMatches(item({ assignee: { name: "bo" } }), parseWorkQuery("no:assignee"), "bo")).toBe(false);
    // Signed out, @me is nobody.
    expect(workMatches(item({ assignee: { name: "bo" } }), parseWorkQuery("assignee:@me"), null)).toBe(false);
  });

  it("reads GitHub's sort: and puts another in its place", () => {
    expect(parseChangeQuery("login sort:updated")).toEqual({ q: "login", sort: "updated", direction: "desc" });
    expect(parseWorkQuery("sort:comments-asc")).toEqual({ sort: "comments", direction: "asc" });
    // An order the lists don't have stays words.
    expect(parseChangeQuery("sort:hearts")).toEqual({ q: "sort:hearts" });
    expect(sortIn("label:bug sort:created")).toBe("created-desc");
    expect(withSort("label:bug sort:created-desc", "updated-asc")).toBe("label:bug sort:updated-asc");
    expect(withSort("sort:updated-asc", null)).toBe("");
  });

  it("reads a milestone by its number, none or any, and matches on it", () => {
    expect(parseWorkQuery("milestone:#3 login")).toEqual({ q: "login", milestone: "3" });
    expect(parseChangeQuery("no:milestone")).toEqual({ milestone: "none" });
    // A milestone's title isn't something the lists take: it stays words.
    expect(parseWorkQuery("milestone:v1")).toEqual({ q: "milestone:v1" });
    expect(workMatches(item({ milestone: { number: 3 } }), parseWorkQuery("milestone:3"), null)).toBe(true);
    expect(workMatches(item({ milestone: { number: 3 } }), parseWorkQuery("no:milestone"), null)).toBe(false);
    expect(workMatches(item(), parseWorkQuery("milestone:*"), null)).toBe(false);
  });
});
