import { describe, expect, it } from "vitest";
import { auditDays, namedId, sponsorOf, describeAlert, redirectRegistered, stepUpId, broadRule, installLink, accessRequest, approversText, parseApprovers, deciderName, gateProgress, rememberable, rememberChoices, rememberCovers, proposedRule, approvableTogether, byConcern, catalogFor, denyRedirect, draftOf, expiringSoon, tokenSearch, mcpConfig, parseAuthorize, githubIdentity, githubStep, presetFor, presetRules, rulesMissing, publicJwk, rulesOf, trustedLabel, statusOf, toolsetCost, pickArea, waitsForAdmin, withToolsets, type Approval, type Preset, type Rule, idpFromForm, tieForAgents, untieForAgents } from "./access-api";

const presets: Preset[] = [
  { id: "read-only", name: "Read only", description: "", rules: [{ product: "*", resources: "*", actions: { read: "allow" } }] },
  { id: "agent", name: "Agent", description: "", rules: [{ product: "*", resources: "*", actions: { read: "allow", delete: "ask" } }] },
  { id: "project", name: "Project", description: "", needs_project: true, rules: [{ product: "*", resources: "project", actions: { write: "allow" } }] },
];

describe("access", () => {
  it("filters the audit log by names and days, resolved to the log's ids and times", () => {
    const tokens = [
      { id: "tok_a", names: ["deploy"] },
      { id: "tok_b", names: ["ci"] },
      { id: "tok_c", names: ["ci"] },
    ];
    expect(namedId(" Deploy ", tokens, "token")).toEqual({ id: "tok_a" });
    expect(namedId("tok_b", tokens, "token")).toEqual({ id: "tok_b" });
    expect(namedId("tok_zz", tokens, "token")).toEqual({ id: "tok_zz" });
    expect(namedId("ci", tokens, "token").problem).toContain("2 tokens are named ci");
    expect(namedId("nobody", tokens, "token").problem).toBe("No token named nobody");
    expect(namedId("", tokens, "token")).toEqual({});
    const { since, before } = auditDays("2026-12-01", "2026-12-02");
    expect(since).toBe(new Date(2026, 11, 1).getTime());
    expect(before).toBe(new Date(2026, 11, 3).getTime());
    expect(auditDays("", "not a day")).toEqual({ since: undefined, before: undefined });
  });

  it("connects clients with OAuth unless a token is given, and never puts a token in an OAuth config", () => {
    const url = "https://api.roll.sh/v1/mcp";
    expect(mcpConfig("claude-code", url).text).toBe(`claude mcp add --transport http roll ${url}`);
    // A URL with a mode is one shell word: `&` would end the command and run it in the background.
    expect(mcpConfig("claude-code", `${url}?tools=search&lockdown=1`).text).toBe(`claude mcp add --transport http roll '${url}?tools=search&lockdown=1'`);
    expect(mcpConfig("cursor", url).text).not.toContain("Authorization");
    expect(mcpConfig("claude-code", url, "rlt_x").text).toContain('--header "Authorization: Bearer rlt_x"');
    expect(JSON.parse(mcpConfig("vscode", url, "rlt_x").text).mcpServers.roll).toEqual({ type: "http", url, headers: { Authorization: "Bearer rlt_x" } });
  });

  it("reads the consent request, starts from the asked preset, and fills in the project", () => {
    const ok = parseAuthorize({ client_id: "cli_1", redirect_uri: "http://127.0.0.1:5000/cb", code_challenge: "x".repeat(43), response_type: "code", scope: "read-only" });
    expect("error" in ok).toBe(false);
    expect(parseAuthorize({ client_id: "c", redirect_uri: "r", response_type: "code", code_challenge: "x", code_challenge_method: "plain" })).toHaveProperty("error");
    expect(presetFor("read-only", presets)?.id).toBe("read-only");
    expect(presetFor(undefined, presets)?.id).toBe("agent");
    expect(presetFor("full", [...presets, { id: "full", name: "Full", description: "", rules: [] }])?.id).toBe("agent");
    expect(presetRules(presets[2], "prj_a")[0].resources).toEqual([{ project: "prj_a" }]);
    // Nobody picked a project: no rules yet, never every resource. Every project is said out loud.
    expect(presetRules(presets[2])).toEqual([]);
    expect(presetRules({ ...presets[2], needs_project: undefined })).toEqual([]);
    expect(presetRules({ ...presets[2], needs_project: undefined, cli_only: true })[0].resources).toBe("*");
    expect([rulesMissing([], "project", presets), rulesMissing([], null, presets), rulesMissing(presetRules(presets[1]), "agent", presets)]).toEqual(["Pick a project", "Choose what it may do", null]);
    expect(presetRules(presets[2], "*")[0].resources).toBe("*");
    expect(denyRedirect("http://127.0.0.1:5000/cb?x=1", "s")).toBe("http://127.0.0.1:5000/cb?x=1&error=access_denied&error_description=The+user+denied+the+request&state=s");
    expect(new URL(denyRedirect("https://claude.ai/api/mcp/auth_callback", "s", "https://api.roll.example/")).searchParams.get("iss")).toBe("https://api.roll.example");
    expect(statusOf({ revoked_at: null, expires_at: 1 }, 2)).toBe("expired");
  });
});

