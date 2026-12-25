import { describe, expect, it } from "vitest";
import { reach, type AuditEvent, type Rule } from "./access-api";
import { agentsAskSaid, approvalSaid, findingSaid, mayDo, neverSaid, phraseOf, plain, rowSaid, wholeRule, type Names } from "./access-words";

const things: Record<string, string> = { "postgres:proj_main": "main", "redis:rdb_cache": "cache", "apps:svc_web": "web", "search:sc_catalog": "catalog" };
const answers: Record<string, ReturnType<Names["approval"]>> = {
  apr_yes: { state: "used", decided_by: "usr_1", approved_by: ["usr_1"] },
  apr_wait: { state: "pending", decided_by: null },
  apr_no: { state: "denied", decided_by: "usr_1" },
};
const names: Names = {
  thing: (product, id) => things[`${product}:${id}`],
  project: (id) => (id === "prj_shop" ? "shop" : undefined),
  person: (id) => (id === "usr_1" ? "maya" : undefined),
  approval: (id) => answers[id],
};
const row = (x: Partial<AuditEvent>): AuditEvent => ({ id: "aud_1", at: 0, grant_id: "tok_1", grant_name: "Claude Code", source: "api", tool: null, method: "GET", route: "", product: null, action: null, resource: null, decision: "allow", approval: null, status: 200, args: null, ip: null, duration_ms: 1, ...x });
const said = (x: Partial<AuditEvent>) => plain(rowSaid(row(x), names));
const query = { method: "POST", route: "/v1/endpoints/{id}/query", product: "postgres", action: "reveal", resource: "proj_main" } as const;

