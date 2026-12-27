//! The three Twirp calls. Messages are those the toolkit generated from `results/api/v1/cache.proto`
//! (actions/toolkit `packages/cache/src/generated/results/api/v1/cache.ts`): JSON with the proto's
//! field names from the toolkit (`cache.twirp-client.ts`) and BuildKit (tonistiigi/go-actions-cache
//! `cache_v2.go`), protobuf from sccache (apache/opendal `rust/services/ghac/src/core.rs`). The
//! `metadata` field is GitHub's own and never sent; a job's scope comes from who mounts this.
//!
//! Errors are Twirp's (twitchtv/twirp `docs/spec_v7.md`), always JSON.

use crate::{CacheService, DOWNLOAD_URL, EntryKey, Finalized, Lookup, Scope, UPLOAD_URL, random_name};
use agent_proto::ci::CACHE_AT;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use bytes::Bytes;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const PROTOBUF: &str = "application/protobuf";
const MAX_REQUEST: usize = 64 << 10;
/// The toolkit's own limits (`packages/cache/src/cache.ts`: `checkKey`, and at most 10 keys).
const MAX_KEY_CHARS: usize = 512;
const MAX_KEYS: usize = 10;

#[derive(Deserialize, prost::Message)]
#[serde(default)]
struct CreateRequest {
    #[prost(string, tag = "2")]
    key: String,
    #[prost(string, tag = "3")]
    version: String,
}

#[derive(Serialize, prost::Message)]
struct CreateResponse {
    #[prost(bool, tag = "1")]
    ok: bool,
    #[prost(string, tag = "2")]
    signed_upload_url: String,
}

#[derive(Deserialize, prost::Message)]
#[serde(default)]
struct FinalizeRequest {
    #[prost(string, tag = "2")]
    key: String,
    #[prost(int64, tag = "3")]
    #[serde(deserialize_with = "int64")]
    size_bytes: i64,
    #[prost(string, tag = "4")]
    version: String,
}

#[derive(Serialize, prost::Message)]
struct FinalizeResponse {
    #[prost(bool, tag = "1")]
    ok: bool,
    #[prost(int64, tag = "2")]
    #[serde(serialize_with = "int64_string")]
    entry_id: i64,
    #[prost(string, tag = "3")]
    message: String,
}

#[derive(Deserialize, prost::Message)]
#[serde(default)]
struct DownloadRequest {
    #[prost(string, tag = "2")]
    key: String,
    #[prost(string, repeated, tag = "3")]
    restore_keys: Vec<String>,
    #[prost(string, tag = "4")]
    version: String,
}

#[derive(Serialize, prost::Message)]
struct DownloadResponse {
    #[prost(bool, tag = "1")]
    ok: bool,
    #[prost(string, tag = "2")]
    signed_download_url: String,
    #[prost(string, tag = "3")]
    matched_key: String,
}

/// Protobuf's JSON has 64-bit integers as strings, and accepts numbers: the toolkit sends the one,
/// BuildKit the other.
fn int64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Int {
        Number(i64),
        Text(String),
    }
    match Int::deserialize(d)? {
        Int::Number(n) => Ok(n),
        Int::Text(s) => s.parse().map_err(D::Error::custom),
    }
}

fn int64_string<S: Serializer>(n: &i64, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(n)
}

/// A Twirp error.
struct Fault(StatusCode, &'static str, String);

impl Fault {
    fn invalid(message: impl Into<String>) -> Fault {
        Fault(StatusCode::BAD_REQUEST, "invalid_argument", message.into())
    }
}

impl From<anyhow::Error> for Fault {
    fn from(e: anyhow::Error) -> Fault {
        tracing::error!(error = format!("{e:#}"), "ci cache: a call failed");
        Fault(StatusCode::INTERNAL_SERVER_ERROR, "internal", "the cache service failed".into())
    }
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "code": self.1, "msg": self.2 }))).into_response()
    }
}

/// One call: the job's scope, where its machine serves transfers, the raw request, and which of
/// the two encodings it's in.
struct Call {
    scope: Scope,
    at: String,
    protobuf: bool,
    body: Bytes,
}

type Parts = (Option<Extension<Scope>>, HeaderMap, Result<Bytes, BytesRejection>);

impl Call {
    fn new((scope, headers, body): Parts) -> Result<Call, Fault> {
        let Some(Extension(scope)) = scope else {
            return Err(Fault(StatusCode::UNAUTHORIZED, "unauthenticated", "no job to answer for".into()));
        };
        let kind = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
        let protobuf = match kind.split(';').next().unwrap_or_default().trim() {
            "application/json" => false,
            PROTOBUF => true,
            other => return Err(Fault(StatusCode::NOT_FOUND, "bad_route", format!("unexpected Content-Type: {other:?}"))),
        };
        let body = body.map_err(|e| malformed(e.body_text()))?;
        // The job's own machine wrote it, and only that job is answered with it.
        let at = headers.get(CACHE_AT).and_then(|v| v.to_str().ok()).filter(|a| a.starts_with("http://") && a.len() <= 200);
        let at = at.ok_or_else(|| malformed(format!("{CACHE_AT} says where the job's machine serves transfers")))?.to_string();
        Ok(Call { scope, at, protobuf, body })
    }

    fn read<T: prost::Message + Default + DeserializeOwned>(&self) -> Result<T, Fault> {
        match self.protobuf {
            true => T::decode(&*self.body).map_err(|e| malformed(e.to_string())),
            false => serde_json::from_slice(&self.body).map_err(|e| malformed(e.to_string())),
        }
    }

