//! A cluster's metrics, slow log and audit log pushed over OTLP/HTTP to collectors its owner
//! names (`/v1/search/clusters/{id}/export`; docs/search/guides/metrics-prometheus-datadog.md,
//! "Push over OTLP"). OTLP's JSON encoding, or per target its protobuf one (`encoding`:
//! `OTEL_EXPORTER_OTLP_PROTOCOL`'s `http/json` and `http/protobuf`), to `<url>/v1/metrics` and
//! `<url>/v1/logs` as `OTEL_EXPORTER_OTLP_ENDPOINT` would name them, or to a URL used as is
//! (`OTEL_EXPORTER_OTLP_{METRICS,LOGS}_ENDPOINT`'s way: `exact`), which then takes one signal's
//! streams.
//!
//! - **Targets.** A cluster has at most [`TARGETS_MAX`], each under a name (`?target=`, default
//!   [`DEFAULT_TARGET`], which an export set before targets became), with its own URL, headers,
//!   encoding, streams, maker, test and pause, and its own read position and state in each stream: one
//!   collector failing holds only its own batches. A URL used as is suits an intake whose
//!   paths aren't OTLP's own, or a collector per signal. Each target builds its own batches
//!   from its own cursors (so four targets in step encode a batch, and read an audit object, four
//!   times a pass; a per-pass cache of bodies by stream, cursor and size, and of audit objects by
//!   key, would share them: not needed at four).
//! - **The encoding** is the target's: JSON unless it asks for protobuf (an intake that takes
//!   only that, as Datadog's logs intake). Every batch is built once, as OTLP's JSON, and a
//!   protobuf target's is written from it (`roll_otlp::proto`), so both carry the same records;
//!   a log batch's size is bounded on its JSON ([`RECORDS`], [`BODY_MAX`]), which its protobuf
//!   is smaller than, and a metrics batch's by its minutes. The collector's answer is read in
//!   the encoding the batch went in (`partialSuccess`, its words).
//! - **The collector** is a URL the cluster's admin chooses: https, a public address (checked
//!   when set, by name too when sent: the client resolves through `roll_net::PublicOnly` and
//!   follows no redirects), its own headers (a key) sealed with the catalog's key and never
//!   answered; an answer shows the URL's origin and path, never its query. URL and header rules,
//!   the bounded POST and what a collector's answer means are `roll_otlp`'s, as roll-access's
//!   audit sinks have them.
//! - **Three streams**, each with a read position per target in the catalog
//!   (`search_export_target_streams`), so a restart or a takeover picks up where the last batch taken ended. Delivery is at least once:
//!   a node that stops between a send and recording it leaves the batch claimed, and it goes again
//!   once the claim lapses ([`CLAIM_MS`]).
//!   - `metrics`: each finished minute of the request metrics' minute ring (the catalog's, as
//!     `GET …/metrics` reads it) once it's [`METRICS_SETTLE_S`] old, as OTLP delta sums
//!     (`roll.search.requests` by kind and outcome) and histograms
//!     (`roll.search.request.duration`, seconds, by kind). The position is the last minute sent.
//!   - `slowlog`: the catalog's slow log rows after the last one sent, by row id (the order they
//!     were written in), as log records with Elasticsearch's fields as attributes. The catalog
//!     keeps a cluster's newest [`search_es::slowlog::MAX_ENTRIES`]: an export that falls further
//!     behind than that skips what was dropped (as does one more than a day behind on metrics,
//!     past the minute ring's 24 hours).
//!   - `audit`: the cluster's audit objects in object storage (search-server's `audit`), each
//!     after the one before by its keys' time range, and within one by line, as log records.
//!     The position is a watermark (every object whose newest entry is older was sent), the
//!     objects past it already sent, and how far into the current one. An object written more
//!     than [`AUDIT_SETTLE_MS`] after its newest entry (object storage refusing writes that
//!     long) is past the watermark and isn't sent, nor are objects the audit log's retention
//!     dropped first (7 days, 32 MiB a cluster). A cluster that isn't loaded here is listed at
//!     most every [`AUDIT_IDLE_LIST_MS`] (a sleeping one writes few objects).
//!
//!   A new export, or a stream turned on, starts from now: a stream turned off and on again
//!   skips what came in between.
//! - **Delivery runs on the cluster's owner only** (the holder of its lease; on a single node,
//!   that node), after each metering pass, in a worker of its own that the pass never awaits; a
//!   request never sends (a test is queued for it: [`Control::test_export`]). A batch is claimed
//!   in a catalog write on the database's clock (its position as read, and a hold) and recorded
//!   only while the claim is still its own, so two nodes never send one batch. Delivery reads
//!   the catalog and object storage only: a sleeping cluster is never woken to export.
//! - **A collector that keeps failing** holds its batch and backs off, threefold from
//!   `SearchConfig::alert_retry` up to six hours, or as its `Retry-After` asks on a 429 or 503;
//!   the stream shows when it last delivered and its last error (the collector's own words,
//!   short, with the headers' values taken out of the whole text first), and so does a batch
//!   that can't be built (an audit object that won't read). A batch the collector took only in
//!   part (`partialSuccess`) is never sent again (OTLP's rule): the stream shows how many records
//!   it rejected (a collector's count is taken as at most the batch's records, and the stream's
//!   total stops at the top of its range rather than pass it). A batch a collector calls too large (413) is halved and sent again at once,
//!   down to one record, and the size grows back as batches are taken. A batch the collector
//!   will never take (a 400, a 413 of one record) is the cluster admin's to skip
//!   ([`Control::skip_export`]), as an audit sink's is the operator's: the skip moves exactly past
//!   the batch that was refused (where it ended is kept when it's refused), and an audit object
//!   that won't read goes whole, unread. roll never skips one on its own.
//! - **One target gets at most [`TARGET_BUDGET`]** of a pass (and one send over): a collector
//!   that's slow to answer only delays its own target's streams to the next pass, and the stream
//!   that goes first turns each minute, so one stream's backlog can't take every pass. The
//!   worker runs [`CLUSTERS_AT_ONCE`] clusters at a time, each cluster's targets side by side, so
//!   a cluster takes one place whatever its targets, and slow collectors on a few clusters can't
//!   hold up every other cluster's.
//! - **Whoever set it** must still administer the cluster when it sends (setting it takes admin;
//!   asked on every pass through [`Control::set_export_makers`]' hook, roll-access's answer now):
//!   a person demoted or removed, or a revoked token, pauses it (the export says so; each stream
//!   keeps what it holds) until they have it back. The operator's never pauses.

use crate::control::{Control, ControlError, Result};
use crate::store::SearchCluster;
use code_sql::{OptionalExtension, params};
use roll_otlp::{Encoding, Headers, Outcome, Signal};
use search_server::metrics::{KINDS, Stats};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// How long a claimed batch is the claimer's: well past a send's 10 s timeout.
const CLAIM_MS: i64 = 120_000;
/// Batches one stream sends in one pass at most (more wait for the next pass).
const ROUNDS: usize = 10;
/// Minutes in one metrics batch.
const METRIC_MINUTES: usize = 60;
/// Log records in one batch, and the bytes of their JSON at most (one record goes alone).
const RECORDS: usize = 500;
const BODY_MAX: usize = 2 << 20;
/// How old a minute's end is before it's sent: the owner hands its minutes to the catalog on
/// each metering pass, so a minute is complete a pass after it ends.
pub const METRICS_SETTLE_S: i64 = 120;
/// How far behind now the audit stream's watermark stays (see the module docs).
pub const AUDIT_SETTLE_MS: i64 = 10 * 60_000;
/// The least time between test sends.
const TEST_EVERY_MS: i64 = 30_000;
/// Why a stream is paused: whoever set the export may no longer administer the cluster.
const MAKER_LOST: &str = "paused: whoever set the export may no longer administer the cluster";
/// What a test says when that couldn't be looked up.
const MAKER_UNREAD: &str = "roll couldn't look up whether whoever set the export may still administer the cluster: send the test again";
/// The most of a pass one target takes (a send times out after 10 s, so a pass runs at most this
/// and one send over).
pub const TARGET_BUDGET: Duration = Duration::from_secs(45);
/// Targets one cluster may have.
pub const TARGETS_MAX: usize = 4;
/// Clusters whose exports run at once in one node's pass (each with all its targets).
pub const CLUSTERS_AT_ONCE: usize = 8;
/// The target a call naming none acts on, and the one an export set before targets became.
pub const DEFAULT_TARGET: &str = "default";
/// How often a cluster that isn't loaded here has its audit objects listed.
pub const AUDIT_IDLE_LIST_MS: i64 = 10 * 60_000;

