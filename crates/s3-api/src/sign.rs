//! Signed URLs: download URLs anyone can use until they expire, and upload URLs for one key.
//!
//! A token is an HS256 JWT (Supabase's format) signed with a key derived from the deployment's
//! API key, uploads' with another than downloads' (`Store::api_upload_keys`):
//! `{url: "<bucket>/<key>", bucketId, scope: "download" | "upload", iat, exp}`, plus `versionId` for a
//! version's download, and `owner` and `upsert` for uploads. It's checked in constant time and
//! bound to its path and scope. Signing checks the caller may read (or write) the object; using
//! the URL needs nothing else, as on Supabase.

use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::object::{bucket_for, serve, write_body, write_denied};
use crate::req::{Req, bucket_and_key, object_path};
use crate::util::{self, json_response};
use axum::body::Body;
use axum::response::Response;
use s3_server::app::AppCaller;
use s3_store::{Bucket, Class};
use s3_store::api::{UPLOAD_LINK_S, jwt};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(crate) const DOWNLOAD: &str = "download";
pub(crate) const UPLOAD: &str = "upload";
/// The longest a signed download URL may last.
const MAX_EXPIRY_S: i64 = 10 * 365 * 86_400;

/// A token of `claims` for an object of bucket `b`.
pub(crate) async fn sign_token(r: &Req, b: &Bucket, mut claims: Map<String, Value>, expires_in: i64) -> ApiResult<String> {
    let now = r.store().now().div_euclid(1000);
    claims.insert("bucketId".into(), json!(b.id));
    claims.insert("iat".into(), json!(now));
    claims.insert("exp".into(), json!(now + expires_in));
    let key = match claims.get("scope").and_then(Value::as_str) {
        Some(UPLOAD) => r.store().api_upload_keys().await?.signs,
        _ => r.store().api_url_key().await?,
    };
    Ok(jwt::sign_hs256(&key, &Value::Object(claims)))
}

/// A token's claims and its bucket, if it's ours, for `bucket/key`, of `scope`, and not expired.
pub(crate) async fn verify_token(r: &Req, token: &str, bucket: &str, key: &str, scope: &str) -> ApiResult<(Map<String, Value>, Bucket)> {
    let claims = if scope == UPLOAD {
        let keys = r.store().api_upload_keys().await?;
        jwt::verify_hs256(&keys.signs, token).or_else(|e| keys.also.map_or(Err(e), |k| jwt::verify_hs256(&k, token)))
    } else {
        jwt::verify_hs256(&r.store().api_url_key().await?, token)
    }
    .map_err(|e| ApiError::invalid_jwt(e.to_string()))?;
    let got = claims.get("scope").and_then(Value::as_str);
    // Tokens without a scope are downloads (Supabase's older tokens), never uploads.
    let scope_ok = match scope {
        UPLOAD => got == Some(UPLOAD),
        _ => got == Some(DOWNLOAD) || (got.is_none() && !claims.contains_key("upsert") && !claims.contains_key("owner")),
    };
    if !scope_ok {
        return Err(ApiError::invalid_signature(format!("Token is not scoped for {scope}")));
    }
    if claims.get("url").and_then(Value::as_str) != Some(&format!("{bucket}/{key}")) {
        return Err(ApiError::invalid_signature("Invalid signature"));
    }
    let now = r.store().now().div_euclid(1000);
    if jwt::check_times(&claims, now, 0).is_err() {
        return Err(ApiError::expired_token());
    }
    let b = r.store().bucket(bucket)?;
    if !names_bucket(&claims, &b) {
        return Err(ApiError::invalid_signature("Invalid signature"));
    }
    Ok((claims, b))
}

/// Whether a token is for `b`: it has the bucket's id. One from before tokens had it is for the bucket that was there when
/// it was signed (`iat` is in whole seconds).
fn names_bucket(claims: &Map<String, Value>, b: &Bucket) -> bool {
    match claims.get("bucketId") {
        Some(id) => id.as_str() == Some(&b.id),
        None => claims.get("iat").and_then(Value::as_i64).is_some_and(|at| at >= b.created_at.div_euclid(1000)),
    }
}

