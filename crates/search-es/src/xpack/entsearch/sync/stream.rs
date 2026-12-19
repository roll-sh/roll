//! `roll_stream`: a roll stream's topic into the connector's index (docs/search/guides/roll-streams.md).
//!
//! roll runs it on the cluster's owner like its other connectors: the scheduler makes its jobs and
//! each job reads the topic from the connector's cursor through the node's [`RollStreams`]
//! (rolld's: roll streams' own records route, in process, as whoever linked the connector; roll-access
//! asks again on every page whether they may still read the stream), then indexes each page with one
//! `_bulk`.
//!
//! - **Linking.** Which stream and topic it reads, and as whom, is the link roll's control plane
//!   recorded when someone with rights on both the cluster and the stream made it
//!   (`POST /v1/search/clusters/{id}/connectors/roll-stream`, [`LINK_HEADER`]): never the
//!   connector's configuration alone, so a cluster admin can't point someone else's link at
//!   another stream. A connector made or re-aimed through the cluster's own endpoint doesn't run.
//! - **Delivery.** A record's `_id` is `<partition>-<offset>`, or its key (`id_from: key`, where a
//!   record without a value deletes the key's document), so a record delivered twice overwrites
//!   itself: exactly once in the index, at least once from the stream. The cursor (`sync_cursor`,
//!   the stream's own `p.o,…`) moves only after a page's bulk is acknowledged and its refusals are
//!   dead-lettered; a restart or a takeover resumes from it.
//! - **Poison.** A value that isn't one JSON object, or a document the index refuses (a mapping
//!   conflict), goes to `<index>-dead-letter` with its partition, offset, key, the value's text (at
//!   most [`DEAD_VALUE_MAX`] bytes) and why, and the pipe goes on. The job counts them
//!   (`metadata.dead_lettered_count`) and names the last (`metadata.last_dead_letter`).
//! - **Backpressure.** A bulk (of documents or of a page's deletes) the cluster refuses with 429 or
//!   can't take now (5xx; whole, or any item) keeps the cursor where it was and is sent again
//!   after a backoff (1 s, doubling, at most 30 s; [`BACKOFF_MS`] sets the first); after
//!   [`MAX_RETRIES`] the job ends in error with the cursor unmoved, and the next one retries.
//! - **Bounds.** A page is at most [`PAGE_RECORDS`] records and [`PAGE_BYTES`] bytes. The stream
//!   bounds its answer by them, but not by headers or JSON's escaping, so an answer past what roll
//!   reads asks again for half the records, down to one; a record no answer can hold is
//!   dead-lettered by its partition and offset (`RollStreams::oversized`) and the pipe goes on. A
//!   job stops, completed, once it has caught up, read [`JOB_RECORDS`] records (or the node's
//!   `max_docs_per_sync`) or run [`JOB_SLICE`], and the next job goes on from its cursor.
//! - **Cost.** Its schedule never wakes a sleeping cluster by itself ([`super::next_due`]), and a
//!   running sync never counts as the cluster's use: past the cluster's idle timeout it stops after
//!   its page ([`super::Syncs::yield_streams`]) and the cluster sleeps. A job that found nothing new
//!   leaves no job record and runs no refresh. A link that keeps failing is tried again later and
//!   later (one job record a streak: [`super::backoff_streak`]).
//! - **Waking.** As the cluster unloads, roll's control plane keeps each linked connector's
//!   [`Wake`] (its link, cursor and schedule) in its catalog; when the schedule fires its job-wake
//!   sweep asks roll streams where the topic's partitions end, opening none, and wakes the cluster
//!   only when [`has_news`] says a read from the cursor would get records.