/// The export's streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Metrics,
    Slowlog,
    Audit,
}

impl Stream {
    pub const ALL: [Stream; 3] = [Stream::Metrics, Stream::Slowlog, Stream::Audit];

    pub fn name(self) -> &'static str {
        match self {
            Stream::Metrics => "metrics",
            Stream::Slowlog => "slowlog",
            Stream::Audit => "audit",
        }
    }

    fn parse(s: &str) -> Option<Stream> {
        Stream::ALL.into_iter().find(|t| t.name() == s)
    }

    fn signal(self) -> Signal {
        if self == Stream::Metrics { Signal::Metrics } else { Signal::Logs }
    }
}

/// The export's HTTP client and worker flag.
pub struct Exports {
    http: reqwest::Client,
    allow_private: bool,
    /// Held while this node's worker runs.
    running: tokio::sync::Mutex<()>,
    /// Something was asked since the worker last looked (a test): it looks again before it stops.
    kick: std::sync::atomic::AtomicBool,
    /// Whether an export's maker may still administer its cluster (rolld's, roll-access's answer
    /// now).
    makers: std::sync::OnceLock<crate::alerts::AlertMakers>,
    /// When each sleeping cluster's audit objects were last listed here (unix ms), by id.
    listed: parking_lot::Mutex<std::collections::HashMap<String, i64>>,
}

impl Exports {
    pub fn new(allow_private: bool) -> Exports {
        let mut b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).no_proxy().user_agent("roll-search-export");
        if !allow_private {
            b = b.dns_resolver(roll_net::PublicOnly);
        }
        Exports { http: b.build().expect("the exports' HTTP client"), allow_private, running: tokio::sync::Mutex::new(()), kick: std::sync::atomic::AtomicBool::new(false), makers: std::sync::OnceLock::new(), listed: Default::default() }
    }
}

/// A target's name as a caller gives it (`?target=`): 1 to 32 of `a-z`, `0-9` and `-`, not
/// starting with `-`; [`DEFAULT_TARGET`] when none is given.
pub fn target_name(given: Option<&str>) -> Result<String> {
    let name = given.unwrap_or(DEFAULT_TARGET);
    let ok = (1..=32).contains(&name.len()) && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !ok {
        return Err(invalid("[target] is 1 to 32 of a-z, 0-9 and -, not starting with -"));
    }
    Ok(name.to_string())
}

/// An export as the API sets it (no `Debug`: its headers hold a key).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewExport {
    /// The collector's base URL (`…/v1/metrics` and `…/v1/logs` are added), or with `exact`, the
    /// one signal's URL, used as is.
    pub url: String,
    /// `url` is one signal's endpoint, used as is (an intake whose paths aren't OTLP's own): the
    /// streams are then `metrics` alone, or `slowlog` and/or `audit`. Absent on a change: the
    /// target's stays (a new one's is `false`).
    pub exact: Option<bool>,
    /// The collector's headers (`Authorization`, `DD-API-KEY`…): sealed, never answered. Absent
    /// on a change to the same collector (scheme, host and port): the ones it has stay, a new
    /// path included (a gateway that tells tenants apart by path needs them given again); a
    /// change to another collector must give them (`{}` for none), so a key is never sent to
    /// another host.
    pub headers: Option<BTreeMap<String, String>>,
    /// Which streams. Absent on a change: the target's stay (a new one's are all three).
    pub streams: Option<Vec<String>>,
    /// How batches are written: `json` (OTLP/HTTP JSON) or `protobuf` (OTLP/HTTP protobuf, for an
    /// intake that takes only that). Absent on a change: the target's stays (a new one's is
    /// `json`).
    pub encoding: Option<String>,
}

/// What the catalog keeps of an export's target.
struct Row {
    cluster_id: String,
    name: String,
    url: String,
    /// `url` is used as is (one signal's endpoint).
    exact: bool,
    headers: Option<String>,
    header_names: Vec<String>,
    streams: Vec<Stream>,
    made_by: String,
    created_at: i64,
    updated_at: i64,
    test_asked: Option<i64>,
    test: Option<Value>,
    /// Why it's paused (its maker may no longer administer the cluster); each stream keeps its
    /// own state meanwhile.
    paused: Option<String>,
    /// How its batches are written (the column is NULL for a target set before encodings: JSON).
    encoding: Encoding,
}

const COLS: &str = "cluster_id, name, url, exact, headers, header_names, streams, made_by, created_at, updated_at, test_asked, test, paused, encoding";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    let names: String = r.get(5)?;
    let streams: String = r.get(6)?;
    let test: Option<String> = r.get(11)?;
    let encoding: Option<String> = r.get(13)?;
    Ok(Row {
        cluster_id: r.get(0)?,
        name: r.get(1)?,
        url: r.get(2)?,
        exact: r.get::<_, i64>(3)? != 0,
        headers: r.get(4)?,
        header_names: serde_json::from_str(&names).unwrap_or_default(),
        streams: serde_json::from_str::<Vec<String>>(&streams).unwrap_or_default().iter().filter_map(|s| Stream::parse(s)).collect(),
        made_by: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        test_asked: r.get(10)?,
        test: test.and_then(|t| serde_json::from_str(&t).ok()),
        paused: r.get(12)?,
        encoding: encoding.as_deref().and_then(Encoding::parse).unwrap_or_default(),
    })
}

impl Row {
    /// Where a batch of `signal` goes: the URL as is, or the base with OTLP's path added.
    fn endpoint(&self, signal: Signal) -> String {
        if self.exact { self.url.clone() } else { roll_otlp::endpoint(&self.url, signal) }
    }

    /// The signal a test goes as: logs when a log stream is on, else metrics (so a target whose
    /// URL is a metrics intake's is tested there).
    fn test_signal(&self) -> Signal {
        if self.streams.iter().any(|s| s.signal() == Signal::Logs) { Signal::Logs } else { Signal::Metrics }
    }

    /// The target as the API answers it, with `streams`' state: never a header's value or the
    /// URL's query.
    fn to_value(&self, streams: &[StreamRow]) -> Value {
        let mut by = serde_json::Map::new();
        let mut status = "ok";
        for s in self.streams.iter().filter_map(|t| streams.iter().find(|r| r.stream == *t)) {
            by.insert(s.stream.name().into(), s.to_value());
            if s.state == "error" {
                status = "failing";
            }
        }
        if self.paused.is_some() {
            status = "paused";
        }
        json!({
            "name": self.name,
            "status": status,
            "paused": self.paused,
            "url": shown(&self.url),
            "exact": self.exact,
            "encoding": self.encoding.name(),
            "headers": self.header_names,
            "streams": by,
            "made_by": self.made_by,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "test": self.test.clone().or_else(|| self.test_asked.map(|at| json!({ "asked_at": at, "state": "queued" }))),
        })
    }
}

/// One stream's position and state.
#[derive(Clone)]
struct StreamRow {
    target: String,
    stream: Stream,
    cursor: String,
    state: String,
    error: Option<String>,
    error_at: Option<i64>,
    delivered_at: Option<i64>,
    failures: i64,
    retry_at: i64,
    records: i64,
    bytes: i64,
    rejected: i64,
    /// Where the batch the collector refused ends, and its records: what an admin's skip moves
    /// past, exactly (`None` when no refused batch is held).
    held_cursor: Option<String>,
    held_records: Option<i64>,
    /// Records a batch holds at most, after a collector refused a bigger one as too large (413);
    /// `None`: the full size.
    batch_limit: Option<i64>,
}

