/**
 * The part of the access client every page carries: waiting approvals (the app shell's "Waiting
 * on you") and time-boxed elevations (the sidebar's), with the few helpers they show. A bundle
 * keeps a module whole, so this is its own file: `access-api.ts`, the rest of the client, loads
 * with the access pages. It re-exports all of this, so a page reads both from there.
 */

import type { Action, Approval, ApprovalState, AskKind, Elevation, ElevationAsk, ElevationState, FactorProof, Remember } from "./access-api";
import { call } from "./roll-api";
import { pathLines } from "./sent";

export const approvalPath = (id: string) => `/v1/access/approvals/${encodeURIComponent(id)}`;

export function query(q: object): string {
  const p = new URLSearchParams();
  for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== "") p.set(k, String(v));
  const s = p.toString();
  return s ? `?${s}` : "";
}

export const approvalsApi = {
  /** The newest approvals, in a state and of one token (`grant`) when given. */
  approvals: (state?: ApprovalState, grant?: string) => call<Approval[]>("GET", `/v1/access/approvals${query({ state, grant })}`),
  /** `remember`: also allow the same action on the same resource for a while, or always. */
  approve: (id: string, remember?: Remember, proof?: FactorProof) =>
    call<Approval>("POST", `${approvalPath(id)}/approve`, { ...(remember && remember !== "once" ? { remember } : {}), ...(proof ? { proof } : {}) }),
  deny: (id: string, reason?: string) => call<Approval>("POST", `${approvalPath(id)}/deny`, { reason }),
  /** Ask for a time-boxed elevation (a person's session only; docs/members-v1-1.md). */
  askElevation: (ask: ElevationAsk) => call<Elevation>("POST", "/v1/access/elevations", ask),
  /** The caller's own elevations, and those they may decide (`mine`: only their own). */
  elevations: (q: { project?: string; state?: ElevationState; mine?: boolean } = {}) =>
    call<Elevation[]>("GET", `/v1/access/elevations${query({ project: q.project, state: q.state, mine: q.mine ? "1" : undefined })}`),
  /** Confirm an ask your token made, in your own session: approvers see it from now. */
  confirmElevation: (id: string) => call<Elevation>("POST", `/v1/access/elevations/${encodeURIComponent(id)}/confirm`),
  /** End an elevation now, or withdraw one still waiting. */
  endElevation: (id: string, why?: string) => call<null>("DELETE", `/v1/access/elevations/${encodeURIComponent(id)}`, why ? { why } : {}),
};

/** Whether a folder is the root, as `roll_auth::scope::is_root` decides: none, `/`, or `/` spelled with more slashes (`//`). */
export function isRoot(path: string | null | undefined): boolean {
  return !path || path.replace(/\/+$/, "") === "";
}

/** Where a request is read and answered: a role for a while in its project, for whoever can open that one (`opens`), else on the approvals page. */
export const answerHref = (a: Pick<Approval, "id" | "method" | "resource">, opens: (project: string) => boolean) =>
  a.method === "ELEVATE" && a.resource && opens(a.resource) ? `/dashboard/projects/${encodeURIComponent(a.resource)}?team=ask/${encodeURIComponent(a.id)}` : `/dashboard/access/approvals?id=${encodeURIComponent(a.id)}`;

/** What a role's ask says after its person's name: "asks to be an admin in Production of shop". Null for any other request. `project`: its name, when it's known. */
export function asksToBe(a: Pick<Approval, "action" | "environment" | "method">, project?: string): string | null {
  if (a.method !== "ELEVATE") return null;
  const env = a.environment ? a.environment[0].toUpperCase() + a.environment.slice(1) : "every environment";
  return `asks to be ${(a.action as string) === "admin" ? "an admin" : "a developer"} in ${env}${project ? ` of ${project}` : ""}`;
}

/** Where in its resource an approval is (what remembering it keeps to): "production · folder /db". */
export function approvalWhere(a: Pick<Approval, "environment" | "scope_path"> & { scope_key?: string | null }): string {
  return [a.environment, !isRoot(a.scope_path) ? `folder ${a.scope_path}` : null, a.scope_key ? `key ${a.scope_key}` : null].filter(Boolean).join(" · ");
}

/** Actions that destroy, ship, expose a credential or change who may do what: approve them with care. */
export const RISKY: Action[] = ["delete", "deploy", "reveal", "admin"];

/** Whether a request says more than its line does: a body, a query, a header that changes it, a second name in its path, or more that one yes covers. It's read on its page before a yes. */
export const says = (a: Approval): boolean => (a.args !== null && a.args !== undefined) || !!a.query || !!a.carries?.length || !!a.also || !!a.also_more?.length || pathLines(a, a.resource, a.environment).length > 0;

/**
 * A token's waiting requests a person may approve together, among those they can see: two or
 * more, none risky, none in production and none that says more than its line does (`says`:
 * those are read one by one, on their page).
 */
export function approvableTogether(shown: Approval[]): { grant_id: string; grant_name: string; ids: string[] }[] {
  const by = new Map<string, { grant_id: string; grant_name: string; ids: string[] }>();
  for (const a of shown) {
    if (RISKY.includes(a.action) || a.environment === "production" || says(a)) continue;
    const g = by.get(a.grant_id) ?? { grant_id: a.grant_id, grant_name: a.grant_name, ids: [] };
    g.ids.push(a.id);
    by.set(a.grant_id, g);
  }
  return [...by.values()].filter((g) => g.ids.length > 1);
}

export const PRODUCT_NAMES: Record<string, string> = {
  "*": "Everything",
  workspace: "Projects",
  postgres: "Postgres",
  redis: "Redis",
  storage: "Storage",
  streams: "Streams",
  nosql: "NoSQL",
  queues: "Queues",
  tasks: "Tasks",
  code: "Code",
  agents: "Agents",
  secrets: "Secrets",
  apps: "Apps",
  previews: "Previews",
  search: "Search",
  packages: "Packages",
  observability: "Logs & metrics",
  access: "Tokens & access",
  mcp: "MCP servers",
  accounts: "Accounts",
};

export const productName = (p: string) => PRODUCT_NAMES[p] ?? p;

/** The same fixed words roll's mail uses (`AskKind::words`). */
const ASKED_BECAUSE: Record<AskKind, string> = {
  rule: "one of the token's rules asks a person for this",
  ask_otherwise: "the token's rules don't allow it, and the token asks a person for anything else",
  agents_ask: "roll's policy asks a person first when an agent does this",
  over_quota: "the token used its daily quota for this",
  flow_guard: "roll's flow guard holds an agent's call that sends data out after it read outside text and private data",
  unusual: "this is unusual for the token, and roll's policy asks a person first then",
  access_request: "the token asks for one more rule for a while",
  client_changed: "the connection's client changed since it was consented to",
  elevation: "a person asks for a role for a while",
  approval_rule: "roll's policy names who approves this",
};

/** "Asked because …", in the fixed words roll's mail uses, for the header's waiting list and the approvals page. */
export const askedBecause = (kind: AskKind) => `Asked because ${ASKED_BECAUSE[kind] ?? kind}`;
