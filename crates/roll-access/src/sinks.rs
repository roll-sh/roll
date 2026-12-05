//! Audit sinks (docs/permissions.md, "Audit"): the audit log streamed to a SIEM. A sink is a public
//! HTTPS URL that receives new audit rows in order, in batches of up to 200, signed as every roll
//! webhook is (roll code's: `X-Roll-Signature-256: sha256=` hex HMAC of `"{timestamp}.{body}"`,
//! `X-Roll-Timestamp`, `X-Roll-Delivery`, which stays the same when a batch is sent again), plus
//! `X-Roll-Sink`. Each sink keeps a cursor: with the chain on (`ROLL_SECRET_KEY`), the last row's
//! `seq`, which follows commit order with no gaps (it's taken under the chain's claim), so a row
//! written late (after a database failover, or by a node whose clock lags) is still sent; without
//! it, the last row's time and id, and only rows [`SETTLE_MS`] old go. The sweeper claims a sink in
//! a write before delivering, on the database's clock, so no two nodes send one batch whatever
//! their clocks say, and a failed batch is held and sent again 5 minutes later (or when the
//! receiver's `Retry-After` says, on a 429 or 503), whatever the receiver answered: only an admin
//! skips one (`skip_sink`, audited), never roll on its own. Rows hold no secrets (their arguments
//! are redacted when they're written).
//!
//! Each row carries its place in the audit chain (`seq`, `hash`), and the hourly digests are rows
//! too (`source: "audit"`, with `digest`: crate::audit_chain), so a sink holds roll's signatures
//! outside the database.
//!
//! A sink of kind `otlp` is an OTLP/HTTP logs endpoint instead (`…/v1/logs`): each batch is one
//! `ExportLogsServiceRequest` in OTLP's JSON encoding, a log record a row, its attributes the row's
//! fields as the webhook sends them less `args` (never arguments or answers). It has no signing
//! secret: the collector's own headers (its key), sealed with the sink, authenticate the batch. A
//! 2xx whose `partialSuccess` rejected records is never sent again (OTLP's rule): the cursor moves
//! on, and the sink keeps that last partial (when, and how many were rejected) until a later batch
//! is taken whole. A failed one shows the collector's own message (its `google.rpc.Status`), short
//! and as plain text.
//!
//! roll-access has no HTTP client and no key: rolld's [`SinkTransport`] checks URLs, posts through
//! roll-net's `PublicOnly` client and seals each sink's secret and headers with `ROLL_SECRET_KEY`.

use crate::audit_chain::{CHAIN_COLUMNS, ChainRow, chain_row};
use crate::store::AUDIT_COLUMNS;
use crate::{Access, Error, Result, new_id, new_secret};
use code_sql::params;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS audit_sinks (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    secret TEXT NOT NULL,
    cursor_at INTEGER NOT NULL,
    cursor_id TEXT NOT NULL,
    status TEXT NOT NULL,
    error TEXT,
    delivered_at INTEGER,
    running_until INTEGER NOT NULL,
    retry_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL
) WITHOUT ROWID;
";

/// Rows per delivery.
const BATCH: i64 = 200;
/// How long a claim holds, and how long a failed delivery waits.
const HOLD_MS: i64 = 2 * 60_000;
const RETRY_MS: i64 = 5 * 60_000;
/// How old an audit row is before a sink gets it, when the log isn't chained (its cursor is then a
/// time and id): rows are written just after their request, so a cursor past a newer row must not
/// skip an older one still being written. A chained log's cursor is `seq`, which needs none.
pub const SETTLE_MS: i64 = 30_000;
const SINKS_MAX: i64 = 10;
/// A collector's headers: how many, and their bytes all told (names and values).
const HEADERS_MAX: usize = 8;
const HEADER_BYTES_MAX: usize = 8 << 10;