fn expires_in(v: &Value) -> ApiResult<i64> {
    match v.as_f64() {
        Some(f) if f >= 1.0 && f.fract() == 0.0 && f <= MAX_EXPIRY_S as f64 => Ok(f as i64),
        _ => Err(ApiError::invalid(format!("expiresIn must be a whole number of seconds from 1 to {MAX_EXPIRY_S}"))),
    }
}

#[derive(Deserialize)]
struct SignBody {
    #[serde(rename = "expiresIn")]
    expires_in: Value,
    #[serde(default)]
    transform: Option<Map<String, Value>>,
    #[serde(rename = "versionId", default)]
    version_id: Option<String>,
}

/// The transformation a signed render URL carries (Supabase's `transformations` claim): the
/// request's `transform` checked as the render route checks its query, in canonical form
/// (`width:200,height:100,resize:contain,quality:70,format:webp`, only what was given). Empty:
/// no transformation (a plain signed URL).
fn transformations(t: &Map<String, Value>) -> ApiResult<String> {
    let mut pairs = Vec::new();
    for k in ["width", "height", "resize", "quality", "format"] {
        match t.get(k) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => pairs.push((k, s.clone())),
            Some(v @ Value::Number(_)) => pairs.push((k, v.to_string())),
            Some(_) => return Err(ApiError::invalid(format!("transform.{k} must be a number or a string"))),
        }
    }
    let p = s3_image::Params::from_query(pairs.iter().map(|(k, v)| (*k, v.as_str()))).map_err(|e| ApiError::invalid(format!("transform: {e}")))?;
    Ok(crate::render::spec(&p))
}

/// `POST /object/sign/{bucket}/{key}`: `{"signedURL": "/object/sign/<bucket>/<key>?token=…"}`.
pub(crate) async fn sign(r: &Req, rest: &str, body: Body) -> ApiResult<Response> {
    let (bucket, key) = object_path(rest)?;
    let caller = auth::required(r).await?;
    let b = bucket_for(r, &caller, &bucket)?;
    let q: SignBody = util::read_json(body).await?;
    let exp = expires_in(&q.expires_in)?;
    let version = q.version_id.filter(|v| !v.is_empty());
    readable(r, &caller, &b.name, &key, version.as_deref())?;
    r.store().meter.request(&b.id, Class::B);
    let url = format!("{}/{key}", b.name);
    let mut claims = Map::new();
    let render = q.transform.as_ref().map(transformations).transpose()?.filter(|t| !t.is_empty());
    if let Some(t) = &render {
        claims.insert("transformations".into(), json!(t));
    }
    claims.insert("url".into(), json!(url));
    claims.insert("scope".into(), json!(DOWNLOAD));
    if let Some(v) = &version {
        claims.insert("versionId".into(), json!(v));
    }
    let token = sign_token(r, &b, claims, exp).await?;
    let path = if render.is_some() { "render/image" } else { "object" };
    Ok(json_response(&json!({ "signedURL": format!("/{path}/sign/{url}?token={token}") })))
}

/// The caller may read the object, which exists.
fn readable(r: &Req, caller: &AppCaller, bucket: &str, key: &str, version: Option<&str>) -> ApiResult<()> {
    r.checker(caller).allows("s3:GetObject", bucket, Some(key)).map_err(|_| ApiError::no_such_key())?;
    r.store().get_object_version(bucket, key, version)?;
    Ok(())
}

#[derive(Deserialize)]
struct SignManyBody {
    #[serde(rename = "expiresIn")]
    expires_in: Value,
    paths: Vec<String>,
}

/// `POST /object/sign/{bucket}` with `{expiresIn, paths}`: one entry per path, with an error
/// for those that don't exist or the caller can't read.
pub(crate) async fn sign_many(r: &Req, rest: &str, body: Body) -> ApiResult<Response> {
    let (bucket, _) = bucket_and_key(rest)?;
    let caller = auth::required(r).await?;
    let b = bucket_for(r, &caller, &bucket)?;
    let q: SignManyBody = util::read_json(body).await?;
    let exp = expires_in(&q.expires_in)?;
    if q.paths.is_empty() || q.paths.len() > 1000 {
        return Err(ApiError::invalid("paths must have 1 to 1000 items"));
    }
    r.store().meter.request(&b.id, Class::B);
    let mut out = Vec::with_capacity(q.paths.len());
    for path in q.paths {
        if readable(r, &caller, &b.name, &path, None).is_err() {
            out.push(json!({ "error": "Either the object does not exist or you do not have access to it", "path": path, "signedURL": null }));
            continue;
        }
        let url = format!("{}/{path}", b.name);
        let mut claims = Map::new();
        claims.insert("url".into(), json!(url));
        claims.insert("scope".into(), json!(DOWNLOAD));
        let token = sign_token(r, &b, claims, exp).await?;
        out.push(json!({ "error": null, "path": path, "signedURL": format!("/object/sign/{url}?token={token}") }));
    }
    Ok(json_response(&Value::Array(out)))
}

