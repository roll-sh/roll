// The roll secrets GitHub Action (docs/secrets.md, "GitHub Actions"): an environment's values in
// the job, each masked before anything else sees it, through a workload identity's login with the
// job's own OIDC token (no stored token) or a roll token. With `client-id` it signs the job in to
// roll as a trusted machine client (docs/permissions.md, "Machine clients"), for any product, and
// exports that token as ROLL_TOKEN. No dependencies: Node's own fetch.
"use strict";

const childProcess = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");

const KEY = /^[A-Za-z_][A-Za-z0-9_]*$/;

// Names that steer the runner's own programs (a loader, a shell, a runtime's or a tool's flags):
// roll's list (crates/roll-cli/src/steering.json; test.js keeps this copy equal). In GITHUB_ENV
// one reaches every later step of the job, so a folder's writer (often narrower than the job:
// a key-scoped rule, an agent's token) could run code with everything the job holds. GitHub's
// runner refuses NODE_OPTIONS from GITHUB_ENV for the same reason
// (https://github.blog/changelog/2023-10-05-github-actions-node_options-is-now-restricted-from-github_env/).
const STEERING = require("./steering.json");

/**
 * Whether `name` steers the runner's programs (any case), as roll's `steers_here`, or is the
 * runner's own (`action_prefixes`: ACTIONS_* holds the job's OIDC request, INPUT_* later actions'
 * inputs, RUNNER_* the runner's settings), which only the Action leaves out.
 */
function steersHere(name) {
  const n = name.toUpperCase();
  if (STEERING.action_prefixes.some((p) => n.startsWith(p))) return true;
  if (STEERING.inert.includes(n)) return false;
  return STEERING.names.includes(n) || STEERING.prefixes.some((p) => n.startsWith(p)) || STEERING.suffixes.some((s) => n.endsWith(s));
}

/**
 * A workflow command's data as the runner reads it back: it decodes `%25`, `%0D` and `%0A` before
 * using the data (actions/runner's `ActionCommand`), so an unescaped `%25` in a value would mask a
 * different string. As @actions/core's `escapeData`.
 */
const escapeData = (s) => String(s).replace(/%/g, "%25").replace(/\r/g, "%0D").replace(/\n/g, "%0A");
/** A workflow command's property (`file=…`): `escapeData` plus `:` and `,`, as @actions/core's `escapeProperty`. */
const escapeProperty = (s) => escapeData(s).replace(/:/g, "%3A").replace(/,/g, "%2C");
/** `::add-mask::` for `secret`, escaped so the runner masks exactly it. */
const mask = (out, secret) => out.write(`::add-mask::${escapeData(secret)}\n`);

/**
 * Whether `api` is plain http:// to anything but loopback (`localhost`, `127.0.0.0/8`, `::1`),
 * where the job's OIDC token and roll token would cross the network in the clear: as every roll
 * client's check.
 */
function plainHttpElsewhere(api) {
  let u;
  try {
    u = new URL(api);
  } catch {
    return false;
  }
  if (u.protocol !== "http:") return false;
  const host = u.hostname.replace(/^\[|\]$/g, "").toLowerCase();
  return !(host === "localhost" || host === "::1" || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host));
}

/**
 * `fetchFn` to roll, never following a redirect (as every roll client): a followed 307 or 308 sends
 * the body again wherever it points (the job's OIDC token, any host). A 3xx, or a browser-style
 * opaque redirect, fails naming the status and nothing of the body.
 */
async function toRoll(fetchFn, url, init) {
  const res = await fetchFn(url, { ...init, redirect: "manual" });
  if (res.type !== "opaqueredirect" && !(res.status >= 300 && res.status < 400)) return res;
  await res.body?.cancel().catch(() => {});
  const status = res.type === "opaqueredirect" ? "a redirect" : `${res.status} ${res.statusText}`.trim();
  throw new Error(`roll answered ${status}: a redirect is never followed (the job's token would go with it), so set api-url to where it points`);
}

