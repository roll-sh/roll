//! A roll Postgres table or query into a cluster's index: linking a `roll_postgres` connector
//! (`search_es::xpack::entsearch::sync::roll_postgres`, docs/search/architecture.md, "roll
//! Postgres").
//!
//! `POST /v1/search/clusters/{id}/connectors/roll-postgres` takes `write` on the cluster and
//! `reveal` on the database at the gate (roll-access's catalogue lends the body's `project`), as
//! linking a database to a roll apps service does; the caller never sees a credential. It records
//! who linked it as the connector's maker, and every sync asks roll-access again whether the
//! maker may still reveal the database, so a revoked token or a person who left the project stops
//! it at once.
//!
//! roll makes a role of the connector's own on the branch ([`role_for`]): it reads every table
//! (`pg_read_all_data`), can't write, and has no password until a sync starts, when rolld gives
//! it a new one valid for that sync and hands it over in memory. No credential is stored anywhere.
//! Deleting the link drops the role.
//!
//! The routes beside it list the cluster's linked connectors, show one with its last job, pause
//! and resume its schedules, and delete it.
//!
//! **Live state.** Each link's state (`copying` with its count so far, `syncing`, `synced`,
//! `lagging`, `paused`, `failed` with why; `search_es::…::roll_postgres::state_name`) is on the
//! cluster's status (`GET /v1/search/clusters/{id}`, `status.connectors`): from the cluster's own
//! documents while it's loaded, and from what its syncs last reported here while it sleeps. Every
//! change is a [`ConnectorEvent`] on [`Control::connector_events`] (and a log line), which a live
//! feed carries; a link that falls behind its schedule turns `lagging` on the next background
//! pass ([`Control::sweep_postgres_lag`]).
//!
//! rolld installs roll Postgres ([`crate::Control::set_postgres`]); without it a link is refused
//! and a connector's sync fails. Its source side ([`Databases`], search-es's `RollPostgres`) is
//! all roll Postgres' existing interface: its catalog, its own SQL (`SqlAs::Internal`) and its
//! connection strings, so another engine can stand behind the same trait.

use crate::control::{Control, ControlError, Result};
use async_trait::async_trait;
use roll_crypto::sha2::{Digest, Sha256};
use search_es::EsRequest;
use search_es::xpack::entsearch::sync::roll_postgres::{LINK_HEADER, Link, Phase, Report, RollPostgres, SERVICE, shown, state_name};
/// What rolld returns (its crate doesn't name search-es).
pub use search_es::xpack::entsearch::sync::roll_postgres::Login;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

const OFF: &str = "roll Postgres isn't available on this node";
/// A new link's schedules: incremental every 15 minutes (a sync wakes the database's compute,
/// which then sleeps again), and a full sync, which also deletes rows gone since, daily.
pub const INCREMENTAL_EVERY: &str = "0 0/15 * * * ?";
pub const FULL_EVERY: &str = "0 0 3 * * ?";

/// Why roll Postgres refused.
#[derive(Debug)]
pub enum Failure {
    /// The project or branch isn't there (or isn't the caller's to name).
    Refused(String),
    /// Not now.
    Unavailable(String),
}

/// roll Postgres as rolld reaches it in process: pg-control's own SQL (`SqlAs::Internal`) for the
/// role, roll-access for who may still reveal the database.
#[async_trait]
pub trait Databases: Send + Sync {
    /// The project's id (named by id or name) and the branch's name, once both exist.
    async fn resolve(&self, project: &str, branch: &str) -> std::result::Result<(String, String), Failure>;
    /// Whether `maker` (`operator`, `usr_…`, `operator-token:<grant>`) may reveal project
    /// `project` (its id) now.
    async fn reaches(&self, maker: &str, project: &str) -> bool;
    /// Makes `role` on the branch, again if it's there ([`reader_sql`]: a member of
    /// [`READER_GROUP`] only, read-only), unable to sign in.
    async fn issue(&self, project: &str, branch: &str, role: &str) -> std::result::Result<(), String>;
    /// A login of `role` for one sync: a new random password that can start a session for a
    /// couple of minutes (only the handshake checks it), ended by [`Self::close`] as the sync ends.
    async fn login(&self, project: &str, branch: &str, role: &str) -> std::result::Result<Login, String>;
    /// Ends `role`'s login ([`close_reader_sql`]): it can't sign in again until the next login.
    async fn close(&self, project: &str, branch: &str, role: &str) -> std::result::Result<(), String>;
    /// Drops `role` and ends its sessions; one that's gone (or whose project is) is dropped.
    async fn revoke(&self, project: &str, branch: &str, role: &str) -> std::result::Result<(), String>;
}

/// A change in what a link is doing ([`Control::connector_events`]): `kind` is always
/// `search.connector.state`. Never a credential or a row.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ConnectorEvent {
    pub kind: &'static str,
    /// The cluster's id.
    pub cluster: String,
    pub connector: String,
    pub service: &'static str,
    pub state: &'static str,
    /// The state before (`None`: the first this node heard of it).
    pub previous: Option<&'static str>,
    /// Documents indexed: so far while copying or syncing, else by the last sync.
    pub indexed: Option<u64>,
    /// Why it failed.
    pub error: Option<String>,
    /// When a sync last completed (Unix ms).
    pub last_synced: Option<i64>,
    pub at: i64,
}

