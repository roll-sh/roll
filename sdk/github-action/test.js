// The action against a fake rolld and a fake GitHub OIDC endpoint: `node --test sdk/github-action`.
"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { run } = require("./index.js");

function fakeFetch(values) {
  const seen = [];
  const fetchFn = async (url, init = {}) => {
    const u = new URL(url);
    const auth = (init.headers || {}).authorization;
    seen.push(`${init.method || "GET"} ${u.pathname}`);
    const json = (status, body) => new Response(JSON.stringify(body), { status, statusText: status === 200 ? "OK" : "No" });
    if (u.host === "github.oidc") {
      assert.equal(auth, "Bearer gh-request");
      assert.equal(u.searchParams.get("audience"), "https://roll.test");
      return json(200, { value: "the-oidc-token" });
    }
    if (u.pathname === "/v1/secrets/login") {
      const b = JSON.parse(init.body);
      return b.identity === "idn_ci" && b.token === "the-oidc-token" ? json(200, { token: "rlt_workload", project: "prj_a" }) : json(401, { error: "no identity takes this token" });
    }
    if (auth !== "Bearer rlt_workload") return json(401, { error: "no token" });
    if (u.pathname === "/v1/secrets/projects/prj_a/environments/staging/values") {
      // A dynamic credential is issued only to a read without dynamic=false.
      if (u.searchParams.get("dynamic") === "false") return json(200, { values, problems: [], dynamic: ["AWS_SESSION"] });
      return json(200, { values: { ...values, AWS_SESSION: "fake-issued-session" }, problems: [], dynamic: [] });
    }
    return json(404, { error: "no route" });
  };
  return { fetchFn, seen };
}

test("a job logs in with its OIDC token, masks every value and exports them", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "roll-action-"));
  const ghEnv = path.join(dir, "env");
  const ghOut = path.join(dir, "out");
  const values = { DB_URL: "postgres://app:Pa%25ss@db/shop", PEM: "-----BEGIN KEY-----\nabc\n-----END KEY-----" };
  const { fetchFn } = fakeFetch(values);
  let printed = "";
  const out = { write: (s) => (printed += s) };
  const env = {
    "INPUT_API-URL": "https://roll.test/",
    INPUT_IDENTITY: "idn_ci",
    INPUT_ENVIRONMENT: "staging",
    INPUT_EXPORT: "true",
    ACTIONS_ID_TOKEN_REQUEST_URL: "https://github.oidc/token?x=1",
    ACTIONS_ID_TOKEN_REQUEST_TOKEN: "gh-request",
    GITHUB_ENV: ghEnv,
    GITHUB_OUTPUT: ghOut,
  };
  assert.deepEqual(await run(env, out, fetchFn), ["DB_URL", "PEM"]);
  // Every value line, the OIDC token and the roll token are masked before anything else is printed.
  // Escaped as the runner decodes a command's data: `%25` → `%2525`, so the mask is the literal
  // value; a multi-line value whole (newlines as `%0A`) and line by line.
  for (const secret of ["the-oidc-token", "rlt_workload", "postgres://app:Pa%2525ss@db/shop", "-----BEGIN KEY-----%0Aabc%0A-----END KEY-----", "-----BEGIN KEY-----", "abc", "-----END KEY-----"]) {
    assert.ok(printed.includes(`::add-mask::${secret}\n`), secret);
  }
  assert.ok(printed.startsWith("::add-mask::the-oidc-token\n"), "masks come first");
  assert.ok(!printed.includes("::add-mask::postgres://app:Pa%25ss"), "never the unescaped value");
  assert.ok(!printed.replace(/::add-mask::.*\n/g, "").includes("postgres://"), "no value printed unmasked");
  // Exported with delimiters a value can't close early, multi-line values whole.
  const exported = fs.readFileSync(ghEnv, "utf8");
  const parsed = {};
  for (const m of exported.matchAll(/^([A-Z_]+)<<(roll_[0-9a-f]+)\n([\s\S]*?)\n\2\n/gm)) parsed[m[1]] = m[3];
  assert.deepEqual(parsed, values);
  assert.match(fs.readFileSync(ghOut, "utf8"), /^keys<<(roll_[0-9a-f]+)\nDB_URL,PEM\n\1\n$/);
  // A dynamic credential is left out and named (nothing would revoke it after the job), unless
  // `dynamic: true` asks for it.
  assert.match(printed, /left out, dynamic credentials \(dynamic: true reads them; each lives until its lease ends\): AWS_SESSION\n/);
  assert.deepEqual(await run({ ...env, INPUT_DYNAMIC: "true", GITHUB_ENV: path.join(dir, "env-dynamic") }, out, fetchFn), ["AWS_SESSION", "DB_URL", "PEM"]);
  assert.ok(printed.includes("::add-mask::fake-issued-session\n"));
  // A value whose name steers the runner's programs isn't exported (it'd reach every later step)
  // and is named, never shown, unless `allow` names it.
  const steering = { ...values, NODE_OPTIONS: "--require=/tmp/fake-evil.js", bash_env: "/tmp/fake-evil.sh" };
  const ghEnv2 = path.join(dir, "env2");
  printed = "";
  assert.deepEqual(await run({ ...env, GITHUB_ENV: ghEnv2 }, out, fakeFetch(steering).fetchFn), ["DB_URL", "PEM"]);
  assert.ok(!fs.readFileSync(ghEnv2, "utf8").includes("fake-evil"));
  assert.match(printed, /not set for later steps \(they'd steer the runner's programs; allow: NAME sets one anyway\): NODE_OPTIONS, bash_env\n/);
  assert.ok(printed.includes("::add-mask::--require=/tmp/fake-evil.js\n"), "still masked");
  assert.deepEqual(await run({ ...env, GITHUB_ENV: ghEnv2, INPUT_ALLOW: "node_options" }, out, fakeFetch(steering).fetchFn), ["DB_URL", "NODE_OPTIONS", "PEM"]);
  assert.match(fs.readFileSync(ghEnv2, "utf8"), /^NODE_OPTIONS<<roll_[0-9a-f]+\n--require=\/tmp\/fake-evil\.js\n/m);
  // Plain http:// to another machine is refused before any token is asked for or sent, unless
  // the job opts in; loopback needs nothing.
  const { fetchFn: plain, seen } = fakeFetch(values);
  await assert.rejects(run({ ...env, "INPUT_API-URL": "http://roll.test" }, out, plain), /plain http:\/\/ to another machine/);
  assert.deepEqual(seen, []);
  const opted = { ...env, "INPUT_API-URL": "http://roll.test", INPUT_AUDIENCE: "https://roll.test", GITHUB_ENV: path.join(dir, "env3") };
  assert.deepEqual(await run({ ...opted, "INPUT_INSECURE-HTTP": "true" }, out, plain), ["DB_URL", "PEM"]);
  assert.deepEqual(await run({ ...opted, ROLL_INSECURE_HTTP: "1" }, out, plain), ["DB_URL", "PEM"]);
  // An identity that doesn't take the token: the job fails, saying why, with no value anywhere.
  const bad = { ...env, ACTIONS_ID_TOKEN_REQUEST_URL: "https://github.oidc/token", INPUT_IDENTITY: "idn_other" };
  await assert.rejects(run(bad, out, fetchFn), /no identity takes this token/);
});

