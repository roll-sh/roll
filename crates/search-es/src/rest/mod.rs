//! The REST front door: an HTTP request in, an Elasticsearch response out.
//!
//! [`handle`] does what Elasticsearch's `RestController` and `BaseRestHandler` do before and
//! after an action runs:
//!
//! 1. parse `Accept`/`Content-Type` (media types, `compatible-with`), failing with
//!    `media_type_header_exception` like Elasticsearch;
//! 2. route through the spec-generated trie (400 `no handler found`, 405 with `Allow`, `OPTIONS`);
//! 3. check the body's content type (406) and reject unknown query parameters with
//!    Elasticsearch's "did you mean" text;
//! 4. run the API handler;
//! 5. render the reply as JSON/YAML/CBOR (`format`, `Accept`, request type), `pretty`, with
//!    `filter_path` (not applied to errors), plus `X-elastic-product`, `Warning` and
//!    `X-Opaque-Id` headers.

pub mod params;

use crate::cluster::{Cluster, Dialect};
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::routes::{self, Api, BodySpec, Method, RouteMatch, Routed};
use crate::xcontent::{self, MediaType, XContentType, filter::FilterPath};
use bytes::Bytes;
use indexmap::IndexSet;
use parking_lot::Mutex;

/// An HTTP request as the server received it.
#[derive(Clone, Debug, Default)]
pub struct EsRequest {
    pub method: String,
    /// Path and query string, not decoded (`/my-index/_search?q=a%20b`).
    pub uri: String,
    /// Header names in any case.
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// Who the host verified the request as, in process ([`Verified`]): no header says it, so
    /// nothing a client sends can.
    pub verified: Option<Verified>,
    /// The client reached the cluster at an address of its own (its host label or SNI naming the
    /// cluster it runs on, or a node that serves only it), set in process by the host from the
    /// address it routed by: there the bare `<id>:<key>` of Elasticsearch's `encoded` works, so a
    /// new API key's `encoded` is Elasticsearch's. Anywhere else (a shared address, roll's
    /// console, in-process calls) it names the cluster ([`crate::xpack::security::api_keys`]).
    /// A client influences it through `Host`; it only picks that output format.
    pub own_address: bool,
}

/// Who `search-server` verified a request as before handing it to its cluster, set on the
/// request in process only, never read from a header ([`crate::xpack::security::authenticate`]).
#[derive(Clone, Debug)]
pub enum Verified {
    /// The cluster's own credentials (the owner, `elastic`, or a credential's user): the request
    /// runs as the owner, narrowed by [`crate::xpack::security::INDEX_SCOPE_HEADER`].
    ClusterUser(std::sync::Arc<str>),
    /// A derived browser key ([`crate::xpack::security::derived`]): the request runs as its
    /// parent's API key, narrowed, without verifying the key a second time.
    Derived(std::sync::Arc<crate::xpack::security::derived::VerifiedKey>),
}

impl EsRequest {
    pub fn new(method: &str, uri: &str) -> EsRequest {
        EsRequest { method: method.to_string(), uri: uri.to_string(), headers: Vec::new(), body: Bytes::new(), verified: None, own_address: false }
    }

    pub fn json(method: &str, uri: &str, body: impl Into<Bytes>) -> EsRequest {
        EsRequest {
            method: method.to_string(),
            uri: uri.to_string(),
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.into(),
            verified: None,
            own_address: false,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }
}

/// A body sent as it is made (server-sent events): its pieces, then its end. Dropping it (the
/// client went away) drops whatever produces it, which closes an upstream connection it reads.
pub type ByteStream = std::pin::Pin<Box<dyn futures::Stream<Item = Bytes> + Send>>;

/// A streamed body that clones of a response share: the first to take it sends it.
#[derive(Clone)]
pub struct Streamed(std::sync::Arc<Mutex<Option<ByteStream>>>);

impl Streamed {
    pub fn new(s: ByteStream) -> Streamed {
        Streamed(std::sync::Arc::new(Mutex::new(Some(s))))
    }

    pub fn take(&self) -> Option<ByteStream> {
        self.0.lock().take()
    }
}

impl std::fmt::Debug for Streamed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Streamed")
    }
}

/// The response to send.
#[derive(Clone, Debug)]
pub struct EsResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// A `HEAD` response: send `Content-Length` of `body` but not the body.
    pub head: bool,
    /// A body sent as it is made instead of `body` (which is then empty): no `Content-Length`,
    /// never compressed.
    pub stream: Option<Streamed>,
}

impl EsResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn body_json(&self) -> Value {
        crate::json::parse(&self.body).ok().flatten().unwrap_or(Value::Null)
    }

    /// The response with a streamed body read into `body`, at most `max` bytes of it (for
    /// callers that want the whole answer: tests, roll's own calls).
    pub async fn collect(mut self, max: usize) -> EsResponse {
        use futures::StreamExt;
        if let Some(mut s) = self.stream.take().and_then(|s| s.take()) {
            let mut body = bytes::BytesMut::new();
            while let Some(piece) = s.next().await {
                if body.len() + piece.len() > max {
                    break;
                }
                body.extend_from_slice(&piece);
            }
            self.body = body.freeze();
        }
        self
    }
}

/// What a handler produces.
pub enum Reply {
    /// A JSON-ish body, rendered per the request's format.
    Body(u16, Value),
    /// No body (`HEAD` exists checks).
    Empty(u16),
    /// A `_cat` table, rendered per `format`/`v`/`h`/`s`/`help`.
    Table(crate::api::cat::Table),
    /// Pre-rendered bytes with a content type.
    Raw(u16, String, Bytes),
    /// A body sent as it is made, with a content type (`_inference/…/_stream`). Its cluster may move to another node before it ends, so
    /// it reads nothing of the cluster's and writes nothing to it: only counts (tokens, limits, memory).
    Stream(u16, String, ByteStream),
}

impl Reply {
    pub fn ok(v: Value) -> EsResult<Reply> {
        Ok(Reply::Body(200, v))
    }

    pub fn acknowledged() -> EsResult<Reply> {
        Ok(Reply::Body(200, crate::obj! { "acknowledged" => true }))
    }
}