/// What a link last reported here.
#[derive(Clone, Debug, Default)]
struct Live {
    running: bool,
    synced_before: bool,
    failed: Option<String>,
    paused: bool,
    indexed: Option<u64>,
    /// Rows the last sync left out for a NULL key.
    null_keys: i64,
    last_synced: Option<i64>,
    every_ms: Option<i64>,
    state: Option<&'static str>,
    /// When progress was last sent as an event.
    told_at: i64,
}

impl Live {
    fn state(&self, now: i64) -> &'static str {
        state_name(self.paused, self.running, self.synced_before, self.failed.is_some(), self.last_synced, self.every_ms, now)
    }
}

/// The least time between two progress events of one running sync.
const PROGRESS_EVERY_MS: i64 = 2_000;

/// The node's roll Postgres: rolld's, once it installs it; and what its links last reported.
pub(crate) struct Hub {
    inner: OnceLock<Arc<dyn Databases>>,
    live: Mutex<HashMap<(String, String), Live>>,
    events: tokio::sync::broadcast::Sender<ConnectorEvent>,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub { inner: OnceLock::new(), live: Mutex::default(), events: tokio::sync::broadcast::channel(256).0 }
    }
}

impl Hub {
    /// Updates link `(cluster, connector)` with `f` and tells of a new state, or of progress at
    /// most every [`PROGRESS_EVERY_MS`].
    fn update(&self, cluster: &str, connector: &str, f: impl FnOnce(&mut Live)) {
        let now = crate::meter::now_ms();
        let event = {
            let mut live = self.live.lock().unwrap_or_else(|p| p.into_inner());
            let l = live.entry((cluster.to_string(), connector.to_string())).or_default();
            let (before, counted) = (l.state, l.indexed);
            f(l);
            let state = l.state(now);
            let moved = before != Some(state);
            let progressed = matches!(state, "copying" | "syncing") && counted != l.indexed && now - l.told_at >= PROGRESS_EVERY_MS;
            l.state = Some(state);
            if !moved && !progressed {
                None
            } else {
                l.told_at = now;
                Some(ConnectorEvent {
                    kind: "search.connector.state",
                    cluster: cluster.to_string(),
                    connector: connector.to_string(),
                    service: SERVICE,
                    state,
                    previous: before,
                    indexed: l.indexed,
                    error: l.failed.clone().filter(|_| state == "failed"),
                    last_synced: l.last_synced,
                    at: now,
                })
            }
        };
        if let Some(e) = event {
            if e.previous != Some(e.state) {
                tracing::info!(cluster = e.cluster, connector = e.connector, state = e.state, previous = e.previous, indexed = e.indexed, "a roll Postgres search link's state changed");
            }
            let _ = self.events.send(e);
        }
    }

    /// Link `(cluster, connector)`'s state as last reported here: `{connector, state, indexed,
    /// error, last_synced, every_ms}` for each.
    fn reported(&self, cluster: &str) -> Vec<Value> {
        let now = crate::meter::now_ms();
        let live = self.live.lock().unwrap_or_else(|p| p.into_inner());
        let mut out: Vec<Value> = live
            .iter()
            .filter(|((c, _), _)| c == cluster)
            .map(|((_, id), l)| {
                let state = l.state(now);
                json!({ "connector": id, "state": state, "indexed": l.indexed, "error": l.failed.clone().filter(|_| state == "failed"), "last_synced": l.last_synced, "every_ms": l.every_ms, "null_keys": l.null_keys })
            })
            .collect();
        out.sort_by(|a, b| a["connector"].as_str().cmp(&b["connector"].as_str()));
        out
    }

    fn forget(&self, cluster: &str, connector: &str) {
        self.live.lock().unwrap_or_else(|p| p.into_inner()).remove(&(cluster.to_string(), connector.to_string()));
    }

    /// Forgets every link of `cluster`.
    pub(crate) fn forget_cluster(&self, cluster: &str) {
        self.live.lock().unwrap_or_else(|p| p.into_inner()).retain(|(c, _), _| c != cluster);
    }
}

impl Hub {
    fn get(&self) -> std::result::Result<&Arc<dyn Databases>, ControlError> {
        self.inner.get().ok_or_else(|| ControlError::Unavailable(OFF.into()))
    }
}

#[async_trait]
impl RollPostgres for Hub {
    async fn open(&self, link: &Link) -> std::result::Result<Login, String> {
        let db = self.inner.get().ok_or_else(|| OFF.to_string())?;
        if !db.reaches(&link.maker, &link.project).await {
            return Err("whoever linked this connector may no longer reveal the database: link it again".into());
        }
        if !valid_role(&link.role) {
            return Err("the link names a role roll didn't make".into());
        }
        db.login(&link.project, &link.branch, &link.role).await
    }

