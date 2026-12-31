// Whose account the marketing pictures show (see shots.mjs): Ada, signed in, in the org Acme with
// three teammates and three bots, and what Acme's things did and cost this month. fixtures.mjs has
// the things themselves. Shapes follow apps/dashboard/src/lib/{accounts,orgs,billing,workspace,bots,numbers}-api.ts.

import { publicBot } from "../../src/test/bots.ts";

/** The moment every picture is taken at, in the browser too: nothing ticks, and the same run draws the same picture. */
export const NOW = Date.UTC(2026, 11, 17, 14, 20) / 1000;
export const HOUR = 3600;
export const DAY = 86400;
export const ago = (s) => NOW - s;
/** roll apps, secrets and accounts count in unix ms. */
export const msAgo = (s) => (NOW - s) * 1000;

export const ORG = "org_acme";
export const ME = "usr_ada";

export const session = {
  status: "signed_in",
  csrf: "demo",
  user: { id: ME, handle: "ada", name: "Ada", email: "ada@acme.com", admin: false, disabled: false, identities: [], totp: true, created_at: ago(120 * DAY) },
  session: { id: "ses_1", created_at: ago(3 * HOUR), seen_at: NOW, expires_at: NOW + 30 * DAY, current: true, user_agent: "" },
};

export const org = {
  id: ORG, name: "acme", display_name: "Acme", kind: "org", code_owner: "own_acme", base_repo_permission: "write", base_project_role: "developer",
  member_machines: true, created_by: ME, created_at: ago(120 * DAY), role: "owner", members: 4,
};

const people = [["ada", "owner"], ["maya", "admin"], ["iris", "developer"], ["leo", "developer"]];
const members = (project) => people.map(([handle, role]) => ({
  project, user: `usr_${handle}`, handle, email: `${handle}@acme.com`, role, environments: null, added_by: ME, added_at: ago(90 * DAY),
}));

const EVERY = ["read", "write", "deploy", "reveal", "admin", "delete"];
const can = (keys) => ({
  project: { can: EVERY, ask: [], arrange: true, create: ["postgres", "redis", "stream", "bucket", "nosql", "search", "queue", "tasks", "repo", "service"] },
  resources: Object.fromEntries([...keys, "secrets"].map((k) => [k, { can: EVERY, ask: [], protected: null, members: true }])),
  until: null,
  next: null,
});

// ── the bots ──

const products = ["apps", "storage", "postgres", "redis", "secrets"];
/** Acme's bots, the first as it's doing something (`working`, with `chat` its chat's summary) or not. */
export const bots = (working = false, chat = null) => [
  ["Nova", "screen", "blue", "Builds and deploys apps"],
  ["Pip", "sprout", "teal", "Looks after the database"],
  ["Kit", "lynx", "violet", "Tests the storefront"],
].map(([name, face, color, role], i) => {
  const handle = name.toLowerCase();
  const busy = working && !i;
  return {
    ...publicBot({
      id: `bot_${handle}`, handle, owner: "acme", display_name: name, role,
      avatar: { kind: "generated", seed: `shape_${face}_dot`, color },
      display: busy ? "working" : "done", home: { kind: "sandbox", size: "standard", id: "sbx_" + handle, label: "Standard sandbox" },
    }),
    state: "active", visibility: "members", estop: false, credential: "inherit", teammates: "ask_owner",
    access_mode: "full", allow: [], updated_at: NOW - i * 120, home_online: true,
    waiting: null, reports_to: null, team: [], budget: { monthly_usd: null, session_usd: null, turn_minutes: 60 },
    platform: { enabled: true, products: null, projects: null, available: products, reaches: products },
    busy: busy ? 1 : 0, chat: i ? null : chat,
  };
});

// ── what it cost and what it did ──

