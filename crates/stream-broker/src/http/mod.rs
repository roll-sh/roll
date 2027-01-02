//! The HTTP API.
//!
//! - Control plane (`/v1/streams`): streams, topics, API keys, groups and usage, for the
//!   dashboard and CLI.
//! - Data plane: produce and consume without a Kafka connection — one request per batch,
//!   stateless cursors, server-managed consumer groups with partition leases, and SSE tailing.
//!   It reads and writes the same log as the Kafka listener.
//! - Confluent REST v3 (`/kafka/v3`) for tools that already speak it.

mod confluent;
mod data;
mod leases;
pub mod time;

use crate::auth;
use crate::broker::{Broker, Stream, Topic};
use crate::error::KafkaError;
use crate::ids::now;
use crate::names::NotAsked;
use crate::store::{Credential, Settings};
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Api {
    pub b: Arc<Broker>,
    leases: leases::Leases,
    /// Sticky partition choice for keyless HTTP records.
    rr: AtomicUsize,
}

type S = State<Arc<Api>>;

/// Produce one record to a topic from inside the process (roll storage's event notifications),
/// exactly as the HTTP data plane does: a keyed record goes to its key's partition, and this
/// returns once it's durable. On the fleet it runs on the stream's owner.
pub async fn produce_one(b: &Arc<Broker>, stream: &Arc<Stream>, topic: &Arc<Topic>, key: Option<bytes::Bytes>, value: bytes::Bytes, headers: Vec<(String, bytes::Bytes)>, timeout: std::time::Duration) -> Result<(), String> {
    let one = OneRecord { key: key.map(|k| B64.encode(k)), value: B64.encode(&value), headers: headers.into_iter().map(|(k, v)| (k, B64.encode(v))).collect(), timeout_ms: timeout.as_millis() as u64 };
    let Some(fleet) = &b.fleet else { return produce_here(b, stream, topic, one).await };
    let uri = format!("/internal/streams/{}/topics/{}/record", stream.id, topic.name);
    let body = serde_json::to_vec(&one).map_err(|e| e.to_string())?;
    let req = axum::http::Request::post(uri).extension(roll_cluster::Own).header(header::CONTENT_TYPE, "application/json").body(axum::body::Body::from(body)).map_err(|e| e.to_string())?;
    let (b2, s2, t2) = (b.clone(), stream.clone(), topic.clone());
    let resp = fleet
        .cluster
        .dispatch(&crate::fleet::key(&stream.id), req, move |_, guard| async move {
            if !b2.wait_serving(&s2, &guard, std::time::Instant::now() + crate::fleet::RIDE_OUT).await {
                return roll_cluster::unavailable(std::time::Duration::from_millis(500));
            }
            match produce_here(&b2, &s2, &t2, one).await {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
            }
        })
        .await;
    if resp.status().is_success() {
        return Ok(());
    }
    let status = resp.status();
    let text = axum::body::to_bytes(resp.into_body(), 64 << 10).await.unwrap_or_default();
    Err(format!("{status}: {}", String::from_utf8_lossy(&text).trim()))
}

/// One record for [`produce_one`], as it crosses to the stream's owner.
#[derive(serde::Serialize, Deserialize)]
struct OneRecord {
    key: Option<String>,
    value: String,
    headers: Vec<(String, String)>,
    timeout_ms: u64,
}

async fn produce_here(b: &Arc<Broker>, stream: &Arc<Stream>, topic: &Arc<Topic>, one: OneRecord) -> Result<(), String> {
    let bytes = |s: &str| B64.decode(s).map(bytes::Bytes::from).map_err(|e| e.to_string());
    let key = one.key.as_deref().map(bytes).transpose()?;
    let headers = one.headers.iter().map(|(k, v)| Ok((k.clone(), Some(bytes(v)?)))).collect::<Result<Vec<_>, String>>()?;
    let api = Api { b: b.clone(), leases: leases::Leases::default(), rr: AtomicUsize::new(0) };
    let record = stream_log::batch::NewRecord { key, value: Some(bytes(&one.value)?), headers, timestamp: None };
    let timeout = std::time::Duration::from_millis(one.timeout_ms);
    let out = data::produce_records(&api, stream, topic, vec![data::Incoming { partition: None, record }], data::Acks::All, timeout).await;
    match out.into_iter().next() {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.message),
        None => Err("nothing was produced".into()),
    }
}

