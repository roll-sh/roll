/**
 * roll search's security audit log (`GET /v1/search/clusters/{id}/audit`,
 * crates/search-server/src/audit.rs): entries as the cluster's product writes them,
 * Elasticsearch's (`event.action`, `user.name`, `origin.address`, …) or OpenSearch Security's
 * (`audit_category`, `audit_request_effective_user`, …), summarized here for one table.
 *
 * What people did to the cluster through roll (`roll_control` / `ROLL_CONTROL`: its settings and
 * allowlist, keys, console requests, crates/search-control/src/audit.rs) is in the same log, and
 * every entry roll can attribute carries `actor`: roll's id of the person or token, `operator`,
 * or `roll` for roll's own work.
 */

import type { Flavor } from "./search-api";

export interface AuditEntry {
  at_ms: number;
  /** Elasticsearch's include name (`access_denied`) or OpenSearch's category (`FAILED_LOGIN`). */
  event: string;
  /** Who did it through roll, when roll knows: `usr_…`, `tok_…`, `operator` or `roll`. */
  actor?: string;
  entry: Record<string, unknown>;
}

export interface AuditPage {
  flavor: Flavor;
  retention_days: number;
  entries: AuditEntry[];
  /** Older entries matched past the page. */
  more: boolean;
}

/** What the filter offers: what roll records, by default first. */
export const AUDIT_EVENTS: Record<Flavor, string[]> = {
  elasticsearch: ["roll_control", "authentication_failed", "anonymous_access_denied", "access_denied", "run_as_denied", "security_config_change", "access_granted", "authentication_success"],
  opensearch: ["ROLL_CONTROL", "FAILED_LOGIN", "MISSING_PRIVILEGES", "COMPLIANCE_INTERNAL_CONFIG_WRITE", "COMPLIANCE_INTERNAL_CONFIG_READ", "INDEX_EVENT", "GRANTED_PRIVILEGES", "AUTHENTICATED"],
};

/** One table row. */
export interface AuditRow {
  at_ms: number;
  event: string;
  /** Refusals and failures. */
  failure: boolean;
  /** Who did it through roll ({@link AuditEntry.actor}), for the filter. */
  actor: string | null;
  user: string | null;
  address: string | null;
  /** The action, the change (`put_user`) or the path. */
  action: string | null;
  /** Indices, or what a change was about (`user bob`). */
  target: string | null;
}

const str = (v: unknown) => (typeof v === "string" && v ? v : null);
const list = (v: unknown) => (Array.isArray(v) && v.length ? v.map(String).join(", ") : null);

const FAILURES = new Set(["authentication_failed", "anonymous_access_denied", "access_denied", "run_as_denied", "FAILED_LOGIN", "MISSING_PRIVILEGES"]);

/** `{put: {user: {name: "bob"}}}` → `user bob`. */
function changed(e: Record<string, unknown>): string | null {
  for (const verb of ["put", "delete", "change", "create", "invalidate"]) {
    const what = e[verb];
    if (!what || typeof what !== "object") continue;
    for (const [kind, v] of Object.entries(what as Record<string, unknown>)) {
      const o = (v ?? {}) as Record<string, unknown>;
      const user = (o.user ?? {}) as Record<string, unknown>;
      const name = str(o.name) ?? str(user.name) ?? list(o.ids) ?? str(o.id);
      const noun = kind.replace(/_/g, " ").replace(/^apikeys?$/, "API key");
      if (Array.isArray(v)) return `${noun} ${v.map((p) => str((p as Record<string, unknown>).name)).filter(Boolean).join(", ")}`.trim();
      return name ? `${noun} ${name}` : noun;
    }
  }
  return null;
}

/** roll's own name for an actor that isn't a person or a token. */
const SYSTEM_ACTORS: Record<string, string> = { roll: "roll (its own work)", operator: "operator" };

/** `{index: "logs", doc: "7"}` → `index logs, doc 7`; a console request reads as it was sent. */
function detailed(d: unknown): string | null {
  if (!d || typeof d !== "object") return null;
  const o = d as Record<string, unknown>;
  if (str(o.method) && str(o.path)) return `${o.method} ${o.path}${typeof o.answered === "number" ? ` → ${o.answered}` : ""}`;
  const parts = Object.entries(o).map(([k, v]) => `${k.replace(/_/g, " ")} ${Array.isArray(v) ? v.join(", ") || "none" : String(v)}`);
  return parts.length ? parts.join(", ") : null;
}

