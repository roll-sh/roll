/**
 * Client for rolld's access API (`crates/roll-access`, docs/permissions.md "HTTP API"): scoped
 * tokens and OAuth connections, approvals, the audit log, the catalogue the builder offers, and
 * the OAuth consent screen's answer. Change both together.
 */

import { withSession } from "./code-token";
import { onlyMine } from "./only-mine";
import { shellWord } from "./shell-word";
import { approvalPath as approval, approvalsApi, approvalWhere, askedBecause, isRoot, PRODUCT_NAMES, productName, query } from "./access-approvals";
import { agentsAskSaid, approvalSaid, describeHours, DO, neverSaid, NO_NAMES, wholeRule } from "./access-words";
import { apiHeaders, call, apiUrl, ROLL_API } from "./roll-api";

export { approvableTogether, approvalsApi, approvalWhere, askedBecause, productName, RISKY } from "./access-approvals";

export const ACTIONS = ["read", "write", "delete", "reveal", "deploy", "admin", "scan"] as const;
export type Action = (typeof ACTIONS)[number];
export type Effect = "allow" | "ask";

/** `index`: only some named parts of it (search's indices, `logs-*,a`; secrets' encryption keys; an MCP server's tools, `search,get_*`). */
export type Selector = { project: string } | { id: string; index?: string };

/** What a product's resources narrow to by name (`{id, index}`), as roll-auth's `sub_resources`. */
export const SUB_RESOURCES: Record<string, string> = { search: "indices", secrets: "encryption keys", mcp: "tools" };

/**
 * A selector as the builder writes it: an id, or `id/names` where the product has named parts
 * (`cl_1/logs-*`, `prj_1/payments`, `mcpu_1/search`; neither an id nor such a name has a `/`).
 */
export const selectorText = (s: { id: string; index?: string }): string => (s.index ? `${s.id}/${s.index}` : s.id);
export function selectorOf(product: string, text: string): { id: string; index?: string } {
  const at = SUB_RESOURCES[product] ? text.indexOf("/") : -1;
  return at > 0 && at < text.length - 1 ? { id: text.slice(0, at), index: text.slice(at + 1) } : { id: text };
}

/**
 * Why `value` can't be a value of a tool's resource argument in a rule (`create_issue:acme/site`,
 * `create_issue:acme/*`), as roll-auth's `rule_value`: a comma ends an entry, a `*` is a pattern
 * only at its end, and it's one line with no backtick or space around it. `null`: it can.
 */
export function toolValueProblem(value: string): string | null {
  if (!value || value !== value.trim()) return "Type a value, with no space around it.";
  if (value.includes(",")) return "A value with a comma can't be named: name what's before it with a trailing *.";
  if (value.slice(0, -1).includes("*")) return "A * only at the end (every value starting with what's before it).";
  if ([...value].some((c) => c === "`" || c < " " || c === "\u007f")) return "One line, with no backtick.";
  return value.length > 150 ? "At most 150 characters." : null;
}

export interface Rule {
  /** A product name, or "*" for every product. */
  product: string;
  /** "*": every resource of the product, including ones made later. */
  resources: "*" | Selector[];
  environments?: string[];
  paths?: string[];
  /** Only environments the product says aren't protected, never `production` (a developer's default). */
  unprotected?: boolean;
  /** Secrets only: only these keys of its folders (`STRIPE_KEY`), never the folder as a whole. */
  keys?: string[];
  /** Only during this window: outside it the rule doesn't match and the token's other rules decide. */
  hours?: Hours;
  /** At most this many requests a day of each action (UTC days); past it the rule asks a person. Only on actions it allows. */
  quota?: Quota;
  /** MCP only: only calls of an upstream's tool whose arguments meet the operator's constraint set of this name (docs/mcp.md, "Argument constraints"). */
  within?: string;
  actions: Partial<Record<Action, Effect>>;
}

/** A constraint a call's arguments didn't meet: the tool, the set, the argument and the constraint, never the value. */
export interface Unmet {
  tool: string;
  set: string;
  argument?: string;
  constraint?: Record<string, unknown>;
  /** `missing`, `wrong_type`, `given` (it must be absent), `outside`, or `no_such_set`. */
  failed: string;
}

/** "amount must meet {"max":500}, and it doesn't (create_refund's set small)". */
export function unmetText(u: Unmet): string {
  const how: Record<string, string> = { missing: "it wasn't given", wrong_type: "it isn't of the type it reads", given: "it was given", outside: "it doesn't" };
  if (!u.argument) return `${u.tool} has no constraint set ${u.set}`;
  return `${u.argument} must meet ${JSON.stringify(u.constraint ?? {})}, and ${how[u.failed] ?? "it can't be met"} (${u.tool}'s set ${u.set})`;
}

/** A rule's daily quota (docs/permissions.md, "Quotas"): requests a day per action it allows. */
export type Quota = Partial<Record<Action, number>>;

/** A rule's time window (docs/permissions.md, "Time windows"): `from` until `to` (HH:MM, `to` not included) on `days` (every day when left out), in the IANA zone `tz`. `from` after `to` crosses midnight. */
export interface Hours {
  days?: Day[];
  from: string;
  to: string;
  tz: string;
}

export const DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] as const;
export type Day = (typeof DAYS)[number];

export { describeHours };

/**
 * The rule a refusal proposed (`?add=product:action&id=…&index=…`: the `widen` link roll answers a
 * refused request with), as `effect` (allow, or ask each time): one action, on that resource (or
 * the product's every resource when none was named). `null` for anything that isn't one.
 */
export function proposedRule(search: string, effect: Effect): Rule | null {
  const q = new URLSearchParams(search);
  const [product, action] = (q.get("add") ?? "").split(":");
  if (!product || !/^[a-z][a-z0-9_-]{0,31}$/.test(product) || !(ACTIONS as readonly string[]).includes(action)) return null;
  const id = q.get("id");
  const index = q.get("index");
  const resources: Rule["resources"] = id ? [index ? { id, index } : { id }] : "*";
  return { product, resources, actions: { [action as Action]: effect } };
}

/**
 * The step-up a client's `scope` names (`roll:step-up:stp_…`: roll's `insufficient_scope` challenge on
 * a refused call). Only an id: what it proposes is roll's record, looked up as the signed-in person.
 */
export function stepUpId(scope: string | undefined | null): string | null {
  const ids = (scope ?? "").split(/\s+/).filter((s) => s.startsWith("roll:step-up:")).map((s) => s.slice("roll:step-up:".length));
  return ids.length === 1 && /^stp_[A-Za-z0-9_]{1,60}$/.test(ids[0]) ? ids[0] : null;
}

/** What a step-up proposes: one rule for one of the person's connections. */
export interface StepUp {
  id: string;
  connection: { id: string; name: string; client_id: string | null };
  rule: Rule;
  /** Adding it makes the connection wait for an admin's approval (the token policy). */
  waits_for_admin: boolean;
  /** Adding it brings the connection's end forward to `until` (a product's cap, `why`). */
  ends?: { until: number; why: string | null } | null;
}

/** Whether a rule reaches far: admin or reveal, or every resource of its product. */
export function broadRule(r: Rule): boolean {
  return r.resources === "*" || r.actions.admin !== undefined || r.actions.reveal !== undefined;
}

export interface OAuthClient {
  id: string;
  name: string;
  uri?: string;
  redirect_uris: string[];
  created_at: number;
  last_used_at: number | null;
  /** Why roll's policy (`oauth_clients`) won't let it connect; absent when it may. */
  not_allowed?: string;
  /** roll's own CLI (`roll login`): the only client offered `cli_only` presets. */
  first_party?: boolean;
  /** A website known by its address alone (docs/mcp.md, "Connect your site"): its id is that address. */
  site?: boolean;
  /** Its picture as its own address serves it, a `data:` URL. */
  logo?: string;
}

/** A token's MCP offer: its tools, its prompts and what the list costs an agent's context. */
export interface AgentSees {
  tools: { name: string; title: string; product: string; read_only: boolean; destructive: boolean }[];
  prompts: { name: string; title: string; description: string }[];
  context_tokens?: number;
  live: boolean;
}

/** What cutting a person off ended (`POST /v1/access/people/{user}/revoke`). `sessions`,
 *  `upstream_sign_ins`, `code_tokens`, `machine_links`, `chat_links`, `ssh_keys` and `apps_sessions` are there
 *  when this server ended them. */
export interface PersonRevoked {
  user: string;
  ended: {
    tokens: number;
    connections: number;
    machine_clients: number;
    approvals: number;
    sessions?: number;
    upstream_sign_ins?: number;
    /** roll code owner tokens. */
    code_tokens?: number;
    /** Agent machines whose link closed (their `rlm_` token revoked). */
    machine_links?: number;
    /** Slack and Discord identities they linked, unlinked. */
    chat_links?: number;
    /** SSH keys removed from their account (roll apps' SSH listener). */
    ssh_keys?: number;
    /** roll apps shells, commands, tunnels and SSH connections ended on this server. */
    apps_sessions?: number;
  };
  revoked: Grant[];
}

export interface Grant {
  id: string;
  name: string;
  /** `workload`: a short-lived token a workload got by proving who it is (roll secrets' identity logins). */
  kind: "token" | "oauth" | "workload";
  rules: Rule[];
  expires_at: number | null;
  /** It works only from then on (Cloudflare's TTL start); before, it's refused. */
  not_before?: number | null;
  /** A person's token waiting for an admin's approval: it doesn't work until then. */
  pending?: boolean;
  /** When an admin approved it, and who decided (an admin's id, or "operator"). */
  approved_at?: number | null;
  decided_by?: string | null;
  /** What its secret looks like (`rlt_…a1b2`), to match one found in a config to this row. */
  hint?: string | null;
  /** The person it's theirs (`usr_…`), when it isn't the operator's. */
  user?: string | null;
  ip_allow: string[];
  /** "operator", or the grant that made it. */
  created_by: string;
  created_at: number;
  last_used_at: number | null;
  last_used_ip: string | null;
  revoked_at: number | null;
  client?: OAuthClient;
  /** Requests a minute it may make, across the fleet (each node enforces its share); absent: no limit. */
  rate_per_minute?: number;
  /** Why roll revoked it (a leaked secret: "found in acme/site .env at …"). */
  revoked_why?: string;
  /** What its rules don't allow asks a person instead of being refused. */
  ask_otherwise?: boolean;
  /** A decoy (honeytoken): it never works, and any use tells its owner and the admins. */
  decoy?: boolean;
  /** Rules a person allowed for a while when approving its requests, each until a time (Unix ms). */
  temporary?: { rule: Rule; until: number; approval?: string }[];
  /** Its requests over the last day (in the list). */
  activity?: { allowed: number; denied: number; asked: number };
  /** An OAuth connection held because its client changed since its person consented (docs/permissions.md, "When a client changes"). */
  client_changed?: ClientChange;
  /** Who answers for a grant no person owns (`usr_…`; docs/permissions.md, "Sponsors"). */
  sponsor?: string | null;
  /** Stopped for now, everything kept: refused with 401 `suspended` until someone resumes it. */
  suspended?: Suspension | null;
  /** Its sponsor's last confirmation: an access review's clock. */
  reviewed_at?: number | null;
}

/** Why and since when a grant is suspended (docs/permissions.md, "Suspending a grant"). */
export interface Suspension {
  at: number;
  /** `admin` and `sponsor_offboarded`: only an admin lifts it; `person`, `org_admin` (an admin of the org it stays inside) and `review_missed`: its owner or sponsor may. */
  why: "admin" | "person" | "org_admin" | "review_missed" | "sponsor_offboarded";
  /** `operator`, a person (`usr_…`), a token (`tok_…`) or `roll`. */
  by: string;
  note?: string;
}

/** What a suspension's reason reads as. */
export const SUSPENDED_WHY: Record<Suspension["why"], string> = {
  admin: "an admin suspended it",
  person: "its owner, or whoever answers for it, suspended it",
  org_admin: "an admin of its org suspended it",
  review_missed: "its access review was missed",
  sponsor_offboarded: "whoever answered for it left",
};

/**
 * Who answers for a grant (docs/permissions.md, "Sponsors"): its sponsor, that nobody does for a grant
 * no person owns that has none, or null for one that needs none (a person's own, a workload's, a decoy).
 */
export function sponsorOf(g: Pick<Grant, "sponsor" | "user" | "kind" | "decoy">, name?: string): string | null {
  if (g.sponsor) return name === "you" ? "you answer for it" : `${name ?? g.sponsor} answers for it`;
  return g.user || g.kind === "workload" || g.decoy ? null : "nobody answers for it";
}

/**
 * How an OAuth connection's client differs from what its person consented to: each field that
 * changed, with what it was and is now (absent: not said). Public metadata only; a key set is its hash.
 */
export interface ClientChange {
  fields: string[];
  was: Record<string, unknown>;
  now: Record<string, unknown>;
}

/** A held connection's approval (method `CLIENT`): its client and what changed. Approving keeps the connection, denying revokes it; never remembered. */
export function clientChange(a: { method?: string; args?: unknown }): (ClientChange & { client: string }) | null {
  if (a.method !== "CLIENT") return null;
  const args = (a.args ?? {}) as { client?: unknown; changed?: unknown; was?: unknown; now?: unknown };
  const obj = (v: unknown) => (v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {});
  return { client: String(args.client ?? "its client"), fields: Array.isArray(args.changed) ? args.changed.map(String) : [], was: obj(args.was), now: obj(args.now) };
}

/** A client field's value as a person reads it: lists one per line, nothing said as "not set". */
export function clientValue(v: unknown): string {
  if (v === undefined || v === null) return "not set";
  if (Array.isArray(v)) return v.map(String).join("\n");
  return typeof v === "string" ? v : JSON.stringify(v);
}

export interface NewGrant {
  name: string;
  rules: Rule[];
  expires_at?: number | null;
  not_before?: number | null;
  ip_allow?: string[];
  rate_per_minute?: number | null;
  ask_otherwise?: boolean;
  /** A decoy: never works; any use is reported (docs/permissions.md, "Decoy tokens"). */
  decoy?: boolean;
}

/** One tool's calls in `GET /v1/access/activity`. */
export type ToolActivity = { tool: string; calls: number; denied: number; failed: number; avg_ms: number; p50_ms?: number; p95_ms?: number; max_ms: number; last_at: number };
/** How agents used roll's MCP server lately (`GET /v1/access/activity`). */
export type Activity = {
  since: number;
  days_asked: number;
  calls: number;
  tools: ToolActivity[];
  connections: { grant: string | null; name: string | null; calls: number; denied: number; failed: number; tools: number; last_at: number }[];
  days: { day: number; calls: number; denied: number; failed: number }[];
};