/** Fails with roll's message (never a value). */
async function call(fetchFn, api, method, path, token, body) {
  const res = await toRoll(fetchFn, api + path, {
    method,
    headers: { ...(token ? { authorization: `Bearer ${token}` } : {}), ...(body ? { "content-type": "application/json" } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  if (!res.ok) {
    let msg = `${res.status} ${res.statusText}`.trim();
    try {
      msg = JSON.parse(text).error || msg;
    } catch {
      // not JSON: the status says it
    }
    throw new Error(`${method} ${path}: ${msg}`);
  }
  return text ? JSON.parse(text) : null;
}

/** The job's own OIDC token for `audience` (needs `permissions: id-token: write`). */
async function oidcToken(fetchFn, env, audience) {
  const url = env.ACTIONS_ID_TOKEN_REQUEST_URL;
  const bearer = env.ACTIONS_ID_TOKEN_REQUEST_TOKEN;
  if (!url || !bearer) throw new Error("no OIDC token: give the job `permissions: id-token: write`, or pass `token`");
  const res = await fetchFn(`${url}${url.includes("?") ? "&" : "?"}audience=${encodeURIComponent(audience)}`, { headers: { authorization: `Bearer ${bearer}` } });
  if (!res.ok) throw new Error(`GitHub Actions answered ${res.status} for its OIDC token`);
  const value = (await res.json()).value;
  if (!value) throw new Error("GitHub Actions' OIDC answer has no value");
  return value;
}

/**
 * The job signed in as trusted machine client `clientId` with its OIDC token (RFC 7523's
 * `jwt-bearer` grant): roll's access token. Fails with roll's `error_description` (which claim
 * didn't match), never the token or the assertion.
 */
async function signIn(fetchFn, api, clientId, oidc) {
  const body = new URLSearchParams({ grant_type: "urn:ietf:params:oauth:grant-type:jwt-bearer", client_id: clientId, assertion: oidc });
  const res = await toRoll(fetchFn, `${api}/v1/access/oauth/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" }, body: body.toString() });
  let answer = {};
  try {
    answer = JSON.parse(await res.text());
  } catch {
    // not JSON: the status says it
  }
  if (!res.ok || !answer.access_token) {
    const why = [answer.error, answer.error_description].filter(Boolean).join(": ") || `${res.status} ${res.statusText}`.trim();
    throw new Error(`roll didn't sign the job in as ${clientId}: ${why}`);
  }
  return answer.access_token;
}

/**
 * A line's candidates, as roll code's scan and `roll secrets scan` take them: runs of
 * `[A-Za-z0-9_\-+/=.:@~]`, the whole trimmed line, and the right-hand side of `KEY=VALUE` or
 * `key: value` (unquoted). The server never matches anything under 8 characters.
 */
function candidatesOf(line) {
  const out = new Set();
  const add = (s) => {
    const n = [...s].length;
    if (n >= 8 && n <= 4096) out.add(s);
  };
  for (const run of line.split(/[^A-Za-z0-9_\-+/=.:@~]/)) add(run);
  const trimmed = line.trim();
  add(trimmed);
  const i = trimmed.search(/[=:]/);
  if (i >= 0) {
    const rhs = trimmed.slice(i + 1).trim().replace(/[,;]+$/, "").trim();
    const q = rhs.match(/^(["'`])(.*)\1$/s);
    add(q ? q[2] : rhs);
  }
  return out;
}

/** The lines `git diff base...HEAD` adds: `{file, line, text}`. */
function addedLines(cwd, base) {
  const diff = childProcess.execFileSync("git", ["diff", "--unified=0", "--no-color", "--no-ext-diff", `${base}...HEAD`], { cwd, maxBuffer: 256 << 20, encoding: "utf8" });
  const out = [];
  let file = null;
  let line = 0;
  for (const l of diff.split("\n")) {
    if (l.startsWith("+++ ")) file = l === "+++ /dev/null" ? null : l.slice(4).replace(/^b\//, "");
    else if (l.startsWith("@@")) line = Number((l.match(/\+(\d+)/) || [0, 0])[1]);
    else if (l.startsWith("+") && file) out.push({ file, line: line++, text: l.slice(1) });
  }
  return out;
}

/**
 * `scan`: fails when a line this change adds holds one of the project's stored values, naming the
 * key, environment, file and line (never the value). Only fingerprints cross: `POST …/leaks`
 * answers which candidates are values the token may reveal.
 */
async function scan(fetchFn, api, token, project, env, out) {
  const cwd = env.GITHUB_WORKSPACE || process.cwd();
  const base = (env.INPUT_BASE || "").trim() || (env.GITHUB_BASE_REF ? `origin/${env.GITHUB_BASE_REF}` : "HEAD~1");
  const where = new Map(); // candidate → first {file, line}
  for (const a of addedLines(cwd, base)) {
    for (const c of candidatesOf(a.text)) if (!where.has(c)) where.set(c, a);
  }
  const all = [...where.keys()];
  const found = [];
  for (let i = 0; i < all.length; i += 20000) {
    const chunk = all.slice(i, i + 20000);
    const matches = await call(fetchFn, api, "POST", `/v1/secrets/projects/${encodeURIComponent(project)}/leaks`, token, { candidates: chunk });
    for (const m of matches) found.push({ ...m, at: where.get(chunk[m.index]) });
  }
  for (const f of found) {
    const what = `${f.key} (${f.environment}${f.path === "/" ? "" : `:${f.path}`}) from roll secrets is in this change: remove it and rotate it`;
    out.write(`::error file=${escapeProperty(f.at.file)},line=${f.at.line}::${escapeData(what)}\n`);
  }
  if (env.GITHUB_OUTPUT) fs.appendFileSync(env.GITHUB_OUTPUT, `leaks=${found.length}\n`);
  out.write(`roll secrets: ${all.length} candidates from ${base}...HEAD, ${found.length} stored value${found.length === 1 ? "" : "s"}\n`);
  if (found.length) throw new Error(`${found.length} of the project's stored values ${found.length === 1 ? "is" : "are"} in this change`);
  return [];
}

/** A heredoc delimiter that isn't in `value`, for GITHUB_ENV and GITHUB_OUTPUT. */
function delimiter(value) {
  for (;;) {
    const d = `roll_${crypto.randomBytes(16).toString("hex")}`;
    if (!value.includes(d)) return d;
  }
}

/**
 * The action, given its environment (`INPUT_*`, `GITHUB_*`, the OIDC request variables), where
 * workflow commands go (stdout) and fetch. Returns the keys it exported.
 */
async function run(env, out, fetchFn = fetch) {
  const input = (name) => (env[`INPUT_${name.replace(/ /g, "_").toUpperCase()}`] || "").trim();
  const api = input("api-url").replace(/\/+$/, "");
  const environment = input("environment");
  const scanning = input("scan") === "true";
  const clientId = input("client-id");
  if (!api || (!environment && !scanning && !clientId)) throw new Error("api-url, and environment unless scanning or signing in with client-id, are required");
  const insecure = input("insecure-http") === "true" || ["1", "true", "yes"].includes((env.ROLL_INSECURE_HTTP || "").toLowerCase());
  if (!insecure && plainHttpElsewhere(api)) {
    throw new Error(`${api} is plain http:// to another machine: the job's tokens would cross the network in the clear. Use https://, or set insecure-http: true (ROLL_INSECURE_HTTP=1) on a network you trust`);
  }
  let token = input("token");
  let project = input("project");
  if (clientId) {
    // Two ways to the same end: say which, never pick one silently.
    if (input("identity") || token) throw new Error("pass client-id (a trusted machine client) or identity or token, not more than one");
    const oidc = await oidcToken(fetchFn, env, input("audience") || api);
    mask(out, oidc);
    token = await signIn(fetchFn, api, clientId, oidc);
    // Masked before it's written anywhere or printed.
    mask(out, token);
    if (!environment && !scanning) {
      if (!env.GITHUB_ENV) throw new Error("GITHUB_ENV isn't set");
      const d = delimiter(token);
      fs.appendFileSync(env.GITHUB_ENV, `ROLL_TOKEN<<${d}\n${token}\n${d}\n`);
      out.write(`roll: signed in as ${clientId}; later steps have ROLL_TOKEN\n`);
      return [];
    }
  } else if (token) {
    mask(out, token);
  } else {
    const identity = input("identity");
    if (!identity) throw new Error("pass identity (a workload identity, idn_…) or token");
    const oidc = await oidcToken(fetchFn, env, input("audience") || api);
    mask(out, oidc);
    const login = await call(fetchFn, api, "POST", "/v1/secrets/login", "", { identity, token: oidc });
    token = login.token;
    mask(out, token);
    project ||= login.project;
  }
  if (!project) project = (await call(fetchFn, api, "GET", "/v1/secrets/whoami", token)).project;
  if (!project) throw new Error("which project? pass project");
  if (scanning) return scan(fetchFn, api, token, project, env, out);
  const path = input("path") || "/";
  // No dynamic credential unless asked for: each read issues one, and nothing revokes it when the
  // job ends (it lives until its lease's TTL), as Ansible and the CSI provider read.
  const dynamic = input("dynamic") === "true";
  const v = await call(fetchFn, api, "GET", `/v1/secrets/projects/${encodeURIComponent(project)}/environments/${encodeURIComponent(environment)}/values?path=${encodeURIComponent(path)}${dynamic ? "" : "&dynamic=false"}`, token);
  if (v.problems && v.problems.length) {
    throw new Error(`${environment} doesn't resolve: ${v.problems.map((p) => `${p.key}: ${p.problem}`).join("; ")}`);
  }
  if (!dynamic && v.dynamic && v.dynamic.length) {
    out.write(`roll secrets: left out, dynamic credentials (dynamic: true reads them; each lives until its lease ends): ${[...v.dynamic].sort().join(", ")}\n`);
  }
  const keys = Object.keys(v.values).sort();
  // Masked first, every value whole and each of its lines: nothing below may print one unmasked.
  for (const k of keys) {
    const value = String(v.values[k]);
    if (value.trim()) mask(out, value);
    const lines = value.split(/\r\n|\r|\n/);
    if (lines.length > 1) for (const line of lines) if (line.trim()) mask(out, line);
  }
  const toEnv = input("export") !== "false";
  // Into GITHUB_ENV, a name that steers the runner's programs only when `allow` names it (any
  // case); each left out is named, never its value. A step's outputs steer nothing.
  const allow = input("allow").split(/[\s,]+/).filter(Boolean).map((a) => a.toUpperCase());
  const leftOut = toEnv ? keys.filter((k) => steersHere(k) && !allow.includes(k.toUpperCase())) : [];
  const allowed = toEnv ? keys.filter((k) => steersHere(k) && allow.includes(k.toUpperCase())) : [];
  if (leftOut.length) out.write(`roll secrets: not set for later steps (they'd steer the runner's programs; allow: NAME sets one anyway): ${leftOut.join(", ")}\n`);
  if (allowed.length) out.write(`roll secrets: set though they steer the runner's programs (allow): ${allowed.join(", ")}\n`);
  const exported = keys.filter((k) => !leftOut.includes(k));
  const lines = [];
  for (const k of exported) {
    if (!KEY.test(k)) throw new Error(`${k} isn't a name a process environment can hold`);
    const value = String(v.values[k]);
    const d = delimiter(value);
    lines.push(`${k}<<${d}\n${value}\n${d}\n`);
  }
  const exportTo = toEnv ? env.GITHUB_ENV : env.GITHUB_OUTPUT;
  if (!exportTo) throw new Error(toEnv ? "GITHUB_ENV isn't set" : "GITHUB_OUTPUT isn't set");
  fs.appendFileSync(exportTo, lines.join(""), { mode: 0o600 });
  if (env.GITHUB_OUTPUT) {
    const names = exported.join(",");
    const d = delimiter(names);
    fs.appendFileSync(env.GITHUB_OUTPUT, `keys<<${d}\n${names}\n${d}\n`);
  }
  out.write(`roll secrets: ${exported.length} key${exported.length === 1 ? "" : "s"} from ${environment}${path === "/" ? "" : `:${path}`}\n`);
  return exported;
}

module.exports = { run, candidatesOf };

if (require.main === module) {
  run(process.env, process.stdout).catch((e) => {
    process.stdout.write(`::error::${escapeData(e.message || e)}\n`);
    process.exitCode = 1;
  });
}
