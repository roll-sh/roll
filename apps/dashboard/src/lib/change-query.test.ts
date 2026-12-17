import { describe, expect, it } from "vitest";
import { namesViewer, parseChangeQuery } from "./change-query";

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
  });

  it("knows a search that names the viewer", () => {
    expect(namesViewer("review-requested:@ME")).toBe(true);
    expect(namesViewer("author:ana @me")).toBe(false);
  });
});
