//! Control-plane state for roll search, through `code-sql`: SQLite (`search.db`, one node) or
//! the system database's Postgres (schema `search`) that every node of a fleet shares. SQL is
//! written once, in SQLite's dialect.
//!
//! - `clusters`: one row per cluster (name, dialect, password, limits, branch origin) plus the
//!   last figures metering saw (indices, documents, stored bytes), so listing clusters never
//!   wakes them or touches object storage. A cluster being deleted is hidden (`deleting`) from
//!   lookups under the delete's `claim`, with the name its storage is being copied to in
//!   `stored_as`, until it counts as deleted. A branch being made is hidden the same way, with its
//!   own name in `stored_as`: the row holds the name from before anything is copied. Neither is
//!   ever left so: `Control::sweep_hidden` settles one whose claim lapsed.
//!   A deleted cluster kept for restoring (`--search-deleted-retention-days`) keeps its row too,
//!   with `deleted_at`, `purge_at`, the name it had (`deleted_name`) and the name its storage is
//!   kept under (`stored_as`, also in `name` once its own name is cleared and free). Lookups don't see
//!   it either. Restoring and purging claim the row first (`claim`, a conditional update in one
//!   transaction), so two nodes never restore and purge the same cluster at once; a restore
//!   reserves the name it restores to in `name` while it runs. On a fleet every change to a
//!   cluster is made on its owner (`crate::cluster::on_owner`), which applies it to the loaded
//!   cluster itself: no node has to follow the catalog.
//!   A cluster has an `owner`: the signed-in person (`usr_…`) who made it, or none for the
//!   operator's and admins' (and every cluster made before owners). A branch keeps its parent's.
//! - `usage`: one row per metering interval of a *loaded* cluster: loaded seconds, the
//!   estimated resident bytes, requests. An idle cluster adds no rows.
//! - `storage`: a change log of each cluster's stored bytes. Storage accrues while a cluster
//!   sleeps too, so instead of a row per cluster per minute the log gets a row only when the
//!   size changes, and GB-months are the integral of that step function over the window.
//! - `metrics`: request metrics ([`search_server::metrics::Stats`]) in two fixed rings per
//!   cluster, a row per slot: [`MINUTE_SLOTS`] one-minute buckets (24 hours) and [`HOUR_SLOTS`]
//!   one-hour buckets (14 days). A slot is rewritten when its time comes round again, so a
//!   cluster never has more than `MINUTE_SLOTS + HOUR_SLOTS` rows, and a cluster that served no
//!   request in a minute writes nothing for it.
//! - `browser_usage`: each browser key's requests and refusals
//!   ([`search_server::browser::KeyStats`]) in the same two fixed rings as `metrics`, per key: at
//!   most [`search_server::browser::MAX_KEYS_COUNTED`] keys per cluster (those with the newest
//!   buckets), and rows older than their ring go as new ones come; a revoked key's go with it.
//! - `slowlog`: the newest [`search_es::slowlog::MAX_ENTRIES`] slow log entries per cluster, as
//!   Elasticsearch's JSON lines.
//! - `analytics`: search analytics ([`search_es::analytics::Bucket`]) of the indices that turned
//!   them on, in two fixed rings per index, a row per slot: [`ANALYTICS_HOUR_SLOTS`] one-hour
//!   buckets (7 days) and [`ANALYTICS_DAY_SLOTS`] one-day buckets (30 days), each a bounded
//!   list of top queries and of queries with no results, the daily ones also what their most
//!   searched queries showed and had clicked at each position ([`ANALYTICS_DAY_CELL_QUERIES`]).
//!   A slot is replaced when its time comes round again; an index whose analytics go off or that
//!   is deleted loses its rows.
//!
//! - `crawler_sites`: one row per cluster and domain or origin verified (or being verified) for
//!   its web crawlers: its kind (`domain`, by DNS, covering every origin on it; `origin`, by the
//!   file that origin serves, covering it alone), token, state, and when it is checked next
//!   (docs/search/crawler.md, "Domain verification"). The token is the owner's for the site
//!   (`owner`: the cluster's, or `(no owner)` for the operator's), the same in each of their
//!   clusters, so one published record proves the site for all of them; the verification and
//!   the limits it gives are the cluster's alone. A cluster's rows go when it is deleted.
//! - `site_crawls`: when each owner crawled each site it hasn't verified, for the daily limit of
//!   unverified sites, counted across the fleet (rows older than a day are dropped as it's read).
//!
//! A cluster's password is sealed in its row, bound to the cluster's id, and opened as the row is
//! read. The key is the deployment's (rolld's `ROLL_SECRET_KEY`), or on a single node without one
//! a key of the node's own (`crate::control::node_key`); a store can't be made without one, so a
//! password is never stored as given. Rows an earlier version wrote in the clear are sealed as the
//! store opens, in a write that leaves nothing of them in the file or its WAL
//! (`Db::write_erasing`), and any a node of an older version writes later are sealed as read.
//! Passwords a node's own key sealed are sealed again with the deployment's once it has one.
//! It can't be hashed: it's revealed to its cluster's people, given to the node in the cluster's
//! spec, and roll calls the cluster with it.
//!
//! The schema is created with `CREATE … IF NOT EXISTS` (`Db::ensure_schema`: on Postgres under
//! an advisory lock, since nodes start together); it reads the `search.db` files the earlier
//! catalog wrote.
//!
//! Calls are async for their callers; `code-sql` runs them synchronously (SQLite inline, in
//! microseconds; Postgres on a runtime of its own).

use code_sql::{Db, OptionalExtension, Row, params};
use search_es::seal::{Sealer, is_sealed};
use search_server::browser::KeyStats;
use search_server::metrics::Stats;
use serde::{Deserialize, Serialize};

use std::path::Path;
use std::sync::Arc;

/// A delete that broke off before it counted, whose cluster was shown again as it was
/// (`Control::sweep_hidden`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DeleteStopped {
    /// When the delete began (Unix seconds); `None`: not known, an older server's.
    pub began_at: Option<i64>,
    /// When the cluster was shown again.
    pub shown_at: i64,
}

#[derive(Clone, Serialize)]
pub struct SearchCluster {
    pub id: String,
    /// The tenant's name on the node: the Basic auth user, the host label under the node's
    /// domain, `GET /` `cluster_name`, and its key in object storage. Immutable.
    pub name: String,
    pub region: String,
    /// `elasticsearch` or `opensearch`: the REST dialect the cluster speaks.
    pub flavor: String,
    #[serde(skip)]
    pub password: String,
    /// Seconds without requests before the cluster is unloaded (scale to zero).
    pub idle_timeout_s: i64,
    /// Requests running at once (as many more may queue; beyond that, 429).
    pub max_in_flight: i64,
    /// `http.max_content_length`, in MiB.
    pub max_body_mb: i64,
    /// Default of `action.destructive_requires_name`.
    pub destructive_requires_name: bool,
    pub parent_id: Option<String>,
    /// Unix seconds of the parent's state the branch started from.
    pub parent_at: Option<i64>,
    pub created_at: i64,
    pub password_rotated_at: Option<i64>,
    /// What metering last saw (it refreshes them while the cluster is loaded and once after it
    /// unloads).
    pub indices: i64,
    pub docs: i64,
    pub stored_bytes: i64,
    /// Of `stored_bytes`, what a branch's commit points reference that its parent's latest
    /// don't: what the branch adds (all of it for a cluster that isn't a branch).
    pub own_bytes: i64,
    /// On a fleet, the node it's loaded on (set as it loads, cleared as it unloads there): what
    /// lists show without asking the cluster's lease.
    #[serde(skip)]
    pub loaded_on: Option<String>,
    /// When a sleeping cluster's next background job is due (ms; its node wakes it then).
    #[serde(skip)]
    pub wake_at: Option<i64>,
    /// The signed-in person (`usr_…`) whose cluster it is; `None` for the operator's and admins',
    /// and for one made in a workspace project (the project's, through its home). Set on create,
    /// kept by branches, never changed.
    pub owner: Option<String>,
    /// Who made it, when it has no owner but a person made it (in a workspace project): what the
    /// per-person caps count it toward. Never a source of trust: it reaches them nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
    /// When it was last restored after a delete (Unix seconds): its point-in-time history
    /// starts again there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored_at: Option<i64>,
    /// Who may reach its data plane (Elastic Cloud's traffic filters): canonical CIDRs, each with
    /// an optional description; empty: anyone. Branches start with their parent's.
    pub ip_allowlist: Vec<IpRule>,
    /// Which web pages may call it from a browser (`http.cors.*`, checked after the
    /// allowlist); `None`: CORS off. Branches start with their parent's.
    pub cors: Option<CorsSettings>,
    /// Requests per minute all its browser keys may make together (`None`: the node's default,
    /// `search_server::browser::DEFAULT_CLUSTER_PER_MINUTE`).
    pub browser_per_minute: Option<i64>,
    /// A new branch whose node hasn't yet marked what it inherited from its parent
    /// (`search_es::branch`): set when the branch is made, cleared once a load marked it.
    /// Branches made before marking existed never have it, so their own jobs are left alone.
    #[serde(skip)]
    pub inherit_pending: bool,
    /// A branch made from its parent as it was then, without `at` (a copy a reset may start
    /// from: `Control::reset`). Branches made before it say `false`.
    #[serde(skip)]
    pub parent_now: bool,
    /// Its `reindex.remote.whitelist` (Elastic Cloud's user setting): the `host:port` patterns
    /// reindex from remote may read; empty: none. roll's migration adds the host it reads.
    /// Branches start with their parent's.
    pub reindex_whitelist: Vec<String>,
    /// Only a project's admins and owners change its data (docs/members.md: a developer's
    /// default reaches what isn't protected). Set on create (default off) and by an admin's
    /// `PATCH`; clusters from before it are protected; a branch never is.
    pub protected: bool,
    /// The workspace project it was handed to (its home there), as rolld records it
    /// ([`Store::set_project`]); `None` while it has none, or until the homes pass records it.
    #[serde(skip)]
    pub project_id: Option<String>,
    /// The most this UTC month may cost, in US dollars (`GET …/usage`'s pricing); past it the
    /// cluster takes no billable work ([`SearchCluster::spend_capped_at`]). `None`: no cap (the
    /// default). Branches start with their parent's.
    pub spend_cap_usd: Option<f64>,
    /// When this month's cost reached `spend_cap_usd` (Unix seconds); cleared when the cap is
    /// raised or removed, or a new month starts (`Control::enforce_spend_caps`).
    pub spend_capped_at: Option<i64>,
    /// Its point-in-time window in seconds, how far back it can be branched or reset (`None`:
    /// the node's default, `--search-history`; at most `--search-history-max`).
    pub history_s: Option<i64>,
    /// When it is deleted on its own (Unix seconds): the copy a reset to a moment keeps of what
    /// it replaced, for undoing it. `None`: never.
    pub expires_at: Option<i64>,
    /// What its history and backups keep beyond `stored_bytes` (`search_store::Store::kept_bytes`),
    /// as metering last saw it; billed as storage with it.
    pub kept_bytes: i64,
    /// The earliest moment its history is known to be kept from (Unix seconds), set when its
    /// window grew: what a shorter window pruned before then stays gone. `None`: its window
    /// never grew.
    #[serde(skip)]
    pub history_from: Option<i64>,
    /// Its last delete broke off and nobody heard of it: until the next delete or restore.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_stopped: Option<DeleteStopped>,
}

impl SearchCluster {
    /// Whose per-person caps count it: its owner, else who made it in a project.
    pub fn counted_toward(&self) -> Option<&str> {
        self.owner.as_deref().or(self.made_by.as_deref())
    }

    /// Whose it is for what's counted and shared across a tenant's clusters (the crawler's site
    /// verifications, their tokens and limits, connector slots, embedding turns): its home
    /// project (`prj_…`), else its person owner (`usr_…`), else, for one made in a project and not
    /// recorded there yet, the cluster itself (`srch_…`). `None`: the operator's own.
    pub fn tenant(&self) -> Option<String> {
        self.project_id.clone().or_else(|| self.owner.clone()).or_else(|| self.made_by.as_ref().map(|_| self.id.clone()))
    }
}

impl std::fmt::Debug for SearchCluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchCluster")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("region", &self.region)
            .field("flavor", &self.flavor)
            .field("password", &"<redacted>")
            .field("idle_timeout_s", &self.idle_timeout_s)
            .field("max_in_flight", &self.max_in_flight)
            .field("max_body_mb", &self.max_body_mb)
            .field("destructive_requires_name", &self.destructive_requires_name)
            .field("parent_id", &self.parent_id)
            .field("parent_at", &self.parent_at)
            .field("created_at", &self.created_at)
            .field("password_rotated_at", &self.password_rotated_at)
            .field("indices", &self.indices)
            .field("docs", &self.docs)
            .field("stored_bytes", &self.stored_bytes)
            .field("own_bytes", &self.own_bytes)
            .field("loaded_on", &self.loaded_on)
            .field("wake_at", &self.wake_at)
            .field("owner", &self.owner)
            .field("restored_at", &self.restored_at)
            .field("ip_allowlist", &self.ip_allowlist)
            .field("cors", &self.cors)
            .field("browser_per_minute", &self.browser_per_minute)
            .field("reindex_whitelist", &self.reindex_whitelist)
            .field("spend_cap_usd", &self.spend_cap_usd)
            .field("spend_capped_at", &self.spend_capped_at)
            .finish()
    }
}

/// A cluster's `http.cors.*` (docs/search/README.md, "Search from the browser"): as checked by
/// `search_server::cors::Cors::new`, which keeps origins as browsers send them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsSettings {
    /// `scheme://host[:port]`, `/regex/` or `*`.
    pub allow_origin: Vec<String>,
    /// `http.cors.allow-methods` (`None`: Elasticsearch's default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_methods: Option<Vec<String>>,
    /// `http.cors.allow-headers` (`None`: Elasticsearch's default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_headers: Option<Vec<String>>,
    /// `http.cors.max-age`, in seconds (`None`: Elasticsearch's 1728000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<i64>,
}

/// A remote cluster's credentials: a `cross_cluster` API key of cluster `target_id` that
/// cluster `cluster_id` reaches it with as its remote `alias` (`cluster.remote.<alias>.credentials`).
#[derive(Clone, Serialize)]
pub struct RemoteLink {
    #[serde(skip)]
    pub cluster_id: String,
    pub alias: String,
    pub target_id: String,
    /// The key's id on the target (never its secret).
    pub key_id: String,
    /// The encoded key, sealed under the deployment's key (as given without one). Never returned.
    #[serde(skip)]
    pub credentials: String,
    /// roll made the key (revoked when the link goes); else the person gave it.
    pub minted: bool,
    pub created_at: i64,
    /// Who linked it: `operator`, or a person (`usr_…`) whose rights it holds by: it works only
    /// while they may still administer the target ([`crate::Control::set_link_makers`]). `None`:
    /// linked before makers were kept, when both clusters had to have one owner.
    #[serde(skip)]
    pub made_by: Option<String>,
}

impl std::fmt::Debug for RemoteLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteLink")
            .field("cluster_id", &self.cluster_id)
            .field("alias", &self.alias)
            .field("target_id", &self.target_id)
            .field("key_id", &self.key_id)
            .field("credentials", &"<redacted>")
            .field("minted", &self.minted)
            .field("created_at", &self.created_at)
            .finish()
    }
}

const REMOTE_COLS: &str = "cluster_id, alias, target_id, key_id, credentials, minted, created_at, made_by";

fn remote_row(r: &Row) -> code_sql::Result<RemoteLink> {
    Ok(RemoteLink { cluster_id: r.get(0)?, alias: r.get(1)?, target_id: r.get(2)?, key_id: r.get(3)?, credentials: r.get(4)?, minted: r.get(5)?, created_at: r.get(6)?, made_by: r.get(7)? })
}

/// How many indices one statement raises the change number of.
const RAISED_AT_ONCE: usize = 1000;

fn follow_grant_row(r: &Row) -> code_sql::Result<crate::follows::FollowGrantRow> {
    Ok(crate::follows::FollowGrantRow { leader_id: r.get(0)?, follower_id: r.get(1)?, index_uuid: r.get(2)?, key_id: r.get(3)?, expires_at: r.get(4)?, created_at: r.get(5)?, change: r.get(6)?, raised_by: r.get(7)? })
}

/// One entry of a cluster's IP allowlist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpRule {
    /// Canonical: `203.0.113.7/32`, `10.0.0.0/8`, `2001:db8::/32`.
    pub cidr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One metering interval of a loaded cluster.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageSample {
    pub at: i64,
    /// Seconds the cluster was loaded during the interval.
    pub seconds: i64,
    /// Estimated resident bytes while loaded.
    pub loaded_bytes: i64,
    pub requests: i64,
    /// CPU milliseconds the node's embedding pool spent on the cluster's inputs.
    pub inference_ms: i64,
    /// CPU milliseconds the cluster's requests took on the node (`search_server::Node::take_request_cpu`).
    pub request_cpu_ms: i64,
    /// Provider tokens of the cluster's completions and chat answers (metered, not priced).
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct UsageTotals {
    /// Seconds the cluster was loaded (in memory).
    pub loaded_seconds: i64,
    /// Integral of the resident size over loaded time.
    pub loaded_gib_hours: f64,
    pub requests: i64,
    pub peak_loaded_bytes: i64,
    /// Integral of the stored size over the window.
    pub stored_gib_months: f64,
    /// CPU seconds the node's embedding pool spent on the cluster's inputs (E5).
    pub inference_cpu_seconds: f64,
    /// CPU seconds the cluster's requests took on the node, on every thread they ran on
    /// (searches, aggregations, ES|QL and SQL, scripts, by-query runs, bulk indexing), embedding
    /// excluded (that's `inference_cpu_seconds`).
    pub request_cpu_seconds: f64,
    /// Provider tokens of completions and chat answers, as the provider reported them (else
    /// roll's estimate). The provider bills them: they aren't priced.
    pub input_tokens: i64,
    pub output_tokens: i64,
}

/// A purged cluster whose usage stays ([`Store::finish_purge`]).
#[derive(Clone, Debug, Serialize)]
pub struct Purged {
    pub id: String,
    pub name: String,
    pub owner: Option<String>,
    pub made_by: Option<String>,
    pub project_id: Option<String>,
    pub created_at: i64,
    pub deleted_at: Option<i64>,
    pub purged_at: i64,
}

/// How long a purged cluster is kept in `search_purged`: the longest usage window, a month more.
pub const PURGED_KEPT_S: i64 = 400 * 86_400;

/// How long a deleted cluster's name is held for whoever had it: clients that still have its address
/// go on sending there, and another tenant's cluster would answer them.
pub const NAME_HELD_S: i64 = 90 * 86_400;

/// The operator, among those a name is held for ([`Store::insert_by`]): a person's id or a project's
/// is never empty.
pub const OPERATORS: &str = "";

/// The start of the UTC month `now_s` (Unix seconds) is in.
pub fn month_start(now_s: i64) -> i64 {
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm), and back.
    let days = now_s.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5;
    (days - day) * 86_400
}


/// A deleted cluster kept for restoring until `purge_at`.
#[derive(Clone, Debug, Serialize)]
pub struct DeletedCluster {
    /// As it was, under the name it had.
    #[serde(flatten)]
    pub cluster: SearchCluster,
    /// Unix seconds.
    pub deleted_at: i64,
    /// Unix seconds: when its storage is removed for good.
    pub purge_at: i64,
    /// The name its storage is kept under in object storage (never a valid cluster name).
    #[serde(skip)]
    pub stored_as: String,
    /// What the catalog's `name` holds now: `stored_as`, or the name a restore reserved.
    #[serde(skip)]
    pub reserved: String,
}

/// The row that has a name ([`Store::name_holder`]).
#[derive(Debug, PartialEq, Eq)]
pub struct NameHolder {
    /// Whose it is, or who made it; `None`: the operator's.
    pub of: Option<String>,
    /// Being made, or deleted (and what is stored under the name being cleared or brought back).
    pub going: bool,
}

/// What [`Store::claim_deleted`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// Claimed. `reserved` is what the row's `name` held before (a crashed restore's target).
    Claimed { reserved: String },
    /// No such deleted cluster (restored, purged, or never deleted).
    Gone,
    /// Another restore or purge holds it.
    Busy,
    /// A restore's name is taken by another cluster.
    Taken,
}

/// What lookups of live clusters filter on.
const LIVE: &str = "deleting = 0 AND deleted_at IS NULL";

/// Takes the time cluster `id` was hidden out of what its storage costs, up to `now`. When that
/// began is the row's `delete_began`; an older server's delete left none, or an earlier one's. So it
/// counts from the last that is known of the cluster: `since`, that, its last use or change of size.
fn free_while_hidden(x: &code_sql::Conn<'_>, id: &str, since: i64, now: i64) -> code_sql::Result<()> {
    let last = |sql: &str| x.query_row(sql, params![id], |r| r.get::<_, Option<i64>>(0));
    let from = [last("SELECT delete_began FROM search_clusters WHERE id = ?1")?, last("SELECT MAX(at) FROM search_usage WHERE cluster_id = ?1")?, last("SELECT MAX(at) FROM search_storage WHERE cluster_id = ?1")?]
        .into_iter()
        .flatten()
        .fold(since, i64::max);
    let bytes: Option<i64> = x.query_row("SELECT bytes FROM search_storage WHERE cluster_id = ?1 ORDER BY at DESC, rowid DESC LIMIT 1", params![id], |r| r.get(0)).optional()?;
    let Some(bytes) = bytes.filter(|b| *b > 0 && from < now) else { return Ok(()) };
    x.execute("DELETE FROM search_storage WHERE cluster_id = ?1 AND at >= ?2", params![id, from])?;
    for (at, bytes) in [(from, 0), (now, bytes)] {
        x.execute("INSERT INTO search_storage (cluster_id, at, bytes) VALUES (?1, ?2, ?3)", params![id, at, bytes])?;
    }
    Ok(())
}

/// Hidden from lookups: a branch being made, or a cluster being deleted that doesn't count as
/// deleted yet.
const HIDDEN: &str = "deleting = 1 AND deleted_at IS NULL";

/// Of the hidden ones, a branch being made: what is stored under its name is only what it copied.
const MAKING: &str = "deleting = 1 AND deleted_at IS NULL AND stored_as = name";

/// Of the hidden ones, those nobody has claimed since `?1`: the claim lapsed, or was let go. One
/// with neither a claim nor a `stored_as` is an older server's, which may still work on it.
const UNCLAIMED: &str = "(claimed_at < ?1 OR (claimed_at IS NULL AND stored_as IS NOT NULL))";

pub struct Store {
    db: Db,
    /// Seals clusters' passwords in their rows.
    sealer: Arc<Sealer>,
    /// The key passwords were sealed with before `sealer` (a node's own, once the deployment's
    /// is set): it only opens them, and they're sealed again with `sealer`.
    former: Option<Arc<Sealer>>,
    /// The month the monthly rollup started in ([`Store::month_totals`]).
    rollup_from: i64,
}

/// What a cluster's sealed password is bound to: its row, so a password can't be moved into
/// another cluster's.
pub(crate) fn password_kind(id: &str) -> String {
    format!("search_cluster_password:{id}")
}

/// Per-person limits a write checks in its own transaction (`0`: no cap). Only clusters with an
/// owner count, and only toward that owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// Clusters a person may own, branches included.
    pub clusters: i64,
    /// Of those, ones that never unload (`idle_timeout_s` 0).
    pub always_on: i64,
}

impl Caps {
    /// No caps: the operator's and admins' writes.
    pub const NONE: Caps = Caps { clusters: 0, always_on: 0 };
}

/// A write refused by a [`Caps`] limit: the cap, and how many the owner already has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    Clusters { cap: i64, count: i64 },
    AlwaysOn { cap: i64, count: i64 },
}

/// What [`Store::insert`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inserted {
    Yes,
    /// The name (or id) is taken, or held for whoever had it ([`NAME_HELD_S`]).
    Taken,
    Over(Over),
}

/// What [`Store::record_revoke`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Kept with the deleted cluster, for its restore.
    Yes,
    /// The cluster is live (restored meanwhile): revoke it on the cluster.
    Live,
    /// No such cluster any more (purged, or never).
    Gone,
    /// The cluster keeps as many as it may.
    Full,
}

/// A cluster's owner, when it was made and when it was last restored (Unix seconds), as
/// [`Store::owner_and_made`] reads them.
pub type OwnerAndMade = (Option<String>, i64, Option<i64>);

/// The clusters a person owns, as [`Store::list_owned`] lists them.
const OWNED: &str = "deleting = 0 AND deleted_at IS NULL AND owner = ?1";