/// The request as handlers see it.
pub struct Ctx<'a> {
    pub cluster: &'a Cluster,
    pub method: Method,
    pub api: Api,
    pub route: RouteMatch,
    /// The path without the query string (as Elasticsearch prints it in messages).
    pub path: String,
    pub uri: String,
    params: Vec<(String, String)>,
    pub body: Bytes,
    pub body_type: Option<XContentType>,
    pub request: &'a EsRequest,
    pub compat: Option<u8>,
    /// The `compatible-with` version the response's content type carries.
    pub response_compat: Option<u8>,
    warnings: Mutex<IndexSet<String>>,
    /// Headers a handler adds to its answer, success or error ([`Ctx::add_header`]).
    headers: Mutex<Vec<(String, String)>>,
    /// Memory the answer holds, charged until it's written ([`Ctx::hold`]).
    held: Mutex<Vec<crate::breaker::Reservation>>,
    pub now_ms: i64,
    pub human: bool,
    /// Time spent in ingest pipelines by this request's writes (nanoseconds + 1, so 0 means
    /// no pipeline ran): `_bulk`'s `ingest_took`.
    pub ingest_nanos: std::sync::atomic::AtomicU64,
    /// Who sent the request, once authenticated (`crate::xpack::security`).
    pub principal: std::sync::OnceLock<crate::xpack::security::Principal>,
    /// An OpenSearch Dashboards request's tenant, once decided
    /// ([`crate::xpack::security::opensearch::tenants::intercept`]).
    pub tenant: std::sync::OnceLock<crate::xpack::security::opensearch::tenants::Tenant>,
    /// The principal's read restrictions, once looked up ([`crate::xpack::security::dls::ReadSecurity::of`]):
    /// one per request, so a browser key's fetch budget is the whole request's (every `_msearch` item).
    pub read_security: std::sync::OnceLock<Option<crate::xpack::security::dls::ReadSecurity>>,
}

impl<'a> Ctx<'a> {
    /// A path parameter (`{index}`) or query parameter.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.route.param(name).or_else(|| self.params.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str()))
    }

    pub fn path_param(&self, name: &str) -> Option<&str> {
        self.route.param(name)
    }

    pub fn query(&self, name: &str) -> Option<&str> {
        self.params.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn has_query(&self, name: &str) -> bool {
        self.params.iter().any(|(k, _)| k == name)
    }

    /// The query parameters in request order (repeats included).
    pub fn query_pairs(&self) -> &[(String, String)] {
        &self.params
    }

    /// The query parameter names in request order (repeats included).
    pub fn query_names(&self) -> impl Iterator<Item = &str> {
        self.params.iter().map(|(k, _)| k.as_str())
    }

    pub fn warn(&self, msg: impl Into<String>) {
        // Requests from Elastic products get no deprecation warnings, and the deprecations are
        // Elasticsearch's (OpenSearch has its own, see `warn_dialect`).
        if self.request.header("x-elastic-product-origin").is_some() || self.cluster.dialect == Dialect::OpenSearch {
            return;
        }
        let msg = msg.into();
        self.warnings.lock().insert(msg);
    }

    /// An Elasticsearch deprecation warning that requests from Elastic products get too.
    pub fn warn_even_for_products(&self, msg: impl Into<String>) {
        if self.cluster.dialect == Dialect::OpenSearch {
            return;
        }
        let msg = msg.into();
        self.warnings.lock().insert(msg);
    }

    /// A warning in the cluster's dialect (`None` skips it for that dialect).
    pub fn warn_dialect(&self, elasticsearch: Option<String>, opensearch: Option<String>) {
        let msg = match self.cluster.dialect {
            Dialect::Elasticsearch => elasticsearch,
            Dialect::OpenSearch => opensearch,
        };
        let Some(msg) = msg else { return };
        if self.request.header("x-elastic-product-origin").is_some() {
            return;
        }
        self.warnings.lock().insert(msg);
    }

    /// Adds a header to the answer (a roll extension's, never one Elasticsearch sends).
    pub fn add_header(&self, name: &str, value: impl Into<String>) {
        self.headers.lock().push((name.to_string(), value.into()));
    }

    /// Keeps `memory` charged until the answer is written.
    pub fn hold(&self, memory: crate::breaker::Reservation) {
        self.held.lock().push(memory);
    }

    pub fn warn_all(&self, msgs: impl IntoIterator<Item = String>) {
        for m in msgs {
            self.warn(m);
        }
    }

    /// The parsed body (or the `source` parameter), `None` if there is none.
    pub fn body(&self) -> EsResult<Option<Value>> {
        if !self.body.is_empty() {
            return xcontent::parse_body(&self.body, self.body_type.unwrap_or(XContentType::Json));
        }
        if let Some(src) = self.query("source") {
            let Some(ty) = self.query("source_content_type") else {
                return Err(EsError::action_request_validation(&["source and source_content_type parameters are required".into()]));
            };
            let ty = xcontent::parse_media_type(ty)
                .ok()
                .flatten()
                .and_then(|m| m.xcontent())
                .ok_or_else(|| EsError::action_request_validation(&[format!("Unknown value for source_content_type [{ty}]")]))?;
            return xcontent::parse_body(src.as_bytes(), ty);
        }
        Ok(None)
    }

    /// The body as an object (`{}` when the body isn't an object, as Elasticsearch's map readers).
    pub fn body_map(&self) -> EsResult<Option<Map>> {
        if !self.body.is_empty() && self.body_type.unwrap_or(XContentType::Json) == XContentType::Json {
            let map = crate::json::parse_object(&self.body)?;
            return Ok(self.body.iter().any(|b| !b.is_ascii_whitespace()).then_some(map));
        }
        Ok(self.body()?.map(|v| match v {
            Value::Obj(m) => m,
            _ => Map::new(),
        }))
    }

    /// The raw body bytes for locating errors (JSON only).
    pub fn raw_json(&self) -> Option<&[u8]> {
        (self.body_type.unwrap_or(XContentType::Json) == XContentType::Json && !self.body.is_empty()).then_some(&self.body[..])
    }

    pub fn state(&self) -> std::sync::Arc<crate::meta::ClusterState> {
        self.cluster.state()
    }
}

/// Handles one request.
pub async fn handle(cluster: &Cluster, req: EsRequest) -> EsResponse {
    handle_admitted(cluster, req, None, None).await
}

/// Handles one request whose thread pool slot the caller already took (or was refused,
/// [`crate::thread_pool::pool_for`]): the server queues for the pool before it takes a
/// node-wide running slot, so a queued request holds none. `None`: the slot is taken here.
/// `node`: the node's slots the request holds besides, given back with the pool's while it
/// waits on a remote service ([`crate::thread_pool::remote`]).
pub async fn handle_admitted(cluster: &Cluster, mut req: EsRequest, admitted: Option<Admitted>, node: Option<std::sync::Arc<dyn crate::thread_pool::NodeSlots>>) -> EsResponse {
    // An API key sent as Bearer on chat's OpenAI routes is the `ApiKey` it is from here on, so
    // the internal calls its handler makes as the client carry it too (the node rewrites it
    // before admission already: `search-server/src/http.rs`).
    let path = req.uri.split('?').next().unwrap_or_default().to_string();
    for (k, v) in req.headers.iter_mut() {
        if k.eq_ignore_ascii_case("authorization")
            && let Some(a) = crate::xpack::chat::openai::authorization_for(&path, v)
        {
            *v = a;
        }
    }
    // Boxed: `holding` moves it into the request's slot scope, and a debug build copies a moved
    // future on the stack in each frame it passes, once more for every internal call.
    let handled = crate::thread_pool::holding(
        node,
        Box::pin(async {
            match cluster.dialect {
                Dialect::Elasticsearch => handle_inner(cluster, &req, admitted).await,
                // Parsers whose grammar differs between the dialects read `opensearch::active()`.
                Dialect::OpenSearch => crate::opensearch::Scoped::new(handle_inner(cluster, &req, admitted)).await,
            }
        }),
    );
    // A branch's write that may leave a field unembedded (roll previews' masking).
    let mut resp = crate::xpack::inference::semantic::honour_unembedded(cluster, &req, handled).await;
    finish_headers(&mut resp, &req, cluster.dialect);
    resp
}

