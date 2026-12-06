//! A roll stream's topic into a cluster's index: linking a `roll_stream` connector
//! (`search_es::xpack::entsearch::sync::stream`, docs/search/guides/roll-streams.md).
//!
//! `POST /v1/search/clusters/{id}/connectors/roll-stream` takes `write` on the cluster at the gate
//! and `read` on the stream here: a scoped token's own rules (`Grant::allows` on the stream), a
//! person as roll-access decides it for them now, the operator always. It records who linked it
//! as the connector's maker, and every page the connector reads asks roll-access again whether the
//! maker still reads the stream (rolld's [`RollStreams`]), so a revoked token or a person who left
//! the project stops it at once. The connector reads only the topic it was linked to.
//!
//! rolld installs roll streams ([`crate::Control::set_streams`]); without them a link is refused
//! and a connector's sync fails.

use crate::control::{Control, ControlError, Result};
use async_trait::async_trait;
use search_es::EsRequest;
use search_es::xpack::entsearch::sync::stream::{Batch, LINK_HEADER, Link, Read, Record, Start};
/// What rolld implements and returns (its crate doesn't name search-es).
pub use search_es::xpack::entsearch::sync::stream::{Failure, RollStreams};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

const OFF: &str = "roll streams aren't available on this node";

/// The node's roll streams: rolld's, once it installs them.
#[derive(Default)]
pub(crate) struct Hub {
    pub(crate) inner: OnceLock<Arc<dyn RollStreams>>,
}

impl Hub {
    fn get(&self) -> std::result::Result<&Arc<dyn RollStreams>, Failure> {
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
}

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
    /// The request's scoped token, asked about the stream itself.
    pub grant: Option<roll_auth::Grant>,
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

impl Control {
    /// Installs roll streams (rolld's), once.
    pub fn set_streams(&self, streams: Arc<dyn RollStreams>) {
        let _ = self.streams.inner.set(streams);
    }

