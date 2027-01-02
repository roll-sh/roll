//! roll apps' catalog: one `code_sql` database (SQLite at `<home>/apps.db` on one node, the system
//! database's `apps` schema in a cluster). Every read-then-write is one [`Db::write`] closure, and
//! closures only touch the database (they may re-run on Postgres).
//!
//! Variable values are sealed ([`Sealer`]) with their service, environment and name as associated
//! data, so a value copied to another row doesn't open.

use crate::model::*;
use crate::{Code, Error, Result};
use roll_crypto::aead::Aes256Gcm;
use base64::Engine;
use code_sql::{Db, OptionalExtension, params};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A delivery due ([`Store::due_deliveries`]): its id, target, event seq, tries so far, and
/// whether it's an escalation (no one acknowledged the alert in time).
pub type DueDelivery = (String, String, i64, u32, bool);

/// A dropped build cache: its project and cache, and the objects to delete.
pub type DroppedCache = ((String, String), Vec<String>);

/// How many hours of hourly metrics are kept past the week of minutes (90 days in all).
pub const HOURS_KEPT: i64 = 83 * 24;
/// How long a same-environment `roll://` reference kept before roll apps bound them to who chose
/// them (one no audit entry names a person for) still resolves as the service's runtime, from the
/// first start of the version that binds them: re-saved, it's bound; past this, it's refused.
pub const UNBOUND_REF_WINDOW_MS: i64 = 14 * 86_400_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS services (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    name TEXT NOT NULL,
    source TEXT NOT NULL,
    build TEXT NOT NULL,
    run TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (project, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS environments (
    service TEXT NOT NULL,
    name TEXT NOT NULL,
    branch TEXT,
    ephemeral INTEGER NOT NULL,
    active TEXT,
    slug TEXT NOT NULL UNIQUE,
    port INTEGER,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (service, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deployments (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    status TEXT NOT NULL,
    cause TEXT NOT NULL,
    revision TEXT,
    message TEXT NOT NULL,
    image TEXT,
    plan TEXT,
    rollback_of TEXT,
    error TEXT,
    run TEXT NOT NULL,
    vars_hash TEXT NOT NULL,
    upload TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    ready_ms INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS deployments_env ON deployments (service, env, created_at);
CREATE TABLE IF NOT EXISTS registry_auth (
    service TEXT PRIMARY KEY,
    server TEXT NOT NULL,
    username TEXT NOT NULL,
    sealed TEXT NOT NULL
) WITHOUT ROWID;
-- A signed-in visitor's one-use ticket to an environment (a minute), and the session it opens
-- there (a host-only cookie), each kept by its token's SHA-256.
CREATE TABLE IF NOT EXISTS visit_tickets (
    hash TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    user_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS visit_sessions (
    hash TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    user_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS trace_ingest (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    sealed TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- Where an environment's variables live once they move into roll secrets, the service's own folder
-- (docs/apps/README.md, roll secrets as the env store): `requested` (a change request opened as
-- the person who deployed, waiting), `moved` (written: the moved rows are marked and read from the
-- folder, kept until a deploy resolves from it), `folder` (confirmed: the rows are gone, and new
-- plain variables are written there) or `declined` (its request ended unapplied: roll apps' own,
-- and deploys don't ask again). No row: roll apps' own, as before.
CREATE TABLE IF NOT EXISTS env_stores (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    state TEXT NOT NULL,
    names TEXT NOT NULL,
    request TEXT,
    seq INTEGER,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- Callers (a token's grant id, a person's `usr_…`, `operator`) roll secrets refused moving an
-- environment's variables: a deploy of theirs doesn't ask again until the variables change or a
-- move is asked for (`POST …/variables/move`).
CREATE TABLE IF NOT EXISTS move_refusals (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    caller TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (service, env, caller)
) WITHOUT ROWID;
-- A link's keys roll apps put in a service's roll secrets folder, per environment
-- (docs/apps/links-in-secrets.md): `names` (JSON), every name it wrote or asked to write there and
-- hasn't seen deleted, the only keys an unlink, a prefix change or the service's delete removes
-- (never one someone put there themselves); `request`, the change request it's waiting on (a
-- deploy doesn't open another); `refused`, the caller roll secrets refused writing them (their
-- deploys don't ask again until a move or the link is asked for).
CREATE TABLE IF NOT EXISTS link_keys (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    names TEXT NOT NULL,
    request TEXT,
    refused TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY (service, env, kind, ref)
) WITHOUT ROWID;
-- A moved service's link keys roll secrets didn't delete from a project it left (`project`'s
-- folder of `env`): `names` (JSON), tried again at its next move or delete
-- (`Apps::leave_link_keys`), and by the prune sweep when `maker` (who offered or made the move, as
-- roll secrets records a maker) is known, at `next_at`, `why` the last refusal. Kept past the
-- service's purge: a row goes only once its keys are gone.
CREATE TABLE IF NOT EXISTS left_link_keys (
    service TEXT NOT NULL,
    project TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    names TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (service, project, env, kind, ref)
) WITHOUT ROWID;
-- Who chose a variable's roll:// reference into another environment (roll secrets' maker): each
-- deploy reads it as them.
CREATE TABLE IF NOT EXISTS variable_makers (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    maker TEXT NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
-- A reference kept before roll apps bound references that the deploys couldn't bind to who set it
-- (nobody named, or roll secrets refused them): not tried again until the variable is written.
CREATE TABLE IF NOT EXISTS variable_bind_tries (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    reference TEXT NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
-- A remote build cache (Turborepo, Nx), one a project's environment and source (`ns`,
-- `build_cache::scope`): its builds' token, sealed, found by its hash on each request; and what it
-- holds, each artifact's bytes in object storage under a key of its own upload's.
CREATE TABLE IF NOT EXISTS build_cache_tokens (
    project TEXT NOT NULL,
    ns TEXT NOT NULL,
    sealed TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE,
    PRIMARY KEY (project, ns)
);
CREATE TABLE IF NOT EXISTS build_cache_artifacts (
    project TEXT NOT NULL,
    ns TEXT NOT NULL,
    hash TEXT NOT NULL,
    object TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    duration_ms INTEGER,
    tag TEXT,
    used_at INTEGER NOT NULL,
    PRIMARY KEY (project, ns, hash)
) WITHOUT ROWID;
-- Provenance on roll's builds (`provenance`): each project's signing key (PKCS#8, sealed) and its
-- public key, made once; each built image's signed statement (a DSSE envelope).
CREATE TABLE IF NOT EXISTS provenance_keys (
    project TEXT PRIMARY KEY,
    sealed TEXT NOT NULL,
    public TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS image_provenance (
    image TEXT PRIMARY KEY,
    envelope TEXT NOT NULL
);
-- Next.js's cache across an environment's instances (`next_cache`): their token, sealed, found by
-- its hash on each request; its entries, each one's bytes in object storage under a key of its
-- own upload's (`scope` is a deployment's, or `data` for Next's fetch cache, which every
-- deployment shares); and its tags' invalidations, kept while an entry written before them is.
CREATE TABLE IF NOT EXISTS next_cache_tokens (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    sealed TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE,
    PRIMARY KEY (service, env)
);
CREATE TABLE IF NOT EXISTS next_cache_entries (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    scope TEXT NOT NULL,
    key TEXT NOT NULL,
    object TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    tags TEXT NOT NULL,
    written_at INTEGER NOT NULL,
    expires_at INTEGER,
    used_at INTEGER NOT NULL,
    PRIMARY KEY (service, env, scope, key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS next_cache_tags (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    tag TEXT NOT NULL,
    stale_at INTEGER,
    expired_at INTEGER,
    at INTEGER NOT NULL,
    PRIMARY KEY (service, env, tag)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS next_cache_tags_at ON next_cache_tags (service, env, at);

-- Where an environment's instances read roll's OIDC tokens: its URL's token, sealed.
CREATE TABLE IF NOT EXISTS oidc_access (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    sealed TEXT NOT NULL,
    -- Its SHA-256, to find it by a leaked copy (`Apps::revoke_leaked_oidc`).
    hash TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS runtime_config (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    config TEXT,
    version INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS github_events (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    event TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS github_deployments (
    deployment TEXT PRIMARY KEY,
    github INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS git_github (
    service TEXT PRIMARY KEY,
    installation INTEGER NOT NULL,
    repo TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS git_auth (
    service TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    username TEXT NOT NULL,
    sealed TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS env_access (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- What happened to services, in order, each written in the change's own transaction: the feed
-- consumers that must not miss one read (GET /v1/apps/events). Kept 7 days.
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    deployment TEXT,
    data TEXT NOT NULL
);
-- An audit entry of a change of many writes (an environment's settings), kept with the change's
-- first write until the change is done and its entry says all of it (`Apps::finish_audit`). One a
-- crash left goes to `events` as it is ([`Store::publish_stale_audits`]).
CREATE TABLE IF NOT EXISTS audit_pending (
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    project TEXT,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS notify_targets (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    kind TEXT NOT NULL,
    host TEXT NOT NULL,
    url_sealed TEXT NOT NULL,
    secret_sealed TEXT,
    events TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS notify_deliveries (
    id TEXT PRIMARY KEY,
    target TEXT NOT NULL,
    event INTEGER NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    code INTEGER,
    error TEXT,
    at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS notify_due ON notify_deliveries (status, next_at);
-- The people a project's email notifications went to in each hour (unix ms / 3,600,000): its
-- send budget, kept across restarts and nodes.
CREATE TABLE IF NOT EXISTS notify_mail (
    project TEXT NOT NULL,
    hour INTEGER NOT NULL,
    sent INTEGER NOT NULL,
    PRIMARY KEY (project, hour)
) WITHOUT ROWID;
-- Each person's own email from a project (`…/notifications/me`): a `MyNotifications` as JSON,
-- which only narrows what the project's email targets send them.
CREATE TABLE IF NOT EXISTS notify_prefs (
    project TEXT NOT NULL,
    person TEXT NOT NULL,
    pref TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project, person)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS ci_waits (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    landing INTEGER NOT NULL,
    sha TEXT NOT NULL,
    message TEXT NOT NULL,
    author TEXT,
    since INTEGER NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS form_submissions (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    form TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    fields_sealed TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS form_submissions_by_form ON form_submissions (service, env, form, created_at);
-- A template database's saved queries (`template_saved.rs`): the text sealed for its row.
CREATE TABLE IF NOT EXISTS saved_queries (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    sealed TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS saved_queries_env ON saved_queries (service, env);
-- A saved query's earlier texts (`template_saved.rs`), each sealed for its row
-- (`saved-query-version:<service>/<env>/<saved>/<id>`): `number` is the version it was, written
-- by `created_by` at `created_at`. At most `MAX_VERSIONS` a query, the oldest dropped.
CREATE TABLE IF NOT EXISTS saved_query_versions (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    saved TEXT NOT NULL,
    number INTEGER NOT NULL,
    sealed TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS saved_query_versions_saved ON saved_query_versions (saved, number);
-- A saved query's links: their tokens' hashes only.
CREATE TABLE IF NOT EXISTS query_links (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    saved TEXT NOT NULL,
    hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    created_by TEXT,
    reads INTEGER NOT NULL,
    last_read_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS query_links_saved ON query_links (service, env, saved);
-- A link's last result (`template_saved.rs`), sealed for its link: what a read answers while it's
-- younger than the link's `max_age`. `bytes` is the sealed size, which the bounds count; `key_id`
-- the key it's sealed with (a rotation drops the others').
CREATE TABLE IF NOT EXISTS query_results (
    link TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    saved TEXT NOT NULL,
    sealed TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    at INTEGER NOT NULL,
    key_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS query_results_env ON query_results (service, env, at, bytes);
CREATE INDEX IF NOT EXISTS query_results_at ON query_results (at, bytes);
-- A person's recent Data tab runs in an environment (`template_history.rs`): the text sealed for its
-- row and person (`query-history:<service>/<env>/<person>/<id>`), when it ran, the rows it answered
-- (none when it failed) and how long it took. At most `MAX_HISTORY` a person an environment.
CREATE TABLE IF NOT EXISTS query_history (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    person TEXT NOT NULL,
    sealed TEXT NOT NULL,
    at INTEGER NOT NULL,
    row_count INTEGER,
    failed INTEGER NOT NULL,
    took_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS query_history_person ON query_history (service, env, person, at);
-- A bucket drain's key, minted by roll storage for it: what to revoke when it goes.
CREATE TABLE IF NOT EXISTS drain_links (
    drain TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT NOT NULL
);
-- A drain's key to revoke from `due` (unix ms, the database's clock): one replaced, after a grace
-- (batches on their way, other nodes, still send with it), one whose drain went, or one just made,
-- until the write that gives it to its drain takes the row out ([`Store::hold_drain_key`]). Tried again,
-- waiting twice as long each time (an hour at most), until it's gone; a pass claims a row first.
CREATE TABLE IF NOT EXISTS retired_drain_keys (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT NOT NULL,
    due INTEGER NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    claimed_at INTEGER,
    PRIMARY KEY (kind, ref, kept)
);
CREATE TABLE IF NOT EXISTS log_drains (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    host TEXT NOT NULL,
    url_sealed TEXT NOT NULL,
    secret_sealed TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS project_usage (
    project TEXT NOT NULL,
    hour INTEGER NOT NULL,
    cpu_seconds REAL NOT NULL,
    gb_seconds REAL NOT NULL,
    requests INTEGER NOT NULL,
    egress_bytes INTEGER NOT NULL,
    build_seconds REAL NOT NULL,
    PRIMARY KEY (project, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spend_limits (
    project TEXT PRIMARY KEY,
    alert_usd REAL,
    hard_usd REAL,
    alerted INTEGER,
    capped INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS fences (
    service TEXT PRIMARY KEY,
    epoch INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_vars (
    deployment TEXT PRIMARY KEY,
    sealed TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS apps_sites (
    key TEXT PRIMARY KEY,
    size INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_no_traffic (
    deployment TEXT PRIMARY KEY
) WITHOUT ROWID;
-- A follower's deploy and the leader's deployment it goes live after (`run.release_after`):
-- `state` is waiting (at ready), released (queued again), held_by_release (failed) or ended.
CREATE TABLE IF NOT EXISTS release_waits (
    deployment TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    leader TEXT NOT NULL,
    leader_service TEXT NOT NULL,
    leader_name TEXT NOT NULL,
    state TEXT NOT NULL,
    until_ms INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS release_waits_env ON release_waits (service, env, state);
CREATE TABLE IF NOT EXISTS deploy_secrets (
    deployment TEXT PRIMARY KEY,
    digest TEXT NOT NULL
) WITHOUT ROWID;
-- Where each linked roll Postgres branch and Redis was before a deployment's pre-deploy ran
-- (`data_rollback.rs`): a JSON list of `RestorePoint`s.
CREATE TABLE IF NOT EXISTS deploy_restore_points (
    deployment TEXT PRIMARY KEY,
    points TEXT NOT NULL
) WITHOUT ROWID;
-- Rollbacks with their data (`data_rollback.rs`): `body` is the `DataRollback` as its GET answers,
-- `acting` who its products' restore routes are called as (`Acting::as_kept`), `stopped` what it
-- stopped of the environment (`data_follow::Stopped` as JSON: maintenance, the pause, its
-- schedules), kept before any of it is stopped, so a resumed one puts back exactly that.
-- `finished` is 0 until it's done or failed; until then nothing else deploys there.
CREATE TABLE IF NOT EXISTS data_rollbacks (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    acting TEXT NOT NULL,
    stopped TEXT,
    finished INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    body TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS data_rollbacks_env ON data_rollbacks (service, env, started_at);
CREATE TABLE IF NOT EXISTS status_pages (
    project TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    items TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS status_incidents (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    resolved_at INTEGER,
    auto_key TEXT,
    updates TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS status_incidents_project ON status_incidents (project, started_at);
CREATE TABLE IF NOT EXISTS volume_hours (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    hour INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    PRIMARY KEY (service, env, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS status_days (
    key TEXT NOT NULL,
    day INTEGER NOT NULL,
    ok INTEGER NOT NULL,
    bad INTEGER NOT NULL,
    PRIMARY KEY (key, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_scans (
    deployment TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    summary TEXT NOT NULL,
    items TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_no_cache (
    deployment TEXT PRIMARY KEY
) WITHOUT ROWID;
-- A service's own deploy (docs/mcp.md, Flow guard): the settings and variables hash roll
-- checked before it let the deploy through; one that goes live with any other fails.
CREATE TABLE IF NOT EXISTS deploy_expect (
    deployment TEXT PRIMARY KEY,
    vars_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_steps (
    deployment TEXT NOT NULL,
    step TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (deployment, step)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_keys (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    key TEXT NOT NULL,
    deployment TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (service, env, key)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS deployments_status ON deployments (status);
CREATE TABLE IF NOT EXISTS variables (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    sealed TEXT NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
-- An environment's variables kept as files in its instances (their absolute paths).
-- An environment's CSP reports (`csp`), grouped: how many, first and last seen; at most 500 an
-- environment, kept as long as its logs.
CREATE TABLE IF NOT EXISTS csp_reports (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    directive TEXT NOT NULL,
    blocked TEXT NOT NULL,
    path TEXT NOT NULL,
    disposition TEXT NOT NULL,
    count INTEGER NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    PRIMARY KEY (service, env, directive, blocked, path, disposition)
) WITHOUT ROWID;
-- The directives an environment's CSP reports have named: the first is its `alert.csp`.
CREATE TABLE IF NOT EXISTS csp_directives (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    directive TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    PRIMARY KEY (service, env, directive)
) WITHOUT ROWID;
-- Every error an environment has had (`errors::note_new_errors`), by fingerprint: the first time
-- one is seen is its `error.new` event.
CREATE TABLE IF NOT EXISTS error_groups (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    name TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    PRIMARY KEY (service, env, fingerprint)
) WITHOUT ROWID;
-- A no-traffic deployment's own values for some of its environment's variables (an earlier
-- push on its own copy of the data, roll previews'): sealed, never listed; when its URL was last
-- visited (it's pruned a day after).
CREATE TABLE IF NOT EXISTS deploy_overrides (
    deployment TEXT PRIMARY KEY,
    vars TEXT NOT NULL,
    seen_at INTEGER NOT NULL
) WITHOUT ROWID;
-- A preview environment's views by name (roll previews' flows runs on copies of its data): each
-- runs `source`'s image again as a no-traffic deployment of its own (`deployment`, whose values
-- are its `deploy_overrides`), shut in. Made with its deployment, dropped with it.
CREATE TABLE IF NOT EXISTS env_views (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    source TEXT NOT NULL,
    deployment TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
-- A project's image signing keys (PEM) and whether its image services must meet them
-- (`signing.rs`).
CREATE TABLE IF NOT EXISTS project_signing (
    project TEXT PRIMARY KEY,
    keys TEXT NOT NULL,
    required INTEGER NOT NULL
) WITHOUT ROWID;
-- Environments' private networks into the customer's own (`peering.rs`): the WireGuard
-- config's or Tailscale auth key's roll:// reference and who it's read as, never the value; its
-- routes as JSON. kind: `wireguard`, `tailscale`, or `tailscale <login server URL>`.
CREATE TABLE IF NOT EXISTS env_peering (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    secret TEXT NOT NULL,
    maker TEXT NOT NULL,
    routes TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- Deployments whose instances run closed (egress roll: placeholders and interception), so any
-- node can tell whether a project environment still uses its placeholders.
CREATE TABLE IF NOT EXISTS deploy_closed (
    deployment TEXT PRIMARY KEY
) WITHOUT ROWID;
-- Sandboxes (short-lived containers made by API, `sandboxes.rs`): each one's container and its end.
CREATE TABLE IF NOT EXISTS sandboxes (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    image TEXT NOT NULL,
    cpu REAL NOT NULL,
    memory_mb INTEGER NOT NULL,
    variables INTEGER NOT NULL,
    network TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
-- Branches whose delete failed, tried again each minute until it works.
CREATE TABLE IF NOT EXISTS orphan_branches (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (kind, ref, kept)
) WITHOUT ROWID;
-- Data copies' own logins (`data_copy`): recorded when made, forgotten once ended, so one a
-- stopped node left is ended by whoever has the service next.
CREATE TABLE IF NOT EXISTS copy_logins (
    service TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (kind, ref, kept)
) WITHOUT ROWID;
-- Data copies that follow their source (`data_follow`): made before anything is made on either
-- side, forgotten once the subscription and the source's slot are both gone. `source` is the
-- source's URL sealed; `slot`: the source's slot (and the publication, when the copy made it) may
-- be there; `subscribed`: the target's subscription may be there.
CREATE TABLE IF NOT EXISTS copy_follows (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    ref TEXT NOT NULL,
    name TEXT NOT NULL,
    publication TEXT NOT NULL,
    made_publication INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL,
    state TEXT NOT NULL,
    slot INTEGER NOT NULL DEFAULT 0,
    subscribed INTEGER NOT NULL DEFAULT 0,
    started INTEGER NOT NULL,
    following_since INTEGER,
    warned INTEGER NOT NULL DEFAULT 0,
    said TEXT
);
-- Environments whose schedules don't run (scheduled: false): a cron's and run.schedules.
CREATE TABLE IF NOT EXISTS env_unscheduled (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- A UDP service's port per environment (run.udp), from the node's UDP range.
CREATE TABLE IF NOT EXISTS udp_ports (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    port INTEGER NOT NULL UNIQUE,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
-- Environments with data of their own (data: branch), and the branch each linked database
-- made for one: its sealed variables and what deletes it (shared by an environment's services).
CREATE TABLE IF NOT EXISTS env_data (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS env_branches (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    kept TEXT NOT NULL,
    vars TEXT NOT NULL,
    PRIMARY KEY (service, env, kind, ref)
) WITHOUT ROWID;
-- A branch being made for an environment's link (one per project, environment and resource,
-- whichever of its services asks): claimed, with the name it's made as, before it's made, so two
-- requests never make two. Its maker keeps `at` fresh; a claim left longer than
-- `BRANCH_CLAIM_STALE_MS` is a stopped maker's, and the branch of its name an orphan.
CREATE TABLE IF NOT EXISTS branch_claims (
    project TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    name TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (project, env, kind, ref)
) WITHOUT ROWID;
-- An environment with data of its own: the links it has no copy of, and why. `failed = 0`: the
-- project's previews leave it out (`skip`, or a data mode the kind hasn't); 1: its branch failed
-- (a mask failing or refusing, the product away), in roll previews' words, until one is made.
-- Asked again at each deploy.
CREATE TABLE IF NOT EXISTS env_left_out (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    why TEXT NOT NULL,
    failed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (service, env, kind, ref)
) WITHOUT ROWID;
-- A deployment's edge settings from its tree's roll.toml (`EdgeFile`, every block), copied to a
-- promotion or a rollback of it: they travel with the image.
CREATE TABLE IF NOT EXISTS deploy_edge (
    deployment TEXT PRIMARY KEY,
    file TEXT NOT NULL
) WITHOUT ROWID;
-- Who started a deployment, as a person (their session's, their own token's, the operator's): what
-- an approval is compared with.
CREATE TABLE IF NOT EXISTS deploy_people (
    deployment TEXT PRIMARY KEY,
    person TEXT NOT NULL
) WITHOUT ROWID;
-- Who pushed a deployment's commit, as roll's GitHub App's verified delivery said (`sender.id`):
-- an `author` email target's account, when one linked that GitHub user.
CREATE TABLE IF NOT EXISTS deploy_pushers (
    deployment TEXT PRIMARY KEY,
    github_id INTEGER NOT NULL
) WITHOUT ROWID;
-- Who approved putting a deployment live (an environment's `approvals`), one row a person.
CREATE TABLE IF NOT EXISTS deploy_approvals (
    deployment TEXT NOT NULL,
    approver TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (deployment, approver)
) WITHOUT ROWID;
-- Variables only its instances get, never a build's steps (Vercel's and Netlify's scopes).
CREATE TABLE IF NOT EXISTS variable_runtime_only (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS variable_files (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    PRIMARY KEY (service, env, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS links (
    service TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    prefix TEXT NOT NULL,
    PRIMARY KEY (service, kind, ref)
) WITHOUT ROWID;
-- A link's credential to revoke once nothing runs with it (a rotation's old one, or the new one
-- of a rotation rolled back): every deployment of the service made after `since` and up to
-- `until` (unix ms, the database's clock) may hold it. `sealed` is what revoking it needs
-- (`Minted::kept`, which can hold a key), found by its SHA-256; a pass claims a row before it
-- revokes (`claimed_at`). 0 and 0: nothing may run with it, as its link is gone or never kept it
-- ([`Store::owe_revocation`]).
CREATE TABLE IF NOT EXISTS link_revocations (
    service TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    hash TEXT NOT NULL,
    sealed TEXT NOT NULL,
    since INTEGER NOT NULL,
    until INTEGER NOT NULL,
    claimed_at INTEGER,
    tries INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (service, kind, ref, hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS domains (
    hostname TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    token TEXT NOT NULL,
    error TEXT,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS domains_env ON domains (service, env);
-- A project's own preview domain (`*.preview.acme.dev`, roll previews' preview deployment
-- suffix), and the label each preview environment answers to under it.
CREATE TABLE IF NOT EXISTS held_alerts (
    seq INTEGER PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_env ON events (service, env, seq);
-- Alerts, open from their opening event until one closing their key, written in the notifier
-- cursor's own transaction (so none is missed or opened twice). Closed ones stay 30 days, the
-- project's history (`CLOSED_ALERTS_KEPT_MS`): an ack after the close is a 409, not a 404.
CREATE TABLE IF NOT EXISTS apps_alerts (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    alert_key TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    about TEXT NOT NULL,
    opened_at INTEGER NOT NULL,
    closed_at INTEGER,
    acked_by TEXT,
    acked_at INTEGER,
    escalated_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS apps_alerts_key ON apps_alerts (alert_key, closed_at);
-- An event posted as a card to a `chat` target (docs/apps/README.md, Answering from Slack or
-- Discord): one per target and event, so a delivery tried again posts nothing twice, and a press
-- finds what it answers.
CREATE TABLE IF NOT EXISTS chat_cards (
    id TEXT PRIMARY KEY,
    target TEXT NOT NULL,
    event INTEGER NOT NULL,
    kind TEXT NOT NULL,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    deployment TEXT,
    title TEXT NOT NULL,
    detail TEXT NOT NULL,
    -- The posted message's id ('' until it's posted).
    message TEXT NOT NULL,
    -- The share a `rollout.waiting` card's rollout was held at: its buttons answer that step only.
    share INTEGER,
    -- open | answering (the press `claim` holds it, since `claimed_at`) | done
    state TEXT NOT NULL,
    claim TEXT,
    claimed_at INTEGER,
    created_at INTEGER NOT NULL,
    UNIQUE (target, event)
);
CREATE INDEX IF NOT EXISTS apps_alerts_project ON apps_alerts (project, closed_at, seq);
-- A project's history, newest first whatever its state.
CREATE INDEX IF NOT EXISTS apps_alerts_history ON apps_alerts (project, seq);
-- An alert sent to a target that escalates: due at `due_at`, then `sent` (claimed once) or
-- `dropped` (acknowledged or closed first).
CREATE TABLE IF NOT EXISTS alert_escalations (
    alert TEXT NOT NULL,
    target TEXT NOT NULL,
    to_target TEXT NOT NULL,
    due_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (alert, target)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS alert_escalations_due ON alert_escalations (state, due_at);
CREATE TABLE IF NOT EXISTS alert_silences (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    until_ms INTEGER NOT NULL,
    alerts TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS alert_silences_env ON alert_silences (service, env);
-- An upload's Git checkout (`roll up`), carried by what's made from it (a redeploy, a promote,
-- a rollback).
CREATE TABLE IF NOT EXISTS deploy_git (
    deployment TEXT PRIMARY KEY,
    branch TEXT,
    dirty INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS deploy_git_tags (
    deployment TEXT PRIMARY KEY,
    tag TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS env_deploy_tags (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    pattern TEXT NOT NULL,
    seen TEXT NOT NULL,
    PRIMARY KEY (service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS domain_claims (
    hostname TEXT NOT NULL,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    token TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (hostname, service, env)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS project_boards (
    project TEXT PRIMARY KEY,
    panels TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS status_domains (
    project TEXT PRIMARY KEY,
    hostname TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    token TEXT NOT NULL,
    error TEXT,
    tls TEXT NOT NULL DEFAULT 'none',
    tls_error TEXT,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS preview_domains (
    project TEXT PRIMARY KEY,
    hostname TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL,
    token TEXT NOT NULL,
    error TEXT,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS preview_hosts (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    project TEXT NOT NULL,
    label TEXT NOT NULL,
    PRIMARY KEY (service, env),
    UNIQUE (project, label)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    deployment TEXT NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS runs_env ON runs (service, env, started_at);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    deployment TEXT NOT NULL,
    command TEXT NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS jobs_env ON jobs (service, env, started_at);
CREATE TABLE IF NOT EXISTS metrics (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    minute INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    p50_ms REAL NOT NULL,
    p95_ms REAL NOT NULL,
    p99_ms REAL NOT NULL,
    cpu REAL NOT NULL,
    memory_bytes INTEGER NOT NULL,
    instances INTEGER NOT NULL,
    cold_starts INTEGER NOT NULL,
    cold_start_ms REAL NOT NULL,
    PRIMARY KEY (service, env, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS metrics_hourly (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    hour INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    p50_ms REAL NOT NULL,
    p95_ms REAL NOT NULL,
    p99_ms REAL NOT NULL,
    cpu REAL NOT NULL,
    memory_bytes INTEGER NOT NULL,
    instances INTEGER NOT NULL,
    cold_starts INTEGER NOT NULL,
    cold_start_ms REAL NOT NULL,
    egress_bytes INTEGER NOT NULL,
    over_capacity INTEGER NOT NULL,
    PRIMARY KEY (service, env, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS route_metrics (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    route TEXT NOT NULL,
    minute INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    p95_ms REAL NOT NULL,
    PRIMARY KEY (service, env, route, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS route_metrics_hourly (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    route TEXT NOT NULL,
    hour INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    errors INTEGER NOT NULL,
    p95_ms REAL NOT NULL,
    PRIMARY KEY (service, env, route, hour)
) WITHOUT ROWID;
-- Traffic between services (flows.rs): what `peer` (a service on the same private network, so
-- of the same project and environment) sent `service`'s instances in `env` and got back, by
-- minute, counted where it was called; rolled up into hours as `metrics` is.
CREATE TABLE IF NOT EXISTS traffic_metrics (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    peer TEXT NOT NULL,
    minute INTEGER NOT NULL,
    conns INTEGER NOT NULL,
    bytes_in INTEGER NOT NULL,
    bytes_out INTEGER NOT NULL,
    resets INTEGER NOT NULL,
    PRIMARY KEY (service, env, peer, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS traffic_metrics_hourly (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    peer TEXT NOT NULL,
    hour INTEGER NOT NULL,
    conns INTEGER NOT NULL,
    bytes_in INTEGER NOT NULL,
    bytes_out INTEGER NOT NULL,
    resets INTEGER NOT NULL,
    PRIMARY KEY (service, env, peer, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS usage (
    service TEXT NOT NULL,
    env TEXT NOT NULL,
    hour INTEGER NOT NULL,
    cpu_seconds REAL NOT NULL,
    gb_seconds REAL NOT NULL,
    requests INTEGER NOT NULL,
    egress_bytes INTEGER NOT NULL,
    build_seconds REAL NOT NULL,
    PRIMARY KEY (service, env, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
-- A service offered to another owner's project (moving.rs): `pending` until it's `accepted` or
-- `cancelled`; a pending one past `expires_at` reads as `expired`. An accepted one keeps its
-- answer (`result`), `stopped_at` is when what ran before it was stopped, `revoked_at` when the
-- tokens that named it by id were revoked (each once: what its new owner starts or makes later is
-- left alone), and `settled_at` when everything that follows its write was done (NULL: still to
-- finish, by a repeated accept or its owner's next resume; nothing of it is resumed until then).
CREATE TABLE IF NOT EXISTS service_transfers (
    id TEXT PRIMARY KEY,
    service TEXT NOT NULL,
    service_name TEXT NOT NULL,
    from_project TEXT NOT NULL,
    to_project TEXT NOT NULL,
    by_actor TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    decided_by TEXT,
    decided_at INTEGER,
    result TEXT,
    stopped_at INTEGER,
    revoked_at INTEGER,
    settled_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS service_transfers_service ON service_transfers (service, created_at);
CREATE INDEX IF NOT EXISTS service_transfers_to ON service_transfers (to_project, created_at);
CREATE INDEX IF NOT EXISTS service_transfers_from ON service_transfers (from_project, created_at);
";

/// Variable values at rest: AES-256-GCM under a key derived from the deployment key (or the
/// node's own key file), with the row's identity as associated data. Stored as base64 of
/// `rav1 ‖ nonce ‖ ciphertext`. It also holds the key mails' unsubscribe links are signed with,
/// derived from the same secret (so every node checks a link any node made). Sealed and signed with
/// the current deployment key; opened and checked with the previous and next ones too, while a
/// rotation runs (docs/secrets.md, "Key rotation"). A node that sealed with its own key file
/// before it was given the deployment key keeps opening with it after those ([`Sealer::also_opening`]),
/// never sealing: a value is sealed with the deployment key when it's next written.
#[derive(Clone)]
pub struct Sealer(roll_keyring::Ring<SealerKey>, Option<SealerKey>, Keys);

/// Which other keys open besides the current one (what the reseal may move onto it).
#[derive(Clone, Copy, Default)]
struct Keys {
    /// A rotation's previous key.
    previous: bool,
    /// A fleet's next key (`ROLL_SECRET_KEY_NEXT`): this node isn't the rotation's yet.
    next: bool,
}

#[derive(Clone)]
struct SealerKey(Aes256Gcm, [u8; 32]);

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

impl Sealer {
    /// One secret alone (a node's own key file).
    pub fn new(secret: &str) -> anyhow::Result<Sealer> {
        Ok(Sealer(roll_keyring::Ring::of(Sealer::key(secret)?), None, Keys::default()))
    }

    /// The deployment key: its current key seals, every one opens.
    pub fn with_keys(keys: &roll_keyring::DeploymentKeys) -> anyhow::Result<Sealer> {
        Ok(Sealer(keys.ring(Sealer::key)?, None, Keys { previous: keys.previous().is_some(), next: keys.next().is_some() }))
    }

    /// `former` (the node's own key file, from before it had the deployment key) opens too, after
    /// every deployment key; nothing is sealed or signed with it.
    pub fn also_opening(self, former: &str) -> anyhow::Result<Sealer> {
        Ok(Sealer(self.0, Some(Sealer::key(former)?), self.2))
    }

    fn key(secret: &str) -> anyhow::Result<SealerKey> {
        anyhow::ensure!(secret.trim().len() >= 32, "the apps sealing key must be at least 32 characters");
        let key = Sha256::digest(format!("roll-apps-variables:{}", secret.trim()).as_bytes());
        let links = Sha256::digest(format!("roll-apps-unsubscribe:{}", secret.trim()).as_bytes());
        Ok(SealerKey(Aes256Gcm::new(&key.into()), links.into()))
    }

    /// The key an email notification's one-click unsubscribe link is signed with.
    pub(crate) fn unsubscribe_key(&self) -> &[u8] {
        &self.0.sealing().1
    }

    /// Whether `check` holds for a key a link may have been signed with (the previous and next
    /// deployment keys' too).
    pub(crate) fn any_unsubscribe_key(&self, mut check: impl FnMut(&[u8]) -> bool) -> bool {
        self.0.any(|k| check(&k.1)) || self.1.as_ref().is_some_and(|k| check(&k.1))
    }

    fn seal(&self, aad: &str, value: &str) -> String {
        let mut out = b"rav1".to_vec();
        out.extend(self.0.sealing().0.seal(aad.as_bytes(), value.as_bytes()));
        base64::engine::general_purpose::STANDARD.encode(out)
    }

    /// The current key's id: what it is, never the key (a hash under its own label).
    pub fn key_id(&self) -> String {
        Sealer::id_of(self.0.sealing())
    }

    fn id_of(k: &SealerKey) -> String {
        let id = Sha256::digest([b"roll-apps-key-id:".as_slice(), &k.1].concat());
        id[..6].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The ids of every key that opens here, the current one first.
    fn opening_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        self.0.any(|k| {
            ids.push(Sealer::id_of(k));
            false
        });
        ids.extend(self.1.as_ref().map(Sealer::id_of));
        ids
    }

    /// Whether an older key opens here (a rotation's previous key, or the node's former key file)
    /// and this node seals with the rotation's new key: what [`Store::reseal_page`] moves onto
    /// the current one. A node with a next key set hasn't moved yet: it reseals nothing, so it
    /// never seals a value back under the key that's about to be the previous one.
    pub fn rotating(&self) -> bool {
        (self.2.previous || self.1.is_some()) && !self.2.next
    }

    /// Whether `sealed` opens with the current key alone.
    fn opens_current(&self, aad: &str, sealed: &str) -> bool {
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(sealed) else { return false };
        let Some(rest) = raw.strip_prefix(b"rav1").filter(|r| r.len() >= 28) else { return false };
        self.0.sealing().0.open(aad.as_bytes(), rest).is_some()
    }

    fn open(&self, aad: &str, sealed: &str) -> Result<String> {
        let bad = || Error::Internal(format!("variable {aad} doesn't open with this key"));
        let raw = base64::engine::general_purpose::STANDARD.decode(sealed).map_err(|_| bad())?;
        let rest = raw.strip_prefix(b"rav1").ok_or_else(bad)?;
        let decrypt = |k: &SealerKey| k.0.open(aad.as_bytes(), rest);
        let pt = self.0.open(decrypt).or_else(|| self.1.as_ref().and_then(decrypt)).ok_or_else(bad)?;
        String::from_utf8(pt.to_vec()).map_err(|_| bad())
    }
}

#[path = "reseal.rs"]
mod reseal;
#[path = "saved_queries_store.rs"]
mod saved_queries;
#[path = "query_history_store.rs"]
mod query_history;
pub use reseal::Resealed;

/// Where a followed copy is (`copy_follows.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowState {
    /// The first copy runs (or the process that ran it stopped).
    Copying,
    /// The subscription streams the source's changes.
    Following,
    /// A cutover runs.
    CuttingOver,
    /// Its subscription and the source's slot are being dropped (a cancel, a cutover's end, a
    /// copy that failed, an abandoned follow), tried again each minute until both are gone.
    Ending,
}

impl FollowState {
    pub fn as_str(self) -> &'static str {
        match self {
            FollowState::Copying => "copying",
            FollowState::Following => "following",
            FollowState::CuttingOver => "cutting_over",
            FollowState::Ending => "ending",
        }
    }

    fn parse(s: &str) -> Result<FollowState> {
        Ok(match s {
            "copying" => FollowState::Copying,
            "following" => FollowState::Following,
            "cutting_over" => FollowState::CuttingOver,
            "ending" => FollowState::Ending,
            other => return Err(Error::Internal(format!("a followed copy in state {other}"))),
        })
    }
}

/// A row of `copy_follows` (its sealed source apart: [`Store::copy_follow_source`]).
#[derive(Clone, Debug, PartialEq)]
pub struct CopyFollow {
    /// The copy's job.
    pub id: String,
    pub service: String,
    pub env: String,
    /// The linked Postgres database it copies into.
    pub target_ref: String,
    /// The subscription's and the source's slot's name (`roll_copy_…`).
    pub name: String,
    pub publication: String,
    /// The copy made the publication (and so drops it).
    pub made_publication: bool,
    pub state: FollowState,
    pub slot: bool,
    pub subscribed: bool,
    pub started: i64,
    pub following_since: Option<i64>,
    pub warned: bool,
    pub said: Option<String>,
    /// The cutover that holds it: while `CuttingOver`, the one running; while `Ending`, one
    /// that ended the follow and has the environment's redeploy onto the target left to do.
    pub cutover: Option<String>,
    /// What that cutover stopped of the environment's, to put back (bits: 1 maintenance,
    /// 2 paused, 4 its schedules).
    pub stopped: u8,
}

const FOLLOW_COLS: &str = "id, service, env, ref, name, publication, made_publication, state, slot, subscribed, started, following_since, warned, said, cutover, stopped";

fn follow_row(r: &code_sql::Row<'_>) -> code_sql::Result<Result<CopyFollow>> {
    let state: String = r.get(7)?;
    let row = CopyFollow {
        id: r.get(0)?,
        service: r.get(1)?,
        env: r.get(2)?,
        target_ref: r.get(3)?,
        name: r.get(4)?,
        publication: r.get(5)?,
        made_publication: r.get::<_, i64>(6)? != 0,
        state: FollowState::Copying,
        slot: r.get::<_, i64>(8)? != 0,
        subscribed: r.get::<_, i64>(9)? != 0,
        started: r.get(10)?,
        following_since: r.get(11)?,
        warned: r.get::<_, i64>(12)? != 0,
        said: r.get(13)?,
        cutover: r.get(14)?,
        stopped: r.get::<_, i64>(15)? as u8,
    };
    Ok(FollowState::parse(&state).map(|state| CopyFollow { state, ..row }))
}

/// A row of `environments`.
/// A push waiting for its commit's checks before it deploys to an environment.
#[derive(Clone, Debug, PartialEq)]
pub struct CiWait {
    pub service: String,
    pub env: String,
    /// The landing's sequence number (its deploys' idempotency key).
    pub landing: i64,
    pub sha: String,
    pub message: String,
    pub author: Option<String>,
    /// Who pushed, by their GitHub id, when roll's GitHub App said (an `author` email's person).
    pub pusher: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvRow {
    pub service: String,
    pub name: String,
    pub branch: Option<String>,
    pub ephemeral: bool,
    pub active: Option<String>,
    pub slug: String,
    pub port: Option<u16>,
    pub created_at: i64,
    /// A push deploys only once its commit's checks pass.
    pub wait_for_ci: bool,
    /// Its own run settings over the service's ([`crate::model::ENV_RUN_FIELDS`]).
    pub run: serde_json::Map<String, serde_json::Value>,
    /// Its deploy hook's token, hashed ([`crate::public::token_hash`]).
    pub hook_hash: Option<String>,
    /// An image service's tag is watched: it deploys when the tag moves.
    pub follow_tag: bool,
    /// Redeploys when the project's secrets change ([`crate::Apps::watch_secrets`]), and the
    /// digest it last acted on.
    pub redeploy_on_secrets: bool,
    pub secrets_seen: Option<String>,
    /// The digest the watched tag pointed at when it was last acted on (deployed, or found
    /// where the live deployment already is): only a move past it deploys.
    pub tag_seen: Option<String>,
    /// A preview's pages carry roll previews' feedback button (roll previews asks for it).
    pub feedback: bool,
    /// In maintenance: its public names answer roll's page with this message (empty: the
    /// default one) and nothing wakes.
    pub maintenance: Option<String>,
    /// Its own error and maintenance pages.
    pub pages: crate::model::Pages,
    /// Only these networks get in through its public names (empty: anyone).
    pub allow_ips: Vec<crate::model::IpRule>,
    pub rate_limit: Option<crate::model::RateLimit>,
    /// A TCP service's port here (`run.tcp`), from the node's TCP range.
    pub tcp_port: Option<u16>,
    pub firewall: Vec<crate::model::FirewallRule>,
    pub headers: Vec<crate::model::HeaderRule>,
    pub routes: Vec<crate::model::Route>,
    /// Its uptime checks ([`crate::model::Check`]).
    pub checks: Vec<crate::model::Check>,
    /// Its heartbeats, with their tokens' hashes ([`crate::model::Heartbeat`]).
    pub heartbeats: Vec<crate::model::Heartbeat>,
    /// Its split test ([`crate::model::Split`]).
    pub split: Option<crate::model::Split>,
    /// Where a share of its requests is copied ([`crate::model::Split`]'s shape).
    pub mirror: Option<crate::model::Split>,
    /// Its deploy freeze ([`crate::freeze`]).
    pub freeze: Option<crate::freeze::Freeze>,
    /// When it's paused by the clock ([`crate::freeze::PauseSchedule`]).
    pub pause_schedule: Option<crate::freeze::PauseSchedule>,
    /// HTML of its own the proxy puts in every page ([`crate::model::Snippet`]).
    pub snippets: Vec<crate::model::Snippet>,
    /// Paused (Render's Suspend): nothing of it runs, wakes, deploys or is scheduled until it's
    /// resumed.
    pub paused: bool,
    /// Deploys held after this rollback (Vercel's Instant Rollback): pushes, hooks and tag moves
    /// don't put anything live until a person deploys or resumes them.
    pub held_by: Option<String>,
    /// What its code may reach.
    pub egress: crate::model::Egress,
    /// Its pages measure their Web Vitals for roll (a tag the proxy adds).
    pub vitals: bool,
    /// Its Strict-Transport-Security: the default unless it set one; None: off (`hsts: false`).
    pub hsts: Option<crate::model::Hsts>,
    /// Its answers name roll's CSP report endpoint ([`crate::csp`]).
    pub csp_reports: bool,
    /// Days its logs are kept (7, 30 or 90); None: [`crate::logs::KEEP_DAYS`].
    pub log_retention_days: Option<u32>,
    /// Approvals a deployment needs from people other than its author before it goes live.
    pub approvals: u32,
    /// Its deploy status badge answers (`/_roll/badge/…`), for anyone.
    pub badge: bool,
    /// Who last set its egress (a person, their token's user, the operator): a closed
    /// environment's placeholders are made by them. None: set before it was kept.
    pub egress_by: Option<String>,
    /// Its own redirects (`crate::site_rules::EnvRedirects`'s text), any kind of service.
    pub redirects: Option<String>,
    /// Days its deployments are kept to roll back to, beyond the newest ones (1–90).
    pub keep_days: Option<u32>,
    /// Its deploys are reported to the Git host (commit statuses, GitHub Deployments); false:
    /// someone else reports them (roll previews for its `pv-` environments).
    pub report: bool,
}

/// A link: its kind, resource, variables' prefix, and the credentials it made for itself.
/// An environment's own variables as a deployment went live with them, and which were sealed.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub sealed: BTreeSet<String>,
    /// Who chose each `roll://` reference then (roll secrets' maker), by variable: a rollback
    /// restores them with the values. Only for `project`'s (a transfer leaves its makers behind).
    #[serde(default)]
    pub makers: BTreeMap<String, String>,
    /// The project the service was in then; None: a snapshot from before makers were kept.
    #[serde(default)]
    pub project: Option<String>,
}

pub type LinkRow = (LinkKind, String, String, Option<crate::integrations::Minted>);

/// A link credential waiting to be revoked ([`Store::link_revocations`]): `kept` is what
/// [`crate::integrations::Resources::unlink`] takes (None: no key this node has opens it).
pub struct Revocation {
    pub service: String,
    pub kind: LinkKind,
    pub r#ref: String,
    pub hash: String,
    pub kept: Option<String>,
    pub since: i64,
    pub until: i64,
    /// Revoked then even if something still holds it; None: only once nothing does.
    pub deadline: Option<i64>,
    /// Where an environment's window ends sooner than `until` (a handed-over credential: from
    /// its own move on, its deploys read the folder).
    pub windows: BTreeMap<String, i64>,
}

impl Revocation {
    /// Whether nothing may run with it: its window is empty from the start.
    pub fn unheld(&self) -> bool {
        self.until == 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServiceRow {
    pub id: String,
    pub project: String,
    pub name: String,
    pub source: Source,
    pub build: Build,
    pub run: Run,
    pub created_at: i64,
    /// The template it was made from (`mysql`, `mongodb`, `rabbitmq`), kept for its life: it stays private, and a link
    /// to it reads its credentials ([`crate::template::Template`]).
    pub template: Option<String>,
}

/// The template previews that hold a volume: a deleted template service's too (its environments
/// and volumes stay 48 hours, and a restore brings them back), but none left out at the node's
/// cap ([`crate::template_previews::LEFT_OUT`]: it never runs). `?` the project.
const TEMPLATE_PREVIEWS_OPEN: &str = "SELECT COUNT(*) FROM environments e JOIN services s ON s.id = e.service WHERE s.project = ? AND s.template IS NOT NULL AND e.ephemeral <> 0 AND NOT EXISTS (SELECT 1 FROM state st WHERE st.key = 'template_preview_left_out:' || e.service || '/' || e.name)";
/// The deployment's: every project's ([`AppsConfig::template_previews_node`](crate::AppsConfig)).
const TEMPLATE_PREVIEWS_OPEN_ALL: &str = "SELECT COUNT(*) FROM environments e JOIN services s ON s.id = e.service WHERE s.template IS NOT NULL AND e.ephemeral <> 0 AND NOT EXISTS (SELECT 1 FROM state st WHERE st.key = 'template_preview_left_out:' || e.service || '/' || e.name)";

/// A template preview's cap, checked in the write that makes it ([`Store::put_environment_capped`]).
pub struct PreviewCap {
    pub project: String,
    /// 0: none runs, so none is counted or refused (each is a plain environment).
    pub cap: usize,
    /// The deployment's cap on this node (`ROLL_APPS_TEMPLATE_PREVIEWS_NODE`), every project's
    /// counted; one made past it is left out ([`crate::template_previews::LEFT_OUT`]); 0 leaves
    /// every new one out (when `cap` lets any run).
    pub node: usize,
    /// Made for the previews that link it: marked so the pass deletes it once none does.
    pub mark: bool,
}

/// What a new deployment is.
pub struct NewDeployment {
    pub trigger: Trigger,
    pub revision: Option<String>,
    pub message: String,
    pub image: Option<String>,
    pub plan: Option<serde_json::Value>,
    pub rollback_of: Option<String>,
    pub run: Run,
    pub upload: Option<String>,
    /// Starts `deploying` instead of `queued` (nothing to build: a rollback).
    pub status: DeployStatus,
    /// Who asked for it ([`crate::model::Deployment::actor`]).
    pub actor: Option<String>,
    /// Stops when it's healthy, never switched to: neither supersedes a queued deploy nor is
    /// superseded by one.
    pub no_traffic: bool,
    /// Builds from scratch: no cached layer, base images pulled again, a new namespace for the
    /// service's cache mounts ([`Store::build_cache`]).
    pub no_cache: bool,
    /// The Git checkout it was uploaded from, or the deployment whose it carries.
    pub git: Option<GitOf>,
    /// The settings' and variables' hash it must go live with, or fail (a service's own deploy).
    pub expect_vars: Option<String>,
}

pub enum GitOf {
    Upload(UploadGit),
    /// A redeploy's, a promote's or a rollback's source.
    From(String),
}

/// One minute of one environment's metrics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MinuteRow {
    pub minute: i64,
    pub requests: i64,
    pub errors: i64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub cpu: f64,
    pub memory_bytes: i64,
    pub instances: i64,
    pub cold_starts: i64,
    pub cold_start_ms: f64,
    pub egress_bytes: i64,
    /// Requests that found every instance busy at `max_instances`.
    pub over_capacity: i64,
}

impl MinuteRow {
    /// Whether its `cpu` and `memory_bytes` were measured: instances that ran hold some memory, so
    /// none is a runtime that can't say (Fargate).
    pub fn measured(&self) -> bool {
        self.memory_bytes > 0 || self.instances == 0
    }
}

/// What a deployments list is narrowed to (`…/deploys?status=&actor=&q=`).
#[derive(Clone, Debug, Default)]
pub struct DeployFilter {
    pub status: Option<String>,
    pub actor: Option<String>,
    /// In its message, or the start of its commit.
    pub q: Option<String>,
}

/// A visitor's session: `(hash, user, login, created_at, expires_at)`.
pub type VisitSession = (String, String, Option<String>, Option<i64>, i64);

/// A service's use in one environment: its id, name, the environment, whether it's a preview.
pub type ServiceUsage = (String, String, String, bool, UsageAdd);

/// What an hour of an environment used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageAdd {
    pub cpu_seconds: f64,
    pub gb_seconds: f64,
    pub requests: i64,
    pub egress_bytes: i64,
    pub build_seconds: f64,
    /// What roll stores for it, in GB-hours: logs past the first week (an environment keeping them
    /// 30 or 90 days) and its share of its build cache.
    pub stored_gb_hours: f64,
}

impl UsageAdd {
    /// Both added up.
    pub fn plus(&self, o: &UsageAdd) -> UsageAdd {
        UsageAdd {
            cpu_seconds: self.cpu_seconds + o.cpu_seconds,
            gb_seconds: self.gb_seconds + o.gb_seconds,
            requests: self.requests + o.requests,
            egress_bytes: self.egress_bytes + o.egress_bytes,
            build_seconds: self.build_seconds + o.build_seconds,
            stored_gb_hours: self.stored_gb_hours + o.stored_gb_hours,
        }
    }
}

/// One move of an environment's active deployment ([`Store::switch_active`]): from `from` to
/// `to`, with the new one's health-check time, the node's lease epoch (fenced when given) and
/// its variables' hash.
#[derive(Clone, Copy, Debug)]
pub struct Switch<'a> {
    pub service: &'a str,
    pub env: &'a str,
    pub from: Option<&'a str>,
    pub to: &'a str,
    pub ready_ms: Option<i64>,
    pub epoch: Option<i64>,
    pub vars_hash: Option<&'a str>,
    /// [`Store::seal_snapshot`] of the variables it went live with.
    pub snapshot: Option<&'a str>,
    /// A preview's seed record ([`crate::preview_seed::seed_key`]), written `due` with the
    /// switch when this is the environment's first deployment to go live (`from` is none).
    pub seed: Option<&'a str>,
}

/// Custom domains a service may claim, and a project: one tenant never floods the shared
/// certificate orders or the edge's pass over active hostnames.
pub const MAX_DOMAINS_PER_SERVICE: i64 = 50;
pub const MAX_DOMAINS_PER_PROJECT: i64 = 200;

pub struct Store {
    db: Db,
    sealer: Sealer,
    /// The audit entries the change this view runs commits with its first write
    /// ([`Store::audited`]); none on the store itself.
    audit: Option<std::sync::Arc<crate::audit::Pending>>,
    /// This node's reseal heartbeat (`reseal.rs`), while a store on it is kept.
    _heartbeat: std::sync::Arc<roll_keyring::reseal::Heartbeat>,
}

/// A project's preview domain: `(hostname, status, token, error, created_at)`.
pub type PreviewDomainRow = (String, DomainStatus, String, Option<String>, i64);
pub type StatusDomainRow = (String, DomainStatus, String, Option<String>, TlsStatus, Option<String>, i64);

const SERVICE_COLS: &str = "id, project, name, source, build, run, created_at, template";
/// An environment's (or any row with a `service` column's) service isn't deleted.
/// What a hand-on ticket ([`Store::put_pass_ticket`]) holds where a dashboard's holds the SHA-256
/// of its browser's state: never one, so neither kind is taken as the other.
const PASS_BINDING: &str = "pass";

const NOT_DELETED: &str = "service NOT IN (SELECT id FROM services WHERE deleted_at IS NOT NULL)";

/// The conflict a taken name is: a live service's, or a deleted one's until it goes for good.
/// What the `reference` column keeps for a variable's value: its text when roll secrets' parser
/// takes it for a `roll://` reference, else ''.
fn reference_of(value: &str) -> String {
    if matches!(roll_secrets_ref::Reference::parse(value), Ok(Some(_))) { value.to_string() } else { String::new() }
}

fn name_taken(name: &str, deleted: Option<i64>) -> String {
    match deleted {
        None => format!("a service named {name} exists in this project"),
        Some(_) => format!("a deleted service named {name} holds the name: restore it, or delete it again to delete it for good"),
    }
}
const ENV_COLS: &str = "service, name, branch, ephemeral, active, slug, port, created_at, wait_for_ci, run, hook_hash, follow_tag, tag_seen, feedback, maintenance, allow_ips, rate_limit, tcp_port, firewall, pages, redeploy_on_secrets, secrets_seen, headers, paused, held_by, egress, vitals, routes, report, checks, heartbeats, split, \"freeze\", mirror, pause_schedule, snippets, log_retention_days, approvals, badge, egress_by, redirects, keep_days, hsts, csp_reports";
/// A deployment [`Store::prune_deployments`] pruned, with its image when nothing else names it.
pub struct Pruned {
    pub id: String,
    pub image: Option<String>,
    /// Its kept source (a folder upload's bundle), to delete with it.
    pub source: Option<String>,
    /// A named view's (its network goes with it).
    pub view: bool,
}

/// [`Store::raise_fence`]. The row lock serializes two owners: the older epoch finds nothing to
/// update.
fn fence(c: &code_sql::Conn<'_>, service: &str, epoch: i64) -> Result<bool> {
    c.execute("INSERT INTO fences (service, epoch) VALUES (?, ?) ON CONFLICT (service) DO NOTHING", params![service, epoch])?;
    Ok(c.execute("UPDATE fences SET epoch = ? WHERE service = ? AND epoch <= ?", params![epoch, service, epoch])? > 0)
}

const DEPLOY_COLS: &str = "id, service, env, status, cause, revision, message, image, plan, rollback_of, error, created_at, started_at, finished_at, ready_ms, run, vars_hash, actor, pruned_at, error_detail, image_bytes, pinned_at";

fn json<T: serde::de::DeserializeOwned>(s: &str) -> code_sql::Result<T> {
    serde_json::from_str(s).map_err(|e| code_sql::Error::Conversion(e.to_string()))
}

/// How long a branch's claim lasts without its maker keeping it fresh (every
/// `BRANCH_CLAIM_BEAT`): past it, the maker stopped, and what it made is an orphan.
pub const BRANCH_CLAIM_STALE_MS: i64 = 5 * 60_000;
/// How often a branch's maker keeps its claim fresh.
pub const BRANCH_CLAIM_BEAT: std::time::Duration = std::time::Duration::from_secs(30);

/// What [`Store::claim_env_branch`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchClaim {
    /// The environment has the branch (its own, or now another service's it shares).
    Have,
    /// Another request is making it: wait, then ask again.
    Waiting,
    /// This request makes it.
    Mine,
}

/// A link an environment with data of its own has no copy of ([`Store::env_left_out`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoCopy {
    pub kind: LinkKind,
    pub r#ref: String,
    /// Why, for its answer and log: never a credential.
    pub why: String,
    /// Its branch failed (made again at the next deploy, which fails until it is); else the
    /// project's previews leave it out (the deploy goes on without it).
    pub failed: bool,
}

/// Whether a branch's record (`kept`) says roll previews masked something in it under the rules
/// its resource is masked under now (`now`: [`crate::integrations::Resources::mask_digest`]).
/// `"masked": true`, written before previews said what it masked, never counts.
pub fn branch_masked(kept: &str, now: Option<&str>) -> bool {
    let Ok(k) = serde_json::from_str::<serde_json::Value>(kept) else { return false };
    let m = &k["masked"];
    m["fields"].as_u64().is_some_and(|n| n > 0) && m["rules"].as_str().is_some_and(|r| !r.is_empty() && Some(r) == now)
}

/// A link's branch as an environment's record has it: its kind, its resource, what was kept.
type Branched = (String, String, String);

/// An environment as [`Store::environments_seen`] answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvironmentSeen {
    pub name: String,
    /// A preview's own.
    pub preview: bool,
    pub protected: bool,
}

/// Whether an environment with data of its own still holds production's rows in the clear: a link
/// whose kind branches, neither left out there nor branched masked ([`Store::env_protected`]).
/// `Err`: no link is known to, and what one of them is masked under couldn't be read.
fn in_the_clear(links: &[(LinkKind, String)], left_out: &[NoCopy], made: &[Branched], digest: &dyn Fn(LinkKind, &str) -> Result<Option<String>>) -> Result<bool> {
    let mut unsaid = None;
    for (k, r) in links.iter().filter(|(k, _)| k.branches()) {
        if left_out.iter().any(|n| !n.failed && n.kind == *k && n.r#ref == *r) {
            continue;
        }
        // (One branch a link.)
        let Some((_, _, kept)) = made.iter().find(|(mk, mr, _)| mk == k.as_str() && mr == r) else { return Ok(true) };
        match digest(*k, r) {
            Ok(now) if branch_masked(kept, now.as_deref()) => {}
            Ok(_) => return Ok(true),
            Err(e) => unsaid = Some(e),
        }
    }
    unsaid.map_or(Ok(false), Err)
}

/// A branch nothing will record, for the minute's retry to delete.
fn orphan_branch(c: &code_sql::Conn<'_>, kind: &str, r#ref: &str, kept: &str, now: i64) -> Result<()> {
    c.execute("INSERT INTO orphan_branches (kind, ref, kept, at) VALUES (?, ?, ?, ?) ON CONFLICT (kind, ref, kept) DO NOTHING", params![kind, r#ref, kept, now])?;
    Ok(())
}

/// A service leaving project `from`: the link keys roll apps still records in its folders there
/// (a same-owner move deleted the rest first, `Apps::leave_link_keys`; a transfer deletes them
/// right after, `Apps::leave_moved_link_keys`) are kept as left behind in `from`, to be deleted as
/// `maker` (who made or offered the move) or tried again by its next move or delete, and are no
/// longer this project's. How many links'.
fn leave_link_keys(c: &code_sql::Conn<'_>, id: &str, from: &str, now: i64, maker: Option<&str>) -> Result<usize> {
    c.execute(
        "INSERT INTO left_link_keys (service, project, env, kind, ref, names, at, maker, next_at) SELECT service, ?, env, kind, ref, names, ?, ?, ? FROM link_keys WHERE service = ? AND names <> '[]' \
         ON CONFLICT (service, project, env, kind, ref) DO UPDATE SET names = excluded.names, at = excluded.at, maker = excluded.maker, why = NULL, next_at = excluded.next_at",
        params![from, now, maker, now + LEFT_KEYS_RETRY_MS, id],
    )?;
    let left: i64 = c.query_row("SELECT COUNT(DISTINCT kind || ':' || ref) FROM link_keys WHERE service = ? AND names <> '[]'", [id], |r| r.get(0))?;
    c.execute("DELETE FROM link_keys WHERE service = ?", [id])?;
    Ok(left as usize)
}

/// The move itself, inside a write ([`Store::move_service`], [`Store::accept_transfer`]): a
/// service of `to` already named `name` is a conflict; what it used so far stays `from`'s; its
/// previews' hostnames go to `to`'s preview domain.
fn move_in(c: &code_sql::Conn<'_>, id: &str, from: &str, to: &str, name: &str) -> Result<()> {
    let taken = c.query_row("SELECT 1 FROM services WHERE project = ? AND name = ? AND id <> ?", params![to, name, id], |_| Ok(())).optional()?.is_some();
    if taken {
        return Err(Error::Refused(Code::NameTaken, format!("that project already has a service named {name}")));
    }
    // Its previews' hostnames are the project's preview domain's: theirs in the target too.
    let clash = c
        .query_row("SELECT h.label FROM preview_hosts h WHERE h.service = ? AND EXISTS (SELECT 1 FROM preview_hosts o WHERE o.project = ? AND o.label = h.label)", params![id, to], |r| r.get::<_, String>(0))
        .optional()?;
    if let Some(label) = clash {
        return Err(Error::Refused(Code::NameTaken, format!("its preview hostname {label} is taken in that project")));
    }
    c.execute("UPDATE preview_hosts SET project = ? WHERE service = ?", params![to, id])?;
    c.execute(
        "INSERT INTO project_usage (project, hour, cpu_seconds, gb_seconds, requests, egress_bytes, build_seconds, stored_gb_hours) \
         SELECT ?, u.hour, SUM(u.cpu_seconds), SUM(u.gb_seconds), SUM(u.requests), SUM(u.egress_bytes), SUM(u.build_seconds), SUM(u.stored_gb_hours) \
         FROM usage u WHERE u.service = ? GROUP BY u.hour \
         ON CONFLICT (project, hour) DO UPDATE SET cpu_seconds = project_usage.cpu_seconds + excluded.cpu_seconds, \
         gb_seconds = project_usage.gb_seconds + excluded.gb_seconds, requests = project_usage.requests + excluded.requests, \
         egress_bytes = project_usage.egress_bytes + excluded.egress_bytes, build_seconds = project_usage.build_seconds + excluded.build_seconds, \
         stored_gb_hours = project_usage.stored_gb_hours + excluded.stored_gb_hours",
        params![from, id],
    )?;
    c.execute("DELETE FROM usage WHERE service = ?", [id])?;
    match c.execute("UPDATE services SET project = ? WHERE id = ? AND project = ?", params![to, id, from])? {
        0 => Err(Error::Refused(Code::Stale, "the service moved meanwhile".into())),
        _ => Ok(()),
    }
}

/// The incidents `service`'s checks and heartbeats opened on `project`'s status page end, inside
/// the write that takes it out of the project (never before it: a move that's refused ends none).
fn end_incidents_in(c: &code_sql::Conn<'_>, project: &str, service: &str, at: i64) -> code_sql::Result<()> {
    let open: Vec<(String, String, String)> =
        c.query("SELECT id, auto_key, updates FROM status_incidents WHERE project = ? AND resolved_at IS NULL AND auto_key IS NOT NULL", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let (check, beat) = (format!("check:{service}/"), format!("hb:{service}/"));
    for (id, _, updates) in open.into_iter().filter(|(_, k, _)| k.starts_with(&check) || k.starts_with(&beat)) {
        let mut list: Vec<serde_json::Value> = serde_json::from_str(&updates).unwrap_or_default();
        list.push(serde_json::json!({ "at": at, "state": "resolved", "text": "It moved to another project." }));
        c.execute("UPDATE status_incidents SET state = 'resolved', updates = ?, resolved_at = ? WHERE id = ?", params![serde_json::to_string(&list).expect("JSON"), at, id])?;
    }
    Ok(())
}

/// `service`'s open alerts close and their waiting escalations are dropped, inside the write that
/// takes it out of its project: an alert is its project's (who acknowledges it, where it
/// escalates), so one left open would stay the old project's to acknowledge, keep a repeat in the
/// new one from opening its own, and send its close to the old project's escalation target.
/// Nobody is told: what's wrong still is opens again, in the project it's in now.
fn close_alerts_of(c: &code_sql::Conn<'_>, service: &str, at: i64) -> code_sql::Result<()> {
    c.execute("UPDATE alert_escalations SET state = 'dropped' WHERE state = 'waiting' AND alert IN (SELECT id FROM apps_alerts WHERE service = ? AND closed_at IS NULL)", [service])?;
    c.execute("UPDATE apps_alerts SET closed_at = ? WHERE service = ? AND closed_at IS NULL", params![at, service])?;
    Ok(())
}

/// How long left link keys wait before the prune sweep tries them again.
pub const LEFT_KEYS_RETRY_MS: i64 = 3_600_000;

/// The link keys a move left in one environment's folder of a project the service left
/// (`left_link_keys`).
#[derive(Clone, Debug, PartialEq)]
pub struct LeftKeys {
    pub service: String,
    pub project: String,
    pub env: String,
    pub names: LinkNames,
    /// Who they're deleted as, at their rights then: who offered or made the move, as roll
    /// secrets records a maker. None: a move before roll apps kept who.
    pub maker: Option<String>,
}

const LEFT_COLS: &str = "service, project, env, kind, ref, names, maker";
type LeftRow = (String, String, String, String, String, String, Option<String>);

fn left_row(r: &code_sql::Row<'_>) -> code_sql::Result<LeftRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
}

/// Rows by service, project and environment, oldest first: the newest move's maker wins.
fn group_left(rows: Vec<LeftRow>) -> Vec<LeftKeys> {
    let mut out: BTreeMap<(String, String, String), LeftKeys> = BTreeMap::new();
    for (service, project, env, kind, r, names, maker) in rows {
        let Ok(kind) = LinkKind::parse(&kind) else { continue };
        let left = out.entry((service.clone(), project.clone(), env.clone())).or_insert_with(|| LeftKeys { service, project, env, names: LinkNames::new(), maker: None });
        left.names.insert((kind, r), serde_json::from_str(&names).unwrap_or_default());
        left.maker = maker.or(left.maker.take());
    }
    out.into_values().collect()
}

const TRANSFER_COLS: &str = "id, service, service_name, from_project, to_project, by_actor, created_at, expires_at, state, decided_by, decided_at, settled_at, stopped_at, revoked_at, offered_by";

/// A transfer as kept, a pending one past its expiry read as `expired` (`now`: the database's clock).
fn transfer_row(r: &code_sql::Row<'_>, now: i64) -> code_sql::Result<Transfer> {
    let expires_at: i64 = r.get(7)?;
    let state: String = r.get(8)?;
    let state_is_accepted = state == "accepted";
    Ok(Transfer {
        id: r.get(0)?,
        service: r.get(1)?,
        service_name: r.get(2)?,
        from_project: r.get(3)?,
        to_project: r.get(4)?,
        by: r.get(5)?,
        created_at: r.get(6)?,
        expires_at,
        state: if state == "pending" && expires_at <= now { "expired".into() } else { state },
        decided_by: r.get(9)?,
        decided_at: r.get(10)?,
        settling: state_is_accepted && r.get::<_, Option<i64>>(11)?.is_none(),
        stopped: r.get::<_, Option<i64>>(12)?.is_some(),
        revoked: r.get::<_, Option<i64>>(13)?.is_some(),
        offered_by: r.get(14)?,
        offered: None,
    })
}

/// A service offered to another owner's project (`GET …/transfers`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Transfer {
    pub id: String,
    pub service: String,
    pub service_name: String,
    pub from_project: String,
    pub to_project: String,
    /// Who offered it.
    pub by: Option<String>,
    /// Who offered it, as roll secrets records a maker (`operator`, `usr_…`, `token:<id>`): the
    /// service's link keys leave its old project's folders as them, at their rights then
    /// ([`crate::Apps::leave_moved_link_keys`]). Only from what rolld's gate put on the offer.
    #[serde(skip)]
    pub offered_by: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    /// `pending`, `accepted`, `cancelled` or `expired`.
    pub state: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<i64>,
    /// Accepted, with what follows the accept's write still to finish ([`Store::settle_transfer`]).
    #[serde(skip)]
    pub settling: bool,
    /// What ran before its accept was stopped (once: what its new owner starts later stays up).
    #[serde(skip)]
    pub stopped: bool,
    /// The tokens that named it by id were revoked (once: one its new owner makes later stays).
    #[serde(skip)]
    pub revoked: bool,
    /// What a pending one offers, for whoever decides on it ([`crate::Apps::transfers`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offered: Option<Offered>,
}

/// What a pending transfer would bring: where the service's code comes from, and the
/// environments that would get the receiving project's secrets once resumed there.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Offered {
    pub source: Source,
    pub environments: Vec<String>,
}

/// An accept ([`Store::accept_transfer`]): the transfer, who accepts, and the service as it was read.
pub struct Accept<'a> {
    pub id: &'a str,
    pub by: Option<&'a str>,
    /// Who offered it, as roll secrets records a maker ([`Transfer::offered_by`]).
    pub offered_by: Option<&'a str>,
    pub service: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub name: &'a str,
    /// The old project's secrets its environments got, by name: said by name to the old side
    /// only, counted for the new one.
    pub secrets: &'a [String],
    /// The environments whose secrets there couldn't be read: they may have got more.
    pub unread: &'a [String],
}

/// What an accepted transfer answers ([`Store::accept_transfer`]).
pub struct Accepted {
    /// The accept's answer, kept with the transfer: nothing of the old owner's is named in it.
    pub answer: serde_json::Value,
    /// The old owner's other services whose link to it went.
    pub holders: Vec<String>,
}

/// `2 links`, `1 link`.
fn counted(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("JSON")
}

fn service_row(r: &code_sql::Row<'_>) -> code_sql::Result<ServiceRow> {
    Ok(ServiceRow {
        id: r.get(0)?,
        project: r.get(1)?,
        name: r.get(2)?,
        source: json(&r.get::<_, String>(3)?)?,
        build: json(&r.get::<_, String>(4)?)?,
        run: json(&r.get::<_, String>(5)?)?,
        created_at: r.get(6)?,
        template: r.get(7)?,
    })
}

impl ServiceRow {
    /// The service as `env` runs it: its run settings with the environment's own on top (what a
    /// deployment there is made with, before roll.toml).
    pub fn for_env(&self, env: &EnvRow) -> crate::Result<ServiceRow> {
        if env.run.is_empty() {
            return Ok(self.clone());
        }
        let run = self
            .run
            .merged(Some(&serde_json::Value::Object(env.run.clone())))
            .map_err(|e| crate::Error::Conflict(format!("{}'s own run settings no longer fit the service's: {e}", env.name)))?;
        Ok(ServiceRow { run, ..self.clone() })
    }
}

fn env_row(r: &code_sql::Row<'_>) -> code_sql::Result<EnvRow> {
    Ok(EnvRow {
        service: r.get(0)?,
        name: r.get(1)?,
        branch: r.get(2)?,
        ephemeral: r.get::<_, i64>(3)? != 0,
        active: r.get(4)?,
        slug: r.get(5)?,
        port: r.get::<_, Option<i64>>(6)?.map(|p| p as u16),
        created_at: r.get(7)?,
        wait_for_ci: r.get::<_, i64>(8)? != 0,
        run: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default(),
        hook_hash: r.get(10)?,
        follow_tag: r.get::<_, i64>(11)? != 0,
        tag_seen: r.get(12)?,
        feedback: r.get::<_, i64>(13)? != 0,
        maintenance: r.get(14)?,
        allow_ips: r.get::<_, Option<String>>(15)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        rate_limit: r.get::<_, Option<String>>(16)?.and_then(|j| serde_json::from_str(&j).ok()),
        tcp_port: r.get::<_, Option<i64>>(17)?.map(|p| p as u16),
        firewall: r.get::<_, Option<String>>(18)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        pages: r.get::<_, Option<String>>(19)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        redeploy_on_secrets: r.get::<_, i64>(20)? != 0,
        secrets_seen: r.get(21)?,
        headers: r.get::<_, Option<String>>(22)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        paused: r.get::<_, i64>(23)? != 0,
        held_by: r.get(24)?,
        // Unreadable (a newer shape, a broken row): closed, never open by accident.
        egress: match r.get::<_, Option<String>>(25)? {
            None => crate::model::Egress::default(),
            Some(j) => serde_json::from_str(&j).unwrap_or(crate::model::Egress { mode: crate::model::EgressMode::Roll, hosts: Vec::new() }),
        },
        vitals: r.get::<_, i64>(26)? != 0,
        routes: r.get::<_, Option<String>>(27)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        checks: r.get::<_, Option<String>>(29)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        // Stored with their hashes (which the model never serializes out): read as written.
        heartbeats: r.get::<_, Option<String>>(30)?.and_then(|j| serde_json::from_str::<Vec<StoredHeartbeat>>(&j).ok()).unwrap_or_default().into_iter().map(Into::into).collect(),
        report: r.get::<_, i64>(28)? != 0,
        split: r.get::<_, Option<String>>(31)?.and_then(|j| serde_json::from_str(&j).ok()),
        freeze: r.get::<_, Option<String>>(32)?.and_then(|j| serde_json::from_str(&j).ok()),
        mirror: r.get::<_, Option<String>>(33)?.and_then(|j| serde_json::from_str(&j).ok()),
        pause_schedule: r.get::<_, Option<String>>(34)?.and_then(|j| serde_json::from_str(&j).ok()),
        snippets: r.get::<_, Option<String>>(35)?.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default(),
        log_retention_days: r.get::<_, Option<i64>>(36)?.map(|d| d as u32),
        approvals: r.get::<_, Option<i64>>(37)?.unwrap_or(0) as u32,
        badge: r.get::<_, i64>(38)? != 0,
        egress_by: r.get(39)?,
        redirects: r.get(40)?,
        keep_days: r.get::<_, Option<i64>>(41)?.map(|d| d as u32),
        // NULL: the default; `false`: off; an object: its own.
        hsts: match r.get::<_, Option<String>>(42)? {
            None => Some(crate::model::HSTS_DEFAULT),
            Some(s) => serde_json::from_str::<Option<crate::model::Hsts>>(&s).ok().flatten(),
        },
        csp_reports: r.get::<_, i64>(43)? != 0,
    })
}

#[allow(clippy::too_many_arguments)]
fn drain_of(id: String, project: String, host: String, created_at: i64, sources: Option<String>, environments: Option<String>, services: Option<String>, previews: bool, names: Option<String>) -> LogDrain {
    let list = |j: Option<String>| -> Vec<String> { j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default() };
    // A drain made before sources were chosen sends its runtime output.
    let sources = sources.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_else(|| vec!["runtime".to_string()]);
    LogDrain { id, project, host, created_at, sources, environments: list(environments), services: list(services), previews, headers: list(names), format: "ndjson".into(), metrics: None, metrics_stream: None, cluster: None, stream: None }
}

/// A drain's row with its format and (a search drain's) its cluster, its logs data stream, and
/// whether its minutes go and where.
fn drain_with(d: LogDrain, format: Option<String>, metrics: bool, metrics_stream: Option<String>, cluster: Option<String>, stream: Option<String>) -> LogDrain {
    let format = format.unwrap_or_else(|| "ndjson".into());
    let search = format == "search";
    let metrics = search.then_some(metrics && metrics_stream.is_some());
    LogDrain { format, metrics, metrics_stream, cluster: cluster.filter(|_| search), stream: stream.filter(|_| search), ..d }
}

fn spend_row(r: &code_sql::Row<'_>) -> code_sql::Result<crate::spend::Limits> {
    Ok(crate::spend::Limits { alert_usd: r.get(0)?, hard_usd: r.get(1)?, alerted: r.get(2)?, capped: r.get(3)? })
}

fn run_row(r: &code_sql::Row<'_>) -> code_sql::Result<CronRun> {
    Ok(CronRun {
        id: r.get(0)?,
        deployment: r.get(1)?,
        status: RunStatus::parse(&r.get::<_, String>(2)?),
        exit_code: r.get::<_, Option<i64>>(3)?.map(|c| c as i32),
        started_at: r.get(4)?,
        finished_at: r.get(5)?,
        attempt: r.get::<_, i64>(6)? as u32,
    })
}

/// A preview environment's view by name ([`Store::create_view`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub name: String,
    /// The deployment it runs the image of.
    pub source: String,
    /// Its own (no-traffic) deployment.
    pub deployment: String,
}

fn view_row(r: &code_sql::Row<'_>) -> code_sql::Result<ViewRow> {
    Ok(ViewRow { name: r.get(0)?, source: r.get(1)?, deployment: r.get(2)? })
}

/// The views whose deployments these are, gone in the caller's write: each deployment removed
/// (never run again), its values and its record deleted.
fn drop_views_in(c: &code_sql::Conn<'_>, deployments: &[String], now: i64) -> code_sql::Result<()> {
    for d in deployments {
        c.execute("UPDATE deployments SET status = 'removed', pruned_at = COALESCE(pruned_at, ?), finished_at = COALESCE(finished_at, ?) WHERE id = ?", params![now, now, d])?;
        c.execute("DELETE FROM deploy_overrides WHERE deployment = ?", [d])?;
        c.execute("DELETE FROM env_views WHERE deployment = ?", [d])?;
    }
    Ok(())
}

fn deploy_row(r: &code_sql::Row<'_>) -> code_sql::Result<Deployment> {
    let status: String = r.get(3)?;
    let plan: Option<String> = r.get(8)?;
    let (error, error_detail): (Option<String>, Option<String>) = (r.get(10)?, r.get(19)?);
    let fix = error.as_deref().and_then(|e| crate::model::fix_for(e, error_detail.as_deref()));
    Ok(Deployment {
        id: r.get(0)?,
        service: r.get(1)?,
        environment: r.get(2)?,
        status: DeployStatus::parse(&status).ok_or_else(|| code_sql::Error::Conversion(format!("deploy status {status}")))?,
        trigger: Trigger::parse(&r.get::<_, String>(4)?),
        revision: r.get(5)?,
        message: r.get(6)?,
        image: r.get(7)?,
        plan: plan.map(|p| json(&p)).transpose()?,
        rollback_of: r.get(9)?,
        error,
        created_at: r.get(11)?,
        started_at: r.get(12)?,
        finished_at: r.get(13)?,
        ready_ms: r.get(14)?,
        run: json(&r.get::<_, String>(15)?)?,
        vars_hash: r.get(16)?,
        actor: r.get(17)?,
        pruned_at: r.get(18)?,
        image_bytes: r.get(20)?,
        pinned_at: r.get(21)?,
        vulnerabilities: None,
        error_detail,
        fix,
        steps: Vec::new(),
        build_steps: Vec::new(),
        approved_by: Vec::new(),
        git: None,
        url: None,
        release: None,
        restore_points: Vec::new(),
    })
}

const RELEASE_COLS: &str = "deployment, leader, leader_service, leader_name, state, until_ms";

fn release_row(r: &code_sql::Row<'_>) -> code_sql::Result<(String, Release)> {
    Ok((r.get(0)?, Release { leader: r.get(1)?, leader_service: r.get(2)?, leader_name: r.get(3)?, state: ReleaseState::parse(&r.get::<_, String>(4)?), until: r.get(5)? }))
}

/// Where a leader's deployment is for the followers waiting on it ([`Store::leader_state`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderState {
    Live,
    Pending,
    /// Failed, canceled, superseded or removed without going live.
    Ended(DeployStatus),
}

const DOMAIN_COLS: &str = "hostname, service, env, kind, status, token, error, created_at, tls, tls_error, redirect_to, port";

fn domain_row(r: &code_sql::Row<'_>) -> code_sql::Result<(String, String, Domain)> {
    let kind: String = r.get(3)?;
    Ok((
        r.get(1)?,
        r.get(2)?,
        Domain {
            hostname: r.get(0)?,
            record: "none",
            kind: if kind == "roll" { DomainKind::Roll } else { DomainKind::Custom },
            status: DomainStatus::parse(&r.get::<_, String>(4)?),
            target: String::new(),
            token: r.get(5)?,
            error: r.get(6)?,
            created_at: r.get(7)?,
            tls: TlsStatus::parse(&r.get::<_, String>(8)?),
            tls_error: r.get(9)?,
            redirect_to: r.get(10)?,
            port: r.get::<_, Option<i64>>(11)?.and_then(|p| u16::try_from(p).ok()),
        },
    ))
}

impl Store {
    pub fn new(db: Db, sealer: Sealer) -> Result<Store> {
        db.ensure_schema(SCHEMA)?;
        // Custom domains' certificates, and when a domain was first verified (a claim that never
        // was expires).
        db.add_column("domains", "tls", "TEXT NOT NULL DEFAULT 'pending'")?;
        // A Git login's password read from one of the project's secrets, by name (none: sealed here).
        db.add_column("git_auth", "secret", "TEXT")?;
        // A `roll://` secret's maker (roll secrets' runtime binding: who chose it).
        db.add_column("git_auth", "secret_maker", "TEXT")?;
        db.add_column("domains", "tls_error", "TEXT")?;
        // A scheduled maintenance's window (unix ms): its start moves it to `maintenance`, its
        // end resolves it.
        db.add_column("status_incidents", "scheduled_from", "INTEGER")?;
        db.add_column("status_incidents", "scheduled_until", "INTEGER")?;
        db.add_column("domains", "verified_at", "INTEGER")?;
        db.add_column("env_access", "bypass_hash", "TEXT")?;
        db.add_column("env_access", "signed_in", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("env_access", "password_hash", "TEXT")?;
        // Visitors a provider signs in (`access.sso`), as JSON.
        db.add_column("env_access", "sso", "TEXT")?;
        // A deployment's image's size, where the runtime says (Fly's release sizes).
        db.add_column("deployments", "image_bytes", "INTEGER")?;
        db.add_column("deployments", "build_steps", "TEXT")?;
        db.add_column("deployments", "pinned_at", "INTEGER")?;
        db.add_column("deployments", "source_key", "TEXT")?;
        // Paths whose CORS preflights pass the gate (`access.preflight`), as JSON.
        db.add_column("env_access", "preflight", "TEXT")?;
        // Services let in with roll's token for them (`access.callers`), as JSON.
        db.add_column("env_access", "callers", "TEXT")?;
        // The browser a ticket is for: the SHA-256 of the state cookie set where it began.
        db.add_column("visit_tickets", "binding", "TEXT")?;
        // Bytes answered a minute (what egress is billed by), for Metrics.
        db.add_column("metrics", "egress_bytes", "INTEGER NOT NULL DEFAULT 0")?;
        // Requests past every instance's concurrency at max_instances a minute (saturation).
        db.add_column("metrics", "over_capacity", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("deployments", "actor", "TEXT")?;
        db.add_column("deployments", "pruned_at", "INTEGER")?;
        db.add_column("deployments", "retired_at", "INTEGER")?;
        db.add_column("deployments", "error_detail", "TEXT")?;
        db.add_column("deployments", "build_key", "TEXT")?;
        // A failed deployment's explanation from a model (`explain::Explanation` as JSON).
        db.add_column("deployments", "explanation", "TEXT")?;
        // Whether the environment was protected when its person deployed it (none: not known, an
        // older deployment): only one made before it became protected is ever held for them.
        db.add_column("deploy_people", "protected_at_deploy", "INTEGER")?;
        // An ECR login's kind and region (`basic` logins have neither).
        db.add_column("registry_auth", "kind", "TEXT")?;
        db.add_column("registry_auth", "region", "TEXT")?;
        // Instance addresses' tokens' SHA-256 (apps' `rlr_` secrets), to find one by a leaked
        // copy (`Apps::revoke_leaked_address`); older `rlc_`/`rlx_` tokens have none.
        db.add_column("runtime_config", "hash", "TEXT")?;
        db.add_column("trace_ingest", "hash", "TEXT")?;
        // Runtime config's token before its last rotation (sealed), and when that was.
        db.add_column("runtime_config", "previous", "TEXT")?;
        db.add_column("runtime_config", "rotated_at", "INTEGER")?;
        // A deleted service is kept this long (`DELETED_KEPT_MS`), stopped, until it's restored
        // or the prune sweep deletes it for good.
        db.add_column("services", "deleted_at", "INTEGER")?;
        // Who deleted it (`operator`, `usr_…`, `token:<id>`): its purge deletes its roll secrets
        // folders as them, at their rights then.
        db.add_column("services", "deleted_by", "TEXT")?;
        // Who offered a transfer, and who a move's left link keys are deleted as (each as roll
        // secrets records a maker), why they stayed last, and when the prune sweep tries again.
        db.add_column("service_transfers", "offered_by", "TEXT")?;
        db.add_column("left_link_keys", "maker", "TEXT")?;
        db.add_column("left_link_keys", "why", "TEXT")?;
        db.add_column("left_link_keys", "next_at", "INTEGER NOT NULL DEFAULT 0")?;
        // Whether other builders' files name its commands when its build doesn't say
        // (`build.read_builder_files`): a service made before they were read keeps its build.
        db.add_column("services", "builder_files", "INTEGER NOT NULL DEFAULT 0")?;
        // The template a service was made from (`mysql`, `mongodb`, `rabbitmq`).
        db.add_column("services", "template", "TEXT")?;
        db.add_column("runs", "instance", "TEXT")?;
        db.add_column("domains", "warned_at", "INTEGER")?;
        // Targets made before filters follow every environment, previews too, as they did.
        db.add_column("notify_targets", "environments", "TEXT NOT NULL DEFAULT '[]'")?;
        db.add_column("notify_targets", "services", "TEXT NOT NULL DEFAULT '[]'")?;
        db.add_column("notify_targets", "previews", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("notify_targets", "escalate", "TEXT")?;
        // An email target's recipients (`owner`, `admins`, `members`, `author`); one made before
        // is the owner's, as it was.
        db.add_column("notify_targets", "email_to", "TEXT")?;
        // How many groups of default events the node had when the target was made or last saved
        // (`notify::DEFAULTS_ADDED`): what its events are matched against (review 33, finding 9).
        db.add_column("notify_targets", "defaults_seen", "INTEGER")?;
        db.add_column("notify_deliveries", "escalated", "INTEGER NOT NULL DEFAULT 0")?;
        // A card's step and the press that holds it (a database made before cards were claimed).
        db.add_column("chat_cards", "share", "INTEGER")?;
        db.add_column("chat_cards", "claim", "TEXT")?;
        db.add_column("chat_cards", "claimed_at", "INTEGER")?;
        // Whose an event is (its service's project when it was written, or the project's own
        // change) and who made it (an audit entry's actor): a project's audit log
        // (`GET …/projects/{project}/activity`) pages by them, and outlives a service that moved
        // or was deleted for good.
        db.add_column("events", "project", "TEXT")?;
        db.add_column("events", "actor", "TEXT")?;
        // The cutover that runs (or ran) on a followed copy, and what it stopped of the
        // environment's (bits: 1 maintenance, 2 paused, 4 its schedules), written before each is
        // stopped: what puts the environment back, or finishes its redeploy, after the process
        // that ran it stopped.
        db.add_column("copy_follows", "cutover", "TEXT")?;
        db.add_column("copy_follows", "stopped", "INTEGER NOT NULL DEFAULT 0")?;
        // Who made a saved query's link (`Acting::as_kept`), asked again on every read: one made
        // before has none, and reads for nobody.
        db.add_column("query_links", "maker", "TEXT")?;
        // How long a link's last result answers its reads, in seconds (0: never kept).
        db.add_column("query_links", "max_age", "INTEGER NOT NULL DEFAULT 300")?;
        // A saved query's version (1 when it was saved, one more each time its text changes), who
        // wrote its text and when (none before versions: its `created_by` is unknown and its
        // `updated_at` stands for when).
        db.add_column("saved_queries", "version", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("saved_queries", "text_by", "TEXT")?;
        db.add_column("saved_queries", "text_at", "INTEGER")?;
        // The version of its query a kept result ran (one kept before has none, and never answers).
        db.add_column("query_results", "version", "INTEGER")?;
        // When the result a link's last read answered stale was read (none: its last read was fresh).
        db.add_column("query_links", "stale_from", "INTEGER")?;
        // Since when a link reads for nobody because its maker can't any more, why (`service`,
        // `database`), and when its maker was last told (`template_saved::Stopped`).
        db.add_column("query_links", "stopped_at", "INTEGER")?;
        db.add_column("query_links", "stopped_reason", "TEXT")?;
        db.add_column("query_links", "stopped_told_at", "INTEGER")?;
        // Where a saved query, its versions and kept results, and a person's history run
        // (`data_source.rs`): `template`, or `pg:<ref>` for a linked roll Postgres. Rows from before
        // are the template's.
        for t in ["saved_queries", "saved_query_versions", "query_results", "query_history"] {
            db.add_column(t, "source", "TEXT NOT NULL DEFAULT 'template'")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS events_project ON events (project, seq)")?;
        db.migrate("apps:events_project", |c| {
            c.execute("UPDATE events SET project = (SELECT project FROM services WHERE services.id = events.service) WHERE project IS NULL AND service <> ''", ())?;
            // Project-level entries written before named their project in their data only.
            let rows: Vec<(i64, String)> = c.query("SELECT seq, data FROM events WHERE project IS NULL AND service = '' AND kind LIKE 'audit.%'", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (seq, data) in rows {
                let v: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
                if let Some(p) = v["project"].as_str() {
                    c.execute("UPDATE events SET project = ? WHERE seq = ?", params![p, seq])?;
                }
            }
            let rows: Vec<(i64, String)> = c.query("SELECT seq, data FROM events WHERE actor IS NULL AND kind LIKE 'audit.%'", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (seq, data) in rows {
                let v: serde_json::Value = serde_json::from_str(&data).unwrap_or_default();
                if let Some(a) = v["actor"].as_str() {
                    c.execute("UPDATE events SET actor = ? WHERE seq = ?", params![a, seq])?;
                }
            }
            Ok(())
        })?;
        // An event is delivered to a target once, and once more escalated (its "Escalated:" copy
        // to a target that also got it first-hand).
        db.migrate("apps:notify_once_escalated", |c| {
            c.execute("DELETE FROM notify_deliveries WHERE id NOT IN (SELECT MIN(id) FROM notify_deliveries GROUP BY target, event, escalated)", ())?;
            Ok(())
        })?;
        // At every start, not once: an older binary run in between (a rollback) makes
        // `notify_once (target, event)` again, and it would refuse every escalated copy.
        db.execute("DROP INDEX IF EXISTS notify_once", ())?;
        db.ensure_schema("CREATE UNIQUE INDEX IF NOT EXISTS notify_once_escalated ON notify_deliveries (target, event, escalated)")?;
        // A link revocation that failed waits until `next_at` (doubling, an hour at most); one
        // failing an hour is said once (`reported`).
        db.add_column("link_revocations", "next_at", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("link_revocations", "failing_since", "INTEGER")?;
        db.add_column("link_revocations", "reported", "INTEGER NOT NULL DEFAULT 0")?;
        // When it goes whatever still runs with it (unix ms): a credential handed over to roll
        // secrets has a grace, never an open-ended hold (docs/apps/links-in-secrets.md). None:
        // only once nothing holds it.
        db.add_column("link_revocations", "deadline", "INTEGER")?;
        // A handed-over credential's window per environment (JSON `{env: until}`): each
        // environment's deploys read the folder from its own move on. None: `until` for every one.
        db.add_column("link_revocations", "windows", "TEXT")?;
        // Whose credential it was, for the notice once its service is gone. None: its service's.
        db.add_column("link_revocations", "project", "TEXT")?;
        db.add_column("environments", "wait_for_ci", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "run", "TEXT NOT NULL DEFAULT '{}'")?;
        db.add_column("environments", "hook_hash", "TEXT")?;
        db.add_column("environments", "follow_tag", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "tag_seen", "TEXT")?;
        db.add_column("variables", "write_only", "INTEGER NOT NULL DEFAULT 0")?;
        // A variable's text when it's a `roll://` reference, '' when it isn't, kept beside its
        // sealed value (a reference isn't secret): roll secrets' reach reads it without opening
        // anything. NULL: set before this column, marked by `mark_references` when the store opens.
        db.add_column("variables", "reference", "TEXT")?;
        // Moved into the service's roll secrets folder (`env_stores`), kept until a deploy resolved
        // from it: read by nothing.
        db.add_column("variables", "moved", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("services", "build_cache", "TEXT")?;
        db.add_column("environments", "pages", "TEXT")?;
        db.add_column("environments", "redeploy_on_secrets", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "secrets_seen", "TEXT")?;
        db.add_column("environments", "feedback", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("links", "minted", "TEXT")?;
        // A link's options (a search key's indices and access), as JSON: what its key was made with.
        db.add_column("links", "options", "TEXT")?;
        // A managed link whose shared credential went to roll secrets (each environment's keys
        // issued in the service's folder): it makes none for itself until a deploy needs one.
        db.add_column("links", "handed_over", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "maintenance", "TEXT")?;
        db.add_column("environments", "allow_ips", "TEXT")?;
        db.add_column("environments", "rate_limit", "TEXT")?;
        db.add_column("jobs", "tasks", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("jobs", "retries", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("jobs", "parallelism", "INTEGER NOT NULL DEFAULT 10")?;
        db.add_column("environments", "tcp_port", "INTEGER")?;
        db.add_column("environments", "firewall", "TEXT")?;
        db.add_column("environments", "headers", "TEXT")?;
        db.add_column("environments", "paused", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("runs", "attempt", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("environments", "held_by", "TEXT")?;
        db.add_column("environments", "egress", "TEXT")?;
        db.add_column("environments", "vitals", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "report", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("environments", "log_retention_days", "INTEGER")?;
        db.add_column("environments", "keep_days", "INTEGER")?;
        // Its Strict-Transport-Security, as JSON (`false`, or its own); NULL: the default.
        db.add_column("environments", "hsts", "TEXT")?;
        db.add_column("environments", "csp_reports", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "approvals", "INTEGER")?;
        db.add_column("environments", "badge", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("environments", "egress_by", "TEXT")?;
        db.add_column("usage", "stored_gb_hours", "REAL NOT NULL DEFAULT 0")?;
        db.add_column("project_usage", "stored_gb_hours", "REAL NOT NULL DEFAULT 0")?;
        // A custom domain sent to another of the app's ports.
        db.add_column("domains", "port", "INTEGER")?;
        // The roll login (`ses_…`) a ticket and a visit session came from: its end ends them.
        db.add_column("visit_tickets", "login", "TEXT")?;
        db.add_column("visit_sessions", "login", "TEXT")?;
        db.add_column("visit_sessions", "created_at", "INTEGER")?;
        db.add_column("environments", "routes", "TEXT")?;
        db.add_column("environments", "redirects", "TEXT")?;
        db.add_column("environments", "checks", "TEXT")?;
        db.add_column("environments", "heartbeats", "TEXT")?;
        db.add_column("environments", "split", "TEXT")?;
        db.add_column("deploy_scans", "sbom", "TEXT")?;
        db.add_column("environments", "freeze", "TEXT")?;
        db.add_column("environments", "mirror", "TEXT")?;
        db.add_column("environments", "pause_schedule", "TEXT")?;
        db.add_column("environments", "snippets", "TEXT")?;
        // An error group's lifecycle (`errors::Lifecycle`): resolved or muted (open when NULL),
        // since when, and the deployment it was first seen in.
        db.add_column("error_groups", "state", "TEXT")?;
        db.add_column("error_groups", "resolved_at", "INTEGER")?;
        db.add_column("error_groups", "first_deployment", "TEXT")?;
        // Drains made before their filters sent every environment's runtime output: still so.
        db.add_column("log_drains", "sources", "TEXT")?;
        db.add_column("log_drains", "environments", "TEXT")?;
        db.add_column("log_drains", "services", "TEXT")?;
        db.add_column("log_drains", "previews", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("log_drains", "headers_sealed", "TEXT")?;
        // The headers' names, unsealed: a drain lists without opening anything.
        db.add_column("log_drains", "header_names", "TEXT")?;
        // NULL: NDJSON, as every drain was before formats.
        db.add_column("log_drains", "format", "TEXT")?;
        // A search drain's metrics data stream (NULL: it has none, as every drain made before
        // metrics; its key appends to its logs' stream only), and whether its minutes go there.
        db.add_column("log_drains", "metrics_stream", "TEXT")?;
        db.add_column("log_drains", "metrics", "INTEGER NOT NULL DEFAULT 0")?;
        // A search drain's logs data stream, unsealed: a drain lists without opening its URL.
        // Filled for search drains made before it (`fill_drain_streams`).
        db.add_column("log_drains", "logs_stream", "TEXT")?;
        db.add_column("domains", "redirect_to", "TEXT")?;
        // A domain that went pending as its service went to another owner: only the TXT record
        // of its new token proves it (its CNAME still points here from before).
        db.add_column("domains", "prove_txt", "INTEGER NOT NULL DEFAULT 0")?;
        // A preview's webhook URLs (`access.webhooks`), as JSON.
        db.add_column("env_access", "webhooks", "TEXT")?;
        // A preview's key's SHA-256 (`access.key_sha256`), and whether its code is from outside
        // the repo (`access.untrusted`).
        db.add_column("env_access", "key_hash", "TEXT")?;
        db.add_column("env_access", "untrusted", "INTEGER NOT NULL DEFAULT 0")?;
        // The issuers whose CI tokens open a preview (`access.bypass_issuers`), as JSON.
        db.add_column("env_access", "bypass_issuers", "TEXT")?;
        // A ticket that hands a session on to a preview's other host: when the session it came
        // from ends (unix ms), which the one it opens never outlives.
        db.add_column("visit_tickets", "session_until", "INTEGER")?;
        // A repeating silence's weekly windows (`every`), as JSON.
        db.add_column("alert_silences", "every", "TEXT")?;
        // When a held alert is looked at again (one still quiet waits, never in front of others').
        db.add_column("held_alerts", "after_ms", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("ci_waits", "pusher", "INTEGER")?;
        // Every node says which key it seals with, rotating or not.
        let heartbeat = std::sync::Arc::new(Store::start_heartbeat(&db, &sealer));
        let store = Store { db, sealer, audit: None, _heartbeat: heartbeat };
        store.mark_references()?;
        // The first start that binds a person's same-environment references opens the window
        // those kept before then still resolve in ([`Store::unbound_refs_until`]).
        store.claim_state("unbound-refs-since", &code_sql::now_ms().to_string())?;
        store.quote_log_patterns()?;
        store.fill_drain_streams()?;
        store.follow_default_events()?;
        store.link_functions_services()?;
        Ok(store)
    }

    /// The Web service a site made to run its functions ("Run its functions", `functions_for`):
    /// by the id kept when it was made, while it's still a `functions` build in the site's
    /// project (review 33, finding 3). Never a service by its name.
    pub fn functions_of(&self, site: &str) -> Result<Option<String>> {
        let Some(id) = self.get_state(&functions_key(site))? else { return Ok(None) };
        let (Ok(site), Ok(f)) = (self.service(site), self.service(&id)) else { return Ok(None) };
        Ok((f.project == site.project && f.build.builder == crate::model::Builder::Functions && f.run.kind == crate::model::RunType::Web).then_some(id))
    }

    /// `id` kept as `site`'s functions service, taking the key over from one [`Self::functions_of`]
    /// no longer accepts (deleted, rebuilt, moved; review 34, finding 2): only while it still names
    /// that one, so of two made at the same moment the first stays.
    pub fn keep_functions(&self, site: &str, id: &str) -> Result<()> {
        let key = functions_key(site);
        if let Some(dead) = self.get_state(&key)?
            && self.functions_of(site)?.is_none()
        {
            self.take_state_if(&key, &dead)?;
        }
        self.state_or(&key, id)?;
        Ok(())
    }

    /// The site whose functions `service` runs ([`Self::functions_of`]).
    pub fn site_of_functions(&self, service: &str) -> Result<Option<ServiceRow>> {
        let svc = self.service(service)?;
        for site in self.services(Some(&svc.project))? {
            if site.id != svc.id && self.functions_of(&site.id)?.as_deref() == Some(service) {
                return Ok(Some(site));
            }
        }
        Ok(None)
    }

    /// Once (`functions-of-linked`): sites whose functions ran before they were kept by id get the
    /// service "Run its functions" made then: `<site>-fn` in the same project, a `functions` build
    /// of the site's own source (what it copies). A service of that name made any other way is
    /// left out, and the site's edge functions aren't run until its functions are run again.
    fn link_functions_services(&self) -> Result<()> {
        if self.get_state("functions-of-linked")?.is_some() {
            return Ok(());
        }
        let all = self.services(None)?;
        for site in all.iter().filter(|s| s.build.builder != crate::model::Builder::Functions) {
            let name: String = format!("{}-fn", site.name).chars().take(40).collect();
            let made = all.iter().find(|f| f.project == site.project && f.name == name && f.build.builder == crate::model::Builder::Functions && f.source == site.source);
            if let Some(f) = made {
                self.state_or(&functions_key(&site.id), &f.id)?;
            }
        }
        self.set_state("functions-of-linked", "1")
    }

    /// Targets still on the default events of the day they were made hear the ones added since
    /// (review 31, finding 8): a target's events are its own list, so a new default otherwise
    /// reached only targets made after it. A target is matched only against the defaults in effect
    /// when it was made or last saved: the groups its node had then (`defaults_seen`; review 33,
    /// finding 9), or for a target from before that was kept, the groups joined by its
    /// `created_at` (review 32, finding 7). One that left out what was a default already then
    /// chose to, and keeps it out. Once each time a group joins the defaults
    /// (`notify-default-groups`: how many there were last time). Rewritten only if unchanged
    /// meanwhile, so a second node's pass, or an edit, wins.
    fn follow_default_events(&self) -> Result<()> {
        use crate::notify::{DEFAULT_EVENTS, DEFAULTS_ADDED};
        let all: BTreeSet<&str> = DEFAULTS_ADDED.iter().flat_map(|g| g.1.iter().copied()).collect();
        debug_assert_eq!(all, DEFAULT_EVENTS.into_iter().collect(), "every default event is in DEFAULTS_ADDED, once");
        let applied: usize = self.state("notify-default-groups")?.and_then(|v| v.parse().ok()).unwrap_or(0);
        if applied == DEFAULTS_ADDED.len() {
            return Ok(());
        }
        let now = serde_json::to_string(&DEFAULT_EVENTS).expect("JSON");
        let rows: Vec<(String, String, i64, Option<i64>)> = self.db.query("SELECT id, events, created_at, defaults_seen FROM notify_targets", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (id, events, made, seen) in rows {
            // The defaults when it was made or saved: the groups its node had, else those that
            // had joined by its making.
            let k = match seen {
                Some(n) => (n.max(0) as usize).min(DEFAULTS_ADDED.len()),
                None => DEFAULTS_ADDED.iter().take_while(|g| g.0 <= made).count(),
            };
            // Every target behind is looked at, not only those made since the last pass: one a
            // node behind made after it has fewer groups than were applied.
            if k == 0 || k == DEFAULTS_ADDED.len() {
                continue;
            }
            // On the defaults of its day, or of a later one (a pass before this one rewrote it).
            let had: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&events).unwrap_or_default().into_iter().collect();
            let on_defaults = (k..DEFAULTS_ADDED.len()).any(|j| {
                let then: BTreeSet<&str> = DEFAULTS_ADDED[..j].iter().flat_map(|g| g.1.iter().copied()).collect();
                then.len() == had.len() && then.iter().all(|e| had.contains(*e))
            });
            if on_defaults {
                // On today's defaults now, so the next group to join reaches it too.
                self.execute("UPDATE notify_targets SET events = ?, defaults_seen = ? WHERE id = ? AND events = ?", params![now, DEFAULTS_ADDED.len() as i64, id, events])?;
            }
        }
        self.set_state("notify-default-groups", &DEFAULTS_ADDED.len().to_string())
    }

    /// Search drains made before `logs_stream` get it from their URL (`<endpoint>/<stream>/_bulk`).
    /// Only rows still without one are written, so a second node's pass changes nothing; a URL
    /// that won't open is left (the drain lists without its stream).
    fn fill_drain_streams(&self) -> Result<()> {
        let rows: Vec<(String, String)> = self.db.query("SELECT id, url_sealed FROM log_drains WHERE format = 'search' AND logs_stream IS NULL", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (id, u) in rows {
            let Ok(url) = self.sealer.open(&format!("drain:{id}:url"), &u) else { continue };
            if let Some((_, stream)) = url.strip_suffix("/_bulk").and_then(|u| u.rsplit_once('/')) {
                self.execute("UPDATE log_drains SET logs_stream = ? WHERE id = ? AND logs_stream IS NULL", params![stream, id])?;
            }
        }
        Ok(())
    }

    /// Once (`state`'s `log-patterns-quoted`): log alerts' and log metrics' patterns saved while
    /// they matched a substring (before they took the Logs search, #1121) quoted, so each matches
    /// what it did (`connection refused` the phrase, `-ERR` the text, not every line without it).
    /// One word was already the same either way. Services', environments' and deployments' runs.
    fn quote_log_patterns(&self) -> Result<()> {
        if self.get_state("log-patterns-quoted")?.is_some() {
            return Ok(());
        }
        let quote = |p: &mut serde_json::Value| {
            if let Some(t) = p.as_str()
                && !t.contains('"')
                && (t.contains(char::is_whitespace) || t.starts_with('-') || t == "OR")
            {
                *p = serde_json::Value::String(format!("\"{t}\""));
            }
        };
        let fix = |run: &str| -> Option<String> {
            let mut v: serde_json::Value = serde_json::from_str(run).ok()?;
            let before = v.clone();
            if let Some(m) = v.pointer_mut("/alerts/log_match") {
                quote(m);
            }
            if let Some(ms) = v.get_mut("log_metrics").and_then(serde_json::Value::as_array_mut) {
                for m in ms {
                    if let Some(p) = m.get_mut("pattern") {
                        quote(p);
                    }
                }
            }
            (v != before).then(|| v.to_string())
        };
        self.write(|c| {
            // Another node may have just done it: once, in the same write as the mark.
            if c.execute("INSERT INTO state (key, value) VALUES ('log-patterns-quoted', '1') ON CONFLICT (key) DO NOTHING", ())? == 0 {
                return Ok(());
            }
            for (table, key) in [("services", "id"), ("deployments", "id")] {
                let rows: Vec<(String, String)> = c.query(&format!("SELECT {key}, run FROM {table} WHERE run LIKE '%log_match%' OR run LIKE '%log_metrics%'"), (), |r| Ok((r.get(0)?, r.get(1)?)))?;
                for (id, run) in rows {
                    if let Some(new) = fix(&run) {
                        c.execute(&format!("UPDATE {table} SET run = ? WHERE {key} = ?"), params![new, id])?;
                    }
                }
            }
            let rows: Vec<(String, String, String)> = c.query("SELECT service, name, run FROM environments WHERE run LIKE '%log_match%' OR run LIKE '%log_metrics%'", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            for (svc, name, run) in rows {
                if let Some(new) = fix(&run) {
                    c.execute("UPDATE environments SET run = ? WHERE service = ? AND name = ?", params![new, svc, name])?;
                }
            }
            Ok(())
        })
    }

    pub fn now(&self) -> Result<i64> {
        Ok(self.db.now_ms()?)
    }

    /// This store for a change whose audit entries are `p`: its first write commits them in
    /// its own transaction (and only that write: they're written once). A statement that
    /// changes no row ([`Store::execute`]) doesn't take them: nothing changed yet.
    pub fn audited(&self, p: &std::sync::Arc<crate::audit::Pending>) -> Store {
        Store { db: self.db.clone(), sealer: self.sealer.clone(), audit: Some(p.clone()), _heartbeat: self._heartbeat.clone() }
    }

    /// The entries of a change that wrote nothing of its own (it acted outside the database:
    /// a container, another product, a read of values), on their own. Nothing on a store
    /// without any, or once they're written.
    pub fn commit_audit(&self) -> Result<()> {
        self.write(|_| Ok::<_, Error>(()))
    }

    /// Inside the write that makes a `what` (`deployment`) with this `id`: the view's entries that
    /// wait for one ([`crate::audit::Pending::on_made`]), naming it, in this transaction.
    fn made(&self, c: &code_sql::Conn<'_>, now: i64, what: &str, id: &str) -> code_sql::Result<()> {
        match self.audit.as_ref().filter(|p| !p.written() && p.waits() == Some(what)) {
            Some(p) => p.insert_made(c, now, id),
            None => Ok(()),
        }
    }

    /// Every write the store makes: one transaction, which also commits this view's audit
    /// entries when they're still to be written ([`Store::audited`]).
    fn write<T, E: From<code_sql::Error>>(&self, mut f: impl FnMut(&code_sql::Conn<'_>) -> std::result::Result<T, E>) -> std::result::Result<T, E> {
        // Entries that wait for what a write makes go only with that write ([`Store::made`]).
        if let Some(p) = self.audit.as_ref().filter(|p| !p.written() && p.waits().is_some()) {
            p.set_made(None);
            let t = self.db.write(f)?;
            if p.made_id().is_some() {
                p.set_written();
            }
            return Ok(t);
        }
        let Some(p) = self.audit.as_ref().filter(|p| !p.written()) else { return self.db.write(f) };
        let now = self.db.now_ms()?;
        let t = self.db.write(|c| -> std::result::Result<T, E> {
            let t = f(c)?;
            p.insert(c, now)?;
            Ok(t)
        })?;
        p.set_written();
        Ok(t)
    }

    /// One statement in its own write ([`Store::write`]): the audit entries go with it only
    /// when it changed a row.
    fn execute(&self, sql: &str, params: impl code_sql::Params) -> code_sql::Result<usize> {
        let Some(p) = self.audit.as_ref().filter(|p| !p.written() && p.waits().is_none()) else { return self.db.execute(sql, params) };
        let values: Vec<code_sql::Value> = params.values()?.iter().map(|v| v.to_owned()).collect();
        let now = self.db.now_ms()?;
        let n = self.db.write(|c| {
            let n = c.execute(sql, values.as_slice())?;
            if n > 0 {
                p.insert(c, now)?;
            }
            Ok::<_, code_sql::Error>(n)
        })?;
        if n > 0 {
            p.set_written();
        }
        Ok(n)
    }

    // ── services ──

    pub fn services(&self, project: Option<&str>) -> Result<Vec<ServiceRow>> {
        Ok(match project {
            Some(p) => self.db.query(&format!("SELECT {SERVICE_COLS} FROM services WHERE project = ? AND deleted_at IS NULL ORDER BY created_at, id"), [p], service_row)?,
            None => self.db.query(&format!("SELECT {SERVICE_COLS} FROM services WHERE deleted_at IS NULL ORDER BY created_at, id"), (), service_row)?,
        })
    }

    /// A page of [`Store::services`], in its order: at most `limit`, after the service `after`
    /// (the last one of the page before).
    pub fn services_page(&self, project: Option<&str>, after: Option<&str>, limit: usize) -> Result<Vec<ServiceRow>> {
        let mut sql = format!("SELECT {SERVICE_COLS} FROM services WHERE deleted_at IS NULL");
        let mut args: Vec<code_sql::Value> = Vec::new();
        if let Some(p) = project {
            sql.push_str(" AND project = ?");
            args.push(code_sql::Value::Text(p.into()));
        }
        if let Some(a) = after {
            // One deleted since still places the page: its row stays until it's purged.
            let at: i64 = self
                .db
                .query_row("SELECT created_at FROM services WHERE id = ?", [a], |r| r.get(0))
                .optional()?
                .ok_or_else(|| Error::BadRequest(format!("after names no service ({a}): start from the first page")))?;
            sql.push_str(" AND (created_at > ? OR (created_at = ? AND id > ?))");
            args.extend([code_sql::Value::Int(at), code_sql::Value::Int(at), code_sql::Value::Text(a.into())]);
        }
        sql.push_str(" ORDER BY created_at, id LIMIT ?");
        args.push(code_sql::Value::Int(limit as i64));
        Ok(self.db.query(&sql, args, service_row)?)
    }

    /// What the services `ids` are answered with, a query per table for all of them (500 ids a
    /// query), never one per service: a list of a thousand services reads as a list of one does.
    pub fn service_parts(&self, ids: &[String]) -> Result<ServiceParts> {
        let mut out = ServiceParts::default();
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(", ");
            let args = || chunk.iter().map(|i| code_sql::Value::Text(i.clone())).collect::<Vec<_>>();
            for e in self.db.query(&format!("SELECT {ENV_COLS} FROM environments WHERE service IN ({marks}) ORDER BY created_at, name"), args(), env_row)? {
                out.environments.entry(e.service.clone()).or_default().push(e);
            }
            // Each environment's newest deployment, as `deployments(…, 1, None)` orders them.
            let latest: Vec<(String, String, String, String, Option<String>)> = self.db.query(
                &format!(
                    "SELECT e.service, e.name, d.id, d.status, d.plan FROM environments e
                     JOIN deployments d ON d.id = (SELECT x.id FROM deployments x WHERE x.service = e.service AND x.env = e.name ORDER BY x.created_at DESC, x.id DESC LIMIT 1)
                     WHERE e.service IN ({marks})"
                ),
                args(),
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            for (service, env, id, status, plan) in latest {
                let status = DeployStatus::parse(&status).ok_or_else(|| code_sql::Error::Conversion(format!("deploy status {status}")))?;
                out.latest.insert((service, env), LatestRef { id, status, made: MadeWith::read(plan.as_deref()) });
            }
            for d in self.db.query(
                &format!("SELECT d.id, d.revision, d.created_at, d.plan FROM environments e JOIN deployments d ON d.id = e.active WHERE e.service IN ({marks})"),
                args(),
                |r| Ok(DeployRef { id: r.get(0)?, revision: r.get(1)?, created_at: r.get(2)?, made: MadeWith::read(r.get::<_, Option<String>>(3)?.as_deref()) }),
            )? {
                out.active.insert(d.id.clone(), d);
            }
            let registry: Vec<(String, Registry)> = self.db.query(&format!("SELECT service, server, username, kind, region FROM registry_auth WHERE service IN ({marks})"), args(), |r| {
                Ok((r.get(0)?, Registry { server: r.get(1)?, username: r.get(2)?, kind: r.get(3)?, region: r.get(4)? }))
            })?;
            out.registry.extend(registry);
            let git: Vec<(String, GitLogin)> =
                self.db.query(&format!("SELECT service, host, username, secret FROM git_auth WHERE service IN ({marks})"), args(), |r| Ok((r.get(0)?, GitLogin { host: r.get(1)?, username: r.get(2)?, secret: r.get(3)? })))?;
            out.git_login.extend(git);
            let github: Vec<(String, GitHubLink)> = self.db.query(&format!("SELECT service, installation, repo FROM git_github WHERE service IN ({marks})"), args(), |r| {
                Ok((r.get(0)?, GitHubLink { installation: r.get::<_, i64>(1)? as u64, repo: r.get(2)? }))
            })?;
            out.github.extend(github);
            // Which resources it's linked to, never the credentials a link made (those stay sealed).
            let links: Vec<(String, String, String)> = self.db.query(&format!("SELECT service, kind, ref FROM links WHERE service IN ({marks}) ORDER BY kind, ref"), args(), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            for (service, kind, r#ref) in links {
                out.links.entry(service).or_default().push(LinkRef { kind: LinkKind::parse(&kind)?, r#ref });
            }
        }
        Ok(out)
    }

    /// A service that isn't deleted (a deleted one is no service until it's restored).
    pub fn service(&self, id: &str) -> Result<ServiceRow> {
        self.db
            .query_row(&format!("SELECT {SERVICE_COLS} FROM services WHERE id = ? AND deleted_at IS NULL"), [id], service_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("no service {id}")))
    }

    /// A service, deleted or not, and when it was deleted.
    pub fn service_any(&self, id: &str) -> Result<(ServiceRow, Option<i64>)> {
        self.db
            .query_row(&format!("SELECT {SERVICE_COLS}, deleted_at FROM services WHERE id = ?"), [id], |r| Ok((service_row(r)?, r.get(8)?)))
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("no service {id}")))
    }

    /// The deleted services (of `project`, or all), newest first, with when each was deleted.
    pub fn deleted_services(&self, project: Option<&str>) -> Result<Vec<(ServiceRow, i64)>> {
        let row = |r: &code_sql::Row<'_>| Ok((service_row(r)?, r.get(8)?));
        Ok(match project {
            Some(p) => self.db.query(&format!("SELECT {SERVICE_COLS}, deleted_at FROM services WHERE project = ? AND deleted_at IS NOT NULL ORDER BY deleted_at DESC"), [p], row)?,
            None => self.db.query(&format!("SELECT {SERVICE_COLS}, deleted_at FROM services WHERE deleted_at IS NOT NULL ORDER BY deleted_at DESC"), (), row)?,
        })
    }

    /// Delete a service until it's restored (`at`, by whom), or restore it (`None`). Answers
    /// whether it changed: deleting a deleted service, or restoring a live one, doesn't.
    pub fn set_deleted(&self, id: &str, at: Option<i64>, by: Option<&str>) -> Result<bool> {
        let n = match at {
            Some(at) => self.execute("UPDATE services SET deleted_at = ?, deleted_by = ? WHERE id = ? AND deleted_at IS NULL", params![at, by, id])?,
            None => self.execute("UPDATE services SET deleted_at = NULL, deleted_by = NULL WHERE id = ? AND deleted_at IS NOT NULL", [id])?,
        };
        Ok(n > 0)
    }

    /// Who deleted a deleted service ([`Store::set_deleted`]), if roll apps kept it.
    pub fn deleted_by(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT deleted_by FROM services WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    pub fn create_service(&self, s: &ServiceRow) -> Result<()> {
        self.write(|c| {
            let taken: Option<Option<i64>> = c.query_row("SELECT deleted_at FROM services WHERE project = ? AND name = ?", [&s.project, &s.name], |r| r.get(0)).optional()?;
            if let Some(deleted) = taken {
                return Err(Error::Refused(Code::NameTaken, name_taken(&s.name, deleted)));
            }
            c.execute(
                &format!("INSERT INTO services ({SERVICE_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"),
                params![s.id, s.project, s.name, to_json(&s.source), to_json(&s.build), to_json(&s.run), s.created_at, s.template],
            )?;
            c.execute("UPDATE services SET builder_files = 1 WHERE id = ?", [&s.id])?;
            Ok(())
        })
    }

    /// Whether other builders' files name a service's commands when its build doesn't say: one
    /// made since roll reads them.
    pub fn reads_builder_files(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT builder_files FROM services WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional()?.unwrap_or(0) == 1)
    }

    pub fn update_service(&self, s: &ServiceRow) -> Result<()> {
        self.write(|c| {
            let taken = c
                .query_row("SELECT id, deleted_at FROM services WHERE project = ? AND name = ?", [&s.project, &s.name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))
                .optional()?;
            if let Some((_, deleted)) = taken.filter(|(other, _)| *other != s.id) {
                return Err(Error::Refused(Code::NameTaken, name_taken(&s.name, deleted)));
            }
            let n = c.execute(
                "UPDATE services SET name = ?, source = ?, build = ?, run = ? WHERE id = ?",
                params![s.name, to_json(&s.source), to_json(&s.build), to_json(&s.run), s.id],
            )?;
            if n == 0 {
                return Err(Error::NotFound(format!("no service {}", s.id)));
            }
            Ok(())
        })
    }

    /// Remove a service and everything that belongs to it (deployments' history included).
    /// A service moved to project `to` in one write: what it used so far stays project `from`'s
    /// (as when it's deleted: the month's spend never moves with it), and a service of `to`
    /// already named `name` is a conflict.
    pub fn move_service(&self, id: &str, from: &str, to: &str, name: &str, maker: Option<&str>) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            // Links either way, again here: one made since they were read holds it too.
            let linked = c.query_row("SELECT 1 FROM links WHERE service = ? OR (kind = 'service' AND ref = ?) LIMIT 1", params![id, id], |_| Ok(())).optional()?.is_some();
            if linked {
                return Err(Error::Refused(Code::MoveBlocked, "a link was made to or from it meanwhile: remove it first".into()));
            }
            leave_link_keys(c, id, from, now, maker)?;
            move_in(c, id, from, to, name)?;
            // An incident its checks opened ends on the old project's status page, with the move,
            // and its open alerts close there.
            close_alerts_of(c, id, now)?;
            Ok(end_incidents_in(c, from, id, now)?)
        })
    }

    // ── transfers to another owner ──

    /// A new pending transfer, unless the service has one already (one offer at a time).
    pub fn offer_transfer(&self, t: &Transfer) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            let open = c.query_row("SELECT id FROM service_transfers WHERE service = ? AND state = 'pending' AND expires_at > ?", params![t.service, now], |r| r.get::<_, String>(0)).optional()?;
            if let Some(other) = open {
                return Err(Error::Refused(Code::AlreadyOffered, format!("it's already offered ({other}): cancel that first")));
            }
            c.execute(
                "INSERT INTO service_transfers (id, service, service_name, from_project, to_project, by_actor, created_at, expires_at, state, offered_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?)",
                params![t.id, t.service, t.service_name, t.from_project, t.to_project, t.by, t.created_at, t.expires_at, t.offered_by],
            )?;
            Ok(())
        })
    }

    pub fn transfer(&self, id: &str) -> Result<Transfer> {
        let now = self.now()?;
        self.db.query_row(&format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE id = ?"), [id], |r| transfer_row(r, now)).optional()?.ok_or_else(|| Error::NotFound(format!("no transfer {id}")))
    }

    /// A service's transfers, or a project's either way (offered from it or to it), newest first.
    pub fn transfers(&self, service: Option<&str>, project: Option<&str>) -> Result<Vec<Transfer>> {
        let now = self.now()?;
        let (sql, key) = match (service, project) {
            (Some(s), _) => (format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE service = ? ORDER BY created_at DESC LIMIT 100"), s),
            (None, Some(p)) => (format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE to_project = ?1 OR from_project = ?1 ORDER BY created_at DESC LIMIT 100"), p),
            (None, None) => return Ok(Vec::new()),
        };
        Ok(self.db.query(&sql, [key], |r| transfer_row(r, now))?)
    }

    /// A pending transfer cancelled (by either side); one that isn't pending is a conflict.
    /// Refused inside the write when it isn't pending: an audit entry riding on it isn't committed.
    pub fn cancel_transfer(&self, id: &str, by: Option<&str>) -> Result<Transfer> {
        let now = self.now()?;
        self.write(|c| {
            let n = c.execute("UPDATE service_transfers SET state = 'cancelled', decided_by = ?, decided_at = ? WHERE id = ? AND state = 'pending' AND expires_at > ?", params![by, now, id, now])?;
            let t = c.query_row(&format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE id = ?"), [id], |r| transfer_row(r, now)).optional()?.ok_or_else(|| Error::NotFound(format!("no transfer {id}")))?;
            if n == 0 {
                return Err(Error::Refused(Code::Stale, format!("that transfer is {}", t.state)));
            }
            Ok(t)
        })
    }

    /// Accept a transfer, in one write. It's claimed (pending and unexpired to accepted, so it
    /// happens once). What tied the service to its old owner goes: links either way (their own
    /// credentials queued for revoking, their branches for deleting), `roll://` references,
    /// logins, deploy hooks, the tags it followed, a roll code repo as its source. Every
    /// credential its old owner knows goes or is made anew: visitors' ways in and their sessions,
    /// heartbeats' ping tokens, the tokens of its instances' addresses. Its custom domains go back
    /// to pending under new tokens, to be proved by TXT. Every environment is paused, so none of
    /// its code runs with the new project's secrets until its new owner resumes it. It moves as
    /// [`Store::move_service`] moves it, and both sides' audit entries are written with it: the
    /// old side's with names, the service's (its new owner's from here) with none of the old
    /// owner's. Its answer is kept for a repeated accept ([`Store::transfer_result`]), and the
    /// transfer stays unsettled until [`Store::settle_transfer`].
    pub fn accept_transfer(&self, a: &Accept<'_>) -> Result<Accepted> {
        let Accept { id, by, offered_by, service, from, to, name, secrets, unread } = *a;
        let now = self.now()?;
        self.write(|c| {
            let n = c.execute(
                "UPDATE service_transfers SET state = 'accepted', decided_by = ?, decided_at = ?, settled_at = NULL WHERE id = ? AND service = ? AND from_project = ? AND to_project = ? AND state = 'pending' AND expires_at > ?",
                params![by, now, id, service, from, to, now],
            )?;
            if n == 0 {
                let state = c.query_row(&format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE id = ?"), [id], |r| transfer_row(r, now)).optional()?.map_or_else(|| "gone".to_string(), |t| t.state);
                return Err(Error::Refused(Code::Stale, format!("that transfer is {state}")));
            }
            // What held the offer, again here: one made since it was read holds it too. Its old
            // owner's side isn't the acceptor's to read, so it's said without what.
            let own_routes = c.query_row("SELECT 1 FROM environments WHERE service = ? AND routes IS NOT NULL AND routes <> '' AND routes <> '[]' LIMIT 1", [service], |_| Ok(())).optional()?.is_some();
            let previews = c.query_row("SELECT 1 FROM environments WHERE service = ? AND ephemeral <> 0 LIMIT 1", [service], |_| Ok(())).optional()?.is_some();
            let peered = c.query_row("SELECT 1 FROM env_peering WHERE service = ? LIMIT 1", [service], |_| Ok(())).optional()?.is_some();
            let sandboxes = c.query_row("SELECT 1 FROM sandboxes WHERE service = ? LIMIT 1", [service], |_| Ok(())).optional()?.is_some();
            // Routes name a service by its name in their project: the old project's to it, and
            // the new one's to a service of its name.
            let routed: Vec<(String, String)> = c.query(
                "SELECT s.project, e.routes FROM environments e JOIN services s ON s.id = e.service WHERE s.project IN (?, ?) AND s.id <> ? AND s.deleted_at IS NULL AND e.routes IS NOT NULL AND e.routes <> ''",
                params![from, to, service],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let names_it = |p: &str| routed.iter().any(|(project, j)| project == p && serde_json::from_str::<Vec<crate::model::Route>>(j).is_ok_and(|rs| rs.iter().any(|r| r.service == name)));
            if names_it(to) {
                return Err(Error::Refused(Code::MoveBlocked, format!("a route in that project to a service named {name} was made meanwhile: remove it first")));
            }
            if own_routes || previews || peered || sandboxes || names_it(from) {
                return Err(Error::Refused(Code::Stale, "it changed on its owner's side as it was accepted (a route, a private network, a sandbox or a preview environment): they see what when they offer it again".into()));
            }
            // `named`: the old side's. `dropped`: the new owner's, with nothing of the old
            // owner's other resources named.
            let (mut named, mut dropped, mut holders): (Vec<String>, Vec<String>, Vec<String>) = Default::default();
            let own_envs: Vec<String> = c.query("SELECT name FROM environments WHERE service = ? ORDER BY name", [service], |r| r.get(0))?;

            // Links either way. Each one's own credential is revoked by the pass that revokes
            // rotated ones (`Apps::revoke_pass`), with no window: nothing runs with it now. It was its
            // old owner's, who hears if that fails.
            let links: Vec<(String, String, String, Option<String>)> =
                c.query("SELECT service, kind, ref, minted FROM links WHERE service = ?1 OR (kind = 'service' AND ref = ?1) ORDER BY service, kind, ref", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            let (mut out, mut inward) = (0, 0);
            for (s, k, r, m) in &links {
                let kind = LinkKind::parse(k)?;
                let minted: Option<crate::integrations::Minted> = m.as_ref().map(|m| self.sealer.open(&format!("link:{s}:{k}:{r}"), m)).transpose()?.and_then(|j| serde_json::from_str(&j).ok());
                if let Some(m) = minted {
                    let (hash, sealed) = self.revocation_row(s, kind, r, &m.kept);
                    c.execute(
                        "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until, project) VALUES (?, ?, ?, ?, ?, 0, 0, ?) ON CONFLICT (service, kind, ref, hash) DO UPDATE SET since = 0, until = 0, next_at = 0, project = excluded.project",
                        params![s, k, r, hash, sealed, from],
                    )?;
                }
                if s == service {
                    out += 1;
                    named.push(format!("its link to {k} {r}"));
                } else {
                    inward += 1;
                    named.push(format!("{s}'s link to it"));
                    holders.push(s.clone());
                }
            }
            c.execute("DELETE FROM links WHERE service = ?1 OR (kind = 'service' AND ref = ?1)", [service])?;
            if out > 0 {
                dropped.push(format!("{} to its old owner's resources", counted(out, "link")));
            }
            if inward > 0 {
                dropped.push(format!("{} to it from its old owner's services", counted(inward, "link")));
            }
            // A rotation's old credential waited for its deployments to stop: they have.
            c.execute("UPDATE link_revocations SET since = 0, until = 0, next_at = 0, project = COALESCE(project, ?) WHERE service = ?", [from, service])?;
            // Its environments' branches of the databases it linked: deleted by the minute's
            // retry, unless another service's environment still uses one.
            let branches: Vec<(String, String, String)> = c.query("SELECT kind, ref, kept FROM env_branches WHERE service = ?", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            c.execute("DELETE FROM env_branches WHERE service = ?", [service])?;
            for (k, r, kept) in &branches {
                if c.query_row("SELECT 1 FROM env_branches WHERE kind = ? AND ref = ? AND kept = ?", params![k, r, kept], |_| Ok(())).optional()?.is_none() {
                    c.execute("INSERT INTO orphan_branches (kind, ref, kept, at) VALUES (?, ?, ?, ?) ON CONFLICT (kind, ref, kept) DO NOTHING", params![k, r, kept, now])?;
                }
            }

            // `roll://` references name the old project's secrets. The variables are the
            // service's own, so both sides read their names.
            let references: Vec<(String, String)> = c.query("SELECT env, name FROM variables WHERE service = ? AND reference IS NOT NULL AND reference <> '' ORDER BY env, name", [service], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (env, n) in &references {
                c.execute("DELETE FROM variables WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
            }
            c.execute("DELETE FROM variable_makers WHERE service = ?", [service])?;
            c.execute("DELETE FROM variable_bind_tries WHERE service = ?", [service])?;
            // Its folders are the old project's: its variables there stay there (named with the
            // old project's secrets below), and a deploy here starts as roll apps' own.
            c.execute("DELETE FROM variables WHERE service = ? AND moved = 1", [service])?;
            c.execute("DELETE FROM env_stores WHERE service = ?", [service])?;
            c.execute("DELETE FROM move_refusals WHERE service = ?", [service])?;
            // Its links' keys in those folders are recorded as left there, and deleted from there
            // right after this write (`Apps::leave_moved_link_keys`); what roll secrets refuses
            // stays recorded, and is said then ([`Store::transfer_keys_left`]).
            leave_link_keys(c, service, from, now, offered_by)?;
            let mut left_out: Vec<String> = references.iter().map(|(e, n)| format!("{e} variable {n} (a roll:// reference)")).collect();
            let mut named_left = left_out.clone();
            if !secrets.is_empty() {
                named_left.push(format!("its old project's secrets {}", secrets.join(", ")));
                left_out.push(format!("{} of its old project (never copied: its environments get this project's secrets once resumed)", counted(secrets.len(), "secret")));
            }
            if !unread.is_empty() {
                let said = format!("its old project's secrets for {}, which couldn't be read to name them (never copied)", unread.join(", "));
                named_left.push(said.clone());
                left_out.push(said);
            }

            // What deploys it from its old owner's side.
            let mut both = |what: String| {
                named.push(what.clone());
                dropped.push(what);
            };
            for (table, what) in [("git_auth", "its Git login"), ("registry_auth", "its registry login"), ("git_github", "its GitHub App connection")] {
                if c.execute(&format!("DELETE FROM {table} WHERE service = ?"), [service])? > 0 {
                    both(what.to_string());
                }
            }
            c.execute("DELETE FROM github_events WHERE service = ?", [service])?;
            c.execute("DELETE FROM ci_waits WHERE service = ?", [service])?;
            let hooks: Vec<String> = c.query("SELECT name FROM environments WHERE service = ? AND hook_hash IS NOT NULL ORDER BY name", [service], |r| r.get(0))?;
            c.execute("UPDATE environments SET hook_hash = NULL WHERE service = ?", [service])?;
            for e in hooks {
                both(format!("its {e} deploy hook"));
            }
            let follows: Vec<String> = c.query("SELECT name FROM environments WHERE service = ? AND follow_tag <> 0 ORDER BY name", [service], |r| r.get(0))?;
            c.execute("UPDATE environments SET follow_tag = 0 WHERE service = ?", [service])?;
            for e in follows {
                both(format!("{e} following its image's tag (follow_tag)"));
            }
            let tags: Vec<String> = c.query("SELECT env FROM env_deploy_tags WHERE service = ? ORDER BY env", [service], |r| r.get(0))?;
            c.execute("DELETE FROM env_deploy_tags WHERE service = ?", [service])?;
            for e in tags {
                both(format!("{e} deploying its repository's tags"));
            }
            // A Git URL's branch is still its old owner's to push to: what they push next would
            // be built and put live here, with this project's secrets, once it's resumed
            // (`Apps::watch_git`). No environment follows one until its new owner names it.
            let mut source: Source = json(&c.query_row("SELECT source FROM services WHERE id = ?", [service], |r| r.get::<_, String>(0))?)?;
            if matches!(source, Source::Git { .. }) {
                let followed: Vec<(String, String)> = c.query("SELECT name, branch FROM environments WHERE service = ? AND branch IS NOT NULL ORDER BY name", [service], |r| Ok((r.get(0)?, r.get(1)?)))?;
                c.execute("UPDATE environments SET branch = NULL, tag_seen = NULL WHERE service = ?", [service])?;
                for (e, b) in followed {
                    both(format!("{e} following its repository's branch {b}: it deploys no new commit until it's given a branch to follow"));
                }
            }

            // Credentials its old owner knows. A private environment stays private: its row
            // stays, with no token or password that lets anyone in.
            let bypass: Vec<String> = c.query("SELECT env FROM env_access WHERE service = ? AND bypass_hash IS NOT NULL ORDER BY env", [service], |r| r.get(0))?;
            for e in bypass {
                both(format!("its {e} protection bypass token"));
            }
            let ways: Vec<String> = c.query(
                "SELECT env FROM env_access WHERE service = ? AND (token_hash <> '' OR password_hash IS NOT NULL OR callers IS NOT NULL OR sso IS NOT NULL OR webhooks IS NOT NULL OR key_hash IS NOT NULL OR bypass_issuers IS NOT NULL) ORDER BY env",
                [service],
                |r| r.get(0),
            )?;
            c.execute("UPDATE env_access SET token_hash = '', bypass_hash = NULL, password_hash = NULL, callers = NULL, sso = NULL, webhooks = NULL, key_hash = NULL, bypass_issuers = NULL WHERE service = ?", [service])?;
            for e in ways {
                both(format!("{e} visitors' ways in (its access token, password, callers, sign-in provider, webhook URLs and CI's issuers): it stays private until it's given new ones"));
            }
            let sessions = c.execute("DELETE FROM visit_sessions WHERE service = ?", [service])?;
            c.execute("DELETE FROM visit_tickets WHERE service = ?", [service])?;
            if sessions > 0 {
                both(format!("{} of signed-in visitors", counted(sessions, "session")));
            }
            let beats: Vec<(String, String)> = c.query("SELECT name, heartbeats FROM environments WHERE service = ? AND heartbeats IS NOT NULL ORDER BY name", [service], |r| Ok((r.get(0)?, r.get(1)?)))?;
            c.execute("UPDATE environments SET heartbeats = NULL WHERE service = ?", [service])?;
            for (e, j) in beats {
                let n = serde_json::from_str::<Vec<serde_json::Value>>(&j).map_or(0, |v| v.len());
                if n > 0 {
                    both(format!("its {e} heartbeats ({n}: add them again for ping URLs of its own)"));
                }
            }
            // The tokens in its instances' addresses: new ones, given to what starts next.
            let configs: Vec<String> = c.query("SELECT env FROM runtime_config WHERE service = ?", [service], |r| r.get(0))?;
            for e in &configs {
                let token = roll_auth::credentials::new_secret("rlr_");
                c.execute(
                    "UPDATE runtime_config SET sealed = ?, hash = ?, previous = NULL, rotated_at = ? WHERE service = ? AND env = ?",
                    params![self.sealer.seal(&format!("config:{service}:{e}"), &token), crate::public::token_hash(&token), now, service, e],
                )?;
            }
            let traces: Vec<String> = c.query("SELECT env FROM trace_ingest WHERE service = ?", [service], |r| r.get(0))?;
            for e in &traces {
                let token = roll_auth::credentials::new_secret("rlr_");
                c.execute("UPDATE trace_ingest SET sealed = ?, hash = ? WHERE service = ? AND env = ?", params![self.sealer.seal(&format!("trace:{service}:{e}"), &token), crate::public::token_hash(&token), service, e])?;
            }
            let made_anew = configs.len() + traces.len() + c.execute("DELETE FROM next_cache_tokens WHERE service = ?", [service])? + c.execute("DELETE FROM oidc_access WHERE service = ?", [service])?;
            if made_anew > 0 {
                both("the tokens in its instances' addresses (runtime config, traces, the Next.js cache, OIDC): new ones with what starts next".to_string());
            }
            // Hostnames it was asking for with tokens its old owner knows.
            c.execute("DELETE FROM domain_claims WHERE service = ?", [service])?;

            // Its custom domains: pending again, and proved only by the new token's TXT record
            // (their CNAMEs still point here from before).
            let domains: Vec<String> = c.query("SELECT hostname FROM domains WHERE service = ? AND kind = 'custom' ORDER BY hostname", [service], |r| r.get(0))?;
            for host in &domains {
                c.execute("UPDATE domains SET status = 'pending', token = ?, error = NULL, verified_at = NULL, created_at = ?, prove_txt = 1 WHERE hostname = ?", params![random(24), now, host])?;
            }

            if let Source::Repo { repo, .. } = &source {
                named.push(format!("its source, the roll code repo {repo} (it deploys with roll up until it's given one)"));
                dropped.push("its source, a roll code repo of its old owner's (it deploys with roll up until it's given one)".to_string());
                source = Source::Upload { function: false };
                c.execute("UPDATE services SET source = ? WHERE id = ?", params![to_json(&source), service])?;
            }

            // Stopped where it lands: every environment paused, and no pause schedule's mark
            // left that would resume one. Its new owner resumes each.
            c.execute("UPDATE environments SET paused = 1 WHERE service = ?", [service])?;
            for e in &own_envs {
                c.execute("DELETE FROM state WHERE key = ?", [format!("sched-paused:{service}/{e}")])?;
            }

            // Its variables as each deployment went live with them, and a view's own values: a
            // rollback would bring back what its old owner removed before offering it. Without
            // them a rollback runs the old image with the variables as they are.
            // Its views (a preview's flows runs) go: theirs are copies of its old project's data.
            let views: Vec<String> = c.query("SELECT deployment FROM env_views WHERE service = ?", [service], |r| r.get(0))?;
            drop_views_in(c, &views, now)?;
            for table in ["deploy_vars", "deploy_overrides"] {
                c.execute(&format!("DELETE FROM {table} WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)"), [service])?;
            }

            // Its open alerts were its old project's, and the ones a silence of theirs held back.
            close_alerts_of(c, service, now)?;
            c.execute("DELETE FROM held_alerts WHERE service = ?", [service])?;
            end_incidents_in(c, from, service, now)?;
            move_in(c, service, from, to, name)?;

            let answer = serde_json::json!({ "id": service, "project": to, "transfer": id, "dropped": dropped, "left_out": left_out, "domains": domains, "paused": own_envs, "source": source });
            c.execute("UPDATE service_transfers SET result = ? WHERE id = ?", params![answer.to_string(), id])?;
            // Both sides' trails, with the move: the old project's, and the service's.
            insert_event(c, now, "audit.service.transferred_out", "", "", None, &serde_json::json!({ "transfer": id, "service": service, "from": from, "to": to, "project": from, "dropped": named, "left_out": named_left, "actor": by }))?;
            insert_event(c, now, "audit.service.transferred", service, "", None, &serde_json::json!({ "transfer": id, "service": service, "from": from, "to": to, "dropped": dropped, "left_out": left_out, "paused": own_envs, "actor": by }))?;
            Ok(Accepted { answer, holders })
        })
    }

    /// An accepted transfer's link keys roll secrets didn't delete from its old project's
    /// folders (`kept`: by environment, key and why, the old side's to read): counted in its
    /// answer, kept for a repeated accept, and named in the old project's trail. The answer.
    pub fn transfer_keys_left(&self, id: &str, service: &str, from: &str, kept: &[(usize, String)]) -> Result<serde_json::Value> {
        let now = self.now()?;
        let links: usize = kept.iter().map(|(n, _)| n).sum();
        self.write(|c| {
            let result: Option<String> = c.query_row("SELECT result FROM service_transfers WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
            let mut answer: serde_json::Value = result.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_else(|| serde_json::json!({ "id": service, "transfer": id }));
            let said = format!("its links' keys in its old project's roll secrets folders ({}: roll secrets didn't delete them as whoever offered it, nor as you; roll apps tries again as them, and whoever may write that project can delete them there)", counted(links, "link"));
            match answer["left_out"].as_array_mut() {
                Some(l) => l.push(said.into()),
                None => answer["left_out"] = serde_json::json!([said]),
            }
            c.execute("UPDATE service_transfers SET result = ? WHERE id = ?", params![answer.to_string(), id])?;
            let named: Vec<&str> = kept.iter().map(|(_, w)| w.as_str()).collect();
            insert_event(c, now, "audit.service.transfer_keys_left", "", "", None, &serde_json::json!({ "transfer": id, "service": service, "project": from, "left_out": named }))?;
            Ok(answer)
        })
    }

    /// An accepted transfer's answer, as its write kept it.
    pub fn transfer_result(&self, id: &str) -> Result<Option<serde_json::Value>> {
        let kept: Option<Option<String>> = self.db.query_row("SELECT result FROM service_transfers WHERE id = ?", [id], |r| r.get(0)).optional()?;
        Ok(kept.flatten().and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// A service's accepted transfers whose after-steps are still to finish.
    pub fn unsettled_transfers(&self, service: &str) -> Result<Vec<Transfer>> {
        let now = self.now()?;
        Ok(self.db.query(&format!("SELECT {TRANSFER_COLS} FROM service_transfers WHERE service = ? AND state = 'accepted' AND settled_at IS NULL"), [service], |r| transfer_row(r, now))?)
    }

    /// What ran before an accepted transfer was stopped and removed.
    pub fn transfer_stopped(&self, id: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("UPDATE service_transfers SET stopped_at = COALESCE(stopped_at, ?) WHERE id = ? AND state = 'accepted'", params![now, id])?;
        Ok(())
    }

    /// Whether `service` went to another owner in the last `within_ms`, or is still being
    /// finished there ([`crate::Apps::open_stream`]).
    pub fn just_transferred(&self, service: &str, within_ms: i64) -> Result<bool> {
        let now = self.now()?;
        Ok(self.db.query_row("SELECT 1 FROM service_transfers WHERE service = ? AND state = 'accepted' AND (settled_at IS NULL OR decided_at > ?) LIMIT 1", params![service, now - within_ms], |_| Ok(())).optional()?.is_some())
    }

    /// The tokens that named an accepted transfer's service by id were revoked.
    pub fn transfer_revoked(&self, id: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("UPDATE service_transfers SET revoked_at = COALESCE(revoked_at, ?) WHERE id = ? AND state = 'accepted'", params![now, id])?;
        Ok(())
    }

    /// An accepted transfer's after-steps are done: whether this call marked it.
    pub fn settle_transfer(&self, id: &str) -> Result<bool> {
        let now = self.now()?;
        Ok(self.execute("UPDATE service_transfers SET settled_at = ? WHERE id = ? AND state = 'accepted' AND settled_at IS NULL", params![now, id])? == 1)
    }

    pub fn delete_service(&self, id: &str) -> Result<()> {
        self.write(|c| {
            // What it used stays its project's (spend limits, the month's bill): deleting a
            // service and making another never brings the month's spend down.
            c.execute(
                "INSERT INTO project_usage (project, hour, cpu_seconds, gb_seconds, requests, egress_bytes, build_seconds, stored_gb_hours) \
                 SELECT s.project, u.hour, SUM(u.cpu_seconds), SUM(u.gb_seconds), SUM(u.requests), SUM(u.egress_bytes), SUM(u.build_seconds), SUM(u.stored_gb_hours) \
                 FROM usage u JOIN services s ON s.id = u.service WHERE u.service = ? GROUP BY s.project, u.hour \
                 ON CONFLICT (project, hour) DO UPDATE SET cpu_seconds = project_usage.cpu_seconds + excluded.cpu_seconds, \
                 gb_seconds = project_usage.gb_seconds + excluded.gb_seconds, requests = project_usage.requests + excluded.requests, \
                 egress_bytes = project_usage.egress_bytes + excluded.egress_bytes, build_seconds = project_usage.build_seconds + excluded.build_seconds, \
                 stored_gb_hours = project_usage.stored_gb_hours + excluded.stored_gb_hours",
                [id],
            )?;
            // Its links' credentials still to be revoked outlive it: whose they were.
            c.execute("UPDATE link_revocations SET project = (SELECT project FROM services WHERE id = ?1) WHERE service = ?1 AND project IS NULL", [id])?;
            c.execute("DELETE FROM deploy_steps WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM deploy_restore_points WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM deploy_closed WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM deploy_overrides WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM deploy_git_tags WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM deploy_git WHERE deployment IN (SELECT id FROM deployments WHERE service = ?)", [id])?;
            c.execute("DELETE FROM state WHERE key LIKE ?", [format!("%:{id}/%")])?;
            // A site's functions service, from either end (review 34, finding 2).
            c.execute("DELETE FROM state WHERE key = ? OR (substr(key, 1, 13) = 'functions_of:' AND value = ?)", [functions_key(id), id.to_string()])?;
            c.execute("DELETE FROM status_days WHERE key LIKE ?", [format!("%:{id}/%")])?;
            for t in ["environments", "deployments", "env_views", "deploy_keys", "fences", "env_access", "registry_auth", "git_auth", "git_github", "github_events", "trace_ingest", "runtime_config", "oidc_access", "variable_makers", "variable_bind_tries", "variable_runtime_only", "visit_tickets", "visit_sessions", "variable_files", "error_groups", "variables", "env_stores", "move_refusals", "link_keys", "links", "domains", "preview_hosts", "runs", "jobs", "metrics", "usage", "form_submissions", "deploy_scans", "env_data", "env_branches", "env_left_out", "udp_ports", "env_unscheduled", "sandboxes", "env_peering", "volume_hours", "env_deploy_tags", "alert_silences", "held_alerts", "csp_reports", "csp_directives", "release_waits", "data_rollbacks", "saved_queries", "saved_query_versions", "query_links", "query_results", "query_history"] {
                c.execute(&format!("DELETE FROM {t} WHERE service = ?"), [id])?;
            }
            match c.execute("DELETE FROM services WHERE id = ?", [id])? {
                0 => Err(Error::NotFound(format!("no service {id}"))),
                _ => Ok(()),
            }
        })
    }

    // ── environments ──

    /// Whether another service of `project` (not `except`) has an environment named `env`.
    pub fn env_in_use(&self, project: &str, env: &str, except: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM environments e JOIN services s ON s.id = e.service WHERE s.project = ? AND e.name = ? AND e.service <> ? LIMIT 1", [project, env, except], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn environments(&self, service: &str) -> Result<Vec<EnvRow>> {
        Ok(self.db.query(&format!("SELECT {ENV_COLS} FROM environments WHERE service = ? ORDER BY created_at, name"), [service], env_row)?)
    }

    /// An environment's TCP port: the one it has, else the next free in `range` after the last
    /// one given (a cursor that goes round, so a port just freed isn't handed to the next
    /// environment, another tenant's, while old clients still dial it). None: all taken.
    pub fn assign_tcp_port(&self, service: &str, env: &str, range: (u16, u16)) -> Result<Option<u16>> {
        self.write(|c| {
            let had: Option<i64> = c.query_row("SELECT tcp_port FROM environments WHERE service = ? AND name = ?", [service, env], |r| r.get(0)).optional()?.flatten();
            if let Some(p) = had {
                return Ok(Some(p as u16));
            }
            let used: std::collections::HashSet<i64> = c.query("SELECT tcp_port FROM environments WHERE tcp_port IS NOT NULL", (), |r| r.get(0))?.into_iter().collect();
            let last: Option<i64> = c.query_row("SELECT value FROM state WHERE key = 'apps.tcp.last'", (), |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok());
            let (lo, hi) = (range.0 as i64, range.1 as i64);
            let start = last.filter(|l| (lo..=hi).contains(l)).map_or(lo, |l| l + 1);
            let span = hi - lo + 1;
            let Some(p) = (0..span).map(|i| lo + (start - lo + i).rem_euclid(span)).find(|p| !used.contains(p)) else { return Ok(None) };
            c.execute("UPDATE environments SET tcp_port = ? WHERE service = ? AND name = ?", params![p, service, env])?;
            c.execute("INSERT INTO state (key, value) VALUES ('apps.tcp.last', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [p.to_string()])?;
            Ok(Some(p as u16))
        })
    }

    /// A UDP service's port here (`run.udp`), from the node's UDP range: the one it has, or the
    /// next free one after the last given (one write). None: the range is full.
    pub fn assign_udp_port(&self, service: &str, env: &str, range: (u16, u16)) -> Result<Option<u16>> {
        self.write(|c| {
            let had: Option<i64> = c.query_row("SELECT port FROM udp_ports WHERE service = ? AND env = ?", [service, env], |r| r.get(0)).optional()?;
            if let Some(p) = had {
                return Ok(Some(p as u16));
            }
            let used: std::collections::HashSet<i64> = c.query("SELECT port FROM udp_ports", (), |r| r.get(0))?.into_iter().collect();
            let last: Option<i64> = c.query_row("SELECT value FROM state WHERE key = 'apps.udp.last'", (), |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok());
            let (lo, hi) = (range.0 as i64, range.1 as i64);
            let start = last.filter(|l| (lo..=hi).contains(l)).map_or(lo, |l| l + 1);
            let span = hi - lo + 1;
            let Some(p) = (0..span).map(|i| lo + (start - lo + i).rem_euclid(span)).find(|p| !used.contains(p)) else { return Ok(None) };
            c.execute("INSERT INTO udp_ports (service, env, port) VALUES (?, ?, ?)", params![service, env, p])?;
            c.execute("INSERT INTO state (key, value) VALUES ('apps.udp.last', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [p.to_string()])?;
            Ok(Some(p as u16))
        })
    }

    pub fn udp_port(&self, service: &str, env: &str) -> Result<Option<u16>> {
        Ok(self.db.query_row("SELECT port FROM udp_ports WHERE service = ? AND env = ?", [service, env], |r| r.get::<_, i64>(0)).optional()?.map(|p| p as u16))
    }

    pub fn all_environments(&self) -> Result<Vec<EnvRow>> {
        Ok(self.db.query(&format!("SELECT {ENV_COLS} FROM environments ORDER BY created_at"), (), env_row)?)
    }

    /// `env` of `service`, or `None` when the store says there's none. Any other error is one:
    /// never read as "not there" (a dropped connection would make a live environment look new).
    pub fn environment_if(&self, service: &str, env: &str) -> Result<Option<EnvRow>> {
        match self.environment(service, env) {
            Ok(r) => Ok(Some(r)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn environment(&self, service: &str, env: &str) -> Result<EnvRow> {
        self.db
            .query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE service = ? AND name = ?"), [service, env], env_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("service {service} has no environment {env}")))
    }

    /// The environment a generated hostname names (a deleted service's name nothing).
    pub fn environment_by_slug(&self, slug: &str) -> Result<Option<EnvRow>> {
        Ok(self.db.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE slug = ? AND {NOT_DELETED}"), [slug], env_row).optional()?)
    }

    pub fn environment_by_port(&self, port: u16) -> Result<Option<EnvRow>> {
        Ok(self.db.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE port = ? AND {NOT_DELETED}"), [port as i64], env_row).optional()?)
    }

    /// Make the environment if it's missing (with a slug from `slugs`, the first one free, and
    /// a port from `ports`, the first free one, when given), else change its branch and
    /// ephemerality. Returns the row.
    pub fn put_environment(&self, service: &str, env: &str, branch: Option<Option<&str>>, ephemeral: Option<bool>, slugs: &[String], ports: Option<(u16, u16)>) -> Result<EnvRow> {
        self.put_environment_capped(service, env, branch, ephemeral, slugs, ports, None)
    }

    /// The template previews open in `project`: ephemeral environments of its template services.
    pub fn template_previews_open(&self, project: &str) -> Result<usize> {
        Ok(self.db.query_row(TEMPLATE_PREVIEWS_OPEN, [project], |r| r.get::<_, i64>(0))? as usize)
    }

    /// The template previews open in every project.
    pub fn template_previews_open_all(&self) -> Result<usize> {
        Ok(self.db.query_row(TEMPLATE_PREVIEWS_OPEN_ALL, (), |r| r.get::<_, i64>(0))? as usize)
    }

    /// A template preview left out at the node's cap ([`crate::template_previews::LEFT_OUT`])
    /// taken back in when both caps have room for it now, counted in the write that takes its mark
    /// off (as [`Store::put_environment_capped`] counts one it makes). Whether it was.
    pub fn take_left_out_if_room(&self, service: &str, env: &str, cap: &PreviewCap) -> Result<bool> {
        let k = format!("{}{service}/{env}", crate::template_previews::LEFT_OUT);
        self.write(|c| {
            if cap.cap == 0 || c.query_row("SELECT 1 FROM state WHERE key = ?", [k.as_str()], |_| Ok(())).optional()?.is_none() {
                return Ok(false);
            }
            // It isn't counted while it's left out: room is one place more than what's open.
            let open = c.query_row(TEMPLATE_PREVIEWS_OPEN, [cap.project.as_str()], |r| r.get::<_, i64>(0))? as usize;
            let all = c.query_row(TEMPLATE_PREVIEWS_OPEN_ALL, (), |r| r.get::<_, i64>(0))? as usize;
            if open >= cap.cap || all >= cap.node {
                return Ok(false);
            }
            c.execute("DELETE FROM state WHERE key = ?", [k.as_str()])?;
            Ok(true)
        })
    }

    /// What a data reset does with template preview `env` of `service` ([`crate::Apps::reset_plan`]),
    /// read and decided in one write: None, it has no ephemeral one of that name; `Some(true)`, the
    /// one a reset made ([`crate::template_previews::RESET_MADE`]) that nothing used since (no
    /// deployment of the project's other services in `env` was made after it: only one made since
    /// has its new passwords), kept; `Some(false)`, deleted, so its reset's mark goes now.
    pub fn reset_plan_one(&self, service: &str, env: &str) -> Result<Option<bool>> {
        let k = format!("{}{service}/{env}", crate::template_previews::RESET_MADE);
        self.write(|c| {
            let Some(row) = c.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE service = ? AND name = ?"), [service, env], env_row).optional()?.filter(|r| r.ephemeral) else { return Ok(None) };
            let made = c.query_row("SELECT value FROM state WHERE key = ?", [k.as_str()], |r| r.get::<_, String>(0)).optional()?;
            if made == Some(row.created_at.to_string()) {
                let project: String = c.query_row("SELECT project FROM services WHERE id = ?", [service], |r| r.get(0))?;
                let used = c
                    .query_row("SELECT 1 FROM deployments d JOIN services s ON s.id = d.service WHERE s.project = ? AND s.template IS NULL AND d.env = ? AND d.created_at >= ? LIMIT 1", params![project, env, row.created_at], |r| r.get::<_, i64>(0))
                    .optional()?
                    .is_some();
                if !used {
                    return Ok(Some(true));
                }
            }
            c.execute("DELETE FROM state WHERE key = ?", [k.as_str()])?;
            Ok(Some(false))
        })
    }

    /// Whether `env` of `service` has variable `name` in roll apps' rows (moved to roll secrets
    /// or not), or keeps its variables in roll secrets ([`EnvStore`]).
    pub fn holds_variable(&self, service: &str, env: &str, name: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM variables WHERE service = ? AND env = ? AND name = ?", [service, env, name], |_| Ok(())).optional()?.is_some() || self.env_store(service, env)?.is_some())
    }

    /// [`Store::put_environment`]; with `cap`, a new one is a template preview: counted against
    /// the project's cap (refused past it) and the node's (every project's: made left out past it,
    /// [`crate::template_previews::LEFT_OUT`]) in the same write, and marked made for the previews
    /// that link it when `cap.mark` ([`crate::template_previews::MADE`], its `created_at`).
    #[allow(clippy::too_many_arguments)]
    pub fn put_environment_capped(&self, service: &str, env: &str, branch: Option<Option<&str>>, ephemeral: Option<bool>, slugs: &[String], ports: Option<(u16, u16)>, cap: Option<&PreviewCap>) -> Result<EnvRow> {
        let now = self.now()?;
        self.write(|c| {
            let existing = c.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE service = ? AND name = ?"), [service, env], env_row).optional()?;
            if existing.is_none()
                && let Some(cap) = cap
            {
                if cap.cap > 0 {
                    let open = c.query_row(TEMPLATE_PREVIEWS_OPEN, [cap.project.as_str()], |r| r.get::<_, i64>(0))? as usize;
                    if open >= cap.cap {
                        return Err(crate::template_previews::template_cap_refusal(open, cap.cap));
                    }
                    let all = c.query_row(TEMPLATE_PREVIEWS_OPEN_ALL, (), |r| r.get::<_, i64>(0))? as usize;
                    if all >= cap.node {
                        c.execute("INSERT INTO state (key, value) VALUES (?, '') ON CONFLICT (key) DO NOTHING", [format!("{}{service}/{env}", crate::template_previews::LEFT_OUT)])?;
                    }
                }
                if cap.mark {
                    c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [format!("{}{service}/{env}", crate::template_previews::MADE), now.to_string()])?;
                }
            }
            if existing.is_some() {
                if let Some(b) = branch {
                    c.execute("UPDATE environments SET branch = ? WHERE service = ? AND name = ?", params![b, service, env])?;
                }
                if let Some(e) = ephemeral {
                    c.execute("UPDATE environments SET ephemeral = ? WHERE service = ? AND name = ?", params![e as i64, service, env])?;
                }
            } else {
                let mut slug = None;
                for s in slugs {
                    let used = c.query_row("SELECT 1 FROM environments WHERE slug = ?", [s], |_| Ok(())).optional()?.is_some()
                        || c.query_row("SELECT 1 FROM domains WHERE hostname = ?", [s], |_| Ok(())).optional()?.is_some();
                    if !used {
                        slug = Some(s.clone());
                        break;
                    }
                }
                let slug = slug.ok_or_else(|| Error::Conflict("no free hostname for this environment".into()))?;
                let port = match ports {
                    Some((lo, hi)) => {
                        let used: Vec<i64> = c.query("SELECT port FROM environments WHERE port IS NOT NULL", (), |r| r.get(0))?;
                        (lo..=hi).find(|p| !used.contains(&(*p as i64))).map(|p| p as i64)
                    }
                    None => None,
                };
                c.execute(
                    &format!("INSERT INTO environments ({ENV_COLS}) VALUES (?, ?, ?, ?, NULL, ?, ?, ?, 0, '{{}}', NULL, 0, NULL, 0, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, 0, NULL, NULL, 0, NULL, 1, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL, NULL, NULL, 0)"),
                    params![service, env, branch.flatten(), ephemeral.unwrap_or(false) as i64, slug, port, now],
                )?;
            }
            Ok(c.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE service = ? AND name = ?"), [service, env], env_row)?)
        })
    }

    /// Remove an environment: its variables, domains and runs go; its deployments stay in
    /// history as `removed`.
    pub fn delete_environment(&self, service: &str, env: &str) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            let n = c.execute("DELETE FROM environments WHERE service = ? AND name = ?", [service, env])?;
            if n == 0 {
                return Err(Error::NotFound(format!("service {service} has no environment {env}")));
            }
            for t in ["variables", "env_stores", "move_refusals", "link_keys", "variable_files", "error_groups", "domains", "preview_hosts", "runs", "jobs", "metrics", "deploy_keys", "env_access", "trace_ingest", "runtime_config", "oidc_access", "variable_makers", "variable_bind_tries", "variable_runtime_only", "visit_tickets", "visit_sessions", "form_submissions", "env_data", "env_left_out", "udp_ports", "env_unscheduled", "sandboxes", "env_peering", "env_deploy_tags", "alert_silences", "held_alerts", "csp_reports", "csp_directives", "saved_queries", "saved_query_versions", "query_links", "query_results", "query_history"] {
                c.execute(&format!("DELETE FROM {t} WHERE service = ? AND env = ?"), [service, env])?;
            }
            // Its schedules', challenge's and base images' state goes with it.
            for k in [format!("%:{service}/{env}"), format!("%:{service}/{env}/%"), format!("%:{service}/{env}:%")] {
                c.execute("DELETE FROM state WHERE key LIKE ?", [k])?;
            }
            // Its views, their values with them.
            let views: Vec<String> = c.query("SELECT deployment FROM env_views WHERE service = ? AND env = ?", [service, env], |r| r.get(0))?;
            drop_views_in(c, &views, now)?;
            c.execute(
                "UPDATE deployments SET status = 'removed', finished_at = COALESCE(finished_at, ?) WHERE service = ? AND env = ?",
                params![now, service, env],
            )?;
            Ok(())
        })
    }

    /// The service is its owner's of `epoch` from here: what an earlier one still sends
    /// ([`Store::switch_active`]) is refused, and what it had written is there to read. False:
    /// a later owner has it already.
    pub fn raise_fence(&self, service: &str, epoch: i64) -> Result<bool> {
        self.write(|c| {
            // (Deleted meanwhile: there is nothing to refuse, and nobody would remove the row.)
            match c.query_row("SELECT 1 FROM services WHERE id = ?", [service], |_| Ok(())).optional()? {
                Some(()) => fence(c, service, epoch),
                None => Ok(true),
            }
        })
    }

    /// Point the environment at `to`, if it still points at `from` (a compare-and-swap, so two
    /// nodes can't both switch it): `to` becomes active and `from` inactive. False if it moved.
    /// Move an environment's active deployment from `from` to `to` (a compare-and-swap). With
    /// `epoch` (the service's lease epoch on the node switching), it's fenced too: a node whose
    /// lease is older than one that has already switched this service can't switch it.
    pub fn switch_active(&self, w: &Switch<'_>) -> Result<bool> {
        let Switch { service, env, from, to, ready_ms, epoch, vars_hash, snapshot, seed } = *w;
        let now = self.now()?;
        self.write(|c| {
            if let Some(ep) = epoch
                && !fence(c, service, ep)?
            {
                return Ok(false);
            }
            let current: Option<Option<String>> =
                c.query_row("SELECT active FROM environments WHERE service = ? AND name = ?", [service, env], |r| r.get(0)).optional()?;
            let Some(current) = current else { return Ok(false) };
            if current.as_deref() != from {
                return Ok(false);
            }
            c.execute("UPDATE environments SET active = ? WHERE service = ? AND name = ?", params![to, service, env])?;
            if let Some(f) = from.filter(|f| *f != to) {
                // When it stopped being live: what pruning's day of grace counts from.
                c.execute("UPDATE deployments SET status = 'inactive', retired_at = ? WHERE id = ? AND status = 'active'", params![now, f])?;
            }
            c.execute(
                "UPDATE deployments SET status = 'active', finished_at = COALESCE(finished_at, ?), ready_ms = COALESCE(?, ready_ms), error = NULL WHERE id = ?",
                params![now, ready_ms, to],
            )?;
            // Its "live" step with it: a reader never sees it active without the step.
            c.execute("INSERT INTO deploy_steps (deployment, step, at) VALUES (?, 'live', ?) ON CONFLICT (deployment, step) DO NOTHING", params![to, now])?;
            // In the same transaction: nobody sees the new deployment active without its hash
            // (it would read as "needs a deploy").
            if let Some(h) = vars_hash {
                c.execute("UPDATE deployments SET vars_hash = ? WHERE id = ?", params![h, to])?;
            }
            // Its variables too: a change made the moment after can't land in its snapshot.
            if let Some(sealed) = snapshot {
                c.execute("INSERT INTO deploy_vars (deployment, sealed) VALUES (?, ?) ON CONFLICT (deployment) DO UPDATE SET sealed = excluded.sealed", params![to, sealed])?;
            }
            // A preview's first deployment live: its seed is due, once (a record already there,
            // from an earlier first, stays as it is).
            if let Some(key) = seed.filter(|_| from.is_none()) {
                c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING", params![key, r#"{"status":"due"}"#])?;
            }
            let revision: Option<String> = c.query_row("SELECT revision FROM deployments WHERE id = ?", [to], |r| r.get(0)).optional()?.flatten();
            insert_event(c, now, "deploy.active", service, env, Some(to), &serde_json::json!({ "revision": revision, "replaced": from }))?;
            Ok(true)
        })
    }

    /// A deploy failed: its status, and the event, in one transaction.
    /// `detail`: what the app or the build printed, the owner's to read (never in the event).
    pub fn fail_deployment(&self, id: &str, error: &str, detail: Option<&str>) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            let n = c.execute(
                "UPDATE deployments SET status = 'failed', error = ?, error_detail = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ? AND status IN ('queued', 'building', 'deploying')",
                params![error, detail, now, id],
            )?;
            if n == 0 {
                return Ok(false);
            }
            let (service, env, revision): (String, String, Option<String>) = c.query_row("SELECT service, env, revision FROM deployments WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            insert_event(c, now, "deploy.failed", &service, &env, Some(id), &serde_json::json!({ "revision": revision, "error": error }))?;
            Ok(true)
        })
    }

    // ── releases across services (`run.release_after`) ──

    /// A follower's deploy waits for its leader's release: `deploying` → `ready` with its wait,
    /// in one transaction. False when it wasn't deploying (canceled meanwhile).
    pub fn wait_for_release(&self, id: &str, service: &str, env: &str, r: &Release) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            if c.execute("UPDATE deployments SET status = 'ready' WHERE id = ? AND status = 'deploying'", [id])? == 0 {
                return Ok(false);
            }
            c.execute(
                "INSERT INTO release_waits (deployment, service, env, leader, leader_service, leader_name, state, until_ms, created_at) VALUES (?, ?, ?, ?, ?, ?, 'waiting', ?, ?) \
                 ON CONFLICT (deployment) DO UPDATE SET leader = excluded.leader, leader_service = excluded.leader_service, leader_name = excluded.leader_name, state = 'waiting', until_ms = excluded.until_ms",
                params![id, service, env, r.leader, r.leader_service, r.leader_name, r.until, now],
            )?;
            Ok(true)
        })
    }

    /// A deployment's wait for its leader, if it had one.
    pub fn release_wait(&self, id: &str) -> Result<Option<Release>> {
        Ok(self.db.query_row(&format!("SELECT {RELEASE_COLS} FROM release_waits WHERE deployment = ?"), [id], release_row).optional()?.map(|(_, r)| r))
    }

    /// Every wait of a service's deployments (newest first, at most `limit`), for its lists.
    pub fn release_waits(&self, service: &str, limit: usize) -> Result<Vec<(String, Release)>> {
        Ok(self.db.query(&format!("SELECT {RELEASE_COLS} FROM release_waits WHERE service = ? ORDER BY created_at DESC LIMIT {limit}"), [service], release_row)?)
    }

    /// The deploys still waiting at `ready` for their leaders, in `env` or every environment.
    pub fn waiting_releases(&self, service: &str, env: Option<&str>) -> Result<Vec<(String, Release)>> {
        let sql = format!("SELECT {RELEASE_COLS} FROM release_waits WHERE service = ? AND state = 'waiting' AND deployment IN (SELECT id FROM deployments WHERE status = 'ready')");
        Ok(match env {
            Some(e) => self.db.query(&format!("{sql} AND env = ? ORDER BY created_at"), [service, e], release_row)?,
            None => self.db.query(&format!("{sql} ORDER BY created_at"), [service], release_row)?,
        })
    }

    /// Where a leader's deployment is for its followers: live (it, or a rollback to it, went
    /// live), still on its way, or ended without going live.
    pub fn leader_state(&self, leader: &str) -> Result<LeaderState> {
        let status: Option<String> = self.db.query_row("SELECT status FROM deployments WHERE id = ?", [leader], |r| r.get(0)).optional()?;
        let Some(status) = status.as_deref().and_then(DeployStatus::parse) else { return Ok(LeaderState::Ended(DeployStatus::Removed)) };
        if matches!(status, DeployStatus::Active | DeployStatus::Inactive) {
            return Ok(LeaderState::Live);
        }
        // Held at ready (approvals, a person's hold) and put live by a rollback to it.
        let put_live = self.db.query_row("SELECT 1 FROM deployments WHERE rollback_of = ? AND status IN ('active', 'inactive')", [leader], |_| Ok(())).optional()?.is_some();
        Ok(match status {
            _ if put_live => LeaderState::Live,
            s if s.pending() || s == DeployStatus::Ready => LeaderState::Pending,
            s => LeaderState::Ended(s),
        })
    }

    /// The leader went live: the waiting follower is queued again (its build kept). False when it
    /// no longer waited at `ready` (its wait ends).
    pub fn release(&self, id: &str) -> Result<bool> {
        self.write(|c| {
            if c.execute("UPDATE deployments SET status = 'queued' WHERE id = ? AND status = 'ready'", [id])? == 0 {
                c.execute("UPDATE release_waits SET state = 'ended' WHERE deployment = ? AND state = 'waiting'", [id])?;
                return Ok(false);
            }
            c.execute("UPDATE release_waits SET state = 'released' WHERE deployment = ? AND state = 'waiting'", [id])?;
            Ok(true)
        })
    }

    /// The leader never went live: the waiting follower fails as `held_by_release`, with its
    /// `deploy.failed` event naming the leader's deployment, in one transaction.
    pub fn hold_release(&self, id: &str, error: &str) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            let waiting = c.query_row("SELECT leader FROM release_waits WHERE deployment = ? AND state = 'waiting'", [id], |r| r.get::<_, String>(0)).optional()?;
            let Some(leader) = waiting else { return Ok(false) };
            if c.execute("UPDATE deployments SET status = 'failed', error = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ? AND status = 'ready'", params![error, now, id])? == 0 {
                c.execute("UPDATE release_waits SET state = 'ended' WHERE deployment = ?", [id])?;
                return Ok(false);
            }
            c.execute("UPDATE release_waits SET state = 'held_by_release' WHERE deployment = ?", [id])?;
            let (service, env, revision): (String, String, Option<String>) = c.query_row("SELECT service, env, revision FROM deployments WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            insert_event(c, now, "deploy.failed", &service, &env, Some(id), &serde_json::json!({ "revision": revision, "error": error, "reason": "held_by_release", "leader": leader }))?;
            Ok(true)
        })
    }

    /// A waiting follower canceled, or passed over by something newer that went live: `to`
    /// (`canceled`, `superseded`) and its wait ended. False when it no longer waited.
    pub fn end_release_wait(&self, id: &str, to: DeployStatus, error: &str) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            if c.query_row("SELECT 1 FROM release_waits WHERE deployment = ? AND state = 'waiting'", [id], |_| Ok(())).optional()?.is_none() {
                return Ok(false);
            }
            c.execute("UPDATE release_waits SET state = 'ended' WHERE deployment = ?", [id])?;
            Ok(c.execute("UPDATE deployments SET status = ?, error = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ? AND status = 'ready'", params![to.as_str(), error, now, id])? > 0)
        })
    }

    // ── notifications ──

    #[allow(clippy::too_many_arguments)]
    pub fn add_target(&self, id: &str, project: &str, kind: &str, host: &str, url: &str, secret: Option<&str>, events: &[String], filters: &TargetFilters, to: Option<EmailTo>) -> Result<NotifyTarget> {
        let id = id.to_string();
        let now = self.now()?;
        let url_sealed = self.sealer.seal(&format!("notify:{id}:url"), url);
        let secret_sealed = secret.map(|s| self.sealer.seal(&format!("notify:{id}:secret"), s));
        self.execute(
            "INSERT INTO notify_targets (id, project, kind, host, url_sealed, secret_sealed, events, created_at, environments, services, previews, escalate, email_to, defaults_seen) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![id, project, kind, host, url_sealed, secret_sealed, serde_json::to_string(events).expect("JSON"), now, to_json(&filters.environments), to_json(&filters.services), filters.previews, filters.escalate.as_ref().map(to_json), to.map(EmailTo::as_str), crate::notify::DEFAULTS_ADDED.len() as i64],
        )?;
        Ok(NotifyTarget {
            id,
            project: project.into(),
            kind: kind.into(),
            host: host.into(),
            events: events.to_vec(),
            environments: filters.environments.clone(),
            services: filters.services.clone(),
            previews: filters.previews,
            escalate: filters.escalate.clone(),
            to,
            created_at: now,
        })
    }

    /// Its events and filters, and an email target's `to` (and the `host` saying it) when given
    /// (`None`: as it was).
    pub fn update_target(&self, project: &str, id: &str, events: &[String], filters: &TargetFilters, to: Option<EmailTo>) -> Result<NotifyTarget> {
        let n = self.execute(
            "UPDATE notify_targets SET events = ?, environments = ?, services = ?, previews = ?, escalate = ?, email_to = COALESCE(?, email_to), host = COALESCE(?, host), defaults_seen = ? WHERE id = ? AND project = ?",
            params![serde_json::to_string(events).expect("JSON"), to_json(&filters.environments), to_json(&filters.services), filters.previews, filters.escalate.as_ref().map(to_json), to.map(EmailTo::as_str), to.map(EmailTo::describe), crate::notify::DEFAULTS_ADDED.len() as i64, id, project],
        )?;
        if n == 0 {
            return Err(Error::NotFound(format!("no notification target {id}")));
        }
        self.targets(project)?.into_iter().find(|t| t.id == id).ok_or_else(|| Error::NotFound(format!("no notification target {id}")))
    }

    /// The card of `event` at `target`: made (unposted) the first time, the same one after.
    #[allow(clippy::too_many_arguments)]
    pub fn chat_card_for(&self, target: &str, event: i64, kind: &str, service: &str, env: &str, deployment: Option<&str>, share: Option<i64>, title: &str, detail: &str) -> Result<ChatCardRow> {
        let (id, now) = (new_id("crd"), self.now()?);
        self.execute(
            "INSERT INTO chat_cards (id, target, event, kind, service, env, deployment, share, title, detail, message, state, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '', 'open', ?) ON CONFLICT (target, event) DO NOTHING",
            params![id, target, event, kind, service, env, deployment, share, title, detail, now],
        )?;
        // Cards are kept two weeks: what one could still answer has long gone live or been replaced.
        self.execute("DELETE FROM chat_cards WHERE created_at < ?", [now - CHAT_CARD_KEPT_MS])?;
        self.db.query(&format!("SELECT {CHAT_CARD_COLS} FROM chat_cards WHERE target = ? AND event = ?"), params![target, event], chat_card_row)?.pop().ok_or_else(|| Error::Internal("the card wasn't kept".into()))
    }

    pub fn chat_card(&self, id: &str) -> Result<Option<ChatCardRow>> {
        Ok(self.db.query(&format!("SELECT {CHAT_CARD_COLS} FROM chat_cards WHERE id = ?"), [id], chat_card_row)?.pop())
    }

    /// A card's posted message.
    pub fn set_chat_card_message(&self, id: &str, message: &str) -> Result<()> {
        self.execute("UPDATE chat_cards SET message = ? WHERE id = ?", params![message, id])?;
        Ok(())
    }

    /// One press takes a card (one statement: of two presses at once, one gets it): an open one,
    /// or one whose press never said how it ended in `hold_ms`. The claim, for
    /// [`Store::release_chat_card`]; `None`: answered already, or another press holds it.
    pub fn claim_chat_card(&self, id: &str, hold_ms: i64) -> Result<Option<String>> {
        let (claim, now) = (new_id("clm"), self.now()?);
        // (Its own claim matches too: the statement run again takes nothing from itself.)
        let taken = self.execute(
            "UPDATE chat_cards SET state = 'answering', claim = ?, claimed_at = ? WHERE id = ? AND (state = 'open' OR (state = 'answering' AND (claimed_at < ? OR claim = ?)))",
            params![claim, now, id, now - hold_ms, claim],
        )?;
        Ok((taken > 0).then_some(claim))
    }

    /// The press that holds `claim` ended: the card is answered (`done`), or takes presses again.
    /// Only its own claim: a press that outlived it changes nothing of the next one's.
    pub fn release_chat_card(&self, id: &str, claim: &str, done: bool) -> Result<()> {
        self.execute("UPDATE chat_cards SET state = ?, claim = NULL, claimed_at = NULL WHERE id = ? AND state = 'answering' AND claim = ?", params![if done { "done" } else { "open" }, id, claim])?;
        Ok(())
    }

    pub fn targets(&self, project: &str) -> Result<Vec<NotifyTarget>> {
        Ok(self.db.query(&format!("SELECT {TARGET_COLS} FROM notify_targets WHERE project = ? ORDER BY created_at"), [project], target_row)?)
    }

    /// A target with its URL and signing secret opened, to deliver to.
    pub fn target_secrets(&self, id: &str) -> Result<Option<(NotifyTarget, String, Option<String>)>> {
        let row: Option<(NotifyTarget, String, Option<String>)> = self
            .db
            .query_row(&format!("SELECT {TARGET_COLS}, url_sealed, secret_sealed FROM notify_targets WHERE id = ?"), [id], |r| Ok((target_row(r)?, r.get(11)?, r.get(12)?)))
            .optional()?;
        row.map(|(t, u, s)| {
            let url = self.sealer.open(&format!("notify:{}:url", t.id), &u)?;
            let secret = s.map(|s| self.sealer.open(&format!("notify:{}:secret", t.id), &s)).transpose()?;
            Ok((t, url, secret))
        })
        .transpose()
    }

    pub fn delete_target(&self, project: &str, id: &str) -> Result<()> {
        self.write(|c| {
            if c.execute("DELETE FROM notify_targets WHERE id = ? AND project = ?", [id, project])? == 0 {
                return Err(Error::NotFound(format!("no notification target {id}")));
            }
            c.execute("DELETE FROM notify_deliveries WHERE target = ?", [id])?;
            c.execute("DELETE FROM chat_cards WHERE target = ?", [id])?;
            c.execute("DELETE FROM alert_escalations WHERE target = ? AND state = 'waiting'", [id])?;
            // Who escalated to it escalates nowhere now (an edit can't name a gone target).
            let escalating: Vec<(String, String)> = c.query("SELECT id, escalate FROM notify_targets WHERE project = ? AND escalate IS NOT NULL", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (other, e) in escalating {
                if serde_json::from_str::<Escalation>(&e).is_ok_and(|e| e.to == id) {
                    c.execute("UPDATE notify_targets SET escalate = NULL WHERE id = ?", [other])?;
                }
            }
            Ok(())
        })
    }

    /// Queue `deliveries` (target, event seq, event kind) and move the notifier's cursor to
    /// `cursor`, in one transaction: an event is queued once, and never skipped.
    /// Queue events' deliveries and move the notifier's cursor from `from` to `to`, in one
    /// transaction, only if the cursor is still at `from` (another node that held the notifier
    /// may have moved it): false when it wasn't. A (target, event) is queued once whatever runs.
    /// `held`: the alerts a silence held back in the same page (event seq, service, env), kept
    /// for [`crate::Apps`]'s release when it ends.
    /// `alerts`: the page's alerts opened and closed, in order, kept with the cursor too.
    pub fn queue_deliveries(&self, deliveries: &[(String, i64, String)], held: &[(i64, String, String)], alerts: &[AlertChange], from: i64, to: i64) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            let at: Option<String> = c.query_row("SELECT value FROM state WHERE key = 'notify'", (), |r| r.get(0)).optional()?;
            if at.and_then(|v| v.parse::<i64>().ok()) != Some(from) {
                return Ok(false);
            }
            for (seq, svc, env) in held {
                c.execute("INSERT INTO held_alerts (seq, service, env) VALUES (?, ?, ?) ON CONFLICT (seq) DO NOTHING", params![seq, svc, env])?;
            }
            for a in alerts {
                match a {
                    AlertChange::Open { project, key, seq, kind, service, env, about, at } => {
                        // A repeat while it's open is the same incident.
                        let open: Option<String> = c.query_row("SELECT id FROM apps_alerts WHERE alert_key = ? AND closed_at IS NULL", [key], |r| r.get(0)).optional()?;
                        if open.is_none() {
                            c.execute(
                                "INSERT INTO apps_alerts (id, project, alert_key, seq, kind, service, env, about, opened_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING",
                                params![alert_id(key, *seq), project, key, seq, kind, service, env, about, at],
                            )?;
                        }
                    }
                    AlertChange::Close { key, seq, kind, at } => {
                        let open: Option<String> = c.query_row("SELECT id FROM apps_alerts WHERE alert_key = ? AND closed_at IS NULL", [key], |r| r.get(0)).optional()?;
                        let Some(id) = open else { continue };
                        c.execute("UPDATE apps_alerts SET closed_at = ? WHERE id = ?", params![at, id])?;
                        c.execute("UPDATE alert_escalations SET state = 'dropped' WHERE alert = ? AND state = 'waiting'", [&id])?;
                        // Whoever it was escalated to hears it close (an on-call incident closes).
                        let to: Vec<String> = c.query("SELECT to_target FROM alert_escalations WHERE alert = ? AND state = 'sent'", [&id], |r| r.get(0))?;
                        for t in to {
                            c.execute(
                                "INSERT INTO notify_deliveries (id, target, event, kind, status, attempts, next_at, code, error, at) VALUES (?, ?, ?, ?, 'pending', 0, ?, NULL, NULL, ?) ON CONFLICT (target, event, escalated) DO NOTHING",
                                params![new_id("dlv"), t, seq, kind, now, now],
                            )?;
                        }
                    }
                }
            }
            for (target, event, kind) in deliveries {
                queue_delivery(c, now, target, *event, kind)?;
            }
            c.execute("UPDATE state SET value = ? WHERE key = 'notify'", [to.to_string()])?;
            Ok(true)
        })
    }

    /// The alerts silences held back that are due a look at `now`, oldest first, at most
    /// `limit`: (event seq, service, env).
    pub fn held_alerts(&self, now: i64, limit: usize) -> Result<Vec<(i64, String, String)>> {
        Ok(self.db.query("SELECT seq, service, env FROM held_alerts WHERE after_ms <= ? ORDER BY seq LIMIT ?", params![now, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    /// A held alert still quiet, looked at again from `after_ms` on.
    pub fn defer_held(&self, seq: i64, after_ms: i64) -> Result<()> {
        self.execute("UPDATE held_alerts SET after_ms = ? WHERE seq = ?", params![after_ms, seq])?;
        Ok(())
    }

    /// One environment's events after `after`, in order, at most `limit`.
    pub fn env_events(&self, service: &str, env: &str, after: i64, limit: usize) -> Result<Vec<Event>> {
        Ok(self.db.query(
            "SELECT seq, at, kind, service, env, deployment, data FROM events WHERE service = ? AND env = ? AND seq > ? ORDER BY seq LIMIT ?",
            params![service, env, after, limit.clamp(1, 1000) as i64],
            |r| {
                let data: String = r.get(6)?;
                Ok(Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, environment: r.get(4)?, deployment: r.get(5)?, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
            },
        )?)
    }

    /// A held alert let go: its deliveries (if any are due) queued and it forgotten, in one write.
    pub fn release_held(&self, seq: i64, deliveries: &[(String, i64, String)]) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            for (target, event, kind) in deliveries {
                queue_delivery(c, now, target, *event, kind)?;
            }
            c.execute("DELETE FROM held_alerts WHERE seq = ?", [seq])?;
            Ok(())
        })
    }

    // ── alerts ──

    /// A project's alerts in `state`, newest first by the event that opened them, at most
    /// `limit`: those opened before the event `before` (the last one's `seq`: the next page).
    pub fn alerts(&self, project: &str, state: AlertState, before: Option<i64>, limit: usize) -> Result<Vec<Alert>> {
        let which = match state {
            AlertState::Open => " AND closed_at IS NULL",
            AlertState::Closed => " AND closed_at IS NOT NULL",
            AlertState::All => "",
        };
        Ok(self.db.query(
            &format!("SELECT {ALERT_COLS} FROM apps_alerts WHERE project = ? AND seq < ?{which} ORDER BY seq DESC LIMIT ?"),
            params![project, before.unwrap_or(i64::MAX), limit as i64],
            alert_row,
        )?)
    }

    /// A project's alert by id, open or closed (closed ones are kept [`CLOSED_ALERTS_KEPT_MS`]).
    pub fn alert(&self, project: &str, id: &str) -> Result<Alert> {
        self.db.query(&format!("SELECT {ALERT_COLS} FROM apps_alerts WHERE id = ? AND project = ?"), [id, project], alert_row)?.pop().ok_or_else(|| Error::NotFound(format!("no alert {id}")))
    }

    /// The open alert an event of `key` belongs to.
    pub fn open_alert(&self, key: &str) -> Result<Option<Alert>> {
        Ok(self.db.query(&format!("SELECT {ALERT_COLS} FROM apps_alerts WHERE alert_key = ? AND closed_at IS NULL"), [key], alert_row)?.pop())
    }

    /// Acknowledge a project's alert as `by`: the alert, and whether this call acknowledged it
    /// (false: it already was; who did first stays). Its `alert.acked` event goes with it.
    /// Closed: a conflict.
    /// `audit`: the entry of the person's ack, written with it (never for an alert acked already).
    pub fn ack_alert(&self, project: &str, id: &str, by: &str, audit: Option<&crate::audit::Audit>) -> Result<(Alert, bool)> {
        let now = self.now()?;
        self.write(|c| {
            let Some(mut a) = c.query(&format!("SELECT {ALERT_COLS} FROM apps_alerts WHERE id = ? AND project = ?"), [id, project], alert_row)?.pop() else {
                return Err(Error::NotFound(format!("no alert {id}")));
            };
            if a.closed_at.is_some() {
                return Err(Error::Refused(Code::Stale, format!("alert {id} is closed already")));
            }
            if a.acked.is_some() {
                return Ok((a, false));
            }
            c.execute("UPDATE apps_alerts SET acked_by = ?, acked_at = ? WHERE id = ?", params![by, now, id])?;
            c.execute("UPDATE alert_escalations SET state = 'dropped' WHERE alert = ? AND state = 'waiting'", [id])?;
            insert_event(c, now, "alert.acked", &a.service, &a.environment, None, &serde_json::json!({ "alert": id, "kind": a.kind, "about": a.about, "by": by }))?;
            if let Some(e) = audit {
                e.insert(c, now)?;
            }
            a.acked = Some(AlertAck { by: by.to_string(), at: now });
            Ok((a, true))
        })
    }

    /// Escalations due at `now`, oldest first, at most `limit`: (the alert, the target that
    /// escalates).
    pub fn due_escalations(&self, now: i64, limit: usize) -> Result<Vec<(Alert, String)>> {
        let cols = ALERT_COLS.split(", ").map(|c| format!("a.{c}")).collect::<Vec<_>>().join(", ");
        Ok(self.db.query(
            &format!("SELECT {cols}, e.target FROM alert_escalations e JOIN apps_alerts a ON a.id = e.alert WHERE e.state = 'waiting' AND e.due_at <= ? ORDER BY e.due_at LIMIT ?"),
            params![now, limit as i64],
            |r| Ok((alert_row(r)?, r.get(ALERT_COLS.split(", ").count())?)),
        )?)
    }

    /// An escalation still quiet (a silence), looked at again from `due_at`.
    pub fn defer_escalation(&self, alert: &str, target: &str, due_at: i64) -> Result<()> {
        self.execute("UPDATE alert_escalations SET due_at = ? WHERE alert = ? AND target = ? AND state = 'waiting'", params![due_at, alert, target])?;
        Ok(())
    }

    /// Claim an escalation once and queue its delivery to its target, marked as escalated, in one
    /// write: nothing when it's no longer waiting, its alert was acknowledged or closed, the
    /// target it goes to is gone, or that target already has it escalated. True when it was sent.
    pub fn claim_escalation(&self, alert: &str, target: &str) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            // Where it goes, the alert's opening event and kind, when it closed and was acknowledged.
            type Row = (String, i64, String, Option<i64>, Option<i64>);
            let row: Option<Row> = c
                .query_row(
                    "SELECT e.to_target, a.seq, a.kind, a.closed_at, a.acked_at FROM alert_escalations e JOIN apps_alerts a ON a.id = e.alert WHERE e.alert = ? AND e.target = ? AND e.state = 'waiting'",
                    [alert, target],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((to, seq, kind, closed, acked)) = row else { return Ok(false) };
            let open = closed.is_none() && acked.is_none();
            let exists: Option<String> = c.query_row("SELECT id FROM notify_targets WHERE id = ?", [&to], |r| r.get(0)).optional()?;
            if !open || exists.is_none() {
                c.execute("UPDATE alert_escalations SET state = 'dropped' WHERE alert = ? AND target = ?", [alert, target])?;
                return Ok(false);
            }
            c.execute("UPDATE alert_escalations SET state = 'sent' WHERE alert = ? AND target = ?", [alert, target])?;
            // Its own delivery beside any first-hand one of the same event (the target may have
            // got the alert too): only once escalated, though, by whichever target escalates.
            let queued = c.execute(
                "INSERT INTO notify_deliveries (id, target, event, kind, status, attempts, next_at, code, error, at, escalated) VALUES (?, ?, ?, ?, 'pending', 0, ?, NULL, NULL, ?, 1) ON CONFLICT (target, event, escalated) DO NOTHING",
                params![new_id("dlv"), to, seq, kind, now, now],
            )? == 1;
            if queued {
                c.execute("UPDATE apps_alerts SET escalated_at = COALESCE(escalated_at, ?) WHERE id = ?", params![now, alert])?;
            }
            Ok(queued)
        })
    }

    /// Claim the deliveries due now for `claim_ms` (another node doesn't send them meanwhile;
    /// a crash mid-send tries again when the claim lapses) ([`DueDelivery`]).
    pub fn due_deliveries(&self, limit: usize, claim_ms: i64) -> Result<Vec<DueDelivery>> {
        let now = self.now()?;
        self.write(|c| {
            // An on-call target's in event order, one at a time: a resolve never overtakes its
            // trigger (a page left open for good), a retry included. Others go side by side.
            let due: Vec<DueDelivery> = c.query(
                "SELECT d.id, d.target, d.event, d.attempts, d.escalated FROM notify_deliveries d LEFT JOIN notify_targets t ON t.id = d.target \
                 WHERE d.status = 'pending' AND d.next_at <= ? AND (t.kind IS NULL OR t.kind NOT IN ('pagerduty', 'opsgenie') OR NOT EXISTS \
                 (SELECT 1 FROM notify_deliveries e WHERE e.target = d.target AND e.status = 'pending' AND e.event < d.event)) ORDER BY d.next_at LIMIT ?",
                params![now, limit as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u32, r.get::<_, i64>(4)? != 0)),
            )?;
            for (id, ..) in &due {
                c.execute("UPDATE notify_deliveries SET next_at = ? WHERE id = ?", params![now + claim_ms, id])?;
            }
            Ok(due)
        })
    }

    /// A try's outcome: `next_at` for another try, else delivered (no error) or failed.
    pub fn finish_delivery(&self, id: &str, code: Option<u16>, error: Option<&str>, next_at: Option<i64>) -> Result<()> {
        let now = self.now()?;
        let status = match (error, next_at) {
            (None, _) => "delivered",
            (Some(_), Some(_)) => "pending",
            (Some(_), None) => "failed",
        };
        self.execute(
            "UPDATE notify_deliveries SET status = ?, attempts = attempts + 1, next_at = ?, code = ?, error = ?, at = ? WHERE id = ?",
            params![status, next_at.unwrap_or(now), code.map(i64::from), error, now, id],
        )?;
        Ok(())
    }

    /// `…/redeliver`: a target's finished delivery pending again from its first try, its id
    /// (`X-Roll-Delivery`) kept. Ok(false): it's still pending; Err(NotFound): not this target's.
    pub fn redeliver(&self, target: &str, id: &str) -> Result<bool> {
        let now = self.now()?;
        let (t, i) = (target.to_string(), id.to_string());
        self.write(move |c| {
            let status: Vec<String> = c.query("SELECT status FROM notify_deliveries WHERE id = ? AND target = ?", params![i, t], |r| r.get(0))?;
            match status.first().map(String::as_str) {
                None => Err(Error::NotFound(format!("no delivery {i}"))),
                Some("pending") => Ok(false),
                Some(_) => {
                    c.execute("UPDATE notify_deliveries SET status = 'pending', attempts = 0, next_at = ?, code = NULL, error = NULL, at = ? WHERE id = ?", params![now, now, i])?;
                    Ok(true)
                }
            }
        })
    }

    pub fn delivery(&self, target: &str, id: &str) -> Result<Option<Delivery>> {
        Ok(self.db.query("SELECT id, event, kind, status, attempts, code, error, at FROM notify_deliveries WHERE target = ? AND id = ?", params![target, id], delivery_row)?.pop())
    }

    pub fn deliveries(&self, target: &str, limit: usize) -> Result<Vec<Delivery>> {
        Ok(self.db.query(
            "SELECT id, event, kind, status, attempts, code, error, at FROM notify_deliveries WHERE target = ? ORDER BY at DESC, id DESC LIMIT ?",
            params![target, limit as i64],
            delivery_row,
        )?)
    }

    pub fn event(&self, seq: i64) -> Result<Option<Event>> {
        Ok(self
            .db
            .query_row("SELECT seq, at, kind, service, env, deployment, data FROM events WHERE seq = ?", [seq], |r| {
                let data: String = r.get(6)?;
                Ok(Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, environment: r.get(4)?, deployment: r.get(5)?, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
            })
            .optional()?)
    }

    pub fn last_event_seq(&self) -> Result<i64> {
        if let Some(n) = self.get_state("events_seq")?.and_then(|v| v.parse().ok()) {
            return Ok(n);
        }
        Ok(self.db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", (), |r| r.get(0))?)
    }

    /// A service's audit trail (`audit.*` events), newest first.
    /// A service's events, newest first: the audit trail (what people changed), or (`all`) every
    /// kind (deploys, failures, crash loops, alerts, domains) as one timeline.
    /// `before`: only events older than that one's `seq` (the next page back).
    pub fn activity(&self, service: &str, limit: usize, all: bool, before: Option<i64>) -> Result<Vec<Event>> {
        let only = if all { "" } else { " AND kind LIKE 'audit.%'" };
        Ok(self.db.query(
            &format!("SELECT seq, at, kind, service, env, deployment, data FROM events WHERE service = ?{only} AND seq < ? ORDER BY seq DESC LIMIT ?"),
            params![service, before.unwrap_or(i64::MAX), limit.clamp(1, 500) as i64],
            |r| {
                let data: String = r.get(6)?;
                Ok(Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, environment: r.get(4)?, deployment: r.get(5)?, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
            },
        )?)
    }

    /// A project's audit log: its own changes and every service's it had when each was made
    /// (`audit.*`), newest first, older than `before` (an event's `seq`: the next page back).
    /// `action` is a kind without `audit.` (`drain` also takes `drain.added`).
    pub fn project_activity(&self, project: &str, q: &ActivityFilter, limit: usize) -> Result<Vec<Event>> {
        let mut sql = String::from("SELECT seq, at, kind, service, env, deployment, data FROM events WHERE project = ? AND kind LIKE 'audit.%' AND seq < ?");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Text(project.into()), code_sql::Value::Int(q.before.unwrap_or(i64::MAX))];
        if let Some(s) = &q.service {
            sql.push_str(" AND service = ?");
            args.push(code_sql::Value::Text(s.clone()));
        }
        if let Some(a) = &q.actor {
            sql.push_str(" AND actor = ?");
            args.push(code_sql::Value::Text(a.clone()));
        }
        if let Some(a) = &q.action {
            let like = format!("audit.{}.%", a.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            sql.push_str(" AND (kind = ? OR kind LIKE ? ESCAPE '\\')");
            args.extend([code_sql::Value::Text(format!("audit.{a}")), code_sql::Value::Text(like)]);
        }
        sql.push_str(" ORDER BY seq DESC LIMIT ?");
        args.push(code_sql::Value::Int(limit.clamp(1, 200) as i64));
        Ok(self.db.query(&sql, args, |r| {
            let data: String = r.get(6)?;
            Ok(Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, environment: r.get(4)?, deployment: r.get(5)?, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
        })?)
    }

    /// The node's outbound IPs as this start reads them (`ips`), against the last start's under
    /// `key`: when they differ, `apps.egress_ips.changed` for every project with services, in the
    /// same write as the new value (once across nodes). How many projects were told. None stored
    /// reads as none named.
    pub fn egress_ips_changed(&self, key: &str, ips: &[String]) -> Result<usize> {
        let now = self.now()?;
        let value = serde_json::to_string(ips).expect("JSON");
        Ok(self.write(|c| {
            let was: Option<String> = c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get(0)).optional()?;
            let was: Vec<String> = was.as_deref().and_then(|w| serde_json::from_str(w).ok()).unwrap_or_default();
            if was == ips {
                return Ok(0);
            }
            let projects: Vec<String> = c.query("SELECT DISTINCT project FROM services ORDER BY project", (), |r| r.get(0))?;
            for p in &projects {
                insert_event_of(c, now, "apps.egress_ips.changed", Some(p), "", "", None, &serde_json::json!({ "project": p, "ips": ips, "was": was }))?;
            }
            c.execute("DELETE FROM state WHERE key = ?", [key])?;
            c.execute("INSERT INTO state (key, value) VALUES (?, ?)", [key, value.as_str()])?;
            Ok::<_, code_sql::Error>(projects.len())
        })?)
    }

    /// An audit entry for a project's own change (no service: signing, drains, limits, targets).
    pub fn add_project_event(&self, kind: &str, project: &str, data: &serde_json::Value) -> Result<()> {
        let now = self.now()?;
        Ok(self.write(|c| insert_event_of(c, now, kind, Some(project), "", "", None, data))?)
    }

    /// A deferred audit entry ([`crate::audit::Pending::deferred`]) moved to `events` as `full`
    /// says (`None`: dropped), in one write: false when it isn't kept any more (a sweep
    /// published it already).
    pub fn finish_audit(&self, id: &str, full: Option<&crate::audit::Audit>) -> Result<bool> {
        let now = self.now()?;
        Ok(self.db.write(|c| {
            if c.execute("DELETE FROM audit_pending WHERE id = ?", [id])? == 0 {
                return Ok(false);
            }
            if let Some(full) = full {
                full.insert(c, now)?;
            }
            Ok::<_, code_sql::Error>(full.is_some())
        })?)
    }

    /// Deferred audit entries kept since before `before_ms` (their change never finished: a crash,
    /// a node gone) go to `events` as they were kept, at the time they were kept and marked
    /// `unfinished`, a page at a time, each once whichever node sweeps. What it published, for the
    /// drains' copy.
    pub fn publish_stale_audits(&self, before_ms: i64) -> Result<Vec<crate::audit::Audit>> {
        Ok(self.db.write(|c| {
            type Row = (String, i64, String, Option<String>, String, String, String);
            let rows: Vec<Row> = c.query("SELECT id, at, kind, project, service, env, data FROM audit_pending WHERE at < ? ORDER BY at LIMIT 100", [before_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?;
            let mut out = Vec::with_capacity(rows.len());
            for (id, at, kind, project, service, env, data) in rows {
                c.execute("DELETE FROM audit_pending WHERE id = ?", [&id])?;
                let mut data: serde_json::Value = serde_json::from_str(&data).unwrap_or_else(|_| serde_json::json!({}));
                data["unfinished"] = serde_json::Value::Bool(true);
                let e = crate::audit::Audit::kept(kind, project, service, env, data);
                e.insert(c, at)?;
                out.push(e);
            }
            Ok::<_, code_sql::Error>(out)
        })?)
    }

    /// An event no state change carries (a crash loop the reaper noticed).
    pub fn add_event(&self, kind: &str, service: &str, env: &str, deployment: Option<&str>, data: &serde_json::Value) -> Result<()> {
        let now = self.now()?;
        Ok(self.write(|c| insert_event(c, now, kind, service, env, deployment, data))?)
    }

    /// Events after `after`, at most `limit`. Sequence numbers come in commit order with no
    /// gaps ([`insert_event`]), so a reader that moves past one never misses an earlier one.
    pub fn events(&self, after: i64, limit: usize) -> Result<Vec<Event>> {
        Ok(self.db.query(
            "SELECT seq, at, kind, service, env, deployment, data FROM events WHERE seq > ? ORDER BY seq LIMIT ?",
            params![after, limit.clamp(1, 1000) as i64],
            |r| {
                let data: String = r.get(6)?;
                Ok(Event { seq: r.get(0)?, at: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, environment: r.get(4)?, deployment: r.get(5)?, data: serde_json::from_str(&data).unwrap_or(serde_json::Value::Null) })
            },
        )?)
    }

    /// Events older than `before_ms`, but the audit trail's (`audit.*`) only after 90 days, and
    /// closed alerts after [`CLOSED_ALERTS_KEPT_MS`] (a project's newest
    /// [`CLOSED_ALERTS_KEPT`] at most).
    pub fn prune_events(&self, before_ms: i64) -> Result<()> {
        // An alert still held by a silence keeps its event until it's let go.
        self.execute("DELETE FROM events WHERE at < ? AND kind NOT LIKE 'audit.%' AND seq NOT IN (SELECT seq FROM held_alerts)", [before_ms])?;
        self.execute("DELETE FROM events WHERE at < ? AND kind LIKE 'audit.%'", [code_sql::now_ms() - 90 * 86_400_000])?;
        self.execute("DELETE FROM notify_deliveries WHERE at < ? AND status <> 'pending'", [before_ms])?;
        // Alerts closed past what the history keeps, and open ones whose environment (or service)
        // is gone: an open alert stays open however long it lasts, so its ack link keeps working.
        // An alert outlives its opening event (a week): its row says what it was about.
        let closed_before = code_sql::now_ms() - CLOSED_ALERTS_KEPT_MS;
        const GONE: &str = "SELECT id FROM apps_alerts a WHERE closed_at < ? OR (closed_at IS NULL AND NOT EXISTS (SELECT 1 FROM environments e WHERE e.service = a.service AND e.name = a.env))";
        self.execute(&format!("DELETE FROM alert_escalations WHERE alert IN ({GONE})"), [closed_before])?;
        self.execute(&format!("DELETE FROM apps_alerts WHERE id IN ({GONE})"), [closed_before])?;
        // A flapping alert can't grow a project's history without end: past its newest
        // `CLOSED_ALERTS_KEPT` closed ones, the older go early.
        let over: Vec<String> = self.db.query("SELECT project FROM apps_alerts WHERE closed_at IS NOT NULL GROUP BY project HAVING COUNT(*) > ?", [CLOSED_ALERTS_KEPT], |r| r.get(0))?;
        for project in over {
            let Some(oldest_kept) = self.db.query_row("SELECT seq FROM apps_alerts WHERE project = ? AND closed_at IS NOT NULL ORDER BY seq DESC LIMIT 1 OFFSET ?", params![project, CLOSED_ALERTS_KEPT - 1], |r| r.get::<_, i64>(0)).optional()? else { continue };
            const PAST: &str = "SELECT id FROM apps_alerts WHERE project = ? AND closed_at IS NOT NULL AND seq < ?";
            self.execute(&format!("DELETE FROM alert_escalations WHERE alert IN ({PAST})"), params![project, oldest_kept])?;
            self.execute("DELETE FROM apps_alerts WHERE project = ? AND closed_at IS NOT NULL AND seq < ?", params![project, oldest_kept])?;
        }
        Ok(())
    }

    // ── deployments ──

    /// Queue a deployment; queued ones of the same environment that haven't started are
    /// superseded by it (a newer push wins).
    /// The deployment an `Idempotency-Key` already made in this environment.
    pub fn keyed_deployment(&self, service: &str, env: &str, key: &str) -> Result<Option<Deployment>> {
        let id: Option<String> = self.db.query_row("SELECT deployment FROM deploy_keys WHERE service = ? AND env = ? AND key = ?", params![service, env, key], |r| r.get(0)).optional()?;
        id.map(|id| self.deployment(&id)).transpose()
    }

    /// What somebody deployed that `deployment` runs: itself, or where roll moved it from, however
    /// often ([`crate::model::ROLL`]).
    pub(crate) fn moved_from(&self, deployment: &str) -> Result<String> {
        // (From the row's own id: a value that is sent has another collation than the columns on Postgres, which takes only one of
        // them in a query like this.)
        let from = self.db.query_row(
            "WITH RECURSIVE moved (id, n) AS (
                SELECT id, 0 FROM deployments WHERE id = ?
                UNION ALL
                SELECT d.rollback_of, moved.n + 1 FROM moved JOIN deployments d ON d.id = moved.id
                WHERE d.cause = 'rollback' AND d.actor = 'roll' AND d.rollback_of IS NOT NULL AND moved.n < 10000
            ) SELECT id FROM moved ORDER BY n DESC LIMIT 1",
            params![deployment],
            |r| r.get(0),
        );
        Ok(from.optional()?.unwrap_or_else(|| deployment.to_string()))
    }

    /// What somebody deployed that `deployment` runs, and of that a rollback's (or promotion's)
    /// original, where it is one.
    pub(crate) fn original_of(&self, deployment: &str) -> Result<(Deployment, Option<String>)> {
        let made = self.deployment(&self.moved_from(deployment)?)?;
        let of = made.rollback_of.as_deref().map(|o| self.moved_from(o)).transpose()?;
        Ok((made, of))
    }

    /// Holds that a move of roll's own set, before it stopped doing that: lifted, or given back to
    /// the rollback of somebody else's that it moved. Which environments' were lifted. One that can't be is said and tried again the
    /// next time; the others don't wait for it.
    pub fn lift_moves_holds(&self) -> Result<Vec<(String, String)>> {
        let held: Vec<(String, String, String)> = self.db.query(
            &format!("SELECT service, name, held_by FROM environments WHERE EXISTS (SELECT 1 FROM deployments WHERE id = held_by AND {})", crate::model::IS_MOVE),
            params![],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let mut lifted = Vec::new();
        for (service, env, by) in held {
            let lift = || -> Result<bool> {
                let made = self.moved_from(&by)?;
                let back = self.db.query_row("SELECT 1 FROM deployments WHERE id = ? AND cause = 'rollback'", [&made], |_| Ok(())).optional()?.is_some();
                let n = self.execute("UPDATE environments SET held_by = ? WHERE service = ? AND name = ? AND held_by = ?", params![back.then_some(made), service, env, by])?;
                Ok(n > 0 && !back)
            };
            match lift() {
                Ok(true) => lifted.push((service, env)),
                Ok(false) => {}
                Err(e) => tracing::warn!(%service, %env, error = %e, "apps: a hold of a move of roll's own couldn't be lifted"),
            }
        }
        Ok(lifted)
    }

    /// What somebody deployed that is live in an environment: its deployment, and the
    /// `Idempotency-Key` it was deployed with (none without one); `None` when nothing is (roll's
    /// MCP gateway checks its own is). Where roll moved the instances to a deployment of the same
    /// image by itself (another interception CA, a takeover), that's the one it moved them from:
    /// no request's actor is `roll` (`api.rs`, `actor`).
    pub fn live_deployment(&self, service: &str, env: &str) -> Result<Option<(String, Option<String>)>> {
        let active: Option<String> = self.db.query_row("SELECT active FROM environments WHERE service = ? AND name = ?", params![service, env], |r| r.get(0)).optional()?.flatten();
        let Some(active) = active else { return Ok(None) };
        let made = self.moved_from(&active)?;
        let key = self.db.query_row("SELECT key FROM deploy_keys WHERE service = ? AND env = ? AND deployment = ? LIMIT 1", params![service, env, made], |r| r.get(0)).optional()?;
        Ok(Some((made, key)))
    }

    /// Queue a deployment (superseding queued ones). With `key`, a second call with the same
    /// key answers the first one's deployment instead.
    pub fn create_deployment(&self, service: &str, env: &str, d: NewDeployment, vars_hash: &str, key: Option<&str>) -> Result<Deployment> {
        self.queue_deployment(service, env, d, vars_hash, key, false).map(|(d, _)| d)
    }

    /// [`Self::create_deployment`], and whether it made one. One that `follows` its branch's head
    /// (a landing, a new service's first deploy) of the revision the environment's newest queued,
    /// building or live deployment already has makes none: that one is answered (a landing read
    /// again, or one that landed just before its service was made).
    pub fn queue_deployment(&self, service: &str, env: &str, d: NewDeployment, vars_hash: &str, key: Option<&str>, follows: bool) -> Result<(Deployment, bool)> {
        let id = new_id("dep");
        let now = self.now()?;
        self.write(|c| {
            // The deployment it answers (made, or one a key or a landing already made) takes the
            // entries of a change that waits for one (a hook's call, a view), naming it.
            let out = self.insert_deployment(c, &id, now, service, env, &d, vars_hash, key, follows)?;
            self.made(c, now, "deployment", &out.0.id)?;
            Ok(out)
        })
    }

    /// [`Self::queue_deployment`]'s write, in a transaction of the caller's (a view's is made
    /// with its record: [`Self::create_view`]).
    #[allow(clippy::too_many_arguments)]
    fn insert_deployment(&self, c: &code_sql::Conn<'_>, id: &str, now: i64, service: &str, env: &str, d: &NewDeployment, vars_hash: &str, key: Option<&str>, follows: bool) -> Result<(Deployment, bool)> {
        let id = id.to_string();
        // A rollback to one pruned meanwhile (its image may be gone): refused here, in the
        // transaction that would make it.
        if let Some(of) = &d.rollback_of
            && c.query_row("SELECT 1 FROM deployments WHERE id = ? AND pruned_at IS NOT NULL", [of], |_| Ok(())).optional()?.is_some()
        {
            return Err(Error::Refused(Code::ImageGone, format!("{of} is older than what's kept to roll back to and its image was cleaned up; deploy its revision again")));
        }
        if let Some(k) = key {
            let had: Option<String> = c.query_row("SELECT deployment FROM deploy_keys WHERE service = ? AND env = ? AND key = ?", params![service, env, k], |r| r.get(0)).optional()?;
            if let Some(had) = had {
                return Ok((c.query_row(&format!("SELECT {DEPLOY_COLS} FROM deployments WHERE id = ?"), [&had], deploy_row)?, false));
            }
        }
        // The key is kept for the one answered too: it says only that this landing was
        // handled, so a landing read again after a crash (the follower's cursor is saved per
        // page) answers it, never queueing this revision again over a newer one.
        if follows && d.revision.is_some() {
            let newest = c
                .query_row(
                    &format!("SELECT {DEPLOY_COLS} FROM deployments WHERE service = ? AND env = ? AND status IN ('queued', 'building', 'deploying', 'active') AND id NOT IN (SELECT deployment FROM deploy_no_traffic) ORDER BY created_at DESC, id DESC LIMIT 1"),
                    params![service, env],
                    deploy_row,
                )
                .optional()?;
            if let Some(have) = newest.filter(|have| have.revision == d.revision) {
                if let Some(k) = key {
                    c.execute("INSERT INTO deploy_keys (service, env, key, deployment, created_at) VALUES (?, ?, ?, ?, ?)", params![service, env, k, have.id, now])?;
                }
                return Ok((have, false));
            }
        }
        // A rollback with its data going in the environment: nothing else deploys there until
        // it's done or failed (a pre-deploy would migrate a half-rewound database, and a new
        // deployment would replace the image it rolls back), whichever way it comes (a push, a
        // landing, a person, the API). Only its own image's rollback is made then.
        if let Some((going, body)) = c.query_row("SELECT id, body FROM data_rollbacks WHERE service = ? AND env = ? AND finished = 0 LIMIT 1", params![service, env], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? {
            let own = serde_json::from_str::<crate::model::DataRollback>(&body)
                .is_ok_and(|r| r.state == crate::model::DataRollbackState::Deploying && r.deployment.is_none() && d.trigger == Trigger::Rollback && d.rollback_of.as_deref() == Some(r.to.as_str()));
            if !own {
                return Err(Error::Conflict(format!("a rollback with its data ({going}) is going in {env}: nothing else deploys there until it's done or has failed (GET …/environments/{env}/data-rollback)")));
            }
        }
        if let Some(k) = key {
            c.execute("INSERT INTO deploy_keys (service, env, key, deployment, created_at) VALUES (?, ?, ?, ?, ?)", params![service, env, k, id, now])?;
        }
        // A newer deploy replaces a queued one; a no-traffic one (a try-out) neither replaces
        // nor is replaced, and one made failed replaces none.
        // Nor does roll's own move ([`crate::model::ROLL`]).
        if !d.no_traffic && d.status != DeployStatus::Failed && !crate::model::is_move(d.trigger, d.actor.as_deref()) {
            c.execute(
                &format!("UPDATE deployments SET status = 'superseded', finished_at = ? WHERE service = ? AND env = ? AND status = 'queued' AND NOT ({}) AND id NOT IN (SELECT deployment FROM deploy_no_traffic)", crate::model::IS_MOVE),
                params![now, service, env],
            )?;
        }
        c.execute(
            &format!("INSERT INTO deployments ({DEPLOY_COLS}, upload) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, NULL, NULL, NULL, ?, ?, ?, NULL, NULL, NULL, NULL, ?)"),
            params![
                id,
                service,
                env,
                d.status.as_str(),
                d.trigger.as_str(),
                d.revision,
                d.message,
                d.image,
                d.plan.as_ref().map(to_json),
                d.rollback_of,
                now,
                to_json(&d.run),
                vars_hash,
                d.actor,
                d.upload
            ],
        )?;
        if d.no_traffic {
            c.execute("INSERT INTO deploy_no_traffic (deployment) VALUES (?)", [&id])?;
        }
        // A promotion or a rollback runs its source's image: and its tree's edge settings.
        if let Some(of) = &d.rollback_of {
            c.execute("INSERT INTO deploy_edge (deployment, file) SELECT ?, file FROM deploy_edge WHERE deployment = ? ON CONFLICT (deployment) DO NOTHING", params![id, of])?;
        }
        if d.no_cache {
            c.execute("INSERT INTO deploy_no_cache (deployment) VALUES (?)", [&id])?;
        }
        if let Some(h) = &d.expect_vars {
            c.execute("INSERT INTO deploy_expect (deployment, vars_hash) VALUES (?, ?)", params![id, h])?;
        }
        match &d.git {
            Some(GitOf::Upload(g)) => c.execute("INSERT INTO deploy_git (deployment, branch, dirty) VALUES (?, ?, ?)", params![id, g.branch, g.dirty as i64])?,
            Some(GitOf::From(of)) => c.execute("INSERT INTO deploy_git (deployment, branch, dirty) SELECT ?, branch, dirty FROM deploy_git WHERE deployment = ?", params![id, of])?,
            None => 0,
        };
        Ok((c.query_row(&format!("SELECT {DEPLOY_COLS} FROM deployments WHERE id = ?"), [&id], deploy_row)?, true))
    }

    pub fn deployment(&self, id: &str) -> Result<Deployment> {
        self.db
            .query_row(&format!("SELECT {DEPLOY_COLS} FROM deployments WHERE id = ?"), [id], deploy_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("no deployment {id}")))
    }

    /// A deployment's image's size.
    pub fn set_image_bytes(&self, id: &str, bytes: u64) -> Result<()> {
        self.execute("UPDATE deployments SET image_bytes = ? WHERE id = ?", params![bytes as i64, id])?;
        Ok(())
    }

    /// That a deployment's step began (the first time counts).
    pub fn mark_step(&self, deployment: &str, step: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("INSERT INTO deploy_steps (deployment, step, at) VALUES (?, ?, ?) ON CONFLICT (deployment, step) DO NOTHING", params![deployment, step, now])?;
        Ok(())
    }

    /// Its build's steps ([`crate::build_steps`]), as JSON.
    pub fn set_build_steps(&self, id: &str, steps: &str) -> Result<()> {
        self.execute("UPDATE deployments SET build_steps = ? WHERE id = ?", params![steps, id])?;
        Ok(())
    }

    pub fn build_steps(&self, id: &str) -> Result<Vec<crate::build_steps::BuildStep>> {
        let j: Option<String> = self.db.query_row("SELECT build_steps FROM deployments WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
        Ok(j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
    }

    /// A deployment's restore points, kept once (a retried deploy keeps the first: what was there
    /// before anything of it ran).
    pub fn put_restore_points(&self, deployment: &str, points: &[crate::model::RestorePoint]) -> Result<()> {
        self.execute("INSERT INTO deploy_restore_points (deployment, points) VALUES (?, ?) ON CONFLICT (deployment) DO NOTHING", params![deployment, to_json(&points)])?;
        Ok(())
    }

    /// `None`: it recorded none (it never reached its pre-deploy step, or it's from before them).
    pub fn restore_points(&self, deployment: &str) -> Result<Option<Vec<crate::model::RestorePoint>>> {
        let raw: Option<String> = self.db.query_row("SELECT points FROM deploy_restore_points WHERE deployment = ?", [deployment], |r| r.get(0)).optional()?;
        Ok(raw.map(|r| serde_json::from_str(&r).unwrap_or_default()))
    }

    /// The restore points a rollback to a deployment made at `after` (unix ms) rewinds to: the
    /// first deployment of the environment made after it that recorded them (the first whose
    /// pre-deploy could have changed the data), and its points.
    pub fn restore_points_after(&self, service: &str, env: &str, after: i64) -> Result<Option<(String, Vec<crate::model::RestorePoint>)>> {
        let row: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT d.id, p.points FROM deployments d JOIN deploy_restore_points p ON p.deployment = d.id WHERE d.service = ? AND d.env = ? AND d.created_at > ? ORDER BY d.created_at, d.id LIMIT 1",
                params![service, env, after],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(d, p)| (d, serde_json::from_str(&p).unwrap_or_default())))
    }

    /// A rollback with its data begun, unless one of the environment's is still going (then
    /// that one's id): checked and written together.
    /// Refused inside the write when one is going already: an audit entry riding on it isn't
    /// committed.
    pub fn start_data_rollback(&self, d: &crate::model::DataRollback, acting: &str) -> Result<()> {
        let body = to_json(d);
        self.write(|c| {
            if let Some(going) = c.query_row("SELECT id FROM data_rollbacks WHERE service = ? AND env = ? AND finished = 0", [&d.service, &d.environment], |r| r.get::<_, String>(0)).optional()? {
                return Err(Error::Refused(Code::Stale, format!("a rollback with its data is going in {} already ({going})", d.environment)));
            }
            c.execute("INSERT INTO data_rollbacks (id, service, env, acting, started_at, body) VALUES (?, ?, ?, ?, ?, ?)", params![d.id, d.service, d.environment, acting, d.started_at, body])?;
            Ok(())
        })
    }

    /// A rollback with its data, and who its calls are made as.
    pub fn data_rollback(&self, id: &str) -> Result<Option<(crate::model::DataRollback, String)>> {
        let row: Option<(String, String)> = self.db.query_row("SELECT body, acting FROM data_rollbacks WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        row.map(|(b, a)| Ok((serde_json::from_str(&b).map_err(|e| Error::Internal(format!("data rollback {id}: {e}")))?, a))).transpose()
    }

    /// The environment's newest rollback with its data.
    pub fn latest_data_rollback(&self, service: &str, env: &str) -> Result<Option<crate::model::DataRollback>> {
        let b: Option<String> = self.db.query_row("SELECT body FROM data_rollbacks WHERE service = ? AND env = ? ORDER BY started_at DESC, id DESC LIMIT 1", [service, env], |r| r.get(0)).optional()?;
        b.map(|b| serde_json::from_str(&b).map_err(|e| Error::Internal(format!("a data rollback of {service}/{env}: {e}")))).transpose()
    }

    /// The service's rollbacks with their data that haven't finished, oldest first.
    pub fn unfinished_data_rollbacks(&self, service: &str) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT id FROM data_rollbacks WHERE service = ? AND finished = 0 ORDER BY started_at", [service], |r| r.get(0))?)
    }

    /// `f` applied to the rollback in one write (it may run more than once): the record after.
    pub fn update_data_rollback(&self, id: &str, mut f: impl FnMut(&mut crate::model::DataRollback)) -> Result<crate::model::DataRollback> {
        self.write(|c| {
            let b: String = c.query_row("SELECT body FROM data_rollbacks WHERE id = ?", [id], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no data rollback {id}")))?;
            let mut d: crate::model::DataRollback = serde_json::from_str(&b).map_err(|e| Error::Internal(format!("data rollback {id}: {e}")))?;
            f(&mut d);
            c.execute("UPDATE data_rollbacks SET body = ?, finished = ? WHERE id = ?", params![to_json(&d), d.state.finished() as i64, id])?;
            Ok(d)
        })
    }

    /// What the rollback stops of its environment, kept the first time: what's kept, whichever
    /// call kept it (a resumed one stops and puts back exactly what the first read).
    pub(crate) fn keep_stopped(&self, id: &str, stopped: crate::data_follow::Stopped) -> Result<crate::data_follow::Stopped> {
        self.write(|c| {
            c.execute("UPDATE data_rollbacks SET stopped = ? WHERE id = ? AND stopped IS NULL", params![to_json(&stopped), id])?;
            let kept: Option<String> = c.query_row("SELECT stopped FROM data_rollbacks WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
            kept.map(|k| serde_json::from_str(&k).map_err(|e| Error::Internal(format!("data rollback {id}: {e}")))).transpose()?.ok_or_else(|| Error::NotFound(format!("no data rollback {id}")))
        })
    }

    /// What the rollback stopped of its environment, once it's kept.
    pub(crate) fn data_rollback_stopped(&self, id: &str) -> Result<Option<crate::data_follow::Stopped>> {
        let kept: Option<String> = self.db.query_row("SELECT stopped FROM data_rollbacks WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
        kept.map(|k| serde_json::from_str(&k).map_err(|e| Error::Internal(format!("data rollback {id}: {e}")))).transpose()
    }

    /// The environment's rollback with its data that hasn't finished, if one is going.
    pub fn going_data_rollback(&self, service: &str, env: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT id FROM data_rollbacks WHERE service = ? AND env = ? AND finished = 0 LIMIT 1", [service, env], |r| r.get(0)).optional()?)
    }

    pub fn steps(&self, deployment: &str) -> Result<Vec<Step>> {
        Ok(self.db.query("SELECT step, at FROM deploy_steps WHERE deployment = ? ORDER BY at, step", [deployment], |r| Ok(Step { step: r.get(0)?, at: r.get(1)? }))?)
    }

    pub fn deployment_upload(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT upload FROM deployments WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten())
    }

    /// Environments with something queued: `(service, env)`.
    pub fn queued_environments(&self) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT DISTINCT service, env FROM deployments WHERE status = 'queued'", params![], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// Uploads no build will read again (the deployment is past building, or never will build):
    /// `(service, deployment, key)`, by deployment, from the one after `after`.
    pub fn spent_uploads(&self, after: &str, limit: usize) -> Result<Vec<(String, String, String)>> {
        Ok(self.db.query(
            "SELECT service, id, upload FROM deployments WHERE upload IS NOT NULL AND status NOT IN ('queued', 'building') AND id > ? ORDER BY id LIMIT ?",
            params![after, limit as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    /// A built deployment's upload kept as its source (no longer an upload a build reads).
    pub fn keep_source(&self, id: &str, key: &str) -> Result<()> {
        self.execute("UPDATE deployments SET source_key = ?, upload = NULL WHERE id = ?", params![key, id])?;
        Ok(())
    }

    /// Every kept source: `(service, env, key)`.
    pub fn kept_sources(&self) -> Result<Vec<(String, String, String)>> {
        Ok(self.db.query("SELECT service, env, source_key FROM deployments WHERE source_key IS NOT NULL AND pruned_at IS NULL", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    /// Pruned deployments' sources not yet deleted (a delete that failed, tried again).
    pub fn pruned_sources(&self, limit: usize) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT id, source_key FROM deployments WHERE pruned_at IS NOT NULL AND source_key IS NOT NULL LIMIT ?", [limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    pub fn clear_source(&self, id: &str) -> Result<()> {
        self.execute("UPDATE deployments SET source_key = NULL WHERE id = ?", [id])?;
        Ok(())
    }

    /// An environment's newest deployment with a tree's bundle, kept or still to build:
    /// `(deployment, key)` (a function's files, `crate::function`).
    pub fn newest_bundle(&self, service: &str, env: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row(
            "SELECT id, COALESCE(source_key, upload) FROM deployments WHERE service = ? AND env = ? AND pruned_at IS NULL AND (source_key IS NOT NULL OR upload LIKE '%.tgz') ORDER BY created_at DESC LIMIT 1",
            [service, env],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?)
    }

    pub fn deployment_source(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT source_key FROM deployments WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten())
    }

    pub fn clear_upload(&self, id: &str) -> Result<()> {
        self.execute("UPDATE deployments SET upload = NULL WHERE id = ?", [id])?;
        Ok(())
    }

    /// Whether a deployment not pruned runs an image of this digest (any service's).
    pub fn digest_in_use(&self, digest: &str) -> Result<bool> {
        let like = format!("%{}", digest.replace(['%', '_'], ""));
        Ok(self.db.query_row("SELECT 1 FROM deployments WHERE pruned_at IS NULL AND image LIKE ? LIMIT 1", [like], |_| Ok(())).optional()?.is_some())
    }

    /// Newest first; `before` (ms): only those made before then (the next page).
    pub fn deployments(&self, service: &str, env: &str, limit: usize, before: Option<i64>) -> Result<Vec<Deployment>> {
        self.deployments_where(service, Some(env), limit, before, &DeployFilter::default())
    }

    /// A service's deployments, newest first: one environment's or all of them, narrowed by
    /// `f` (in the database, so a page is `limit` matches).
    pub fn deployments_where(&self, service: &str, env: Option<&str>, limit: usize, before: Option<i64>, f: &DeployFilter) -> Result<Vec<Deployment>> {
        let mut sql = format!("SELECT {DEPLOY_COLS} FROM deployments WHERE service = ? AND created_at < ?");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Text(service.into()), code_sql::Value::Int(before.unwrap_or(i64::MAX))];
        if let Some(e) = env {
            sql.push_str(" AND env = ?");
            args.push(code_sql::Value::Text(e.into()));
        }
        if let Some(s) = &f.status {
            sql.push_str(" AND status = ?");
            args.push(code_sql::Value::Text(s.clone()));
        }
        if let Some(a) = &f.actor {
            sql.push_str(" AND actor = ?");
            args.push(code_sql::Value::Text(a.clone()));
        }
        if let Some(q) = &f.q {
            // Its message or its commit, as typed (`%` and `_` are themselves).
            let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            // Lower case on both sides: SQLite's LIKE ignores case and Postgres' doesn't.
            let esc = esc.to_lowercase();
            sql.push_str(" AND (lower(message) LIKE ? ESCAPE '\\' OR lower(revision) LIKE ? ESCAPE '\\')");
            args.push(code_sql::Value::Text(format!("%{esc}%")));
            args.push(code_sql::Value::Text(format!("{esc}%")));
        }
        sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
        args.push(code_sql::Value::Int(limit as i64));
        Ok(self.db.query(&sql, args, deploy_row)?)
    }

    /// The newest deployment of `revision` in a service's environment that puts it live: a
    /// leader's for a follower's deploy of the same push (`run.release_after`), whatever made it
    /// (a landing that matched a manual or API deploy of that revision makes none of its own).
    pub fn leader_deployment(&self, service: &str, env: &str, revision: &str) -> Result<Option<Deployment>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT {DEPLOY_COLS} FROM deployments WHERE service = ? AND env = ? AND revision = ? AND id NOT IN (SELECT deployment FROM deploy_no_traffic) ORDER BY created_at DESC, id DESC LIMIT 1"),
                [service, env, revision],
                deploy_row,
            )
            .optional()?)
    }

    /// A service's deployments past what's kept, marked pruned in one transaction: what's kept
    /// is each environment's newest `keep` that were live (the rollback targets; a failed or
    /// superseded build never counts), its live one, any pending, live or ready, and any that
    /// stopped being live (or ended, never live) since `recent` (draining, skew protection)
    /// unless its environment was deleted. The images no deployment left names (another's may: a
    /// promotion, a rollback).
    pub fn prune_deployments(&self, service: &str, keep: usize, recent: i64) -> Result<Vec<Pruned>> {
        let now = self.now()?;
        Ok(self.write(|c| {
            // A pinned deployment is never pruned, nor counted toward what's kept.
            let rows: Vec<(String, String, String, Option<String>, i64)> = c.query(
                "SELECT id, env, status, image, COALESCE(retired_at, finished_at, created_at) FROM deployments WHERE service = ? AND pruned_at IS NULL AND pinned_at IS NULL ORDER BY created_at DESC, id DESC",
                [service],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            let live: Vec<String> = c.query("SELECT active FROM environments WHERE service = ? AND active IS NOT NULL", [service], |r| r.get(0))?;
            // An environment that keeps its deployments some days: none younger is pruned.
            let kept_days: HashMap<String, i64> = c.query("SELECT name, keep_days FROM environments WHERE service = ? AND keep_days IS NOT NULL", [service], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            // Deployments with their own values (earlier pushes' views): never counted toward
            // what's kept, pruned a day after their URL was last visited.
            let views: HashMap<String, i64> = c.query("SELECT o.deployment, o.seen_at FROM deploy_overrides o JOIN deployments d ON d.id = o.deployment WHERE d.service = ?", [service], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            let mut built: HashMap<String, usize> = HashMap::new();
            let mut out = Vec::new();
            for (id, env, status, image, ended) in rows {
                if let Some(seen) = views.get(&id) {
                    if live.contains(&id) || ended >= recent || *seen >= now - 86_400_000 || matches!(status.as_str(), "queued" | "building" | "deploying") {
                        continue;
                    }
                    c.execute("UPDATE deployments SET pruned_at = ?, status = 'removed' WHERE id = ?", params![now, id])?;
                    c.execute("DELETE FROM deploy_overrides WHERE deployment = ?", [&id])?;
                    // A named view no one asked for in a day (its caller crashed before it
                    // deleted it) goes with its record.
                    let view = c.execute("DELETE FROM env_views WHERE deployment = ?", [&id])? > 0;
                    let source = c.query_row("SELECT source_key FROM deployments WHERE id = ?", [&id], |r| r.get::<_, Option<String>>(0))?;
                    out.push(Pruned { id, image, source, view });
                    continue;
                }
                let removed = status == "removed";
                if image.is_some() && matches!(status.as_str(), "active" | "inactive") {
                    let n = built.entry(env.clone()).or_default();
                    *n += 1;
                    if *n <= keep {
                        continue;
                    }
                }
                let running = matches!(status.as_str(), "queued" | "building" | "deploying" | "active" | "ready");
                let young = kept_days.get(&env).is_some_and(|d| image.is_some() && !removed && ended >= now - d * 86_400_000);
                if running || young || live.contains(&id) || (!removed && ended >= recent) {
                    continue;
                }
                c.execute("UPDATE deployments SET pruned_at = ? WHERE id = ?", params![now, id])?;
                // History keeps its counts; its findings went with its image.
                c.execute("UPDATE deploy_scans SET items = '[]', sbom = NULL WHERE deployment = ?", [&id])?;
                let source = c.query_row("SELECT source_key FROM deployments WHERE id = ?", [&id], |r| r.get::<_, Option<String>>(0))?;
                out.push(Pruned { id, image, source, view: false });
            }
            for p in &mut out {
                if let Some(img) = &p.image
                    && c.query_row("SELECT 1 FROM deployments WHERE image = ? AND pruned_at IS NULL LIMIT 1", [img], |_| Ok(())).optional()?.is_some()
                {
                    p.image = None;
                }
            }
            Ok::<_, code_sql::Error>(out)
        })?)
    }

    /// Pin (or unpin) a deployment that's still kept: pruning leaves it, and its image, alone.
    pub fn pin_deployment(&self, id: &str, on: bool) -> Result<()> {
        let now = self.now()?;
        let n = self.execute("UPDATE deployments SET pinned_at = ? WHERE id = ? AND pruned_at IS NULL", params![on.then_some(now), id])?;
        if n == 0 {
            return Err(Error::Refused(Code::ImageGone, format!("{id} was pruned (its image is gone): there's nothing to pin")));
        }
        Ok(())
    }

    /// Every deployment of a service, any environment.
    pub fn deployments_all(&self, service: &str) -> Result<Vec<Deployment>> {
        Ok(self.db.query(&format!("SELECT {DEPLOY_COLS} FROM deployments WHERE service = ? ORDER BY created_at"), [service], deploy_row)?)
    }

    /// The ids of every service's deployments that may still run: live or about to be, ready to
    /// be put live, or ended since `since_ms` (its instances may still be draining).
    pub fn deployments_in_use(&self, since_ms: i64) -> Result<Vec<String>> {
        Ok(self.db.query(
            "SELECT id FROM deployments WHERE status IN ('queued', 'building', 'deploying', 'active', 'ready') OR COALESCE(finished_at, created_at) >= ?
             UNION SELECT active FROM environments WHERE active IS NOT NULL",
            [since_ms],
            |r| r.get(0),
        )?)
    }

    /// Deployments still queued or in progress, oldest first (the queue, and what a new owner
    /// resumes).
    pub fn pending_deployments(&self, service: &str) -> Result<Vec<Deployment>> {
        Ok(self.db.query(
            &format!("SELECT {DEPLOY_COLS} FROM deployments WHERE service = ? AND status IN ('queued', 'building', 'deploying') ORDER BY created_at, id"),
            [service],
            deploy_row,
        )?)
    }

    /// Move a deployment from one of `from` to `to`, with an error when it failed. False when
    /// it wasn't in one of `from` (canceled meanwhile).
    /// A static site's files were exported (`sites.rs`): its image digest and tar's size.
    pub fn put_site(&self, key: &str, size: u64) -> Result<()> {
        self.execute("INSERT INTO apps_sites (key, size) VALUES (?, ?) ON CONFLICT (key) DO NOTHING", params![key, size as i64])?;
        Ok(())
    }

    pub fn delete_site(&self, key: &str) -> Result<()> {
        self.execute("DELETE FROM apps_sites WHERE key = ?", [key])?;
        Ok(())
    }

    pub fn site(&self, key: &str) -> Result<Option<u64>> {
        Ok(self.db.query_row("SELECT size FROM apps_sites WHERE key = ?", [key], |r| r.get::<_, i64>(0)).optional()?.map(|n| n as u64))
    }

    /// Whether a newer push than `own` (made at `after`, unix ms) waits in the environment's
    /// queue: by landing when both came from one (a push's CI can pass after a later push's),
    /// else by when it was made. A try-out with no traffic doesn't count.
    pub fn newer_push_queued(&self, service: &str, env: &str, own: &str, after: i64) -> Result<bool> {
        let landing = |k: Option<&str>| k.and_then(|k| k.strip_prefix("landing:")).and_then(|n| n.parse::<i64>().ok());
        let own_key: Option<String> = self.db.query_row("SELECT key FROM deploy_keys WHERE deployment = ?", [own], |r| r.get(0)).optional()?;
        let queued: Vec<(i64, Option<String>)> = self.db.query(
            "SELECT d.created_at, k.key FROM deployments d LEFT JOIN deploy_keys k ON k.deployment = d.id WHERE d.service = ? AND d.env = ? AND d.status = 'queued' AND d.cause = 'push' AND d.id NOT IN (SELECT deployment FROM deploy_no_traffic)",
            params![service, env],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(queued.iter().any(|(at, key)| match (landing(own_key.as_deref()), landing(key.as_deref())) {
            (Some(mine), Some(theirs)) => theirs > mine,
            _ => *at > after,
        }))
    }

    /// The project's secrets' digest ([`crate::integrations::SecretSource::digest`]) a deployment
    /// went live with.
    /// A project's board's panels (JSON), if it has one.
    pub fn board(&self, project: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT panels FROM project_boards WHERE project = ?", [project], |r| r.get(0)).optional()?)
    }

    /// A project's board replaced, or (None) removed.
    pub fn put_board(&self, project: &str, panels: Option<&str>) -> Result<()> {
        let now = self.now()?;
        match panels {
            Some(j) => self.execute("INSERT INTO project_boards (project, panels, updated_at) VALUES (?, ?, ?) ON CONFLICT (project) DO UPDATE SET panels = excluded.panels, updated_at = excluded.updated_at", params![project, j, now])?,
            None => self.execute("DELETE FROM project_boards WHERE project = ?", [project])?,
        };
        Ok(())
    }

    /// A project's status page made or changed: a new one gets `slug`, a changed one keeps its own.
    pub fn put_status_page(&self, project: &str, slug: &str, title: &str, items: &str) -> Result<crate::status_page::Page> {
        self.execute(
            "INSERT INTO status_pages (project, slug, title, items) VALUES (?, ?, ?, ?) ON CONFLICT (project) DO UPDATE SET title = excluded.title, items = excluded.items",
            params![project, slug, title, items],
        )?;
        self.status_page(project)?.ok_or_else(|| Error::NotFound(format!("{project} has no status page")))
    }

    pub fn status_page(&self, project: &str) -> Result<Option<crate::status_page::Page>> {
        self.status_page_where("project", project)
    }

    pub fn status_page_by_slug(&self, slug: &str) -> Result<Option<crate::status_page::Page>> {
        self.status_page_where("slug", slug)
    }

    fn status_page_where(&self, col: &str, v: &str) -> Result<Option<crate::status_page::Page>> {
        let row: Option<(String, String, String, String)> = self.db.query_row(&format!("SELECT project, slug, title, items FROM status_pages WHERE {col} = ?"), [v], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        row.map(|(project, slug, title, items)| Ok(crate::status_page::Page { project, slug, title, items: json(&items)? })).transpose()
    }

    /// An incident opened: a person's, or one a check or heartbeat opened (`auto_key`: one open
    /// at a time per key, a second open of the same key is none).
    pub fn open_incident(&self, project: &str, title: &str, state: &str, text: &str, auto_key: Option<&str>, at: i64) -> Result<Option<String>> {
        self.open_incident_in(project, title, state, text, auto_key, at, None)
    }

    /// [`Self::open_incident`], a scheduled maintenance with its window (`from`, `until`).
    #[allow(clippy::too_many_arguments)]
    pub fn open_incident_in(&self, project: &str, title: &str, state: &str, text: &str, auto_key: Option<&str>, at: i64, window: Option<(i64, i64)>) -> Result<Option<String>> {
        let id = format!("inc_{}", crate::model::random(12).to_ascii_lowercase());
        let updates = serde_json::to_string(&[serde_json::json!({ "at": at, "state": state, "text": text })]).expect("JSON");
        self.write(|c| {
            if let Some(k) = auto_key
                && c.query_row("SELECT 1 FROM status_incidents WHERE project = ? AND auto_key = ? AND resolved_at IS NULL", params![project, k], |_| Ok(())).optional()?.is_some()
            {
                return Ok(None);
            }
            let resolved = (state == "resolved").then_some(at);
            c.execute(
                "INSERT INTO status_incidents (id, project, title, state, started_at, resolved_at, auto_key, updates, scheduled_from, scheduled_until) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, title, state, at, resolved, auto_key, updates, window.map(|w| w.0), window.map(|w| w.1)],
            )?;
            Ok(Some(id.clone()))
        })
    }

    /// An update on an incident (`resolved` closes it); by its id, or the open one of `auto_key`.
    pub fn update_incident(&self, project: &str, id: Option<&str>, auto_key: Option<&str>, state: &str, text: &str, at: i64) -> Result<bool> {
        self.write(|c| {
            let row: Option<(String, String, bool)> = match (id, auto_key) {
                (Some(i), _) => c.query_row("SELECT id, updates, resolved_at IS NULL FROM status_incidents WHERE project = ? AND id = ?", params![project, i], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?,
                (None, Some(k)) => c.query_row("SELECT id, updates, resolved_at IS NULL FROM status_incidents WHERE project = ? AND auto_key = ? AND resolved_at IS NULL", params![project, k], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?,
                _ => None,
            };
            let Some((iid, updates, open)) = row else { return Ok(false) };
            let mut list: Vec<serde_json::Value> = serde_json::from_str(&updates).unwrap_or_default();
            // An open incident can always be resolved, however many updates it has.
            if list.len() >= 100 && !(open && state == "resolved") {
                return Err(Error::Refused(Code::LimitReached, "an incident takes at most 100 updates".into()));
            }
            list.push(serde_json::json!({ "at": at, "state": state, "text": text }));
            let resolved = (state == "resolved").then_some(at);
            c.execute("UPDATE status_incidents SET state = ?, updates = ?, resolved_at = COALESCE(?, resolved_at) WHERE id = ?", params![state, serde_json::to_string(&list).expect("JSON"), resolved, iid])?;
            Ok(true)
        })
    }

    /// A project's incidents since `since` (unix ms) or still open, newest first.
    pub fn incidents(&self, project: &str, since: i64) -> Result<Vec<serde_json::Value>> {
        Ok(self.db.query(
            "SELECT id, title, state, started_at, resolved_at, auto_key, updates, scheduled_from, scheduled_until FROM status_incidents WHERE project = ? AND (started_at >= ? OR resolved_at IS NULL) ORDER BY started_at DESC LIMIT 200",
            params![project, since],
            |r| {
                let updates: String = r.get(6)?;
                let window = match (r.get::<_, Option<i64>>(7)?, r.get::<_, Option<i64>>(8)?) {
                    (Some(from), Some(until)) => serde_json::json!({ "from": from, "until": until }),
                    _ => serde_json::Value::Null,
                };
                Ok(serde_json::json!({ "id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "state": r.get::<_, String>(2)?, "started_at": r.get::<_, i64>(3)?, "resolved_at": r.get::<_, Option<i64>>(4)?, "automatic": r.get::<_, Option<String>>(5)?.is_some(), "updates": serde_json::from_str::<serde_json::Value>(&updates).unwrap_or(serde_json::Value::Null), "scheduled": window }))
            },
        )?)
    }

    /// The page, its incidents and its own domain, together: the domain's hostname returned.
    pub fn delete_status_page(&self, project: &str) -> Result<Option<String>> {
        self.write(|c| {
            if c.execute("DELETE FROM status_pages WHERE project = ?", [project])? == 0 {
                return Err(Error::NotFound(format!("{project} has no status page")));
            }
            c.execute("DELETE FROM status_incidents WHERE project = ?", [project])?;
            let host: Option<String> = c.query_row("SELECT hostname FROM status_domains WHERE project = ?", [project], |r| r.get(0)).optional()?;
            c.execute("DELETE FROM status_domains WHERE project = ?", [project])?;
            Ok(host)
        })
    }

    /// A scheduled maintenance's next step, in one write: only while it's still `from` (any
    /// open state for None), its update appended with it. False: it moved on meanwhile.
    pub fn advance_maintenance(&self, project: &str, id: &str, from: Option<&str>, to: &str, text: &str, at: i64) -> Result<bool> {
        self.write(|c| {
            let Some((state, updates)): Option<(String, String)> = c.query_row("SELECT state, updates FROM status_incidents WHERE project = ? AND id = ? AND resolved_at IS NULL AND scheduled_from IS NOT NULL", params![project, id], |r| Ok((r.get(0)?, r.get(1)?))).optional()? else {
                return Ok(false);
            };
            if from.is_some_and(|f| f != state) {
                return Ok(false);
            }
            let mut list: Vec<serde_json::Value> = serde_json::from_str(&updates).unwrap_or_default();
            list.push(serde_json::json!({ "at": at, "state": to, "text": text }));
            let resolved = (to == "resolved").then_some(at);
            c.execute("UPDATE status_incidents SET state = ?, updates = ?, resolved_at = COALESCE(?, resolved_at) WHERE id = ? AND state = ?", params![to, serde_json::to_string(&list).expect("JSON"), resolved, id, state])?;
            Ok(true)
        })
    }

    /// Whether an incident is a scheduled maintenance (it has a window).
    pub fn incident_has_window(&self, project: &str, id: &str) -> Result<bool> {
        Ok(self.db.query("SELECT 1 FROM status_incidents WHERE project = ? AND id = ? AND scheduled_from IS NOT NULL", params![project, id], |_| Ok(()))?.len() == 1)
    }

    /// Scheduled maintenances whose window has begun or ended by `now`: (project, id, its next
    /// state: `maintenance` once it began, `resolved` once it's over).
    pub fn due_maintenance(&self, now: i64) -> Result<Vec<(String, String, &'static str)>> {
        Ok(self.db.query(
            "SELECT project, id, state, scheduled_until FROM status_incidents WHERE resolved_at IS NULL AND scheduled_from IS NOT NULL AND ((state = 'scheduled' AND scheduled_from <= ?) OR (state = 'maintenance' AND scheduled_until <= ?))",
            params![now, now],
            |r| {
                let (state, until): (String, i64) = (r.get(2)?, r.get(3)?);
                Ok((r.get(0)?, r.get(1)?, if state == "scheduled" && until > now { "maintenance" } else { "resolved" }))
            },
        )?)
    }

    /// Every project's open incidents that a check or heartbeat opened: (project, its key).
    pub fn open_auto_incidents(&self) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT project, auto_key FROM status_incidents WHERE resolved_at IS NULL AND auto_key IS NOT NULL", (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// One more check run or ping (`ok`), or failure or miss, on `day` (days since 1970), and
    /// what it is now (`up`, `degraded` or `down`: a check is down only after its failures in a
    /// row, not one try, and degraded while it's slow):
    /// what it was before, when that changed. Once a day, days and resolved incidents past
    /// [`crate::status_page::DAYS`] go.
    pub fn status_day_add(&self, key: &str, day: i64, ok: bool, now: &str) -> Result<Option<Option<String>>> {
        let (g, b) = if ok { (1, 0) } else { (0, 1) };
        let last_key = format!("status-last:{key}");
        let changed = self.write(|c| {
            c.execute(
                "INSERT INTO status_days (key, day, ok, bad) VALUES (?, ?, ?, ?) ON CONFLICT (key, day) DO UPDATE SET ok = status_days.ok + excluded.ok, bad = status_days.bad + excluded.bad",
                params![key, day, g, b],
            )?;
            let was: Option<String> = c.query_row("SELECT value FROM state WHERE key = ?", [&last_key], |r| r.get(0)).optional()?;
            if was.as_deref() == Some(now) {
                return Ok(None);
            }
            c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![last_key, now])?;
            Ok::<_, Error>(Some(was))
        })?;
        // The first count of a day prunes (one node's: the claim of the day).
        if self.execute("INSERT INTO state (key, value) VALUES ('status-pruned', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value WHERE state.value <> excluded.value", [day.to_string()])? > 0 {
            self.execute("DELETE FROM status_days WHERE day < ?", [day - crate::status_page::DAYS])?;
            self.execute("DELETE FROM status_incidents WHERE resolved_at < ?", [(day - crate::status_page::DAYS) * 86_400_000])?;
        }
        Ok(changed)
    }

    pub fn status_days(&self, key: &str, since_day: i64) -> Result<Vec<(i64, i64, i64)>> {
        Ok(self.db.query("SELECT day, ok, bad FROM status_days WHERE key = ? AND day >= ? ORDER BY day", params![key, since_day], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    /// A deployment's scan: its counts and its findings (most severe first, at most [`crate::model::MAX_VULNERABILITIES`]).
    pub fn set_scan(&self, service: &str, deployment: &str, summary: &crate::model::ScanSummary, items: &[crate::model::Vulnerability], sbom: Option<&[u8]>) -> Result<()> {
        let (s, i) = (serde_json::to_string(summary).expect("a scan serializes"), serde_json::to_string(items).expect("findings serialize"));
        let b = sbom.map(|b| String::from_utf8_lossy(b).into_owned());
        self.execute(
            "INSERT INTO deploy_scans (deployment, service, summary, items, sbom) VALUES (?, ?, ?, ?, ?) ON CONFLICT (deployment) DO UPDATE SET summary = excluded.summary, items = excluded.items, sbom = excluded.sbom",
            params![deployment, service, s, i, b],
        )?;
        Ok(())
    }

    /// A deployment's SBOM (CycloneDX JSON), when its scan kept one.
    pub fn scan_sbom(&self, deployment: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT sbom FROM deploy_scans WHERE deployment = ?", [deployment], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    pub fn scan(&self, deployment: &str) -> Result<Option<(crate::model::ScanSummary, Vec<crate::model::Vulnerability>)>> {
        let row: Option<(String, String)> = self.db.query_row("SELECT summary, items FROM deploy_scans WHERE deployment = ?", [deployment], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        row.map(|(s, i)| Ok((json(&s)?, json(&i)?))).transpose()
    }

    /// The scans' counts of a service's deployments, by deployment.
    pub fn scan_summaries(&self, service: &str) -> Result<HashMap<String, crate::model::ScanSummary>> {
        let rows: Vec<(String, String)> = self.db.query("SELECT deployment, summary FROM deploy_scans WHERE service = ?", [service], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.into_iter().map(|(d, s)| Ok((d, json(&s)?))).collect()
    }

    /// A failed deployment's explanation, once one was asked.
    pub fn explanation(&self, deployment: &str) -> Result<Option<crate::explain::Explanation>> {
        let row: Option<Option<String>> = self.db.query_row("SELECT explanation FROM deployments WHERE id = ?", [deployment], |r| r.get(0)).optional()?;
        Ok(row.flatten().and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn set_explanation(&self, deployment: &str, e: &crate::explain::Explanation) -> Result<()> {
        let body = serde_json::to_string(e).map_err(|e| Error::Internal(e.to_string()))?;
        self.execute("UPDATE deployments SET explanation = ? WHERE id = ?", params![body, deployment])?;
        Ok(())
    }

    pub fn set_secrets_digest(&self, deployment: &str, digest: &str) -> Result<()> {
        self.execute("INSERT INTO deploy_secrets (deployment, digest) VALUES (?, ?) ON CONFLICT (deployment) DO UPDATE SET digest = excluded.digest", params![deployment, digest])?;
        Ok(())
    }

    pub fn secrets_digest(&self, deployment: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT digest FROM deploy_secrets WHERE deployment = ?", [deployment], |r| r.get(0)).optional()?)
    }

    /// The settings' and variables' hash a deployment must go live with ([`NewDeployment::expect_vars`]).
    pub fn expect_vars(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT vars_hash FROM deploy_expect WHERE deployment = ?", [id], |r| r.get(0)).optional()?)
    }

    pub fn no_cache(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM deploy_no_cache WHERE deployment = ?", [id], |_| Ok(())).optional()?.is_some())
    }

    /// The namespace of the service's BuildKit cache mounts (`apps_build::isolate_caches`): a
    /// secret, made on its first build; `fresh` makes a new one (an empty cache from then on).
    pub fn build_cache(&self, service: &str, fresh: bool) -> Result<String> {
        let new = crate::model::random(16);
        self.write(|c| {
            let sql = if fresh { "UPDATE services SET build_cache = ? WHERE id = ?" } else { "UPDATE services SET build_cache = ? WHERE id = ? AND build_cache IS NULL" };
            c.execute(sql, [&new, service])?;
            c.query_row("SELECT build_cache FROM services WHERE id = ?", [service], |r| r.get::<_, Option<String>>(0))
        })?
        .ok_or_else(|| Error::NotFound(format!("no service {service}")))
    }

    pub fn no_traffic(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM deploy_no_traffic WHERE deployment = ?", [id], |_| Ok(())).optional()?.is_some())
    }

    pub fn set_status(&self, id: &str, from: &[DeployStatus], to: DeployStatus, error: Option<&str>) -> Result<bool> {
        let now = self.now()?;
        let froms: Vec<&str> = from.iter().map(|s| s.as_str()).collect();
        self.write(|c| {
            let cur: Option<String> = c.query_row("SELECT status FROM deployments WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let Some(cur) = cur else { return Ok(false) };
            if !froms.contains(&cur.as_str()) {
                return Ok(false);
            }
            let finished = (!to.pending()).then_some(now);
            let started = matches!(to, DeployStatus::Building | DeployStatus::Deploying).then_some(now);
            c.execute(
                "UPDATE deployments SET status = ?, error = COALESCE(?, error), finished_at = COALESCE(?, finished_at), started_at = COALESCE(started_at, ?) WHERE id = ?",
                params![to.as_str(), error, finished, started, id],
            )?;
            Ok(true)
        })
    }

    /// A deploy `deploying` → `ready` (built and healthy beside the live one) with its
    /// `deploy.ready` event, in one transaction: whoever sees it ready sees the event.
    pub fn set_ready(&self, id: &str, service: &str, env: &str, data: &serde_json::Value) -> Result<bool> {
        let now = self.now()?;
        self.write(|c| {
            let cur: Option<String> = c.query_row("SELECT status FROM deployments WHERE id = ?", [id], |r| r.get(0)).optional()?;
            if cur.as_deref() != Some(DeployStatus::Deploying.as_str()) {
                return Ok(false);
            }
            c.execute("UPDATE deployments SET status = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?", params![DeployStatus::Ready.as_str(), (!DeployStatus::Ready.pending()).then_some(now), id])?;
            insert_event(c, now, "deploy.ready", service, env, Some(id), data)?;
            Ok(true)
        })
    }

    /// What a deployment's build was made from ([`crate::deploy`]'s `build_key`).
    pub fn set_build_key(&self, id: &str, key: &str) -> Result<()> {
        self.execute("UPDATE deployments SET build_key = ? WHERE id = ?", [key, id])?;
        Ok(())
    }

    /// The newest kept image this project built from `key`, and the deployment that built it.
    pub fn built_image(&self, project: &str, key: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT d.id, d.image FROM deployments d JOIN services s ON s.id = d.service WHERE s.project = ? AND d.build_key = ? AND d.image IS NOT NULL AND d.pruned_at IS NULL ORDER BY d.created_at DESC LIMIT 1",
                [project, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn set_built(&self, id: &str, image: &str, plan: Option<&serde_json::Value>, run: Option<&Run>) -> Result<()> {
        self.write(|c| {
            c.execute("UPDATE deployments SET image = ?, plan = COALESCE(?, plan) WHERE id = ?", params![image, plan.map(to_json), id])?;
            if let Some(run) = run {
                c.execute("UPDATE deployments SET run = ? WHERE id = ?", params![to_json(run), id])?;
            }
            Ok(())
        })
    }

    pub fn set_ready_ms(&self, id: &str, ms: i64) -> Result<()> {
        self.execute("UPDATE deployments SET ready_ms = ? WHERE id = ?", params![ms, id])?;
        Ok(())
    }

    // ── variables ──

    fn aad(service: &str, env: &str, name: &str) -> String {
        format!("{service}/{env}/{name}")
    }

    /// `env`'s own variables as `deployment` went live with them, and which were sealed, sealed
    /// under it (what a rollback to it restores; stored by [`Store::switch_active`]).
    pub fn seal_snapshot(&self, deployment: &str, service: &str, env: &str) -> Result<String> {
        let snap = Snapshot { vars: self.variables(service, env)?, sealed: self.sealed_variables(service, env)?, makers: self.variable_makers(service, env)?, project: Some(self.service(service)?.project) };
        Ok(self.sealer.seal(&format!("snapshot:{deployment}"), &serde_json::to_string(&snap).expect("JSON")))
    }

    pub fn snapshot(&self, deployment: &str) -> Result<Option<Snapshot>> {
        let row: Option<String> = self.db.query_row("SELECT sealed FROM deploy_vars WHERE deployment = ?", [deployment], |r| r.get(0)).optional()?;
        row.map(|s| {
            let json = self.sealer.open(&format!("snapshot:{deployment}"), &s)?;
            // Before sealed variables, a snapshot was the map alone.
            Ok(serde_json::from_str(&json).or_else(|_| serde_json::from_str(&json).map(|vars| Snapshot { vars, ..Default::default() })).unwrap_or_default())
        })
        .transpose()
    }

    pub fn variables(&self, service: &str, env: &str) -> Result<BTreeMap<String, String>> {
        let rows: Vec<(String, String)> =
            self.db.query("SELECT name, sealed FROM variables WHERE service = ? AND env = ? AND moved = 0 ORDER BY name", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.into_iter().map(|(n, s)| Ok((n.clone(), self.sealer.open(&Self::aad(service, env, &n), &s)?))).collect()
    }

    /// `env`'s variables that are `roll://` references, and what each names, by name: read from
    /// beside the values, never opening one (roll secrets' reach).
    pub fn variable_references(&self, service: &str, env: &str) -> Result<BTreeMap<String, String>> {
        Ok(self.db.query("SELECT name, reference FROM variables WHERE service = ? AND env = ? AND moved = 0 AND reference IS NOT NULL AND reference <> ''", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// Marks the variables set before references were kept beside them: each is opened once, here.
    /// Runs at every open and finds nothing after the first. One that doesn't open stays unmarked
    /// (its deploys fail on it anyway); a value changed meanwhile keeps the mark its write made.
    fn mark_references(&self) -> Result<()> {
        let rows: Vec<(String, String, String, String)> =
            self.db.query("SELECT service, env, name, sealed FROM variables WHERE reference IS NULL", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        for (service, env, name, sealed) in rows {
            let reference = match self.sealer.open(&Self::aad(&service, &env, &name), &sealed) {
                Ok(v) => reference_of(&v),
                Err(e) => {
                    tracing::warn!(%service, %env, variable = %name, "marking a variable's reference: {e}");
                    continue;
                }
            };
            self.execute(
                "UPDATE variables SET reference = ? WHERE service = ? AND env = ? AND name = ? AND sealed = ? AND reference IS NULL",
                params![reference, service, env, name, sealed],
            )?;
        }
        Ok(())
    }

    /// The names of `env`'s sealed variables: set and run with, never shown again.
    pub fn sealed_variables(&self, service: &str, env: &str) -> Result<BTreeSet<String>> {
        Ok(self.db.query("SELECT name FROM variables WHERE service = ? AND env = ? AND moved = 0 AND write_only = 1", [service, env], |r| r.get(0))?.into_iter().collect())
    }

    /// Set, then unset, then seal (`seal`: names set here or kept). A sealed variable a new
    /// value replaces stays sealed: nothing unseals one.
    pub fn change_variables(&self, service: &str, env: &str, set: &BTreeMap<String, String>, unset: &[String], seal: &BTreeSet<String>) -> Result<()> {
        self.change_variables_made(service, env, set, unset, seal, &BTreeMap::new())
    }

    /// [`Store::change_variables`], with the makers of `set`'s references into other environments
    /// (a variable set without one has none from now on).
    pub fn change_variables_made(&self, service: &str, env: &str, set: &BTreeMap<String, String>, unset: &[String], seal: &BTreeSet<String>, makers: &BTreeMap<String, String>) -> Result<()> {
        let sealed: Vec<(String, String, String)> = set.iter().map(|(k, v)| (k.clone(), self.sealer.seal(&Self::aad(service, env, k), v), reference_of(v))).collect();
        self.write(|c| {
            // Changed variables: a caller roll secrets refused moving them is asked again.
            c.execute("DELETE FROM move_refusals WHERE service = ? AND env = ?", [service, env])?;
            for n in unset.iter().chain(set.keys()) {
                c.execute("DELETE FROM variable_makers WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
                c.execute("DELETE FROM variable_bind_tries WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
            }
            for (n, m) in makers {
                c.execute("INSERT INTO variable_makers (service, env, name, maker) VALUES (?, ?, ?, ?)", [service, env, n, m])?;
            }
            for n in unset {
                c.execute("DELETE FROM variables WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
            }
            for (n, s, r) in &sealed {
                c.execute(
                    "INSERT INTO variables (service, env, name, sealed, reference) VALUES (?, ?, ?, ?, ?) ON CONFLICT (service, env, name) DO UPDATE SET sealed = excluded.sealed, reference = excluded.reference, moved = 0",
                    [service, env, n, s, r],
                )?;
            }
            for n in seal {
                c.execute("UPDATE variables SET write_only = 1 WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
            }
            Ok(())
        })
    }

    /// `set`, every one sealed, unless `env` has any of `names` already (one moved to roll secrets
    /// too: never written over): in one write, so two callers at once never make two sets (a
    /// template environment's passwords). Whether it set them.
    pub fn seed_variables(&self, service: &str, env: &str, names: &[&str], set: &BTreeMap<String, String>) -> Result<bool> {
        let sealed: Vec<(String, String, String)> = set.iter().map(|(k, v)| (k.clone(), self.sealer.seal(&Self::aad(service, env, k), v), reference_of(v))).collect();
        self.write(|c| {
            for n in names {
                if c.query_row("SELECT 1 FROM variables WHERE service = ? AND env = ? AND name = ?", [service, env, n], |_| Ok(())).optional()?.is_some() {
                    return Ok(false);
                }
            }
            for (n, s, r) in &sealed {
                c.execute(
                    "INSERT INTO variables (service, env, name, sealed, reference, write_only) VALUES (?, ?, ?, ?, ?, 1) ON CONFLICT (service, env, name) DO UPDATE SET sealed = excluded.sealed, reference = excluded.reference, moved = 0, write_only = 1",
                    [service, env, n, s, r],
                )?;
            }
            Ok(true)
        })
    }

    /// Where `env`'s variables live ([`EnvStore`]); None: roll apps' own.
    pub fn env_store(&self, service: &str, env: &str) -> Result<Option<EnvStore>> {
        let row = self.db.query_row(
            "SELECT state, names, request, seq, by, at FROM env_stores WHERE service = ? AND env = ?",
            [service, env],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?)),
        );
        Ok(row.optional()?.map(|(state, names, request, seq, by, at)| EnvStore { state: EnvStoreState::parse(&state), names: serde_json::from_str(&names).unwrap_or_default(), request, seq, by, at }))
    }

    /// `names` written into the service's folder (`seq`, roll secrets' change) or asked for
    /// (`request`): written, they're marked moved (read by nothing, kept until a deploy resolves
    /// from the folder); asked for, they stay as they are until the request is applied.
    pub fn start_move(&self, service: &str, env: &str, names: &[String], seq: Option<i64>, request: Option<&str>, by: &str) -> Result<()> {
        let now = self.now()?;
        let state = if request.is_some() { EnvStoreState::Requested } else { EnvStoreState::Moved };
        let json = serde_json::to_string(names).unwrap_or_default();
        self.write(|c| {
            c.execute(
                "INSERT INTO env_stores (service, env, state, names, request, seq, by, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (service, env) DO UPDATE SET state = excluded.state, names = excluded.names, request = excluded.request, seq = excluded.seq, by = excluded.by, at = excluded.at",
                params![service, env, state.as_str(), json, request, seq, by, now],
            )?;
            if state == EnvStoreState::Moved {
                for n in names {
                    c.execute("UPDATE variables SET moved = 1 WHERE service = ? AND env = ? AND name = ?", [service, env, n])?;
                }
            }
            Ok(())
        })
    }

    /// A move's change request was applied: its names are moved now.
    pub fn move_applied(&self, service: &str, env: &str) -> Result<()> {
        self.write(|c| {
            let names: Option<String> = c.query_row("SELECT names FROM env_stores WHERE service = ? AND env = ? AND state = 'requested'", [service, env], |r| r.get(0)).optional()?;
            let Some(names) = names else { return Ok(()) };
            c.execute("UPDATE env_stores SET state = 'moved' WHERE service = ? AND env = ?", [service, env])?;
            for n in serde_json::from_str::<Vec<String>>(&names).unwrap_or_default() {
                c.execute("UPDATE variables SET moved = 1 WHERE service = ? AND env = ? AND name = ?", [service, env, &n])?;
            }
            Ok(())
        })
    }

    /// A deploy resolved from the folder: the moved rows (the old sealed copies) go, and the
    /// environment's plain variables are written there from now on. True when this confirmed it.
    pub fn confirm_move(&self, service: &str, env: &str) -> Result<bool> {
        self.write(|c| {
            let n = c.execute("UPDATE env_stores SET state = 'folder' WHERE service = ? AND env = ? AND state = 'moved'", [service, env])?;
            if n > 0 {
                c.execute("DELETE FROM variables WHERE service = ? AND env = ? AND moved = 1", [service, env])?;
            }
            Ok(n > 0)
        })
    }

    /// A move's change request ended without being applied (closed, declined): roll apps' own
    /// again, and deploys don't ask again (`POST …/variables/move` does).
    pub fn decline_move(&self, service: &str, env: &str) -> Result<()> {
        self.execute("UPDATE env_stores SET state = 'declined' WHERE service = ? AND env = ? AND state = 'requested'", [service, env])?;
        Ok(())
    }

    /// roll secrets refused `caller` moving `env`'s variables: its deploys don't ask again until
    /// they change ([`Store::change_variables_made`]) or a move is asked for.
    pub fn refuse_move(&self, service: &str, env: &str, caller: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("INSERT INTO move_refusals (service, env, caller, at) VALUES (?, ?, ?, ?) ON CONFLICT (service, env, caller) DO UPDATE SET at = excluded.at", params![service, env, caller, now])?;
        Ok(())
    }

    /// Whether `caller` was refused moving `env`'s variables as they are now.
    pub fn refused_move(&self, service: &str, env: &str, caller: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM move_refusals WHERE service = ? AND env = ? AND caller = ?", [service, env, caller], |_| Ok(())).optional()?.is_some())
    }

    /// A move was asked for: every refusal of `env` is forgotten.
    pub fn clear_move_refusals(&self, service: &str, env: &str) -> Result<()> {
        self.execute("DELETE FROM move_refusals WHERE service = ? AND env = ?", [service, env])?;
        Ok(())
    }

    /// Who chose each of an environment's `roll://` references (roll secrets' maker), by variable.
    pub fn variable_makers(&self, service: &str, env: &str) -> Result<BTreeMap<String, String>> {
        Ok(self.db.query("SELECT name, maker FROM variable_makers WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// Keep `maker` for variable `name` while it still holds `reference` and has none (a reference
    /// kept before roll apps bound its own environment's, bound as who last set it): whether it
    /// was kept. A write in between (a new value, or a maker of its own) wins.
    pub fn keep_variable_maker(&self, service: &str, env: &str, name: &str, reference: &str, maker: &str) -> Result<bool> {
        let n = self.execute(
            "INSERT INTO variable_makers (service, env, name, maker) SELECT ?, ?, ?, ? WHERE EXISTS (SELECT 1 FROM variables WHERE service = ? AND env = ? AND name = ? AND reference = ?) ON CONFLICT (service, env, name) DO NOTHING",
            params![service, env, name, maker, service, env, name, reference],
        )?;
        Ok(n > 0)
    }

    /// Who set variable `name` of `env` last, by the audit log: the actor of the newest
    /// `audit.variables*` entry that sets or unsets it, when that entry is a `PATCH …/variables`
    /// (`audit.variables`) or a rollback's restore (`audit.variables.restored`: who rolled back
    /// chose to put it back). None when the log names none (kept 90 days), or the newest is another
    /// kind of write (a move).
    pub fn variable_setter(&self, service: &str, env: &str, name: &str) -> Result<Option<String>> {
        let rows: Vec<(String, String)> = self.db.query("SELECT kind, data FROM events WHERE service = ? AND env = ? AND kind LIKE 'audit.variables%' ORDER BY seq DESC LIMIT 1000", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?;
        for (kind, data) in rows {
            let Ok(d) = serde_json::from_str::<serde_json::Value>(&data) else { continue };
            let names = |k: &str| d[k].as_array().is_some_and(|a| a.iter().any(|n| n.as_str() == Some(name)));
            if !(names("set") || names("unset")) {
                continue;
            }
            return Ok(matches!(kind.as_str(), "audit.variables" | "audit.variables.restored").then(|| d["actor"].as_str().map(str::to_string)).flatten());
        }
        Ok(None)
    }

    /// The references of `env` its deploys couldn't bind ([`Store::note_bind_tried`]), by variable.
    pub fn bind_tried(&self, service: &str, env: &str) -> Result<BTreeMap<String, String>> {
        Ok(self.db.query("SELECT name, reference FROM variable_bind_tries WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// Variable `name` of `env`, holding `reference` with no maker, couldn't be bound to who set
    /// it: not tried again until it's written ([`Store::change_variables_made`]).
    pub fn note_bind_tried(&self, service: &str, env: &str, name: &str, reference: &str) -> Result<()> {
        self.execute(
            "INSERT INTO variable_bind_tries (service, env, name, reference) VALUES (?, ?, ?, ?) ON CONFLICT (service, env, name) DO UPDATE SET reference = excluded.reference",
            params![service, env, name, reference],
        )?;
        Ok(())
    }

    /// The environment's `roll://` references with no maker: `(name, reference)`.
    pub fn unbound_references(&self, service: &str, env: &str) -> Result<Vec<(String, String)>> {
        Ok(self.db.query(
            "SELECT v.name, v.reference FROM variables v WHERE v.service = ? AND v.env = ? AND v.reference != '' AND NOT EXISTS (SELECT 1 FROM variable_makers m WHERE m.service = v.service AND m.env = v.env AND m.name = v.name) ORDER BY v.name",
            [service, env],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// When a same-environment reference with no maker stops resolving (unix ms):
    /// [`UNBOUND_REF_WINDOW_MS`] after the first start that bound them (`state`'s
    /// `unbound-refs-since`).
    pub fn unbound_refs_until(&self) -> Result<i64> {
        let since = self.get_state("unbound-refs-since")?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(since + UNBOUND_REF_WINDOW_MS)
    }

    // ── links ──

    pub fn links(&self, service: &str) -> Result<Vec<(LinkKind, String, String)>> {
        Ok(self.links_minted(service)?.into_iter().map(|(k, r, p, _)| (k, r, p)).collect())
    }

    /// A service's links, with the credentials each made for itself (opened), if any.
    pub fn links_minted(&self, service: &str) -> Result<Vec<LinkRow>> {
        let rows: Vec<(String, String, String, Option<String>)> =
            self.db.query("SELECT kind, ref, prefix, minted FROM links WHERE service = ? ORDER BY kind, ref", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.into_iter()
            .map(|(k, r, p, m)| {
                let minted = m.map(|m| self.sealer.open(&format!("link:{service}:{k}:{r}"), &m)).transpose()?.and_then(|j| serde_json::from_str(&j).ok());
                Ok((LinkKind::parse(&k)?, r, p, minted))
            })
            .collect()
    }

    /// Make or update a link. A credential the link already has stays (two requests making it
    /// at once both minted one; the first stored wins): whether `minted` is the one it keeps.
    /// `seen`: the service's other links (kind, ref, prefix) the caller checked this one's names
    /// against; a link added or changed since is a 409 to try again, so two links giving one
    /// name at once can't both pass that check (review 34, nit 1; refused as stale).
    #[allow(clippy::too_many_arguments)]
    pub fn put_link(&self, service: &str, kind: LinkKind, r#ref: &str, prefix: &str, minted: Option<&crate::integrations::Minted>, options: &str, seen: &[(LinkKind, String, String)]) -> Result<bool> {
        let sealed = minted.map(|m| self.sealer.seal(&format!("link:{service}:{}:{ref}", kind.as_str()), &serde_json::to_string(m).expect("JSON")));
        self.write(|c| {
            let now: Vec<(String, String, String)> = c.query("SELECT kind, ref, prefix FROM links WHERE service = ? AND NOT (kind = ? AND ref = ?) ORDER BY kind, ref", [service, kind.as_str(), r#ref], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let same = now.len() == seen.len() && now.iter().zip(seen).all(|((k, r, p), (sk, sr, sp))| k == sk.as_str() && r == sr && p == sp);
            if !same {
                return Err(Error::Refused(Code::Stale, "another link of this service changed meanwhile: try again".into()));
            }
            // The options go with the credential the link keeps.
            c.execute(
                "INSERT INTO links (service, kind, ref, prefix, minted, options) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service, kind, ref) DO UPDATE SET prefix = excluded.prefix, options = CASE WHEN links.minted IS NULL THEN excluded.options ELSE links.options END, minted = COALESCE(links.minted, excluded.minted)",
                params![service, kind.as_str(), r#ref, prefix, sealed, options],
            )?;
            let kept: Option<String> = c.query_row("SELECT minted FROM links WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref], |r| r.get(0))?;
            Ok(sealed.is_none() || kept == sealed)
        })
    }

    /// A link's credential swapped for one made with other options, if it still has the one
    /// whose handles are `was` (a compare-and-swap: two changes at once can't both replace it).
    /// `was`, to revoke now ([`Store::owe_revocation`]).
    pub fn swap_link_minted(&self, service: &str, kind: LinkKind, r#ref: &str, was: &str, minted: &crate::integrations::Minted, options: &str) -> Result<Revocation> {
        let at = self.now()?;
        let aad = format!("link:{service}:{}:{ref}", kind.as_str());
        let sealed = self.sealer.seal(&aad, &serde_json::to_string(minted).expect("JSON"));
        self.write(|c| {
            let now: Option<Option<String>> = c.query_row("SELECT minted FROM links WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref], |r| r.get(0)).optional()?;
            let kept = now.flatten().map(|s| self.sealer.open(&aad, &s)).transpose()?.and_then(|j| serde_json::from_str::<crate::integrations::Minted>(&j).ok()).map(|m| m.kept);
            // Refused inside the write, so an audit entry riding on it isn't committed.
            if kept.as_deref() != Some(was) {
                return Err(Error::Refused(Code::Stale, "the link changed meanwhile: try again".into()));
            }
            c.execute("UPDATE links SET minted = ?, options = ? WHERE service = ? AND kind = ? AND ref = ?", params![sealed, options, service, kind.as_str(), r#ref])?;
            self.owe(c, service, kind, r#ref, was, at)
        })
    }

    /// Each of a service's links' options (JSON), by kind and ref.
    pub fn link_options(&self, service: &str) -> Result<std::collections::HashMap<(String, String), String>> {
        Ok(self.db.query("SELECT kind, ref, COALESCE(options, '{}') FROM links WHERE service = ?", [service], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?.into_iter().collect())
    }

    /// How many services link a resource of `kind` named by any of `refs` (its id, its name).
    pub fn links_to(&self, kind: LinkKind, refs: &[&str]) -> Result<usize> {
        let mut n = 0usize;
        for r in refs {
            n += self.db.query_row("SELECT COUNT(*) FROM links WHERE kind = ? AND ref = ?", [kind.as_str(), r], |x| x.get::<_, i64>(0))? as usize;
        }
        Ok(n)
    }

    /// Every link to a resource that's gone (a service being deleted): how many there were.
    pub fn delete_links_to(&self, kind: LinkKind, r#ref: &str) -> Result<usize> {
        Ok(self.execute("DELETE FROM links WHERE kind = ? AND ref = ?", [kind.as_str(), r#ref])?)
    }

    /// Unlink: the credential the link made for itself, if it has one, to revoke now
    /// ([`Store::owe_revocation`]).
    pub fn delete_link(&self, service: &str, kind: LinkKind, r#ref: &str) -> Result<Option<Revocation>> {
        let at = self.now()?;
        self.write(|c| {
            let kept = self.link_kept(c, service, kind, r#ref)?;
            // Its keys left every folder before the unlink (`Apps::unlink_from_folders`).
            c.execute("DELETE FROM link_keys WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref])?;
            if c.execute("DELETE FROM links WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref])? == 0 {
                return Err(Error::NotFound(format!("service {service} has no {} link {ref:?}", kind.as_str())));
            }
            // A Postgres' saved queries, their links, versions and kept results, and everyone's
            // history on it go with it: linking it again starts empty (review 30).
            if kind == LinkKind::Postgres {
                let source = format!("pg:{ref}");
                c.execute("DELETE FROM query_links WHERE saved IN (SELECT id FROM saved_queries WHERE service = ? AND source = ?)", [service, source.as_str()])?;
                for t in ["query_results", "saved_query_versions", "saved_queries", "query_history"] {
                    c.execute(&format!("DELETE FROM {t} WHERE service = ? AND source = ?"), [service, source.as_str()])?;
                }
            }
            kept.map(|k| self.owe(c, service, kind, r#ref, &k, at)).transpose()
        })
    }

    /// The keys each of `env`'s links put in the service's roll secrets folder ([`LinkKeys`]).
    pub fn link_keys(&self, service: &str, env: &str) -> Result<BTreeMap<(LinkKind, String), LinkKeys>> {
        let rows: Vec<(String, String, LinkKeys)> = self.db.query("SELECT kind, ref, names, request, refused FROM link_keys WHERE service = ? AND env = ?", [service, env], |r| {
            let names: String = r.get(2)?;
            Ok((r.get(0)?, r.get(1)?, LinkKeys { names: serde_json::from_str(&names).unwrap_or_default(), request: r.get(3)?, refused: r.get(4)? }))
        })?;
        Ok(rows.into_iter().filter_map(|(k, r, keys)| Some(((LinkKind::parse(&k).ok()?, r), keys))).collect())
    }

    /// When a link's [`LinkKeys`] last changed in each environment (unix ms, the database's
    /// clock): a deploy there made after that read its keys from roll secrets.
    pub fn link_keys_at(&self, service: &str, kind: LinkKind, r#ref: &str) -> Result<BTreeMap<String, i64>> {
        Ok(self.db.query("SELECT env, at FROM link_keys WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// Whether a link's keys are in the service's folder in any environment (or were asked for).
    pub fn link_keys_anywhere(&self, service: &str, kind: LinkKind, r#ref: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM link_keys WHERE service = ? AND kind = ? AND ref = ? AND (names <> '[]' OR request IS NOT NULL)", [service, kind.as_str(), r#ref], |r| r.get::<_, i64>(0))? > 0)
    }

    /// A link's [`LinkKeys`] in `env` kept; nothing to keep (no name, no request, no refusal)
    /// deletes them.
    /// The link keys moves left in the folders of projects the service left, by project and
    /// environment: what its next move or delete tries to delete again.
    pub fn left_link_keys(&self, service: &str) -> Result<Vec<LeftKeys>> {
        let rows: Vec<LeftRow> = self.db.query(&format!("SELECT {LEFT_COLS} FROM left_link_keys WHERE service = ? ORDER BY at"), [service], left_row)?;
        Ok(group_left(rows))
    }

    /// Up to `limit` environments' left link keys whose maker is known and whose retry is due,
    /// each claimed in the same write until [`LEFT_KEYS_RETRY_MS`] from now (so one node tries
    /// it): the prune sweep's retry, the service purged or not.
    pub fn claim_left_link_keys(&self, limit: usize) -> Result<Vec<LeftKeys>> {
        let now = self.now()?;
        self.write(|c| {
            let due: Vec<(String, String, String)> = c.query(
                "SELECT DISTINCT service, project, env FROM left_link_keys WHERE maker IS NOT NULL AND next_at <= ? ORDER BY service, project, env LIMIT ?",
                params![now, limit as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            let mut rows = Vec::new();
            for (service, project, env) in &due {
                c.execute("UPDATE left_link_keys SET next_at = ? WHERE service = ? AND project = ? AND env = ?", params![now + LEFT_KEYS_RETRY_MS, service, project, env])?;
                rows.extend(c.query(&format!("SELECT {LEFT_COLS} FROM left_link_keys WHERE service = ? AND project = ? AND env = ? ORDER BY at"), params![service, project, env], left_row)?);
            }
            Ok(group_left(rows))
        })
    }

    /// The link keys left in `project`'s folder of `env` are gone (deleted, or not there any more).
    pub fn drop_left_link_keys(&self, service: &str, project: &str, env: &str) -> Result<()> {
        self.execute("DELETE FROM left_link_keys WHERE service = ? AND project = ? AND env = ?", [service, project, env])?;
        Ok(())
    }

    /// The link keys left in `project`'s folder of `env` stayed again, `why` (no value): tried
    /// again by the prune sweep after [`LEFT_KEYS_RETRY_MS`].
    pub fn keep_left_link_keys(&self, service: &str, project: &str, env: &str, why: &str) -> Result<()> {
        let now = self.now()?;
        self.execute("UPDATE left_link_keys SET why = ?, next_at = ? WHERE service = ? AND project = ? AND env = ?", params![why, now + LEFT_KEYS_RETRY_MS, service, project, env])?;
        Ok(())
    }

    pub fn put_link_keys(&self, service: &str, env: &str, kind: LinkKind, r#ref: &str, keys: &LinkKeys) -> Result<()> {
        if keys.names.is_empty() && keys.request.is_none() && keys.refused.is_none() {
            self.execute("DELETE FROM link_keys WHERE service = ? AND env = ? AND kind = ? AND ref = ?", [service, env, kind.as_str(), r#ref])?;
            return Ok(());
        }
        let now = self.now()?;
        let names = serde_json::to_string(&keys.names).unwrap_or_else(|_| "[]".into());
        self.execute(
            "INSERT INTO link_keys (service, env, kind, ref, names, request, refused, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (service, env, kind, ref) DO UPDATE SET names = excluded.names, request = excluded.request, refused = excluded.refused, at = excluded.at",
            params![service, env, kind.as_str(), r#ref, names, keys.request, keys.refused, now],
        )?;
        Ok(())
    }

    /// The link's credential now, opened, inside a write: its `kept`, if it has one.
    fn link_kept(&self, c: &code_sql::Conn<'_>, service: &str, kind: LinkKind, r#ref: &str) -> Result<Option<String>> {
        let aad = format!("link:{service}:{}:{ref}", kind.as_str());
        let now: Option<Option<String>> = c.query_row("SELECT minted FROM links WHERE service = ? AND kind = ? AND ref = ?", [service, kind.as_str(), r#ref], |r| r.get(0)).optional()?;
        Ok(now.flatten().map(|s| self.sealer.open(&aad, &s)).transpose()?.and_then(|j| serde_json::from_str::<crate::integrations::Minted>(&j).ok()).map(|m| m.kept))
    }

    fn revocation_row(&self, service: &str, kind: LinkKind, r#ref: &str, kept: &str) -> (String, String) {
        let hash = Sha256::digest(kept.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        (hash, self.sealer.seal(&format!("link-revoke:{service}:{}:{ref}", kind.as_str()), kept))
    }

    /// `kept` waits to be revoked, whatever runs: its link is gone, or never kept it. Written with
    /// what drops the link, and claimed by the caller, who revokes it now
    /// ([`Apps::revoke_owed`](crate::Apps::revoke_owed)); what fails, or a node that ends before it
    /// did, leaves it to the pass.
    fn owe(&self, c: &code_sql::Conn<'_>, service: &str, kind: LinkKind, r#ref: &str, kept: &str, now: i64) -> Result<Revocation> {
        let (hash, sealed) = self.revocation_row(service, kind, r#ref, kept);
        c.execute(
            "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until, claimed_at, project) VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6, (SELECT project FROM services WHERE id = ?1)) \
             ON CONFLICT (service, kind, ref, hash) DO UPDATE SET since = 0, until = 0, deadline = NULL, windows = NULL, next_at = 0, claimed_at = excluded.claimed_at, project = excluded.project",
            params![service, kind.as_str(), r#ref, hash, sealed, now],
        )?;
        Ok(Revocation { service: service.into(), kind, r#ref: r#ref.into(), hash, kept: Some(kept.into()), since: 0, until: 0, deadline: None, windows: BTreeMap::new() })
    }

    /// [`Store::owe`] by itself: the credential of a link whose service is being deleted for good.
    pub fn owe_revocation(&self, service: &str, kind: LinkKind, r#ref: &str, kept: &str) -> Result<Revocation> {
        let at = self.now()?;
        self.write(|c| self.owe(c, service, kind, r#ref, kept, at))
    }

    /// The same of one just made that its link didn't take (the write failed, or another request's
    /// came first). None: the link has it after all, as a write whose answer was lost may be done.
    pub fn owe_unless_linked(&self, service: &str, kind: LinkKind, r#ref: &str, kept: &str) -> Result<Option<Revocation>> {
        let at = self.now()?;
        self.write(|c| match self.link_kept(c, service, kind, r#ref)?.as_deref() == Some(kept) {
            true => Ok(None),
            false => self.owe(c, service, kind, r#ref, kept, at).map(Some),
        })
    }

    /// A rotation: the link's credential `old` replaced by `new` if it still has `old` (a
    /// compare-and-swap), and `old` waiting to be revoked once no deployment made up to `until`
    /// runs, in the same transaction. False when the link has another credential now (or none).
    pub fn rotate_link_minted(&self, service: &str, kind: LinkKind, r#ref: &str, old: &str, new: &crate::integrations::Minted, until: i64) -> Result<()> {
        let sealed = self.sealer.seal(&format!("link:{service}:{}:{ref}", kind.as_str()), &serde_json::to_string(new).expect("JSON"));
        let (hash, kept) = self.revocation_row(service, kind, r#ref, old);
        self.write(|c| {
            // Refused inside the write, so an audit entry riding on it isn't committed.
            if self.link_kept(c, service, kind, r#ref)?.as_deref() != Some(old) {
                return Err(Error::Refused(Code::Stale, "the link changed meanwhile: try again".into()));
            }
            c.execute("UPDATE links SET minted = ? WHERE service = ? AND kind = ? AND ref = ?", params![sealed, service, kind.as_str(), r#ref])?;
            c.execute(
                "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until) VALUES (?, ?, ?, ?, ?, 0, ?) ON CONFLICT (service, kind, ref, hash) DO UPDATE SET until = excluded.until",
                params![service, kind.as_str(), r#ref, hash, kept, until],
            )?;
            Ok(())
        })
    }

    /// A rotation whose redeploy failed: the link's `old` credential back in place of `new` (if it
    /// still has `new`), `old` no longer waiting to be revoked, and `new` waiting instead for the
    /// deployments made in `window`, after its start and up to its end (those that went live with it). False
    /// when the link moved on meanwhile (rotated again, unlinked): then nothing changes.
    pub fn roll_back_link_minted(&self, service: &str, kind: LinkKind, r#ref: &str, old: &crate::integrations::Minted, new: &str, window: (i64, i64)) -> Result<bool> {
        let (since, until) = window;
        let sealed = self.sealer.seal(&format!("link:{service}:{}:{ref}", kind.as_str()), &serde_json::to_string(old).expect("JSON"));
        let (old_hash, _) = self.revocation_row(service, kind, r#ref, &old.kept);
        let (hash, kept) = self.revocation_row(service, kind, r#ref, new);
        self.write(|c| {
            if self.link_kept(c, service, kind, r#ref)?.as_deref() != Some(new) {
                return Ok(false);
            }
            c.execute("UPDATE links SET minted = ? WHERE service = ? AND kind = ? AND ref = ?", params![sealed, service, kind.as_str(), r#ref])?;
            c.execute("DELETE FROM link_revocations WHERE service = ? AND kind = ? AND ref = ? AND hash = ?", params![service, kind.as_str(), r#ref, old_hash])?;
            c.execute(
                "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (service, kind, ref, hash) DO NOTHING",
                params![service, kind.as_str(), r#ref, hash, kept, since, until],
            )?;
            Ok(true)
        })
    }

    /// The ids of the services (not deleted) that link `kind` `ref`.
    pub fn linking(&self, kind: LinkKind, r#ref: &str) -> Result<Vec<String>> {
        Ok(self.db.query(
            "SELECT s.id FROM links l JOIN services s ON s.id = l.service WHERE l.kind = ? AND l.ref = ? AND s.deleted_at IS NULL ORDER BY s.id",
            params![kind.as_str(), r#ref],
            |r| r.get(0),
        )?)
    }

    /// The names of the services other than `service` that link `kind` `ref` (a deleted one
    /// that could be restored reads the link again then).
    pub fn others_linking(&self, service: &str, kind: LinkKind, r#ref: &str) -> Result<Vec<String>> {
        Ok(self.db.query(
            "SELECT s.name FROM links l JOIN services s ON s.id = l.service WHERE l.kind = ? AND l.ref = ? AND l.service <> ? AND s.deleted_at IS NULL ORDER BY s.name",
            params![kind.as_str(), r#ref, service],
            |r| r.get(0),
        )?)
    }

    /// A rotation of the resource's own credential that a link hands out (a database's role;
    /// [`crate::integrations::Resources::rotate`]), done: `old` (what ends what logged in with the
    /// old one) waits until no deployment made up to `until` runs, as a rotated key does.
    pub fn rotated_held(&self, service: &str, kind: LinkKind, r#ref: &str, old: &str, until: i64) -> Result<()> {
        let (hash, kept) = self.revocation_row(service, kind, r#ref, old);
        self.execute(
            "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until) VALUES (?, ?, ?, ?, ?, 0, ?) ON CONFLICT (service, kind, ref, hash) DO UPDATE SET until = excluded.until",
            params![service, kind.as_str(), r#ref, hash, kept, until],
        )?;
        Ok(())
    }

    /// Such a rotation whose redeploy failed, the old one put back: `old` no longer waits, and
    /// `new` (what ends what logged in with the new one) waits for the deployments made in
    /// `window`, as [`Store::roll_back_link_minted`]'s does.
    pub fn rolled_back_held(&self, service: &str, kind: LinkKind, r#ref: &str, old: &str, new: &str, window: (i64, i64)) -> Result<()> {
        let (old_hash, _) = self.revocation_row(service, kind, r#ref, old);
        let (hash, kept) = self.revocation_row(service, kind, r#ref, new);
        self.write(|c| {
            c.execute("DELETE FROM link_revocations WHERE service = ? AND kind = ? AND ref = ? AND hash = ?", params![service, kind.as_str(), r#ref, old_hash])?;
            c.execute(
                "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (service, kind, ref, hash) DO NOTHING",
                params![service, kind.as_str(), r#ref, hash, kept, window.0, window.1],
            )?;
            Ok(())
        })
    }

    /// Every link credential waiting to be revoked whose next try is due at `now`, opened.
    pub fn link_revocations(&self, now: i64) -> Result<Vec<Revocation>> {
        self.revocation_rows("next_at <= ?", params![now])
    }

    /// A service's link credentials waiting to be revoked by a deadline at or before `by`, opened:
    /// what an environment's view warns of ([`crate::model::CredentialEnding`]).
    pub fn revocations_ending(&self, service: &str, by: i64) -> Result<Vec<Revocation>> {
        self.revocation_rows("service = ? AND deadline IS NOT NULL AND deadline <= ?", params![service, by])
    }

    fn revocation_rows(&self, filter: &str, p: impl code_sql::Params) -> Result<Vec<Revocation>> {
        type Row = (String, String, String, String, String, i64, i64, Option<i64>, Option<String>);
        let rows: Vec<Row> = self.db.query(
            &format!("SELECT service, kind, ref, hash, sealed, since, until, deadline, windows FROM link_revocations WHERE {filter} ORDER BY until"),
            p,
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
        )?;
        rows.into_iter()
            .map(|(service, k, r, hash, sealed, since, until, deadline, windows)| {
                // (One that doesn't open is no reason to leave the others: it fails by itself, and is said.)
                let kept = self.sealer.open(&format!("link-revoke:{service}:{k}:{r}"), &sealed).ok();
                let windows = windows.and_then(|w| serde_json::from_str(&w).ok()).unwrap_or_default();
                Ok(Revocation { kind: LinkKind::parse(&k)?, service, r#ref: r, hash, kept, since, until, deadline, windows })
            })
            .collect()
    }

    /// A link's own credential `old`, shared by every environment, handed over to roll secrets
    /// once each environment that used it has its own in the service's folder: the link keeps
    /// none (if it still has `old`: a compare-and-swap), and `old` waits to be revoked once no
    /// deployment made in its window runs (`windows`' end for an environment it names, else
    /// `until`), in the same write. No deadline: roll apps knows what holds it.
    pub fn retire_link_minted(&self, service: &str, kind: LinkKind, r#ref: &str, old: &str, until: i64, windows: &BTreeMap<String, i64>) -> Result<bool> {
        let (hash, kept) = self.revocation_row(service, kind, r#ref, old);
        let windows = serde_json::to_string(windows).expect("JSON");
        self.write(|c| {
            if self.link_kept(c, service, kind, r#ref)?.as_deref() != Some(old) {
                return Ok(false);
            }
            c.execute("UPDATE links SET minted = NULL, handed_over = 1 WHERE service = ? AND kind = ? AND ref = ?", params![service, kind.as_str(), r#ref])?;
            c.execute(
                "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until, deadline, windows) VALUES (?, ?, ?, ?, ?, 0, ?, NULL, ?) ON CONFLICT (service, kind, ref, hash) DO UPDATE SET until = excluded.until, deadline = NULL, windows = excluded.windows",
                params![service, kind.as_str(), r#ref, hash, kept, until, windows],
            )?;
            Ok(true)
        })
    }

    /// A credential roll secrets rotated for one environment's link keys (`kept`: what
    /// [`crate::rotate::Retire`] names): its previous version is retired once no deployment made
    /// up to `until` runs there, and at `deadline` (its grace's end) whatever runs.
    pub fn retire_after(&self, service: &str, kind: LinkKind, r#ref: &str, kept: &str, until: i64, deadline: i64) -> Result<()> {
        let (hash, sealed) = self.revocation_row(service, kind, r#ref, kept);
        self.execute(
            "INSERT INTO link_revocations (service, kind, ref, hash, sealed, since, until, deadline) VALUES (?, ?, ?, ?, ?, 0, ?, ?) ON CONFLICT (service, kind, ref, hash) DO UPDATE SET until = excluded.until, deadline = excluded.deadline",
            params![service, kind.as_str(), r#ref, hash, sealed, until, deadline],
        )?;
        Ok(())
    }

    /// A link that handed its credential over to roll secrets gets one of its own again, for an
    /// environment whose keys aren't in the folder (a new one, one whose move was refused):
    /// whether `minted` is the one it keeps (another request's may have come first).
    pub fn remint_link(&self, service: &str, kind: LinkKind, r#ref: &str, minted: &crate::integrations::Minted) -> Result<bool> {
        let sealed = self.sealer.seal(&format!("link:{service}:{}:{ref}", kind.as_str()), &serde_json::to_string(minted).expect("JSON"));
        Ok(self.execute("UPDATE links SET minted = ?, handed_over = 0 WHERE service = ? AND kind = ? AND ref = ? AND minted IS NULL", params![sealed, service, kind.as_str(), r#ref])? == 1)
    }

    /// A service's links whose shared credential went to roll secrets ([`Store::retire_link_minted`]).
    pub fn links_handed_over(&self, service: &str) -> Result<BTreeSet<(LinkKind, String)>> {
        let rows: Vec<(String, String)> = self.db.query("SELECT kind, ref FROM links WHERE service = ? AND handed_over = 1", [service], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.into_iter().filter_map(|(k, r)| Some((LinkKind::parse(&k).ok()?, r))).collect())
    }

    /// One pass's claim on a revocation (another's lapses after five minutes): whether it's this
    /// one's to revoke.
    pub fn claim_revocation(&self, r: &Revocation, now: i64) -> Result<bool> {
        Ok(self.execute(
            "UPDATE link_revocations SET claimed_at = ? WHERE service = ? AND kind = ? AND ref = ? AND hash = ? AND (claimed_at IS NULL OR claimed_at < ?)",
            params![now, r.service, r.kind.as_str(), r.r#ref, r.hash, now - 300_000],
        )? == 1)
    }

    /// A claimed revocation done (`ok`: the row goes), or failed at `now`: let go, tried again
    /// after a wait that doubles from ten seconds to an hour at most, and never given up. The
    /// first time it has been failing an hour, `link.revoke_failed` (in the same write): then
    /// how many tries it had, and whether its service is still there and its project's, for the
    /// caller to say so.
    pub fn finish_revocation(&self, r: &Revocation, ok: bool, now: i64) -> Result<Option<(i64, bool)>> {
        let key = params![r.service, r.kind.as_str(), r.r#ref, r.hash];
        if ok {
            self.execute("DELETE FROM link_revocations WHERE service = ? AND kind = ? AND ref = ? AND hash = ?", key)?;
            return Ok(None);
        }
        let at = self.now()?;
        self.write(|c| {
            let row: Option<(i64, Option<i64>, bool)> =
                c.query_row("SELECT tries, failing_since, reported FROM link_revocations WHERE service = ? AND kind = ? AND ref = ? AND hash = ?", key, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((tries, since, reported)) = row else { return Ok(None) };
            let (tries, since) = (tries + 1, since.unwrap_or(now));
            let wait = (10_000i64 << (tries - 1).clamp(0, 20)).min(3_600_000);
            let report = !reported && now - since >= 3_600_000;
            c.execute(
                "UPDATE link_revocations SET claimed_at = NULL, tries = ?, next_at = ?, failing_since = ?, reported = ? WHERE service = ? AND kind = ? AND ref = ? AND hash = ?",
                params![tries, now + wait, since, reported || report, r.service, r.kind.as_str(), r.r#ref, r.hash],
            )?;
            if !report {
                return Ok(None);
            }
            // Which link and how long, never the credential (nor the product's error, which
            // might echo it).
            let mut data = serde_json::json!({ "kind": r.kind.as_str(), "ref": r.r#ref, "tries": tries, "failing_since": since });
            // Its project's own once the service is deleted, as nobody hears of a deleted service's, or
            // moved to another project, whose people it doesn't concern.
            let whose: (Option<String>, bool) = c.query_row(
                "SELECT COALESCE(r.project, s.project), s.id IS NOT NULL AND s.deleted_at IS NULL AND s.project = COALESCE(r.project, s.project) FROM link_revocations r LEFT JOIN services s ON s.id = r.service WHERE r.service = ? AND r.kind = ? AND r.ref = ? AND r.hash = ?",
                key,
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let theirs = whose.1;
            match whose {
                (Some(project), false) => {
                    data["service"] = r.service.as_str().into();
                    data["project"] = project.as_str().into();
                    insert_event_of(c, at, "link.revoke_failed", Some(&project), "", "", None, &data)?;
                }
                _ => insert_event(c, at, "link.revoke_failed", &r.service, "", None, &data)?,
            }
            Ok(Some((tries, theirs)))
        })
    }

    /// A service's link credentials still waiting to be revoked, by link (kind, ref): how many.
    pub fn revocations_pending(&self, service: &str) -> Result<HashMap<(String, String), i64>> {
        let rows: Vec<(String, String, i64)> = self.db.query("SELECT kind, ref, COUNT(*) FROM link_revocations WHERE service = ? GROUP BY kind, ref", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.into_iter().map(|(k, r, n)| ((k, r), n)).collect())
    }

    /// A service's deployments made after `since` and up to `until` (unix ms): id, environment,
    /// status.
    pub fn deployments_made(&self, service: &str, since: i64, until: i64) -> Result<Vec<(String, String, DeployStatus)>> {
        let rows: Vec<(String, String, String)> =
            self.db.query("SELECT id, env, status FROM deployments WHERE service = ? AND created_at > ? AND created_at <= ?", params![service, since, until], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        // (One it can't read counts as still to go live.)
        Ok(rows.into_iter().map(|(id, env, st)| (id, env, DeployStatus::parse(&st).unwrap_or(DeployStatus::Queued))).collect())
    }

    // ── domains ──

    pub fn domains(&self, service: &str, env: &str) -> Result<Vec<Domain>> {
        Ok(self
            .db
            .query(&format!("SELECT {DOMAIN_COLS} FROM domains WHERE service = ? AND env = ? ORDER BY created_at, hostname"), [service, env], domain_row)?
            .into_iter()
            .map(|(_, _, d)| d)
            .collect())
    }

    /// The custom domains of a service (`env`: of one environment).
    pub fn custom_domains_of(&self, service: &str, env: Option<&str>) -> Result<Vec<String>> {
        Ok(match env {
            Some(e) => self.db.query("SELECT hostname FROM domains WHERE service = ? AND env = ? AND kind = 'custom'", [service, e], |r| r.get(0))?,
            None => self.db.query("SELECT hostname FROM domains WHERE service = ? AND kind = 'custom'", [service], |r| r.get(0))?,
        })
    }

    /// The service and environment a hostname is a custom domain of.
    /// A custom domain's redirect (`None`: it serves the environment).
    /// A project's preview domain.
    pub fn preview_domain(&self, project: &str) -> Result<Option<PreviewDomainRow>> {
        Ok(self
            .db
            .query_row("SELECT hostname, status, token, error, created_at FROM preview_domains WHERE project = ?", [project], |r| {
                Ok((r.get(0)?, DomainStatus::parse(&r.get::<_, String>(1)?), r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?)
    }

    /// Give `project` its preview domain (pending until verified), replacing one it had; a
    /// hostname another project's previews or any service's domain has is refused.
    pub fn set_preview_domain(&self, project: &str, host: &str) -> Result<()> {
        let (now, token) = (self.now()?, random(24));
        self.write(|c| {
            let other: Option<String> = c.query_row("SELECT project FROM preview_domains WHERE hostname = ?", [host], |r| r.get(0)).optional()?;
            if other.is_some_and(|p| p != project) || c.query_row("SELECT 1 FROM domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some() || c.query_row("SELECT 1 FROM status_domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict(format!("{host} is already a domain of roll apps")));
            }
            c.execute(
                "INSERT INTO preview_domains (project, hostname, status, token, error, created_at) VALUES (?, ?, 'pending', ?, NULL, ?) \
                 ON CONFLICT (project) DO UPDATE SET hostname = excluded.hostname, status = 'pending', token = excluded.token, error = NULL, created_at = excluded.created_at",
                params![project, host, token, now],
            )?;
            Ok(())
        })
    }

    /// Whether `wildcard` is a project's active preview domain.
    pub fn preview_domain_active(&self, wildcard: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM preview_domains WHERE hostname = ? AND status = 'active'", [wildcard], |_| Ok(())).optional()?.is_some())
    }

    pub fn set_preview_domain_status(&self, project: &str, status: DomainStatus, error: Option<&str>) -> Result<()> {
        self.execute("UPDATE preview_domains SET status = ?, error = ? WHERE project = ?", params![status.as_str(), error, project])?;
        Ok(())
    }

    /// Remove the project's preview domain (the labels stay its environments', for another).
    pub fn delete_preview_domain(&self, project: &str) -> Result<bool> {
        Ok(self.execute("DELETE FROM preview_domains WHERE project = ?", [project])? > 0)
    }

    /// The service and environment `label` names under `wildcard` (`*.preview.acme.dev`), when
    /// that's a project's active preview domain and a live service's environment has the label.
    pub fn preview_target(&self, wildcard: &str, label: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT h.service, h.env FROM preview_domains d JOIN preview_hosts h ON h.project = d.project \
                     WHERE d.hostname = ? AND d.status = 'active' AND h.label = ? AND h.{NOT_DELETED}"
                ),
                [wildcard, label],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// The label an environment answers to under its project's preview domain.
    pub fn preview_host(&self, service: &str, env: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT label FROM preview_hosts WHERE service = ? AND env = ?", [service, env], |r| r.get(0)).optional()?)
    }

    /// Set (or with `None` clear) the environment's label; one another environment of the
    /// project has is refused.
    pub fn set_preview_host(&self, service: &str, env: &str, project: &str, label: Option<&str>) -> Result<()> {
        self.write(|c| {
            match label {
                None => {
                    c.execute("DELETE FROM preview_hosts WHERE service = ? AND env = ?", [service, env])?;
                }
                Some(l) => {
                    let other: Option<(String, String)> = c.query_row("SELECT service, env FROM preview_hosts WHERE project = ? AND label = ?", [project, l], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                    if other.is_some_and(|(s2, e2)| s2 != service || e2 != env) {
                        return Err(Error::Conflict(format!("another environment of the project answers to {l}")));
                    }
                    c.execute(
                        "INSERT INTO preview_hosts (service, env, project, label) VALUES (?, ?, ?, ?) ON CONFLICT (service, env) DO UPDATE SET project = excluded.project, label = excluded.label",
                        params![service, env, project, l],
                    )?;
                }
            }
            Ok(())
        })
    }

    /// The other ports `service`'s environment `env` serves on (its domains' own), sorted.
    pub fn domain_ports(&self, service: &str, env: &str) -> Result<Vec<u16>> {
        let mut v: Vec<u16> = self.db.query("SELECT DISTINCT port FROM domains WHERE service = ? AND env = ? AND port IS NOT NULL", [service, env], |r| r.get::<_, i64>(0))?.into_iter().filter_map(|p| u16::try_from(p).ok()).collect();
        v.sort_unstable();
        Ok(v)
    }

    /// A custom domain's redirect and port (each `None`: as it is), in one write.
    pub fn patch_domain(&self, host: &str, redirect_to: Option<Option<&str>>, port: Option<Option<u16>>) -> Result<()> {
        self.write(|c| {
            if let Some(to) = redirect_to {
                c.execute("UPDATE domains SET redirect_to = ? WHERE hostname = ?", params![to, host])?;
            }
            if let Some(p) = port {
                c.execute("UPDATE domains SET port = ? WHERE hostname = ?", params![p.map(i64::from), host])?;
            }
            Ok::<_, Error>(())
        })
    }

    /// The service's custom domains that only their token's TXT record proves (they went pending
    /// with a transfer, [`Store::accept_transfer`]), until each is verified.
    pub fn domains_proving_txt(&self, service: &str) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT hostname FROM domains WHERE service = ? AND prove_txt <> 0", [service], |r| r.get(0))?)
    }

    pub fn domain_owner(&self, host: &str) -> Result<Option<(String, String, Domain)>> {
        Ok(self.db.query_row(&format!("SELECT {DOMAIN_COLS} FROM domains WHERE hostname = ?"), [host], domain_row).optional()?)
    }

    /// [`Store::domain_owner`], unless its service is deleted (its domains answer nothing then,
    /// but stay its own for a restore).
    pub fn serving_domain(&self, host: &str) -> Result<Option<(String, String, Domain)>> {
        Ok(self.db.query_row(&format!("SELECT {DOMAIN_COLS} FROM domains WHERE hostname = ? AND {NOT_DELETED}"), [host], domain_row).optional()?)
    }

    /// Custom domains to check: DNS not verified yet, or verified with a certificate still
    /// pending (a failed one waits for Verify).
    pub fn domains_to_check(&self) -> Result<Vec<(String, String, Domain)>> {
        Ok(self.db.query(
            &format!("SELECT {DOMAIN_COLS} FROM domains WHERE kind = 'custom' AND (status IN ('pending', 'issuing') OR tls = 'pending') AND {NOT_DELETED} ORDER BY created_at"),
            (),
            domain_row,
        )?)
    }

    /// Domains added while nothing issued certificates wait for one now.
    pub fn await_certificates(&self) -> Result<()> {
        self.execute("UPDATE domains SET tls = 'pending' WHERE kind = 'custom' AND tls = 'none'", ())?;
        self.execute("UPDATE status_domains SET tls = 'pending' WHERE tls = 'none'", ())?;
        Ok(())
    }

    /// Every active custom domain's hostname (what the edge holds certificates for).
    pub fn active_custom_domains(&self) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT hostname FROM domains WHERE kind = 'custom' AND status = 'active' UNION SELECT hostname FROM status_domains WHERE status = 'active' ORDER BY hostname", (), |r| r.get(0))?)
    }

    /// A project's status page's own domain: (hostname, status, token, error, tls, tls error, made).
    pub fn status_domain(&self, project: &str) -> Result<Option<StatusDomainRow>> {
        Ok(self
            .db
            .query_row("SELECT hostname, status, token, error, tls, tls_error, created_at FROM status_domains WHERE project = ?", [project], |r| {
                Ok((r.get(0)?, DomainStatus::parse(&r.get::<_, String>(1)?), r.get(2)?, r.get(3)?, TlsStatus::parse(&r.get::<_, String>(4)?), r.get(5)?, r.get(6)?))
            })
            .optional()?)
    }

    /// A status page's own domain (a new one replaces it, pending, with a new token): refused
    /// when a service's domain, an environment's name or another page has it.
    /// Returns the hostname it replaced, if another (for its certificate's provider to let go).
    pub fn set_status_domain(&self, project: &str, host: &str, tls: TlsStatus) -> Result<Option<String>> {
        let (now, token) = (self.now()?, random(24));
        self.write(|c| {
            let other: Option<String> = c.query_row("SELECT project FROM status_domains WHERE hostname = ?", [host], |r| r.get(0)).optional()?;
            if other.is_some_and(|p| p != project) || c.query_row("SELECT 1 FROM domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some() || c.query_row("SELECT 1 FROM preview_domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict(format!("{host} is already a domain of roll apps")));
            }
            let was: Option<String> = c.query_row("SELECT hostname FROM status_domains WHERE project = ?", [project], |r| r.get(0)).optional()?;
            // The same name again changes nothing: its proof, its token and its week stand (a
            // re-post can't keep an unproven claim alive, nor take a verified one off its name).
            if was.as_deref() == Some(host) {
                return Ok(None);
            }
            c.execute(
                "INSERT INTO status_domains (project, hostname, status, token, error, tls, tls_error, created_at) VALUES (?, ?, 'pending', ?, NULL, ?, NULL, ?) \
                 ON CONFLICT (project) DO UPDATE SET hostname = excluded.hostname, status = 'pending', token = excluded.token, error = NULL, tls = excluded.tls, tls_error = NULL, created_at = excluded.created_at",
                params![project, host, token, tls.as_str(), now],
            )?;
            Ok(was.filter(|w| w != host))
        })
    }

    pub fn set_status_domain_status(&self, project: &str, status: DomainStatus, error: Option<&str>) -> Result<()> {
        self.execute("UPDATE status_domains SET status = ?, error = ? WHERE project = ?", params![status.as_str(), error, project])?;
        Ok(())
    }

    pub fn delete_status_domain(&self, project: &str) -> Result<Option<String>> {
        self.write(|c| {
            let host: Option<String> = c.query_row("SELECT hostname FROM status_domains WHERE project = ?", [project], |r| r.get(0)).optional()?;
            c.execute("DELETE FROM status_domains WHERE project = ?", [project])?;
            Ok(host)
        })
    }

    /// Remove the status page domains still unverified since before `cutoff` (ms): a claim nobody
    /// proves frees the hostname for its real owner, as a custom domain's does. Returns them.
    pub fn expire_status_domains(&self, cutoff: i64) -> Result<Vec<String>> {
        self.write(|c| {
            let hosts: Vec<String> = c.query("SELECT hostname FROM status_domains WHERE status <> 'active' AND created_at < ?", [cutoff], |r| r.get(0))?;
            c.execute("DELETE FROM status_domains WHERE status <> 'active' AND created_at < ?", [cutoff])?;
            Ok(hosts)
        })
    }

    /// Every active status page domain, by hostname: the project whose page answers there.
    pub fn active_status_domains(&self) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT hostname, project FROM status_domains WHERE status = 'active'", (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    /// The status page domains the minute's pass looks at: unverified ones, and verified ones
    /// whose certificate is still coming (project, hostname, status).
    pub fn status_domains_to_check(&self) -> Result<Vec<(String, String, DomainStatus)>> {
        Ok(self.db.query("SELECT project, hostname, status FROM status_domains WHERE status <> 'active' OR tls = 'pending'", (), |r| Ok((r.get(0)?, r.get(1)?, DomainStatus::parse(&r.get::<_, String>(2)?))))?)
    }


    /// `tls`: where a new domain's certificate starts (`pending`, or `none` where nothing issues).
    pub fn add_domain(&self, service: &str, env: &str, host: &str, tls: TlsStatus) -> Result<Domain> {
        let now = self.now()?;
        let token = random(24);
        self.write(|c| {
            let taken = c.query_row("SELECT 1 FROM domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some()
                || c.query_row("SELECT 1 FROM environments WHERE slug = ?", [host], |_| Ok(())).optional()?.is_some()
                || c.query_row("SELECT 1 FROM status_domains WHERE hostname = ?", [host], |_| Ok(())).optional()?.is_some();
            if taken {
                return Err(Error::Refused(Code::DomainHeld, format!("{host} is already a domain of a service: if it's yours, POST …/domains/{host}/claim (`roll domains claim {host}`) says how to prove it and take it")));
            }
            // A tenant's domains are bounded: certificates and their orders are shared by all.
            let per_service: i64 = c.query_row("SELECT COUNT(*) FROM domains WHERE service = ? AND kind = 'custom'", [service], |r| r.get(0))?;
            let per_project: i64 = c.query_row(
                "SELECT COUNT(*) FROM domains d JOIN services s ON s.id = d.service WHERE d.kind = 'custom' AND s.project = (SELECT project FROM services WHERE id = ?)",
                [service],
                |r| r.get(0),
            )?;
            if per_service >= MAX_DOMAINS_PER_SERVICE || per_project >= MAX_DOMAINS_PER_PROJECT {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_DOMAINS_PER_SERVICE} custom domains a service and {MAX_DOMAINS_PER_PROJECT} a project")));
            }
            c.execute(
                "INSERT INTO domains (hostname, service, env, kind, status, token, error, created_at, tls) VALUES (?, ?, ?, 'custom', 'pending', ?, NULL, ?, ?)",
                params![host, service, env, token, now, tls.as_str()],
            )?;
            Ok(())
        })?;
        Ok(Domain { hostname: host.into(), record: "none", kind: DomainKind::Custom, status: DomainStatus::Pending, target: String::new(), token, error: None, tls, tls_error: None, created_at: now, redirect_to: None, port: None })
    }

    /// The tag pattern an environment deploys (`deploy_tags`) and the tags it has acted on.
    pub fn deploy_tags(&self, service: &str, env: &str) -> Result<Option<(String, Vec<String>)>> {
        Ok(self
            .db
            .query_row("SELECT pattern, seen FROM env_deploy_tags WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .optional()?
            .map(|(p, s)| (p, serde_json::from_str(&s).unwrap_or_default())))
    }

    /// An environment's tag pattern set, its tags already there marked as acted on (never
    /// deployed: only a tag made from now on is), or (None) removed.
    pub fn set_deploy_tags(&self, service: &str, env: &str, set: Option<(&str, &[String])>) -> Result<()> {
        match set {
            Some((pattern, seen)) => self.execute(
                "INSERT INTO env_deploy_tags (service, env, pattern, seen) VALUES (?, ?, ?, ?) ON CONFLICT (service, env) DO UPDATE SET pattern = excluded.pattern, seen = excluded.seen",
                params![service, env, pattern, serde_json::to_string(seen).expect("tags serialize")],
            )?,
            None => self.execute("DELETE FROM env_deploy_tags WHERE service = ? AND env = ?", [service, env])?,
        };
        Ok(())
    }

    /// A silence of an environment's alerts until `until` (ms): `alerts` the kinds (none: every
    /// alert). At most [`crate::silences::MAX_OPEN`] open at once; ended ones are dropped here.
    pub fn add_silence(&self, service: &str, env: &str, until: i64, alerts: &[String], reason: &str, every: Option<&crate::freeze::PauseSchedule>) -> Result<crate::silences::Silence> {
        let (now, id) = (self.now()?, format!("sil_{}", random(12).to_ascii_lowercase()));
        let j = serde_json::to_string(alerts).expect("kinds serialize");
        let w = every.map(|e| serde_json::to_string(e).expect("windows serialize"));
        self.write(|c| {
            c.execute("DELETE FROM alert_silences WHERE service = ? AND env = ? AND until_ms <= ?", params![service, env, now])?;
            let open: i64 = c.query_row("SELECT COUNT(*) FROM alert_silences WHERE service = ? AND env = ?", [service, env], |r| r.get(0))?;
            if open >= crate::silences::MAX_OPEN {
                return Err(Error::Refused(Code::LimitReached, format!("at most {} silences are open in an environment: end one first", crate::silences::MAX_OPEN)));
            }
            c.execute("INSERT INTO alert_silences (id, service, env, until_ms, alerts, reason, created_at, every) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", params![id, service, env, until, j, reason, now, w])?;
            Ok(())
        })?;
        Ok(crate::silences::Silence { id, until, alerts: alerts.to_vec(), reason: reason.into(), created_at: now, every: every.cloned() })
    }

    /// An environment's silences still open at `now`.
    pub fn silences(&self, service: &str, env: &str, now: i64) -> Result<Vec<crate::silences::Silence>> {
        Ok(self.db.query("SELECT id, until_ms, alerts, reason, created_at, every FROM alert_silences WHERE service = ? AND env = ? AND until_ms > ? AND created_at <= ? ORDER BY until_ms", params![service, env, now, now], |r| {
            Ok(crate::silences::Silence {
                id: r.get(0)?,
                until: r.get(1)?,
                alerts: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                reason: r.get(3)?,
                created_at: r.get(4)?,
                every: r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()),
            })
        })?)
    }

    /// The silences of `project`'s environments with this reason ended (a maintenance's, when it is).
    pub fn end_silences_named(&self, project: &str, reason: &str) -> Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM alert_silences WHERE reason = ? AND service IN (SELECT id FROM services WHERE project = ?)", [reason, project])?;
            // What they held is looked at again now, not at its next turn.
            c.execute("UPDATE held_alerts SET after_ms = 0 WHERE service IN (SELECT id FROM services WHERE project = ?)", [project])?;
            Ok(())
        })
    }

    /// A silence ended early: false when there's no such open one. What the environment's
    /// silences held is looked at again now.
    pub fn end_silence(&self, service: &str, env: &str, id: &str) -> Result<bool> {
        self.write(|c| {
            if c.execute("DELETE FROM alert_silences WHERE service = ? AND env = ? AND id = ?", [service, env, id])? == 0 {
                return Ok(false);
            }
            c.execute("UPDATE held_alerts SET after_ms = 0 WHERE service = ? AND env = ?", [service, env])?;
            Ok(true)
        })
    }

    /// When a scheduled maintenance ends, if it's one.
    pub fn maintenance_until(&self, project: &str, id: &str) -> Result<Option<i64>> {
        Ok(self.db.query_row("SELECT scheduled_until FROM status_incidents WHERE project = ? AND id = ?", [project, id], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten())
    }

    /// Every environment's tag list of a service forgotten (its source moved to another repository).
    pub fn clear_deploy_tags(&self, service: &str) -> Result<()> {
        self.execute("UPDATE env_deploy_tags SET seen = '[]' WHERE service = ?", [service])?;
        Ok(())
    }

    /// The Git tag a deployment was made for (`ROLL_GIT_TAG`).
    pub fn set_deploy_git_tag(&self, deployment: &str, tag: &str) -> Result<()> {
        self.execute("INSERT INTO deploy_git_tags (deployment, tag) VALUES (?, ?) ON CONFLICT (deployment) DO NOTHING", params![deployment, tag])?;
        Ok(())
    }

    /// The Git checkout an upload came from ([`GitOf`]).
    pub fn upload_git(&self, deployment: &str) -> Result<Option<UploadGit>> {
        Ok(self.db.query_row("SELECT branch, dirty FROM deploy_git WHERE deployment = ?", [deployment], |r| Ok(UploadGit { branch: r.get(0)?, dirty: r.get::<_, i64>(1)? != 0 })).optional()?)
    }

    pub fn deploy_git_tag(&self, deployment: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT tag FROM deploy_git_tags WHERE deployment = ?", [deployment], |r| r.get(0)).optional()?)
    }

    /// `tag` marked as acted on: false when it already was (each tag deploys once).
    pub fn mark_tag_seen(&self, service: &str, env: &str, tag: &str) -> Result<bool> {
        self.write(|c| {
            let Some(seen): Option<String> = c.query_row("SELECT seen FROM env_deploy_tags WHERE service = ? AND env = ?", [service, env], |r| r.get(0)).optional()? else { return Ok(false) };
            let mut seen: Vec<String> = serde_json::from_str(&seen).unwrap_or_default();
            if seen.iter().any(|t| t == tag) {
                return Ok(false);
            }
            // Never trimmed: a tag dropped from it would read as new to the watch and deploy again.
            seen.push(tag.to_string());
            c.execute("UPDATE env_deploy_tags SET seen = ? WHERE service = ? AND env = ?", params![serde_json::to_string(&seen).expect("tags serialize"), service, env])?;
            Ok(true)
        })
    }

    /// The token `service`'s `env` proves it holds `host` with (Vercel's "linked to another team"),
    /// made the first time it's asked: None when no other environment's custom domain holds the
    /// name (it's free to add, or isn't a custom domain at all).
    pub fn claim_token(&self, host: &str, service: &str, env: &str) -> Result<Option<String>> {
        let (now, fresh) = (self.now()?, random(24));
        self.write(|c| {
            let holder: Option<(String, String)> = c.query_row("SELECT service, env FROM domains WHERE hostname = ? AND kind = 'custom'", [host], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if !holder.is_some_and(|(s, e)| (s.as_str(), e.as_str()) != (service, env)) {
                return Ok(None);
            }
            c.execute("INSERT INTO domain_claims (hostname, service, env, token, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (hostname, service, env) DO NOTHING", params![host, service, env, fresh, now])?;
            Ok(Some(c.query_row("SELECT token FROM domain_claims WHERE hostname = ? AND service = ? AND env = ?", params![host, service, env], |r| r.get(0))?))
        })
    }

    /// `host` moved to `service`'s `env`, proven by `token` (its claim's): in one write, the
    /// holder's domain removed (its `domain.expired`, `reason: claimed`) and the claimant's made
    /// verified, with the claim's token as its own. The holder's (service, env), or None when
    /// nothing holds it any more or the claim is gone.
    pub fn take_domain(&self, host: &str, service: &str, env: &str, token: &str, tls: TlsStatus) -> Result<Option<(String, String)>> {
        let now = self.now()?;
        self.write(|c| {
            let ok = c.query_row("SELECT 1 FROM domain_claims WHERE hostname = ? AND service = ? AND env = ? AND token = ?", params![host, service, env, token], |_| Ok(())).optional()?.is_some();
            let holder: Option<(String, String)> = c.query_row("SELECT service, env FROM domains WHERE hostname = ? AND kind = 'custom'", [host], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((hs, he)) = holder.filter(|_| ok).filter(|(s, e)| (s.as_str(), e.as_str()) != (service, env)) else { return Ok(None) };
            let per_service: i64 = c.query_row("SELECT COUNT(*) FROM domains WHERE service = ? AND kind = 'custom'", [service], |r| r.get(0))?;
            let per_project: i64 = c.query_row(
                "SELECT COUNT(*) FROM domains d JOIN services s ON s.id = d.service WHERE d.kind = 'custom' AND s.project = (SELECT project FROM services WHERE id = ?)",
                [service],
                |r| r.get(0),
            )?;
            if per_service >= MAX_DOMAINS_PER_SERVICE || per_project >= MAX_DOMAINS_PER_PROJECT {
                return Err(Error::Refused(Code::LimitReached, format!("at most {MAX_DOMAINS_PER_SERVICE} custom domains a service and {MAX_DOMAINS_PER_PROJECT} a project")));
            }
            c.execute("DELETE FROM domains WHERE hostname = ?", [host])?;
            insert_event(c, now, "domain.expired", &hs, &he, None, &serde_json::json!({ "hostname": host, "reason": "claimed" }))?;
            c.execute(
                "INSERT INTO domains (hostname, service, env, kind, status, token, error, created_at, tls, verified_at) VALUES (?, ?, ?, 'custom', 'active', ?, NULL, ?, ?, ?)",
                params![host, service, env, token, now, tls.as_str(), now],
            )?;
            c.execute("DELETE FROM domain_claims WHERE hostname = ?", [host])?;
            Ok(Some((hs, he)))
        })
    }

    /// Claims older than `cutoff` (ms) forgotten: one asked again gets a new token.
    pub fn expire_claim_tokens(&self, cutoff: i64) -> Result<()> {
        self.execute("DELETE FROM domain_claims WHERE created_at < ?", [cutoff])?;
        Ok(())
    }

    /// A domain's DNS state; the first time it's `active` is kept (the claim no longer expires).
    /// A domain going live is its `domain.active` event, in the same transaction (once, however
    /// many checks race).
    pub fn set_domain_status(&self, host: &str, status: DomainStatus, error: Option<&str>) -> Result<()> {
        let now = self.now()?;
        let verified = (status == DomainStatus::Active).then_some(now);
        Ok(self.write(|c| {
            let was: Option<(String, String, String)> = c.query_row("SELECT service, env, status FROM domains WHERE hostname = ?", [host], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            c.execute("UPDATE domains SET status = ?, error = ?, verified_at = COALESCE(verified_at, ?) WHERE hostname = ?", params![status.as_str(), error, verified, host])?;
            if status == DomainStatus::Active {
                c.execute("UPDATE domains SET prove_txt = 0 WHERE hostname = ?", [host])?;
            }
            if let Some((svc, env, before)) = was
                && status == DomainStatus::Active
                && before != DomainStatus::Active.as_str()
            {
                insert_event(c, now, "domain.active", &svc, &env, None, &serde_json::json!({ "hostname": host }))?;
            }
            Ok::<_, code_sql::Error>(())
        })?)
    }

    /// A custom domain's certificate state. False if there's no such custom domain.
    /// A custom domain's certificate state; one that just failed is a `domain.tls_failed` event,
    /// in the same transaction (once per failure, not each check that still finds it failed).
    pub fn set_domain_tls(&self, host: &str, tls: TlsStatus, error: Option<&str>) -> Result<bool> {
        let now = self.now()?;
        Ok(self.write(|c| {
            let was: Option<(String, String, String)> = c.query_row("SELECT service, env, tls FROM domains WHERE hostname = ? AND kind = 'custom'", [host], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            // A status page's own domain (the edge reports for every active custom hostname).
            let Some((svc, env, before)) = was else { return Ok::<_, code_sql::Error>(c.execute("UPDATE status_domains SET tls = ?, tls_error = ? WHERE hostname = ?", params![tls.as_str(), error, host])? > 0) };
            c.execute("UPDATE domains SET tls = ?, tls_error = ? WHERE hostname = ? AND kind = 'custom'", params![tls.as_str(), error, host])?;
            if tls == TlsStatus::Failed && before != TlsStatus::Failed.as_str() {
                insert_event(c, now, "domain.tls_failed", &svc, &env, None, &serde_json::json!({ "hostname": host, "error": error }))?;
            }
            Ok(true)
        })?)
    }

    pub fn delete_domain(&self, service: &str, env: &str, host: &str) -> Result<()> {
        match self.execute("DELETE FROM domains WHERE service = ? AND env = ? AND hostname = ?", [service, env, host])? {
            0 => Err(Error::NotFound(format!("{host} isn't a domain of {service} in {env}"))),
            _ => Ok(()),
        }
    }

    /// Remove the custom domains added before `cutoff` (ms) that were never verified, and return
    /// them: a claim nobody proves frees the hostname for its real owner.
    pub fn expire_domain_claims(&self, cutoff: i64) -> Result<Vec<(String, String, String)>> {
        let now = self.now()?;
        self.write(|c| {
            let expired: Vec<(String, String, String)> = c.query(
                "SELECT service, env, hostname FROM domains WHERE kind = 'custom' AND status <> 'active' AND verified_at IS NULL AND created_at < ?",
                [cutoff],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            for (svc, env, host) in &expired {
                c.execute("DELETE FROM domains WHERE hostname = ? AND status <> 'active' AND verified_at IS NULL", [host])?;
                insert_event(c, now, "domain.expired", svc, env, None, &serde_json::json!({ "hostname": host }))?;
            }
            Ok(expired)
        })
    }

    /// Unverified custom domains made before `cutoff` not warned yet: warned now, each with
    /// its `domain.expiring` event (and what DNS said), in one transaction.
    pub fn warn_domain_claims(&self, cutoff: i64) -> Result<usize> {
        let now = self.now()?;
        Ok(self.write(|c| {
            let due: Vec<(String, String, String, Option<String>)> = c.query(
                "SELECT service, env, hostname, error FROM domains WHERE kind = 'custom' AND status <> 'active' AND verified_at IS NULL AND warned_at IS NULL AND created_at < ?",
                [cutoff],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            for (svc, env, host, error) in &due {
                c.execute("UPDATE domains SET warned_at = ? WHERE hostname = ?", params![now, host])?;
                insert_event(c, now, "domain.expiring", svc, env, None, &serde_json::json!({ "hostname": host, "error": error }))?;
            }
            Ok::<_, code_sql::Error>(due.len())
        })?)
    }

    // ── cron runs ──

    pub fn runs(&self, service: &str, env: &str, limit: usize) -> Result<Vec<CronRun>> {
        Ok(self.db.query(
            "SELECT id, deployment, status, exit_code, started_at, finished_at, attempt FROM runs WHERE service = ? AND env = ? ORDER BY started_at DESC, id DESC LIMIT ?",
            params![service, env, limit as i64],
            run_row,
        )?)
    }

    pub fn run(&self, service: &str, env: &str, id: &str) -> Result<CronRun> {
        self.db
            .query_row("SELECT id, deployment, status, exit_code, started_at, finished_at, attempt FROM runs WHERE service = ? AND env = ? AND id = ?", params![service, env, id], run_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("no run {id}")))
    }

    /// A run, `running`, or `skipped` when one is still going (any of them, not just the newest:
    /// skipped rows come between), decided in one transaction. A `running` row older than
    /// `timeout_ms` is one a stopped node left: its run is over whatever the row says.
    /// `id`: made by the caller, which knows it's running before its row says so.
    pub fn start_run(&self, id: &str, service: &str, env: &str, deployment: &str, timeout_ms: i64, attempt: u32) -> Result<CronRun> {
        let id = id.to_string();
        let now = self.now()?;
        self.write(|c| {
            let going = c
                .query_row("SELECT 1 FROM runs WHERE service = ? AND env = ? AND status = 'running' AND started_at > ? LIMIT 1", params![service, env, now - timeout_ms], |_| Ok(()))
                .optional()?
                .is_some();
            let status = if going { RunStatus::Skipped } else { RunStatus::Running };
            let finished = going.then_some(now);
            c.execute(
                "INSERT INTO runs (id, service, env, deployment, status, exit_code, started_at, finished_at, attempt) VALUES (?, ?, ?, ?, ?, NULL, ?, ?, ?)",
                params![id, service, env, deployment, status.as_str(), now, finished, attempt as i64],
            )?;
            Ok(CronRun { id: id.clone(), deployment: deployment.into(), status, exit_code: None, started_at: now, finished_at: finished, attempt })
        })
    }

    /// A cron run ends, if it's still running: a failure is its `cron.failed` event in the same
    /// transaction, unless another try follows (`retrying`). Whether it was still running.
    pub fn finish_run(&self, id: &str, status: RunStatus, exit_code: Option<i32>, retrying: bool) -> Result<bool> {
        self.finish("runs", if retrying { "" } else { "cron.failed" }, "run", id, status, exit_code)
    }

    // ── private registries ──

    /// A login (`region`: an ECR access key's, `username` its id and `password` its secret).
    pub fn set_registry(&self, service: &str, server: &str, username: &str, password: &str, region: Option<&str>) -> Result<()> {
        let sealed = self.sealer.seal(&format!("registry:{service}"), password);
        let kind = region.map(|_| "ecr");
        self.execute(
            "INSERT INTO registry_auth (service, server, username, sealed, kind, region) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service) DO UPDATE SET server = excluded.server, username = excluded.username, sealed = excluded.sealed, kind = excluded.kind, region = excluded.region",
            params![service, server, username, sealed, kind, region],
        )?;
        Ok(())
    }

    pub fn delete_registry(&self, service: &str) -> Result<()> {
        self.execute("DELETE FROM registry_auth WHERE service = ?", [service])?;
        Ok(())
    }

    /// The login, without the password.
    pub fn registry(&self, service: &str) -> Result<Option<Registry>> {
        Ok(self.db.query_row("SELECT server, username, kind, region FROM registry_auth WHERE service = ?", [service], |r| Ok(Registry { server: r.get(0)?, username: r.get(1)?, kind: r.get(2)?, region: r.get(3)? })).optional()?)
    }

    /// The login with its password opened, for a pull.
    pub fn registry_login(&self, service: &str) -> Result<Option<(Registry, String)>> {
        type Row = (String, String, String, Option<String>, Option<String>);
        let row: Option<Row> = self.db.query_row("SELECT server, username, sealed, kind, region FROM registry_auth WHERE service = ?", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional()?;
        row.map(|(server, username, sealed, kind, region)| Ok((Registry { server, username, kind, region }, self.sealer.open(&format!("registry:{service}"), &sealed)?))).transpose()
    }

    // ── private Git repositories ──

    /// A login: its password sealed here, or read from the project's secret `secret` at each use.
    /// A login: its password sealed, or a project secret (`secret`: a key's name in production, or
    /// a `roll://` reference with its `maker`).
    pub fn set_git_login(&self, service: &str, host: &str, username: &str, password: &str, secret: Option<&str>, maker: Option<&str>) -> Result<()> {
        let sealed = self.sealer.seal(&format!("git:{service}"), password);
        self.execute(
            "INSERT INTO git_auth (service, host, username, sealed, secret, secret_maker) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service) DO UPDATE SET host = excluded.host, username = excluded.username, sealed = excluded.sealed, secret = excluded.secret, secret_maker = excluded.secret_maker",
            params![service, host, username, sealed, secret, maker],
        )?;
        Ok(())
    }

    /// A Git login's `roll://` secret's maker.
    pub fn git_login_maker(&self, service: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT secret_maker FROM git_auth WHERE service = ?", [service], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    pub fn delete_git_login(&self, service: &str) -> Result<()> {
        self.execute("DELETE FROM git_auth WHERE service = ?", [service])?;
        Ok(())
    }

    /// The login, without the password.
    pub fn git_login(&self, service: &str) -> Result<Option<GitLogin>> {
        Ok(self.db.query_row("SELECT host, username, secret FROM git_auth WHERE service = ?", [service], |r| Ok(GitLogin { host: r.get(0)?, username: r.get(1)?, secret: r.get(2)? })).optional()?)
    }

    /// The login with its password opened, for a fetch.
    pub fn git_login_secret(&self, service: &str) -> Result<Option<(GitLogin, String)>> {
        let row: Option<(String, String, String, Option<String>)> = self.db.query_row("SELECT host, username, sealed, secret FROM git_auth WHERE service = ?", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
        row.map(|(host, username, sealed, secret)| Ok((GitLogin { host, username, secret }, self.sealer.open(&format!("git:{service}"), &sealed)?))).transpose()
    }

    // ── traces ──

    /// The environment's trace token, made once (`traces: true`).
    pub fn ensure_trace_token(&self, service: &str, env: &str) -> Result<()> {
        let token = roll_auth::credentials::new_secret("rlr_");
        let (sealed, hash) = (self.sealer.seal(&format!("trace:{service}:{env}"), &token), crate::public::token_hash(&token));
        self.execute("INSERT INTO trace_ingest (service, env, sealed, hash) VALUES (?, ?, ?, ?) ON CONFLICT (service, env) DO NOTHING", params![service, env, sealed, hash])?;
        Ok(())
    }

    /// A new trace token for the environment whose token hashes to `hash` (a leaked one): the old
    /// one takes nothing from now on. Which environment, if any.
    pub fn replace_trace_token_by_hash(&self, hash: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> = self.db.query_row("SELECT service, env FROM trace_ingest WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((s, e)) = &row {
            let token = roll_auth::credentials::new_secret("rlr_");
            let (sealed, h) = (self.sealer.seal(&format!("trace:{s}:{e}"), &token), crate::public::token_hash(&token));
            self.execute("UPDATE trace_ingest SET sealed = ?, hash = ? WHERE service = ? AND env = ?", params![sealed, h, s, e])?;
        }
        Ok(row)
    }

    /// The environment whose runtime config token hashes to `hash`, if any.
    pub fn runtime_config_by_hash(&self, hash: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT service, env FROM runtime_config WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// An error seen at `at` in `deployment`: new to the environment, back after it was
    /// resolved (open again), or neither (known, or muted: never said).
    pub fn remember_error(&self, service: &str, env: &str, fingerprint: &str, name: &str, at: i64, deployment: Option<&str>) -> Result<crate::errors::Seen> {
        use crate::errors::Seen;
        self.write(|c| {
            let row: Option<(Option<String>, Option<i64>)> = c.query_row("SELECT state, resolved_at FROM error_groups WHERE service = ? AND env = ? AND fingerprint = ?", params![service, env, fingerprint], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            match row {
                // At most 1,000 kept an environment: past that, nothing more is new.
                None => {
                    let n: i64 = c.query_row("SELECT COUNT(*) FROM error_groups WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?;
                    if n >= 1000 {
                        return Ok(Seen::Known);
                    }
                    c.execute("INSERT INTO error_groups (service, env, fingerprint, name, first_seen, first_deployment) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service, env, fingerprint) DO NOTHING", params![service, env, fingerprint, name, at, deployment])?;
                    Ok(Seen::New)
                }
                Some((Some(s), Some(r))) if s == "resolved" && at > r => {
                    c.execute("UPDATE error_groups SET state = NULL, resolved_at = NULL WHERE service = ? AND env = ? AND fingerprint = ?", params![service, env, fingerprint])?;
                    Ok(Seen::Regressed)
                }
                _ => Ok(Seen::Known),
            }
        })
    }

    /// An error group resolved, muted or open again; false when the environment never had it.
    pub fn set_error_state(&self, service: &str, env: &str, fingerprint: &str, state: crate::errors::Lifecycle, at: i64) -> Result<bool> {
        use crate::errors::Lifecycle;
        let (s, r) = match state {
            Lifecycle::Open => (None, None),
            Lifecycle::Resolved => (Some("resolved"), Some(at)),
            Lifecycle::Muted => (Some("muted"), None),
        };
        Ok(self.execute("UPDATE error_groups SET state = ?, resolved_at = ? WHERE service = ? AND env = ? AND fingerprint = ?", params![s, r, service, env, fingerprint])? > 0)
    }

    /// Each kept error group's state and first deployment, by fingerprint.
    pub fn error_states(&self, service: &str, env: &str) -> Result<HashMap<String, (crate::errors::Lifecycle, Option<String>)>> {
        use crate::errors::Lifecycle;
        let rows: Vec<(String, Option<String>, Option<String>)> = self.db.query("SELECT fingerprint, state, first_deployment FROM error_groups WHERE service = ? AND env = ?", params![service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows
            .into_iter()
            .map(|(f, s, d)| {
                let s = match s.as_deref() {
                    Some("resolved") => Lifecycle::Resolved,
                    Some("muted") => Lifecycle::Muted,
                    _ => Lifecycle::Open,
                };
                (f, (s, d))
            })
            .collect())
    }

    /// The environment's variables kept as files: name → path.
    pub fn variable_files(&self, service: &str, env: &str) -> Result<BTreeMap<String, String>> {
        Ok(self.db.query("SELECT name, path FROM variable_files WHERE service = ? AND env = ?", params![service, env], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// Kept as a file at `path`, or (none) in the environment again.
    /// The names only instances get (never a build's steps).
    pub fn runtime_only(&self, service: &str, env: &str) -> Result<BTreeSet<String>> {
        Ok(self.db.query("SELECT name FROM variable_runtime_only WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?.into_iter().collect())
    }

    pub fn set_runtime_only(&self, service: &str, env: &str, name: &str, on: bool) -> Result<()> {
        match on {
            true => self.execute("INSERT INTO variable_runtime_only (service, env, name) VALUES (?, ?, ?) ON CONFLICT DO NOTHING", params![service, env, name])?,
            false => self.execute("DELETE FROM variable_runtime_only WHERE service = ? AND env = ? AND name = ?", params![service, env, name])?,
        };
        Ok(())
    }

    pub fn set_variable_file(&self, service: &str, env: &str, name: &str, path: Option<&str>) -> Result<()> {
        match path {
            Some(p) => self.execute(
                "INSERT INTO variable_files (service, env, name, path) VALUES (?, ?, ?, ?) ON CONFLICT (service, env, name) DO UPDATE SET path = excluded.path",
                params![service, env, name, p],
            )?,
            None => self.execute("DELETE FROM variable_files WHERE service = ? AND env = ? AND name = ?", params![service, env, name])?,
        };
        Ok(())
    }

    pub fn delete_trace_token(&self, service: &str, env: &str) -> Result<()> {
        self.execute("DELETE FROM trace_ingest WHERE service = ? AND env = ?", params![service, env])?;
        Ok(())
    }

    /// Whether traces are on (no token opened).
    pub fn traces_on(&self, service: &str, env: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM trace_ingest WHERE service = ? AND env = ?", params![service, env], |_| Ok(())).optional()?.is_some())
    }

    /// The environment's trace token, opened (none: traces are off).
    pub fn trace_token(&self, service: &str, env: &str) -> Result<Option<String>> {
        let sealed: Option<String> = self.db.query_row("SELECT sealed FROM trace_ingest WHERE service = ? AND env = ?", params![service, env], |r| r.get(0)).optional()?;
        sealed.map(|s| self.sealer.open(&format!("trace:{service}:{env}"), &s)).transpose()
    }

    // ── runtime config ──

    /// An environment's runtime config set, or (none) emptied: its version one more either way,
    /// and its token made once and kept, so running instances keep reading the same address
    /// (it goes only with the environment).
    pub fn set_runtime_config(&self, service: &str, env: &str, config: Option<&serde_json::Value>) -> Result<Option<i64>> {
        let token = roll_auth::credentials::new_secret("rlr_");
        let (j, sealed, hash) = (config.map(|c| c.to_string()), self.sealer.seal(&format!("config:{service}:{env}"), &token), crate::public::token_hash(&token));
        self.write(|c| {
            c.execute(
                "INSERT INTO runtime_config (service, env, config, version, sealed, hash) VALUES (?, ?, ?, 1, ?, ?) ON CONFLICT (service, env) DO UPDATE SET config = excluded.config, version = runtime_config.version + 1",
                params![service, env, j, sealed, hash],
            )?;
            Ok::<_, Error>(c.query_row("SELECT version FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| r.get(0)).optional()?)
        })
    }

    /// The environment's runtime config (null when emptied) and its version (none: it never had
    /// one).
    pub fn runtime_config(&self, service: &str, env: &str) -> Result<Option<(serde_json::Value, i64)>> {
        let row: Option<(Option<String>, i64)> = self.db.query_row("SELECT config, version FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        Ok(row.map(|(c, v)| (c.and_then(|c| serde_json::from_str(&c).ok()).unwrap_or(serde_json::Value::Null), v)))
    }

    /// Only its version: what a long poll compares.
    pub fn runtime_config_version(&self, service: &str, env: &str) -> Result<Option<i64>> {
        Ok(self.db.query_row("SELECT version FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| r.get(0)).optional()?)
    }

    /// Its runtime config's read token, opened (none: no config).
    pub fn runtime_config_token(&self, service: &str, env: &str) -> Result<Option<String>> {
        let sealed: Option<String> = self.db.query_row("SELECT sealed FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| r.get(0)).optional()?;
        sealed.map(|s| self.sealer.open(&format!("config:{service}:{env}"), &s)).transpose()
    }

    /// The token of the URL an environment's instances read OIDC tokens from, made once and
    /// kept (it goes only with the environment).
    pub fn oidc_token(&self, service: &str, env: &str) -> Result<String> {
        // Apps' own prefix, checksummed (`roll_auth::credentials::SECRET_PREFIXES`): scanners
        // know it, and a leaked one comes back to `Apps::revoke_leaked_oidc`.
        let token = roll_auth::credentials::new_secret("rlr_");
        let sealed = self.sealer.seal(&format!("oidc:{service}:{env}"), &token);
        let hash = crate::public::token_hash(&token);
        self.execute("INSERT INTO oidc_access (service, env, sealed, hash) VALUES (?, ?, ?, ?) ON CONFLICT (service, env) DO NOTHING", params![service, env, sealed, hash])?;
        let kept: String = self.db.query_row("SELECT sealed FROM oidc_access WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?;
        self.sealer.open(&format!("oidc:{service}:{env}"), &kept)
    }

    /// A build cache's token (`build_cache::scope`), made the first time it's asked for.
    pub fn build_cache_token(&self, project: &str, ns: &str) -> Result<String> {
        let token = roll_auth::credentials::new_secret("rlr_");
        let what = format!("build-cache:{project}:{ns}");
        let (sealed, hash) = (self.sealer.seal(&what, &token), crate::public::token_hash(&token));
        self.execute("INSERT INTO build_cache_tokens (project, ns, sealed, hash) VALUES (?, ?, ?, ?) ON CONFLICT (project, ns) DO NOTHING", params![project, ns, sealed, hash])?;
        let kept: String = self.db.query_row("SELECT sealed FROM build_cache_tokens WHERE project = ? AND ns = ?", params![project, ns], |r| r.get(0))?;
        self.sealer.open(&what, &kept)
    }

    /// The project and cache a token (by its hash) is.
    pub fn build_cache_owner(&self, hash: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT project, ns FROM build_cache_tokens WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// A leaked build cache token (by its hash) dropped, and everything its cache holds (what
    /// it wrote could be anyone's): the next build gets a new one and an empty cache. Whose it
    /// was, and the objects to delete.
    pub fn drop_build_cache_token(&self, hash: &str) -> Result<Option<DroppedCache>> {
        self.write(|c| {
            let Some((p, ns)) = c.query_row("SELECT project, ns FROM build_cache_tokens WHERE hash = ?", [hash], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()? else { return Ok(None) };
            let objects: Vec<String> = c.query("SELECT object FROM build_cache_artifacts WHERE project = ? AND ns = ?", params![p, ns], |r| r.get(0))?;
            c.execute("DELETE FROM build_cache_artifacts WHERE project = ? AND ns = ?", params![p, ns])?;
            c.execute("DELETE FROM build_cache_tokens WHERE project = ? AND ns = ?", params![p, ns])?;
            Ok(Some(((p, ns), objects)))
        })
    }

    /// A project environment's caches (every source's), with it: the objects to delete.
    pub fn drop_build_caches(&self, project: &str, env: &str) -> Result<Vec<String>> {
        let like = format!("{env}.%");
        self.write(|c| {
            let objects: Vec<String> = c.query("SELECT object FROM build_cache_artifacts WHERE project = ? AND ns LIKE ?", params![project, like], |r| r.get(0))?;
            c.execute("DELETE FROM build_cache_artifacts WHERE project = ? AND ns LIKE ?", params![project, like])?;
            c.execute("DELETE FROM build_cache_tokens WHERE project = ? AND ns LIKE ?", params![project, like])?;
            Ok(objects)
        })
    }

    /// An artifact and the object that holds it.
    pub fn artifact(&self, project: &str, ns: &str, hash: &str) -> Result<Option<(crate::build_cache::Artifact, String)>> {
        Ok(self
            .db
            .query_row("SELECT bytes, duration_ms, tag, used_at, object FROM build_cache_artifacts WHERE project = ? AND ns = ? AND hash = ?", params![project, ns, hash], |r| {
                Ok((crate::build_cache::Artifact { bytes: r.get(0)?, duration_ms: r.get(1)?, tag: r.get(2)?, used_at: r.get(3)? }, r.get(4)?))
            })
            .optional()?)
    }

    /// An uploaded artifact (in `object`) put in: in place of one there (`replace`, Turborepo's
    /// way) or only if there's none (Nx's). Then the cache's least recently used past `cap`
    /// bytes go. The objects no row names any more, or `None` when it wasn't put in (there was
    /// one, and `object` is the caller's to delete).
    #[allow(clippy::too_many_arguments)]
    pub fn put_artifact(&self, project: &str, ns: &str, hash: &str, object: &str, a: &crate::build_cache::Artifact, replace: bool, cap: i64) -> Result<Option<Vec<String>>> {
        self.write(|c| {
            let old: Option<String> = c.query_row("SELECT object FROM build_cache_artifacts WHERE project = ? AND ns = ? AND hash = ?", params![project, ns, hash], |r| r.get(0)).optional()?;
            if old.is_some() && !replace {
                return Ok(None);
            }
            c.execute(
                "INSERT INTO build_cache_artifacts (project, ns, hash, object, bytes, duration_ms, tag, used_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (project, ns, hash) DO UPDATE SET object = excluded.object, bytes = excluded.bytes, duration_ms = excluded.duration_ms, tag = excluded.tag, used_at = excluded.used_at",
                params![project, ns, hash, object, a.bytes, a.duration_ms, a.tag, a.used_at],
            )?;
            let mut gone: Vec<String> = old.into_iter().collect();
            let rows: Vec<(String, String, i64)> = c.query("SELECT hash, object, bytes FROM build_cache_artifacts WHERE project = ? AND ns = ? ORDER BY used_at DESC, hash", params![project, ns], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut held = 0i64;
            for (h, o, bytes) in rows {
                held += bytes;
                if held > cap && h != hash {
                    c.execute("DELETE FROM build_cache_artifacts WHERE project = ? AND ns = ? AND hash = ?", params![project, ns, h])?;
                    gone.push(o);
                }
            }
            Ok(Some(gone))
        })
    }

    /// What each cache holds now: `(project, ns, bytes)`.
    pub fn cache_bytes(&self) -> Result<Vec<(String, String, i64)>> {
        Ok(self.db.query("SELECT project, ns, SUM(bytes) FROM build_cache_artifacts GROUP BY project, ns", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    pub fn touch_artifact(&self, project: &str, ns: &str, hash: &str, now: i64) -> Result<()> {
        self.execute("UPDATE build_cache_artifacts SET used_at = ? WHERE project = ? AND ns = ? AND hash = ?", params![now, project, ns, hash])?;
        Ok(())
    }

    /// Artifacts unused since `before` gone in one write: the objects to delete.
    pub fn expire_artifacts(&self, before: i64) -> Result<Vec<String>> {
        self.write(|c| {
            let objects: Vec<String> = c.query("SELECT object FROM build_cache_artifacts WHERE used_at < ?", [before], |r| r.get(0))?;
            c.execute("DELETE FROM build_cache_artifacts WHERE used_at < ?", [before])?;
            Ok(objects)
        })
    }

    /// A project's provenance key (PKCS#8 DER) and its public key (PEM), made the first time.
    pub fn provenance_key(&self, project: &str) -> Result<(Vec<u8>, String)> {
        let what = format!("provenance:{project}");
        let (der, public) = crate::provenance::new_key();
        let b64 = base64::engine::general_purpose::STANDARD;
        let sealed = self.sealer.seal(&what, &b64.encode(&der));
        self.execute("INSERT INTO provenance_keys (project, sealed, public) VALUES (?, ?, ?) ON CONFLICT (project) DO NOTHING", params![project, sealed, public])?;
        let (kept, public): (String, String) = self.db.query_row("SELECT sealed, public FROM provenance_keys WHERE project = ?", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let der = b64.decode(self.sealer.open(&what, &kept)?).map_err(|e| Error::Internal(e.to_string()))?;
        Ok((der, public))
    }

    /// A project's provenance public key, if it has one yet.
    pub fn provenance_public(&self, project: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT public FROM provenance_keys WHERE project = ?", [project], |r| r.get(0)).optional()?)
    }

    pub fn put_provenance(&self, image: &str, envelope: &str) -> Result<()> {
        self.execute("INSERT INTO image_provenance (image, envelope) VALUES (?, ?) ON CONFLICT (image) DO UPDATE SET envelope = excluded.envelope", params![image, envelope])?;
        Ok(())
    }

    pub fn drop_provenance(&self, image: &str) -> Result<()> {
        self.execute("DELETE FROM image_provenance WHERE image = ?", [image])?;
        Ok(())
    }

    pub fn provenance(&self, image: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT envelope FROM image_provenance WHERE image = ?", [image], |r| r.get(0)).optional()?)
    }

    /// An environment's Next.js cache token, made the first time it's asked for.
    pub fn next_cache_token(&self, service: &str, env: &str) -> Result<String> {
        let token = roll_auth::credentials::new_secret("rlr_");
        let what = format!("next-cache:{service}:{env}");
        let (sealed, hash) = (self.sealer.seal(&what, &token), crate::public::token_hash(&token));
        self.execute("INSERT INTO next_cache_tokens (service, env, sealed, hash) VALUES (?, ?, ?, ?) ON CONFLICT (service, env) DO NOTHING", params![service, env, sealed, hash])?;
        let kept: String = self.db.query_row("SELECT sealed FROM next_cache_tokens WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?;
        self.sealer.open(&what, &kept)
    }

    /// The environment a Next.js cache token (by its hash) is.
    pub fn next_cache_owner(&self, hash: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT service, env FROM next_cache_tokens WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// An environment's Next.js cache emptied (`token` too: a leaked one, whose environment
    /// gets a new one with its next deploy; or the environment or service going, `env` `None`
    /// for all of a service's): the objects to delete.
    pub fn drop_next_cache(&self, service: &str, env: Option<&str>, token: bool) -> Result<Vec<String>> {
        self.write(|c| {
            let (sql_env, args): (&str, Vec<String>) = match env {
                Some(e) => (" AND env = ?", vec![service.to_string(), e.to_string()]),
                None => ("", vec![service.to_string()]),
            };
            let objects: Vec<String> = c.query(&format!("SELECT object FROM next_cache_entries WHERE service = ?{sql_env}"), &args, |r| r.get(0))?;
            c.execute(&format!("DELETE FROM next_cache_entries WHERE service = ?{sql_env}"), &args)?;
            c.execute(&format!("DELETE FROM next_cache_tags WHERE service = ?{sql_env}"), &args)?;
            if token {
                c.execute(&format!("DELETE FROM next_cache_tokens WHERE service = ?{sql_env}"), &args)?;
            }
            Ok(objects)
        })
    }

    /// A leaked Next.js cache token (by its hash): its environment's cache emptied and the token
    /// gone. Whose it was, and the objects to delete.
    pub fn drop_next_cache_token(&self, hash: &str) -> Result<Option<DroppedCache>> {
        let Some((s, e)) = self.next_cache_owner(hash)? else { return Ok(None) };
        let gone = self.drop_next_cache(&s, Some(&e), true)?;
        Ok(Some(((s, e), gone)))
    }

    /// One entry, and how its tags (and `soft`, the path's) stand since it was written: `None`
    /// when one of them expired it.
    pub fn next_entry(&self, service: &str, env: &str, scope: &str, key: &str, soft: &[String], now: i64) -> Result<Option<crate::next_cache::Entry>> {
        let row = self
            .db
            .query_row(
                "SELECT object, bytes, tags, written_at, expires_at, used_at FROM next_cache_entries WHERE service = ? AND env = ? AND scope = ? AND key = ?",
                params![service, env, scope, key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<i64>>(4)?, r.get::<_, i64>(5)?)),
            )
            .optional()?;
        let Some((object, bytes, tags, written_at, expires_at, used_at)) = row else { return Ok(None) };
        if expires_at.is_some_and(|x| x <= now) {
            return Ok(None);
        }
        let mut tags: Vec<String> = serde_json::from_str(&tags).unwrap_or_default();
        tags.extend(soft.iter().cloned());
        tags.sort();
        tags.dedup();
        // Its own tags' marks only (at most 256, by the primary key): only what was invalidated
        // after it was written can make it old.
        let mut marks: Vec<(String, Option<i64>, Option<i64>, i64)> = Vec::new();
        for chunk in tags.chunks(100) {
            let sql = format!("SELECT tag, stale_at, expired_at, at FROM next_cache_tags WHERE service = ? AND env = ? AND tag IN ({})", vec!["?"; chunk.len()].join(", "));
            let args: Vec<String> = [service.to_string(), env.to_string()].into_iter().chain(chunk.iter().cloned()).collect();
            marks.extend(self.db.query(&sql, &args, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?);
        }
        let mut stale = false;
        for (_, stale_at, expired_at, at) in marks {
            if at <= written_at {
                continue;
            }
            if expired_at.is_some_and(|x| x > written_at && x <= now) {
                return Ok(None);
            }
            stale |= stale_at.is_some_and(|x| x > written_at);
        }
        Ok(Some(crate::next_cache::Entry { object, bytes, written_at, used_at, stale }))
    }

    /// An uploaded entry (in `object`) put in, in place of one there; then the environment's
    /// least recently used past `cap` bytes go. The objects no row names any more.
    #[allow(clippy::too_many_arguments)]
    pub fn put_next_entry(&self, service: &str, env: &str, scope: &str, key: &str, object: &str, bytes: i64, tags: &[String], written_at: i64, expires_at: Option<i64>, now: i64, cap: i64) -> Result<Vec<String>> {
        let tags = serde_json::to_string(tags).unwrap_or_else(|_| "[]".into());
        self.write(|c| {
            let old: Option<String> = c.query_row("SELECT object FROM next_cache_entries WHERE service = ? AND env = ? AND scope = ? AND key = ?", params![service, env, scope, key], |r| r.get(0)).optional()?;
            c.execute(
                "INSERT INTO next_cache_entries (service, env, scope, key, object, bytes, tags, written_at, expires_at, used_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (service, env, scope, key) DO UPDATE SET object = excluded.object, bytes = excluded.bytes, tags = excluded.tags, \
                 written_at = excluded.written_at, expires_at = excluded.expires_at, used_at = excluded.used_at",
                params![service, env, scope, key, object, bytes, tags, written_at, expires_at, now],
            )?;
            let mut gone: Vec<String> = old.into_iter().collect();
            let held: i64 = c.query_row("SELECT COALESCE(SUM(bytes), 0) FROM next_cache_entries WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?;
            if held <= cap {
                return Ok(gone);
            }
            let rows: Vec<(String, String, String, i64)> = c.query(
                "SELECT scope, key, object, bytes FROM next_cache_entries WHERE service = ? AND env = ? ORDER BY used_at DESC, scope, key",
                params![service, env],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let mut held = 0i64;
            for (s, k, o, b) in rows {
                held += b;
                if held > cap && !(s == scope && k == key) {
                    c.execute("DELETE FROM next_cache_entries WHERE service = ? AND env = ? AND scope = ? AND key = ?", params![service, env, s, k])?;
                    gone.push(o);
                }
            }
            Ok(gone)
        })
    }

    pub fn touch_next_entry(&self, service: &str, env: &str, scope: &str, key: &str, now: i64) -> Result<()> {
        self.execute("UPDATE next_cache_entries SET used_at = ? WHERE service = ? AND env = ? AND scope = ? AND key = ?", params![now, service, env, scope, key])?;
        Ok(())
    }

    /// Tags invalidated now: expired at once, or (`expire_s`, Next's `revalidateTag(tag, "max")`)
    /// stale now and expired that much later. Past `cap` tags the oldest go, and with them every
    /// entry written before them (one they'd have made old must never read as fresh). The
    /// objects no row names any more.
    pub fn mark_next_tags(&self, service: &str, env: &str, tags: &[String], expire_s: Option<i64>, now: i64, cap: usize) -> Result<Vec<String>> {
        let (stale_at, expired_at) = match expire_s {
            Some(s) => (Some(now), Some(now + s.max(0) * 1000)),
            None => (None, Some(now)),
        };
        self.write(|c| {
            for t in tags {
                c.execute(
                    "INSERT INTO next_cache_tags (service, env, tag, stale_at, expired_at, at) VALUES (?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (service, env, tag) DO UPDATE SET stale_at = excluded.stale_at, expired_at = excluded.expired_at, at = excluded.at",
                    params![service, env, t, stale_at, expired_at, now],
                )?;
            }
            let cut: Option<i64> = c.query_row("SELECT at FROM next_cache_tags WHERE service = ? AND env = ? ORDER BY at DESC LIMIT 1 OFFSET ?", params![service, env, cap as i64], |r| r.get(0)).optional()?;
            let Some(cut) = cut else { return Ok(Vec::new()) };
            c.execute("DELETE FROM next_cache_tags WHERE service = ? AND env = ? AND at <= ?", params![service, env, cut])?;
            let objects: Vec<String> = c.query("SELECT object FROM next_cache_entries WHERE service = ? AND env = ? AND written_at <= ?", params![service, env, cut], |r| r.get(0))?;
            c.execute("DELETE FROM next_cache_entries WHERE service = ? AND env = ? AND written_at <= ?", params![service, env, cut])?;
            Ok(objects)
        })
    }

    /// Entries unused since `before`, or past their own expiry, gone in one write: the objects
    /// to delete.
    pub fn expire_next_entries(&self, before: i64, now: i64) -> Result<Vec<String>> {
        self.write(|c| {
            let objects: Vec<String> = c.query("SELECT object FROM next_cache_entries WHERE used_at < ? OR expires_at <= ?", params![before, now], |r| r.get(0))?;
            c.execute("DELETE FROM next_cache_entries WHERE used_at < ? OR expires_at <= ?", params![before, now])?;
            Ok(objects)
        })
    }

    /// What each environment's Next.js cache holds now: `(service, env, bytes)`.
    pub fn next_cache_bytes(&self) -> Result<Vec<(String, String, i64)>> {
        Ok(self.db.query("SELECT service, env, SUM(bytes) FROM next_cache_entries GROUP BY service, env", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    /// The environment whose OIDC address a token is, by its hash; its row gone (the address
    /// reads nothing from now on; the next deploy makes a new one).
    pub fn drop_oidc_by_hash(&self, hash: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> = self.db.query_row("SELECT service, env FROM oidc_access WHERE hash = ?", [hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((s, e)) = &row {
            self.execute("DELETE FROM oidc_access WHERE service = ? AND env = ?", params![s, e])?;
        }
        Ok(row)
    }

    /// That token, when the environment has one (none: never asked for).
    pub fn oidc_token_of(&self, service: &str, env: &str) -> Result<Option<String>> {
        let kept: Option<String> = self.db.query_row("SELECT sealed FROM oidc_access WHERE service = ? AND env = ?", params![service, env], |r| r.get(0)).optional()?;
        kept.map(|k| self.sealer.open(&format!("oidc:{service}:{env}"), &k)).transpose()
    }

    /// A new read token for its runtime config (a leaked `ROLL_CONFIG_URL`); the one before is
    /// kept for [`Store::runtime_config_tokens`]. When it was (none: it has no config).
    pub fn rotate_runtime_config(&self, service: &str, env: &str) -> Result<Option<i64>> {
        let now = self.now()?;
        let token = roll_auth::credentials::new_secret("rlr_");
        let (sealed, hash) = (self.sealer.seal(&format!("config:{service}:{env}"), &token), crate::public::token_hash(&token));
        let n = self.execute("UPDATE runtime_config SET previous = sealed, sealed = ?, hash = ?, rotated_at = ? WHERE service = ? AND env = ?", params![sealed, hash, now, service, env])?;
        Ok((n > 0).then_some(now))
    }

    /// When its runtime config's token was last rotated.
    pub fn runtime_config_rotated(&self, service: &str, env: &str) -> Result<Option<i64>> {
        Ok(self.db.query_row("SELECT rotated_at FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten())
    }

    /// The tokens that read its runtime config: the current one, and the one before the last
    /// rotation while instances started with it may run: while the environment's live
    /// deployment of the service, or of its site's functions service, was made before the
    /// rotation (a deploy after it gives them the new address).
    pub fn runtime_config_tokens(&self, service: &str, env: &str) -> Result<Option<(String, Option<String>)>> {
        let row: Option<(String, Option<String>, Option<i64>)> = self.db.query_row("SELECT sealed, previous, rotated_at FROM runtime_config WHERE service = ? AND env = ?", params![service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let Some((sealed, previous, rotated)) = row else { return Ok(None) };
        let open = |s: &str| self.sealer.open(&format!("config:{service}:{env}"), s);
        let current = open(&sealed)?;
        let (Some(previous), Some(at)) = (previous, rotated) else { return Ok(Some((current, None))) };
        let functions = self.functions_of(service)?;
        let live_before = [Some(service.to_string()), functions].into_iter().flatten().any(|id| {
            self.environment(&id, env).ok().and_then(|e| e.active).and_then(|a| self.deployment(&a).ok()).is_some_and(|d| d.created_at < at)
        });
        Ok(Some((current, live_before.then(|| open(&previous)).transpose()?)))
    }

    // ── roll's GitHub App on a Git URL service ──

    pub fn set_git_github(&self, service: &str, installation: u64, repo: &str) -> Result<()> {
        self.execute(
            "INSERT INTO git_github (service, installation, repo) VALUES (?, ?, ?) ON CONFLICT (service) DO UPDATE SET installation = excluded.installation, repo = excluded.repo",
            params![service, installation as i64, repo],
        )?;
        Ok(())
    }

    pub fn delete_git_github(&self, service: &str) -> Result<()> {
        self.execute("DELETE FROM git_github WHERE service = ?", [service])?;
        Ok(())
    }

    /// The GitHub Deployment a deployment posted (`report`), so its later states go to it.
    pub fn set_github_deployment(&self, deployment: &str, github: u64) -> Result<()> {
        self.execute("INSERT INTO github_deployments (deployment, github) VALUES (?, ?) ON CONFLICT (deployment) DO NOTHING", params![deployment, github as i64])?;
        Ok(())
    }

    pub fn github_deployment(&self, deployment: &str) -> Result<Option<u64>> {
        Ok(self.db.query_row("SELECT github FROM github_deployments WHERE deployment = ?", [deployment], |r| r.get::<_, i64>(0)).optional()?.map(|g| g as u64))
    }

    /// The services connected to `repo` (`owner/name`, any case) through `installation`.
    pub fn connected_to(&self, installation: u64, repo: &str) -> Result<Vec<String>> {
        let rows: Vec<(String, String)> = self.db.query("SELECT service, repo FROM git_github WHERE installation = ?", [installation as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.into_iter().filter(|(_, r)| r.eq_ignore_ascii_case(repo)).map(|(s, _)| s).collect())
    }

    /// An App event queued for a service's owner (`github_events`).
    pub fn queue_github_event(&self, service: &str, event: &str, body: &str) -> Result<()> {
        let (id, now) = (random(16), self.now()?);
        self.write(|c| {
            c.execute("INSERT INTO github_events (id, service, event, body, created_at) VALUES (?, ?, ?, ?, ?)", params![id, service, event, body, now])?;
            c.wake("roll_apps_github");
            Ok(())
        })
    }

    pub(crate) fn github_worker(&self) -> code_sql::Worker {
        self.db.worker("roll_apps_github")
    }

    /// The services with App events queued.
    pub fn github_event_services(&self) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT DISTINCT service FROM github_events LIMIT 1000", (), |r| r.get(0))?)
    }

    /// A service's queued App events, oldest first (at most 100).
    pub fn github_events_of(&self, service: &str) -> Result<Vec<(String, String, String, String)>> {
        Ok(self.db.query("SELECT id, service, event, body FROM github_events WHERE service = ? ORDER BY created_at, id LIMIT 100", [service], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?)
    }

    /// Whether a service has App events waiting (the keeper gives it an owner to run them).
    pub fn has_github_events(&self, service: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM github_events WHERE service = ? LIMIT 1", [service], |_| Ok(())).optional()?.is_some())
    }

    pub fn expire_github_events(&self, before: i64) -> Result<()> {
        self.execute("DELETE FROM github_events WHERE created_at < ?", [before])?;
        Ok(())
    }

    /// Claim a queued App event: whether this call took it (the row goes in the same statement).
    pub fn take_github_event(&self, id: &str) -> Result<bool> {
        Ok(self.execute("DELETE FROM github_events WHERE id = ?", [id])? == 1)
    }

    pub fn git_github(&self, service: &str) -> Result<Option<GitHubLink>> {
        Ok(self.db.query_row("SELECT installation, repo FROM git_github WHERE service = ?", [service], |r| Ok(GitHubLink { installation: r.get::<_, i64>(0)? as u64, repo: r.get(1)? })).optional()?)
    }

    // ── private environments ──

    /// The SHA-256 (hex) of the token an environment's visitors need, if it's private.
    pub fn access(&self, service: &str, env: &str) -> Result<Option<Access>> {
        Ok(self
            .db
            .query_row("SELECT token_hash, bypass_hash, signed_in, password_hash, sso, preflight, callers, webhooks, key_hash, untrusted, bypass_issuers FROM env_access WHERE service = ? AND env = ?", params![service, env], |r| {
                // No token: an empty one (the column was made required), which no digest matches.
                let token: String = r.get(0)?;
                let sso = r.get::<_, Option<String>>(4)?.and_then(|s| serde_json::from_str(&s).ok());
                let preflight = r.get::<_, Option<String>>(5)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                let callers = r.get::<_, Option<String>>(6)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                let webhooks = r.get::<_, Option<String>>(7)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                let bypass_issuers = r.get::<_, Option<String>>(10)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
                Ok(Access { token_hash: Some(token).filter(|t| !t.is_empty()), bypass_hash: r.get(1)?, signed_in: r.get::<_, i64>(2)? != 0, password_hash: r.get(3)?, sso, preflight, callers, webhooks, key_hash: r.get(8)?, untrusted: r.get::<_, i64>(9)? != 0, bypass_issuers })
            })
            .optional()?)
    }

    /// Where a roll code repo (`owner/name`) is deployed on each push for anyone to reach, in words,
    /// when it is: a service built from it with an environment (not a preview) that follows a
    /// branch and lets anyone in (no `access`). roll code's flow guard counts a write to such a
    /// repo as sending data out, private or not (`code_control::Code::sends_out`).
    pub fn deploys_publicly(&self, repo: &str) -> Result<Option<String>> {
        for svc in self.services(None)?.iter().filter(|s| matches!(&s.source, crate::model::Source::Repo { repo: r, .. } if r.eq_ignore_ascii_case(repo))) {
            for e in self.environments(&svc.id)? {
                let Some(branch) = e.branch.as_deref().filter(|_| !e.ephemeral) else { continue };
                if self.access(&svc.id, &e.name)?.is_none() {
                    return Ok(Some(format!("roll apps deploys for anyone to reach on each push to {branch} (service {}, {})", svc.name, e.name)));
                }
            }
        }
        Ok(None)
    }

    /// A FIPS build's move of an environment's password to its new hash (`roll_crypto::password`):
    /// only while the password is still `old`. Whether it moved.
    /// Moves an environment's password hash from `old` to `new` unless it changed in between, and
    /// answers the hash stored afterwards (another sign-in's rehash may have won).
    pub fn rehash_password(&self, service: &str, env: &str, old: &str, new: &str) -> Result<Option<String>> {
        self.write(|c| {
            c.execute("UPDATE env_access SET password_hash = ? WHERE service = ? AND env = ? AND password_hash = ?", params![new, service, env, old])?;
            Ok(c.query_row("SELECT password_hash FROM env_access WHERE service = ? AND env = ?", params![service, env], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
        })
    }

    pub fn set_access(&self, service: &str, env: &str, access: Option<&Access>) -> Result<()> {
        match access {
            Some(a) => self.execute(
                "INSERT INTO env_access (service, env, token_hash, bypass_hash, signed_in, password_hash, sso, preflight, callers, webhooks, key_hash, untrusted, bypass_issuers) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (service, env) DO UPDATE SET token_hash = excluded.token_hash, bypass_hash = excluded.bypass_hash, signed_in = excluded.signed_in, password_hash = excluded.password_hash, sso = excluded.sso, preflight = excluded.preflight, callers = excluded.callers, webhooks = excluded.webhooks, key_hash = excluded.key_hash, untrusted = excluded.untrusted, bypass_issuers = excluded.bypass_issuers",
                params![service, env, a.token_hash.as_deref().unwrap_or(""), a.bypass_hash, a.signed_in as i64, a.password_hash, a.sso.as_ref().and_then(|s| serde_json::to_string(s).ok()), (!a.preflight.is_empty()).then(|| serde_json::to_string(&a.preflight).unwrap_or_default()), (!a.callers.is_empty()).then(|| serde_json::to_string(&a.callers).unwrap_or_default()), (!a.webhooks.is_empty()).then(|| serde_json::to_string(&a.webhooks).unwrap_or_default()), a.key_hash, a.untrusted as i64, (!a.bypass_issuers.is_empty()).then(|| serde_json::to_string(&a.bypass_issuers).unwrap_or_default())],
            )?,
            None => self.execute("DELETE FROM env_access WHERE service = ? AND env = ?", params![service, env])?,
        };
        // Whoever was let in under the old gate signs in again under the new one.
        self.execute("DELETE FROM visit_sessions WHERE service = ? AND env = ?", params![service, env])?;
        Ok(())
    }

    /// The paths whose CORS preflights pass the environment's gate; false: it has no gate.
    pub fn set_preflight(&self, service: &str, env: &str, paths: &[String]) -> Result<bool> {
        let v = (!paths.is_empty()).then(|| serde_json::to_string(paths).unwrap_or_default());
        Ok(self.execute("UPDATE env_access SET preflight = ? WHERE service = ? AND env = ?", params![v, service, env])? > 0)
    }

    // ── signed-in visitors ──

    /// A ticket for `user`, asked for by their roll login `login` (`ses_…`).
    #[allow(clippy::too_many_arguments)]
    pub fn put_visit_ticket(&self, hash: &str, service: &str, env: &str, user: &str, login: &str, expires_at: i64, binding: &str) -> Result<()> {
        self.execute("INSERT INTO visit_tickets (hash, service, env, user_id, login, expires_at, binding) VALUES (?, ?, ?, ?, ?, ?, ?)", params![hash, service, env, user, login, expires_at, binding])?;
        Ok(())
    }

    /// A ticket used: its person and their roll login, if it was this environment's and still
    /// good. It goes either way.
    /// `binding`: the SHA-256 of the state cookie the browser bringing it holds; a ticket made
    /// for another browser (or before tickets were bound) opens nothing.
    pub fn take_visit_ticket(&self, hash: &str, service: &str, env: &str, now: i64, binding: &str) -> Result<Option<(String, String)>> {
        let h = hash.to_string();
        let (s, e, b) = (service.to_string(), env.to_string(), binding.to_string());
        self.write(move |c| {
            type Row = (String, String, String, Option<String>, i64, Option<String>);
            let row: Option<Row> =
                c.query_row("SELECT service, env, user_id, login, expires_at, binding FROM visit_tickets WHERE hash = ?", [&h], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional()?;
            c.execute("DELETE FROM visit_tickets WHERE hash = ? OR expires_at < ?", params![h, now])?;
            // One made before logins were kept has none: it opens nothing.
            Ok(row
                .filter(|(rs, re, _, l, exp, bound)| *rs == s && *re == e && *exp >= now && l.is_some() && bound.as_deref().is_some_and(|x| !b.is_empty() && crate::public::same(x, &b)))
                .map(|(_, _, u, l, _, _)| (u, l.unwrap_or_default())))
        })
    }

    /// A ticket that hands `user`'s session (from roll login `login`, ending at `session_until`)
    /// on to another of a preview's hosts (`/__roll/pass`): bound to no browser's state (the
    /// browser goes there by redirect, its URL kept by nothing), and only ever taken by
    /// [`Store::take_pass_ticket`].
    #[allow(clippy::too_many_arguments)]
    pub fn put_pass_ticket(&self, hash: &str, service: &str, env: &str, user: &str, login: &str, expires_at: i64, session_until: i64) -> Result<()> {
        self.execute(
            "INSERT INTO visit_tickets (hash, service, env, user_id, login, expires_at, binding, session_until) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![hash, service, env, user, login, expires_at, PASS_BINDING, session_until],
        )?;
        Ok(())
    }

    /// A hand-on ticket used: its person, their roll login, and when the session it came from
    /// ends, if it was this environment's, one of [`Store::put_pass_ticket`]'s and still good. It
    /// goes either way.
    pub fn take_pass_ticket(&self, hash: &str, service: &str, env: &str, now: i64) -> Result<Option<(String, String, i64)>> {
        let h = hash.to_string();
        let (s, e) = (service.to_string(), env.to_string());
        self.write(move |c| {
            type Row = (String, String, String, Option<String>, i64, Option<String>, Option<i64>);
            let row: Option<Row> = c
                .query_row("SELECT service, env, user_id, login, expires_at, binding, session_until FROM visit_tickets WHERE hash = ?", [&h], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
                })
                .optional()?;
            c.execute("DELETE FROM visit_tickets WHERE hash = ? OR expires_at < ?", params![h, now])?;
            Ok(row
                .filter(|(rs, re, _, l, exp, bound, until)| *rs == s && *re == e && *exp >= now && l.is_some() && bound.as_deref() == Some(PASS_BINDING) && until.is_some_and(|u| u > now))
                .map(|(_, _, u, l, _, _, until)| (u, l.unwrap_or_default(), until.unwrap_or_default())))
        })
    }

    pub fn put_visit_session(&self, hash: &str, service: &str, env: &str, user: &str, login: &str, expires_at: i64) -> Result<()> {
        let now = self.now()?;
        self.execute("INSERT INTO visit_sessions (hash, service, env, user_id, login, expires_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)", params![hash, service, env, user, login, expires_at, now])?;
        Ok(())
    }

    /// A visitor's session there: its person, when it ends, and the roll login it came from
    /// (none for one opened before logins were kept: such a session is ended).
    pub fn visit_session(&self, hash: &str, service: &str, env: &str) -> Result<Option<(String, i64, Option<String>)>> {
        Ok(self
            .db
            .query_row("SELECT user_id, expires_at, login FROM visit_sessions WHERE hash = ? AND service = ? AND env = ?", params![hash, service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?)
    }

    /// An environment's sessions still going, newest first (at most 500).
    pub fn visit_sessions(&self, service: &str, env: &str, now: i64) -> Result<Vec<VisitSession>> {
        Ok(self.db.query(
            "SELECT hash, user_id, login, created_at, expires_at FROM visit_sessions WHERE service = ? AND env = ? AND expires_at > ? ORDER BY created_at DESC LIMIT 500",
            params![service, env, now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?)
    }

    /// End the environment's session whose hash starts with `id` (16 hex characters): the
    /// hashes ended.
    pub fn end_visit_session(&self, service: &str, env: &str, id: &str) -> Result<Vec<String>> {
        let pattern = format!("{id}%");
        self.write(|c| {
            let gone: Vec<String> = c.query("SELECT hash FROM visit_sessions WHERE service = ? AND env = ? AND hash LIKE ?", params![service, env, pattern], |r| r.get(0))?;
            // None: refused inside the write, so the audit entry riding on it isn't committed.
            if gone.is_empty() {
                return Err(Error::NotFound(format!("no visitor session {id}")));
            }
            c.execute("DELETE FROM visit_sessions WHERE service = ? AND env = ? AND hash LIKE ?", params![service, env, pattern])?;
            Ok(gone)
        })
    }

    pub fn delete_visit_session(&self, hash: &str) -> Result<()> {
        self.execute("DELETE FROM visit_sessions WHERE hash = ?", [hash])?;
        Ok(())
    }

    pub fn expire_visits(&self, now: i64) -> Result<()> {
        self.execute("DELETE FROM visit_sessions WHERE expires_at < ?", [now])?;
        self.execute("DELETE FROM visit_tickets WHERE expires_at < ?", [now])?;
        Ok(())
    }

    // ── jobs ──

    #[allow(clippy::too_many_arguments)]
    pub fn add_job(&self, service: &str, env: &str, deployment: &str, command: &str, tasks: u32, retries: u32, parallelism: u32) -> Result<Job> {
        let id = new_id("job");
        let now = self.now()?;
        self.execute(
            "INSERT INTO jobs (id, service, env, deployment, command, status, exit_code, started_at, finished_at, tasks, retries, parallelism) VALUES (?, ?, ?, ?, ?, 'running', NULL, ?, NULL, ?, ?, ?)",
            params![id, service, env, deployment, command, now, tasks as i64, retries as i64, parallelism as i64],
        )?;
        Ok(Job { id, deployment: deployment.into(), command: command.into(), tasks, retries, parallelism, status: RunStatus::Running, exit_code: None, started_at: now, finished_at: None })
    }

    /// A job ends, if it's still running (a takeover may have failed it first): a failure is its
    /// `job.failed` event in the same transaction. Whether it was still running.
    pub fn finish_job(&self, id: &str, status: RunStatus, exit_code: Option<i32>) -> Result<bool> {
        self.finish("jobs", "job.failed", "job", id, status, exit_code)
    }

    fn finish(&self, table: &str, kind: &str, key: &str, id: &str, status: RunStatus, exit_code: Option<i32>) -> Result<bool> {
        let now = self.now()?;
        Ok(self.write(|c| {
            let row: Option<(String, String, String)> = c.query_row(&format!("SELECT service, env, deployment FROM {table} WHERE id = ? AND status = 'running'"), [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((svc, env, dep)) = row else { return Ok::<_, code_sql::Error>(false) };
            if c.execute(&format!("UPDATE {table} SET status = ?, exit_code = ?, finished_at = ? WHERE id = ? AND status = 'running'"), params![status.as_str(), exit_code, now, id])? == 0 {
                return Ok(false);
            }
            if matches!(status, RunStatus::Failed | RunStatus::TimedOut) && !kind.is_empty() {
                insert_event(c, now, kind, &svc, &env, Some(&dep), &serde_json::json!({ key: id, "status": status.as_str(), "exit_code": exit_code }))?;
            }
            Ok(true)
        })?)
    }

    /// Jobs a node that stopped had running: their containers went with it.
    /// A service's cron runs and jobs still `running` that no process runs any more (their node
    /// stopped; `spare`: those this one does): failed, each with its `cron.failed`/`job.failed`
    /// event in the same transaction. How many.
    /// `before`: only those started before then (the database's ms: when this node took the
    /// service), never one this node started since.
    pub fn fail_orphans(&self, service: &str, spare: &[String], before: i64) -> Result<usize> {
        let now = self.now()?;
        Ok(self.write(|c| {
            let mut n = 0;
            for (table, kind, key) in [("runs", "cron.failed", "run"), ("jobs", "job.failed", "job")] {
                let rows: Vec<(String, String, String)> = c.query(&format!("SELECT id, env, deployment FROM {table} WHERE service = ? AND status = 'running' AND started_at < ?"), params![service, before], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                for (id, env, dep) in rows.into_iter().filter(|(id, ..)| !spare.contains(id)) {
                    if c.execute(&format!("UPDATE {table} SET status = 'failed', finished_at = ? WHERE id = ? AND status = 'running'"), params![now, id])? == 0 {
                        continue;
                    }
                    let data = serde_json::json!({ key: id, "status": "failed", "exit_code": null, "why": "its node stopped before it finished" });
                    insert_event(c, now, kind, service, &env, Some(&dep), &data)?;
                    n += 1;
                }
            }
            Ok::<_, code_sql::Error>(n)
        })?)
    }

    /// The ids of an environment's jobs started in `[from, before)` (their logs' retention).
    pub fn jobs_started(&self, service: &str, env: &str, from: i64, before: i64) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT id FROM jobs WHERE service = ? AND env = ? AND started_at >= ? AND started_at < ?", params![service, env, from, before], |r| r.get(0))?)
    }

    pub fn jobs(&self, service: &str, env: &str, limit: usize) -> Result<Vec<Job>> {
        Ok(self.db.query(&format!("SELECT {JOB_COLS} FROM jobs WHERE service = ? AND env = ? ORDER BY started_at DESC, id DESC LIMIT ?"), params![service, env, limit as i64], job_row)?)
    }

    pub fn job(&self, service: &str, env: &str, id: &str) -> Result<Job> {
        self.db
            .query_row(&format!("SELECT {JOB_COLS} FROM jobs WHERE service = ? AND env = ? AND id = ?"), params![service, env, id], job_row)
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))
    }

    // ── metrics and usage ──

    /// An environment's minutes as `rows` say, whatever they had.
    pub fn put_minutes(&self, service: &str, env: &str, rows: &[MinuteRow]) -> Result<()> {
        self.write(|c| {
            for m in rows {
                c.execute("DELETE FROM metrics WHERE service = ? AND env = ? AND minute = ?", params![service, env, m.minute])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        self.add_minutes(service, env, rows)
    }

    /// An environment's minutes, added to what a minute has (two nodes write the one a service moved in, each its part): counts and
    /// the CPU summed, the rest the higher.
    pub fn add_minutes(&self, service: &str, env: &str, rows: &[MinuteRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.write(|c| {
            for m in rows {
                c.execute(
                    "INSERT INTO metrics (service, env, minute, requests, errors, p50_ms, p95_ms, p99_ms, cpu, memory_bytes, instances, cold_starts, cold_start_ms, egress_bytes, over_capacity) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (service, env, minute) DO UPDATE SET \
                     requests = metrics.requests + excluded.requests, errors = metrics.errors + excluded.errors, cpu = metrics.cpu + excluded.cpu, \
                     cold_starts = metrics.cold_starts + excluded.cold_starts, egress_bytes = metrics.egress_bytes + excluded.egress_bytes, \
                     over_capacity = metrics.over_capacity + excluded.over_capacity, \
                     p50_ms = CASE WHEN excluded.p50_ms > metrics.p50_ms THEN excluded.p50_ms ELSE metrics.p50_ms END, \
                     p95_ms = CASE WHEN excluded.p95_ms > metrics.p95_ms THEN excluded.p95_ms ELSE metrics.p95_ms END, \
                     p99_ms = CASE WHEN excluded.p99_ms > metrics.p99_ms THEN excluded.p99_ms ELSE metrics.p99_ms END, \
                     memory_bytes = CASE WHEN excluded.memory_bytes > metrics.memory_bytes THEN excluded.memory_bytes ELSE metrics.memory_bytes END, \
                     instances = CASE WHEN excluded.instances > metrics.instances THEN excluded.instances ELSE metrics.instances END, \
                     cold_start_ms = CASE WHEN excluded.cold_start_ms > metrics.cold_start_ms THEN excluded.cold_start_ms ELSE metrics.cold_start_ms END",
                    params![service, env, m.minute, m.requests, m.errors, m.p50_ms, m.p95_ms, m.p99_ms, m.cpu, m.memory_bytes, m.instances, m.cold_starts, m.cold_start_ms, m.egress_bytes, m.over_capacity],
                )?;
            }
            Ok(())
        })
    }

    pub fn minutes(&self, service: &str, env: &str, since_minute: i64) -> Result<Vec<MinuteRow>> {
        Ok(self.db.query(
            "SELECT minute, requests, errors, p50_ms, p95_ms, p99_ms, cpu, memory_bytes, instances, cold_starts, cold_start_ms, egress_bytes, over_capacity FROM metrics WHERE service = ? AND env = ? AND minute >= ? ORDER BY minute",
            params![service, env, since_minute],
            |r| {
                Ok(MinuteRow {
                    minute: r.get(0)?,
                    requests: r.get(1)?,
                    errors: r.get(2)?,
                    p50_ms: r.get(3)?,
                    p95_ms: r.get(4)?,
                    p99_ms: r.get(5)?,
                    cpu: r.get(6)?,
                    memory_bytes: r.get(7)?,
                    instances: r.get(8)?,
                    cold_starts: r.get(9)?,
                    cold_start_ms: r.get(10)?,
                    egress_bytes: r.get(11)?,
                    over_capacity: r.get(12)?,
                })
            },
        )?)
    }

    /// Minutes before `before_minute` go, rolled up into hours first (counts summed, the rest
    /// their peak) in the same transaction; hours are kept [`HOURS_KEPT`].
    pub fn prune_metrics(&self, before_minute: i64) -> Result<()> {
        self.write(|c| {
            c.execute(
                "INSERT INTO metrics_hourly (service, env, hour, requests, errors, p50_ms, p95_ms, p99_ms, cpu, memory_bytes, instances, cold_starts, cold_start_ms, egress_bytes, over_capacity) \
                 SELECT service, env, minute / 60, SUM(requests), SUM(errors), MAX(p50_ms), MAX(p95_ms), MAX(p99_ms), MAX(cpu), MAX(memory_bytes), MAX(instances), SUM(cold_starts), MAX(cold_start_ms), SUM(egress_bytes), SUM(over_capacity) \
                 FROM metrics WHERE minute < ? GROUP BY service, env, minute / 60 \
                 ON CONFLICT (service, env, hour) DO UPDATE SET \
                 requests = metrics_hourly.requests + excluded.requests, errors = metrics_hourly.errors + excluded.errors, \
                 cold_starts = metrics_hourly.cold_starts + excluded.cold_starts, egress_bytes = metrics_hourly.egress_bytes + excluded.egress_bytes, \
                 over_capacity = metrics_hourly.over_capacity + excluded.over_capacity, \
                 p50_ms = CASE WHEN excluded.p50_ms > metrics_hourly.p50_ms THEN excluded.p50_ms ELSE metrics_hourly.p50_ms END, \
                 p95_ms = CASE WHEN excluded.p95_ms > metrics_hourly.p95_ms THEN excluded.p95_ms ELSE metrics_hourly.p95_ms END, \
                 p99_ms = CASE WHEN excluded.p99_ms > metrics_hourly.p99_ms THEN excluded.p99_ms ELSE metrics_hourly.p99_ms END, \
                 cpu = CASE WHEN excluded.cpu > metrics_hourly.cpu THEN excluded.cpu ELSE metrics_hourly.cpu END, \
                 memory_bytes = CASE WHEN excluded.memory_bytes > metrics_hourly.memory_bytes THEN excluded.memory_bytes ELSE metrics_hourly.memory_bytes END, \
                 instances = CASE WHEN excluded.instances > metrics_hourly.instances THEN excluded.instances ELSE metrics_hourly.instances END, \
                 cold_start_ms = CASE WHEN excluded.cold_start_ms > metrics_hourly.cold_start_ms THEN excluded.cold_start_ms ELSE metrics_hourly.cold_start_ms END",
                [before_minute],
            )?;
            c.execute("DELETE FROM metrics WHERE minute < ?", [before_minute])?;
            c.execute("DELETE FROM metrics_hourly WHERE hour < ?", [before_minute / 60 - HOURS_KEPT])?;
            // Routes' own minutes, the same way.
            c.execute(
                "INSERT INTO route_metrics_hourly (service, env, route, hour, requests, errors, p95_ms) \
                 SELECT service, env, route, minute / 60, SUM(requests), SUM(errors), MAX(p95_ms) FROM route_metrics WHERE minute < ? GROUP BY service, env, route, minute / 60 \
                 ON CONFLICT (service, env, route, hour) DO UPDATE SET requests = route_metrics_hourly.requests + excluded.requests, errors = route_metrics_hourly.errors + excluded.errors, \
                 p95_ms = CASE WHEN excluded.p95_ms > route_metrics_hourly.p95_ms THEN excluded.p95_ms ELSE route_metrics_hourly.p95_ms END",
                [before_minute],
            )?;
            c.execute("DELETE FROM route_metrics WHERE minute < ?", [before_minute])?;
            c.execute("DELETE FROM route_metrics_hourly WHERE hour < ?", [before_minute / 60 - HOURS_KEPT])?;
            // Traffic between services, the same way (every column a count).
            c.execute(
                "INSERT INTO traffic_metrics_hourly (service, env, peer, hour, conns, bytes_in, bytes_out, resets) \
                 SELECT service, env, peer, minute / 60, SUM(conns), SUM(bytes_in), SUM(bytes_out), SUM(resets) FROM traffic_metrics WHERE minute < ? GROUP BY service, env, peer, minute / 60 \
                 ON CONFLICT (service, env, peer, hour) DO UPDATE SET conns = traffic_metrics_hourly.conns + excluded.conns, bytes_in = traffic_metrics_hourly.bytes_in + excluded.bytes_in, \
                 bytes_out = traffic_metrics_hourly.bytes_out + excluded.bytes_out, resets = traffic_metrics_hourly.resets + excluded.resets",
                [before_minute],
            )?;
            c.execute("DELETE FROM traffic_metrics WHERE minute < ?", [before_minute])?;
            c.execute("DELETE FROM traffic_metrics_hourly WHERE hour < ?", [before_minute / 60 - HOURS_KEPT])?;
            Ok(())
        })
    }

    /// Traffic minutes of `service` in `env` from its peers, added to what a minute has (a
    /// minute written again keeps both halves).
    pub fn put_traffic_minutes(&self, service: &str, env: &str, rows: &[crate::flows::TrafficRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.write(|c| {
            for r in rows {
                c.execute(
                    "INSERT INTO traffic_metrics (service, env, peer, minute, conns, bytes_in, bytes_out, resets) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (service, env, peer, minute) DO UPDATE SET conns = traffic_metrics.conns + excluded.conns, bytes_in = traffic_metrics.bytes_in + excluded.bytes_in, \
                     bytes_out = traffic_metrics.bytes_out + excluded.bytes_out, resets = traffic_metrics.resets + excluded.resets",
                    params![service, env, r.peer, r.minute, r.conns as i64, r.bytes_in as i64, r.bytes_out as i64, r.resets as i64],
                )?;
            }
            Ok(())
        })
    }

    /// What `service`'s peers sent it since `since_minute`, summed by (environment, peer): its
    /// minutes, and the hours they were rolled up into that begin at or after it (the hour
    /// `since_minute` falls in also holds minutes before it, so it counts only as minutes).
    pub fn traffic_to(&self, service: &str, since_minute: i64) -> Result<Vec<(String, String, [u64; 4])>> {
        let mut by: std::collections::BTreeMap<(String, String), [u64; 4]> = std::collections::BTreeMap::new();
        for (table, unit, since) in [("traffic_metrics", "minute", since_minute), ("traffic_metrics_hourly", "hour", (since_minute + 59).div_euclid(60))] {
            let rows = self.db.query(
                &format!("SELECT env, peer, SUM(conns), SUM(bytes_in), SUM(bytes_out), SUM(resets) FROM {table} WHERE service = ? AND {unit} >= ? GROUP BY env, peer"),
                params![service, since],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, [r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?])),
            )?;
            for (env, peer, n) in rows {
                let e = by.entry((env, peer)).or_default();
                for (a, b) in e.iter_mut().zip(n) {
                    *a += b.max(0) as u64;
                }
            }
        }
        Ok(by.into_iter().map(|((env, peer), n)| (env, peer, n)).collect())
    }

    /// Routes' minutes (`route` its label: `POST /api/checkout`), added to what a minute has (a
    /// minute written again, as a shutdown writes the current one, keeps both halves; its p95
    /// the higher).
    pub fn put_route_minutes(&self, service: &str, env: &str, rows: &[(String, MinuteRow)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.write(|c| {
            for (route, m) in rows {
                c.execute(
                    "INSERT INTO route_metrics (service, env, route, minute, requests, errors, p95_ms) VALUES (?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (service, env, route, minute) DO UPDATE SET requests = route_metrics.requests + excluded.requests, errors = route_metrics.errors + excluded.errors, \
                     p95_ms = CASE WHEN excluded.p95_ms > route_metrics.p95_ms THEN excluded.p95_ms ELSE route_metrics.p95_ms END",
                    params![service, env, route, m.minute, m.requests, m.errors, m.p95_ms],
                )?;
            }
            Ok(())
        })
    }

    /// One route's minutes since `since_minute`, and its hours before the first of them (as
    /// rows whose `minute` is the hour's first): what its objective is judged on.
    pub fn route_minutes(&self, service: &str, env: &str, route: &str, since_minute: i64) -> Result<(Vec<MinuteRow>, Vec<MinuteRow>)> {
        fn row(minute: i64, r: &code_sql::Row<'_>) -> code_sql::Result<MinuteRow> {
            Ok(MinuteRow { minute, requests: r.get(1)?, errors: r.get(2)?, p95_ms: r.get(3)?, ..Default::default() })
        }
        let minutes = self.db.query("SELECT minute, requests, errors, p95_ms FROM route_metrics WHERE service = ? AND env = ? AND route = ? AND minute >= ? ORDER BY minute", params![service, env, route, since_minute], |r| row(r.get(0)?, r))?;
        let first = minutes.first().map_or(i64::MAX, |m: &MinuteRow| m.minute);
        let hours = self
            .db
            .query("SELECT hour, requests, errors, p95_ms FROM route_metrics_hourly WHERE service = ? AND env = ? AND route = ? AND hour >= ? ORDER BY hour", params![service, env, route, since_minute / 60], |r| row(r.get::<_, i64>(0)? * 60, r))?
            .into_iter()
            .filter(|h| h.minute + 60 <= first)
            .collect();
        Ok((minutes, hours))
    }

    /// A volume's measured size this hour (one a service's owner takes hourly), and those past
    /// 90 days dropped.
    pub fn put_volume_hour(&self, service: &str, env: &str, hour: i64, bytes: u64) -> Result<()> {
        self.execute("INSERT INTO volume_hours (service, env, hour, bytes) VALUES (?, ?, ?, ?) ON CONFLICT (service, env, hour) DO UPDATE SET bytes = excluded.bytes", params![service, env, hour, bytes as i64])?;
        self.execute("DELETE FROM volume_hours WHERE service = ? AND env = ? AND hour < ?", params![service, env, hour - 90 * 24])?;
        Ok(())
    }

    /// A volume's sizes by the hour since `since_hour`, oldest first.
    pub fn volume_hours(&self, service: &str, env: &str, since_hour: i64) -> Result<Vec<(i64, u64)>> {
        Ok(self.db.query("SELECT hour, bytes FROM volume_hours WHERE service = ? AND env = ? AND hour >= ? ORDER BY hour", params![service, env, since_hour], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?)
    }

    /// An environment's hourly rollups since `since_hour`, as rows whose `minute` is the hour's
    /// first.
    pub fn hours(&self, service: &str, env: &str, since_hour: i64) -> Result<Vec<MinuteRow>> {
        Ok(self.db.query(
            "SELECT hour, requests, errors, p50_ms, p95_ms, p99_ms, cpu, memory_bytes, instances, cold_starts, cold_start_ms, egress_bytes, over_capacity FROM metrics_hourly WHERE service = ? AND env = ? AND hour >= ? ORDER BY hour",
            params![service, env, since_hour],
            |r| {
                Ok(MinuteRow {
                    minute: r.get::<_, i64>(0)? * 60,
                    requests: r.get(1)?,
                    errors: r.get(2)?,
                    p50_ms: r.get(3)?,
                    p95_ms: r.get(4)?,
                    p99_ms: r.get(5)?,
                    cpu: r.get(6)?,
                    memory_bytes: r.get(7)?,
                    instances: r.get(8)?,
                    cold_starts: r.get(9)?,
                    cold_start_ms: r.get(10)?,
                    egress_bytes: r.get(11)?,
                    over_capacity: r.get(12)?,
                })
            },
        )?)
    }

    /// Idempotency keys are for retries, which come within minutes: keep them a day.
    pub fn prune_deploy_keys(&self, before_ms: i64) -> Result<()> {
        self.execute("DELETE FROM deploy_keys WHERE created_at < ?", [before_ms])?;
        Ok(())
    }

    /// An hour of what roll stores for an environment (`what`: `logs`, `cache`), `gb` for that
    /// hour, metered once: the hour it was metered for is marked in the same write, so a restart
    /// or another node taking the service over never counts it twice. Whether it was metered now.
    pub fn meter_stored(&self, service: &str, env: &str, what: &str, hour: i64, gb: f64) -> Result<bool> {
        let key = format!("stored-{what}:{service}/{env}");
        self.write(|c| {
            let last: Option<i64> = c.query_row("SELECT value FROM state WHERE key = ?", [&key], |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok());
            if last.is_some_and(|l| l >= hour) {
                return Ok(false);
            }
            let n = c.execute("UPDATE usage SET stored_gb_hours = stored_gb_hours + ? WHERE service = ? AND env = ? AND hour = ?", params![gb, service, env, hour])?;
            if n == 0 {
                c.execute("INSERT INTO usage (service, env, hour, cpu_seconds, gb_seconds, requests, egress_bytes, build_seconds, stored_gb_hours) VALUES (?, ?, ?, 0, 0, 0, 0, 0, ?)", params![service, env, hour, gb])?;
            }
            c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, hour.to_string()])?;
            Ok(true)
        })
    }

    /// Add to an hour's usage.
    pub fn add_usage(&self, service: &str, env: &str, hour: i64, u: &UsageAdd) -> Result<()> {
        self.write(|c| {
            let n = c.execute(
                "UPDATE usage SET cpu_seconds = cpu_seconds + ?, gb_seconds = gb_seconds + ?, requests = requests + ?, egress_bytes = egress_bytes + ?, build_seconds = build_seconds + ?, stored_gb_hours = stored_gb_hours + ? WHERE service = ? AND env = ? AND hour = ?",
                params![u.cpu_seconds, u.gb_seconds, u.requests, u.egress_bytes, u.build_seconds, u.stored_gb_hours, service, env, hour],
            )?;
            if n == 0 {
                c.execute(
                    "INSERT INTO usage (service, env, hour, cpu_seconds, gb_seconds, requests, egress_bytes, build_seconds, stored_gb_hours) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![service, env, hour, u.cpu_seconds, u.gb_seconds, u.requests, u.egress_bytes, u.build_seconds, u.stored_gb_hours],
                )?;
            }
            Ok(())
        })
    }

    /// Usage per hour since `since_hour`: `(hour, usage)`.
    pub fn usage(&self, service: &str, env: Option<&str>, since_hour: i64) -> Result<Vec<(i64, UsageAdd)>> {
        let map = |r: &code_sql::Row<'_>| {
            Ok((r.get(0)?, UsageAdd { cpu_seconds: r.get(1)?, gb_seconds: r.get(2)?, requests: r.get(3)?, egress_bytes: r.get(4)?, build_seconds: r.get(5)?, stored_gb_hours: r.get(6)? }))
        };
        Ok(match env {
            Some(e) => self.db.query(
                "SELECT hour, cpu_seconds, gb_seconds, requests, egress_bytes, build_seconds, stored_gb_hours FROM usage WHERE service = ? AND env = ? AND hour >= ? ORDER BY hour",
                params![service, e, since_hour],
                map,
            )?,
            None => self.db.query(
                "SELECT hour, SUM(cpu_seconds), SUM(gb_seconds), SUM(requests), SUM(egress_bytes), SUM(build_seconds), SUM(stored_gb_hours) FROM usage WHERE service = ? AND hour >= ? GROUP BY hour ORDER BY hour",
                params![service, since_hour],
                map,
            )?,
        })
    }

    // ── pushes waiting for their checks ──

    pub fn set_redeploy_on_secrets(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET redeploy_on_secrets = ?, secrets_seen = NULL WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    pub fn set_secrets_seen(&self, service: &str, env: &str, digest: &str) -> Result<()> {
        self.execute("UPDATE environments SET secrets_seen = ? WHERE service = ? AND name = ?", params![digest, service, env])?;
        Ok(())
    }

    pub fn set_follow_tag(&self, service: &str, env: &str, on: bool) -> Result<()> {
        // Turned on or off, it starts again from what the tag points at then.
        self.execute("UPDATE environments SET follow_tag = ?, tag_seen = NULL WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    /// Its egress, and who set it (the person a closed environment's placeholders are made by).
    pub fn set_egress(&self, service: &str, env: &str, egress: &crate::model::Egress, by: Option<&str>) -> Result<()> {
        let j = egress.closed().then(|| serde_json::to_string(egress).expect("JSON"));
        self.execute("UPDATE environments SET egress = ?, egress_by = ? WHERE service = ? AND name = ?", params![j, by, service, env])?;
        Ok(())
    }

    pub fn set_heartbeats(&self, service: &str, env: &str, beats: &[crate::model::Heartbeat]) -> Result<()> {
        let stored: Vec<StoredHeartbeat> = beats.iter().cloned().map(Into::into).collect();
        let j = (!stored.is_empty()).then(|| serde_json::to_string(&stored).expect("heartbeats serialize"));
        self.execute("UPDATE environments SET heartbeats = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_freeze(&self, service: &str, env: &str, freeze: Option<&crate::freeze::Freeze>) -> Result<()> {
        let j = freeze.map(|f| serde_json::to_string(f).expect("a freeze serializes"));
        self.execute("UPDATE environments SET \"freeze\" = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_split(&self, service: &str, env: &str, split: Option<&crate::model::Split>) -> Result<()> {
        let j = split.map(|s| serde_json::to_string(s).expect("a split serializes"));
        self.execute("UPDATE environments SET split = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_pause_schedule(&self, service: &str, env: &str, p: Option<&crate::freeze::PauseSchedule>) -> Result<()> {
        let j = p.map(|p| serde_json::to_string(p).expect("a schedule serializes"));
        self.execute("UPDATE environments SET pause_schedule = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_redirects(&self, service: &str, env: &str, text: Option<&str>) -> Result<()> {
        self.execute("UPDATE environments SET redirects = ? WHERE service = ? AND name = ?", params![text, service, env])?;
        Ok(())
    }

    pub fn set_snippets(&self, service: &str, env: &str, snippets: &[crate::model::Snippet]) -> Result<()> {
        let j = (!snippets.is_empty()).then(|| serde_json::to_string(snippets).expect("snippets serialize"));
        self.execute("UPDATE environments SET snippets = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_mirror(&self, service: &str, env: &str, mirror: Option<&crate::model::Split>) -> Result<()> {
        let j = mirror.map(|s| serde_json::to_string(s).expect("a mirror serializes"));
        self.execute("UPDATE environments SET mirror = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_checks(&self, service: &str, env: &str, checks: &[crate::model::Check]) -> Result<()> {
        let j = (!checks.is_empty()).then(|| serde_json::to_string(checks).expect("checks serialize"));
        self.execute("UPDATE environments SET checks = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_routes(&self, service: &str, env: &str, routes: &[crate::model::Route]) -> Result<()> {
        let j = (!routes.is_empty()).then(|| serde_json::to_string(routes).expect("routes serialize"));
        self.execute("UPDATE environments SET routes = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_headers(&self, service: &str, env: &str, rules: &[crate::model::HeaderRule]) -> Result<()> {
        let j = (!rules.is_empty()).then(|| serde_json::to_string(rules).expect("JSON"));
        self.execute("UPDATE environments SET headers = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_firewall(&self, service: &str, env: &str, rules: &[crate::model::FirewallRule]) -> Result<()> {
        let j = (!rules.is_empty()).then(|| serde_json::to_string(rules).expect("JSON"));
        self.execute("UPDATE environments SET firewall = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_rate_limit(&self, service: &str, env: &str, limit: Option<&crate::model::RateLimit>) -> Result<()> {
        let j = limit.map(|l| serde_json::to_string(l).expect("JSON"));
        self.execute("UPDATE environments SET rate_limit = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    pub fn set_allow_ips(&self, service: &str, env: &str, rules: &[crate::model::IpRule]) -> Result<()> {
        let j = (!rules.is_empty()).then(|| serde_json::to_string(rules).expect("JSON"));
        self.execute("UPDATE environments SET allow_ips = ? WHERE service = ? AND name = ?", params![j, service, env])?;
        Ok(())
    }

    /// Change the environment's pages in one write (`set`: a page's HTML, or None for roll's).
    pub fn patch_pages(&self, service: &str, env: &str, set: &[(String, Option<String>)]) -> Result<()> {
        self.write(|c| {
            let j: Option<String> = c.query_row("SELECT pages FROM environments WHERE service = ? AND name = ?", [service, env], |r| r.get(0))?;
            let mut pages: crate::model::Pages = j.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
            for (k, v) in set {
                match k.as_str() {
                    "error" => pages.error = v.clone(),
                    _ => pages.maintenance = v.clone(),
                }
            }
            let j = (!pages.is_empty()).then(|| serde_json::to_string(&pages).expect("JSON"));
            c.execute("UPDATE environments SET pages = ? WHERE service = ? AND name = ?", params![j, service, env])?;
            Ok(())
        })
    }

    /// Hold the environment's deploys after `rollback` (or lift the hold): whether it changed.
    pub fn set_hold(&self, service: &str, env: &str, rollback: Option<&str>) -> Result<bool> {
        // Written only when it changes (whether it did is what's said); SQL both SQLite and Postgres take.
        let n = match rollback {
            Some(r) => self.execute("UPDATE environments SET held_by = ? WHERE service = ? AND name = ? AND (held_by IS NULL OR held_by <> ?)", params![r, service, env, r])?,
            None => self.execute("UPDATE environments SET held_by = NULL WHERE service = ? AND name = ? AND held_by IS NOT NULL", params![service, env])?,
        };
        Ok(n > 0)
    }

    pub fn set_paused(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET paused = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    /// An environment its pause schedule paused is resumed, only while the schedule's mark
    /// (`key`, as it was read: `mark`) is still there, in one write that takes the mark: whether
    /// it was. Anything that pauses it for good in between (a transfer's accept) takes the mark
    /// in its own write, so a schedule that read the mark just before resumes nothing.
    pub fn resume_scheduled(&self, service: &str, env: &str, key: &str, mark: &str) -> Result<bool> {
        self.write(|c| {
            if c.execute("DELETE FROM state WHERE key = ? AND value = ?", [key, mark])? == 0 {
                return Ok(false);
            }
            c.execute("UPDATE environments SET paused = 0 WHERE service = ? AND name = ?", [service, env])?;
            Ok(true)
        })
    }

    /// A new generated name for an environment: refused when another environment has it.
    pub fn set_slug(&self, service: &str, env: &str, slug: &str) -> Result<()> {
        self.write(|c| {
            let taken = c.query_row("SELECT 1 FROM environments WHERE slug = ? AND NOT (service = ? AND name = ?)", params![slug, service, env], |_| Ok(())).optional()?.is_some();
            if taken {
                return Err(Error::Refused(Code::NameTaken, format!("{slug} is taken")));
            }
            c.execute("UPDATE environments SET slug = ? WHERE service = ? AND name = ?", params![slug, service, env])?;
            Ok(())
        })
    }

    pub fn set_maintenance(&self, service: &str, env: &str, message: Option<&str>) -> Result<()> {
        self.execute("UPDATE environments SET maintenance = ? WHERE service = ? AND name = ?", params![message, service, env])?;
        Ok(())
    }

    pub fn set_badge(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET badge = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    pub fn set_approvals(&self, service: &str, env: &str, n: u32) -> Result<()> {
        self.execute("UPDATE environments SET approvals = ? WHERE service = ? AND name = ?", params![(n > 0).then_some(n as i64), service, env])?;
        Ok(())
    }

    /// `who` approves `deployment` (again: nothing new), in one write: everyone who has, oldest
    /// first, and whether this approval is the one that made `needed` (those other than `author`).
    pub fn approve(&self, deployment: &str, who: &str, author: Option<&str>, at: i64, needed: u32) -> Result<(Vec<String>, bool)> {
        self.write(|c| {
            let fresh = c.execute("INSERT INTO deploy_approvals (deployment, approver, at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING", params![deployment, who, at])? > 0;
            let all: Vec<String> = c.query("SELECT approver FROM deploy_approvals WHERE deployment = ? ORDER BY at, approver", [deployment], |r| r.get(0))?;
            let counted = all.iter().filter(|a| Some(a.as_str()) != author).count() as u32;
            Ok((all, fresh && counted == needed))
        })
    }

    /// A sandbox made, if its environment has fewer than `max` (one write: two at once can't
    /// both take the last place).
    pub fn add_sandbox(&self, s: &crate::sandboxes::Sandbox, name: &str, max: usize) -> Result<bool> {
        self.write(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM sandboxes WHERE service = ? AND env = ?", [&s.service, &s.environment], |r| r.get(0))?;
            if n as usize >= max {
                return Ok(false);
            }
            c.execute(
                "INSERT INTO sandboxes (id, service, env, name, image, cpu, memory_mb, variables, network, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![s.id, s.service, s.environment, name, s.image, s.cpu, s.memory_mb, s.variables as i64, s.network, s.created_at, s.expires_at],
            )?;
            Ok::<_, Error>(true)
        })
    }

    /// An environment's sandboxes (every owned one past `expired_before` with None), and each one's container.
    pub fn sandboxes(&self, service: Option<&str>, env: Option<&str>, expired_before: Option<i64>) -> Result<Vec<(crate::sandboxes::Sandbox, String)>> {
        let row = |r: &code_sql::Row<'_>| -> code_sql::Result<(crate::sandboxes::Sandbox, String)> {
            Ok((
                crate::sandboxes::Sandbox {
                    id: r.get(0)?,
                    service: r.get(1)?,
                    environment: r.get(2)?,
                    image: r.get(4)?,
                    cpu: r.get(5)?,
                    memory_mb: r.get::<_, i64>(6)? as u32,
                    variables: r.get::<_, i64>(7)? != 0,
                    network: r.get(8)?,
                    created_at: r.get(9)?,
                    expires_at: r.get(10)?,
                },
                r.get(3)?,
            ))
        };
        const COLS: &str = "id, service, env, name, image, cpu, memory_mb, variables, network, created_at, expires_at";
        Ok(match (service, env, expired_before) {
            (Some(s), Some(e), _) => self.db.query(&format!("SELECT {COLS} FROM sandboxes WHERE service = ? AND env = ? ORDER BY created_at"), [s, e], row)?,
            (Some(s), None, _) => self.db.query(&format!("SELECT {COLS} FROM sandboxes WHERE service = ? ORDER BY created_at"), [s], row)?,
            (None, _, Some(t)) => self.db.query(&format!("SELECT {COLS} FROM sandboxes WHERE expires_at <= ? ORDER BY expires_at"), [t], row)?,
            (None, _, None) => self.db.query(&format!("SELECT {COLS} FROM sandboxes ORDER BY created_at"), (), row)?,
        })
    }

    pub fn set_peering(&self, service: &str, env: &str, p: &crate::peering::PrivateNetwork, maker: &str) -> Result<()> {
        let routes = serde_json::to_string(&p.routes).map_err(|e| Error::Internal(e.to_string()))?;
        self.execute(
            "INSERT INTO env_peering (service, env, kind, secret, maker, routes) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service, env) DO UPDATE SET kind = excluded.kind, secret = excluded.secret, maker = excluded.maker, routes = excluded.routes",
            params![service, env, crate::peering::kind_column(p), p.secret, maker, routes],
        )?;
        Ok(())
    }

    /// An environment's private network and who its reference is read as.
    pub fn peering(&self, service: &str, env: &str) -> Result<Option<(crate::peering::PrivateNetwork, String)>> {
        Ok(self.db.query_row("SELECT kind, secret, maker, routes FROM env_peering WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).optional()?.map(|(kind, secret, maker, routes)| {
            let (kind, login_server) = crate::peering::from_kind_column(&kind);
            (crate::peering::PrivateNetwork { kind, secret, routes: serde_json::from_str(&routes).unwrap_or_default(), login_server }, maker)
        }))
    }

    /// Every environment with a private network: (service, env).
    pub fn peerings(&self) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT service, env FROM env_peering", (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    pub fn delete_peering(&self, service: &str, env: &str) -> Result<bool> {
        Ok(self.execute("DELETE FROM env_peering WHERE service = ? AND env = ?", [service, env])? > 0)
    }

    pub fn set_deploy_overrides(&self, deployment: &str, vars: &std::collections::BTreeMap<String, String>) -> Result<()> {
        let sealed = self.sealer.seal(&format!("deploy-overrides:{deployment}"), &serde_json::to_string(vars).map_err(|e| Error::Internal(e.to_string()))?);
        self.execute("INSERT INTO deploy_overrides (deployment, vars, seen_at) VALUES (?, ?, ?) ON CONFLICT (deployment) DO NOTHING", params![deployment, sealed, self.now()?])?;
        Ok(())
    }

    /// A deployment's own variable values, if it has any.
    pub fn deploy_overrides(&self, deployment: &str) -> Result<Option<std::collections::BTreeMap<String, String>>> {
        let Some(sealed) = self.db.query_row("SELECT vars FROM deploy_overrides WHERE deployment = ?", [deployment], |r| r.get::<_, String>(0)).optional()? else { return Ok(None) };
        let json = self.sealer.open(&format!("deploy-overrides:{deployment}"), &sealed)?;
        Ok(Some(serde_json::from_str(&json).map_err(|e| Error::Internal(e.to_string()))?))
    }

    /// Its URL was visited now (what keeps it from the prune).
    pub fn touch_deploy_overrides(&self, deployment: &str) -> Result<()> {
        self.execute("UPDATE deploy_overrides SET seen_at = ? WHERE deployment = ?", params![self.now()?, deployment])?;
        Ok(())
    }

    /// View `name` of `d.rollback_of` (`d` its no-traffic deployment) with values of its own,
    /// sealed as a view's are: its record, its deployment and its values in one write, so nothing
    /// runs the deployment before it's known as a view. None past `max` in the environment. One
    /// of that name already there is answered as it is (false), whatever it runs.
    pub fn create_view(&self, service: &str, env: &str, name: &str, d: NewDeployment, vars: &std::collections::BTreeMap<String, String>, max: usize) -> Result<(ViewRow, bool)> {
        let id = new_id("dep");
        let now = self.now()?;
        let sealed = self.sealer.seal(&format!("deploy-overrides:{id}"), &serde_json::to_string(vars).map_err(|e| Error::Internal(e.to_string()))?);
        let source = d.rollback_of.clone().ok_or_else(|| Error::Internal("a view names the deployment it runs".into()))?;
        self.write(|c| {
            if let Some(had) = c.query_row("SELECT name, source, deployment FROM env_views WHERE service = ? AND env = ? AND name = ?", [service, env, name], view_row).optional()? {
                return Ok((had, false));
            }
            let n: i64 = c.query_row("SELECT COUNT(*) FROM env_views WHERE service = ? AND env = ?", [service, env], |r| r.get(0))?;
            if n as usize >= max {
                return Err(Error::Refused(Code::LimitReached, format!("{env} has {max} views, the most it may: delete one first")));
            }
            let (made, _) = self.insert_deployment(c, &id, now, service, env, &d, "", None, false)?;
            c.execute("INSERT INTO deploy_overrides (deployment, vars, seen_at) VALUES (?, ?, ?)", params![made.id, sealed, now])?;
            c.execute("INSERT INTO env_views (service, env, name, source, deployment, created_at) VALUES (?, ?, ?, ?, ?, ?)", params![service, env, name, source, made.id, now])?;
            self.made(c, now, "deployment", &made.id)?;
            Ok((ViewRow { name: name.to_string(), source: source.clone(), deployment: made.id }, true))
        })
    }

    pub fn view(&self, service: &str, env: &str, name: &str) -> Result<Option<ViewRow>> {
        Ok(self.db.query_row("SELECT name, source, deployment FROM env_views WHERE service = ? AND env = ? AND name = ?", [service, env, name], view_row).optional()?)
    }

    /// The deployments of the service's views (of `env`'s only, with one): their networks go
    /// with them ([`crate::view_network_name`]).
    pub fn view_deployments(&self, service: &str, env: Option<&str>) -> Result<Vec<String>> {
        Ok(match env {
            Some(e) => self.db.query("SELECT deployment FROM env_views WHERE service = ? AND env = ?", [service, e], |r| r.get(0))?,
            None => self.db.query("SELECT deployment FROM env_views WHERE service = ?", [service], |r| r.get(0))?,
        })
    }

    /// The view whose deployment `deployment` is, if it's one's.
    pub fn view_of(&self, deployment: &str) -> Result<Option<ViewRow>> {
        Ok(self.db.query_row("SELECT name, source, deployment FROM env_views WHERE deployment = ?", [deployment], view_row).optional()?)
    }

    /// View `name` dropped: its record and values, and its deployment removed (nothing runs it
    /// again). The deployment it had, if there was one.
    pub fn delete_view(&self, service: &str, env: &str, name: &str) -> Result<Option<String>> {
        let now = self.now()?;
        self.write(|c| {
            let had: Vec<String> = c.query("SELECT deployment FROM env_views WHERE service = ? AND env = ? AND name = ?", [service, env, name], |r| r.get(0))?;
            drop_views_in(c, &had, now)?;
            Ok::<_, Error>(had.into_iter().next())
        })
    }

    /// [`Store::set_ready`] without the `deploy.ready` event: a deployment with its own values is
    /// a view (an earlier push), never something to put live.
    pub fn set_ready_quiet(&self, id: &str) -> Result<bool> {
        let now = self.now()?;
        Ok(self.execute("UPDATE deployments SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ? AND status = ?", params![DeployStatus::Ready.as_str(), now, id, DeployStatus::Deploying.as_str()])? > 0)
    }

    /// An environment's hours (`metrics_hourly`): requests, errors and p95, for those it has.
    pub fn hours_of(&self, service: &str, env: &str, hours: &[i64]) -> Result<Vec<(i64, i64, f64)>> {
        let mut out = Vec::new();
        for h in hours {
            if let Some(r) = self.db.query_row("SELECT requests, errors, p95_ms FROM metrics_hourly WHERE service = ? AND env = ? AND hour = ?", params![service, env, h], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?))).optional()? {
                out.push(r);
            }
        }
        Ok(out)
    }

    pub fn project_signing(&self, project: &str) -> Result<Option<(Vec<String>, bool)>> {
        Ok(self.db.query_row("SELECT keys, required FROM project_signing WHERE project = ?", [project], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional()?.map(|(k, r)| (serde_json::from_str(&k).unwrap_or_default(), r != 0)))
    }

    pub fn set_project_signing(&self, project: &str, keys: &[String], required: bool) -> Result<()> {
        self.execute(
            "INSERT INTO project_signing (project, keys, required) VALUES (?, ?, ?) ON CONFLICT (project) DO UPDATE SET keys = excluded.keys, required = excluded.required",
            params![project, serde_json::to_string(keys).map_err(|e| Error::Internal(e.to_string()))?, required as i64],
        )?;
        Ok(())
    }

    pub fn delete_project_signing(&self, project: &str) -> Result<()> {
        self.execute("DELETE FROM project_signing WHERE project = ?", [project])?;
        Ok(())
    }

    pub fn mark_deploy_closed(&self, deployment: &str) -> Result<()> {
        self.execute("INSERT INTO deploy_closed (deployment) VALUES (?) ON CONFLICT (deployment) DO NOTHING", [deployment])?;
        Ok(())
    }

    /// Whether any service of `project` is closed in `env`: its environment's row, the live
    /// deployment it runs (one deployed closed before it was opened), or one of `draining` (still
    /// finishing its requests) that was deployed closed.
    pub fn closed_in_use(&self, project: &str, env: &str, draining: &[String]) -> Result<bool> {
        for d in draining {
            let n: i64 = self.db.query_row("SELECT COUNT(*) FROM deploy_closed WHERE deployment = ?", [d], |r| r.get(0))?;
            if n > 0 {
                return Ok(true);
            }
        }
        for svc in self.services(Some(project))? {
            let Ok(row) = self.environment(&svc.id, env) else { continue };
            if row.egress.closed() {
                return Ok(true);
            }
            if let Some(active) = row.active {
                let n: i64 = self.db.query_row("SELECT COUNT(*) FROM deploy_closed WHERE deployment = ?", [&active], |r| r.get(0))?;
                if n > 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn delete_sandbox(&self, id: &str) -> Result<bool> {
        Ok(self.execute("DELETE FROM sandboxes WHERE id = ?", [id])? > 0)
    }

    pub fn add_orphan_branch(&self, kind: LinkKind, r#ref: &str, kept: &str) -> Result<()> {
        self.execute("INSERT INTO orphan_branches (kind, ref, kept, at) VALUES (?, ?, ?, ?) ON CONFLICT (kind, ref, kept) DO NOTHING", params![kind.as_str(), r#ref, kept, self.now()?])?;
        Ok(())
    }

    /// The oldest `limit` branches whose delete is still to be done.
    pub fn orphan_branches(&self, limit: usize) -> Result<Vec<(LinkKind, String, String)>> {
        let rows: Vec<(String, String, String)> = self.db.query("SELECT kind, ref, kept FROM orphan_branches ORDER BY at LIMIT ?", [limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.into_iter().map(|(k, r, kept)| Ok((LinkKind::parse(&k)?, r, kept))).collect()
    }

    /// The records of branches (`kept`), each as `now` makes it where that says something else
    /// ([`crate::integrations::Resources::branch_record`]): how many rows changed, by the resource's kind. One that can't be read or
    /// changed stays as it is and is said; the others don't wait for it.
    pub fn renew_branch_records(&self, now: impl Fn(LinkKind, &str) -> anyhow::Result<Option<String>>) -> Result<BTreeMap<String, usize>> {
        let records: Vec<(String, String)> = self.db.query("SELECT kind, kept FROM env_branches UNION SELECT kind, kept FROM orphan_branches", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut renewed = BTreeMap::new();
        for (kind, was) in records {
            // Environments that share a branch are found by its record, so all of one change at once, in a write like those that take, claim
            // and drop branches: one that came between would find its branch used by nobody else, and delete it under the others.
            let renew = || -> anyhow::Result<usize> {
                let Some(is) = now(LinkKind::parse(&kind)?, &was)? else { return Ok(0) };
                Ok(self.db.write_erasing(|c| {
                    let rows = c.execute("UPDATE env_branches SET kept = ? WHERE kind = ? AND kept = ?", params![is, kind, was])?;
                    c.execute("INSERT INTO orphan_branches (kind, ref, kept, at) SELECT kind, ref, ?, at FROM orphan_branches WHERE kind = ? AND kept = ? ON CONFLICT (kind, ref, kept) DO NOTHING", params![is, kind, was])?;
                    Ok::<_, code_sql::Error>(rows + c.execute("DELETE FROM orphan_branches WHERE kind = ? AND kept = ?", params![kind, was])?)
                })?)
            };
            match renew() {
                Ok(0) => {}
                Ok(n) => *renewed.entry(kind).or_default() += n,
                Err(e) => tracing::warn!(kind, error = %e, "apps: a branch's record couldn't be renewed"),
            }
        }
        Ok(renewed)
    }

    pub fn forget_orphan_branch(&self, kind: LinkKind, r#ref: &str, kept: &str) -> Result<()> {
        self.execute("DELETE FROM orphan_branches WHERE kind = ? AND ref = ? AND kept = ?", params![kind.as_str(), r#ref, kept])?;
        Ok(())
    }

    /// A data copy's login, recorded as soon as it's made (`kept`: what ends it; never its URL).
    pub fn add_copy_login(&self, service: &str, kind: LinkKind, r#ref: &str, kept: &str) -> Result<()> {
        self.execute("INSERT INTO copy_logins (service, kind, ref, kept, at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (kind, ref, kept) DO NOTHING", params![service, kind.as_str(), r#ref, kept, self.now()?])?;
        Ok(())
    }

    /// The oldest `limit` copy logins still to end: each one's service, and what ends it.
    pub fn copy_logins(&self, limit: usize) -> Result<Vec<(String, LinkKind, String, String)>> {
        let rows: Vec<(String, String, String, String)> = self.db.query("SELECT service, kind, ref, kept FROM copy_logins ORDER BY at LIMIT ?", [limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.into_iter().map(|(s, k, r, kept)| Ok((s, LinkKind::parse(&k)?, r, kept))).collect()
    }

    pub fn forget_copy_login(&self, kind: LinkKind, r#ref: &str, kept: &str) -> Result<()> {
        self.execute("DELETE FROM copy_logins WHERE kind = ? AND ref = ? AND kept = ?", params![kind.as_str(), r#ref, kept])?;
        Ok(())
    }

    /// A followed copy's record, made before anything is made for it (`source`: its source's
    /// URL and how it's dialed, sealed to this row).
    pub fn add_copy_follow(&self, f: &CopyFollow, source: &str) -> Result<()> {
        let sealed = self.sealer.seal(&format!("copy-follow:{}", f.id), source);
        self.execute(
            "INSERT INTO copy_follows (id, service, env, ref, name, publication, made_publication, source, state, slot, subscribed, started) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, ?)",
            params![f.id, f.service, f.env, f.target_ref, f.name, f.publication, f.made_publication as i64, sealed, f.state.as_str(), self.now()?],
        )?;
        Ok(())
    }

    /// Every followed copy's record, oldest first.
    pub fn copy_follows(&self) -> Result<Vec<CopyFollow>> {
        let rows = self.db.query(&format!("SELECT {FOLLOW_COLS} FROM copy_follows ORDER BY started"), params![], follow_row)?;
        rows.into_iter().collect()
    }

    pub fn copy_follow(&self, id: &str) -> Result<Option<CopyFollow>> {
        self.db.query_row(&format!("SELECT {FOLLOW_COLS} FROM copy_follows WHERE id = ?"), [id], follow_row).optional()?.transpose()
    }

    /// A followed copy's source, opened.
    pub fn copy_follow_source(&self, id: &str) -> Result<String> {
        let sealed: String = self.db.query_row("SELECT source FROM copy_follows WHERE id = ?", [id], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("copy {id}")))?;
        self.sealer.open(&format!("copy-follow:{id}"), &sealed)
    }

    /// Its state moved to `to` if it's one of `from` now (one compare-and-swap): whether it moved.
    pub fn move_copy_follow(&self, id: &str, from: &[FollowState], to: FollowState) -> Result<bool> {
        let from: Vec<String> = from.iter().map(|s| format!("'{}'", s.as_str())).collect();
        let n = self.execute(&format!("UPDATE copy_follows SET state = ? WHERE id = ? AND state IN ({})", from.join(", ")), params![to.as_str(), id])?;
        Ok(n > 0)
    }

    /// What may be there now: the source's slot (and the publication the copy made), the
    /// target's subscription.
    pub fn mark_copy_follow(&self, id: &str, slot: Option<bool>, subscribed: Option<bool>) -> Result<()> {
        if let Some(on) = slot {
            self.execute("UPDATE copy_follows SET slot = ? WHERE id = ?", params![on as i64, id])?;
        }
        if let Some(on) = subscribed {
            self.execute("UPDATE copy_follows SET subscribed = ? WHERE id = ?", params![on as i64, id])?;
        }
        Ok(())
    }

    // A cutover's steps, each a compare-and-swap on the cutover that holds the follow
    // ([`CopyFollow::cutover`]; "" for one from before cutovers were named): one that lost it
    // (another process took the follow over) changes nothing.

    /// A cutover starts on a copy that follows its source.
    pub fn copy_follow_cutover(&self, id: &str, cutover: &str) -> Result<bool> {
        Ok(self.execute("UPDATE copy_follows SET state = 'cutting_over', cutover = ?, stopped = 0 WHERE id = ? AND state = 'following'", params![cutover, id])? > 0)
    }

    /// Whether `cutover` still holds the follow, cutting over.
    pub fn copy_follow_holds(&self, id: &str, cutover: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM copy_follows WHERE id = ? AND state = 'cutting_over' AND COALESCE(cutover, '') = ?", params![id, cutover], |_| Ok(())).optional()?.is_some())
    }

    /// What the cutover is about to stop, or has stopped, so far ([`CopyFollow::stopped`]).
    pub fn copy_follow_stopped(&self, id: &str, cutover: &str, stopped: u8) -> Result<bool> {
        Ok(self.execute("UPDATE copy_follows SET stopped = ? WHERE id = ? AND state = 'cutting_over' AND COALESCE(cutover, '') = ?", params![stopped as i64, id, cutover])? > 0)
    }

    /// The cutover stopped before ending the follow, and what it stopped was put back: the copy
    /// follows its source again.
    pub fn copy_follow_back(&self, id: &str, cutover: &str) -> Result<bool> {
        Ok(self.execute("UPDATE copy_follows SET state = 'following', cutover = NULL, stopped = 0 WHERE id = ? AND state = 'cutting_over' AND COALESCE(cutover, '') = ?", params![id, cutover])? > 0)
    }

    /// The cutover ends the follow: from here the target is the database, and the environment's
    /// redeploy onto it is what's left (the record stays for it).
    pub fn copy_follow_cut_over(&self, id: &str, cutover: &str) -> Result<bool> {
        Ok(self.execute("UPDATE copy_follows SET state = 'ending' WHERE id = ? AND state = 'cutting_over' AND COALESCE(cutover, '') = ?", params![id, cutover])? > 0)
    }

    /// The cutover's redeploy is done (or failed, said where it ran): the record is the end's
    /// only, forgotten now if nothing is left to drop.
    pub fn copy_follow_redeployed(&self, id: &str) -> Result<()> {
        self.execute("UPDATE copy_follows SET cutover = NULL, stopped = 0 WHERE id = ?", [id])?;
        self.execute("DELETE FROM copy_follows WHERE id = ? AND state = 'ending' AND slot = 0 AND subscribed = 0", [id])?;
        Ok(())
    }

    /// It follows from now on.
    pub fn copy_follow_following(&self, id: &str) -> Result<()> {
        self.execute("UPDATE copy_follows SET state = 'following', following_since = ? WHERE id = ? AND state = 'copying'", params![self.now()?, id])?;
        Ok(())
    }

    /// Its warning before an abandoned follow is ended went out.
    pub fn copy_follow_warned(&self, id: &str) -> Result<()> {
        self.execute("UPDATE copy_follows SET warned = 1 WHERE id = ?", [id])?;
        Ok(())
    }

    /// What's left to do by hand, when ending it couldn't (none: nothing).
    pub fn copy_follow_said(&self, id: &str, said: Option<&str>) -> Result<()> {
        self.execute("UPDATE copy_follows SET said = ? WHERE id = ?", params![said, id])?;
        Ok(())
    }

    pub fn forget_copy_follow(&self, id: &str) -> Result<()> {
        self.execute("DELETE FROM copy_follows WHERE id = ?", [id])?;
        Ok(())
    }

    /// Whether the environment's schedules run (`scheduled`, default true).
    pub fn scheduled(&self, service: &str, env: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM env_unscheduled WHERE service = ? AND env = ?", [service, env], |_| Ok(())).optional()?.is_none())
    }

    /// Every environment whose schedules don't run, for a tick's one read.
    pub fn unscheduled(&self) -> Result<std::collections::HashSet<(String, String)>> {
        Ok(self.db.query("SELECT service, env FROM env_unscheduled", (), |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    pub fn set_scheduled(&self, service: &str, env: &str, on: bool) -> Result<()> {
        match on {
            true => self.execute("DELETE FROM env_unscheduled WHERE service = ? AND env = ?", [service, env])?,
            false => self.execute("INSERT INTO env_unscheduled (service, env) VALUES (?, ?) ON CONFLICT (service, env) DO NOTHING", [service, env])?,
        };
        Ok(())
    }

    /// Whether `env` of `service` is protected (docs/members.md: what a developer's default rules
    /// don't reach). Production is; a preview (an ephemeral environment) never is; any other is
    /// while it has no data of its own and the service links a resource with data, because then
    /// production's links reach it (`Apps::variables_for`: its `DATABASE_URL` is production's). An
    /// environment not made yet is judged as one without data of its own. One with data of its
    /// own is too until each branch it gets is made and known to be masked (review 37, finding 1):
    /// a branch is a copy of production's rows, and it counts as masked only when its record says
    /// what roll previews masked (`"masked": {"fields": <n>, "rules": "<digest>"}`, `n` above 0)
    /// under the rules its resource is masked under now (`digest`: [`crate::integrations::Resources::mask_digest`]).
    /// Anything else (a node without roll previews, a kind nothing masks, a record from before
    /// previews said so: `"masked": true`, rules changed since) is production's rows in the clear
    /// and keeps the environment protected. A link the project's previews leave out holds no data
    /// there. The one function the gate's resolver and apps' own second checks ask
    /// ([`crate::Apps::env_protected`]). `Err`: it can't be told now.
    #[allow(clippy::type_complexity)]
    pub fn env_protected(&self, service: &str, env: &str, digest: &dyn Fn(&str, LinkKind, &str) -> Result<Option<String>>) -> Result<bool> {
        if env == crate::model::PRODUCTION {
            return Ok(true);
        }
        // Only a service's environment is judged: anything else is an error (unknown, protected).
        let (svc, _) = self.service_any(service)?;
        match self.environment(service, env) {
            Ok(e) if e.ephemeral => return Ok(false),
            Ok(_) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let links = self.links(service)?;
        if !links.iter().any(|(k, _, _)| *k != crate::model::LinkKind::Service) {
            return Ok(false);
        }
        if !self.env_data(service, env)? {
            return Ok(true);
        }
        let made: Vec<Branched> = self.db.query("SELECT kind, ref, kept FROM env_branches WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let left_out = self.env_left_out(service, env)?;
        let linked: Vec<(LinkKind, String)> = links.into_iter().map(|(k, r, _)| (k, r)).collect();
        in_the_clear(&linked, &left_out, &made, &|k, r| digest(&svc.project, k, r))
    }

    /// Every environment of each of `services`, with what [`Store::env_protected`] says of it, in
    /// one read of each table whatever their number (a project's page asks about all of its
    /// services at once). A service that isn't there is left out.
    pub fn environments_seen(&self, services: &[String], digest: &dyn Fn(&str, LinkKind, &str) -> Option<String>) -> Result<HashMap<String, Vec<EnvironmentSeen>>> {
        if services.is_empty() {
            return Ok(HashMap::new());
        }
        let these = vec!["?"; services.len()].join(", ");
        let of = |table: &str, cols: &str| format!("SELECT service, {cols} FROM {table} WHERE service IN ({these})");
        let (projects, envs, links, own, made, left) = self.db.read(|c| {
            let projects: HashMap<String, String> = c.query(&format!("SELECT id, project FROM services WHERE id IN ({these})"), services, |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            let envs: Vec<(String, String, bool)> = c.query(&format!("{} ORDER BY created_at, name", of("environments", "name, ephemeral")), services, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut links: HashMap<String, Vec<(LinkKind, String)>> = HashMap::new();
            for (s, k, r) in c.query(&of("links", "kind, ref"), services, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                links.entry(s).or_default().push((LinkKind::parse(&k)?, r));
            }
            let own: HashSet<(String, String)> = c.query(&of("env_data", "env"), services, |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
            let mut made: HashMap<(String, String), Vec<Branched>> = HashMap::new();
            for (s, e, b) in c.query(&of("env_branches", "env, kind, ref, kept"), services, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, (r.get(2)?, r.get(3)?, r.get(4)?))))? {
                made.entry((s, e)).or_default().push(b);
            }
            let mut left: HashMap<(String, String), Vec<NoCopy>> = HashMap::new();
            for (s, e, k, r, why, failed) in c.query(&of("env_left_out", "env, kind, ref, why, failed"), services, |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, bool>(5)?))
            })? {
                left.entry((s, e)).or_default().push(NoCopy { kind: LinkKind::parse(&k)?, r#ref: r, why, failed });
            }
            Ok::<_, Error>((projects, envs, links, own, made, left))
        })?;
        let mut out: HashMap<String, Vec<EnvironmentSeen>> = projects.keys().map(|s| (s.clone(), Vec::new())).collect();
        for (service, env, ephemeral) in envs {
            let Some(project) = projects.get(&service) else { continue };
            let linked = links.get(&service).map_or(&[][..], Vec::as_slice);
            let at = (service.clone(), env.clone());
            let protected = env == crate::model::PRODUCTION
                || (!ephemeral
                    && linked.iter().any(|(k, _)| *k != LinkKind::Service)
                    && (!own.contains(&at) || in_the_clear(linked, left.get(&at).map_or(&[][..], Vec::as_slice), made.get(&at).map_or(&[][..], Vec::as_slice), &|k, r| Ok(digest(project, k, r)))?));
            out.entry(service).or_default().push(EnvironmentSeen { name: env, preview: ephemeral, protected });
        }
        Ok(out)
    }

    /// Whether the environment has data of its own (`data: "branch"`).
    pub fn env_data(&self, service: &str, env: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM env_data WHERE service = ? AND env = ?", [service, env], |_| Ok(())).optional()?.is_some())
    }

    pub fn set_env_data(&self, service: &str, env: &str, on: bool) -> Result<()> {
        match on {
            true => self.execute("INSERT INTO env_data (service, env) VALUES (?, ?) ON CONFLICT (service, env) DO NOTHING", [service, env])?,
            false => self.execute("DELETE FROM env_data WHERE service = ? AND env = ?", [service, env])?,
        };
        Ok(())
    }

    /// Who else uses a linked resource's main branch (a roll Postgres project, a Redis database)
    /// than `service`'s environment `env`: every other environment linking it that has no data of
    /// its own (`data: "branch"`), of any service, previews aside (theirs is roll previews' branch).
    /// `<service name>/<environment>`, sorted.
    pub fn sharing(&self, kind: LinkKind, r#ref: &str, service: &str, env: &str) -> Result<Vec<String>> {
        Ok(self.db.query(
            "SELECT s.name || '/' || e.name FROM links l JOIN environments e ON e.service = l.service JOIN services s ON s.id = l.service \
             WHERE l.kind = ? AND l.ref = ? AND e.ephemeral = 0 AND NOT (e.service = ? AND e.name = ?) \
             AND NOT EXISTS (SELECT 1 FROM env_data d WHERE d.service = e.service AND d.env = e.name) ORDER BY 1",
            params![kind.as_str(), r#ref, service, env],
            |r| r.get(0),
        )?)
    }

    /// The environment's branches of its linked databases.
    pub fn env_branches(&self, service: &str, env: &str) -> Result<Vec<(LinkKind, String, crate::integrations::Minted)>> {
        let rows: Vec<(String, String, String, String)> = self.db.query("SELECT kind, ref, kept, vars FROM env_branches WHERE service = ? AND env = ? ORDER BY kind, ref", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.into_iter()
            .map(|(k, r, kept, sealed)| {
                let vars = serde_json::from_str(&self.sealer.open(&format!("branch:{service}:{env}:{k}:{r}"), &sealed)?).unwrap_or_default();
                Ok((LinkKind::parse(&k)?, r, crate::integrations::Minted { vars, kept }))
            })
            .collect()
    }

    /// Every environment with data of its own holding a branch of a `kind` resource: (service,
    /// environment, the branch's `kept`).
    pub fn env_branches_of(&self, kind: LinkKind) -> Result<Vec<(String, String, String)>> {
        Ok(self.db.query(
            "SELECT b.service, b.env, b.kept FROM env_branches b JOIN env_data d ON d.service = b.service AND d.env = b.env WHERE b.kind = ? ORDER BY b.service, b.env",
            [kind.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    /// One branch per project, environment and resource (review 37, finding 3), claimed in one
    /// write before it's made: [`BranchClaim::Have`] when `service`'s environment has it already
    /// or another service's of the project made it (kept for `service` too: an environment's
    /// services share one, and a drop running beside it sees this row and keeps the branch);
    /// [`BranchClaim::Waiting`] while another request makes it; else [`BranchClaim::Mine`], to make
    /// as `name` and record with [`Self::put_env_branch`] (or let go with
    /// [`Self::release_branch_claim`]). A claim its maker stopped keeping fresh is taken over, the
    /// branch it may have made an orphan.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_env_branch(&self, service: &str, project: &str, env: &str, kind: LinkKind, r#ref: &str, name: &str, now: i64) -> Result<BranchClaim> {
        let k = kind.as_str();
        self.write(|c| {
            if c.query_row("SELECT 1 FROM env_branches WHERE service = ? AND env = ? AND kind = ? AND ref = ?", params![service, env, k, r#ref], |_| Ok(())).optional()?.is_some() {
                return Ok(BranchClaim::Have);
            }
            let row: Option<(String, String, String)> = c
                .query_row(
                    "SELECT b.service, b.kept, b.vars FROM env_branches b JOIN services s ON s.id = b.service WHERE s.project = ? AND b.env = ? AND b.kind = ? AND b.ref = ? AND b.service <> ? LIMIT 1",
                    params![project, env, k, r#ref, service],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((other, kept, sealed)) = row {
                let vars = self.sealer.open(&format!("branch:{other}:{env}:{k}:{}", r#ref), &sealed)?;
                let mine = self.sealer.seal(&format!("branch:{service}:{env}:{k}:{}", r#ref), &vars);
                c.execute("INSERT INTO env_branches (service, env, kind, ref, kept, vars) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service, env, kind, ref) DO NOTHING", params![service, env, k, r#ref, kept, mine])?;
                c.execute("DELETE FROM env_left_out WHERE service = ? AND env = ? AND kind = ? AND ref = ?", params![service, env, k, r#ref])?;
                return Ok(BranchClaim::Have);
            }
            let held: Option<(String, i64)> = c.query_row("SELECT name, at FROM branch_claims WHERE project = ? AND env = ? AND kind = ? AND ref = ?", params![project, env, k, r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            match held {
                Some((_, at)) if at > now - BRANCH_CLAIM_STALE_MS => return Ok(BranchClaim::Waiting),
                Some((left, _)) => {
                    orphan_branch(c, k, r#ref, &serde_json::json!({ "name": left }).to_string(), now)?;
                    c.execute("DELETE FROM branch_claims WHERE project = ? AND env = ? AND kind = ? AND ref = ? AND name = ?", params![project, env, k, r#ref, left])?;
                }
                None => {}
            }
            Ok(match c.execute("INSERT INTO branch_claims (project, env, kind, ref, name, at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (project, env, kind, ref) DO NOTHING", params![project, env, k, r#ref, name, now])? {
                0 => BranchClaim::Waiting,
                _ => BranchClaim::Mine,
            })
        })
    }

    /// A claim from [`Self::claim_env_branch`] kept fresh while its branch is made.
    pub fn touch_branch_claim(&self, project: &str, env: &str, kind: LinkKind, r#ref: &str, name: &str, now: i64) -> Result<()> {
        self.execute("UPDATE branch_claims SET at = ? WHERE project = ? AND env = ? AND kind = ? AND ref = ? AND name = ?", params![now, project, env, kind.as_str(), r#ref, name])?;
        Ok(())
    }

    /// A claim let go with nothing made, and why `service`'s environment has no copy: the
    /// project's previews leave the resource out, or the branch failed (it deleted itself; `why`
    /// in roll previews' words, which never hold a credential).
    #[allow(clippy::too_many_arguments)]
    pub fn release_branch_claim(&self, service: &str, project: &str, env: &str, kind: LinkKind, r#ref: &str, name: &str, why: &str, failed: bool) -> Result<()> {
        let k = kind.as_str();
        // Bounded: an error can be long (a product's answer quoted).
        let why: String = why.chars().take(1000).collect();
        self.write(|c| {
            c.execute("DELETE FROM branch_claims WHERE project = ? AND env = ? AND kind = ? AND ref = ? AND name = ?", params![project, env, k, r#ref, name])?;
            c.execute("INSERT INTO env_left_out (service, env, kind, ref, why, failed) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service, env, kind, ref) DO UPDATE SET why = excluded.why, failed = excluded.failed", params![service, env, k, r#ref, why, failed])?;
            Ok::<_, Error>(())
        })
    }

    /// The branch made under a claim, kept sealed, in one write with the claim's end: false when
    /// another is the environment's. A claim taken over meanwhile (its maker looked stopped), or a
    /// branch recorded some other way, keeps theirs, and this one is an orphan (deleted by the
    /// minute's retry); so is one for an environment that no longer has data of its own (deleted,
    /// or turned to production's meanwhile), with nothing more to make (true).
    #[allow(clippy::too_many_arguments)]
    pub fn put_env_branch(&self, service: &str, project: &str, env: &str, kind: LinkKind, r#ref: &str, name: &str, m: &crate::integrations::Minted, now: i64) -> Result<bool> {
        let k = kind.as_str();
        let sealed = self.sealer.seal(&format!("branch:{service}:{env}:{k}:{}", r#ref), &to_json(&m.vars));
        self.write(|c| {
            let claimed = c.execute("DELETE FROM branch_claims WHERE project = ? AND env = ? AND kind = ? AND ref = ? AND name = ?", params![project, env, k, r#ref, name])? > 0;
            let taken = c
                .query_row("SELECT 1 FROM env_branches b JOIN services s ON s.id = b.service WHERE s.project = ? AND b.env = ? AND b.kind = ? AND b.ref = ? LIMIT 1", params![project, env, k, r#ref], |_| Ok(()))
                .optional()?
                .is_some();
            if !claimed || taken {
                orphan_branch(c, k, r#ref, &m.kept, now)?;
                return Ok(false);
            }
            if c.query_row("SELECT 1 FROM env_data WHERE service = ? AND env = ?", params![service, env], |_| Ok(())).optional()?.is_none() {
                orphan_branch(c, k, r#ref, &m.kept, now)?;
                return Ok(true);
            }
            c.execute("INSERT INTO env_branches (service, env, kind, ref, kept, vars) VALUES (?, ?, ?, ?, ?, ?)", params![service, env, k, r#ref, m.kept, sealed])?;
            c.execute("DELETE FROM env_left_out WHERE service = ? AND env = ? AND kind = ? AND ref = ?", params![service, env, k, r#ref])?;
            Ok::<_, Error>(true)
        })
    }

    /// Claims whose maker stopped (not kept fresh since `now - BRANCH_CLAIM_STALE_MS`) let go,
    /// each in its own write, the branch of its name an orphan: what a crash between a branch
    /// made and recorded leaves.
    pub fn sweep_branch_claims(&self, now: i64) -> Result<usize> {
        let stale: Vec<(String, String, String, String, String)> = self.db.query("SELECT project, env, kind, ref, name FROM branch_claims WHERE at <= ?", [now - BRANCH_CLAIM_STALE_MS], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        let mut swept = 0;
        for (p, e, k, r, name) in stale {
            swept += self.write(|c| {
                // Kept fresh since it was read: still its maker's.
                if c.execute("DELETE FROM branch_claims WHERE project = ? AND env = ? AND kind = ? AND ref = ? AND name = ? AND at <= ?", params![p, e, k, r, name, now - BRANCH_CLAIM_STALE_MS])? == 0 {
                    return Ok::<_, Error>(0);
                }
                orphan_branch(c, &k, &r, &serde_json::json!({ "name": name }).to_string(), now)?;
                Ok(1)
            })?;
        }
        Ok(swept)
    }

    /// The environment's links it has no copy of, and why ([`NoCopy`]).
    pub fn env_left_out(&self, service: &str, env: &str) -> Result<Vec<NoCopy>> {
        let rows: Vec<(String, String, String, bool)> = self.db.query("SELECT kind, ref, why, failed FROM env_left_out WHERE service = ? AND env = ? ORDER BY kind, ref", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.into_iter().map(|(k, r, why, failed)| Ok(NoCopy { kind: LinkKind::parse(&k)?, r#ref: r, why, failed })).collect()
    }

    /// The environment's branches taken off it (one link's, with `only`), in one write: each,
    /// and whether another environment still uses it (then it stays).
    pub fn take_env_branches(&self, service: &str, env: &str, only: Option<(LinkKind, &str)>) -> Result<Vec<(LinkKind, String, String, bool)>> {
        let only = only.map(|(k, r)| (k.as_str().to_string(), r.to_string()));
        let taken: Vec<(String, String, String, bool)> = self.write(|c| {
            let rows: Vec<(String, String, String)> = c.query("SELECT kind, ref, kept FROM env_branches WHERE service = ? AND env = ?", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut out = Vec::new();
            for (k, r, kept) in rows.into_iter().filter(|(k, r, _)| only.as_ref().is_none_or(|(ok, or)| ok == k && or == r)) {
                c.execute("DELETE FROM env_branches WHERE service = ? AND env = ? AND kind = ? AND ref = ?", params![service, env, k, r])?;
                let used = c.query_row("SELECT 1 FROM env_branches WHERE kind = ? AND ref = ? AND kept = ?", params![k, r, kept], |_| Ok(())).optional()?.is_some();
                out.push((k, r, kept, used));
            }
            match &only {
                Some((k, r)) => c.execute("DELETE FROM env_left_out WHERE service = ? AND env = ? AND kind = ? AND ref = ?", params![service, env, k, r])?,
                None => c.execute("DELETE FROM env_left_out WHERE service = ? AND env = ?", params![service, env])?,
            };
            Ok::<_, Error>(out)
        })?;
        taken.into_iter().map(|(k, r, kept, used)| Ok((LinkKind::parse(&k)?, r, kept, used))).collect()
    }

    /// A build's edge settings from its tree (none: what an earlier build of it said goes).
    pub fn set_deploy_edge(&self, deployment: &str, file: Option<&crate::model::EdgeFile>) -> Result<()> {
        match file {
            Some(f) => self.execute("INSERT INTO deploy_edge (deployment, file) VALUES (?, ?) ON CONFLICT (deployment) DO UPDATE SET file = excluded.file", params![deployment, to_json(f)])?,
            None => self.execute("DELETE FROM deploy_edge WHERE deployment = ?", [deployment])?,
        };
        Ok(())
    }

    /// The edge settings of what's live in an environment, if its tree had any.
    pub fn active_edge(&self, service: &str, env: &str) -> Result<Option<crate::model::EdgeFile>> {
        let f: Option<String> = self.db.query_row("SELECT d.file FROM deploy_edge d JOIN environments e ON e.active = d.deployment WHERE e.service = ? AND e.name = ?", [service, env], |r| r.get(0)).optional()?;
        Ok(f.and_then(|f| serde_json::from_str(&f).ok()))
    }

    pub fn set_deploy_person(&self, deployment: &str, person: &str, protected_at_deploy: Option<bool>) -> Result<()> {
        self.execute(
            "INSERT INTO deploy_people (deployment, person, protected_at_deploy) VALUES (?, ?, ?) ON CONFLICT (deployment) DO UPDATE SET person = excluded.person, protected_at_deploy = excluded.protected_at_deploy",
            params![deployment, person, protected_at_deploy],
        )?;
        Ok(())
    }

    /// Who deployed `deployment` as a person, and whether its environment was protected then.
    pub fn deploy_maker(&self, deployment: &str) -> Result<Option<(String, Option<bool>)>> {
        Ok(self.db.query_row("SELECT person, protected_at_deploy FROM deploy_people WHERE deployment = ?", [deployment], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn deploy_person(&self, deployment: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT person FROM deploy_people WHERE deployment = ?", [deployment], |r| r.get(0)).optional()?)
    }

    /// The GitHub user (numeric id) whose push roll's GitHub App delivered for `deployment`.
    /// The key mails' one-click unsubscribe links are signed with ([`Sealer`]).
    pub(crate) fn unsubscribe_key(&self) -> &[u8] {
        self.sealer.unsubscribe_key()
    }

    pub(crate) fn any_unsubscribe_key(&self, check: impl FnMut(&[u8]) -> bool) -> bool {
        self.sealer.any_unsubscribe_key(check)
    }

    /// What `person` asked of `project`'s email (`None`: everything its targets send them).
    pub fn notify_pref(&self, project: &str, person: &str) -> Result<Option<MyNotifications>> {
        let row: Option<(String, i64)> = self.db.query_row("SELECT pref, updated_at FROM notify_prefs WHERE project = ? AND person = ?", [project, person], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        Ok(row.and_then(|(p, at)| serde_json::from_str::<MyNotifications>(&p).ok().map(|p| MyNotifications { updated_at: Some(at), ..p })))
    }

    /// Everyone's in `project` who asked for less: person → what they asked.
    pub fn notify_prefs(&self, project: &str) -> Result<HashMap<String, MyNotifications>> {
        let rows: Vec<(String, String)> = self.db.query("SELECT person, pref FROM notify_prefs WHERE project = ?", [project], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.into_iter().filter_map(|(person, p)| serde_json::from_str(&p).ok().map(|p| (person, p))).collect())
    }

    /// `person`'s ask of `project`'s email; everything again (the row gone) when it asks for no less.
    pub fn set_notify_pref(&self, project: &str, person: &str, pref: &MyNotifications) -> Result<()> {
        if !pref.narrows() {
            self.execute("DELETE FROM notify_prefs WHERE project = ? AND person = ?", [project, person])?;
            return Ok(());
        }
        let json = serde_json::to_string(&MyNotifications { updated_at: None, ..pref.clone() }).expect("JSON");
        self.execute(
            "INSERT INTO notify_prefs (project, person, pref, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT (project, person) DO UPDATE SET pref = excluded.pref, updated_at = excluded.updated_at",
            params![project, person, json, code_sql::now_ms()],
        )?;
        Ok(())
    }

    /// Takes up to `want` of `project`'s email recipients for `hour` (unix ms / 3,600,000), of
    /// `per_hour`: how many it may mail now. Hours before the last are forgotten.
    pub fn take_mail(&self, project: &str, hour: i64, want: usize, per_hour: usize) -> Result<usize> {
        self.write(|c| {
            c.execute("DELETE FROM notify_mail WHERE hour < ?", params![hour - 1])?;
            let sent: i64 = c.query_row("SELECT sent FROM notify_mail WHERE project = ? AND hour = ?", params![project, hour], |r| r.get(0)).optional()?.unwrap_or(0);
            let take = (per_hour as i64 - sent).clamp(0, want as i64);
            if take > 0 {
                c.execute(
                    "INSERT INTO notify_mail (project, hour, sent) VALUES (?, ?, ?) ON CONFLICT (project, hour) DO UPDATE SET sent = notify_mail.sent + excluded.sent",
                    params![project, hour, take],
                )?;
            }
            Ok(take as usize)
        })
    }

    pub fn set_deploy_pusher(&self, deployment: &str, github_id: u64) -> Result<()> {
        self.execute("INSERT INTO deploy_pushers (deployment, github_id) VALUES (?, ?) ON CONFLICT (deployment) DO NOTHING", params![deployment, github_id as i64])?;
        Ok(())
    }

    pub fn deploy_pusher(&self, deployment: &str) -> Result<Option<u64>> {
        Ok(self.db.query_row("SELECT github_id FROM deploy_pushers WHERE deployment = ?", [deployment], |r| r.get::<_, i64>(0)).optional()?.map(|i| i as u64))
    }

    pub fn approvals_of(&self, deployment: &str) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT approver FROM deploy_approvals WHERE deployment = ? ORDER BY at, approver", [deployment], |r| r.get(0))?)
    }

    /// Its Strict-Transport-Security: None the default, Some(None) off, Some(Some(h)) its own.
    pub fn set_hsts(&self, service: &str, env: &str, hsts: Option<Option<&crate::model::Hsts>>) -> Result<()> {
        let v = hsts.map(|h| match h {
            Some(h) => serde_json::to_string(h).expect("hsts serializes"),
            None => "false".to_string(),
        });
        self.execute("UPDATE environments SET hsts = ? WHERE service = ? AND name = ?", params![v, service, env])?;
        Ok(())
    }

    pub fn set_keep_days(&self, service: &str, env: &str, days: Option<u32>) -> Result<()> {
        self.execute("UPDATE environments SET keep_days = ? WHERE service = ? AND name = ?", params![days.map(|d| d as i64), service, env])?;
        Ok(())
    }

    pub fn set_log_retention(&self, service: &str, env: &str, days: Option<u32>) -> Result<()> {
        self.execute("UPDATE environments SET log_retention_days = ? WHERE service = ? AND name = ?", params![days.map(|d| d as i64), service, env])?;
        Ok(())
    }

    pub fn set_report(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET report = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    pub fn set_csp_reports(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET csp_reports = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    /// CSP reports counted into their groups (the oldest groups going past
    /// [`crate::csp::MAX_GROUPS`]); a directive the environment never had is its `alert.csp`, in
    /// the same transaction. The new directives' first reports come back.
    pub fn add_csp_reports(&self, service: &str, env: &str, counts: &[(crate::csp::Key, i64)]) -> Result<Vec<crate::csp::Key>> {
        let now = self.now()?;
        Ok(self.write(|c| {
            let mut new = Vec::new();
            for (k, n) in counts {
                let pk = params![service, env, k.directive, k.blocked, k.path, k.disposition];
                let have: Option<i64> = c.query_row("SELECT count FROM csp_reports WHERE service = ? AND env = ? AND directive = ? AND blocked = ? AND path = ? AND disposition = ?", pk, |r| r.get(0)).optional()?;
                match have {
                    Some(_) => {
                        c.execute("UPDATE csp_reports SET count = count + ?, last_seen = ? WHERE service = ? AND env = ? AND directive = ? AND blocked = ? AND path = ? AND disposition = ?", params![n, now, service, env, k.directive, k.blocked, k.path, k.disposition])?;
                    }
                    None => {
                        let groups: i64 = c.query_row("SELECT COUNT(*) FROM csp_reports WHERE service = ? AND env = ?", params![service, env], |r| r.get(0))?;
                        if groups >= crate::csp::MAX_GROUPS {
                            let old: Option<(String, String, String, String)> = c
                                .query_row("SELECT directive, blocked, path, disposition FROM csp_reports WHERE service = ? AND env = ? ORDER BY last_seen, count LIMIT 1", params![service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                                .optional()?;
                            if let Some((d, b, p, s)) = old {
                                c.execute("DELETE FROM csp_reports WHERE service = ? AND env = ? AND directive = ? AND blocked = ? AND path = ? AND disposition = ?", params![service, env, d, b, p, s])?;
                            }
                        }
                        c.execute("INSERT INTO csp_reports (service, env, directive, blocked, path, disposition, count, first_seen, last_seen) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", params![service, env, k.directive, k.blocked, k.path, k.disposition, n, now, now])?;
                    }
                }
                if c.execute("INSERT INTO csp_directives (service, env, directive, first_seen) VALUES (?, ?, ?, ?) ON CONFLICT (service, env, directive) DO NOTHING", params![service, env, k.directive, now])? == 1 {
                    insert_event(c, now, "alert.csp", service, env, None, &serde_json::json!({ "directive": k.directive, "blocked": k.blocked, "path": k.path }))?;
                    new.push(k.clone());
                }
            }
            Ok::<_, code_sql::Error>(new)
        })?)
    }

    /// An environment's CSP report groups last seen since `since` (unix ms), the most frequent
    /// first: each with its count, first and last seen.
    pub fn csp_reports(&self, service: &str, env: &str, since: i64) -> Result<Vec<(crate::csp::Key, i64, i64, i64)>> {
        Ok(self.db.query(
            "SELECT directive, blocked, path, disposition, count, first_seen, last_seen FROM csp_reports WHERE service = ? AND env = ? AND last_seen >= ? ORDER BY count DESC, last_seen DESC LIMIT 500",
            params![service, env, since],
            |r| {
                let disposition = if r.get::<_, String>(3)? == "report" { "report" } else { "enforce" };
                Ok((crate::csp::Key { directive: r.get(0)?, blocked: r.get(1)?, path: r.get(2)?, disposition }, r.get(4)?, r.get(5)?, r.get(6)?))
            },
        )?)
    }

    /// An environment's CSP report groups last seen before `before` (its log retention) deleted.
    pub fn expire_csp_reports(&self, service: &str, env: &str, before: i64) -> Result<()> {
        self.execute("DELETE FROM csp_reports WHERE service = ? AND env = ? AND last_seen < ?", params![service, env, before])?;
        Ok(())
    }

    pub fn set_vitals(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET vitals = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    pub fn set_feedback(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET feedback = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    pub fn set_tag_seen(&self, service: &str, env: &str, digest: &str) -> Result<()> {
        self.execute("UPDATE environments SET tag_seen = ? WHERE service = ? AND name = ?", params![digest, service, env])?;
        Ok(())
    }

    /// The environment whose deploy hook's token hashes to `hash`.
    pub fn environment_by_hook(&self, hash: &str) -> Result<Option<EnvRow>> {
        Ok(self.db.query_row(&format!("SELECT {ENV_COLS} FROM environments WHERE hook_hash = ? AND {NOT_DELETED}"), [hash], env_row).optional()?)
    }

    pub fn set_hook(&self, service: &str, env: &str, hash: Option<&str>) -> Result<()> {
        self.execute("UPDATE environments SET hook_hash = ? WHERE service = ? AND name = ?", params![hash, service, env])?;
        Ok(())
    }

    pub fn set_env_run(&self, service: &str, env: &str, run: &serde_json::Map<String, serde_json::Value>) -> Result<()> {
        let json = serde_json::to_string(run).expect("JSON");
        self.execute("UPDATE environments SET run = ? WHERE service = ? AND name = ?", params![json, service, env])?;
        Ok(())
    }

    pub fn set_wait_for_ci(&self, service: &str, env: &str, on: bool) -> Result<()> {
        self.execute("UPDATE environments SET wait_for_ci = ? WHERE service = ? AND name = ?", params![on as i64, service, env])?;
        Ok(())
    }

    /// A push waiting for its checks in an environment: a newer one takes its place (it would
    /// supersede the older deploy anyway).
    pub fn wait_for_ci(&self, w: &CiWait) -> Result<()> {
        let now = self.now()?;
        self.write(|c| {
            c.execute("DELETE FROM ci_waits WHERE service = ? AND env = ?", params![w.service, w.env])?;
            c.wake("roll_apps_ci_waits");
            c.execute(
                "INSERT INTO ci_waits (service, env, landing, sha, message, author, since, pusher) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![w.service, w.env, w.landing, w.sha, w.message, w.author, now, w.pusher.map(|p| p as i64)],
            )?;
            Ok(())
        })
    }

    pub(crate) fn ci_worker(&self) -> code_sql::Worker {
        self.db.worker("roll_apps_ci_waits")
    }

    pub fn ci_waits(&self) -> Result<Vec<(CiWait, i64)>> {
        Ok(self.db.query("SELECT service, env, landing, sha, message, author, since, pusher FROM ci_waits ORDER BY since", (), |r| {
            let pusher = r.get::<_, Option<i64>>(7)?.map(|p| p as u64);
            Ok((CiWait { service: r.get(0)?, env: r.get(1)?, landing: r.get(2)?, sha: r.get(3)?, message: r.get(4)?, author: r.get(5)?, pusher }, r.get(6)?))
        })?)
    }

    /// A push whose checks passed and whose deploy couldn't be queued
    /// ([`crate::Apps::settle_ci_waits`]), given up: a failed deployment that says why, where
    /// whoever waits for it looks. Its id; None when a newer push took its place.
    pub fn give_up_ci_wait(&self, w: &CiWait, d: NewDeployment, error: &str) -> Result<Option<String>> {
        let (id, now) = (new_id("dep"), self.now()?);
        self.write(|c| {
            if c.execute("DELETE FROM ci_waits WHERE service = ? AND env = ? AND landing = ? AND sha = ?", params![w.service, w.env, w.landing, w.sha])? == 0 {
                return Ok(None);
            }
            self.insert_deployment(c, &id, now, &w.service, &w.env, &d, "", None, false)?;
            c.execute("UPDATE deployments SET error = ?, finished_at = ? WHERE id = ?", params![error, now, id])?;
            insert_event(c, now, "deploy.failed", &w.service, &w.env, Some(&id), &serde_json::json!({ "revision": d.revision, "error": error }))?;
            Ok(Some(id.clone()))
        })
    }

    /// Done waiting (deployed, failed or given up), unless a newer push took its place.
    pub fn end_ci_wait(&self, service: &str, env: &str, landing: i64) -> Result<()> {
        self.execute("DELETE FROM ci_waits WHERE service = ? AND env = ? AND landing = ?", params![service, env, landing])?;
        Ok(())
    }

    // ── form submissions ──

    /// A form's submission, sealed and bound to its row; the oldest past [`crate::forms::KEEP`]
    /// go in the same write. Its id.
    pub fn add_form_submission(&self, service: &str, env: &str, form: &str, fields: &[(String, String)]) -> Result<String> {
        let id = new_id("fsb");
        let now = self.now()?;
        let sealed = self.sealer.seal(&format!("form:{service}/{env}/{form}/{id}"), &serde_json::to_string(fields).expect("fields serialize"));
        self.write(|c| {
            c.execute("INSERT INTO form_submissions (id, service, env, form, created_at, fields_sealed) VALUES (?, ?, ?, ?, ?, ?)", params![id, service, env, form, now, sealed])?;
            c.execute(
                "DELETE FROM form_submissions WHERE service = ? AND env = ? AND form = ? AND id NOT IN \
                 (SELECT id FROM form_submissions WHERE service = ? AND env = ? AND form = ? ORDER BY created_at DESC, id DESC LIMIT ?)",
                params![service, env, form, service, env, form, crate::forms::KEEP as i64],
            )?;
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(id)
    }

    /// An environment's forms with submissions: name, how many, the newest's time.
    pub fn form_counts(&self, service: &str, env: &str) -> Result<Vec<(String, i64, i64)>> {
        Ok(self.db.query("SELECT form, COUNT(*), MAX(created_at) FROM form_submissions WHERE service = ? AND env = ? GROUP BY form ORDER BY form", [service, env], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
    }

    /// A form's submissions, newest first, before `before` (ms) when given, opened. One whose
    /// seal won't open is left out.
    pub fn form_submissions(&self, service: &str, env: &str, form: &str, limit: usize, before: Option<String>) -> Result<Vec<crate::forms::Submission>> {
        // After `before` in (created_at, id) order: two in one millisecond are both listed.
        let (at, id) = match &before {
            Some(id) => {
                let at: Option<i64> = self.db.query_row("SELECT created_at FROM form_submissions WHERE service = ? AND env = ? AND form = ? AND id = ?", [service, env, form, id.as_str()], |r| r.get(0)).optional()?;
                (at.ok_or_else(|| Error::NotFound(format!("no submission {id}")))?, id.clone())
            }
            None => (i64::MAX, String::new()),
        };
        let rows: Vec<(String, i64, String)> = self.db.query(
            "SELECT id, created_at, fields_sealed FROM form_submissions WHERE service = ? AND env = ? AND form = ? AND (created_at < ? OR (created_at = ? AND id < ?)) ORDER BY created_at DESC, id DESC LIMIT ?",
            params![service, env, form, at, at, id, limit as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, at, sealed)| {
                let fields = self.sealer.open(&format!("form:{service}/{env}/{form}/{id}"), &sealed).ok().and_then(|j| serde_json::from_str(&j).ok())?;
                Some((id, at, fields))
            })
            .collect())
    }

    pub fn delete_form_submission(&self, service: &str, env: &str, form: &str, id: &str) -> Result<bool> {
        Ok(self.execute("DELETE FROM form_submissions WHERE service = ? AND env = ? AND form = ? AND id = ?", [service, env, form, id])? > 0)
    }

    // ── log drains ──

    /// A key just made for a drain (`kept`: what revokes it): revoked in [`DRAIN_KEY_HELD_MS`], unless
    /// the write that gives it to its drain was done by then. So none stays that no drain has, whatever
    /// becomes of that write, its answer or the node.
    pub fn hold_drain_key(&self, kind: &str, r#ref: &str, kept: &str) -> Result<()> {
        let due = self.now()? + DRAIN_KEY_HELD_MS;
        Ok(self.write(|c| retire_drain_key(c, kind, r#ref, kept, due))?)
    }

    /// A held key that no drain gets, revoked from now. One that its drain has after all isn't held
    /// any more, and stays.
    pub fn free_drain_key(&self, kind: &str, r#ref: &str, kept: &str) -> Result<()> {
        self.execute("UPDATE retired_drain_keys SET due = 0 WHERE kind = ? AND ref = ? AND kept = ?", [kind, r#ref, kept])?;
        Ok(())
    }

    /// A drain, and (a bucket drain's) the minted key to revoke when it goes ([held](Store::hold_drain_key)
    /// until this), in one write.
    /// `metrics`: a search drain's metrics data stream, its minutes going there from now.
    #[allow(clippy::too_many_arguments)]
    pub fn add_drain_linked(&self, id: &str, project: &str, host: &str, url: &str, secret: &str, format: &str, d: &DrainSettings, link: Option<(&str, &str, &str)>, streams: Option<(&str, Option<&str>)>) -> Result<LogDrain> {
        let (logs, metrics) = (streams.map(|(l, _)| l), streams.and_then(|(_, m)| m));
        let now = self.now()?;
        let (u, s) = (self.sealer.seal(&format!("drain:{id}:url"), url), self.sealer.seal(&format!("drain:{id}:secret"), secret));
        let h = self.seal_drain_headers(id, &d.headers);
        let names = to_json(&d.headers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
        self.write(|c| {
            c.execute(
                "INSERT INTO log_drains (id, project, host, url_sealed, secret_sealed, created_at, sources, environments, services, previews, headers_sealed, header_names, format, metrics_stream, metrics, logs_stream) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, host, u, s, now, to_json(&d.sources), to_json(&d.environments), to_json(&d.services), d.previews, h, names, format, metrics, metrics.is_some(), logs],
            )?;
            if let Some((kind, r, kept)) = link {
                c.execute("INSERT INTO drain_links (drain, kind, ref, kept) VALUES (?, ?, ?, ?)", params![id, kind, r, kept])?;
                take_drain_key(c, kind, r, kept)?;
            }
            Ok::<(), Error>(())
        })?;
        Ok(self.drains(project)?.into_iter().find(|x| x.id == id).expect("just made"))
    }

    fn seal_drain_headers(&self, id: &str, headers: &[(String, String)]) -> Option<String> {
        (!headers.is_empty()).then(|| self.sealer.seal(&format!("drain:{id}:headers"), &serde_json::to_string(headers).expect("JSON")))
    }

    /// Its sources, filters and (when given) headers: the URL and secret stay.
    pub fn update_drain(&self, project: &str, id: &str, d: &DrainSettings, headers: bool) -> Result<LogDrain> {
        let n = if headers {
            let h = self.seal_drain_headers(id, &d.headers);
            let names = to_json(&d.headers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
            self.execute(
                "UPDATE log_drains SET sources = ?, environments = ?, services = ?, previews = ?, headers_sealed = ?, header_names = ? WHERE id = ? AND project = ?",
                params![to_json(&d.sources), to_json(&d.environments), to_json(&d.services), d.previews, h, names, id, project],
            )?
        } else {
            self.execute(
                "UPDATE log_drains SET sources = ?, environments = ?, services = ?, previews = ? WHERE id = ? AND project = ?",
                params![to_json(&d.sources), to_json(&d.environments), to_json(&d.services), d.previews, id, project],
            )?
        };
        if n == 0 {
            return Err(Error::NotFound(format!("no log drain {id}")));
        }
        Ok(self.drains(project)?.into_iter().find(|x| x.id == id).expect("updated"))
    }

    /// A project's drains, nothing opened (their URLs, secrets and headers stay sealed).
    pub fn drains(&self, project: &str) -> Result<Vec<LogDrain>> {
        type Row = (String, String, String, i64, Option<String>, Option<String>, Option<String>, bool, Option<String>, Option<String>, Option<String>, bool, Option<String>, Option<String>);
        let rows: Vec<Row> = self.db.query(
            "SELECT d.id, d.project, d.host, d.created_at, d.sources, d.environments, d.services, d.previews, d.header_names, d.format, d.metrics_stream, d.metrics, l.ref, d.logs_stream FROM log_drains d LEFT JOIN drain_links l ON l.drain = d.id AND l.kind = 'search' WHERE d.project = ? ORDER BY d.created_at",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get::<_, i64>(7)? != 0, r.get(8)?, r.get(9)?, r.get(10)?, r.get::<_, i64>(11)? != 0, r.get(12)?, r.get(13)?)),
        )?;
        Ok(rows
            .into_iter()
            .map(|(id, project, host, created_at, sources, environments, services, previews, names, format, metrics_stream, metrics, cluster, stream)| drain_with(drain_of(id, project, host, created_at, sources, environments, services, previews, names), format, metrics, metrics_stream, cluster, stream))
            .collect())
    }

    /// Whether a search drain's minutes go to its metrics data stream (it has one already).
    pub fn set_drain_metrics(&self, project: &str, id: &str, on: bool) -> Result<()> {
        match self.execute("UPDATE log_drains SET metrics = ? WHERE id = ? AND project = ? AND metrics_stream IS NOT NULL", params![on, id, project])? {
            0 => Err(Error::NotFound(format!("no log drain {id} with a metrics data stream"))),
            _ => Ok(()),
        }
    }

    /// A search drain that had no metrics data stream gets one: its headers are its new key's
    /// (minted for both streams, [held](Store::hold_drain_key) until this), and what revokes that key
    /// replaces the old one's, which is ended after `grace_ms`, in one write.
    pub fn rekey_drain_for_metrics(&self, project: &str, id: &str, stream: &str, headers: &[(String, String)], kept: &str, grace_ms: i64) -> Result<()> {
        let h = self.seal_drain_headers(id, headers);
        let names = to_json(&headers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>());
        let due = self.now()? + grace_ms;
        self.write(|c| {
            if c.execute("UPDATE log_drains SET metrics_stream = ?, metrics = 1, headers_sealed = ?, header_names = ? WHERE id = ? AND project = ? AND metrics_stream IS NULL", params![stream, h, names, id, project])? == 0 {
                return Err(Error::Conflict(format!("log drain {id} changed meanwhile")));
            }
            let (kind, r, old): (String, String, String) = c.query_row("SELECT kind, ref, kept FROM drain_links WHERE drain = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            c.execute("UPDATE drain_links SET kept = ? WHERE drain = ?", params![kept, id])?;
            take_drain_key(c, &kind, &r, kept)?;
            Ok(retire_drain_key(c, &kind, &r, &old, due)?)
        })
    }

    /// The retired drain keys due at `now` that no pass has claimed (or whose claim lapsed after
    /// five minutes), each claimed for this one: (kind, ref, kept).
    pub fn claim_retired_drain_keys(&self, now: i64) -> Result<Vec<(String, String, String)>> {
        self.write(|c| {
            let rows: Vec<(String, String, String)> = c.query(
                "SELECT kind, ref, kept FROM retired_drain_keys WHERE due <= ? AND (claimed_at IS NULL OR claimed_at < ?) ORDER BY due LIMIT 100",
                params![now, now - 300_000],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            for (k, r, kept) in &rows {
                c.execute("UPDATE retired_drain_keys SET claimed_at = ? WHERE kind = ? AND ref = ? AND kept = ?", params![now, k, r, kept])?;
            }
            Ok(rows)
        })
    }

    /// A claimed retired drain key revoked (`ok`: the row goes), or failed at `now`: let go and
    /// tried again after a wait that doubles from ten seconds to an hour at most, never given up.
    pub fn finish_retired_drain_key(&self, kind: &str, r#ref: &str, kept: &str, ok: bool, now: i64) -> Result<()> {
        let key = params![kind, r#ref, kept];
        if ok {
            self.execute("DELETE FROM retired_drain_keys WHERE kind = ? AND ref = ? AND kept = ?", key)?;
            return Ok(());
        }
        self.write(|c| {
            let Some(tries) = c.query_row("SELECT tries FROM retired_drain_keys WHERE kind = ? AND ref = ? AND kept = ?", key, |r| r.get::<_, i64>(0)).optional()? else { return Ok(()) };
            let tries = tries + 1;
            let wait = (10_000i64 << (tries - 1).clamp(0, 20)).min(3_600_000);
            c.execute("UPDATE retired_drain_keys SET claimed_at = NULL, tries = ?, due = ? WHERE kind = ? AND ref = ? AND kept = ?", params![tries, now + wait, kind, r#ref, kept])?;
            Ok(())
        })
    }

    /// A drain's link: the bucket or cluster it was made into (`kind`, `ref`).
    pub fn drain_link(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT kind, ref FROM drain_links WHERE drain = ?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    /// The services of the projects with a search drain that takes the environments' minutes
    /// (only theirs [`crate::Apps::flush_meters`] hands the drainer).
    pub fn services_draining_minutes(&self) -> Result<HashSet<String>> {
        Ok(self
            .db
            .query("SELECT id FROM services WHERE deleted_at IS NULL AND project IN (SELECT project FROM log_drains WHERE metrics = 1 AND metrics_stream IS NOT NULL)", (), |r| r.get(0))?
            .into_iter()
            .collect())
    }

    /// Whether any drain asks for request lines and for build lines (the log tap's gate).
    /// Whether some drain takes requests, builds, traces, metrics.
    pub fn drain_sources_wanted(&self) -> Result<(bool, bool, bool, bool)> {
        let all: Vec<Option<String>> = self.db.query("SELECT sources FROM log_drains", (), |r| r.get(0))?;
        let has = |k: &str| all.iter().flatten().any(|j| serde_json::from_str::<Vec<String>>(j).is_ok_and(|v| v.iter().any(|s| s == k)));
        Ok((has("http"), has("build"), has("traces"), has("metrics")))
    }

    /// A project's drains with their URLs, secrets and headers opened, to send to.
    /// A project's drains with their URLs, secrets and headers opened, to send to. One that won't
    /// open (a key rotated badly) is left out, said in the node's log, not every drain failing.
    pub fn drain_secrets(&self, project: &str) -> Result<Vec<OpenedDrain>> {
        // A drain's URL, secret and headers, opened.
        type Opened = (String, String, Vec<(String, String)>);
        type Row = (String, String, String, i64, String, String, Option<String>, Option<String>, Option<String>, bool, Option<String>, Option<String>, Option<String>, Option<String>, bool);
        let rows: Vec<Row> = self.db.query(
            "SELECT id, project, host, created_at, url_sealed, secret_sealed, sources, environments, services, previews, headers_sealed, header_names, format, metrics_stream, metrics FROM log_drains WHERE project = ? ORDER BY created_at",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get::<_, i64>(9)? != 0, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?, r.get::<_, i64>(14)? != 0)),
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, project, host, created_at, u, s, sources, environments, services, previews, h, names, format, stream, metrics)| {
                let opened = (|| -> Result<Opened> {
                    let url = self.sealer.open(&format!("drain:{id}:url"), &u)?;
                    let secret = self.sealer.open(&format!("drain:{id}:secret"), &s)?;
                    let headers = match &h {
                        Some(h) => serde_json::from_str(&self.sealer.open(&format!("drain:{id}:headers"), h)?).unwrap_or_default(),
                        None => Vec::new(),
                    };
                    Ok((url, secret, headers))
                })();
                match opened {
                    Ok((url, secret, headers)) => {
                        let names = names.or_else(|| Some(to_json(&headers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>())));
                        let drain = drain_with(drain_of(id, project, host, created_at, sources, environments, services, previews, names), format, metrics, stream, None, None);
                        Some(OpenedDrain { drain, url, secret, headers })
                    }
                    Err(e) => {
                        tracing::warn!(drain = %id, error = %e, "apps: a log drain's sealed settings didn't open; it's skipped");
                        None
                    }
                }
            })
            .collect())
    }

    /// A drain gone, with (a bucket drain's) the minted key to revoke, in one write: the key is
    /// retired in it too, so a revocation that fails is tried again ([`Store::claim_retired_drain_keys`]).
    pub fn delete_drain(&self, project: &str, id: &str) -> Result<Option<(String, String, String)>> {
        self.write(|c| {
            if c.execute("DELETE FROM log_drains WHERE id = ? AND project = ?", [id, project])? == 0 {
                return Err(Error::NotFound(format!("no log drain {id}")));
            }
            let link: Option<(String, String, String)> = c.query_row("SELECT kind, ref, kept FROM drain_links WHERE drain = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            c.execute("DELETE FROM drain_links WHERE drain = ?", [id])?;
            if let Some((kind, r, kept)) = &link {
                retire_drain_key(c, kind, r, kept, 0)?;
            }
            Ok(link)
        })
    }

    // ── spend limits ──

    pub fn spend_limits(&self, project: &str) -> Result<Option<crate::spend::Limits>> {
        Ok(self.db.query_row("SELECT alert_usd, hard_usd, alerted, capped FROM spend_limits WHERE project = ?", [project], spend_row).optional()?)
    }

    pub fn all_spend_limits(&self) -> Result<Vec<(String, crate::spend::Limits)>> {
        Ok(self.db.query("SELECT project, alert_usd, hard_usd, alerted, capped FROM spend_limits WHERE alert_usd IS NOT NULL OR hard_usd IS NOT NULL", (), |r| {
            Ok((r.get(0)?, crate::spend::Limits { alert_usd: r.get(1)?, hard_usd: r.get(2)?, alerted: r.get(3)?, capped: r.get(4)? }))
        })?)
    }

    /// New limits; this month's alert and cap are decided again against them.
    pub fn set_spend_limits(&self, project: &str, alert: Option<f64>, hard: Option<f64>) -> Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM spend_limits WHERE project = ?", [project])?;
            c.execute("INSERT INTO spend_limits (project, alert_usd, hard_usd, alerted, capped) VALUES (?, ?, ?, NULL, NULL)", params![project, alert, hard])?;
            Ok(())
        })
    }

    /// A project crossed a limit this month: marked (`alerted` or `capped`) with its event, once
    /// (false when it already was).
    pub fn spend_crossed(&self, project: &str, kind: &str, month: i64, data: &serde_json::Value) -> Result<bool> {
        let col = if kind == "spend.limit" { "capped" } else { "alerted" };
        let now = self.now()?;
        self.write(|c| {
            let n = c.execute(&format!("UPDATE spend_limits SET {col} = ? WHERE project = ? AND ({col} IS NULL OR {col} <> ?)"), params![month, project, month])?;
            if n == 0 {
                return Ok(false);
            }
            insert_event(c, now, kind, "", "", None, data)?;
            Ok(true)
        })
    }

    /// The first hour a project used anything (its services', or deleted ones'), if it has.
    pub fn project_first_hour(&self, project: &str) -> Result<Option<i64>> {
        let live: Option<i64> = self.db.query_row("SELECT MIN(u.hour) FROM usage u JOIN services s ON s.id = u.service WHERE s.project = ?", [project], |r| r.get(0))?;
        let gone: Option<i64> = self.db.query_row("SELECT MIN(hour) FROM project_usage WHERE project = ?", [project], |r| r.get(0))?;
        Ok(live.into_iter().chain(gone).min())
    }

    /// A spend spike in `hour` recorded once: the event and the hour marked in one write; false
    /// when that hour (or a later one) already was.
    pub fn spend_spiked(&self, project: &str, hour: i64, data: &serde_json::Value) -> Result<bool> {
        let key = format!("spend-spike:{project}");
        let now = self.now()?;
        self.write(|c| {
            let last: Option<i64> = c.query_row("SELECT value FROM state WHERE key = ?", [&key], |r| r.get::<_, String>(0)).optional()?.and_then(|v| v.parse().ok());
            if last.is_some_and(|l| l >= hour) {
                return Ok(false);
            }
            c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, hour.to_string()])?;
            insert_event(c, now, "spend.spike", "", "", None, data)?;
            Ok(true)
        })
    }

    /// Whether a project is capped in `month`.
    pub fn project_capped(&self, project: &str, month: i64) -> Result<bool> {
        Ok(self.db.query_row("SELECT 1 FROM spend_limits WHERE project = ? AND capped = ?", params![project, month], |_| Ok(())).optional()?.is_some())
    }

    /// The services of every project capped in `month`.
    pub fn capped_services(&self, month: i64) -> Result<Vec<String>> {
        Ok(self.db.query("SELECT s.id FROM services s JOIN spend_limits l ON l.project = s.project WHERE l.capped = ?", [month], |r| r.get(0))?)
    }

    /// A project's use since `since_hour`: its services', and what deleted ones used.
    /// A project's use from `from_hour` until `to_hour` (not included), by service and environment
    /// (the service's name, and whether the environment is a preview), and what deleted services
    /// used ([`Store::project_usage`]'s second half).
    pub fn project_usage_rows(&self, project: &str, from_hour: i64, to_hour: i64) -> Result<(Vec<ServiceUsage>, UsageAdd)> {
        let rows = self.db.query(
            // An environment that's gone (a closed preview, nearly always) counts with the previews.
            "SELECT u.service, s.name, u.env, COALESCE(e.ephemeral, 1), SUM(u.cpu_seconds), SUM(u.gb_seconds), SUM(u.requests), SUM(u.egress_bytes), SUM(u.build_seconds), SUM(u.stored_gb_hours) \
             FROM usage u JOIN services s ON s.id = u.service LEFT JOIN environments e ON e.service = u.service AND e.name = u.env \
             WHERE s.project = ? AND u.hour >= ? AND u.hour < ? GROUP BY u.service, s.name, u.env, COALESCE(e.ephemeral, 1) ORDER BY s.name, u.env",
            params![project, from_hour, to_hour],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0, UsageAdd { cpu_seconds: r.get(4)?, gb_seconds: r.get(5)?, requests: r.get(6)?, egress_bytes: r.get(7)?, build_seconds: r.get(8)?, stored_gb_hours: r.get(9)? })),
        )?;
        let gone = self.db.query_row(
            "SELECT COALESCE(SUM(cpu_seconds), 0), COALESCE(SUM(gb_seconds), 0), COALESCE(SUM(requests), 0), COALESCE(SUM(egress_bytes), 0), COALESCE(SUM(build_seconds), 0), COALESCE(SUM(stored_gb_hours), 0) \
             FROM project_usage WHERE project = ? AND hour >= ? AND hour < ?",
            params![project, from_hour, to_hour],
            |r| Ok(UsageAdd { cpu_seconds: r.get(0)?, gb_seconds: r.get(1)?, requests: r.get(2)?, egress_bytes: r.get(3)?, build_seconds: r.get(4)?, stored_gb_hours: r.get(5)? }),
        )?;
        Ok((rows, gone))
    }

    /// Every project that has services or used anything since `since_hour`, and what it used.
    pub fn usage_by_project(&self, since_hour: i64) -> Result<Vec<(String, UsageAdd)>> {
        let mut all: std::collections::BTreeMap<String, UsageAdd> = self.services_by_project()?.into_iter().map(|(_, p)| (p, UsageAdd::default())).collect();
        for sql in [
            "SELECT s.project, SUM(u.cpu_seconds), SUM(u.gb_seconds), SUM(u.requests), SUM(u.egress_bytes), SUM(u.build_seconds), SUM(u.stored_gb_hours) FROM usage u JOIN services s ON s.id = u.service WHERE u.hour >= ? GROUP BY s.project",
            "SELECT project, SUM(cpu_seconds), SUM(gb_seconds), SUM(requests), SUM(egress_bytes), SUM(build_seconds), SUM(stored_gb_hours) FROM project_usage WHERE hour >= ? GROUP BY project",
        ] {
            let rows = self.db.query(sql, [since_hour], |r| Ok((r.get::<_, String>(0)?, UsageAdd { cpu_seconds: r.get(1)?, gb_seconds: r.get(2)?, requests: r.get(3)?, egress_bytes: r.get(4)?, build_seconds: r.get(5)?, stored_gb_hours: r.get(6)? })))?;
            for (project, u) in rows {
                let sum = all.entry(project).or_default();
                *sum = sum.plus(&u);
            }
        }
        Ok(all.into_iter().collect())
    }

    /// What every project used on each day (days since 1970) from `since_day`.
    pub fn usage_by_project_day(&self, since_day: i64) -> Result<Vec<(String, i64, UsageAdd)>> {
        let mut all: std::collections::BTreeMap<(String, i64), UsageAdd> = Default::default();
        for sql in [
            "SELECT s.project, u.hour / 24, SUM(u.cpu_seconds), SUM(u.gb_seconds), SUM(u.requests), SUM(u.egress_bytes), SUM(u.build_seconds), SUM(u.stored_gb_hours) FROM usage u JOIN services s ON s.id = u.service WHERE u.hour >= ? GROUP BY s.project, u.hour / 24",
            "SELECT project, hour / 24, SUM(cpu_seconds), SUM(gb_seconds), SUM(requests), SUM(egress_bytes), SUM(build_seconds), SUM(stored_gb_hours) FROM project_usage WHERE hour >= ? GROUP BY project, hour / 24",
        ] {
            let rows = self.db.query(sql, [since_day * 24], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, UsageAdd { cpu_seconds: r.get(2)?, gb_seconds: r.get(3)?, requests: r.get(4)?, egress_bytes: r.get(5)?, build_seconds: r.get(6)?, stored_gb_hours: r.get(7)? }))
            })?;
            for (project, day, u) in rows {
                let sum = all.entry((project, day)).or_default();
                *sum = sum.plus(&u);
            }
        }
        Ok(all.into_iter().map(|((p, d), u)| (p, d, u)).collect())
    }

    /// Every service's id and project.
    pub fn services_by_project(&self) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT id, project FROM services", (), |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    pub fn project_usage(&self, project: &str, since_hour: i64) -> Result<UsageAdd> {
        let row = |r: &code_sql::Row<'_>| Ok(UsageAdd { cpu_seconds: r.get(0)?, gb_seconds: r.get(1)?, requests: r.get(2)?, egress_bytes: r.get(3)?, build_seconds: r.get(4)?, stored_gb_hours: r.get(5)? });
        let live = self.db.query_row(
            "SELECT COALESCE(SUM(u.cpu_seconds), 0), COALESCE(SUM(u.gb_seconds), 0), COALESCE(SUM(u.requests), 0), COALESCE(SUM(u.egress_bytes), 0), COALESCE(SUM(u.build_seconds), 0), COALESCE(SUM(u.stored_gb_hours), 0) \
             FROM usage u JOIN services s ON s.id = u.service WHERE s.project = ? AND u.hour >= ?",
            params![project, since_hour],
            row,
        )?;
        let gone = self.db.query_row(
            "SELECT COALESCE(SUM(cpu_seconds), 0), COALESCE(SUM(gb_seconds), 0), COALESCE(SUM(requests), 0), COALESCE(SUM(egress_bytes), 0), COALESCE(SUM(build_seconds), 0), COALESCE(SUM(stored_gb_hours), 0) \
             FROM project_usage WHERE project = ? AND hour >= ?",
            params![project, since_hour],
            row,
        )?;
        Ok(UsageAdd {
            cpu_seconds: live.cpu_seconds + gone.cpu_seconds,
            gb_seconds: live.gb_seconds + gone.gb_seconds,
            requests: live.requests + gone.requests,
            egress_bytes: live.egress_bytes + gone.egress_bytes,
            build_seconds: live.build_seconds + gone.build_seconds,
            stored_gb_hours: live.stored_gb_hours + gone.stored_gb_hours,
        })
    }

    // ── state ──

    pub fn get_state(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get(0)).optional()?)
    }

    /// Set `key` only when it isn't set: whether this call set it (one wins, on any node).
    /// `key` set to `new` only while it's still `old`, in one statement: whether it was.
    pub fn swap_state(&self, key: &str, old: &str, new: &str) -> Result<bool> {
        Ok(self.write(|c| c.execute("UPDATE state SET value = ? WHERE key = ? AND value = ?", [new, key, old]))? == 1)
    }

    /// Whether a rotated key's values may be left to reseal ([`Sealer::rotating`]).
    pub fn sealer_rotating(&self) -> bool {
        self.sealer.rotating()
    }

    /// A value sealed for a state row (`aad` names what it's for), and opened again.
    pub(crate) fn seal_value(&self, aad: &str, value: &str) -> String {
        self.sealer.seal(aad, value)
    }

    pub(crate) fn open_value(&self, aad: &str, sealed: &str) -> Result<String> {
        self.sealer.open(aad, sealed)
    }

    pub fn claim_state(&self, key: &str, value: &str) -> Result<bool> {
        Ok(self.write(|c| c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING", [key, value]))? == 1)
    }

    /// `key`'s value changed by `f` in one write (read and written together: nothing changes it
    /// in between); `f` answering None changes nothing. The new value, if it changed. `f` may run
    /// more than once.
    pub fn update_state(&self, key: &str, mut f: impl FnMut(Option<&str>) -> Option<String>) -> Result<Option<String>> {
        self.write(|c| {
            let old = c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get::<_, String>(0)).optional()?;
            let Some(new) = f(old.as_deref()) else { return Ok(None) };
            c.execute("DELETE FROM state WHERE key = ?", [key])?;
            c.execute("INSERT INTO state (key, value) VALUES (?, ?)", [key, new.as_str()])?;
            Ok(Some(new))
        })
    }

    /// [`Store::update_state`], and the audit entry `said` makes of the new value, in the same
    /// write; nothing set, no entry.
    pub fn update_state_said(&self, key: &str, mut f: impl FnMut(Option<&str>) -> Option<String>, said: impl Fn(&str) -> Option<crate::audit::Audit>) -> Result<Option<(String, Option<crate::audit::Audit>)>> {
        let now = self.now()?;
        self.write(|c| {
            let old = c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get::<_, String>(0)).optional()?;
            let Some(new) = f(old.as_deref()) else { return Ok(None) };
            c.execute("DELETE FROM state WHERE key = ?", [key])?;
            c.execute("INSERT INTO state (key, value) VALUES (?, ?)", [key, new.as_str()])?;
            let entry = said(&new);
            if let Some(e) = &entry {
                e.insert(c, now)?;
            }
            Ok(Some((new, entry)))
        })
    }

    /// `key`'s value, if it has one.
    pub fn state(&self, key: &str) -> Result<Option<String>> {
        self.db.read(|c| Ok(c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get::<_, String>(0)).optional()?))
    }

    /// The SSH listener's host key (an Ed25519 seed): made once, the one write that wins on any
    /// node kept, so every node shows people the same key; sealed at rest.
    pub fn ssh_host_seed(&self) -> Result<zeroize::Zeroizing<[u8; 32]>> {
        const KEY: &str = "ssh_host_key";
        if self.state(KEY)?.is_none() {
            let mut seed = zeroize::Zeroizing::new([0u8; 32]);
            roll_crypto::random(&mut seed[..]);
            let hex_seed = zeroize::Zeroizing::new(hex::encode(&seed[..]));
            self.claim_state(KEY, &self.sealer.seal("ssh:host_key", &hex_seed))?;
        }
        let sealed = self.state(KEY)?.ok_or_else(|| Error::Internal("the SSH host key wasn't kept".into()))?;
        let hex_seed = zeroize::Zeroizing::new(self.sealer.open("ssh:host_key", &sealed)?);
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(hex_seed.as_bytes(), &mut seed[..]).map_err(|_| Error::Internal("the SSH host key doesn't read".into()))?;
        Ok(seed)
    }

    /// `key` removed: whether it was there (one caller gets true, on any node).
    pub fn take_state(&self, key: &str) -> Result<bool> {
        Ok(self.write(|c| c.execute("DELETE FROM state WHERE key = ?", [key]))? > 0)
    }

    /// `key` deleted only while its value is still `value` (a claim given back by its claimer).
    pub fn take_state_if(&self, key: &str, value: &str) -> Result<bool> {
        Ok(self.write(|c| c.execute("DELETE FROM state WHERE key = ? AND value = ?", [key, value]))? > 0)
    }

    /// `key`'s value, set to `value` first if it has none (two nodes asking at once read the same).
    pub fn state_or(&self, key: &str, value: &str) -> Result<String> {
        self.write(|c| {
            if let Some(v) = c.query_row("SELECT value FROM state WHERE key = ?", [key], |r| r.get::<_, String>(0)).optional()? {
                return Ok(v);
            }
            c.execute("INSERT INTO state (key, value) VALUES (?, ?)", [key, value])?;
            Ok(value.to_string())
        })
    }

    /// Every key starting with `prefix`, and its value.
    pub fn states_from(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        Ok(self.db.query("SELECT key, value FROM state WHERE substr(key, 1, ?) = ?", params![prefix.len() as i64, prefix], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<()> {
        self.write(|c| {
            c.execute("DELETE FROM state WHERE key = ?", [key])?;
            c.execute("INSERT INTO state (key, value) VALUES (?, ?)", [key, value])?;
            Ok(())
        })
    }
}

/// The `state` key holding the id of the functions service a site made ([`Store::functions_of`]).
pub(crate) fn functions_key(site: &str) -> String {
    format!("functions_of:{site}")
}

const TARGET_COLS: &str = "id, project, kind, host, events, created_at, environments, services, previews, escalate, email_to";

/// A drain's sources, filters and headers, checked. No `Debug`: its headers' values are a
/// vendor's keys.
#[derive(Clone, Default)]
pub struct DrainSettings {
    pub sources: Vec<String>,
    pub environments: Vec<String>,
    pub services: Vec<String>,
    pub previews: bool,
    pub headers: Vec<(String, String)>,
}

/// A heartbeat as stored: its token's hash included ([`crate::model::Heartbeat`] never writes it out).
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredHeartbeat {
    name: String,
    every_s: u32,
    grace_s: u32,
    added_at: i64,
    token_hash: String,
}

impl From<crate::model::Heartbeat> for StoredHeartbeat {
    fn from(h: crate::model::Heartbeat) -> Self {
        StoredHeartbeat { name: h.name, every_s: h.every_s, grace_s: h.grace_s, added_at: h.added_at, token_hash: h.token_hash }
    }
}

impl From<StoredHeartbeat> for crate::model::Heartbeat {
    fn from(h: StoredHeartbeat) -> Self {
        crate::model::Heartbeat { name: h.name, every_s: h.every_s, grace_s: h.grace_s, added_at: h.added_at, token_hash: h.token_hash }
    }
}

/// A drain with what sending to it needs, opened.
pub struct OpenedDrain {
    pub drain: LogDrain,
    pub url: String,
    pub secret: String,
    pub headers: Vec<(String, String)>,
}

/// An event's card at a `chat` target.
#[derive(Clone, Debug)]
pub struct ChatCardRow {
    pub id: String,
    pub target: String,
    pub kind: String,
    pub service: String,
    pub env: String,
    pub deployment: Option<String>,
    /// The share its rollout was held at (`rollout.waiting`).
    pub share: Option<i64>,
    pub title: String,
    pub detail: String,
    pub message: String,
    pub done: bool,
}

/// How long a card is kept (and answers presses).
const CHAT_CARD_KEPT_MS: i64 = 14 * 86_400_000;

const CHAT_CARD_COLS: &str = "id, target, kind, service, env, deployment, share, title, detail, message, state";

fn chat_card_row(r: &code_sql::Row<'_>) -> code_sql::Result<ChatCardRow> {
    Ok(ChatCardRow { id: r.get(0)?, target: r.get(1)?, kind: r.get(2)?, service: r.get(3)?, env: r.get(4)?, deployment: r.get(5)?, share: r.get(6)?, title: r.get(7)?, detail: r.get(8)?, message: r.get(9)?, done: r.get::<_, String>(10)? == "done" })
}

/// What a target follows ([`NotifyTarget::follows`]), and where it escalates.
pub struct TargetFilters {
    pub environments: Vec<String>,
    pub services: Vec<String>,
    pub previews: bool,
    pub escalate: Option<Escalation>,
}

/// What services are answered with beside their own rows ([`Store::service_parts`]), by service.
#[derive(Default)]
pub struct ServiceParts {
    pub environments: HashMap<String, Vec<EnvRow>>,
    /// An environment's newest deployment, by (service, environment).
    pub latest: HashMap<(String, String), LatestRef>,
    /// The live deployments, by id.
    pub active: HashMap<String, DeployRef>,
    pub registry: HashMap<String, Registry>,
    pub git_login: HashMap<String, GitLogin>,
    pub github: HashMap<String, GitHubLink>,
    pub links: HashMap<String, Vec<LinkRef>>,
}

/// How long a closed alert is kept, a project's history (30 days: Railway, Render and Better
/// Stack keep 30 to 90). An open one is kept however long it's open.
pub const CLOSED_ALERTS_KEPT_MS: i64 = 30 * 86_400_000;
/// A project's closed alerts kept at most, the newest: what bounds a flapping alert's history.
pub const CLOSED_ALERTS_KEPT: i64 = 10_000;

/// Which of a project's alerts a list reads ([`Store::alerts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertState {
    Open,
    Closed,
    All,
}

impl AlertState {
    /// `open`, `closed` or `all`; none given: `open`.
    pub fn parse(s: Option<&str>) -> Result<Self> {
        match s {
            None | Some("open") => Ok(Self::Open),
            Some("closed") => Ok(Self::Closed),
            Some("all") => Ok(Self::All),
            Some(_) => Err(Error::BadRequest("state is open, closed or all".into())),
        }
    }
}

/// What a page of events does to alerts ([`Store::queue_deliveries`]).
#[derive(Clone, Debug)]
pub enum AlertChange {
    Open { project: String, key: String, seq: i64, kind: String, service: String, env: String, about: String, at: i64 },
    Close { key: String, seq: i64, kind: String, at: i64 },
}

/// An alert's id: its key and opening event, so one incident keeps one id on every node.
pub fn alert_id(key: &str, seq: i64) -> String {
    let h = Sha256::digest(format!("{key}\n{seq}").as_bytes());
    format!("alr_{}", h[..10].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// A delivery, once per (target, event). The one of an alert's opening event to a target that
/// escalates starts the escalation's clock (one hop: an escalated delivery never does).
fn queue_delivery(c: &code_sql::Conn<'_>, now: i64, target: &str, event: i64, kind: &str) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO notify_deliveries (id, target, event, kind, status, attempts, next_at, code, error, at) VALUES (?, ?, ?, ?, 'pending', 0, ?, NULL, NULL, ?) ON CONFLICT (target, event, escalated) DO NOTHING",
        params![new_id("dlv"), target, event, kind, now, now],
    )?;
    let esc: Option<(String, Option<String>)> = c
        .query_row("SELECT a.id, t.escalate FROM apps_alerts a JOIN notify_targets t ON t.id = ? WHERE a.seq = ? AND a.closed_at IS NULL", params![target, event], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((alert, Some(e))) = esc
        && let Ok(e) = serde_json::from_str::<Escalation>(&e)
    {
        c.execute(
            "INSERT INTO alert_escalations (alert, target, to_target, due_at, state) VALUES (?, ?, ?, ?, 'waiting') ON CONFLICT (alert, target) DO NOTHING",
            params![alert, target, e.to, now + i64::from(e.after_min) * 60_000],
        )?;
    }
    Ok(())
}

fn target_row(r: &code_sql::Row<'_>) -> code_sql::Result<NotifyTarget> {
    let list = |i: usize| -> code_sql::Result<Vec<String>> { Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_default()) };
    let kind: String = r.get(2)?;
    // An email target made before `to` was is its owner's.
    let to = (kind == "email").then(|| r.get::<_, Option<String>>(10).ok().flatten().and_then(|t| EmailTo::parse(&t)).unwrap_or(EmailTo::Owner));
    Ok(NotifyTarget {
        id: r.get(0)?,
        project: r.get(1)?,
        kind,
        host: r.get(3)?,
        events: list(4)?,
        created_at: r.get(5)?,
        environments: list(6)?,
        services: list(7)?,
        previews: r.get(8)?,
        escalate: r.get::<_, Option<String>>(9)?.and_then(|e| serde_json::from_str(&e).ok()),
        to,
    })
}

const JOB_COLS: &str = "id, deployment, command, status, exit_code, started_at, finished_at, tasks, retries, parallelism";

fn job_row(r: &code_sql::Row<'_>) -> code_sql::Result<Job> {
    Ok(Job {
        id: r.get(0)?,
        deployment: r.get(1)?,
        command: r.get(2)?,
        status: RunStatus::parse(&r.get::<_, String>(3)?),
        exit_code: r.get::<_, Option<i64>>(4)?.map(|c| c as i32),
        started_at: r.get(5)?,
        finished_at: r.get(6)?,
        tasks: r.get::<_, i64>(7)? as u32,
        retries: r.get::<_, i64>(8)? as u32,
        parallelism: r.get::<_, i64>(9)? as u32,
    })
}

/// How long a key just made for a drain waits for it ([`Store::hold_drain_key`]): the write follows at once.
const DRAIN_KEY_HELD_MS: i64 = 600_000;

/// The drain has its key from this transaction on. Refused once it's being revoked, or that was tried: nobody can say whether it works.
fn take_drain_key(c: &code_sql::Conn<'_>, kind: &str, r#ref: &str, kept: &str) -> Result<()> {
    match c.execute("DELETE FROM retired_drain_keys WHERE kind = ? AND ref = ? AND kept = ? AND claimed_at IS NULL AND tries = 0", [kind, r#ref, kept])? {
        0 => Err(Error::Refused(Code::Stale, "the drain's key was held for too long and isn't used: try again".into())),
        _ => Ok(()),
    }
}

/// A drain's key retired in the caller's transaction, to be revoked from `due` ([`Store::claim_retired_drain_keys`]).
fn retire_drain_key(c: &code_sql::Conn<'_>, kind: &str, r#ref: &str, kept: &str, due: i64) -> code_sql::Result<()> {
    c.execute("INSERT INTO retired_drain_keys (kind, ref, kept, due) VALUES (?, ?, ?, ?) ON CONFLICT (kind, ref, kept) DO NOTHING", params![kind, r#ref, kept, due])?;
    Ok(())
}

/// Write an event in the caller's transaction. Its sequence number is the next of a counter in
/// `state` updated in the same transaction, not an identity: an identity is taken before commit,
/// so on Postgres a slow transaction could commit an older number after a reader moved past it.
/// The counter row serializes the transactions that write events, so numbers commit in order.
/// What a project's audit log is narrowed to (`GET …/projects/{project}/activity`).
#[derive(Debug, Default)]
pub struct ActivityFilter {
    pub service: Option<String>,
    pub actor: Option<String>,
    /// A kind without `audit.`: exactly, or as the start of one (`drain`: `drain.added`).
    pub action: Option<String>,
    pub before: Option<i64>,
}

fn insert_event(c: &code_sql::Conn<'_>, now: i64, kind: &str, service: &str, env: &str, deployment: Option<&str>, data: &serde_json::Value) -> code_sql::Result<()> {
    insert_event_of(c, now, kind, None, service, env, deployment, data)
}

/// [`insert_event`] with its project: `None` is its service's (a deleted one's too), `Some` a
/// project's own change (no service).
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_event_of(c: &code_sql::Conn<'_>, now: i64, kind: &str, project: Option<&str>, service: &str, env: &str, deployment: Option<&str>, data: &serde_json::Value) -> code_sql::Result<()> {
    let project = match project {
        Some(p) => Some(p.to_string()),
        None if service.is_empty() => None,
        None => c.query_row("SELECT project FROM services WHERE id = ?", [service], |r| r.get::<_, String>(0)).optional()?,
    };
    let actor = data.get("actor").and_then(serde_json::Value::as_str);
    let at: Option<String> = c.query_row("SELECT value FROM state WHERE key = 'events_seq'", (), |r| r.get(0)).optional()?;
    let seq = match at.and_then(|v| v.parse::<i64>().ok()) {
        Some(n) => n + 1,
        None => c.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", (), |r| r.get::<_, i64>(0))? + 1,
    };
    c.execute("DELETE FROM state WHERE key = 'events_seq'", ())?;
    c.execute("INSERT INTO state (key, value) VALUES ('events_seq', ?)", [seq.to_string()])?;
    c.execute("INSERT INTO events (seq, at, kind, service, env, deployment, data, project, actor) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", params![seq, now, kind, service, env, deployment, data.to_string(), project, actor])?;
    Ok(())
}

const ALERT_COLS: &str = "id, project, seq, kind, service, env, about, opened_at, closed_at, acked_by, acked_at, escalated_at";

fn alert_row(r: &code_sql::Row<'_>) -> code_sql::Result<Alert> {
    let by: Option<String> = r.get(9)?;
    let at: Option<i64> = r.get(10)?;
    Ok(Alert {
        id: r.get(0)?,
        project: r.get(1)?,
        seq: r.get(2)?,
        kind: r.get(3)?,
        service: r.get(4)?,
        environment: r.get(5)?,
        about: r.get(6)?,
        opened_at: r.get(7)?,
        closed_at: r.get(8)?,
        acked: by.zip(at).map(|(by, at)| AlertAck { by, at }),
        escalated_at: r.get(11)?,
    })
}

fn delivery_row(r: &code_sql::Row<'_>) -> code_sql::Result<Delivery> {
    Ok(Delivery {
        id: r.get(0)?,
        event: r.get(1)?,
        kind: r.get(2)?,
        status: r.get(3)?,
        attempts: r.get::<_, i64>(4)? as u32,
        code: r.get::<_, Option<i64>>(5)?.map(|c| c as u16),
        error: r.get(6)?,
        at: r.get(7)?,
    })
}

/// The key names roll apps wrote for each link (kind, ref) in one environment's folder.
pub type LinkNames = BTreeMap<(LinkKind, String), Vec<String>>;

/// What one link put in a service's roll secrets folder in one environment ([`Store::link_keys`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkKeys {
    /// Every name roll apps wrote or asked to write there for the link, not seen deleted since.
    pub names: Vec<String>,
    /// The change request writing or deleting them, while it may be open.
    pub request: Option<String>,
    /// Who roll secrets refused writing them (a token's grant id, a person's `usr_…`, `operator`).
    pub refused: Option<String>,
}

/// Where an environment's variables live ([`Store::env_store`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvStore {
    pub state: EnvStoreState,
    /// The variables the move took (names only).
    pub names: Vec<String>,
    /// The change request it opened, while `requested`.
    pub request: Option<String>,
    /// roll secrets' change that wrote them.
    pub seq: Option<i64>,
    /// Who moved them (as the audit names them).
    pub by: String,
    pub at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvStoreState {
    Requested,
    Moved,
    Folder,
    /// Its change request ended unapplied: roll apps' own, and only an explicit move asks again.
    Declined,
}

impl EnvStoreState {
    pub fn as_str(self) -> &'static str {
        match self {
            EnvStoreState::Requested => "requested",
            EnvStoreState::Moved => "moved",
            EnvStoreState::Folder => "folder",
            EnvStoreState::Declined => "declined",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "requested" => EnvStoreState::Requested,
            "moved" => EnvStoreState::Moved,
            "declined" => EnvStoreState::Declined,
            _ => EnvStoreState::Folder,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An audit entry commits in its change's own transaction: a change that fails inside its
    /// write leaves neither, a committed one always has its entry (once, over all its writes),
    /// and a deferred one whose change never finished is published as it was kept.
    #[test]
    fn an_audit_entry_commits_with_the_change_it_records() {
        use crate::audit::{Audit, Pending};
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        let entries = |s: &Store| s.events(0, 100).unwrap().into_iter().filter(|e| e.kind.starts_with("audit.")).map(|e| e.kind).collect::<Vec<_>>();
        let p = std::sync::Arc::new(Pending::new(vec![Audit::project("signing.set", "prj_a", Some("ada".into()), serde_json::json!({ "keys": 1 }))]));
        let failed = s.audited(&p).write(|c| {
            c.execute("INSERT INTO state (key, value) VALUES ('half', '1')", ())?;
            Err::<(), _>(Error::Conflict("refused part way".into()))
        });
        assert!(failed.is_err() && s.state("half").unwrap().is_none());
        assert!(entries(&s).is_empty() && !p.written(), "a failed change has no entry");
        s.audited(&p).set_project_signing("prj_a", &["k".into()], true).unwrap();
        s.audited(&p).delete_project_signing("prj_a").unwrap();
        assert_eq!(entries(&s), ["audit.signing.set"], "its entry, once, with its first write");

        let d = std::sync::Arc::new(Pending::deferred(Audit::service("environment", "svc_a", "production", None, serde_json::json!({ "changed": ["paused"] }))));
        s.audited(&d).set_state("paused", "1").unwrap();
        assert_eq!(entries(&s).len(), 1, "kept until its change is done");
        assert_eq!(s.publish_stale_audits(i64::MAX).unwrap().len(), 1);
        assert_eq!(entries(&s), ["audit.signing.set", "audit.environment"], "a change that never finished still has its entry");
        assert!(s.publish_stale_audits(i64::MAX).unwrap().is_empty(), "once");
    }

    /// A target on the defaults of the day it was made hears what joined them since; one made
    /// after the newest joined that left it out keeps it out (review 32, finding 7).
    #[test]
    fn a_target_follows_only_the_defaults_of_its_day() {
        use crate::notify::{DEFAULT_EVENTS, DEFAULTS_ADDED};
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        let (newest, _) = DEFAULTS_ADDED[DEFAULTS_ADDED.len() - 1];
        let before: Vec<&str> = DEFAULTS_ADDED[..DEFAULTS_ADDED.len() - 1].iter().flat_map(|g| g.1.iter().copied()).collect();
        let events = serde_json::to_string(&before).unwrap();
        for (id, made) in [("ntf_old", newest - 1), ("ntf_new", newest + 1)] {
            s.execute("INSERT INTO notify_targets (id, project, kind, host, url_sealed, events, created_at) VALUES (?, 'prj_a', 'slack', 'h', 'u', ?, ?)", params![id, events, made]).unwrap();
        }
        // Made after the newest's merge on a node that didn't have it yet (review 33, finding 9).
        s.execute("INSERT INTO notify_targets (id, project, kind, host, url_sealed, events, created_at, defaults_seen) VALUES ('ntf_lagging', 'prj_a', 'slack', 'h', 'u', ?, ?, ?)", params![events, newest + 1, DEFAULTS_ADDED.len() as i64 - 1]).unwrap();
        s.execute("DELETE FROM state WHERE key = 'notify-default-groups'", params![]).unwrap();
        s.follow_default_events().unwrap();
        let of = |id: &str| s.db.query_row("SELECT events FROM notify_targets WHERE id = ?", params![id], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(of("ntf_old"), serde_json::to_string(&DEFAULT_EVENTS).unwrap(), "made on the day before: hears the newest");
        assert_eq!(of("ntf_new"), events, "made after it joined and left it out: kept out");
        assert_eq!(of("ntf_lagging"), serde_json::to_string(&DEFAULT_EVENTS).unwrap(), "made on a node without the newest: hears it");
    }

    /// A node that sealed with its own key file, then was given the deployment key, still opens
    /// what the file sealed, and seals only with the deployment key from then on.
    #[test]
    fn the_former_node_key_opens_but_never_seals() {
        let own = Sealer::new(&"f".repeat(48)).unwrap();
        let before = own.seal("v:a", "value");
        let keys = roll_keyring::DeploymentKeys::from("d".repeat(48).as_str());
        assert!(Sealer::with_keys(&keys).unwrap().open("v:a", &before).is_err());
        let now = Sealer::with_keys(&keys).unwrap().also_opening(&"f".repeat(48)).unwrap();
        assert_eq!(now.open("v:a", &before).unwrap(), "value");
        let after = now.seal("v:a", "value");
        assert!(own.open("v:a", &after).is_err() && Sealer::with_keys(&keys).unwrap().open("v:a", &after).is_ok());
    }

    /// An environment with data of its own is a developer's only once each branch is known to be
    /// masked under the rules its resource is masked under now (review 37, finding 1): a record
    /// from before roll previews reported it (`"masked": true`), one with nothing masked, one
    /// masked under rules since changed and one saying nothing all keep it protected; a link
    /// the project's previews leave out holds no data there.
    #[test]
    fn only_a_branch_known_masked_under_todays_rules_opens_an_environment() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        s.execute("INSERT INTO services (id, project, name, source, build, run, created_at) VALUES ('svc_a', 'prj_a', 'api', '{\"kind\": \"upload\"}', '{}', '{}', 0)", params![]).unwrap();
        s.execute("INSERT INTO links (service, kind, ref, prefix) VALUES ('svc_a', 'postgres', 'db', '')", params![]).unwrap();
        s.set_env_data("svc_a", "staging", true).unwrap();
        let rules = |_: &str, _: LinkKind, _: &str| Ok(Some("rules-v2".to_string()));
        let with = |kept: serde_json::Value| {
            s.execute("DELETE FROM env_branches", params![]).unwrap();
            s.execute("INSERT INTO env_branches (service, env, kind, ref, kept, vars) VALUES ('svc_a', 'staging', 'postgres', 'db', ?, '')", params![kept.to_string()]).unwrap();
            s.env_protected("svc_a", "staging", &rules).unwrap()
        };
        assert!(with(serde_json::json!({ "id": "br_1", "name": "n", "masked": true })), "a record from before the report");
        assert!(with(serde_json::json!({ "id": "br_1", "name": "n" })), "nothing said");
        assert!(with(serde_json::json!({ "id": "br_1", "name": "n", "masked": { "fields": 0, "rules": "rules-v2" } })), "nothing masked");
        assert!(with(serde_json::json!({ "id": "br_1", "name": "n", "masked": { "fields": 3, "rules": "rules-v1" } })), "rules changed since");
        assert!(!with(serde_json::json!({ "id": "br_1", "name": "n", "masked": { "fields": 3, "rules": "rules-v2" } })), "masked under today's rules");
        assert!(s.env_protected("svc_a", "staging", &|_, _, _| Ok(None)).unwrap(), "nothing masks it");
        let unread = |_: &str, _: LinkKind, _: &str| Err(Error::Unavailable("not now".into()));
        assert!(s.env_protected("svc_a", "staging", &unread).is_err(), "roll previews not saying is no answer");
        s.execute("DELETE FROM env_branches", params![]).unwrap();
        assert!(s.env_protected("svc_a", "staging", &rules).unwrap(), "no branch yet");
        assert!(s.env_protected("svc_a", "staging", &unread).unwrap(), "whatever its rules");
        s.execute("INSERT INTO env_left_out (service, env, kind, ref, why) VALUES ('svc_a', 'staging', 'postgres', 'db', 'skip')", params![]).unwrap();
        assert!(!s.env_protected("svc_a", "staging", &rules).unwrap(), "left out: no data there");
    }

    /// A move's left link keys outlive the service's purge (their record goes only once they're
    /// deleted), as the move's maker, and the prune sweep claims each environment's once an hour.
    #[test]
    fn left_link_keys_outlive_the_purge_and_are_claimed_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        s.execute("INSERT INTO services (id, project, name, source, build, run, created_at) VALUES ('svc_a', 'prj_new', 'api', '{}', '{}', '{}', 0)", params![]).unwrap();
        s.put_link_keys("svc_a", "production", LinkKind::Bucket, "assets", &LinkKeys { names: vec!["AWS_ACCESS_KEY_ID".into()], ..Default::default() }).unwrap();
        s.write(|c| leave_link_keys(c, "svc_a", "prj_old", 0, Some("usr_ada"))).unwrap();
        s.delete_service("svc_a").unwrap();
        let left = s.left_link_keys("svc_a").unwrap();
        assert!(matches!(&left[..], [l] if l.project == "prj_old" && l.maker.as_deref() == Some("usr_ada") && l.names.len() == 1), "{left:?}");
        assert_eq!(s.claim_left_link_keys(50).unwrap(), left, "due: tried as its maker");
        assert!(s.claim_left_link_keys(50).unwrap().is_empty(), "claimed for an hour: no other node tries it meanwhile");
        s.drop_left_link_keys("svc_a", "prj_old", "production").unwrap();
        assert!(s.left_link_keys("svc_a").unwrap().is_empty());
    }

    /// Two notifiers (a handover) never queue an event twice for a target, the one whose
    /// cursor moved under it queues nothing, and a claimed delivery isn't handed out again.
    #[test]
    fn notifications_are_queued_once_and_claimed_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        s.set_state("notify", "0").unwrap();
        let page = [("ntf_a".to_string(), 1, "deploy.failed".to_string()), ("ntf_a".to_string(), 2, "crash_loop".to_string())];
        assert!(s.queue_deliveries(&page, &[], &[], 0, 2).unwrap());
        assert!(!s.queue_deliveries(&page, &[], &[], 0, 2).unwrap(), "the cursor moved: the second notifier queues nothing");
        assert!(s.queue_deliveries(&page, &[], &[], 2, 2).unwrap());
        let due = s.due_deliveries(50, 60_000).unwrap();
        assert_eq!(due.len(), 2, "one per (target, event), whatever ran: {due:?}");
        assert!(s.due_deliveries(50, 60_000).unwrap().is_empty(), "claimed: no other node sends them meanwhile");
        // A held alert still quiet waits behind no one: another environment's is read meanwhile.
        let held = [(3, "svc_a".to_string(), "production".to_string()), (4, "svc_b".to_string(), "production".to_string())];
        assert!(s.queue_deliveries(&[], &held, &[], 2, 4).unwrap());
        s.defer_held(3, i64::MAX).unwrap();
        assert_eq!(s.held_alerts(code_sql::now_ms(), 1).unwrap(), [(4, "svc_b".to_string(), "production".to_string())]);
    }

    /// Branches' records as they're made now: those that environments share stay the same one, an orphan's goes on waiting, and one that
    /// can't be read keeps none of the others.
    #[test]
    fn branches_records_are_renewed_where_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        for (service, kind, kept) in [("svc_a", "queue", "b1 more"), ("svc_b", "queue", "b1 more"), ("svc_c", "stream", "b2"), ("svc_d", "bucket", "unreadable"), ("svc_e", "tasks", "b3 more")] {
            s.db.execute("INSERT INTO env_branches (service, env, kind, ref, kept, vars) VALUES (?, 'staging', ?, 'r', ?, '')", params![service, kind, kept]).unwrap();
        }
        for kept in ["b4 more", "b5 more", "b5"] {
            s.db.execute("INSERT INTO orphan_branches (kind, ref, kept, at) VALUES ('queue', 'r', ?, 1)", params![kept]).unwrap();
        }
        let now = |_: LinkKind, kept: &str| match kept {
            "unreadable" => anyhow::bail!("it isn't JSON"),
            k => Ok(k.strip_suffix(" more").map(str::to_string)),
        };
        assert_eq!(s.renew_branch_records(now).unwrap(), BTreeMap::from([("queue".to_string(), 4), ("tasks".to_string(), 1)]));
        let all = |sql: &str| s.db.query(sql, (), |r| r.get::<_, String>(0)).unwrap();
        assert_eq!(all("SELECT kept FROM env_branches ORDER BY service"), ["b1", "b1", "b2", "unreadable", "b3"]);
        assert_eq!(all("SELECT kept FROM orphan_branches ORDER BY kept"), ["b4", "b5"]);
        assert!(s.renew_branch_records(now).unwrap().is_empty(), "nothing is left to do");
    }

    /// Traffic since a minute counts the hours rolled up wholly after it, never the hour it
    /// falls in (its minutes before `since` would count too).
    #[test]
    fn traffic_since_a_minute_counts_no_hour_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        let row = |minute: i64| crate::flows::TrafficRow { minute, peer: "svc_a".into(), conns: 1, bytes_in: 0, bytes_out: 0, resets: 0 };
        // 10:00 and 10:30 rolled up into hour 10, 11:00 into hour 11; 11:30 still a minute.
        s.put_traffic_minutes("svc_b", "production", &[row(600), row(630), row(660), row(690)]).unwrap();
        s.prune_metrics(690).unwrap();
        let conns = |since: i64| s.traffic_to("svc_b", since).unwrap().first().map_or(0, |(_, _, n)| n[0]);
        assert_eq!((conns(659), conns(660), conns(600)), (2, 2, 4), "since 10:59: hour 11 and 11:30");
        assert_eq!(conns(661), 1, "hour 11 holds 11:00, before 11:01");
    }

    /// A landing matched by the deploy already in flight, then a newer landing, then both read
    /// again (a crash before the follower saved its cursor): nothing is queued again, and the
    /// newer revision stays the newest.
    #[test]
    fn a_landing_read_again_never_queues_an_older_revision() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        let at = |sha: &str| NewDeployment { trigger: Trigger::Push, revision: Some(sha.into()), message: String::new(), image: None, plan: None, rollback_of: None, run: Default::default(), upload: None, status: DeployStatus::Queued, actor: None, no_traffic: false, no_cache: false, git: None, expect_vars: None };
        let x = s.create_deployment("svc_a", "production", at("x"), "", None).unwrap();
        let queue = |key: &str, sha: &str| s.queue_deployment("svc_a", "production", at(sha), "", Some(key), true).map(|(d, made)| (d.id, made)).unwrap();
        assert_eq!(queue("landing:5", "x"), (x.id.clone(), false));
        let (y, made) = queue("landing:6", "y");
        assert!(made);
        assert_eq!(queue("landing:5", "x"), (x.id, false), "read again: answered, not queued over y");
        assert_eq!(queue("landing:6", "y"), (y.clone(), false));
        let newest: String = s.db.query_row("SELECT id FROM deployments WHERE status = 'queued'", params![], |r| r.get(0)).unwrap();
        assert_eq!(newest, y);
    }

    /// What roll moves to another deployment of the same image by itself is still what somebody
    /// deployed, however often; what a person rolls back to is theirs.
    #[test]
    fn what_roll_moved_by_itself_is_still_what_was_deployed() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        s.db.execute("INSERT INTO environments (service, name, branch, ephemeral, active, slug, port, created_at) VALUES ('svc_a', 'mcp', NULL, 0, NULL, 'a', NULL, 0)", params![]).unwrap();
        let live = std::cell::RefCell::new(None::<String>);
        let goes_live = |trigger: Trigger, of: Option<&str>, actor: &str, key: Option<&str>| {
            let d = NewDeployment { trigger, revision: None, message: String::new(), image: Some("img".into()), plan: None, rollback_of: of.map(str::to_string), run: Default::default(), upload: None, status: DeployStatus::Queued, actor: Some(actor.into()), no_traffic: false, no_cache: false, git: None, expect_vars: None };
            let id = s.create_deployment("svc_a", "mcp", d, "", key).unwrap().id;
            let from = live.replace(Some(id.clone()));
            assert!(s.switch_active(&Switch { service: "svc_a", env: "mcp", from: from.as_deref(), to: &id, ready_ms: None, epoch: None, vars_hash: None, snapshot: None, seed: None }).unwrap());
            id
        };
        assert_eq!(s.live_deployment("svc_a", "mcp").unwrap(), None);
        let made = goes_live(Trigger::Upload, None, "operator", Some("mcp-1"));
        let ours = Some((made.clone(), Some("mcp-1".to_string())));
        assert_eq!(s.live_deployment("svc_a", "mcp").unwrap(), ours);
        let once = goes_live(Trigger::Rollback, Some(&made), "roll", None);
        let twice = goes_live(Trigger::Rollback, Some(&once), "roll", None);
        assert_eq!(s.live_deployment("svc_a", "mcp").unwrap(), ours);
        let back = goes_live(Trigger::Rollback, Some(&twice), "operator", None);
        assert_eq!(s.live_deployment("svc_a", "mcp").unwrap(), Some((back.clone(), None)));
        let moved = goes_live(Trigger::Rollback, Some(&back), "roll", None);
        assert_eq!(s.live_deployment("svc_a", "mcp").unwrap(), Some((back.clone(), None)));
        // And what a rollback that names none goes back from.
        let (live, of) = s.original_of(&moved).unwrap();
        assert_eq!((live.id, of), (back, Some(made)));
        assert_eq!(s.moved_from("dep_none").unwrap(), "dep_none");
    }

    /// The holds that moves of roll's own set: gone, but where a person had rolled back before, and one that can't be changed keeps none
    /// of the others.
    #[test]
    fn each_hold_of_a_move_is_lifted_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        let made = |service: &str, trigger: Trigger, of: Option<&str>, actor: &str| {
            let d = NewDeployment { trigger, revision: None, message: String::new(), image: Some("img".into()), plan: None, rollback_of: of.map(str::to_string), run: Default::default(), upload: None, status: DeployStatus::Queued, actor: Some(actor.into()), no_traffic: false, no_cache: false, git: None, expect_vars: None };
            s.create_deployment(service, "production", d, "", None).unwrap().id
        };
        let mut rollback = String::new();
        for (service, rolled_back) in [("svc_a", false), ("svc_b", false), ("svc_c", true), ("svc_d", false)] {
            s.db.execute("INSERT INTO environments (service, name, branch, ephemeral, active, slug, port, created_at) VALUES (?, 'production', NULL, 0, NULL, ?, NULL, 0)", params![service, service]).unwrap();
            let mut live = made(service, Trigger::Upload, None, "operator");
            if rolled_back {
                live = made(service, Trigger::Rollback, Some(&live), "operator");
                rollback = live.clone();
            }
            let moved = made(service, Trigger::Rollback, Some(&live), crate::model::ROLL);
            assert!(s.set_hold(service, "production", Some(&moved)).unwrap());
        }
        let refuse = match s.db.backend() {
            code_sql::Backend::Sqlite => "CREATE TRIGGER refused BEFORE UPDATE OF held_by ON environments WHEN OLD.service = 'svc_a' BEGIN SELECT RAISE(ABORT, 'not now'); END",
            code_sql::Backend::Postgres => "CREATE FUNCTION refused() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''not now''; END'; CREATE TRIGGER refused BEFORE UPDATE OF held_by ON environments FOR EACH ROW WHEN (OLD.service = 'svc_a') EXECUTE FUNCTION refused()",
        };
        s.db.write(|c| c.execute_batch(refuse)).unwrap();
        let mut lifted = s.lift_moves_holds().unwrap();
        lifted.sort();
        assert_eq!(lifted, [("svc_b".to_string(), "production".to_string()), ("svc_d".to_string(), "production".to_string())]);
        let held = |service: &str| s.environment(service, "production").unwrap().held_by;
        assert!(held("svc_a").is_some(), "tried again the next time");
        assert_eq!((held("svc_b"), held("svc_c"), held("svc_d")), (None, Some(rollback), None));
    }

    #[test]
    fn a_node_with_an_older_lease_cannot_switch_after_a_newer_one_has() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
        let s = Store::new(db, Sealer::new(&"k".repeat(32)).unwrap()).unwrap();
        s.db.execute("INSERT INTO environments (service, name, branch, ephemeral, active, slug, port, created_at) VALUES ('svc_a', 'production', NULL, 0, NULL, 'a', NULL, 0)", params![]).unwrap();
        let sw = |from, to, epoch| Switch { service: "svc_a", env: "production", from, to, ready_ms: None, epoch: Some(epoch), vars_hash: None, snapshot: None, seed: None };
        // The new owner (epoch 2) switches; the old one (epoch 1), finishing its rollout late,
        // can't, even from the state it saw.
        assert!(s.switch_active(&sw(None, "dep_new", 2)).unwrap());
        assert!(!s.switch_active(&sw(Some("dep_new"), "dep_old", 1)).unwrap());
        assert!(s.switch_active(&sw(Some("dep_new"), "dep_next", 2)).unwrap());
    }
}
