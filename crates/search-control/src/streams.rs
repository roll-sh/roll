//! A roll stream's topic into a cluster's index: linking a `roll_stream` connector
//! (`search_es::xpack::entsearch::sync::stream`, docs/search/guides/roll-streams.md).
//!
//! `POST /v1/search/clusters/{id}/connectors/roll-stream` takes `write` on the cluster at the gate
//! and `read` on the stream here, as roll-access decides the caller's own request to the stream's
//! records route (`Access::acting_may`: a token's rules with their project and the policy's agent
//! rules, a person's session as it is now; the operator always). A stream or topic that doesn't
//! exist is refused the same way as one the caller may not read, so linking tells nobody what other
//! tenants have. It records who linked it as the connector's maker, and every page the connector
//! reads asks roll-access again whether the maker still reads the stream, so a revoked token or a
//! person who left the project stops it at once. The connector reads only the topic it was linked
//! to.
//!
//! rolld installs roll streams ([`crate::Control::set_streams`]); without them a link is refused
//! and a connector's sync fails.

use crate::control::{Control, ControlError, Result, Woken};
use crate::store::StreamWakeRow;
use search_es::xpack::entsearch::sync::stream;
use async_trait::async_trait;
use futures::future::BoxFuture;
use search_es::EsRequest;
use search_es::xpack::entsearch::sync::stream::{Batch, LINK_HEADER, Link, Read, Record, Start, positions};
/// What rolld implements and returns (its crate doesn't name search-es).
pub use search_es::xpack::entsearch::sync::stream::{Failure, RollStreams};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

const OFF: &str = "roll streams aren't available on this node";

/// The node's roll streams: rolld's, once it installs them.
#[derive(Default)]
pub(crate) struct Hub {
    pub(crate) inner: OnceLock<Arc<Routed>>,
}

impl Hub {
    fn get(&self) -> std::result::Result<&Arc<Routed>, Failure> {
        self.inner.get().ok_or_else(|| Failure::Unavailable(OFF.into()))
    }
}

#[async_trait]
impl RollStreams for Hub {
    async fn resolve(&self, stream: &str, topic: &str) -> std::result::Result<String, Failure> {
        self.get()?.resolve(stream, topic).await
    }
    async fn reaches(&self, maker: &str, stream: &str) -> bool {
        match self.inner.get() {
            Some(s) => s.reaches(maker, stream).await,
            None => false,
        }
    }
    async fn read(&self, maker: &str, stream: &str, topic: &str, read: &Read) -> std::result::Result<Batch, Failure> {
        self.get()?.read(maker, stream, topic, read).await
    }
    async fn oversized(&self, maker: &str, stream: &str, topic: &str, read: &Read) -> std::result::Result<Batch, Failure> {
        self.get()?.oversized(maker, stream, topic, read).await
    }
}

/// Where a new link starts reading: `start`'s values (the first is the default).
pub const STARTS: [&str; 2] = ["earliest", "latest"];
/// What a document's `_id` comes from: `id_from`'s values (the first is the default).
pub const ID_FROM: [&str; 2] = ["offset", "key"];

/// A new link (`POST …/connectors/roll-stream`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewLink {
    /// The stream, by id or name.
    pub stream: String,
    pub topic: String,
    /// The index documents go to (made when missing): `content-<topic>` by default. Elastic's
    /// managed connectors write only `content-` indices, so another name is refused.
    #[serde(default)]
    pub index_name: Option<String>,
    /// The connector's id; generated when absent.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// `earliest` (default) or `latest`.
    #[serde(default)]
    pub start: Option<String>,
    /// `offset` (default) or `key`.
    #[serde(default)]
    pub id_from: Option<String>,
    /// How often it reads while the cluster is loaded (a Quartz cron); every minute by default.
    #[serde(default)]
    pub interval: Option<String>,
}

/// Who is linking, as the gate decided the request.
pub struct Linker {
    /// What the connector is kept as made by (`operator`, `usr_…`, `operator-token:<grant>`).
    pub maker: String,
    /// Who roll-access decides the read for (a grant's id, or a person's `usr_…` for their
    /// session), and whether an agent made the request; `None`: the operator's own.
    pub acting: Option<(String, bool)>,
}

fn invalid(m: impl Into<String>) -> ControlError {
    ControlError::Invalid(m.into())
}

/// A topic's name as part of an index name: lowercase, anything an index name can't hold a `-`.
fn index_part(topic: &str) -> String {
    topic.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '-' }).collect()
}

