/**
 * Client for roll's MCP gateway (`crates/roll-mcp/src/gateway.rs`, docs/mcp.md "Gateway"): the
 * upstream MCP servers roll fronts, a person's own sign-in to one, and the operator's registry
 * and reviews. Change both together.
 */

import { mcpUrl } from "./access-api";
import { upstreamsApi } from "./mcp-upstreams";
import { call } from "./roll-api";

export { upstreamsApi } from "./mcp-upstreams";

/**
 * The upstreams a caller reaches as a private MCP Registry (docs/mcp.md, "Private registry"):
 * the base URL Copilot's and VS Code's registry settings take (they add `/v0.1/servers`).
 */
export const registryUrl = (api?: string) => `${mcpUrl(api)}/registry`;

export type UpstreamAuth = "shared" | "oauth";
/**
 * What a pinned tool is decided as: its pinned `readOnlyHint`, else `destructiveHint`, else a
 * write; or the stricter action the operator holds it at.
 */
export type ToolAction = "read" | "write" | "delete";

/** The actions a tool can be, loosest first: a curation only ever moves one to the right. */
const STRICTNESS: readonly ToolAction[] = ["read", "write", "delete"];

/** The actions stricter than `pinned`: what the operator may hold a tool pinned as that at. */
export function stricterThan(pinned: ToolAction): ToolAction[] {
  return STRICTNESS.slice(STRICTNESS.indexOf(pinned) + 1);
}

const stricter = (a: ToolAction, b: ToolAction | null | undefined) => (b && STRICTNESS.indexOf(b) > STRICTNESS.indexOf(a) ? b : a);
/** What a definition says its tool does, as roll reads it (`action_of`, crates/roll-access/src/upstreams.rs). */
export function actionOf(d: Definition | undefined): ToolAction {
  const hints = d?.annotations as { readOnlyHint?: unknown; destructiveHint?: unknown } | undefined;
  return hints?.readOnlyHint === true ? "read" : hints?.destructiveHint === true ? "delete" : "write";
}

/** A person's own connection to an `oauth` upstream, never a token. */
export interface OwnConnection {
  /**
   * `step_up`: the server asked for more scope than the connection grants, and the person connects
   * again to approve `wanted_scopes` (it still works for what it granted). `reconnect`: its tokens
   * stopped working, and the person connects again.
   */
  state: "connected" | "step_up" | "reconnect";
  /** Why it needs a reconnect, in roll's words. */
  why: string | null;
  issuer: string;
  scopes: string | null;
  /** For `step_up`: what connecting again asks for. Absent from a rolld before it. */
  wanted_scopes?: string | null;
  /** Since when it's `step_up` or `reconnect`. Absent from a rolld before it. */
  since?: number | null;
  expires_at: number | null;
  connected_at: number;
  refreshed_at: number | null;
  /** `ema`: it came through the person's enterprise sign-in (no Connect). Absent from a rolld before it. */
  via?: "ema" | null;
}

/** An `oauth` upstream's enterprise-managed authorization: the SSO connection whose sign-ins it takes, and the authorization server pinned then. */
export interface UpstreamEma {
  connection: string;
  issuer: string;
}

export interface OfferedTool {
  /** The tool's own name at the upstream: what a rule and a call name. */
  name: string;
  /** `<upstream>__<tool>`: its name in an agent's list (the tool's alias, when it was given one). */
  listed_as: string;
  action: ToolAction;
  /** The argument the operator marked as its resource: a rule may name its values (`create_issue:acme/site`). */
  resource_arg?: string;
}

/**
 * How the operator curated a pinned tool: their own, kept beside the pin and never in the
 * upstream's definition (so a rename or a description never moves a pin's hash).
 */
export interface Curation {
  /** The name it's listed under instead of its own. */
  alias: string | null;
  /** What a model is told it does, instead of the upstream's description. */
  description: string | null;
  /** Pinned, and neither listed nor callable. */
  hidden: boolean;
  /** The action it's held at when its annotations say less. Absent from a rolld that didn't tighten yet. */
  action?: ToolAction | null;
  /**
   * The one string argument whose value a call is about (`repo`): rules can then name the values
   * a token may call it for. Absent from a rolld that didn't narrow by argument yet.
   */
  resource_arg?: string | null;
  /**
   * Named sets of constraints on its top-level arguments (docs/mcp.md, "Argument constraints"):
   * a token's rule `within` a set reaches only calls that meet it. Absent from a rolld that
   * didn't constrain arguments yet.
   */
  constraints?: Constraints;
}

/** One argument's constraint: every field given must hold; `absent` stands alone. */
export interface ArgumentConstraint {
  one_of?: (string | number)[];
  min?: number;
  max?: number;
  glob?: string;
  absent?: boolean;
}

/** A tool's constraint sets: set name → argument → its constraint. */
export type Constraints = Record<string, Record<string, ArgumentConstraint>>;

