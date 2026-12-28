import { describe, expect, it } from "vitest";
import { createSandboxesApi, formatAsleep, formatHourly, formatRate, sandboxListD, type Sandbox } from "./sandboxes-api";
import type { SandboxPrice } from "./agents-api";
import { setCsrf, setSessionLoader } from "./code-token";
import { decode } from "./decode";

/** A standard size's hour: running, and asleep (its disk). */
const hourly: SandboxPrice = { running: { price_usd: 0.008416 }, stopped: { price_usd: 0.001184 } };

const sandbox = (over: Partial<Sandbox> = {}): Sandbox => ({
  id: "sbx_1",
  name: "box",
  machine: "mch_1",
  size: { name: "standard", cpu: 2, memory_gb: 4, disk_gb: 8, tier: "shared" },
  hourly,
  status: "running",
  desired: "running",
  stopped_reason: null,
  error: null,
  created_at: 1,
  updated_at: 2,
  last_active_at: 2,
  project: null,
  account: null,
  update_available: false,
  image_pending: false,
  image_failed: false,
  plan_limit: null,
  ...over,
});

/** A fetch that answers from a table and records what it was asked. */
function fakeFetch(answers: Record<string, [number, unknown]>) {
  const asked: { method: string; url: string; body: unknown; auth: string | null }[] = [];
  const f = (async (url: string, init: RequestInit) => {
    const method = init.method ?? "GET";
    asked.push({ method, url, body: init.body ? JSON.parse(String(init.body)) : undefined, auth: new Headers(init.headers).get("authorization") });
    const [status, body] = answers[`${method} ${url}`] ?? [404, { error: "not found" }];
    return new Response(status === 204 ? null : JSON.stringify(body), { status });
  }) as unknown as typeof fetch;
  return { f, asked };
}

describe("sandboxes api", () => {
  it("lists, creates, starts, stops, updates, deletes and reads usage on the documented routes", async () => {
    const s = sandbox();
    const machine = { id: "mch_1", name: "box", online: false, sandbox: { size: "standard", status: "creating", hourly }, created_at: 1 };
    // An hour of it, as the usage route answers it.
    const hour = { running_ms: 3_600_000, running_hours: 1, stopped_ms: 0, stopped_hours: 0, price_usd: 0.008416 };
    const { f, asked } = fakeFetch({
      "GET https://api/v1/code/agents/acme/sandboxes": [200, { sandboxes: [s], sizes: [{ ...s.size, hourly }], max: 5, enabled: true, local: false }],
      "POST https://api/v1/code/agents/acme/sandboxes": [201, { sandbox: { ...s, status: "creating" }, machine }],
      "POST https://api/v1/code/agents/acme/sandboxes/sbx_1/stop": [200, { ...s, status: "stopped", desired: "stopped" }],
      "POST https://api/v1/code/agents/acme/sandboxes/sbx_1/start": [200, s],
      "POST https://api/v1/code/agents/acme/sandboxes/sbx_1/update": [200, s],
      "DELETE https://api/v1/code/agents/acme/sandboxes/sbx_1": [204, null],
      "DELETE https://api/v1/code/agents/acme/sandboxes/sbx_2": [202, { ...s, id: "sbx_2", status: "deleting", desired: "deleted" }],
      "GET https://api/v1/code/agents/acme/sandboxes/usage?month=2026-11": [
        200,
        { owner: "acme", month: "2026-11", sandboxes: [{ sandbox: "sbx_1", name: "box", size: "standard", ...hour }], totals: hour },
      ],
    });
    const api = createSandboxesApi("https://api", "rlc_tok", undefined, f);
    const list = await api.list("acme");
    expect([list.enabled, list.max, list.sizes[0].hourly.running.price_usd]).toEqual([true, 5, 0.008416]);
    // Cents to the hundredth below a dollar: one price running, one asleep.
    expect([formatHourly(list.sizes[0].hourly), formatAsleep(list.sizes[0].hourly)]).toEqual(["$0.0084/h", "$0.0012/h"]);
    expect([formatRate(0), formatRate(0.000986), formatRate(0.225374), formatRate(1.2)]).toEqual(["free", "$0.00099", "$0.2254", "$1.20"]);
    const made = await api.create("acme", { name: "box", env: { ANTHROPIC_API_KEY: "sk-ant" } });
    expect([made.sandbox.status, made.machine.sandbox?.status]).toEqual(["creating", "creating"]);
    expect(asked[1].body).toEqual({ name: "box", env: { ANTHROPIC_API_KEY: "sk-ant" } });
    expect(asked[1].auth).toBe("Bearer rlc_tok");
    expect((await api.stop("acme", "sbx_1")).desired).toBe("stopped");
    expect((await api.start("acme", "sbx_1")).status).toBe("running");
    expect((await api.update("acme", "sbx_1")).update_available).toBe(false);
    expect(await api.remove("acme", "sbx_1")).toBeNull();
    expect((await api.remove("acme", "sbx_2"))?.status).toBe("deleting");
    expect((await api.usage("acme", "2026-11")).totals.running_hours).toBe(1);
  });

  it("throws the server's error and reports a 401", async () => {
    let unauthorized = 0;
    const { f } = fakeFetch({
      "POST https://api/v1/code/agents/acme/sandboxes": [422, { error: "acme has 5 sandboxes; delete one first" }],
      "GET https://api/v1/code/agents/acme/sandboxes": [401, { error: "unauthorized" }],
    });
    const api = createSandboxesApi("https://api", undefined, () => unauthorized++, f);
    await expect(api.create("acme")).rejects.toMatchObject({ status: 422, message: "acme has 5 sandboxes; delete one first" });
    await expect(api.list("acme")).rejects.toMatchObject({ status: 401 });
    expect(unauthorized).toBe(1);
  });

  // The page is opened by a redirect, before anything has asked who's signed in: refused without the session's CSRF token.
  it("asks for a preview's ticket once the session has answered", async () => {
    setSessionLoader(async () => setCsrf("c1"));
    let sent: string | null = null;
    const api = createSandboxesApi("https://api", undefined, undefined, (async (_: string, init: RequestInit) => {
      sent = new Headers(init.headers).get("x-roll-csrf");
      return new Response(JSON.stringify({ url: "https://sbx-1-3000.roll.site/__roll/visit?ticket=t" }));
    }) as unknown as typeof fetch);
    expect((await api.visit("https://sbx-1-3000.roll.site/", "st")).url).toContain("ticket=t");
    expect(sent).toBe("c1");
    setCsrf(null);
  });

  it("decodes strictly what the server sends", () => {
    const wire = { sandboxes: [sandbox({ error: "Its host isn't answering right now. roll keeps trying." })], sizes: [{ ...sandbox().size, hourly }], max: 5, enabled: false, local: false };
    expect(decode(sandboxListD, wire, { strict: true }).sandboxes[0].error).toMatch(/keeps trying/);
    expect(() => decode(sandboxListD, { ...wire, sandboxes: [{ ...sandbox(), status: "asleep" }] })).toThrow();
    // A size's tier: `shared` from a server from before tiers; a tier this client doesn't know is refused.
    const { tier: _, ...untiered } = sandbox().size;
    expect(decode(sandboxListD, { ...wire, sizes: [{ ...untiered, hourly }] }).sizes[0].tier).toBe("shared");
    expect(() => decode(sandboxListD, { ...wire, sizes: [{ ...untiered, tier: "gpu", hourly }] })).toThrow();
  });
});