/// A connector id as Elasticsearch takes one in a path: letters, digits, `-` and `_`.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

/// The records route a link reads, as roll-access's catalogue names it.
pub fn records_path(stream: &str, topic: &str) -> String {
    format!("/v1/streams/{}/topics/{}/records", enc(stream), enc(topic))
}

impl Control {
    /// Installs roll streams (rolld's), once.
    pub fn set_streams(&self, streams: Arc<Routed>) {
        let _ = self.streams.inner.set(streams);
    }

    /// Links topic `b.topic` of stream `b.stream` to a new `roll_stream` connector of cluster `id`
    /// writing `b.index_name`, as `who` (who must read the stream), and starts its first sync. The
    /// connector as `GET _connector/{id}` shows it. Everything a request can get wrong is checked
    /// before anything is made; a later step the cluster refuses takes a new connector away again.
    pub async fn link_stream(&self, id: &str, who: Linker, b: NewLink) -> Result<Value> {
        let c = self.get(id).await?;
        let start = b.start.as_deref().unwrap_or(STARTS[0]);
        if !STARTS.contains(&start) {
            return Err(invalid("[start] is earliest or latest"));
        }
        let id_from = b.id_from.as_deref().unwrap_or(ID_FROM[0]);
        if !ID_FROM.contains(&id_from) {
            return Err(invalid("[id_from] is offset or key"));
        }
        if b.topic.is_empty() || b.stream.is_empty() {
            return Err(invalid("[stream] and [topic] are required"));
        }
        let index_name = b.index_name.filter(|i| !i.is_empty()).unwrap_or_else(|| format!("content-{}", index_part(&b.topic)));
        let cid = match b.id {
            Some(i) if valid_id(&i) => i,
            Some(_) => return Err(invalid("[id] is 1 to 128 letters, digits, - or _")),
            None => format!("stream-{}", crate::control::new_id().trim_start_matches("srch_").to_ascii_lowercase()),
        };
        let interval = b.interval.unwrap_or_else(|| "0 * * * * ?".into());
        if !search_es::xpack::watcher::schedule::valid_cron(&interval) {
            return Err(invalid(format!("[interval] isn't a Quartz cron expression: [{interval}]")));
        }
        // The second resource: `read` on the stream, as roll-access decides the caller's own read
        // of it now, and for the maker (what every page asks again). A stream or topic that isn't
        // there answers the same as one they may not read.
        let refused = || ControlError::Forbidden(format!("stream [{}] has no topic [{}] you may read", b.stream, b.topic));
        let hub = self.streams.get().map_err(|e| ControlError::Unavailable(e.message().to_string()))?;
        let stream = match hub.resolve(&b.stream, &b.topic).await {
            Ok(s) => s,
            Err(Failure::Unavailable(m)) => return Err(ControlError::Unavailable(m)),
            Err(_) => return Err(refused()),
        };
        if !hub.may_link(who.acting.as_ref(), &stream, &b.topic).await || !hub.reaches(&who.maker, &stream).await {
            return Err(refused());
        }
        let link = Link { maker: who.maker, stream: stream.clone(), topic: b.topic.clone() };
        let name = b.name.unwrap_or_else(|| format!("{} from {}", b.topic, b.stream));
        let path = format!("/_connector/{cid}");
        let existed = self.call_as_roll(&c, EsRequest::new("GET", &path), true).await.status < 300;
        let call = |method: &str, uri: String, body: Value, link: Option<&Link>| {
            let mut req = EsRequest::json(method, &uri, bytes::Bytes::from(body.to_string()));
            if let Some(l) = link {
                req.headers.push((LINK_HEADER.into(), l.to_json()));
            }
            req
        };
        let steps = [
            call("PUT", path.clone(), json!({ "index_name": index_name, "name": name, "service_type": search_es::xpack::entsearch::sync::stream::SERVICE, "is_native": true }), Some(&link)),
            call("PUT", format!("{path}/_configuration"), json!({ "values": { "stream": stream, "topic": b.topic, "start": start, "id_from": id_from } }), None),
            call("PUT", format!("{path}/_scheduling"), json!({ "scheduling": { "incremental": { "enabled": true, "interval": interval } } }), None),
            call("POST", "/_connector/_sync_job".into(), json!({ "id": cid, "job_type": "incremental", "trigger_method": "on_demand" }), None),
        ];
        // As roll, past `call_any`'s strip of the headers only roll says: the link is one.
        for (i, req) in steps.into_iter().enumerate() {
            let resp = self.call_as_roll(&c, req, true).await;
            if resp.status < 300 {
                continue;
            }
            // A connector this link made goes again rather than stay half made.
            if i > 0 && !existed {
                let _ = self.call_as_roll(&c, EsRequest::new("DELETE", &format!("{path}?hard=true&delete_sync_jobs=true")), true).await;
            }
            let body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
            let why = body.pointer("/error/reason").and_then(Value::as_str).unwrap_or("refused").to_string();
            return Err(match resp.status {
                400 => invalid(why),
                404 => ControlError::NotFound(why),
                409 => ControlError::Conflict(why),
                _ => ControlError::Unavailable(why),
            });
        }
        let resp = self.call_as_roll(&c, EsRequest::new("GET", &path), true).await;
        Ok(serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
    }
}

/// The ends (`p:end,…`) a wake was for.
fn ends_key(ends: &[(i32, i64, i64)]) -> String {
    let mut e: Vec<(i32, i64)> = ends.iter().map(|&(p, _, end)| (p, end)).collect();
    e.sort_unstable();
    e.iter().map(|(p, end)| format!("{p}:{end}")).collect::<Vec<_>>().join(",")
}

impl Control {
    /// The first step of a stream wake row's backoff, and the shortest time between its looks (ms).
    fn stream_look_ms(&self) -> i64 {
        self.cfg.stream_wake_look.as_millis().min(i64::MAX as u128) as i64
    }