describe("tokens", () => {
  it("names the live tokens that expire within a week, soonest first", () => {
    const day = 86_400_000;
    const g = (name: string, expires_at: number | null, revoked_at: number | null = null) => ({ name, expires_at, revoked_at });
    const now = 100 * day;
    const list = [g("later", now + 30 * day), g("soon", now + 3 * day), g("sooner", now + day), g("gone", now - day), g("never", null), g("revoked", now + day, now)];
    expect(expiringSoon(list, now).map((x) => x.name)).toEqual(["sooner", "soon"]);
  });

  it("searches on the server, and a pasted secret is sent as its hint, never itself", () => {
    const secret = "rlt_abcdefghijklmnopqrstuvwxyz234567wxyz";
    expect(tokenSearch("")).toEqual({});
    expect(tokenSearch("  ci deploy ")).toEqual({ q: "ci deploy" });
    expect(tokenSearch(` ${secret} `)).toEqual({ hint: "rlt_…wxyz" });
    expect(JSON.stringify(tokenSearch(secret))).not.toContain(secret.slice(4, 30));
    // In a config line, a header or quotes; every prefix roll issues; a paste cut short.
    const machine = "rlmc_abcdefghijklmnopqrstuvwxyz234567wxyz";
    expect(tokenSearch(`ROLL_TOKEN=${secret}`)).toEqual({ hint: "rlt_…wxyz" });
    expect(tokenSearch(`Authorization: Bearer ${machine}`)).toEqual({ hint: "rlmc_…wxyz" });
    expect(tokenSearch(`"${secret}"`)).toEqual({ hint: "rlt_…wxyz" });
    for (const typed of [secret.slice(0, 24), `ROLL_TOKEN=${machine.slice(0, 20)}`]) expect(JSON.stringify(tokenSearch(typed))).not.toMatch(/_[a-z2-7]{8,}/);
  });
});

