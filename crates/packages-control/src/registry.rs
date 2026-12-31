//! `/v2`: the OCI Distribution API with Docker's token authentication (docs/packages/http-api.md,
//! "Registry"). Every request is decided on its own: a registry token is looked up by its hash
//! and its credential re-resolved, then the caller's permission on the package asked again.
// A refusal here is the registry's answer itself (an axum `Response`), carried up with `?`.
#![allow(clippy::result_large_err)]

use crate::owners::{Caller, OwnerInfo};
use crate::store::{self, PackageRow};
use crate::uploads::{self, ChunkError, db_err};
use crate::{Packages, TOKEN_PREFIX};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use code_sql::{OptionalExtension, params};
use oci_proto::auth::{Action, Scope, TokenAnswer};
use oci_proto::manifest::{self, Platform};
use oci_proto::{Code, Digest, OciError, Reference, Route, media, names};
use roll_auth::scope::Action as Act;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

type S = State<Arc<Packages>>;

pub fn router(pk: Arc<Packages>) -> axum::Router {
    axum::Router::new()
        .route("/v2/", any(base))
        .route("/v2/token", axum::routing::get(token).post(token))
        .route("/v2/{*rest}", any(dispatch))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state(pk)
}

// ── answers ──

fn with_version(mut r: Response) -> Response {
    r.headers_mut().insert("docker-distribution-api-version", HeaderValue::from_static(oci_proto::API_VERSION));
    r
}

pub(crate) fn oci(e: OciError) -> Response {
    let status = StatusCode::from_u16(e.status).unwrap_or(StatusCode::BAD_REQUEST);
    with_version((status, axum::Json(e.body())).into_response())
}