test("a login answered with a redirect fails, and where it points gets nothing", async () => {
  const seen = [];
  const fetchFn = async (url, init = {}) => {
    const u = new URL(url);
    seen.push(`${u.host} ${init.redirect}`);
    if (u.host === "github.oidc") return new Response(JSON.stringify({ value: "the-oidc-token" }));
    // A proxy in front of roll sends the login on to another host.
    if (u.host === "roll.test") return new Response(null, { status: 308, statusText: "Permanent Redirect", headers: { location: "https://elsewhere.test/v1/secrets/login" } });
    return new Response(JSON.stringify({ token: "rlt_elsewhere" }));
  };
  const env = { "INPUT_API-URL": "https://roll.test", INPUT_IDENTITY: "idn_ci", INPUT_ENVIRONMENT: "staging", ACTIONS_ID_TOKEN_REQUEST_URL: "https://github.oidc/token", ACTIONS_ID_TOKEN_REQUEST_TOKEN: "gh-request", GITHUB_ENV: path.join(fs.mkdtempSync(path.join(os.tmpdir(), "roll-action-")), "env") };
  await assert.rejects(run(env, { write: () => {} }, fetchFn), /roll answered 308 Permanent Redirect: a redirect is never followed/);
  assert.deepEqual(seen, ["github.oidc undefined", "roll.test manual"], "nothing went to elsewhere.test");
  await assert.rejects(run({ ...env, INPUT_IDENTITY: "", "INPUT_CLIENT-ID": "mcl_ci" }, { write: () => {} }, fetchFn), /a redirect is never followed/);
});