    /// Links topic `b.topic` of stream `b.stream` to a new `roll_stream` connector of cluster `id`
    /// writing `b.index_name`, as `who` (who must read the stream), and starts its first sync. The
    /// connector as `GET _connector/{id}` shows it.
    pub async fn link_stream(&self, id: &str, who: Linker, b: NewLink) -> Result<Value> {
        let c = self.get(id).await?;
        let start = b.start.as_deref().unwrap_or("earliest");
        if !matches!(start, "earliest" | "latest") {
            return Err(invalid("[start] is earliest or latest"));
        }
        let id_from = b.id_from.as_deref().unwrap_or("offset");
        if !matches!(id_from, "offset" | "key") {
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
        let stream = self.streams.resolve(&b.stream, &b.topic).await.map_err(|e| match e {
            Failure::Refused(m) => ControlError::NotFound(m),
            Failure::Unavailable(m) => ControlError::Unavailable(m),
        })?;
        // The second resource: `read` on the stream, as the request's own token allows it and as
        // roll-access decides it for the maker now (what every read asks again).
        let resource = roll_auth::scope::Resource { product: "streams".into(), id: Some(stream.clone()), ..Default::default() };
        let token_reads = who.grant.as_ref().is_none_or(|g| g.allows(&resource, roll_auth::scope::Action::Read) == roll_auth::scope::Outcome::Allow);
        if !token_reads || !self.streams.reaches(&who.maker, &stream).await {
            return Err(ControlError::Forbidden(format!("reading stream [{}] needs read on it in roll streams", b.stream)));
        }
        let link = Link { maker: who.maker, stream: stream.clone(), topic: b.topic.clone() };
        let name = b.name.unwrap_or_else(|| format!("{} from {}", b.topic, b.stream));
        let path = format!("/_connector/{cid}");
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
        for req in steps {
            let resp = self.call_as_roll(&c, req, true).await;
            if resp.status >= 300 {
                let body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
                let why = body.pointer("/error/reason").and_then(Value::as_str).unwrap_or("refused").to_string();
                return Err(match resp.status {
                    400 => invalid(why),
                    404 => ControlError::NotFound(why),
                    409 => ControlError::Conflict(why),
                    _ => ControlError::Unavailable(why),
                });
            }
        }
        let resp = self.call_as_roll(&c, EsRequest::new("GET", &path), true).await;
        Ok(serde_json::from_slice(&resp.body).unwrap_or(Value::Null))
    }
}

/// Stream `stream`'s id (by id or name) when it has topic `topic` (rolld's: the broker's catalog).
pub type ResolveFn = Arc<dyn Fn(&str, &str) -> std::result::Result<String, Failure> + Send + Sync>;
/// Whether a maker may read stream `stream` now (rolld's: roll-access). Blocking.
pub type ReachesFn = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// roll streams read through their own records route (`GET /v1/streams/{s}/topics/{t}/records`)
/// on every product's routes, as roll's own in-process work (the operator, `crate::audit::InProcess`),
/// once `reaches` says the maker still reads the stream. On a fleet the route takes the read to
/// the stream's owner.
pub struct Routed {
    /// Every product's routes, no gate (set once rolld has built them).
    pub routes: Arc<OnceLock<axum::Router>>,
    pub resolve: ResolveFn,
    pub reaches: ReachesFn,
}

/// The most of a page's answer read: what the stream was asked to bound it by, with room for
/// JSON's quoting; never a length the answer states.
fn page_answer_max(max_bytes: usize) -> usize {
    max_bytes.saturating_mul(2) + (1 << 20)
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
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        if !RollStreams::reaches(self, maker, stream).await {
            return Err(Failure::Refused("whoever linked this connector may no longer read the stream".into()));
        }
        let router = self.routes.get().cloned().ok_or_else(|| Failure::Unavailable("roll is still starting".into()))?;
        let enc = |s: &str| urlencoding::encode(s).into_owned();
        let at = match &r.cursor {
            Some(c) => format!("cursor={}", enc(c)),
            None => format!("from={}", if r.start == Start::Latest { "latest" } else { "earliest" }),
        };
        let uri = format!("/v1/streams/{}/topics/{}/records?encoding=text&limit={}&max_bytes={}&{at}", enc(stream), enc(topic), r.limit, r.max_bytes);
        let mut req = axum::http::Request::get(uri).body(axum::body::Body::empty()).map_err(|e| Failure::Unavailable(e.to_string()))?;
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(crate::audit::InProcess);
        let resp = router.oneshot(req).await.map_err(|e| Failure::Unavailable(e.to_string()))?;
        let status = resp.status();
        let body = http_body_util::Limited::new(resp.into_body(), page_answer_max(r.max_bytes))
            .collect()
            .await
            .map_err(|e| Failure::Unavailable(format!("reading the stream's answer: {e}")))?
            .to_bytes();
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if !status.is_success() {
            let why = v["error"].as_str().unwrap_or("refused").to_string();
            return Err(match status.as_u16() {
                401 | 403 | 404 => Failure::Refused(why),
                _ => Failure::Unavailable(format!("{status}: {why}")),
            });
        }
        let text = |x: &Value| x.as_str().map(str::to_string);
        // Grown as records are read, never sized from a count the answer gives.
        let mut records = Vec::new();
        for x in v["records"].as_array().into_iter().flatten() {
            records.push(Record {
                partition: x["partition"].as_i64().unwrap_or(0) as i32,
                offset: x["offset"].as_i64().unwrap_or(0),
                timestamp: x["timestamp"].as_i64().unwrap_or(0),
                key: text(&x["key"]),
                value: text(&x["value"]),
                binary: x["value_encoding"].as_str() == Some("base64"),
            });
        }
        Ok(Batch { records, cursor: v["cursor"].as_str().unwrap_or_default().to_string() })
    }
}