    /// As cluster `cluster` unloads: keeps its linked `roll_stream` connectors (link, cursor, when
    /// their schedule fires next) in the catalog, so [`Self::wake_for_streams`] knows when it has
    /// something to read.
    pub(crate) async fn note_stream_wakes(&self, cluster: &search_es::cluster::Cluster, st: &search_es::meta::ClusterState) {
        let Ok(c) = self.get(&cluster.name).await else { return };
        let rows: Vec<StreamWakeRow> = stream::wakes(cluster, st)
            .into_iter()
            .map(|w| StreamWakeRow {
                connector: w.connector,
                stream: w.link.stream,
                topic: w.link.topic,
                maker: w.link.maker,
                cursor: w.cursor.unwrap_or_default(),
                start: if w.start == Start::Latest { "latest" } else { "earliest" }.into(),
                crons: serde_json::to_string(&w.crons).unwrap_or_else(|_| "[]".into()),
                due_at: Some(w.due),
                woke_for: None,
                fails: 0,
            })
            .collect();
        if let Err(e) = self.store.put_stream_wakes(&c.id, &rows, crate::meter::now_ms(), self.stream_look_ms()).await {
            tracing::warn!(cluster = c.name, error = %e, "recording a search cluster's stream connectors failed");
        }
    }

    /// Cluster `name` loaded: its scheduler runs its stream connectors itself.
    pub(crate) async fn pause_stream_wakes(&self, name: &str) {
        let Ok(c) = self.get(name).await else { return };
        if let Err(e) = self.store.pause_stream_wakes(&c.id).await {
            tracing::warn!(cluster = name, error = %e, "pausing a search cluster's stream wakes failed");
        }
    }