const hash = (s) => [...s].reduce((h, c) => (Math.imul(h, 31) + c.charCodeAt(0)) >>> 0, 7);
/** 0 to 1, the same each time for the same `n` of `seed`. */
const noise = (seed, n) => {
  const x = Math.sin(hash(seed) * 0.001 + n * 12.9898) * 43758.5453;
  return x - Math.floor(x);
};
/** How busy the shop is at a moment, 0 to 1: quiet at night, a swell over lunch, busiest in the evening (Berlin), slower at weekends. */
export function busyAt(t) {
  const at = new Date((t + HOUR) * 1000);
  const h = at.getUTCHours() + at.getUTCMinutes() / 60;
  const bump = (mid, wide, high) => high * Math.exp(-((((h - mid + 36) % 24) - 12) ** 2) / (2 * wide * wide));
  const day = 0.06 + bump(12.5, 2.6, 0.52) + bump(20, 2.4, 0.86);
  return Math.min(1, day) * ([0, 6].includes(at.getUTCDay()) ? 0.7 : 1);
}

const DAYS_IN = new Date(NOW * 1000).getUTCDate();
const MONTH = new Date(NOW * 1000).toISOString().slice(0, 7);
const today = Math.floor(NOW / DAY);
/** What each thing costs on a usual day, in dollars, by product, and what makes it up. */
const COSTS = {
  svc_web: ["apps", 0.19, { compute: 0.74, out: 0.12, builds: 0.09, stored: 0.05 }],
  svc_api: ["apps", 0.27, { compute: 0.82, out: 0.08, builds: 0.06, stored: 0.04 }],
  proj_main: ["postgres", 0.31, { compute: 0.86, stored: 0.14 }],
  rdb_cache: ["redis", 0.06, { compute: 0.55, memory: 0.3, stored: 0.15 }],
  st_orders: ["streams", 0.16, { stored: 0.4, requests: 0.35, transfer: 0.25 }],
  assets: ["storage", 0.05, { stored: 0.55, out: 0.25, requests: 0.2 }],
  sc_catalog: ["search", 0.09, { memory: 0.5, requests: 0.2, stored: 0.3 }],
};
const dayUsd = (ref, back) => {
  const at = new Date((NOW - back * DAY) * 1000).getUTCDay();
  const part = back ? 1 : (NOW % DAY) / DAY;
  return +(COSTS[ref][1] * ([0, 6].includes(at) ? 0.62 : 1) * (0.82 + 0.36 * noise(ref, today - back)) * part).toFixed(4);
};
const isoDay = (back) => new Date((NOW - back * DAY) * 1000).toISOString().slice(0, 10);
const sum = (all) => +all.reduce((a, b) => a + b, 0).toFixed(4);

/** `GET …/spend`: the month so far of one thing, a day at a time. */
export function spendOf(ref) {
  const days = Array.from({ length: DAYS_IN }, (_, i) => DAYS_IN - 1 - i).map((back) => ({ day: isoDay(back), usd: dayUsd(ref, back) }));
  const total_usd = sum(days.map((d) => d.usd));
  const part = (share, all = total_usd) => +(all * share).toFixed(4);
  const parts = Object.entries(COSTS[ref][2]).map(([key, share]) => ({ key, usd: part(share) }));
  const bill = { month: MONTH, metered: true, total_usd, projected_usd: +((total_usd / (DAYS_IN - 1 + (NOW % DAY) / DAY)) * 31).toFixed(2), days, parts };
  if (COSTS[ref][0] === "apps") return { ...bill, environments: [{ name: "production", ...bill }] };
  if (COSTS[ref][0] === "postgres") return { ...bill, branches: [["br_main", "main", 0.86], ["br_pr1240", "pr-1240", 0.09], ["br_dev", "dev", 0.05]].map(([branch_id, name, share]) => ({ ...bill, branch_id, name, total_usd: part(share), projected_usd: part(share, bill.projected_usd), days: days.map((d) => ({ ...d, usd: part(share, d.usd) })), parts: parts.map((p) => ({ ...p, usd: part(share, p.usd) })) })) };
  return bill;
}

/** `GET /v1/workspace/spend`: 31 days of everything. */
const spend = (project) => ({
  start: today - 30,
  unread: [],
  rows: Object.entries(COSTS).map(([ref, [product]]) => ({ account: ORG, project, product, ref, usd: Array.from({ length: 31 }, (_, i) => dayUsd(ref, 30 - i)) })),
});