/// The columns that came after the table: added where it's older.
pub(crate) fn migrate(db: &code_sql::Db) -> code_sql::Result<()> {
    db.add_column("audit_sinks", "kind", "TEXT NOT NULL DEFAULT 'webhook'")?;
    // An `otlp` sink's headers, sealed (bound to the sink), and their names in the clear.
    db.add_column("audit_sinks", "headers", "TEXT")?;
    db.add_column("audit_sinks", "header_names", "TEXT")?;
    // The last batch a collector took only in part: when, and how many records it rejected.
    db.add_column("audit_sinks", "last_partial_at", "INTEGER")?;
    db.add_column("audit_sinks", "last_partial_rejected", "INTEGER")?;
    // The end of the batch a failure holds (what an admin's skip moves past).
    db.add_column("audit_sinks", "held_at", "INTEGER")?;
    db.add_column("audit_sinks", "held_id", "TEXT")?;
    // With the chain on: the last `seq` sent, and the end of a held batch. NULL until a sink is on
    // the chain (made before it, or while it was off): its first sweep with the chain on moves it.
    db.add_column("audit_sinks", "cursor_seq", "INTEGER")?;
    db.add_column("audit_sinks", "held_seq", "INTEGER")?;
    Ok(())
}

/// What rolld gives roll-access to deliver with.
pub trait SinkTransport: Send + Sync {
    /// Whether `url` may be a sink (https, a public host).
    fn check(&self, url: &str) -> std::result::Result<(), String>;
    /// A sink's signing secret, sealed (bound to the sink's id) and opened.
    fn seal(&self, id: &str, secret: &str) -> std::result::Result<String, String>;
    fn open(&self, id: &str, sealed: &str) -> std::result::Result<String, String>;
    /// POST `body` with `headers` (no redirects): the answer, read to at most 64 KiB; `Err` unless
    /// 2xx.
    fn post(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> BoxFuture<'static, std::result::Result<Vec<u8>, String>>;
    /// POST as [`SinkTransport::post`], answering whatever the status: it, the `Retry-After`
    /// header as sent, and the body read to at most 64 KiB. `Err` only when nothing answered. By
    /// default through `post` (a non-2xx is its `Err`).
    fn post_answered(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> BoxFuture<'static, std::result::Result<Answered, String>> {
        let sent = self.post(url, headers, body);
        Box::pin(async move { sent.await.map(|body| Answered { status: 200, retry_after: None, body }) })
    }
    /// POST and read the answer (its status and at most 4 KiB): an MCP Events callback echoing its
    /// challenge. `Err` is a category only: `timeout`, `tls_error` or `connection_refused`.
    fn post_answer(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> BoxFuture<'static, std::result::Result<(u16, Vec<u8>), String>> {
        let _ = (url, headers, body);
        Box::pin(async { Err("connection_refused".to_string()) })
    }
    /// GET through the same guard (an MCP Events callback origin's receiver document): its status
    /// and at most 16 KiB. `Err` is a category, as for `post_answer`.
    fn get(&self, url: String) -> BoxFuture<'static, std::result::Result<(u16, Vec<u8>), String>> {
        let _ = url;
        Box::pin(async { Err("connection_refused".to_string()) })
    }
}

/// A receiver's answer ([`SinkTransport::post_answered`]).
pub struct Answered {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}

/// The longest a receiver's `Retry-After` holds a sink back.
const RETRY_AFTER_MAX_MS: i64 = 6 * 3_600_000;

/// How long `Retry-After` (seconds, or an HTTP date) says to wait from `now`, within
/// [`RETRY_AFTER_MAX_MS`]; `None` when it says neither.
fn retry_after_ms(value: &str, now: i64) -> Option<i64> {
    let v = value.trim();
    let ms = match v.parse::<i64>() {
        Ok(s) => s.checked_mul(1000)?,
        Err(_) => chrono::DateTime::parse_from_rfc2822(v).ok()?.timestamp_millis() - now,
    };
    Some(ms.clamp(0, RETRY_AFTER_MAX_MS))
}

/// A collector's words on a failed batch: OTLP/HTTP's `google.rpc.Status` (`message`), or a short
/// plain-text body; never markup. At most 200 characters, no control characters.
fn collector_message(body: &[u8]) -> Option<String> {
    let text = match serde_json::from_slice::<Value>(body) {
        Ok(v) => v["message"].as_str()?.to_string(),
        Err(_) => std::str::from_utf8(body).ok().filter(|t| !t.trim_start().starts_with('<'))?.to_string(),
    };
    let m: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(200).collect();
    (!m.is_empty()).then_some(m)
}

/// What became of a batch: taken (whole, or with how many records a collector rejected and why),
/// or held, with how long the receiver asked roll to wait.
enum Outcome {
    Taken(Option<(i64, String)>),
    Held(String, Option<i64>),
}

/// What a sink is sent: roll's signed webhook batches, or OTLP/HTTP logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SinkKind {
    #[default]
    Webhook,
    Otlp,
}