export const NO_CURATION: Curation = { alias: null, description: null, hidden: false, action: null, resource_arg: null, constraints: {} };

/** A constraints field's text as sets: empty is none. `undefined`: not a JSON object (roll checks the rest). */
export function constraintsField(text: string): Constraints | undefined {
  if (!text.trim()) return {};
  try {
    const v: unknown = JSON.parse(text);
    return v && typeof v === "object" && !Array.isArray(v) ? (v as Constraints) : undefined;
  } catch {
    return undefined;
  }
}

/** Sets as a constraints field shows them: empty when there are none. */
export function constraintsText(c: Constraints | undefined): string {
  return c && Object.keys(c).length ? JSON.stringify(c, null, 2) : "";
}

/** One spelling of a JSON value, its objects' keys in order: two that say the same compare equal. */
function canonical(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(canonical).join(",")}]`;
  if (v && typeof v === "object") return `{${Object.keys(v).sort().map((k) => `${JSON.stringify(k)}:${canonical((v as Record<string, unknown>)[k])}`).join(",")}}`;
  return JSON.stringify(v);
}

/** A pinned tool as a curation answers it. */
export interface CuratedTool extends OfferedTool {
  /** What its annotations said at its review; `action` is the stricter of this and the curation's. */
  pinned_action?: ToolAction;
  hash: string;
  curation: Curation;
}

/** How many calls of an upstream's tools the operator lets through a minute; `null` is no limit. */
export interface Limits {
  /** Across every caller. */
  calls_per_minute: number | null;
  /** For each caller: a token, or the person on an `oauth` upstream. */
  per_caller_per_minute: number | null;
}

export const NO_LIMITS: Limits = { calls_per_minute: null, per_caller_per_minute: null };

/** Why a call last failed. The upstream's own words are `upstream_text` (text from outside roll); roll's are `text`. */
export type LastError = { kind: "tool_error"; upstream_text: string; outside: true } | { kind: "unreachable" | "limited"; text: string };

/**
 * How an upstream's calls went lately on the node that answered (kept in memory there: another
 * node has its own, and a restart starts from nothing).
 */
export interface UpstreamStats {
  window_minutes: number;
  /** Every call that got as far as the limits, however it went. */
  calls: number;
  /** The upstream's own errors. */
  tool_errors: number;
  /** It couldn't be reached, timed out, or didn't answer as an MCP server. */
  unreachable: number;
  /** Refused by a limit of the operator's, or because the upstream answered 429. */
  limited: number;
  /** Of the calls it answered; `null` when it answered none. */
  p50_ms: number | null;
  p95_ms: number | null;
  last_error_at: number | null;
  last_error: LastError | null;
  /** People's enterprise sign-ins that got no token there since the node started, and the last (they got the Connect prompt). Absent from a rolld before it. */
  ema_refusals?: number;
  last_ema_refusal?: { at: number; text: string } | null;
  /** What its hook decided since the node started: calls it refused, calls refused because it failed, answers it redacted; and its last failure, in roll's words. Absent from a rolld before hooks. */
  hook_denied?: number;
  hook_failed?: number;
  hook_redacted?: number;
  last_hook_failure?: { at: number; text: string } | null;
}

/**
 * An upstream's hook (docs/mcp.md, "Hooks"): an https endpoint roll asks before each call is sent
 * and about its answer, which may only allow, refuse or redact. Its origin alone (a path can hold
 * a key), never its secret.
 */
export interface UpstreamHook {
  origin: string;
  set_at: number;
  set_by: string;
}

/** Setting a hook answers its signing secret, this once. */
export interface HookSet {
  upstream: string;
  name: string;
  hook: UpstreamHook;
  secret: string;
}

/** Why `url` can't be a hook, before it's sent (rolld checks it again, and refuses private addresses). `null`: it can. */
export function hookUrlProblem(url: string): string | null {
  let u: URL;
  try {
    u = new URL(url.trim());
  } catch {
    return "A hook is an https URL.";
  }
  if (u.protocol !== "https:") return "A hook is an https URL.";
  if (u.username || u.password) return "A hook's URL holds no credentials: roll signs what it sends.";
  return null;
}

/**
 * An upstream's recording (docs/mcp.md, "Recording an upstream's calls"): on, keeping each call
 * `retention_days`, since when and by whom. Off is `null`.
 */
export interface UpstreamRecording {
  retention_days: number;
  set_at: number;
  set_by: string;
}

/** One recorded call as a list shows it: never what it sent or answered. */
export interface RecordedCall {
  id: string;
  upstream: string;
  at: number;
  expires_at: number;
  kind: ReviewKind;
  /** The tool's, prompt's or resource's own name at the upstream. */
  name: string;
  method: string;
  caller: { grant: string | null; person: string | null; operator: boolean };
  /** `answered`, `tool_error`, or roll's refusal (`hook_denied`, `upstream_unreachable`, …). */
  outcome: string;
  status: number;
  duration_ms: number;
  /** Its call's row in the audit log, when one was written. */
  audit: string | null;
  /** Who approved it, for a call that waited for a person. */
  approved_by?: string[];
  bytes: number;
  /** Bytes cut past what a record keeps (256 KiB). */
  cut_bytes: number;
  /**
   * What roll's sensitive-data detectors found in what the call sent and answered, `{kind: count}`
   * (`{}`: nothing): never a value. Left out for a record kept before they were, and for a call
   * made with a person's own sign-in.
   */
  sensitive?: Record<string, number>;
  /** How many calls this is, when they were stopped before they were sent: since `first_at`, the last one `at`. */
  times?: number;
  first_at?: number;
}

export interface RecordingList {
  upstream: string;
  name: string;
  recording: UpstreamRecording | null;
  /** `all`: every caller's (you manage it, or may reveal on it); `own`: your own calls. */
  whose: "all" | "own";
  records: RecordedCall[];
}

/** One record read with its content: a reveal, audited. The answer is the upstream's words, outside roll. */
export interface RecordedContent extends RecordedCall {
  outside: true;
  content: { arguments: unknown; answer: unknown };
}

export const RETENTION_DEFAULT = 30;
export const RETENTION_MAX = 365;

/** Why `text` can't be a retention in days, before it's sent (rolld checks it again). `null`: it can. */
export function retentionProblem(text: string): string | null {
  const n = Number(text.trim());
  return text.trim() !== "" && Number.isInteger(n) && n >= 1 && n <= RETENTION_MAX ? null : `Kept 1 to ${RETENTION_MAX} days.`;
}

/** Who made a recorded call, in a few words. */
export function recordedCaller(c: RecordedCall["caller"]): string {
  if (c.operator) return "operator";
  if (c.person && c.grant) return `${c.person} (${c.grant})`;
  return c.person ?? c.grant ?? "-";
}

/** A record's content as text to read: JSON, with what a reader can't see written out. */
export const recordedText = (v: unknown): string => seen(JSON.stringify(v, null, 2) ?? "null");

export interface Upstream {
  id: string;
  name: string;
  /** Scheme, host and port: a path can hold a key, so it's never answered. */
  origin: string;
  auth: UpstreamAuth;
  /** Where a `shared` upstream's credential goes, and the `roll://` reference it reads when it's
   * one (an upstream in a project); never its value. */
  credential: { header: string; scheme: string | null; ref?: string } | null;
  oauth: { issuer: string | null; client_id: string | null; client: string | null; scopes: string | null; ema?: UpstreamEma | null } | null;
  protocol: string | null;
  reviewed_at: number | null;
  reviewed_by: string | null;
  created_at: number;
  created_by: string;
  /** Absent from a rolld that didn't limit yet (a tab open across a deploy). */
  limits?: Limits;
  /** An `oauth` upstream's, for the person the request acts for. Absent: it acts for no person (the operator's token). */
  connection?: OwnConnection | null;
  /** What was pinned for it, by name and action alone. */
  tools: OfferedTool[];
  /** Its pinned prompts and resources an agent reaches (not hidden), by name. Absent from a rolld before prompts and resources. */
  prompts?: OfferedItem[];
  resources?: OfferedItem[];
  /** The workspace project it's at home in (`prj_…`): its members reach it as their roles there allow. `null`: the deployment's. Absent from a rolld before projects. */
  project?: string | null;
  /** Its hook, or `null`: off. Absent from a rolld before hooks. */
  hook?: UpstreamHook | null;
  /** Its calls recorded, or `null`: off. Absent from a rolld before recordings. */
  recording?: UpstreamRecording | null;
  /** The kinds of sensitive data masked in its answers (`[]`: none). Absent from a rolld before masking. */
  mask?: SensitiveKind[];
  /** An MCP server deployed as a roll apps service of its project, reached privately: the service, its environment and the path its endpoint is on. */
  service?: { id: string; environment: string; path: string };
  /** One roll runs itself, as an app of its project named `mcp-<name>`: removing the server deletes that app. */
  stdio?: { service?: string; package?: string; image?: string } | null;
}