/// Renders an error that happened before a cluster was found (authentication, limits) the way
/// Elasticsearch renders errors for this request: content negotiation, `pretty`,
/// `error_trace`, `X-elastic-product` (elasticsearch dialect) and `X-Opaque-Id`.
pub fn error_response(e: &EsError, req: &EsRequest, dialect: Dialect) -> EsResponse {
    let query = req.uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    let params = parse_query(query);
    let pretty = flag(&params, "pretty").unwrap_or(false);
    let trace = flag(&params, "error_trace").unwrap_or(false);
    let head = req.method.eq_ignore_ascii_case("HEAD");
    let neg = negotiate(req).ok();
    let mut resp = render_error(e, neg.as_ref(), pretty, trace, Vec::new(), head, dialect);
    finish_headers(&mut resp, req, dialect);
    resp
}

fn finish_headers(resp: &mut EsResponse, req: &EsRequest, dialect: Dialect) {
    match dialect {
        Dialect::Elasticsearch => resp.headers.insert(0, ("X-elastic-product".into(), "Elasticsearch".into())),
        Dialect::OpenSearch => {
            resp.headers.insert(0, ("X-OpenSearch-Version".into(), format!("OpenSearch/{} (opensearch)", crate::version::OPENSEARCH_VERSION)));
            // OpenSearch names the charset of its JSON responses.
            for (k, v) in resp.headers.iter_mut() {
                if k.eq_ignore_ascii_case("content-type") && v == "application/json" {
                    *v = "application/json; charset=UTF-8".into();
                }
            }
        }
    }
    if let Some(o) = req.header("x-opaque-id") {
        resp.headers.push(("X-Opaque-Id".into(), o.to_string()));
    }
}

/// OpenSearch prints exception metadata in another order than Elasticsearch: the bucket order
/// of the `HashMap` it keeps `opensearch.<key>` metadata in (index, resource.id, shard,
/// resource.type, index_uuid).
pub(crate) fn opensearch_error_order(v: &mut Value) {
    const FIRST: &[&str] = &["root_cause", "type", "reason", "index", "resource.id", "shard", "resource.type", "index_uuid"];
    match v {
        Value::Obj(m) => {
            if m.contains_key("type") && m.contains_key("reason") {
                let mut out = crate::json::Map::with_capacity(m.len());
                for k in FIRST {
                    if let Some(x) = m.shift_remove(*k) {
                        out.insert((*k).to_string(), x);
                    }
                }
                for (k, x) in std::mem::take(m) {
                    out.insert(k, x);
                }
                *m = out;
            }
            for x in m.values_mut() {
                opensearch_error_order(x);
            }
        }
        Value::Arr(a) => a.iter_mut().for_each(opensearch_error_order),
        _ => {}
    }
}

fn simple_error(status: u16, msg: &str) -> Value {
    crate::obj! { "error" => msg, "status" => status as i64 }
}

fn render_simple(status: u16, body: Value, extra: Vec<(String, String)>, head: bool) -> EsResponse {
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    headers.extend(extra);
    EsResponse { status, headers, body: Bytes::from(body.to_json()), head, stream: None }
}

/// `MediaTypeHeaderException`. Elasticsearch reports it as its own root cause even when caused by
/// an Elasticsearch exception, so it is built as a plain exception for root-cause guessing.
fn media_error(headers: &str, cause: EsError) -> EsError {
    EsError::java(400, "media_type_header_exception", format!("Invalid media-type value on headers [{headers}]")).caused_by(cause)
}

struct Negotiated {
    accept: Option<MediaType>,
    content: Option<MediaType>,
    compat: Option<u8>,
    /// The `format` parameter, when it names a content type: an error is answered in it too.
    format: Option<XContentType>,
}

fn negotiate(req: &EsRequest) -> Result<Negotiated, EsError> {
    let one = |name: &str| -> Result<Option<&str>, EsError> {
        let vals = req.header_values(name);
        match vals.len() {
            0 => Ok(None),
            1 if vals[0].trim().is_empty() => Err(media_error(name, EsError::illegal_argument(format!("Header [{name}] cannot be empty.")))),
            1 => Ok(Some(vals[0])),
            _ if name == "Accept" => Ok(Some(vals[0])),
            _ => Err(media_error(name, EsError::illegal_argument(format!("Incorrect header [{name}]. Only one value should be provided")))),
        }
    };
    let accept = match one("Accept")? {
        Some(h) => xcontent::parse_accept(h).map_err(|e| media_error("Accept", EsError::illegal_argument(e)))?,
        None => None,
    };
    let content = match one("Content-Type")? {
        Some(h) => xcontent::parse_media_type(h).map_err(|e| media_error("Content-Type", EsError::illegal_argument(e)))?,
        None => None,
    };
    let has_content = !req.body.is_empty();
    let parse_v = |m: &Option<MediaType>| -> Result<Option<u8>, EsError> {
        match m {
            Some(mt) => mt.compatible_with().map_err(|e| media_error("Content-Type, Accept", EsError::java(400, "number_format_exception", e))),
            None => Ok(None),
        }
    };
    let av = parse_v(&accept)?;
    let cv = parse_v(&content)?;
    let shown = |m: &Option<MediaType>| m.as_ref().map(|m| m.original.clone()).unwrap_or_else(|| "null".into());
    let accept_v = av.unwrap_or(9);
    // roll accepts 7 (served as 8) in addition to Elasticsearch's 8 and 9.
    if !(7..=9).contains(&accept_v) {
        return Err(media_error(
            "Content-Type, Accept",
            EsError::status(400, format!("Accept version must be either version 9 or 8, but found {accept_v}. Accept={}", shown(&accept))),
        ));
    }
    if has_content {
        let content_v = cv.unwrap_or(9);
        if !(7..=9).contains(&content_v) {
            return Err(media_error(
                "Content-Type, Accept",
                EsError::status(400, format!("Content-Type version must be either version 9 or 8, but found {content_v}. Content-Type={}", shown(&content))),
            ));
        }
        if av.is_some() && cv.is_some() && content_v != accept_v {
            return Err(media_error(
                "Content-Type, Accept",
                EsError::status(
                    400,
                    format!(
                        "A compatible version is required on both Content-Type and Accept headers if either one has requested a compatible version and the compatible versions must match. Accept={}, Content-Type={}",
                        shown(&accept),
                        shown(&content)
                    ),
                ),
            ));
        }
    }
    let compat = av.or(if has_content { cv } else { None });
    let format = req.uri.split_once('?').and_then(|(_, q)| parse_query(q).into_iter().find(|(k, _)| k == "format")).and_then(|(_, f)| XContentType::from_format(&f));
    Ok(Negotiated { accept, content, compat, format })
}