use super::{Sink, Stop, capped, enc};
use crate::json::{Map, Value};
use crate::obj;
use crate::xpack::internal;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SERVICE: &str = "roll_stream";
/// Set only by roll's control plane (stripped from every client's request): the link a new
/// connector reads by, as `{"maker", "stream", "topic"}` JSON.
pub const LINK_HEADER: &str = "x-roll-stream-link";
/// Where the link is kept, in the connector's roll record ([`super::RECORDS`]).
const LINK: &str = "stream_link";
pub const PAGE_RECORDS: usize = 500;
pub const PAGE_BYTES: usize = 4 << 20;
/// What a job reads at most before it hands over to the next one.
pub const JOB_RECORDS: u64 = 1_000_000;
pub const JOB_SLICE: Duration = Duration::from_secs(10 * 60);
pub const MAX_RETRIES: u32 = 8;
/// Node setting: the first backoff of a pushed-back bulk, in milliseconds (1000 by default).
pub const BACKOFF_MS: &str = "roll.connectors.stream_backoff_ms";
/// The most of a poison value's text its dead letter keeps.
pub const DEAD_VALUE_MAX: usize = 32 << 10;

/// Where a link starts reading when it has no cursor yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Earliest,
    Latest,
}

/// One read of a topic.
#[derive(Clone, Debug)]
pub struct Read {
    /// The stream's own cursor (`p.o,…`) to go on from.
    pub cursor: Option<String>,
    pub start: Start,
    pub limit: usize,
    pub max_bytes: usize,
}

/// A record as read, its key and value as text (`None`: absent). A JSON object or array comes as
/// the stream wrote it out; a key or value that isn't UTF-8 comes as its base64 (`key_binary`,
/// `binary`).
#[derive(Clone, Debug)]
pub struct Record {
    pub partition: i32,
    pub offset: i64,
    pub timestamp: i64,
    pub key: Option<String>,
    pub key_binary: bool,
    pub value: Option<String>,
    pub binary: bool,
    /// Too large for any answer: read as neither key nor value ([`RollStreams::oversized`]).
    pub oversize: bool,
}

/// A page of records and the cursor after it.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub records: Vec<Record>,
    pub cursor: String,
}

/// Why a read failed: never with a credential in it.
#[derive(Clone, Debug)]
pub enum Failure {
    /// The maker may no longer read the stream, or it or the topic is gone.
    Refused(String),
    /// Not now (the stream's owner unreachable, roll streams off on this node).
    Unavailable(String),
    /// The answer was larger than roll reads for a page.
    TooLarge,
}

impl Failure {
    pub fn message(&self) -> &str {
        match self {
            Failure::Refused(m) | Failure::Unavailable(m) => m,
            Failure::TooLarge => "a page of records is larger than roll reads at once",
        }
    }
}

/// roll streams as the node reaches them (rolld's, in process). `maker` is a roll principal
/// (`operator`, `usr_…`, `operator-token:<grant>`).
#[async_trait]
pub trait RollStreams: Send + Sync {
    /// Stream `stream`'s id (given by id or name), checked to have topic `topic`.
    async fn resolve(&self, stream: &str, topic: &str) -> Result<String, Failure>;
    /// Whether `maker` may read stream `stream` (its id) now, as roll-access decides.
    async fn reaches(&self, maker: &str, stream: &str) -> bool;
    /// A page of `topic`, read as `maker`, who must still reach the stream ([`Self::reaches`],
    /// asked on every call).
    async fn read(&self, maker: &str, stream: &str, topic: &str, read: &Read) -> Result<Batch, Failure>;
    /// The first record past `read.cursor` that no answer holds (a one-record read is
    /// [`Failure::TooLarge`]): a batch of it alone, marked `oversize`, and the cursor just past it.
    async fn oversized(&self, _maker: &str, _stream: &str, _topic: &str, _read: &Read) -> Result<Batch, Failure> {
        Err(Failure::TooLarge)
    }
}

/// The node's roll streams ([`crate::cluster::ClusterConfig::streams`]).
#[derive(Clone)]
pub struct Streams(pub Arc<dyn RollStreams>);

impl std::fmt::Debug for Streams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Streams")
    }
}

/// A connector's link: who made it and what it reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub maker: String,
    pub stream: String,
    pub topic: String,
}