const usd = (n) => n.toFixed(9);
function billing(account) {
  const used = account === ORG ? sum(Object.keys(COSTS).map((ref) => spendOf(ref).total_usd)) : 0;
  return {
    account, kind: account === ORG ? "org" : "person", plan: "pro", plan_name: "Pro", price_usd: usd(20), included_usd: usd(20), asleep_free_gb: 50, period: MONTH,
    usage_usd: usd(used), included_applied_usd: usd(used), overage_usd: usd(0), cap_usd: usd(40), cap_default: true, capped: false, subscribed: true, past_due_since: null,
    on_free_limits: false, big_vms: false, custom: false, internal: null, internal_mark: null, ci: { free_minutes: 3000, vcpus: null, used_minutes: 412 },
  };
}

const STEPS = { "1h": 60, "6h": 300, "24h": 900, "7d": 7200, "30d": 28800 };
const SPAN = { "1h": HOUR, "6h": 6 * HOUR, "24h": DAY, "7d": 7 * DAY, "30d": 30 * DAY };
const MB = 1024 * 1024;
/**
 * What each thing measures, at its busiest, as a function of how busy the shop is (`b`) and a little
 * noise (`n`). A name that ends as a rate is a value a second. `sleeps`: below this it's asleep.
 */
const MEASURES = {
  svc_web: (b, n) => ({ requests: 46 * b * n, errors: 0.03 * b * n, latency_p50_ms: 28 + 16 * b * n, latency_p95_ms: 84 + 70 * b * n, latency_p99_ms: 170 + 120 * b * n, instances: b > 0.6 ? 3 : b > 0.25 ? 2 : 1, instances_max: b > 0.6 ? 3 : b > 0.25 ? 2 : 1, cpu_cores: 0.06 + 0.26 * b * n, cpu_limit_cores: 0.5, memory_bytes: (236 + 120 * b * n) * MB, memory_limit_bytes: 512 * MB }),
  svc_api: (b, n) => ({ requests: 118 * b * n, errors: 0.05 * b * n, latency_p50_ms: 9 + 6 * b * n, latency_p95_ms: 31 + 24 * b * n, latency_p99_ms: 60 + 50 * b * n, instances: b > 0.5 ? 2 : 1, instances_max: b > 0.5 ? 2 : 1, cpu_cores: 0.08 + 0.5 * b * n, cpu_limit_cores: 1, memory_bytes: (380 + 210 * b * n) * MB, memory_limit_bytes: 1024 * MB }),
  proj_main: (b, n) => ({ cu: b > 0.7 ? 1 : b > 0.3 ? 0.5 : 0.25, queries: 240 * b * n, errors: 0, latency_p50_ms: 0.9 + 0.5 * b * n, latency_p95_ms: 3.4 + 3 * b * n, latency_p99_ms: 9 + 8 * b * n, connections: 4 + 12 * b, connections_max: 5 + Math.round(13 * b), pooled_clients: 60 * b, pooled_clients_max: 70 * b, pooled_waiting: 0, pooled_waiting_max: 0, cpu_cores: 0.03 + 0.4 * b * n, memory_bytes: (330 + 420 * b * n) * MB, memory_limit_bytes: 1024 * MB }),
  rdb_cache: (b, n) => ({ commands: 610 * b * n, hits: 520 * b * n, misses: 28 * b * n, net_bytes: 900_000 * b * n, latency_p50_ms: 0.2, latency_p95_ms: 0.4 + 0.2 * b * n, connections: 3 + 9 * b, connections_max: 3 + Math.round(9 * b), memory_bytes: (15 + 6 * b) * MB, memory_limit_bytes: 256 * MB }),
  st_orders: (b, n) => ({ messages_in: 34 * b * n, bytes_in: 21_000 * b * n, bytes_out: 63_000 * b * n, stored_bytes: 6_600 * MB, lag: Math.round(12 * b * n) }),
  sc_catalog: (b, n) => ({ searches: 5.2 * b * n, writes: 0.8 * b * n, search_errors: 0, write_errors: 0, latency_p50_ms: 6 + 3 * b * n, latency_p95_ms: 14 + 9 * b * n, latency_p99_ms: 26 + 14 * b * n }),
};
const RATES = /^(requests|errors|queries|commands|hits|misses|net_bytes|messages_in|bytes_in|bytes_out|searches|writes|search_errors|write_errors)$/;