    async fn close(&self, link: &Link) {
        let Some(db) = self.inner.get() else { return };
        if valid_role(&link.role)
            && let Err(e) = db.close(&link.project, &link.branch, &link.role).await
        {
            tracing::warn!(project = link.project, role = link.role, error = e, "ending a roll Postgres search link's login failed: its password stops working within minutes anyway");
        }
    }

    fn report(&self, r: Report) {
        let now = crate::meter::now_ms();
        self.update(&r.cluster, &r.connector, |l| {
            l.every_ms = r.every_ms;
            l.synced_before = l.synced_before || r.synced_before;
            // Paused stays paused (a sync already running when it was paused reports on).
            if !matches!(r.phase, Phase::Running { .. }) {
                l.null_keys = r.null_keys;
            }
            match r.phase {
                Phase::Running { indexed, .. } => {
                    l.running = true;
                    l.indexed = Some(indexed);
                }
                Phase::Synced { indexed } => {
                    (l.running, l.failed, l.synced_before) = (false, None, true);
                    l.indexed = Some(indexed);
                    l.last_synced = Some(now);
                }
                Phase::Failed(why) => (l.running, l.failed) = (false, Some(why)),
                Phase::Canceled | Phase::Suspended => l.running = false,
            }
        });
    }
}

/// The role roll makes for connector `connector` of cluster `cluster` (its catalog id):
/// `roll_srch_` and 16 hex digits of a hash of both, so it needs no quoting and nothing has to
/// remember it.
pub fn role_for(cluster: &str, connector: &str) -> String {
    let h = Sha256::digest(format!("{cluster}\0{connector}").as_bytes());
    format!("roll_srch_{}", &hex::encode(h)[..16])
}