const STREAM_COLS: &str = "target, stream, cursor, state, error, error_at, delivered_at, failures, retry_at, records, bytes, rejected, held_cursor, held_records, batch_limit";

fn stream_row(r: &code_sql::Row<'_>) -> code_sql::Result<Option<StreamRow>> {
    let name: String = r.get(1)?;
    let Some(stream) = Stream::parse(&name) else { return Ok(None) };
    Ok(Some(StreamRow {
        target: r.get(0)?,
        stream,
        cursor: r.get(2)?,
        state: r.get(3)?,
        error: r.get(4)?,
        error_at: r.get(5)?,
        delivered_at: r.get(6)?,
        failures: r.get(7)?,
        retry_at: r.get(8)?,
        records: r.get(9)?,
        bytes: r.get(10)?,
        rejected: r.get(11)?,
        held_cursor: r.get(12)?,
        held_records: r.get(13)?,
        batch_limit: r.get(14)?,
    }))
}

impl StreamRow {
    fn to_value(&self) -> Value {
        json!({
            "state": self.state,
            "last_success_at": self.delivered_at,
            "last_error": self.error,
            "last_error_at": self.error_at,
            "failures": self.failures,
            "retry_at": (self.retry_at > 0 && self.state == "error").then_some(self.retry_at),
            "records": self.records,
            "bytes": self.bytes,
            "rejected": self.rejected,
        })
    }
}

/// What a change reads of the target it changes: its URL, sealed headers, `exact`, streams and
/// encoding.
type Kept = (String, Option<String>, i64, String, Option<String>);

/// What a URL shows in an answer: its origin and path, never its query (it may hold a key).
fn shown(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!("{}{}", u.origin().ascii_serialization(), u.path().trim_end_matches('/')),
        Err(_) => "…".into(),
    }
}

/// What a target's headers are sealed for: its cluster and name (the default target's as an
/// export's were before targets, so those set then still open).
pub(crate) fn sealed_kind(cluster_id: &str, target: &str) -> String {
    if target == DEFAULT_TARGET { format!("search export headers {cluster_id}") } else { format!("search export headers {cluster_id} {target}") }
}

fn invalid(m: impl Into<String>) -> ControlError {
    ControlError::Invalid(m.into())
}

/// The audit stream's position (see the module docs).
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct AuditCursor {
    /// Unix ms: every object whose newest entry is older was sent.
    watermark: i64,
    /// Objects past the watermark already sent: key and newest entry.
    sent: Vec<(String, i64)>,
    /// The object being sent and its lines sent so far.
    current: Option<(String, usize)>,
}

/// A batch to send, and where its stream stands once it's taken.
struct Batch<B = Vec<u8>> {
    /// As built: OTLP's JSON; as sent: its bytes in the target's encoding.
    body: B,
    records: usize,
    cursor: String,
    /// More may be waiting (the batch was full).
    full: bool,
    /// What it spans in its source (minutes, rows or lines): what a smaller batch is a share of.
    span: usize,
}

impl Batch<Value> {
    /// The batch as `encoding` sends it.
    fn written(self, encoding: Encoding, signal: Signal) -> anyhow::Result<Batch> {
        let body = encoding.encode(signal, &self.body).map_err(anyhow::Error::msg)?;
        Ok(Batch { body, records: self.records, cursor: self.cursor, full: self.full, span: self.span })
    }
}

impl Control {
    async fn export_rows(&self, cluster_id: &str) -> Result<Vec<Row>> {
        let id = cluster_id.to_string();
        Ok(self.store.db().read(move |x| x.query(&format!("SELECT {COLS} FROM search_export_targets WHERE cluster_id = ?1 ORDER BY created_at, name"), params![id], row))?)
    }

    /// Every target of cluster `c`, and the one named `target` as `export` (`null` without it).
    async fn export_value(&self, c: &SearchCluster, target: &str) -> Result<Value> {
        let rows = self.export_rows(&c.id).await?;
        let id = c.id.clone();
        let streams: Vec<StreamRow> = self.store.db().read(move |x| x.query(&format!("SELECT {STREAM_COLS} FROM search_export_target_streams WHERE cluster_id = ?1"), params![id], stream_row))?.into_iter().flatten().collect();
        let values: Vec<(String, Value)> = rows
            .iter()
            .map(|e| {
                let own: Vec<StreamRow> = streams.iter().filter(|s| s.target == e.name).cloned().collect();
                (e.name.clone(), e.to_value(&own))
            })
            .collect();
        let export = values.iter().find(|(n, _)| n == target).map(|(_, v)| v.clone());
        // How many push besides the one named: what a client from before targets, which reads
        // `export` alone, can still show.
        let other_targets = values.len() - usize::from(export.is_some());
        Ok(json!({ "export": export, "other_targets": other_targets, "targets": values.into_iter().map(|(_, v)| v).collect::<Vec<_>>(), "max_targets": TARGETS_MAX }))
    }

    /// Cluster `id`'s export targets, with each stream's state, and `target`'s as `export`.
    pub async fn export(&self, id: &str, target: &str) -> Result<Value> {
        let c = self.get(id).await?;
        self.export_value(&c, target).await
    }

