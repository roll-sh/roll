import assert from "node:assert/strict";
import { test } from "node:test";
import { createClient, SecretsError } from "../src/index.js";
import type { Values } from "../src/index.js";

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
const until = async (ok: () => boolean) => {
  for (let i = 0; i < 200 && !ok(); i++) await new Promise((r) => setTimeout(r, 5));
  assert.ok(ok(), "timed out");
};

test("watch follows the digest, reads a change that didn't resolve again, renews leases and stops", async () => {
  let digest = "d1";
  let served: Values = { values: { A: "1" }, problems: [], leases: ["lse_1"], dynamic: ["PW"], linked: [] };
  // Once: a read with a problem (a link down for a moment), then `served` again.
  let broken = false;
  const calls: string[] = [];
  const fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const u = new URL(String(url));
    calls.push(`${init?.method} ${u.pathname}`);
    assert.equal((init?.headers as Record<string, string>).authorization, "Bearer rlt_test");
    if (u.pathname === "/v1/secrets/whoami") return json({ principal: "token:tok_1", project: "prj_1" });
    if (u.pathname.endsWith("/digest")) return json({ digest });
    if (u.pathname.endsWith("/values")) {
      if (!broken) return json(served);
      broken = false;
      return json({ values: {}, problems: [{ key: "B", problem: "the link didn't answer" }], leases: [], dynamic: [], linked: [] });
    }
    if (u.pathname.endsWith("/renew")) return json({ id: "lse_1" });
    return new Response(JSON.stringify({ error: "no" }), { status: 404 });
  }) as typeof globalThis.fetch;

  const client = createClient({ api: "http://127.0.0.1/", token: "rlt_test", fetch });
  const seen: Values[] = [];
  const errors: unknown[] = [];
  const stop = client.watch("staging", { intervalMs: 5, renewMs: 15, onChange: (v) => void seen.push(v), onError: (e) => errors.push(e) });

  await until(() => seen.length === 1);
  assert.deepEqual(seen[0].values, { A: "1" });
  assert.ok(calls.includes("GET /v1/secrets/projects/prj_1/environments/staging/digest"), "the token's own project");
  await until(() => calls.includes("POST /v1/secrets/projects/prj_1/leases/lse_1/renew"));

  // A change that doesn't resolve keeps the values, and is read again after a backoff though the
  // digest doesn't move again.
  served = { values: { A: "2" }, problems: [], leases: [], dynamic: [], linked: [] };
  broken = true;
  digest = "d2";
  await until(() => errors.length === 1);
  assert.ok(errors[0] instanceof SecretsError && errors[0].code === "unresolved");
  await until(() => seen.length === 2);
  assert.deepEqual(seen[1].values, { A: "2" });

  stop();
  const n = calls.length;
  await new Promise((r) => setTimeout(r, 40));
  assert.equal(calls.length, n, "nothing after stop");
});

test("a watch whose values read fails waits before asking again: a 429's Retry-After", async () => {
  let digest = "d1";
  let limited = false;
  let refused = 0; // when the first 429 went out
  const at: Record<string, number[]> = { digest: [], values: [] };
  const fetch = (async (url: string | URL | Request) => {
    const u = new URL(String(url));
    if (u.pathname.endsWith("/digest")) {
      at.digest.push(Date.now());
      return json({ digest });
    }
    if (u.pathname.endsWith("/values")) {
      at.values.push(Date.now());
      if (limited) refused ||= Date.now();
      if (limited) return new Response(JSON.stringify({ error: "too many reads", code: "rate_limited" }), { status: 429, headers: { "retry-after": "1" } });
      return json({ values: { A: digest }, problems: [], leases: [], dynamic: [], linked: [] });
    }
    return new Response(JSON.stringify({ error: "no" }), { status: 404 });
  }) as typeof globalThis.fetch;

  const client = createClient({ api: "http://127.0.0.1", token: "t", project: "prj_1", fetch });
  const seen: Values[] = [];
  const errors: unknown[] = [];
  const stop = client.watch("staging", { intervalMs: 5, onChange: (v) => void seen.push(v), onError: (e) => errors.push(e) });
  try {
    await until(() => seen.length === 1);
    limited = true;
    digest = "d2";
    await until(() => errors.length === 1);
    await new Promise((r) => setTimeout(r, 600));
    // The digest still differs from what the watch holds, but nothing was asked meanwhile.
    assert.equal(at.digest.filter((t) => t > refused).length, 0, "asked again before Retry-After");
    assert.equal(errors.length, 1);
    limited = false;
    await until(() => seen.length === 2);
    assert.ok(at.values[at.values.length - 1] - refused >= 950, "waited out Retry-After");
  } finally {
    stop();
  }
});