/** `GET …/numbers?range=&to=`: a thing's day (or hour, or month) as the shop's own. */
export function numbersOf(ref, url) {
  const range = STEPS[url.searchParams.get("range")] ? url.searchParams.get("range") : "24h";
  const step_s = STEPS[range];
  const to = Number(url.searchParams.get("to") ?? NOW);
  const count = SPAN[range] / step_s;
  const from = to - count * step_s;
  const series = {};
  for (let i = 0; i < count; i++) {
    const t = from + i * step_s;
    const at = MEASURES[ref](busyAt(t), 0.86 + 0.24 * noise(ref, Math.floor(t / step_s)));
    for (const [key, v] of Object.entries(at)) (series[key] ??= []).push(+v.toFixed(4));
  }
  const totals = Object.fromEntries(Object.entries(series).map(([key, all]) => [key, RATES.test(key) ? Math.round(sum(all) * step_s) : /_max$|_p9/.test(key) ? Math.max(...all) : sum(all) / all.length]));
  return { range, step_s, from, to, awake: Array(count).fill(1), series, totals };
}

/** What everything about the account answers, or undefined: `projects` are fixtures.mjs's. */
export function accountAnswer(method, { pathname: path }, projects) {
  if (method !== "GET") return undefined;
  const project = path.match(/^\/v1\/workspace\/projects\/([^/]+)\/(can|members|groups|invites|events)$/);
  if (project) {
    const p = projects.find((x) => x.id === project[1]);
    return { can: () => can(p.resources.map((r) => `${r.kind}:${r.ref}`)), members: () => members(p.id), groups: () => [], invites: () => [], events: () => ({ events: [], next: 0 }) }[project[2]]();
  }
  switch (path) {
    case "/v1/accounts/session": return session;
    case "/v1/orgs": return [org];
    case "/v1/orgs/acme": case `/v1/orgs/${ORG}`: return org;
    case "/v1/orgs/acme/members": case `/v1/orgs/${ORG}/members`: return people.map(([handle, role]) => ({ org: ORG, user: `usr_${handle}`, handle, role: role === "developer" ? "member" : role, added_by: ME, added_at: ago(90 * DAY), public: true, direct: true }));
    case "/v1/billing/me": return billing(ME);
    case "/v1/orgs/acme/billing": case `/v1/orgs/${ORG}/billing`: return billing(ORG);
    case "/v1/workspace/spend": return spend(projects[0].id);
    case "/v1/workspace/feed": return { events: [], next: "0" };
    case "/v1/workspace/roles": return { roles: ["viewer", "developer", "admin", "owner"].map((role) => ({ role, rules: [] })), products: ["postgres", "redis", "streams", "storage", "search", "apps", "secrets", "code"], developer_default: "unprotected", invite_repos: true };
    case "/v1/code/inbox/count": return { unread: 0 };
    case "/v1/code/agents/acme/bots": return bots();
    case "/v1/workspace/deleted": return { days: 7, projects: [] };
    case "/v1/code/owners/ada/profile": return { name: "ada", display_name: "Ada" };
    case "/v1/notifications/me/problems":
    case "/v1/code/review-requests":
    case "/v1/accounts/me/sessions":
    case "/v1/code/inbox":
    case "/v1/org-invites":
    case "/v1/workspace/invites":
    case "/v1/workspace/shortcuts":
    case "/v1/workspace/groups":
    case "/v1/access/elevations":
    case "/v1/access/approvals":
    case "/v1/code/agents/ada/bots":
    case "/v1/code/bots/inbox": return [];
  }
  return undefined;
}

/** The space the pictures stand in: Acme's, beside Ada's own. The browser keeps which one. */
export function standInAcme() {
  localStorage.setItem("roll.app.scope", "org_acme");
  sessionStorage.setItem("roll.desk", "org_acme");
  for (const who of ["usr_ada", "ada"]) localStorage.setItem(`roll.desks:${who}`, JSON.stringify({
    desks: ["personal", "org_acme"].map((id) => ({ id, name: "", icon: null, all: [id], projects: [], bots: [], not: [] })), made: ["personal", "org_acme"], last: "org_acme",
  }));
}