    /// Sets target `target` of cluster `id`'s export (a change keeps each stream's position, and
    /// its headers when none are given); made by `made_by`. 409 for a new one past
    /// [`TARGETS_MAX`].
    pub async fn set_export(&self, id: &str, target: &str, made_by: &str, n: NewExport) -> Result<Value> {
        let c = self.get(id).await?;
        let url = n.url.trim().to_string();
        let u = roll_otlp::check_url(&url, self.exports.allow_private, "[url]").map_err(invalid)?;
        if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
            return Err(invalid("[url] has no credentials or fragment: a collector's key goes in [headers]"));
        }
        let given: Option<Vec<Stream>> = match &n.streams {
            None => None,
            Some(list) => {
                let mut out = Vec::new();
                for s in list {
                    let t = Stream::parse(s).ok_or_else(|| invalid(format!("[streams] are metrics, slowlog and audit, not {}", s.chars().take(32).collect::<String>())))?;
                    if !out.contains(&t) {
                        out.push(t);
                    }
                }
                if out.is_empty() {
                    return Err(invalid("[streams] names at least one of metrics, slowlog and audit"));
                }
                Some(out)
            }
        };
        let headers = n.headers.as_ref().map(|h| Headers::check(h).map_err(invalid)).transpose()?;
        let sealed = headers.as_ref().map(|h| (if h.is_empty() { None } else { Some(self.store.seal_secret(&sealed_kind(&c.id, target), &h.sealed_text())) }, json!(h.names()).to_string()));
        let given_exact = n.exact;
        let given_encoding = n.encoding.as_deref().map(|e| Encoding::parse(e).ok_or_else(|| invalid("[encoding] is json or protobuf"))).transpose()?;
        let now = self.store.db().now_ms()?;
        let now_s = now / 1000;
        let (cid, name, made_by, cluster) = (c.id.clone(), target.to_string(), made_by.to_string(), c.name.clone());
        let start_minute = now_s - now_s.rem_euclid(60) - 60;
        self.store.db().write(move |x| {
            let kept: Option<Kept> = x
                .query_row("SELECT url, headers, exact, streams, encoding FROM search_export_targets WHERE cluster_id = ?1 AND name = ?2", params![cid, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .optional()?;
            let had = kept.is_some();
            let encoding = given_encoding.or_else(|| kept.as_ref().and_then(|k| k.4.as_deref()).and_then(Encoding::parse)).unwrap_or_default().name();
            // What a change leaves out stays as the target has it; a new target sends all three
            // streams to a base URL.
            let exact = given_exact.unwrap_or_else(|| kept.as_ref().is_some_and(|k| k.2 != 0));
            let streams: Vec<Stream> = match (&given, &kept) {
                (Some(g), _) => g.clone(),
                (None, Some(k)) => serde_json::from_str::<Vec<String>>(&k.3).unwrap_or_default().iter().filter_map(|s| Stream::parse(s)).collect(),
                (None, None) => Stream::ALL.to_vec(),
            };
            if exact && streams.contains(&Stream::Metrics) && streams.iter().any(|s| s.signal() == Signal::Logs) {
                return Err(invalid("[exact]: a URL used as is takes one signal's streams: [streams] metrics alone, or slowlog and/or audit (another target takes the other signal)"));
            }
            let names: Vec<&str> = streams.iter().map(|s| s.name()).collect();
            let streams_text = json!(names).to_string();
            if !had {
                let others: i64 = x.query_row("SELECT COUNT(*) FROM search_export_targets WHERE cluster_id = ?1", params![cid], |r| r.get(0))?;
                if others as usize >= TARGETS_MAX {
                    return Err(ControlError::Conflict(format!("cluster [{cluster}] has {TARGETS_MAX} export targets, the most it may have: delete one first")));
                }
            }
            // A key goes only to the collector it was given for: another one (scheme, host, port)
            // needs its own headers in the same call.
            if let (Some((was, Some(_), _, _, _)), None) = (&kept, &sealed)
                && url::Url::parse(was).map(|w| w.origin()).ok() != url::Url::parse(&url).map(|u| u.origin()).ok()
            {
                return Err(invalid("[headers]: the target's headers were set for another collector (scheme, host or port): give the new one's in [headers], {} to send none"));
            }
            match (&sealed, had) {
                (Some((h, n)), true) => x.execute(
                    "UPDATE search_export_targets SET url = ?3, exact = ?4, headers = ?5, header_names = ?6, streams = ?7, made_by = ?8, updated_at = ?9, encoding = ?10 WHERE cluster_id = ?1 AND name = ?2",
                    params![cid, name, url, exact as i64, h, n, streams_text, made_by, now, encoding],
                )?,
                (None, true) => x.execute(
                    "UPDATE search_export_targets SET url = ?3, exact = ?4, streams = ?5, made_by = ?6, updated_at = ?7, encoding = ?8 WHERE cluster_id = ?1 AND name = ?2",
                    params![cid, name, url, exact as i64, streams_text, made_by, now, encoding],
                )?,
                (s, false) => {
                    let (h, n) = s.clone().unwrap_or((None, "[]".to_string()));
                    x.execute(
                        "INSERT INTO search_export_targets (cluster_id, name, url, exact, headers, header_names, streams, made_by, created_at, updated_at, encoding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
                        params![cid, name, url, exact as i64, h, n, streams_text, made_by, now, encoding],
                    )?
                }
            };
            // A stream turned on starts from now; one already going keeps its place.
            let row_at: i64 = x.query_row("SELECT COALESCE(MAX(rowid), 0) FROM search_slowlog WHERE cluster_id = ?1", params![cid], |r| r.get(0))?;
            for (s, cursor) in [
                (Stream::Metrics, json!({ "minute": start_minute }).to_string()),
                (Stream::Slowlog, json!({ "row": row_at }).to_string()),
                (Stream::Audit, serde_json::to_string(&AuditCursor { watermark: now, ..Default::default() }).unwrap_or_default()),
            ] {
                if !names.contains(&s.name()) {
                    continue;
                }
                x.execute(
                    "INSERT INTO search_export_target_streams (cluster_id, target, stream, cursor, state, failures, retry_at, running_until, records, bytes, rejected) VALUES (?1, ?2, ?3, ?4, 'new', 0, 0, 0, 0, 0, 0)
                     ON CONFLICT (cluster_id, target, stream) DO NOTHING",
                    params![cid, name, s.name(), cursor],
                )?;
            }
            // Off: its place goes, so turning it on again starts from then.
            for s in Stream::ALL.into_iter().filter(|s| !names.contains(&s.name())) {
                x.execute("DELETE FROM search_export_target_streams WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3", params![cid, name, s.name()])?;
            }
            // A change is tried again at once.
            x.execute("UPDATE search_export_target_streams SET retry_at = 0 WHERE cluster_id = ?1 AND target = ?2", params![cid, name])?;
            Ok::<_, ControlError>(())
        })?;
        crate::audit::note("cluster.export.set", Some(json!({ "target": target })));
        self.export_value(&c, target).await
    }

    /// Stops target `target` of cluster `id`'s export (its positions go with it).
    pub async fn delete_export(&self, id: &str, target: &str) -> Result<()> {
        let c = self.get(id).await?;
        let (cid, name) = (c.id.clone(), target.to_string());
        let n = self.store.db().write(move |x| {
            x.execute("DELETE FROM search_export_target_streams WHERE cluster_id = ?1 AND target = ?2", params![cid, name])?;
            x.execute("DELETE FROM search_export_targets WHERE cluster_id = ?1 AND name = ?2", params![cid, name])
        })?;
        if n == 0 {
            return Err(ControlError::NotFound(format!("search cluster {id} has no export target {target}")));
        }
        crate::audit::note("cluster.export.delete", Some(json!({ "target": target })));
        Ok(())
    }

    /// Queues a test record to target `target`'s collector; the worker sends it at once and
    /// records how it went on the target (`test`).
    pub async fn test_export(&self, id: &str, target: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let now = self.store.db().now_ms()?;
        let (cid, name) = (c.id.clone(), target.to_string());
        let queued = self.store.db().write(move |x| {
            let row: Option<(Option<i64>, Option<String>)> =
                x.query_row("SELECT test_asked, test FROM search_export_targets WHERE cluster_id = ?1 AND name = ?2", params![cid, name], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let Some((asked, last)) = row else { return Ok::<_, ControlError>(None) };
            let last_at = last.and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|t| t["at"].as_i64());
            if asked.is_some() || last_at.is_some_and(|at| now - at < TEST_EVERY_MS) {
                return Ok(Some(false));
            }
            x.execute("UPDATE search_export_targets SET test_asked = ?3 WHERE cluster_id = ?1 AND name = ?2", params![cid, name, now])?;
            Ok(Some(true))
        })?;
        match queued {
            None => Err(ControlError::NotFound(format!("search cluster {id} has no export target {target}"))),
            Some(false) => Err(ControlError::Conflict("a test is queued, or one was sent in the last 30 seconds".into())),
            Some(true) => {
                crate::audit::note("cluster.export.test", Some(json!({ "target": target })));
                self.spawn_exports();
                Ok(json!({ "queued": true, "asked_at": now }))
            }
        }
    }

    /// Starts this node's export worker unless it runs already (after a metering pass, a test):
    /// never awaited, so a collector that never answers holds up nothing else.
    pub(crate) fn spawn_exports(&self) {
        let Some(me) = self.me.get().and_then(std::sync::Weak::upgrade) else { return };
        me.exports.kick.store(true, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            loop {
                let Ok(running) = me.exports.running.try_lock() else { return };
                me.exports.kick.store(false, std::sync::atomic::Ordering::SeqCst);
                me.run_exports(crate::meter::now_ms()).await;
                drop(running);
                if !me.exports.kick.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
            }
        });
    }

    /// Sends what's due as if it were `now_ms` (tests; the worker is [`Control::spawn_exports`]'s,
    /// at the time it runs), after any run of this node's worker ends.
    pub async fn deliver_exports_at(&self, now_ms: i64) {
        let _running = self.exports.running.lock().await;
        self.run_exports(now_ms).await;
    }

