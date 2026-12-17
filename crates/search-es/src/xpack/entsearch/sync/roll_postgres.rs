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

/// roll Postgres as the node reaches it (rolld's, in process).
#[async_trait]
pub trait RollPostgres: Send + Sync {
    /// A login of `link.role` for one sync, once `link.maker` may still reveal the project.
    /// Never stored; its error never holds a credential.
    async fn open(&self, link: &Link) -> Result<Login, String>;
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
    let login = tokio::select! {
        l = pg.0.open(&link) => l.map_err(Stop::Failed)?,
        s = sink.stopped() => return Err(s),
    };
    let secret = login.password.clone();
    let target = Target { host: login.host, addr: login.addr, user: login.user, password: Some(login.password), database: login.database, options: login.options, tls: login.tls.then_some(None) };
    let src = Source {
        schema: link.schema.clone(),
        table: link.table.clone(),
        query: link.query.clone(),
        key: link.key.clone(),
        incremental: values.text("incremental_column"),
        fetch: values.int("fetch_size", 100).map_err(Stop::Failed)?.max(1) as usize,
    };
    sync_linked(&target, &src, sink, full, cursor).await.map_err(|s| match s {
        Stop::Failed(e) => Stop::Failed(e.replace(&secret, "[redacted]")),
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
