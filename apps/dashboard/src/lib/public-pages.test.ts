import { isNotFound, isRedirect } from "@tanstack/react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { fetchShare } from "./agents-server";
import { fetchRepo } from "./code-server";
import { canBeOwner, homeOrApp, isTyped, ownerOr404, repoOr404, signedInHint, typedAddress } from "./public-pages";
import { findRepo } from "./repo-data";
import { RESERVED_NAMES, ROLL_OWN_NAMES, TAKEN_LATE_NAMES } from "./reserved-names";

// The server function is the anonymous read; outside a server, call what it runs.
vi.mock("./code-server", async (actual) => {
  const m = await actual<typeof import("./code-server")>();
  return { ...m, lookupRepo: ({ data }: { data: { owner: string; repo: string } }) => m.fetchRepo(data.owner, data.repo) };
});

afterEach(() => vi.unstubAllGlobals());

function answer(status: number, body?: unknown) {
  const calls: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      calls.push(url);
      return new Response(body === undefined ? null : JSON.stringify(body), { status });
    }),
  );
  return calls;
}

/** What a guard threw. */
function thrown(f: () => unknown): unknown {
  try {
    f();
  } catch (e) {
    return e;
  }
  throw new Error("didn't throw");
}

describe("canBeOwner", () => {
  it("is false for the app's own names, `_x` and `x.y`", () => {
    expect(canBeOwner("acme")).toBe(true);
    for (const n of ["app", "App", "dashboard", "Dashboard", "_next", "_roll", "icon.svg", "favicon.ico", "install.sh", "settings"]) expect(canBeOwner(n), n).toBe(false);
    for (const r of RESERVED_NAMES) expect(canBeOwner(r), r).toBe(([...ROLL_OWN_NAMES, ...TAKEN_LATE_NAMES] as string[]).includes(r));
  });
});

describe("repo pages", () => {
  it("answer a missing repo with a 404", async () => {
    const calls = answer(404, { error: "not found" });
    const found = await fetchRepo("acme", "nope");
    expect(calls[0]).toMatch(/\/v1\/code\/repos\/acme\/nope$/);
    expect(isNotFound(thrown(() => repoOr404(found, "/acme/nope/tree/main", "")))).toBe(true);
  });

  it("let an existing repo through", async () => {
    answer(200, { full_name: "acme/web" });
    const found = await fetchRepo("acme", "web");
    expect(repoOr404(found, "/acme/web", "")).toEqual({ full_name: "acme/web" });
  });

  it("redirect a renamed repo permanently, keeping the rest of the path and the query", async () => {
    answer(301, { error: "moved", redirect: "acme/site" });
    const found = await fetchRepo("acme", "web");
    expect(found).toEqual({ redirect: "acme/site" });
    const r = thrown(() => repoOr404(found, "/acme/web/blob/main/my%20dir/a.ts", "?plain=1"));
    expect(isRedirect(r)).toBe(true);
    const { statusCode, href } = (r as { options: { statusCode: number; href: string } }).options;
    expect(statusCode).toBe(308);
    expect(href).toBe("/acme/site/blob/main/my%20dir/a.ts?plain=1");
  });

  it("fail (the error page) when the control plane is down", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => {
        throw new TypeError("fetch failed");
      }),
    );
    await expect(fetchRepo("acme", "web")).rejects.toThrow("fetch failed");
  });
});

describe("a private repo", () => {
  it("is a 404 signed out, and there for someone signed in, read with their session", async () => {
    const asked: { url: string; credentials?: RequestCredentials }[] = [];
    const repo = { full_name: "acme/secret", visibility: "private" };
    // rolld answers a private repo only to someone who may read it: here, whoever sends the session.
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        asked.push({ url, credentials: init?.credentials });
        return init?.credentials === "include" ? Response.json(repo) : Response.json({ error: "not found" }, { status: 404 });
      }),
    );

    // Signed out (and every server render): the anonymous read, a 404.
    const out = await findRepo("acme", "secret");
    expect(out).toBeNull();
    expect(isNotFound(thrown(() => repoOr404(out, "/acme/secret", "")))).toBe(true);

    // Signed in: the browser has the hint, and asks with the session.
    vi.stubGlobal("document", { cookie: "theme=dark; roll_signed_in=1" });
    const found = await findRepo("acme", "secret");
    expect(repoOr404(found, "/acme/secret", "")).toEqual(repo);
    expect(asked.at(-1)).toMatchObject({ url: expect.stringMatching(/\/v1\/code\/repos\/acme\/secret$/), credentials: "include" });
  });
});

describe("home", () => {
  it("sends someone signed in who typed the address to the app before anything renders, and shows everyone else the marketing page", () => {
    const from = (site?: string) => isTyped(new Headers(site ? { "sec-fetch-site": site } : {}));
    // Typed or a bookmark; a browser that doesn't say counts as that.
    for (const typed of [from("none"), from()]) {
      expect(() => homeOrApp(false, typed)).not.toThrow();
      const r = thrown(() => homeOrApp(true, typed));
      expect(isRedirect(r)).toBe(true);
      const { statusCode, href } = (r as { options: { statusCode: number; href: string } }).options;
      expect(statusCode).toBe(307);
      expect(href).toBe("/dashboard");
    }
    // A link on the site, on a subdomain, or anywhere else.
    for (const site of ["same-origin", "same-site", "cross-site"]) expect(() => homeOrApp(true, from(site))).not.toThrow();
    // A link followed inside the running page never leaves it.
    vi.stubGlobal("document", { cookie: "roll_signed_in=1" });
    expect(() => homeOrApp(signedInHint(), typedAddress())).not.toThrow();
  });
});

describe("owner pages", () => {
  it("never ask the API about the app's own names", () => {
    const calls = answer(404);
    expect(isNotFound(thrown(() => ownerOr404("dashboard")))).toBe(true);
    expect(isNotFound(thrown(() => ownerOr404("_next")))).toBe(true);
    expect(() => ownerOr404("acme")).not.toThrow();
    expect(calls).toEqual([]);
  });
});

describe("share pages", () => {
  it("find an unknown or revoked share missing", async () => {
    const calls = answer(404, { error: "share shr_x not found" });
    expect(await fetchShare("shr_x")).toBeNull();
    expect(calls[0]).toMatch(/\/v1\/code\/agents\/shares\/shr_x$/);
  });
});
