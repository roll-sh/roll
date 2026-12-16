import { expect, it } from "vitest";
import type { CodeApi } from "./code-api";
import { readBlob } from "./repo-read";

/** A file is asked about (a HEAD) before it's read: an image and a file too big to show are never
 *  downloaded to be shown (nor a video or a sound, which play streamed), a small one is, at the
 *  changeset the HEAD named. */
it("downloads only a file it will show", async () => {
  const read: string[] = [];
  const sizes: Record<string, number> = { "logo.png": 40_000, "dump.bin": 900_000_000, "a.txt": 6, "demo.mp4": 300_000_000, "talk.mp3": 9_000_000 };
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
  // A video or a sound plays from its raw address, streamed, whatever its size.
  expect((await readBlob(code, "acme/web", "main", "demo.mp4", false))?.view).toEqual({ kind: "media", media: "video" });
  expect((await readBlob(code, "acme/web", "main", "talk.mp3", false))?.view).toEqual({ kind: "media", media: "audio" });
  expect(read).toEqual([]);
  expect((await readBlob(code, "acme/web", "main", "a.txt", false))?.view.kind).toBe("code");
  expect(read).toEqual(["cs_1:a.txt"]);
});

/** A notebook's pictures make it big: it reads past the 2 MB a text file stops at, its source doesn't. */
it("reads a notebook up to 10 MB, its markdown cells rendered by roll", async () => {
  const picture = "A".repeat(3_000_000);
  const nb = JSON.stringify({
    cells: [
      { cell_type: "markdown", source: "$y = x^2$" },
      { cell_type: "code", source: "plot()", outputs: [{ output_type: "display_data", data: { "image/png": picture } }] },
    ],
  });
  const bytes = new TextEncoder().encode(nb);
  const code = {
    blobHead: async () => ({ size: bytes.byteLength, changeset: "cs_1" }),
    blob: async () => ({ bytes, changeset: "cs_1" }),
    log: async () => ({ items: [] }),
    // Its markdown cells as roll renders them (math as MathML).
    notebook: async () => ({ path: "plot.ipynb", cells: ["<p><math><mi>y</mi></math></p>", null] }),
  } as unknown as CodeApi;
  const view = (await readBlob(code, "acme/web", "main", "plot.ipynb", false))?.view;
  expect(view?.kind).toBe("notebook");
  expect(view?.kind === "notebook" && view.html).toEqual(["<p><math><mi>y</mi></math></p>", null]);
  expect((await readBlob(code, "acme/web", "main", "plot.ipynb", true))?.view.kind).toBe("large");
});