fn challenge(pk: &Packages, scope: Option<String>, insufficient: bool) -> Response {
    let mut r = oci(OciError::new(Code::Unauthorized));
    let c = oci_proto::auth::challenge(&pk.config.realm(), &pk.config.host(), scope.as_deref(), insufficient);
    if let Ok(v) = HeaderValue::from_str(&c) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

fn hv(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn empty(status: StatusCode, headers: &[(&'static str, String)]) -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = status;
    for (k, v) in headers {
        r.headers_mut().insert(*k, hv(v));
    }
    with_version(r)
}

fn unavailable(e: impl std::fmt::Display) -> Response {
    tracing::warn!(error = %e, "packages: a lookup failed");
    oci(OciError::msg(Code::Denied, "roll packages couldn't check access just now; try again").with_status(503))
}

// ── who's asking ──

/// A request's caller, and the registry token it came with (its access is a ceiling).
pub(crate) struct Authed {
    pub caller: Caller,
    pub token: Option<Vec<Granted>>,
    /// A credential was presented (a wrong one is 401, never treated as anonymous).
    pub presented: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct Granted {
    pub name: String,
    pub actions: Vec<Action>,
}

fn authorization(headers: &HeaderMap) -> Option<(String, String)> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = v.split_once(' ')?;
    Some((scheme.to_ascii_lowercase(), value.trim().to_string()))
}

fn basic_password(value: &str) -> Option<String> {
    use base64::Engine;
    let decoded = base64::engine::general_purpose::STANDARD.decode(value).ok()?;
    let s = String::from_utf8(decoded).ok()?;
    s.split_once(':').map(|(_, p)| p.to_string())
}

/// The caller a grant the gate decided makes: the person a token of their own acts as, else the
/// operator's narrowed by it.
pub(crate) fn grant_caller(ext: &axum::http::Extensions) -> Option<Caller> {
    let g = roll_auth::Grant::on(ext)?.clone();
    let subject = match ext.get::<roll_auth::SignedIn>() {
        Some(p) if !p.admin => crate::Subject::Person(p.clone()),
        _ => crate::Subject::Operator,
    };
    Some(Caller { subject, handle: Some(format!("grant:{}", g.id)), grant: Some(g), internal: false })
}

/// Who a `/v2` request is. `Err`: its answer (401 for a credential that doesn't resolve).
async fn authed(pk: &Packages, headers: &HeaderMap, ext: &axum::http::Extensions) -> Result<Authed, Response> {
    if let Some(c) = grant_caller(ext) {
        return Ok(Authed { caller: c, token: None, presented: true });
    }
    let secret = match authorization(headers) {
        Some((s, v)) if s == "bearer" => Some(v),
        Some((s, v)) if s == "basic" => Some(basic_password(&v).ok_or_else(|| challenge(pk, None, false))?),
        Some(_) => return Err(challenge(pk, None, false)),
        None => None,
    };
    if let Some(t) = secret.as_deref().filter(|t| t.starts_with(TOKEN_PREFIX)) {
        if t == crate::ANONYMOUS_TOKEN {
            return Ok(Authed { caller: Caller::anonymous(), token: None, presented: false });
        }
        let now = pk.now();
        let row: Option<(String, String, bool)> = pk
            .db
            .read(|c| c.query_row("SELECT principal, access, internal FROM tokens WHERE hash = ? AND kind = 'bearer' AND expires_at > ?", params![Packages::hash(t), now], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))).optional())
            .map_err(unavailable)?;
        let Some((principal, access, internal)) = row else { return Err(challenge(pk, None, false)) };
        let mut caller = resolve(pk, &principal).await?.ok_or_else(|| challenge(pk, None, false))?;
        caller.internal |= internal;
        let access: Vec<Granted> = serde_json::from_str(&access).unwrap_or_default();
        return Ok(Authed { caller, token: Some(access), presented: true });
    }
    match pk.credentials.authenticate(secret.as_deref()).await.map_err(unavailable)? {
        Some(c) => Ok(Authed { caller: c, token: None, presented: secret.is_some() }),
        None if secret.is_some() => Err(challenge(pk, None, false)),
        None => Ok(Authed { caller: Caller::anonymous(), token: None, presented: false }),
    }
}

/// A credential handle as it is now (`anonymous` stands for nobody).
async fn resolve(pk: &Packages, handle: &str) -> Result<Option<Caller>, Response> {
    if handle == "anonymous" {
        return Ok(Some(Caller::anonymous()));
    }
    pk.credentials.resolve(handle).await.map_err(unavailable)
}

/// What a request on a package is allowed: the owner and the package (when it exists), or the
/// answer: 401 with a challenge for no caller or a token without the action, 403 for a caller who
/// may read, else 404.
pub(crate) struct Target {
    pub owner: OwnerInfo,
    pub name: String,
    pub full: String,
    pub package: Option<PackageRow>,
}

/// Whether a registry token's access (when the request came with one) has `action` on `full`.
fn token_allows(a: &Authed, full: &str, action: Action) -> bool {
    match &a.token {
        None => true,
        Some(access) => access.iter().any(|g| g.name == full && g.actions.contains(&action)),
    }
}

fn public_now(pk: &Packages, p: Option<&PackageRow>) -> bool {
    match p {
        Some(p) => pk.public_now(p),
        None => false,
    }
}

async fn decide(pk: &Packages, a: &Authed, full: &str, action: Action) -> Result<Target, Response> {
    let Some((owner_name, name)) = names::split_full_name(full) else {
        return Err(oci(OciError::msg(Code::NameInvalid, "names are <owner>/<name>: lowercase, one to five parts")));
    };
    let scope = Some(Scope::render(full, &[action]));
    let owner = match pk.owners.owner(owner_name).map_err(unavailable)? {
        Some(o) => o,
        None if !a.presented => return Err(challenge(pk, scope, false)),
        None => return Err(oci(OciError::new(Code::NameUnknown))),
    };
    let package = pk.db.read(|c| store::package(c, &owner.id, name)).map_err(unavailable)?;
    // The token's scope doesn't have it: a fresh one names the scope (a public package's pulls
    // don't need one).
    if !token_allows(a, full, action) && !(action == Action::Pull && public_now(pk, package.as_ref())) {
        return Err(challenge(pk, scope, true));
    }
    let act = match action {
        Action::Pull => Act::Read,
        Action::Push => Act::Write,
        Action::Delete => Act::Delete,
    };
    let t = Target { owner: owner.clone(), name: name.to_string(), full: full.to_string(), package: package.clone() };
    if pk.may(&a.caller, &owner.id, full, package.as_ref(), act).await.map_err(unavailable)? {
        return Ok(t);
    }
    if !a.presented && a.caller.is_anonymous() {
        return Err(challenge(pk, scope, false));
    }
    if act != Act::Read && pk.may(&a.caller, &owner.id, full, package.as_ref(), Act::Read).await.map_err(unavailable)? {
        return Err(oci(OciError::new(Code::Denied)));
    }
    Err(oci(OciError::new(Code::NameUnknown)))
}

/// The package a read is of: it exists and isn't in the trash. (One a push is still filling
/// reads for its readers only: `decide` asked; nothing unpublished is public.)
fn readable(t: &Target) -> Result<&PackageRow, Response> {
    match &t.package {
        Some(p) if p.deleted_at.is_none() => Ok(p),
        _ => Err(oci(OciError::new(Code::NameUnknown))),
    }
}

/// The package a push goes to, made when it doesn't exist. A package in the trash refuses it.
fn writable(pk: &Packages, t: &Target, by: &str) -> Result<PackageRow, Response> {
    if let Some(p) = &t.package
        && p.deleted_at.is_some()
    {
        return Err(oci(OciError::msg(Code::Denied, "this package is in the trash: restore it first")));
    }
    let now = pk.now();
    let p = pk.db.write(|c| store::ensure_package(c, &t.owner.id, &t.name, by, now)).map_err(|e| oci(db_err(e)))?;
    if p.deleted_at.is_some() {
        return Err(oci(OciError::msg(Code::Denied, "this package is in the trash: restore it first")));
    }
    Ok(p)
}

fn by(caller: &Caller) -> String {
    serde_json::to_string(&caller.identity()).unwrap_or_default()
}

// ── /v2/ and /v2/token ──

async fn base(State(pk): S, req: Request) -> Response {
    let (parts, _) = req.into_parts();
    let a = match authed(&pk, &parts.headers, &parts.extensions).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if a.caller.is_anonymous() {
        return challenge(&pk, None, false);
    }
    with_version(axum::Json(json!({})).into_response())
}

async fn token(State(pk): S, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let now = pk.now();
    let failed = format!("fail:{}", address(&parts).unwrap_or_default());
    if pk.limits.count(&failed, now) >= 10 {
        return too_many(60);
    }
    // The query, or an OAuth2 form (containerd's `grant_type=password`).
    let mut q: Vec<(String, String)> = parts.uri.query().map(parse_query).unwrap_or_default();
    let mut password = None;
    if parts.method == Method::POST {
        let Ok(bytes) = axum::body::to_bytes(body, 16 << 10).await else {
            return (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(json!({ "error": "invalid_request" }))).into_response();
        };
        let form = parse_query(&String::from_utf8_lossy(&bytes));
        match form.iter().find(|(k, _)| k == "grant_type").map(|(_, v)| v.as_str()) {
            Some("password") | None => {}
            Some(_) => return (StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "unsupported_grant_type" }))).into_response(),
        }
        password = form.iter().find(|(k, _)| k == "password").map(|(_, v)| v.clone());
        q.extend(form);
    }
    if let Some((_, s)) = q.iter().find(|(k, _)| k == "service")
        && !s.is_empty()
        && !s.eq_ignore_ascii_case(&pk.config.host())
    {
        return oci(OciError::msg(Code::Denied, format!("this registry's service is {}", pk.config.host())).with_status(400));
    }
    // Who: a grant the gate decided, else the password (Basic or the form), else nobody.
    let caller = if let Some(c) = grant_caller(&parts.extensions) {
        c
    } else {
        let secret = password.or_else(|| match authorization(&parts.headers) {
            Some((s, v)) if s == "basic" => basic_password(&v),
            Some((s, v)) if s == "bearer" && !v.starts_with(TOKEN_PREFIX) => Some(v),
            _ => None,
        });
        match pk.credentials.authenticate(secret.as_deref()).await {
            Ok(Some(c)) => c,
            Ok(None) if secret.is_some() => {
                if !pk.limits.hit(&failed, 10, now) {
                    return too_many(60);
                }
                return challenge(&pk, None, false);
            }
            Ok(None) => Caller::anonymous(),
            Err(e) => return unavailable(e),
        }
    };
    let issued_at = chrono::DateTime::from_timestamp_millis(now).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let Some(handle) = caller.handle.clone() else {
        let t = crate::ANONYMOUS_TOKEN.to_string();
        return with_version(axum::Json(TokenAnswer { token: t.clone(), access_token: t, expires_in: crate::TOKEN_SECONDS as u64, issued_at }).into_response());
    };
    if !pk.limits.hit(&format!("mint:{handle}"), pk.config.mint_rate, now) {
        return too_many(60);
    }
    // Each scope: what the caller may do now, never more than asked (`*` is pull and push).
    let asked: Vec<Scope> = q.iter().filter(|(k, _)| k == "scope").flat_map(|(_, v)| Scope::parse_all(v)).filter(|s| s.is_repository()).take(32).collect();
    let mut granted: Vec<Granted> = Vec::new();
    for s in asked {
        let actions = match grantable(&pk, &caller, &s.name, &s.actions).await {
            Ok(a) => a,
            Err(e) => return unavailable(e),
        };
        granted.push(Granted { name: s.name, actions });
    }
    let t = roll_auth::credentials::new_secret(TOKEN_PREFIX);
    let access = serde_json::to_string(&granted).unwrap_or_else(|_| "[]".into());
    let expires = now + crate::TOKEN_SECONDS * 1000;
    if let Err(e) = pk.db.write(|c| c.execute("INSERT INTO tokens (hash, kind, principal, access, target, internal, created_at, expires_at) VALUES (?, 'bearer', ?, ?, NULL, ?, ?, ?)", params![Packages::hash(&t), handle, access, caller.internal, now, expires])) {
        return unavailable(e);
    }
    with_version(axum::Json(TokenAnswer { token: t.clone(), access_token: t, expires_in: crate::TOKEN_SECONDS as u64, issued_at }).into_response())
}

/// Whose requests are counted together: an address, or an IPv6 one's /64, all of which one host has.
fn address(parts: &Parts) -> Option<String> {
    let ip = parts.extensions.get::<roll_auth::ClientIp>()?.0.to_canonical();
    Some(match ip {
        std::net::IpAddr::V6(v6) => std::net::Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64).to_string(),
        v4 => v4.to_string(),
    })
}

fn too_many(secs: u64) -> Response {
    let mut r = oci(OciError::new(Code::TooManyRequests));
    r.headers_mut().insert(header::RETRY_AFTER, hv(&secs.to_string()));
    r
}

/// The subset of `asked` the caller may do to `full` now. A package it can't read is granted
/// nothing, and the answer never says whether it exists.
pub(crate) async fn grantable(pk: &Packages, caller: &Caller, full: &str, asked: &[Action]) -> Result<Vec<Action>, String> {
    let Some((owner_name, name)) = names::split_full_name(full) else { return Ok(Vec::new()) };
    let Some(owner) = pk.owners.owner(owner_name)? else { return Ok(Vec::new()) };
    let p = pk.db.read(|c| store::package(c, &owner.id, name)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for a in asked {
        let act = match a {
            Action::Pull => Act::Read,
            Action::Push => Act::Write,
            Action::Delete => Act::Delete,
        };
        if pk.may(caller, &owner.id, full, p.as_ref(), act).await? {
            out.push(*a);
        }
    }
    Ok(out)
}

pub(crate) fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let dec = |s: &str| percent_encoding::percent_decode_str(&s.replace('+', " ")).decode_utf8_lossy().into_owned();
            (dec(k), dec(v))
        })
        .collect()
}