/// `POST /internal/streams/{s}/topics/{t}/record`: [`produce_one`] from another node (signed).
async fn internal_record(State(api): S, Path((s, t)): Path<(String, String)>, Json(one): Json<OneRecord>) -> Response {
    let stream = match stream_of(&api, &s) {
        Ok(stream) => stream,
        Err(e) => return e.into_response(),
    };
    let Some(topic) = stream.topic(&t) else { return ApiError::not_found(format!("topic {t} not found")).into_response() };
    match produce_here(&api.b, &stream, &topic, one).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

/// The stream a request is about, for routing it to the stream's owner: `/v1/streams/{s}/…`,
/// `/kafka/v3/clusters/{cluster id}/…` and the internal routes. `None` for everything else
/// (listing and creating streams run anywhere) and for streams that don't exist (their 404).
///
/// With a key (`key`) it's the key's own stream, whichever the path names: the handler refuses
/// another's.
fn routed_stream(b: &Broker, path: &str, key: Option<&Credential>) -> Option<Arc<Stream>> {
    let mut parts = path.trim_start_matches('/').split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("v1" | "internal"), Some("streams"), Some(s)) if !s.is_empty() => match key {
            Some(k) => b.stream(&k.stream_id),
            None => b.find_stream(s),
        },
        (Some("kafka"), Some("v3"), Some("clusters")) => {
            let c = parts.next().filter(|c| !c.is_empty())?;
            if let Some(k) = key {
                return b.stream(&k.stream_id);
            }
            let found = |b: &Broker| b.streams().into_iter().find(|s| s.cluster_id == c);
            found(b).or_else(|| b.refresh_streams().ok().and_then(|_| found(b))).or_else(|| b.find_stream(c))
        }
        _ => None,
    }
}

/// The data plane's callers show their key first: before their stream is looked for or opened, and before a body is read.
async fn key_first(State(api): S, mut req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let (operator, auth) = (roll_auth::Operator::on(req.extensions()), req.headers().get(header::AUTHORIZATION).cloned());
    match principal(&api, operator, auth, client(&req)).await {
        Ok(Some(cred)) => _ = req.extensions_mut().insert(Key(Arc::new(cred))),
        Ok(None) => {}
        Err(e) if req.uri().path().starts_with("/kafka/") => return confluent::V3Error(e).into_response(),
        Err(e) => return e.into_response(),
    }
    next.run(req).await
}

/// The fleet: run a request about a stream on the stream's owner (forwarded there if that's
/// another node; riding out a move), holding the stream's lease until the answer is sent.
async fn route_to_owner(State(api): S, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let Some(fleet) = &api.b.fleet else { return next.run(req).await };
    let key = req.extensions().get::<Key>().map(|k| &*k.0);
    let Some(stream) = routed_stream(&api.b, req.uri().path(), key) else { return next.run(req).await };
    let b = api.b.clone();
    fleet
        .cluster
        .dispatch_waiting_with(&crate::fleet::key(&stream.id), req, move |req, guard| async move {
            if !b.wait_serving(&stream, &guard, std::time::Instant::now() + crate::fleet::RIDE_OUT).await {
                return roll_cluster::unavailable(std::time::Duration::from_millis(500));
            }
            let lease = crate::fleet::Lease::new(guard, stream);
            held(roll_cluster::ran(next.run(req).await), lease)
        })
        .await
}

/// Keep `lease` until the body is sent. A streamed body (server-sent events, a long read) ends
/// when the stream starts moving, and the client reconnects to the new owner.
fn held(resp: Response, lease: crate::fleet::Lease) -> Response {
    use futures::StreamExt;
    use http_body::Body as _;
    let (parts, body) = resp.into_parts();
    let streamed = body.size_hint().exact().is_none();
    let ending = lease.guard.ending();
    let data = body.into_data_stream();
    let data = match streamed {
        true => data.take_until(ending).boxed(),
        false => data.boxed(),
    };
    let data = data.map(move |chunk| {
        let _ = &lease;
        chunk
    });
    Response::from_parts(parts, axum::body::Body::from_stream(data))
}

pub fn router(b: Arc<Broker>) -> Router {
    let api = Arc::new(Api { b, leases: leases::Leases::default(), rr: AtomicUsize::new(0) });
    let fleet = api.b.fleet.as_ref().map(|f| f.cluster.clone());
    let control = Router::new()
        .route("/v1/kafka", get(info))
        .route("/v1/streams", get(list_streams).post(create_stream))
        .route("/v1/streams/{s}", get(get_stream).patch(update_stream).delete(delete_stream))
        .route("/v1/streams/{s}/branches", post(branch_stream))
        .route("/v1/streams/{s}/keys", get(list_keys).post(create_key))
        .route("/v1/streams/{s}/keys/{username}", delete(delete_key))
        .route("/v1/streams/{s}/topics", get(list_topics).post(create_topic))
        .route("/v1/streams/{s}/topics/{t}", get(get_topic).patch(update_topic).delete(delete_topic))
        .route("/v1/streams/{s}/topics/{t}/offsets", get(topic_offsets))
        .route("/v1/streams/{s}/groups", get(list_groups))
        .route("/v1/streams/{s}/groups/{g}", get(get_group).delete(delete_group))
        .route("/v1/streams/{s}/groups/{g}/reset", post(reset_group))
        .route("/v1/streams/{s}/usage", get(usage));
    let data = data::routes().merge(confluent::routes());
    let key_first = axum::middleware::from_fn_with_state(api.clone(), key_first);
    let Some(cluster) = fleet else { return control.merge(data.route_layer(key_first)).with_state(api) };
    let to_owner = axum::middleware::from_fn_with_state(api.clone(), route_to_owner);
    let internal = Router::new()
        .route("/internal/streams/{s}/topics/{t}/record", post(internal_record))
        .route_layer(to_owner.clone())
        // (Before its stream is looked for or opened.)
        .route_layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::require_signed));
    control
        .layer(to_owner.clone())
        .merge(internal)
        .merge(data.route_layer(to_owner).route_layer(key_first))
        .layer(axum::middleware::from_fn_with_state(cluster, roll_cluster::accept_forwarded))
        .with_state(api)
}