impl Link {
    pub fn to_json(&self) -> String {
        obj! { "maker" => self.maker.clone(), "stream" => self.stream.clone(), "topic" => self.topic.clone() }.to_json()
    }

    fn parse(v: &Value) -> Option<Link> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        Some(Link { maker: s("maker")?, stream: s("stream")?, topic: s("topic")? })
    }
}

/// [`LINK_HEADER`]'s link, kept in connector `id`'s record when a request carries one.
pub fn remember_link(st: &mut crate::meta::ClusterState, id: &str, header: Option<&str>, now_ms: i64) -> crate::error::EsResult<()> {
    let Some(link) = header.and_then(|h| crate::json::parse(h.as_bytes()).ok().flatten()).as_ref().and_then(Link::parse) else { return Ok(()) };
    let mut rec = st.metadata.xpack.get(super::RECORDS, id).and_then(Value::as_object).cloned().unwrap_or_default();
    rec.insert(LINK.into(), obj! { "maker" => link.maker, "stream" => link.stream, "topic" => link.topic });
    crate::xpack::store::put(st, super::RECORDS, id, Value::Obj(rec), now_ms).map(|_| ())
}

/// Drops connector `id`'s link: it reads nothing until roll's API links it again.
pub fn forget_link(st: &mut crate::meta::ClusterState, id: &str, now_ms: i64) -> crate::error::EsResult<()> {
    // A roll Postgres link is the same kind of grant the cluster's owner didn't give.
    if let Some(Value::Obj(mut rec)) = st.metadata.xpack.get(super::RECORDS, id).cloned()
        && (rec.shift_remove(LINK).is_some() | rec.shift_remove(super::roll_postgres::LINK).is_some())
    {
        crate::xpack::store::put(st, super::RECORDS, id, Value::Obj(rec), now_ms)?;
    }
    Ok(())
}

/// Drops every connector's link (a branch's copy of its parent's: `crate::branch::mark_inherited`).
pub fn forget_links(st: &mut crate::meta::ClusterState, now_ms: i64) -> crate::error::EsResult<()> {
    let linked: Vec<String> = st.metadata.xpack.iter(super::RECORDS).filter(|(_, r)| r.get(LINK).is_some() || r.get(super::roll_postgres::LINK).is_some()).map(|(k, _)| k.clone()).collect();
    for id in linked {
        forget_link(st, &id, now_ms)?;
    }
    Ok(())
}

/// Connector `id`'s link, if roll's control plane made one.
pub fn link_of(st: &crate::meta::ClusterState, id: &str) -> Option<Link> {
    st.metadata.xpack.get(super::RECORDS, id)?.get(LINK).and_then(Link::parse)
}

/// A sleeping cluster's linked connector, as its control plane keeps it to know when to wake it.
#[derive(Clone, Debug)]
pub struct Wake {
    pub connector: String,
    pub link: Link,
    /// The stream's own cursor (`p.o,…`); `None` before its first read.
    pub cursor: Option<String>,
    pub start: Start,
    /// Its schedules' Quartz crons: when it looks again ([`next_look`]).
    pub crons: Vec<String>,
    /// When its schedule fires next (Unix ms; `0`: at once).
    pub due: i64,
}

/// The cluster's linked `roll_stream` connectors that a schedule runs, each still configured to
/// read what it was linked to: what a wake can be for.
pub fn wakes(cluster: &crate::cluster::Cluster, st: &crate::meta::ClusterState) -> Vec<Wake> {
    let mut out = Vec::new();
    for (id, c) in st.metadata.xpack.iter(super::CONNECTORS) {
        if super::str_of(c, "service_type") != SERVICE || !super::syncs_here(cluster, st, id, c) {
            continue;
        }
        let Some(link) = link_of(st, id) else { continue };
        let value = |k: &str| c.pointer(&["configuration", k, "value"]).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
        if value("stream") != Some(link.stream.as_str()) || value("topic") != Some(link.topic.as_str()) {
            continue;
        }
        let schedules = super::schedules(c);
        let due = schedules
            .iter()
            .filter_map(|(kind, cron)| match super::anchor(st, id, kind) {
                None => Some(0),
                Some(a) => super::next_fire(cron, a),
            })
            .min();
        let Some(due) = due else { continue };
        out.push(Wake {
            connector: id.clone(),
            link,
            cursor: c.pointer(&["sync_cursor", "cursor"]).and_then(Value::as_str).filter(|c| !c.is_empty()).map(str::to_string),
            start: if value("start") == Some("latest") { Start::Latest } else { Start::Earliest },
            crons: schedules.into_iter().map(|(_, cron)| cron).collect(),
            due,
        });
    }
    out
}