    async fn run_exports(&self, now_ms: i64) {
        use futures::StreamExt;
        let rows = match self.store.db().read(|x| {
            x.query(
                &format!("SELECT {} FROM search_export_targets e JOIN search_clusters c ON c.id = e.cluster_id WHERE c.deleted_at IS NULL ORDER BY e.cluster_id, e.name", COLS.split(", ").map(|c| format!("e.{c}")).collect::<Vec<_>>().join(", ")),
                params![],
                row,
            )
        }) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "reading search exports failed");
                return;
            }
        };
        // One place per cluster, its targets side by side (each with its own budget): a cluster
        // with four slow collectors holds one of the places, as a cluster with one does.
        let mut clusters: Vec<Vec<Row>> = Vec::new();
        for e in rows {
            match clusters.last_mut() {
                Some(group) if group[0].cluster_id == e.cluster_id => group.push(e),
                _ => clusters.push(vec![e]),
            }
        }
        futures::stream::iter(clusters)
            .for_each_concurrent(CLUSTERS_AT_ONCE, |targets| async move {
                futures::future::join_all(targets.into_iter().map(|e| self.run_export(e, now_ms))).await;
            })
            .await;
    }

    /// One target: on its cluster's owner only.
    async fn run_export(&self, e: Row, now_ms: i64) {
        let Ok(Some(c)) = self.store.get(&e.cluster_id).await else { return };
        // On a fleet, only while this node holds the cluster's lease (taking it if it's placed
        // here, as an API call about a sleeping cluster does: that loads nothing).
        let _guard = match self.cluster_leases().map(|l| l.cluster().clone()) {
            None => None,
            Some(cl) => match cl.route_async(&crate::cluster::key(&c.name)).await {
                Ok(roll_cluster::Route::Local(g)) => Some(g),
                _ => return,
            },
        };
        let headers = match &e.headers {
            None => Ok(Headers::default()),
            Some(sealed) => self.store.open_secret(&sealed_kind(&c.id, &e.name), sealed).ok_or_else(|| "the collector's headers can't be opened".to_string()).and_then(|p| Headers::from_opened(&p)),
        };
        let maker = self.export_maker_may(&e.made_by, &c).await;
        if e.test_asked.is_some() {
            let refused = match &maker {
                Ok(true) => None,
                Ok(false) => Some(MAKER_LOST),
                Err(_) => Some(MAKER_UNREAD),
            };
            self.send_test(&c, &e, &headers, refused).await;
        }
        // Not known: nothing is sent or written on this pass, and the next one asks again.
        let maker = match maker {
            Ok(may) => may,
            Err(why) => {
                tracing::warn!(cluster = c.name, target = e.name, error = why, "whether a search export's maker may still administer the cluster couldn't be looked up; the next pass asks again");
                return;
            }
        };
        // Paused while its maker may not administer the cluster, going again once they may: on the
        // export, written only when it changes, so each stream keeps what it holds.
        let change = match (maker, &e.paused) {
            (false, None) => Some(Some(MAKER_LOST)),
            (true, Some(_)) => Some(None),
            _ => None,
        };
        if let Some(paused) = change {
            let (cid, name) = (c.id.clone(), e.name.clone());
            if let Err(err) = self.store.db().write(move |x| x.execute("UPDATE search_export_targets SET paused = ?3 WHERE cluster_id = ?1 AND name = ?2", params![cid, name, paused])) {
                tracing::warn!(cluster = c.name, error = %err, "recording a search export's pause failed");
            }
        }
        if !maker {
            return;
        }
        // The stream that goes first turns each minute, so one stream's backlog can't take every
        // pass's budget.
        let deadline = tokio::time::Instant::now() + TARGET_BUDGET;
        let mut order = e.streams.clone();
        if !order.is_empty() {
            let turn = (now_ms.max(0) / 60_000) as usize % order.len();
            order.rotate_left(turn);
        }
        for s in order {
            for _ in 0..ROUNDS {
                if tokio::time::Instant::now() >= deadline {
                    return;
                }
                match self.run_stream(&c, &e, s, &headers, now_ms).await {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(err) => {
                        tracing::warn!(cluster = c.name, target = e.name, stream = s.name(), error = %err, "a search export pass failed");
                        break;
                    }
                }
            }
        }
    }

    /// How an export's maker's rights are asked on every pass (rolld's: roll-access's `admin` on
    /// the cluster now, a person's or a token's). Without it, a person's export sends only while
    /// they own the cluster, and a token's never.
    pub fn set_export_makers(&self, f: crate::alerts::AlertMakers) {
        let _ = self.exports.makers.set(f);
    }

    /// Whether `made_by` may still administer cluster `c`: the operator always. `Err`: it couldn't
    /// be looked up.
    async fn export_maker_may(&self, made_by: &str, c: &SearchCluster) -> std::result::Result<bool, String> {
        use crate::alerts::{Maker, OPERATOR_TOKEN};
        if made_by == crate::remotes::OPERATOR {
            return Ok(true);
        }
        match self.exports.makers.get() {
            Some(f) => {
                let (f, maker, id) = (f.clone(), made_by.to_string(), c.id.clone());
                tokio::task::spawn_blocking(move || f(maker.strip_prefix(OPERATOR_TOKEN).map_or(Maker::Person(&maker), Maker::Token), &id)).await.map_err(|e| e.to_string())?
            }
            None => Ok(!made_by.starts_with(OPERATOR_TOKEN) && c.owner.as_deref() == Some(made_by)),
        }
    }

    /// The cluster admin's call: moves stream `stream` of target `target` past the batch it
    /// holds (one a collector keeps refusing, an audit object that won't read), which the
    /// collector never gets. Never roll's own. How many records were skipped (an audit object's
    /// are unread: `null`).
    pub async fn skip_export(&self, id: &str, target: &str, stream: &str) -> Result<Value> {
        let c = self.get(id).await?;
        let s = Stream::parse(stream).ok_or_else(|| ControlError::NotFound(format!("an export has no stream {}", stream.chars().take(32).collect::<String>())))?;
        let (cid, t, name) = (c.id.clone(), target.to_string(), s.name());
        let st = self
            .store
            .db()
            .read(move |x| x.query_row(&format!("SELECT {STREAM_COLS} FROM search_export_target_streams WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3"), params![cid, t, name], stream_row).optional())?
            .flatten();
        let Some(st) = st else { return Err(ControlError::NotFound(format!("search cluster {id}'s export target {target} has no {name} stream"))) };
        if st.state != "error" {
            return Err(ControlError::Conflict(format!("the {name} stream holds no failed batch")));
        }
        // Past exactly the batch the collector refused (what came in since goes as usual); an
        // audit object that wouldn't read goes whole, unread.
        let (next, skipped) = match (&st.held_cursor, s) {
            (Some(held), _) => (held.clone(), st.held_records),
            (None, Stream::Audit) => match self.audit_skip(&c, &st.cursor).await.map_err(ControlError::Internal)? {
                Some(cursor) => (cursor, None),
                None => return Err(ControlError::Conflict(format!("the {name} stream holds no failed batch"))),
            },
            (None, _) => return Err(ControlError::Conflict(format!("the {name} stream holds no refused batch (one that couldn't be read from the catalog is tried again on its own)"))),
        };
        let db_now = self.store.db().now_ms()?;
        let (cid, t, old, held, to) = (c.id.clone(), target.to_string(), st.cursor.clone(), st.held_cursor.clone().unwrap_or_default(), next.clone());
        let moved = self.store.db().write(move |x| {
            x.execute(
                "UPDATE search_export_target_streams SET cursor = ?4, state = 'ok', error = NULL, failures = 0, retry_at = 0, held_cursor = NULL, held_records = NULL
                 WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND cursor = ?5 AND COALESCE(held_cursor, '') = ?6 AND running_until <= ?7",
                params![cid, t, name, to, old, held, db_now],
            )
        })?;
        if moved != 1 {
            return Err(ControlError::Conflict(format!("the {name} stream is sending its batch now: wait for the answer")));
        }
        // The cluster's audit entry says what the collector never got.
        let through = skipped_through(s, &next);
        crate::audit::note("cluster.export.skip", Some(json!({ "target": target, "stream": name, "skipped": skipped, "through": through })));
        Ok(json!({ "target": target, "stream": name, "skipped": skipped, "through": through }))
    }

    /// The test: one log record (or, to a target with no log stream, one metric point), sent,
    /// and how it went recorded on the target. `refused`: why its maker's isn't sent.
    async fn send_test(&self, c: &SearchCluster, e: &Row, headers: &std::result::Result<Headers, String>, refused: Option<&str>) {
        let at = self.store.db().now_ms().unwrap_or_else(|_| crate::meter::now_ms());
        let signal = e.test_signal();
        let body = if signal == Signal::Logs {
            let record = json!({
                "timeUnixNano": roll_otlp::nanos(at),
                "severityNumber": 9,
                "severityText": "INFO",
                "body": { "stringValue": "roll search export test" },
                "attributes": [roll_otlp::attribute("event.name", &json!("roll.search.export.test"))],
            });
            logs_body(c, "roll.search.export", vec![record])
        } else {
            json!({ "resourceMetrics": [{ "resource": resource(c), "scopeMetrics": [{ "scope": { "name": "roll.search.export" }, "metrics": [
                { "name": "roll.search.export.test", "description": "A test the export's admin asked for.", "unit": "1",
                  "gauge": { "dataPoints": [{ "timeUnixNano": roll_otlp::nanos(at), "asInt": "1" }] } },
            ] }] }] })
        };
        let result = if let Some(why) = refused {
            json!({ "at": at, "ok": false, "error": why })
        } else {
            match e.encoding.encode(signal, &body) {
                Err(why) => json!({ "at": at, "ok": false, "error": why }),
                Ok(body) => match self.post(&e.endpoint(signal), signal, e.encoding, headers, body, 1, at).await {
                    (Outcome::Taken(_), _, _) => json!({ "at": at, "ok": true }),
                    (Outcome::Held(why, _), _, _) => json!({ "at": at, "ok": false, "error": why }),
                },
            }
        };
        let (cid, name, text) = (c.id.clone(), e.name.clone(), result.to_string());
        if let Err(err) = self.store.db().write(move |x| x.execute("UPDATE search_export_targets SET test_asked = NULL, test = ?3 WHERE cluster_id = ?1 AND name = ?2", params![cid, name, text])) {
            tracing::warn!(cluster = c.name, error = %err, "recording a search export test failed");
        }
    }

    /// POSTs a batch of `signal`, written as `encoding`, to `url`: what became of it, its body's
    /// size, and whether the collector called it too large (413).
    #[allow(clippy::too_many_arguments)]
    async fn post(&self, url: &str, signal: Signal, encoding: Encoding, headers: &std::result::Result<Headers, String>, body: Vec<u8>, records: usize, now: i64) -> (Outcome, usize, bool) {
        let h = match headers {
            Ok(h) => h,
            Err(why) => return (Outcome::Held(why.clone(), None), 0, false),
        };
        let url = url.to_string();
        let host = roll_otlp::host(&url);
        // The URL as set was checked; a literal private address is refused again here.
        if let Err(why) = roll_otlp::check_url(&url, self.exports.allow_private, "the collector") {
            return (Outcome::Held(why, None), 0, false);
        }
        let size = body.len();
        let mut pairs = vec![("content-type".to_string(), encoding.content_type().to_string())];
        pairs.extend(h.pairs().iter().cloned());
        let sent = roll_otlp::post(&self.exports.http, &url, &pairs, body).await;
        let too_large = matches!(&sent, Ok(a) if a.status == 413);
        (roll_otlp::outcome_as(sent, Some((signal, records)), &host, now, h, encoding), size, too_large)
    }

    /// One batch of one stream, if it's due: claimed, sent, recorded. Whether another may wait.
    async fn run_stream(&self, c: &SearchCluster, e: &Row, s: Stream, headers: &std::result::Result<Headers, String>, now_ms: i64) -> anyhow::Result<bool> {
        let db = self.store.db();
        let db_now = db.now_ms()?;
        let (cid, t, name) = (c.id.clone(), e.name.clone(), s.name());
        let Some(st) = db.read(move |x| {
            x.query_row(
                &format!("SELECT {STREAM_COLS} FROM search_export_target_streams WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND running_until <= ?4 AND retry_at <= ?4"),
                params![cid, t, name, db_now],
                stream_row,
            )
            .optional()
        })?
        .flatten() else {
            return Ok(false);
        };
        let full_size = if s == Stream::Metrics { METRIC_MINUTES } else { RECORDS };
        let limit = st.batch_limit.map_or(full_size, |l| (l.max(1) as usize).min(full_size));
        let built = match s {
            Stream::Metrics => self.metrics_batch(c, &st.cursor, now_ms, limit).await,
            Stream::Slowlog => self.slowlog_batch(c, &st.cursor, limit).await,
            Stream::Audit => self.audit_batch(c, &e.name, &st.cursor, now_ms, limit).await,
        };
        // Written as the target asks. A batch that was built but can't be written (a field with
        // no protobuf row) keeps where it ends, so an admin's skip moves past exactly it, as past
        // a refused one; one that couldn't be built has no end to keep.
        let built = match built {
            Ok(Some(b)) => {
                let end = (b.cursor.clone(), b.records as i64);
                b.written(e.encoding, s.signal()).map(Some).map_err(|err| (err, Some(end)))
            }
            Ok(None) => Ok(None),
            Err(err) => Err((err, None)),
        };
        let b = match built {
            // Nothing new; the audit watermark may still have moved.
            Ok(None) => return Ok(false),
            Ok(Some(b)) => b,
            // A batch that can't be built (a damaged audit object, the catalog failing) or
            // written holds its stream as a refused one does, and says so on it.
            Err((err, end)) => {
                let (held_cursor, held_records) = end.unzip();
                let (cid, t, cursor, done) = (c.id.clone(), e.name.clone(), st.cursor.clone(), db.now_ms()?);
                let (why, retry) = (format!("building the next batch failed: {err:#}").chars().take(300).collect::<String>(), done + crate::alerts::wait_ms(self.cfg.alert_retry, st.failures + 1));
                tracing::warn!(cluster = c.name, target = e.name, stream = name, "a search export batch couldn't be built: {why}");
                db.write(move |x| {
                    x.execute(
                        "UPDATE search_export_target_streams SET state = 'error', error = ?5, error_at = ?6, failures = failures + 1, retry_at = ?7, held_cursor = ?8, held_records = ?9
                         WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND cursor = ?4 AND running_until <= ?6",
                        params![cid, t, name, cursor, why, done, retry, held_cursor, held_records],
                    )
                })?;
                return Ok(false);
            }
        };
        let hold = db_now + CLAIM_MS;
        let (cid, t, cursor) = (c.id.clone(), e.name.clone(), st.cursor.clone());
        let claimed = db.write(move |x| {
            x.execute(
                "UPDATE search_export_target_streams SET running_until = ?5 WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND cursor = ?4 AND running_until <= ?6",
                params![cid, t, name, cursor, hold, db_now],
            )
        })?;
        if claimed != 1 {
            return Ok(false);
        }
        // What a batch spans in the source: minutes, rows, or lines (its records may be fewer).
        let span = b.span;
        let (outcome, size, too_large) = self.post(&e.endpoint(s.signal()), s.signal(), e.encoding, headers, b.body, b.records, db_now).await;
        let (records, next, full) = (b.records, b.cursor, b.full);
        let done = db.now_ms()?;
        let (cid, t) = (c.id.clone(), e.name.clone());
        // Too large for the collector: half the size, tried again at once, down to one record.
        if too_large && span > 1 {
            let half = (span / 2) as i64;
            db.write(move |x| {
                x.execute("UPDATE search_export_target_streams SET batch_limit = ?4, running_until = 0 WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND running_until = ?5", params![cid, t, name, half, hold])
            })?;
            return Ok(true);
        }
        // A batch taken lets the size grow back, doubling up to the full size.
        let grown = (limit < full_size).then(|| (limit * 2).min(full_size) as i64).filter(|l| *l < full_size as i64);
        let wait = |w: Option<i64>| w.unwrap_or_else(|| crate::alerts::wait_ms(self.cfg.alert_retry, st.failures + 1));
        let more = match &outcome {
            Outcome::Taken(partial) => {
                let (state, rejected, why) = match partial {
                    None => ("ok", 0, None),
                    Some((n, why)) => ("partial", *n, Some(why.clone())),
                };
                let (records, size) = (records as i64, size as i64);
                db.write(move |x| {
                    x.execute(
                        "UPDATE search_export_target_streams SET cursor = ?4, state = ?5, error = COALESCE(?6, error), error_at = CASE WHEN ?6 IS NULL THEN error_at ELSE ?7 END, delivered_at = ?7, failures = 0, retry_at = 0, running_until = 0,
                         records = records + ?8, bytes = bytes + ?9, rejected = CASE WHEN rejected > 9223372036854775807 - ?10 THEN 9223372036854775807 ELSE rejected + ?10 END, held_cursor = NULL, held_records = NULL, batch_limit = ?12 WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND running_until = ?11",
                        params![cid, t, name, next, state, why, done, records, size, rejected, hold, grown],
                    )
                })?;
                full
            }
            Outcome::Held(why, w) => {
                let (why, retry, held_records) = (why.clone(), done + wait(*w), records as i64);
                tracing::info!(cluster = c.name, target = e.name, stream = name, host = %roll_otlp::host(&e.url), "a search export batch was held: {why}");
                // Where the refused batch ends: what an admin's skip moves past.
                db.write(move |x| {
                    x.execute(
                        "UPDATE search_export_target_streams SET state = 'error', error = ?4, error_at = ?5, failures = failures + 1, retry_at = ?6, running_until = 0, held_cursor = ?8, held_records = ?9
                         WHERE cluster_id = ?1 AND target = ?2 AND stream = ?3 AND running_until = ?7",
                        params![cid, t, name, why, done, retry, hold, next, held_records],
                    )
                })?;
                false
            }
        };
        Ok(more)
    }

    /// The audit stream's position past its next object, unread: the one half sent, else the
    /// first not sent. `None` when there's none.
    async fn audit_skip(&self, c: &SearchCluster, cursor: &str) -> anyhow::Result<Option<String>> {
        let mut cur: AuditCursor = serde_json::from_str(cursor).unwrap_or_default();
        let objects = self.data.list_audit(&c.name).await?;
        let unsent: Vec<&search_store::AuditObject> = objects.iter().filter(|o| o.last_ms >= cur.watermark && !cur.sent.iter().any(|(k, _)| *k == o.key)).collect();
        let half = cur.current.as_ref().and_then(|(key, _)| unsent.iter().find(|o| o.key == *key).copied());
        let Some(o) = half.or_else(|| unsent.first().copied()) else { return Ok(None) };
        cur.current = None;
        cur.sent.push((o.key.clone(), o.last_ms));
        Ok(Some(serde_json::to_string(&cur)?))
    }

    /// The finished minutes after the stream's position, as OTLP metrics.
    async fn metrics_batch(&self, c: &SearchCluster, cursor: &str, now_ms: i64, limit: usize) -> anyhow::Result<Option<Batch<Value>>> {
        let after = serde_json::from_str::<Value>(cursor).ok().and_then(|v| v["minute"].as_i64()).unwrap_or(0);
        let ready = now_ms / 1000 - METRICS_SETTLE_S - 60;
        let minutes: Vec<(i64, Stats)> = self.store.metrics_since(&c.id, 60, after + 60).await?.into_iter().filter(|(at, s)| *at <= ready && !s.is_empty()).collect();
        if minutes.is_empty() {
            return Ok(None);
        }
        let full = minutes.len() > limit;
        let minutes = &minutes[..minutes.len().min(limit)];
        let last = minutes.last().map_or(after, |(at, _)| *at);
        let (body, points) = metrics_body(c, minutes);
        Ok(Some(Batch { body, records: points, cursor: json!({ "minute": last }).to_string(), full, span: minutes.len() }))
    }

    /// The slow log rows after the stream's position.
    async fn slowlog_batch(&self, c: &SearchCluster, cursor: &str, limit: usize) -> anyhow::Result<Option<Batch<Value>>> {
        let after = serde_json::from_str::<Value>(cursor).ok().and_then(|v| v["row"].as_i64()).unwrap_or(0);
        let cid = c.id.clone();
        let rows: Vec<(i64, i64, String)> = self.store.db().read(move |x| {
            x.query("SELECT rowid, at, data FROM search_slowlog WHERE cluster_id = ?1 AND rowid > ?2 ORDER BY rowid LIMIT ?3", params![cid, after, limit as i64 + 1], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        })?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut records = Vec::new();
        let (mut bytes, mut last) = (0, after);
        for (rowid, at, data) in rows.iter().take(limit) {
            let r = slowlog_record(*at, data);
            let n = r.to_string().len();
            if !records.is_empty() && bytes + n > BODY_MAX {
                break;
            }
            bytes += n;
            records.push(r);
            last = *rowid;
        }
        let full = records.len() < rows.len();
        let n = records.len();
        let body = logs_body(c, "roll.search.slowlog", records);
        Ok(Some(Batch { body, records: n, cursor: json!({ "row": last }).to_string(), full, span: n }))
    }

    /// The audit entries after the stream's position: the rest of the current object, or the
    /// next one's first lines.
    async fn audit_batch(&self, c: &SearchCluster, target: &str, cursor: &str, now_ms: i64, limit: usize) -> anyhow::Result<Option<Batch<Value>>> {
        let mut cur: AuditCursor = serde_json::from_str(cursor).unwrap_or_default();
        // A cluster that isn't loaded here writes few objects: listed in at most one pass every
        // AUDIT_IDLE_LIST_MS (each round of that pass lists), unless an object is half sent.
        if cur.current.is_none() && self.node.get_loaded(&c.name).is_none() {
            let mut listed = self.exports.listed.lock();
            if listed.get(&c.id).is_some_and(|at| *at != now_ms && now_ms - at < AUDIT_IDLE_LIST_MS) {
                return Ok(None);
            }
            listed.insert(c.id.clone(), now_ms);
        }
        let objects = self.data.list_audit(&c.name).await?;
        let unsent: Vec<&search_store::AuditObject> = objects.iter().filter(|o| o.last_ms >= cur.watermark && !cur.sent.iter().any(|(k, _)| *k == o.key)).collect();
        // The watermark moves up to the settle window, never past an object still to send.
        let floor = unsent.iter().map(|o| o.last_ms).min().unwrap_or(i64::MAX).min(now_ms - AUDIT_SETTLE_MS);
        let moved = floor > cur.watermark;
        if moved {
            cur.watermark = floor;
            cur.sent.retain(|(_, last)| *last >= floor);
        }
        let next = match &cur.current {
            Some((key, _)) => unsent.iter().find(|o| o.key == *key).copied(),
            None => None,
        }
        .or_else(|| {
            cur.current = None;
            unsent.first().copied()
        });
        let Some(o) = next else {
            if moved {
                // Only the watermark moved: kept (nothing is sent), unless a claim holds it.
                let (cid, t, old, new) = (c.id.clone(), target.to_string(), cursor.to_string(), serde_json::to_string(&cur)?);
                let db_now = self.store.db().now_ms()?;
                self.store.db().write(move |x| {
                    x.execute(
                        "UPDATE search_export_target_streams SET cursor = ?4 WHERE cluster_id = ?1 AND target = ?2 AND stream = 'audit' AND cursor = ?3 AND running_until <= ?5",
                        params![cid, t, old, new, db_now],
                    )
                })?;
            }
            return Ok(None);
        };
        let skip = cur.current.as_ref().filter(|(k, _)| *k == o.key).map_or(0, |(_, n)| *n);
        let raw = self.data.read_audit(o).await?.unwrap_or_default();
        let lines: Vec<&[u8]> = raw.split(|b| *b == b'\n').filter(|l| !l.is_empty()).collect();
        let mut records = Vec::new();
        let (mut bytes, mut taken) = (0, skip);
        for line in lines.iter().skip(skip).take(limit) {
            let r = audit_record(line);
            let n = r.as_ref().map_or(0, |r| r.to_string().len());
            if !records.is_empty() && bytes + n > BODY_MAX {
                break;
            }
            bytes += n;
            records.extend(r);
            taken += 1;
        }
        if taken >= lines.len() {
            cur.current = None;
            cur.sent.push((o.key.clone(), o.last_ms));
        } else {
            cur.current = Some((o.key.clone(), taken));
        }
        let n = records.len();
        let body = logs_body(c, "roll.search.audit", records);
        Ok(Some(Batch { body, records: n, cursor: serde_json::to_string(&cur)?, full: true, span: taken - skip }))
    }
}