/** One of roll's alerts to the operator (`GET /v1/access/alerts`, MCP Events' `access.alert`). */
export type Alert = {
  seq: number;
  at: number;
  kind: "tool_failing" | "decoy_used" | "token_revoked" | "secret_revoked" | "checkup_finding" | "review_due" | "suspended" | "unusual" | string;
  tool?: string;
  calls?: number;
  failed?: number;
  rate_pct?: number;
  usual_pct?: number;
  grant?: string;
  name?: string;
  route?: string;
  ip?: string | null;
  what?: string;
  found_at?: string;
  finding?: string;
  why?: string;
  fix?: string;
  /** review_due: when it was due and when it's suspended unless confirmed (Unix ms). */
  due_at?: number;
  suspends_at?: number;
  sponsor?: string | null;
  /** agent_feedback: the connection that sent it, what it was doing, what happened, what it expected. */
  connection?: string | null;
  title?: string;
  text?: string;
  description?: string | null;
  /** unusual: what was new (a product, an action, an upstream tool) or a spike, and whether it asked. */
  unusual?: "product" | "action" | "tool" | "spike";
  asks?: boolean;
  /** sink_partial: the audit sink whose collector took a batch only in part. */
  sink?: string;
  /** upstream_changed: the upstream MCP server and what it lists unlike its review (names, never its text). */
  upstream?: string;
  server?: string;
  items?: { kind: string; name: string; change: "changed" | "gone" | "new" | "shadowing"; findings: string[] }[];
  count?: number;
  by?: { upstream: string; server: string };
};

/** An alert in one sentence, and the token it's about (for a link), if any. */
export function describeAlert(a: Alert): { text: string; grant: string | null } {
  const grant = a.grant ?? null;
  switch (a.kind) {
    case "tool_failing":
      return { text: `${a.tool} is failing: ${a.failed} of ${a.calls} calls in 15 minutes were server errors (${a.rate_pct}%, usually ${a.usual_pct}%).`, grant: null };
    case "decoy_used":
      return { text: `The decoy "${a.name}" was used to call ${a.route}${a.ip ? ` from ${a.ip}` : ""}.`, grant };
    case "token_revoked":
      return { text: `"${a.name}" was revoked: it was found in ${a.found_at}.`, grant };
    case "secret_revoked":
      return { text: `${a.what} was revoked: it was found in ${a.found_at}.`, grant: null };
    case "checkup_finding":
      return { text: `"${a.name}": ${a.why}.`, grant };
    case "review_due":
      return { text: `"${a.name}" is due for its access review: confirm it still needs what it has${a.suspends_at ? `, by ${new Date(a.suspends_at).toISOString().slice(0, 10)}` : ""}, or it's suspended.`, grant };
    case "suspended":
      return { text: `"${a.name}" was suspended: ${SUSPENDED_WHY[a.why as Suspension["why"]] ?? a.why}.`, grant };
    case "unusual":
      return { text: `"${a.name}" did something unusual for it: ${a.why}${a.asks ? ", so it asked a person" : ""}.`, grant };
    case "sink_partial":
      return { text: `An audit sink's collector took a batch only in part (${a.why}): roll moved past it, as OTLP says, so those rows aren't in the collector.`, grant: null };
    case "upstream_changed": {
      const items = (a.items ?? []).map((i) => `${i.kind} ${i.name} (${i.change})`).join(", ");
      const more = (a.count ?? 0) > (a.items?.length ?? 0) ? ` and ${(a.count ?? 0) - (a.items?.length ?? 0)} more` : "";
      const by = a.by ? `, naming ${a.by.server}'s tools` : ": held until it's reviewed again";
      return { text: `${a.server} lists ${items}${more} unlike its review${by}.`, grant: null };
    }
    case "agent_feedback":
      return { text: `Feedback from ${a.connection ? `"${a.connection}"` : "an agent"}${a.tool ? ` on ${a.tool}` : ""}: ${a.title} — ${a.text}${a.description ? ` (expected: ${a.description})` : ""}`, grant };
    default:
      return { text: a.kind, grant };
  }
}

/** A token that needs attention (`GET /v1/access/checkup`). */
export interface Checkup {
  grant: { id: string; name: string; kind: Grant["kind"]; last_used_at: number | null; expires_at: number | null; created_at: number; sponsor?: string | null; suspended?: Suspension | null };
  /** Most serious first. */
  findings: {
    kind: "suspended" | "pending" | "unapproved" | "review_due" | "everything" | "matches_nothing" | "refused_identity" | "never_expires" | "secret_client" | "unused" | "narrower" | "roams" | "over_cap" | "no_sponsor";
    why: string;
    fix: "approve" | "tighten" | "edit" | "expire" | "revoke" | "limit_addresses" | "limit_rate" | "rotate_client" | "rotate_identity" | "resume" | "confirm" | "sponsor";
  }[];
}

/**
 * The checkup's answer (`GET /v1/access/checkup`): `narrower` findings are the hourly scan's, worked
 * out at `computed_at` (`null`: not yet); every other finding is live.
 */
export interface CheckupAnswer {
  computed_at: number | null;
  tokens: Checkup[];
  /**
   * The reseal after a deployment-key rotation: `resealed: "all"` once nothing roll-access keeps
   * needs the previous key. Only to whoever sees every token; `null` without a deployment key.
   */
  reseal?: { key: string; resealed: "all" | number; unopened: number; finished_at: number | null } | null;
  /** The policy's lines that no request can meet, saved before roll refused them. Only to whoever sees every token. */
  policy?: DeadLine[];
}

/** A line of the policy that protects nothing: which, and why. */
export interface DeadLine {
  list: "never" | "agents_ask" | "approval_rules";
  index: number;
  why: string;
}

/** Checkup findings, most serious first. */
const FINDING_ORDER: Checkup["findings"][number]["kind"][] = ["suspended", "pending", "unapproved", "review_due", "everything", "matches_nothing", "refused_identity", "never_expires", "secret_client", "unused", "roams", "narrower", "over_cap", "no_sponsor"];

/** The checkup's tokens, the most serious first (by each one's worst finding, then how many). */
export function byConcern(list: Checkup[]): Checkup[] {
  const worst = (c: Checkup) => Math.min(...c.findings.map((f) => FINDING_ORDER.indexOf(f.kind)));
  return [...list].sort((a, b) => worst(a) - worst(b) || b.findings.length - a.findings.length);
}

/** What a checkup fix is called on its button. */
export const FIX_LABEL: Record<Checkup["findings"][number]["fix"], string> = {
  approve: "Approve or deny",
  tighten: "Tighten",
  edit: "Change its rules",
  expire: "Give it an expiry",
  revoke: "Revoke",
  limit_addresses: "Limit addresses",
  limit_rate: "Limit its rate",
  rotate_client: "Rotate to a key",
  rotate_identity: "Rotate to one project's identity",
  resume: "Resume",
  confirm: "Confirm",
  sponsor: "Name someone",
};

/** A token's rules narrowed to what it used (`GET /v1/access/tokens/{id}/tighten`). */
export interface Tightened {
  since: number;
  days: number;
  used: { product: string; action: Action; resource: string | null; count: number; last_at: number }[];
  rules: Rule[];
  /** The token's rules it was made from: applying checks they haven't changed since. */
  from: Rule[];
  /** Whether `rules` is narrower than the token's. */
  narrower: boolean;
}

/**
 * A proposed change a what-if replays (`POST /v1/access/simulate`): a token's new rules, the
 * policy's guardrails, agents' asks, flow guard or unusual behaviour, or an upstream tool's pin. A
 * policy change's lists are added to the policy's unless `replace` (the dashboard sends whole
 * edited lists, so it replaces).
 */
export type SimulateChange =
  | { token: string; rules: Rule[] }
  | { policy: { never?: Never[]; agents_ask?: AskRule[]; flow_guard?: FlowGuard; unusual?: Unusual }; replace?: boolean }
  | { upstream: { id: string; tool: string; action?: Action; constraints?: boolean } };

/** One recent request whose decision the change would change; `may`: it turns on what the audit log didn't keep (a body, a path's environment, a call's arguments). Never a value. */
export interface SimulatedRow {
  audit_id: string;
  at: number;
  grant: string | null;
  /** A person's session's request (no token). */
  user: string | null;
  route: string;
  product: string | null;
  resource: string | null;
  action: string | null;
  was: "allow" | "ask" | "deny";
  would_be: "allow" | "ask" | "deny" | "may";
  rule_was: DecidedBy | null;
  rule_would_be: DecidedBy | null;
}

/** What a change would do to the last days' requests (docs/permissions.md, "What would change"). */
export interface Simulation {
  days: number;
  since: number;
  rows: SimulatedRow[];
  totals: { replayed: number; changed: number; gained: number; lost: number; may: number; skipped: number };
  /** More requests in the window than were read. */
  capped: boolean;
}

/** A what-if's answer in one line. */
export function simulationSummary(s: Simulation): string {
  const { replayed, changed, gained, lost, may } = s.totals;
  if (changed === 0) return `None of the last ${s.days} days' ${replayed} requests would be decided differently.`;
  const parts = [lost && `${lost} that went through would be refused or asked`, gained && `${gained} would go through that didn't`, may && `${may} depend on what the log didn't keep`].filter(Boolean);
  return `Of the last ${s.days} days' ${replayed} requests, ${changed} would change: ${parts.join(", ")}.${s.capped ? " Older requests weren't read." : ""}`;
}

/** How long an approval also allows the same action on the same resource. */
export type Remember = "once" | "1h" | "8h" | "1d" | "7d" | "30d" | "always";

export const REMEMBER: { value: Remember; label: string }[] = [
  { value: "once", label: "Once" },
  { value: "1h", label: "For an hour" },
  { value: "8h", label: "For 8 hours" },
  { value: "1d", label: "For a day" },
  { value: "7d", label: "For a week" },
  { value: "30d", label: "For 30 days" },
  { value: "always", label: "Always" },
];

/** Whether remembering `a` reaches a whole environment's secrets: a folder's rule reaches every folder under it, so the root (or no folder) is all of them. */
export function wholeEnvironment(a: Pick<Approval, "product" | "scope_path">): boolean {
  return a.product === "secrets" && isRoot(a.scope_path);
}

/** Everything an approval covers besides what it's about. */
export function alsoNeeds(a: Pick<Approval, "also" | "also_more">): Rule[] {
  return [...(a.also ? [a.also] : []), ...(a.also_more ?? [])];
}

/** Whether `a` asks to open a stored file: remembered, it covers opening files there and nothing else, and never for good. */
const opensAFile = (a: { product?: string; route?: string }) => a.product === "storage" && /^\/v1\/storage\/buckets\/\{name\}\/(download|thumbnail)$/.test(a.route ?? "");

/** How long `a` may be remembered: a whole environment's secrets for 8 hours at most (the server refuses longer), what it covers besides included; opening files never for good. */
export function rememberChoices(a: Pick<Approval, "product" | "scope_path" | "also" | "also_more" | "flow"> & { route?: string }): typeof REMEMBER {
  if (a.flow) return REMEMBER.filter((r) => r.value === "once" || r.value === "1h");
  if (opensAFile(a)) return REMEMBER.filter((r) => r.value !== "always");
  return wholeEnvironment(a) || alsoNeeds(a).some((r) => r.product === "secrets" && (r.paths ?? ["/"]).some(isRoot)) ? REMEMBER.filter((r) => r.value === "once" || r.value === "1h" || r.value === "8h") : REMEMBER;
}

/** What a product's `reveal` hands over besides what's in it: they can work on after the yes has ended. Streams, queues and search show a key only in the answer that makes it. Storage's own request says it in its line, so its entry is for what another one needs besides. */
const REVEALS: Record<string, string> = {
  postgres: "its connection string and password",
  redis: "its password and REST token",
  streams: "any key it makes there",
  queues: "any password it makes there",
  nosql: "its password and keys",
  search: "any password or key it makes there",
  tasks: "the addresses and headers it sends to, with the keys in them",
  apps: "the values of its variables",
  previews: "its link, the values of its variables and its databases' connection strings",
  agents: "the links of shared threads and new webhook secrets",
  storage: "links and keys to its files",
};

/** The credentials a yes to reveal for a while shows too, in a sentence; null when it's no reveal or there are none. */
function alsoShows(a: Pick<Approval, "product" | "action" | "also" | "also_more">): string | null {
  const products = new Set([...(a.action === "reveal" && a.product !== "storage" ? [a.product] : []), ...alsoNeeds(a).filter((r) => "reveal" in r.actions).map((r) => r.product)]);
  const shown = [...products].filter((p) => REVEALS[p]).map((p) => (p === a.product ? REVEALS[p] : `${productName(p)}: ${REVEALS[p]}`));
  return shown.length ? `Also shows ${shown.join("; ")}. What it has seen can keep working after that, until it's changed or deleted.` : null;
}

/** What remembering `a` for that long lets through, in a line; null when it's for this request alone. The yes is the token's, for the action on the resource, never only for what it asked with: roll code's `deploy` is every push that lands and every change queued to. */
export function rememberCovers(a: Pick<Approval, "product" | "action" | "resource" | "grant_name" | "environment" | "scope_path" | "scope_key" | "also" | "also_more" | "flow"> & { route?: string }, remember: Remember): string | null {
  if (remember === "once") return null;
  if (a.flow) return `Lets ${a.grant_name} make this same call again, with the same arguments, for an hour.`;
  const how = remember === "always" ? "until someone takes it back" : REMEMBER.find((r) => r.value === remember)!.label.toLowerCase();
  const where = approvalWhere(a);
  const what = a.product === "code" && a.action === "deploy" ? `every push and landing to ${a.resource}` : opensAFile(a) ? `opening any file in ${a.resource}` : a.product === "storage" && a.action === "reveal" ? `opening any file in ${a.resource}, and handing out links and keys to them,` : `every ${a.action} on ${a.resource}${where ? ` (${where})` : ""}`;
  const besides = alsoNeeds(a).length && !opensAFile(a) ? ", and what it also needs," : "";
  return [`Covers ${what}${besides} by ${a.grant_name}, ${how}, not only this request.`, alsoShows(a)].filter(Boolean).join(" ");
}

/** A bot's turn's token by its name (`roll-access/src/turns.rs`): it asks each time, and the server refuses to remember a yes to it. */
const BOTS_TURN = /^bot @\S+ · btn_/;