/// When a connector with schedules `crons` looks next after `after` (Unix ms).
pub fn next_look(crons: &[String], after: i64) -> Option<i64> {
    crons.iter().filter_map(|c| super::next_fire(c, after)).min()
}

/// A cursor's offsets by partition (`p.o,…`; anything else in it is skipped).
pub fn positions(cursor: Option<&str>) -> std::collections::BTreeMap<i32, i64> {
    cursor.iter().flat_map(|c| c.split(',')).filter_map(|x| x.split_once('.')).filter_map(|(p, o)| Some((p.parse().ok()?, o.parse().ok()?))).collect()
}

/// Whether a read from `cursor` would get records of a topic whose partitions stand at `ends`
/// (partition, log start, end): some partition ends past where the read starts it. That is the
/// cursor's offset, but never before the log start retention left; a partition the cursor doesn't
/// name from its log start; and with no cursor yet, where `start` says. A cursor past a
/// partition's end (a topic made again) or behind what retention dropped never counts by itself,
/// so a wake whose sync reads nothing isn't asked for again.
pub fn has_news(cursor: Option<&str>, start: Start, ends: &[(i32, i64, i64)]) -> bool {
    let at = positions(cursor);
    ends.iter().any(|&(p, log_start, end)| {
        let from = match at.get(&p) {
            Some(&o) => o.max(log_start),
            None if cursor.is_none() && start == Start::Latest => end,
            None => log_start,
        };
        end > from
    })
}

/// What a page's records become.
struct Planned {
    /// `_bulk` lines of the documents to index.
    body: String,
    /// Each indexed line's record, in body order.
    sent: Vec<usize>,
    /// Keys whose last record in the page has no value.
    deletes: Vec<String>,
    /// Records that go to the dead letter: (record, why).
    dead: Vec<(usize, String)>,
    bytes: u64,
}