/// Where a skip moved a stream to, as its audit entry says it: the minute, the slow log row, or
/// the audit object (and line, when it stopped inside one).
fn skipped_through(s: Stream, cursor: &str) -> Value {
    let v: Value = serde_json::from_str(cursor).unwrap_or(Value::Null);
    match s {
        Stream::Metrics => json!({ "minute": v["minute"] }),
        Stream::Slowlog => json!({ "row": v["row"] }),
        Stream::Audit => match serde_json::from_value::<AuditCursor>(v).ok() {
            Some(AuditCursor { current: Some((key, line)), .. }) => json!({ "object": key, "line": line }),
            Some(c) => json!({ "object": c.sent.last().map(|(k, _)| k.clone()) }),
            None => Value::Null,
        },
    }
}

/// The resource every batch names: the service and the cluster.
fn resource(c: &SearchCluster) -> Value {
    json!({ "attributes": [
        roll_otlp::attribute("service.name", &json!("roll-search")),
        roll_otlp::attribute("roll.search.cluster", &json!(c.name)),
        roll_otlp::attribute("roll.search.cluster_id", &json!(c.id)),
    ] })
}

/// An `ExportLogsServiceRequest` of `records` under scope `scope`.
fn logs_body(c: &SearchCluster, scope: &str, records: Vec<Value>) -> Value {
    json!({ "resourceLogs": [{ "resource": resource(c), "scopeLogs": [{ "scope": { "name": scope }, "logRecords": records }] }] })
}