// ── the rest of /v2 ──

async fn dispatch(State(pk): S, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    let rest = path.strip_prefix("/v2/").unwrap_or("");
    let Some(route) = Route::parse(rest) else {
        return oci(OciError::msg(Code::NameUnknown, "no such registry route"));
    };
    let q = parts.uri.query().map(parse_query).unwrap_or_default();
    let [t, digest, mount, from, n, last, artifact_type] = ["_t", "digest", "mount", "from", "n", "last", "artifactType"].map(|k| param(&q, k));
    let m = parts.method.clone();
    let (read, head) = (m == Method::GET || m == Method::HEAD, m == Method::HEAD);
    let req = Req { parts, body };
    let unsupported = || oci(OciError::msg(Code::Unsupported, "that method isn't served here"));
    match route {
        Route::Base => base(State(pk), Request::from_parts(req.parts, req.body)).await,
        Route::Catalog => oci(OciError::msg(Code::Unsupported, "roll doesn't list every repository (/v2/_catalog)")),
        Route::Manifest { name, reference } => {
            if read {
                get_manifest(&pk, req, &name, &reference, head).await
            } else if m == Method::PUT {
                put_manifest(&pk, req, &name, &reference).await
            } else if m == Method::DELETE {
                delete_manifest(&pk, req, &name, &reference).await
            } else {
                unsupported()
            }
        }
        Route::Blob { name, digest: d } => {
            if read {
                get_blob(&pk, req, &name, &d, head, t).await
            } else if m == Method::DELETE {
                delete_blob(&pk, req, &name, &d).await
            } else {
                unsupported()
            }
        }
        Route::Uploads { name } if m == Method::POST => start_upload(&pk, req, &name, digest, mount, from).await,
        Route::Upload { name, id } => upload_request(&pk, req, m, &name, &id, t, digest).await,
        Route::Tags { name } if m == Method::GET => tags(&pk, req, &name, n, last).await,
        Route::Referrers { name, digest: d } if m == Method::GET => referrers(&pk, req, &name, &d, artifact_type, last).await,
        _ => unsupported(),
    }
}

fn param(q: &[(String, String)], k: &str) -> Option<String> {
    q.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

/// A request taken apart, so nothing that isn't `Sync` is held across an await.
struct Req {
    parts: Parts,
    body: Body,
}

/// How many blobs an anonymous address may ask for, for each of its other requests ([`crate::Config::anon_rate`]).
const BLOBS_A_MANIFEST: u32 = 10;

async fn auth_for(pk: &Packages, parts: &Parts, name: &str, action: Action) -> Result<(Authed, Target), Response> {
    let a = authed(pk, &parts.headers, &parts.extensions).await?;
    // Blobs have a count of their own: an image has many.
    if a.caller.is_anonymous()
        && let Some(ip) = address(parts)
    {
        let blob = parts.uri.path().contains("/blobs/");
        let (kind, most) = if blob { ("anon-blob", pk.config.anon_rate.saturating_mul(BLOBS_A_MANIFEST)) } else { ("anon", pk.config.anon_rate) };
        if !pk.limits.hit(&format!("{kind}:{ip}"), most, pk.now()) {
            return Err(too_many(60));
        }
    }
    let t = decide(pk, &a, name, action).await?;
    Ok((a, t))
}

fn content_length(h: &HeaderMap) -> Option<u64> {
    h.get(header::CONTENT_LENGTH)?.to_str().ok()?.trim().parse().ok()
}

fn body_stream(req: Req) -> impl futures::Stream<Item = Result<bytes::Bytes, axum::Error>> + Send + Unpin + 'static {
    req.body.into_data_stream()
}

/// The manifest a reference names in a package.
fn resolve_ref(pk: &Packages, p: &PackageRow, reference: &str) -> Result<(store::ManifestRow, Option<String>), Response> {
    let r = Reference::parse(reference).map_err(|_| oci(OciError::new(Code::ManifestUnknown)))?;
    let (digest, tag) = match &r {
        Reference::Tag(t) => (pk.db.read(|c| store::tag_digest(c, &p.id, t)).map_err(unavailable)?.ok_or_else(|| oci(OciError::new(Code::ManifestUnknown)))?, Some(t.clone())),
        Reference::Digest(d) => (d.as_str().to_string(), None),
    };
    let m = pk.db.read(|c| store::manifest(c, &p.id, &digest)).map_err(unavailable)?.ok_or_else(|| oci(OciError::new(Code::ManifestUnknown)))?;
    Ok((m, tag))
}

async fn get_manifest(pk: &Packages, req: Req, name: &str, reference: &str, head: bool) -> Response {
    let (a, t) = match auth_for(pk, &req.parts, name, Action::Pull).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let p = match readable(&t) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let (m, tag) = match resolve_ref(pk, p, reference) {
        Ok(x) => x,
        Err(r) => return r,
    };
    let bytes = match manifest_bytes(pk, &p.id, &m.digest).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let headers = [("content-type", m.media_type.clone()), ("content-length", bytes.len().to_string()), ("docker-content-digest", m.digest.clone())];
    if head {
        return empty(StatusCode::OK, &headers);
    }
    let now = pk.now();
    // One pull of a multi-arch image is one pull: by tag, or by digest when it isn't a child.
    let child = tag.is_none() && pk.db.read(|c| c.query_row("SELECT 1 FROM manifest_refs WHERE package_id = ? AND child = ? AND role = 'manifest'", [&p.id, &m.digest], |_| Ok(())).optional()).ok().flatten().is_some();
    if !child {
        pk.counters.pull(&p.id, &m.digest, now);
    }
    pk.counters.served(&p.id, &p.owner_id, bytes.len() as u64, a.caller.internal, now);
    let mut r = Response::new(Body::from(bytes));
    for (k, v) in headers {
        r.headers_mut().insert(k, hv(&v));
    }
    with_version(r)
}

async fn manifest_bytes(pk: &Packages, package_id: &str, digest: &str) -> Result<bytes::Bytes, Response> {
    let Some((key, _)) = pk.db.read(|c| store::linked_blob(c, package_id, digest)).map_err(unavailable)? else {
        return Err(oci(OciError::new(Code::ManifestUnknown)));
    };
    match pk.objects.get(&key).await {
        Ok(Some(b)) => Ok(b),
        Ok(None) => Err(oci(OciError::new(Code::ManifestUnknown))),
        Err(e) => Err(unavailable(e)),
    }
}