/// One job: from the connector's cursor until it has caught up (or its slice is spent). The new
/// cursor.
pub async fn sync(cluster: &crate::cluster::Cluster, cid: &str, values: &super::config::Values, sink: &mut Sink<'_>, cursor: &Value) -> Result<Value, Stop> {
    let link = link_of(&cluster.state(), cid).ok_or_else(|| {
        Stop::Failed("this roll_stream connector wasn't linked through roll's API (POST /v1/search/clusters/{id}/connectors/roll-stream), which checks the right to read the stream".into())
    })?;
    // The configuration shows the link; one changed through the cluster's endpoint doesn't
    // redirect it.
    let (stream, topic) = (values.text("stream").unwrap_or_default(), values.text("topic").unwrap_or_default());
    if stream != link.stream || topic != link.topic {
        return Err(Stop::Failed("the connector's stream or topic changed since it was linked: link it again through roll's API".into()));
    }
    let Some(streams) = cluster.config.streams.clone() else { return Err(Stop::Failed("roll streams aren't reachable from this node".into())) };
    // A stream sync is no use of the cluster: it doesn't keep it awake (`Syncs::only_streams`).
    let syncs = &cluster.xpack.connector_syncs;
    syncs.streams.lock().insert(cid.to_string());
    syncs.yielding.store(false, std::sync::atomic::Ordering::SeqCst);
    let start = match values.text("start").as_deref() {
        Some("latest") => Start::Latest,
        _ => Start::Earliest,
    };
    let by_key = values.text("id_from").as_deref() == Some("key");
    let dead_index = format!("{}-dead-letter", sink.index);
    let mut position = cursor.get("cursor").and_then(Value::as_str).map(str::to_string);
    let began = Instant::now();
    // What this job reads at most: the slice, or the node's per-sync cap if that's lower.
    let cap = JOB_RECORDS.min(sink.max_docs);
    let mut read = 0u64;
    // Records asked for a page: halved while answers are too large, grown back as they fit.
    let mut limit = PAGE_RECORDS;
    loop {
        let room = (cap - read).min(limit as u64) as usize;
        let ask = Read { cursor: position.clone(), start, limit: room, max_bytes: PAGE_BYTES };
        let got = tokio::select! {
            r = streams.0.read(&link.maker, &link.stream, &link.topic, &ask) => r,
            s = sink.stopped() => return Err(s),
        };
        let batch = match got {
            Ok(b) => {
                limit = (limit * 2).min(PAGE_RECORDS);
                b
            }
            Err(Failure::TooLarge) if limit > 1 => {
                limit /= 2;
                continue;
            }
            Err(Failure::TooLarge) => tokio::select! {
                r = streams.0.oversized(&link.maker, &link.stream, &link.topic, &ask) => r.map_err(|e| read_failed(&link, &e))?,
                s = sink.stopped() => return Err(s),
            },
            Err(e) => return Err(read_failed(&link, &e)),
        };
        let bytes: u64 = batch.records.iter().map(|r| (r.value.as_ref().map_or(0, String::len) + r.key.as_ref().map_or(0, String::len)) as u64).sum();
        sink.read(bytes);
        if batch.records.is_empty() {
            // Caught up; the cursor may still have moved past what retention dropped.
            return Ok(obj! { "cursor" => if batch.cursor.is_empty() { position.map_or(Value::Null, Value::from) } else { batch.cursor.into() } });
        }
        read += batch.records.len() as u64;
        let mut plan = plan(sink, &batch.records, by_key)?;
        let refused = send(sink, &plan).await?;
        plan.dead.extend(refused);
        dead_letter(sink, &dead_index, &plan.dead, &batch.records, &link).await?;
        position = Some(batch.cursor.clone());
        commit(sink, cid, &batch.cursor).await?;
        sink.throttle().await;
        sink.check().await?;
        // Past its slice, or asked to let a cluster nobody uses sleep: the next job goes on.
        if read >= cap || began.elapsed() >= JOB_SLICE || cluster.xpack.connector_syncs.take_yield() {
            return Ok(obj! { "cursor" => batch.cursor });
        }
    }
}

fn read_failed(link: &Link, e: &Failure) -> Stop {
    Stop::Failed(format!("reading topic [{}] of stream [{}]: {}", link.topic, link.stream, e.message()))
}

/// A record's `_id`, or why it has none.
fn id_of(r: &Record, by_key: bool) -> Result<String, &'static str> {
    if !by_key {
        return Ok(format!("{}-{}", r.partition, r.offset));
    }
    match &r.key {
        // Its base64 could be another record's text key: never one `_id` for two keys.
        Some(_) if r.key_binary => Err("the key isn't UTF-8 text, so it can't be a document id (id_from: offset makes one per record)"),
        Some(k) if !k.is_empty() => Ok(k.clone()),
        _ => Err("the record has no key, and the connector takes `_id` from keys (id_from: key)"),
    }
}