describe("the audit log in words", () => {
  it("says who did what to which thing", () => {
    expect(said(query)).toBe("Claude Code ran a query on main");
    expect(said({ method: "POST", route: "/v1/apps/services/{id}/environments/{env}/domains", product: "apps", action: "admin", resource: "svc_web", source: "session", user: "usr_1", grant_name: null })).toBe("maya added a domain to web");
    expect(said({ method: "POST", route: "/v1/redis/databases", product: "redis", action: "write", resource: "new in prj_shop" })).toBe("Claude Code made a Redis database in shop");
    expect(said({ source: "access", method: "POST", route: "/v1/access/tokens/{id}/rotate", decision: "rotate", product: "access", action: "admin", args: { by: "usr_1" } })).toBe("maya made a new secret for Claude Code");
  });

  it("tells refused, waiting, approved and failed apart", () => {
    const del = { method: "DELETE", route: "/v1/redis/databases/{id}", product: "redis", action: "delete", resource: "rdb_cache" } as const;
    expect(said({ ...del, decision: "deny", status: 403 })).toBe("Claude Code tried to delete cache. Refused");
    const search = { method: "POST", route: "/v1/search/clusters/{id}/indices/{index}/search", product: "search", action: "reveal", resource: "sc_catalog/products", decision: "ask", status: 403 } as const;
    expect(said({ ...search, approval: "apr_wait" })).toBe("Claude Code asked to search products in catalog. Waiting for a yes");
    expect(said({ ...search, approval: "apr_yes" })).toBe("Claude Code asked to search products in catalog. maya approved");
    expect(said({ ...search, approval: "apr_no" })).toBe("Claude Code asked to search products in catalog. maya said no");
    // An approval that isn't among the newest: nothing is claimed about how it ended.
    expect(said({ ...search, approval: "apr_old" })).toBe("Claude Code asked to search products in catalog");
    expect(said({ ...query, approval: "apr_yes" })).toBe("Claude Code ran a query on main. maya approved");
    expect(said({ ...query, status: 500 })).toBe("Claude Code tried to run a query on main. It failed");
  });

  it("falls back to the action and the kind, never to a path or an id", () => {
    for (const method of ["GET", "POST", "PUT", "PATCH", "DELETE"])
      for (const action of ["read", "write", "delete", "reveal", "deploy", "admin", null])
        expect(phraseOf(method, "/v1/apps/services/{id}/environments/{env}/zzz-new/{thing}/yyy", action, "apps")).not.toMatch(/\/|_|zzz|yyy|\{thing/);
    expect(said({ method: "POST", route: "/v1/apps/services/{id}/zzz-new", product: "apps", action: "write", resource: "svc_web" })).toBe("Claude Code changed something in web");
    expect(said({ method: "DELETE", route: "/v1/redis/databases/{id}", product: "redis", action: "delete", resource: "rdb_gone" })).toBe("Claude Code deleted a Redis database");
  });
});

describe("what a token may do", () => {
  const rule = (product: string, actions: Rule["actions"], x: Partial<Rule> = {}): Rule => ({ product, resources: [{ project: "prj_shop" }], actions, ...x });
  it("is a sentence with names", () => {
    expect(mayDo([rule("apps", { read: "allow", write: "allow", deploy: "allow" })], names)).toBe("Deploys and changes apps in shop");
    expect(mayDo([rule("postgres", { read: "allow", reveal: "allow" })], names)).toBe("Reads Postgres databases in shop and opens what's stored there");
    expect(mayDo([rule("*", { read: "allow", write: "allow", delete: "ask", deploy: "ask" })], names)).toBe("Changes everything in shop, asks before it deploys or deletes");
    expect(mayDo([rule("redis", { read: "allow" }, { resources: [{ id: "rdb_cache" }], environments: ["production"] })], names)).toBe("Reads cache, only in production");
    const all = { read: "allow", write: "allow", delete: "allow", reveal: "allow", deploy: "allow", admin: "allow" } as const;
    expect(mayDo([rule("*", all, { resources: "*" })], names)).toBe("May do everything without asking");
  });
  it("is whole on its own page: every thing, the ids nobody knows a name for, and every limit", () => {
    const many = ["rdb_cache", "rdb_a", "rdb_b", "rdb_c"].map((id) => ({ id }));
    expect(mayDo([rule("redis", { read: "allow" }, { resources: many })], names)).toBe("Reads cache, a Redis database, and 2 more");
    expect(wholeRule(rule("redis", { read: "allow" }, { resources: many }), names)).toBe("Reads cache, a Redis database (rdb_a), a Redis database (rdb_b), and a Redis database (rdb_c).");
    expect(wholeRule(rule("apps", { deploy: "allow", delete: "ask" }, { quota: { deploy: 20 }, hours: { from: "09:00", to: "17:00", tz: "Europe/Berlin" } }), names)).toBe(
      "Deploys apps in shop, asks before it deletes. Reading isn't part of it. Only 09:00–17:00 Europe/Berlin. After 20 a day it asks before it deploys.",
    );
    expect(wholeRule(rule("secrets", { read: "ask", reveal: "ask" }), names)).toBe("Asks before it reads secrets in shop or opens what's stored there.");
  });
  it("tells one that opens what's stored from one that destroys or ships", () => {
    expect(reach({ rules: [rule("postgres", { read: "allow", reveal: "allow" })] })).toBe("can open what's stored");
    expect(reach({ rules: [rule("apps", { read: "allow", deploy: "allow" })] })).toBe("can destroy or ship");
  });
});

describe("the policy and the checkup in words", () => {
  it("says what a guardrail stops, what agents ask first and who has to say yes", () => {
    expect(neverSaid({ product: "postgres", actions: ["delete"], environments: ["production"], agents_only: true })).toBe("delete Postgres databases in production (agents only)");
    expect(neverSaid({ product: "*", actions: ["delete", "reveal"] })).toBe("delete anything, or open what's stored there");
    expect(agentsAskSaid({ product: "*" })).toBe("do anything");
    expect(agentsAskSaid({ product: "apps", environments: ["production"] })).toBe("do anything with apps in production");
    const open = { product: "secrets", actions: ["reveal" as const], environments: ["production"], approvals: 2 };
    expect(approvalSaid(open)).toBe("open secrets in production: a yes from 2 people");
    expect(approvalSaid({ ...open, approvals: 1, approvers: ["usr_1", "usr_2"], wait_minutes: 30 }, names)).toBe("open secrets in production: a yes from 1 person (out of maya and usr_2), within 30 minutes");
  });
  it("says a finding as the token's row does", () => {
    expect(findingSaid({ kind: "unused", why: "it never made a request in 400 days", fix: "revoke" })).toBe("Never used in the 400 days it's been here");
    expect(findingSaid({ kind: "unused", why: "it made no request in 40 days", fix: "revoke" })).toBe("Not used for 40 days");
    expect(findingSaid({ kind: "roams", why: "it's been used from 9 networks, with no address limit", fix: "limit_addresses" })).toBe("Used from 9 networks, with no address limit");
    expect(findingSaid({ kind: "over_cap", why: "its person holds 120 tokens and connections, more than roll's policy now allows (100)", fix: "revoke" })).toBe("Its person holds 120 tokens and connections, more than roll's policy now allows (100)");
  });
});
