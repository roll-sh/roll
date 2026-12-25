import type { Flavor } from "@/lib/search-api";
import { auditRow, type AuditEntry } from "@/lib/search-audit";

/** What each kind of entry is called in the server's filter. */
export const GROUPS: Record<Flavor, Record<Group, string>> = {
  elasticsearch: { all: "", people: "roll_control", refused: "authentication_failed,anonymous_access_denied,access_denied,run_as_denied", access: "security_config_change" },
  opensearch: { all: "", people: "ROLL_CONTROL", refused: "FAILED_LOGIN,MISSING_PRIVILEGES", access: "COMPLIANCE_INTERNAL_CONFIG_WRITE" },
};
export type Group = "all" | "people" | "refused" | "access";
export const GROUP_NAME = [["all", "Everything"], ["people", "What people did in roll"], ["refused", "Who was turned away"], ["access", "Users, roles and keys"]] as const satisfies readonly (readonly [Group, string])[];

/** What roll's own entries say was done. One that isn't here is said by its name. */
const DID: Record<string, string> = {
  "cluster.create": "made it",
  "cluster.settings.set": "changed its settings",
  "cluster.allowlist.set": "changed who gets in by address",
  "cluster.spend_cap.set": "changed what it may cost",
  "cluster.delete": "deleted it",
  "cluster.restore": "brought it back",
  "cluster.reset": "took it back in time",
  "cluster.backup.restore": "brought an index back from a copy",
  "cluster.unload": "put it to sleep",
  "cluster.branch.create": "made a branch",
  "cluster.password.rotate": "gave it a new password",
  "cluster.console.request": "ran",
  "cluster.key.create": "made a key",
  "cluster.key.delete": "revoked a key",
  "cluster.browser_key.create": "made a key for a page",
  "cluster.browser_key.revoke": "revoked a page's key",
  "cluster.browser_key.rotate": "gave a page's key a new secret",
  "cluster.remote.link": "added another cluster to search",
  "cluster.remote.unlink": "stopped searching another cluster",
  "cluster.index.create": "made an index",
  "cluster.index.preset": "made an index for an app",
  "cluster.index.delete": "deleted an index",
  "cluster.index.mapping.set": "added fields",
  "cluster.index.settings.set": "changed an index's settings",
  "cluster.index.bulk": "sent documents",
  "cluster.index.refresh": "refreshed an index",
  "cluster.index.delete_by_query": "deleted documents by a search",
  "cluster.index.update_by_query": "changed documents by a search",
  "cluster.doc.create": "added a document",
  "cluster.doc.put": "changed a document",
  "cluster.doc.delete": "deleted a document",
  "cluster.migrate.start": "started an import",
  "cluster.synonyms.put": "changed a list of synonyms",
  "cluster.synonyms.delete": "deleted a list of synonyms",
  "cluster.synonyms.rule.put": "changed a synonym",
  "cluster.synonyms.rule.delete": "deleted a synonym",
  "cluster.query_rules.put": "changed what comes first",
  "cluster.query_rules.delete": "deleted what comes first",
  "cluster.judgments.put": "changed which results are right",
  "cluster.judgments.delete": "deleted which results are right",
  "cluster.judgments.from_clicks": "took the right results from clicks",
  "cluster.suggestions.rebuild": "made the suggestions again",
  "cluster.saved_search.create": "kept a search for everybody",
  "cluster.saved_search.update": "changed a kept search",
  "cluster.saved_search.delete": "deleted a kept search",
  "cluster.alert.create": "set an alert",
  "cluster.alert.delete": "deleted an alert",
  "cluster.alert.test": "sent a test of an alert",
  "cluster.export.set": "changed where its numbers are sent",
  "cluster.export.delete": "stopped sending its numbers",
  "cluster.export.test": "tried sending its numbers",
  "cluster.export.skip": "skipped numbers that couldn't be sent",
  "cluster.browser_key.copy": "copied the pages' keys",
  "cluster.browser_key.prune": "cleared away old page keys",
  "cluster.repository.put": "added a place for snapshots",
  "cluster.connector.stream_link": "filled an index from a stream",
  "cluster.connector.postgres_link": "filled an index from Postgres",
  "cluster.connector.postgres_unlink": "stopped filling an index from Postgres",
  "cluster.connector.postgres_pause": "paused filling an index",
  "cluster.connector.postgres_resume": "went on filling an index",
  "cluster.site_verification.start": "began proving a site is theirs",
  "cluster.site_verification.check": "checked a site is theirs",
  "cluster.site_verification.delete": "removed a site",
  "cluster.unknown": "did something roll has no name for",
  "cluster.read": "looked",
};
const SAW: Record<string, string> = {
  authentication_failed: "couldn't sign in",
  FAILED_LOGIN: "couldn't sign in",
  anonymous_access_denied: "asked without signing in",
  access_denied: "wasn't allowed to",
  MISSING_PRIVILEGES: "wasn't allowed to",
  run_as_denied: "wasn't allowed to act as somebody else",
  security_config_change: "changed",
  COMPLIANCE_INTERNAL_CONFIG_WRITE: "changed",
  access_granted: "was let in:",
  GRANTED_PRIVILEGES: "was let in:",
  authentication_success: "signed in",
  AUTHENTICATED: "signed in",
};