describe("the builder", () => {
  it("offers a signed-in user only the products their account reaches", () => {
    const c = { products: ["workspace", "postgres", "code", "agents"], actions: [], presets, routes: [], operator_only: [], api_url: "" };
    const user = { kind: "user" as const, user: { id: "usr_a", handle: "a" }, reach: ["code", "agents", "workspace"], locked: true };
    expect(catalogFor(c, user).products).toEqual(["workspace", "code", "agents"]);
    expect(catalogFor(c, { kind: "operator", locked: true }).products).toEqual(c.products);
    // roll's CLI's own preset is offered on its consent only.
    const cli = { ...c, presets: [...c.presets, { id: "developer", name: "", description: "", rules: [], cli_only: true }] };
    expect(catalogFor(cli, null).presets.map((p) => p.id)).not.toContain("developer");
    expect(catalogFor(cli, null, true).presets.map((p) => p.id)).toContain("developer");
  });

  it("speaks only of what runs in the ready-made choices", () => {
    const agent = { id: "agent", name: "Agent", description: "Works on apps and secrets in development.", asks: "running SQL, seeing a password, deleting a whole database, bucket or service, landing code, deploying to production", cannot: "reach databases, storage and queues", rules: [] };
    const c = { products: ["redis", "storage", "code"], actions: [], presets: [agent, { id: "previews", name: "", description: "", rules: [] }], routes: [], operator_only: [], api_url: "" };
    expect(catalogFor(c, null).presets).toEqual([
      { ...agent, description: "Works on secrets in development.", asks: "seeing a password, deleting a whole database or bucket, landing code", cannot: "reach databases and storage" },
    ]);
    expect(catalogFor({ ...c, products: ["postgres", "storage", "apps", "code", "queues", "previews"] }, null).presets[0]).toEqual(agent);
  });

  it("keeps a product narrowed to some resources, next to the others' place", () => {
    const d = { matrix: { postgres: { read: "allow" as const }, redis: { write: "allow" as const } }, project: "prj_a", environments: [], ids: { redis: ["db_1", "db_2"] } };
    const rules = rulesOf(d);
    expect(rules).toEqual([
      { product: "postgres", resources: [{ project: "prj_a" }], actions: { read: "allow" } },
      { product: "redis", resources: [{ id: "db_1" }, { id: "db_2" }], actions: { write: "allow" } },
    ]);
    expect(draftOf(rules)).toEqual(d);
  });

  it("keeps a search rule's indices (cluster/indices), and a repo's owner/name whole", () => {
    const d = { matrix: { search: { read: "allow" as const }, code: { read: "allow" as const } }, project: null, environments: [], ids: { search: ["cl_1/logs-*", "cl_2"], code: ["acme/site"] } };
    const rules = rulesOf(d);
    expect(rules.map((r) => r.resources)).toEqual([[{ id: "cl_1", index: "logs-*" }, { id: "cl_2" }], [{ id: "acme/site" }]]);
    expect(draftOf(rules)).toEqual(d);
  });

  it("keeps a secrets rule's keys, and leaves keys on another product's rule as they are", () => {
    const d = { matrix: { secrets: { reveal: "allow" as const } }, project: "prj_a", environments: ["production"], ids: {}, keys: ["STRIPE_KEY"] };
    const rules = rulesOf(d);
    expect(rules).toEqual([{ product: "secrets", resources: [{ project: "prj_a" }], environments: ["production"], keys: ["STRIPE_KEY"], actions: { reveal: "allow" } }]);
    expect(draftOf(rules)).toEqual(d);
    expect(draftOf([{ product: "postgres", resources: "*", keys: ["A"], actions: {} }])).toBeNull();
  });

  it("round-trips rules through its matrix, and leaves rules it can't show as they are", () => {
    const rules = [
      { product: "postgres", resources: [{ project: "prj_a" }], environments: ["development"], actions: { read: "allow", delete: "ask" } },
      { product: "redis", resources: [{ project: "prj_a" }], environments: ["development"], actions: { read: "allow" } },
    ] as const;
    const d = draftOf(rules as never)!;
    expect(d.project).toBe("prj_a");
    expect(rulesOf(d)).toEqual(rules);
    expect(draftOf([{ product: "*", resources: [{ id: "a" }], actions: {} }])).toBeNull();
    expect(draftOf([{ product: "x", resources: [{ project: "p" }, { id: "a" }], actions: {} }, { product: "y", resources: "*", actions: {} }])).toBeNull();
    // roll login's preset: editing it in the matrix would drop "not protected" and reveal everywhere.
    expect(draftOf([{ product: "*", resources: "*", unprotected: true, actions: { reveal: "allow" } }])).toBeNull();
  });
});

