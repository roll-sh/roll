//! `roll_postgres`: a table or a query of a roll Postgres database into the connector's index
//! (docs/search/architecture.md, "roll Postgres").
//!
//! - **Linking.** What it reads (project, branch, table or query, key) and for whom is the link
//!   roll's control plane recorded when someone with `write` on the cluster and `reveal` on the
//!   database made it (`POST /v1/search/clusters/{id}/connectors/roll-postgres`, [`LINK_HEADER`]):
//!   never the configuration alone, which only shows it. A connector made or re-aimed through the
//!   cluster's own endpoint doesn't run.
//! - **Credentials.** None is stored, here or anywhere. Every sync asks the node's
//!   [`RollPostgres`] (rolld's) for a login of the link's own role: roll checks the maker may
//!   still reveal the database, gives the role a new random password valid for one sync, and
//!   hands it over in memory. The role only reads (`pg_read_all_data`), so neither the cluster's
//!   people nor a leaked page can write through it; between syncs it can't sign in at all.
//! - **Reading** is [`super::postgres::sync_linked`]: one `REPEATABLE READ READ ONLY` snapshot,
//!   keyset pages bounded by the server's cut and the connection's byte window, as the
//!   `postgresql` connector reads (docs/search/architecture.md, "Limits"). Each row is a document
//!   of its columns as named, `_id` its key's values joined by `_`. Incremental syncs read rows
//!   whose `incremental_column` is at or after the last sync's maximum; full syncs read every row
//!   and delete what they didn't see.
//! - **Live state.** A sync reports what it's doing as it goes ([`RollPostgres::report`]: copying
//!   or syncing with its count so far, then synced or failed with why), and [`states`] reads the
//!   same from a loaded cluster's documents ([`state_name`] decides both, `lagging` included), so
//!   the cluster's status and roll's events say it live.
//! - **The source** is behind [`RollPostgres`]: a login and a reader for one sync. Another
//!   engine serving roll Postgres implements it the same way.

use super::postgres::{Source, Target, sync_linked};
use super::{Sink, Stop};
use crate::json::Value;
use crate::obj;
use async_trait::async_trait;
use std::net::SocketAddr;
use std::sync::Arc;

pub const SERVICE: &str = "roll_postgres";
/// Set only by roll's control plane (stripped from every client's request): the link a new
/// connector reads by, as [`Link`] JSON.
pub const LINK_HEADER: &str = "x-roll-postgres-link";
/// Where the link is kept, in the connector's roll record ([`super::RECORDS`]).
pub(super) const LINK: &str = "postgres_link";

/// What a link reads and for whom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Who linked it (`operator`, `usr_…`, `operator-token:<grant>`): it syncs while they may
    /// still reveal the database.
    pub maker: String,
    /// The roll Postgres project's id, and the branch (name or id).
    pub project: String,
    pub branch: String,
    /// The role roll made for the connector.
    pub role: String,
    pub schema: String,
    pub table: Option<String>,
    pub query: Option<String>,
    /// Empty: the table's primary key.
    pub key: Vec<String>,
}

impl Link {
    pub fn to_json(&self) -> String {
        self.to_value().to_json()
    }

    fn to_value(&self) -> Value {
        let opt = |v: &Option<String>| v.clone().map(Value::from).unwrap_or(Value::Null);
        obj! {
            "maker" => self.maker.clone(),
            "project" => self.project.clone(),
            "branch" => self.branch.clone(),
            "role" => self.role.clone(),
            "schema" => self.schema.clone(),
            "table" => opt(&self.table),
            "query" => opt(&self.query),
            "key" => Value::Arr(self.key.iter().cloned().map(Value::from).collect()),
        }
    }

    fn parse(v: &Value) -> Option<Link> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let link = Link {
            maker: s("maker")?,
            project: s("project")?,
            branch: s("branch")?,
            role: s("role")?,
            schema: s("schema").unwrap_or_else(|| "public".into()),
            table: s("table"),
            query: s("query"),
            key: v.get("key").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        };
        (link.table.is_some() != link.query.is_some()).then_some(link)
    }
}

/// A login of a link's role, made for one sync.
pub struct Login {
    /// The host as named (TLS's server name).
    pub host: String,
    pub addr: SocketAddr,
    pub user: String,
    pub password: String,
    pub database: String,
    /// Startup options (the proxy's `endpoint=<id>`).
    pub options: String,
    pub tls: bool,
}

