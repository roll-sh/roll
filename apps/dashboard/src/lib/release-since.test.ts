import { describe, expect, it } from "vitest";
import type { Release } from "./code-api";
import { sinceTag } from "./release-since";

const rel = (tag: string, draft = false): Release =>
  ({ id: tag, tag, name: tag, body: "", draft, prerelease: false, latest: false, author: null, changeset: draft ? null : `cs_${tag}`, target: null, assets: [], git: null, created_at: 0, published_at: draft ? null : 0 }) as Release;

describe("Changes since", () => {
  it("is the previous version, not the release made before", () => {
    // Newest made first: a patch to 1.2 cut after 2.0.
    const list = [rel("v1.2.4"), rel("v2.0.0"), rel("v2.0.0-rc.1"), rel("v1.2.3"), rel("v3.0.0", true)];
    expect(sinceTag(list, 0)).toBe("v1.2.3");
    expect(sinceTag(list, 1)).toBe("v2.0.0-rc.1");
    expect(sinceTag(list, 2)).toBe("v1.2.4");
    expect(sinceTag(list, 3)).toBeNull();
    expect(sinceTag([rel("nightly-b"), rel("nightly-a")], 0)).toBe("nightly-a");
  });
});