/// Whether `role` is a name [`role_for`] makes: no other role is ever altered or dropped.
pub fn valid_role(role: &str) -> bool {
    role.strip_prefix("roll_srch_").is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// What marks a role roll made for a connector ([`reader_sql`]): its comment. Only a role with it,
/// and nothing past what [`reader_sql`] gives it, is ever given a password or dropped on a link's
/// word.
pub const READER_MARK: &str = "roll:search-reader";

/// The role a connector's reader is a member of, and of nothing else: roll Postgres' fixed reader
/// role (docs/permissions.md, "roll_reader"), which holds `SELECT` on the app schemas' tables, views
/// and sequences and `USAGE` on those schemas, kept current by default privileges, and is a member
/// of no owner.
pub const READER_GROUP: &str = "roll_reader";

/// What neither a reader nor [`READER_GROUP`] may ever be a member of, by any path: a superuser's
/// powers, the server's files and programs, every row of every table (`pg_authid`'s verifiers,
/// `pg_subscription`'s connection strings among them), other sessions' statements, and signalling
/// other sessions.
const FORBIDDEN: &str = "'pg_read_all_data', 'pg_write_all_data', 'pg_read_all_stats', 'pg_monitor', 'pg_signal_backend', 'pg_execute_server_program', 'pg_read_server_files', 'pg_write_server_files'";

/// Raises unless the role in `r` is a reader roll made: marked, with no attribute, and a member
/// (by any path) of no superuser and none of [`FORBIDDEN`].
fn reader_check() -> String {
    format!(
        "IF pg_catalog.shobj_description(r.oid, 'pg_authid') IS DISTINCT FROM '{READER_MARK}' \
           OR r.rolsuper OR r.rolcreaterole OR r.rolcreatedb OR r.rolreplication OR r.rolbypassrls \
           OR EXISTS (SELECT 1 FROM pg_catalog.pg_roles s WHERE (s.rolsuper OR s.rolname IN ({FORBIDDEN})) AND s.oid <> r.oid AND pg_catalog.pg_has_role(r.oid, s.oid, 'MEMBER')) THEN \
           RAISE EXCEPTION 'the role % is not a reader roll made', r.rolname USING ERRCODE = 'insufficient_privilege'; \
         END IF;"
    )
}

/// The SQL that makes connector role `role` ([`valid_role`]), again if it's there, as roll's own
/// SQL on the branch (rolld: pg-control's `SqlAs::Internal`, catalog names only, no trigger of the
/// owner's fires).
///
/// It is a member of [`READER_GROUP`] (its rights, never its name: `INHERIT TRUE, SET FALSE` from
/// 16) and of nothing else, re-checked and re-granted at every login: it reads the app's tables,
/// views and sequences, under their row-security policies, and nothing more. Never an owner role
/// (an owner may hold `pg_read_all_data` itself, as a roll secrets write link's role that came to
/// own a table does, and it writes and signals), and never `pg_read_all_data`: an owner's view,
/// policy, type or function runs as the reader, so a reader that could read what only a superuser
/// may would hand it to them. [`READER_GROUP`] must be there and hold none of [`FORBIDDEN`] (roll
/// Postgres makes it); otherwise nothing is changed and the statement fails.
///
/// Its sessions' transactions are read-only (`default_transaction_read_only`, which a sync's own
/// transactions are too; with only `SELECT` it can't write anyway, but a `SECURITY DEFINER`
/// function anyone may call could), only the catalog's names resolve unqualified, it opens at most
/// two sessions, and it is marked [`READER_MARK`]. With `login` (a SCRAM verifier, and when it
/// stops working) it may sign in until then; without, it can't. A role of that name that isn't such
/// a reader is refused, never changed. Plain Postgres (14 and later): nothing of an engine's own.
pub fn reader_sql(role: &str, login: Option<(&str, &str)>) -> String {
    debug_assert!(valid_role(role));
    let check = reader_check();
    let login = match login {
        Some((verifier, until)) => format!("EXECUTE pg_catalog.format('ALTER ROLE {role} LOGIN PASSWORD %L VALID UNTIL %L', '{}', '{}');", verifier.replace('\'', "''"), until.replace('\'', "''")),
        None => format!("EXECUTE 'ALTER ROLE {role} NOLOGIN PASSWORD NULL';"),
    };
    format!(
        "DO $roll_reader$ DECLARE r pg_catalog.pg_roles%ROWTYPE; g pg_catalog.pg_roles%ROWTYPE; o record; \
           v16 boolean := pg_catalog.current_setting('server_version_num')::pg_catalog.int4 OPERATOR(pg_catalog.>=) 160000; BEGIN \
           SELECT * INTO g FROM pg_catalog.pg_roles WHERE rolname OPERATOR(pg_catalog.=) '{READER_GROUP}'; \
           IF NOT FOUND THEN \
             RAISE EXCEPTION 'this database has no {READER_GROUP} role yet' USING ERRCODE = 'undefined_object'; \
           END IF; \
           IF g.rolsuper OR g.rolcreaterole OR g.rolcreatedb OR g.rolreplication OR g.rolbypassrls OR g.rolcanlogin \
              OR EXISTS (SELECT 1 FROM pg_catalog.pg_roles s WHERE (s.rolsuper OR s.rolname IN ({FORBIDDEN})) AND s.oid <> g.oid AND pg_catalog.pg_has_role(g.oid, s.oid, 'MEMBER')) THEN \
             RAISE EXCEPTION '{READER_GROUP} reads more than the app''s tables: a connector won''t sign in through it' USING ERRCODE = 'insufficient_privilege'; \
           END IF; \
           SELECT * INTO r FROM pg_catalog.pg_roles WHERE rolname OPERATOR(pg_catalog.=) '{role}'; \
           IF NOT FOUND THEN \
             EXECUTE 'CREATE ROLE {role} NOLOGIN CONNECTION LIMIT 2'; \
             EXECUTE 'COMMENT ON ROLE {role} IS ''{READER_MARK}'''; \
             SELECT * INTO r FROM pg_catalog.pg_roles WHERE rolname OPERATOR(pg_catalog.=) '{role}'; \
           END IF; \
           {check} \
           EXECUTE 'ALTER ROLE {role} INHERIT CONNECTION LIMIT 2'; \
           EXECUTE 'ALTER ROLE {role} SET default_transaction_read_only = on'; \
           EXECUTE 'ALTER ROLE {role} SET search_path = pg_catalog, pg_temp'; \
           FOR o IN SELECT x.rolname FROM pg_catalog.pg_auth_members m JOIN pg_catalog.pg_roles x ON x.oid OPERATOR(pg_catalog.=) m.roleid WHERE m.member OPERATOR(pg_catalog.=) r.oid AND m.roleid OPERATOR(pg_catalog.<>) g.oid LOOP \
             EXECUTE pg_catalog.format('REVOKE %I FROM {role}', o.rolname); \
           END LOOP; \
           IF v16 THEN EXECUTE 'GRANT {READER_GROUP} TO {role} WITH INHERIT TRUE, SET FALSE'; \
           ELSE EXECUTE 'GRANT {READER_GROUP} TO {role}'; END IF; \
           {login} \
         END $roll_reader$;"
    )
}

/// The SQL that ends connector role `role`'s login (`NOLOGIN`, no password) after a sync; a role
/// that isn't there is done, one that isn't a reader roll made is refused.
pub fn close_reader_sql(role: &str) -> String {
    debug_assert!(valid_role(role));
    let check = reader_check();
    format!(
        "DO $roll_reader$ DECLARE r pg_catalog.pg_roles%ROWTYPE; BEGIN \
           SELECT * INTO r FROM pg_catalog.pg_roles WHERE rolname OPERATOR(pg_catalog.=) '{role}'; \
           IF NOT FOUND THEN RETURN; END IF; \
           {check} \
           EXECUTE 'ALTER ROLE {role} NOLOGIN PASSWORD NULL'; \
         END $roll_reader$;"
    )
}

/// The SQL that ends connector role `role`'s sessions and drops it; one that isn't there is done.
/// A role of that name that isn't a reader roll made is refused, never dropped.
pub fn drop_reader_sql(role: &str) -> String {
    debug_assert!(valid_role(role));
    let check = reader_check();
    format!(
        "DO $roll_reader$ DECLARE r pg_catalog.pg_roles%ROWTYPE; BEGIN \
           SELECT * INTO r FROM pg_catalog.pg_roles WHERE rolname OPERATOR(pg_catalog.=) '{role}'; \
           IF NOT FOUND THEN RETURN; END IF; \
           {check} \
           PERFORM pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE usename OPERATOR(pg_catalog.=) '{role}'; \
           EXECUTE 'DROP OWNED BY {role}'; \
           EXECUTE 'DROP ROLE {role}'; \
         END $roll_reader$;"
    )
}

/// A key: one column, or several (`["a", "b"]` or `"a,b"`).
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Columns {
    One(String),
    Many(Vec<String>),
}

impl Columns {
    fn list(self) -> Vec<String> {
        match self {
            Columns::One(s) => s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect(),
            Columns::Many(v) => v.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        }
    }
}

/// A new link (`POST …/connectors/roll-postgres`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLink {
    /// The roll Postgres project, by id or name.
    pub project: String,
    /// The branch, by name or id (`main` by default).
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub schema: Option<String>,
    /// The table; or `query`.
    #[serde(default)]
    pub table: Option<String>,
    /// One `SELECT` read instead of a table; it needs `key_column`.
    #[serde(default)]
    pub query: Option<String>,
    /// The column(s) whose values are a document's `_id` and its read order: unique, never NULL.
    /// A table's primary key by default.
    #[serde(default)]
    pub key_column: Option<Columns>,
    /// A timestamp or ever-increasing column (`updated_at`): incremental syncs read only rows at
    /// or after the last sync's maximum.
    #[serde(default)]
    pub incremental_column: Option<String>,
    /// The index (made when missing; `content-<table>` by default; it must start with `content-`).
    #[serde(default)]
    pub index_name: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// How often an incremental sync runs (a Quartz cron; every 15 minutes by default).
    #[serde(default)]
    pub interval: Option<String>,
    /// How often a full sync runs, which also deletes rows gone since (daily by default).
    #[serde(default)]
    pub full_interval: Option<String>,
}

