import type { Finding } from "@roll/secrets/types";

/**
 * What each of roll secrets' findings is called, as a person reads it: Health's sections and
 * Home's "Secrets to fix" both say it (Home never shows the issue's id). A `Record` over every
 * issue, so a new one without a name doesn't compile. Its own file: Home carries it, not Health.
 */
export const ISSUE_TITLE: Record<Finding["issue"], string> = {
  leaked: "Leaked",
  resource_leaked: "Password leaked",
  decoy_used: "Decoy used",
  production_unprotected: "Production isn't protected",
  backup_left: "Backups that left",
  off_policy: "Below roll's policy",
  identity_refused: "Identities that can't log in",
  backup_failing: "Backups failing",
  sink_failing: "Audit streams failing",
  expired: "Expired",
  rotation_failing: "Rotation failing",
  link_lapsed: "Links whose writer lost the resource",
  revoke_failing: "Not revoked yet",
  missing: "Missing",
  exposed: "Exposed",
  public: "In the browser",
  weak: "Weak",
  public_repo_no_leak_rotation: "Public repositories, leaks not rotated",
  unplaced: "No placement",
  kubernetes_unscoped: "Clusters open to every namespace",
  operator_made: "Made as the operator",
  sync_stopped: "Syncs stopped",
  sync_holds_sensitive: "Sensitive keys still at a target",
  syncs_faked: "Syncs go to a local fake",
  stored_cloud_key: "Cloud keys kept in roll",
  identity_by_name: "Identities that trust a name",
  identity_any_ref: "Identities that take any branch",
  ca_public_domain: "CAs for public domains",
  ca_key_unopened: "CA keys that don't open",
  renewal_ending: "Renewals ending",
  renewal_ended: "Renewals ended",
  expiring: "Expiring",
  certificate_expiring: "Certificates ending",
  stale: "Stale",
  unread: "Unread",
  unreferenced: "Not in the code",
};

/** Where a database's own password is made new, on its page: a stream has logins instead of one password. */
export const resetAt = ({ kind, branch }: NonNullable<Finding["resource"]>) => ({ place: "settings", item: kind === "stream" ? "keys" : "who", branch: branch ?? null });