/// Read a body up to `max` bytes; `None` past it.
async fn read_capped(req: Req, max: usize) -> Result<Option<bytes::Bytes>, axum::Error> {
    use futures::StreamExt;
    let mut s = req.body.into_data_stream();
    let mut buf = bytes::BytesMut::new();
    while let Some(chunk) = s.next().await {
        let chunk = chunk?;
        if buf.len() + chunk.len() > max {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Some(buf.freeze()))
}

/// What a pushed manifest says, learned before its write.
struct Learned {
    kind: media::Kind,
    platforms: Vec<Platform>,
    annotations: BTreeMap<String, String>,
    total: i64,
}

async fn put_manifest(pk: &Packages, req: Req, name: &str, reference: &str) -> Response {
    let (a, t) = match auth_for(pk, &req.parts, name, Action::Push).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let reference = match Reference::parse(reference) {
        Ok(r) => r,
        Err(names::RefError::Digest(_)) => return oci(OciError::new(Code::DigestInvalid)),
        Err(names::RefError::Tag) => return oci(OciError::msg(Code::ManifestInvalid, "tags are [a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}").with_detail(json!({ "tag": reference }))),
    };
    let ct = req.parts.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_string);
    let bytes = match read_capped(req, oci_proto::MAX_MANIFEST_BYTES).await {
        Ok(Some(b)) => b,
        Ok(None) => return oci(OciError::msg(Code::SizeInvalid, "a manifest is at most 4 MiB").with_status(413)),
        Err(_) => return oci(OciError::msg(Code::ManifestInvalid, "the manifest didn't arrive whole")),
    };
    let digest = Digest::of(&bytes);
    if let Reference::Digest(d) = &reference
        && d != &digest
    {
        return oci(OciError::msg(Code::DigestInvalid, "the manifest's bytes don't hash to that digest"));
    }
    let m = match manifest::parse(&bytes, ct.as_deref(), pk.config.max_blob_bytes) {
        Ok(m) => m,
        Err(e) => return oci(e),
    };
    let who = by(&a.caller);
    let p = match writable(pk, &t, &who) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // Every config and layer linked here at the size the descriptor says; every child here.
    let mut blob_sizes: HashMap<String, i64> = HashMap::new();
    for d in m.blobs() {
        match pk.db.read(|c| store::linked_blob(c, &p.id, d.digest.as_str())) {
            Ok(Some((_, size))) if size as u64 == d.size => {
                blob_sizes.insert(d.digest.to_string(), size);
            }
            Ok(Some(_)) => return oci(OciError::msg(Code::ManifestInvalid, format!("{} isn't {} bytes", d.digest, d.size))),
            Ok(None) => return oci(OciError::msg(Code::ManifestBlobUnknown, format!("blob {} isn't in this package", d.digest)).with_detail(json!({ "digest": d.digest.as_str() }))),
            Err(e) => return unavailable(e),
        }
    }
    let mut child_total = 0i64;
    let mut child_platforms = Vec::new();
    let mut seen = BTreeSet::new();
    for d in m.children() {
        match pk.db.read(|c| store::manifest(c, &p.id, d.digest.as_str())) {
            Ok(Some(row)) => {
                if seen.insert(row.digest.clone()) {
                    child_total += row.total_size;
                }
                if let Some(pl) = &d.platform {
                    child_platforms.push(pl.clone());
                }
            }
            Ok(None) => return oci(OciError::msg(Code::ManifestBlobUnknown, format!("manifest {} isn't in this package", d.digest)).with_detail(json!({ "digest": d.digest.as_str() }))),
            Err(e) => return unavailable(e),
        }
    }
    let learned = learn(pk, &p, &m, &bytes, &reference, child_total, child_platforms).await;
    // roll apps' push login adds versions and nothing else: no tag moved, no repo linked.
    let only_adds = matches!(a.caller.subject, crate::Subject::App { push: true, .. });
    let repo = if only_adds { None } else { auto_link(pk, &a.caller, &t, &p, &learned.annotations).await };
    // The manifest's bytes are a blob of the package.
    let existing: Option<String> = match pk.db.read(|c| c.query_row("SELECT object_key FROM blobs WHERE digest = ?", [digest.as_str()], |r| r.get(0)).optional()) {
        Ok(x) => x,
        Err(e) => return unavailable(e),
    };
    let mut new_key = None;
    if existing.is_none() {
        let key = crate::new_blob_key(pk.now());
        if let Err(e) = pk.objects.put(&key, bytes.clone()).await {
            return unavailable(e);
        }
        new_key = Some(key);
    }
    let now = pk.now();
    let tag = match &reference {
        Reference::Tag(t) => Some(t.clone()),
        Reference::Digest(_) => None,
    };
    let platforms = serde_json::to_string(&learned.platforms).unwrap_or_else(|_| "[]".into());
    let annotations = serde_json::to_string(&learned.annotations).unwrap_or_else(|_| "{}".into());
    let subject = m.subject.as_ref().map(|s| s.digest.to_string());
    let artifact_type = m.effective_artifact_type();
    let d = digest.to_string();
    let size = bytes.len() as i64;
    let outcome = pk.db.write(|c| {
        let Some(p) = store::package_by_id(c, &p.id)? else { return Ok(Err(OciError::new(Code::NameUnknown))) };
        if p.deleted_at.is_some() {
            return Ok(Err(OciError::msg(Code::Denied, "this package is in the trash: restore it first")));
        }
        let had: Option<String> = c.query_row("SELECT object_key FROM blobs WHERE digest = ?", [&d], |r| r.get(0)).optional()?;
        let dup = match (&had, &new_key) {
            (Some(_), _) => true,
            (None, Some(k)) => {
                c.execute("INSERT INTO blobs (digest, object_key, size, created_at, unreferenced_at) VALUES (?, ?, ?, ?, NULL)", params![d, k, size, now])?;
                false
            }
            // The blob went away since it was read: store the bytes again.
            (None, None) => return Ok(Err(OciError::msg(Code::BlobUploadInvalid, "retry"))),
        };
        if !store::link(c, &p.id, &d, now)? {
            return Ok(Err(OciError::msg(Code::BlobUploadInvalid, "retry")));
        }
        // Touch every link it relies on, in this write (invariant 3).
        for b in blob_sizes.keys() {
            if c.execute("UPDATE package_blobs SET linked_at = ? WHERE package_id = ? AND digest = ?", params![now, p.id, b])? != 1 {
                return Ok(Err(OciError::msg(Code::ManifestBlobUnknown, format!("blob {b} isn't in this package"))));
            }
        }
        for ch in m.children() {
            if c.query_row("SELECT 1 FROM manifests WHERE package_id = ? AND digest = ?", [p.id.as_str(), ch.digest.as_str()], |_| Ok(())).optional()?.is_none() {
                return Ok(Err(OciError::msg(Code::ManifestBlobUnknown, format!("manifest {} isn't in this package", ch.digest))));
            }
        }
        c.execute(
            "INSERT INTO manifests (package_id, digest, media_type, artifact_type, kind, subject, size, total_size, platforms, annotations, pushed_at, pushed_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (package_id, digest) DO UPDATE SET pushed_at = excluded.pushed_at",
            params![p.id, d, m.media_type, artifact_type, learned.kind.as_str(), subject, size, learned.total, platforms, annotations, now, who],
        )?;
        if let Some(cfg) = m.config() {
            c.execute("INSERT INTO manifest_refs (package_id, manifest, child, role) VALUES (?, ?, ?, 'config') ON CONFLICT DO NOTHING", params![p.id, d, cfg.digest.as_str()])?;
        }
        for l in m.layers().iter().filter(|l| !media::non_distributable(&l.media_type)) {
            c.execute("INSERT INTO manifest_refs (package_id, manifest, child, role) VALUES (?, ?, ?, 'layer') ON CONFLICT DO NOTHING", params![p.id, d, l.digest.as_str()])?;
        }
        for ch in m.children() {
            c.execute("INSERT INTO manifest_refs (package_id, manifest, child, role) VALUES (?, ?, ?, 'manifest') ON CONFLICT DO NOTHING", params![p.id, d, ch.digest.as_str()])?;
        }
        if let Some(tag) = &tag {
            if only_adds {
                let at: Option<String> = c.query_row("SELECT digest FROM tags WHERE package_id = ? AND tag = ?", [p.id.as_str(), tag.as_str()], |r| r.get(0)).optional()?;
                if at.is_some_and(|at| at != d) {
                    return Ok(Err(create_only(&format!("the tag {tag} names another version"))));
                }
            }
            c.execute("INSERT INTO tags (package_id, tag, digest, updated_at, updated_by) VALUES (?, ?, ?, ?, ?) ON CONFLICT (package_id, tag) DO UPDATE SET digest = excluded.digest, updated_at = excluded.updated_at, updated_by = excluded.updated_by", params![p.id, tag, d, now, who])?;
        }
        let kind = (tag.is_some() && !matches!(learned.kind, media::Kind::Signature | media::Kind::Sbom | media::Kind::Attestation)).then(|| learned.kind.package_kind());
        c.execute("UPDATE packages SET published_at = COALESCE(published_at, ?), updated_at = ?, kind = COALESCE(?, kind) WHERE id = ?", params![now, now, kind, p.id])?;
        if let Some(r) = &repo {
            c.execute("UPDATE packages SET repo_id = ?, linked_by = ?, linked_at = ? WHERE id = ? AND repo_id IS NULL", params![r, who, now, p.id])?;
        }
        Ok::<_, code_sql::Error>(Ok(dup))
    });
    match outcome {
        Ok(Ok(dup)) => {
            if dup && let Some(k) = &new_key {
                let _ = pk.objects.delete(k).await;
            }
        }
        Ok(Err(e)) => {
            if let Some(k) = &new_key {
                let _ = pk.objects.delete(k).await;
            }
            return oci(e);
        }
        Err(e) => {
            if let Some(k) = &new_key {
                let _ = pk.objects.delete(k).await;
            }
            return oci(db_err(e));
        }
    }
    if let Some(tag) = &tag {
        pk.tagged(&t.full, tag, &d);
    }
    let mut headers = vec![("location", format!("/v2/{}/manifests/{d}", t.full)), ("docker-content-digest", d.clone())];
    if let Some(s) = &subject {
        headers.push(("oci-subject", s.clone()));
    }
    empty(StatusCode::CREATED, &headers)
}