/// Parses `a=1&b=x%20y` leniently (malformed escapes kept), for rendering errors.
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    split_query(q, &mut |s| Ok(routes::percent_decode(s, true))).unwrap_or_default()
}

/// `RestUtils.decodeQueryString`: `&` or `;` separate parameters, the first `=` splits name and
/// value, a name without `=` gets an empty value, `+` is a space; later values win like
/// Elasticsearch's map. Malformed escapes fail with `decodeComponent`'s message.
pub fn parse_query_strict(q: &str) -> Result<Vec<(String, String)>, String> {
    split_query(q, &mut |s| routes::decode_component(s, true))
}

fn split_query(q: &str, decode: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut name: Option<String> = None;
    let mut pos = 0;
    let b = q.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'=' && name.is_none() {
            if pos != i {
                name = Some(decode(&q[pos..i])?);
            }
            pos = i + 1;
        } else if c == b'&' || c == b';' {
            match name.take() {
                None if pos != i => out.push((decode(&q[pos..i])?, String::new())),
                Some(n) => out.push((n, decode(&q[pos..i])?)),
                None => {}
            }
            pos = i + 1;
        }
    }
    if pos != b.len() {
        match name {
            None => out.push((decode(&q[pos..])?, String::new())),
            Some(n) => out.push((n, decode(&q[pos..])?)),
        }
    } else if let Some(n) = name {
        out.push((n, String::new()));
    }
    Ok(out)
}

/// `RestRequest.paramAsBoolean` for the framework flags: absent is `false`, empty is `true`,
/// anything but `true`/`false` fails.
fn flag(params: &[(String, String)], name: &str) -> Result<bool, EsError> {
    match params.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str()) {
        None => Ok(false),
        Some("" | "true") => Ok(true),
        Some("false") => Ok(false),
        Some(v) => Err(EsError::illegal_argument(format!("Failed to parse value [{v}] as only [true] or [false] are allowed."))),
    }
}

/// A pool slot taken before the request reached its cluster, or the refusal to render once the
/// request is authenticated (as Elasticsearch rejects the transport action's work).
pub type Admitted = Result<crate::thread_pool::Admission, crate::thread_pool::Rejected>;

