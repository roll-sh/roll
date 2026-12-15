import { afterEach, expect, it } from "vitest";
import { startInstance } from "./start";

type Middleware = { options: { server: (args: Record<string, unknown>) => Promise<{ response: Response }> } };

/** What an answer of `handlerType` carries after start.ts's request middleware, in its order. */
async function answer(handlerType: "router" | "serverFn") {
  const chain = (await startInstance.getOptions()).requestMiddleware as unknown as Middleware[];
  // Same-origin, as the browser says it: a server function's CSRF check passes.
  const request = new Request("https://app.roll.example/dashboard", { headers: { "sec-fetch-site": "same-origin" } });
  let context: Record<string, unknown> = {};
  const step =
    (i: number, ctx: Record<string, unknown>) =>
    async (opts?: { context?: Record<string, unknown> }) => {
      const next = { ...ctx, ...(opts?.context ?? {}) };
      if (i === chain.length) {
        context = next;
        return { response: new Response("<!doctype html>", { headers: { "content-type": "text/html" } }) };
      }
      return chain[i].options.server({ request, handlerType, context: next, next: step(i + 1, next), pathname: "/dashboard" });
    };
  const { response } = await step(0, {})();
  return { headers: response.headers, nonce: context.nonce as string | undefined };
}

afterEach(() => {
  delete process.env.ROLL_DASHBOARD_CSP;
});

/** Clickjacking and injected scripts: what every answer is held to, and a page's enforced policy. */
it("refuses framing on every answer, and holds a page to its enforced policy with a nonce of its own", async () => {
  const page = await answer("router");
  const policy = page.headers.get("content-security-policy") ?? "";
  expect(page.headers.get("x-frame-options")).toBe("DENY");
  // Never a shared cache's: a page (and its nonce) is this browser's alone.
  expect(page.headers.get("cache-control")).toBe("private, no-cache");
  expect(page.headers.get("content-security-policy-report-only")).toBeNull();
  expect(page.nonce).toMatch(/^[A-Za-z0-9+/=]{20,}$/);
  for (const d of ["frame-ancestors 'none'", `script-src 'self' 'nonce-${page.nonce}' 'strict-dynamic'`, "object-src 'none'", "base-uri 'self'", "media-src 'self' blob: "]) expect(policy).toContain(d);
  expect((await answer("router")).nonce).not.toBe(page.nonce);

  const fn = await answer("serverFn");
  expect(fn.headers.get("content-security-policy")).toBe("frame-ancestors 'none'");
  expect(fn.headers.get("x-frame-options")).toBe("DENY");
  expect(fn.headers.get("cache-control")).toBe("private, no-cache");

  // Stepping back to reporting keeps framing refused.
  process.env.ROLL_DASHBOARD_CSP = "report-only";
  const reported = await answer("router");
  expect(reported.headers.get("content-security-policy-report-only")).toContain("script-src");
  expect(reported.headers.get("content-security-policy")).toBe("frame-ancestors 'none'");
});