/// `GET /object/sign/{bucket}/{key}?token=`: the object, with nothing but the token.
pub(crate) async fn signed_download(r: &Req, rest: &str) -> ApiResult<Response> {
    let (bucket, key) = object_path(rest)?;
    let token = r.q("token").filter(|t| !t.is_empty()).ok_or_else(|| ApiError::missing("token"))?;
    let (claims, b) = verify_token(r, token, &bucket, &key, DOWNLOAD).await?;
    // A rendition's token opens the rendition, never the original.
    if claims.get("transformations").and_then(Value::as_str).is_some_and(|t| !t.is_empty()) {
        return Err(ApiError::invalid_signature("This token is for a transformed image: use it with /render/image/sign"));
    }
    r.cdn_allows(&b)?;
    let version = claims.get("versionId").and_then(Value::as_str);
    let meta = r.store().get_object_version(&b.name, &key, version)?;
    let exp = claims.get("exp").and_then(Value::as_i64);
    serve(r, &b, &meta, exp).await
}

/// `POST /object/upload/sign/{bucket}/{key}`: `{"url": "/object/upload/sign/…?token=…", "token"}`,
/// for a caller that may write the key. The upload made with it belongs to that caller.
pub(crate) async fn sign_upload(r: &Req, rest: &str) -> ApiResult<Response> {
    let (bucket, key) = object_path(rest)?;
    let caller = auth::required(r).await?;
    let b = bucket_for(r, &caller, &bucket)?;
    let upsert = r.h("x-upsert").is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    r.checker(&caller).allows("s3:PutObject", &b.name, Some(&key)).map_err(write_denied)?;
    if !upsert && r.store().get_object(&b.name, &key).is_ok() {
        return Err(ApiError::key_exists());
    }
    r.store().meter.request(&b.id, Class::B);
    let url = format!("{}/{key}", b.name);
    let mut claims = Map::new();
    if let Some(owner) = caller.sub() {
        claims.insert("owner".into(), json!(owner));
    }
    claims.insert("url".into(), json!(url));
    claims.insert("upsert".into(), json!(upsert));
    claims.insert("scope".into(), json!(UPLOAD));
    let token = sign_token(r, &b, claims, UPLOAD_LINK_S).await?;
    Ok(json_response(&json!({ "url": format!("/object/upload/sign/{url}?token={token}"), "token": token })))
}

/// Whether a request's headers and address show a caller whose body may be kept: a key or a token
/// that holds, or a signed upload URL.
pub(crate) async fn known(r: &Req) -> bool {
    if auth::required(r).await.is_ok() {
        return true;
    }
    let Some(Ok((bucket, key))) = r.path.strip_prefix("object/upload/sign/").map(object_path) else { return false };
    let Some(token) = r.q("token") else { return false };
    verify_token(r, token, &bucket, &key, UPLOAD).await.is_ok()
}

/// `PUT /object/upload/sign/{bucket}/{key}?token=`: the upload, as the signer.
pub(crate) async fn signed_upload(r: &Req, rest: &str, body: Body) -> ApiResult<Response> {
    let (bucket, key) = object_path(rest)?;
    let token = r.q("token").filter(|t| !t.is_empty()).ok_or_else(|| ApiError::missing("token"))?;
    let (claims, b) = verify_token(r, token, &bucket, &key, UPLOAD).await?;
    let owner = claims.get("owner").and_then(Value::as_str).map(str::to_string);
    let upsert = claims.get("upsert").and_then(Value::as_bool).unwrap_or(false);
    let meta = write_body(r, &b, &key, owner, upsert, body).await?;
    Ok(json_response(&json!({ "Id": util::object_id(&b.id, &meta), "Key": format!("{}/{key}", b.name) })))
}