/**
 * The kinds of sensitive data roll's gateway finds in an upstream's calls (docs/mcp.md, "Sensitive
 * data in the gateway"): each one found marks the token private for the flow guard and is counted
 * in the audit log; the ones an upstream masks are written as roll's words before its hook, its
 * recording or a model reads them.
 */
export type SensitiveKind = "card" | "iban" | "email" | "ssn" | "national_id";

/** Each kind as the masking form names it, with what a masked value reads as. */
export const SENSITIVE_KINDS: readonly { kind: SensitiveKind; label: string; masked: string }[] = [
  { kind: "card", label: "Card numbers", masked: "[card ••••1234]" },
  { kind: "iban", label: "IBANs", masked: "[iban ••••]" },
  { kind: "email", label: "Email addresses, 20 or more", masked: "[email ••••]" },
  { kind: "ssn", label: "US SSNs", masked: "[ssn ••••]" },
  { kind: "national_id", label: "National ids", masked: "[national id ••••]" },
];

/** A record's sensitive counts as a list says them, `card ×1, email ×20`; empty for none. */
export function sensitiveCounts(counts: Record<string, number> | undefined): string {
  return Object.entries(counts ?? {})
    .filter(([, n]) => n > 0)
    .map(([kind, n]) => `${kind.replace("_", " ")} ×${n.toLocaleString("en-US")}`)
    .join(", ");
}