async fn handle_inner(cluster: &Cluster, req: &EsRequest, admitted: Option<Admitted>) -> EsResponse {
    // Set for the client's request itself, not for the calls it makes to the cluster.
    let audit = crate::xpack::security::audit::enter();
    let (raw_path, query) = req.uri.split_once('?').unwrap_or((&req.uri, ""));
    let raw_path = if raw_path.is_empty() { "/" } else { raw_path };
    let head_req = req.method.eq_ignore_ascii_case("HEAD");
    // What `RestRequest` creation and `RestController` check before routing: the query string
    // and path escapes, the channel's `pretty`/`human` flags, then `error_trace`.
    let params = match parse_query_strict(query) {
        Ok(p) => p,
        Err(msg) => {
            let e = EsError::java(400, "bad_parameter_exception", format!("java.lang.IllegalArgumentException: {msg}")).caused_by(EsError::illegal_argument(msg));
            return render_error(&e, negotiate(req).ok().as_ref(), false, false, Vec::new(), head_req, cluster.dialect);
        }
    };
    if let Err(msg) = routes::decode_component(raw_path, false) {
        return render_error(&EsError::illegal_argument(msg), negotiate(req).ok().as_ref(), false, false, Vec::new(), head_req, cluster.dialect);
    }
    let (pretty, human) = match (flag(&params, "pretty"), flag(&params, "human")) {
        (Ok(p), Ok(h)) => (p, h),
        (Err(e), _) | (_, Err(e)) => return render_error(&e, negotiate(req).ok().as_ref(), false, false, Vec::new(), head_req, cluster.dialect),
    };
    let error_trace = match flag(&params, "error_trace") {
        Ok(t) => t,
        Err(e) => return render_simple(400, simple_error(400, e.reason()), Vec::new(), head_req),
    };
    // Single-valued headers Elasticsearch refuses to see twice (`RestRequest.header`).
    if req.header_values("X-Opaque-Id").len() > 1 {
        let e = EsError::illegal_argument("multiple values for single-valued header [X-Opaque-Id].");
        return render_error(&e, negotiate(req).ok().as_ref(), pretty, error_trace, Vec::new(), head_req, cluster.dialect);
    }

    let neg = match negotiate(req) {
        Ok(n) => n,
        Err(e) => return render_error(&e, None, pretty, error_trace, Vec::new(), head_req, cluster.dialect),
    };

    let Some(method) = Method::parse(&req.method.to_ascii_uppercase()) else {
        let allowed = routes::allowed_methods(cluster.dialect, raw_path);
        let list: Vec<&str> = allowed.iter().map(|m| m.as_str()).collect();
        // Elasticsearch 9.5.5 writes "http" in lower case here.
        let http = if cluster.dialect == Dialect::OpenSearch { "HTTP" } else { "http" };
        let msg = format!("Unexpected {http} method: {}, allowed: [{}]", req.method, list.join(", "));
        return render_simple(405, simple_error(405, &msg), vec![("Allow".into(), list.join(","))], false);
    };

    let route = match routes::route_in(cluster.dialect, method, raw_path) {
        // `_knn_search` is only served to REST API compatibility (v8) requests.
        // The ES|QL federation APIs are only registered with `esql.federation.enabled`.
        Routed::Found(r) if (r.api == Api::KnnSearch && neg.compat != Some(8)) || (crate::xpack::esql::datasources::is_federation_api(r.api) && !crate::xpack::esql::datasources::enabled(cluster)) => {
            let msg = format!("no handler found for uri [{}] and method [{method}]", req.uri);
            return render_simple(400, crate::obj! { "error" => msg }, Vec::new(), head_req);
        }
        Routed::Found(r) => r,
        Routed::MethodNotAllowed(allowed) => {
            let list: Vec<&str> = allowed.iter().map(|m| m.as_str()).collect();
            if method == Method::Options {
                return EsResponse {
                    status: 200,
                    headers: vec![("Allow".into(), list.join(",")), ("content-type".into(), "text/plain; charset=UTF-8".into())],
                    body: Bytes::new(),
                    head: false,
                    stream: None,
                };
            }
            let msg = format!("Incorrect HTTP method for uri [{}] and method [{method}], allowed: [{}]", req.uri, list.join(", "));
            return render_simple(405, simple_error(405, &msg), vec![("Allow".into(), list.join(","))], head_req);
        }
        Routed::NotFound => {
            if method == Method::Options {
                return EsResponse { status: 200, headers: vec![("content-type".into(), "text/plain; charset=UTF-8".into())], body: Bytes::new(), head: false, stream: None };
            }
            let msg = format!("no handler found for uri [{}] and method [{method}]", req.uri);
            return render_simple(400, crate::obj! { "error" => msg }, Vec::new(), head_req);
        }
    };

    // The body's content type.
    let mut body_type = None;
    if !req.body.is_empty() {
        let ct_headers = req.header_values("Content-Type");
        match neg.content.as_ref().and_then(|m| m.xcontent()) {
            Some(t) => body_type = Some(t),
            // OTLP's protobuf, which its intake reads itself (`crate::otlp`).
            None if matches!(route.api, Api::RollOtlpLogs | Api::RollOtlpTraces | Api::RollOtlpMetrics) && crate::otlp::is_protobuf(ct_headers.first().copied()) => {}
            None => {
                let msg = if ct_headers.is_empty() {
                    "Content-Type header is missing".to_string()
                } else {
                    format!("Content-Type header [{}] is not supported", ct_headers.join(","))
                };
                return render_simple(406, simple_error(406, &msg), Vec::new(), head_req);
            }
        }
    }

    let path = routes::percent_decode(raw_path, false);
    let mut ctx = Ctx {
        cluster,
        method,
        api: route.api,
        path: path.clone(),
        uri: req.uri.clone(),
        route,
        params,
        body: req.body.clone(),
        body_type,
        request: req,
        compat: neg.compat,
        response_compat: compat_of(Some(&neg)),
        warnings: Mutex::default(),
        headers: Mutex::new(Vec::new()),
        held: Mutex::new(Vec::new()),
        ingest_nanos: std::sync::atomic::AtomicU64::new(0),
        principal: std::sync::OnceLock::new(),
        read_security: std::sync::OnceLock::new(),
        tenant: std::sync::OnceLock::new(),
        now_ms: crate::time::now_millis(),
        human,
    };

    // The body counts against the `inflight_requests` breaker until it is answered
    // (`RestController.dispatchRequest`, before the handler and its security filter run).
    let in_flight = match crate::breaker::can_trip(ctx.api) {
        true => cluster.breakers.charge_in_flight(cluster, &ctx.state(), req.body.len() as u64).map(Some),
        false => Ok(None),
    };
    // Authentication comes first (Elasticsearch's security REST filter), authorization after
    // the request was parsed (its transport action).
    let charged = in_flight.as_ref().map(|_| ()).map_err(Clone::clone);
    // A `jwt` realm's keys from its URL, fetched now if due: authentication never fetches.
    if req.verified.is_none() && charged.is_ok() {
        crate::xpack::security::jwt::prepare(cluster, req.header("authorization")).await;
    }
    let authenticated = charged.and_then(|_| crate::xpack::security::authenticate(&ctx)).inspect_err(|e| {
        if e.status == 401
            && let Some(a) = &audit
        {
            a.authentication_failed(req);
        }
    });
    if let (Ok(()), Some(a)) = (&authenticated, &audit) {
        a.authenticated(&ctx);
    }
    let authenticated = authenticated.map(|()| {
        // An internal call without credentials inside `internal::as_principal` (a watch running
        // as its owner) is that principal's.
        if ctx.principal.get().is_none()
            && let Some(p) = crate::xpack::internal::acting_principal(req)
        {
            let _ = ctx.principal.set(p);
        }
    });
    let result = match authenticated.and_then(|_| params::check_params(&ctx)) {
        Err(e) => Err(e),
        Ok(()) => {
            // OpenSearch Dashboards' tenants: the request may move to its tenant's index.
            let tenant = match cluster.dialect {
                Dialect::OpenSearch => crate::xpack::security::opensearch::tenants::intercept(&mut ctx).await,
                Dialect::Elasticsearch => Ok(()),
            };
            if let Err(e) = tenant {
                Err(e)
            // OpenSearch (forked before Elasticsearch added this check) ignores a body an API
            // doesn't read.
            } else if !req.body.is_empty() && cluster.dialect != Dialect::OpenSearch && ctx.api.spec_in(cluster.dialect).body == BodySpec::None && !body_ignorable(ctx.api) {
                Err(EsError::illegal_argument(format!("request [{} {}] does not support having a body", method, path)))
            } else if let Err(e) = {
                // A loopback remote's expressions, for an API that reads them as the local
                // request they are: authorized below as that request.
                if let Some(index) = crate::remote::loopback_as_local(&ctx) {
                    ctx.route.params.retain(|(n, _)| *n != "index");
                    ctx.route.params.push(("index", index));
                }
                let authorized = crate::xpack::security::authorize(&ctx).map(|narrowed| {
                    // Wildcards the security layer expanded to the user's authorized indices.
                    if let Some(index) = narrowed {
                        ctx.route.params.retain(|(n, _)| *n != "index");
                        ctx.route.params.push(("index", index));
                    }
                });
                authorized.and_then(|()| crate::remote::refuse_link_beside_loopback(&ctx))
            } {
                Err(e)
            } else {
                if let Some(a) = &audit {
                    a.granted(&ctx);
                }
                // The API's thread pool slot (`es_rejected_execution_exception` when full).
                let admission = match admitted {
                    Some(Ok(a)) => Ok(Some(a)),
                    Some(Err(r)) => Err(crate::thread_pool::rejection_reply(&ctx, &r)),
                    None => crate::thread_pool::admit_request(&ctx).await,
                };
                match admission {
                    Ok(admission) => {
                        // Where a remote wait can give it back (`thread_pool::remote`).
                        let admission = crate::thread_pool::hold(admission);
                        // Not boxed: the handler's future is (`crate::api::dispatch`). Its internal
                        // calls run in its workflow and as its API for a browser key's allowlist.
                        // Its changes of index metadata are made for its principal, and for
                        // whoever's request it runs inside (`security::invariant`).
                        let r = crate::xpack::security::invariant::in_request(&ctx, crate::xpack::security::in_workflow(&ctx, crate::xpack::security::browser::in_request(&ctx, dispatch_off_reactor(&ctx)))).await;
                        drop(admission);
                        r
                    }
                    Err(rejected) => rejected,
                }
            }
        }
    };
    if let (Some(a), Ok(reply)) = (&audit, &result) {
        a.finished(&ctx, reply);
    }
    let mut warnings = warning_headers(&ctx.warnings.lock(), cluster.dialect);
    warnings.append(&mut ctx.headers.lock());
    match result {
        // `GET /` prints pretty unless `pretty` is given (`RestMainAction`).
        Ok(reply) => {
            let pretty = pretty || (matches!(ctx.api, Api::Info | Api::Ping) && !ctx.has_query("pretty"));
            render_reply(&ctx, &neg, reply, pretty, warnings, head_req)
        }
        Err(e) => render_error(&e, Some(&neg), pretty, error_trace, warnings, head_req, cluster.dialect),
    }
}

