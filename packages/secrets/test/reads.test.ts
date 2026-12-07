import assert from "node:assert/strict";
import { test } from "node:test";
import { createClient, loginWithIdentity, SecretsError } from "../src/index.js";

test("a key's record and stored value, after a login whose OIDC token comes from a source", async () => {
  let logins = 0;
  let valueReads = 0;
  let current = "rlt_reads";
  const records: Record<string, unknown> = {
    A: { key: "A", path: "/api", type: "shared", version: 3, comment: "made up", tags: [], link: null, source: { kind: "own" }, updated_at: 1, updated_by: "rlt_x", expires_at: null },
    B: { key: "B", path: "/api", type: "shared", version: 1, comment: "", tags: [], link: { kind: "postgres", ref: "pg_1", field: "url", mode: "live" }, source: { kind: "base", environment: "development" }, updated_at: 2, updated_by: "rlt_x", expires_at: null },
  };
  const fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const u = new URL(String(url));
    const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status });
    if (u.pathname === "/v1/secrets/login") {
      const b = JSON.parse(String(init?.body)) as { identity: string; token: string };
      if (b.identity !== "idn_ci" || b.token !== "fake-oidc") return json(401, { error: "no identity idn_ci takes this token" });
      logins++;
      return json(200, { token: current, project: "prj_a", expires_at: Date.now() + 3_600_000 });
    }
    const prefix = "/v1/secrets/projects/prj_a/environments/staging/secrets/";
    const auth = new Headers(init?.headers).get("authorization");
    if (!u.pathname.startsWith(prefix) || auth !== `Bearer ${current}` || u.searchParams.get("path") !== "/api") return json(401, { error: "who" });
    const key = decodeURIComponent(u.pathname.slice(prefix.length));
    if (key === "A/value") {
      valueReads++;
      return json(200, { value: u.searchParams.get("resolve") === "false" ? "${development.FAKE_URL}" : "fake-resolved", problems: [] });
    }
    if (key in records) return json(200, records[key]);
    return json(404, { error: `no secret ${key} in staging:/api` });
  }) as typeof globalThis.fetch;

  let sourced = 0;
  const client = await loginWithIdentity({ api: "http://127.0.0.1", identity: "idn_ci", tokenSource: () => (sourced++, "fake-oidc"), fetch, cacheTtlMs: 3_600_000 });
  assert.deepEqual([sourced, logins, await client.project()], [1, 1, "prj_a"], "the source gives the login its OIDC token");

  const a = await client.secret("staging", "A", { path: "/api" });
  assert.deepEqual([a?.version, a?.comment, a?.link_kind, a?.source], [3, "made up", null, { kind: "own" }]);
  const b = await client.secret("staging", "B", { path: "/api" });
  assert.deepEqual([b?.link_kind, b?.source, "link" in (b ?? {})], ["postgres", { kind: "base", environment: "development" }, false], "a link shows its kind only");
  assert.equal(await client.secret("staging", "NOPE", { path: "/api" }), null, "a missing key is null");

  assert.equal(await client.storedValue("staging", "A", { path: "/api" }), "${development.FAKE_URL}", "the reference as written");
  await client.storedValue("staging", "A", { path: "/api" });
  assert.equal(valueReads, 2, "never kept, whatever cacheTtlMs says");
  await assert.rejects(client.storedValue("staging", "NOPE", { path: "/api" }), (e: unknown) => e instanceof SecretsError && e.status === 404);

  // The roll token stops working (revoked, ended): the client logs in again, asking the source anew.
  current = "rlt_reads2";
  assert.equal((await client.secret("staging", "A", { path: "/api" }))?.version, 3);
  assert.deepEqual([sourced, logins], [2, 2]);
});

test("a Values logged, inspected or stringified names its keys, never a value; export reads the text", async () => {
  const fetch = (async (url: string | URL | Request) => {
    const u = new URL(String(url));
    if (u.pathname !== "/v1/secrets/projects/prj_a/environments/staging/values") return new Response("{}", { status: 404 });
    if (u.searchParams.get("format") === "dotenv") return new Response('FAKE_TOKEN="fake-value-1"\n', { status: 200 });
    return new Response(JSON.stringify({ values: { FAKE_TOKEN: "fake-value-1", FAKE_URL: "fake-value-2" }, problems: [], leases: [], dynamic: [], linked: [] }), { status: 200 });
  }) as typeof globalThis.fetch;
  const { inspect } = await import("node:util");
  for (const cacheTtlMs of [0, 60_000]) {
    const client = createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_a", fetch, cacheTtlMs });
    const v = await client.values("staging");
    assert.equal(v.values.FAKE_TOKEN, "fake-value-1", "read through `values`");
    for (const shown of [inspect(v), inspect({ nested: v }, { depth: 5 }), JSON.stringify(v), JSON.stringify({ nested: v }), String(v), `${v}`]) {
      assert.ok(!shown.includes("fake-value"), shown);
      assert.ok(shown.includes("FAKE_TOKEN"), shown);
    }
    assert.equal(await client.export("staging", "dotenv"), 'FAKE_TOKEN="fake-value-1"\n');
  }
});