    /// Wakes a sleeping cluster when a linked topic has records past its connector's cursor, as the
    /// connector's schedule fires (every `job_wake_interval`, with the other background jobs; a
    /// row is looked at once a `stream_wake_look` at most, whatever its schedule). Each due row asks
    /// roll streams where the topic's partitions end (its offsets route: open logs and the chunk
    /// index, no partition opened) as the connector's maker, and wakes the cluster only when a read
    /// from the cursor would get records ([`stream::has_news`]) and the same ends didn't wake it
    /// before with its cursor still unmoved, so a sync that reads nothing (a cursor past the end,
    /// records retention dropped) never wakes it in a loop. A look refused (the maker lost read,
    /// the stream or topic is gone) and a wake that left the cursor where it was back the row off,
    /// doubling to an hour. The wake is an ordinary load, billed as loaded time; the cluster
    /// sleeps again after its idle timeout (stream syncs aren't use).
    pub(crate) async fn wake_for_streams(&self) {
        let now = crate::meter::now_ms();
        let due = match self.store.due_stream_wakes(now).await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(error = %e, "listing due stream connectors of sleeping search clusters failed");
                return;
            }
        };
        let Ok(hub) = self.streams.get() else { return };
        let look = self.stream_look_ms();
        let mut by_cluster: BTreeMap<String, Vec<StreamWakeRow>> = BTreeMap::new();
        for (id, row) in due {
            by_cluster.entry(id).or_default().push(row);
        }
        for (id, rows) in by_cluster {
            let c = match self.get(&id).await {
                Ok(c) => c,
                // Gone: its rows go with it.
                Err(ControlError::NotFound(_)) => {
                    let _ = self.store.delete_stream_wakes(&id).await;
                    continue;
                }
                Err(_) => continue,
            };
            // Another node's to wake: that node looks at its rows.
            if !self.wakes_here(&c.name) {
                continue;
            }
            // Loaded, being deleted or at its cap: looked at again later, never in the way of
            // other clusters' rows.
            if !self.may_wake(&c) {
                for r in &rows {
                    let _ = self.store.set_stream_wake(&c.id, &r.connector, Some(now.saturating_add(look)), r.woke_for.as_deref(), r.fails).await;
                }
                continue;
            }
            let mut news = Vec::new();
            for r in &rows {
                let crons: Vec<String> = serde_json::from_str(&r.crons).unwrap_or_default();
                let later = stream::next_look(&crons, now).unwrap_or(now).max(now.saturating_add(look));
                let start = if r.start == "latest" { Start::Latest } else { Start::Earliest };
                let cursor = Some(r.cursor.as_str()).filter(|c| !c.is_empty());
                let (found, fails) = match hub.ends(&r.maker, &r.stream, &r.topic).await {
                    Ok(ends) if stream::has_news(cursor, start, &ends) => (Some(ends_key(&ends)).filter(|k| r.woke_for.as_deref() != Some(k.as_str())), r.fails),
                    Ok(_) => (None, r.fails),
                    // Refused until someone links it again: later and later.
                    Err(Failure::Refused(_)) => (None, r.fails + 1),
                    Err(e) => {
                        tracing::debug!(cluster = c.name, connector = r.connector, error = e.message(), "reading a linked topic's end offsets failed");
                        (None, r.fails)
                    }
                };
                match found {
                    Some(k) => news.push((r, k)),
                    None => {
                        let at = if fails > r.fails { later.max(now.saturating_add(crate::store::stream_wake_backoff(look, fails))) } else { later };
                        let _ = self.store.set_stream_wake(&c.id, &r.connector, Some(at), r.woke_for.as_deref(), fails).await;
                    }
                }
            }
            if news.is_empty() {
                continue;
            }
            // Recorded before the load (which pauses the rows): the same ends never wake it again
            // unless its cursor moves, and a wake that doesn't move it backs the row off at unload.
            for (r, k) in &news {
                let _ = self.store.set_stream_wake(&c.id, &r.connector, None, Some(k.as_str()), r.fails).await;
            }
            let again = match self.wake_for_jobs(&c).await {
                Woken::Loaded => continue,
                Woken::NotNow => now,
                Woken::Failed => now.saturating_add(look),
            };
            for (r, _) in &news {
                let _ = self.store.set_stream_wake(&c.id, &r.connector, Some(again), r.woke_for.as_deref(), r.fails).await;
            }
        }
    }
}

/// Stream `stream`'s id (by id or name) when it has topic `topic` (rolld's: the broker's catalog).
pub type ResolveFn = Arc<dyn Fn(&str, &str) -> std::result::Result<String, Failure> + Send + Sync>;
/// Whether a maker may read stream `stream` now (rolld's: roll-access). Blocking.
pub type ReachesFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;
/// Whether roll-access would let `acting` (a grant's id or a person's `usr_…`; `true`: an agent's
/// call) make `GET path` now, as the gate decides it (rolld's: `Access::acting_may`).
pub type MayLinkFn = Arc<dyn Fn(String, bool, String) -> BoxFuture<'static, bool> + Send + Sync>;

/// roll streams read through their own records route (`GET /v1/streams/{s}/topics/{t}/records`)
/// on every product's routes, as roll's own in-process work (the operator, `crate::audit::InProcess`),
/// once `reaches` says the maker still reads the stream. On a fleet the route takes the read to
/// the stream's owner.
pub struct Routed {
    /// Every product's routes, no gate (set once rolld has built them).
    pub routes: Arc<OnceLock<axum::Router>>,
    pub resolve: ResolveFn,
    pub reaches: ReachesFn,
    pub may_link: MayLinkFn,
}