/** A pinned prompt or resource, as the list names it. */
export interface OfferedItem {
  /** Its own name at the upstream: what a rule and its curation route name. */
  name: string;
  /** `<upstream>__<its alias, else its name>`. */
  listed_as: string;
}

/** What beside tools an upstream lists, and roll pins: prompts, and resources (one URI, or a `uriTemplate`). */
export type ItemKind = "prompt" | "resource";

/** How the operator curated a pinned prompt or resource: a tool's, without a description, an action or a resource argument. */
export type ItemCuration = Pick<Curation, "alias" | "hidden">;

/** A pinned prompt or resource as its curation answers it. */
export interface CuratedItem extends OfferedItem {
  kind: ItemKind;
  hash: string;
  curation: ItemCuration;
}

/** A tool's, prompt's or resource's definition as an upstream lists it: text from outside roll, only ever shown as text. */
export type Definition = Record<string, unknown>;

/** What roll's scan of a tool's definition finds (docs/mcp.md, "Scanned before pinning"). */
export type FindingKind = "hidden_characters" | "instructions" | "shadowing" | "links" | "asks_for_context" | "outsized";

/** One finding: its kind, where in the definition, and the span (escaped by roll; still only ever shown as text). */
export interface Finding {
  kind: FindingKind;
  field: string;
  span: string;
}

/** A tool's findings, of what pinning it now would pin. Absent from a rolld before the scan. */
interface Scanned {
  findings?: Finding[];
  /** Their digest, which an acknowledgement names; absent when there are none. */
  findings_digest?: string;
}

export interface PinnedTool extends OfferedTool, Scanned {
  /** What its annotations said at its review; `action` is the stricter of this and the curation's. Absent from a rolld that didn't tighten yet. */
  pinned_action?: ToolAction;
  hash: string;
  /** The pin against what the upstream lists now. A hidden tool is offered to nobody, whatever this says. */
  state: "offered" | "held";
  held?: "changed" | "gone" | "unreachable";
  /** Absent from a rolld that didn't curate yet (a tab open across a deploy). */
  curation?: Curation;
  /** The arguments that can be marked as its resource (roll's reading of the pinned schema). Absent from a rolld that didn't narrow by argument yet. */
  resource_args?: string[];
  pinned: Definition;
  /** What it lists now, when that isn't what was pinned. */
  now?: Definition;
  now_hash?: string;
  /** When roll first saw it changed, gone or new. Absent from a rolld before it. */
  seen_at?: number;
}

/** A pinned prompt or resource, against what the upstream lists now (as a pinned tool, without an action). */
export interface PinnedItem extends OfferedItem {
  hash: string;
  state: "offered" | "held";
  held?: "changed" | "gone" | "unreachable";
  curation: ItemCuration;
  pinned: Definition;
  now?: Definition;
  now_hash?: string;
  /** When roll first saw it changed, gone or new. Absent from a rolld before it. */
  seen_at?: number;
}

/** A tool, prompt or resource the upstream lists that isn't pinned: new, or one that can't be (`reason` says why). */
export interface UnpinnedTool extends Scanned {
  name: string;
  reason: string;
  now?: Definition;
  now_hash?: string;
  /** When roll first saw it changed, gone or new. Absent from a rolld before it. */
  seen_at?: number;
  action?: ToolAction;
}

/** An upstream read again now, for its review. */
export interface UpstreamDetail extends Omit<Upstream, "tools" | "prompts" | "resources" | "connection"> {
  reachable: boolean;
  error: string | null;
  tools: PinnedTool[];
  unpinned: UnpinnedTool[];
  /** Absent from a rolld before prompts and resources. */
  prompts?: PinnedItem[];
  resources?: PinnedItem[];
  unpinned_prompts?: UnpinnedTool[];
  unpinned_resources?: UnpinnedTool[];
  /** For whoever manages the upstream. */
  stats?: UpstreamStats;
}

/** Who is connected to an `oauth` upstream (the operator's view), never a token. */
export interface UpstreamConnection extends OwnConnection {
  upstream: string;
  user: string;
  handle: string;
}

export interface NewUpstream {
  name: string;
  /** Its endpoint, or `service` (a roll apps service of `project`, with `path`, `/mcp` when left out): one of them. */
  url?: string;
  service?: string;
  path?: string;
  auth?: UpstreamAuth;
  credential?: { header?: string; scheme?: string; value: string };
  oauth?: { issuer?: string; client_id?: string; client_secret?: string; scopes?: string };
  /** Register it in this workspace project: its admins may, and its members reach it by role. */
  project?: string;
}