/// What a sync of a link is doing, as it reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Reading, `full` or not, with the documents indexed so far.
    Running { full: bool, indexed: u64 },
    /// Done: every row it read is indexed.
    Synced { indexed: u64 },
    /// Stopped with why (never a credential).
    Failed(String),
    /// Canceled (paused, or by `_cancel`).
    Canceled,
    /// Its cluster unloaded mid-sync: the next owner runs it again.
    Suspended,
}

/// One report of a sync ([`RollPostgres::report`]).
#[derive(Clone, Debug)]
pub struct Report {
    /// The cluster's id in roll's catalog.
    pub cluster: String,
    pub connector: String,
    pub phase: Phase,
    /// Whether a sync of it ever completed before this one.
    pub synced_before: bool,
    /// The incremental schedule's period (ms), when it has one on.
    pub every_ms: Option<i64>,
    /// Rows this sync left out for a NULL key.
    pub null_keys: i64,
}

/// roll Postgres as the node reaches it (rolld's, in process): the connector's source side, which
/// another engine can implement.
#[async_trait]
pub trait RollPostgres: Send + Sync {
    /// A login of `link.role` for one sync, once `link.maker` may still reveal the project.
    /// Never stored; its error never holds a credential.
    async fn open(&self, link: &Link) -> Result<Login, String>;
    /// Ends `link.role`'s login (it can't sign in again until the next [`Self::open`]): after every
    /// sync, however it ends.
    async fn close(&self, link: &Link);
    /// What a sync is doing now: at its start, after each page, and as it ends.
    fn report(&self, _report: Report) {}
}

/// Closes a sync's login however the sync ends: returned, failed, or dropped mid-way (its
/// cluster unloaded, a panic).
struct CloseOnDrop(Option<(Postgres, Link)>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        if let Some((pg, link)) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(async move { pg.0.close(&link).await });
        }
    }
}

/// A login as a sync's connection target: to exactly the address roll gave, over TLS when it says.
pub fn target_of(login: Login) -> Target {
    Target { host: login.host, addr: login.addr, user: login.user, password: Some(login.password), database: login.database, options: login.options, tls: login.tls.then_some(None) }
}

/// What a link reads, as [`super::postgres::probe`] and a sync take it.
pub fn source_of(link: &Link, incremental: Option<String>, fetch: usize) -> Source {
    Source { schema: link.schema.clone(), table: link.table.clone(), query: link.query.clone(), key: link.key.clone(), incremental, fetch }
}

/// A link's state: `paused` (its schedules off), `copying` (its first sync is reading), `syncing`,
/// `failed` (its last sync did), `pending` (nothing completed yet), `lagging` (no sync completed in
/// twice its schedule's period and a minute), else `synced`.
pub fn state_name(paused: bool, running: bool, synced_before: bool, failed: bool, last_synced: Option<i64>, every_ms: Option<i64>, now_ms: i64) -> &'static str {
    if paused && !running {
        "paused"
    } else if running {
        if synced_before { "syncing" } else { "copying" }
    } else if failed {
        "failed"
    } else if let Some(at) = last_synced {
        if every_ms.is_some_and(|e| at + 2 * e + 60_000 < now_ms) { "lagging" } else { "synced" }
    } else {
        "pending"
    }
}

/// The incremental schedule's period (ms) of connector `c`, when it's on.
fn every_ms(c: &Value, now_ms: i64) -> Option<i64> {
    let s = c.pointer(&["scheduling", "incremental"])?;
    if s.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let cron = s.get("interval").and_then(Value::as_str)?;
    let a = super::next_fire(cron, now_ms)?;
    Some(super::next_fire(cron, a)? - a)
}

fn paused(c: &Value) -> bool {
    ["full", "incremental"].iter().all(|k| c.pointer(&["scheduling", k, "enabled"]).and_then(Value::as_bool) != Some(true))
}