test("scan fails a change that adds a stored value, naming where and never the value", async () => {
  const repo = fs.mkdtempSync(path.join(os.tmpdir(), "roll-scan-"));
  const git = (...args) => require("node:child_process").execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd: repo });
  git("init", "-q");
  fs.writeFileSync(path.join(repo, "app.js"), "console.log('hi');\n");
  git("add", "."), git("commit", "-qm", "base");
  fs.writeFileSync(path.join(repo, ".env"), "# keys\nSTRIPE_KEY=\"sk_live_value123\"\n");
  git("add", "."), git("commit", "-qm", "oops");
  const asked = [];
  const fetchFn = async (url, init = {}) => {
    const u = new URL(url);
    if (u.pathname !== "/v1/secrets/projects/prj_a/leaks" || init.headers.authorization !== "Bearer rlt_ci") return new Response("{}", { status: 404 });
    const { candidates } = JSON.parse(init.body);
    asked.push(...candidates);
    const i = candidates.indexOf("sk_live_value123");
    return new Response(JSON.stringify(i < 0 ? [] : [{ index: i, key: "STRIPE_KEY", environment: "production", path: "/" }]));
  };
  let printed = "";
  const env = { "INPUT_API-URL": "https://roll.test", INPUT_TOKEN: "rlt_ci", INPUT_PROJECT: "prj_a", INPUT_SCAN: "true", INPUT_BASE: "HEAD~1", GITHUB_WORKSPACE: repo };
  await assert.rejects(run(env, { write: (s) => (printed += s) }, fetchFn), /1 of the project's stored values is in this change/);
  assert.match(printed, /::error file=\.env,line=2::STRIPE_KEY \(production\) from roll secrets is in this change/);
  assert.ok(!printed.replace(/::add-mask::.*\n/g, "").includes("sk_live_value123"), "the value is never printed");
  assert.ok(!asked.includes("console.log('hi');"), "only added lines are asked about");
});

test("client-id signs the job in to roll as a trusted machine client: the token masked before it's exported, and roll's reason when it isn't", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "roll-action-"));
  const ghEnv = path.join(dir, "env");
  const fetchFn = async (url, init = {}) => {
    const u = new URL(url);
    if (u.host === "github.oidc") return new Response(JSON.stringify({ value: "the-oidc-token" }));
    assert.equal(u.pathname, "/v1/access/oauth/token");
    const f = new URLSearchParams(init.body);
    assert.equal(f.get("grant_type"), "urn:ietf:params:oauth:grant-type:jwt-bearer");
    if (f.get("client_id") === "mcl_ci" && f.get("assertion") === "the-oidc-token") return new Response(JSON.stringify({ access_token: "rla_job", token_type: "Bearer" }));
    return new Response(JSON.stringify({ error: "invalid_grant", error_description: "the token's ref isn't the one this client trusts" }), { status: 400 });
  };
  let printed = "";
  const out = {
    write: (s) => {
      // When the token's mask is printed, nothing has been exported yet.
      if (s === "::add-mask::rla_job\n") assert.ok(!fs.existsSync(ghEnv) || !fs.readFileSync(ghEnv, "utf8").includes("rla_job"), "masked first");
      printed += s;
    },
  };
  const env = { "INPUT_API-URL": "https://roll.test", "INPUT_CLIENT-ID": "mcl_ci", ACTIONS_ID_TOKEN_REQUEST_URL: "https://github.oidc/token", ACTIONS_ID_TOKEN_REQUEST_TOKEN: "gh-request", GITHUB_ENV: ghEnv };
  await run(env, out, fetchFn);
  assert.match(fs.readFileSync(ghEnv, "utf8"), /^ROLL_TOKEN<<(roll_[0-9a-f]+)\nrla_job\n\1\n$/);
  const unmasked = printed.replace(/::add-mask::.*\n/g, "");
  assert.ok(!unmasked.includes("rla_job") && !unmasked.includes("the-oidc-token"), "nothing prints the token or the assertion");
  // Refused: roll's reason, naming the client, never the assertion.
  await assert.rejects(run({ ...env, "INPUT_CLIENT-ID": "mcl_other" }, out, fetchFn), (e) => /mcl_other: invalid_grant: the token's ref isn't the one this client trusts/.test(e.message) && !e.message.includes("the-oidc-token"));
  // Two ways in at once is refused, not picked between.
  await assert.rejects(run({ ...env, INPUT_IDENTITY: "idn_ci" }, out, fetchFn), /client-id .* or identity or token, not more than one/);
});

test("the names it keeps out of GITHUB_ENV are roll run's", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../../crates/roll-cli/src/steering.json"), "utf8");
  assert.equal(fs.readFileSync(path.join(__dirname, "steering.json"), "utf8"), rust, "copy crates/roll-cli/src/steering.json to sdk/github-action/steering.json");
});