    fn answer<T: prost::Message + Serialize>(&self, answer: T) -> Response {
        match self.protobuf {
            true => ([(CONTENT_TYPE, PROTOBUF)], answer.encode_to_vec()).into_response(),
            false => Json(answer).into_response(),
        }
    }

    /// The entry this job would write as `key`.
    fn entry(&self, key: String, version: String) -> Result<EntryKey, Fault> {
        check(&key, &version)?;
        Ok(EntryKey { owner: self.scope.owner.clone(), repo: self.scope.repo.clone(), scope: self.scope.writes(), version, key })
    }
}

fn malformed(message: String) -> Fault {
    Fault(StatusCode::BAD_REQUEST, "malformed", message)
}

fn check(key: &str, version: &str) -> Result<(), Fault> {
    if key.is_empty() || version.is_empty() {
        return Err(Fault::invalid("key and version are required"));
    }
    check_length(key)?;
    check_length(version)
}

fn check_length(s: &str) -> Result<(), Fault> {
    match s.chars().count() > MAX_KEY_CHARS || s.contains('\0') {
        true => Err(Fault::invalid(format!("keys and versions are at most {MAX_KEY_CHARS} characters, none of them NUL"))),
        false => Ok(()),
    }
}

pub(crate) fn router(service: CacheService) -> Router {
    const SERVICE: &str = "/twirp/github.actions.results.api.v1.CacheService";
    Router::new()
        .route(&format!("{SERVICE}/CreateCacheEntry"), post(create))
        .route(&format!("{SERVICE}/FinalizeCacheEntryUpload"), post(finalize))
        .route(&format!("{SERVICE}/GetCacheEntryDownloadURL"), post(download_url))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .with_state(service)
}

/// Reserve a key. The first job wins; the others get `already_exists`, which the toolkit logs as
/// "another job may be creating this cache" and moves on (`cache.ts`, `ReserveCacheError`), and
/// which BuildKit needs to be an error with this very code to carry on (`cache.go`,
/// `checkResponse`): an answer with `ok: false` would fail its build.
async fn create(State(s): State<CacheService>, scope: Option<Extension<Scope>>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Result<Response, Fault> {
    let call = Call::new((scope, headers, body))?;
    let CreateRequest { key, version } = call.read()?;
    let entry = call.entry(key, version)?;
    let token = random_name();
    let reserved = {
        let token = token.clone();
        s.index(move |i| i.reserve(&entry, &token, code_sql::now_ms())).await?
    };
    if !reserved {
        return Err(Fault(StatusCode::CONFLICT, "already_exists", "cache entry with the same key, version, and scope already exists".into()));
    }
    let query = s.0.signer.sign("PUT", &token, expires(UPLOAD_URL));
    let signed_upload_url = format!("{}/ci-cache/upload/{token}?{query}", call.at);
    Ok(call.answer(CreateResponse { ok: true, signed_upload_url }))
}

async fn finalize(State(s): State<CacheService>, scope: Option<Extension<Scope>>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Result<Response, Fault> {
    let call = Call::new((scope, headers, body))?;
    let FinalizeRequest { key, size_bytes, version } = call.read()?;
    let entry = call.entry(key, version)?;
    let size = u64::try_from(size_bytes).map_err(|_| Fault::invalid("size_bytes is negative"))?;
    let refused = |message: String| FinalizeResponse { ok: false, entry_id: 0, message };
    Ok(call.answer(match s.index(move |i| i.finalize(&entry, size, code_sql::now_ms())).await? {
        Finalized::Done(entry_id) => FinalizeResponse { ok: true, entry_id, message: String::new() },
        Finalized::NotReserved => refused("this cache entry isn't reserved: it took over an hour, or was never created".into()),
        Finalized::WrongSize(None) => refused("nothing was uploaded for this cache entry".into()),
        Finalized::WrongSize(Some(uploaded)) => refused(format!("{uploaded} bytes were uploaded for this cache entry, not {size}")),
    }))
}

async fn download_url(State(s): State<CacheService>, scope: Option<Extension<Scope>>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Result<Response, Fault> {
    let call = Call::new((scope, headers, body))?;
    let DownloadRequest { key, restore_keys, version } = call.read()?;
    check(&key, &version)?;
    // BuildKit repeats the key as a restore key.
    let mut keys = vec![key];
    for k in restore_keys {
        check_length(&k)?;
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    if keys.len() > MAX_KEYS {
        return Err(Fault::invalid(format!("at most {MAX_KEYS} keys")));
    }
    let lookup = Lookup { owner: call.scope.owner.clone(), repo: call.scope.repo.clone(), scopes: call.scope.reads(), version, keys };
    let Some(hit) = s.index(move |i| i.lookup(&lookup, code_sql::now_ms())).await? else {
        return Ok(call.answer(DownloadResponse { ok: false, signed_download_url: String::new(), matched_key: String::new() }));
    };
    let name = format!("{}/{}/{}", hit.token, hit.size, hit.object);
    let query = s.0.signer.sign("GET", &name, expires(DOWNLOAD_URL));
    let signed_download_url = format!("{}/ci-cache/download/{name}?{query}", call.at);
    Ok(call.answer(DownloadResponse { ok: true, signed_download_url, matched_key: hit.key }))
}

fn expires(after: std::time::Duration) -> i64 {
    code_sql::now_ms() / 1000 + after.as_secs() as i64
}
