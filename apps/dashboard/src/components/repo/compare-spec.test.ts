import { describe, expect, it } from "vitest";
import { compareHref, compareSpec } from "./paths";

describe("a compare page's address", () => {
  it("reads back both sides, slashes and dots in a name included", () => {
    const href = compareHref("acme/web", "release/v1.2", "feature/x.y");
    const splat = decodeURIComponent(href.slice("/acme/web/compare/".length));
    expect(compareSpec(splat)).toEqual({ base: "release/v1.2", head: "feature/x.y" });
    expect(compareSpec("main")).toBeNull();
    expect(compareSpec("main...")).toBeNull();
  });
});