/// The platform list, kind, kept annotations and total size of a pushed manifest.
async fn learn(pk: &Packages, p: &PackageRow, m: &manifest::Manifest, bytes: &[u8], reference: &Reference, child_total: i64, child_platforms: Vec<Platform>) -> Learned {
    let tag = match reference {
        Reference::Tag(t) => Some(t.as_str()),
        Reference::Digest(_) => None,
    };
    let kind = m.kind(tag);
    let mut config = manifest::ConfigInfo::default();
    if let Some(cfg) = m.config()
        && media::is_image_config(&cfg.media_type)
        && cfg.size <= oci_proto::MAX_CONFIG_READ
        && let Ok(Some((key, _))) = pk.db.read(|c| store::linked_blob(c, &p.id, cfg.digest.as_str()))
        && let Ok(Some(b)) = pk.objects.get(&key).await
    {
        config = manifest::image_config(&b);
    }
    let annotations = manifest::kept(&[&m.annotations, &config.labels]);
    let platforms = if media::is_index(&m.media_type) { child_platforms } else { config.platform.into_iter().collect() };
    let total = bytes.len() as i64 + m.blobs().iter().map(|d| d.size as i64).sum::<i64>() + child_total;
    Learned { kind, platforms, annotations, total }
}

/// What roll apps' push login (`apps-push:`) is refused: it only adds versions under new tags
/// (review 27, finding 2), so a staging deploy's login can't untag or re-point what production
/// runs, nor untag it for retention to take.
fn create_only(why: &str) -> OciError {
    OciError::msg(Code::Denied, format!("roll apps' push login only adds: {why}"))
}

/// The repo a push links an unlinked package to: its `org.opencontainers.image.source` names a
/// repo of the same owner on roll's web host, and the pusher may write it now.
async fn auto_link(pk: &Packages, caller: &Caller, t: &Target, p: &PackageRow, annotations: &BTreeMap<String, String>) -> Option<String> {
    if p.repo_id.is_some() {
        return None;
    }
    let source = annotations.get("org.opencontainers.image.source")?;
    let (owner, repo) = source_repo(&pk.config.web_url, source)?;
    if !owner.eq_ignore_ascii_case(&t.owner.name) {
        return None;
    }
    let r = pk.owners.repo(&t.owner.id, &repo).ok()??;
    if pk.perm(caller, &t.owner.id).await.ok()? < crate::Perm::Write {
        return None;
    }
    if let Some(g) = &caller.grant {
        let res = roll_auth::scope::Resource { product: "code".into(), id: Some(r.full_name.clone()), ..Default::default() };
        if g.allows(&res, Act::Write) != roll_auth::scope::Outcome::Allow {
            return None;
        }
    }
    Some(r.id)
}

/// `https://<web host>/<owner>/<repo>[.git][/]` (also `git.<host>`), case-insensitively.
pub(crate) fn source_repo(web_url: &str, source: &str) -> Option<(String, String)> {
    let host_of = |u: &str| u.split_once("://").map(|(_, r)| r).unwrap_or(u).split('/').next().unwrap_or("").to_ascii_lowercase();
    let web = host_of(web_url);
    let s = source.trim();
    let rest = s.split_once("://").map(|(_, r)| r)?;
    let mut segs = rest.trim_end_matches('/').split('/');
    let host = segs.next()?.to_ascii_lowercase();
    if host != web && host != format!("git.{web}") {
        return None;
    }
    let owner = segs.next()?.to_string();
    let repo = segs.next()?.trim_end_matches(".git").to_string();
    if segs.next().is_some() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner, repo))
}

async fn delete_manifest(pk: &Packages, req: Req, name: &str, reference: &str) -> Response {
    let r = match Reference::parse(reference) {
        Ok(r) => r,
        Err(names::RefError::Digest(_)) => return oci(OciError::new(Code::DigestInvalid)),
        Err(names::RefError::Tag) => return oci(OciError::new(Code::ManifestUnknown)),
    };
    // Untagging is a push; deleting a manifest is a delete.
    let action = if matches!(r, Reference::Tag(_)) { Action::Push } else { Action::Delete };
    let (a, t) = match auth_for(pk, &req.parts, name, action).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    if matches!(a.caller.subject, crate::Subject::App { push: true, .. }) {
        return oci(create_only("it deletes nothing"));
    }
    let p = match readable(&t) {
        Ok(p) => p.clone(),
        Err(r) => return r,
    };
    let done = pk.db.write(|c| match &r {
        Reference::Tag(tag) => c.execute("DELETE FROM tags WHERE package_id = ? AND tag = ?", [p.id.as_str(), tag.as_str()]),
        Reference::Digest(d) => store::delete_manifests(c, &p.id, &[d.to_string()]),
    });
    match done {
        Ok(0) => oci(OciError::new(Code::ManifestUnknown)),
        Ok(_) => empty(StatusCode::ACCEPTED, &[]),
        Err(e) => oci(db_err(e)),
    }
}

// ── blobs ──

