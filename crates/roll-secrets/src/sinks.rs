//! Audit export and streaming (docs/secrets.md, "Audit log"): a project's audit rows to a SIEM.
//!
//! A sink is an HTTPS URL that receives the project's new audit rows in order: batches of up to
//! 200, signed like syncs and every roll webhook (`X-Roll-Signature-256: sha256=HMAC(secret, "ts.body")`, `X-Roll-Delivery`), never a value
//! (audit rows hold none). Each sink keeps a cursor, the last row id delivered; the sweeper claims a
//! sink in a write before delivering, so no two nodes deliver one batch, and a failed delivery
//! retries the same batch later, backing off. A deleted or paused sink first takes the rows up to
//! the one that says so. roll-secrets has no HTTP client: rolld's [`Deliver`] posts.

use crate::access::{Action, Caller, Scope};
use crate::audit::AuditEntry;
use crate::{Error, Result, Secrets, Value, audit, names};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS audit_sinks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    url TEXT NOT NULL,
    secret BLOB NOT NULL,
    cursor INTEGER NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    delivered_at INTEGER,
    running_until INTEGER NOT NULL,
    retry_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS audit_sinks_project ON audit_sinks (project_id);
";

/// Rows per delivery.
const BATCH: i64 = 200;
/// How long a claim holds (renewed at each batch).
const HOLD_MS: i64 = 2 * 60_000;
/// How long one sink is drained in a pass while it's behind, and how long a pass runs.
const TURN: Duration = Duration::from_secs(5);
const PASS: Duration = Duration::from_secs(20);
/// Passes rolld runs side by side on each node: one slow endpoint holds up only its own.
pub const SINK_WORKERS: usize = 4;
/// How long a deleted or paused sink has to take the rows up to the one that says so.
const STOP_MS: i64 = 10 * 60_000;
/// How long a sink fails before health says so (`sink_failing`).
const FAILING_MS: i64 = 30 * 60_000;
/// How old an audit row is before a sink gets it (longer than any write transaction).
const SETTLE_MS: i64 = 30_000;
/// Sinks per project.
const SINKS_MAX: i64 = 10;

/// Posts signed JSON to a public URL (rolld: `PublicOnly`, no redirects, a bounded read).
pub trait Deliver: Send + Sync {
    /// Whether `url` may be a sink (https, public).
    fn check(&self, url: &str) -> Result<()>;
    /// POST `body` to `url`, signed with `secret`, `X-Roll-Sink: <id>`.
    fn post(&self, url: &str, id: &str, secret: &Value, body: &Json) -> Result<()>;
    /// [`Deliver::request`], trusting only `ca` (PEM certificates) for this one call when given: a
    /// Kubernetes cluster's own CA (kubernetes.rs), never anyone else's calls.
    fn request_trusting(&self, ca: Option<&str>, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, limit: usize) -> Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        match ca {
            None => self.request(method, url, headers, body, limit),
            Some(_) => Err(crate::Error::Link("trusting a cluster's own CA isn't on this server".into())),
        }
    }
    /// A batch in a SIEM's own format ([`FORMATS`]) with its `token` (Splunk's HEC token,
    /// Datadog's API key, a bearer token); `roll` is [`Deliver::post`].
    fn post_format(&self, url: &str, id: &str, secret: &Value, format: &str, token: Option<&Value>, body: &Json) -> Result<()> {
        match format {
            "roll" => self.post(url, id, secret, body),
            f => {
                let _ = token;
                Err(Error::BadRequest(format!("{f} sinks aren't on this server")))
            }
        }
    }
    /// GET `url` (https, public, no redirects), at most `limit` bytes: an OIDC issuer's discovery
    /// document and keys (identities.rs).
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        let _ = (url, limit);
        Err(crate::Error::Link("fetching isn't on this server".into()))
    }
    /// POST `body` to `url`, signed with `secret`, `X-Roll-Rotator: <id>`, and the 2xx answer (at
    /// most `limit` bytes): a rotator's (rotators.rs). The answer may hold a value.
    fn call(&self, url: &str, id: &str, secret: &Value, body: &Json, limit: usize) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let _ = (url, id, secret, body, limit);
        Err(crate::Error::Link("calling out isn't on this server".into()))
    }
    /// One request to a vendor's API (saas.rs): `url` HTTPS to a public address, no redirects, a
    /// timeout, and the answer's status with at most `limit` bytes of it, whatever the status.
    /// Headers and the body may hold a credential and the answer a value: never logged, never in
    /// an error.
    fn request(&self, method: &str, url: &str, headers: &[(&str, &Value)], body: Option<(&str, &Value)>, limit: usize) -> Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        let _ = (method, url, headers, body, limit);
        Err(crate::Error::Link("calling out isn't on this server".into()))
    }
    /// Write `body` as object `key` in roll bucket `bucket` (scheduled backups).
    fn put_object(&self, bucket: &str, key: &str, body: &Json) -> Result<()> {
        let _ = (bucket, key, body);
        Err(crate::Error::Link("buckets aren't on this server".into()))
    }
    /// Object `key` of roll bucket `bucket`, as JSON; an object over `limit` bytes is an error.
    fn get_object(&self, bucket: &str, key: &str, limit: usize) -> Result<Json> {
        let _ = (bucket, key, limit);
        Err(crate::Error::Link("buckets aren't on this server".into()))
    }
    /// The keys under `prefix` in roll bucket `bucket`.
    fn list_objects(&self, bucket: &str, prefix: &str) -> Result<Vec<String>> {
        let _ = (bucket, prefix);
        Err(crate::Error::Link("buckets aren't on this server".into()))
    }
    fn delete_object(&self, bucket: &str, key: &str) -> Result<()> {
        let _ = (bucket, key);
        Err(crate::Error::Link("buckets aren't on this server".into()))
    }
    /// POST an AWS identity's login (aws_identity.rs) to `https://<host>/`, an STS endpoint
    /// [`crate::aws_identity::check`] passed, with `headers` and `body` as signed: the status and
    /// the answer (at most `limit` bytes), over the same guarded client, without redirects.
    fn sts(&self, host: &str, headers: &[(String, String)], body: &str, limit: usize) -> Result<(u16, Vec<u8>)> {
        let _ = (host, headers, body, limit);
        Err(crate::Error::Link("AWS logins aren't on this server".into()))
    }
}