/// Every linked `roll_postgres` connector of a loaded cluster and what it's doing, from its
/// documents (a running job's counts are as of its last heartbeat): `{connector, state, indexed,
/// error, last_synced, every_ms, null_keys}` (`null_keys`: rows the newest sync left out for a NULL
/// key).
pub fn states(st: &crate::meta::ClusterState, now_ms: i64) -> Vec<Value> {
    use crate::xpack::entsearch::connectors::{CONNECTORS, SYNC_JOBS};
    let mut out = Vec::new();
    for (id, c) in st.metadata.xpack.iter(CONNECTORS) {
        if super::str_of(c, "service_type") != SERVICE || c.get("deleted") == Some(&Value::Bool(true)) || link_of(st, id).is_none() {
            continue;
        }
        let running = st.metadata.xpack.iter(SYNC_JOBS).filter(|(_, j)| super::connector_of(j) == id).find(|(_, j)| matches!(super::str_of(j, "status"), "in_progress" | "canceling"));
        let last_synced = super::instant_ms(c.get("last_synced"));
        let failed = super::str_of(c, "last_sync_status") == "error";
        let every = every_ms(c, now_ms);
        let state = state_name(paused(c), running.is_some(), last_synced.is_some(), failed, last_synced, every, now_ms);
        let indexed = match running {
            Some((_, j)) => j.get("indexed_document_count").cloned().unwrap_or(Value::Null),
            None => c.get("last_indexed_document_count").cloned().unwrap_or(Value::Null),
        };
        let error = if state == "failed" { c.get("last_sync_error").cloned().unwrap_or(Value::Null) } else { Value::Null };
        // The running job's, else the newest finished one's.
        let newest = running.map(|(_, j)| j).or_else(|| {
            st.metadata.xpack.iter(SYNC_JOBS).filter(|(_, j)| super::connector_of(j) == id).max_by_key(|(_, j)| super::instant_ms(j.get("created_at")).unwrap_or(0)).map(|(_, j)| j)
        });
        let null_keys = newest.and_then(|j| j.pointer(&["metadata", super::postgres::NULL_KEYS])).and_then(Value::as_i64).unwrap_or(0);
        out.push(obj! {
            "connector" => id.clone(),
            "state" => state,
            "indexed" => indexed,
            "error" => error,
            "last_synced" => last_synced.map(Value::from).unwrap_or(Value::Null),
            "every_ms" => every.map(Value::from).unwrap_or(Value::Null),
            "null_keys" => null_keys,
        });
    }
    out
}

/// The node's roll Postgres ([`crate::cluster::ClusterConfig::roll_postgres`]).
#[derive(Clone)]
pub struct Postgres(pub Arc<dyn RollPostgres>);

impl std::fmt::Debug for Postgres {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Postgres")
    }
}

/// [`LINK_HEADER`]'s link, kept in connector `id`'s record when a request carries one.
pub fn remember_link(st: &mut crate::meta::ClusterState, id: &str, header: Option<&str>, now_ms: i64) -> crate::error::EsResult<()> {
    let Some(link) = header.and_then(|h| crate::json::parse(h.as_bytes()).ok().flatten()).as_ref().and_then(Link::parse) else { return Ok(()) };
    let mut rec = st.metadata.xpack.get(super::RECORDS, id).and_then(Value::as_object).cloned().unwrap_or_default();
    rec.insert(LINK.into(), link.to_value());
    crate::xpack::store::put(st, super::RECORDS, id, Value::Obj(rec), now_ms).map(|_| ())
}

/// Connector `id`'s link, if roll's control plane made one.
pub fn link_of(st: &crate::meta::ClusterState, id: &str) -> Option<Link> {
    st.metadata.xpack.get(super::RECORDS, id)?.get(LINK).and_then(Link::parse)
}

/// The configuration a link shows (what the connector's `_configuration` values are).
pub fn shown(link: &Link, incremental: Option<&str>) -> Value {
    let opt = |v: &Option<String>| v.clone().unwrap_or_default();
    obj! {
        "project" => link.project.clone(),
        "branch" => link.branch.clone(),
        "schema" => link.schema.clone(),
        "table" => opt(&link.table),
        "query" => opt(&link.query),
        "key_column" => link.key.join(","),
        "incremental_column" => incremental.unwrap_or_default(),
    }
}

