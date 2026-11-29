import { afterEach, describe, expect, it, vi } from "vitest";
import { forgetEarly } from "./prefetch";
import { call, prefetch } from "./roll-api";

const json = (v: unknown) => new Response(JSON.stringify(v), { status: 200 });

describe("data started before the page asks (prefetch on intent)", () => {
  afterEach(() => {
    forgetEarly();
    vi.unstubAllGlobals();
  });

  it("the page takes the started answer once; after a write it asks again", async () => {
    // A browser: prefetch does nothing on the server.
    vi.stubGlobal("window", {});
    const f = vi.fn(async (url: string) => json({ url, n: f.mock.calls.length }));
    vi.stubGlobal("fetch", f);

    prefetch("/v1/redis/databases");
    await expect(call("GET", "/v1/redis/databases")).resolves.toMatchObject({ n: 1 });
    expect(f).toHaveBeenCalledTimes(1);

    // Taken once: the next poll is a new request.
    await expect(call("GET", "/v1/redis/databases")).resolves.toMatchObject({ n: 2 });

    // Started, then a write: the page never sees the answer from before its change.
    prefetch("/v1/redis/databases");
    await call("POST", "/v1/redis/databases", { name: "cache" });
    await expect(call("GET", "/v1/redis/databases")).resolves.toMatchObject({ n: 5 });
    expect(f).toHaveBeenCalledTimes(5);
  });
});
