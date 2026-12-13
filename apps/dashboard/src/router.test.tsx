import { describe, expect, it } from "vitest";
import { getRouter } from "./router";

const router = getRouter();
const route = (path: string) => router.getMatchedRoutes(path)[2]?.id;

describe("the route tree", () => {
  it("serves owner and repo pages, with the app's own routes first", () => {
    expect(route("/acme")).toBe("/$owner/");
    expect(route("/acme/web")).toBe("/$owner/$repo/");
    expect(route("/acme/web/tree/main")).toBe("/$owner/$repo/tree/$rev/$");
    expect(route("/acme/web/tree/main/src")).toBe("/$owner/$repo/tree/$rev/$");
    expect(route("/acme/web/blob/main/src/a.ts")).toBe("/$owner/$repo/blob/$rev/$");
    expect(router.getMatchedRoutes("/acme/web/blob/main/src/a.ts")[1]).toMatchObject({ rev: "main", _splat: "src/a.ts" });
    expect(route("/acme/web/changes/12")).toBe("/$owner/$repo/changes/$number");
    expect(route("/acme/web/work")).toBe("/$owner/$repo/work/");
    expect(route("/acme/web/work/12")).toBe("/$owner/$repo/work/$number");
    expect(route("/dashboard")).toBe("/dashboard/");
    expect(route("/dashboard/agents")).toBe("/dashboard/agents/$");
    expect(route("/dashboard/agents/automations/aut_1/runs/arn_1")).toBe("/dashboard/agents/$");
    expect(route("/dashboard/agents/connect")).toBe("/dashboard/agents/connect");
    expect(route("/dashboard/agents/shares")).toBe("/dashboard/agents/shares");
    expect(route("/acme/web/queue")).toBe("/$owner/$repo/queue");
    expect(route("/acme/web/settings")).toBe("/$owner/$repo/settings");
    expect(route("/acme/web/releases")).toBe("/$owner/$repo/releases/$");
    expect(router.getMatchedRoutes("/acme/web/releases/tag/release/2026-12")[1]).toMatchObject({ _splat: "tag/release/2026-12" });
    expect(route("/dashboard/code")).toBe("/dashboard/code/");
    expect(route("/dashboard/storage/-/iam")).toBe("/dashboard/storage/-/iam");
    expect(route("/dashboard/storage/photos")).toBe("/dashboard/storage/$bucket");
    expect(route("/agents/s/shr_1")).toBe("/agents/s/$id/");
    expect(route("/agents/s/shr_1/opengraph-image")).toBe("/agents/s/$id/opengraph-image");
    // Link previews' cards, ahead of a page or a file of the same name.
    expect(route("/acme/web/opengraph-image")).toBe("/$owner/$repo/opengraph-image");
    expect(route("/acme/web/changes/12/opengraph-image")).toBe("/$owner/$repo/changes/$number/opengraph-image");
    expect(route("/acme/web/work/12/opengraph-image")).toBe("/$owner/$repo/work/$number/opengraph-image");
    expect(route("/opengraph-image/acme")).toBe("/opengraph-image/$owner");
  });

  it("gives a bot's profile its own page, ahead of a repo of the same name", () => {
    expect(router.getMatchedRoutes("/acme/@rev")[1]).toMatchObject({ owner: "acme", handle: "rev" });
    expect(route("/acme/@rev")).toBe("/$owner/@{$handle}/");
    expect(route("/acme/rev")).toBe("/$owner/$repo/");
  });

  it("sends git traffic to the git server routes", () => {
    expect(route("/acme/web.git/info/refs")).toBe("/$owner/$repo/info/refs");
    expect(route("/acme/web/info/refs")).toBe("/$owner/$repo/info/refs");
    expect(route("/acme/web.git/git-upload-pack")).toBe("/$owner/$repo/git-upload-pack");
    expect(route("/acme/web/git-receive-pack")).toBe("/$owner/$repo/git-receive-pack");
  });

  it("keeps search params as they're written", () => {
    for (const s of ["?demo", "?q=a%20b", "?vhost=%2F", "?state=landed&x=1"]) expect(router.options.stringifySearch(router.options.parseSearch(s))).toBe(s);
  });
});