/// APIs whose handlers run queries, scripts or aggregations synchronously, for as long as
/// the search takes (Elasticsearch runs them on its `search` thread pool, off the network
/// threads). With `allow_partial_search_results`, what one found within its time is its answer.
fn runs_searches(api: Api) -> bool {
    matches!(
        api,
        Api::Search
            | Api::Msearch
            | Api::Count
            | Api::Explain
            | Api::Scroll
            | Api::SearchTemplate
            | Api::MsearchTemplate
            | Api::KnnSearch
            | Api::Termvectors
            | Api::Mtermvectors
            | Api::IndicesValidateQuery
            | Api::TermsEnum
            | Api::RankEval
            | Api::SearchMvt
            | Api::FleetSearch
            | Api::FleetMsearch
            | Api::RollupRollupSearch
            | Api::SearchApplicationSearch
            | Api::GraphExplore
            | Api::EqlSearch
            | Api::EsqlQuery
            | Api::EsqlAsyncQuery
            | Api::SqlQuery
            | Api::Ppl
            | Api::OpenPointInTime
    )
}

/// By-query runs: they scan with a query, and run its scripts, synchronously between their
/// writes. Off the reactor like searches, but a client that disconnects doesn't cancel them
/// (Elasticsearch's by-query REST actions aren't cancellable by their channel).
fn runs_by_query(api: Api) -> bool {
    matches!(api, Api::DeleteByQuery | Api::UpdateByQuery | Api::Reindex)
}

/// APIs by whose name alone it's known that they only list or describe what the cluster holds,
/// or get a document by its id: no query, script or other work their caller sizes.
fn describes(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "info", "ping", "get", "exists", "get_source", "exists_source",
        "cluster.health", "cluster.state", "cluster.stats", "cluster.get_settings", "cluster.pending_tasks",
        "cluster.get_component_template", "cluster.exists_component_template",
        "indices.recovery", "indices.segments", "indices.stats", "indices.resolve_index",
        "nodes.info", "nodes.stats", "tasks.get", "tasks.list", "security.authenticate",
        "snapshot.status", "ingest.get_pipeline", "ilm.get_lifecycle", "ilm.get_status",
        "slm.get_lifecycle", "slm.get_stats", "slm.get_status", "query_rules.list_rulesets",
        // OpenSearch's: ISM policies, and (with the prefix below) the security plugin's reads.
        "ism.get_policy", "ism.get_policies", "ism.explain",
    ];
    const PREFIXES: &[&str] = &["indices.get", "indices.exists", "security.get_", "snapshot.get", "synonyms.get", "query_rules.get_", "plugins_security."];
    (name.starts_with("cat.") && name != "cat.count")
        || EXACT.contains(&name)
        || (PREFIXES.iter().any(|p| name.starts_with(p)) && name != "security.get_token")
}

/// Whether a request of `api` runs on the reactor's own threads, which also read and answer
/// everybody else's (and every other product's): the exceptions, named here. Every other one may
/// take as long as its caller likes, so it runs aside: a search, a script tried out, a `_bulk`
/// (hundreds of milliseconds of indexing: with those on the reactor a search's request waited for
/// a worker to be read at all, 406 ms at p99 with the search itself taking 36 ms;
/// docs/benchmarks/search.md, "Searches ahead of bulk").
fn stays_on_reactor(api: Api) -> bool {
    static STAYS: std::sync::LazyLock<Vec<bool>> = std::sync::LazyLock::new(|| {
        // These wait for somebody else, for minutes perhaps, and would hold a thread meanwhile:
        // for a model's answer, or the end of a search that runs by itself. What is computed for
        // a single document (which a model may embed first) leaves the reactor by itself when it
        // takes long (`computing`); going aside for every one cost half of their rate.
        let waits = |n: &str| n.starts_with("inference.") || matches!(n, "index" | "create" | "update" | "ml.predict" | "roll.chat.answer" | "roll.chat.completions" | "async_search.get" | "eql.get" | "esql.async_query_get" | "sql.get_async");
        routes::ALL_APIS.iter().map(|a| describes(a.name()) || waits(a.name())).collect()
    });
    STAYS[api as usize]
}

/// Whether this thread is a tokio worker that may hand its other tasks to another thread.
pub(crate) fn can_block_in_place() -> bool {
    tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
}

/// Runs the API handler. All but those that [stay](stays_on_reactor) run with their worker
/// thread taken out of the reactor (`block_in_place`): the worker's other connections move to
/// another thread, so a long search or bulk doesn't stall `GET /`, `_cluster/health` or searches
/// behind it. Run on the
/// worker itself, it would also stall the runtime's I/O and timers when that worker was the
/// last to poll them: other workers take the I/O driver over only when there is work to steal.
///
/// The node's cap on one request ([`crate::search::MAX_TIME`]) starts here, once the request
/// holds its thread pool slot:
/// - One that only reads ends as a whole when it has passed, and with its client.
/// - One that writes isn't cut off: its documents share the cap for what is computed for them
///   ([`crate::computing`]), and one that doesn't get done is its own error.
/// - A by-query run goes on for as long as there are documents; each of its searches, and what it
///   computes for each document, is capped.
///
/// On a runtime that can't block in place, the searches fix their own limits: a guard held across
/// an `.await` there would hand this request's limit to the next one on the thread.
async fn dispatch_off_reactor(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let reads = only_reads(ctx.method.as_str(), ctx.api);
    let handled = Box::pin(async {
        if reads || runs_by_query(ctx.api) { crate::api::dispatch(ctx).await } else { crate::computing::shared(ctx.cluster, matches!(ctx.api, Api::Bulk), crate::api::dispatch(ctx)).await }
    });
    if stays_on_reactor(ctx.api) || !can_block_in_place() {
        let _task = crate::tasks::RequestTask::start(ctx);
        return handled.await;
    }
    steps::aside(|| {
        // Registered on the thread the search runs on (the task is thread-bound).
        let _task = crate::tasks::RequestTask::start(ctx);
        let _bound = reads.then(|| crate::search::bound_request(ctx.cluster)).flatten();
        match tokio::runtime::Handle::current().block_on(handled) {
            // A deadline that interrupted a phase with no partial answer is the search's timeout.
            Err(e) if crate::search::limit_passed() => Err(crate::search::timeout_error(e)),
            // What was told to end half way (a pattern finds nothing then) is no answer either.
            Ok(_) if reads && !runs_searches(ctx.api) && thread_time::over().is_some() => Err(crate::search::search_timeout_error()),
            r => r,
        }
    })
}