test("no answer is a SecretsError (status 0, io); a read is tried again on 5xx, a write and a 4xx never", async () => {
  const down = (async () => {
    throw new TypeError("fetch failed");
  }) as typeof globalThis.fetch;
  assert.throws(() => createClient({ api: "http://api.roll.example", token: "rlt_fake", project: "prj_a" }), (e: unknown) => e instanceof SecretsError && e.code === "config", "plain http:// elsewhere is refused");
  const offline = createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_a", fetch: down, retries: 0 });
  const err = await offline.values("staging").catch((e: unknown) => e);
  assert.ok(err instanceof SecretsError && err.status === 0 && err.code === "io" && err.cause instanceof TypeError, String(err));
  assert.ok(!String(err).includes("rlt_fake"), "never the token");

  const seen: string[] = [];
  const flaky = (async (url: string | URL | Request, init?: RequestInit) => {
    const method = init?.method ?? "GET";
    seen.push(method);
    const n = seen.filter((m) => m === method).length;
    if (method === "PUT") return new Response(JSON.stringify({ error: "busy" }), { status: 503 });
    if (new URL(String(url)).pathname.endsWith("/totp")) return new Response(JSON.stringify({ error: "no such key" }), { status: 404 });
    if (n < 3) return new Response(JSON.stringify({ error: "busy" }), { status: 503 });
    return new Response(JSON.stringify({ values: { FAKE: "fake-value" }, problems: [], leases: [], dynamic: [], linked: [] }), { status: 200 });
  }) as typeof globalThis.fetch;
  const client = createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_a", fetch: flaky });
  assert.equal((await client.values("staging")).values.FAKE, "fake-value", "two 503s, then the answer");
  assert.equal(seen.length, 3);
  await assert.rejects(client.set("staging", "FAKE", "fake-value-2"), (e: unknown) => e instanceof SecretsError && e.status === 503);
  assert.equal(seen.filter((m) => m === "PUT").length, 1, "a write isn't tried again");
  const before = seen.length;
  await assert.rejects(client.totp("staging", "FAKE"), (e: unknown) => e instanceof SecretsError && e.status === 404);
  assert.equal(seen.length - before, 1, "a 4xx isn't tried again");
});

test("a request that hangs ends with a SecretsError (status 0, timeout) after timeoutMs", async () => {
  // Never answers; only the request's signal ends it.
  const hung = ((_url: string | URL | Request, init?: RequestInit) =>
    new Promise<Response>((_, reject) => init?.signal?.addEventListener("abort", () => reject(init.signal?.reason)))) as typeof globalThis.fetch;
  const client = createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_a", fetch: hung, retries: 0, timeoutMs: 50 });
  const err = await client.values("staging").catch((e: unknown) => e);
  assert.ok(err instanceof SecretsError && err.status === 0 && err.code === "timeout", String(err));
});

test("a 200 that isn't JSON is a SecretsError holding none of the body, read fresh or through the cache", async () => {
  // V8's SyntaxError quotes the start of a body like this one.
  const page = (async () => new Response("fake-s3cr3t page from a proxy", { status: 200 })) as typeof globalThis.fetch;
  for (const cacheTtlMs of [0, 60_000]) {
    const err = await createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_a", fetch: page, cacheTtlMs }).values("staging").catch((e: unknown) => e);
    assert.ok(err instanceof SecretsError && err.status === 0 && err.code === "invalid" && err.cause === undefined, String(err));
    assert.ok(!`${err.message} ${err.stack} ${JSON.stringify(err)}`.includes("s3cr3t"), "never the body");
  }
});

test("a login answered 307 is a SecretsError, and where it points gets nothing", async () => {
  const { createServer } = await import("node:http");
  const listen = (handler: Parameters<typeof createServer>[1]) =>
    new Promise<{ url: string; close: () => void }>((ok) => {
      const s = createServer(handler).listen(0, "127.0.0.1", () => {
        const { port } = s.address() as { port: number };
        ok({ url: `http://127.0.0.1:${port}`, close: () => s.close() });
      });
    });
  let reached = 0;
  const elsewhere = await listen((_req, res) => {
    reached++;
    res.end("{}");
  });
  const api = await listen((_req, res) => {
    res.writeHead(307, { location: `${elsewhere.url}/v1/secrets/login` }).end("fake-s3cr3t body");
  });
  try {
    const err = await loginWithIdentity({ api: api.url, identity: "idn_fake", tokenSource: () => "fake-oidc" }).catch((e: unknown) => e);
    assert.ok(err instanceof SecretsError && err.status === 307 && err.code === "redirect" && /never followed/.test(err.message), String(err));
    assert.ok(!err.message.includes("s3cr3t"), "never the body");
    assert.equal(reached, 0, "the OIDC token goes nowhere else");
  } finally {
    api.close();
    elsewhere.close();
  }
});