/** Whether approving it can be remembered: it's about one resource (or it's the flow guard's: the same call again), and roll's policy doesn't ask several people for it. */
export const rememberable = (a: Pick<Approval, "resource" | "gates"> & { grant_name?: string; method?: string; args?: unknown; product?: string; action?: string; scope_path?: string | null; scope_key?: string | null; route?: string; also?: Rule | null; also_more?: Rule[]; flow?: string; unusual?: string }) =>
  !a.gates?.length && !BOTS_TURN.test(a.grant_name ?? "") && (Boolean(a.flow) || (Boolean(a.resource && !a.resource.startsWith("new in ")) && !accessRequest(a) && !elevationRequest(a) && !clientChange(a) && !lendsWholeEnvironment(a) && !opensToOthers(a) && !a.unusual));

/** Whether `a` opens a bucket to others (public, a policy, copies of its files): approved once, never remembered (the server refuses), since a yes for a while is for opening files. */
const opensToOthers = (a: { product?: string; action?: string; route?: string; also?: Rule | null; also_more?: Rule[] }) =>
  a.product === "storage" && (a.action === "reveal" || alsoNeeds(a).some((r) => r.product === "storage" && "reveal" in r.actions)) && /^\/v1\/storage\/buckets(\/\{name\}(\/rules)?)?$/.test(a.route ?? "");

/** A person's time-boxed elevation (method `ELEVATE`, docs/members-v1-1.md): its role, length and reason. Never remembered. */
export function elevationRequest(a: { method?: string; args?: unknown }): { role: string; for: string; reason: string } | null {
  if (a.method !== "ELEVATE") return null;
  const args = (a.args ?? {}) as { role?: unknown; for?: unknown; reason?: unknown };
  return { role: String(args.role ?? ""), for: String(args.for ?? ""), reason: String(args.reason ?? "") };
}

/** Whether `a`, or what it covers besides (an upload's code reads its variables), lends a whole environment's secrets to another product's route, naming no key: approved once, never remembered (the server refuses), since every later call would reveal every key there. One naming its key (`scope_key`: apps' DNS token as `roll://production/KEY`) is remembered for that key. */
export function lendsWholeEnvironment(a: { product?: string; scope_path?: string | null; scope_key?: string | null; route?: string; also?: Rule | null; also_more?: Rule[] }): boolean {
  if (!a.route || a.route.startsWith("/v1/secrets")) return false;
  return (a.product === "secrets" && !a.scope_key && isRoot(a.scope_path)) || alsoNeeds(a).some((r) => r.product === "secrets" && !r.keys && (r.paths ?? ["/"]).some(isRoot));
}

/** An access request (a token asking for one more rule for a while): how long and why, or null for a request waiting to run. */
export function accessRequest(a: { method?: string; args?: unknown }): { for: string; reason: string } | null {
  if (a.method !== "GRANT") return null;
  const args = (a.args ?? {}) as { for?: unknown; reason?: unknown };
  return { for: String(args.for ?? ""), reason: String(args.reason ?? "") };
}

const FOR_LABEL: Record<string, string> = { "15m": "15 minutes", "1h": "an hour", "4h": "4 hours", "8h": "8 hours", "1d": "a day" };
export const forLabel = (f: string) => FOR_LABEL[f] ?? f;

/** The name an approval records for whoever is looking (`operator`, or a person's `usr_…`). */
export function deciderName(me: Me | null): string | null {
  if (!me) return null;
  if (me.kind === "operator") return me.user?.id ?? "operator";
  return me.kind === "user" ? me.user.id : null;
}

/** One rule of roll's policy a pending approval must pass: so many approvals from whom, so many so far. */
export interface Gate {
  approvals: number;
  approvers?: string[];
  approved: number;
}

/** What a pending approval still needs under roll's policy ("approved by usr_bob · 1 more needed"), or null. */
export function gateProgress(a: Pick<Approval, "gates" | "approved_by">): string | null {
  const gates = a.gates ?? [];
  if (!gates.length) return null;
  const more = gates.reduce((n, g) => n + Math.max(0, g.approvals - g.approved), 0);
  const from = [...new Set(gates.flatMap((g) => g.approvers ?? []))];
  const by = a.approved_by?.length ? `approved by ${a.approved_by.join(", ")} · ` : "";
  const needs = more === 1 ? "1 more approval needed" : `${more} more approvals needed`;
  return `${by}${needs}${from.length ? ` (from ${from.join(", ")})` : ""}`;
}

export type ApprovalState = "pending" | "approved" | "denied" | "expired" | "used";

export type ElevationRole = "developer" | "admin";
export type ElevationState = "unconfirmed" | "pending" | "active" | "ended" | "denied" | "expired";

/** What a member asks for (docs/members-v1-1.md, "What a person asks for"). */
export interface ElevationAsk {
  project: string;
  role: ElevationRole;
  environment?: string;
  for: "15m" | "1h" | "4h" | "8h" | "1d";
  reason: string;
}

/** A time-boxed elevation, as `/v1/access/elevations` answers it. */
export interface Elevation {
  id: string;
  user: string;
  handle: string;
  project: string;
  role: ElevationRole;
  environment: string | null;
  for: ElevationAsk["for"];
  reason: string;
  summary: string;
  /** The person's token that asked for them, when one did. */
  via?: string | null;
  /** An unconfirmed ask (a token's): where its person confirms it, signed in. */
  confirm_url?: string | null;
  state: ElevationState;
  gates: Gate[];
  approved_by: string[];
  created_at: number;
  expires_at: number | null;
  decided_by: string | null;
  denied_why: string | null;
  granted_at: number | null;
  until: number | null;
  ended_at: number | null;
  ended_by: string | null;
  ended_why: string | null;
}

export interface Approval {
  /** What the request needs besides that asked as well, as its exact rule: one yes covers it, everyone the policy names for it decides too, and remembering keeps it. `alsoNeeds` reads both. */
  also?: Rule | null;
  /** The rest of them, when there are several. */
  also_more?: Rule[];
  /** The flow guard asked (its rules allow it), and why: a yes is for this call, or for the same call again for an hour (`remember: "1h"`). */
  flow?: string;
  /** Asked because it's unusual for its token (its rules allow it), and why: what a yes lets through later is `asked_because.after_yes`, and it can't be remembered. */
  unusual?: string;
  id: string;
  grant_id: string;
  grant_name: string;
  product: string;
  action: Action;
  resource: string | null;
  method: string;
  route: string;
  path: string;
  /** The request's query string (without `?`), which the approval is bound to as its path is. */
  query?: string;
  summary: string;
  /** The request's body, secrets redacted. */
  args: unknown;
  tool: string | null;
  state: ApprovalState;
  reason: string | null;
  created_at: number;
  decided_at: number | null;
  decided_by: string | null;
  expires_at: number;
  /** Who approved it so far, in order (several when roll's policy asks for more than one). */
  approved_by?: string[];
  /** While pending: what roll's policy asks of it. */
  gates?: Gate[];
  /** The environment and path the request is about (what remembering it keeps to). */
  environment?: string | null;
  scope_path?: string | null;
  /** The indices it was about (search). */
  scope_index?: string | null;
  /** The one secret key a lend's approval is about (its path names another product's route). */
  scope_key?: string | null;
  /** While pending: approving it takes a fresh passkey or authenticator code, bound to it (delete, deploy, reveal or admin in a protected environment). */
  fresh_factor_required?: boolean;
  /** The fresh factor each approver proved (`usr_…` → how), never a code. */
  fresh_factors?: Record<string, "passkey" | "totp">;
  /** Why it asked (docs/permissions.md, "Why it asked"); none on approvals made before roll kept it. */
  asked_because?: AskedBecause;
}

/** What made an approval ask. Two-person rules and a fresh factor are what deciding it takes (`gates`, `fresh_factor_required`), never why it asked. */
export type AskKind = "rule" | "ask_otherwise" | "agents_ask" | "over_quota" | "flow_guard" | "unusual" | "access_request" | "client_changed" | "elevation" | "approval_rule";

/** Why an approval asked, and the rule that asked (or allowed what the policy then asked about), when one did. */
export interface AskedBecause {
  kind: AskKind;
  rule?: DecidedBy;
  /** What a yes to an unusual request lets through after it, and until when, in words. */
  after_yes?: string;
}

/** "Asked because one of the token's rules asks a person for this", and the rule that did, for the approvals page. */
export function askedBecauseText(b: AskedBecause, projectName?: (id: string) => string, resourceName?: (product: string, id: string) => string): { because: string; rule: string | null } {
  const because = askedBecause(b.kind);
  if (!b.rule || b.kind === "ask_otherwise") return { because, rule: null };
  // The policy's agents_ask and a spent quota ask about what a rule allowed: that rule allowed it, it didn't ask.
  if (b.kind !== "agents_ask" && b.kind !== "over_quota") return { because, rule: decidedByText(b.rule, projectName, resourceName) };
  const quota = b.rule.kind === "over_quota" ? b.rule : null;
  const allowed = quota ? quota.rule : b.rule;
  const spent = quota ? `Over its quota of ${quota.quota} ${quota.action} a day (${quota.used} used${quota.grant ? `, on ${quota.grant}` : ""}). ` : "";
  const text = decidedByText(allowed, projectName, resourceName);
  const named = ["rule", "temporary", "session", "elevation"].includes(allowed.kind);
  return { because, rule: named ? `${spent}Allowed by ${text[0].toLowerCase()}${text.slice(1)}` : `${spent}${text}` };
}

/** A fresh second factor bound to one approval: a passkey assertion for `startFactor`'s challenge, or an authenticator code. */
export type FactorProof = { passkey: { id: string; credential: Record<string, unknown> } } | { totp: string };

/** How to prove a fresh factor for an approval: a passkey challenge bound to it, or a code from the authenticator app. */
export type FactorStart =
  | { factor: "passkey"; passkey: { id: string; publicKey: { challenge: string; rpId: string; allowCredentials?: { type: "public-key"; id: string }[]; [k: string]: unknown } } }
  | { factor: "totp" };

export interface AuditEvent {
  id: string;
  at: number;
  /** A request's grant (`null`: the operator's); for a change (`source: "access"`), the token it's about. */
  grant_id: string | null;
  grant_name: string | null;
  /** A request (`api`, `mcp`), a signed-in person's request that changed something (`session`: who in `user`), a product's own event (`product`: its word in `action`), a change to tokens and access (`access`: who in `args.by`), roll's own act (`leak`, `workload`), or a person's sign-in to an upstream MCP server (`gateway`: whose in `args.user`, who did it in `args.by`). */
  source: "api" | "mcp" | "session" | "product" | "access" | "leak" | "workload" | "accounts" | "gateway";
  tool: string | null;
  method: string;
  /** The route pattern, never the path. */
  route: string;
  product: string | null;
  action: Action | null;
  resource: string | null;
  /** A request's `allow`, `deny` or `ask`; a change's name (`create`, `change`, `rotate`, `revoke`, `connect`, `approve`, `policy`, …). */
  decision: string;
  approval: string | null;
  status: number;
  /** roll's own code for how it ended, when `status` doesn't say (an MCP server's tool that answered an error: 200 and `tool_error`). */
  outcome?: string;
  args: unknown;
  ip: string | null;
  duration_ms: number;
  /** What made it: an MCP client's name and version, else its User-Agent (what it says it is). */
  client?: string;
  /** The person who did it (`usr_…`), when a person did. */
  user?: string;
  /** The MCP connection that made it (`conn_…`): one agent session's rows share it. What the client sends back, so a label, never a proof. */
  connection?: string;
  /** The rule that allowed or asked a request (none for a denial or any other kind of row). */
  rule?: DecidedBy;
  /** The handle of the person who acted / the person it's about, when they're people (`usr_` ids). */
  actor_handle?: string;
  resource_handle?: string;
}

/**
 * The rule that allowed or asked a request (docs/permissions.md, "Which rule decided"): one of the
 * token's rules (its index, and a hash of all its rules then), a rule an approval allowed for a
 * while, a person's session's rule, or none: the token asks for anything else.
 */
export type DecidedBy =
  | { kind: "rule"; index: number; hash: string; text: Rule }
  | { kind: "temporary"; approval?: string; text: Rule }
  | { kind: "session"; text: Rule }
  | { kind: "elevation"; approval?: string; text: Rule }
  | { kind: "ask_otherwise" }
  | { kind: "never"; index: number; text: Never; allowed_by?: DecidedBy; unmet?: Unmet }
  | { kind: "over_quota"; action: Action; quota: number; used: number; grant?: string; rule: DecidedBy }
  | { kind: "unmet"; unmet: Unmet[]; rule?: DecidedBy }
  | { kind: "hook"; phase: "before" | "after"; outcome: "denied" | "failed" | "redacted"; replaced?: number };

/** "The token's rule 2: Postgres · delete · pa", for an audit row. */
export function decidedByText(d: DecidedBy, projectName?: (id: string) => string, resourceName?: (product: string, id: string) => string): string {
  const rule = (r: Rule) => describeRule(r, projectName, resourceName);
  const also = (by: DecidedBy) => decidedByText(by, projectName, resourceName);
  switch (d.kind) {
    case "rule":
      return `The token's rule ${d.index + 1}: ${rule(d.text)}`;
    case "temporary":
      return `A rule ${d.approval ? `approval ${d.approval}` : "an approval"} allowed for a while: ${rule(d.text)}`;
    case "session":
      return `Their role: ${rule(d.text)}`;
    case "elevation":
      return `Their time-boxed elevation${d.approval ? ` (${d.approval})` : ""}: ${rule(d.text)}`;
    case "ask_otherwise":
      return "No rule: the token asks for anything else";
    case "never":
      return `Refused by guardrail ${d.index + 1}: nobody may ${neverSaid(d.text)}${d.unmet ? ` (${unmetText(d.unmet)})` : ""}${d.allowed_by ? `. ${also(d.allowed_by)} had allowed it` : ""}`;
    case "over_quota":
      return `Over its quota of ${d.quota} ${d.action} a day (${d.used} used${d.grant ? `, on ${d.grant}` : ""}), so it asked. ${also(d.rule)}`;
    case "unmet":
      return `Outside the constraints a rule allows within: ${d.unmet.map(unmetText).join("; ")}. ${d.rule ? also(d.rule) : "No other rule allowed it"}`;
    case "hook": {
      const when = d.phase === "before" ? "before it was sent" : "on its answer";
      if (d.outcome === "redacted") return `The upstream's hook redacted the answer (${d.replaced ?? 0} replaced)`;
      return d.outcome === "denied" ? `The upstream's hook refused it ${when}` : `The upstream's hook failed ${when}, so it was refused`;
    }
  }
}