fn plan(sink: &mut Sink<'_>, records: &[Record], by_key: bool) -> Result<Planned, Stop> {
    let mut p = Planned { body: String::new(), sent: Vec::new(), deletes: Vec::new(), dead: Vec::new(), bytes: 0 };
    // By key, the last record of each key in the page decides it (keys stay in one partition, in
    // order, so this is what applying them one by one would leave; after a topic gains
    // partitions a key's records may be in two, and the page's order decides).
    let mut last: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    if by_key {
        for (i, r) in records.iter().enumerate() {
            if let Some(k) = r.key.as_deref().filter(|k| !k.is_empty() && !r.key_binary) {
                last.insert(k, i);
            }
        }
    }
    let owned: Vec<String> = sink.rules.fields().into_iter().map(str::to_string).collect();
    let fields: Vec<&str> = owned.iter().map(String::as_str).collect();
    for (i, r) in records.iter().enumerate() {
        sink.count()?;
        if r.oversize {
            p.dead.push((i, format!("the record is larger than roll reads at once ({} MiB of JSON or more): not read", (PAGE_BYTES * 2 + (1 << 20)) >> 20)));
            continue;
        }
        let id = match id_of(r, by_key) {
            Ok(id) => id,
            Err(why) => {
                p.dead.push((i, why.into()));
                continue;
            }
        };
        if by_key && last.get(id.as_str()) != Some(&i) {
            continue;
        }
        let Some(value) = r.value.as_deref() else {
            if by_key {
                p.deletes.push(id);
            } else {
                sink.skip();
            }
            continue;
        };
        if r.binary {
            p.dead.push((i, "the value isn't UTF-8 text, so not a JSON object".into()));
            continue;
        }
        let source = match super::json_scan::one_object(value) {
            Ok(s) => s,
            Err(why) => {
                p.dead.push((i, why.to_string()));
                continue;
            }
        };
        let picked = if fields.is_empty() { Map::new() } else { super::rules::pick(&source, &fields) };
        if !sink.rules.includes(&picked) {
            continue;
        }
        let action = obj! { "index" => obj! { "_id" => id } }.to_json();
        p.body.push_str(&action);
        p.body.push('\n');
        p.body.push_str(&source);
        p.body.push('\n');
        p.bytes += source.len() as u64;
        p.sent.push(i);
    }
    Ok(p)
}

/// Whether a status is the cluster pushing back (429), or unable to take a write now (5xx).
fn pushed_back(status: i64) -> bool {
    status == 429 || status >= 500
}

/// One `_bulk` of `body` at `uri` (`only`: restricted to indexing into that index), sent again
/// after a backoff while the cluster pushes back, whole or on any item (by `_id` what went in is
/// only overwritten). Its items.
async fn bulk(sink: &mut Sink<'_>, uri: &str, body: &str, only: Option<&str>, what: &str) -> Result<Vec<Value>, Stop> {
    let first = sink.cluster.config.node_setting(BACKOFF_MS).and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0).unwrap_or(1_000);
    let mut wait = Duration::from_millis(first);
    let mut tries = 0;
    loop {
        let mut held = sink.reserve();
        held.add(body.len() as u64, "stream page").map_err(|e| Stop::Failed(format!("{what} [{}] failed: {}", sink.index, e.reason())))?;
        let call = internal::call_ndjson(sink.cluster, "POST", uri, body.to_string());
        let resp = match only {
            Some(i) => internal::index_only(i.to_string(), call).await,
            None => call.await,
        };
        drop(held);
        let items = match resp {
            Err(e) if pushed_back(e.status.into()) => None,
            Err(e) => return Err(Stop::Failed(format!("{what} [{}] failed: {}", sink.index, e.reason()))),
            // An item the cluster couldn't take now (429, or a shard's 5xx) is sent again, never
            // dead-lettered: only a refusal of the document itself is poison.
            Ok(r) => {
                let items = r.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                let held_back = items.iter().any(|i| ["index", "delete"].iter().any(|a| i.pointer(&[a, "status"]).and_then(Value::as_i64).is_some_and(pushed_back)));
                (!held_back).then_some(items)
            }
        };
        if let Some(items) = items {
            return Ok(items);
        }
        tries += 1;
        if tries > MAX_RETRIES {
            return Err(Stop::Failed(format!("[{}] kept refusing writes (429 or 5xx) after {MAX_RETRIES} tries: the cursor stays, and the next sync sends them again", sink.index)));
        }
        let n = sink.counters.metadata.get("backpressure_retries").and_then(Value::as_i64).unwrap_or(0) + 1;
        sink.counters.metadata.insert("backpressure_retries".into(), n.into());
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            s = sink.stopped() => return Err(s),
        }
        wait = (wait * 2).min(Duration::from_secs(30));
    }
}