/** The settings by the names they have here. */
const SETTING: Record<string, string> = {
  idle_timeout_s: "when it falls asleep",
  max_in_flight: "requests at once",
  max_body_mb: "the largest request",
  destructive_requires_name: "how indexes are deleted",
  protected: "whether it's protected",
  flavor: "what it answers as",
  cors: "which sites may search it",
  browser_per_minute: "the pace of all pages",
  history_s: "how far back it goes",
  expires_at: "how long it's kept",
};
const text = (v: unknown) => (typeof v === "string" || typeof v === "number" ? `${v}` : "");
/** A document's own name can be somebody's address: a path without it. */
const unnamed = (path: string) => path.replace(/(\/_(?:doc|source|create|update|explain|termvectors))\/[^/?]+/g, "$1/…");
/** What one of roll's entries was about: names, a request as it was sent, which settings. Which document only for who may open them. */
function about(action: string, d: Record<string, unknown>, contents: boolean): Pick<Logged, "what" | "words"> {
  if (text(d.method)) return { what: `${d.method} ${contents ? text(d.path) : unnamed(text(d.path))}` };
  if (action === "cluster.settings.set") return { words: Array.isArray(d.settings) ? d.settings.map((s) => SETTING[s] ?? text(s).replace(/_/g, " ")).join(", ") : undefined };
  if (action === "cluster.spend_cap.set") return { words: d.to ? `$${text(d.to)} a month` : "no limit" };
  if (Array.isArray(d.ip_allowlist)) return d.ip_allowlist.length ? { what: d.ip_allowlist.map(text).join(", ") } : { words: "from everywhere" };
  const of = [d.branch_name ?? d.from_name ?? d.index ?? d.alias ?? d.name ?? d.preset ?? d.key, contents && d.doc].map(text).filter(Boolean);
  return { what: of.join("/") || undefined };
}

type Logged = {
  at: number;
  actor: string | null;
  who: string;
  did: string;
  /** Written as code: a request, an action of the engine's, a name. */
  what?: string;
  /** Said in words. */
  words?: string;
  from: string | null;
  /** How it ended, unless well. */
  end?: string;
};
/** One entry in a line: who, what they did, and to what. */
export function logged(a: AuditEntry, contents: boolean): Logged {
  const r = auditRow(a);
  const by = { at: r.at_ms / 1000, actor: r.actor, who: r.user === "roll (its own work)" ? "roll" : (r.user ?? "Somebody"), from: r.address };
  if (/^roll_control$/i.test(a.event)) {
    const e = a.entry;
    const action = text(e["event.action"] ?? e.audit_request_privilege);
    const detail = e["roll.detail"] ?? e.audit_roll_detail;
    const refused = (e["event.outcome"] ?? e.audit_roll_outcome) === "refused";
    return {
      ...by,
      did: DID[action] ?? action.replace(/^cluster\./, "").replace(/[._]/g, " "),
      ...(detail && typeof detail === "object" ? about(action, detail as Record<string, unknown>, contents) : {}),
      end: r.failure ? (refused ? "refused" : "it failed") : undefined,
    };
  }
  const did = SAW[a.event] ?? a.event.replace(/_/g, " ").toLowerCase();
  const changed = /config/i.test(a.event);
  // "indices:data/read/search" on an index is reading it.
  const may = /^indices:data\/(read|write)\//.exec(r.action ?? "")?.[1];
  if (may && r.target && did.endsWith("to")) return { ...by, did: `${did} ${may === "read" ? "read" : "write to"}`, what: r.target };
  return { ...by, did, what: (changed ? (r.target ?? r.action) : did.endsWith("to") || did.endsWith(":") ? [r.action, r.target && `on ${r.target}`].filter(Boolean).join(" ") : null) || undefined };
}