export interface Preset {
  id: string;
  name: string;
  /** What it does, in a line. */
  description: string;
  /** What waits for a person's yes, to follow "Asks you first:". */
  asks?: string;
  /** For one that asks before nothing, to follow "Never asks you first,". */
  never_asks?: string;
  /** What it never does, to follow "Can't". */
  cannot?: string;
  /** It means nothing until a project is picked (or every project, said out loud). */
  needs_project?: boolean;
  /** `resources: "project"` stands for the project the user picks. */
  rules: (Omit<Rule, "resources"> & { resources: Rule["resources"] | "project" })[];
  /** roll's CLI's own (`developer`): offered only on its consent, and refused for any other client. */
  cli_only?: boolean;
}

export interface Catalog {
  products: string[];
  actions: Action[];
  presets: Preset[];
  routes: { method: string; route: string; product: string; action: string; target: string }[];
  operator_only: { route: string; why: string }[];
  api_url: string;
  /** Products whose own policy caps the grants that reach them (roll secrets' `max_token_days`). */
  lifetime_caps?: { product: string; days: number; why: string }[];
}

/** The shortest product cap binding a grant with `rules` (a rule on the product, or on `*`), if any: a connection ends within it. */
export function lifetimeCap(catalog: Catalog, rules: Rule[]): { product: string; days: number; why: string } | null {
  const caps = (catalog.lifetime_caps ?? []).filter((c) => rules.some((r) => r.product === "*" || r.product === c.product));
  return caps.length ? caps.reduce((a, b) => (b.days < a.days ? b : a)) : null;
}

export type Me =
  /** The operator's token, or a signed-in admin (`user`), who acts as the operator. */
  | { kind: "operator"; user?: { id: string; handle: string }; locked: boolean }
  | { kind: "token" | "oauth"; grant: Grant; locked: boolean }
  /** A signed-in user who isn't an admin: their tokens act as them and reach only `reach`. */
  | { kind: "user"; user: { id: string; handle: string }; reach: string[]; approve_people?: Action[]; locked: boolean };

/** Whether a token `me` makes with these rules waits for an admin (the server's `Policy::needs_approval`). */
export function waitsForAdmin(me: Me | null, rules: Rule[], askOtherwise: boolean): boolean {
  const approve = me?.kind === "user" ? (me.approve_people ?? []) : [];
  return approve.length > 0 && (askOtherwise || rules.some((r) => (Object.keys(r.actions) as Action[]).some((a) => approve.includes(a))));
}

const DATABASES = ["postgres", "redis", "nosql", "search"];
/** Words of the presets that speak of one product, left out where it doesn't run. */
const SPEAKS: [words: string, product: string][] = [
  ["running SQL, ", "postgres"],
  [", landing code", "code"],
  [", deploying to production", "apps"],
  ["apps and ", "apps"],
];
/** The lists in them, said again of what does run. */
const LISTS: [words: string, type: "conjunction" | "disjunction", of: [name: string, products: string[]][]][] = [
  ["database, bucket or service", "disjunction", [["database", DATABASES], ["bucket", ["storage"]], ["service", ["apps"]]]],
  ["databases, storage and queues", "conjunction", [["databases", DATABASES], ["storage", ["storage"]], ["queues", ["queues", "streams", "tasks"]]]],
];

/** What the server's presets say, about everything roll has, said of what runs here. */
function presetHere(p: Preset, products: readonly string[]): Preset {
  const runs = (any: string[]) => any.some((x) => products.includes(x));
  const say = (text: string) => {
    let said = text;
    for (const [words, product] of SPEAKS) if (!runs([product])) said = said.replace(words, "");
    for (const [words, type, of] of LISTS) {
      const here = of.filter(([, any]) => runs(any)).map(([name]) => name);
      if (here.length) said = said.replace(words, new Intl.ListFormat("en-GB", { type }).format(here));
    }
    return said;
  };
  return { ...p, description: say(p.description), ...(p.asks && { asks: say(p.asks) }), ...(p.cannot && { cannot: say(p.cannot) }) };
}

/** The catalogue as `me` may use it: a user's tokens reach only what their account does, and the presets speak of what runs. */
export function catalogFor(c: Catalog, me: Me | null, cli = false): Catalog {
  const presets = c.presets
    // roll's CLI's own presets appear only when it's the CLI asking (`OAuthClient.first_party`).
    .filter((p) => (cli || !p.cli_only) && (p.id !== "previews" || c.products.includes("previews")))
    .map((p) => presetHere(p, c.products));
  if (me?.kind !== "user") return { ...c, presets };
  return { ...c, presets, products: c.products.filter((p) => me.reach.includes(p)) };
}

/** How long a rotated token's old secret may keep working, in seconds (0: it stops at once). */
export const KEEP_OLD: { label: string; s: number }[] = [
  { label: "stops now", s: 0 },
  { label: "works 1 hour", s: 3600 },
  { label: "works 1 day", s: 86_400 },
  { label: "works 7 days", s: 604_800 },
];

export interface Policy {
  max_days?: number | null;
  require_expiry?: boolean;
  /** Tokens unused this many days stop working. */
  max_idle_days?: number | null;
  /** The most requests a minute a token made or changed from now on may make (a consent gets it set). */
  max_rate_per_minute?: number | null;
  /** The most live tokens and connections one person holds (1 to 100; roll's own 100 when left out). */
  max_tokens_per_person?: number | null;
  /** A person's token reaching any of these waits for an admin's approval (GitHub's organizations' rule). */
  approve_people?: Action[];
  /** What needs more than one approver, and whose (each rule covering a request is a gate). */
  approval_rules?: ApprovalRule[];
  /** What an agent (through roll's MCP server) asks a person for first, whatever its token allows. */
  agents_ask?: AskRule[];
  /** Every token's and OAuth connection's MCP is in lockdown, whatever its URL asks. */
  mcp_lockdown?: boolean;
  /** Every token's and OAuth connection's MCP sees and runs only tools that read. */
  mcp_read_only?: boolean;
  /** roll's MCP server takes only tokens and OAuth connections, never the admin token. */
  mcp_require_grant?: boolean;
  /**
   * The OAuth clients that may connect (empty: any): a host (`claude.ai`, `*.example.com`), an
   * `https://` URL, `localhost`, `device`, or an app scheme (`cursor:`).
   */
  oauth_clients?: string[];
  /** Minutes a request that asks a person waits for one (1 to 1,440; 10 when left out). */
  approval_wait_minutes?: number | null;
  /**
   * The flow guard (docs/mcp.md): an agent's call that sends data out, once its token read outside
   * text and private data in the last hour, asks a person ("ask", left out), is refused, or goes on.
   */
  flow_guard?: FlowGuard;
  /**
   * What else the flow guard holds: an agent's call at one of these actions, once its token read
   * outside text in the last hour (private data or not). `["delete"]` when left out; `[]` holds nothing more.
   */
  flow_guard_acts?: Action[];
  /**
   * Unusual behaviour: a token's first use in 30 days of a product, an action or an upstream tool,
   * or a spike against its own month, is an alert ("alert", left out), and asks a person first ("ask").
   */
  unusual?: Unusual;
  /** Guardrails: what nobody may do, whatever their token or role allows (only the operator's own token passes). */
  never?: Never[];
  /** Admins pass the guardrails too (off: they bind admins). Only the operator's own token turns it on. */
  exempt_admins?: boolean;
  /**
   * Access reviews: sponsors confirm their grants every `every_days` (1-365); one missed by a
   * quarter of that is suspended. Off when left out. `since` is roll's (when they were turned on).
   */
  reviews?: { every_days: number; since?: number } | null;
  /** What it was when it was read: sent back with a change, which is a 409 `moved` once somebody saved since. */
  version?: string;
}

/** One of the policy's guardrails (`never`): a rule's shape with no effect. */
export interface Never {
  product: string;
  resources?: Rule["resources"];
  actions: Action[];
  environments?: string[];
  paths?: string[];
  keys?: string[];
  /** Only requests made through roll's MCP server. */
  agents_only?: boolean;
  /** MCP only: only calls whose arguments don't meet the tool's constraint set of this name. */
  outside?: string;
  /** Why, shown in the refusal. */
  reason?: string;
}

export type FlowGuard = "ask" | "refuse" | "off";
export type Unusual = "alert" | "ask";

/** One of the policy's `agents_ask`: a product (or "*"), its actions and environments (all when left out). */
export interface AskRule {
  product: string;
  actions?: Action[];
  environments?: string[];
  /** Only during this window (all the time when left out). */
  hours?: Hours;
}

/** A rule of the policy: requests it covers need `approvals` approvals from `approvers` (anyone who may decide when left out), never from the token's own person. */
export interface ApprovalRule {
  /** A product, or "*". */
  product: string;
  /** Every action when left out. */
  actions?: Action[];
  /** Every environment when left out ("preview" is every preview, never one by its own name). */
  environments?: string[];
  approvals: number;
  approvers?: string[];
  /** Minutes a request it covers waits (1 to 1,440); the policy's when left out. */
  wait_minutes?: number;
}

type PolicyNames = typeof NO_NAMES;

/** The policy's settings, as the dashboard names them, with how each value reads. */
const POLICY_SETTINGS: { [K in Exclude<keyof Policy, "version">]-?: { name: string; read: (v: NonNullable<Policy[K]>, names: PolicyNames) => string | string[]; none?: string } } = {
  max_days: { name: "Longest lifetime", read: (d) => `${d} days`, none: "no limit" },
  require_expiry: { name: "Every token expires", read: onOff },
  max_idle_days: { name: "Stops when nobody used it for", read: (d) => `${d} days`, none: "never" },
  max_rate_per_minute: { name: "Requests a minute, per token", read: (r) => `at most ${r}`, none: "no cap" },
  max_tokens_per_person: { name: "Tokens per person", read: (n) => `at most ${n}`, none: "at most 100" },
  approve_people: { name: "An admin says yes to a person's token that can", read: (a) => a.map((x) => DO[x]) },
  approval_rules: { name: "Several people say yes", read: (r, n) => r.map((x) => approvalSaid(x, n)) },
  agents_ask: { name: "Agents always ask before they", read: (r, n) => r.map((x) => agentsAskSaid(x, n)) },
  mcp_lockdown: { name: "Agents never see what strangers wrote", read: onOff },
  mcp_read_only: { name: "Agents only read", read: onOff },
  mcp_require_grant: { name: "Agents need a token of their own", read: onOff },
  oauth_clients: { name: "Apps that may connect", read: (c) => c },
  approval_wait_minutes: { name: "An ask waits for", read: (m) => `${m} minutes`, none: "10 minutes" },
  flow_guard: { name: "After reading something a stranger wrote", read: (f) => ({ ask: "asks", refuse: "is refused", off: "goes on" })[f] },
  flow_guard_acts: { name: "What that holds", read: (a) => a.map((x) => DO[x]) },
  unusual: { name: "What a token never did before", read: (u) => ({ alert: "you're told", ask: "you're told, and it asks" })[u] },
  never: { name: "Nobody may", read: (l, n) => l.map((x) => neverSaid(x, n)) },
  exempt_admins: { name: "Admins may what nobody may", read: onOff },
  reviews: { name: "Access reviews", read: (r) => `every ${r.every_days} days`, none: "off" },
};

function onOff(b: boolean): string {
  return b ? "on" : "off";
}

/** The actions the flow guard holds when the policy doesn't say (`flow_guard_acts`). */
export const FLOW_GUARD_ACTS: Action[] = ["delete"];

/** The actions an admin may have the flow guard hold, after reading outside text: delete is the default, the others opt in. */
export const FLOW_ACTABLE: Action[] = ["delete", "deploy", "admin"];

/** Settings' values that are the same as leaving them out ("ask" and no flow guard set are one). */
const UNSET: Partial<Record<keyof Policy, unknown>> = { flow_guard: "ask", flow_guard_acts: FLOW_GUARD_ACTS, unusual: "alert", require_expiry: false, mcp_lockdown: false, mcp_read_only: false, mcp_require_grant: false, exempt_admins: false };

/** The settings a what-if replays the recent requests against: each request is decided by them. */
const REPLAYED = ["never", "agents_ask", "flow_guard", "unusual"] as const;

/** One setting a policy edit changes, in words: a value's before and after, or a list's entries added and removed. */
export interface PolicyEditLine {
  setting: string;
  was?: string;
  now?: string;
  added?: string[];
  removed?: string[];
}

/**
 * What saving `after` over `before` would change (docs/permissions.md, "What would change"): each
 * setting that differs, in words, and the what-if replaying it (`null` when none of the changed
 * settings decides requests: lifetimes, approvals, MCP connections and OAuth clients aren't replayed).
 */
export function policyEdit(before: Policy, after: Policy, names: PolicyNames = NO_NAMES): { lines: PolicyEditLine[]; replay: SimulateChange | null } {
  const value = (p: Policy, k: keyof Policy) => {
    const v = p[k];
    // A list's default is empty, except where leaving it out means something else (flow_guard_acts).
    return v === undefined || v === null || JSON.stringify(v) === JSON.stringify(UNSET[k] ?? (Array.isArray(v) ? [] : undefined)) ? undefined : v;
  };
  const lines: PolicyEditLine[] = [];
  const policy: Extract<SimulateChange, { policy: unknown }>["policy"] = {};
  for (const k of Object.keys(POLICY_SETTINGS) as (keyof typeof POLICY_SETTINGS)[]) {
    const [was, now] = [value(before, k), value(after, k)];
    if (JSON.stringify(was) === JSON.stringify(now)) continue;
    const { name, read, none } = POLICY_SETTINGS[k] as { name: string; read: (v: unknown, names: PolicyNames) => string | string[]; none?: string };
    const words = (v: unknown) => read(v ?? UNSET[k] ?? [], names);
    const [w, n] = [words(was), words(now)];
    if (Array.isArray(w) || Array.isArray(n)) {
      const [a, b] = [w as string[], n as string[]];
      lines.push({ setting: name, added: b.filter((x) => !a.includes(x)), removed: a.filter((x) => !b.includes(x)) });
    } else {
      lines.push({ setting: name, was: was === undefined && none ? none : (w as string), now: now === undefined && none ? none : (n as string) });
    }
    if ((REPLAYED as readonly string[]).includes(k)) Object.assign(policy, { [k]: after[k] ?? UNSET[k] ?? [] });
  }
  return { lines, replay: Object.keys(policy).length ? { policy, replace: true } : null };
}

/**
 * My change from `was` (what I saw) to `mine`, on top of the policy as it is `now`: it's saved whole,
 * so a setting I didn't touch stays what somebody made it since, and of a list I add and take out
 * only my own entries.
 */