/// Runs `f` with the context `req` would get, without running its handler or any check
/// (`None` when it doesn't route): a task's description re-parses the request it describes.
pub(crate) fn with_ctx<R>(cluster: &Cluster, req: &EsRequest, f: impl FnOnce(&Ctx) -> R) -> Option<R> {
    let (raw_path, query) = req.uri.split_once('?').unwrap_or((&req.uri, ""));
    let raw_path = if raw_path.is_empty() { "/" } else { raw_path };
    let params = parse_query_strict(query).ok()?;
    let neg = negotiate(req).ok()?;
    let method = Method::parse(&req.method.to_ascii_uppercase())?;
    let Routed::Found(route) = routes::route_in(cluster.dialect, method, raw_path) else { return None };
    let ctx = Ctx {
        cluster,
        method,
        api: route.api,
        path: routes::percent_decode(raw_path, false),
        uri: req.uri.clone(),
        route,
        params,
        body: req.body.clone(),
        body_type: neg.content.as_ref().and_then(|m| m.xcontent()),
        request: req,
        compat: neg.compat,
        response_compat: compat_of(Some(&neg)),
        warnings: Mutex::default(),
        headers: Mutex::new(Vec::new()),
        held: Mutex::new(Vec::new()),
        ingest_nanos: std::sync::atomic::AtomicU64::new(0),
        principal: std::sync::OnceLock::new(),
        read_security: std::sync::OnceLock::new(),
        tenant: std::sync::OnceLock::new(),
        now_ms: crate::time::now_millis(),
        human: false,
    };
    Some(f(&ctx))
}

/// Sets a search's cancellation flag when dropped without [`CancelOnDrop::disarm`]: the
/// request's future was dropped because its client disconnected.
struct CancelOnDrop(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

impl CancelOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(c) = &self.0 {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// `tokio::spawn` for work a request hands to a task of its own and doesn't wait for (a by-query
/// run in the background, a snapshot restore, a relevance experiment): the task's CPU, on every
/// thread it runs on, is charged to the request's cluster as the request's own is
/// (`search_index::cpu`; metered as request CPU). Its changes of index metadata are still made
/// for the request's callers (`security::invariant::carried`).
pub(crate) fn spawn_charged<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(search_index::cpu::Charged::new(search_index::cpu::current(), crate::xpack::security::invariant::carried(fut)))
}

/// Whether `method` `uri` only reads what the cluster holds, running no query, script or other
/// work its caller sizes: the reads that stay free at a spend cap (`search_server::node::billable`).
/// A list of what's free rather than of what isn't, so a new API is billable until it's named here:
/// `GET /` and the `_cat` listings (but `_cat/count`, a query), getting documents by id, indices'
/// and data streams' metadata, settings, mappings, templates, aliases and stats, cluster health,
/// state and settings, nodes' info and stats, tasks, the security plugin's reads, snapshots and
/// repositories, synonyms sets, query rulesets, pipelines, lifecycle policies; on OpenSearch the
/// security plugin's reads (users, roles, mappings, account) and ISM policies.
pub fn reads_only(dialect: Dialect, method: &str, uri: &str) -> bool {
    if !matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD") {
        return false;
    }
    let raw_path = uri.split_once('?').map(|(p, _)| p).unwrap_or(uri);
    let Some(m) = Method::parse(&method.to_ascii_uppercase()) else { return false };
    let Routed::Found(r) = routes::route_in(dialect, m, if raw_path.is_empty() { "/" } else { raw_path }) else { return false };
    describes(r.api.name())
}

/// What a request does when its client disconnects, read from its route once
/// ([`on_disconnect`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnDisconnect {
    /// It computes and only reads, as a search does: [`handle_shared_admitted`] runs it on a
    /// thread of its own and cancels it when its future is dropped.
    pub apart: bool,
    /// It stops with its client: a search, or another request that only reads. Everything else
    /// runs to its end, as on Elasticsearch, which cancels only what runs on a
    /// `RestCancellableNodeClient` (the searches): every write, a by-query run, an index's
    /// creation, a snapshot, and a call to an inference endpoint. The server keeps running such a
    /// request after its client goes (`search_server::node::Lease::acquire_and_serve`).
    pub stops: bool,
}

/// [`OnDisconnect`] for `method` `uri` on a cluster of `dialect`. Besides a search, only a
/// `POST` known to read stops: its action, the name authorization knows it by, is listed
/// ([`privileges::listed_action`], never a name-built guess) and reads (`indices:data/read/…`,
/// `indices:monitor/…` or `cluster:monitor/…`), or it's one of the reads Elasticsearch files
/// under an admin action (`_analyze`, a pipeline's simulation, a datafeed's preview, the security queries). A call to an
/// inference endpoint completes, as Elasticsearch lets it answer. Completing is the safe side:
/// a read that runs on costs a permit and some CPU, a write cut short can leave a state save
/// without its publish.
///
/// [`privileges::listed_action`]: crate::xpack::security::privileges::listed_action
pub fn on_disconnect(dialect: Dialect, method: &str, uri: &str) -> OnDisconnect {
    let Some(api) = api_of(dialect, method, uri) else { return OnDisconnect::default() };
    OnDisconnect { apart: only_reads(method, api) && !stays_on_reactor(api), stops: runs_searches(api) || post_reads(method, api) }
}

/// Whether a `method` request of `api` changes nothing: a search, a `GET` but the two that Elasticsearch
/// also takes as one (`_flush`, `_refresh`), or a `POST` known to read ([`post_reads`]).
fn only_reads(method: &str, api: Api) -> bool {
    let get = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
    runs_searches(api) || if get { !matches!(api, Api::IndicesFlush | Api::IndicesRefresh) } else { post_reads(method, api) }
}

fn post_reads(method: &str, api: Api) -> bool {
    let name = api.name();
    if !method.eq_ignore_ascii_case("POST") || name.starts_with("inference.") {
        return false;
    }
    if matches!(name, "indices.analyze" | "ml.preview_datafeed" | "ingest.simulate" | "simulate.ingest") || name.starts_with("security.query_") {
        return true;
    }
    // Closing a cursor frees it, as a scroll's or a point in time's clear does: it completes.
    if name == "sql.clear_cursor" {
        return false;
    }
    crate::xpack::security::privileges::listed_action(name)
        .is_some_and(|(_, action)| ["indices:data/read/", "indices:monitor/", "cluster:monitor/"].iter().any(|p| action.starts_with(p)))
}

fn api_of(dialect: Dialect, method: &str, uri: &str) -> Option<Api> {
    let raw_path = uri.split_once('?').map(|(p, _)| p).unwrap_or(uri);
    let m = Method::parse(&method.to_ascii_uppercase())?;
    match routes::route_in(dialect, m, if raw_path.is_empty() { "/" } else { raw_path }) {
        Routed::Found(r) => Some(r.api),
        _ => None,
    }
}