/// The live clusters a person's caps count: the ones they own, and the ones they made in a
/// workspace project (no owner).
const COUNTED: &str = "deleting = 0 AND deleted_at IS NULL AND COALESCE(owner, made_by) = ?1";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS search_clusters (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, region TEXT NOT NULL, flavor TEXT NOT NULL,
  password TEXT NOT NULL, idle_timeout_s INTEGER NOT NULL, max_in_flight INTEGER NOT NULL,
  max_body_mb INTEGER NOT NULL, destructive_requires_name INTEGER NOT NULL,
  parent_id TEXT, parent_at INTEGER, created_at INTEGER NOT NULL, password_rotated_at INTEGER,
  indices INTEGER NOT NULL DEFAULT 0, docs INTEGER NOT NULL DEFAULT 0, stored_bytes INTEGER NOT NULL DEFAULT 0,
  deleting INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS search_clusters_parent ON search_clusters (parent_id);
CREATE INDEX IF NOT EXISTS search_clusters_always_on ON search_clusters (created_at) WHERE idle_timeout_s = 0;
CREATE TABLE IF NOT EXISTS search_usage (
  cluster_id TEXT NOT NULL, at INTEGER NOT NULL, seconds INTEGER NOT NULL, loaded_bytes INTEGER NOT NULL,
  requests INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS search_usage_cluster ON search_usage (cluster_id, at);
CREATE TABLE IF NOT EXISTS search_storage (cluster_id TEXT NOT NULL, at INTEGER NOT NULL, bytes INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS search_storage_cluster ON search_storage (cluster_id, at);
CREATE TABLE IF NOT EXISTS search_metrics (
  cluster_id TEXT NOT NULL, res INTEGER NOT NULL, slot INTEGER NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL,
  PRIMARY KEY (cluster_id, res, slot)
);
CREATE TABLE IF NOT EXISTS search_slowlog (cluster_id TEXT NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS search_slowlog_cluster ON search_slowlog (cluster_id, at);
CREATE TABLE IF NOT EXISTS search_analytics (
  cluster_id TEXT NOT NULL, idx TEXT NOT NULL, res INTEGER NOT NULL, slot INTEGER NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL,
  PRIMARY KEY (cluster_id, idx, res, slot)
);
CREATE TABLE IF NOT EXISTS search_suggestions (
  cluster_id TEXT NOT NULL, idx TEXT NOT NULL, config TEXT NOT NULL, due_at INTEGER NOT NULL,
  attempted_at INTEGER, built_at INTEGER, built_index TEXT, count INTEGER NOT NULL DEFAULT 0, took_ms INTEGER NOT NULL DEFAULT 0,
  digest TEXT, error TEXT, sample TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (cluster_id, idx)
);
CREATE INDEX IF NOT EXISTS search_suggestions_due ON search_suggestions (due_at);
CREATE TABLE IF NOT EXISTS search_stream_wakes (
  cluster_id TEXT NOT NULL, connector TEXT NOT NULL, stream TEXT NOT NULL, topic TEXT NOT NULL, maker TEXT NOT NULL,
  cursor TEXT NOT NULL DEFAULT '', start TEXT NOT NULL, crons TEXT NOT NULL, due_at INTEGER, woke_for TEXT,
  fails INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (cluster_id, connector)
);
CREATE INDEX IF NOT EXISTS search_stream_wakes_due ON search_stream_wakes (due_at);
"#;

const COLS: &str = "id, name, region, flavor, password, idle_timeout_s, max_in_flight, max_body_mb, destructive_requires_name, \
                    parent_id, parent_at, created_at, password_rotated_at, indices, docs, stored_bytes, owner, ip_allowlist, cors, browser_per_minute, inherit_pending, reindex_whitelist, made_by, protected, project_id, parent_now, history_s, expires_at, history_from, spend_cap_usd";
/// What lookups read: [`COLS`] and where the cluster is loaded.
const READ_COLS: &str = "id, name, region, flavor, password, idle_timeout_s, max_in_flight, max_body_mb, destructive_requires_name, \
                         parent_id, parent_at, created_at, password_rotated_at, indices, docs, stored_bytes, owner, loaded_on, own_bytes, wake_at, restored_at, ip_allowlist, cors, browser_per_minute, inherit_pending, reindex_whitelist, made_by, protected, project_id, parent_now, history_s, expires_at, kept_bytes, history_from, spend_cap_usd, spend_capped_at, delete_began, delete_undone";
/// What deleted clusters' reads add to [`READ_COLS`].
const DELETED_COLS: &str = "deleted_name, deleted_at, purge_at, stored_as, name";

fn row(r: &Row) -> code_sql::Result<SearchCluster> {
    Ok(SearchCluster {
        id: r.get(0)?,
        name: r.get(1)?,
        region: r.get(2)?,
        flavor: r.get(3)?,
        password: r.get(4)?,
        idle_timeout_s: r.get(5)?,
        max_in_flight: r.get(6)?,
        max_body_mb: r.get(7)?,
        destructive_requires_name: r.get(8)?,
        parent_id: r.get(9)?,
        parent_at: r.get(10)?,
        created_at: r.get(11)?,
        password_rotated_at: r.get(12)?,
        indices: r.get(13)?,
        docs: r.get(14)?,
        stored_bytes: r.get(15)?,
        owner: r.get(16)?,
        loaded_on: r.get(17)?,
        own_bytes: r.get(18)?,
        wake_at: r.get(19)?,
        restored_at: r.get(20)?,
        // Unreadable, the cluster can't be looked up (and so can't be reached), never opened up.
        ip_allowlist: serde_json::from_str(&r.get::<_, String>(21)?).map_err(|e| code_sql::Error::Conversion(format!("ip_allowlist: {e}")))?,
        cors: match r.get::<_, Option<String>>(22)? {
            Some(j) => Some(serde_json::from_str(&j).map_err(|e| code_sql::Error::Conversion(format!("cors: {e}")))?),
            None => None,
        },
        browser_per_minute: r.get(23)?,
        inherit_pending: r.get(24)?,
        // Unreadable, nothing is whitelisted (reindex from remote refuses every host).
        reindex_whitelist: serde_json::from_str(&r.get::<_, String>(25)?).unwrap_or_default(),
        made_by: r.get(26)?,
        protected: r.get(27)?,
        project_id: r.get(28)?,
        parent_now: r.get(29)?,
        history_s: r.get(30)?,
        expires_at: r.get(31)?,
        kept_bytes: r.get(32)?,
        history_from: r.get(33)?,
        spend_cap_usd: r.get(34)?,
        spend_capped_at: r.get(35)?,
        delete_stopped: match r.get::<_, Option<i64>>(37)? {
            Some(shown_at) => Some(DeleteStopped { began_at: r.get(36)?, shown_at }),
            None => None,
        },
    })
}

fn deleted_row(r: &Row) -> code_sql::Result<DeletedCluster> {
    let mut c = row(r)?;
    // [`DELETED_COLS`] follow [`READ_COLS`]' 38 (0-37).
    c.name = r.get(38)?;
    c.loaded_on = None;
    c.wake_at = None;
    Ok(DeletedCluster { cluster: c, deleted_at: r.get(39)?, purge_at: r.get(40)?, stored_as: r.get(41)?, reserved: r.get(42)? })
}

/// What the catalog keeps of an index's query suggestions (`crate::suggestions`): its settings
/// as of the last look, when it's next due, and its last build.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SuggestionsRow {
    pub index: String,
    /// `search_es::query_suggestions::Config::to_json`.
    pub config: String,
    /// Milliseconds.
    pub due_at: i64,
    pub attempted_at: Option<i64>,
    pub built_at: Option<i64>,
    /// The concrete index the alias points at.
    pub built_index: Option<String>,
    pub count: i64,
    pub took_ms: i64,
    pub digest: Option<String>,
    /// Why the last attempt failed.
    pub error: Option<String>,
    /// The heaviest suggestions of the last build, as JSON (what the dashboard shows without
    /// waking the cluster).
    pub sample: String,
}

const SUGGESTION_COLS: &str = "idx, config, due_at, attempted_at, built_at, built_index, count, took_ms, digest, error, sample";

fn suggestions_row(r: &Row) -> code_sql::Result<SuggestionsRow> {
    suggestions_row_at(r, 0)
}

fn suggestions_row_at(r: &Row, o: usize) -> code_sql::Result<SuggestionsRow> {
    Ok(SuggestionsRow {
        index: r.get(o)?,
        config: r.get(o + 1)?,
        due_at: r.get(o + 2)?,
        attempted_at: r.get(o + 3)?,
        built_at: r.get(o + 4)?,
        built_index: r.get(o + 5)?,
        count: r.get(o + 6)?,
        took_ms: r.get(o + 7)?,
        digest: r.get(o + 8)?,
        error: r.get(o + 9)?,
        sample: r.get(o + 10)?,
    })
}

/// What the catalog keeps of a sleeping cluster's linked `roll_stream` connector
/// (`search_es::xpack::entsearch::sync::stream::Wake`), for the job-wake sweep (`crate::streams`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamWakeRow {
    pub connector: String,
    /// The stream's id.
    pub stream: String,
    pub topic: String,
    /// Who linked it: what the end offsets are read as.
    pub maker: String,
    /// The connector's cursor as the cluster left it (`p.o,…`); empty before its first read.
    pub cursor: String,
    /// `earliest` or `latest`.
    pub start: String,
    /// Its schedules' crons, as a JSON array.
    pub crons: String,
    /// When the sweep looks next (Unix ms); `None` while the cluster is loaded.
    pub due_at: Option<i64>,
    /// The ends (`p:end,…`) the cluster was last woken for, while its cursor hasn't moved since:
    /// the same ends never wake it again.
    pub woke_for: Option<String>,
    /// Looks refused (the maker lost read, the stream or topic is gone) or wakes that left the
    /// cursor where it was, in a row: each one doubles the wait before the next look
    /// ([`stream_wake_backoff`]).
    pub fails: i64,
}

const STREAM_WAKE_COLS: &str = "connector, stream, topic, maker, cursor, start, crons, due_at, woke_for, fails";

/// The longest a stream wake row's backoff waits (ms).
const STREAM_WAKE_BACKOFF_MAX_MS: i64 = 3_600_000;

/// How long a stream wake row waits after `fails` failures in a row: `first_ms`, doubling, at most
/// an hour.
pub fn stream_wake_backoff(first_ms: i64, fails: i64) -> i64 {
    let n = fails.clamp(1, 32) - 1;
    first_ms.max(1).saturating_mul(1i64 << n.min(30)).min(STREAM_WAKE_BACKOFF_MAX_MS)
}

fn stream_wake_row_at(r: &Row, o: usize) -> code_sql::Result<StreamWakeRow> {
    Ok(StreamWakeRow {
        connector: r.get(o)?,
        stream: r.get(o + 1)?,
        topic: r.get(o + 2)?,
        maker: r.get(o + 3)?,
        cursor: r.get(o + 4)?,
        start: r.get(o + 5)?,
        crons: r.get(o + 6)?,
        due_at: r.get(o + 7)?,
        woke_for: r.get(o + 8)?,
        fails: r.get(o + 9)?,
    })
}

/// One-minute buckets a cluster keeps: 24 hours.
pub const MINUTE_SLOTS: i64 = 1440;
/// One-hour buckets a cluster keeps: 14 days.
pub const HOUR_SLOTS: i64 = 336;

fn cors_json(cors: &Option<CorsSettings>) -> Option<String> {
    cors.as_ref().map(|c| serde_json::to_string(c).unwrap_or_else(|_| "null".into()))
}

/// One-hour analytics buckets an index keeps: 7 days.
pub const ANALYTICS_HOUR_SLOTS: i64 = 168;
/// One-day analytics buckets an index keeps: 30 days and the day in progress.
pub const ANALYTICS_DAY_SLOTS: i64 = 31;
/// Queries (and queries with no results) an hour's bucket keeps.
pub const ANALYTICS_HOUR_TOP: (usize, usize) = (100, 50);
/// Queries (and queries with no results) a day's bucket keeps.
pub const ANALYTICS_DAY_TOP: (usize, usize) = (300, 100);

/// The list sizes a bucket of `res` seconds keeps.
pub fn analytics_caps(res: i64) -> (usize, usize) {
    if res >= 86_400 { ANALYTICS_DAY_TOP } else { ANALYTICS_HOUR_TOP }
}

/// Queries a day's bucket keeps (document, position) cells for, the most searched: judgments
/// from clicks read the daily ring only, so the hourly ring keeps none.
pub const ANALYTICS_DAY_CELL_QUERIES: usize = 100;

/// The queries a ring of resolution `res` keeps cells for.
pub fn analytics_cell_queries(res: i64) -> usize {
    if res >= 86_400 { ANALYTICS_DAY_CELL_QUERIES } else { 0 }
}

/// The columns that say who may reach a cluster and how often: a branch starts with its parent's.
pub const REACH: [&str; 3] = ["ip_allowlist", "cors", "browser_per_minute"];

/// `columns` (some of [`REACH`]) as its parent's row has them, for the `SET` of an update of a branch.
fn from_parent(columns: &[&str]) -> String {
    let set: Vec<String> = columns.iter().map(|c| format!("{c} = (SELECT p.{c} FROM search_clusters p WHERE p.id = search_clusters.parent_id)")).collect();
    set.join(", ")
}

fn allowlist_json(rules: &[IpRule]) -> String {
    serde_json::to_string(rules).expect("rules serialize")
}

fn whitelist_json(patterns: &[String]) -> String {
    serde_json::to_string(patterns).expect("patterns serialize")
}

/// Seconds in the 30-day month the GB-month figures use (AWS bills storage per 730-hour month;
/// a 30-day month keeps `days / 30` exact in the dashboard).
pub const MONTH_SECONDS: f64 = 30.0 * 86_400.0;
const GIB: f64 = (1u64 << 30) as f64;

impl Store {
    /// `search.db` at `path` (a fresh Postgres schema instead when `code-sql`'s test database
    /// variable is set, so the tests run on both), clusters' passwords sealed with `sealer`.
    /// Passwords sealed with `former` are sealed again with `sealer` as it opens.
    pub fn open(path: &Path, sealer: Arc<Sealer>, former: Option<Arc<Sealer>>) -> anyhow::Result<Self> {
        Self::with_db(Db::open_or_test(&code_sql::Target::Sqlite(path.to_path_buf()), "search")?, sealer, former)
    }

    /// A catalog of its own in a temporary file, under a key of its own (tests; nodes of one
    /// process share it).
    pub fn memory() -> anyhow::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("roll-search-catalog-{}-{}-{n}", std::process::id(), crate::meter::now_ms()));
        std::fs::create_dir_all(&dir)?;
        Self::open(&dir.join("search.db"), crate::control::node_key(&dir)?, None)
    }

    /// The catalog every node of a fleet shares: schema `search` of the system database, its
    /// passwords sealed with the deployment's key (`sealer`), which every node has.
    pub fn postgres(url: &str, opts: code_sql::PgOptions, sealer: Arc<Sealer>) -> anyhow::Result<Self> {
        Self::with_db(Db::connect(url, "search", opts)?, sealer, None)
    }

    fn with_db(db: Db, sealer: Arc<Sealer>, former: Option<Arc<Sealer>>) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        db.add_column("search_clusters", "loaded_on", "TEXT")?;
        // Intervals before inference was metered had none.
        db.add_column("search_usage", "inference_ms", "INTEGER NOT NULL DEFAULT 0")?;
        // Intervals before provider tokens were metered had none.
        db.add_column("search_usage", "input_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("search_usage", "output_tokens", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("search_clusters", "own_bytes", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("search_clusters", "wake_at", "INTEGER")?;
        // Clusters made before owners stay the operator's (none).
        db.add_column("search_clusters", "owner", "TEXT")?;
        // Clusters made before allowlists are open, as they were.
        db.add_column("search_clusters", "ip_allowlist", "TEXT NOT NULL DEFAULT '[]'")?;
        // Clusters made before browser search have CORS off, as Elasticsearch does.
        db.add_column("search_clusters", "cors", "TEXT")?;
        db.add_column("search_clusters", "browser_per_minute", "INTEGER")?;
        // Branches made before marking aren't marked (`SearchCluster::inherit_pending`).
        db.add_column("search_clusters", "inherit_pending", "INTEGER NOT NULL DEFAULT 0")?;
        // Clusters made before it whitelist no remote, as Elasticsearch's default.
        db.add_column("search_clusters", "reindex_whitelist", "TEXT NOT NULL DEFAULT '[]'")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_clusters_owner ON search_clusters (owner, created_at)")?;
        // Who made a cluster in a workspace project (no owner), for their caps.
        db.add_column("search_clusters", "made_by", "TEXT")?;
        // Clusters from before members' roles reached them are protected (fail closed: no member
        // reached them then); a new one says ([`SearchCluster::protected`]).
        db.add_column("search_clusters", "protected", "INTEGER NOT NULL DEFAULT 1")?;
        // The project a cluster was handed to (rolld's homes; [`SearchCluster::tenant`]).
        db.add_column("search_clusters", "project_id", "TEXT")?;
        // Branches made before it aren't known to be copies made without `at` (`parent_now`).
        db.add_column("search_clusters", "parent_now", "INTEGER NOT NULL DEFAULT 0")?;
        // Clusters made before spend caps have none (`SearchCluster::spend_cap_usd`).
        db.add_column("search_clusters", "spend_cap_usd", "REAL")?;
        db.add_column("search_clusters", "spend_capped_at", "INTEGER")?;
        // Intervals before request CPU was metered had none: their requests were billed flat.
        db.add_column("search_usage", "request_cpu_ms", "INTEGER NOT NULL DEFAULT 0")?;
        // Each cluster's usage by UTC month, kept with every interval ([`Store::record_usage`]):
        // what a month's cost (spend caps, `month_cost_usd` alerts) reads in one row.
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_usage_months (cluster_id TEXT NOT NULL, month INTEGER NOT NULL, seconds INTEGER NOT NULL DEFAULT 0, byte_seconds REAL NOT NULL DEFAULT 0,
             requests INTEGER NOT NULL DEFAULT 0, inference_ms INTEGER NOT NULL DEFAULT 0, request_cpu_ms INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL DEFAULT 0,
             output_tokens INTEGER NOT NULL DEFAULT 0, peak_loaded_bytes INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (cluster_id, month))",
        )?;
        // Purged clusters whose usage stays (`GET /v1/search/usage` counts what they cost, for whom).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_purged (cluster_id TEXT PRIMARY KEY, name TEXT NOT NULL, owner TEXT, made_by TEXT, project_id TEXT, created_at INTEGER NOT NULL,
             deleted_at INTEGER, purged_at INTEGER NOT NULL)",
        )?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_purged_owner ON search_purged (owner, purged_at)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_purged_at ON search_purged (purged_at)")?;
        // Deleted clusters' names, held for the tenant that had them ([`NAME_HELD_S`]). Those deleted
        // before are read once, by the first node with this table, so a name let go stays free.
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_held_names (name TEXT PRIMARY KEY, cluster_id TEXT NOT NULL, tenant TEXT NOT NULL, held_until INTEGER NOT NULL)")?;
        // Clusters from before per-cluster windows keep the node's (`history_s` NULL); nothing
        // expired on its own; nothing kept beyond the latest commit points was counted.
        db.add_column("search_clusters", "history_s", "INTEGER")?;
        db.add_column("search_clusters", "expires_at", "INTEGER")?;
        db.add_column("search_clusters", "kept_bytes", "INTEGER NOT NULL DEFAULT 0")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_clusters_expires ON search_clusters (expires_at) WHERE expires_at IS NOT NULL")?;
        db.add_column("search_clusters", "history_from", "INTEGER")?;
        // A reset to a moment under way: when it began and the name of its undo copy, so what a
        // crash leaves of it is found ([`Store::stale_resets`]).
        db.add_column("search_clusters", "reset_started_at", "INTEGER")?;
        db.add_column("search_clusters", "reset_undo", "TEXT")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_clusters_resetting ON search_clusters (reset_started_at) WHERE reset_started_at IS NOT NULL")?;
        // Node settings every node of a fleet reads (the windows clusters had: `widen_history`).
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_node_settings (k TEXT PRIMARY KEY, v INTEGER NOT NULL)")?;
        // The month the monthly rollup started in (the first node with it records it; the others
        // read it): that month's rows aren't all in it, so its cost is summed from `search_usage`
        // (also what nodes without it write during a rolling upgrade). Later months read the rollup.
        let month = month_start(db.now_ms()? / 1000);
        db.write(|x| x.execute("INSERT INTO search_node_settings (k, v) VALUES ('usage_months_from', ?1) ON CONFLICT (k) DO NOTHING", params![month]).map(drop))?;
        let rollup_from: i64 = db.read(|x| x.query_row("SELECT v FROM search_node_settings WHERE k = 'usage_months_from'", params![], |r| r.get(0)))?;
        // Each node's history settings and when it last said so ([`Store::fleet_history`]).
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_node_history (node TEXT PRIMARY KEY, default_s INTEGER NOT NULL, max_s INTEGER NOT NULL, seen_at INTEGER NOT NULL)")?;
        // Hand-overs to a workspace project decided (a home set) and not done yet
        // ([`Store::owe_handover`]).
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_handovers (cluster_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, at INTEGER NOT NULL)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_clusters_made_by ON search_clusters (made_by) WHERE made_by IS NOT NULL")?;
        // Deleted clusters kept for restoring.
        db.add_column("search_clusters", "deleted_at", "INTEGER")?;
        db.add_column("search_clusters", "purge_at", "INTEGER")?;
        db.add_column("search_clusters", "deleted_name", "TEXT")?;
        db.add_column("search_clusters", "stored_as", "TEXT")?;
        db.add_column("search_clusters", "claim", "TEXT")?;
        db.add_column("search_clusters", "claimed_at", "INTEGER")?;
        db.add_column("search_clusters", "restored_at", "INTEGER")?;
        // When its delete began, and when it was shown again because that broke off.
        db.add_column("search_clusters", "delete_began", "INTEGER")?;
        db.add_column("search_clusters", "delete_undone", "INTEGER")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_clusters_purge ON search_clusters (purge_at) WHERE deleted_at IS NOT NULL")?;
        hold_names_from_before(&db)?;
        // Credentials revoked while their cluster was deleted, for its restore to revoke.
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_revokes (cluster_id TEXT NOT NULL, credential TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (cluster_id, credential))")?;
        // Remote clusters' credentials (`cluster.remote.<alias>.credentials`): a cross-cluster
        // API key of `target_id`, sealed, for cluster `cluster_id`'s remote `alias`.
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_remotes (cluster_id TEXT NOT NULL, alias TEXT NOT NULL, target_id TEXT NOT NULL, key_id TEXT NOT NULL, credentials TEXT NOT NULL, minted INTEGER NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (cluster_id, alias))",
        )?;
        // Who linked a remote (links made before hold only between clusters of one owner).
        db.add_column("search_remotes", "made_by", "TEXT")?;
        // Cross-cluster replication: what a leader granted its followers (`crate::follows`).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_follow_grants (leader_id TEXT NOT NULL, follower_id TEXT NOT NULL, index_uuid TEXT NOT NULL, key_id TEXT NOT NULL, expires_at INTEGER, created_at INTEGER NOT NULL, PRIMARY KEY (leader_id, follower_id, index_uuid))",
        )?;
        // Whether there is something new to look for (`crate::follows`, "The change number").
        db.add_column("search_follow_grants", "change", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("search_follow_grants", "raised_by", "INTEGER")?;
        // The web crawler's verified sites and unverified crawls (`crate::sites`).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_crawler_sites (cluster_id TEXT NOT NULL, site TEXT NOT NULL, owner TEXT NOT NULL, kind TEXT NOT NULL, token TEXT NOT NULL, status TEXT NOT NULL, error TEXT, failures INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, verified_at INTEGER, lapsed_at INTEGER, checked_at INTEGER, due_at INTEGER, claimed_at INTEGER, PRIMARY KEY (cluster_id, site))",
        )?;
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_site_crawls (owner TEXT NOT NULL, site TEXT NOT NULL, at INTEGER NOT NULL)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_site_crawls_by ON search_site_crawls (owner, site, at)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_crawler_sites_due ON search_crawler_sites (due_at)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_crawler_sites_owner ON search_crawler_sites (owner, site)")?;
        // A/B tests' counts per variant, since each started (`record_experiments`): totals, no
        // query text and no user; a conversion's value in thousandths.
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_experiments (cluster_id TEXT NOT NULL, app TEXT NOT NULL, experiment TEXT NOT NULL, variant TEXT NOT NULL, searches INTEGER NOT NULL, clicks INTEGER NOT NULL, conversions INTEGER NOT NULL, value_milli INTEGER NOT NULL, PRIMARY KEY (cluster_id, app, experiment, variant))",
        )?;
        // Trials whose first search found nothing, and every search's latency as a histogram
        // (`VariantStats::latency`, JSON).
        db.add_column("search_experiments", "no_hits", "INTEGER")?;
        db.add_column("search_experiments", "latency", "TEXT")?;
        // Health alerts (`crate::alerts`): rules with their state, and the outbox of what their
        // state changes and test sends owe (a test send has no `seq`).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_alert_rules (id TEXT PRIMARY KEY, cluster_id TEXT NOT NULL, name TEXT NOT NULL, metric TEXT NOT NULL, op TEXT NOT NULL, threshold REAL NOT NULL, window_s INTEGER NOT NULL, targets TEXT NOT NULL, made_by TEXT NOT NULL, created_at INTEGER NOT NULL, state TEXT NOT NULL, since INTEGER NOT NULL, value REAL, evaluated_at INTEGER, seq INTEGER NOT NULL)",
        )?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_alert_rules_cluster ON search_alert_rules (cluster_id)")?;
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_alert_deliveries (id TEXT PRIMARY KEY, rule_id TEXT NOT NULL, cluster_id TEXT NOT NULL, target INTEGER NOT NULL, event TEXT NOT NULL, seq INTEGER, payload TEXT NOT NULL, status TEXT NOT NULL, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL, last_status INTEGER, last_error TEXT, created_at INTEGER NOT NULL, delivered_at INTEGER, UNIQUE (rule_id, seq, target))",
        )?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_alert_deliveries_due ON search_alert_deliveries (status, next_at)")?;
        // The token of the worker holding a delivery: only it records the try.
        db.add_column("search_alert_deliveries", "claim", "TEXT")?;
        db.add_column("search_alert_rules", "maker_lost", "TEXT")?;
        // Whose the cluster is (its owner, or the cluster itself without one): claims are fair
        // between them.
        db.add_column("search_alert_deliveries", "tenant", "TEXT")?;
        // When each tenant's delivery was last claimed: the one served longest ago goes next.
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_alert_tenants (tenant TEXT PRIMARY KEY, served_at INTEGER NOT NULL)")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS search_alert_deliveries_rule ON search_alert_deliveries (rule_id, created_at)")?;
        // Exports to collectors (`crate::exports`): a cluster's targets, each with its headers
        // sealed, and each target's streams' read positions and state (`paused`: why the target
        // is; `held_cursor` and `held_records`: where a stream's refused batch ends, what a skip
        // moves past; `batch_limit`: the smaller batch size after a collector's 413).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_export_targets (cluster_id TEXT NOT NULL, name TEXT NOT NULL, url TEXT NOT NULL, exact INTEGER NOT NULL, headers TEXT, header_names TEXT NOT NULL, streams TEXT NOT NULL, made_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, test_asked INTEGER, test TEXT, paused TEXT, PRIMARY KEY (cluster_id, name))",
        )?;
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_export_target_streams (cluster_id TEXT NOT NULL, target TEXT NOT NULL, stream TEXT NOT NULL, cursor TEXT NOT NULL, state TEXT NOT NULL, error TEXT, error_at INTEGER, delivered_at INTEGER, failures INTEGER NOT NULL, retry_at INTEGER NOT NULL, running_until INTEGER NOT NULL, records INTEGER NOT NULL, bytes INTEGER NOT NULL, rejected INTEGER NOT NULL, held_cursor TEXT, held_records INTEGER, batch_limit INTEGER, PRIMARY KEY (cluster_id, target, stream))",
        )?;
        // How a target's batches are written (`json`, `protobuf`); NULL, a target set before
        // encodings or by a node of the version before: JSON.
        db.add_column("search_export_targets", "encoding", "TEXT")?;
        // A stream's rejected total that a collector's count drove past an integer before counts
        // were clamped (SQLite keeps such a sum as a real, which no read of the row takes): back
        // to the top of its range, so the export answers and its stream sends again. Matches
        // nothing on Postgres, where the sum fails instead.
        db.write(|x| x.execute("UPDATE search_export_target_streams SET rejected = 9223372036854775807 WHERE rejected > 9223372036854775807", params![]))?;
        // An export set before targets (one per cluster, `search_exports` and
        // `search_export_streams`) becomes the cluster's `default` target, positions, claims and
        // held batches kept (its headers' sealing is the default target's). Moved on every start,
        // so what a node of the version before writes during a rolling upgrade moves too: a row it
        // set after the move replaces the moved one (the newer `updated_at` wins), and its
        // streams keep the places already moved, adding any it turned on. Such a row is a change
        // as `set_export` makes one: streams it turned off lose their places, and the rest are
        // tried again at once.
        if db.has_column("search_exports", "cluster_id")? {
            db.add_column("search_exports", "paused", "TEXT")?;
            for c in ["held_cursor TEXT", "held_records INTEGER", "batch_limit INTEGER"] {
                let (name, decl) = c.split_once(' ').unwrap_or((c, ""));
                db.add_column("search_export_streams", name, decl)?;
            }
            db.write(|x| {
                let changed: Vec<(String, String)> = x.query(
                    "SELECT e.cluster_id, e.streams FROM search_exports e JOIN search_export_targets t ON t.cluster_id = e.cluster_id AND t.name = 'default' WHERE e.updated_at > t.updated_at",
                    params![],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                x.execute(
                    "INSERT INTO search_export_targets (cluster_id, name, url, exact, headers, header_names, streams, made_by, created_at, updated_at, test_asked, test, paused)
                     SELECT cluster_id, 'default', url, 0, headers, header_names, streams, made_by, created_at, updated_at, test_asked, test, paused FROM search_exports WHERE 1 = 1
                     ON CONFLICT (cluster_id, name) DO UPDATE SET url = excluded.url, exact = 0, headers = excluded.headers, header_names = excluded.header_names,
                       streams = excluded.streams, made_by = excluded.made_by, updated_at = excluded.updated_at, test_asked = excluded.test_asked, test = excluded.test, paused = excluded.paused
                     WHERE excluded.updated_at > search_export_targets.updated_at",
                    params![],
                )?;
                x.execute(
                    "INSERT INTO search_export_target_streams (cluster_id, target, stream, cursor, state, error, error_at, delivered_at, failures, retry_at, running_until, records, bytes, rejected, held_cursor, held_records, batch_limit)
                     SELECT cluster_id, 'default', signal, cursor, state, error, error_at, delivered_at, failures, retry_at, running_until, records, bytes, rejected, held_cursor, held_records, batch_limit FROM search_export_streams WHERE 1 = 1
                     ON CONFLICT (cluster_id, target, stream) DO NOTHING",
                    params![],
                )?;
                for (cid, streams) in changed {
                    let on: Vec<String> = serde_json::from_str(&streams).unwrap_or_default();
                    for s in crate::exports::Stream::ALL.into_iter().filter(|s| !on.is_empty() && !on.iter().any(|o| o == s.name())) {
                        x.execute("DELETE FROM search_export_target_streams WHERE cluster_id = ?1 AND target = 'default' AND stream = ?2", params![cid, s.name()])?;
                    }
                    x.execute("UPDATE search_export_target_streams SET retry_at = 0 WHERE cluster_id = ?1 AND target = 'default'", params![cid])?;
                }
                x.execute("DELETE FROM search_export_streams", params![])?;
                x.execute("DELETE FROM search_exports", params![])
            })?;
        }
        // Browser keys' usage, in the metrics' rings (`record_browser_usage`).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_browser_usage (cluster_id TEXT NOT NULL, key_id TEXT NOT NULL, res INTEGER NOT NULL, slot INTEGER NOT NULL, at INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY (cluster_id, key_id, res, slot))",
        )?;
        // Discover's saved searches (`crate::saved`): one view of the cluster under a name, its
        // spec the dashboard's (checked by `saved::check_spec`).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_saved_searches (cluster_id TEXT NOT NULL, id TEXT NOT NULL, name TEXT NOT NULL, spec TEXT NOT NULL, made_by TEXT, updated_by TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (cluster_id, id))",
        )?;
        db.ensure_schema("CREATE UNIQUE INDEX IF NOT EXISTS search_saved_searches_name ON search_saved_searches (cluster_id, name)")?;
        // Before tenants, every cluster without an owner (all of every project's) shared the key
        // `(no owner)`, and so one token per site: those verifications and counts go once, and
        // their clusters verify again under their own key ([`SearchCluster::tenant`]).
        db.migrate("search-crawler-sites-tenants", |c| {
            c.execute("DELETE FROM search_crawler_sites WHERE owner = '(no owner)'", params![])?;
            c.execute("DELETE FROM search_site_crawls WHERE owner = '(no owner)'", params![])?;
            Ok(())
        })?;
        // The reseal after a deployment-key rotation (`crate::reseal`): the catalog's cursor per
        // key, and which clusters' states were resealed under which key.
        db.ensure_schema("CREATE TABLE IF NOT EXISTS search_reseal (key TEXT PRIMARY KEY, value TEXT NOT NULL)")?;
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_reseal_clusters (cluster_id TEXT NOT NULL, key TEXT NOT NULL, resealed INTEGER NOT NULL, unopened INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (cluster_id, key))",
        )?;
        // Clusters whose reseal failed, and when each is tried next (backing off).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS search_reseal_failures (cluster_id TEXT NOT NULL, key TEXT NOT NULL, attempts INTEGER NOT NULL, retry_at INTEGER NOT NULL, PRIMARY KEY (cluster_id, key))",
        )?;
        // Catalogs written before `code-sql` lack nothing but may lack the index on parents
        // (created above); their extra columns (`seq`) and tables (`search_tombstones`) are unused.
        let store = Self { db, sealer, former, rollup_from };
        // Passwords an earlier version kept in the clear (it had no key, or wrote them before
        // sealing) or sealed with the former key, deleted clusters' too.
        let rows: Vec<(String, String)> = store.db.read(|x| x.query("SELECT id, password FROM search_clusters", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        let stale: Vec<_> = rows.into_iter().filter_map(|(id, stored)| Some((store.stale(&id, &stored)?, id, stored))).collect();
        let n = store.reseal(stale.iter().map(|(plain, id, stored)| (id.as_str(), plain.as_str(), stored.as_str())))?;
        if n > 0 {
            tracing::info!(clusters = n, "sealed clusters' passwords stored in the clear or under the former key");
        }
        Ok(store)
    }

    /// The password of cluster `id` if its row keeps it (`stored`) other than sealed with
    /// [`Store::sealer`]: in the clear, or sealed with the former key.
    fn stale(&self, id: &str, stored: &str) -> Option<String> {
        if !is_sealed(stored) {
            return Some(stored.to_string());
        }
        if self.sealer.open_text(&password_kind(id), stored).is_some() {
            return None;
        }
        self.former.as_ref()?.open_text(&password_kind(id), stored)
    }

    /// Seals the passwords of `rows` (id, password, what its row held when read) with
    /// [`Store::sealer`], only where a row still holds what was read (a rotation since keeps its
    /// own), in one write that leaves nothing of what they held in the file
    /// (`Db::write_erasing`; on Postgres an ordinary write). How many it sealed.
    fn reseal<'a>(&self, rows: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> anyhow::Result<usize> {
        let sealed: Vec<(&str, String, &str)> = rows.into_iter().map(|(id, plain, stored)| (id, self.sealer.seal_text(&password_kind(id), plain), stored)).collect();
        if sealed.is_empty() {
            return Ok(0);
        }
        Ok(self.db.write_erasing(|x| {
            let mut n = 0;
            for (id, sealed, stored) in &sealed {
                n += x.execute("UPDATE search_clusters SET password = ?2 WHERE id = ?1 AND password = ?3", params![id, sealed, stored])?;
            }
            Ok::<_, code_sql::Error>(n)
        })?)
    }

    /// `c`'s password as its row keeps it.
    fn stored_password(&self, c: &SearchCluster) -> String {
        self.sealer.seal_text(&password_kind(&c.id), &c.password)
    }

    /// Opens the passwords of clusters just read. A row still holding its password in the clear
    /// (a node of an older version wrote it since this one opened) is sealed as at open
    /// ([`Store::reseal`]). A sealed password this node can't open (another key) fails the read,
    /// naming the cluster, never the value.
    fn reveal<'a>(&self, clusters: impl IntoIterator<Item = &'a mut SearchCluster>) -> anyhow::Result<()> {
        let mut legacy = Vec::new();
        for c in clusters {
            if is_sealed(&c.password)
                && let Some(plain) = self.sealer.open_text(&password_kind(&c.id), &c.password)
            {
                c.password = plain;
                continue;
            }
            let Some(plain) = self.stale(&c.id, &c.password) else {
                anyhow::bail!("cluster {}'s password is sealed under another key than this node's (ROLL_SECRET_KEY, or without it the node's own key, changed)", c.id);
            };
            legacy.push((c.id.clone(), plain.clone(), std::mem::replace(&mut c.password, plain)));
        }
        if let Err(e) = self.reseal(legacy.iter().map(|(id, plain, stored)| (id.as_str(), plain.as_str(), stored.as_str()))) {
            tracing::warn!(clusters = legacy.len(), error = %e, "sealing clusters' passwords failed: they stay in the clear until read again");
        }
        Ok(())
    }

    /// Inserts a new cluster, unless its name (or id) is taken or its owner is at a cap. The
    /// owner's clusters are counted in the insert's own transaction (SQLite's one writer;
    /// Postgres `SERIALIZABLE`, which re-runs one of two racing creates), so two creates at the
    /// cap can't both pass.
    pub async fn insert(&self, c: &SearchCluster, caps: Caps) -> anyhow::Result<Inserted> {
        self.insert_by(c, &held_for(c), caps).await
    }

    /// [`Store::insert`] for `by`: the project and the person it's made for ([`OPERATORS`]: the
    /// operator), who may take a name again that's held for one of them.
    pub(crate) async fn insert_by(&self, c: &SearchCluster, by: &[String], caps: Caps) -> anyhow::Result<Inserted> {
        self.insert_row(c, by, caps, None, &[])
    }

    /// [`Store::insert_by`] for a whole copy of its parent: who may reach it is the parent's as it is
    /// now ([`REACH`]), not as it was before the copy.
    pub(crate) async fn insert_copy(&self, c: &SearchCluster, by: &[String], caps: Caps) -> anyhow::Result<Inserted> {
        self.insert_row(c, by, caps, None, &REACH)
    }

    /// [`Store::insert_by`] for a branch that is still to be copied: the row has the name, hidden from
    /// lookups under `claim` (made at `now`) until [`Store::finish_making`]. It doesn't count toward
    /// its owner's caps before that, so they're checked again there. A name held for them stays held
    /// until then too, so a branch that isn't finished gives it to nobody else.
    pub(crate) async fn insert_making(&self, c: &SearchCluster, by: &[String], caps: Caps, claim: &str, now: i64) -> anyhow::Result<Inserted> {
        self.insert_row(c, by, caps, Some((claim, now)), &[])
    }

    fn insert_row(&self, c: &SearchCluster, by: &[String], caps: Caps, making: Option<(&str, i64)>, parents: &[&str]) -> anyhow::Result<Inserted> {
        let password = self.stored_password(c);
        let now = crate::meter::now_ms() / 1000;
        let r = self.db.write(|x| {
            if name_held(x, &c.name, by, None, now)? {
                return Ok(Inserted::Taken);
            }
            if let Some(owner) = c.counted_toward()
                && let Some(over) = over_caps(x, owner, c.idle_timeout_s, caps)?
            {
                return Ok(Inserted::Over(over));
            }
            x.execute(
                &format!("INSERT INTO search_clusters ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30)"),
                params![
                    c.id,
                    c.name,
                    c.region,
                    c.flavor,
                    password,
                    c.idle_timeout_s,
                    c.max_in_flight,
                    c.max_body_mb,
                    c.destructive_requires_name,
                    c.parent_id,
                    c.parent_at,
                    c.created_at,
                    c.password_rotated_at,
                    c.indices,
                    c.docs,
                    c.stored_bytes,
                    c.owner,
                    allowlist_json(&c.ip_allowlist),
                    cors_json(&c.cors),
                    c.browser_per_minute,
                    c.inherit_pending,
                    whitelist_json(&c.reindex_whitelist),
                    c.made_by,
                    c.protected,
                    c.project_id,
                    c.parent_now,
                    c.history_s,
                    c.expires_at,
                    c.history_from,
                    c.spend_cap_usd
                ],
            )?;
            if let Some((claim, now)) = making {
                x.execute("UPDATE search_clusters SET deleting = 1, claim = ?2, claimed_at = ?3, stored_as = name WHERE id = ?1", params![c.id, claim, now])?;
            } else {
                x.execute("DELETE FROM search_held_names WHERE name = ?1", params![c.name])?;
            }
            if !parents.is_empty() {
                x.execute(&format!("UPDATE search_clusters SET {} WHERE id = ?1", from_parent(parents)), params![c.id])?;
            }
            Ok::<_, code_sql::Error>(Inserted::Yes)
        });
        match r {
            Err(e) if e.is_unique_violation() => Ok(Inserted::Taken),
            r => Ok(r?),
        }
    }

    /// Whether `name` is held for someone who isn't one of `by` ([`Store::insert_by`]).
    pub(crate) async fn name_held(&self, name: &str, by: &[String]) -> anyhow::Result<bool> {
        let now = crate::meter::now_ms() / 1000;
        Ok(self.db.read(|x| name_held(x, name, by, None, now))?)
    }

    /// Lets go of a deleted cluster's name; `false` when it wasn't held.
    pub(crate) async fn free_name(&self, name: &str) -> anyhow::Result<bool> {
        let now = crate::meter::now_ms() / 1000;
        Ok(self.db.write(|x| x.execute("DELETE FROM search_held_names WHERE name = ?1 AND held_until > ?2", params![name, now]))? > 0)
    }

    /// Whether one more cluster of `owner` (`idle_timeout_s`: its setting) is past one of `caps`,
    /// as [`Store::insert`] counts it. Only a quick refusal before work an insert would undo: the
    /// insert's own count decides.
    pub async fn check_caps(&self, owner: &str, idle_timeout_s: i64, caps: Caps) -> anyhow::Result<Option<Over>> {
        Ok(self.db.read(|x| over_caps(x, owner, idle_timeout_s, caps))?)
    }

    /// Saves the settings and the password (not the metering figures: see [`Store::set_stats`]).
    /// Making an owned cluster always-on checks `caps.always_on` in the same transaction.
    pub async fn update(&self, c: &SearchCluster, caps: Caps) -> anyhow::Result<Result<(), Over>> {
        let password = self.stored_password(c);
        Ok(self.db.write(|x| {
            if let Some(owner) = c.counted_toward()
                && let Some(over) = over_always_on(x, owner, Some(&c.id), c.idle_timeout_s, caps)?
            {
                return Ok(Err(over));
            }
            x.execute(
                "UPDATE search_clusters SET flavor = ?2, password = ?3, idle_timeout_s = ?4, max_in_flight = ?5, max_body_mb = ?6,
                 destructive_requires_name = ?7, password_rotated_at = ?8, ip_allowlist = ?9, cors = ?10, browser_per_minute = ?11, reindex_whitelist = ?12, protected = ?13, history_s = ?14, expires_at = ?15,
                 history_from = CASE WHEN CAST(?16 AS BIGINT) IS NULL THEN history_from WHEN history_from IS NULL OR history_from < ?16 THEN ?16 ELSE history_from END,
                 spend_cap_usd = ?17 WHERE id = ?1",
                params![
                    c.id,
                    c.flavor,
                    password,
                    c.idle_timeout_s,
                    c.max_in_flight,
                    c.max_body_mb,
                    c.destructive_requires_name,
                    c.password_rotated_at,
                    allowlist_json(&c.ip_allowlist),
                    cors_json(&c.cors),
                    c.browser_per_minute,
                    whitelist_json(&c.reindex_whitelist),
                    c.protected,
                    c.history_s,
                    c.expires_at,
                    c.history_from,
                    c.spend_cap_usd
                ],
            )?;
            Ok::<_, code_sql::Error>(Ok(()))
        })?)
    }

    /// A cluster's id from its id or name, synchronously (roll's access rules resolve resources
    /// on blocking threads). A deleted cluster kept for restoring resolves by its id only (its
    /// restore route names it).
    pub fn id_of(&self, id_or_name: &str) -> anyhow::Result<Option<String>> {
        Ok(self.db.read(|x| {
            x.query_row(&format!("SELECT id FROM search_clusters WHERE (id = ?1 AND deleting = 0) OR (name = ?1 AND {LIVE}) ORDER BY id = ?1 DESC LIMIT 1"), params![id_or_name], |r| r.get(0)).optional()
        })?)
    }

    /// Whether the cluster of this id or name is there, synchronously: a deleted one kept for
    /// restoring isn't ([`Store::id_of`] still answers it).
    pub fn is_live(&self, id_or_name: &str) -> anyhow::Result<bool> {
        Ok(self.db.read(|x| x.query_row(&format!("SELECT 1 FROM search_clusters WHERE (id = ?1 OR name = ?1) AND {LIVE} LIMIT 1"), params![id_or_name], |r| r.get::<_, i64>(0)).optional())?.is_some())
    }

    /// Record the workspace project cluster `id` was handed to (`None`: it has no home there any
    /// more), when that changed: the key its tenant's verifications and limits go by
    /// ([`SearchCluster::tenant`]). Whether it wrote.
    pub fn set_project(&self, id: &str, project: Option<&str>) -> anyhow::Result<bool> {
        // Read first: the homes pass asks for every home, and nearly all are recorded already.
        let now: Option<Option<String>> = self.db.read(|x| x.query_row("SELECT project_id FROM search_clusters WHERE id = ?1", params![id], |r| r.get(0)).optional())?;
        if now.is_none_or(|p| p.as_deref() == project) {
            return Ok(false);
        }
        Ok(self.db.write(|x| x.execute("UPDATE search_clusters SET project_id = ?2 WHERE id = ?1 AND COALESCE(project_id, '') <> COALESCE(?2, '')", params![id, project]))? > 0)
    }

    /// Whether cluster `id` is protected ([`SearchCluster::protected`]), synchronously (roll's
    /// access rules): `None` when there is no such cluster (live or kept for restoring).
    pub fn protected_of(&self, id: &str) -> anyhow::Result<Option<bool>> {
        Ok(self.db.read(|x| x.query_row("SELECT protected FROM search_clusters WHERE id = ?1 AND deleting = 0", params![id], |r| r.get(0)).optional())?)
    }

    /// Whose cluster `id_or_name` is, synchronously (rolld's workspace owners): `None` when there
    /// is no such cluster, `Some(None)` for the operator's.
    pub fn owner_of(&self, id_or_name: &str) -> anyhow::Result<Option<Option<String>>> {
        Ok(self.db.read(|x| {
            x.query_row(&format!("SELECT owner FROM search_clusters WHERE (id = ?1 OR name = ?1) AND {LIVE} ORDER BY id = ?1 DESC LIMIT 1"), params![id_or_name], |r| r.get(0)).optional()
        })?)
    }

    /// The ids of the clusters the signed-in person `owner` owns, synchronously (roll's access rules:
    /// a person's own clusters are theirs, whatever their projects): live ones, and deleted ones
    /// kept for restoring.
    pub fn owned_ids(&self, owner: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.db.read(|x| x.query("SELECT id FROM search_clusters WHERE owner = ?1 AND deleting = 0", params![owner], |r| r.get(0)))?)
    }

    /// Whose cluster `id` is, when it was made and when it was last restored (Unix seconds), live
    /// or kept for restoring, synchronously (rolld's workspace pass): `None` when there's no such
    /// cluster, an owner of `None` for one that has none.
    pub fn owner_and_made(&self, id: &str) -> anyhow::Result<Option<OwnerAndMade>> {
        Ok(self.db.read(|x| {
            x.query_row("SELECT owner, created_at, restored_at FROM search_clusters WHERE id = ?1 AND deleting = 0", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()
        })?)
    }

    /// Cluster `id` (live or kept for restoring) is its workspace project's from now on (it got a
    /// home there): its owner becomes who made it (`made_by`, for their caps), and it has no
    /// owner, so leaving the project ends their access. Synchronously (the workspace's
    /// `on_homed`). Whether it had an owner to hand over.
    pub fn disown(&self, id: &str) -> anyhow::Result<bool> {
        let n = self.db.write(|x| {
            let n = x.execute("UPDATE search_clusters SET made_by = COALESCE(made_by, owner), owner = NULL WHERE id = ?1 AND owner IS NOT NULL", params![id])?;
            // Owed no more.
            x.execute("DELETE FROM search_handovers WHERE cluster_id = ?1", params![id])?;
            Ok::<_, code_sql::Error>(n)
        })?;
        Ok(n > 0)
    }

    /// Cluster `id` is owed to workspace project `project` (its home was set there): recorded
    /// before [`Store::disown`] does it, which clears it, so a hand-over that fails is done later
    /// (rolld's homes pass) rather than forgotten. Synchronously.
    pub fn owe_handover(&self, id: &str, project: &str) -> anyhow::Result<()> {
        let at = crate::meter::now_ms();
        self.db.write(|x| {
            x.execute(
                "INSERT INTO search_handovers (cluster_id, project_id, at) VALUES (?1, ?2, ?3) ON CONFLICT (cluster_id) DO UPDATE SET project_id = excluded.project_id, at = excluded.at",
                params![id, project, at],
            )
        })?;
        Ok(())
    }

    /// The project cluster `id` is owed to, if a hand-over was decided and isn't done. Synchronously.
    pub fn owed_handover(&self, id: &str) -> anyhow::Result<Option<String>> {
        Ok(self.db.read(|x| x.query_row("SELECT project_id FROM search_handovers WHERE cluster_id = ?1", params![id], |r| r.get(0)).optional())?)
    }

    /// Whether `id` is a cluster's id in any state (live, being deleted, kept for restoring).
    /// Synchronously.
    pub fn is_cluster_id(&self, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.read(|x| x.query_row("SELECT 1 FROM search_clusters WHERE id = ?1", params![id], |r| r.get::<_, i64>(0)).optional())?.is_some())
    }

    async fn one(&self, filter: &str, arg: &str) -> anyhow::Result<Option<SearchCluster>> {
        let mut c = self.db.read(|x| x.query_row(&format!("SELECT {READ_COLS} FROM search_clusters WHERE {filter} = ?1 AND {LIVE}"), params![arg], row).optional())?;
        self.reveal(c.iter_mut())?;
        Ok(c)
    }

    pub async fn get(&self, id: &str) -> anyhow::Result<Option<SearchCluster>> {
        self.one("id", id).await
    }

    /// The name of cluster `id` while it isn't deleted, a delete in flight included (lookups by
    /// [`Store::get`] don't see one).
    pub async fn live_name(&self, id: &str) -> anyhow::Result<Option<String>> {
        Ok(self.db.read(|x| x.query_row("SELECT name FROM search_clusters WHERE id = ?1 AND deleted_at IS NULL", params![id], |r| r.get(0)).optional())?)
    }

    /// The cluster named `name`, unless it is being deleted.
    pub async fn by_name(&self, name: &str) -> anyhow::Result<Option<SearchCluster>> {
        self.one("name", name).await
    }

    async fn many(&self, filter: &str, arg: Option<&str>) -> anyhow::Result<Vec<SearchCluster>> {
        let sql = format!("SELECT {READ_COLS} FROM search_clusters WHERE {LIVE} {filter} ORDER BY created_at, rowid");
        let mut v = self.db.read(|x| match arg {
            Some(a) => x.query(&sql, params![a], row),
            None => x.query(&sql, params![], row),
        })?;
        self.reveal(v.iter_mut())?;
        Ok(v)
    }

    pub async fn list(&self) -> anyhow::Result<Vec<SearchCluster>> {
        self.many("", None).await
    }

    /// The clusters of the signed-in person `owner` (what [`Caps`] counts).
    pub async fn list_owned(&self, owner: &str) -> anyhow::Result<Vec<SearchCluster>> {
        self.many(&format!("AND {OWNED}"), Some(owner)).await
    }

    /// Clusters that never unload (`idle_timeout_s` 0), through a partial index: what every node
    /// of a fleet polls, so it stays cheap however large the catalog grows.
    pub async fn always_on(&self) -> anyhow::Result<Vec<SearchCluster>> {
        self.many("AND idle_timeout_s = 0", None).await
    }

    /// Clusters with a spend cap, or still capped by one just removed: what each metering pass
    /// checks (`Control::enforce_spend_caps`).
    pub async fn spend_capped(&self) -> anyhow::Result<Vec<SearchCluster>> {
        self.many("AND (spend_cap_usd IS NOT NULL OR spend_capped_at IS NOT NULL)", None).await
    }

    /// Sets when cluster `id` reached its spend cap (`None`: it's under it), only if it still says
    /// `was` and its cap is still `cap`, the one it was judged against: two passes judging the same
    /// month write it once, and a pass that read a cap since changed writes nothing (the next
    /// judges the new one). Whether it changed.
    pub async fn set_spend_capped(&self, id: &str, cap: Option<f64>, was: Option<i64>, to: Option<i64>) -> anyhow::Result<bool> {
        // Placeholders are numbered with no gap: Postgres can't type a parameter no clause uses
        // (42P18), so a cap reached for the first time (`was` none) was never written there.
        let was_is = if was.is_some() { "spend_capped_at = ?3" } else { "spend_capped_at IS NULL" };
        let cap_is = match (cap, was) {
            (None, _) => "spend_cap_usd IS NULL",
            (Some(_), Some(_)) => "spend_cap_usd = ?4",
            (Some(_), None) => "spend_cap_usd = ?3",
        };
        let sql = format!("UPDATE search_clusters SET spend_capped_at = ?2 WHERE id = ?1 AND {was_is} AND {cap_is}");
        Ok(self.db.write(|x| match (was, cap) {
            (Some(w), Some(c)) => x.execute(&sql, params![id, to, w, c]),
            (Some(w), None) => x.execute(&sql, params![id, to, w]),
            (None, Some(c)) => x.execute(&sql, params![id, to, c]),
            (None, None) => x.execute(&sql, params![id, to]),
        })? == 1)
    }

    /// Totals of the UTC month that starts at `month` (Unix seconds, [`month_start`]) up to `now`,
    /// from the monthly rollup: one row and the storage changes, however busy the month was.
    pub async fn month_totals(&self, id: &str, month: i64, now: i64) -> anyhow::Result<UsageTotals> {
        // The month the rollup started in isn't all in it: summed from every interval (one
        // cluster's, through its index).
        if month <= self.rollup_from {
            return self.usage_since(id, month, now).await;
        }
        type Row = (i64, f64, i64, i64, i64, i64, i64, i64);
        let r: Option<Row> = self.db.read(|x| {
            x.query_row(
                "SELECT seconds, byte_seconds, requests, peak_loaded_bytes, inference_ms, request_cpu_ms, input_tokens, output_tokens FROM search_usage_months WHERE cluster_id = ?1 AND month = ?2",
                params![id, month],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .optional()
        })?;
        let (seconds, byte_seconds, requests, peak, inference_ms, request_cpu_ms, input_tokens, output_tokens) = r.unwrap_or_default();
        Ok(UsageTotals {
            loaded_seconds: seconds,
            loaded_gib_hours: byte_seconds / GIB / 3600.0,
            requests,
            peak_loaded_bytes: peak,
            inference_cpu_seconds: inference_ms as f64 / 1000.0,
            request_cpu_seconds: request_cpu_ms as f64 / 1000.0,
            input_tokens,
            output_tokens,
            stored_gib_months: self.storage_byte_seconds(id, month, now).await? / GIB / MONTH_SECONDS,
        })
    }

    /// Purged clusters (their usage kept), `owner`'s only when given.
    /// purged at `since` (Unix seconds) or later: one purged before costs nothing after it.
    pub async fn purged(&self, owner: Option<&str>, since: i64) -> anyhow::Result<Vec<Purged>> {
        let sql = format!(
            "SELECT cluster_id, name, owner, made_by, project_id, created_at, deleted_at, purged_at FROM search_purged WHERE purged_at >= ?1 {} ORDER BY purged_at",
            if owner.is_some() { "AND owner = ?2" } else { "" }
        );
        let row = |r: &Row| Ok(Purged { id: r.get(0)?, name: r.get(1)?, owner: r.get(2)?, made_by: r.get(3)?, project_id: r.get(4)?, created_at: r.get(5)?, deleted_at: r.get(6)?, purged_at: r.get(7)? });
        Ok(self.db.read(|x| match owner {
            Some(o) => x.query(&sql, params![since, o], row),
            None => x.query(&sql, params![since], row),
        })?)
    }

    /// Live clusters whose `expires_at` passed by `now` (Unix seconds): reset undo copies.
    /// A page at a time, after `after` (`expires_at`, id) in that order, so ones that keep failing
    /// never hold the rest back.
    pub async fn expired(&self, now: i64, after: Option<(i64, &str)>) -> anyhow::Result<Vec<SearchCluster>> {
        let (t, id) = after.unwrap_or((i64::MIN, ""));
        let sql = format!(
            "SELECT {READ_COLS} FROM search_clusters WHERE {LIVE} AND expires_at IS NOT NULL AND expires_at <= ?1 AND (expires_at > ?2 OR (expires_at = ?2 AND id > ?3)) ORDER BY expires_at, id LIMIT 100"
        );
        let mut v = self.db.read(|x| x.query(&sql, params![now, t, id], row))?;
        self.reveal(v.iter_mut())?;
        Ok(v)
    }

    /// Marks a reset to a moment of cluster `id` under way: when it began (Unix ms, which also
    /// names its point-in-time copy) and its undo copy's name, before anything is made.
    pub async fn set_reset_marker(&self, id: &str, started_ms: i64, undo: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET reset_started_at = ?2, reset_undo = ?3 WHERE id = ?1", params![id, started_ms, undo]).map(drop))?;
        Ok(())
    }

    /// Unmarks the reset of cluster `id` that began at `started_ms`, only if that is still its
    /// mark (a newer reset's isn't touched). Returns whether it did.
    pub async fn clear_reset_marker(&self, id: &str, started_ms: i64) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| x.execute("UPDATE search_clusters SET reset_started_at = NULL, reset_undo = NULL WHERE id = ?1 AND reset_started_at = ?2", params![id, started_ms]))? == 1)
    }

    /// The reset mark of cluster `id` ([`Store::set_reset_marker`]): when it began (ms) and its
    /// undo copy's name. Deleted rows included.
    pub async fn reset_marker(&self, id: &str) -> anyhow::Result<Option<(i64, Option<String>)>> {
        Ok(self.db.read(|x| {
            x.query_row("SELECT reset_started_at, reset_undo FROM search_clusters WHERE id = ?1 AND reset_started_at IS NOT NULL", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
        })?)
    }

    /// Clusters whose reset to a moment began before `before_ms` and never finished (what a crash
    /// midway left), with when each began: a page at a time after `after` (began, id), in that
    /// order, so ones whose clean-up keeps failing never hold the rest back.
    pub async fn stale_resets(&self, before_ms: i64, after: Option<(i64, &str)>) -> anyhow::Result<Vec<(String, i64)>> {
        let (t, id) = after.unwrap_or((i64::MIN, ""));
        Ok(self.db.read(|x| {
            x.query(
                "SELECT id, reset_started_at FROM search_clusters WHERE reset_started_at IS NOT NULL AND reset_started_at < ?1 AND (reset_started_at > ?2 OR (reset_started_at = ?2 AND id > ?3)) ORDER BY reset_started_at, id LIMIT 100",
                params![before_ms, t, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })?)
    }

    /// Whether a live or deleted cluster row is named `name` (a deleted one by its kept name too).
    pub async fn name_in_use(&self, name: &str) -> anyhow::Result<bool> {
        Ok(self.db.read(|x| x.query_row("SELECT 1 FROM search_clusters WHERE name = ?1 OR deleted_name = ?1 LIMIT 1", params![name], |r| r.get::<_, i64>(0)).optional())?.is_some())
    }

    /// Node `node` starts with history settings `default` and `max` (seconds). Against what the
    /// fleet kept until now (the largest settings of the newest records: those within `fresh_s`
    /// of the latest, this node's own from before included), every cluster whose window grows
    /// keeps history only from `now` less its old window plus `lag` (`history_from`): a shorter
    /// one pruned the rest, and other nodes go on pruning by it until they read the new (`lag` is
    /// how long that takes). The newest records, not merely fresh ones: after an outage the last
    /// settings the fleet ran with still bound it, never a node long gone. With nothing recorded
    /// (this code's first start on the catalog: #1559's single record, else nothing), every live
    /// cluster keeps history from `now`. Records the node's settings ([`Store::fleet_history`])
    /// and forgets records a month older than the newest. Returns how many clusters it bounded.
    pub async fn widen_history(&self, node: &str, default: i64, max: i64, now: i64, lag: i64, fresh_s: i64) -> anyhow::Result<usize> {
        Ok(self.db.write(|x| {
            let newest: Option<i64> = x.query_row("SELECT MAX(seen_at) FROM search_node_history", params![], |r| r.get(0))?;
            let known: Option<(i64, i64)> = match newest {
                Some(t) => x.query_row(
                    "SELECT MAX(default_s), MAX(max_s) FROM search_node_history WHERE seen_at >= ?1",
                    params![t - fresh_s],
                    |r| Ok(r.get::<_, Option<i64>>(0)?.zip(r.get::<_, Option<i64>>(1)?)),
                )?,
                // #1559's single record, before nodes recorded their own.
                None => {
                    let get = |k: &str| x.query_row("SELECT v FROM search_node_settings WHERE k = ?1", params![k], |r| r.get::<_, i64>(0)).optional();
                    get("history_default_s")?.zip(get("history_max_s")?)
                }
            };
            if let Some(t) = newest {
                x.execute("DELETE FROM search_node_history WHERE seen_at < ?1", params![t - (30 * 86_400).max(fresh_s)])?;
            }
            x.execute(
                "INSERT INTO search_node_history (node, default_s, max_s, seen_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (node) DO UPDATE SET default_s = ?2, max_s = ?3, seen_at = ?4",
                params![node, default, max, now],
            )?;
            let Some((old_default, old_max)) = known else {
                let n = x.execute(
                    &format!("UPDATE search_clusters SET history_from = ?1 WHERE {LIVE} AND (history_from IS NULL OR history_from < ?1)"),
                    params![now],
                )?;
                return Ok::<_, code_sql::Error>(n);
            };
            // Every node keeps the largest: what the fleet keeps by from now on.
            let (new_default, new_max) = (default.max(old_default), max.max(old_max));
            if new_default <= old_default && new_max <= old_max {
                return Ok(0);
            }
            let rows: Vec<(String, Option<i64>, Option<i64>)> =
                x.query(&format!("SELECT id, history_s, history_from FROM search_clusters WHERE {LIVE}"), params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut n = 0;
            for (id, h, from) in rows {
                let was = h.unwrap_or(old_default).clamp(0, old_max);
                let is = h.unwrap_or(new_default).clamp(0, new_max);
                if is > was {
                    let floor = (now - was + lag).min(now).max(from.unwrap_or(i64::MIN));
                    x.execute("UPDATE search_clusters SET history_from = ?2 WHERE id = ?1", params![id, floor])?;
                    n += 1;
                }
            }
            Ok(n)
        })?)
    }

    /// Node `node` is still up with these history settings (seconds): recorded as of `now`.
    /// Returns the largest settings of every node seen since `fresh_after` (itself included):
    /// what every node keeps by, so one still on a shorter configuration never prunes history
    /// another node promised. A node that left drops out once its record is older.
    pub async fn fleet_history(&self, node: &str, default: i64, max: i64, now: i64, fresh_after: i64) -> anyhow::Result<(i64, i64)> {
        Ok(self.db.write(|x| {
            x.execute(
                "INSERT INTO search_node_history (node, default_s, max_s, seen_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (node) DO UPDATE SET default_s = ?2, max_s = ?3, seen_at = ?4",
                params![node, default, max, now],
            )?;
            let fleet: Option<(i64, i64)> = x
                .query_row("SELECT MAX(default_s), MAX(max_s) FROM search_node_history WHERE seen_at >= ?1", params![fresh_after], |r| Ok(r.get::<_, Option<i64>>(0)?.zip(r.get::<_, Option<i64>>(1)?)))?;
            Ok::<_, code_sql::Error>(fleet.map_or((default, max), |(d, m)| (d.max(default), m.max(max))))
        })?)
    }

    /// Every live cluster's name and own window (`history_s`; `None`: the node's): what garbage
    /// collection keeps of each one's history.
    pub async fn history_windows(&self) -> anyhow::Result<Vec<(String, Option<i64>)>> {
        Ok(self.db.read(|x| x.query(&format!("SELECT name, history_s FROM search_clusters WHERE {LIVE}"), params![], |r| Ok((r.get(0)?, r.get(1)?))))?)
    }

    /// Clusters branched from `id`.
    pub async fn children(&self, id: &str) -> anyhow::Result<Vec<SearchCluster>> {
        self.many("AND parent_id = ?1", Some(id)).await
    }

    /// Records that cluster `name` is loaded on `node` (`Some`), or no longer there (`None`:
    /// cleared only if it still names `me`, so a late unload never erases the next owner's).
    pub async fn set_loaded_on(&self, name: &str, node: Option<&str>, me: &str) -> anyhow::Result<()> {
        self.db.write(|x| match node {
            Some(n) => x.execute("UPDATE search_clusters SET loaded_on = ?2 WHERE name = ?1", params![name, n]),
            None => x.execute("UPDATE search_clusters SET loaded_on = NULL WHERE name = ?1 AND loaded_on = ?2", params![name, me]),
        })?;
        Ok(())
    }

    /// Sets or clears [`SearchCluster::inherit_pending`].
    pub async fn set_inherit_pending(&self, name: &str, pending: bool) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET inherit_pending = ?2 WHERE name = ?1", params![name, pending]))?;
        Ok(())
    }

    /// When cluster `name` must load again to run a background job that comes due (Unix ms;
    /// `None`: no job, or it is loaded and its scheduler runs them).
    pub async fn set_wake_at(&self, name: &str, at: Option<i64>) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET wake_at = ?2 WHERE name = ?1", params![name, at]))?;
        Ok(())
    }

    /// The store's key and the former one (a node's own, on a single node given the deployment's
    /// since), for the reseal (`crate::reseal`).
    pub(crate) fn sealers(&self) -> (&Sealer, Option<&Sealer>) {
        (&self.sealer, self.former.as_deref())
    }

    /// Up to `limit` live clusters with no record under key `key` made after `counts_after`
    /// (`crate::reseal`), by id after `after`, leaving out those backing off after a failure
    /// until `now`. Their passwords are as their rows keep them: [`Store::reveal_one`] opens one.
    pub(crate) async fn reseal_pending(&self, key: &str, after: &str, limit: i64, now: i64, counts_after: i64) -> anyhow::Result<Vec<SearchCluster>> {
        let sql = format!(
            "SELECT {READ_COLS} FROM search_clusters c WHERE {LIVE} AND id > ?2 \
             AND NOT EXISTS (SELECT 1 FROM search_reseal_clusters r WHERE r.cluster_id = c.id AND r.key = ?1 AND r.at > ?5) \
             AND NOT EXISTS (SELECT 1 FROM search_reseal_failures f WHERE f.cluster_id = c.id AND f.key = ?1 AND f.retry_at > ?4) ORDER BY id LIMIT ?3"
        );
        Ok(self.db.read(|x| x.query(&sql, params![key, after, limit, now, counts_after], row))?)
    }

    /// The resident size cluster `id` was last measured at while loaded (the meter's newest
    /// interval with loaded time in `search_usage`); `None` when it never was (never loaded, or
    /// only by roll's own unbilled loads).
    pub(crate) fn last_loaded_bytes(&self, id: &str) -> anyhow::Result<Option<i64>> {
        let rows: Vec<i64> = self.db.read(|x| x.query("SELECT loaded_bytes FROM search_usage WHERE cluster_id = ?1 AND seconds > 0 ORDER BY at DESC LIMIT 1", params![id], |r| r.get(0)))?;
        Ok(rows.first().copied())
    }

    /// Opens the password of a cluster [`Store::reseal_pending`] listed; an error (naming the
    /// cluster, never the value) when no key here opens it.
    pub(crate) fn reveal_one(&self, c: &mut SearchCluster) -> anyhow::Result<()> {
        self.reveal(std::iter::once(c))
    }

    /// Sleeping clusters with a background job due by `now_ms`.
    pub async fn due_wakes(&self, now_ms: i64) -> anyhow::Result<Vec<SearchCluster>> {
        let sql = format!("SELECT {READ_COLS} FROM search_clusters WHERE {LIVE} AND wake_at IS NOT NULL AND wake_at <= ?1 ORDER BY wake_at");
        let mut v = self.db.read(|x| x.query(&sql, params![now_ms], row))?;
        self.reveal(v.iter_mut())?;
        Ok(v)
    }

    /// Makes a branch inserted by [`Store::insert_making`] live, if `claim` still holds it, unless
    /// its owner is at one of `caps`: `Ok(Ok(false))` when the claim was lost. `parents`: which of
    /// [`REACH`] it takes from its parent as it is now, a change made during the copy included.
    pub async fn finish_making(&self, id: &str, claim: &str, caps: Caps, parents: &[&str]) -> anyhow::Result<Result<bool, Over>> {
        Ok(self.db.write(|x| {
            let row: Option<(Option<String>, i64)> = x
                .query_row(&format!("SELECT COALESCE(owner, made_by), idle_timeout_s FROM search_clusters WHERE id = ?1 AND claim = ?2 AND {MAKING}"), params![id, claim], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((owner, idle_timeout_s)) = row else { return Ok::<_, code_sql::Error>(Ok(false)) };
            if let Some(owner) = &owner
                && let Some(over) = over_caps(x, owner, idle_timeout_s, caps)?
            {
                return Ok(Err(over));
            }
            let parents = if parents.is_empty() { String::new() } else { format!(", {}", from_parent(parents)) };
            let n = x.execute(
                &format!("UPDATE search_clusters SET deleting = 0, claim = NULL, claimed_at = NULL, stored_as = NULL{parents} WHERE id = ?1 AND claim = ?2 AND {MAKING}"),
                params![id, claim],
            )?;
            if n == 1 {
                x.execute("DELETE FROM search_held_names WHERE name = (SELECT name FROM search_clusters WHERE id = ?1)", params![id])?;
            }
            Ok(Ok(n == 1))
        })?)
    }

    /// Removes a branch that wasn't finished, if `claim` still holds it.
    pub async fn drop_making(&self, id: &str, claim: &str) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| x.execute(&format!("DELETE FROM search_clusters WHERE id = ?1 AND claim = ?2 AND {MAKING}"), params![id, claim]))? == 1)
    }

    /// Claims a live cluster for its delete, which copies its storage to `kept`; with `hidden`
    /// lookups stop seeing it. `false` when it isn't live any more (another delete has it).
    pub async fn hide(&self, id: &str, claim: &str, kept: Option<&str>, now: i64, hidden: bool) -> anyhow::Result<bool> {
        let n = self.db.write(|x| {
            x.execute(&format!("UPDATE search_clusters SET deleting = ?5, claim = ?2, claimed_at = ?4, stored_as = ?3, delete_began = ?4, delete_undone = NULL WHERE id = ?1 AND {LIVE}"), params![id, claim, kept, now, hidden])
        })?;
        Ok(n == 1)
    }

    /// Shows a cluster again whose delete didn't get to [`Store::mark_deleted`], if `claim` still
    /// holds it. Nobody could see it or delete it while it was hidden, so its storage costs nothing
    /// for that time. `noted`: its delete broke off without anybody hearing of it, so lookups say it
    /// ([`SearchCluster::delete_stopped`]).
    pub async fn show(&self, id: &str, claim: &str, now: i64, noted: bool) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| {
            let row: Option<(i64, i64)> = x
                .query_row(
                    "SELECT deleting, CASE WHEN COALESCE(restored_at, 0) > created_at THEN restored_at ELSE created_at END FROM search_clusters
                     WHERE id = ?1 AND claim = ?2 AND deleted_at IS NULL",
                    params![id, claim],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((hidden, since)) = row else { return Ok::<_, code_sql::Error>(false) };
            if hidden != 0 {
                free_while_hidden(x, id, since, now)?;
            }
            x.execute(
                "UPDATE search_clusters SET deleting = 0, claim = NULL, claimed_at = NULL, stored_as = NULL, delete_undone = ?3 WHERE id = ?1 AND claim = ?2",
                params![id, claim, noted.then_some(now)],
            )?;
            Ok(true)
        })?)
    }

    /// The hidden rows (being made, or being deleted and not counted as deleted yet) nobody has
    /// claimed since `stale_before`, each with its `stored_as`. The time of one hidden without a
    /// claim (an older server's delete) starts at [`Store::stamp_hidden`]. Their passwords are as
    /// their rows keep them.
    pub async fn left_hidden(&self, stale_before: i64) -> anyhow::Result<Vec<(SearchCluster, Option<String>)>> {
        let sql = format!("SELECT {READ_COLS}, stored_as FROM search_clusters WHERE {HIDDEN} AND {UNCLAIMED} ORDER BY created_at, id");
        // [`READ_COLS`] are 38 (0-37).
        Ok(self.db.read(|x| x.query(&sql, params![stale_before], |r| Ok((row(r)?, r.get(38)?))))?)
    }

    /// Notes at `now` the hidden rows an older server left without a claim: whether it still works
    /// on them can't be told, so they get a claim's time from here.
    pub async fn stamp_hidden(&self, now: i64) -> anyhow::Result<()> {
        self.db.write(|x| x.execute(&format!("UPDATE search_clusters SET claimed_at = ?1 WHERE {HIDDEN} AND claimed_at IS NULL AND stored_as IS NULL"), params![now]))?;
        Ok(())
    }

    /// Claims a row [`Store::left_hidden`] lists; `false` when it isn't there (any more).
    pub async fn claim_hidden(&self, id: &str, claim: &str, now: i64, stale_before: i64) -> anyhow::Result<bool> {
        let n = self.db.write(|x| x.execute(&format!("UPDATE search_clusters SET claim = ?3, claimed_at = ?4 WHERE id = ?2 AND {HIDDEN} AND {UNCLAIMED}"), params![stale_before, id, claim, now]))?;
        Ok(n == 1)
    }

    /// Keeps a deleted cluster for restoring until `purge_at`: its storage is under `stored_as` now,
    /// and lookups stop seeing it. The row keeps its name, under claim `claim`, until what is still
    /// stored there is cleared ([`Store::release_claim`] frees it): nothing new is made under it
    /// before, and after it only by its own tenant for [`NAME_HELD_S`]. `false` when `claim`
    /// ([`Store::hide`]) doesn't hold it any more.
    /// Its web crawlers' site verifications go at once (a restored cluster starts without them),
    /// so nothing re-checks a deleted cluster's sites or counts its pending ones.
    pub async fn mark_deleted(&self, id: &str, stored_as: &str, claim: &str, at: i64, purge_at: i64) -> anyhow::Result<bool> {
        let n = self.db.write(|x| {
            let n = x.execute(
                "UPDATE search_clusters SET deleted_name = name, stored_as = ?2, deleted_at = ?3, purge_at = ?4, deleting = 0,
                 loaded_on = NULL, wake_at = NULL, claimed_at = ?3 WHERE id = ?1 AND claim = ?5 AND deleted_at IS NULL",
                params![id, stored_as, at, purge_at, claim],
            )?;
            if n == 1 {
                x.execute("DELETE FROM search_crawler_sites WHERE cluster_id = ?1", params![id])?;
                hold_name(x, id, at)?;
            }
            Ok::<_, code_sql::Error>(n)
        })?;
        Ok(n == 1)
    }

    /// Deleted clusters kept for restoring (of `owner` only, when given), newest first.
    pub async fn list_deleted(&self, owner: Option<&str>) -> anyhow::Result<Vec<DeletedCluster>> {
        let sql = format!("SELECT {READ_COLS}, {DELETED_COLS} FROM search_clusters WHERE deleted_at IS NOT NULL {} ORDER BY deleted_at DESC, rowid DESC", if owner.is_some() { "AND owner = ?1" } else { "" });
        let mut v = self.db.read(|x| match owner {
            Some(o) => x.query(&sql, params![o], deleted_row),
            None => x.query(&sql, params![], deleted_row),
        })?;
        self.reveal(v.iter_mut().map(|d| &mut d.cluster))?;
        Ok(v)
    }

    /// The deleted cluster `id`, if it is kept.
    pub async fn get_deleted(&self, id: &str) -> anyhow::Result<Option<DeletedCluster>> {
        let sql = format!("SELECT {READ_COLS}, {DELETED_COLS} FROM search_clusters WHERE id = ?1 AND deleted_at IS NOT NULL");
        let mut d = self.db.read(|x| x.query_row(&sql, params![id], deleted_row).optional())?;
        self.reveal(d.iter_mut().map(|d| &mut d.cluster))?;
        Ok(d)
    }

    /// Deleted clusters whose window ended by `now` (Unix seconds).
    pub async fn due_purges(&self, now: i64) -> anyhow::Result<Vec<DeletedCluster>> {
        let sql = format!("SELECT {READ_COLS}, {DELETED_COLS} FROM search_clusters WHERE deleted_at IS NOT NULL AND purge_at <= ?1 ORDER BY purge_at");
        let mut v = self.db.read(|x| x.query(&sql, params![now], deleted_row))?;
        self.reveal(v.iter_mut().map(|d| &mut d.cluster))?;
        Ok(v)
    }

    /// Deleted clusters that still reserve a name (their own, or a failed restore's) and that
    /// nobody has claimed since `stale_before`: something may be stored under it.
    pub async fn left_names(&self, stale_before: i64) -> anyhow::Result<Vec<String>> {
        let sql = "SELECT id FROM search_clusters WHERE deleted_at IS NOT NULL AND name <> stored_as AND (claimed_at IS NULL OR claimed_at < ?1) ORDER BY deleted_at";
        Ok(self.db.read(|x| x.query(sql, params![stale_before], |r| r.get(0)))?)
    }

    /// Who has `name`, when a row does: a live cluster, or one being made or deleted, or deleted and
    /// still reserving it (`going`).
    pub async fn name_holder(&self, name: &str) -> anyhow::Result<Option<NameHolder>> {
        let sql = format!("SELECT COALESCE(owner, made_by), CASE WHEN {LIVE} THEN 0 ELSE 1 END FROM search_clusters WHERE name = ?1");
        Ok(self.db.read(|x| x.query_row(&sql, params![name], |r| Ok(NameHolder { of: r.get(0)?, going: r.get::<_, i64>(1)? != 0 })).optional())?)
    }

    /// Claims deleted cluster `id` for a restore (`restore_as`: the name it comes back under,
    /// reserved in the row at once, so no create can take it meanwhile) or a purge (`None`), in
    /// one transaction: a claim another node holds since `stale_before` or later wins. A restore
    /// needs the window still open at `now`, and a name the row reserves for something else must be
    /// cleared before (busy until then): it would be free with its storage still there.
    pub async fn claim_deleted(&self, id: &str, claim: &str, restore_as: Option<&str>, now: i64, stale_before: i64) -> anyhow::Result<Claim> {
        let r = self.db.write(|x| {
            let cur: Option<(String, Option<i64>, i64, String)> = x
                .query_row(
                    "SELECT name, claimed_at, purge_at, stored_as FROM search_clusters WHERE id = ?1 AND deleted_at IS NOT NULL",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((reserved, claimed_at, purge_at, stored_as)) = cur else { return Ok(Claim::Gone) };
            if claimed_at.is_some_and(|t| t >= stale_before) {
                return Ok(Claim::Busy);
            }
            match restore_as {
                Some(name) => {
                    if purge_at <= now {
                        return Ok(Claim::Gone);
                    }
                    if name != reserved {
                        if reserved != stored_as {
                            return Ok(Claim::Busy);
                        }
                        let taken: Option<i64> = x.query_row("SELECT 1 FROM search_clusters WHERE name = ?1", params![name], |r| r.get(0)).optional()?;
                        if taken.is_some() || name_held(x, name, &[tenant_of(x, id)?], Some(id), now)? {
                            return Ok(Claim::Taken);
                        }
                    }
                    x.execute("UPDATE search_clusters SET claim = ?2, claimed_at = ?3, name = ?4 WHERE id = ?1", params![id, claim, now, name])?;
                }
                None => {
                    x.execute("UPDATE search_clusters SET claim = ?2, claimed_at = ?3 WHERE id = ?1", params![id, claim, now])?;
                }
            }
            Ok::<_, code_sql::Error>(Claim::Claimed { reserved })
        });
        match r {
            Ok(c) => Ok(c),
            // A create took the name between the check and the update.
            Err(e) if e.is_unique_violation() => Ok(Claim::Taken),
            Err(e) => Err(e.into()),
        }
    }

    /// Renews a claim at `now`; `false` when it isn't `claim`'s any more.
    pub async fn renew_claim(&self, id: &str, claim: &str, now: i64) -> anyhow::Result<bool> {
        let n = self.db.write(|x| x.execute("UPDATE search_clusters SET claimed_at = ?3 WHERE id = ?1 AND claim = ?2", params![id, claim, now]))?;
        Ok(n == 1)
    }

    /// Lets go of a claim and keeps the name it reserved: storage may be left under it, which the
    /// next restore or the purge clears.
    pub async fn drop_claim(&self, id: &str, claim: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET claim = NULL, claimed_at = NULL WHERE id = ?1 AND claim = ?2", params![id, claim]))?;
        Ok(())
    }

    /// Gives a claim up when nothing is left under the name it reserved (a delete is done clearing
    /// it, or a failed restore has): the row's name becomes where its storage is, which frees it.
    pub async fn release_claim(&self, id: &str, claim: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET claim = NULL, claimed_at = NULL, name = stored_as WHERE id = ?1 AND claim = ?2", params![id, claim]))?;
        Ok(())
    }

    /// Makes a restored cluster live again under the name its claim reserved; `false` when the
    /// claim was lost (it went stale and another restore or a purge took it).
    /// Brings a deleted cluster's row back if `claim` still holds it, unless its owner is at one
    /// of `caps` (counted in this transaction, as [`Store::insert`] counts them): `Ok(Ok(false))`
    /// when the claim was lost.
    pub async fn finish_restore(&self, id: &str, claim: &str, at: i64, caps: Caps) -> anyhow::Result<Result<bool, Over>> {
        Ok(self.db.write(|x| {
            let row: Option<(Option<String>, i64)> = x
                .query_row("SELECT COALESCE(owner, made_by), idle_timeout_s FROM search_clusters WHERE id = ?1 AND claim = ?2 AND deleted_at IS NOT NULL", params![id, claim], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            let Some((owner, idle_timeout_s)) = row else { return Ok::<_, code_sql::Error>(Ok(false)) };
            if let Some(owner) = &owner
                && let Some(over) = over_caps(x, owner, idle_timeout_s, caps)?
            {
                return Ok(Err(over));
            }
            let n = x.execute(
                "UPDATE search_clusters SET deleted_at = NULL, purge_at = NULL, deleted_name = NULL, stored_as = NULL, claim = NULL, claimed_at = NULL,
                 restored_at = ?3, expires_at = NULL WHERE id = ?1 AND claim = ?2 AND deleted_at IS NOT NULL",
                params![id, claim, at],
            )?;
            // Back under its own name, that's no longer held; under another, the one it had still is.
            x.execute("DELETE FROM search_held_names WHERE name = (SELECT name FROM search_clusters WHERE id = ?1 AND deleted_at IS NULL)", params![id])?;
            Ok(Ok(n == 1))
        })?)
    }

    /// Removes a purged cluster's rows, if `claim` still holds it; `false` otherwise. Its usage
    /// stays (`search_usage`, `search_storage` ending at 0 bytes now, the monthly rollup) with
    /// who it was for (`search_purged`): what it cost is still counted for them.
    pub async fn finish_purge(&self, id: &str, claim: &str) -> anyhow::Result<bool> {
        let now = self.db.now_ms()? / 1000;
        Ok(self.db.write(|x| {
            x.execute(
                "INSERT INTO search_purged (cluster_id, name, owner, made_by, project_id, created_at, deleted_at, purged_at)
                 SELECT id, COALESCE(deleted_name, name), owner, made_by, project_id, created_at, deleted_at, ?3 FROM search_clusters
                 WHERE id = ?1 AND claim = ?2 AND deleted_at IS NOT NULL ON CONFLICT (cluster_id) DO NOTHING",
                params![id, claim, now],
            )?;
            if x.execute("DELETE FROM search_clusters WHERE id = ?1 AND claim = ?2 AND deleted_at IS NOT NULL", params![id, claim])? == 0 {
                return Ok::<_, code_sql::Error>(false);
            }
            x.execute("INSERT INTO search_storage (cluster_id, at, bytes) VALUES (?1, ?2, 0)", params![id, now])?;
            // Past the longest usage window (`GET /v1/search/usage?days=366`) they count for nothing.
            x.execute("DELETE FROM search_purged WHERE purged_at < ?1", params![now - PURGED_KEPT_S])?;
            x.execute("DELETE FROM search_revokes WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_reseal_clusters WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_reseal_failures WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_remotes WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_follow_grants WHERE leader_id = ?1 OR follower_id = ?1", params![id])?;
            x.execute("DELETE FROM search_metrics WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_browser_usage WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_slowlog WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_analytics WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_experiments WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_suggestions WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_stream_wakes WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_crawler_sites WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_alert_rules WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_alert_deliveries WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_saved_searches WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_export_targets WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_export_target_streams WHERE cluster_id = ?1", params![id])?;
            Ok(true)
        })?)
    }

    /// Keeps `credential` (what `Control::revoke_link` takes) to revoke when deleted cluster `id`
    /// is restored, unless it already keeps `max`. Checked against the row in the same
    /// transaction, so a restore that flips the row live after this reads it
    /// ([`Store::revokes`]), and one that flipped it before makes this [`Recorded::Live`].
    pub async fn record_revoke(&self, id: &str, credential: &str, at: i64, max: i64) -> anyhow::Result<Recorded> {
        Ok(self.db.write(|x| {
            let deleted: Option<Option<i64>> = x.query_row("SELECT deleted_at FROM search_clusters WHERE id = ?1", params![id], |r| r.get(0)).optional()?;
            match deleted {
                None => return Ok::<_, code_sql::Error>(Recorded::Gone),
                Some(None) => return Ok(Recorded::Live),
                Some(Some(_)) => {}
            }
            let kept: Option<i64> = x.query_row("SELECT 1 FROM search_revokes WHERE cluster_id = ?1 AND credential = ?2", params![id, credential], |r| r.get(0)).optional()?;
            if kept.is_some() {
                return Ok(Recorded::Yes);
            }
            let n: i64 = x.query_row("SELECT COUNT(*) FROM search_revokes WHERE cluster_id = ?1", params![id], |r| r.get(0))?;
            if n >= max {
                return Ok(Recorded::Full);
            }
            x.execute("INSERT INTO search_revokes (cluster_id, credential, at) VALUES (?1, ?2, ?3)", params![id, credential, at])?;
            Ok(Recorded::Yes)
        })?)
    }

    /// The revokes live cluster `id` still has to apply ([`Store::record_revoke`]), oldest first.
    /// Read with the row in a write transaction, so it can't miss one recorded before the row
    /// went live.
    pub async fn revokes(&self, id: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.db.write(|x| {
            x.query(
                "SELECT r.credential FROM search_revokes r JOIN search_clusters c ON c.id = r.cluster_id WHERE r.cluster_id = ?1 AND c.deleting = 0 AND c.deleted_at IS NULL ORDER BY r.at, r.credential",
                params![id],
                |r| r.get(0),
            )
        })?)
    }

    /// Live clusters with revokes still to apply (a restore that couldn't apply them all).
    pub async fn clusters_with_revokes(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.db.read(|x| {
            x.query("SELECT DISTINCT r.cluster_id FROM search_revokes r JOIN search_clusters c ON c.id = r.cluster_id WHERE c.deleting = 0 AND c.deleted_at IS NULL", params![], |r| r.get(0))
        })?)
    }

    /// A revoke applied: forgotten.
    pub async fn forget_revoke(&self, id: &str, credential: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("DELETE FROM search_revokes WHERE cluster_id = ?1 AND credential = ?2", params![id, credential]))?;
        Ok(())
    }

    /// The web crawler's verification token for `owner` and `site`, under the catalog's key (the
    /// deployment's, or a single node's own: `search_es::seal::Sealer::site_token`).
    pub fn site_token(&self, owner: &str, site: &str) -> String {
        self.sealer.site_token(owner, site)
    }

    /// Cluster `cluster`'s verification of `site` (a domain or an origin, of `kind`): a new one
    /// (pending), or the one it has. A new one's token is `owner`'s for the site
    /// ([`Store::site_token`]: derived, so it's the same after every row that named it is gone),
    /// unless another of their clusters has the site verified with an older token (random, or
    /// derived under a key since rotated), whose published record it then reuses. Every check
    /// reads the row's own token. Refused past [`MAX_PENDING_PER_CLUSTER`] pending in the cluster or
    /// [`MAX_PENDING`] across the owner's clusters, and for a cluster that's deleted or being
    /// deleted (checked in the same write, so a start can't outlive a delete's sweep of its rows).
    /// The owner's pending rows older than [`PENDING_FOR`] are dropped first.
    pub async fn start_verification(&self, cluster: &str, owner: &str, site: &str, kind: &str, now: i64) -> anyhow::Result<Started> {
        let token = self.site_token(owner, site);
        Ok(self.db.write(|x| {
            let live: Option<i64> = x.query_row("SELECT 1 FROM search_clusters WHERE id = ?1 AND deleted_at IS NULL AND deleting = 0", params![cluster], |r| r.get(0)).optional()?;
            if live.is_none() {
                return Ok::<_, code_sql::Error>(Started::Gone);
            }
            x.execute("DELETE FROM search_crawler_sites WHERE owner = ?1 AND status = 'pending' AND created_at < ?2", params![owner, now - PENDING_FOR])?;
            if let Some(v) = x.query_row(&format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE cluster_id = ?1 AND site = ?2"), params![cluster, site], verification_row).optional()? {
                return Ok(Started::Row(Box::new(v)));
            }
            let here: i64 = x.query_row("SELECT COUNT(*) FROM search_crawler_sites WHERE cluster_id = ?1 AND status = 'pending'", params![cluster], |r| r.get(0))?;
            if here >= MAX_PENDING_PER_CLUSTER {
                return Ok(Started::Full(MAX_PENDING_PER_CLUSTER, "in this cluster"));
            }
            let pending: i64 = x.query_row("SELECT COUNT(*) FROM search_crawler_sites WHERE owner = ?1 AND status = 'pending'", params![owner], |r| r.get(0))?;
            if pending >= MAX_PENDING {
                return Ok(Started::Full(MAX_PENDING, "across the owner's clusters"));
            }
            let theirs: Option<String> = x.query_row("SELECT token FROM search_crawler_sites WHERE owner = ?1 AND site = ?2 AND status = 'verified' LIMIT 1", params![owner, site], |r| r.get(0)).optional()?;
            x.execute(
                "INSERT INTO search_crawler_sites (cluster_id, site, owner, kind, token, status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6) ON CONFLICT (cluster_id, site) DO NOTHING",
                params![cluster, site, owner, kind, theirs.as_deref().unwrap_or(&token), now],
            )?;
            let v = x.query_row(&format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE cluster_id = ?1 AND site = ?2"), params![cluster, site], verification_row)?;
            Ok(Started::Row(Box::new(v)))
        })?)
    }

    pub async fn verification(&self, cluster: &str, site: &str) -> anyhow::Result<Option<SiteVerification>> {
        Ok(self.db.read(|x| x.query_row(&format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE cluster_id = ?1 AND site = ?2"), params![cluster, site], verification_row).optional())?)
    }

    pub async fn verifications(&self, cluster: &str) -> anyhow::Result<Vec<SiteVerification>> {
        Ok(self.db.read(|x| x.query(&format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE cluster_id = ?1 ORDER BY site"), params![cluster], verification_row))?)
    }

    /// A check's outcome (`Err`: why it failed), and when the next is due ([`after_check`]).
    /// Clears the check's claim.
    pub async fn record_check(&self, cluster: &str, site: &str, outcome: std::result::Result<(), &str>, now: i64) -> anyhow::Result<()> {
        self.db.write(|x| {
            let Some(v) = x.query_row(&format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE cluster_id = ?1 AND site = ?2"), params![cluster, site], verification_row).optional()? else {
                return Ok::<_, code_sql::Error>(());
            };
            let n = after_check(&v, outcome.is_ok(), now);
            x.execute(
                "UPDATE search_crawler_sites SET status = ?3, error = ?4, failures = ?5, verified_at = ?6, lapsed_at = ?7, checked_at = ?8, due_at = ?9, claimed_at = NULL WHERE cluster_id = ?1 AND site = ?2",
                params![cluster, site, n.status, outcome.err(), n.failures, n.verified_at, n.lapsed_at, now, n.due_at],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    /// A re-check that couldn't be made (the site's turn was too far off): neither a pass nor a
    /// failure, tried again at `due_at`.
    pub async fn defer_check(&self, cluster: &str, site: &str, due_at: i64) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_crawler_sites SET due_at = ?3, claimed_at = NULL WHERE cluster_id = ?1 AND site = ?2", params![cluster, site, due_at]))?;
        Ok(())
    }

    pub async fn delete_verification(&self, cluster: &str, site: &str) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| x.execute("DELETE FROM search_crawler_sites WHERE cluster_id = ?1 AND site = ?2", params![cluster, site]))? > 0)
    }

    /// Cluster `cluster`'s verifications that hold (`verified`, though a re-check may be
    /// retrying): each key and its kind.
    pub async fn verified_sites(&self, cluster: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(self.db.read(|x| x.query("SELECT site, kind FROM search_crawler_sites WHERE cluster_id = ?1 AND status = 'verified'", params![cluster], |r| Ok((r.get(0)?, r.get(1)?))))?)
    }

    /// Verifications due a re-check at `now` that no node holds, at most `max` (each is claimed
    /// with [`Store::claim_recheck`] just before it is checked). Expired pending rows are dropped
    /// on the way.
    pub async fn due_rechecks(&self, now: i64, max: i64) -> anyhow::Result<Vec<SiteVerification>> {
        Ok(self.db.write(|x| {
            x.execute("DELETE FROM search_crawler_sites WHERE status = 'pending' AND created_at < ?1", params![now - PENDING_FOR])?;
            x.query(
                &format!("SELECT {VERIFY_COLS} FROM search_crawler_sites WHERE due_at IS NOT NULL AND due_at <= ?1 AND (claimed_at IS NULL OR claimed_at < ?2) ORDER BY due_at LIMIT ?3"),
                params![now, now - CLAIM_FOR, max],
                verification_row,
            )
        })?)
    }

    /// Claims verification `site` of `cluster` for a re-check at `now`, if it's still due and no
    /// other node holds it (a claim older than [`CLAIM_FOR`] is taken again, so a node that died
    /// mid-check delays it, never skips it). The result clears the claim ([`Store::record_check`]).
    pub async fn claim_recheck(&self, cluster: &str, site: &str, now: i64) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| {
            x.execute(
                "UPDATE search_crawler_sites SET claimed_at = ?3 WHERE cluster_id = ?1 AND site = ?2 AND due_at IS NOT NULL AND due_at <= ?3 AND (claimed_at IS NULL OR claimed_at < ?4)",
                params![cluster, site, now, now - CLAIM_FOR],
            )
        })? == 1)
    }

    /// Records a crawl of the unverified `sites` by `owner` at `now`, unless one of them already
    /// had `per_day` in the 24 hours before: then nothing is recorded, and the answer names it and
    /// when the next may start. One write, so two nodes can't both take the last crawl.
    pub async fn record_site_crawl(&self, owner: &str, sites: &[String], per_day: u64, now: i64) -> anyhow::Result<Option<(String, i64)>> {
        const DAY_MS: i64 = 86_400_000;
        Ok(self.db.write(|x| {
            x.execute("DELETE FROM search_site_crawls WHERE at <= ?1", params![now - DAY_MS])?;
            for site in sites {
                let (n, first): (i64, Option<i64>) = x.query_row("SELECT COUNT(*), MIN(at) FROM search_site_crawls WHERE owner = ?1 AND site = ?2", params![owner, site], |r| Ok((r.get(0)?, r.get(1)?)))?;
                if n as u64 >= per_day {
                    return Ok::<_, code_sql::Error>(Some((site.clone(), first.unwrap_or(now) + DAY_MS)));
                }
            }
            for site in sites {
                x.execute("INSERT INTO search_site_crawls (owner, site, at) VALUES (?1, ?2, ?3)", params![owner, site, now])?;
            }
            Ok(None)
        })?)
    }

    /// Deletes a cluster's rows, keeping its usage as [`Store::finish_purge`] does.
    pub async fn delete(&self, id: &str) -> anyhow::Result<()> {
        let now = self.db.now_ms()? / 1000;
        self.db.write(|x| {
            x.execute(
                "INSERT INTO search_purged (cluster_id, name, owner, made_by, project_id, created_at, deleted_at, purged_at)
                 SELECT id, COALESCE(deleted_name, name), owner, made_by, project_id, created_at, COALESCE(deleted_at, ?2), ?2 FROM search_clusters WHERE id = ?1
                 ON CONFLICT (cluster_id) DO NOTHING",
                params![id, now],
            )?;
            hold_name(x, id, now)?;
            x.execute("DELETE FROM search_clusters WHERE id = ?1", params![id])?;
            x.execute("DELETE FROM search_export_targets WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_export_target_streams WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_alert_rules WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_alert_deliveries WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_metrics WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_browser_usage WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_slowlog WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_analytics WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_experiments WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_suggestions WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_stream_wakes WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_reseal_clusters WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_reseal_failures WHERE cluster_id = ?1", params![id])?;
            x.execute("INSERT INTO search_storage (cluster_id, at, bytes) VALUES (?1, ?2, 0)", params![id, now])?;
            x.execute("DELETE FROM search_remotes WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_follow_grants WHERE leader_id = ?1 OR follower_id = ?1", params![id])?;
            x.execute("DELETE FROM search_crawler_sites WHERE cluster_id = ?1", params![id])?;
            x.execute("DELETE FROM search_revokes WHERE cluster_id = ?1", params![id])
        })?;
        Ok(())
    }

    /// Keeps (or replaces) cluster `r.cluster_id`'s credentials for its remote `r.alias`;
    /// returns what it replaced.
    pub async fn put_remote(&self, r: &RemoteLink) -> anyhow::Result<Option<RemoteLink>> {
        Ok(self.db.write(|x| {
            let old = x.query_row(&format!("SELECT {REMOTE_COLS} FROM search_remotes WHERE cluster_id = ?1 AND alias = ?2"), params![r.cluster_id, r.alias], remote_row).optional()?;
            x.execute(
                "INSERT INTO search_remotes (cluster_id, alias, target_id, key_id, credentials, minted, created_at, made_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                 ON CONFLICT (cluster_id, alias) DO UPDATE SET target_id = excluded.target_id, key_id = excluded.key_id, credentials = excluded.credentials, minted = excluded.minted, created_at = excluded.created_at, made_by = excluded.made_by",
                params![r.cluster_id, r.alias, r.target_id, r.key_id, r.credentials, r.minted, r.created_at, r.made_by],
            )?;
            Ok::<_, code_sql::Error>(old)
        })?)
    }

    /// The catalog's database, for the modules that keep tables of their own in it
    /// (`crate::alerts`).
    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    /// `plain` sealed for `kind` with the store's key: the deployment's, or on a single node
    /// without one the node's own ([`Store::open`]), so nothing is kept in the clear.
    pub fn seal_secret(&self, kind: &str, plain: &str) -> String {
        self.sealer.seal_text(kind, plain)
    }

    /// What [`Store::seal_secret`] sealed for `kind` (with the former key too, until it's sealed
    /// again); a value an older node kept in the clear as it is. `None`: sealed under another key,
    /// for another row, or tampered with.
    pub fn open_secret(&self, kind: &str, stored: &str) -> Option<String> {
        if !is_sealed(stored) {
            return Some(stored.to_string());
        }
        self.sealer.open_text(kind, stored).or_else(|| self.former.as_ref()?.open_text(kind, stored))
    }

    /// Seals with the store's key every remote's credentials kept otherwise (in the clear by an
    /// older node without a key, or under the node's own key before it had the deployment's), only
    /// where the row still holds what was read. Run as the store's owner starts.
    pub async fn seal_remote_credentials(&self) -> anyhow::Result<usize> {
        let rows: Vec<RemoteLink> = self.db.read(|x| x.query(&format!("SELECT {REMOTE_COLS} FROM search_remotes"), params![], remote_row))?;
        let legacy: Vec<(RemoteLink, String)> = rows
            .into_iter()
            .filter_map(|r| {
                let kind = crate::remotes::kind(&r.cluster_id, &r.alias, &r.target_id);
                if is_sealed(&r.credentials) && self.sealer.open_text(&kind, &r.credentials).is_some() {
                    return None;
                }
                let plain = self.open_secret(&kind, &r.credentials)?;
                let sealed = self.sealer.seal_text(&kind, &plain);
                Some((r, sealed))
            })
            .collect();
        if legacy.is_empty() {
            return Ok(0);
        }
        self.db.write(|x| {
            for (r, sealed) in &legacy {
                x.execute("UPDATE search_remotes SET credentials = ?3 WHERE cluster_id = ?1 AND alias = ?2 AND credentials = ?4", params![r.cluster_id, r.alias, sealed, r.credentials])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(legacy.len())
    }

    /// Cluster `cluster_id`'s credentials for its remote `alias`.
    pub async fn remote(&self, cluster_id: &str, alias: &str) -> anyhow::Result<Option<RemoteLink>> {
        Ok(self.db.read(|x| x.query_row(&format!("SELECT {REMOTE_COLS} FROM search_remotes WHERE cluster_id = ?1 AND alias = ?2"), params![cluster_id, alias], remote_row).optional())?)
    }

    /// Every remote cluster `cluster_id` holds credentials for, by alias.
    pub async fn remotes(&self, cluster_id: &str) -> anyhow::Result<Vec<RemoteLink>> {
        Ok(self.db.read(|x| x.query(&format!("SELECT {REMOTE_COLS} FROM search_remotes WHERE cluster_id = ?1 ORDER BY alias"), params![cluster_id], remote_row))?)
    }

    /// Forgets cluster `cluster_id`'s credentials for remote `alias`; returns them. The
    /// replication grants the link's target gave the cluster for the link's key go in the same
    /// transaction: whoever removes a link deletes its grants.
    pub async fn delete_remote(&self, cluster_id: &str, alias: &str) -> anyhow::Result<Option<RemoteLink>> {
        Ok(self.db.write(|x| {
            let old = x.query_row(&format!("SELECT {REMOTE_COLS} FROM search_remotes WHERE cluster_id = ?1 AND alias = ?2"), params![cluster_id, alias], remote_row).optional()?;
            if let Some(old) = &old {
                x.execute("DELETE FROM search_remotes WHERE cluster_id = ?1 AND alias = ?2", params![cluster_id, alias])?;
                x.execute("DELETE FROM search_follow_grants WHERE follower_id = ?1 AND leader_id = ?2 AND key_id = ?3", params![cluster_id, old.target_id, old.key_id])?;
            }
            Ok::<_, code_sql::Error>(old)
        })?)
    }

    /// Records a leader's grant to a follower index (replacing the one it had).
    pub async fn put_follow_grant(&self, g: &crate::follows::FollowGrantRow) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute(
                "INSERT INTO search_follow_grants (leader_id, follower_id, index_uuid, key_id, expires_at, created_at, change, raised_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                 ON CONFLICT (leader_id, follower_id, index_uuid) DO UPDATE SET key_id = excluded.key_id, expires_at = excluded.expires_at, created_at = excluded.created_at, \
                 change = search_follow_grants.change + 1, \
                 raised_by = CASE WHEN search_follow_grants.raised_by > excluded.raised_by OR excluded.raised_by IS NULL THEN search_follow_grants.raised_by ELSE excluded.raised_by END",
                params![g.leader_id, g.follower_id, g.index_uuid, g.key_id, g.expires_at, g.created_at, g.change, g.raised_by],
            )
        })?;
        Ok(())
    }

    /// Raises the change number of every grant for these leaders' indices, in one statement
    /// (a further one per [`RAISED_AT_ONCE`]): `(leader id, index uuid, the number of the lease
    /// it's raised under)`. That number only goes up: one of an owner that was replaced stays out.
    pub async fn raise_changes(&self, of: &[(String, String, i64)]) -> anyhow::Result<()> {
        for of in of.chunks(RAISED_AT_ONCE) {
            let rows: Vec<String> = (0..of.len()).map(|i| format!("(?{}, ?{}, CAST(?{} AS BIGINT))", i * 3 + 1, i * 3 + 2, i * 3 + 3)).collect();
            let sql = format!(
                "WITH new (leader_id, index_uuid, epoch) AS (VALUES {}) UPDATE search_follow_grants SET change = change + 1, \
                 raised_by = CASE WHEN raised_by > new.epoch THEN raised_by ELSE new.epoch END \
                 FROM new WHERE search_follow_grants.leader_id = new.leader_id AND search_follow_grants.index_uuid = new.index_uuid",
                rows.join(", ")
            );
            self.db.write(|x| {
                let args: Vec<&dyn code_sql::ToValue> = of.iter().flat_map(|(l, i, e)| [l as &dyn code_sql::ToValue, i, e]).collect();
                x.execute(&sql, args)
            })?;
        }
        Ok(())
    }

    /// Every grant cluster `leader_id` gave.
    pub async fn follow_grants_of(&self, leader_id: &str) -> anyhow::Result<Vec<crate::follows::FollowGrantRow>> {
        Ok(self.db.read(|x| {
            x.query(
                "SELECT leader_id, follower_id, index_uuid, key_id, expires_at, created_at, change, raised_by FROM search_follow_grants WHERE leader_id = ?1 ORDER BY follower_id, index_uuid",
                params![leader_id],
                follow_grant_row,
            )
        })?)
    }

    /// The grant `leader_id` gave `follower_id` for its index `index_uuid`.
    pub async fn follow_grant(&self, leader_id: &str, follower_id: &str, index_uuid: &str) -> anyhow::Result<Option<crate::follows::FollowGrantRow>> {
        Ok(self.db.read(|x| {
            x.query_row(
                "SELECT leader_id, follower_id, index_uuid, key_id, expires_at, created_at, change, raised_by FROM search_follow_grants WHERE leader_id = ?1 AND follower_id = ?2 AND index_uuid = ?3",
                params![leader_id, follower_id, index_uuid],
                follow_grant_row,
            )
            .optional()
        })?)
    }

    /// Deletes grants of `leader_id`: `(follower id, index uuid)` each.
    pub async fn delete_follow_grants(&self, leader_id: &str, grants: &[(String, String)]) -> anyhow::Result<()> {
        self.db.write(|x| {
            for (follower, index_uuid) in grants {
                x.execute("DELETE FROM search_follow_grants WHERE leader_id = ?1 AND follower_id = ?2 AND index_uuid = ?3", params![leader_id, follower, index_uuid])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Stores what a node handed on of a cluster's search analytics, in one transaction: the
    /// rows of `cleared` indices go (and, when `enabled` lists the indices with analytics on,
    /// those of every other index), then each (index, unix hour, bucket) adds up in the index's
    /// hour and day rings. A slot holding the same bucket adds up; one holding an older bucket is
    /// replaced; one holding a newer one (a node whose clock is behind) is kept.
    pub async fn record_analytics(&self, id: &str, cleared: &[String], enabled: Option<&[String]>, hours: &[(String, u64, search_es::analytics::Bucket)]) -> anyhow::Result<()> {
        if cleared.is_empty() && enabled.is_none() && hours.is_empty() {
            return Ok(());
        }
        self.db.write(|x| {
            // A suggestions row holds query text too (its sample): it goes with the analytics.
            for i in cleared {
                x.execute("DELETE FROM search_analytics WHERE cluster_id = ?1 AND idx = ?2", params![id, i])?;
                x.execute("DELETE FROM search_suggestions WHERE cluster_id = ?1 AND idx = ?2", params![id, i])?;
            }
            if let Some(on) = enabled {
                let mut kept: Vec<String> = x.query("SELECT DISTINCT idx FROM search_analytics WHERE cluster_id = ?1", params![id], |r| r.get(0))?;
                let suggested: Vec<String> = x.query("SELECT idx FROM search_suggestions WHERE cluster_id = ?1", params![id], |r| r.get(0))?;
                kept.extend(suggested);
                for i in kept.iter().filter(|i| !on.contains(i)) {
                    x.execute("DELETE FROM search_analytics WHERE cluster_id = ?1 AND idx = ?2", params![id, i])?;
                    x.execute("DELETE FROM search_suggestions WHERE cluster_id = ?1 AND idx = ?2", params![id, i])?;
                }
            }
            for (idx, hour, bucket) in hours {
                let t = (*hour).min(i64::MAX as u64 / 3600) as i64 * 3600;
                for (res, slots) in [(3600, ANALYTICS_HOUR_SLOTS), (86_400, ANALYTICS_DAY_SLOTS)] {
                    let at = t - t.rem_euclid(res);
                    let slot = (at / res).rem_euclid(slots);
                    let (top, empty) = analytics_caps(res);
                    let kept: Option<(i64, String)> = x
                        .query_row("SELECT at, data FROM search_analytics WHERE cluster_id = ?1 AND idx = ?2 AND res = ?3 AND slot = ?4", params![id, idx, res, slot], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    let mut merged = match kept {
                        Some((a, data)) if a == at => search_es::analytics::Bucket::decode(&data, top, empty),
                        Some((a, _)) if a > at => continue,
                        _ => search_es::analytics::Bucket::new(top, empty),
                    }
                    .with_shown(analytics_cell_queries(res));
                    merged.merge(bucket);
                    x.execute(
                        "INSERT INTO search_analytics (cluster_id, idx, res, slot, at, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT (cluster_id, idx, res, slot) DO UPDATE SET at = excluded.at, data = excluded.data",
                        params![id, idx, res, slot, at, merged.encode()],
                    )?;
                }
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Adds what a node counted of a cluster's experiments, by variant, in one transaction.
    pub async fn record_experiments(&self, id: &str, counts: &[(search_es::analytics::VariantKey, search_es::analytics::VariantStats)]) -> anyhow::Result<()> {
        if counts.is_empty() {
            return Ok(());
        }
        self.db.write(|x| {
            for ((app, exp, variant), s) in counts {
                let n = |v: u64| v.min(i64::MAX as u64) as i64;
                let milli = (s.value * 1000.0).round().clamp(0.0, i64::MAX as f64) as i64;
                x.execute(
                    "INSERT INTO search_experiments (cluster_id, app, experiment, variant, searches, clicks, conversions, value_milli) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (cluster_id, app, experiment, variant) DO UPDATE SET searches = search_experiments.searches + excluded.searches,
                       clicks = search_experiments.clicks + excluded.clicks, conversions = search_experiments.conversions + excluded.conversions,
                       value_milli = search_experiments.value_milli + excluded.value_milli",
                    params![id, app, exp, variant, n(s.searches), n(s.clicks), n(s.conversions), milli],
                )?;
                // The histogram adds up bucket by bucket: read, add, write, in this transaction.
                let kept: Option<(Option<i64>, Option<String>)> = x
                    .query_row("SELECT no_hits, latency FROM search_experiments WHERE cluster_id = ?1 AND app = ?2 AND experiment = ?3 AND variant = ?4", params![id, app, exp, variant], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let (no_hits, latency) = kept.unwrap_or((None, None));
                let mut hist = latency_of(latency.as_deref());
                for (a, b) in hist.iter_mut().zip(s.latency) {
                    *a = a.saturating_add(b);
                }
                x.execute(
                    "UPDATE search_experiments SET no_hits = ?5, latency = ?6 WHERE cluster_id = ?1 AND app = ?2 AND experiment = ?3 AND variant = ?4",
                    params![id, app, exp, variant, no_hits.unwrap_or(0).saturating_add(n(s.no_hits)), serde_json::to_string(&hist.to_vec()).unwrap_or_default()],
                )?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// A cluster's experiments' counts, by (application, experiment, variant).
    pub async fn experiments(&self, id: &str) -> anyhow::Result<Vec<(search_es::analytics::VariantKey, search_es::analytics::VariantStats)>> {
        type ExpRow = (String, String, String, i64, i64, i64, i64, Option<i64>, Option<String>);
        let rows: Vec<ExpRow> = self.db.read(|x| {
            x.query(
                "SELECT app, experiment, variant, searches, clicks, conversions, value_milli, no_hits, latency FROM search_experiments WHERE cluster_id = ?1 ORDER BY app, experiment, variant",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
        })?;
        let u = |v: i64| u64::try_from(v).unwrap_or(0);
        Ok(rows
            .into_iter()
            .map(|(a, e, v, s, c, cv, m, z, l)| {
                let stats = search_es::analytics::VariantStats { searches: u(s), clicks: u(c), conversions: u(cv), value: m as f64 / 1000.0, no_hits: u(z.unwrap_or(0)), latency: latency_of(l.as_deref()) };
                ((a, e, v), stats)
            })
            .collect())
    }

    /// A cluster's analytics buckets of `res` seconds (3600 or 86400) from `since` (unix
    /// seconds), of index `idx` or of every index: (index, start, bucket), oldest first.
    pub async fn analytics_since(&self, id: &str, idx: Option<&str>, res: i64, since: i64) -> anyhow::Result<Vec<(String, i64, search_es::analytics::Bucket)>> {
        let rows: Vec<(String, i64, String)> = self.db.read(|x| match idx {
            Some(i) => x.query(
                "SELECT idx, at, data FROM search_analytics WHERE cluster_id = ?1 AND idx = ?2 AND res = ?3 AND at >= ?4 ORDER BY at",
                params![id, i, res, since],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ),
            None => x.query("SELECT idx, at, data FROM search_analytics WHERE cluster_id = ?1 AND res = ?2 AND at >= ?3 ORDER BY at", params![id, res, since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))),
        })?;
        let (top, empty) = analytics_caps(res);
        Ok(rows.into_iter().map(|(i, at, d)| (i, at, search_es::analytics::Bucket::decode(&d, top, empty))).collect())
    }

    /// The indices a cluster keeps analytics of.
    pub async fn analytics_indices(&self, id: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.db.read(|x| x.query("SELECT DISTINCT idx FROM search_analytics WHERE cluster_id = ?1 ORDER BY idx", params![id], |r| r.get(0)))?)
    }

    /// A cluster's query suggestion rows (`crate::suggestions`), by index.
    pub async fn suggestions(&self, id: &str) -> anyhow::Result<Vec<SuggestionsRow>> {
        let sql = format!("SELECT {SUGGESTION_COLS} FROM search_suggestions WHERE cluster_id = ?1 ORDER BY idx");
        Ok(self.db.read(|x| x.query(&sql, params![id], suggestions_row))?)
    }

    /// Index `idx`'s query suggestion row.
    pub async fn suggestion(&self, id: &str, idx: &str) -> anyhow::Result<Option<SuggestionsRow>> {
        let sql = format!("SELECT {SUGGESTION_COLS} FROM search_suggestions WHERE cluster_id = ?1 AND idx = ?2");
        Ok(self.db.read(|x| x.query_row(&sql, params![id, idx], suggestions_row).optional())?)
    }

    /// Writes a query suggestion row whole.
    pub async fn put_suggestion(&self, id: &str, r: &SuggestionsRow) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute(
                "INSERT INTO search_suggestions (cluster_id, idx, config, due_at, attempted_at, built_at, built_index, count, took_ms, digest, error, sample)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT (cluster_id, idx) DO UPDATE SET config = excluded.config, due_at = excluded.due_at, attempted_at = excluded.attempted_at,
                   built_at = excluded.built_at, built_index = excluded.built_index, count = excluded.count, took_ms = excluded.took_ms,
                   digest = excluded.digest, error = excluded.error, sample = excluded.sample",
                params![id, r.index, r.config, r.due_at, r.attempted_at, r.built_at, r.built_index, r.count, r.took_ms, r.digest, r.error, r.sample],
            )
        })?;
        Ok(())
    }

    /// Forgets index `idx`'s query suggestions (turned off, or the index is gone).
    pub async fn delete_suggestion(&self, id: &str, idx: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("DELETE FROM search_suggestions WHERE cluster_id = ?1 AND idx = ?2", params![id, idx]))?;
        Ok(())
    }

    /// Sets when index `idx`'s suggestions are next due (ms), and when they were last looked
    /// at when `attempted_at` is given (a check that found nothing to change).
    pub async fn set_suggestion_due(&self, id: &str, idx: &str, due_at: i64, attempted_at: Option<i64>) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute(
                "UPDATE search_suggestions SET due_at = ?3, attempted_at = COALESCE(?4, attempted_at) WHERE cluster_id = ?1 AND idx = ?2",
                params![id, idx, due_at, attempted_at],
            )
        })?;
        Ok(())
    }

    /// Suggestion rows of live clusters not at their spend cap, due by `now_ms`, soonest first:
    /// (cluster id, row). A capped cluster's rows wait until the cap lifts, never ahead of others'.
    pub async fn due_suggestions(&self, now_ms: i64) -> anyhow::Result<Vec<(String, SuggestionsRow)>> {
        let cols: String = SUGGESTION_COLS.split(", ").map(|c| format!("s.{c}")).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT s.cluster_id, {cols} FROM search_suggestions s JOIN search_clusters c ON c.id = s.cluster_id
             WHERE c.deleting = 0 AND c.deleted_at IS NULL AND c.spend_capped_at IS NULL AND s.due_at <= ?1 ORDER BY s.due_at LIMIT 100"
        );
        Ok(self.db.read(|x| {
            x.query(&sql, params![now_ms], |r| {
                let id: String = r.get(0)?;
                Ok((id, suggestions_row_at(r, 1)?))
            })
        })?)
    }

    /// Replaces cluster `id`'s stream wake rows with `rows` (as it unloads, at `now`). A row whose
    /// cursor didn't move since keeps what it was woken for; if a wake was for it, that wake read
    /// nothing it could keep (an index refusing writes, say), so the row backs off (`first_ms`,
    /// doubling) rather than wake the cluster again at every look while records keep coming.
    pub async fn put_stream_wakes(&self, id: &str, rows: &[StreamWakeRow], now: i64, first_ms: i64) -> anyhow::Result<()> {
        self.db.write(|x| {
            let sql = format!("SELECT {STREAM_WAKE_COLS} FROM search_stream_wakes WHERE cluster_id = ?1");
            let old = x.query(&sql, params![id], |r| stream_wake_row_at(r, 0))?;
            x.execute("DELETE FROM search_stream_wakes WHERE cluster_id = ?1", params![id])?;
            for r in rows {
                let (mut due_at, mut woke_for, mut fails) = (r.due_at, None, 0);
                if let Some(o) = old.iter().find(|o| o.connector == r.connector && o.cursor == r.cursor) {
                    woke_for = o.woke_for.clone();
                    fails = o.fails;
                    if woke_for.is_some() {
                        fails += 1;
                        due_at = due_at.map(|d| d.max(now.saturating_add(stream_wake_backoff(first_ms, fails))));
                    }
                }
                x.execute(
                    "INSERT INTO search_stream_wakes (cluster_id, connector, stream, topic, maker, cursor, start, crons, due_at, woke_for, fails)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![id, r.connector, r.stream, r.topic, r.maker, r.cursor, r.start, r.crons, due_at, woke_for, fails],
                )?;
            }
            Ok::<(), code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Cluster `id` loaded: its own scheduler runs its stream connectors, so the sweep leaves its
    /// rows until it unloads again.
    pub async fn pause_stream_wakes(&self, id: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_stream_wakes SET due_at = NULL WHERE cluster_id = ?1", params![id]))?;
        Ok(())
    }

    /// Sets when connector `connector`'s row is looked at next, what it was woken for, and its
    /// failures in a row.
    pub async fn set_stream_wake(&self, id: &str, connector: &str, due_at: Option<i64>, woke_for: Option<&str>, fails: i64) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute("UPDATE search_stream_wakes SET due_at = ?3, woke_for = ?4, fails = ?5 WHERE cluster_id = ?1 AND connector = ?2", params![id, connector, due_at, woke_for, fails])
        })?;
        Ok(())
    }

    /// Cluster `id`'s stream wake rows, by connector.
    pub async fn stream_wakes(&self, id: &str) -> anyhow::Result<Vec<StreamWakeRow>> {
        let sql = format!("SELECT {STREAM_WAKE_COLS} FROM search_stream_wakes WHERE cluster_id = ?1 ORDER BY connector");
        Ok(self.db.read(|x| x.query(&sql, params![id], |r| stream_wake_row_at(r, 0)))?)
    }

    /// Forgets cluster `id`'s stream wake rows (it's gone).
    pub async fn delete_stream_wakes(&self, id: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("DELETE FROM search_stream_wakes WHERE cluster_id = ?1", params![id]))?;
        Ok(())
    }

    /// Stream wake rows of live clusters not at their spend cap, due by `now_ms`, soonest first:
    /// (cluster id, row). A capped cluster's rows wait, still due, until the cap lifts, and never
    /// hold up other clusters' rows.
    pub async fn due_stream_wakes(&self, now_ms: i64) -> anyhow::Result<Vec<(String, StreamWakeRow)>> {
        let cols: String = STREAM_WAKE_COLS.split(", ").map(|c| format!("w.{c}")).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT w.cluster_id, {cols} FROM search_stream_wakes w JOIN search_clusters c ON c.id = w.cluster_id
             WHERE c.deleting = 0 AND c.deleted_at IS NULL AND c.spend_capped_at IS NULL AND w.due_at IS NOT NULL AND w.due_at <= ?1 ORDER BY w.due_at LIMIT 200"
        );
        Ok(self.db.read(|x| {
            x.query(&sql, params![now_ms], |r| {
                let id: String = r.get(0)?;
                Ok((id, stream_wake_row_at(r, 1)?))
            })
        })?)
    }

    /// The latest figures metering saw. A change of `stored_bytes` is logged at `at` for the
    /// storage integral (one row per change: the update locks the cluster's row first, so nodes
    /// metering it at once during a handoff take turns).
    pub async fn set_stats(&self, id: &str, at: i64, indices: i64, docs: i64, stored_bytes: i64) -> anyhow::Result<()> {
        self.set_stats_kept(id, at, indices, docs, stored_bytes, None).await
    }

    /// [`Store::set_stats`], with what the cluster's history and backups keep beyond its latest
    /// commit points (`kept`; `None`: as last seen): the storage log holds both together, what is
    /// billed.
    pub async fn set_stats_kept(&self, id: &str, at: i64, indices: i64, docs: i64, stored_bytes: i64, kept: Option<i64>) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute(
                "UPDATE search_clusters SET indices = ?2, docs = ?3, stored_bytes = ?4, kept_bytes = COALESCE(?5, kept_bytes) WHERE id = ?1",
                params![id, indices, docs, stored_bytes, kept],
            )?;
            let kept: i64 = x.query_row("SELECT kept_bytes FROM search_clusters WHERE id = ?1", params![id], |r| r.get(0)).optional()?.unwrap_or(0);
            let billed = stored_bytes.saturating_add(kept);
            let last: Option<i64> =
                x.query_row("SELECT bytes FROM search_storage WHERE cluster_id = ?1 ORDER BY at DESC, rowid DESC LIMIT 1", params![id], |r| r.get(0)).optional()?;
            if last != Some(billed) {
                x.execute("INSERT INTO search_storage (cluster_id, at, bytes) VALUES (?1, ?2, ?3)", params![id, at, billed])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// [`SearchCluster::own_bytes`], as metering last saw it.
    pub async fn set_own_bytes(&self, id: &str, own_bytes: i64) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("UPDATE search_clusters SET own_bytes = ?2 WHERE id = ?1", params![id, own_bytes]).map(drop))?;
        Ok(())
    }

    pub async fn record_usage(&self, id: &str, u: &UsageSample) -> anyhow::Result<()> {
        self.db.write(|x| {
            x.execute(
                "INSERT INTO search_usage (cluster_id, at, seconds, loaded_bytes, requests, inference_ms, input_tokens, output_tokens, request_cpu_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![id, u.at, u.seconds, u.loaded_bytes, u.requests, u.inference_ms, u.input_tokens, u.output_tokens, u.request_cpu_ms],
            )?;
            // The same interval in its month's rollup, in the same transaction.
            x.execute(
                "INSERT INTO search_usage_months (cluster_id, month, seconds, byte_seconds, requests, inference_ms, request_cpu_ms, input_tokens, output_tokens, peak_loaded_bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (cluster_id, month) DO UPDATE SET seconds = search_usage_months.seconds + excluded.seconds,
                   byte_seconds = search_usage_months.byte_seconds + excluded.byte_seconds, requests = search_usage_months.requests + excluded.requests,
                   inference_ms = search_usage_months.inference_ms + excluded.inference_ms, request_cpu_ms = search_usage_months.request_cpu_ms + excluded.request_cpu_ms,
                   input_tokens = search_usage_months.input_tokens + excluded.input_tokens, output_tokens = search_usage_months.output_tokens + excluded.output_tokens,
                   peak_loaded_bytes = CASE WHEN excluded.peak_loaded_bytes > search_usage_months.peak_loaded_bytes THEN excluded.peak_loaded_bytes
                     ELSE search_usage_months.peak_loaded_bytes END",
                params![id, month_start(u.at), u.seconds, u.seconds as f64 * u.loaded_bytes as f64, u.requests, u.inference_ms, u.request_cpu_ms, u.input_tokens, u.output_tokens, u.loaded_bytes],
            )
        })?;
        Ok(())
    }

    /// Adds minutes of request metrics (unix minute, what it saw) to the cluster's minute and
    /// hour rings, in one transaction: a slot holding the same bucket adds up, one holding an
    /// older bucket (a day or two weeks ago) is replaced.
    pub async fn record_metrics(&self, id: &str, minutes: &[(u64, Stats)]) -> anyhow::Result<()> {
        if minutes.is_empty() {
            return Ok(());
        }
        self.db.write(|x| {
            for (minute, stats) in minutes {
                let t = (*minute).min(i64::MAX as u64 / 60) as i64 * 60;
                for (res, slots) in [(60, MINUTE_SLOTS), (3600, HOUR_SLOTS)] {
                    let at = t - t.rem_euclid(res);
                    let slot = (at / res).rem_euclid(slots);
                    let kept: Option<(i64, String)> = x
                        .query_row("SELECT at, data FROM search_metrics WHERE cluster_id = ?1 AND res = ?2 AND slot = ?3", params![id, res, slot], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()?;
                    let mut merged = match kept {
                        Some((a, data)) if a == at => Stats::decode(&data),
                        // An older bucket's slot (or a newer one's, from a node whose clock is
                        // ahead: the newer is kept).
                        Some((a, _)) if a > at => continue,
                        _ => Stats::default(),
                    };
                    merged.merge(stats);
                    x.execute(
                        "INSERT INTO search_metrics (cluster_id, res, slot, at, data) VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT (cluster_id, res, slot) DO UPDATE SET at = excluded.at, data = excluded.data",
                        params![id, res, slot, at, merged.encode()],
                    )?;
                }
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// The cluster's buckets of `res` seconds (60 or 3600) from `since` (unix seconds), oldest
    /// first.
    pub async fn metrics_since(&self, id: &str, res: i64, since: i64) -> anyhow::Result<Vec<(i64, Stats)>> {
        let rows: Vec<(i64, String)> = self.db.read(|x| {
            x.query("SELECT at, data FROM search_metrics WHERE cluster_id = ?1 AND res = ?2 AND at >= ?3 ORDER BY at", params![id, res, since], |r| Ok((r.get(0)?, r.get(1)?)))
        })?;
        Ok(rows.into_iter().map(|(at, d)| (at, Stats::decode(&d))).collect())
    }

    /// Adds minutes of browser keys' usage (key id, unix minute, what it saw) to each key's minute
    /// and hour rings, as [`Store::record_metrics`] adds metrics, in one transaction; then drops
    /// rows past their ring (`now`, unix seconds) and the rows of all but the
    /// [`search_server::browser::MAX_KEYS_COUNTED`] keys with the newest buckets.
    pub async fn record_browser_usage(&self, id: &str, minutes: &[(String, u64, KeyStats)], now: i64) -> anyhow::Result<()> {
        if minutes.is_empty() {
            return Ok(());
        }
        self.db.write(|x| {
            for (key, minute, stats) in minutes {
                let t = (*minute).min(i64::MAX as u64 / 60) as i64 * 60;
                for (res, slots) in [(60, MINUTE_SLOTS), (3600, HOUR_SLOTS)] {
                    let at = t - t.rem_euclid(res);
                    let slot = (at / res).rem_euclid(slots);
                    let kept: Option<(i64, String)> = x
                        .query_row(
                            "SELECT at, data FROM search_browser_usage WHERE cluster_id = ?1 AND key_id = ?2 AND res = ?3 AND slot = ?4",
                            params![id, key, res, slot],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let mut merged = match kept {
                        Some((a, data)) if a == at => KeyStats::decode(&data),
                        Some((a, _)) if a > at => continue,
                        _ => KeyStats::default(),
                    };
                    merged.merge(stats);
                    x.execute(
                        "INSERT INTO search_browser_usage (cluster_id, key_id, res, slot, at, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                         ON CONFLICT (cluster_id, key_id, res, slot) DO UPDATE SET at = excluded.at, data = excluded.data",
                        params![id, key, res, slot, at, merged.encode()],
                    )?;
                }
            }
            x.execute(
                "DELETE FROM search_browser_usage WHERE cluster_id = ?1 AND ((res = 60 AND at <= ?2) OR (res = 3600 AND at <= ?3))",
                params![id, now - MINUTE_SLOTS * 60, now - HOUR_SLOTS * 3600],
            )?;
            let keys: Vec<(String, i64)> = x.query("SELECT key_id, MAX(at) FROM search_browser_usage WHERE cluster_id = ?1 GROUP BY key_id", params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if keys.len() > search_server::browser::MAX_KEYS_COUNTED {
                let mut keys = keys;
                keys.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (k, _) in &keys[search_server::browser::MAX_KEYS_COUNTED..] {
                    x.execute("DELETE FROM search_browser_usage WHERE cluster_id = ?1 AND key_id = ?2", params![id, k])?;
                }
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// Browser keys' usage buckets of `res` seconds (60 or 3600) from `since` (unix seconds):
    /// one key's, or every key's; key id, bucket start, oldest first.
    pub async fn browser_usage_since(&self, id: &str, key: Option<&str>, res: i64, since: i64) -> anyhow::Result<Vec<(String, i64, KeyStats)>> {
        let rows: Vec<(String, i64, String)> = self.db.read(|x| match key {
            Some(k) => x.query(
                "SELECT key_id, at, data FROM search_browser_usage WHERE cluster_id = ?1 AND key_id = ?2 AND res = ?3 AND at >= ?4 ORDER BY at",
                params![id, k, res, since],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ),
            None => x.query(
                "SELECT key_id, at, data FROM search_browser_usage WHERE cluster_id = ?1 AND res = ?2 AND at >= ?3 ORDER BY at",
                params![id, res, since],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ),
        })?;
        Ok(rows.into_iter().map(|(k, at, d)| (k, at, KeyStats::decode(&d))).collect())
    }

    /// Drops a revoked browser key's usage.
    pub async fn delete_browser_usage(&self, id: &str, key: &str) -> anyhow::Result<()> {
        self.db.write(|x| x.execute("DELETE FROM search_browser_usage WHERE cluster_id = ?1 AND key_id = ?2", params![id, key]))?;
        Ok(())
    }

    /// Appends slow log entries (unix ms, the entry as JSON), oldest first, and keeps the
    /// cluster's newest [`search_es::slowlog::MAX_ENTRIES`].
    pub async fn record_slowlog(&self, id: &str, entries: &[(i64, String)]) -> anyhow::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let keep = search_es::slowlog::MAX_ENTRIES as i64;
        self.db.write(|x| {
            for (at, data) in entries {
                x.execute("INSERT INTO search_slowlog (cluster_id, at, data) VALUES (?1, ?2, ?3)", params![id, at, data])?;
            }
            // The oldest past the newest `keep`.
            // Exports read by `rowid` (`exports.rs`). On Postgres it's given out before the commit, so
            // this reading matters to them: two writes that overlap conflict here, and the one that
            // runs again takes new numbers. Without it a line could come in behind an export's place.
            let edge: Option<(i64, i64)> = x
                .query_row(
                    "SELECT at, rowid FROM search_slowlog WHERE cluster_id = ?1 ORDER BY at DESC, rowid DESC LIMIT 1 OFFSET ?2",
                    params![id, keep - 1],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((at, rowid)) = edge {
                x.execute("DELETE FROM search_slowlog WHERE cluster_id = ?1 AND (at < ?2 OR (at = ?2 AND rowid < ?3))", params![id, at, rowid])?;
            }
            Ok::<_, code_sql::Error>(())
        })?;
        Ok(())
    }

    /// The cluster's slow log entries, newest first.
    pub async fn slowlog(&self, id: &str) -> anyhow::Result<Vec<String>> {
        Ok(self.db.read(|x| x.query("SELECT data FROM search_slowlog WHERE cluster_id = ?1 ORDER BY at DESC, rowid DESC", params![id], |r| r.get(0)))?)
    }

    /// Totals over `[since, now]`.
    pub async fn usage_since(&self, id: &str, since: i64, now: i64) -> anyhow::Result<UsageTotals> {
        type Sums = (i64, f64, i64, i64, i64, i64, i64, i64);
        let (seconds, byte_seconds, requests, peak, inference_ms, input_tokens, output_tokens, request_cpu_ms): Sums = self.db.read(|x| {
            x.query_row(
                "SELECT COALESCE(SUM(seconds), 0), COALESCE(SUM(CAST(seconds AS REAL) * loaded_bytes), 0.0), COALESCE(SUM(requests), 0),
                        COALESCE(MAX(loaded_bytes), 0), COALESCE(SUM(inference_ms), 0), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                        COALESCE(SUM(request_cpu_ms), 0)
                 FROM search_usage WHERE cluster_id = ?1 AND at >= ?2",
                params![id, since],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
        })?;
        Ok(UsageTotals {
            loaded_seconds: seconds,
            loaded_gib_hours: byte_seconds / GIB / 3600.0,
            requests,
            peak_loaded_bytes: peak,
            inference_cpu_seconds: inference_ms as f64 / 1000.0,
            request_cpu_seconds: request_cpu_ms as f64 / 1000.0,
            input_tokens,
            output_tokens,
            stored_gib_months: self.storage_byte_seconds(id, since, now).await? / GIB / MONTH_SECONDS,
        })
    }

    /// The integral of stored bytes over `[since, now]`: the size in effect at `since` (the last
    /// change before it) and every change after.
    pub async fn storage_byte_seconds(&self, id: &str, since: i64, now: i64) -> anyhow::Result<f64> {
        let points: Vec<(i64, i64)> = self.db.read(|x| {
            let before: Option<i64> = x
                .query_row("SELECT bytes FROM search_storage WHERE cluster_id = ?1 AND at < ?2 ORDER BY at DESC, rowid DESC LIMIT 1", params![id, since], |r| r.get(0))
                .optional()?;
            let mut v: Vec<(i64, i64)> = before.map(|b| (since, b)).into_iter().collect();
            v.extend(x.query("SELECT at, bytes FROM search_storage WHERE cluster_id = ?1 AND at >= ?2 AND at <= ?3 ORDER BY at, rowid", params![id, since, now], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?);
            Ok::<_, code_sql::Error>(v)
        })?;
        Ok(integrate(&points, now))
    }
}

/// Whom new cluster `c`'s name may be held for, as its row says it ([`Store::insert_by`]).
fn held_for(c: &SearchCluster) -> Vec<String> {
    let known: Vec<String> = c.project_id.iter().chain(c.counted_toward().map(str::to_string).as_ref()).cloned().collect();
    if known.is_empty() { vec![OPERATORS.to_string()] } else { known }
}

/// Whose a cluster is for its name (`c`, with its parent `p`): its project, a branch's its parent's
/// (a branch is recorded there only later), else its owner or who made it, else the operator.
const NAME_TENANT: &str = "COALESCE(c.project_id, p.project_id, c.owner, c.made_by, '')";
const NAME_FROM: &str = "FROM search_clusters c LEFT JOIN search_clusters p ON p.id = c.parent_id";

fn tenant_of(x: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<String> {
    x.query_row(&format!("SELECT {NAME_TENANT} {NAME_FROM} WHERE c.id = ?1"), params![id], |r| r.get(0))
}

/// Whether `name` is held at `now` (Unix seconds) for another tenant than those of `by`; never from
/// cluster `own`, whose name it was.
fn name_held(x: &code_sql::Conn<'_>, name: &str, by: &[String], own: Option<&str>, now: i64) -> code_sql::Result<bool> {
    let held: Option<(String, String)> =
        x.query_row("SELECT tenant, cluster_id FROM search_held_names WHERE name = ?1 AND held_until > ?2", params![name, now], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    Ok(held.is_some_and(|(tenant, cluster)| own != Some(cluster.as_str()) && !by.contains(&tenant)))
}

/// Holds the name cluster `id` has, or had when its row is a deleted one's, from `at` (Unix seconds)
/// for its tenant.
fn hold_name(x: &code_sql::Conn<'_>, id: &str, at: i64) -> code_sql::Result<()> {
    x.execute("DELETE FROM search_held_names WHERE held_until <= ?1", params![at])?;
    x.execute(
        &format!(
            "INSERT INTO search_held_names (name, cluster_id, tenant, held_until) SELECT COALESCE(c.deleted_name, c.name), c.id, {NAME_TENANT}, CAST(?2 AS BIGINT) {NAME_FROM} WHERE c.id = ?1
             ON CONFLICT (name) DO UPDATE SET cluster_id = excluded.cluster_id, tenant = excluded.tenant, held_until = excluded.held_until"
        ),
        params![id, at + NAME_HELD_S],
    )?;
    Ok(())
}

/// Holds the names of clusters deleted before names were held, once for the catalog: the newest of
/// each name, unless another cluster has it again (its own row keeps it until its storage is cleared).
fn hold_names_from_before(db: &Db) -> code_sql::Result<()> {
    let now = db.now_ms()? / 1000;
    db.write(|x| {
        if x.execute("INSERT INTO search_node_settings (k, v) VALUES ('names_held_from', ?1) ON CONFLICT (k) DO NOTHING", params![now])? == 0 {
            return Ok::<_, code_sql::Error>(());
        }
        let mut gone: Vec<(String, String, String, i64)> = x.query(
            &format!("SELECT c.deleted_name, c.id, {NAME_TENANT}, c.deleted_at {NAME_FROM} WHERE c.deleted_at > ?1 AND c.deleted_name IS NOT NULL"),
            params![now - NAME_HELD_S],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        gone.extend(x.query(
            "SELECT name, cluster_id, COALESCE(project_id, owner, made_by, ''), deleted_at FROM search_purged WHERE deleted_at > ?1",
            params![now - NAME_HELD_S],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?);
        gone.sort_by_key(|(_, _, _, at)| std::cmp::Reverse(*at));
        for (name, id, tenant, at) in gone {
            x.execute(
                "INSERT INTO search_held_names (name, cluster_id, tenant, held_until) SELECT ?1, ?2, ?3, CAST(?4 AS BIGINT) WHERE NOT EXISTS (SELECT 1 FROM search_clusters WHERE name = ?1 AND id <> ?2)
                 ON CONFLICT (name) DO NOTHING",
                params![name, id, tenant, at + NAME_HELD_S],
            )?;
        }
        Ok(())
    })
}

/// Whether `owner` may have one more always-on cluster: `None` unless `idle_timeout_s` is 0, the
/// cap is set, and (for an existing cluster `id`) it isn't always-on already, so a cluster that
/// already is keeps its other settings changeable when the cap is lowered.
/// Whether one more cluster of `owner` (with `idle_timeout_s`) is past one of `caps`.
fn over_caps(x: &code_sql::Conn<'_>, owner: &str, idle_timeout_s: i64, caps: Caps) -> code_sql::Result<Option<Over>> {
    if caps.clusters > 0 {
        let count: i64 = x.query_row(&format!("SELECT COUNT(*) FROM search_clusters WHERE {COUNTED}"), params![owner], |r| r.get(0))?;
        if count >= caps.clusters {
            return Ok(Some(Over::Clusters { cap: caps.clusters, count }));
        }
    }
    over_always_on(x, owner, None, idle_timeout_s, caps)
}

fn over_always_on(x: &code_sql::Conn<'_>, owner: &str, id: Option<&str>, idle_timeout_s: i64, caps: Caps) -> code_sql::Result<Option<Over>> {
    if idle_timeout_s != 0 || caps.always_on <= 0 {
        return Ok(None);
    }
    if let Some(id) = id {
        let was: Option<i64> = x.query_row("SELECT idle_timeout_s FROM search_clusters WHERE id = ?1", params![id], |r| r.get(0)).optional()?;
        if was == Some(0) {
            return Ok(None);
        }
    }
    let count: i64 = x.query_row(&format!("SELECT COUNT(*) FROM search_clusters WHERE {COUNTED} AND idle_timeout_s = 0"), params![owner], |r| r.get(0))?;
    Ok((count >= caps.always_on).then_some(Over::AlwaysOn { cap: caps.always_on, count }))
}

/// The integral of a step function given as `(from, value)` points (sorted by time) up to `end`.
pub fn integrate(points: &[(i64, i64)], end: i64) -> f64 {
    let mut total = 0.0;
    for (i, &(at, v)) in points.iter().enumerate() {
        let until = points.get(i + 1).map_or(end, |p| p.0).min(end);
        if until > at {
            total += (until - at) as f64 * v as f64;
        }
    }
    total
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn cluster(id: &str, name: &str) -> SearchCluster {
        SearchCluster {
            id: id.into(),
            name: name.into(),
            region: "local".into(),
            flavor: "elasticsearch".into(),
            password: "pw".into(),
            idle_timeout_s: 300,
            max_in_flight: 64,
            max_body_mb: 100,
            destructive_requires_name: true,
            parent_id: None,
            parent_at: None,
            created_at: 1,
            password_rotated_at: None,
            indices: 0,
            docs: 0,
            stored_bytes: 0,
            own_bytes: 0,
            loaded_on: None,
            wake_at: None,
            owner: None,
            made_by: None,
            restored_at: None,
            delete_stopped: None,
            ip_allowlist: Vec::new(),
            cors: None,
            browser_per_minute: None,
            inherit_pending: false,
            reindex_whitelist: Vec::new(),
            protected: false,
            project_id: None,
            parent_now: false,
            spend_cap_usd: None,
            spend_capped_at: None,
            history_s: None,
            expires_at: None,
            kept_bytes: 0,
            history_from: None,
        }
    }

    async fn crud(s: &Store) {
        let c = cluster("srch_a", "app");
        assert_eq!(s.insert(&c, Caps::NONE).await.unwrap(), Inserted::Yes);
        assert_eq!(s.insert(&c, Caps::NONE).await.unwrap(), Inserted::Taken, "ids are unique");
        assert_eq!(s.insert(&cluster("srch_b", "app"), Caps::NONE).await.unwrap(), Inserted::Taken, "names are unique");
        assert_eq!(s.by_name("app").await.unwrap().unwrap().id, "srch_a");
        let mut child = cluster("srch_c", "app-dev");
        child.parent_id = Some("srch_a".into());
        child.parent_at = Some(5);
        child.created_at = 2;
        assert_eq!(s.insert(&child, Caps::NONE).await.unwrap(), Inserted::Yes);
        assert_eq!(s.children("srch_a").await.unwrap().len(), 1);
        let mut mine = cluster("srch_m", "mine");
        mine.owner = Some("usr_a".into());
        mine.created_at = 3;
        assert_eq!(s.insert(&mine, Caps::NONE).await.unwrap(), Inserted::Yes);
        assert_eq!(s.list_owned("usr_a").await.unwrap().iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["srch_m"]);
        assert!(s.list_owned("usr_b").await.unwrap().is_empty());
        assert_eq!(s.owner_of("mine").unwrap(), Some(Some("usr_a".into())));
        assert_eq!(s.owner_of("srch_a").unwrap(), Some(None));
        assert_eq!(s.owner_of("nope").unwrap(), None);
        s.delete("srch_m").await.unwrap();
        let mut c = s.get("srch_a").await.unwrap().unwrap();
        c.flavor = "opensearch".into();
        c.password = "new".into();
        c.max_in_flight = 8;
        s.update(&c, Caps::NONE).await.unwrap().unwrap();
        let back = s.get("srch_a").await.unwrap().unwrap();
        assert_eq!((back.flavor.as_str(), back.password.as_str(), back.max_in_flight), ("opensearch", "new", 8));
        assert_eq!(s.list().await.unwrap().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["app", "app-dev"]);
        assert!(s.always_on().await.unwrap().is_empty());
        c.idle_timeout_s = 0;
        s.update(&c, Caps::NONE).await.unwrap().unwrap();
        assert_eq!(s.always_on().await.unwrap().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["app"]);
        assert!(s.hide("srch_a", "h", Some("deleted_srch_a_x"), 100, true).await.unwrap());
        assert!(s.always_on().await.unwrap().is_empty(), "a cluster being deleted is never loaded");
        assert!(!s.show("srch_a", "other", 200, false).await.unwrap() && s.show("srch_a", "h", 200, false).await.unwrap());
        assert!(s.get("srch_a").await.unwrap().unwrap().delete_stopped.is_none(), "whoever deleted it heard of it");
        assert_eq!(s.always_on().await.unwrap().len(), 1, "shown again");
        s.delete("srch_a").await.unwrap();
        assert!(s.get("srch_a").await.unwrap().is_none());
        s.delete("srch_c").await.unwrap();
    }

    async fn usage_totals(s: &Store) {
        assert_eq!(s.insert(&cluster("srch_u", "usage"), Caps::NONE).await.unwrap(), Inserted::Yes);
        s.record_usage("srch_u", &UsageSample { at: 100, seconds: 60, loaded_bytes: 1 << 30, requests: 10, inference_ms: 1500, ..Default::default() }).await.unwrap();
        s.record_usage("srch_u", &UsageSample { at: 160, seconds: 30, loaded_bytes: 2 << 30, requests: 5, ..Default::default() }).await.unwrap();
        let t = s.usage_since("srch_u", 0, 200).await.unwrap();
        assert_eq!((t.loaded_seconds, t.requests, t.peak_loaded_bytes, t.inference_cpu_seconds), (90, 15, 2 << 30, 1.5));
        assert!((t.loaded_gib_hours - (60.0 + 60.0) / 3600.0).abs() < 1e-12);
        assert_eq!(s.usage_since("srch_u", 150, 200).await.unwrap().requests, 5);
        // The month's rollup holds the same (read from it after the month it started in).
        let rolled = Store { rollup_from: i64::MIN, ..Store::memory().unwrap() };
        assert_eq!(rolled.insert(&cluster("srch_u", "usage"), Caps::NONE).await.unwrap(), Inserted::Yes);
        for u in [UsageSample { at: 100, seconds: 60, loaded_bytes: 1 << 30, requests: 10, inference_ms: 1500, ..Default::default() }, UsageSample { at: 160, seconds: 30, loaded_bytes: 2 << 30, requests: 5, ..Default::default() }] {
            rolled.record_usage("srch_u", &u).await.unwrap();
        }
        let m = rolled.month_totals("srch_u", month_start(100), 200).await.unwrap();
        assert_eq!((m.loaded_seconds, m.requests, m.peak_loaded_bytes, m.inference_cpu_seconds), (90, 15, 2 << 30, 1.5));
        // Deleting keeps what it cost, and who it was for.
        s.delete("srch_u").await.unwrap();
        assert_eq!(s.usage_since("srch_u", 0, 200).await.unwrap().requests, 15);
        assert!(s.purged(None, 0).await.unwrap().iter().any(|p| p.id == "srch_u"));
    }

    async fn storage_is_a_step_function(s: &Store) {
        assert_eq!(s.insert(&cluster("srch_s", "storage"), Caps::NONE).await.unwrap(), Inserted::Yes);
        s.set_stats("srch_s", 100, 1, 10, 1000).await.unwrap();
        // An unchanged size logs nothing.
        s.set_stats("srch_s", 150, 1, 12, 1000).await.unwrap();
        s.set_stats("srch_s", 200, 2, 20, 3000).await.unwrap();
        assert_eq!(s.get("srch_s").await.unwrap().unwrap().docs, 20);
        // 100..200 at 1000, 200..300 at 3000.
        assert_eq!(s.storage_byte_seconds("srch_s", 0, 300).await.unwrap(), 100.0 * 1000.0 + 100.0 * 3000.0);
        // A window starting mid-step uses the size in effect then.
        assert_eq!(s.storage_byte_seconds("srch_s", 150, 300).await.unwrap(), 50.0 * 1000.0 + 100.0 * 3000.0);
        assert_eq!(s.storage_byte_seconds("srch_s", 250, 300).await.unwrap(), 50.0 * 3000.0);
        let months = s.usage_since("srch_s", 0, 300).await.unwrap().stored_gib_months;
        assert!((months - 400_000.0 / GIB / MONTH_SECONDS).abs() < 1e-18);
        s.delete("srch_s").await.unwrap();
    }

    /// Restore and purge exclude each other through the claim, whichever node runs them.
    async fn deleted_claims(s: &Store) {
        assert_eq!(s.insert(&cluster("srch_d", "gone"), Caps::NONE).await.unwrap(), Inserted::Yes);
        assert!(s.hide("srch_d", "d1", Some("deleted_srch_d_x"), 90, true).await.unwrap());
        assert!(!s.hide("srch_d", "d2", None, 90, true).await.unwrap(), "one delete at a time");
        assert!(!s.mark_deleted("srch_d", "deleted_srch_d_y", "d2", 100, 200).await.unwrap(), "not its claim");
        assert!(s.mark_deleted("srch_d", "deleted_srch_d_x", "d1", 100, 200).await.unwrap());
        assert!(!s.show("srch_d", "d1", 100, true).await.unwrap() && s.left_hidden(i64::MAX).await.unwrap().is_empty(), "deleted is deleted");
        assert!(s.by_name("gone").await.unwrap().is_none() && s.get("srch_d").await.unwrap().is_none());
        assert_eq!(s.id_of("srch_d").unwrap().as_deref(), Some("srch_d"), "its restore route resolves");
        assert_eq!(s.id_of("gone").unwrap(), None);
        // The name is the delete's until it has cleared what was stored under it, or somebody else
        // has: also when its node died, and never by way of a restore under another name.
        assert!(s.name_holder("gone").await.unwrap().is_some_and(|h| h.going));
        assert_eq!(s.insert(&cluster("srch_n", "gone"), Caps::NONE).await.unwrap(), Inserted::Taken);
        assert_eq!(s.claim_deleted("srch_d", "r0", Some("gone"), 150, 100).await.unwrap(), Claim::Busy);
        assert!(s.left_names(100).await.unwrap().is_empty(), "the delete still runs");
        assert_eq!(s.left_names(101).await.unwrap(), ["srch_d"]);
        assert_eq!(s.claim_deleted("srch_d", "r0", Some("back"), 150, 101).await.unwrap(), Claim::Busy);
        assert_eq!(s.claim_deleted("srch_d", "c1", None, 150, 101).await.unwrap(), Claim::Claimed { reserved: "gone".into() });
        s.release_claim("srch_d", "d1").await.unwrap();
        assert!(s.name_holder("gone").await.unwrap().is_some(), "the delete lost it");
        s.drop_claim("srch_d", "c1").await.unwrap();
        assert_eq!(s.left_names(0).await.unwrap(), ["srch_d"], "not cleared: the next one's");
        assert!(matches!(s.claim_deleted("srch_d", "c2", None, 150, 0).await.unwrap(), Claim::Claimed { .. }));
        s.release_claim("srch_d", "c2").await.unwrap();
        assert!(s.name_holder("gone").await.unwrap().is_none() && s.left_names(i64::MAX).await.unwrap().is_empty());
        assert_eq!(s.insert(&cluster("srch_n", "gone"), Caps::NONE).await.unwrap(), Inserted::Yes, "the name is free");
        assert_eq!(s.list_deleted(None).await.unwrap()[0].cluster.name, "gone");
        assert_eq!(s.claim_deleted("srch_d", "r1", Some("gone"), 150, 0).await.unwrap(), Claim::Taken);
        assert_eq!(
            s.claim_deleted("srch_d", "r1", Some("back"), 150, 0).await.unwrap(),
            Claim::Claimed { reserved: "deleted_srch_d_x".into() }
        );
        // The restore holds it: a purge (or another restore) waits; the reserved name is taken.
        assert_eq!(s.claim_deleted("srch_d", "p1", None, 250, 100).await.unwrap(), Claim::Busy);
        assert_eq!(s.insert(&cluster("srch_o", "back"), Caps::NONE).await.unwrap(), Inserted::Taken);
        assert!(!s.finish_purge("srch_d", "p1").await.unwrap());
        // A claim older than `stale_before` lapses: the purge takes it and the restore loses.
        assert_eq!(s.claim_deleted("srch_d", "p1", None, 250, 151).await.unwrap(), Claim::Claimed { reserved: "back".into() });
        assert!(!s.finish_restore("srch_d", "r1", 260, Caps::NONE).await.unwrap().unwrap());
        assert!(s.finish_purge("srch_d", "p1").await.unwrap());
        assert_eq!(s.claim_deleted("srch_d", "r2", Some("back"), 150, 0).await.unwrap(), Claim::Gone);
        // A restore after the window is too late; within it, it finishes.
        assert!(s.hide("srch_n", "d", None, 100, false).await.unwrap() && s.get("srch_n").await.unwrap().is_some(), "claimed, not hidden");
        assert!(s.mark_deleted("srch_n", "deleted_srch_n_x", "d", 100, 200).await.unwrap());
        s.release_claim("srch_n", "d").await.unwrap();
        assert_eq!(s.claim_deleted("srch_n", "r", Some("gone"), 200, 0).await.unwrap(), Claim::Gone);
        assert!(matches!(s.claim_deleted("srch_n", "r", Some("gone"), 199, 0).await.unwrap(), Claim::Claimed { .. }));
        assert!(s.finish_restore("srch_n", "r", 199, Caps::NONE).await.unwrap().unwrap());
        assert_eq!(s.by_name("gone").await.unwrap().unwrap().restored_at, Some(199));
        s.delete("srch_n").await.unwrap();
    }

    /// A branch has its name from before it's copied and is out of every lookup until it's done,
    /// which counts it toward its owner's cap. One left behind, and a delete left before it counted,
    /// are found once their claim is old, an older server's delete only some time after it's noticed.
    async fn hidden_rows(s: &Store) {
        let owned = |id: &str, name: &str| SearchCluster { owner: Some("usr_h".into()), ..cluster(id, name) };
        let caps = Caps { clusters: 1, ..Caps::NONE };
        let half = owned("srch_h1", "half");
        assert_eq!(s.insert_making(&half, &held_for(&half), caps, "m1", 100).await.unwrap(), Inserted::Yes);
        assert!(s.get("srch_h1").await.unwrap().is_none() && s.by_name("half").await.unwrap().is_none() && s.id_of("srch_h1").unwrap().is_none());
        assert!(s.name_holder("half").await.unwrap().is_some_and(|h| h.going));
        assert_eq!(s.insert(&owned("srch_h2", "half"), Caps::NONE).await.unwrap(), Inserted::Taken);
        // Another one was made meanwhile: the cap decides when it's done.
        assert_eq!(s.insert(&owned("srch_h2", "whole"), caps).await.unwrap(), Inserted::Yes);
        assert!(matches!(s.finish_making("srch_h1", "m1", caps, &[]).await.unwrap(), Err(Over::Clusters { .. })));
        assert!(!s.finish_making("srch_h1", "other", Caps::NONE, &[]).await.unwrap().unwrap() && !s.drop_making("srch_h1", "other").await.unwrap());
        // Its server died: whoever finds it takes it over, and it loses it.
        assert!(s.left_hidden(100).await.unwrap().is_empty() && !s.claim_hidden("srch_h1", "m2", 200, 100).await.unwrap());
        assert_eq!(s.left_hidden(101).await.unwrap().iter().map(|(c, to)| (c.id.as_str(), to.as_deref())).collect::<Vec<_>>(), [("srch_h1", Some("half"))]);
        assert!(s.claim_hidden("srch_h1", "m2", 200, 101).await.unwrap() && !s.renew_claim("srch_h1", "m1", 300).await.unwrap());
        assert!(!s.finish_making("srch_h1", "m1", Caps::NONE, &[]).await.unwrap().unwrap());
        s.drop_claim("srch_h1", "m2").await.unwrap();
        assert_eq!(s.left_hidden(0).await.unwrap().len(), 1, "let go: the next one's at once");
        assert!(s.claim_hidden("srch_h1", "m3", 200, 0).await.unwrap() && s.drop_making("srch_h1", "m3").await.unwrap());
        assert!(s.name_holder("half").await.unwrap().is_none());
        assert_eq!(s.insert_making(&half, &held_for(&half), Caps::NONE, "m4", 100).await.unwrap(), Inserted::Yes);
        assert!(s.finish_making("srch_h1", "m4", Caps::NONE, &[]).await.unwrap().unwrap());
        assert!(s.get("srch_h1").await.unwrap().is_some() && !s.drop_making("srch_h1", "m4").await.unwrap());
        assert!(s.name_holder("half").await.unwrap().is_some_and(|h| !h.going && h.of.as_deref() == Some("usr_h")));

        assert!(s.hide("srch_h2", "d1", None, 100, true).await.unwrap());
        s.drop_claim("srch_h2", "d1").await.unwrap();
        assert!(s.left_hidden(i64::MAX).await.unwrap().is_empty(), "an older server's");
        s.stamp_hidden(150).await.unwrap();
        s.stamp_hidden(160).await.unwrap();
        assert!(s.left_hidden(150).await.unwrap().is_empty());
        assert!(s.claim_hidden("srch_h2", "d2", 200, 151).await.unwrap() && s.show("srch_h2", "d2", 300, true).await.unwrap());
        assert_eq!(s.get("srch_h2").await.unwrap().unwrap().delete_stopped, Some(DeleteStopped { began_at: Some(100), shown_at: 300 }));
        for id in ["srch_h1", "srch_h2"] {
            s.delete(id).await.unwrap();
        }
    }

    /// Nobody pays for the time a cluster was hidden, nor does it count toward its spend limit
    /// (`month_totals` is what that adds up). When an older server hid it isn't known: it's free from
    /// the last that is known of it.
    async fn hidden_time_is_free(s: &Store) {
        assert_eq!(s.insert(&cluster("srch_f", "free"), Caps::NONE).await.unwrap(), Inserted::Yes);
        s.set_stats("srch_f", 100, 1, 10, 1000).await.unwrap();
        assert!(s.hide("srch_f", "d", None, 200, true).await.unwrap());
        // It unloads, and what it held is written down as it does.
        s.set_stats("srch_f", 205, 1, 12, 3000).await.unwrap();
        assert!(s.show("srch_f", "d", 10_000, true).await.unwrap());
        let paid = 100.0 * 1000.0 + 5.0 * 1000.0 + 100.0 * 3000.0;
        assert_eq!(s.storage_byte_seconds("srch_f", 0, 10_100).await.unwrap(), paid);
        assert_eq!(s.storage_byte_seconds("srch_f", 5_000, 10_100).await.unwrap(), 100.0 * 3000.0, "nor in a month it was hidden from before");
        assert_eq!(s.month_totals("srch_f", month_start(100), 10_100).await.unwrap().stored_gib_months, paid / GIB / MONTH_SECONDS);

        // Used until 10160, then hidden by an older server.
        s.record_usage("srch_f", &UsageSample { at: 10_160, seconds: 60, loaded_bytes: 1, requests: 1, ..Default::default() }).await.unwrap();
        s.db.write(|x| x.execute("UPDATE search_clusters SET deleting = 1 WHERE id = ?1", params!["srch_f"])).unwrap();
        s.stamp_hidden(20_000).await.unwrap();
        assert!(s.claim_hidden("srch_f", "d2", 30_000, 20_001).await.unwrap() && s.show("srch_f", "d2", 30_000, true).await.unwrap());
        assert_eq!(s.storage_byte_seconds("srch_f", 10_000, 30_100).await.unwrap(), 160.0 * 3000.0 + 100.0 * 3000.0);
        s.delete("srch_f").await.unwrap();
    }

    /// A deleted cluster's name is held for its tenant for 90 days, whether its data is kept or
    /// gone at once, and those deleted before there were held names are read once.
    async fn held_names(s: &Store) {
        let now = crate::meter::now_ms() / 1000;
        let of = |id: &str, name: &str, owner: Option<&str>| SearchCluster { owner: owner.map(str::to_string), ..cluster(id, name) };
        let ann = of("srch_h", "held", Some("usr_ann"));
        let bob = of("srch_i", "held", Some("usr_bob"));
        assert_eq!(s.insert(&ann, Caps::NONE).await.unwrap(), Inserted::Yes);
        // As it was before: deleted with nothing held.
        assert!(s.hide("srch_h", "d", None, now, true).await.unwrap());
        assert!(s.mark_deleted("srch_h", "deleted_srch_h_x", "d", now, now + 100).await.unwrap());
        s.db.write(|x| {
            x.execute("DELETE FROM search_held_names", params![])?;
            x.execute("DELETE FROM search_node_settings WHERE k = 'names_held_from'", params![])
        })
        .unwrap();
        // Read while its own row still has the name, which goes once its storage is cleared.
        hold_names_from_before(&s.db).unwrap();
        s.release_claim("srch_h", "d").await.unwrap();
        assert_eq!(s.insert(&bob, Caps::NONE).await.unwrap(), Inserted::Taken);
        // Her own branch may have it, but one that isn't finished doesn't let it go.
        let hers = of("srch_k", "held", Some("usr_ann"));
        assert_eq!(s.insert_making(&bob, &held_for(&bob), Caps::NONE, "m", now).await.unwrap(), Inserted::Taken);
        assert_eq!(s.insert_making(&hers, &held_for(&hers), Caps::NONE, "m", now).await.unwrap(), Inserted::Yes);
        assert!(s.drop_making("srch_k", "m").await.unwrap());
        assert_eq!(s.insert(&bob, Caps::NONE).await.unwrap(), Inserted::Taken);
        assert!(s.free_name("held").await.unwrap());
        hold_names_from_before(&s.db).unwrap();
        assert!(!s.free_name("held").await.unwrap(), "one let go isn't held again by the next start");
        assert_eq!(s.insert(&bob, Caps::NONE).await.unwrap(), Inserted::Yes);
        // Gone at once: held too, until its 90 days are over.
        s.delete("srch_i").await.unwrap();
        assert_eq!(s.claim_deleted("srch_h", "r", Some("held"), now, 0).await.unwrap(), Claim::Taken, "a restore takes no other tenant's");
        assert_eq!(s.insert(&of("srch_j", "held", None), Caps::NONE).await.unwrap(), Inserted::Taken, "the operator's own clusters neither");
        s.db.write(|x| x.execute("UPDATE search_held_names SET held_until = ?1", params![now - 1])).unwrap();
        assert_eq!(s.insert(&of("srch_j", "held", None), Caps::NONE).await.unwrap(), Inserted::Yes);
        s.delete("srch_j").await.unwrap();
        assert_eq!(s.claim_deleted("srch_h", "p", None, now + 200, 0).await.unwrap(), Claim::Claimed { reserved: "deleted_srch_h_x".into() });
        assert!(s.finish_purge("srch_h", "p").await.unwrap());
    }

    async fn metrics_and_slowlog_rings(s: &Store) {
        use search_server::metrics::{Kind, Recorder};
        assert_eq!(s.insert(&cluster("srch_r", "rings"), Caps::NONE).await.unwrap(), Inserted::Yes);
        let minute = |m: u64, n: u64| {
            let r = Recorder::default();
            for _ in 0..n {
                r.record(std::time::UNIX_EPOCH + std::time::Duration::from_secs(m * 60), Kind::Search, 200, Some(std::time::Duration::from_millis(2)));
            }
            r.take().pop().map(|(m, st)| (m, *st)).unwrap()
        };
        // Day 0, minute 10, twice (two passes): the slot adds up; the hour too.
        let m10 = 1_000_000_000 / 60 / 1440 * 1440 + 10;
        s.record_metrics("srch_r", &[minute(m10, 2)]).await.unwrap();
        s.record_metrics("srch_r", &[minute(m10, 3), minute(m10 + 1, 1)]).await.unwrap();
        let mins = s.metrics_since("srch_r", 60, 0).await.unwrap();
        assert_eq!(mins.iter().map(|(at, st)| (*at, st.all().requests())).collect::<Vec<_>>(), [(m10 as i64 * 60, 5), (m10 as i64 * 60 + 60, 1)]);
        let hours = s.metrics_since("srch_r", 3600, 0).await.unwrap();
        assert_eq!(hours.iter().map(|(_, st)| st.all().requests()).sum::<u64>(), 6);
        // A day later the same minute slot is replaced, not added to: the ring stays fixed.
        s.record_metrics("srch_r", &[minute(m10 + 1440, 7)]).await.unwrap();
        let mins = s.metrics_since("srch_r", 60, 0).await.unwrap();
        assert_eq!(mins.iter().map(|(at, st)| (*at, st.all().requests())).collect::<Vec<_>>(), [(m10 as i64 * 60 + 60, 1), ((m10 + 1440) as i64 * 60, 7)]);
        // A late write for a bucket older than the slot's is dropped.
        s.record_metrics("srch_r", &[minute(m10, 9)]).await.unwrap();
        assert_eq!(s.metrics_since("srch_r", 60, 0).await.unwrap().len(), 2);
        // Slow log: the newest MAX_ENTRIES stay, newest first.
        let max = search_es::slowlog::MAX_ENTRIES as i64;
        let entries: Vec<(i64, String)> = (0..max + 30).map(|i| (1000 + i / 2, format!("e{i}"))).collect();
        s.record_slowlog("srch_r", &entries[..40]).await.unwrap();
        s.record_slowlog("srch_r", &entries[40..]).await.unwrap();
        let kept = s.slowlog("srch_r").await.unwrap();
        assert_eq!(kept.len(), max as usize);
        assert_eq!((kept[0].as_str(), kept[kept.len() - 1].as_str()), (&*format!("e{}", max + 29), "e30"));
        s.delete("srch_r").await.unwrap();
        assert!(s.metrics_since("srch_r", 60, 0).await.unwrap().is_empty() && s.slowlog("srch_r").await.unwrap().is_empty());
    }

    async fn analytics_rings(s: &Store) {
        use search_es::analytics::Bucket;
        assert_eq!(s.insert(&cluster("srch_a", "analytics"), Caps::NONE).await.unwrap(), Inserted::Yes);
        let hour = |n: u64| {
            let mut b = Bucket::new(4, 4);
            b.searches = n;
            b
        };
        let h0 = 1_000_000_000 / 86_400 * 24;
        s.record_analytics("srch_a", &[], None, &[("a".into(), h0, hour(2)), ("b".into(), h0, hour(1))]).await.unwrap();
        s.record_analytics("srch_a", &[], None, &[("a".into(), h0, hour(3)), ("a".into(), h0 + 1, hour(1))]).await.unwrap();
        let hours = s.analytics_since("srch_a", Some("a"), 3600, 0).await.unwrap();
        assert_eq!(hours.iter().map(|(_, at, b)| (*at, b.searches)).collect::<Vec<_>>(), [(h0 as i64 * 3600, 5), (h0 as i64 * 3600 + 3600, 1)]);
        let days = s.analytics_since("srch_a", None, 86_400, 0).await.unwrap();
        assert_eq!(days.iter().map(|(_, _, b)| b.searches).sum::<u64>(), 7);
        // A week later the hour's slot is replaced; the day ring still has the day.
        s.record_analytics("srch_a", &[], None, &[("a".into(), h0 + 168, hour(9))]).await.unwrap();
        assert_eq!(s.analytics_since("srch_a", Some("a"), 3600, 0).await.unwrap().iter().map(|(_, _, b)| b.searches).collect::<Vec<_>>(), [1, 9]);
        // A clear drops the index's rows; an enabled list drops every other index's.
        s.record_analytics("srch_a", &["a".into()], None, &[]).await.unwrap();
        assert_eq!(s.analytics_indices("srch_a").await.unwrap(), ["b"]);
        s.record_analytics("srch_a", &[], Some(&[]), &[]).await.unwrap();
        assert!(s.analytics_indices("srch_a").await.unwrap().is_empty());
        s.record_analytics("srch_a", &[], None, &[("c".into(), h0, hour(1))]).await.unwrap();
        s.delete("srch_a").await.unwrap();
        assert!(s.analytics_indices("srch_a").await.unwrap().is_empty());
    }

    async fn all(s: &Store) {
        crud(s).await;
        deleted_claims(s).await;
        held_names(s).await;
        hidden_rows(s).await;
        hidden_time_is_free(s).await;
        usage_totals(s).await;
        storage_is_a_step_function(s).await;
        metrics_and_slowlog_rings(s).await;
        analytics_rings(s).await;
    }

    #[tokio::test]
    async fn catalog() {
        // SQLite, or Postgres when code-sql's test database variable names one.
        all(&Store::memory().unwrap()).await;
    }

    /// A `search.db` the earlier catalog wrote (its own migrations, change counters) opens and
    /// keeps its clusters.
    #[tokio::test]
    async fn opens_an_earlier_catalog() {
        let dir = std::env::temp_dir().join(format!("search-control-store-{}-{}", std::process::id(), crate::meter::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("search.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE search_clusters (
                  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, region TEXT NOT NULL, flavor TEXT NOT NULL,
                  password TEXT NOT NULL, idle_timeout_s INTEGER NOT NULL, max_in_flight INTEGER NOT NULL,
                  max_body_mb INTEGER NOT NULL, destructive_requires_name INTEGER NOT NULL,
                  parent_id TEXT, parent_at INTEGER, created_at INTEGER NOT NULL, password_rotated_at INTEGER,
                  indices INTEGER NOT NULL DEFAULT 0, docs INTEGER NOT NULL DEFAULT 0, stored_bytes INTEGER NOT NULL DEFAULT 0,
                  seq INTEGER NOT NULL DEFAULT 0, deleting INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE search_tombstones (name TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL);
                 PRAGMA user_version = 3;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO search_clusters (id, name, region, flavor, password, idle_timeout_s, max_in_flight, max_body_mb, destructive_requires_name, \
                 parent_id, parent_at, created_at, password_rotated_at, indices, docs, stored_bytes) \
                 VALUES ('srch_o', 'old', 'local', 'elasticsearch', 'pw', 300, 64, 100, 1, NULL, NULL, 1, NULL, 0, 0, 0)",
                [],
            )
            .unwrap();
        }
        if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|v| !v.is_empty()) {
            return;
        }
        let s = Store::open(&path, Sealer::from_secret("0123456789abcdef0123456789abcdef").unwrap(), None).unwrap();
        let old = s.by_name("old").await.unwrap().unwrap();
        assert_eq!((old.id.as_str(), old.owner.as_deref()), ("srch_o", None), "an earlier cluster is the operator's");
        assert!(old.protected, "an earlier cluster is protected (no member reached it then)");
        s.delete("srch_o").await.unwrap();
        all(&s).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A password is sealed in its row and bound to it. A row an earlier version wrote in the
    /// clear, long since in the database file, is sealed as the store opens, and nothing of it
    /// stays in the file or its WAL; one written in the clear later is sealed as it's read; one
    /// sealed with a node's own key is sealed again with the deployment's once it has one.
    #[tokio::test]
    async fn passwords_are_sealed_in_their_rows_and_nothing_stays_in_the_file() {
        if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|v| !v.is_empty()) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("search.db");
        let key = || Sealer::from_secret("0123456789abcdef0123456789abcdef").unwrap();
        let s = Store::open(&path, key(), None).unwrap();
        let stored = |s: &Store, id: &str| s.db.read(|x| x.query_row("SELECT password FROM search_clusters WHERE id = ?1", params![id], |r| r.get::<_, String>(0))).unwrap();
        let mut c = cluster("srch_s", "sealed");
        c.password = "hunter2-hunter2".into();
        s.insert(&c, Caps::NONE).await.unwrap();
        assert!(is_sealed(&stored(&s, "srch_s")) && !stored(&s, "srch_s").contains("hunter2"));
        assert_eq!(s.get("srch_s").await.unwrap().unwrap().password, "hunter2-hunter2");
        // What an earlier version wrote in the clear, checkpointed into the file itself.
        let mut l = cluster("srch_l", "legacy");
        l.password = "plain-legacy-pw-77".into();
        s.insert(&l, Caps::NONE).await.unwrap();
        s.db.write_erasing(|x| x.execute("UPDATE search_clusters SET password = 'plain-legacy-pw-77' WHERE id = 'srch_l'", ())).unwrap();
        let found = |f: &str| std::fs::read(dir.path().join(f)).unwrap_or_default().windows(18).any(|w| w == b"plain-legacy-pw-77");
        assert!(found("search.db"), "the premise: it's in the file");
        drop(s);

        let s = Store::open(&path, key(), None).unwrap();
        let sealed = stored(&s, "srch_l");
        assert!(is_sealed(&sealed), "sealed as the store opens");
        for f in ["search.db", "search.db-wal"] {
            assert!(!found(f), "the clear password in {f}");
        }
        assert_eq!(s.list().await.unwrap().iter().map(|c| c.password.as_str()).collect::<Vec<_>>(), ["hunter2-hunter2", "plain-legacy-pw-77"]);
        assert_eq!(stored(&s, "srch_l"), sealed, "sealed once");
        // Written in the clear by an older node since: sealed on its first read.
        s.db.write(|x| x.execute("UPDATE search_clusters SET password = 'pw' WHERE id = 'srch_l'", ())).unwrap();
        assert_eq!(s.by_name("legacy").await.unwrap().unwrap().password, "pw");
        assert!(is_sealed(&stored(&s, "srch_l")), "sealed on its first read");
        // Given the deployment's key later, a node opens what its own key sealed, and seals it
        // again with the deployment's as it opens.
        drop(s);
        let deployment = Sealer::from_secret("the-deployments-own-key-0123456789abcdef").unwrap();
        let s = Store::open(&path, deployment.clone(), Some(key())).unwrap();
        assert!(deployment.open_text(&password_kind("srch_s"), &stored(&s, "srch_s")).is_some(), "sealed again as it opens");
        assert_eq!(s.get("srch_s").await.unwrap().unwrap().password, "hunter2-hunter2");

        // Another cluster's sealed password doesn't open in this row.
        let moved = stored(&s, "srch_s");
        s.db.write(|x| x.execute("UPDATE search_clusters SET password = ?2 WHERE id = ?1", params!["srch_l", moved])).unwrap();
        let e = s.get("srch_l").await.unwrap_err().to_string();
        assert!(e.contains("srch_l") && !e.contains("hunter2"), "{e}");
    }

    #[test]
    fn debug_hides_the_password() {
        let mut c = cluster("srch_d", "debug");
        c.password = "hunter2-hunter2".into();
        let printed = format!("{c:?}");
        assert!(printed.contains("srch_d") && !printed.contains("hunter2"), "{printed}");
    }

    #[test]
    fn integration_edges() {
        assert_eq!(integrate(&[], 10), 0.0);
        assert_eq!(integrate(&[(0, 5)], 10), 50.0);
        assert_eq!(integrate(&[(0, 5), (4, 0)], 10), 20.0);
        // Points past the end don't count.
        assert_eq!(integrate(&[(0, 1), (20, 100)], 10), 10.0);
        assert_eq!(integrate(&[(5, 1)], 3), 0.0);
    }
}

/// How long a verification holds before it is checked again.
pub const RECHECK_AFTER: i64 = 30 * DAY;
/// After a verified row's check fails, when it is tried again: once per entry, then it lapses.
const RETRY_AFTER: [i64; 3] = [HOUR, 6 * HOUR, DAY];
/// How long a lapsed verification is still re-checked (daily), so a short outage on the site
/// doesn't cost its owner the verification.
const LAPSED_RECHECKS_FOR: i64 = 7 * DAY;
/// How long a re-check's claim keeps other nodes off it.
const CLAIM_FOR: i64 = 10 * 60_000;
/// When a re-check that couldn't be made (a busy site) is tried again.
pub const DEFER_FOR: i64 = 5 * 60_000;
/// How long a verification stays pending (never checked successfully) before it is dropped, and
/// how many one owner may have pending.
pub const PENDING_FOR: i64 = 7 * DAY;
pub const MAX_PENDING: i64 = 100;
pub const MAX_PENDING_PER_CLUSTER: i64 = 20;
/// A busy re-check is deferred until this long past its due interval, then counted as failed, so a
/// site that never gives a turn can't keep a verification forever.
pub const DEFER_UNTIL: i64 = RECHECK_AFTER + DAY;

/// What [`Store::start_verification`] did.
#[derive(Debug)]
pub enum Started {
    Row(Box<SiteVerification>),
    /// Too many pending: the cap, and where it's counted.
    Full(i64, &'static str),
    /// The cluster is deleted or being deleted.
    Gone,
}
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

/// A verification's state after a check.
#[derive(Debug, PartialEq)]
struct AfterCheck {
    status: &'static str,
    failures: i64,
    verified_at: Option<i64>,
    lapsed_at: Option<i64>,
    due_at: Option<i64>,
}

/// What a check (`ok` or not) at `now` makes of `v`: a pass verifies it (due again in
/// [`RECHECK_AFTER`]); a verified row's failure is retried ([`RETRY_AFTER`]) before it lapses; a
/// lapsed row is re-checked daily for [`LAPSED_RECHECKS_FOR`]; a pending row is checked only when
/// someone asks.
fn after_check(v: &SiteVerification, ok: bool, now: i64) -> AfterCheck {
    if ok {
        let verified_at = Some(v.verified_at.filter(|_| v.status == "verified").unwrap_or(now));
        return AfterCheck { status: "verified", failures: 0, verified_at, lapsed_at: None, due_at: Some(now + RECHECK_AFTER) };
    }
    match v.status.as_str() {
        "verified" => match RETRY_AFTER.get(v.failures.max(0) as usize) {
            Some(wait) => AfterCheck { status: "verified", failures: v.failures + 1, verified_at: v.verified_at, lapsed_at: None, due_at: Some(now + wait) },
            None => AfterCheck { status: "lapsed", failures: v.failures + 1, verified_at: None, lapsed_at: Some(now), due_at: Some(now + DAY) },
        },
        "lapsed" => {
            let since = v.lapsed_at.unwrap_or(now);
            let due_at = (now + DAY <= since + LAPSED_RECHECKS_FOR).then_some(now + DAY);
            AfterCheck { status: "lapsed", failures: v.failures + 1, verified_at: None, lapsed_at: Some(since), due_at }
        }
        _ => AfterCheck { status: "pending", failures: 0, verified_at: None, lapsed_at: None, due_at: None },
    }
}

/// A cluster's verification of a domain or an origin, for its web crawlers.
#[derive(Clone, Debug, Serialize)]
pub struct SiteVerification {
    pub cluster_id: String,
    /// Whose token it is (the cluster's owner).
    pub owner: String,
    /// A registrable domain (`kind` `domain`) or an origin, `scheme://host[:port]` (`origin`).
    pub site: String,
    pub kind: String,
    pub token: String,
    /// `pending`, `verified`, or `lapsed` (verified once, then its re-checks kept failing).
    pub status: String,
    /// Why the last check failed.
    pub error: Option<String>,
    /// Checks failed in a row.
    pub failures: i64,
    pub created_at: i64,
    pub verified_at: Option<i64>,
    pub lapsed_at: Option<i64>,
    pub checked_at: Option<i64>,
    /// When it is checked again by itself (`None`: only when someone asks).
    pub due_at: Option<i64>,
}

const VERIFY_COLS: &str = "cluster_id, owner, site, kind, token, status, error, failures, created_at, verified_at, lapsed_at, checked_at, due_at";

/// A saved search as kept: `spec` is its JSON (`crate::saved`).
#[derive(Debug, Clone)]
pub struct SavedRow {
    pub id: String,
    pub name: String,
    pub spec: String,
    pub made_by: Option<String>,
    /// Who last saved over it or renamed it (its maker until then).
    pub updated_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

const SAVED_COLS: &str = "id, name, spec, made_by, updated_by, created_at, updated_at";

fn saved_row(r: &Row) -> code_sql::Result<SavedRow> {
    Ok(SavedRow { id: r.get(0)?, name: r.get(1)?, spec: r.get(2)?, made_by: r.get(3)?, updated_by: r.get(4)?, created_at: r.get(5)?, updated_at: r.get(6)? })
}

/// Why a saved search wasn't written.
#[derive(Debug, PartialEq, Eq)]
pub enum SavedRefused {
    /// Another of the cluster's saved searches has the name.
    Name,
    /// The cluster keeps as many as it may.
    Full,
    NotFound,
}

impl Store {
    /// Cluster `cluster`'s saved searches, by name.
    pub fn saved_searches(&self, cluster: &str) -> anyhow::Result<Vec<SavedRow>> {
        Ok(self.db.read(|x| x.query(&format!("SELECT {SAVED_COLS} FROM search_saved_searches WHERE cluster_id = ?1 ORDER BY name"), params![cluster], saved_row))?)
    }

    pub fn saved_search(&self, cluster: &str, id: &str) -> anyhow::Result<Option<SavedRow>> {
        Ok(self.db.read(|x| x.query_row(&format!("SELECT {SAVED_COLS} FROM search_saved_searches WHERE cluster_id = ?1 AND id = ?2"), params![cluster, id], saved_row).optional())?)
    }

    /// Adds `row` to `cluster`'s saved searches unless its name is taken or the cluster has `max`.
    pub fn add_saved_search(&self, cluster: &str, row: &SavedRow, max: i64) -> anyhow::Result<Result<(), SavedRefused>> {
        Ok(self.db.write(|x| {
            // Checked first: a failed insert would end a Postgres transaction.
            if x.query_row("SELECT 1 FROM search_saved_searches WHERE cluster_id = ?1 AND name = ?2", params![cluster, row.name], |_| Ok(())).optional()?.is_some() {
                return Ok::<_, code_sql::Error>(Err(SavedRefused::Name));
            }
            let n: i64 = x.query_row("SELECT COUNT(*) FROM search_saved_searches WHERE cluster_id = ?1", params![cluster], |r| r.get(0))?;
            if n >= max {
                return Ok(Err(SavedRefused::Full));
            }
            x.execute(
                "INSERT INTO search_saved_searches (cluster_id, id, name, spec, made_by, updated_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![cluster, row.id, row.name, row.spec, row.made_by, row.updated_by, row.created_at, row.updated_at],
            )?;
            Ok(Ok(()))
        })?)
    }

    /// Renames saved search `id` (`name`) and/or replaces its spec, unless another has the name;
    /// `by` is who did (`None`: the operator).
    pub fn update_saved_search(&self, cluster: &str, id: &str, name: Option<&str>, spec: Option<&str>, by: Option<&str>, at: i64) -> anyhow::Result<Result<SavedRow, SavedRefused>> {
        Ok(self.db.write(|x| {
            let Some(cur) = x.query_row(&format!("SELECT {SAVED_COLS} FROM search_saved_searches WHERE cluster_id = ?1 AND id = ?2"), params![cluster, id], saved_row).optional()? else {
                return Ok::<_, code_sql::Error>(Err(SavedRefused::NotFound));
            };
            let name = name.unwrap_or(&cur.name);
            if name != cur.name && x.query_row("SELECT 1 FROM search_saved_searches WHERE cluster_id = ?1 AND name = ?2", params![cluster, name], |_| Ok(())).optional()?.is_some() {
                return Ok(Err(SavedRefused::Name));
            }
            let spec = spec.unwrap_or(&cur.spec);
            x.execute("UPDATE search_saved_searches SET name = ?3, spec = ?4, updated_by = ?5, updated_at = ?6 WHERE cluster_id = ?1 AND id = ?2", params![cluster, id, name, spec, by, at])?;
            Ok(Ok(SavedRow { name: name.to_string(), spec: spec.to_string(), updated_by: by.map(str::to_string), updated_at: at, ..cur }))
        })?)
    }

    /// Deletes saved search `id`; `false` when there's none.
    pub fn delete_saved_search(&self, cluster: &str, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.write(|x| x.execute("DELETE FROM search_saved_searches WHERE cluster_id = ?1 AND id = ?2", params![cluster, id]))? == 1)
    }
}

fn verification_row(r: &Row) -> code_sql::Result<SiteVerification> {
    Ok(SiteVerification {
        cluster_id: r.get(0)?,
        owner: r.get(1)?,
        site: r.get(2)?,
        kind: r.get(3)?,
        token: r.get(4)?,
        status: r.get(5)?,
        error: r.get(6)?,
        failures: r.get(7)?,
        created_at: r.get(8)?,
        verified_at: r.get(9)?,
        lapsed_at: r.get(10)?,
        checked_at: r.get(11)?,
        due_at: r.get(12)?,
    })
}

/// A latency histogram as stored (`None`, or anything unreadable: empty).
fn latency_of(stored: Option<&str>) -> [u64; search_es::analytics::LATENCY_BUCKETS] {
    let mut out = [0u64; search_es::analytics::LATENCY_BUCKETS];
    if let Some(v) = stored.and_then(|s| serde_json::from_str::<Vec<u64>>(s).ok()) {
        for (a, b) in out.iter_mut().zip(v) {
            *a = b;
        }
    }
    out
}

#[cfg(test)]
mod site_tests {
    use super::*;

    /// A verified site's failed re-checks are retried before it lapses, a lapsed one is re-checked
    /// for a week, and a pass restores it.
    #[test]
    fn rechecks_retry_then_lapse_then_stop() {
        let mut v = SiteVerification { cluster_id: "c".into(), owner: "o".into(), site: "example.com".into(), kind: "domain".into(), token: "t".into(), status: "verified".into(), error: None, failures: 0, created_at: 0, verified_at: Some(5), lapsed_at: None, checked_at: None, due_at: None };
        let mut now = 1_000;
        let apply = |v: &mut SiteVerification, ok: bool, now: i64| {
            let n = after_check(v, ok, now);
            (v.status, v.failures, v.verified_at, v.lapsed_at, v.due_at) = (n.status.to_string(), n.failures, n.verified_at, n.lapsed_at, n.due_at);
        };
        for wait in RETRY_AFTER {
            apply(&mut v, false, now);
            assert_eq!((v.status.as_str(), v.due_at, v.verified_at), ("verified", Some(now + wait), Some(5)));
            now += wait;
        }
        apply(&mut v, false, now);
        assert_eq!((v.status.as_str(), v.lapsed_at), ("lapsed", Some(now)));
        let lapsed = now;
        while let Some(due) = v.due_at {
            now = due;
            apply(&mut v, false, now);
        }
        assert!(now <= lapsed + LAPSED_RECHECKS_FOR && now > lapsed + LAPSED_RECHECKS_FOR - 2 * DAY, "re-checked for a week: {}", (now - lapsed) / DAY);
        apply(&mut v, true, now);
        assert_eq!((v.status.as_str(), v.failures, v.verified_at, v.due_at), ("verified", 0, Some(now), Some(now + RECHECK_AFTER)));
    }
}

#[cfg(test)]
mod stream_wake_tests {
    use super::*;

    /// A spend-capped cluster's due stream wake rows wait for the cap to lift without holding up
    /// anyone else's: 200 of them (more than a sweep's page) and another cluster's row still due.
    #[tokio::test]
    async fn capped_clusters_never_hold_up_others_wakes() {
        let s = Store::memory().unwrap();
        let capped = tests::cluster("srch_capped", "capped");
        let other = tests::cluster("srch_other", "other");
        s.insert(&capped, Caps::NONE).await.unwrap();
        s.insert(&other, Caps::NONE).await.unwrap();
        s.set_spend_capped("srch_capped", None, None, Some(1)).await.unwrap();
        let row = |i: usize, due: i64| StreamWakeRow { connector: format!("c{i}"), stream: "st".into(), topic: "t".into(), maker: "m".into(), start: "earliest".into(), crons: "[]".into(), due_at: Some(due), ..Default::default() };
        let rows: Vec<StreamWakeRow> = (0..200).map(|i| row(i, 1_000 + i as i64)).collect();
        s.put_stream_wakes("srch_capped", &rows, 0, 60_000).await.unwrap();
        s.put_stream_wakes("srch_other", &[row(0, 5_000)], 0, 60_000).await.unwrap();
        let due = s.due_stream_wakes(10_000).await.unwrap();
        assert_eq!(due.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["srch_other"]);
    }
}