/// The most of a page's answer read: what the stream was asked to bound it by, with room for
/// JSON's quoting; never a length the answer states. Past it, [`Failure::TooLarge`].
fn page_answer_max(max_bytes: usize) -> usize {
    max_bytes.saturating_mul(2) + (1 << 20)
}

/// A page of the records route, its keys and values as the stream wrote them out.
#[derive(Deserialize)]
struct Page<'a> {
    #[serde(borrow, default)]
    records: Vec<Rec<'a>>,
    #[serde(default)]
    cursor: String,
}

#[derive(Deserialize)]
struct Rec<'a> {
    partition: i32,
    offset: i64,
    #[serde(default)]
    timestamp: i64,
    #[serde(borrow, default)]
    key: Option<&'a RawValue>,
    #[serde(default)]
    key_encoding: Option<String>,
    #[serde(borrow, default)]
    value: Option<&'a RawValue>,
    #[serde(default)]
    value_encoding: Option<String>,
}

/// A key or value of `encoding=auto` as text: a JSON object or array as the stream wrote it out,
/// a string as its text (base64 when the stream says so), nothing for `null`.
fn text_of(raw: Option<&RawValue>) -> Option<String> {
    let raw = raw?.get();
    match raw.as_bytes().first() {
        Some(b'"') => serde_json::from_str::<String>(raw).ok(),
        Some(b'n') if raw == "null" => None,
        _ => Some(raw.to_string()),
    }
}

impl Routed {
    /// The route's answer to `uri` as roll's own in-process call, read up to `max` bytes.
    async fn get(&self, uri: String, max: usize) -> std::result::Result<(u16, bytes::Bytes), Failure> {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let router = self.routes.get().cloned().ok_or_else(|| Failure::Unavailable("roll is still starting".into()))?;
        let mut req = axum::http::Request::get(uri).body(axum::body::Body::empty()).map_err(|e| Failure::Unavailable(e.to_string()))?;
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(crate::audit::InProcess);
        let Ok(resp) = router.oneshot(req).await;
        let status = resp.status().as_u16();
        let body = http_body_util::Limited::new(resp.into_body(), max).collect().await.map_err(|e| {
            if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() { Failure::TooLarge } else { Failure::Unavailable(format!("reading the stream's answer: {e}")) }
        })?;
        Ok((status, body.to_bytes()))
    }

    fn refusal(status: u16, body: &[u8]) -> Failure {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let why = v["error"].as_str().unwrap_or("refused").to_string();
        match status {
            401 | 403 | 404 => Failure::Refused(why),
            _ => Failure::Unavailable(format!("{status}: {why}")),
        }
    }

    /// Where each partition of `topic` stands, (partition, log start, end), from roll streams'
    /// offsets route (`GET /v1/streams/{s}/topics/{t}/offsets`: open logs and the chunk index, no
    /// partition opened; on a fleet, on the stream's owner), once `reaches` says `maker` still reads
    /// the stream.
    pub async fn ends(&self, maker: &str, stream: &str, topic: &str) -> std::result::Result<Vec<(i32, i64, i64)>, Failure> {
        if !RollStreams::reaches(self, maker, stream).await {
            return Err(Failure::Refused("whoever linked this connector may no longer read the stream".into()));
        }
        let (status, body) = self.get(format!("/v1/streams/{}/topics/{}/offsets", enc(stream), enc(topic)), 1 << 20).await?;
        if !(200..300).contains(&status) {
            return Err(Self::refusal(status, &body));
        }
        let v: Value = serde_json::from_slice(&body).map_err(|e| Failure::Unavailable(format!("the stream's answer doesn't parse: {e}")))?;
        let mut out = Vec::new();
        for p in v["partitions"].as_array().into_iter().flatten() {
            let (Some(n), Some(start), Some(end)) = (p["partition"].as_i64(), p["log_start_offset"].as_i64(), p["end_offset"].as_i64()) else { continue };
            out.push((n as i32, start, end));
        }
        Ok(out)
    }

    /// Whether `acting` may read `topic` of `stream` through its records route now (the
    /// operator's own request: always).
    pub async fn may_link(&self, acting: Option<&(String, bool)>, stream: &str, topic: &str) -> bool {
        match acting {
            None => true,
            Some((who, agent)) => (self.may_link)(who.clone(), *agent, records_path(stream, topic)).await,
        }
    }
}