/** A web service of a project that an upstream may be registered on (`GET /v1/mcp/projects/{project}/services`). */
export interface ProjectService {
  id: string;
  name: string;
}

const at = (id: string) => `/v1/mcp/upstreams/${encodeURIComponent(id)}`;

export const gatewayApi = {
  ...upstreamsApi,
  /** rolld's answer to a registration has no `tools` (nothing is pinned yet): it's `[]` here. */
  register: async (u: NewUpstream): Promise<Upstream> => {
    const made = await call<Upstream>("POST", "/v1/mcp/upstreams", u);
    return { ...made, tools: made.tools ?? [] };
  },
  /** The project's web services an upstream may be on: its admin's, decided as registering one there is (apps' own list is the operator's). */
  services: (project: string) => call<ProjectService[]>("GET", `/v1/mcp/projects/${encodeURIComponent(project)}/services`),
  /** Asks the upstream what it lists now: on opening a review, never on a timer. */
  upstream: (id: string) => call<UpstreamDetail>("GET", at(id)),
  /** Pins exactly what's in the body (each name with the hash it was read with; a kind left out pins none of it); 409 `moved` if one changed since, `unacknowledged` for a tool whose findings weren't acknowledged by their digest, `hidden_characters` for one that can't be pinned. */
  review: (id: string, body: ReviewBody) => call<UpstreamDetail>("POST", `${at(id)}/review`, body),
  /** Curates one pinned tool, by its own name: only the fields given change, and `null` clears one. Nothing is asked of the upstream. */
  curate: (id: string, tool: string, change: Partial<Curation>) => call<CuratedTool>("PUT", `${at(id)}/tools/${encodeURIComponent(tool)}/curation`, change),
  /** Curates one pinned prompt or resource, as `curate` a tool. */
  curateItem: (id: string, kind: ItemKind, name: string, change: Partial<ItemCuration>) => call<CuratedItem>("PUT", `${at(id)}/${kind}s/${encodeURIComponent(name)}/curation`, change),
  /** Sets an upstream's limits: only the ones given change, and `null` clears one. Nothing is asked of the upstream. */
  limit: (id: string, limits: Partial<Limits>) => call<Upstream>("PATCH", at(id), { limits }),
  /** Turns an `oauth` upstream's enterprise-managed authorization on through an SSO connection, or off (`null`): the operator's. Off drops every token it made. */
  setEma: (id: string, connection: string | null) => call<Upstream>("PATCH", at(id), { ema: connection === null ? null : { connection } }),
  /** Sets its hook (or replaces it, with a new secret): the operator's, or a project admin's in their session, never a token's. The secret is answered this once. */
  setHook: (id: string, url: string) => call<HookSet>("PUT", `${at(id)}/hook`, { url }),
  /** Sets the kinds of sensitive data masked in its answers (`[]`: none): the operator's, or a project admin's in their session, never a token's. */
  setMask: (id: string, mask: SensitiveKind[]) => call<Upstream>("PATCH", at(id), { mask: mask.length ? mask : null }),
  /** Takes its hook off: calls go unhooked from the next one. */
  removeHook: (id: string) => call<null>("DELETE", `${at(id)}/hook`),
  /** Records its calls from the next one, kept `days`: the operator's, or a project admin's in their session, never a token's. */
  setRecording: (id: string, days: number) => call<Upstream>("PUT", `${at(id)}/recording`, { retention_days: days }),
  /** Records nothing more; what was kept stays until it expires. */
  stopRecording: (id: string) => call<null>("DELETE", `${at(id)}/recording`),
  /** Its records, newest first, never their content. */
  recordings: (id: string) => call<RecordingList>("GET", `${at(id)}/recordings`),
  /** Those older than `before` (unix ms), the newest 200 of them. */
  recordingsBefore: (id: string, before: number) => call<RecordingList>("GET", `${at(id)}/recordings?limit=200&before=${before}`),
  /** One record with what it sent and answered: a reveal on the upstream, and audited. */
  recording: (id: string, rec: string) => call<RecordedContent>("GET", `${at(id)}/recordings/${encodeURIComponent(rec)}`),
  remove: (id: string) => call<null>("DELETE", at(id)),
  /** Where the person's browser goes to authorize roll at the upstream. */
  connect: (id: string, returnTo: string) => call<{ authorize_url: string; expires_in: number }>("POST", `${at(id)}/connect`, { return_to: returnTo }),
  disconnect: (id: string) => call<null>("DELETE", `${at(id)}/connection`),
  connections: (id: string) => call<UpstreamConnection[]>("GET", `${at(id)}/connections`),
  drop: (id: string, user: string) => call<null>("DELETE", `${at(id)}/connections/${encodeURIComponent(user)}`),
};

/** The browser leaves for an upstream's authorization server (a seam: tests stand in for it). */
export const browser = {
  leave: (url: string) => window.location.assign(url),
};

