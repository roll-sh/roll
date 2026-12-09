import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { createClient } from "../src/index.js";
import type { Values } from "../src/index.js";
import { renewIn, rereads, retryable, retryIn } from "../src/leases.js";

type Case = Record<string, number | boolean | null>;

test("the renewal schedule matches every client's cases (sdk/testdata/lease-schedule.json)", () => {
  const f = JSON.parse(readFileSync(new URL("../../../../sdk/testdata/lease-schedule.json", import.meta.url), "utf8")) as Record<string, Case[]>;
  for (const c of f.renew) assert.equal(renewIn(c.end as number | null, c.now as number), c.in, JSON.stringify(c));
  for (const c of f.retry) assert.equal(retryIn(c.failures as number, c.end as number | null, c.now as number, c.retry_after as number | null, c.random as number), c.in, JSON.stringify(c));
  for (const c of f.retryable) {
    assert.equal(retryable(c.status as number), c.retry, JSON.stringify(c));
    assert.equal(rereads(c.status as number), c.reread, JSON.stringify(c));
  }
});

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
const until = async (ok: () => boolean, ms = 3000) => {
  for (const t = Date.now(); !ok() && Date.now() - t < ms; ) await new Promise((r) => setTimeout(r, 5));
  assert.ok(ok(), "timed out");
};

test("a watch renews a lease at two thirds of the life it has left, and revokeOnStop revokes what it no longer hands out", async () => {
  let digest = "d1";
  let n = 1;
  const renewed: { id: string; at: number }[] = [];
  const revoked: string[] = [];
  const fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const u = new URL(String(url));
    const lease = u.pathname.match(/\/leases\/([^/]+)/)?.[1];
    if (u.pathname.endsWith("/digest")) return json({ digest });
    if (u.pathname.endsWith("/values")) return json({ values: { API_KEY: `fake-key-${n}` }, problems: [], leases: [`lse_${n}`], lease_ends: { [`lse_${n}`]: Date.now() + 1500 }, dynamic: ["API_KEY"], linked: [] });
    if (lease && u.pathname.endsWith("/renew")) {
      renewed.push({ id: lease, at: Date.now() });
      return json({ id: lease, expires_at: Date.now() + 600_000 });
    }
    if (lease && init?.method === "DELETE") {
      revoked.push(lease);
      return new Response(null, { status: 204 });
    }
    return new Response(JSON.stringify({ error: "no" }), { status: 404 });
  }) as typeof globalThis.fetch;

  const client = createClient({ api: "http://127.0.0.1", token: "rlt_fake", project: "prj_1", fetch });
  const seen: Values[] = [];
  const began = Date.now();
  // renewMs is only for a lease whose end the answer doesn't say.
  const stop = client.watch("staging", { intervalMs: 5, renewMs: 10, revokeOnStop: true, onChange: (v) => void seen.push(v) });
  await until(() => renewed.length === 1);
  assert.equal(renewed[0].id, "lse_1");
  assert.ok(renewed[0].at - began >= 900, `renewed at two thirds of its 1.5 s, not at once: ${renewed[0].at - began} ms`);
  await new Promise((r) => setTimeout(r, 100));
  assert.equal(renewed.length, 1, "the renewal's answer says when it ends now");

  // A change: the new values' lease replaces the old one, which is revoked once they're taken.
  n = 2;
  digest = "d2";
  await until(() => seen.length === 2 && revoked.length === 1);
  assert.deepEqual(revoked, ["lse_1"]);
  await stop();
  assert.deepEqual(revoked, ["lse_1", "lse_2"]);
});