#[async_trait]
impl RollStreams for Routed {
    async fn resolve(&self, stream: &str, topic: &str) -> std::result::Result<String, Failure> {
        (self.resolve)(stream, topic)
    }

    async fn reaches(&self, maker: &str, stream: &str) -> bool {
        let (f, maker, stream) = (self.reaches.clone(), maker.to_string(), stream.to_string());
        tokio::task::spawn_blocking(move || f(&maker, &stream)).await.unwrap_or(false)
    }

    async fn read(&self, maker: &str, stream: &str, topic: &str, r: &Read) -> std::result::Result<Batch, Failure> {
        if !RollStreams::reaches(self, maker, stream).await {
            return Err(Failure::Refused("whoever linked this connector may no longer read the stream".into()));
        }
        let at = match &r.cursor {
            Some(c) => format!("cursor={}", enc(c)),
            None => format!("from={}", if r.start == Start::Latest { "latest" } else { "earliest" }),
        };
        // `auto`: objects and arrays as written, text as text, anything else as base64 (said so).
        let uri = format!("{}?encoding=auto&limit={}&max_bytes={}&{at}", records_path(stream, topic), r.limit, r.max_bytes);
        let (status, body) = self.get(uri, page_answer_max(r.max_bytes)).await?;
        if !(200..300).contains(&status) {
            return Err(Self::refusal(status, &body));
        }
        let page: Page = serde_json::from_slice(&body).map_err(|e| Failure::Unavailable(format!("the stream's answer doesn't parse: {e}")))?;
        // Grown as records are read, never sized from a count the answer gives.
        let mut records = Vec::new();
        for x in page.records {
            records.push(Record {
                partition: x.partition,
                offset: x.offset,
                timestamp: x.timestamp,
                key: text_of(x.key),
                key_binary: x.key_encoding.as_deref() == Some("base64"),
                value: text_of(x.value),
                binary: x.value_encoding.as_deref() == Some("base64"),
                oversize: false,
            });
        }
        Ok(Batch { records, cursor: page.cursor })
    }

    /// The first record past `r.cursor` that no answer can hold, found partition by partition: a
    /// batch of it alone (`oversize`, no key or value) and the cursor just past it.
    async fn oversized(&self, maker: &str, stream: &str, topic: &str, r: &Read) -> std::result::Result<Batch, Failure> {
        if !RollStreams::reaches(self, maker, stream).await {
            return Err(Failure::Refused("whoever linked this connector may no longer read the stream".into()));
        }
        let (status, body) = self.get(format!("/v1/streams/{}/topics/{}", enc(stream), enc(topic)), 4 << 20).await?;
        if !(200..300).contains(&status) {
            return Err(Self::refusal(status, &body));
        }
        let view: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let given = positions(r.cursor.as_deref());
        // Where each partition stands: the cursor's, else where a read with this cursor starts it.
        let mut at = BTreeMap::new();
        let mut ends = BTreeMap::new();
        for p in view["partitions"].as_array().into_iter().flatten() {
            let Some(n) = p["partition"].as_i64().map(|n| n as i32) else { continue };
            let (start, end) = (p["log_start_offset"].as_i64().unwrap_or(0), p["last_stable_offset"].as_i64().unwrap_or(0));
            let from = match given.get(&n) {
                Some(o) => *o,
                None if r.cursor.is_none() && r.start == Start::Latest => end,
                None => start,
            };
            at.insert(n, from.max(start));
            ends.insert(n, end);
        }
        for (&p, &o) in &at {
            if o >= ends.get(&p).copied().unwrap_or(0) {
                continue;
            }
            let uri = format!("/v1/streams/{}/topics/{}/partitions/{p}/records?encoding=auto&limit=1&max_bytes={}&offset={o}", enc(stream), enc(topic), r.max_bytes);
            if let Err(Failure::TooLarge) = self.get(uri, page_answer_max(r.max_bytes)).await {
                let mut next = at.clone();
                next.insert(p, o + 1);
                let cursor = next.iter().map(|(p, o)| format!("{p}.{o}")).collect::<Vec<_>>().join(",");
                let record = Record { partition: p, offset: o, timestamp: 0, key: None, key_binary: false, value: None, binary: false, oversize: true };
                return Ok(Batch { records: vec![record], cursor });
            }
        }
        // None of them is past the limit now: nothing skipped, the next read tries again.
        Ok(Batch { records: Vec::new(), cursor: r.cursor.clone().unwrap_or_default() })
    }
}