// ── errors ──

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub extra: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        Self { status, code: code.into(), message: message.into(), extra: None }
    }
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "conflict", message)
    }
    pub fn with(mut self, extra: Value) -> Self {
        self.extra = Some(extra);
        self
    }
}

/// `UnknownTopicOrPartition` → `unknown_topic_or_partition`.
pub fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

impl From<KafkaError> for ApiError {
    fn from(e: KafkaError) -> Self {
        let status = StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::BAD_REQUEST);
        Self::new(status, &snake(&format!("{:?}", e.code)), e.message())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message, "code": self.code });
        if let (Some(Value::Object(extra)), Value::Object(m)) = (self.extra, &mut body) {
            m.extend(extra);
        }
        let mut resp = (self.status, Json(body)).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Basic realm=\"roll\""));
        }
        ask_later(&mut resp);
        resp
    }
}

/// A 503 or a 429 says when to ask again.
fn ask_later(resp: &mut Response) {
    if matches!(resp.status(), StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS) {
        resp.headers_mut().insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

// ── auth ──

/// In the extensions of a request that [`key_first`] found a good API key in.
#[derive(Clone)]
struct Key(Arc<Credential>);

/// A data-plane request's headers, the API key found in them ([`key_first`]), and whether rolld's
/// gate found the operator's token there (`roll_auth::Operator`): the operator reaches every stream.
pub struct Caller {
    headers: HeaderMap,
    key: Option<Arc<Credential>>,
    pub operator: bool,
}

impl<St: Send + Sync> axum::extract::FromRequestParts<St> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut axum::http::request::Parts, _: &St) -> Result<Self, Self::Rejection> {
        let key = parts.extensions.get::<Key>().map(|k| k.0.clone());
        Ok(Self { headers: parts.headers.clone(), key, operator: roll_auth::Operator::on(&parts.extensions) })
    }
}

impl std::ops::Deref for Caller {
    type Target = HeaderMap;

    fn deref(&self) -> &HeaderMap {
        &self.headers
    }
}

/// A key that couldn't be looked up: it may well be good.
fn ask_again(e: anyhow::Error) -> ApiError {
    tracing::warn!(error = %format!("{e:#}"), "looking up an API key failed");
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "the API key can't be checked right now: try again")
}

/// Whose address a request counts for: the client's as rolld's gate read it, or as the node that passed the request on did (a signed
/// hop), else the connection's. Requests of whom nothing is known count together.
fn client(req: &Request) -> IpAddr {
    let x = req.extensions();
    let of_hop = || x.get::<roll_cluster::Forwarded>().map(|f| f.client.as_deref().and_then(|c| c.parse().ok()));
    let peer = || x.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip());
    x.get::<roll_auth::ClientIp>().map(|c| c.0).or_else(|| of_hop().unwrap_or_else(peer)).unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
}

/// The API key in `Authorization` (Basic `user:secret`, or Bearer `user:secret`), verified. None
/// for the operator, and where nobody needs one.
async fn principal(api: &Api, operator: bool, auth: Option<header::HeaderValue>, from: IpAddr) -> ApiResult<Option<Credential>> {
    if operator {
        return Ok(None);
    }
    let Some(h) = auth else {
        return if api.b.config.http_require_auth { Err(key_required()) } else { Ok(None) };
    };
    let unauthorized = || ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "invalid API key");
    let h = h.to_str().map_err(|_| unauthorized())?;
    let pair = if let Some(b) = h.strip_prefix("Basic ") {
        String::from_utf8(B64.decode(b.trim()).map_err(|_| unauthorized())?).map_err(|_| unauthorized())?
    } else if let Some(t) = h.strip_prefix("Bearer ") {
        t.trim().to_string()
    } else {
        return Err(unauthorized());
    };
    let (user, secret) = pair.split_once(':').ok_or_else(unauthorized)?;
    let cred = api.b.credential_from(user, from).await.map_err(|e| match e {
        NotAsked::Busy => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "busy", "too many API keys are being looked up: try again"),
        NotAsked::Failed(e) => ask_again(e),
    })?;
    let cred = cred.ok_or_else(unauthorized)?;
    match api.b.plain.verify(&cred, secret).await {
        Ok(true) => Ok(Some(cred)),
        Ok(false) => Err(unauthorized()),
        Err(roll_auth::passwords::Busy) => Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "busy", "too many API keys are being checked: try again")),
    }
}