/// How a batch is sent: `roll` (signed JSON), `splunk` (HTTP Event Collector events,
/// `Authorization: Splunk <token>`), `datadog` (Logs intake, `DD-API-KEY`), `bearer` (roll's JSON
/// with `Authorization: Bearer <token>`, for other collectors).
pub const FORMATS: &[&str] = &["roll", "splunk", "datadog", "bearer"];

#[derive(Debug, Serialize)]
pub struct Sink {
    pub id: String,
    pub url: String,
    /// One of [`FORMATS`]; the token it carries is never shown.
    pub format: String,
    /// `new`, `ok`, `error` (its last delivery failed: `error` says why, and it's sent again at
    /// `retry_at`), `paused`, or `closing` (deleted, taking its last rows).
    pub status: String,
    pub error: Option<String>,
    /// Failing since then, until a delivery works.
    pub failing_since: Option<i64>,
    /// When a failed delivery is sent again.
    pub retry_at: Option<i64>,
    /// The last audit row delivered.
    pub cursor: i64,
    pub delivered_at: Option<i64>,
    pub created_at: i64,
    pub created_by: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSink {
    pub url: String,
    /// Deliver the rows from now on (default) or every row the project still has.
    #[serde(default)]
    pub from_start: bool,
    /// One of [`FORMATS`] (default `roll`).
    #[serde(default)]
    pub format: Option<String>,
    /// The SIEM's credential (Splunk's HEC token, Datadog's API key, a bearer token): sealed,
    /// never shown again.
    #[serde(default)]
    pub token: Option<String>,
}

/// Never the sink's token.
impl std::fmt::Debug for NewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSink").field("url", &self.url).field("from_start", &self.from_start).field("format", &self.format).field("token", &crate::crypto::redacted(&self.token)).finish()
    }
}

pub(crate) fn sink_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:sink:{project}:{id}")
}

pub(crate) fn token_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:sink-token:{project}:{id}")
}

const COLUMNS: &str = "id, url, status, error, cursor, delivered_at, created_at, created_by, COALESCE(format, 'roll'), stop, failing_since, retry_at";