/// OTLP's severity number of a log level's name.
fn severity(level: &str) -> (i64, &'static str) {
    match level.to_ascii_uppercase().as_str() {
        "TRACE" => (1, "TRACE"),
        "DEBUG" => (5, "DEBUG"),
        "WARN" | "WARNING" => (13, "WARN"),
        "ERROR" => (17, "ERROR"),
        _ => (9, "INFO"),
    }
}

/// A slow log entry (Elasticsearch's JSON line) as a log record: its message as the body, every
/// field an attribute.
fn slowlog_record(at_ms: i64, data: &str) -> Value {
    let v: Value = serde_json::from_str(data).unwrap_or(Value::Null);
    let (n, text) = severity(v["log.level"].as_str().unwrap_or("INFO"));
    let body = format!("{} took {}", v["elasticsearch.slowlog.message"].as_str().unwrap_or(""), v["elasticsearch.slowlog.took"].as_str().unwrap_or("?"));
    let attributes: Vec<Value> = v.as_object().map(|o| o.iter().filter(|(k, _)| *k != "@timestamp").filter_map(|(k, v)| roll_otlp::attribute(k, v)).collect()).unwrap_or_default();
    json!({ "timeUnixNano": roll_otlp::nanos(at_ms), "severityNumber": n, "severityText": text, "body": { "stringValue": body }, "attributes": attributes })
}