/// Indexes a page's documents and deletes its tombstoned keys, each sent again while the cluster
/// pushes back. The records the cluster refused (to go to the dead letter), with why.
async fn send(sink: &mut Sink<'_>, plan: &Planned) -> Result<Vec<(usize, String)>, Stop> {
    let mut refused: Vec<(usize, String)> = Vec::new();
    if !plan.sent.is_empty() {
        let uri = match &sink.pipeline {
            Some(p) => format!("/{}/_bulk?pipeline={}", enc(&sink.index), enc(p)),
            None => format!("/{}/_bulk", enc(&sink.index)),
        };
        let index = sink.index.clone();
        let items = bulk(sink, &uri, &plan.body, Some(&index), "indexing into").await?;
        for (n, rec) in plan.sent.iter().enumerate() {
            let item = items.get(n);
            match item.and_then(|i| i.pointer(&["index", "status"])).and_then(Value::as_i64) {
                Some(s) if s < 300 => sink.counters.indexed += 1,
                _ => {
                    let why = item.and_then(|i| i.pointer(&["index", "error", "reason"])).and_then(Value::as_str).unwrap_or("the cluster didn't index it");
                    refused.push((*rec, why.to_string()));
                }
            }
        }
        sink.counters.volume += plan.bytes;
    }
    if !plan.deletes.is_empty() {
        // roll writes these lines itself (a key is a JSON string here), into the connector's index.
        let mut body = String::new();
        for id in &plan.deletes {
            body.push_str(&obj! { "delete" => obj! { "_index" => sink.index.clone(), "_id" => id.clone() } }.to_json());
            body.push('\n');
        }
        let uri = format!("/{}/_bulk", enc(&sink.index));
        let items = bulk(sink, &uri, &body, None, "deleting from").await?;
        let n = items.iter().filter(|i| i.pointer(&["delete", "status"]).and_then(Value::as_i64) == Some(200)).count();
        sink.counters.deleted += n as u64;
    }
    Ok(refused)
}

/// Writes a page's poison to `index` (the connector's dead letter), each by its partition and
/// offset so a page sent again overwrites its own. Fails the job when the dead letter itself
/// refuses: the cursor stays, nothing is lost.
async fn dead_letter(sink: &mut Sink<'_>, index: &str, dead: &[(usize, String)], records: &[Record], link: &Link) -> Result<(), Stop> {
    if dead.is_empty() {
        return Ok(());
    }
    let mut body = String::new();
    for (i, why) in dead {
        let r = &records[*i];
        let value = r.value.as_deref().map(|v| cut(v, DEAD_VALUE_MAX));
        let at = chrono::DateTime::from_timestamp_millis(r.timestamp).map_or(Value::Null, |t| Value::from(t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)));
        let doc = obj! {
            "@timestamp" => at, "stream" => link.stream.clone(), "topic" => link.topic.clone(),
            "partition" => r.partition, "offset" => r.offset, "key" => r.key.clone().map_or(Value::Null, Value::from),
            "value" => value.map_or(Value::Null, Value::from), "value_truncated" => r.value.as_ref().is_some_and(|v| v.len() > DEAD_VALUE_MAX),
            "key_encoding" => if r.key_binary { "base64" } else { "text" },
            "value_encoding" => if r.binary { "base64" } else { "text" }, "error" => capped(why.clone()),
        };
        body.push_str(&obj! { "index" => obj! { "_id" => format!("{}-{}", r.partition, r.offset) } }.to_json());
        body.push('\n');
        body.push_str(&doc.to_json());
        body.push('\n');
    }
    let resp = internal::index_only(index.to_string(), internal::call_ndjson(sink.cluster, "POST", &format!("/{}/_bulk", enc(index)), body))
        .await
        .map_err(|e| Stop::Failed(format!("writing to the dead letter [{index}] failed: {}", e.reason())))?;
    if resp.get("errors").and_then(Value::as_bool) == Some(true) {
        let why = resp.get("items").and_then(Value::as_array).and_then(|a| a.iter().find_map(|i| i.pointer(&["index", "error", "reason"]).and_then(Value::as_str))).unwrap_or("refused");
        return Err(Stop::Failed(format!("writing to the dead letter [{index}] failed: {why}")));
    }
    sink.counters.failed += dead.len() as u64;
    let n = sink.counters.metadata.get("dead_lettered_count").and_then(Value::as_i64).unwrap_or(0) + dead.len() as i64;
    sink.counters.metadata.insert("dead_lettered_count".into(), n.into());
    sink.counters.metadata.insert("dead_letter_index".into(), index.into());
    if let Some((i, why)) = dead.last() {
        let r = &records[*i];
        sink.counters.metadata.insert("last_dead_letter".into(), capped(format!("partition {} offset {}: {why}", r.partition, r.offset)).into());
    }
    Ok(())
}