describe("toolsets", () => {
  it("narrows the MCP URL to the products picked, and leaves it whole for none", () => {
    expect(withToolsets("https://api.roll.sh/v1/mcp", ["redis", "postgres"])).toBe("https://api.roll.sh/v1/mcp?toolsets=postgres,redis");
    expect(withToolsets("https://api.roll.sh/v1/mcp", [])).toBe("https://api.roll.sh/v1/mcp");
    // What a choice lists: the access tools always, read-only only what reads.
    const costs = [
      { product: "access", tools: 5, read_only: 3, context_tokens: 400 },
      { product: "apps", tools: 45, read_only: 20, context_tokens: 5400 },
      { product: "redis", tools: 8, read_only: 4, context_tokens: 700 },
    ];
    expect(toolsetCost(costs, [], false)).toEqual({ tools: 58, tokens: 6500 });
    // A person's token that reaches what the policy has an admin approve says so before it's made.
    const person = { kind: "user" as const, user: { id: "usr_a", handle: "a" }, reach: ["workspace"], approve_people: ["admin" as const], locked: true };
    const read = [{ product: "workspace", resources: "*" as const, actions: { read: "allow" as const } }];
    expect([waitsForAdmin(person, read, false), waitsForAdmin(person, read, true), waitsForAdmin(person, [{ ...read[0], actions: { admin: "allow" as const } }], false), waitsForAdmin({ kind: "operator", locked: true }, read, true)]).toEqual([false, true, true, false]);
    expect(toolsetCost(costs, ["redis"], true)).toEqual({ tools: 7, tokens: 590 });
    expect(withToolsets("https://api.roll.sh/v1/mcp", ["postgres"], { readonly: true })).toBe("https://api.roll.sh/v1/mcp?toolsets=postgres&readonly=1");
    // Search mode: the access tools and search mode's own, whatever products are picked.
    const search = { tools: 3, read_only: 2, context_tokens: 900 };
    expect(toolsetCost(costs, ["redis"], false, search)).toEqual({ tools: 8, tokens: 1300 });
    expect(toolsetCost(costs, [], true, search)).toEqual({ tools: 5, tokens: 840 });
    expect(withToolsets("https://api.roll.sh/v1/mcp", [], { search: true, lockdown: true })).toBe("https://api.roll.sh/v1/mcp?tools=search&lockdown=1");
    // A product's areas: one replaces the whole product, the last one off brings it back.
    expect(pickArea(["apps", "redis"], "apps", "observe")).toEqual(["redis", "apps.observe"]);
    expect(pickArea(["redis", "apps.observe"], "apps", "deploy")).toEqual(["redis", "apps.observe", "apps.deploy"]);
    expect(pickArea(["apps.observe"], "apps", "observe")).toEqual(["apps"]);
    expect(pickArea(["apps.observe", "apps.deploy"], "apps", null)).toEqual(["apps"]);
    const areas = [{ toolset: "apps.observe", tools: 19, read_only: 15, context_tokens: 2900 }];
    expect(toolsetCost(costs, ["apps.observe"], false, undefined, areas)).toEqual({ tools: 24, tokens: 3300 });
    expect(withToolsets("https://api.roll.sh/v1/mcp", ["apps.observe", "redis"])).toBe("https://api.roll.sh/v1/mcp?toolsets=apps.observe,redis");
  });
});

describe("approving together", () => {
  it("groups a token's waiting reads and writes, never what's risky, in production or has a body to review", () => {
    const a = (id: string, grant: string, action: string, args: unknown = null, environment?: string) => ({ id, grant_id: grant, grant_name: grant, action, args, environment }) as Approval;
    const groups = approvableTogether([
      a("1", "cursor", "read"),
      a("2", "cursor", "write"),
      a("3", "cursor", "delete"),
      a("4", "cursor", "write", { sql: "x" }),
      a("5", "ci", "read"),
      a("6", "cursor", "write", null, "production"),
    ]);
    expect(groups).toEqual([{ grant_id: "cursor", grant_name: "cursor", ids: ["1", "2"] }]);
  });
});

describe("the checkup", () => {
  it("puts the most serious first", () => {
    const c = (id: string, ...kinds: string[]) => ({ grant: { id }, findings: kinds.map((kind) => ({ kind })) }) as never;
    expect(byConcern([c("a", "narrower"), c("b", "never_expires"), c("c", "everything", "never_expires"), c("d", "never_expires", "unused")]).map((x: { grant: { id: string } }) => x.grant.id)).toEqual(["c", "d", "b", "a"]);
  });
});

describe("machine clients", () => {
  it("trusts one repository's GitHub Actions, on a ref or in an environment, and says so in words", () => {
    const on = (r: ReturnType<typeof githubIdentity>) => ("identity" in r ? r.identity.subject : r.problem);
    expect(on(githubIdentity("acme/web", "refs/heads/main"))).toBe("repo:acme/web:ref:refs/heads/main");
    expect(on(githubIdentity("acme/web", "refs/heads/main", "production"))).toBe("repo:acme/web:environment:production");
    expect(on(githubIdentity("acme/web"))).toBe("repo:acme/web:*");
    expect(on(githubIdentity("acme"))).toBe("The repository is owner/name");
    expect(on(githubIdentity("acme/*"))).toBe("The repository is owner/name");
    const gh = (subject: string) => trustedLabel({ issuer: "https://token.actions.githubusercontent.com", subject });
    expect(gh("repo:acme/web:ref:refs/heads/main")).toBe("GitHub Actions in acme/web on refs/heads/main");
    expect(gh("repo:acme/web:environment:production")).toBe("GitHub Actions in acme/web (production)");
    const step = githubStep("mcl_1", "https://api.roll.example/v1/access/oauth/token");
    expect(step).toContain("audience=https://api.roll.example\"");
    expect(step).toContain("client_id=mcl_1");
    expect(step).toContain("::add-mask::");
  });

  it("turns openssl's PEM public keys into the JWKs the API takes, and refuses a private key", () => {
    const ed = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA5rj3iN7HTU2KOZ5TXM2Zyw8+3iISgidPeqHONeMvZQM=\n-----END PUBLIC KEY-----\n";
    expect(publicJwk(ed)).toEqual({ jwk: { kty: "OKP", crv: "Ed25519", x: "5rj3iN7HTU2KOZ5TXM2Zyw8-3iISgidPeqHONeMvZQM" } });
    const ec =
      "-----BEGIN PUBLIC KEY-----\r\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE0CXl01/W8B09OrWXFui602a0TapW\r\nrUnzlc/PDXFBLWXU0czXjt63cFk2Zkq8vPXit79F07TIc2OQ08izssxVEg==\r\n-----END PUBLIC KEY-----";
    expect(publicJwk(ec)).toEqual({ jwk: { kty: "EC", crv: "P-256", x: "0CXl01_W8B09OrWXFui602a0TapWrUnzlc_PDXFBLWU", y: "1NHM147et3BZNmZKvLz14re_RdO0yHNjkNPIs7LMVRI" } });
    expect(publicJwk("-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEI…\n-----END PRIVATE KEY-----")).toHaveProperty("problem");
  });
});

