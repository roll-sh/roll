import assert from "node:assert/strict";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { serve } from "srvx";
import { serveFiles } from "../assets.mjs";

// What an agent reads to set somebody up, and what `curl roll.sh/install.sh | sh` runs: each has its
// type, and the server is still there for the next request.
test("the installer and SKILL.md are served with their types, again and again", async () => {
  const dir = await mkdtemp(join(tmpdir(), "roll-files-"));
  await writeFile(join(dir, "SKILL.md"), "# roll\n");
  await writeFile(join(dir, "install.sh"), "#!/bin/sh\n");
  const server = serve({ port: 0, hostname: "127.0.0.1", silent: true, middleware: [serveFiles(dir)], fetch: () => new Response("a page", { headers: { "content-type": "text/html" } }) });
  await server.ready();
  const get = async (path: string) => {
    const res = await fetch(new URL(path, server.url));
    return [res.headers.get("content-type"), await res.text()];
  };
  try {
    assert.deepEqual(await get("/docs.md"), ["text/html", "a page"]);
    // A stream that's closed twice is a race: most of these would bring the server down, one alone might not.
    for (let i = 0; i < 60; i++) {
      assert.deepEqual(await get("/SKILL.md"), ["text/markdown; charset=utf-8", "# roll\n"]);
      assert.deepEqual(await get("/install.sh"), ["application/x-sh", "#!/bin/sh\n"]);
    }
  } finally {
    await server.close(true);
    await rm(dir, { recursive: true });
  }
});
