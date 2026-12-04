import { afterEach, describe, expect, it, vi } from "vitest";
import { GITHUB_ACTIONS_ISSUER, issuerForm, issuerRules, parseRelations, parseSse, parseSubset, previewsApi, relationLines, subsetEstimateLine, subsetLines, type SubsetEstimate } from "./previews-api";
import { ROLL_API } from "./roll-api";

/** A fetch that answers from a table (`METHOD /path?query`) and records what it was asked. */
function fakeFetch(answers: Record<string, [number, unknown]>) {
  const asked: { method: string; path: string; body: unknown; project?: string }[] = [];
  const f = vi.fn(async (url: string, init: RequestInit) => {
    const method = init.method ?? "GET";
    const path = url.slice(ROLL_API.length);
    const project = (init.headers as Record<string, string> | undefined)?.["x-roll-project"];
    asked.push({ method, path, body: init.body ? JSON.parse(String(init.body)) : undefined, ...(project ? { project } : {}) });
    const [status, body] = answers[`${method} ${path}`] ?? [404, { error: "not here" }];
    return new Response(JSON.stringify(body), { status });
  });
  vi.stubGlobal("fetch", f);
  return asked;
}

afterEach(() => vi.unstubAllGlobals());

const estimate: SubsetEstimate = {
  tables: [{ table: "public.order_items", rows: 60000, own: 0, kept: 6000, whole: false, rule: "children" }],
  total: 155726,
  max_rows: 10_000_000,
  of_cap: 0.0155726,
  seconds: 16,
  deadline_s: 900,
  over_cap: false,
  over_deadline: false,
  estimated: true,
  warnings: [],
};

describe("previews api", () => {
  it("speaks the documented routes and bodies", async () => {
    const p = { id: "pv_abc", state: "ready" };
    const asked = fakeFetch({
      "GET /v1/previews?project=prj_1&state=sleeping": [200, [p]],
      "POST /v1/previews": [201, p],
      "GET /v1/previews/pv_abc": [200, p],
      "DELETE /v1/previews/pv_abc": [202, { ...p, desired: "deleted", state: "deleting" }],
      "POST /v1/previews/pv_abc/refresh": [200, p],
      "POST /v1/previews/pv_abc/sleep": [200, { ...p, state: "sleeping" }],
      "POST /v1/previews/pv_abc/wake": [200, p],
      "POST /v1/previews/pv_abc/reset": [200, p],
      "GET /v1/previews/pv_abc/logs?service=web&lines=50": [200, { service: "web", lines: ["listening"] }],
      "GET /v1/previews/pv_abc/activity": [200, [{ at: 1, message: "ready" }]],
      "GET /v1/previews/projects/prj_1/settings": [200, { enabled: false }],
      "PUT /v1/previews/projects/prj_1/settings": [200, { enabled: true }],
      "GET /v1/previews/projects/prj_1/usage": [200, { previews: 1, sleeping_usd_month: 0.4, active_usd_hour: 0.02, month_to_date_usd: 1.5, bytes: 9 }],
      "POST /v1/previews/projects/prj_1/subset-estimate": [200, estimate],
    });
    expect(await previewsApi.list({ project: "prj_1", state: "sleeping" })).toEqual([p]);
    await previewsApi.create("prj_1", "acme/web", { branch: "feat-x" });
    await previewsApi.create("prj_1", "acme/web", { change: "chg_1" });
    await previewsApi.get("pv_abc");
    expect((await previewsApi.remove("pv_abc")).desired).toBe("deleted");
    await previewsApi.refresh("pv_abc");
    expect((await previewsApi.sleep("pv_abc")).state).toBe("sleeping");
    await previewsApi.wake("pv_abc");
    await previewsApi.reset("pv_abc");
    await previewsApi.reset("pv_abc", ["postgres:prj_db"]);
    expect((await previewsApi.logs("pv_abc", { service: "web", lines: 50 })).lines).toEqual(["listening"]);
    await previewsApi.activity("pv_abc");
    await previewsApi.settings("prj_1");
    await previewsApi.putSettings("prj_1", { enabled: true, github: { comment: false } });
    expect((await previewsApi.usage("prj_1")).month_to_date_usd).toBe(1.5);
    expect(subsetEstimateLine(await previewsApi.subsetEstimate("prj_1", "postgres:prj_db", { percent: 5 }))).toBe("About 155,726 rows, 1.6% of the 10,000,000-row cap; about 16 s of its 15 min.");

    const bodies = asked.filter((a) => a.body !== undefined).map((a) => [a.method, a.path, a.body]);
    // A create names its project for roll-access too (a member's role there decides it).
    expect(asked.filter((a) => a.path === "/v1/previews" && a.method === "POST").map((a) => a.project)).toEqual(["prj_1", "prj_1"]);
    expect(bodies).toEqual([
      ["POST", "/v1/previews", { project: "prj_1", repo: "acme/web", branch: "feat-x" }],
      ["POST", "/v1/previews", { project: "prj_1", repo: "acme/web", change: "chg_1" }],
      ["POST", "/v1/previews/pv_abc/reset", {}],
      ["POST", "/v1/previews/pv_abc/reset", { resources: ["postgres:prj_db"] }],
      ["PUT", "/v1/previews/projects/prj_1/settings", { enabled: true, github: { comment: false } }],
      ["POST", "/v1/previews/projects/prj_1/subset-estimate", { resource: "postgres:prj_db", rules: { percent: 5 } }],
    ]);
  });

  it("reads a subset's rules from lines and writes them back", () => {
    const text = "* = 5%\npublic.countries = all\npublic.orders = where placed > now() - interval '30 days'\npublic.order_items = with public.orders\n\npublic.users all\n* = ten";
    const { rule, bad } = parseSubset(text);
    expect(rule).toEqual({ percent: 5, tables: { "public.countries": "all", "public.orders": "where placed > now() - interval '30 days'" }, children: { "public.order_items": ["public.orders"] } });
    expect(bad).toEqual(["public.users all", "* = ten"]);
    expect(parseSubset(subsetLines(rule!))).toEqual({ rule, bad: [] });
    expect(parseSubset("")).toEqual({ rule: null, bad: [] });
  });

  it("reads relations from lines and writes them back", () => {
    const { relations, bad } = parseRelations("public.orders(user_id) -> public.users(id)\n\napp.lines(order_id, n) → app.orders(id, n)\npublic.orders.user_id -> public.users.id");
    expect(relations).toEqual([{ from: "public.orders(user_id)", to: "public.users(id)" }, { from: "app.lines(order_id, n)", to: "app.orders(id, n)" }]);
    expect(bad).toEqual(["public.orders.user_id -> public.users.id"]);
    expect(parseRelations(relationLines(relations))).toEqual({ relations, bad: [] });
  });
});