impl SinkKind {
    fn as_str(self) -> &'static str {
        match self {
            SinkKind::Webhook => "webhook",
            SinkKind::Otlp => "otlp",
        }
    }

    fn parse(s: &str) -> SinkKind {
        if s == "otlp" { SinkKind::Otlp } else { SinkKind::Webhook }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Sink {
    pub id: String,
    pub kind: SinkKind,
    pub url: String,
    /// The names of an `otlp` sink's collector headers (their values are never returned).
    pub headers: Vec<String>,
    /// `new`, `ok`, `partial` (the last batch was taken only in part) or `error` (a batch is
    /// held).
    pub status: String,
    pub error: Option<String>,
    /// The last batch a collector took only in part, kept until a later batch is taken whole:
    /// when, and how many records it rejected.
    pub last_partial_at: Option<i64>,
    pub last_partial_rejected: Option<i64>,
    /// The time of the last row delivered.
    pub cursor_at: i64,
    pub delivered_at: Option<i64>,
    pub created_at: i64,
    pub created_by: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSink {
    pub url: String,
    /// Every row the log still has (default: from now on).
    #[serde(default)]
    pub from_start: bool,
    #[serde(default)]
    pub kind: SinkKind,
    /// An `otlp` sink's collector headers (`Authorization`, an API key's): sealed, never returned.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for NewSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewSink").field("url", &self.url).field("from_start", &self.from_start).field("kind", &self.kind).field("headers", &self.headers.keys().collect::<Vec<_>>()).finish()
    }
}

const COLUMNS: &str = "id, url, status, error, cursor_at, delivered_at, created_at, created_by, kind, header_names, last_partial_at, last_partial_rejected";

fn sink_row(r: &code_sql::Row<'_>) -> code_sql::Result<Sink> {
    let names: Option<String> = r.get(9)?;
    Ok(Sink {
        id: r.get(0)?,
        kind: SinkKind::parse(&r.get::<_, String>(8)?),
        url: r.get(1)?,
        headers: names.and_then(|n| serde_json::from_str(&n).ok()).unwrap_or_default(),
        status: r.get(2)?,
        error: r.get(3)?,
        last_partial_at: r.get(10)?,
        last_partial_rejected: r.get(11)?,
        cursor_at: r.get(4)?,
        delivered_at: r.get(5)?,
        created_at: r.get(6)?,
        created_by: r.get(7)?,
    })
}

/// A collector's headers, checked: names an HTTP token (lowercased), values visible ASCII, none
/// roll sets itself, within [`HEADERS_MAX`] and [`HEADER_BYTES_MAX`]. Errors name a header, never
/// a value.
fn collector_headers(given: &BTreeMap<String, String>) -> Result<Vec<(String, String)>> {
    if given.len() > HEADERS_MAX {
        return Err(Error::BadRequest(format!("at most {HEADERS_MAX} headers")));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut bytes = 0;
    for (name, value) in given {
        let name = name.trim().to_ascii_lowercase();
        let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        if name.is_empty() || name.len() > 64 || !name.bytes().all(token) {
            return Err(Error::BadRequest("a header's name is an HTTP token of at most 64 characters".into()));
        }
        if matches!(name.as_str(), "host" | "content-type" | "content-length" | "content-encoding" | "transfer-encoding" | "connection" | "keep-alive" | "te" | "trailer" | "upgrade" | "expect" | "proxy-authorization") {
            return Err(Error::BadRequest(format!("roll sets {name} itself")));
        }
        let value = value.trim();
        if value.is_empty() || !value.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b)) {
            return Err(Error::BadRequest(format!("header {name}'s value is empty or isn't plain text")));
        }
        if out.iter().any(|(n, _)| *n == name) {
            return Err(Error::BadRequest(format!("header {name} is given twice")));
        }
        bytes += name.len() + value.len();
        out.push((name, value.to_string()));
    }
    if bytes > HEADER_BYTES_MAX {
        return Err(Error::BadRequest(format!("the headers are over {} KiB", HEADER_BYTES_MAX >> 10)));
    }
    Ok(out)
}

/// What a sink's headers are sealed to, apart from its secret: one can't be opened as the other.
fn headers_binding(id: &str) -> String {
    format!("{id}/headers")
}

