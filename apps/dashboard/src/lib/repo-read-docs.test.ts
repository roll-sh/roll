import { expect, it } from "vitest";
import type { CodeApi } from "./code-api";
import { readDirectory } from "./repo-read";

/** A folder's README is rendered at the branch the page is on, never at the changeset it read the
 *  branch as: its links then stay on the branch instead of pinning the reader to a snapshot. */
it("renders a README at the branch, not its changeset", async () => {
  const asked: string[] = [];
  const code = {
    tree: async () => ({ changeset: "cs_0123", entries: [{ name: "README.md", path: "docs/README.md", kind: "file" }] }),
    log: async () => ({ items: [] }),
    readme: async (_repo: string, rev: string, path: string) => {
      asked.push(rev);
      return { html: "<p>hi</p>", path };
    },
  } as unknown as CodeApi;
  const dir = await readDirectory(code, "acme/web", "main", "docs");
  expect(asked).toEqual(["main"]);
  expect(dir?.readme?.name).toBe("README.md");
});
