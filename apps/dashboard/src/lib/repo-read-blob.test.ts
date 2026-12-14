import { expect, it } from "vitest";
import type { CodeApi } from "./code-api";
import { readBlob } from "./repo-read";

/** A file is asked about (a HEAD) before it's read: an image and a file too big to show are never
 *  downloaded to be shown, a small one is, at the changeset the HEAD named. */
it("downloads only a file it will show", async () => {
  const read: string[] = [];
  const sizes: Record<string, number> = { "logo.png": 40_000, "dump.bin": 900_000_000, "a.txt": 6 };
  const code = {
    blobHead: async (_repo: string, _rev: string, path: string) => ({ size: sizes[path], changeset: "cs_1" }),
    blob: async (_repo: string, rev: string, path: string) => {
      read.push(`${rev}:${path}`);
      return { bytes: new TextEncoder().encode("hello\n"), changeset: "cs_1" };
    },
    log: async () => ({ items: [] }),
  } as unknown as CodeApi;
  expect((await readBlob(code, "acme/web", "main", "logo.png", false))?.view.kind).toBe("image");
  const big = await readBlob(code, "acme/web", "main", "dump.bin", false);
  expect(big?.size).toBe(900_000_000);
  expect(big?.view.kind).toBe("large");
  expect(read).toEqual([]);
  expect((await readBlob(code, "acme/web", "main", "a.txt", false))?.view.kind).toBe("code");
  expect(read).toEqual(["cs_1:a.txt"]);
});
