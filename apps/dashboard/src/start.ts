import { createCsrfMiddleware, createMiddleware, createStart } from "@tanstack/react-start";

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
 * link leaves for another site.
 */
const headers = createMiddleware().server(async ({ next }) => {
  const result = await next();
  try {
    result.response.headers.set("x-frame-options", "DENY");
    result.response.headers.set("content-security-policy", "frame-ancestors 'none'");
    result.response.headers.set("x-content-type-options", "nosniff");
    result.response.headers.set("referrer-policy", "strict-origin-when-cross-origin");
  } catch {
    // An immutable response (a redirect made elsewhere): nothing of ours to frame.
  }
  return result;
});

export const startInstance = createStart(() => ({
  // Start installs CSRF protection for server functions only when there's no start.ts; keep it.
  requestMiddleware: [createCsrfMiddleware({ filter: (ctx) => ctx.handlerType === "serverFn" }), trailingSlash, headers],
}));