fn key_required() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "unauthorized", "an API key is required")
}

/// The stream a data-plane request targets, checked against its API key.
pub fn data_stream(api: &Api, headers: &Caller, key: &str) -> ApiResult<Arc<Stream>> {
    Ok(data_stream_as(api, headers, key)?.0)
}

/// [`data_stream`], and the key it was opened with.
fn data_stream_as(api: &Api, headers: &Caller, key: &str) -> ApiResult<(Arc<Stream>, Option<String>)> {
    let cred = &headers.key;
    if cred.is_none() && api.b.config.http_require_auth && !headers.operator {
        return Err(key_required());
    }
    let stream = stream_of(api, key)?;
    match cred {
        Some(c) if c.stream_id == stream.id => {}
        Some(_) => return Err(ApiError::new(StatusCode::FORBIDDEN, "forbidden", "this API key belongs to another stream")),
        None => {}
    }
    stream.usage.requests.fetch_add(1, Ordering::Relaxed);
    Ok((stream, cred.as_ref().map(|c| c.username.clone())))
}

/// A large body, taken in only once the caller's key was checked (`data_stream`): extracted by the
/// handler it would be read before that.
async fn body(req: Request) -> ApiResult<bytes::Bytes> {
    bytes::Bytes::from_request(req, &()).await.map_err(|e| ApiError::new(e.status(), "invalid_request", e.body_text()))
}

fn stream_of(api: &Api, key: &str) -> ApiResult<Arc<Stream>> {
    api.b.look_up_stream(key).map_err(KafkaError::stored)?.ok_or_else(|| ApiError::not_found(format!("stream {key} not found")))
}

fn topic_of(stream: &Stream, name: &str) -> ApiResult<Arc<Topic>> {
    stream.topic(name).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "unknown_topic_or_partition", format!("topic {name} not found")))
}

// ── views ──

/// Where clients of `stream` connect (`None`: the node's listener): its hostname behind the
/// edge, else the advertised address.
fn bootstrap_of(b: &Broker, stream: Option<&str>) -> String {
    match (&b.config.public_domain, stream) {
        (Some(domain), Some(id)) => format!("{id}.{domain}:{}", b.config.advertised_port),
        (Some(domain), None) => format!("<stream>.{domain}:{}", b.config.advertised_port),
        (None, _) => format!("{}:{}", b.config.advertised_host, b.config.advertised_port),
    }
}

fn bootstrap(b: &Broker) -> String {
    bootstrap_of(b, None)
}

fn security_protocol(b: &Broker) -> &'static str {
    if b.config.tls.is_some() || b.config.public_domain.is_some() { "SASL_SSL" } else { "SASL_PLAINTEXT" }
}

/// The HTTP API's base URL for `stream`'s clients: `https://<stream id>.<domain>` behind the edge.
fn http_base(b: &Broker, stream: &str) -> String {
    match &b.config.public_domain {
        Some(domain) => format!("https://{stream}.{domain}"),
        None => b.config.http_url.clone(),
    }
}

fn stream_view(api: &Api, s: &Stream) -> Value {
    let row = s.row.read().unwrap().clone();
    let topics = s.topics();
    json!({
        "id": row.id,
        "name": row.name,
        "region": row.region,
        "created_at": row.created_at,
        "cluster_id": s.cluster_id,
        "settings": row.settings,
        "bootstrap": bootstrap_of(&api.b, Some(&row.id)),
        "security_protocol": security_protocol(&api.b),
        "http": format!("{}/v1/streams/{}", http_base(&api.b, &row.id), row.id),
        "topics": topics.len(),
        "partitions": topics.iter().map(|t| t.partition_count()).sum::<i32>(),
        "throughput": {
            "total_in_bytes": s.usage.total_in.load(Ordering::Relaxed),
            "total_out_bytes": s.usage.total_out.load(Ordering::Relaxed),
        },
    })
}

/// Client settings for a key: Kafka properties plus the HTTP endpoints.
fn connect_view(api: &Api, s: &Stream, username: &str, secret: &str) -> Value {
    let b = &api.b;
    let boot = bootstrap_of(b, Some(&s.id));
    let proto = security_protocol(b);
    json!({
        "bootstrap": boot,
        "security_protocol": proto,
        "sasl_mechanism": "SCRAM-SHA-256",
        "username": username,
        "secret": secret,
        "properties": format!(
            "bootstrap.servers={boot}\nsecurity.protocol={proto}\nsasl.mechanism=SCRAM-SHA-256\nsasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required username=\"{username}\" password=\"{secret}\";\n"
        ),
        "librdkafka": {
            "bootstrap.servers": boot,
            "security.protocol": proto,
            "sasl.mechanisms": "SCRAM-SHA-256",
            "sasl.username": username,
            "sasl.password": secret,
        },
        "http": {
            "produce": format!("{}/v1/streams/{}/topics/{{topic}}/records", http_base(b, &s.id), s.id),
            "authorization": format!("Bearer {username}:{secret}"),
        },
    })
}

