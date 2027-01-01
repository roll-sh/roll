import { createCsrfMiddleware, createMiddleware, createStart } from "@tanstack/react-start";
import { ROLL_API } from "@/lib/roll-api";
import { isTyped } from "@/lib/public-pages";
import { openedIn } from "@/lib/repo-in-project";
import { hintIn } from "@/lib/signed-in-hint";

/** `/dashboard/` is `/dashboard`: a permanent redirect without the trailing slash, query kept. */
const trailingSlash = createMiddleware().server(({ request, next }) => {
  const url = new URL(request.url);
  if (url.pathname.length > 1 && url.pathname.endsWith("/")) {
    return new Response(null, { status: 308, headers: { location: `${url.pathname.replace(/\/+$/, "") || "/"}${url.search}` } });
  }
  return next();
});

/**
 * No page is ever framed: another site can't overlay roll (an approval's Allow, a token's Revoke,
 * the OAuth consent screen, a secret's reveal) and steal a click. Nothing of roll's frames it either:
 * the desktop app loads it in a window, and previews' recordings play from `srcdoc`. Every answer
 * also says what it is (no sniffing a JSON body into a script) and keeps its path to itself when a
 * link leaves for another site. And none is a shared cache's unless it says so: a CDN in front
 * (Cloudflare on roll.sh) caches by a URL's extension and keys on no cookie, so a page at
 * `/acme/x/blob/main/app.js` would be served from the edge to anyone, its CSP nonce with it.
 */
const headers = createMiddleware().server(async ({ next }) => {
  const result = await next();
  try {
    result.response.headers.set("x-frame-options", "DENY");
    // A page's full policy (below) refuses framing itself; anything else gets this one.
    if (!result.response.headers.has("content-security-policy")) result.response.headers.set("content-security-policy", "frame-ancestors 'none'");
    result.response.headers.set("x-content-type-options", "nosniff");
    result.response.headers.set("referrer-policy", "strict-origin-when-cross-origin");
    if (!result.response.headers.has("cache-control")) result.response.headers.set("cache-control", "private, no-cache");
  } catch {
    // An immutable response (a redirect made elsewhere): nothing of ours to frame.
  }
  return result;
});

/** Files for agents and tools that are made when they're asked for, and no page. */
const MADE = ["/llms-full.txt", "/docs/llms.txt", "/docs/apps-openapi.json", "/.well-known/api-catalog"];

/** What may be asked for as text (lib/site-text.ts): a page's `.md`, one of `MADE`, or a page by an agent that would rather read Markdown. */
const pagesAsText = createMiddleware().server(async ({ request, next }) => {
  const accept = request.headers.get("accept");
  const { pathname } = new URL(request.url);
  if (request.method !== "GET" && request.method !== "HEAD") return next();
  if (!pathname.endsWith(".md") && !MADE.includes(pathname) && !accept?.includes("text/markdown")) return next();
  return (await import("@/lib/site-text")).textAnswer(pathname, accept) ?? next();
});

/**
 * Where the browser may connect: this origin, rolld's API, and the product endpoints rolld hands
 * out next to it (a Redis database's REST URL: `https://<id>.redis.<region>.roll.sh` under the
 * fleet's domain, another port of the API's host on one node).
 */
function connectSources(api: string): string {
  const { protocol, hostname, origin } = new URL(api);
  const domain = hostname.split(".").slice(1).join(".");
  const products = protocol === "https:" && domain.includes(".") ? `https://*.${domain}` : `${protocol}//${hostname}:*`;
  return `'self' ${origin} ${products}`;
}

/**
 * The policy every page keeps: scripts only with this response's nonce (TanStack puts it on its own
 * inline scripts through `getRouter`'s `ssr.nonce`, and what they load inherits it through
 * 'strict-dynamic'). React's `style=` needs inline styles. Enforced; `ROLL_DASHBOARD_CSP=report-only`
 * (read per request) only reports it, should a page turn out to need something it doesn't allow.
 */
const contentSecurityPolicy = createMiddleware().server(async ({ request, next, handlerType }) => {
  if (handlerType !== "router") return next();
  const nonce = btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(16))));
  // With it, whether the browser says it's signed in (lib/signed-in-hint.ts): the session cookie is
  // the API host's alone, so routes decide from this (`signedInHint()`, public-pages.ts) before they render.
  // Whether `/` was typed or followed to decides what it shows (`homeOrApp`).
  // The project a repository was opened from (lib/repo-in-project.ts) is the browser's to say too.
  // And what the page will read first, for its HTML to ask for (lib/html-asks.ts): signed out it would only hear no.
  const cookies = request.headers.get("cookie");
  const signedIn = hintIn(cookies);
  const result = await next({ context: { nonce, signedIn, typed: isTyped(request.headers), repos: openedIn(cookies), asks: signedIn ? ([] as string[]) : undefined } });
  const policy = [
    "default-src 'self'",
    `script-src 'self' 'nonce-${nonce}' 'strict-dynamic'`,
    "style-src 'self' 'unsafe-inline'",
    "img-src 'self' data: blob: https:",
    // A video or a sound in a repo (the file page): from the API, or read into memory.
    `media-src 'self' blob: ${new URL(ROLL_API).origin}`,
    "font-src 'self' data:",
    `connect-src ${connectSources(ROLL_API)}`,
    "frame-src 'self' blob:",
    "worker-src 'self' blob:",
    "object-src 'none'",
    "base-uri 'self'",
    "form-action 'self'",
    "frame-ancestors 'none'",
  ].join("; ");
  const header = process.env.ROLL_DASHBOARD_CSP === "report-only" ? "content-security-policy-report-only" : "content-security-policy";
  try {
    result.response.headers.set(header, policy);
  } catch {
    // An immutable response (a redirect made elsewhere): no page to hold to a policy.
  }
  return result;
});

export const startInstance = createStart(() => ({
  // Start installs CSRF protection for server functions only when there's no start.ts; keep it.
  requestMiddleware: [createCsrfMiddleware({ filter: (ctx) => ctx.handlerType === "serverFn" }), trailingSlash, headers, pagesAsText, contentSecurityPolicy],
}));