export function policyOnTop(was: Policy, mine: Policy, now: Policy): Policy {
  const out: Record<string, unknown> = { ...now };
  for (const k of Object.keys({ ...was, ...mine }) as (keyof Policy)[]) {
    if (JSON.stringify(was[k]) === JSON.stringify(mine[k])) continue;
    const lists = [was, mine, now].map((p) => p[k]);
    out[k] = lists.some(Array.isArray)
      ? onlyMine(...(lists.map((l) => (l ?? UNSET[k] ?? []) as unknown[]) as [unknown[], unknown[], unknown[]]))
      : mine[k];
  }
  return out as Policy;
}

/**
 * Whether what's asked about a product names an environment, so a rule for some of them can match
 * (docs/permissions.md, "Rules that match nothing"); of the others only a project or a thing.
 */
export const hasEnvironments = (product: string) => product === "*" || product === "secrets" || product === "apps" || product === "previews";

/** The guardrails that hold only in some environments, for who can do something in no particular one: the answer's list is about the others. */
export function onlyThere(never: Never[], about: { product: string; resource?: string | null; action: Action }, projects: { id: string; resources?: { ref: string }[] }[] = []): Never[] {
  const on = (r: Rule["resources"] | undefined) => !r || r === "*" || r.some((s) => ("id" in s ? s.id === about.resource && !s.index : s.project === about.resource || projects.some((p) => p.id === s.project && p.resources?.some((x) => x.ref === about.resource))));
  return never.filter((n) => n.environments?.length && !n.paths?.length && !n.keys?.length && !n.outside && (n.product === "*" || n.product === about.product) && n.actions.includes(about.action) && hasEnvironments(about.product) && on(n.resources));
}

/** The actions an admin may require approval for in people's tokens, strongest first. */
export const APPROVABLE: Action[] = ["admin", "reveal", "deploy", "delete"];

/** What a person allows a client: on the consent screen, or for a device signing in. */
export interface Allowed {
  name?: string;
  rules: Rule[];
  expires_at?: number | null;
  ip_allow?: string[];
  rate_per_minute?: number | null;
  ask_otherwise?: boolean;
}

export interface Consent extends Allowed {
  /** Step-up: the step-up roll recorded (`stp_…`); its one rule joins its connection, nothing else changes. */
  step_up?: string;
  /** Claude's express admin setup (`scope=ema_issuer:manage`): the email domains its issuer vouches for; `rules` are the most Claude may do for a person. */
  ema_domains?: string[];
  client_id: string;
  redirect_uri: string;
  code_challenge: string;
  code_challenge_method?: string;
  state?: string;
  resource?: string;
}

/** A device signing in (RFC 8628), as the person who entered its code sees it. */
export interface DeviceRequest {
  user_code: string;
  client: { id: string; name: string; uri?: string | null; first_party?: boolean };
  scope?: string | null;
  /** The network it asked from (`203.0.113.0/24`), to tell it isn't yours. */
  network?: string | null;
  /** Whether it asked from this browser's network: when not, someone may have sent you the code. */
  same_network?: boolean;
  /** Why roll's policy won't let it sign in (its list of clients changed since it asked). */
  not_allowed?: string | null;
  created_at: number;
  expires_at: number;
}

const token = (id: string) => `/v1/access/tokens/${encodeURIComponent(id)}`;
const device = (code: string) => `/v1/access/oauth/devices/${encodeURIComponent(code.trim())}`;

export interface AuditFilter {
  grant?: string;
  product?: string;
  /** What it was about: this resource or anything under it (who touched it). */
  resource?: string;
  action?: string;
  decision?: string;
  source?: string;
  /** The person who did it (`usr_…`): their sessions' requests and their own tokens'. */
  user?: string;
  /** One MCP connection's rows (`conn_…`): an agent session end to end. */
  connection?: string;
  /** Rows before this time (unix ms); also the next page's start. */
  before?: number;
  /** Rows at or after this time (unix ms). */
  since?: number;
  limit?: number;
}

/** A day range picked on the audit page (`YYYY-MM-DD`, the viewer's own days) as the log's `since` and `before`: from the start of `from` to the end of `to`. */
export function auditDays(from?: string, to?: string): { since?: number; before?: number } {
  const day = (d: string | undefined, add: number) => {
    const m = d ? /^(\d{4})-(\d{2})-(\d{2})$/.exec(d) : null;
    return m ? new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]) + add).getTime() : undefined;
  };
  return { since: day(from, 0), before: day(to, 1) };
}

/** What a filter box names, as the log's id: the one thing whose name (a token's, or a person's handle, name or email) it is, ignoring case; else an id as typed (`tok_…`, `usr_…`); else why it names none. */
export function namedId(text: string, known: { id: string; names: (string | null | undefined)[] }[], what: string): { id?: string; problem?: string } {
  const t = text.trim();
  if (!t) return {};
  const hits = known.filter((k) => k.id === t || k.names.some((n) => n?.toLowerCase() === t.toLowerCase()));
  if (hits.length === 1) return { id: hits[0].id };
  if (hits.length > 1) return { problem: `${hits.length} ${what}s are named ${t}: pick one by its id` };
  if (/^[a-z]{2,6}_\S+$/.test(t)) return { id: t };
  return { problem: `No ${what} named ${t}` };
}

/** One principal that can do it (`GET /v1/access/reach`; docs/permissions.md, "Who can do X"). */
export interface ReachLine {
  kind: "operator" | "admin" | "person" | "everyone" | "token" | "oauth" | "machine_client" | "enterprise_app" | "workload";
  id: string;
  name: string;
  user?: string;
  handle?: string;
  /** `ask`: a person approves each request. */
  outcome: "allow" | "ask";
  /** The first of its rules with that effect. */
  rule?: Rule;
  /** A person's: the project and role that give it, or their own resource. */
  role?: { project: string; role: string } | { own: true };
  ask_otherwise?: boolean;
  /** Somebody else's: what it's called and its rules aren't told here. */
  private?: boolean;
  expires_at?: number;
  last_used_at?: number;
}

export interface Reach {
  product: string;
  resource: string | null;
  action: Action;
  lines: ReachLine[];
  total: number;
  /** The id to ask `after` for the next page. */
  next: string | null;
  /** How much of it this is: everyone, whoever reaches it through a project you're an admin of, or you. */
  seen: "everyone" | "project" | "own";
  /** Seen from a project: somebody reaches it some other way. */
  outside?: boolean;
  /** Set when the product decides people's own reach itself: they aren't listed. */
  people?: string;
  /** A guardrail refuses it: everyone it binds is left out. */
  never?: { index: number; text: string; entry: Never };
  /** An agents-only guardrail refuses it through MCP: nobody left out. */
  agents_never?: { index: number; text: string; entry: Never };
}

/** What gives a principal its reach, in words. */
export function reachWhy(l: ReachLine, names: PolicyNames = NO_NAMES): string {
  if (l.role && "role" in l.role) return `${l.role.role} in ${names.project(l.role.project) ?? l.role.project}`;
  if (l.role) return "their own";
  if (l.rule) return wholeRule(l.rule, names);
  if (l.ask_otherwise) return "asks for anything else";
  if (l.private) return "its rules are theirs to see";
  return "everything";
}

/** Where the audit log streams to (a SIEM): signed batches of new rows, in order. */
export interface AuditSink {
  id: string;
  /** `webhook`: roll's signed batches; `otlp`: OTLP/HTTP logs, a log record a row. */
  kind: "webhook" | "otlp";
  url: string;
  /** An `otlp` sink's collector headers, by name (their values are sealed and never returned). */
  headers: string[];
  /** `partial`: the collector took the last batch only in part (`error` says what it rejected). */
  status: "new" | "ok" | "partial" | "error";
  error: string | null;
  /** The last batch a collector took only in part, kept until a later one is taken whole. */
  last_partial_at: number | null;
  last_partial_rejected: number | null;
  /** When the last row it was sent happened. */
  cursor_at: number;
  delivered_at: number | null;
  created_at: number;
  created_by: string;
}

/** Where approvals are posted, and the chat user ids (Slack `U…`) the operator lets decide there. */
export interface ChatTarget {
  install: string;
  channel: string;
  approvers: string[];
  /** An approver's roll account: they decide as that person (they count toward the policy's approval rules). */
  people?: Record<string, string>;
}

/** Approvers as typed (`U0123=usr_ana, U0456`): the chat ids, and the accounts some are linked to. */
export function parseApprovers(text: string): { approvers: string[]; people: Record<string, string> } {
  const approvers: string[] = [];
  const people: Record<string, string> = {};
  for (const raw of text.split(/[\s,]+/).map((s) => s.trim().replace(/^@/, "")).filter(Boolean)) {
    const [id, user] = raw.split("=");
    if (!approvers.includes(id)) approvers.push(id);
    if (user) people[id] = user;
  }
  return { approvers, people };
}

/** The approvers as the form shows them (`U0123=usr_ana`). */
export const approversText = (c: Pick<ChatTarget, "approvers" | "people">) => c.approvers.map((a) => (c.people?.[a] ? `${a}=${c.people[a]}` : a)).join(", ");

/**
 * A machine client (docs/permissions.md, "Machine clients"): automation with no person that trades
 * a JWT its key signed, or a secret, for an hour's token held to its grant's rules.
 */
export interface MachineClient {
  client_id: string;
  signs_with_key: boolean;
  /** The identity it trusts (CI's own OIDC tokens), when that's its credential. */
  trusts?: TrustedIdentity | null;
  /** When it last got a token (Unix ms). */
  last_sign_in?: number | null;
  grant: Grant;
}

/** OIDC tokens a machine client trusts: from `issuer`, for `audience`, `sub` matching `subject`. */
export interface TrustedIdentity {
  issuer: string;
  audience?: string;
  subject: string;
  /** Other claims that must match, as roll secrets' identities take them: a name or a JSON
   *  pointer (`/realm_access/roles`) to a value or a `*` pattern; an array matches when any element does. */
  claims?: Record<string, string>;
  /** How many keys it pins (an issuer roll can't reach), in a listing. */
  pinned_keys?: number | null;
}

export const GITHUB_ISSUER = "https://token.actions.githubusercontent.com";

/**
 * GitHub Actions as a trusted identity: a repository's jobs, on one ref or in one environment
 * (GitHub's `sub`: `repo:<owner>/<repo>:ref:<ref>`, `…:environment:<name>`), or any of its jobs.
 */
export function githubIdentity(repo: string, ref = "", environment = ""): { identity: TrustedIdentity } | { problem: string } {
  const m = /^([A-Za-z0-9_.-]+)\/([A-Za-z0-9_.-]+)$/.exec(repo.trim());
  if (!m) return { problem: "The repository is owner/name" };
  const base = `repo:${m[1]}/${m[2]}`;
  const subject = environment.trim() ? `${base}:environment:${environment.trim()}` : ref.trim() ? `${base}:ref:${ref.trim()}` : `${base}:*`;
  return { identity: { issuer: GITHUB_ISSUER, subject } };
}

/** What a trusted identity is, in words: GitHub's repository and ref or environment, or its issuer. */
export function trustedLabel(t: TrustedIdentity): string {
  const gh = t.issuer === GITHUB_ISSUER && /^repo:([^:]+)(?::(ref|environment):(.+)|:\*)?$/.exec(t.subject);
  if (gh) return `GitHub Actions in ${gh[1]}${gh[2] === "ref" ? ` on ${gh[3]}` : gh[2] === "environment" ? ` (${gh[3]})` : ""}`;
  return `${t.issuer.replace(/^https:\/\//, "")}: ${t.subject}`;
}

/** The workflow step that trades a job's OIDC token for a roll token, masked, as `ROLL_TOKEN`. */
export function githubStep(clientId: string, tokenEndpoint: string): string {
  const audience = tokenEndpoint.replace(/\/v1\/access\/oauth\/token$/, "");
  return [
    "# the job needs: permissions: { id-token: write }",
    "- name: Sign in to roll",
    "  run: |",
    `    oidc=$(curl -sSf -H "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" "$ACTIONS_ID_TOKEN_REQUEST_URL&audience=${audience}" | jq -r .value)`,
    `    token=$(curl -sSf ${tokenEndpoint} -d grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer -d client_id=${clientId} --data-urlencode "assertion=$oidc" | jq -r .access_token)`,
    '    echo "::add-mask::$token"',
    '    echo "ROLL_TOKEN=$token" >> "$GITHUB_ENV"',
  ].join("\n");
}

export interface NewMachineClient extends Omit<NewGrant, "not_before" | "ask_otherwise"> {
  /** Its public key: none (and no identity), and roll makes a secret (shown once). */
  public_jwk?: Record<string, string> | null;
  /** The identity it trusts instead (CI's own OIDC tokens). */
  oidc?: TrustedIdentity | null;
}

/** A new machine client: its secret is in the answer this once, when it has no key. */
export interface MadeMachineClient {
  client_id: string;
  grant: Grant;
  token_endpoint: string;
  client_secret?: string;
  /** Set here, not by the API: it trusts GitHub Actions, so the panel shows the workflow step. */
  github?: boolean;
}

/**
 * A pasted public key as a JWK: a JWK as it is, or a PEM `PUBLIC KEY` (what `openssl pkey -pubout`
 * writes) for Ed25519 or P-256, whose encodings are a fixed prefix and then the key's bytes. The
 * API checks the key for real; this only turns a PEM into what it takes. RSA keys go as JWKs.
 */