/// `s` cut to at most `max` bytes on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut at = max;
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    &s[..at]
}

/// Moves the connector's cursor past a page whose documents are in (and its poison dead-lettered),
/// with the job's counts: what a restart or a takeover resumes from.
async fn commit(sink: &mut Sink<'_>, cid: &str, cursor: &str) -> Result<(), Stop> {
    let (cid, job, cursor) = (cid.to_string(), sink.job.clone(), cursor.to_string());
    let mut snapshot = Map::new();
    sink.counters.write(&mut snapshot);
    sink.cluster
        .update(move |st| {
            let now = crate::time::now_millis();
            // Only while this job is the one running: a canceled or suspended job's page is the
            // next job's to send again.
            if st.metadata.xpack.get(super::SYNC_JOBS, &job).and_then(|j| j.get("status")).and_then(Value::as_str) != Some("in_progress") {
                return Ok(());
            }
            if let Some(Value::Obj(mut c)) = st.metadata.xpack.get(super::CONNECTORS, &cid).cloned() {
                c.insert("sync_cursor".into(), obj! { "cursor" => cursor });
                crate::xpack::store::put(st, super::CONNECTORS, &cid, Value::Obj(c), now)?;
            }
            if let Some(Value::Obj(mut j)) = st.metadata.xpack.get(super::SYNC_JOBS, &job).cloned() {
                for (k, v) in snapshot {
                    j.insert(k, v);
                }
                j.insert("last_seen".into(), super::now_nanos_string().into());
                crate::xpack::store::put(st, super::SYNC_JOBS, &job, Value::Obj(j), now)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| Stop::Failed(format!("the connector's cursor can't be saved: {}", e.reason())))?;
    sink.beat = Instant::now();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Start, has_news};

    #[test]
    fn news_is_only_what_a_read_from_the_cursor_gets() {
        // Behind the end: news.
        assert!(has_news(Some("0.3,1.5"), Start::Earliest, &[(0, 0, 3), (1, 0, 6)]));
        assert!(!has_news(Some("0.3,1.5"), Start::Earliest, &[(0, 0, 3), (1, 0, 5)]));
        // Past the end (a topic made again under the name) or behind what retention dropped: none.
        assert!(!has_news(Some("0.90"), Start::Earliest, &[(0, 0, 5)]));
        assert!(!has_news(Some("0.2"), Start::Earliest, &[(0, 7, 7)]));
        // A partition the cursor doesn't name (the topic grew) reads from its start.
        assert!(has_news(Some("0.3"), Start::Earliest, &[(0, 0, 3), (1, 0, 1)]));
        // No cursor yet: from the start, or from the end for `latest`.
        assert!(has_news(None, Start::Earliest, &[(0, 0, 1)]));
        assert!(!has_news(None, Start::Latest, &[(0, 0, 1)]));
    }
}