async fn get_blob(pk: &Packages, req: Req, name: &str, digest: &str, head: bool, cap: Option<String>) -> Response {
    let Ok(digest) = Digest::parse(digest) else { return oci(OciError::new(Code::DigestInvalid)) };
    // A data-host read carries a capability for this one blob of this one package.
    let (caller, t) = if let Some(cap) = cap {
        let now = pk.now();
        let row: Option<(String, String, bool)> = match pk.db.read(|c| {
            c.query_row("SELECT principal, access, internal FROM tokens WHERE hash = ? AND kind = 'blob' AND target = ? AND expires_at > ?", params![Packages::hash(&cap), digest.as_str(), now], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0))).optional()
        }) {
            Ok(r) => r,
            Err(e) => return unavailable(e),
        };
        let Some((principal, access, internal)) = row else { return challenge(pk, None, false) };
        let granted: Vec<Granted> = serde_json::from_str(&access).unwrap_or_default();
        if !granted.iter().any(|g| g.name == name) {
            return challenge(pk, None, false);
        }
        let mut caller = match resolve(pk, &principal).await {
            Ok(Some(c)) => c,
            Ok(None) => return challenge(pk, None, false),
            Err(r) => return r,
        };
        caller.internal |= internal;
        let a = Authed { caller, token: Some(granted), presented: principal != "anonymous" };
        match decide(pk, &a, name, Action::Pull).await {
            Ok(t) => (a.caller, t),
            Err(r) => return r,
        }
    } else {
        match auth_for(pk, &req.parts, name, Action::Pull).await {
            Ok((a, t)) => (a.caller, t),
            Err(r) => return r,
        }
    };
    let p = match readable(&t) {
        Ok(p) => p.clone(),
        Err(r) => return r,
    };
    let Some((key, size)) = (match pk.db.read(|c| store::linked_blob(c, &p.id, digest.as_str())) {
        Ok(x) => x,
        Err(e) => return unavailable(e),
    }) else {
        return oci(OciError::new(Code::BlobUnknown));
    };
    let size = size as u64;
    let base = [("docker-content-digest", digest.to_string()), ("content-type", "application/octet-stream".to_string()), ("accept-ranges", "bytes".to_string())];
    if head {
        let mut h = base.to_vec();
        h.push(("content-length", size.to_string()));
        return empty(StatusCode::OK, &h);
    }
    // Behind a proxy that caps bodies, big reads go to the data host with a capability.
    if let Some(data) = &pk.config.data_url
        && req.parts.uri.query().is_none_or(|q| !q.contains("_t="))
    {
        let cap = roll_auth::credentials::new_secret(TOKEN_PREFIX);
        let now = pk.now();
        let principal = caller.handle.clone().unwrap_or_else(|| "anonymous".into());
        let access = serde_json::to_string(&[Granted { name: t.full.clone(), actions: vec![Action::Pull] }]).unwrap_or_default();
        if let Err(e) = pk.db.write(|c| c.execute("INSERT INTO tokens (hash, kind, principal, access, target, internal, created_at, expires_at) VALUES (?, 'blob', ?, ?, ?, ?, ?, ?)", params![Packages::hash(&cap), principal, access, digest.as_str(), caller.internal, now, now + crate::BLOB_CAPABILITY_SECONDS * 1000])) {
            return unavailable(e);
        }
        return empty(StatusCode::TEMPORARY_REDIRECT, &[("location", format!("{}/v2/{}/blobs/{digest}?_t={cap}", data.trim_end_matches('/'), t.full))]);
    }
    let range = match oci_proto::range::blob_range(req.parts.headers.get(header::RANGE).and_then(|v| v.to_str().ok()), size) {
        Ok(r) => r,
        Err(oci_proto::range::Unsatisfiable) => return empty(StatusCode::RANGE_NOT_SATISFIABLE, &[("content-range", format!("bytes */{size}"))]),
    };
    if size == 0 {
        let mut h = base.to_vec();
        h.push(("content-length", "0".into()));
        return empty(StatusCode::OK, &h);
    }
    let want = range.map(|(a, b)| a..b + 1);
    let stream = match pk.objects.get_stream(&key, want.clone()).await {
        Ok(Some((s, _))) => s,
        Ok(None) => return oci(OciError::new(Code::BlobUnknown)),
        Err(e) => return unavailable(e),
    };
    let len = want.as_ref().map_or(size, |r| r.end - r.start);
    pk.counters.served(&p.id, &p.owner_id, len, caller.internal, pk.now());
    let mut r = Response::new(Body::from_stream(stream));
    let mut h = base.to_vec();
    h.push(("content-length", len.to_string()));
    if let Some((a, b)) = range {
        *r.status_mut() = StatusCode::PARTIAL_CONTENT;
        h.push(("content-range", format!("bytes {a}-{b}/{size}")));
    }
    for (k, v) in h {
        r.headers_mut().insert(k, hv(&v));
    }
    with_version(r)
}

async fn delete_blob(pk: &Packages, req: Req, name: &str, digest: &str) -> Response {
    let Ok(digest) = Digest::parse(digest) else { return oci(OciError::new(Code::DigestInvalid)) };
    let (_, t) = match auth_for(pk, &req.parts, name, Action::Delete).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let p = match readable(&t) {
        Ok(p) => p.clone(),
        Err(r) => return r,
    };
    let now = pk.now();
    let d = digest.to_string();
    let r = pk.db.write(|c| {
        if c.query_row("SELECT 1 FROM package_blobs WHERE package_id = ? AND digest = ?", [&p.id, &d], |_| Ok(())).optional()?.is_none() {
            return Ok(Err(OciError::new(Code::BlobUnknown)));
        }
        let used = c.query_row("SELECT 1 FROM manifest_refs WHERE package_id = ? AND child = ?", [&p.id, &d], |_| Ok(())).optional()?.is_some()
            || c.query_row("SELECT 1 FROM manifests WHERE package_id = ? AND digest = ?", [&p.id, &d], |_| Ok(())).optional()?.is_some();
        if used {
            return Ok(Err(OciError::msg(Code::Unsupported, "a manifest of this package references that blob: delete the manifest first")));
        }
        c.execute("DELETE FROM package_blobs WHERE package_id = ? AND digest = ?", [&p.id, &d])?;
        store::mark_unreferenced(c, std::slice::from_ref(&d), now)?;
        Ok::<_, code_sql::Error>(Ok(()))
    });
    match r {
        Ok(Ok(())) => empty(StatusCode::ACCEPTED, &[]),
        Ok(Err(e)) => oci(e),
        Err(e) => oci(db_err(e)),
    }
}

// ── uploads ──

fn upload_location(pk: &Packages, full: &str, id: &str, cap: Option<&str>) -> String {
    match (&pk.config.data_url, cap) {
        (Some(d), Some(c)) => format!("{}/v2/{full}/blobs/uploads/{id}?_t={c}", d.trim_end_matches('/')),
        _ => format!("/v2/{full}/blobs/uploads/{id}"),
    }
}

async fn start_upload(pk: &Packages, req: Req, name: &str, digest: Option<String>, mount: Option<String>, from: Option<String>) -> Response {
    let (a, t) = match auth_for(pk, &req.parts, name, Action::Push).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let who = by(&a.caller);
    let p = match writable(pk, &t, &who) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // A mount needs read on `from` now, and `from` linking the digest; anything else is a plain
    // upload, so a mount never says whether another package holds a digest.
    if let (Some(m), Some(from)) = (&mount, &from)
        && let Ok(d) = Digest::parse(m)
        && mount_ok(pk, &a, from, &d).await
    {
        if let Err(r) = spend_ok(pk, &t.owner.id) {
            return r;
        }
        let now = pk.now();
        let (from_owner, from_name) = names::split_full_name(from).unwrap_or_default();
        let from_owner = pk.owners.owner(from_owner).ok().flatten();
        if let Some(fo) = from_owner {
            let ds = d.to_string();
            let linked = pk.db.write(|c| {
                let Some(src) = store::package(c, &fo.id, from_name)? else { return Ok(false) };
                if src.deleted_at.is_some() || store::linked_blob(c, &src.id, &ds)?.is_none() {
                    return Ok(false);
                }
                store::link(c, &p.id, &ds, now)
            });
            if let Ok(true) = linked {
                return empty(StatusCode::CREATED, &[("location", format!("/v2/{}/blobs/{d}", t.full)), ("docker-content-digest", d.to_string())]);
            }
        }
    }
    if let Some(d) = digest {
        let Ok(d) = Digest::parse(&d) else { return oci(OciError::new(Code::DigestInvalid)) };
        if let Err(r) = spend_ok(pk, &t.owner.id) {
            return r;
        }
        let len = content_length(&req.parts.headers);
        return match uploads::monolithic(pk, &p.id, &d, len, body_stream(req)).await {
            Ok(()) => empty(StatusCode::CREATED, &[("location", format!("/v2/{}/blobs/{d}", t.full)), ("docker-content-digest", d.to_string())]),
            Err(e) => oci(e),
        };
    }
    if let Err(r) = spend_ok(pk, &t.owner.id) {
        return r;
    }
    let open: i64 = match pk.db.read(|c| c.query_row("SELECT COUNT(*) FROM uploads u JOIN packages p ON p.id = u.package_id WHERE p.owner_id = ?", [&t.owner.id], |r| r.get(0))) {
        Ok(n) => n,
        Err(e) => return unavailable(e),
    };
    if open >= pk.config.max_uploads {
        return oci(OciError::msg(Code::TooManyRequests, "too many open uploads for this owner; finish or cancel some"));
    }
    let principal = a.caller.handle.clone().unwrap_or_else(|| "none".into());
    let (id, cap) = match uploads::open(pk, &p.id, &principal) {
        Ok(x) => x,
        Err(e) => return oci(db_err(e)),
    };
    empty(StatusCode::ACCEPTED, &[("location", upload_location(pk, &t.full, &id, cap.as_deref())), ("range", "0-0".into()), ("docker-upload-uuid", id)])
}