// Shared with the chat's connection card (`my-connections.ts`, which the chat carries without the
// MCP pages): where a sign-in goes, and how it went.
export { authorizeHref, CONNECT_OUTCOMES, connectLanding, withoutLanding, type ConnectOutcome } from "./my-connections";
import type { ConnectOutcome } from "./my-connections";

/** One calm line for a landing. */
export function landingNotice(l: { outcome: ConnectOutcome; upstream: string | null }): { ok: boolean; text: string } {
  const it = l.upstream ?? "the server";
  switch (l.outcome) {
    case "connected":
      return { ok: true, text: `You're connected to ${it}. Your agents can use its tools as you.` };
    case "denied":
      return { ok: false, text: `You didn't allow roll at ${it}, so nothing was connected.` };
    case "failed":
      return { ok: false, text: `The sign-in to ${it} didn't finish. Connect again; if it keeps failing, an admin can check the server.` };
    case "expired":
      return { ok: false, text: "That sign-in took too long, or was already used. Connect again." };
    case "mismatch":
      return { ok: false, text: "That sign-in was started in another session, so it connected nobody. Connect again from here." };
  }
}

/** A registration form's fields as the body the API takes: only what was filled in. */
export function newUpstream(f: {
  name: string;
  url: string;
  auth: UpstreamAuth;
  header: string;
  scheme: string;
  value: string;
  issuer: string;
  clientId: string;
  clientSecret: string;
  scopes: string;
  /** A roll apps service of the upstream's project in place of `url`, and the path its endpoint is on. */
  service?: string;
  path?: string;
}): NewUpstream {
  const path = f.path?.trim();
  const base = f.service ? { name: f.name.trim(), service: f.service, ...(path && path !== "/mcp" ? { path } : {}) } : { name: f.name.trim(), url: f.url.trim() };
  // Reached privately with its project's credential: never each person's own sign-in.
  if (f.service && f.auth === "oauth") return base;
  if (f.auth === "oauth") {
    const filled = Object.entries({ issuer: f.issuer.trim(), client_id: f.clientId.trim(), client_secret: f.clientSecret, scopes: f.scopes.trim() }).filter(([, v]) => v);
    return { ...base, auth: "oauth", ...(filled.length ? { oauth: Object.fromEntries(filled) } : {}) };
  }
  if (!f.value) return base;
  // An empty scheme sends the value alone; the header defaults to Authorization on the server.
  return { ...base, credential: { ...(f.header.trim() ? { header: f.header.trim() } : {}), scheme: f.scheme.trim(), value: f.value } };
}

/** What a review pins. */
export type ReviewKind = "tool" | ItemKind;

/** One tool, prompt or resource in a review: pinned (offered or held) or listed and not pinned. */
export interface ReviewRow {
  kind: ReviewKind;
  name: string;
  action: ToolAction | null;
  state: "offered" | "changed" | "gone" | "unreachable" | "new" | "skipped";
  /** The hash pinning it now would send: what it lists now. Absent: it can't be pinned as it is. */
  hash?: string;
  pinned?: Definition;
  now?: Definition;
  /** Why it can't be pinned (`skipped`). */
  reason?: string;
  /** A pinned tool's: how the operator curated it, and its name in an agent's list. */
  curation?: Curation;
  listedAs?: string;
  /** A pinned tool's: what its annotations said at its review (`action` is what a call is decided as). */
  pinnedAction?: ToolAction;
  /** A pinned tool's: the arguments that can be marked as its resource. */
  resourceArgs?: string[];
  /** A tool's: what roll's scan found in what pinning it now would pin, and their digest. */
  findings?: Finding[];
  findingsDigest?: string;
  /** When roll first saw it changed, gone or new. */
  seenAt?: number;
}

/** A row's key in a review: names are only unique within a kind. */
export const rowKey = (r: Pick<ReviewRow, "kind" | "name">): string => `${r.kind}:${r.name}`;

const scanned = (t: Scanned): Pick<ReviewRow, "findings" | "findingsDigest"> => (t.findings?.length ? { findings: t.findings, findingsDigest: t.findings_digest } : {});

function pinnedRow(kind: ReviewKind, t: PinnedTool | PinnedItem, curated: Pick<ReviewRow, "action" | "curation" | "listedAs" | "pinnedAction" | "resourceArgs">): ReviewRow {
  const found = "findings" in t ? scanned(t) : {};
  if (t.state === "offered") return { kind, name: t.name, state: "offered", hash: t.hash, pinned: t.pinned, ...curated, ...found };
  const state = t.held ?? "unreachable";
  // What allowing the new one allows, and not what the old one did.
  if (state === "changed" && kind === "tool") curated = { ...curated, action: stricter(actionOf(t.now), curated.curation?.action) };
  return { kind, name: t.name, state, hash: state === "changed" ? t.now_hash : undefined, pinned: t.pinned, now: t.now, seenAt: t.seen_at, ...curated, ...found };
}