describe("a refusal's proposal", () => {
  it("reads roll's widen link as one rule, and nothing else", () => {
    expect(proposedRule("?add=postgres:delete&id=prj_a", "allow")).toEqual({ product: "postgres", resources: [{ id: "prj_a" }], actions: { delete: "allow" } });
    expect(proposedRule("?add=search:read&id=cl_1&index=logs", "ask")).toEqual({ product: "search", resources: [{ id: "cl_1", index: "logs" }], actions: { read: "ask" } });
    expect(proposedRule("?add=apps:deploy", "allow")).toEqual({ product: "apps", resources: "*", actions: { deploy: "allow" } });
    expect(proposedRule("?add=postgres:everything&id=x", "allow")).toBeNull();
    expect(proposedRule("?add=*:admin", "allow")).toBeNull();
    expect(proposedRule("", "allow")).toBeNull();
  });
});

describe("two-person approvals", () => {
  it("says what a pending approval still needs, and who approved it", () => {
    expect(gateProgress({ gates: [] })).toBeNull();
    expect(gateProgress({ gates: [{ approvals: 2, approved: 1 }], approved_by: ["usr_bob"] })).toBe("approved by usr_bob · 1 more approval needed");
    expect(gateProgress({ gates: [{ approvals: 2, approved: 0, approvers: ["usr_a", "usr_b"] }] })).toBe("2 more approvals needed (from usr_a, usr_b)");
  });
  it("reads an access request's time and reason, and never offers to remember it", () => {
    const asked = { method: "GRANT", resource: "pa", args: { for: "1h", reason: "drop scratch" } };
    expect(accessRequest(asked)).toEqual({ for: "1h", reason: "drop scratch" });
    expect(accessRequest({ method: "DELETE" })).toBeNull();
    expect(rememberable(asked)).toBe(false);
  });
  it("says what a remembered yes lets through beyond the request that asked", () => {
    const push = { product: "code", action: "deploy", resource: "acme/shop", grant_name: "roll CLI", environment: null, scope_path: null } as const;
    expect(rememberCovers(push, "once")).toBeNull();
    // What the flow guard asked: this call, or the same call again for an hour, whatever it's about.
    const flow = { ...push, flow: "it read outside text", resource: null };
    expect([rememberable(flow), rememberable({ ...flow, gates: [{ approvals: 2, approved: 0 }] }), rememberable({ ...push, unusual: "its first deploy" })]).toEqual([true, false, false]);
    expect(rememberChoices(flow).map((r) => r.value)).toEqual(["once", "1h"]);
    expect(rememberCovers(flow, "1h")).toBe("Lets roll CLI make this same call again, with the same arguments, for an hour.");
    expect([rememberable(push), rememberable({ ...push, grant_name: "bot @rev · btn_1" }), rememberable({ ...flow, grant_name: "bot @rev · btn_1" })]).toEqual([true, false, false]);
    expect(rememberCovers(push, "30d")).toBe("Covers every push and landing to acme/shop by roll CLI, for 30 days, not only this request.");
    expect(rememberCovers({ ...push, product: "postgres", action: "delete", resource: "prj_a" }, "always")).toBe("Covers every delete on prj_a by roll CLI, until someone takes it back, not only this request.");
    // A bucket's file: a yes for an hour is for all of its files. One that opens the bucket to others is for once.
    const file = { ...push, product: "storage", action: "reveal", resource: "photos", route: "/v1/storage/buckets/{name}/download" } as const;
    expect(rememberCovers(file, "1h")).toBe("Covers opening any file in photos by roll CLI, for an hour, not only this request.");
    expect([rememberable(file), rememberable({ ...file, route: "/v1/storage/buckets/{name}" })]).toEqual([true, false]);
    expect(rememberable({ ...file, action: "admin", route: "/v1/storage/buckets/{name}", also: { product: "storage", resources: [{ id: "photos" }], actions: { reveal: "allow" } } })).toBe(false);
    // Never for good; a link's yes says that it hands out links and keys.
    expect(rememberChoices({ ...file, also: null }).map((r) => r.value)).not.toContain("always");
    const link = { ...file, route: "/v1/storage/buckets/{name}/presign", also: null };
    expect(rememberChoices(link).map((r) => r.value)).toContain("always");
    expect(rememberCovers(link, "1h")).toBe("Covers opening any file in photos, and handing out links and keys to them, by roll CLI, for an hour, not only this request.");
  });
  it("says that a yes to reveal for a while shows the password too", () => {
    const db = { product: "postgres", action: "reveal", resource: "prj_a", grant_name: "roll CLI", environment: null, scope_path: null } as const;
    expect(rememberCovers(db, "1h")).toBe("Covers every reveal on prj_a by roll CLI, for an hour, not only this request. Also shows its connection string and password. What it has seen can keep working after that, until it's changed or deleted.");
    expect(rememberCovers({ ...db, action: "read" }, "1h")).not.toContain("password");
    // Secrets are what such a yes is about, and it says so already.
    expect(rememberCovers({ ...db, product: "secrets" }, "1h")).not.toContain("Also shows");
    // A stream's keys are only in the answers that make them.
    expect(rememberCovers({ ...db, product: "streams" }, "1h")).toContain("Also shows any key it makes there.");
    const deploy = { ...db, product: "apps", action: "deploy", resource: "svc_web", also: { product: "redis", resources: [{ id: "rdb_a" }], actions: { reveal: "allow" } } } as const;
    expect(rememberCovers(deploy as never, "8h")).toContain("Also shows Redis: its password and REST token.");
    // A bucket another request needs besides; its own request says it in its line.
    expect(rememberCovers({ ...deploy, also: { ...deploy.also, product: "storage" } } as never, "8h")).toContain("Also shows Storage: links and keys to its files.");
    expect(rememberCovers({ ...db, product: "storage", resource: "photos" }, "1h")).not.toContain("Also shows");
  });
  it("reads chat approvers with the accounts some are linked to", () => {
    expect(parseApprovers("U1=usr_ana, @U2 U1")).toEqual({ approvers: ["U1", "U2"], people: { U1: "usr_ana" } });
    expect(approversText({ approvers: ["U1", "U2"], people: { U1: "usr_ana" } })).toBe("U1=usr_ana, U2");
  });
  it("names whoever is looking as an approval records them", () => {
    expect(deciderName({ kind: "operator", locked: true })).toBe("operator");
    expect(deciderName({ kind: "operator", user: { id: "usr_bob", handle: "bob" }, locked: true })).toBe("usr_bob");
    expect(deciderName(null)).toBeNull();
  });
  it("doesn't remember a gated approval, nor a lend of a whole environment", () => {
    expect(rememberable({ resource: "prj_a", gates: [{ approvals: 2, approved: 1 }] })).toBe(false);
    expect(rememberable({ resource: "prj_a" })).toBe(true);
    // A lend of a whole environment's secrets to another product's route is approved once.
    expect(rememberable({ resource: "prj_a", product: "secrets", scope_path: "/", route: "/v1/apps/services/{id}/environments/{env}/domains/{domain}/configure" })).toBe(false);
    expect(rememberable({ resource: "prj_a", product: "secrets", scope_path: "/dns", route: "/v1/apps/services/{id}/environments/{env}/domains/{domain}/configure" })).toBe(true);
    expect(rememberable({ resource: "prj_a", product: "secrets", scope_path: "/", route: "/v1/secrets/projects/{project}/environments/{env}/values" })).toBe(true);
    // A folder put into production, whose code reads its variables: for a while where they're in a folder of their own.
    const reads = (path: string) => ({ product: "secrets", resources: [{ id: "prj_a" }], environments: ["production"], paths: [path], actions: { reveal: "allow" } }) satisfies Rule;
    const up = { resource: "svc_web", product: "apps", action: "deploy", grant_name: "roll CLI", environment: "production", scope_path: null, route: "/v1/apps/services/{id}/environments/{env}/deploys" } as const;
    expect([rememberable({ ...up, also: reads("/") }), rememberable({ ...up, also: reads("/web") })]).toEqual([false, true]);
    expect(rememberCovers({ ...up, also: reads("/web") }, "8h")).toBe("Covers every deploy on svc_web (production), and what it also needs, by roll CLI, for 8 hours, not only this request.");
    // One naming its key is remembered for that key (8 hours at most at the root).
    expect(rememberable({ resource: "prj_a", product: "secrets", scope_path: "/", scope_key: "CF_TOKEN", route: "/v1/apps/services/{id}/environments/{env}/domains/{domain}/configure" })).toBe(true);
  });
});