fn sink_row(r: &code_sql::Row<'_>) -> code_sql::Result<Sink> {
    let status = match r.get::<_, Option<String>>(9)?.as_deref() {
        Some(CLOSE) => "closing".to_string(),
        Some(_) => "paused".to_string(),
        None => r.get(2)?,
    };
    let retry_at = r.get::<_, i64>(11)?;
    Ok(Sink {
        id: r.get(0)?,
        url: r.get(1)?,
        status,
        error: r.get(3)?,
        cursor: r.get(4)?,
        delivered_at: r.get(5)?,
        created_at: r.get(6)?,
        created_by: r.get(7)?,
        format: r.get(8)?,
        failing_since: r.get(10)?,
        retry_at: (retry_at > 0).then_some(retry_at),
    })
}

/// A sink URL naming a roll bucket instead of an endpoint: `bucket:<name>`. Each batch becomes an
/// object `roll-secrets/audit/<sink>/<delivery>.json` there.
pub const BUCKET: &str = "bucket:";
/// A sink URL naming a topic of a roll stream: `stream:<stream id>/<topic>`. Each audit event
/// becomes one record there, keyed by its audit id.
pub const STREAM: &str = "stream:";

/// A sink URL naming an index of a roll search cluster: `search:<cluster id>/<index>`. Each audit
/// event becomes a document there, its id the audit id (a retried batch writes the same ones).
pub const SEARCH: &str = "search:";

/// The roll resource (kind, ref) a sink URL names, if it names one.
pub fn roll_target(url: &str) -> Option<(&'static str, &str)> {
    if let Some(b) = url.strip_prefix(BUCKET) {
        return Some(("bucket", b));
    }
    if let Some(s) = url.strip_prefix(SEARCH) {
        return Some(("search", s.split('/').next().unwrap_or_default()));
    }
    url.strip_prefix(STREAM).map(|s| ("stream", s.split('/').next().unwrap_or_default()))
}

/// An index name Elasticsearch takes, and not a hidden or system one: lowercase, not starting with
/// `-`, `_`, `+` or `.`, no `\/*?"<>| ,#:`.
fn index_ok(index: &str) -> bool {
    !index.is_empty()
        && index.len() <= 255
        && !index.starts_with(['-', '_', '+', '.'])
        && index.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c))
}

impl Secrets {
    fn deliver(&self) -> Result<&Arc<dyn Deliver>> {
        self.deliver.as_ref().ok_or_else(|| Error::BadRequest("audit streaming isn't on this server".into()))
    }