/// An audit entry (`{"at_ms","event","actor","entry"}`) as a log record: the event's name as
/// the body, the entry's fields as attributes, and who did it through roll as `roll.actor`.
fn audit_record(line: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let event = v["event"].as_str().unwrap_or("audit");
    let warn = matches!(event, "authentication_failed" | "access_denied" | "anonymous_access_denied" | "tampered_request" | "connection_denied" | "run_as_denied");
    let mut attributes: Vec<Value> = vec![roll_otlp::attribute("event.name", &json!(event))].into_iter().flatten().collect();
    attributes.extend(roll_otlp::attribute("roll.actor", &v["actor"]));
    if let Some(o) = v["entry"].as_object() {
        attributes.extend(o.iter().filter(|(k, _)| *k != "@timestamp").filter_map(|(k, v)| roll_otlp::attribute(k, v)));
    }
    Some(json!({
        "timeUnixNano": roll_otlp::nanos(v["at_ms"].as_i64().unwrap_or(0)),
        "severityNumber": if warn { 13 } else { 9 },
        "severityText": if warn { "WARN" } else { "INFO" },
        "body": { "stringValue": event },
        "attributes": attributes,
    }))
}

/// The latency histogram's bounds, in seconds (as the scrape target's).
const BOUNDS_S: [f64; 13] = [0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

/// Finished minutes as an `ExportMetricsServiceRequest`: per minute, delta sums of requests by
/// kind and outcome, and delta histograms of latency by kind (a log bucket counts under a bound
/// once it ends there, so a bound reads up to one log bucket low; no `sum`, which roll keeps
/// none of).
fn metrics_body(c: &SearchCluster, minutes: &[(i64, Stats)]) -> (Value, usize) {
    let mut sums = Vec::new();
    let mut histograms = Vec::new();
    for (at, s) in minutes {
        let (start, end) = (roll_otlp::nanos(at * 1000), roll_otlp::nanos((at + 60) * 1000));
        for k in KINDS {
            let ks = s.kind(k);
            if ks.requests() == 0 {
                continue;
            }
            for (outcome, n) in [("ok", ks.ok), ("client_error", ks.client_errors), ("server_error", ks.server_errors), ("rejected", ks.rejected)] {
                if n > 0 {
                    sums.push(json!({
                        "startTimeUnixNano": start, "timeUnixNano": end, "asInt": n.to_string(),
                        "attributes": [roll_otlp::attribute("kind", &json!(k.name())), roll_otlp::attribute("outcome", &json!(outcome))],
                    }));
                }
            }
            let count = ks.latency.count();
            if count > 0 {
                let mut below = 0;
                let mut counts = Vec::with_capacity(BOUNDS_S.len() + 1);
                for b in BOUNDS_S {
                    let le = ks.latency.count_le((b * 1e6).round() as u64);
                    counts.push((le - below).to_string());
                    below = le;
                }
                counts.push((count - below).to_string());
                histograms.push(json!({
                    "startTimeUnixNano": start, "timeUnixNano": end, "count": count.to_string(),
                    "bucketCounts": counts, "explicitBounds": BOUNDS_S,
                    "attributes": [roll_otlp::attribute("kind", &json!(k.name()))],
                }));
            }
        }
    }
    let points = sums.len() + histograms.len();
    // Delta temporality is 1 in OTLP's `AggregationTemporality`.
    let body = json!({ "resourceMetrics": [{ "resource": resource(c), "scopeMetrics": [{ "scope": { "name": "roll.search.metrics" }, "metrics": [
        { "name": "roll.search.requests", "description": "Requests the cluster answered, by kind and outcome.", "unit": "{request}",
          "sum": { "dataPoints": sums, "aggregationTemporality": 1, "isMonotonic": true } },
        { "name": "roll.search.request.duration", "description": "Latency of the requests that ran, by kind.", "unit": "s",
          "histogram": { "dataPoints": histograms, "aggregationTemporality": 1 } },
    ] }] }] });
    (body, points)
}