describe("one-click installs", () => {
  it("links Cursor and VS Code to the server's URL alone, and nothing else", () => {
    const url = "https://api.roll.example/v1/mcp?tools=search";
    const cursor = installLink("cursor", url)!;
    const config = new URL(cursor.href).searchParams.get("config")!;
    expect(cursor.href.startsWith("cursor://anysphere.cursor-deeplink/mcp/install?name=roll&")).toBe(true);
    expect(JSON.parse(atob(config))).toEqual({ url });
    const vscode = installLink("vscode", url)!;
    expect(JSON.parse(decodeURIComponent(vscode.href.slice("vscode:mcp/install?".length)))).toEqual({ name: "roll", type: "http", url });
    expect(installLink("claude-code", url)).toBeNull();
  });
});

describe("idpFromForm", () => {
  const form = { issuer: "https://acme.okta.com", name: " Okta ", matching: "email" as const, domains: "", jwks: "", admins: false };
  it("needs an https issuer and, matching by email, the domains it vouches for", () => {
    expect(idpFromForm({ ...form, issuer: "http://acme.okta.com" })).toEqual({ problem: "The issuer is an https URL" });
    expect(idpFromForm(form)).toEqual({ problem: "Name the email domains it vouches for" });
    expect(idpFromForm({ ...form, domains: "acme.com, nope" })).toEqual({ problem: "nope isn't a domain" });
    expect(idpFromForm({ ...form, domains: "acme.com", jwks: "{}" })).toMatchObject({ problem: expect.stringContaining("JWKS") });
    expect(idpFromForm({ ...form, domains: "@Acme.com acme.com, acme.co.uk", admins: true })).toEqual({
      idp: { issuer: "https://acme.okta.com", matching: "email", domains: ["acme.com", "acme.co.uk"], admins: true, name: "Okta" },
    });
    expect(idpFromForm({ ...form, matching: "aud_sub" })).toEqual({ idp: { issuer: "https://acme.okta.com", matching: "aud_sub", name: "Okta" } });
    // Tied to an SSO connection: its proven domains, never typed ones.
    expect(idpFromForm({ ...form, domains: "evil.com", sso: "sso_1" })).toEqual({ idp: { issuer: "https://acme.okta.com", matching: "email", name: "Okta", sso: "sso_1" } });
  });
});