const unpinnedRow = (kind: ReviewKind, t: UnpinnedTool): ReviewRow =>
  t.reason === "new" && t.now_hash ? { kind, name: t.name, action: t.action ?? null, state: "new", hash: t.now_hash, now: t.now, seenAt: t.seen_at, ...scanned(t) } : { kind, name: t.name, action: null, state: "skipped", reason: t.reason };

/** A row roll refuses to pin: its definition holds characters a reviewer can't see, so there's nothing to acknowledge. */
export const refusedRow = (r: ReviewRow): boolean => (r.findings ?? []).some((f) => f.kind === "hidden_characters");

/** A row pinned only with its findings acknowledged: one with findings that changed or is new (one pinned as it is now was read then). */
export const needsAcknowledgement = (r: ReviewRow): boolean => Boolean(r.findings?.length) && r.state !== "offered" && !refusedRow(r);

/** A review's rows: tools, then prompts, then resources, each pinned ones first. */
export function reviewRows(d: UpstreamDetail): ReviewRow[] {
  const tools = d.tools.map((t) => pinnedRow("tool", t, { action: t.action, curation: t.curation ?? NO_CURATION, listedAs: t.listed_as, pinnedAction: t.pinned_action ?? t.action, resourceArgs: t.resource_args ?? [] }));
  const items = (kind: ItemKind, pinned: PinnedItem[] = [], unpinned: UnpinnedTool[] = []) => [
    ...pinned.map((t) => pinnedRow(kind, t, { action: null, curation: { ...NO_CURATION, ...t.curation }, listedAs: t.listed_as })),
    ...unpinned.map((t) => unpinnedRow(kind, t)),
  ];
  return [...tools, ...d.unpinned.map((t) => unpinnedRow("tool", t)), ...items("prompt", d.prompts, d.unpinned_prompts), ...items("resource", d.resources, d.unpinned_resources)];
}

/**
 * What a curation form changes, as the body the route takes: only the fields that moved, an
 * empty alias or description, or no action or resource argument of the operator's, as `null` (the upstream's own again). `null`: nothing moved.
 */
export function curationChange(was: Curation, form: { alias: string; description: string; hidden: boolean; action: ToolAction | null; resourceArg: string | null; constraints?: Constraints }): Partial<Curation> | null {
  const change: Partial<Curation> = {};
  const alias = form.alias.trim() || null;
  const description = form.description.trim() || null;
  if (alias !== was.alias) change.alias = alias;
  if (description !== was.description) change.description = description;
  if (form.hidden !== was.hidden) change.hidden = form.hidden;
  if (form.action !== (was.action ?? null)) change.action = form.action;
  if (form.resourceArg !== (was.resource_arg ?? null)) change.resource_arg = form.resourceArg;
  if (form.constraints && canonical(form.constraints) !== canonical(was.constraints ?? {})) change.constraints = form.constraints;
  return Object.keys(change).length ? change : null;
}

/** A limit as its field holds it: empty is none. `undefined`: not a whole number of calls from 1 to 100,000. */
export function limitField(text: string): number | null | undefined {
  const t = text.trim();
  if (!t) return null;
  const n = Number(t);
  return /^\d+$/.test(t) && n >= 1 && n <= 100_000 ? n : undefined;
}

/**
 * What a limits form changes, as the body the route takes: only the limits that moved, an empty
 * field as `null` (no limit). `null`: nothing moved, or a field isn't a limit.
 */
export function limitsChange(was: Limits, form: { all: string; each: string }): Partial<Limits> | null {
  const all = limitField(form.all);
  const each = limitField(form.each);
  if (all === undefined || each === undefined) return null;
  const change: Partial<Limits> = {};
  if (all !== was.calls_per_minute) change.calls_per_minute = all;
  if (each !== was.per_caller_per_minute) change.per_caller_per_minute = each;
  return Object.keys(change).length ? change : null;
}

/** Why a call last failed, as text: the upstream's own words with nothing unseen in them. */
export const lastErrorText = (e: LastError): string => ("upstream_text" in e ? seen(e.upstream_text) : e.text);

/** A review opens with what's offered now ticked (by `rowKey`): pinning it again changes nothing. One roll refuses to pin again (hidden characters) starts unticked. */
export const offeredKeys = (rows: ReviewRow[]): string[] => rows.filter((r) => r.state === "offered" && !refusedRow(r)).map(rowKey);

/** Whether pinning `picked` (by `rowKey`) would change what's offered. */
export function reviewChanges(rows: ReviewRow[], picked: ReadonlySet<string>): boolean {
  const pinnedNow = rows.filter((r) => r.pinned !== undefined);
  return pinnedNow.some((r) => r.state !== "offered" || !picked.has(rowKey(r))) || rows.some((r) => r.state === "new" && picked.has(rowKey(r)));
}

/** What a review pins: each name with the hash it was read with, and each tool whose findings were acknowledged with their digest. */
export interface ReviewBody {
  tools: Record<string, string>;
  prompts: Record<string, string>;
  resources: Record<string, string>;
  acknowledge?: Record<string, string>;
}

