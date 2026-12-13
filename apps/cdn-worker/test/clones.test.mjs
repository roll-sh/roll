import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { Miniflare, Response } from "miniflare";

test("a cached clone range requires a live public 304, even after a visibility change", async (t) => {
  const bundle = await build({ entryPoints: ["src/clones.ts"], bundle: true, format: "esm", write: false });
  let visible = true;
  let reads = 0;
  let checks = 0;
  const mf = new Miniflare({
    modules: true, script: bundle.outputFiles[0].text, compatibilityDate: "2026-07-01",
    outboundService(req) {
      checks++;
      assert.equal(req.headers.get("Range"), "bytes=0-3");
      if (!visible && !req.headers.has("Authorization")) return new Response(null, { status: 404 });
      const headers = { "Cache-Control": "private, no-store", ETag: '"digest"' };
      if (visible) {
        headers["X-Roll-Clone-Public"] = "1";
        if (req.headers.get("If-None-Match") === headers.ETag) return new Response(null, { status: 304, headers });
      }
      reads++;
      return new Response("PACK", { status: 206, headers: { ...headers, "Content-Range": "bytes 0-3/4" } });
    },
  });
  t.after(() => mf.dispose());
  const get = async (authorized, status) => {
    const headers = { Range: "bytes=0-3" };
    if (authorized) headers.Authorization = "Bearer reader";
    const res = await mf.dispatchFetch("https://api.roll.sh/v1/code/clone-files/acme/web/g1/pack", { headers });
    assert.equal(res.status, status);
    assert.equal(await res.text(), status === 206 ? "PACK" : "");
    if (status === 206) {
      assert.equal(res.headers.get("Content-Range"), "bytes 0-3/4");
      assert.equal(res.headers.get("Cache-Control"), "private, no-store");
    }
  };
  await get(true, 206);
  const cache = await (await mf.getCaches()).open("clone-files-v1");
  const until = Date.now() + 5000;
  while (Date.now() < until && !await cache.match("https://api.roll.sh/v1/code/clone-files/acme/web/g1/pack?chunk=0-3")) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  await get(false, 206);
  assert.equal(reads, 1);
  visible = false;
  await get(false, 404);
  await get(true, 206);
  await get(true, 206);
  assert.equal(reads, 3);
  assert.equal(checks, 5);
});