describe("an SSO connection for agents too", () => {
  const c = { id: "sso_okta", name: "Okta", issuer: "https://acme.okta.com" };
  it("adds it once, in place of a hand-made one for the same issuer, and takes it away", () => {
    const typed = [{ issuer: "https://acme.okta.com/", domains: ["acme.com"] }, { issuer: "https://other.example", domains: ["x.com"] }];
    const tied = tieForAgents(typed, c);
    expect(tied).toEqual([{ issuer: "https://other.example", domains: ["x.com"] }, { issuer: "https://acme.okta.com", name: "Okta", matching: "email", sso: "sso_okta" }]);
    expect(tieForAgents(tied, c)).toBe(tied);
    expect(untieForAgents(tied, "sso_okta")).toEqual([{ issuer: "https://other.example", domains: ["x.com"] }]);
  });
});

describe("step-up", () => {
  it("reads one roll:step-up id from a scope, nothing else", () => {
    expect(stepUpId("agent roll:step-up:stp_ab12")).toBe("stp_ab12");
    expect(stepUpId("roll:step-up:stp_a roll:step-up:stp_b")).toBeNull();
    expect(stepUpId("roll:step-up:tok_a")).toBeNull();
    expect(stepUpId("roll:add:postgres:admin")).toBeNull();
    expect(stepUpId(undefined)).toBeNull();
  });

  it("calls a rule broad when it's admin, reveal or every resource", () => {
    expect(broadRule({ product: "postgres", resources: [{ id: "pa" }], actions: { delete: "allow" } })).toBe(false);
    expect(broadRule({ product: "postgres", resources: "*", actions: { delete: "allow" } })).toBe(true);
    expect(broadRule({ product: "secrets", resources: [{ id: "p" }], actions: { reveal: "allow" } })).toBe(true);
  });
});

