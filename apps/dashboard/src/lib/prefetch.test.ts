import { afterEach, describe, expect, it, vi } from "vitest";
import { notifyTokenChanged } from "./code-token";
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

  it("going back shows the last answer at once, and the page's next round gets the fresh one", async () => {
    vi.stubGlobal("window", {});
    let release: () => void = () => {};
    const f = vi.fn(async () => {
      const n = f.mock.calls.length;
      if (n === 2) await new Promise<void>((ok) => (release = ok)); // the revisit's request is slow
      return json({ n });
    });
    vi.stubGlobal("fetch", f);

    // First visit.
    prefetch("/v1/redis");
    await expect(call("GET", "/v1/redis")).resolves.toMatchObject({ n: 1 });

    // Back again: the last answer, without waiting for the request still in flight.
    prefetch("/v1/redis");
    await expect(call("GET", "/v1/redis")).resolves.toMatchObject({ n: 1 });

    // The page's next poll takes the request started on the way in.
    const next = call("GET", "/v1/redis");
    release();
    await expect(next).resolves.toMatchObject({ n: 2 });
    expect(f).toHaveBeenCalledTimes(2);

    // A write forgets what was remembered: the next visit waits for the network.
    await call("POST", "/v1/redis/databases", {});
    prefetch("/v1/redis");
    await expect(call("GET", "/v1/redis")).resolves.toMatchObject({ n: 4 });
  });

  it("someone else signing in never sees what was read for the last person", async () => {
    vi.stubGlobal("window", { dispatchEvent: () => true });
    const f = vi.fn(async () => json({ n: f.mock.calls.length }));
    vi.stubGlobal("fetch", f);

    prefetch("/v1/access/tokens");
    await expect(call("GET", "/v1/access/tokens")).resolves.toMatchObject({ n: 1 });
    // A hover started for the first person, then a sign-out and someone else's sign-in.
    prefetch("/v1/access/tokens");
    notifyTokenChanged();
    prefetch("/v1/access/tokens");
    await expect(call("GET", "/v1/access/tokens")).resolves.toMatchObject({ n: 3 });
  });
});