/// One job: the link's source read as its role.
pub async fn sync(cluster: &crate::cluster::Cluster, cid: &str, values: &super::config::Values, sink: &mut Sink<'_>, full: bool, cursor: &Value) -> Result<Value, Stop> {
    let link = link_of(&cluster.state(), cid).ok_or_else(|| {
        Stop::Failed("this roll_postgres connector wasn't linked through roll's API (POST /v1/search/clusters/{id}/connectors/roll-postgres), which checks the right to the database".into())
    })?;
    // The configuration shows the link; one changed through the cluster's endpoint doesn't
    // redirect it.
    let text = |k: &str| values.text(k).unwrap_or_default();
    let same = text("project") == link.project
        && text("branch") == link.branch
        && text("schema") == link.schema
        && values.text("table") == link.table
        && values.text("query").map(|q| q.trim().to_string()) == link.query.as_ref().map(|q| q.trim().to_string())
        && values.list("key_column") == link.key;
    if !same {
        return Err(Stop::Failed("the connector's database, table, query or key changed since it was linked: link it again through roll's API".into()));
    }
    let Some(pg) = cluster.config.roll_postgres.clone() else { return Err(Stop::Failed("roll Postgres isn't reachable from this node".into())) };
    // Its login ends with the sync, whatever ends it.
    let _close = CloseOnDrop(Some((pg.clone(), link.clone())));
    let login = tokio::select! {
        l = pg.0.open(&link) => l.map_err(Stop::Failed)?,
        s = sink.stopped() => return Err(s),
    };
    let (state, now) = (cluster.state(), crate::time::now_millis());
    let c = state.metadata.xpack.get(crate::xpack::entsearch::connectors::CONNECTORS, cid).cloned().unwrap_or(Value::Null);
    drop(state);
    let report = |phase: Phase, null_keys: i64| {
        pg.0.report(Report { cluster: crate::branch::cluster_id(cluster), connector: cid.to_string(), phase, synced_before: c.get("last_synced").is_some_and(|v| !v.is_null()), every_ms: every_ms(&c, now), null_keys })
    };
    report(Phase::Running { full, indexed: 0 }, 0);
    let secret = login.password.clone();
    let target = target_of(login);
    let src = source_of(&link, values.text("incremental_column"), values.int("fetch_size", 100).map_err(Stop::Failed)?.max(1) as usize);
    let progress = |indexed: u64| report(Phase::Running { full, indexed }, 0);
    let result = sync_linked(&target, &src, sink, full, cursor, &progress).await.map_err(|s| match s {
        Stop::Failed(e) => Stop::Failed(e.replace(&secret, "[redacted]")),
        other => other,
    });
    let null_keys = sink.counters.metadata.get(super::postgres::NULL_KEYS).and_then(Value::as_i64).unwrap_or(0);
    report(
        match &result {
            Ok(_) => Phase::Synced { indexed: sink.counters.indexed },
            Err(Stop::Failed(e)) => Phase::Failed(super::capped(e.clone())),
            Err(Stop::Canceled) => Phase::Canceled,
            Err(Stop::Suspended) => Phase::Suspended,
        },
        null_keys,
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_links_state_follows_its_syncs_and_its_schedule() {
        let min = 60_000;
        assert_eq!(state_name(false, true, false, false, None, Some(15 * min), 0), "copying");
        assert_eq!(state_name(false, true, true, false, Some(0), Some(15 * min), 0), "syncing");
        assert_eq!(state_name(true, false, true, false, Some(0), None, 0), "paused");
        assert_eq!(state_name(false, false, true, true, Some(0), Some(15 * min), 0), "failed");
        assert_eq!(state_name(false, false, false, false, None, Some(15 * min), 0), "pending");
        assert_eq!(state_name(false, false, true, false, Some(0), Some(15 * min), 30 * min), "synced");
        assert_eq!(state_name(false, false, true, false, Some(0), Some(15 * min), 32 * min), "lagging");
    }

    #[test]
    fn a_link_reads_a_table_or_a_query_never_both() {
        let l = Link { maker: "usr_1".into(), project: "p".into(), branch: "main".into(), role: "r".into(), schema: "public".into(), table: Some("products".into()), query: None, key: vec!["id".into()] };
        let back = Link::parse(&crate::json::parse(l.to_json().as_bytes()).unwrap().unwrap()).unwrap();
        assert_eq!(back, l);
        let both = Link { query: Some("SELECT 1".into()), ..l.clone() };
        assert!(Link::parse(&crate::json::parse(both.to_json().as_bytes()).unwrap().unwrap()).is_none());
        let neither = Link { table: None, ..l };
        assert!(Link::parse(&crate::json::parse(neither.to_json().as_bytes()).unwrap().unwrap()).is_none());
    }
}