fn key_view(c: &Credential) -> Value {
    json!({ "username": c.username, "label": c.label, "created_at": c.created_at })
}

fn topic_summary(t: &Topic) -> Value {
    json!({
        "id": t.id.to_string(),
        "name": t.name,
        "partitions": t.partition_count(),
        "created_at": t.created_at,
        "configs": t.configs(),
    })
}

fn topic_view(b: &Broker, t: &Topic) -> Value {
    let mut parts = vec![];
    let (mut records, mut local, mut remote) = (0i64, 0u64, 0u64);
    for p in t.partitions() {
        match b.log(t, &p) {
            Ok(log) => {
                let st = log.stats();
                records += st.high_watermark - st.log_start;
                local += st.local_bytes;
                remote += st.remote_bytes;
                parts.push(json!({
                    "partition": p.index,
                    "log_start_offset": st.log_start,
                    "high_watermark": st.high_watermark,
                    "last_stable_offset": st.last_stable,
                    "local_bytes": st.local_bytes,
                    "remote_bytes": st.remote_bytes,
                    "pending_upload_bytes": st.pending_upload_bytes,
                    "segments": st.segments,
                    "chunks": st.chunks,
                    "producers": st.producers,
                    "max_timestamp": st.max_timestamp,
                }));
            }
            Err(e) => parts.push(json!({ "partition": p.index, "error": e.message() })),
        }
    }
    let mut v = topic_summary(t);
    let m = v.as_object_mut().unwrap();
    m.insert("records".into(), json!(records));
    m.insert("local_bytes".into(), json!(local));
    m.insert("remote_bytes".into(), json!(remote));
    m.insert("partition_stats".into(), Value::Array(parts));
    m.insert(
        "effective_configs".into(),
        json!(
            crate::handlers::configs::topic_configs(b, t, None)
                .into_iter()
                .map(|e| (e.name, json!({ "value": e.value, "default": e.source == crate::handlers::configs::SOURCE_DEFAULT })))
                .collect::<BTreeMap<_, _>>()
        ),
    );
    v
}

// ── control plane ──

async fn info(State(api): S) -> Json<Value> {
    let b = &api.b;
    Json(json!({
        "bootstrap": bootstrap(b),
        "security_protocol": security_protocol(b),
        "sasl_mechanisms": auth::MECHANISMS,
        "default_stream": b.config.default_stream,
        "http_require_auth": b.config.http_require_auth,
        "storage": b.objects.description,
        "pricing": b.config.pricing,
        "streams": b.streams().len(),
        "open_partitions": b.tail_budget.open_logs(),
        "tail_cache_bytes": b.tail_budget.used(),
        "uptime_s": b.started.elapsed().as_secs(),
    }))
}

async fn list_streams(State(api): S) -> Json<Value> {
    // The fleet: streams other nodes created or deleted.
    if let Err(e) = api.b.refresh_streams() {
        tracing::warn!(error = %e, "reading the stream catalog");
    }
    let mut streams = api.b.streams();
    streams.sort_by_key(|s| s.row.read().unwrap().created_at);
    Json(Value::Array(streams.iter().map(|s| stream_view(&api, s)).collect()))
}

#[derive(Deserialize)]
struct CreateStream {
    name: String,
    #[serde(default)]
    settings: Option<Settings>,
}

async fn create_stream(State(api): S, Json(req): Json<CreateStream>) -> ApiResult<(StatusCode, Json<Value>)> {
    let (s, cred, secret) = api.b.create_stream(&req.name, req.settings.unwrap_or_default())?;
    let mut v = stream_view(&api, &s);
    v["connect"] = connect_view(&api, &s, &cred.username, &secret);
    Ok((StatusCode::CREATED, Json(v)))
}

async fn get_stream(State(api): S, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let mut v = stream_view(&api, &s);
    v["topic_list"] = Value::Array(s.topics().iter().map(|t| topic_summary(t)).collect());
    v["keys"] = Value::Array(api.b.store.credentials(&s.id).map_err(KafkaError::stored)?.iter().map(key_view).collect());
    lineage(&api, &s, &mut v)?;
    Ok(Json(v))
}