/// A row's field as an OTLP `AnyValue` (JSON encoding: 64-bit integers are strings); objects and
/// lists go as their JSON text. `None` for a null.
fn otlp_value(v: &Value) -> Option<Value> {
    Some(match v {
        Value::Null => return None,
        Value::Bool(b) => json!({ "boolValue": b }),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({ "intValue": n.to_string() }),
        Value::Number(n) => json!({ "doubleValue": n.as_f64() }),
        Value::String(s) => json!({ "stringValue": s }),
        other => json!({ "stringValue": other.to_string() }),
    })
}

/// A row as an OTLP log record: at the row's time, a short summary as its body, and the fields
/// the webhook sends (its chain `seq` and `hash`, a digest's `digest`) as attributes, less `args`.
fn otlp_record(r: &ChainRow) -> Value {
    let e = &r.event;
    let mut fields = r.to_json();
    let attributes: Vec<Value> = match fields.as_object_mut() {
        Some(o) => {
            o.remove("args");
            o.iter().filter_map(|(k, v)| Some(json!({ "key": k, "value": otlp_value(v)? }))).collect()
        }
        None => Vec::new(),
    };
    let body = if r.digest.is_some() {
        // The seq it signs through (its `args`, roll's own): the digest's JWS says it too.
        let through = e.args.as_ref().and_then(|a| a["through"].as_i64());
        through.map_or_else(|| "audit digest".to_string(), |n| format!("audit digest through seq {n}"))
    } else {
        let what = e.tool.as_ref().map_or_else(|| format!("{} {}", e.method, e.route), |t| format!("tool {t}"));
        format!("{} {what} ({})", e.decision, e.status)
    };
    let warn = e.decision == "deny" || e.status >= 500;
    json!({
        "timeUnixNano": (i128::from(e.at) * 1_000_000).to_string(),
        "severityNumber": if warn { 13 } else { 9 },
        "severityText": if warn { "WARN" } else { "INFO" },
        "body": { "stringValue": body },
        "attributes": attributes,
    })
}

/// A batch as an OTLP/HTTP `ExportLogsServiceRequest` (JSON): resource `service.name=roll`, scope
/// `roll.access`.
fn otlp_logs(rows: &[ChainRow]) -> Value {
    json!({
        "resourceLogs": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "roll" } }] },
            "scopeLogs": [{ "scope": { "name": "roll.access" }, "logRecords": rows.iter().map(otlp_record).collect::<Vec<_>>() }],
        }]
    })
}