/// [`handle`] for a cluster the caller shares: a search, or another request that computes and only
/// reads (a script tried out, `_analyze`), runs on a blocking thread and is
/// cancelled when this future is dropped (the client closed the connection), as
/// Elasticsearch cancels a search task whose REST channel closed
/// (`RestCancellableNodeClient`). Its scripts and collectors poll the flag, so a script that
/// loops forever stops instead of burning a core.
pub async fn handle_shared(cluster: &std::sync::Arc<Cluster>, req: EsRequest) -> EsResponse {
    let apart = on_disconnect(cluster.dialect, &req.method, &req.uri).apart;
    handle_shared_admitted(cluster, req, apart, None, None).await
}

/// [`handle_shared`] for a request whose pool slot the caller took, holding `node`'s slots too
/// ([`handle_admitted`]); `apart`: whether it runs [apart](OnDisconnect::apart), which the caller read already.
pub async fn handle_shared_admitted(cluster: &std::sync::Arc<Cluster>, req: EsRequest, apart: bool, admitted: Option<Admitted>, node: Option<std::sync::Arc<dyn crate::thread_pool::NodeSlots>>) -> EsResponse {
    // A client's request: its audit context covers the calls it makes to the cluster too.
    let audit = crate::xpack::security::audit::scope(cluster, &req);
    if !apart || !can_block_in_place() {
        return crate::xpack::security::audit::run(audit, handle_admitted(cluster, req, admitted, node)).await;
    }
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut guard = CancelOnDrop(Some(flag.clone()));
    let cluster = cluster.clone();
    let rt = tokio::runtime::Handle::current();
    // The search's CPU on the blocking thread is the request's (`search_index::cpu`).
    let sink = search_index::cpu::current();
    let task = tokio::task::spawn_blocking(move || {
        let ctl = search_index::search::SearchControl { cancelled: Some(flag), ..Default::default() };
        let _ambient = search_index::search::set_ambient_control(Some(ctl));
        search_index::cpu::charge(sink, || rt.block_on(crate::xpack::security::audit::run(audit, handle_admitted(&cluster, req, admitted, node))))
    });
    let r = task.await;
    guard.disarm();
    match r {
        Ok(resp) => resp,
        Err(e) => {
            let e = EsError::new(500, "exception", format!("the search failed: {e}"));
            render_error(&e, None, false, false, Vec::new(), false, Dialect::Elasticsearch)
        }
    }
}

/// APIs whose handlers read a body even though the spec doesn't declare one.
fn body_ignorable(api: Api) -> bool {
    // `_cat/count` takes a query in its body (`RestCountAction`).
    matches!(api, Api::IndicesGet | Api::Info | Api::Ping | Api::CatCount)
}

fn warning_headers(warnings: &IndexSet<String>, dialect: Dialect) -> Vec<(String, String)> {
    let prefix = match dialect {
        Dialect::Elasticsearch => crate::version::warning_prefix(),
        Dialect::OpenSearch => crate::version::opensearch_warning_prefix(),
    };
    warnings.iter().map(|w| ("Warning".to_string(), format!("{prefix} \"{}\"", params::escape_warning(w)))).collect()
}

fn response_type(ctx_format: Option<&str>, neg: Option<&Negotiated>) -> XContentType {
    if let Some(f) = ctx_format
        && let Some(t) = XContentType::from_format(f)
    {
        return t;
    }
    if let Some(n) = neg {
        if let Some(t) = n.format {
            return t;
        }
        if let Some(t) = n.accept.as_ref().and_then(|a| a.xcontent()) {
            return t;
        }
        if let Some(t) = n.content.as_ref().and_then(|c| c.xcontent()) {
            return t;
        }
    }
    XContentType::Json
}

fn compat_of(neg: Option<&Negotiated>) -> Option<u8> {
    let n = neg?;
    // The response is versioned when the request asked for a version.
    n.accept.as_ref().and_then(|a| a.compatible_with().ok().flatten()).or(n.compat.filter(|_| n.accept.is_none()))
}

fn render_error(e: &EsError, neg: Option<&Negotiated>, pretty: bool, trace: bool, warnings: Vec<(String, String)>, head: bool, dialect: Dialect) -> EsResponse {
    // An error whose answer is plain text (OpenSearch Security's `Unauthorized`).
    if let Some(Value::Str(text)) = e.hidden("plain_body") {
        let mut headers = vec![("content-type".to_string(), "text/plain; charset=UTF-8".to_string())];
        headers.extend(e.headers().iter().flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone()))));
        return EsResponse { status: e.status, headers, body: Bytes::from(text.clone()), head, stream: None };
    }
    let ty = response_type(None, neg);
    let mut v = e.to_body_with(trace, dialect == Dialect::OpenSearch);
    if dialect == Dialect::OpenSearch {
        opensearch_error_order(&mut v);
    }
    let body = xcontent::render(&v, ty, pretty);
    let mut headers = vec![("content-type".to_string(), ty.content_type(compat_of(neg)))];
    for (k, vs) in e.headers() {
        for v in vs {
            headers.push((k.clone(), v.clone()));
        }
    }
    headers.extend(warnings);
    EsResponse { status: e.status, headers, body: Bytes::from(body), head, stream: None }
}

fn render_reply(ctx: &Ctx, neg: &Negotiated, reply: Reply, pretty: bool, warnings: Vec<(String, String)>, head: bool) -> EsResponse {
    let mut headers = Vec::new();
    let mut stream = None;
    let (status, body) = match reply {
        Reply::Empty(status) => {
            headers.push(("content-type".to_string(), "text/plain; charset=UTF-8".to_string()));
            (status, Bytes::new())
        }
        Reply::Raw(status, ct, bytes) => {
            headers.push(("content-type".to_string(), ct));
            (status, bytes)
        }
        Reply::Stream(status, ct, s) => {
            headers.push(("content-type".to_string(), ct));
            stream = Some(Streamed::new(s));
            (status, Bytes::new())
        }
        Reply::Table(table) => match crate::api::cat::render(ctx, &table, neg.accept.as_ref()) {
            Ok((ct, bytes)) => {
                headers.push(("content-type".to_string(), ct));
                (200, bytes)
            }
            Err(e) => return render_error(&e, Some(neg), pretty, false, warnings, head, ctx.cluster.dialect),
        },
        Reply::Body(status, v) => {
            let ty = response_type(ctx.query("format"), Some(neg));
            let v = match ctx.query("filter_path").map(FilterPath::parse) {
                Some(Ok(Some(fp))) => {
                    // Filters look inside pre-rendered JSON (`json::raw`).
                    let mut v = v;
                    crate::json::raw::materialize(&mut v);
                    fp.apply(v)
                }
                Some(Err(msg)) => return render_error(&EsError::illegal_argument(msg), Some(neg), pretty, false, warnings, head, ctx.cluster.dialect),
                _ => v,
            };
            headers.push(("content-type".to_string(), ty.content_type(compat_of(Some(neg)))));
            (status, Bytes::from(xcontent::render(&v, ty, pretty)))
        }
    };
    headers.extend(warnings);
    EsResponse { status, headers, body, head, stream }
}

#[cfg(test)]
mod tests;