/// What a stream was branched from (`branch_of`, or null) and its bytes in object storage,
/// split into its own and what it shares with a parent or branches (`storage`).
fn lineage(api: &Api, s: &Stream, v: &mut Value) -> ApiResult<()> {
    let b = &api.b.store;
    v["branch_of"] = match b.branch_of(&s.id).map_err(KafkaError::stored)? {
        Some((parent, at)) => json!({ "stream": parent, "created_at": at }),
        None => Value::Null,
    };
    v["storage"] = json!(b.remote_bytes_of(&s.id).map_err(KafkaError::stored)?);
    Ok(())
}

#[derive(Deserialize)]
struct CreateBranch {
    name: String,
}

/// `POST /v1/streams/{s}/branches`: a new stream with `s`'s topics, records (shared, not
/// copied) and committed offsets. Its first key's secret is in the answer, once.
async fn branch_stream(State(api): S, Path(key): Path<String>, Json(req): Json<CreateBranch>) -> ApiResult<(StatusCode, Json<Value>)> {
    let parent = stream_of(&api, &key)?;
    let (s, cred, secret) = api.b.branch_stream(&parent, &req.name).await?;
    let mut v = stream_view(&api, &s);
    v["connect"] = connect_view(&api, &s, &cred.username, &secret);
    lineage(&api, &s, &mut v)?;
    Ok((StatusCode::CREATED, Json(v)))
}

#[derive(Deserialize)]
struct UpdateStream {
    settings: Value,
}

async fn update_stream(State(api): S, Path(key): Path<String>, Json(req): Json<UpdateStream>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let Value::Object(patch) = req.settings else { return Err(ApiError::bad("settings must be an object")) };
    let mut current = serde_json::to_value(s.settings()).map_err(KafkaError::internal)?;
    for (k, v) in patch {
        if current.get(&k).is_none() {
            return Err(ApiError::bad(format!("unknown setting {k}")));
        }
        current[k] = v;
    }
    let next: Settings = serde_json::from_value(current).map_err(|e| ApiError::bad(e.to_string()))?;
    api.b.update_settings(&s, |st| *st = next)?;
    Ok(Json(stream_view(&api, &s)))
}

