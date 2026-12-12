import { describe, expect, it } from "vitest";
import type { Repo } from "./code-api";
import { repoHead } from "./code-meta";

const repo = (visibility: Repo["visibility"]) => ({ full_name: "acme/web", description: "The site", web_url: "https://roll.sh/acme/web", visibility }) as Repo;
/** A head's `<meta>` by its property or name. */
const content = (head: object, key: string) =>
  ((head as { meta?: Record<string, string>[] }).meta ?? []).find((m) => m.property === key || m.name === key);

describe("a repo page's link preview", () => {
  it("names a public pull request's own card and text, and no card for a private repo", () => {
    const pr = repoHead({ pathname: "/acme/web/changes/12", context: { repo: repo("public") } }, "Fix it · #12", { description: "Body", card: "changes/12" });
    expect(content(pr, "og:image")?.content).toBe("https://roll.sh/acme/web/changes/12/opengraph-image");
    expect(content(pr, "twitter:card")?.content).toBe("summary_large_image");
    expect(content(pr, "og:description")?.content).toBe("Body");

    const hidden = repoHead({ pathname: "/acme/web/changes/12", context: { repo: repo("private") } }, "Fix it · #12", { card: "changes/12" });
    expect(content(hidden, "og:image")).toBeUndefined();
    expect(content(hidden, "twitter:card")?.content).toBe("summary");
  });
});
