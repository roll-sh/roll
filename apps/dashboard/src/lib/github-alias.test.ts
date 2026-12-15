import { describe, expect, it } from "vitest";
import { githubAlias } from "@/routes/$owner/$repo/$";

describe("an address pasted from GitHub", () => {
  it("lands on roll's page, and anything else under a repo is a 404", () => {
    const at = (rest: string) => githubAlias("acme/web", rest);
    expect(at("commit/9fceb02d0ae598e95dc970b74767f19372d61af8")).toBe("/acme/web/changeset/9fceb02d0ae598e95dc970b74767f19372d61af8");
    expect(at("pull/12")).toBe("/acme/web/changes/12");
    expect(at("pull/12/files")).toBe("/acme/web/changes/12");
    expect(at("pulls")).toBe("/acme/web/changes");
    expect(at("issues/7")).toBe("/acme/web/work/7");
    expect(at("issues/")).toBe("/acme/web/work");
    expect(at("blame/main/src/a b.ts")).toBe("/acme/web/blob/main/src/a%20b.ts?blame=1");
    expect(at("tags")).toBe("/acme/web/branches?tab=tags");
    expect(at("commit/9fceb02.patch")).toBe("/acme/web/changeset/9fceb02");
    expect(at("pull/12/commits/9fceb02")).toBe("/acme/web/changeset/9fceb02");
    expect(at("commits/main/src/a.ts")).toBe("/acme/web/commits/main?path=src%2Fa.ts");
    expect(at("-/merge_requests/3")).toBe("/acme/web/changes/3");
    expect(at("-/blob/main/src/a.ts")).toBe("/acme/web/blob/main/src/a.ts");
    expect(at("-/commit/9fceb02")).toBe("/acme/web/changeset/9fceb02");
    expect(at("-/commits/main")).toBe("/acme/web/commits/main");
    expect(at("-/merge_requests")).toBe("/acme/web/changes");
    expect(at("-/branches")).toBe("/acme/web/branches");
    expect(at("wiki")).toBeNull();
    expect(at("pull/x")).toBeNull();
  });
});