/**
 * The body of a review: each ticked row with the hash it was read with, by kind. Every kind is
 * sent, empty or not: a kind left out would pin none of it. A ticked tool whose findings the
 * reviewer acknowledged (`acknowledged`, by `rowKey`) is sent with their digest.
 */
export function reviewBody(rows: ReviewRow[], picked: ReadonlySet<string>, acknowledged: ReadonlySet<string> = new Set()): ReviewBody {
  const ticked = rows.filter((r) => r.hash && picked.has(rowKey(r)));
  const of = (kind: ReviewKind) => Object.fromEntries(ticked.filter((r) => r.kind === kind).map((r) => [r.name, r.hash as string]));
  const acks = ticked.filter((r) => needsAcknowledgement(r) && r.findingsDigest && acknowledged.has(rowKey(r))).map((r) => [r.name, r.findingsDigest as string]);
  return { tools: of("tool"), prompts: of("prompt"), resources: of("resource"), ...(acks.length ? { acknowledge: Object.fromEntries(acks) } : {}) };
}

/** The ticked rows that can't be pinned yet: findings nobody acknowledged, or characters nobody can see. */
export const blockedRows = (rows: ReviewRow[], picked: ReadonlySet<string>, acknowledged: ReadonlySet<string>): ReviewRow[] =>
  rows.filter((r) => r.hash && picked.has(rowKey(r)) && (refusedRow(r) || (needsAcknowledgement(r) && !acknowledged.has(rowKey(r)))));

// Characters a reader can't see, or that reorder what they see: controls, zero-width and
// bidirectional marks, and Unicode's tag block (text hidden from people and read by models).
const UNSEEN = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff\ufff9-\ufffb]|[\u{e0000}-\u{e007f}]/gu;

/** Text from outside roll with nothing unseen in it: each such character written as its code point. */
export const seen = (text: string): string => text.replace(UNSEEN, (c) => `\\u{${(c.codePointAt(0) ?? 0).toString(16)}}`);

function sorted(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(sorted);
  if (v && typeof v === "object") return Object.fromEntries(Object.keys(v).sort().map((k) => [k, sorted((v as Record<string, unknown>)[k])]));
  return v;
}

/** What of a definition is pinned (and hashed), by kind: what a model or a client is shown or acts on. */
const PINNED_FIELDS: Record<ReviewKind, [key: string, label: string][]> = {
  tool: [
    ["title", "title"],
    ["description", "description"],
    ["inputSchema", "input schema"],
    ["outputSchema", "output schema"],
    ["annotations", "annotations"],
  ],
  prompt: [
    ["title", "title"],
    ["description", "description"],
    ["arguments", "arguments"],
  ],
  resource: [
    ["title", "title"],
    ["uri", "uri"],
    ["uriTemplate", "uri template"],
    ["mimeType", "mime type"],
    ["description", "description"],
  ],
};

/**
 * A definition as plain text, for a person to read before pinning it: each pinned field, objects
 * with their keys in order (the hash ignores an upstream's own ordering, so a diff does too).
 */
export function definitionText(d: Definition | undefined, kind: ReviewKind = "tool"): string {
  if (!d) return "";
  const out: string[] = [];
  for (const [key, label] of PINNED_FIELDS[kind]) {
    const v = d[key];
    if (v === undefined || v === null) continue;
    const text = typeof v === "string" ? v : JSON.stringify(sorted(v), null, 2);
    out.push(`${label}:`, ...seen(text).split("\n").map((l) => `  ${l}`));
  }
  return out.join("\n");
}

export interface DiffLine {
  kind: "same" | "was" | "now";
  text: string;
}

/** What changed between two texts, by line (the longest common run of lines kept). */
export function diffLines(was: string, now: string): DiffLine[] {
  const a = was ? was.split("\n") : [];
  const b = now ? now.split("\n") : [];
  // Two long texts: everything as removed and added, rather than a table of millions of cells.
  if (a.length * b.length > 2_000_000) return [...a.map((text): DiffLine => ({ kind: "was", text })), ...b.map((text): DiffLine => ({ kind: "now", text }))];
  const w = b.length + 1;
  const lcs = new Uint32Array((a.length + 1) * w);
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      lcs[i * w + j] = a[i] === b[j] ? lcs[(i + 1) * w + j + 1] + 1 : Math.max(lcs[(i + 1) * w + j], lcs[i * w + j + 1]);
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) out.push({ kind: "same", text: a[i++] }), j++;
    else if (lcs[(i + 1) * w + j] >= lcs[i * w + j + 1]) out.push({ kind: "was", text: a[i++] });
    else out.push({ kind: "now", text: b[j++] });
  }
  while (i < a.length) out.push({ kind: "was", text: a[i++] });
  while (j < b.length) out.push({ kind: "now", text: b[j++] });
  return out;
}