fn spend_ok(pk: &Packages, owner_id: &str) -> Result<(), Response> {
    let (Some(meter), Ok(Some(account))) = (pk.meter(), pk.owners.account(owner_id)) else { return Ok(()) };
    match meter.check_spend(&account) {
        Ok(()) => Ok(()),
        Err(_) => Err(oci(OciError::msg(Code::Denied, "this owner's spend cap is reached: raise it in billing to push").with_detail(json!({ "code": "spend_cap_reached" })))),
    }
}

async fn mount_ok(pk: &Packages, a: &Authed, from: &str, d: &Digest) -> bool {
    let Some((owner_name, name)) = names::split_full_name(from) else { return false };
    if let Some(access) = &a.token
        && !access.iter().any(|g| g.name == from && g.actions.contains(&Action::Pull))
    {
        return false;
    }
    let Ok(Some(owner)) = pk.owners.owner(owner_name) else { return false };
    let Ok(p) = pk.db.read(|c| store::package(c, &owner.id, name)) else { return false };
    let Some(p) = p else { return false };
    if p.deleted_at.is_some() || !pk.may(&a.caller, &owner.id, from, Some(&p), Act::Read).await.unwrap_or(false) {
        return false;
    }
    pk.db.read(|c| store::linked_blob(c, &p.id, d.as_str())).ok().flatten().is_some()
}

async fn upload_request(pk: &Packages, req: Req, method: Method, name: &str, id: &str, cap: Option<String>, digest: Option<String>) -> Response {
    let u = match uploads::upload(&pk.db, id) {
        Ok(Some(u)) => u,
        Ok(None) => return oci(OciError::new(Code::BlobUploadUnknown)),
        Err(e) => return unavailable(e),
    };
    // A capability (the data host's Location) authorizes alone, its starting caller re-resolved.
    let a = if let Some(cap) = &cap {
        if u.capability_hash.as_deref() != Some(Packages::hash(cap).as_str()) {
            return challenge(pk, None, false);
        }
        match resolve(pk, &u.principal).await {
            Ok(Some(c)) => Authed { caller: c, token: None, presented: true },
            Ok(None) => return challenge(pk, None, false),
            Err(r) => return r,
        }
    } else {
        match authed(pk, &req.parts.headers, &req.parts.extensions).await {
            Ok(a) => a,
            Err(r) => return r,
        }
    };
    let t = match decide(pk, &a, name, Action::Push).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    if t.package.as_ref().map(|p| p.id.as_str()) != Some(u.package_id.as_str()) {
        return oci(OciError::new(Code::BlobUploadUnknown));
    }
    if t.package.as_ref().is_some_and(|p| p.deleted_at.is_some()) {
        return oci(OciError::msg(Code::Denied, "this package is in the trash: restore it first"));
    }
    let loc = upload_location(pk, &t.full, id, cap.as_deref());
    let at = |offset: i64| vec![("location", loc.clone()), ("range", oci_proto::range::upload_range(offset as u64)), ("docker-upload-uuid", id.to_string())];
    match method {
        Method::GET => empty(StatusCode::NO_CONTENT, &at(u.offset)),
        Method::DELETE => {
            if uploads::drop_upload(pk, id).await {
                empty(StatusCode::NO_CONTENT, &[])
            } else {
                oci(OciError::new(Code::BlobUploadUnknown))
            }
        }
        Method::PATCH => {
            let start = req.parts.headers.get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).map(oci_proto::range::chunk_range);
            let start = match start {
                Some(None) => return empty(StatusCode::RANGE_NOT_SATISFIABLE, &at(u.offset)),
                Some(Some((s, _))) => Some(s),
                None => None,
            };
            let len = content_length(&req.parts.headers);
            match uploads::chunk(pk, &u, start, len, body_stream(req)).await {
                Ok(offset) => empty(StatusCode::ACCEPTED, &at(offset)),
                Err(ChunkError::OutOfOrder(o)) => empty(StatusCode::RANGE_NOT_SATISFIABLE, &at(o)),
                Err(ChunkError::Gone) => oci(OciError::new(Code::BlobUploadUnknown)),
                Err(ChunkError::Oci(e)) => oci(e),
            }
        }
        Method::PUT => {
            let Some(d) = digest else { return oci(OciError::msg(Code::DigestInvalid, "finishing an upload needs ?digest=")) };
            let Ok(d) = Digest::parse(&d) else { return oci(OciError::new(Code::DigestInvalid)) };
            let range = req.parts.headers.get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).map(oci_proto::range::chunk_range);
            let start = match range {
                Some(None) => return empty(StatusCode::RANGE_NOT_SATISFIABLE, &at(u.offset)),
                Some(Some((s, _))) => Some(s),
                None => None,
            };
            let len = content_length(&req.parts.headers);
            // The last chunk, when it carries one.
            let has_body = len.is_none_or(|l| l > 0);
            let u = if has_body {
                match uploads::chunk(pk, &u, start, len, body_stream(req)).await {
                    Ok(offset) => uploads::UploadRow { offset, ..u },
                    Err(ChunkError::OutOfOrder(o)) => return empty(StatusCode::RANGE_NOT_SATISFIABLE, &at(o)),
                    Err(ChunkError::Gone) => return oci(OciError::new(Code::BlobUploadUnknown)),
                    Err(ChunkError::Oci(e)) => return oci(e),
                }
            } else {
                u
            };
            match uploads::finish(pk, &u, &d).await {
                Ok(()) => empty(StatusCode::CREATED, &[("location", format!("/v2/{}/blobs/{d}", t.full)), ("docker-content-digest", d.to_string())]),
                Err(e) => oci(e),
            }
        }
        _ => oci(OciError::msg(Code::Unsupported, "that method isn't served here")),
    }
}

// ── tags and referrers ──

async fn tags(pk: &Packages, req: Req, name: &str, n: Option<String>, last: Option<String>) -> Response {
    let (_, t) = match auth_for(pk, &req.parts, name, Action::Pull).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let p = match readable(&t) {
        Ok(p) => p.clone(),
        Err(r) => return r,
    };
    let n = match n.as_deref().map(str::parse::<usize>) {
        None => oci_proto::MAX_PAGE,
        Some(Ok(n)) => n.min(oci_proto::MAX_PAGE),
        Some(Err(_)) => return oci(OciError::msg(Code::Unsupported, "n must be a number").with_status(400)),
    };
    let last = last.unwrap_or_default();
    // Byte order: the tags compared as they're stored, so a page never skips one.
    let rows: Vec<String> = match pk.db.read(|c| c.query("SELECT tag FROM tags WHERE package_id = ? AND tag > ? ORDER BY tag LIMIT ?", params![p.id, last, n as i64 + 1], |r| r.get(0))) {
        Ok(r) => r,
        Err(e) => return unavailable(e),
    };
    let mut rows = rows;
    rows.sort();
    let more = rows.len() > n;
    rows.truncate(n);
    let mut r = axum::Json(json!({ "name": t.full, "tags": rows })).into_response();
    if more && let Some(l) = rows.last() {
        r.headers_mut().insert(header::LINK, hv(&oci_proto::auth::next_link(&format!("/v2/{}/tags/list", t.full), n, l, "")));
    }
    with_version(r)
}

/// The bytes of referrers' manifests a page reads for their annotations: it ends with the one that passes them. (As many as there may
/// be come in one page: some clients, go-containerregistry's among them, never ask for the next.)
const REFERRERS_BYTES: i64 = 16 << 20;