describe("redirectRegistered", () => {
  it("takes a loopback redirect on any port, as roll-access does", () => {
    const uris = ["http://127.0.0.1:43111/cb", "https://app.example.com/cb"];
    expect(redirectRegistered(uris, "http://127.0.0.1:50123/cb")).toBe(true);
    expect(redirectRegistered(uris, "http://127.0.0.1:50123/other")).toBe(false);
    expect(redirectRegistered(uris, "https://app.example.com:8443/cb")).toBe(false);
    expect(redirectRegistered(uris, "http://localhost:43111/cb")).toBe(false);
  });
});

describe("describeAlert", () => {
  it("says each kind of alert in a sentence, linking the token when it's about one", () => {
    expect(describeAlert({ seq: 1, at: 0, kind: "tool_failing", tool: "apps_logs", calls: 40, failed: 20, rate_pct: 50, usual_pct: 2 })).toEqual({
      text: "apps_logs is failing: 20 of 40 calls in 15 minutes were server errors (50%, usually 2%).",
      grant: null,
    });
    expect(describeAlert({ seq: 2, at: 0, kind: "decoy_used", grant: "tok_d", name: "aws creds", route: "/v1/projects", ip: "203.0.113.9" })).toEqual({
      text: 'The decoy "aws creds" was used to call /v1/projects from 203.0.113.9.',
      grant: "tok_d",
    });
    expect(describeAlert({ seq: 3, at: 0, kind: "checkup_finding", grant: "tok_b", name: "ci", why: "it never expires" }).text).toBe('"ci": it never expires.');
    expect(describeAlert({ seq: 4, at: 0, kind: "suspended", grant: "tok_c", name: "nightly", why: "review_missed" })).toEqual({ text: '"nightly" was suspended: its access review was missed.', grant: "tok_c" });
    expect(describeAlert({ seq: 5, at: 0, kind: "unusual", grant: "tok_e", name: "agent", unusual: "action", why: "its first delete on postgres in 30 days", asks: true })).toEqual({
      text: '"agent" did something unusual for it: its first delete on postgres in 30 days, so it asked a person.',
      grant: "tok_e",
    });
  });
});

describe("sponsors", () => {
  it("names who answers for a grant no person owns, and asks for one when nobody does", () => {
    expect(sponsorOf({ sponsor: "usr_sam", user: null, kind: "token" })).toBe("usr_sam answers for it");
    expect(sponsorOf({ sponsor: null, user: null, kind: "oauth" })).toBe("nobody answers for it");
    // A person's own, a workload's and a decoy need none.
    expect(sponsorOf({ user: "usr_ada", kind: "token" })).toBeNull();
    expect(sponsorOf({ kind: "workload" })).toBeNull();
    expect(sponsorOf({ kind: "token", decoy: true })).toBeNull();
    // A suspended token leads the checkup; one without a sponsor trails it.
    const c = (id: string, ...kinds: string[]) => ({ grant: { id }, findings: kinds.map((kind) => ({ kind })) }) as never;
    expect(byConcern([c("a", "no_sponsor"), c("b", "narrower"), c("c", "suspended")]).map((x: { grant: { id: string } }) => x.grant.id)).toEqual(["c", "b", "a"]);
  });
});

/** A new token offers only lifetimes the token policy allows (the API refuses the rest): none past
 *  `max_days`, whose exact length is offered when no preset matches, and no "Never" while they
 *  must expire. */
it("offers a new token only the lifetimes the policy allows", async () => {
  const { expiriesUnder } = await import("./access-api");
  expect(expiriesUnder(null).map((x) => x.label)).toEqual(["7 days", "30 days", "90 days", "1 year", "Never"]);
  expect(expiriesUnder({ max_days: 45 }).map((x) => x.label)).toEqual(["7 days", "30 days", "45 days (the policy's longest)"]);
  expect(expiriesUnder({ max_days: 90 }).map((x) => x.label)).toEqual(["7 days", "30 days", "90 days"]);
  expect(expiriesUnder({ require_expiry: true }).map((x) => x.label)).toEqual(["7 days", "30 days", "90 days", "1 year"]);
});