/** One of roll's control-plane entries, in either product's fields. */
function controlRow(a: AuditEntry, f: { name: string; address: string; action: string; outcome: string; detail: string; route: string; method: string }): AuditRow {
  const e = a.entry;
  const actor = a.actor ?? null;
  const name = str(e[f.name]);
  return {
    at_ms: a.at_ms,
    event: a.event,
    failure: e[f.outcome] !== "success",
    actor,
    user: (actor && SYSTEM_ACTORS[actor]) ?? name ?? actor,
    address: str(e[f.address]),
    action: e[f.outcome] === "refused" ? `${e[f.action]} (refused by the IP allowlist)` : str(e[f.action]),
    target: detailed(e[f.detail]) ?? (str(e[f.route]) && `${e[f.method] ?? ""} ${e[f.route]}`.trim()),
  };
}

/** The actors a page of entries names, for the filter: each once, people and tokens by name. */
export function auditActors(entries: AuditEntry[]): { id: string; label: string }[] {
  const seen = new Map<string, string>();
  for (const a of entries) {
    if (!a.actor) continue;
    const name = str(a.entry["user.full_name"]) ?? str(a.entry.audit_roll_actor_name);
    const had = seen.get(a.actor);
    // A cluster's own entry names only the id: one of roll's, read later, names the person.
    if (had === undefined || (had === a.actor && name)) seen.set(a.actor, SYSTEM_ACTORS[a.actor] ?? name ?? a.actor);
  }
  return [...seen].map(([id, label]) => ({ id, label })).sort((x, y) => x.label.localeCompare(y.label));
}

export function auditRow(a: AuditEntry): AuditRow {
  const e = a.entry;
  const actor = a.actor ?? null;
  if (a.event === "ROLL_CONTROL") {
    return controlRow(a, { name: "audit_roll_actor_name", address: "audit_request_remote_address", action: "audit_request_privilege", outcome: "audit_roll_outcome", detail: "audit_roll_detail", route: "audit_rest_request_path", method: "audit_rest_request_method" });
  }
  if (a.event === "roll_control") {
    return controlRow(a, { name: "user.full_name", address: "origin.address", action: "event.action", outcome: "event.outcome", detail: "roll.detail", route: "url.path", method: "request.method" });
  }
  // Through roll, the cluster's owner ran for somebody: they are who did it.
  const through = (user: string | null) => (actor && user ? `${SYSTEM_ACTORS[actor] ?? actor} → ${user}` : (actor && (SYSTEM_ACTORS[actor] ?? actor)) || user);
  if (e.audit_category !== undefined) {
    const user = str(e.audit_request_effective_user);
    return {
      at_ms: a.at_ms,
      event: a.event,
      failure: FAILURES.has(a.event),
      actor,
      user: through(user === "<NONE>" ? null : user),
      address: str(e.audit_request_remote_address),
      action: str(e.audit_compliance_operation) ? `${e.audit_compliance_operation} ${e.audit_trace_doc_id}` : (str(e.audit_request_privilege) ?? str(e.audit_rest_request_path)),
      target: list(e.audit_trace_indices) ?? str(e.audit_rest_request_path),
    };
  }
  const config = a.event === "security_config_change";
  const runAs = str(e["user.run_as.name"]);
  const user = str(e["user.name"]);
  return {
    at_ms: a.at_ms,
    event: a.event,
    failure: FAILURES.has(a.event),
    actor,
    user: through(user && runAs ? `${user} → ${runAs}` : user),
    address: str(e["origin.address"]),
    action: config ? str(e["event.action"]) : (str(e.action) ?? (str(e["url.path"]) && `${e["request.method"] ?? ""} ${e["url.path"]}`.trim())),
    target: config ? changed(e) : list(e.indices),
  };
}

/** `access_denied` → `access denied`; OpenSearch's categories read as they are. */
export function eventLabel(event: string): string {
  return event === event.toUpperCase() ? event : event.replace(/_/g, " ");
}