async fn referrers(pk: &Packages, req: Req, name: &str, digest: &str, artifact_type: Option<String>, last: Option<String>) -> Response {
    let Ok(digest) = Digest::parse(digest) else { return oci(OciError::new(Code::DigestInvalid)) };
    let (a, t) = match auth_for(pk, &req.parts, name, Action::Pull).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let p = match readable(&t) {
        Ok(p) => p.clone(),
        Err(r) => return r,
    };
    let rows: Vec<store::ManifestRow> = match pk.db.read(|c| {
        c.query(
            &format!("SELECT {} FROM manifests WHERE package_id = ? AND subject = ? AND digest > ? AND (CAST(? AS TEXT) IS NULL OR artifact_type = ?) ORDER BY digest LIMIT ?", store::MAN_COLS),
            params![p.id, digest.as_str(), last.as_deref().unwrap_or_default(), artifact_type.as_deref(), artifact_type.as_deref(), oci_proto::MAX_PAGE as i64 + 1],
            store::man_row,
        )
    }) {
        Ok(r) => r,
        Err(e) => return unavailable(e),
    };
    // Each is an object read: a hundred count as one request more.
    if a.caller.is_anonymous()
        && let Some(ip) = address(&req.parts)
        && (0..rows.len() / 100).any(|_| !pk.limits.hit(&format!("anon:{ip}"), pk.config.anon_rate, pk.now()))
    {
        return too_many(60);
    }
    let (mut list, mut read) = (Vec::new(), 0);
    for m in rows.iter().take(oci_proto::MAX_PAGE) {
        list.push(referrer_descriptor(pk, &p.id, m).await);
        read += m.size;
        if read >= REFERRERS_BYTES {
            break;
        }
    }
    let mut r = (StatusCode::OK, [(header::CONTENT_TYPE, media::OCI_INDEX)], serde_json::to_vec(&json!({ "schemaVersion": 2, "mediaType": media::OCI_INDEX, "manifests": list })).unwrap_or_default()).into_response();
    if let Some(l) = list.len().checked_sub(1).filter(|_| list.len() < rows.len()).map(|i| &rows[i].digest) {
        let kind = artifact_type.as_deref().map(|a| format!("&artifactType={}", oci_proto::auth::encode(a))).unwrap_or_default();
        r.headers_mut().insert(header::LINK, hv(&oci_proto::auth::next_link(&format!("/v2/{}/referrers/{digest}", t.full), oci_proto::MAX_PAGE, l, &kind)));
    }
    if artifact_type.is_some() {
        r.headers_mut().insert("oci-filters-applied", HeaderValue::from_static("artifactType"));
    }
    with_version(r)
}

/// A referrer as the referrers API lists it: with its artifact type and its own annotations
/// (read from its bytes: they're what the client pushed).
pub(crate) async fn referrer_descriptor(pk: &Packages, package_id: &str, m: &store::ManifestRow) -> Value {
    let mut d = json!({ "mediaType": m.media_type, "digest": m.digest, "size": m.size });
    if let Some(a) = &m.artifact_type {
        d["artifactType"] = json!(a);
    }
    if let Ok(b) = manifest_bytes(pk, package_id, &m.digest).await
        && let Ok(v) = serde_json::from_slice::<Value>(&b)
        && let Some(a) = v.get("annotations").filter(|a| a.as_object().is_some_and(|o| !o.is_empty()))
    {
        d["annotations"] = a.clone();
    }
    d
}

/// Resolve `<full name>:<tag>` or `@<digest>` in process (roll apps): the digest and whether the
/// package is public. `None`: no such image.
impl Packages {
    pub fn resolve_image(&self, full: &str, reference: &str) -> Option<(String, bool)> {
        let (owner_name, name) = names::split_full_name(full)?;
        let owner = self.owners.owner(owner_name).ok()??;
        let p = self.db.read(|c| store::package(c, &owner.id, name)).ok()??;
        if p.deleted_at.is_some() || p.published_at.is_none() {
            return None;
        }
        let digest = match Reference::parse(reference).ok()? {
            Reference::Tag(t) => self.db.read(|c| store::tag_digest(c, &p.id, &t)).ok()??,
            Reference::Digest(d) => d.to_string(),
        };
        self.db.read(|c| store::manifest(c, &p.id, &digest)).ok()??;
        Some((digest, self.public(&p)))
    }

    /// A pull login for roll apps' service `service`: handle `apps:<svc>`, pull on `full` only,
    /// internal (not egress), an hour. Every request made with it re-checks the trust rule.
    pub fn mint_app_token(&self, service: &str, full: &str) -> anyhow::Result<String> {
        let t = roll_auth::credentials::new_secret(TOKEN_PREFIX);
        let now = self.now();
        let access = serde_json::to_string(&[Granted { name: full.to_string(), actions: vec![Action::Pull] }])?;
        self.db.write(|c| {
            c.execute("INSERT INTO tokens (hash, kind, principal, access, target, internal, created_at, expires_at) VALUES (?, 'bearer', ?, ?, NULL, 1, ?, ?)", params![Packages::hash(&t), format!("apps:{service}"), access, now, now + crate::APP_TOKEN_SECONDS * 1000])
        })?;
        Ok(t)
    }

    /// A push login for roll apps' service `service` (`roll deploy --local-image`): handle
    /// `apps-push:<svc>[:<actor>]` (`actor`, who asked apps for it, names what it pushes), pull and
    /// push on `full` only, five minutes. Every request made with it re-checks the trust rule, as
    /// the pull login's do. It only adds: a new tag, never one moved or removed ([`create_only`]).
    pub fn mint_app_push_token(&self, service: &str, full: &str, actor: Option<&str>) -> anyhow::Result<String> {
        let t = roll_auth::credentials::new_secret(TOKEN_PREFIX);
        let now = self.now();
        let access = serde_json::to_string(&[Granted { name: full.to_string(), actions: vec![Action::Pull, Action::Push] }])?;
        let actor: Option<String> = actor.map(|a| a.chars().filter(|c| !c.is_control()).take(200).collect::<String>()).filter(|a| !a.is_empty());
        let handle = match actor {
            Some(a) => format!("apps-push:{service}:{a}"),
            None => format!("apps-push:{service}"),
        };
        self.db.write(|c| c.execute("INSERT INTO tokens (hash, kind, principal, access, target, internal, created_at, expires_at) VALUES (?, 'bearer', ?, ?, NULL, 0, ?, ?)", params![Packages::hash(&t), handle, access, now, now + crate::TOKEN_SECONDS * 1000]))?;
        Ok(t)
    }

    /// Revoke a registry token found leaked (`roll_access::find_secrets`).
    pub fn revoke_leaked(&self, secret: &str) -> bool {
        self.db.write(|c| c.execute("DELETE FROM tokens WHERE hash = ?", [Packages::hash(secret)])).is_ok_and(|n| n > 0)
            || self.db.write(|c| c.execute("UPDATE uploads SET capability_hash = NULL WHERE capability_hash = ?", [Packages::hash(secret)])).is_ok_and(|n| n > 0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sources_name_a_repo_on_the_web_host() {
        let f = super::source_repo;
        assert_eq!(f("https://roll.sh", "https://roll.sh/acme/api"), Some(("acme".into(), "api".into())));
        assert_eq!(f("https://roll.sh", "https://ROLL.sh/acme/api.git/"), Some(("acme".into(), "api".into())));
        assert_eq!(f("https://roll.sh", "https://git.roll.sh/acme/api"), Some(("acme".into(), "api".into())));
        assert_eq!(f("https://roll.sh", "https://github.com/acme/api"), None);
        assert_eq!(f("https://roll.sh", "https://roll.sh/acme"), None);
        assert_eq!(f("https://roll.sh", "https://roll.sh/acme/api/tree/main"), None);
    }
}