    pub fn sinks(&self, project: &str, caller: &Caller) -> Result<Vec<Sink>> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        self.db.read(|c| Ok(c.query(&format!("SELECT {COLUMNS} FROM audit_sinks WHERE project_id = ? ORDER BY created_at"), [project], sink_row)?))
    }

    /// A new sink; the second value is its signing secret, shown once.
    pub fn create_sink(&self, project: &str, n: NewSink, caller: &Caller) -> Result<(Sink, String)> {
        caller.need(Action::Admin, &Scope::project(project))?;
        // Whether it gets the rows that say a decoy was used: made by someone who sees decoys.
        let decoys = self.sees_decoys(project, caller);
        let format = n.format.clone().unwrap_or_else(|| "roll".into());
        if !FORMATS.contains(&format.as_str()) {
            return Err(Error::BadRequest(format!("format is one of {}", FORMATS.join(", "))));
        }
        let token = n.token.as_deref().map(str::trim).filter(|t| !t.is_empty());
        match (format.as_str(), token) {
            ("roll", Some(_)) => return Err(Error::BadRequest("a roll sink is signed: it takes no token".into())),
            ("roll", None) => {}
            (_, None) => return Err(Error::BadRequest(format!("a {format} sink needs its token"))),
            (_, Some(t)) if t.len() > 512 || t.chars().any(char::is_control) => return Err(Error::BadRequest("the token is one line of at most 512 characters".into())),
            _ if roll_target(&n.url).is_some() => return Err(Error::BadRequest(format!("a {format} sink is an HTTPS endpoint"))),
            _ => {}
        }
        // A roll bucket of the project's own canvas (an archive with the bucket's retention and
        // Object Lock), or an HTTPS endpoint.
        match roll_target(&n.url) {
            Some((kind, name)) => {
                if let Some(rest) = n.url.strip_prefix(STREAM) {
                    let topic = rest.split_once('/').map(|(_, t)| t).unwrap_or_default();
                    if topic.is_empty() || topic.len() > 249 || !topic.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
                        return Err(Error::BadRequest("a stream sink is stream:<stream id>/<topic>".into()));
                    }
                }
                if let Some(rest) = n.url.strip_prefix(SEARCH)
                    && !rest.split_once('/').is_some_and(|(_, index)| index_ok(index))
                {
                    return Err(Error::BadRequest("a search sink is search:<cluster id>/<index> (lowercase letters, digits, ., _ and -)".into()));
                }
                if !self.members(project)?.contains(&(kind.to_string(), name.to_string())) {
                    return Err(Error::BadRequest(self.not_linkable(project, kind, name)));
                }
                self.deliver()?;
            }
            None => self.deliver()?.check(&n.url)?,
        }
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let id = names::new_id("snk", 12);
        let secret = names::new_id("whsec", 32);
        let sealed = dek.seal(&sink_aad(project, &id), &Value::new(secret.clone()));
        let sealed_token = token.map(|t| dek.seal(&token_aad(project, &id), &Value::new(t.to_string())));
        let sink = self.db.write(|c| {
            // A closing one isn't counted: it goes within minutes.
            let n_sinks: i64 = c.query_row("SELECT COUNT(*) FROM audit_sinks WHERE project_id = ? AND (stop IS NULL OR stop <> 'close')", [project], |r| r.get(0))?;
            if n_sinks >= SINKS_MAX {
                return Err(Error::Conflict("conflict", format!("a project has at most {SINKS_MAX} audit sinks")));
            }
            let cursor: i64 = if n.from_start { 0 } else { c.query_row("SELECT COALESCE(MAX(id), 0) FROM audit WHERE project_id = ?", [project], |r| r.get(0))? };
            c.execute(
                "INSERT INTO audit_sinks (id, project_id, url, secret, cursor, status, error, delivered_at, running_until, retry_at, created_at, created_by, format, token, decoys)
                 VALUES (?, ?, ?, ?, ?, 'new', NULL, NULL, 0, 0, ?, ?, ?, ?, ?)",
                params![id, project, n.url.trim(), sealed, cursor, now, caller.made_by().to_string(), format, sealed_token, decoys as i64],
            )?;
            audit::record(c, self.keys()?, project, caller, "sink.create", None, None, &[], &format!("audit stream to {} ({format})", host(&n.url)), now)?;
            Ok(c.query_row(&format!("SELECT {COLUMNS} FROM audit_sinks WHERE id = ?"), [&id], sink_row)?)
        })?;
        Ok((sink, secret))
    }

    /// Stop a sink. It goes once it took every row up to its own `sink.delete` (its receiver sees
    /// that it was stopped, and what happened just before), or [`STOP_MS`] after the delete if it
    /// can't take them: a delete is the last thing a sink sees. It lists as `closing` until then;
    /// deleting it again drops it at once.
    pub fn delete_sink(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let (url, stop) = sink_state(c, project, id)?;
            if stop.as_deref() == Some(CLOSE) {
                c.execute("DELETE FROM audit_sinks WHERE id = ?", [id])?;
                return audit::record(c, self.keys()?, project, caller, "sink.delete", None, None, &[], &format!("dropped the audit stream to {} before it took its last rows", host(&url)), now);
            }
            audit::record(c, self.keys()?, project, caller, "sink.delete", None, None, &[], &format!("stopped the audit stream to {}", host(&url)), now)?;
            stop_after_head(c, project, id, CLOSE, now)
        })
    }

    /// Pause a sink, once it took its own `sink.pause` row (as a delete), or resume it where it
    /// stopped: nothing is skipped either way.
    pub fn pause_sink(&self, project: &str, id: &str, paused: bool, caller: &Caller) -> Result<Sink> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let (url, stop) = sink_state(c, project, id)?;
            match (stop.as_deref(), paused) {
                (Some(CLOSE), _) => return Err(Error::Conflict("conflict", format!("audit sink {id} is being deleted"))),
                (Some(_), true) | (None, false) => {}
                (None, true) => {
                    audit::record(c, self.keys()?, project, caller, "sink.pause", None, None, &[], &format!("paused the audit stream to {}", host(&url)), now)?;
                    stop_after_head(c, project, id, PAUSE, now)?;
                }
                (Some(_), false) => {
                    audit::record(c, self.keys()?, project, caller, "sink.resume", None, None, &[], &format!("resumed the audit stream to {}: it takes every row since it paused", host(&url)), now)?;
                    c.execute("UPDATE audit_sinks SET stop = NULL, stop_at = NULL, stop_by = NULL, retry_at = 0 WHERE id = ?", [id])?;
                }
            }
            Ok(c.query_row(&format!("SELECT {COLUMNS} FROM audit_sinks WHERE id = ?"), [id], sink_row)?)
        })
    }

    /// Send one test event (`sink.test`, `"test": true`, no audit row in it) to a sink, as its
    /// batches go, and say whether it took it. A sink that took it is tried again at once.
    pub fn test_sink(&self, project: &str, id: &str, caller: &Caller) -> Result<Tested> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let dek = self.project(project)?;
        let deliver = self.deliver()?.clone();
        type Row = (String, Vec<u8>, String, Option<Vec<u8>>, String);
        let row: Option<Row> = self.db.read(|c| {
            Ok::<_, Error>(c.query_row("SELECT url, secret, COALESCE(format, 'roll'), token, created_by FROM audit_sinks WHERE id = ? AND project_id = ?", [id, project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).optional()?)
        })?;
        let (url, sealed, format, sealed_token, by) = row.ok_or_else(|| Error::NotFound(format!("no audit sink {id}")))?;
        let now = self.db.now_ms()?;
        let event = json!({ "id": 0, "at": now, "actor": caller.did(), "action": "sink.test", "environment": null, "path": null, "keys": [], "summary": "a test event from roll secrets: nothing happened", "ip": null });
        let sent = self.may_send(project, &url, &by).and_then(|_| {
            let secret = dek.open(&sink_aad(project, id), &sealed)?;
            let token = sealed_token.as_ref().map(|t| dek.open(&token_aad(project, id), t)).transpose()?;
            deliver.post_format(&url, id, &secret, &format, token.as_ref(), &json!({ "sink": id, "project": project, "test": true, "events": [event] }))
        });
        let error = sent.err().map(|e| clip(&e.to_string()));
        let at = self.db.now_ms()?;
        self.db.write(|c| {
            if error.is_none() {
                c.execute("UPDATE audit_sinks SET retry_at = 0 WHERE id = ? AND retry_at > ?", params![id, at])?;
            }
            let outcome = if error.is_some() { ", which it didn't take" } else { "" };
            audit::record(c, self.keys()?, project, caller, "sink.test", None, None, &[], &format!("sent a test event to {}{outcome}", host(&url)), at)
        })?;
        Ok(Tested { ok: error.is_none(), error })
    }

    /// Sinks failing for over [`FAILING_MS`] (not paused or closing), as `(id, detail)`: health's
    /// `sink_failing`.
    pub(crate) fn failing_sinks(&self, project: &str, now: i64) -> Result<Vec<(String, String)>> {
        let rows: Vec<(String, String, Option<String>, i64)> = self.db.read(|c| {
            c.query(
                "SELECT id, url, error, failing_since FROM audit_sinks WHERE project_id = ? AND stop IS NULL AND failing_since IS NOT NULL AND failing_since <= ? ORDER BY id",
                params![project, now - FAILING_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        Ok(rows
            .into_iter()
            .map(|(id, url, error, since)| {
                let minutes = (now - since) / 60_000;
                let why = error.unwrap_or_default();
                (id, format!("the audit stream to {} has failed for {minutes} minutes and keeps its rows until it takes them: {why}", host(&url)))
            })
            .collect())
    }

    /// Whether a sink may send now: a roll resource it names is still on the project's canvas,
    /// and whoever set it up may still manage the project (a removed or demoted admin's URL gets
    /// nothing more). A deleted project's sinks keep delivering through its recovery window, and
    /// its closing digest, from the canvas it had, if their maker managed it when it was deleted
    /// (deleted.rs).
    fn may_send(&self, project: &str, url: &str, by: &str) -> Result<()> {
        let deleted = self.is_deleted(project)?;
        let canvas = || if deleted { self.deleted_canvas(project) } else { self.members(project) };
        if roll_target(url).is_some_and(|(kind, name)| !canvas().map(|m| m.contains(&(kind.to_string(), name.to_string()))).unwrap_or(false)) {
            return Err(Error::BadRequest(format!("{url} isn't on this project's canvas any more")));
        }
        let maker_ok = if deleted { self.managed_when_deleted(by, project)? } else { self.registration_reaches(by, &[(Action::Admin, Scope::whole(project))])? };
        if !maker_ok {
            return Err(Error::Forbidden(format!("{by} set this sink up and may no longer manage the project: an admin of it sets it up again")));
        }
        Ok(())
    }

    /// One pass of the sinks' own task (rolld runs [`SINK_WORKERS`] of them on each node, every
    /// few seconds): the due sinks, the longest waiting first, each claimed in a write and drained
    /// for up to [`TURN`] while it's behind, the pass for up to [`PASS`]. A failed delivery backs
    /// off ([`backoff`], or longer when the endpoint asked with `Retry-After`) and is sent again; the
    /// cursor only moves past what a sink took.
    pub fn sweep_sinks(&self) -> Result<crate::Swept> {
        let mut out = crate::Swept::default();
        let Some(deliver) = self.deliver.clone() else { return Ok(out) };
        let pass = Instant::now();
        let now = self.db.now_ms()?;
        // Closing sinks that took their last row, or ran out of time for it, go.
        self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM audit_sinks WHERE stop = 'close' AND running_until <= ? AND (cursor >= stop_at OR stop_by <= ?)", params![now, now])?))?;
        // Only rows older than SETTLE_MS: ids are given out when a row is written, so on Postgres a
        // row can commit after a higher one is already visible, and a cursor past it would skip it.
        // A stopping sink takes rows up to its stop at once: they were all in before it was written.
        let settled = now - SETTLE_MS;
        let due: Vec<Due> = self.db.read(|c| {
            c.query(
                "SELECT s.id, s.project_id, s.url, s.secret, s.cursor, COALESCE(s.format, 'roll'), s.token, COALESCE(s.decoys, 0), s.created_by FROM audit_sinks s WHERE s.running_until <= ? AND s.retry_at <= ?
                 AND ((s.stop IS NULL AND EXISTS (SELECT 1 FROM audit a WHERE a.project_id = s.project_id AND a.id > s.cursor AND a.at <= ?))
                   OR (s.stop IS NOT NULL AND s.cursor < s.stop_at AND s.stop_by > ?))
                 ORDER BY s.retry_at, COALESCE(s.delivered_at, 0), s.id LIMIT 100",
                params![now, now, settled, now],
                |r| Ok(Due { id: r.get(0)?, project: r.get(1)?, url: r.get(2)?, secret: r.get(3)?, cursor: r.get(4)?, format: r.get(5)?, token: r.get(6)?, decoys: r.get::<_, i64>(7)? == 1, by: r.get(8)? }),
            )
        })?;
        for d in due {
            if pass.elapsed() >= PASS {
                break;
            }
            if self.drain_sink(&*deliver, &d, pass)? {
                out.failed += 1;
            }
        }
        Ok(out)
    }

    /// Claim sink `d` and send its batches ([`Self::send_batches`]). Whether a delivery failed.
    fn drain_sink(&self, deliver: &dyn Deliver, d: &Due, pass: Instant) -> Result<bool> {
        let now = self.db.now_ms()?;
        let mut hold = now + HOLD_MS;
        if self.db.write(|c| c.execute("UPDATE audit_sinks SET running_until = ? WHERE id = ? AND running_until <= ? AND cursor = ?", params![hold, d.id, now, d.cursor]))? != 1 {
            return Ok(false);
        }
        let sent = self.send_batches(deliver, d, &mut hold, pass);
        let at = self.db.now_ms()?;
        match sent {
            Ok(()) => {
                self.db.write(|c| c.execute("UPDATE audit_sinks SET running_until = 0 WHERE id = ? AND running_until = ?", params![d.id, hold]))?;
                Ok(false)
            }
            Err(e) => {
                let why = clip(&e.to_string());
                tracing::warn!(sink = %d.id, "an audit delivery failed: {why}");
                // An endpoint that asked to be left alone a while (429 or 503 with `Retry-After`)
                // isn't tried before then, up to the longest backoff.
                let asked = if let Error::Throttled(_, ms) = &e { *ms } else { 0 };
                self.db.write(|c| {
                    let failures: i64 = c.query_row("SELECT COALESCE(failures, 0) FROM audit_sinks WHERE id = ?", [&d.id], |r| r.get(0)).optional()?.unwrap_or(0) + 1;
                    c.execute(
                        "UPDATE audit_sinks SET status = 'error', error = ?, running_until = 0, retry_at = ?, failures = ?, failing_since = COALESCE(failing_since, ?) WHERE id = ? AND running_until = ?",
                        params![why, at + backoff(failures).max(asked.min(BACKOFF_MAX_MS)), failures, at, d.id, hold],
                    )?;
                    Ok::<_, Error>(())
                })?;
                Ok(true)
            }
        }
    }

    /// Sink `d`'s batches in order while it's behind, for up to [`TURN`] (and the pass's
    /// [`PASS`]), each acknowledged by moving its cursor and renewing the claim (`hold`). Never
    /// past a stop that was set meanwhile; a closing sink that took its last row goes.
    fn send_batches(&self, deliver: &dyn Deliver, d: &Due, hold: &mut i64, pass: Instant) -> Result<()> {
        let turn = Instant::now();
        let mut cursor = d.cursor;
        // Opened once a turn, at the first batch: the signing secret and the SIEM's token.
        let mut opened: Option<(Value, Option<Value>)> = None;
        loop {
            let state: Option<(Option<String>, Option<i64>)> = self.db.read(|c| Ok::<_, Error>(c.query_row("SELECT stop, stop_at FROM audit_sinks WHERE id = ?", [&d.id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?))?;
            let Some((stop, stop_at)) = state else { return Ok(()) };
            let upto = if stop.is_some() { stop_at.unwrap_or(cursor) } else { i64::MAX };
            let settled = self.db.now_ms()? - SETTLE_MS;
            let mut rows = self.db.read(|c| c.query(&format!("SELECT {} FROM audit WHERE project_id = ? AND id > ? AND id <= ? ORDER BY id LIMIT ?", crate::audit::COLUMNS), params![d.project, cursor, upto, BATCH], crate::audit::row))?;
            let full = rows.len() as i64 == BATCH;
            // Up to the first row that hasn't settled (by id, so nothing before it is skipped).
            if stop.is_none()
                && let Some(at) = rows.iter().position(|r| r.at > settled)
            {
                rows.truncate(at);
            }
            let more = full && rows.len() as i64 == BATCH;
            let Some(last) = rows.last().map(|r| r.id) else { return Ok(()) };
            // Which keys are decoys only reaches a sink a session or the operator made, as the
            // listing only shows it to them (`Secrets::sees_decoys`); the cursor still moves past.
            rows.retain(|r| d.decoys || !crate::decoys::DECOY_ACTIONS.contains(&r.action.as_str()));
            let sending = !rows.is_empty();
            if sending {
                if opened.is_none() {
                    self.may_send(&d.project, &d.url, &d.by)?;
                    let dek = self.stored_key(&d.project)?;
                    let secret = dek.open(&sink_aad(&d.project, &d.id), &d.secret)?;
                    let token = d.token.as_ref().map(|t| dek.open(&token_aad(&d.project, &d.id), t)).transpose()?;
                    opened = Some((secret, token));
                }
                let (secret, token) = opened.as_ref().expect("opened above");
                deliver.post_format(&d.url, &d.id, secret, &d.format, token.as_ref(), &json!({ "sink": d.id, "project": d.project, "events": rows }))?;
            }
            let at = self.db.now_ms()?;
            let next = at + HOLD_MS;
            let kept = self.db.write(|c| {
                let moved = if sending {
                    c.execute(
                        "UPDATE audit_sinks SET cursor = ?, status = 'ok', error = NULL, delivered_at = ?, running_until = ?, retry_at = 0, failures = 0, failing_since = NULL WHERE id = ? AND running_until = ?",
                        params![last, at, next, d.id, *hold],
                    )?
                } else {
                    c.execute("UPDATE audit_sinks SET cursor = ?, running_until = ? WHERE id = ? AND running_until = ?", params![last, next, d.id, *hold])?
                };
                if moved == 1 && stop.as_deref() == Some(CLOSE) && last >= upto {
                    c.execute("DELETE FROM audit_sinks WHERE id = ?", [&d.id])?;
                    return Ok(false);
                }
                Ok::<_, Error>(moved == 1)
            })?;
            if !kept {
                return Ok(());
            }
            *hold = next;
            cursor = last;
            if !more || turn.elapsed() >= TURN || pass.elapsed() >= PASS {
                return Ok(());
            }
        }
    }
}

/// A sink a pass delivers to.
struct Due {
    id: String,
    project: String,
    url: String,
    secret: Vec<u8>,
    cursor: i64,
    format: String,
    token: Option<Vec<u8>>,
    decoys: bool,
    by: String,
}

/// What a test event did (`POST …/audit/sinks/{id}/test`): whether the sink took it, else why
/// (its host and status, never its URL or token).
#[derive(Debug, Serialize)]
pub struct Tested {
    pub ok: bool,
    pub error: Option<String>,
}

/// A stopping sink's `stop`: deleted (it goes after its last row) or paused (it holds there).
const CLOSE: &str = "close";
const PAUSE: &str = "pause";

/// A sink's URL and `stop`, or 404.
fn sink_state(c: &code_sql::Conn<'_>, project: &str, id: &str) -> Result<(String, Option<String>)> {
    c.query_row("SELECT url, stop FROM audit_sinks WHERE id = ? AND project_id = ?", [id, project], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| Error::NotFound(format!("no audit sink {id}")))
}

/// Stop sink `id` after the project's newest row, the one that says so (written just before in
/// the same transaction, under the project's audit lock): it takes the rows up to it, for at most
/// [`STOP_MS`], and is tried at once.
fn stop_after_head(c: &code_sql::Conn<'_>, project: &str, id: &str, stop: &str, now: i64) -> Result<()> {
    let head: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM audit WHERE project_id = ?", [project], |r| r.get(0))?;
    c.execute("UPDATE audit_sinks SET stop = ?, stop_at = ?, stop_by = ?, retry_at = 0 WHERE id = ?", params![stop, head, now + STOP_MS, id])?;
    Ok(())
}

/// The longest a sink waits between tries: an hour.
const BACKOFF_MAX_MS: i64 = 3_600_000;

/// How long a sink waits after its `failures`th failure in a row: 1, 2, 4… minutes, at most an hour.
fn backoff(failures: i64) -> i64 {
    (60_000_i64 << (failures - 1).clamp(0, 6)).min(BACKOFF_MAX_MS)
}

/// A `Retry-After` header's wait (delay-seconds, or an HTTP date as of `now_ms`), in milliseconds,
/// at most the longest backoff: a peer never sets a longer wait. `None` for anything else, or a
/// value longer than any real one.
pub fn retry_after(value: &str, now_ms: i64) -> Option<i64> {
    let v = value.trim();
    if v.is_empty() || v.len() > 64 {
        return None;
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        // Too many digits for a u64 is past the cap anyway.
        let secs = v.parse::<u64>().unwrap_or(u64::MAX);
        return Some(i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX).min(BACKOFF_MAX_MS));
    }
    let at = httpdate::parse_http_date(v).ok()?;
    let ms = at.duration_since(std::time::UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_millis()).ok()).unwrap_or(i64::MAX);
    Some(ms.saturating_sub(now_ms).clamp(0, BACKOFF_MAX_MS))
}

/// An error as a sink's `error` keeps it.
fn clip(e: &str) -> String {
    e.chars().take(300).collect()
}

/// A URL's host, for audit summaries (never its path or query: they may hold a token).
pub(crate) fn host(url: &str) -> String {
    url.split("://").nth(1).and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or_default().rsplit('@').next().unwrap_or_default().to_string()
}

/// Rows as CSV: one header line, every field quoted. `as_operator` is `true` where an admin
/// account's session did it (the actor is its person).
pub(crate) fn csv(rows: &[AuditEntry]) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let mut out = String::from("id,at,actor,action,environment,path,keys,summary,ip,approval,approved_by,as_operator\n");
    for r in rows {
        let (approval, by) = r.approval.as_ref().map_or((String::new(), String::new()), |a| (a.id.clone(), a.by.join(", ")));
        let fields = [r.id.to_string(), r.at.to_string(), q(&r.actor), q(&r.action), q(r.environment.as_deref().unwrap_or("")), q(r.path.as_deref().unwrap_or("")), q(&r.keys.join(" ")), q(&r.summary), q(r.ip.as_deref().unwrap_or("")), q(&approval), q(&by), q(if r.as_operator { "true" } else { "" })];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}
