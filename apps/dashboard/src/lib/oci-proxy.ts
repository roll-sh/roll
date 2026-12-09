/**
 * roll's registry on the dashboard's own host, for development: `docker push localhost:3000/acme/api`
 * is passed straight through to rolld's `/v2/…` (docs/packages/README.md, "Hosts"). Bodies stream
 * both ways, never buffered: layers are large. In production the edge routes `/v2/` to rolld and
 * this never runs.
 */

import { serverApi } from "./roll-api";

const REQUEST_HEADERS = ["authorization", "content-type", "content-length", "content-range", "accept", "range", "docker-content-digest", "user-agent"];
/** Hop-by-hop. `content-length` stays: a `HEAD` on a blob answers its size. */
const DROP_RESPONSE_HEADERS = new Set(["connection", "keep-alive", "transfer-encoding"]);

/** `tail` is what follows `/v2/` (nothing for the base). Never follows a redirect: the client does. */
export async function proxyOci(request: Request, tail: string) {
  const url = new URL(request.url);
  // The request's own path, as sent: a name's and a digest's characters are the client's to encode.
  const path = tail ? url.pathname.replace(/^\/v2\/?/, "") : "";
  const target = `${serverApi()}/v2/${path}${url.search}`;

  const headers = new Headers();
  for (const h of REQUEST_HEADERS) {
    const v = request.headers.get(h);
    if (v) headers.set(h, v);
  }
  headers.set("x-forwarded-for", request.headers.get("x-forwarded-for") ?? "");
  headers.set("x-forwarded-host", url.host);
  headers.set("x-forwarded-proto", url.protocol.replace(":", ""));

  const hasBody = request.method !== "GET" && request.method !== "HEAD" && request.body !== null;
  let upstream: Response;
  try {
    upstream = await fetch(target, {
      method: request.method,
      headers,
      body: hasBody ? request.body : undefined,
      // Stream the request body instead of buffering it.
      ...(hasBody ? { duplex: "half" } : {}),
      redirect: "manual",
      cache: "no-store",
    } as RequestInit);
  } catch {
    return new Response(JSON.stringify({ errors: [{ code: "UNAVAILABLE", message: "roll's registry can't be reached" }] }), {
      status: 502,
      headers: { "content-type": "application/json" },
    });
  }

  const out = new Headers();
  // A body undici decoded no longer has the length the registry said.
  const decoded = upstream.headers.has("content-encoding");
  upstream.headers.forEach((v, k) => {
    if (DROP_RESPONSE_HEADERS.has(k) || (decoded && (k === "content-encoding" || k === "content-length"))) return;
    out.set(k, v);
  });
  return new Response(request.method === "HEAD" ? null : upstream.body, { status: upstream.status, statusText: upstream.statusText, headers: out });
}