describe("following logs", () => {
  it("reads server-sent events split anywhere across chunks", () => {
    const a = parseSse("", "event: service\ndata: web\n\ndata: listening on 8000\n\nda");
    expect(a.events).toEqual([
      { event: "service", data: "web" },
      { event: "message", data: "listening on 8000" },
    ]);
    const b = parseSse(a.rest, "ta: GET /\r\n\r\n: keep-alive\n\n");
    expect(b.events).toEqual([{ event: "message", data: "GET /" }]);
    expect(b.rest).toBe("");
    // A \r\n split between two chunks is one line end, not an event's end.
    const c = parseSse("", "event: service\r");
    expect(parseSse(c.rest, "\ndata: web\r\n\r\n").events).toEqual([{ event: "service", data: "web" }]);
  });

  it("builds bypass_issuers from the GitHub switch and the other issuers' rows, saving nothing for a form left as it was", () => {
    // The switch alone: GitHub's issuer with no subject (each preview's own repo), the audience left to roll.
    expect(issuerRules(undefined, true, []).rules).toEqual([{ issuer: GITHUB_ACTIONS_ISSUER }]);
    expect(issuerRules(undefined, false, []).rules).toBeUndefined();
    const row = { issuer: " https://gitlab.com ", audience: "roll-previews", subject: "project_path:acme/web:*", claims: "ref = main, ref_type=branch" };
    const built = issuerRules(undefined, true, [row, { issuer: "", audience: "", subject: "", claims: "" }]);
    expect(built).toEqual({ rules: [{ issuer: GITHUB_ACTIONS_ISSUER }, { issuer: "https://gitlab.com", subject: "project_path:acme/web:*", claims: { ref: "main", ref_type: "branch" } }], bad: [] });
    // As the server answers them (audiences filled in, its own order): read back unchanged.
    const saved = [{ issuer: "https://gitlab.com", audience: "roll-previews", subject: "project_path:acme/web:*", claims: { ref_type: "branch", ref: "main" } }, { issuer: GITHUB_ACTIONS_ISSUER, audience: "roll-previews" }];
    const form = issuerForm(saved);
    expect(form.ownRepos).toBe(true);
    expect(form.rows).toHaveLength(1);
    expect(issuerRules(saved, form.ownRepos, form.rows).rules).toBe(saved);
    // A GitHub rule naming a subject is a row, not the switch; a claim that isn't a pair is said back.
    expect(issuerForm([{ issuer: GITHUB_ACTIONS_ISSUER, subject: "repo:acme/*" }]).ownRepos).toBe(false);
    expect(issuerRules(undefined, false, [{ ...row, claims: "ref" }]).bad).toEqual(["ref"]);
  });
});