/// Who is linking, as the gate decided the request.
pub struct Linker {
    /// What the connector is kept as made by (`operator`, `usr_…`, `operator-token:<grant>`).
    pub maker: String,
}

fn invalid(m: impl Into<String>) -> ControlError {
    ControlError::Invalid(m.into())
}

/// A name as an index name can hold it: lowercase, anything else a `-`.
fn index_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '-' }).collect()
}

/// A connector id as Elasticsearch takes one in a path: letters, digits, `-` and `_`.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A name of a schema, table or column: what Postgres takes as an identifier (quoted when read).
fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && !s.contains('\0')
}

fn cron(c: Option<String>, default: &str, what: &str) -> Result<String> {
    let c = c.unwrap_or_else(|| default.into());
    if !search_es::xpack::watcher::schedule::valid_cron(&c) {
        return Err(invalid(format!("[{what}] isn't a Quartz cron expression: [{c}]")));
    }
    Ok(c)
}

/// The cluster's answer as `ControlError` when it refused.
fn refused(status: u16, body: &[u8]) -> ControlError {
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let why = body.pointer("/error/reason").and_then(Value::as_str).unwrap_or("refused").to_string();
    match status {
        400 => invalid(why),
        404 => ControlError::NotFound(why),
        409 => ControlError::Conflict(why),
        _ => ControlError::Unavailable(why),
    }
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn config_value(c: &Value, k: &str) -> Value {
    c.pointer(&format!("/configuration/{k}/value")).cloned().unwrap_or(Value::Null)
}

/// A linked connector as the routes answer it: where it reads from, its schedules and how its
/// last sync went.
fn summary(c: &Value) -> Value {
    let sched = |k: &str| json!({ "enabled": c.pointer(&format!("/scheduling/{k}/enabled")).and_then(Value::as_bool).unwrap_or(false), "interval": c.pointer(&format!("/scheduling/{k}/interval")).cloned().unwrap_or(Value::Null) });
    let (inc, full) = (sched("incremental"), sched("full"));
    let paused = inc["enabled"] == false && full["enabled"] == false;
    let text = |k: &str| config_value(c, k).as_str().filter(|s| !s.is_empty()).map(|s| Value::from(s.to_string())).unwrap_or(Value::Null);
    json!({
        "id": c["id"],
        "name": c["name"],
        "index_name": c["index_name"],
        "project": text("project"),
        "branch": text("branch"),
        "schema": text("schema"),
        "table": text("table"),
        "query": text("query"),
        "key_column": text("key_column"),
        "incremental_column": text("incremental_column"),
        "paused": paused,
        "schedule": { "incremental": inc, "full": full },
        "status": c["status"],
        "last_sync_status": c["last_sync_status"],
        "last_sync_error": c["last_sync_error"],
        "last_synced": c["last_synced"],
        "last_indexed_document_count": c["last_indexed_document_count"],
        "last_deleted_document_count": c["last_deleted_document_count"],
    })
}

impl Control {
    /// Every change in what a `roll_postgres` link is doing, as this node hears of it.
    pub fn connector_events(&self) -> tokio::sync::broadcast::Receiver<ConnectorEvent> {
        self.postgres.events.subscribe()
    }

    /// The cluster's `roll_postgres` links and what each is doing (its status' `connectors`): from
    /// its documents while it's loaded here, else as its syncs last reported here.
    pub(crate) fn postgres_states(&self, c: &crate::store::SearchCluster) -> Vec<Value> {
        match self.node.get_loaded(&c.name) {
            Some(l) => {
                let st = l.cluster.state();
                search_es::xpack::entsearch::sync::roll_postgres::states(&st, crate::meter::now_ms())
                    .into_iter()
                    .filter_map(|v| serde_json::from_str(&v.to_json()).ok())
                    .collect()
            }
            None => self.postgres.reported(&c.id),
        }
    }

    /// On the background pass: links whose syncs fell behind their schedule turn `lagging` (with an
    /// event), since no sync reports what doesn't happen; and what's kept of links that are gone
    /// (their cluster deleted, or the connector deleted through the cluster's own endpoint) goes.
    pub(crate) async fn sweep_postgres_lag(&self) {
        let keys: Vec<(String, String)> = self.postgres.live.lock().unwrap_or_else(|p| p.into_inner()).keys().cloned().collect();
        let mut clusters: HashMap<String, Option<Vec<String>>> = HashMap::new();
        for (cluster, connector) in keys {
            // The cluster's links now: from its documents when loaded here; `None` keeps them.
            if !clusters.contains_key(&cluster) {
                let known = match self.get(&cluster).await {
                    Err(ControlError::NotFound(_)) => Some(Vec::new()),
                    Ok(c) => self.node.get_loaded(&c.name).map(|_| self.postgres_states(&c).iter().filter_map(|s| s["connector"].as_str().map(str::to_string)).collect()),
                    Err(_) => None,
                };
                clusters.insert(cluster.clone(), known);
            }
            if clusters.get(&cluster).and_then(Option::as_ref).is_some_and(|known| !known.contains(&connector)) {
                self.postgres.forget(&cluster, &connector);
                continue;
            }
            self.postgres.update(&cluster, &connector, |_| {});
        }
    }

    /// Installs roll Postgres (rolld's), once.
    pub fn set_postgres(&self, db: Arc<dyn Databases>) {
        let _ = self.postgres.inner.set(db);
    }

    /// Links a table or a query of roll Postgres project `b.project` to a new `roll_postgres`
    /// connector of cluster `id` writing `b.index_name`, as `who` (whom the gate let reveal the
    /// database), makes the connector's role and starts its first (full) sync. The connector as
    /// [`Control::postgres_link`] shows it. Everything a request can get wrong is checked before
    /// anything is made; a later step the cluster refuses takes a new connector and its role away
    /// again.
    pub async fn link_postgres(&self, id: &str, who: Linker, b: NewLink) -> Result<Value> {
        let c = self.get(id).await?;
        let db = self.postgres.get()?;
        let schema = b.schema.filter(|s| !s.is_empty()).unwrap_or_else(|| "public".into());
        let table = b.table.filter(|t| !t.is_empty());
        let query = match b.query.filter(|q| !q.trim().is_empty()) {
            Some(q) => Some(search_es::xpack::entsearch::sync::postgres::check_query(&q).map_err(invalid)?),
            None => None,
        };
        if table.is_some() == query.is_some() {
            return Err(invalid("name a [table] or a [query], not both"));
        }
        let key = b.key_column.map(Columns::list).unwrap_or_default();
        if query.is_some() && key.is_empty() {
            return Err(invalid("a [query] needs a [key_column]: the column(s) whose values are a document's _id"));
        }
        if key.len() > 16 {
            return Err(invalid("[key_column] names at most 16 columns"));
        }
        let incremental = b.incremental_column.filter(|c| !c.is_empty());
        let names_ok = valid_name(&schema) && table.as_deref().is_none_or(valid_name) && key.iter().all(|k| valid_name(k) && !k.contains(',')) && incremental.as_deref().is_none_or(valid_name);
        if !names_ok {
            return Err(invalid("[schema], [table], [key_column] and [incremental_column] are names of 1 to 63 bytes"));
        }
        let cid = match b.id {
            Some(i) if valid_id(&i) => i,
            Some(_) => return Err(invalid("[id] is 1 to 128 letters, digits, - or _")),
            None => format!("pg-{}", crate::control::new_id().trim_start_matches("srch_").to_ascii_lowercase()),
        };
        let index_name = b.index_name.filter(|i| !i.is_empty()).unwrap_or_else(|| match &table {
            Some(t) => format!("content-{}", index_part(t)),
            None => format!("content-{}", index_part(&cid)),
        });
        let interval = cron(b.interval, INCREMENTAL_EVERY, "interval")?;
        let full_interval = cron(b.full_interval, FULL_EVERY, "full_interval")?;
        let branch = b.branch.filter(|x| !x.is_empty()).unwrap_or_else(|| "main".into());
        // The second resource: `reveal` on the database, which the gate asked for this request; the
        // maker's now (what every sync asks again). A project or branch that isn't there answers the
        // same as one they may not reveal.
        let refusal = || ControlError::Forbidden(format!("roll Postgres has no project [{}] with a branch [{branch}] you may reveal", b.project));
        let (project, branch) = match db.resolve(&b.project, &branch).await {
            Ok(x) => x,
            Err(Failure::Unavailable(m)) => return Err(ControlError::Unavailable(m)),
            Err(Failure::Refused(_)) => return Err(refusal()),
        };
        if !db.reaches(&who.maker, &project).await {
            return Err(refusal());
        }
        let role = role_for(&c.id, &cid);
        let link = Link { maker: who.maker, project: project.clone(), branch: branch.clone(), role: role.clone(), schema, table: table.clone(), query, key };
        let path = format!("/_connector/{cid}");
        // Never over another connector (a link of its own, or one made through the cluster's
        // endpoint): a link is a new connector.
        if self.call_as_roll(&c, EsRequest::new("GET", &path), true).await.status < 300 {
            return Err(ControlError::Conflict(format!("the cluster has a connector [{cid}] already: delete it first, or link under another [id]")));
        }
        db.issue(&project, &branch, &role).await.map_err(ControlError::Unavailable)?;
        // What it reads, checked as the reader before anything is made in the cluster: there,
        // readable, its key and incremental columns among its columns, none named as a field roll
        // or Elasticsearch writes. Its login ends either way.
        let checked = match db.login(&project, &branch, &role).await {
            Ok(login) => {
                let src = search_es::xpack::entsearch::sync::roll_postgres::source_of(&link, incremental.clone(), 1);
                let probed = search_es::xpack::entsearch::sync::postgres::probe(&search_es::xpack::entsearch::sync::roll_postgres::target_of(login), &src).await.map_err(invalid);
                let _ = db.close(&project, &branch, &role).await;
                probed
            }
            Err(e) => Err(ControlError::Unavailable(e)),
        };
        if let Err(e) = checked {
            let _ = db.revoke(&project, &branch, &role).await;
            return Err(e);
        }
        let name = b.name.unwrap_or_else(|| format!("{} from {}", table.as_deref().unwrap_or("query"), b.project));
        let call = |method: &str, uri: String, body: Value, link: Option<&Link>| {
            let mut req = EsRequest::json(method, &uri, bytes::Bytes::from(body.to_string()));
            if let Some(l) = link {
                req.headers.push((LINK_HEADER.into(), l.to_json()));
            }
            req
        };
        let values = serde_json::from_str::<Value>(&shown(&link, incremental.as_deref()).to_json()).unwrap_or(Value::Null);
        let steps = [
            call("PUT", path.clone(), json!({ "index_name": index_name, "name": name, "service_type": SERVICE, "is_native": true }), Some(&link)),
            call("PUT", format!("{path}/_configuration"), json!({ "values": values }), None),
            call("PUT", format!("{path}/_scheduling"), json!({ "scheduling": { "incremental": { "enabled": true, "interval": interval }, "full": { "enabled": true, "interval": full_interval } } }), None),
            call("POST", "/_connector/_sync_job".into(), json!({ "id": cid, "job_type": "full", "trigger_method": "on_demand" }), None),
        ];
        // As roll, past `call_any`'s strip of the headers only roll says: the link is one.
        for (i, req) in steps.into_iter().enumerate() {
            let resp = self.call_as_roll(&c, req, true).await;
            if resp.status < 300 {
                continue;
            }
            // A connector this link made goes again rather than stay half made, and its role.
            if i > 0 {
                let _ = self.call_as_roll(&c, EsRequest::new("DELETE", &format!("{path}?hard=true&delete_sync_jobs=true")), true).await;
            }
            let _ = db.revoke(&project, &branch, &role).await;
            return Err(refused(resp.status, &resp.body));
        }
        self.postgres_link(id, &cid).await
    }

    /// Connector `cid` of cluster `id` when it's a `roll_postgres` one (404 otherwise).
    async fn pg_connector(&self, id: &str, cid: &str) -> Result<(crate::store::SearchCluster, Value)> {
        let c = self.get(id).await?;
        if !valid_id(cid) {
            return Err(ControlError::NotFound(format!("no roll Postgres connector [{cid}]")));
        }
        let resp = self.call_as_roll(&c, EsRequest::new("GET", &format!("/_connector/{cid}")), true).await;
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        if resp.status >= 300 || str_of(&v, "service_type") != SERVICE || v["deleted"] == true {
            return Err(ControlError::NotFound(format!("no roll Postgres connector [{cid}]")));
        }
        Ok((c, v))
    }

    /// The cluster's `roll_postgres` connectors.
    pub async fn postgres_links(&self, id: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let resp = self.call_as_roll(&c, EsRequest::new("GET", &format!("/_connector?service_type={SERVICE}&size=1000")), true).await;
        if resp.status >= 300 {
            return Err(refused(resp.status, &resp.body));
        }
        let v: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
        let links: Vec<Value> = v["results"].as_array().into_iter().flatten().filter(|c| str_of(c, "service_type") == SERVICE).map(summary).collect();
        Ok(json!({ "connectors": links }))
    }

    /// One `roll_postgres` connector and its newest job.
    pub async fn postgres_link(&self, id: &str, cid: &str) -> Result<Value> {
        let (c, v) = self.pg_connector(id, cid).await?;
        let jobs = self.call_as_roll(&c, EsRequest::new("GET", &format!("/_connector/_sync_job?connector_id={cid}&size=1")), true).await;
        let jobs: Value = serde_json::from_slice(&jobs.body).unwrap_or(Value::Null);
        let job = jobs["results"].get(0).map(|j| {
            json!({
                "id": j["id"], "job_type": j["job_type"], "status": j["status"], "error": j["error"],
                "created_at": j["created_at"], "started_at": j["started_at"], "completed_at": j["completed_at"],
                "indexed_document_count": j["indexed_document_count"], "deleted_document_count": j["deleted_document_count"],
                "total_document_count": j["total_document_count"],
            })
        });
        let mut out = summary(&v);
        out["last_job"] = job.unwrap_or(Value::Null);
        if let Some(s) = self.postgres_states(&c).into_iter().find(|s| s["connector"] == cid) {
            out["state"] = s["state"].clone();
            out["indexed"] = s["indexed"].clone();
            out["null_keys"] = s["null_keys"].clone();
        }
        Ok(out)
    }

    /// Pauses (`paused`) or resumes a `roll_postgres` connector: its schedules off, and a job
    /// waiting or running canceled; or on again, with an incremental sync started at once.
    pub async fn pause_postgres_link(&self, id: &str, cid: &str, paused: bool) -> Result<Value> {
        let (c, v) = self.pg_connector(id, cid).await?;
        let interval = |k: &str, d: &str| v.pointer(&format!("/scheduling/{k}/interval")).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(d).to_string();
        let body = json!({ "scheduling": {
            "incremental": { "enabled": !paused, "interval": interval("incremental", INCREMENTAL_EVERY) },
            "full": { "enabled": !paused, "interval": interval("full", FULL_EVERY) },
        } });
        let resp = self.call_as_roll(&c, EsRequest::json("PUT", &format!("/_connector/{cid}/_scheduling"), bytes::Bytes::from(body.to_string())), true).await;
        if resp.status >= 300 {
            return Err(refused(resp.status, &resp.body));
        }
        self.postgres.update(&c.id, cid, |l| {
            l.paused = paused;
            l.running = false;
        });
        if paused {
            for status in ["pending", "in_progress", "suspended"] {
                let jobs = self.call_as_roll(&c, EsRequest::new("GET", &format!("/_connector/_sync_job?connector_id={cid}&status={status}&size=100")), true).await;
                let jobs: Value = serde_json::from_slice(&jobs.body).unwrap_or(Value::Null);
                for j in jobs["results"].as_array().into_iter().flatten() {
                    if let Some(jid) = j["id"].as_str() {
                        let _ = self.call_as_roll(&c, EsRequest::new("PUT", &format!("/_connector/_sync_job/{jid}/_cancel")), true).await;
                    }
                }
            }
        } else {
            let body = json!({ "id": cid, "job_type": "incremental", "trigger_method": "on_demand" });
            let resp = self.call_as_roll(&c, EsRequest::json("POST", "/_connector/_sync_job", bytes::Bytes::from(body.to_string())), true).await;
            if resp.status >= 300 {
                return Err(refused(resp.status, &resp.body));
            }
        }
        self.postgres_link(id, cid).await
    }

    /// Deletes a `roll_postgres` connector, its jobs and its role (the index stays).
    pub async fn delete_postgres_link(&self, id: &str, cid: &str) -> Result<Value> {
        let (c, v) = self.pg_connector(id, cid).await?;
        let db = self.postgres.get()?;
        // Where its role is comes only from the link roll recorded, never from the configuration
        // the cluster's writers can change: a configuration that no longer shows the link (re-aimed
        // at another database through the cluster's endpoint) is refused, nothing done.
        let link = self.node.get_loaded(&c.name).and_then(|l| search_es::xpack::entsearch::sync::roll_postgres::link_of(&l.cluster.state(), cid));
        if let Some(l) = &link {
            let shown = |k: &str| config_value(&v, k).as_str().unwrap_or_default().to_string();
            if shown("project") != l.project || shown("branch") != l.branch {
                return Err(ControlError::Conflict(format!(
                    "connector [{cid}]'s configuration names another database than it was linked to (project [{}], branch [{}]): put those back with PUT _connector/{cid}/_configuration, then delete it",
                    l.project, l.branch
                )));
            }
        }
        let resp = self.call_as_roll(&c, EsRequest::new("DELETE", &format!("/_connector/{cid}?hard=true&delete_sync_jobs=true")), true).await;
        if resp.status >= 300 {
            return Err(refused(resp.status, &resp.body));
        }
        self.postgres.forget(&c.id, cid);
        // No link (a branch's copy, which never had a role of its own): nothing to drop.
        let revoked = match link.filter(|l| valid_role(&l.role)) {
            None => false,
            Some(l) => match db.revoke(&l.project, &l.branch, &l.role).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(cluster = c.name, connector = cid, error = e, "dropping a roll Postgres connector's role failed: it can't sign in (no login outlives a sync)");
                    false
                }
            },
        };
        Ok(json!({ "deleted": true, "role_dropped": revoked }))
    }
}
