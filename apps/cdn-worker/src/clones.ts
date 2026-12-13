// A separate Worker on /v1/code/clone-files/* only. No storage credentials
// or purge queue. rolld decides every read, including hits, on the repo owner.
const chunk = 4 << 20;

export default {
  async fetch(request, _env, ctx) {
    const url = new URL(request.url);
    const range = /^bytes=(\d{1,12})-(\d{1,12})$/.exec(request.headers.get("Range") ?? "");
    if (request.method !== "GET" || url.search || !range ||
        !/^\/v1\/code\/clone-files\/[\w.-]+\/[\w.-]+\/[\w-]+\/(pack|idx)$/.test(url.pathname) ||
        request.headers.has("If-Range") || request.headers.has("If-None-Match")) {
      return fetch(request);
    }
    const start = Number(range[1]);
    const end = Number(range[2]);
    // Only the client's aligned 4 MiB chunks and the final short one.
    if (start % chunk || end < start || end >= start + chunk) return fetch(request);

    // Named cache, never the default HTTP cache. The key has no credentials.
    // Cloudflare won't store a 206, so store a complete chunk as a 200.
    const cache = await caches.open("clone-files-v1");
    const key = new Request(`${url.origin}${url.pathname}?chunk=${start}-${end}`);
    const cached = await cache.match(key).catch(() => undefined);
    const tag = cached?.headers.get("ETag");
    const headers = new Headers(request.headers);
    if (tag) headers.set("If-None-Match", tag);
    const origin = await fetch(request, { headers, cache: "no-store", redirect: "manual" });
    if (origin.headers.get("X-Roll-Clone-Public") !== "1") return origin;

    const etag = origin.headers.get("ETag");
    if (origin.status === 304 && cached && tag && tag === etag) {
      const headers = new Headers(origin.headers);
      headers.set("Content-Range", cached.headers.get("X-Range")!);
      headers.set("Content-Length", String(end - start + 1));
      headers.set("Content-Type", "application/octet-stream");
      headers.set("Cache-Control", "private, no-store");
      return new Response(cached.body, { status: 206, headers });
    }
    const contentRange = origin.headers.get("Content-Range");
    if (origin.status === 206 && etag && contentRange?.startsWith(`bytes ${start}-${end}/`) &&
        (end + 1 === start + chunk || contentRange.endsWith(`/${end + 1}`)) &&
        !origin.headers.has("Content-Encoding")) {
      const copy = new Response(origin.clone().body, { headers: {
        "Cache-Control": "public, max-age=31536000, immutable",
        "ETag": etag,
        "X-Range": contentRange,
      } });
      ctx.waitUntil(cache.put(key, copy).catch(() => undefined));
    }
    return origin;
  },
} satisfies ExportedHandler;