export function publicJwk(text: string): { jwk: Record<string, string> } | { problem: string } {
  const t = text.trim();
  if (t.startsWith("{")) {
    try {
      const jwk = JSON.parse(t);
      return jwk && typeof jwk === "object" && !Array.isArray(jwk) ? { jwk } : { problem: "A JWK is a JSON object" };
    } catch {
      return { problem: "That JWK isn't valid JSON" };
    }
  }
  if (t.includes("PRIVATE KEY")) return { problem: "That's a private key: paste only its public part (openssl pkey -in key.pem -pubout)" };
  let der: Uint8Array;
  try {
    der = Uint8Array.from(atob(t.split("\n").filter((l) => !l.startsWith("-----")).join("").trim()), (c) => c.charCodeAt(0));
  } catch {
    return { problem: "Paste a PEM public key or a JWK" };
  }
  const url = (b: Uint8Array) => btoa(String.fromCharCode(...b)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const after = (prefix: number[], len: number) =>
    der.length === prefix.length + len && prefix.every((b, i) => der[i] === b) ? der.slice(prefix.length) : null;
  const ed = after([0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00], 32);
  if (ed) return { jwk: { kty: "OKP", crv: "Ed25519", x: url(ed) } };
  const ec = after([0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04], 64);
  if (ec) return { jwk: { kty: "EC", crv: "P-256", x: url(ec.slice(0, 32)), y: url(ec.slice(32)) } };
  return { problem: "An Ed25519 or P-256 PEM public key (for RSA, paste its JWK)" };
}

/**
 * An identity provider roll trusts to vouch for its people (docs/permissions.md, "Enterprise
 * identity providers"): an app trades the provider's ID-JAG for a token acting as the person.
 */
export interface EnterpriseIdp {
  issuer: string;
  /** Its keys pinned (a JWKS document), for a provider roll can't reach. */
  jwks?: string;
  /** `email` (verified, in one of `domains`) or `aud_sub` (the assertion names the `usr_…`). */
  matching?: "email" | "aud_sub";
  domains?: string[];
  /** Whether it may sign in roll's admins. */
  admins?: boolean;
  name?: string;
  /** A multi-tenant issuer's one tenant roll trusts (its assertions' `tenant`). */
  tenant?: string;
  /** The SSO connection that is this same provider (`sso_…`): its verified domains, as they are at each sign-in. */
  sso?: string;
  /** Added by Claude's express setup (its next one replaces it); kept as it is when the list is saved. */
  express?: boolean;
}

/** An app a trusted provider may vouch for: never its secret. */
export interface EnterpriseApp {
  client_id: string;
  name: string;
  rules: Rule[];
  signs_with_key: boolean;
  /** The Client ID Metadata Documents it presents as its client id (Claude's auto-connect): it signs with their keys, and roll holds no credential of it. */
  metadata?: string[];
  /** Providers besides Claude's issuer that may vouch for an app named by its documents (IdP-managed auto-connect). */
  issuers?: string[];
  /** Until when the secret before a rotation still works (Unix ms). */
  old_until?: number | null;
  /** Where its secret was found leaked: roll dropped it, and it signs in again once rotated. */
  leaked?: string | null;
  created_at: number;
}

export interface Enterprise {
  idps: EnterpriseIdp[];
  /** What the list of providers was when it was read, sent back with a change to it. */
  version?: string;
  apps: EnterpriseApp[];
  /** What a provider puts in an assertion's `aud`: roll's API URL. */
  audience: string;
  token_endpoint: string;
}

/**
 * People's SSO connection as an enterprise identity provider too (one provider, set up once): the
 * idps with it added, its issuer and verified domains coming from the connection (#252's `sso`).
 */
export function tieForAgents(idps: EnterpriseIdp[], c: { id: string; name: string; issuer: string }): EnterpriseIdp[] {
  if (idps.some((i) => i.sso === c.id)) return idps;
  return [...idps.filter((i) => i.issuer.replace(/\/$/, "") !== c.issuer.replace(/\/$/, "") || i.tenant), { issuer: c.issuer, name: c.name, matching: "email", sso: c.id }];
}

/** The idps without the one tied to SSO connection `id`. */
export function untieForAgents(idps: EnterpriseIdp[], id: string): EnterpriseIdp[] {
  return idps.filter((i) => i.sso !== id);
}

/** The trust-a-provider form as a provider, or what's wrong with it (the API checks it again). */
export function idpFromForm(f: { issuer: string; name: string; matching: "email" | "aud_sub"; domains: string; jwks: string; admins: boolean; tenant?: string; sso?: string }): { idp: EnterpriseIdp } | { problem: string } {
  const issuer = f.issuer.trim();
  if (!/^https:\/\/[^\s/]+/.test(issuer)) return { problem: "The issuer is an https URL" };
  const sso = f.sso?.trim() || undefined;
  // A provider tied to an SSO connection vouches for the domains a DNS record proved for it.
  const domains = sso ? [] : [...new Set(f.domains.split(/[\s,]+/).map((d) => d.trim().toLowerCase().replace(/^@/, "")).filter(Boolean))];
  const bad = domains.find((d) => !/^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(d));
  if (bad) return { problem: `${bad} isn't a domain` };
  if (f.matching === "email" && domains.length === 0 && !sso) return { problem: "Name the email domains it vouches for" };
  const jwks = f.jwks.trim();
  if (jwks) {
    try {
      const doc = JSON.parse(jwks);
      if (!Array.isArray(doc?.keys)) return { problem: "Pinned keys are a JWKS document ({\"keys\": [...]})" };
    } catch {
      return { problem: "The pinned keys aren't valid JSON" };
    }
  }
  return {
    idp: {
      issuer,
      matching: f.matching,
      ...(domains.length ? { domains } : {}),
      ...(jwks ? { jwks } : {}),
      ...(f.admins ? { admins: true } : {}),
      ...(f.name.trim() ? { name: f.name.trim() } : {}),
      ...(f.tenant?.trim() ? { tenant: f.tenant.trim() } : {}),
      ...(sso ? { sso } : {}),
    },
  };
}

export const accessApi = {
  me: () => call<Me>("GET", "/v1/access"),
  /** The operator's machine clients, newest first (a 403 for anyone else). */
  machineClients: () => call<MachineClient[]>("GET", "/v1/access/clients"),
  createMachineClient: (c: NewMachineClient) => call<MadeMachineClient>("POST", "/v1/access/clients", c),
  /** A new key (or, without one, a new secret, in the answer this once), keeping the id. */
  rotateMachineClient: (id: string, r: { public_jwk?: Record<string, string> | null; oidc?: TrustedIdentity | null; keep_old_for_s?: number }) =>
    call<{ grant: Grant; client_secret?: string }>("POST", `/v1/access/clients/${encodeURIComponent(id)}/rotate`, r),
  /** The operator's enterprise identity providers and apps (a 403 for anyone else). */
  enterprise: () => call<Enterprise>("GET", "/v1/access/enterprise"),
  /** Every trusted provider at once: the list replaces the old one, unless somebody saved since `version` (409 `moved`). Change it with `changeIdps`. */
  setIdps: (idps: EnterpriseIdp[], version?: string) => call<{ idps: EnterpriseIdp[]; version?: string }>("PUT", "/v1/access/enterprise/idps", { idps, version }),
  /** A new app: with no key, its secret is in the answer this once. */
  addEnterpriseApp: (a: { name: string; rules: Rule[]; public_jwk?: Record<string, string> | null; metadata?: string[]; issuers?: string[] }) =>
    call<EnterpriseApp & { client_secret?: string }>("POST", "/v1/access/enterprise/apps", a),
  /** A new name or rules: its people's connections take the rules at once. */
  updateEnterpriseApp: (id: string, c: { name?: string; rules?: Rule[] }) => call<EnterpriseApp>("PATCH", `/v1/access/enterprise/apps/${encodeURIComponent(id)}`, c),
  /** A new key, or a new secret in the answer this once; the old secret kept a while or stopped now. */
  rotateEnterpriseApp: (id: string, r: { public_jwk?: Record<string, string> | null; keep_old_for_s?: number }) =>
    call<EnterpriseApp & { client_secret?: string }>("POST", `/v1/access/enterprise/apps/${encodeURIComponent(id)}/rotate`, r),
  /** Removes an app and revokes every person's connection to it. */
  removeEnterpriseApp: (id: string) => call<{ revoked: number }>("DELETE", `/v1/access/enterprise/apps/${encodeURIComponent(id)}`),
  catalog: () => call<Catalog>("GET", "/v1/access/catalog"),
  /** A page of tokens and connections, newest first, filtered on the server. */
  tokens: (q: TokenQuery = {}) => call<TokenPage>("GET", tokenListPath(q)),
  /** A page of one person's tokens, connections and machine clients (revoked ones too), for People. */
  tokensOf: (user: string, q: TokenQuery = {}) => call<TokenPage>("GET", tokenListPath({ ...q, user })),
  /** Cut a person off at once (an admin's): every token, connection and machine client of theirs
   *  revoked, their pending approvals closed, their sessions ended (unless `sessions: false`), their
   *  sign-ins to upstream MCP servers, their roll code tokens and their agent machines' links. Safe
   *  to call again. */
  revokePerson: (user: string, why: string, sessions = true) => call<PersonRevoked>("POST", `/v1/access/people/${encodeURIComponent(user)}/revoke`, { why, sessions }),
  /** A step-up's proposal, the signed-in person's own (an error for anyone else's). */
  stepUp: (id: string) => call<StepUp>("GET", `/v1/access/oauth/step-ups/${encodeURIComponent(id)}`),
  /** A page of workload tokens (they're not in `tokens`). */
  workloads: (q: TokenQuery = {}) => call<TokenPage>("GET", tokenListPath({ ...q, kind: "workload" })),
  token: (id: string) => call<Grant>("GET", token(id)),
  /** The token is in the answer this once. */
  create: (g: NewGrant) => call<{ grant: Grant; token: string }>("POST", "/v1/access/tokens", g),
  update: (id: string, patch: Partial<NewGrant>) => call<Grant>("PATCH", token(id), patch),
  revoke: (id: string) => call<Grant>("DELETE", token(id)),
  /** The live tokens that need attention, each with its findings and their fixes. */
  checkup: () => call<CheckupAnswer>("GET", "/v1/access/checkup"),
  /** Who can do one action on one resource, a page by id (an admin's; a person gets their own lines). */
  whoCan: (q: { product: string; resource?: string; action: Action; environment?: string; index?: string; limit?: number; after?: string }) =>
    call<Reach>("GET", `/v1/access/reach${query(q)}`),
  activity: (days = 7) => call<Activity>("GET", `/v1/access/activity?days=${days}`),
  /** The caller's newest `n` alerts, newest first (`?last=`: a person's are their own). */
  latestAlerts: async (n = 20) => (await call<{ events: Alert[] }>("GET", `/v1/access/alerts?last=${n}`)).events.slice().reverse(),
  /** The networks it's been used from (/24s and /48s), newest first. */
  networks: (id: string) => call<{ network: string; first_at: number; last_at: number }[]>("GET", `${token(id)}/networks`),
  /** What an agent connected with this token is offered over MCP (`tools/list`, `prompts/list`). */
  agentSees: (id: string) => call<AgentSees>("GET", `${token(id)}/tools`),
  /** Take back what an approval allowed it for a while (and the approval, if unused). */
  forget: (id: string, approval: string) => call<Grant>("DELETE", `${token(id)}/temporary/${encodeURIComponent(approval)}`),
  /** Its rules narrowed to what its allowed requests used in the last `days` (never wider): a proposal. */
  tighten: (id: string, days?: number) => call<Tightened>("GET", `${token(id)}/tighten${query({ days })}`),
  /** Apply it, made again now, if its rules are still `from` (else 409: look again). */
  applyTighten: (id: string, from: Rule[], days?: number) => call<Grant>("POST", `${token(id)}/tighten`, { from, days }),
  /** A new secret, the same rules; the old one stops at once. Shown this once. */
  /** A new secret; `keepOldS`: the old one keeps working that long (at most a week), as Stripe's roll key. */
  rotate: (id: string, keepOldS?: number) => call<{ grant: Grant; token: string }>("POST", `${token(id)}/rotate`, keepOldS ? { keep_old_for_s: keepOldS } : {}),
  /** An admin decides a person's pending token: approved it works, denied it's revoked. */
  approveToken: (id: string) => call<Grant>("POST", `${token(id)}/approve`),
  denyToken: (id: string) => call<Grant>("POST", `${token(id)}/deny`),
  /** Stop it now, everything kept (401 `suspended`): an admin, or its owner or sponsor. */
  suspend: (id: string, note?: string) => call<Grant>("POST", `${token(id)}/suspend`, note ? { note } : {}),
  /** Let it work again (an admin's suspension, or its sponsor's offboarding, is an admin's to lift). */
  resume: (id: string) => call<Grant>("POST", `${token(id)}/resume`),
  /** An admin names who answers for a grant no person owns (a person who can sign in). */
  setSponsor: (id: string, sponsor: string) => call<Grant>("PUT", `${token(id)}/sponsor`, { sponsor }),
  /** Its sponsor's access review: it still needs what it has. */
  confirmReview: (id: string) => call<Grant>("POST", `${token(id)}/confirm`),
  /** What the evaluator would decide for a request, without running it (`token`: the operator asks for one). */
  check: (method: string, path: string, opts: { body?: unknown; token?: string } = {}) =>
    call<{ decision: "allow" | "ask" | "deny"; product?: string; action?: Action; resource?: string | null; route?: string; why?: string; rule?: DecidedBy | null; code?: "policy_never"; guardrail?: { index: number; text: string; entry: Never } }>(
      "POST",
      "/v1/access/check",
      { method, path, ...opts },
    ),
  /** Replay the last `days` of requests against a proposed change (an admin's; changes nothing). */
  simulate: (change: SimulateChange, days?: number) => call<Simulation>("POST", "/v1/access/simulate", { ...change, ...(days ? { days } : {}) }),
  ...approvalsApi,
  /** Start a fresh second factor for approving `id` (one that takes it): a passkey challenge bound to that approval, or a code. */
  startFactor: (id: string) => call<FactorStart>("POST", `${approval(id)}/factor`),
  audit: (f: AuditFilter = {}) => call<AuditEvent[]>("GET", `/v1/access/audit${query(f)}`),
  /** The log as CSV (a spreadsheet) or JSON lines (a log tool), for a download. */
  auditExport: async (f: AuditFilter = {}, format: "csv" | "jsonl" = "csv") => {
    const res = await fetch(apiUrl(`/v1/access/audit${query({ ...f, format })}`), withSession({ headers: apiHeaders(), cache: "no-store" }));
    if (!res.ok) throw new Error(`${res.status} ${res.statusText}`);
    return res.blob();
  },
  /** The operator's rules for every token: at most `max_days`, and whether every token expires. */
  sinks: () => call<AuditSink[]>("GET", "/v1/access/audit/sinks"),
  /** A webhook's answer has its signing secret, shown once; an `otlp` sink's has none. */
  addSink: (url: string, from_start = false, otlp?: { headers: Record<string, string> }) =>
    call<{ sink: AuditSink; secret: string | null }>("POST", "/v1/access/audit/sinks", otlp ? { kind: "otlp", url, from_start, headers: otlp.headers } : { url, from_start }),
  retrySink: (id: string) => call<null>("POST", `/v1/access/audit/sinks/${encodeURIComponent(id)}/retry`),
  /** An admin skips the batch a failed sink holds: its receiver never gets those rows. */
  skipSink: (id: string) => call<{ skipped: number }>("POST", `/v1/access/audit/sinks/${encodeURIComponent(id)}/skip`),
  removeSink: (id: string) => call<null>("DELETE", `/v1/access/audit/sinks/${encodeURIComponent(id)}`),
  policy: () => call<Policy>("GET", "/v1/access/policy"),
  setPolicy: (p: Policy) => call<Policy>("PUT", "/v1/access/policy", p),
  /** Where approvals are posted (Slack through roll code's chat ops), or `{chat: null}`. */
  notify: () => call<{ chat: ChatTarget | null }>("GET", "/v1/access/notify"),
  setNotify: (chat: ChatTarget | null) => call<{ chat: unknown }>("PUT", "/v1/access/notify", { chat }),
  client: (id: string) => call<OAuthClient>("GET", `/v1/access/oauth/clients/${encodeURIComponent(id)}`),
  /** The consent screen's answer: where to send the browser (the client's redirect, with a code). */
  authorize: (c: Consent) => call<{ redirect: string }>("POST", "/v1/access/oauth/authorize", c),
  /** A device's request by the code its person typed (any case, with or without the dash). */
  device: (code: string) => call<DeviceRequest>("GET", device(code)),
  allowDevice: (code: string, a: Allowed) => call<{ grant_id: string; pending: boolean }>("POST", device(code), a),
  denyDevice: (code: string) => call<null>("DELETE", device(code)),
  /** A search cluster's indices by name (search's own route; it wakes the cluster), for the builder. */
  /** Each product's tool count and context cost, for the connect panel (counts only). */
  toolsetCosts: () => call<ToolsetCosts>("GET", "/v1/mcp/toolsets"),
  searchIndices: (cluster: string) => call<{ index: string }[]>("GET", `/v1/search/clusters/${encodeURIComponent(cluster)}/indices`),
  /** A secrets project's encryption keys by name (secrets' own route), for the builder. */
  encryptionKeys: (project: string) => call<{ name: string }[]>("GET", `/v1/secrets/projects/${encodeURIComponent(project)}/transit`),
};

// ── pure helpers (tested in access-api.test.ts) ──

/** A page of the token list (`GET /v1/access/tokens`; docs/permissions.md, "Listing tokens"). */
export interface TokenPage {
  tokens: Grant[];
  /** The cursor of the page after this one; null on the last. */
  next: string | null;
}

/** A grant's state as the list filters it: `live` works now, `suspended` is stopped until resumed. */
export type TokenState = "live" | "suspended" | "revoked" | "expired";

/** What the token list is asked for: every field is the server's filter, combined. */
export interface TokenQuery {
  /** A substring of the name, id or hint. */
  q?: string;
  /** Exactly this hint (`rlt_…a1b2`): a pasted token's, never the token. */
  hint?: string;
  user?: string;
  status?: TokenState[];
  product?: string;
  resource?: string;
  kind?: "workload";
  /** Only those inside this org (`org_…` or its name), whoever's: its owners' and admins' view. */
  org?: string;
  /** Rows a page (the server's 500 when absent, at most 1,000). */
  limit?: number;
  after?: string;
}

/** What the access page's token list shows (revoked and expired ones are in its fold). */
export const ACTIVE_TOKENS: TokenState[] = ["live", "suspended"];

/** The token list's path for `q`, as the access page asks it (and prefetches it). */
export function tokenListPath(q: TokenQuery = {}): string {
  return `/v1/access/tokens${query({ ...q, status: q.status?.join(",") })}`;
}

/** A pasted roll secret's hint (its prefix and last four, as lists show it); null for anything else. */
/** A roll secret's prefix (`roll_auth::credentials::SECRET_PREFIXES`: `rlt_`, `rlo_`, … `rlph_`,
 * `rlmc_`, `rpb_`) and its characters (lowercase base32). */
const SECRET_RUN = /\b(?:rl[a-z]{1,2}|rpb)_[a-z2-7]{8,}/g;
const WHOLE_SECRET = /\b((?:rl[a-z]{1,2}|rpb)_[a-z2-7]{30,})\b/;

/** The hint of a whole secret found anywhere in `typed` (a config line, `Bearer …`, quoted), as
 * roll stores it (`rlt_…wxyz`); `null` when there's none. */
export function hintOf(typed: string): string | null {
  const m = WHOLE_SECRET.exec(typed);
  if (!m) return null;
  const t = m[1];
  return `${t.slice(0, t.indexOf("_") + 1)}…${t.slice(-4)}`;
}

/**
 * What the list's search box asks the server: a whole secret pasted in, alone or in a line of a
 * config, becomes its hint here, in the browser, so a token found in a config finds its row; any
 * other run of a secret's characters after a roll prefix (a cut-off paste) is dropped to its prefix.
 * No part of a secret is ever sent. Anything else is a substring of a name, id or hint.
 */
export function tokenSearch(typed: string): Pick<TokenQuery, "q" | "hint"> {
  const t = typed.trim();
  if (!t) return {};
  const hint = hintOf(t);
  if (hint) return { hint };
  const q = t.replace(SECRET_RUN, (run) => run.slice(0, run.indexOf("_") + 1)).trim();
  return q ? { q } : {};
}

/**
 * A preset's rules for a project. `"*"` is every project, picked by the person. With nothing
 * picked, a preset that needs a project has no rules yet, never every resource.
 */
export function presetRules(p: Preset, project?: string): Rule[] {
  if (!project && needsProject(p)) return [];
  return p.rules.map((r) => ({
    ...r,
    resources: r.resources === "project" ? (project && project !== "*" ? [{ project }] : "*") : r.resources,
  }));
}

/** Whether a preset needs a project to mean what it says: as the server says, or by its rules. The command line's own mean everywhere. */
export const needsProject = (p: Preset) => p.needs_project ?? (!p.cli_only && p.rules.some((r) => r.resources === "project"));

/** What's still missing before rules allow anything: `preset` is the builder's, `null` once edited. */
export function rulesMissing(rules: Rule[], preset: string | null | undefined, presets: Preset[]): string | null {
  if (rules.length) return null;
  return presets.some((p) => p.id === preset && needsProject(p)) ? "Pick a project" : "Choose what it may do";
}

/** A preset in one text, for a prompt or another place with no room for its lines. */
export const presetText = (p: Preset) => [p.description, p.asks && `Asks you first: ${p.asks}.`, p.never_asks && `Never asks you first, ${p.never_asks}.`, p.cannot && `Can't ${p.cannot}.`].filter(Boolean).join(" ");

/** Every product a rule can name ("*" first). */
export const PRODUCTS = Object.keys(PRODUCT_NAMES);

export const ACTION_HELP: Record<Action, string> = {
  read: "See names, sizes and settings",
  write: "Create and change",
  delete: "Delete, drop, restore over",
  reveal: "Open rows, files and messages, and see passwords",
  deploy: "Land on main, deploy to production",
  admin: "Manage keys, users, settings and tokens",
  scan: "Ask whether text holds a secret value, never see one (roll secrets' pre-receive hook)",
};

/** "Postgres · read, write, delete (ask) · in project prj_x · development". */
export function describeRule(r: Rule, projectName: (id: string) => string = (id) => id, resourceName: (product: string, id: string) => string = (_, id) => id): string {
  const actions = ACTIONS.filter((a) => r.actions[a]).map((a) => (r.actions[a] === "ask" ? `${a} (ask)` : a));
  const where =
    r.resources === "*"
      ? "all resources"
      : r.resources
          .map((s) => ("project" in s ? `project ${projectName(s.project)}` : s.index ? `${resourceName(r.product, s.id)} ${SUB_RESOURCES[r.product] ?? "parts"} ${s.index}` : resourceName(r.product, s.id)))
          .join(", ");
  const parts = [productName(r.product), actions.join(", ") || "nothing", where];
  if (r.environments?.length) parts.push(r.environments.join(", "));
  if (r.unprotected) parts.push("environments that aren't protected");
  if (r.paths?.length) parts.push(r.paths.join(", "));
  if (r.keys?.length) parts.push(`keys ${r.keys.join(", ")}`);
  if (r.hours) parts.push(`only ${describeHours(r.hours)}`);
  if (r.quota) parts.push(`at most ${Object.entries(r.quota).map(([a, n]) => `${n} ${a}`).join(", ")} a day`);
  if (r.within) parts.push(`only within constraint set ${r.within}`);
  return parts.join(" · ");
}

/** The strongest action a grant allows anywhere, for its badge. Opening what's stored destroys nothing, so it has a word of its own. */
export function reach(g: Pick<Grant, "rules">): "read only" | "can open what's stored" | "can change things" | "can destroy or ship" {
  const all = g.rules.flatMap((r) => Object.keys(r.actions) as Action[]);
  if (all.some((a) => a === "delete" || a === "deploy" || a === "admin")) return "can destroy or ship";
  if (all.some((a) => a === "write")) return "can change things";
  if (all.includes("reveal")) return "can open what's stored";
  return "read only";
}

export type GrantStatus = "active" | "revoked" | "expired";

/** When a live token starts working, if that's still ahead. */
export const startsLater = (g: Pick<Grant, "not_before">, now = Date.now()): number | null => (g.not_before && g.not_before > now ? g.not_before : null);

export function statusOf(g: Pick<Grant, "revoked_at" | "expires_at">, now = Date.now()): GrantStatus {
  if (g.revoked_at) return "revoked";
  if (g.expires_at !== null && g.expires_at <= now) return "expired";
  return "active";
}

/** Live tokens that expire within `days`, soonest first (GitHub mails a week before). */
export function expiringSoon<G extends Pick<Grant, "revoked_at" | "expires_at">>(grants: G[], now = Date.now(), days = 7): G[] {
  const until = now + days * 86_400_000;
  return grants
    .filter((g) => statusOf(g, now) === "active" && g.expires_at !== null && g.expires_at <= until)
    .sort((a, b) => (a.expires_at ?? 0) - (b.expires_at ?? 0));
}

/** Expiry choices in the builder, in ms from now (null: never). */
export const EXPIRIES: { label: string; ms: number | null }[] = [
  { label: "7 days", ms: 7 * 86_400_000 },
  { label: "30 days", ms: 30 * 86_400_000 },
  { label: "90 days", ms: 90 * 86_400_000 },
  { label: "1 year", ms: 365 * 86_400_000 },
  { label: "Never", ms: null },
];

/** The lifetimes a new token may pick under the token policy: none past `max_days` (its exact
 *  length is offered when no preset matches it), and never "Never" while tokens must expire. */
export function expiriesUnder(p: Pick<Policy, "max_days" | "require_expiry"> | null): { label: string; ms: number | null }[] {
  const max = p?.max_days ? p.max_days * 86_400_000 : null;
  const kept = EXPIRIES.filter((x) => (x.ms === null ? max === null && !p?.require_expiry : max === null || x.ms <= max));
  if (max !== null && !kept.some((x) => x.ms === max)) kept.push({ label: `${p!.max_days} days (the policy's longest)`, ms: max });
  return kept.sort((a, b) => (a.ms ?? Infinity) - (b.ms ?? Infinity));
}

/** Checked CIDR-ish entries (`10.0.0.0/8`, `203.0.113.4`, `2001:db8::/32`); the API checks for real. */
/** The most requests a minute a token may be allowed (roll-access's `MAX_RATE`). */
export const MAX_RATE = 100_000;

/** A typed requests-a-minute limit: empty is none. */
export function parseRate(text: string): { rate: number | null; problem?: string } {
  const t = text.trim();
  if (!t) return { rate: null };
  const n = Number(t);
  if (!Number.isInteger(n) || n < 1 || n > MAX_RATE) return { rate: null, problem: `Requests a minute is a whole number from 1 to ${MAX_RATE.toLocaleString("en")}` };
  return { rate: n };
}

export function ipProblems(list: string[]): string[] {
  const ok = (s: string) => /^[0-9a-fA-F:.]+(\/\d{1,3})?$/.test(s) && (s.includes(".") || s.includes(":"));
  return list.filter((s) => !ok(s)).map((s) => `${s} isn't an address or CIDR`);
}

// ── connecting clients ──

export const CLIENTS = ["claude-code", "cursor", "vscode", "claude-ai", "codex", "other"] as const;

/**
 * A one-click install for clients that take one (Cursor's and VS Code's deep links), as Supabase's,
 * Linear's and Stripe's MCP pages offer: the server's URL only, so the client signs in with OAuth
 * and the person chooses what it may do. Never with a token in it: a link lands in the browser's
 * history and the OS's handlers.
 */
export function installLink(client: McpClient, url: string): { href: string; label: string } | null {
  if (client === "cursor") {
    const config = btoa(JSON.stringify({ url }));
    return { href: `cursor://anysphere.cursor-deeplink/mcp/install?name=roll&config=${encodeURIComponent(config)}`, label: "Add to Cursor" };
  }
  if (client === "vscode") {
    return { href: `vscode:mcp/install?${encodeURIComponent(JSON.stringify({ name: "roll", type: "http", url }))}`, label: "Install in VS Code" };
  }
  return null;
}
export type McpClient = (typeof CLIENTS)[number];

export const CLIENT_NAMES: Record<McpClient, string> = {
  "claude-code": "Claude Code",
  cursor: "Cursor",
  vscode: "VS Code",
  "claude-ai": "Claude.ai & Desktop",
  codex: "Codex",
  other: "Any MCP client",
};

/** One product's tools as `GET /v1/mcp/toolsets` counts them (the whole list, no narrowing). */
export type ToolsetCost = { product: string; tools: number; read_only: number; context_tokens: number };
/** One area of a product's toolset (`apps.observe`): its own tools and the lookups every area lists. */
export type ToolsetArea = { toolset: string; tools: number; read_only: number; context_tokens: number };
/** Every product's costs, each area's, and search mode's own tools (`?tools=search`: find, run read-only, run). */
export type ToolsetCosts = { products: ToolsetCost[]; areas?: ToolsetArea[]; search?: Omit<ToolsetCost, "product"> };

/**
 * Tools a client can take in one request. VS Code: 128, its own built-in tools included (its
 * docs, "Use tools with agents"). Cursor: reported to drop tools past about 40.
 */
export const CLIENT_TOOL_LIMIT: Partial<Record<McpClient, { tools: number; note: string }>> = {
  vscode: { tools: 128, note: "VS Code refuses a chat request with more than 128 tools, its own built-in ones included" },
  cursor: { tools: 40, note: "Cursor is reported to drop tools past about 40" },
};

/**
 * What a choice of toolsets lists (none picked: every product; the access tools always). In search
 * mode (`search` given) the products' tools are behind search mode's own instead.
 */
export function toolsetCost(costs: ToolsetCost[], picked: string[], readonly: boolean, search?: Omit<ToolsetCost, "product">, areas: ToolsetArea[] = []): { tools: number; tokens: number } {
  const listed = [
    ...costs.filter((c) => c.product === "access" || (!search && (picked.length === 0 || picked.includes(c.product)))),
    // A picked area (`apps.observe`) by its own cost. Two of one product's areas each count the
    // lookups they share: a little over, never under, for a client's limit.
    ...(search ? [] : areas.filter((a) => picked.includes(a.toolset)).map((a) => ({ ...a, product: a.toolset }))),
    ...(search ? [{ product: "search mode", ...search }] : []),
  ];
  const tools = listed.reduce((n, c) => n + (readonly ? c.read_only : c.tools), 0);
  // Read-only lists fewer tools: their share of the product's cost, near enough.
  const tokens = listed.reduce((n, c) => n + (readonly && c.tools ? Math.round((c.context_tokens * c.read_only) / c.tools) : c.context_tokens), 0);
  return { tools, tokens };
}

/** A product's areas in the costs (`apps` → observe, deploy, …), in the server's order. */
export function areasOf(costs: ToolsetCosts, product: string): string[] {
  return (costs.areas ?? []).map((a) => a.toolset).filter((t) => t.startsWith(`${product}.`)).map((t) => t.slice(product.length + 1));
}

/** Whether a product, or any of its areas, is picked. */
export const productPicked = (picked: string[], product: string) => picked.some((p) => p === product || p.startsWith(`${product}.`));

/**
 * Picking an area of a product (`null`: the whole product). An area replaces the whole product;
 * un-picking its last area brings the whole product back, so a product that's on lists something.
 */
export function pickArea(picked: string[], product: string, area: string | null): string[] {
  const others = picked.filter((p) => p !== product && !p.startsWith(`${product}.`));
  if (area === null) return [...others, product];
  const id = `${product}.${area}`;
  const areas = picked.filter((p) => p.startsWith(`${product}.`));
  const next = areas.includes(id) ? areas.filter((a) => a !== id) : [...areas, id];
  return next.length ? [...others, ...next] : [...others, product];
}

/** The MCP server's address for an API base. */
export const mcpUrl = (api: string = ROLL_API) => `${api.replace(/\/+$/, "")}/v1/mcp`;

/** How to connect a client: OAuth by default (no secret in the config), a bearer token with one. */
/** How a connection narrows what the server offers it (docs/mcp.md). */
export type McpMode = {
  /** Only tools that read are listed and run (the token's rules still decide). */
  readonly?: boolean;
  /** A search tool and two run tools instead of the whole list (`?tools=search`). */
  search?: boolean;
  /** Text written by people who can't push to a repo is withheld from the agent (`?lockdown=1`). */
  lockdown?: boolean;
};

/** The MCP URL listing only these products' tools (`?toolsets=`; none: every product's), in a mode. */
export function withToolsets(url: string, products: string[], mode: McpMode = {}): string {
  if (products.length === 0 && !mode.readonly && !mode.search && !mode.lockdown) return url;
  const u = new URL(url);
  if (products.length > 0) u.searchParams.set("toolsets", [...products].sort().join(","));
  if (mode.readonly) u.searchParams.set("readonly", "1");
  if (mode.search) u.searchParams.set("tools", "search");
  if (mode.lockdown) u.searchParams.set("lockdown", "1");
  return u.toString().replace(/%2C/g, ",");
}

/**
 * Whether `uri` is one of a client's redirects: the same string, or a loopback one on another port
 * (RFC 8252 7.3): a native app listens where it can. The same rule as roll-access's.
 */
export function redirectRegistered(uris: string[], uri: string): boolean {
  if (uris.includes(uri)) return true;
  const loopback = (s: string) => {
    try {
      const u = new URL(s);
      const host = u.hostname.replace(/^\[|\]$/g, "");
      return u.protocol === "http:" && !u.username && !u.password && (host === "localhost" || /^127\./.test(host) || host === "::1") ? u : null;
    } catch {
      return null;
    }
  };
  const asked = loopback(uri);
  if (!asked || asked.hash) return false;
  return uris.some((r) => {
    const v = loopback(r);
    return v !== null && v.hostname === asked.hostname && v.pathname === asked.pathname && v.search === asked.search;
  });
}

/** A word as a shell reads it: a URL with a query (`?`, `&`) quoted, so `&` doesn't end the command. */

export function mcpConfig(client: McpClient, url: string, token?: string): { lang: "sh" | "json" | "toml" | "text"; text: string } {
  const header = token ? `Bearer ${token}` : undefined;
  const server = (typed: boolean) => {
    const s: Record<string, unknown> = typed ? { type: "http", url } : { url };
    if (header) s.headers = { Authorization: header };
    return JSON.stringify({ mcpServers: { roll: s } }, null, 2);
  };
  switch (client) {
    case "claude-code":
      return { lang: "sh", text: `claude mcp add --transport http roll ${shellWord(url)}${header ? ` --header "Authorization: ${header}"` : ""}` };
    case "cursor":
      return { lang: "json", text: server(false) };
    case "vscode":
      // VS Code 1.146's own files (its .vscode/mcp.json goes in February 2027).
      return { lang: "json", text: server(true) };
    case "codex":
      return {
        lang: "toml",
        text: header
          ? `[mcp_servers.roll]\nurl = "${url}"\nbearer_token_env_var = "ROLL_TOKEN"`
          : `[mcp_servers.roll]\nurl = "${url}"\n# then: codex mcp login roll`,
      };
    case "claude-ai":
      return { lang: "text", text: `Settings → Connectors → Add custom connector\nName: roll\nURL: ${url}` };
    case "other":
      return { lang: "json", text: server(true) };
  }
}

/** Where each client's config goes. */
export const CLIENT_WHERE: Record<McpClient, string> = {
  "claude-code": "Run in a terminal. Claude Code opens the browser for you to approve the connection.",
  cursor: "~/.cursor/mcp.json (or .cursor/mcp.json in a project). Cursor asks you to sign in.",
  vscode: "~/.copilot/mcp-config.json (or .mcp.json at a workspace's root, with no token in it). VS Code asks you to sign in.",
  "claude-ai": "Claude.ai and Claude Desktop connect with OAuth: you approve the connection here.",
  codex: "~/.codex/config.toml.",
  other: "Streamable HTTP. OAuth 2.1 with dynamic registration, or Authorization: Bearer with a token.",
};

/** The same where the config has a token in it: nobody signs in, and the file is a secret. */
const WHERE_WITH_TOKEN: Record<McpClient, string> = {
  "claude-code": "Run in a terminal. The token is in the command, so there's nothing to sign in to.",
  cursor: "~/.cursor/mcp.json. The token is in it, so don't put it in a project's file that others get.",
  vscode: "~/.copilot/mcp-config.json. The token is in it, so don't put it in a workspace's .mcp.json.",
  "claude-ai": "Claude.ai and Claude Desktop take no token: they sign in with OAuth, and you approve the connection here.",
  codex: "~/.codex/config.toml. Codex reads the token from ROLL_TOKEN in your environment.",
  other: "Streamable HTTP. The token goes in the Authorization header.",
};
export const clientWhere = (client: McpClient, token?: string): string => (token ? WHERE_WITH_TOKEN : CLIENT_WHERE)[client];

// ── OAuth consent (the dashboard's /oauth/authorize) ──

export interface AuthorizeRequest {
  client_id: string;
  redirect_uri: string;
  code_challenge: string;
  code_challenge_method: string;
  state?: string;
  resource?: string;
  scope?: string;
  response_type: string;
}

/**
 * The authorization request from `/oauth/authorize`'s query, or what's wrong with it. Errors
 * that can be sent back to a verified redirect are the API's to judge; these are the ones the
 * page shows (RFC 6749 §4.1.2.1: never redirect to an unchecked URI).
 */
export function parseAuthorize(search: Record<string, unknown>): AuthorizeRequest | { error: string } {
  const get = (k: string) => (typeof search[k] === "string" ? (search[k] as string) : undefined);
  const r = {
    client_id: get("client_id") ?? "",
    redirect_uri: get("redirect_uri") ?? "",
    code_challenge: get("code_challenge") ?? "",
    code_challenge_method: get("code_challenge_method") ?? "S256",
    state: get("state"),
    resource: get("resource"),
    scope: get("scope"),
    response_type: get("response_type") ?? "",
  };
  if (!r.client_id || !r.redirect_uri) return { error: "The request names no client or redirect." };
  if (r.response_type !== "code") return { error: "Only the authorization code flow is supported (response_type=code)." };
  if (!r.code_challenge || r.code_challenge_method !== "S256") return { error: "The client must use PKCE with S256." };
  return r;
}

/** Presets a client's `scope` never preselects: the person picks them on purpose. */
const NEVER_PRESELECTED = new Set(["full"]);

/**
 * The preset a client's `scope` asks for (the first known one), else the agent preset. A client
 * can't preselect full access: anyone can register a client, so what it asks for is a hint.
 */
export function presetFor(scope: string | undefined, presets: Preset[]): Preset | undefined {
  const asked = (scope ?? "").split(/\s+/).filter((s) => s && !NEVER_PRESELECTED.has(s));
  return presets.find((p) => asked.includes(p.id)) ?? presets.find((p) => p.id === "agent") ?? presets[0];
}

/**
 * What `roll login`'s page starts from: the preset it asks for, else "Ask me first". `here`: the
 * answer goes back to this very computer. A code can be sent to anybody, so with one it never
 * starts from "Works as you", whatever was asked (the server holds that too).
 */
export function cliPreset(scope: string | undefined, presets: Preset[], here: boolean): Preset | undefined {
  const may = here ? presets : presets.filter((p) => p.id !== "as-you");
  const known = (scope ?? "").split(/\s+/).some((s) => may.some((p) => p.id === s));
  return presetFor(known ? scope : "developer", may);
}

/** An error back to the client (the redirect was registered and the request came from it). */
export function denyRedirect(redirect: string, state?: string, issuer?: string, why = "The user denied the request"): string {
  const u = new URL(redirect);
  u.searchParams.set("error", "access_denied");
  u.searchParams.set("error_description", why);
  if (state) u.searchParams.set("state", state);
  // RFC 9207: every authorization response names roll's issuer (its metadata says so), a denial too.
  if (issuer) u.searchParams.set("iss", issuer.replace(/\/+$/, ""));
  return u.toString();
}

// ── the permission builder's model ──

/** What the builder edits: a product × action matrix, applied to every resource or one project. */
export interface Draft {
  /** Product ("*" for every product) → its actions. */
  matrix: Record<string, Partial<Record<Action, Effect>>>;
  project: string | null;
  environments: string[];
  /** Product → only these resources (its ids), instead of the project or every resource. */
  ids: Record<string, string[]>;
  /** The secrets rule's keys: only these, never a folder as a whole. */
  keys?: string[];
  /** Every rule only during this window. */
  hours?: Hours;
  /** Each rule's daily quota, on the actions it allows. */
  quota?: Quota;
}

export const emptyDraft = (): Draft => ({ matrix: {}, project: null, environments: [], ids: {} });

const onlyIds = (r: Rule): string[] | null =>
  r.resources !== "*" && r.resources.length > 0 && r.resources.every((s) => "id" in s) ? r.resources.map((s) => ("id" in s ? selectorText(s) : "")) : null;

/**
 * The matrix for some rules, when they fit it (every rule on all resources or the same one
 * project, with the same environments and no paths); else null, and the builder shows them as
 * they are.
 */
export function draftOf(rules: Rule[]): Draft | null {
  const d = emptyDraft();
  if (rules.length === 0) return d;
  // Every rule shares the environments (and hours) and has no paths, `unprotected` or `within` (the
  // matrix can't hold them, and dropping one would widen the rule); a product's rule may name its
  // own resources (ids); the others share one place (everything, or one project).
  const envs = (r: Rule) => JSON.stringify([r.environments ?? [], r.hours ?? null]);
  if (new Set(rules.map(envs)).size !== 1 || rules.some((r) => r.paths?.length || r.unprotected || r.within)) return null;
  d.environments = rules[0].environments ?? [];
  if (rules[0].hours) d.hours = rules[0].hours;
  // One count per action, the same on every rule that allows it.
  for (const r of rules) {
    for (const [a, n] of Object.entries(r.quota ?? {}) as [Action, number][]) {
      if (d.quota?.[a] !== undefined && d.quota[a] !== n) return null;
      d.quota = { ...d.quota, [a]: n };
    }
  }
  if (d.quota && rules.some((r) => JSON.stringify(r.quota ?? {}) !== JSON.stringify(quotaOn(d.quota, r.actions) ?? {}))) return null;
  const placed = rules.filter((r) => onlyIds(r) === null);
  if (new Set(placed.map((r) => JSON.stringify(r.resources))).size > 1) return null;
  const res = placed[0]?.resources;
  if (res && res !== "*") {
    if (res.length !== 1 || !("project" in res[0])) return null;
    d.project = res[0].project;
  }
  // Keys narrow the one secrets rule.
  const keyed = rules.filter((r) => r.keys?.length);
  if (keyed.some((r) => r.product !== "secrets") || (keyed.length && rules.filter((r) => r.product === "secrets").length !== 1)) return null;
  if (keyed.length) d.keys = keyed[0].keys;
  for (const r of rules) {
    const ids = onlyIds(r);
    if (ids) {
      if (r.product === "*" || d.ids[r.product] || rules.some((o) => o !== r && o.product === r.product)) return null;
      d.ids[r.product] = ids;
    }
    d.matrix[r.product] = { ...d.matrix[r.product], ...r.actions };
  }
  return d;
}

/** The rules a draft stands for: one per product that has any action. */
export function rulesOf(d: Draft): Rule[] {
  return Object.entries(d.matrix)
    .filter(([, a]) => Object.values(a).some(Boolean))
    .map(([product, actions]) => {
      const ids = product !== "*" ? d.ids[product] : undefined;
      const resources: Rule["resources"] = ids?.length ? ids.map((id) => selectorOf(product, id)) : d.project ? [{ project: d.project }] : "*";
      const r: Rule = { product, resources, actions: Object.fromEntries(Object.entries(actions).filter(([, e]) => e)) };
      if (d.environments.length) r.environments = d.environments;
      if (product === "secrets" && d.keys?.length) r.keys = d.keys;
      if (d.hours) r.hours = d.hours;
      const quota = quotaOn(d.quota, r.actions);
      if (quota) r.quota = quota;
      return r;
    });
}

/** A draft's quota on the actions a rule allows (in their order), or nothing. */
function quotaOn(quota: Quota | undefined, actions: Rule["actions"]): Quota | undefined {
  const on = ACTIONS.filter((a) => actions[a] === "allow" && quota?.[a] !== undefined).map((a) => [a, quota?.[a]]);
  return on.length ? Object.fromEntries(on) : undefined;
}

/** A matrix cell's next state: off → allow → ask → off. */
export const nextEffect = (e: Effect | undefined): Effect | undefined => (e === undefined ? "allow" : e === "allow" ? "ask" : undefined);