/// How many records a collector's answer says it rejected (`partialSuccess.rejectedLogRecords`,
/// a number or its string); 0 for an empty or other answer.
fn otlp_rejected(answer: &[u8]) -> (i64, Option<String>) {
    let Ok(v) = serde_json::from_slice::<Value>(answer) else { return (0, None) };
    let p = &v["partialSuccess"];
    let n = p["rejectedLogRecords"].as_i64().or_else(|| p["rejectedLogRecords"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
    // The collector's own words, as text and short: they go on the sink's status and the alert.
    let why = p["errorMessage"].as_str().map(|m| m.chars().filter(|c| !c.is_control()).take(200).collect::<String>()).filter(|m| !m.is_empty());
    (n, why)
}

/// `sha256=` and the hex HMAC-SHA256 of `"{timestamp}.{body}"`.
pub fn signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
    use hmac::Mac;
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// A URL's host, for logs (never its path or query: they may hold a token of the receiver's).
fn host(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::Internal(e.to_string()))?
}

impl Access {
    fn transport(&self) -> Result<Arc<dyn SinkTransport>> {
        self.sinks.get().cloned().ok_or_else(|| Error::BadRequest("audit streaming isn't on this server (it needs ROLL_SECRET_KEY)".into()))
    }

    pub fn list_sinks(&self) -> Result<Vec<Sink>> {
        Ok(self.store.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM audit_sinks ORDER BY created_at"), (), sink_row))?)
    }

    /// A new sink; the second value is a webhook's signing secret, shown once (an `otlp` sink has
    /// none).
    pub fn create_sink(&self, n: NewSink, created_by: &str) -> Result<(Sink, Option<String>)> {
        let t = self.transport()?;
        let url = n.url.trim().to_string();
        if url.len() > 2048 {
            return Err(Error::BadRequest("the URL is too long".into()));
        }
        t.check(&url).map_err(Error::BadRequest)?;
        let headers = collector_headers(&n.headers)?;
        if n.kind == SinkKind::Webhook && !headers.is_empty() {
            return Err(Error::BadRequest("headers are for an otlp sink (a webhook's batches are signed)".into()));
        }
        let id = new_id("snk");
        let (secret, sealed) = match n.kind {
            SinkKind::Webhook => {
                let secret = new_secret("whsec_");
                let sealed = t.seal(&id, &secret).map_err(Error::Internal)?;
                (Some(secret), sealed)
            }
            SinkKind::Otlp => (None, String::new()),
        };
        let (sealed_headers, names) = if headers.is_empty() {
            (None, None)
        } else {
            let names = json!(headers.iter().map(|(n, _)| n).collect::<Vec<_>>()).to_string();
            let plain = serde_json::to_string(&headers).map_err(|e| Error::Internal(e.to_string()))?;
            (Some(t.seal(&headers_binding(&id), &plain).map_err(Error::Internal)?), Some(names))
        };
        let kind = n.kind.as_str();
        let now = self.store.db.now_ms()?;
        let cursor_at = if n.from_start { 0 } else { now };
        let chained = self.store.chained();
        let sink = self.store.db.write(|c| {
            let count: i64 = c.query_row("SELECT COUNT(*) FROM audit_sinks", (), |r| r.get(0))?;
            if count >= SINKS_MAX {
                return Err(Error::Conflict(format!("at most {SINKS_MAX} audit sinks")));
            }
            // On the chain: from its start, or from its head as committed now.
            let cursor_seq: Option<i64> = match (chained, n.from_start) {
                (false, _) => None,
                (true, true) => Some(0),
                (true, false) => Some(c.query_row("SELECT COALESCE(MAX(seq), 0) FROM audit_head WHERE id = ?", [crate::audit_chain::CHAIN], |r| r.get(0))?),
            };
            c.execute(
                "INSERT INTO audit_sinks (id, url, secret, cursor_at, cursor_id, status, error, delivered_at, running_until, retry_at, created_at, created_by, kind, headers, header_names, cursor_seq) \
                 VALUES (?, ?, ?, ?, '', 'new', NULL, NULL, 0, 0, ?, ?, ?, ?, ?, ?)",
                params![id, url, sealed, cursor_at, now, created_by, kind, sealed_headers, names, cursor_seq],
            )?;
            Ok(c.query_row(&format!("SELECT {COLUMNS} FROM audit_sinks WHERE id = ?"), [&id], sink_row)?)
        })?;
        Ok((sink, secret))
    }

    /// Send a failed sink's batch at the next sweep rather than after its wait.
    pub fn retry_sink(&self, id: &str) -> Result<()> {
        let n = self.store.db.write(|c| Ok::<_, Error>(c.execute("UPDATE audit_sinks SET retry_at = 0 WHERE id = ?", [id])?))?;
        if n == 0 { Err(Error::NotFound(format!("no audit sink {id}"))) } else { Ok(()) }
    }

    /// An admin's call: move a failed sink past the batch it holds, which the receiver never gets
    /// (rolld's gate audits who). Never roll's own. How many rows were skipped.
    pub fn skip_sink(&self, id: &str) -> Result<i64> {
        let now = self.store.db.now_ms()?;
        self.store.db.write(|c| {
            use code_sql::OptionalExtension as _;
            type Held = (String, i64, Option<i64>, Option<String>, i64, String, Option<i64>, Option<i64>);
            let row: Option<Held> = c
                .query_row("SELECT status, running_until, held_at, held_id, cursor_at, cursor_id, cursor_seq, held_seq FROM audit_sinks WHERE id = ?", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
                })
                .optional()?;
            let Some((status, running_until, held_at, held_id, at, last, cursor_seq, held_seq)) = row else { return Err(Error::NotFound(format!("no audit sink {id}"))) };
            let (Some(held_at), Some(held_id), "error") = (held_at, held_id, status.as_str()) else {
                return Err(Error::Conflict("this sink holds no failed batch".into()));
            };
            if running_until > now {
                return Err(Error::Conflict("this sink is sending its batch now: wait for the answer".into()));
            }
            // On the chain: past the held batch's last `seq`.
            if let (Some(from), Some(to)) = (cursor_seq, held_seq) {
                let skipped: i64 = c.query_row("SELECT COUNT(*) FROM audit WHERE seq > ? AND seq <= ?", params![from, to], |r| r.get(0))?;
                c.execute(
                    "UPDATE audit_sinks SET cursor_seq = ?, cursor_at = ?, cursor_id = ?, status = 'ok', error = NULL, held_at = NULL, held_id = NULL, held_seq = NULL, retry_at = 0 WHERE id = ? AND cursor_seq = ?",
                    params![to, held_at, held_id, id, from],
                )?;
                return Ok(skipped);
            }
            let skipped: i64 = c.query_row(
                "SELECT COUNT(*) FROM audit WHERE (at > ? OR (at = ? AND id > ?)) AND (at < ? OR (at = ? AND id <= ?))",
                params![at, at, last, held_at, held_at, held_id],
                |r| r.get(0),
            )?;
            c.execute(
                "UPDATE audit_sinks SET cursor_at = ?, cursor_id = ?, status = 'ok', error = NULL, held_at = NULL, held_id = NULL, retry_at = 0 WHERE id = ? AND cursor_at = ? AND cursor_id = ?",
                params![held_at, held_id, id, at, last],
            )?;
            Ok(skipped)
        })
    }

    pub fn delete_sink(&self, id: &str) -> Result<()> {
        let n = self.store.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM audit_sinks WHERE id = ?", [id])?))?;
        if n == 0 { Err(Error::NotFound(format!("no audit sink {id}"))) } else { Ok(()) }
    }

    /// A sweep (rolld runs one every 10 seconds): each sink's next batches, until none has a full
    /// one waiting (at most 25 rounds, 5,000 rows a sink). `(delivered, failed)` batches.
    pub async fn sweep_sinks(self: &Arc<Self>) -> Result<(usize, usize)> {
        let (mut ok, mut failed) = (0, 0);
        for _ in 0..25 {
            let (o, f, more) = self.sweep_round().await?;
            (ok, failed) = (ok + o, failed + f);
            if !more {
                break;
            }
        }
        Ok((ok, failed))
    }

    /// Each due sink's next batch; whether one sent a full batch (more may be waiting). Claims and
    /// waits are on the database's clock: one clock for every node, whatever theirs say.
    async fn sweep_round(self: &Arc<Self>) -> Result<(usize, usize, bool)> {
        let Some(t) = self.sinks.get().cloned() else { return Ok((0, 0, false)) };
        let me = self.clone();
        type Due = (String, String, String, i64, String, String, Option<String>, Option<i64>);
        let (now, due): (i64, Vec<Due>) = blocking(move || {
            let now = me.store.db.now_ms()?;
            let due = me.store.db.read(|c| {
                c.query(
                    "SELECT id, url, secret, cursor_at, cursor_id, kind, headers, cursor_seq FROM audit_sinks WHERE running_until <= ? AND retry_at <= ? ORDER BY created_at LIMIT 100",
                    params![now, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
            })?;
            Ok((now, due))
        })
        .await?;
        let chained = self.store.chained();
        let (mut ok, mut failed, mut more) = (0, 0, false);
        for (id, url, sealed, at, last, kind, sealed_headers, cursor_seq) in due {
            let hold = now + HOLD_MS;
            // Its batch, and a claim on it: a node that claimed it first (or moved its cursor) wins.
            let (me, id2, last2) = (self.clone(), id.clone(), last.clone());
            let next: Next = blocking(move || me.next_batch(&id2, chained, cursor_seq, (at, &last2), now, hold)).await?;
            let rows = match next {
                Next::Rows(rows) => rows,
                Next::OntoChain => {
                    more = true;
                    continue;
                }
                Next::Nothing => continue,
            };
            // On the chain, where the batch ends: the cursor after it.
            let end_seq = if cursor_seq.is_some() && chained { rows.last().and_then(|r| r.seq) } else { None };
            let full = rows.len() as i64 == BATCH;
            let (end_at, end_id) = rows.last().map(|r| (r.event.at, r.event.id.clone())).unwrap_or((at, last));
            let otlp = SinkKind::parse(&kind) == SinkKind::Otlp;
            let sent: std::result::Result<Answered, String> = async {
                if otlp {
                    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
                    if let Some(sealed) = &sealed_headers {
                        let plain = t.open(&headers_binding(&id), sealed)?;
                        headers.extend(serde_json::from_str::<Vec<(String, String)>>(&plain).map_err(|_| "the sink's headers don't open".to_string())?);
                    }
                    let body = serde_json::to_vec(&otlp_logs(&rows)).map_err(|e| e.to_string())?;
                    return t.post_answered(url.clone(), headers, body).await;
                }
                let secret = t.open(&id, &sealed)?;
                let events: Vec<Value> = rows.iter().map(ChainRow::to_json).collect();
                let body = serde_json::to_vec(&json!({ "sink": id, "source": "access", "events": events })).map_err(|e| e.to_string())?;
                let ts = now / 1000;
                // The same batch, sent again, is the same delivery: receivers drop what they have.
                let delivery = format!("{id}:{end_at}:{end_id}");
                let headers = vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("x-roll-sink".to_string(), id.clone()),
                    ("x-roll-delivery".to_string(), delivery),
                    ("x-roll-timestamp".to_string(), ts.to_string()),
                    ("x-roll-signature-256".to_string(), signature(&secret, ts, &body)),
                ];
                t.post_answered(url.clone(), headers, body).await
            }
            .await;
            let outcome = match sent {
                Err(why) => Outcome::Held(why, None),
                // A collector may take a batch only in part. OTLP says never to send it again (it
                // would duplicate what was taken and never take the rest): the cursor moves on,
                // and the sink says what was rejected, as an alert does.
                Ok(a) if (200..300).contains(&a.status) => Outcome::Taken(if otlp {
                    match otlp_rejected(&a.body) {
                        (0, _) => None,
                        (n, why) => Some((n, format!("{} rejected {n} of {} log records{}", host(&url), rows.len(), why.map(|w| format!(": {w}")).unwrap_or_default()))),
                    }
                } else {
                    None
                }),
                // Anything else holds the batch, a 4xx too: only an admin skips it. A 429 or 503
                // waits as long as the receiver asked; a collector says why in its own words.
                Ok(a) => {
                    let status = axum::http::StatusCode::from_u16(a.status).map_or_else(|_| a.status.to_string(), |s| s.to_string());
                    let words = otlp.then(|| collector_message(&a.body)).flatten().map(|m| format!(": {m}")).unwrap_or_default();
                    let wait = matches!(a.status, 429 | 503).then(|| a.retry_after.as_deref().and_then(|r| retry_after_ms(r, now))).flatten();
                    Outcome::Held(format!("{} answered {status}{words}", host(&url)), wait)
                }
            };
            let (me, id2) = (self.clone(), id.clone());
            let row = match &outcome {
                Outcome::Taken(partial) => Ok(partial.as_ref().map(|(n, why)| (*n, why.chars().take(300).collect::<String>()))),
                Outcome::Held(why, wait) => Err((why.chars().take(300).collect::<String>(), wait.unwrap_or(RETRY_MS))),
            };
            let end = (end_at, end_id.clone(), end_seq);
            blocking(move || {
                let done = me.store.db.now_ms()?;
                me.store.db.write(|c| {
                    match &row {
                        // Taken whole: past it, and a last partial is over. A cursor off the chain
                        // has no `seq` (it moves onto the chain again when the chain is on).
                        Ok(None) => c.execute(
                            "UPDATE audit_sinks SET cursor_at = ?, cursor_id = ?, cursor_seq = ?, status = 'ok', error = NULL, delivered_at = ?, running_until = 0, retry_at = 0, \
                             last_partial_at = NULL, last_partial_rejected = NULL, held_at = NULL, held_id = NULL, held_seq = NULL WHERE id = ? AND running_until = ?",
                            params![end.0, end.1, end.2, done, id2, hold],
                        )?,
                        // Taken in part: past it too, and kept until a batch is taken whole.
                        Ok(Some((n, why))) => c.execute(
                            "UPDATE audit_sinks SET cursor_at = ?, cursor_id = ?, cursor_seq = ?, status = 'partial', error = ?, delivered_at = ?, running_until = 0, retry_at = 0, \
                             last_partial_at = ?, last_partial_rejected = ?, held_at = NULL, held_id = NULL, held_seq = NULL WHERE id = ? AND running_until = ?",
                            params![end.0, end.1, end.2, why, done, done, n, id2, hold],
                        )?,
                        Err((why, wait)) => c.execute(
                            "UPDATE audit_sinks SET status = 'error', error = ?, running_until = 0, retry_at = ?, held_at = ?, held_id = ?, held_seq = ? WHERE id = ? AND running_until = ?",
                            params![why, done + wait, end.0, end.1, end.2, id2, hold],
                        )?,
                    };
                    Ok::<_, Error>(())
                })
            })
            .await?;
            match outcome {
                Outcome::Taken(partial) => {
                    ok += 1;
                    more |= full;
                    // On the operator's feed at most once an hour per sink: a collector that keeps
                    // rejecting records doesn't flood it.
                    let key = format!("sink_partial:{id}");
                    if let Some((_, why)) = partial
                        && !self.store.alerted_within(&key, now, 3_600_000).unwrap_or(true)
                        && self.store.claim_alert(&key, now, 3_600_000).unwrap_or(false)
                    {
                        tracing::warn!(sink = %id, host = %host(&url), "a collector took an audit batch only in part: {why}");
                        self.alert_for("sink_partial", json!({ "sink": id, "why": why }), None);
                    }
                }
                Outcome::Held(why, _) => {
                    failed += 1;
                    tracing::warn!(sink = %id, host = %host(&url), "an audit delivery failed: {why}");
                }
            }
        }
        Ok((ok, failed, more))
    }

    /// A sink's next batch, claimed until `hold` (on the database's clock). On the chain
    /// (`cursor_seq`): the rows after it in `seq` order, which is commit order with no gaps, so
    /// nothing written late is passed. Off it: the rows after its time and id that are
    /// [`SETTLE_MS`] old. A sink made before the chain was on sends the unchained rows it hasn't
    /// yet, then moves onto the chain ([`Next::OntoChain`]).
    fn next_batch(&self, id: &str, chained: bool, cursor_seq: Option<i64>, (at, last): (i64, &str), now: i64, hold: i64) -> Result<Next> {
        let db = &self.store.db;
        let rows = match (chained, cursor_seq) {
            (true, Some(seq)) => db.read(|c| c.query(&format!("SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS} FROM audit WHERE seq > ? ORDER BY seq LIMIT ?"), params![seq, BATCH], chain_row))?,
            _ => {
                let unchained = if chained { " AND seq IS NULL" } else { "" };
                db.read(|c| {
                    c.query(
                        &format!("SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS} FROM audit WHERE (at > ? OR (at = ? AND id > ?)) AND at <= ?{unchained} ORDER BY at, id LIMIT ?"),
                        params![at, at, last, now - SETTLE_MS, BATCH],
                        chain_row,
                    )
                })?
            }
        };
        if rows.is_empty() {
            if !chained || cursor_seq.is_some() {
                return Ok(Next::Nothing);
            }
            // Onto the chain, once every unchained row past the old cursor went (one still
            // settling waits): just before its first chained row past the old cursor (rows sent
            // already that sorted after a late one may go again, never one lost), else at its head.
            let moved = db.write(|c| {
                Ok::<_, Error>(c.execute(
                    "UPDATE audit_sinks SET cursor_seq = COALESCE((SELECT MIN(seq) - 1 FROM audit WHERE seq IS NOT NULL AND (at > ? OR (at = ? AND id > ?))), \
                     (SELECT MAX(seq) FROM audit_head WHERE id = ?), 0) WHERE id = ? AND cursor_seq IS NULL AND cursor_at = ? AND cursor_id = ? \
                     AND NOT EXISTS (SELECT 1 FROM audit WHERE seq IS NULL AND (at > ? OR (at = ? AND id > ?)))",
                    params![at, at, last, crate::audit_chain::CHAIN, id, at, last, at, at, last],
                )?)
            })?;
            return Ok(if moved == 1 { Next::OntoChain } else { Next::Nothing });
        }
        let claimed = db.write(|c| {
            Ok::<_, Error>(match cursor_seq.filter(|_| chained) {
                Some(seq) => c.execute("UPDATE audit_sinks SET running_until = ? WHERE id = ? AND running_until <= ? AND cursor_seq = ?", params![hold, id, now, seq])?,
                None => c.execute(
                    "UPDATE audit_sinks SET running_until = ? WHERE id = ? AND running_until <= ? AND cursor_at = ? AND cursor_id = ?",
                    params![hold, id, now, at, last],
                )?,
            })
        })?;
        Ok(if claimed == 1 { Next::Rows(rows) } else { Next::Nothing })
    }
}

/// What a sink sends next ([`Access::next_batch`]).
enum Next {
    Rows(Vec<ChainRow>),
    /// Its cursor just moved onto the chain: its rows come next round.
    OntoChain,
    Nothing,
}
