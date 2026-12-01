import { mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { keep, serveAssets } from "../../assets.mjs";

let dir = "";
afterEach(() => rm(dir, { recursive: true, force: true }));

async function build(name: string, files: string[]) {
  const own = join(dir, name);
  await mkdir(own, { recursive: true });
  for (const f of files) await writeFile(join(own, f), `// ${f}\n`);
  return own;
}

describe("the dashboard's assets across deploys", () => {
  it("still serves an old build's chunks after the next build, drops them after the last kept one, and never lets a miss be cached", async () => {
    dir = await mkdtemp(join(tmpdir(), "roll-assets-"));
    const history = join(dir, "history");
    await keep(await build("a", ["index-A1.js", "code-A2.js", "shared-S.js"]), history, "a", 2);
    await keep(await build("b", ["index-B1.js", "shared-S.js"]), history, "b", 2);

    // A tab that loaded build a, on a node of build b, opens a page whose chunk it hasn't loaded.
    const serve = serveAssets(history);
    const old = await serve(new Request("https://roll.sh/assets/code-A2.js"));
    expect(old.status).toBe(200);
    expect(old.headers.get("cache-control")).toContain("immutable");
    // Read to the end: the file stays open until its body is (Node 26 fails a handle left to GC).
    expect(await old.text()).toBe("// code-A2.js\n");

    const miss = await serve(new Request("https://roll.sh/assets/code-Z9.js"));
    expect(miss.status).toBe(404);
    expect(miss.headers.get("cache-control")).toBe("no-store");

    // Two builds kept: the third drops build a's own files, not what b still uses.
    await keep(await build("c", ["index-C1.js", "shared-S.js"]), history, "c", 2);
    expect((await readdir(join(history, "assets"))).sort()).toEqual(["index-B1.js", "index-C1.js", "shared-S.js"]);
    expect((await serve(new Request("https://roll.sh/assets/code-A2.js"))).status).toBe(404);
  });
});