async fn delete_stream(State(api): S, Path(key): Path<String>) -> ApiResult<StatusCode> {
    let s = stream_of(&api, &key)?;
    api.leases.drop_stream(&s.id);
    api.b.delete_stream(&s.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_keys(State(api): S, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let keys = api.b.store.credentials(&s.id).map_err(KafkaError::stored)?;
    Ok(Json(Value::Array(keys.iter().map(key_view).collect())))
}

#[derive(Deserialize, Default)]
struct CreateKey {
    #[serde(default)]
    label: Option<String>,
}

async fn create_key(State(api): S, Path(key): Path<String>, body: Option<Json<CreateKey>>) -> ApiResult<(StatusCode, Json<Value>)> {
    let s = stream_of(&api, &key)?;
    let label = body.and_then(|b| b.0.label).unwrap_or_else(|| "key".into());
    let (cred, secret) = api.b.create_key(&s, &label)?;
    let mut v = key_view(&cred);
    v["secret"] = json!(secret);
    v["connect"] = connect_view(&api, &s, &cred.username, &secret);
    Ok((StatusCode::CREATED, Json(v)))
}

async fn delete_key(State(api): S, Path((key, username)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let s = stream_of(&api, &key)?;
    if !api.b.delete_key(&s, &username)? {
        return Err(ApiError::not_found(format!("key {username} not found")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_topics(State(api): S, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    Ok(Json(Value::Array(s.topics().iter().map(|t| topic_summary(t)).collect())))
}

#[derive(Deserialize)]
struct CreateTopic {
    name: String,
    #[serde(default)]
    partitions: Option<i32>,
    #[serde(default)]
    configs: BTreeMap<String, String>,
}

async fn create_topic(State(api): S, Path(key): Path<String>, Json(req): Json<CreateTopic>) -> ApiResult<(StatusCode, Json<Value>)> {
    let s = stream_of(&api, &key)?;
    let t = api.b.create_topic(&s, &req.name, req.partitions.unwrap_or(-1), -1, req.configs, false)?;
    let t = t.ok_or_else(|| ApiError::conflict("topic was not created"))?;
    Ok((StatusCode::CREATED, Json(topic_view(&api.b, &t))))
}

async fn get_topic(State(api): S, Path((key, name)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let t = topic_of(&s, &name)?;
    Ok(Json(topic_view(&api.b, &t)))
}

/// Each partition's log start and end offset, opening none ([`Broker::offsets`]): what roll
/// search's job-wake sweep asks of a sleeping cluster's `roll_stream` topics.
async fn topic_offsets(State(api): S, Path((key, name)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let t = topic_of(&s, &name)?;
    let mut parts = vec![];
    for p in t.partitions() {
        let (start, end) = api.b.offsets(&t, &p).map_err(KafkaError::storage)?;
        parts.push(json!({ "partition": p.index, "log_start_offset": start, "end_offset": end }));
    }
    Ok(Json(json!({ "topic": t.name, "partitions": parts })))
}

#[derive(Deserialize)]
struct UpdateTopic {
    #[serde(default)]
    partitions: Option<i32>,
    /// `name → value`; `null` removes the override.
    #[serde(default)]
    configs: Option<BTreeMap<String, Option<String>>>,
}

/// Online changes: partitions only grow, configs apply to open logs immediately.
async fn update_topic(State(api): S, Path((key, name)): Path<(String, String)>, Json(req): Json<UpdateTopic>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let t = topic_of(&s, &name)?;
    if let Some(changes) = req.configs {
        let mut configs = t.configs();
        for (k, v) in changes {
            match v {
                Some(v) => configs.insert(k, v),
                None => configs.remove(&k),
            };
        }
        api.b.set_topic_configs(&t, configs, false)?;
    }
    if let Some(n) = req.partitions
        && n != t.partition_count()
    {
        api.b.add_partitions(&s, &t, n, false)?;
    }
    Ok(Json(topic_view(&api.b, &t)))
}

async fn delete_topic(State(api): S, Path((key, name)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let s = stream_of(&api, &key)?;
    let t = topic_of(&s, &name)?;
    api.leases.topic_deleted(&s.id, &t.name);
    api.b.delete_topic(&s, &t).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Per-partition committed offsets and lag of a group.
fn group_lag(b: &Broker, s: &Stream, group: &str) -> ApiResult<(Vec<Value>, i64)> {
    let rows = b.store.offsets(&s.id, group).map_err(KafkaError::stored)?;
    let mut total = 0;
    let mut out = vec![];
    for r in rows {
        let end = s.topic(&r.topic).and_then(|t| t.partition(r.partition).and_then(|p| b.log(&t, &p).ok())).map(|l| l.high_watermark());
        let lag = end.map(|e| (e - r.offset).max(0));
        total += lag.unwrap_or(0);
        out.push(json!({
            "topic": r.topic,
            "partition": r.partition,
            "committed_offset": r.offset,
            "high_watermark": end,
            "lag": lag,
            "metadata": r.metadata,
            "committed_at": r.committed_at,
        }));
    }
    Ok((out, total))
}

async fn list_groups(State(api): S, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let mut out = vec![];
    let mut seen = std::collections::BTreeSet::new();
    for (id, protocol_type, state) in api.b.groups.list(&api.b, &s.id) {
        let (_, lag) = group_lag(&api.b, &s, &id)?;
        let members = api.b.groups.describe(&api.b, &s.id, &id).map(|g| g.members.len()).unwrap_or(0);
        let http = api.leases.consumers(&s, &id);
        out.push(json!({ "group_id": id, "protocol_type": protocol_type, "state": state, "members": members, "http_consumers": http.len(), "lag": lag }));
        seen.insert(id);
    }
    for id in api.leases.groups(&s) {
        if !seen.contains(&id) {
            let (_, lag) = group_lag(&api.b, &s, &id)?;
            let http = api.leases.consumers(&s, &id);
            out.push(json!({ "group_id": id, "protocol_type": "http", "state": "Stable", "members": 0, "http_consumers": http.len(), "lag": lag }));
        }
    }
    Ok(Json(Value::Array(out)))
}

async fn get_group(State(api): S, Path((key, group)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let info = api.b.groups.describe(&api.b, &s.id, &group);
    let http = api.leases.consumers(&s, &group);
    if info.is_none() && http.is_empty() {
        return Err(ApiError::not_found(format!("group {group} not found")));
    }
    let (offsets, lag) = group_lag(&api.b, &s, &group)?;
    Ok(Json(json!({
        "group_id": group,
        "group": info,
        "http_consumers": http,
        "offsets": offsets,
        "lag": lag,
    })))
}

async fn delete_group(State(api): S, Path((key, group)): Path<(String, String)>) -> ApiResult<StatusCode> {
    let s = stream_of(&api, &key)?;
    if api.leases.is_active(&s, &group) {
        return Err(ApiError::conflict("the group has active HTTP consumers"));
    }
    api.b.groups.delete(&api.b, &s.id, &group).map_err(KafkaError::code)?;
    api.leases.drop_group(&s.id, &group);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ResetGroup {
    topic: String,
    /// `earliest`, `latest`, an offset, or `timestamp:<ms>`.
    to: String,
    #[serde(default)]
    partitions: Option<Vec<i32>>,
}

/// Move a group's committed offsets (like `kafka-consumer-groups --reset-offsets`). The group
/// must be inactive.
async fn reset_group(State(api): S, Path((key, group)): Path<(String, String)>, Json(req): Json<ResetGroup>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    let tenure = s.tenure.generation();
    if api.b.groups.is_active(&s.id, &group) || api.leases.is_active(&s, &group) {
        return Err(ApiError::conflict("stop the group's consumers before resetting offsets"));
    }
    let t = topic_of(&s, &req.topic)?;
    let mut rows = vec![];
    for p in t.partitions() {
        if req.partitions.as_ref().is_some_and(|ps| !ps.contains(&p.index)) {
            continue;
        }
        let log = api.b.log(&t, &p)?;
        let offset = match req.to.as_str() {
            "earliest" => log.log_start(),
            "latest" => log.high_watermark(),
            other => match other.strip_prefix("timestamp:") {
                Some(ts) => {
                    let ts: i64 = ts.parse().map_err(|_| ApiError::bad("bad timestamp"))?;
                    crate::handlers::offsets::offset_for_timestamp(&api.b, &s, &t, &p, ts)
                        .await
                        .map_err(KafkaError::storage)?
                        .map(|(o, _)| o)
                        .unwrap_or_else(|| log.high_watermark())
                }
                None => other.parse::<i64>().map_err(|_| ApiError::bad("to must be earliest, latest, an offset or timestamp:<ms>"))?.clamp(log.log_start(), log.high_watermark()),
            },
        };
        rows.push(crate::store::OffsetRow { topic: t.name.clone(), partition: p.index, offset, leader_epoch: -1, metadata: None, committed_at: now() });
    }
    api.b.store.commit_offsets(&s.id, tenure, &group, &rows).map_err(KafkaError::stored)?;
    api.leases.drop_group(&s.id, &group);
    let (offsets, lag) = group_lag(&api.b, &s, &group)?;
    Ok(Json(json!({ "group_id": group, "offsets": offsets, "lag": lag })))
}

#[derive(Deserialize)]
struct UsageQuery {
    #[serde(default)]
    hours: Option<i64>,
}

/// Metered usage and a monthly AWS cost estimate, next to what MSK would cost.
async fn usage(State(api): S, Path(key): Path<String>, Query(q): Query<UsageQuery>) -> ApiResult<Json<Value>> {
    let s = stream_of(&api, &key)?;
    api.b.flush_usage();
    let hours = q.hours.unwrap_or(24 * 7).clamp(1, 24 * 90);
    let since = now() - hours * 3600;
    let rows = api.b.store.usage_since(&s.id, since).map_err(KafkaError::stored)?;
    let storage = api.b.store.storage_since(&s.id, since).map_err(KafkaError::stored)?;
    let remote = api.b.store.remote_bytes_of(&s.id).map_err(KafkaError::stored)?;
    Ok(Json(json!({
        "stream": s.id,
        "hours": hours,
        "usage": rows,
        "storage": storage,
        "remote": remote,
        "estimate": estimate(&api.b.config.pricing, &rows, &storage, remote.own_bytes, hours),
    })))
}

/// Project the window onto a 730-hour month. Object storage is billed for the stream's own
/// bytes: a branch doesn't pay for what it shares with its parent.
fn estimate(p: &crate::config::Pricing, rows: &[crate::store::UsageRow], storage: &[crate::store::StorageSample], own_bytes: i64, hours: i64) -> Value {
    const GB: f64 = 1e9;
    let scale = 730.0 / hours as f64;
    let sum = |f: fn(&crate::store::UsageRow) -> i64| rows.iter().map(f).sum::<i64>() as f64 * scale;
    let (bytes_in, bytes_out) = (sum(|r| r.bytes_in), sum(|r| r.bytes_out));
    let (puts, gets) = (sum(|r| r.puts), sum(|r| r.gets));
    let last = storage.last();
    let remote_gb = own_bytes as f64 / GB;
    let local_gb = last.map(|s| s.local_bytes as f64 / GB).unwrap_or(0.0);
    let s3 = remote_gb * p.usd_per_gb_month_s3;
    let local = local_gb * p.usd_per_gb_month_local;
    let requests = puts / 1000.0 * p.usd_per_1k_put + gets / 1000.0 * p.usd_per_1k_get;
    let transfer = (bytes_in + bytes_out) / GB * p.usd_per_gb_transfer;
    let roll = s3 + local + requests + transfer;
    // MSK keeps every byte on replicated broker storage.
    let msk_compute = p.msk_broker_usd_per_hour * p.msk_brokers as f64 * 730.0;
    let msk_storage = (remote_gb + local_gb) * 3.0 * p.msk_storage_usd_per_gb_month;
    json!({
        "monthly_usd": {
            "s3_storage": s3,
            "local_storage": local,
            "requests": requests,
            "transfer": transfer,
            "total": roll,
        },
        "msk_monthly_usd": { "brokers": msk_compute, "storage": msk_storage, "total": msk_compute + msk_storage },
        "projected": { "bytes_in": bytes_in, "bytes_out": bytes_out, "puts": puts, "gets": gets, "remote_gb": remote_gb, "local_gb": local_gb },
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn snake_case_codes() {
        assert_eq!(super::snake("UnknownTopicOrPartition"), "unknown_topic_or_partition");
        assert_eq!(super::snake("InvalidRequest"), "invalid_request");
    }
}
