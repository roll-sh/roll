//! Who is asking (SigV4, SigV4a or SigV2 with roll access keys) and what they may do.

use crate::ctx::Ctx;
use p256::ecdsa::VerifyingKey;
use s3_proto::auth::{Context, Scheme};
use s3_proto::sigv4::{self, Verified};
use s3_proto::{Code, S3Error, sigv4a};
use s3_store::{AccessKey, Bucket};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Access key → (SHA-256 of the secret, public key).
type KeyCache = Mutex<HashMap<String, ([u8; 32], VerifyingKey)>>;

/// SigV4a public keys by access key (with a hash of the secret they came from, so a changed
/// secret derives a new one). The derivation is a few HMACs and a scalar multiplication: cheap,
/// but not per request.
fn ecdsa_key(access_key: &str, secret: &str) -> VerifyingKey {
    const MAX: usize = 10_000;
    static CACHE: OnceLock<KeyCache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let tag: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
    if let Some((t, k)) = cache.lock().unwrap().get(access_key)
        && *t == tag
    {
        return *k;
    }
    let k = sigv4a::verifying_key(access_key, secret);
    let mut c = cache.lock().unwrap();
    if c.len() >= MAX {
        c.clear();
    }
    c.insert(access_key.to_string(), (tag, k));
    k
}

/// How a request is signed, as a policy's `s3:authType`, `s3:signatureversion` and
/// `s3:signatureAge` read it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Signature {
    pub by: &'static str,
    pub version: &'static str,
    /// Milliseconds since a presigned URL or a form was signed (always 0 for SigV2, as on AWS).
    /// Signed headers have none.
    pub age_ms: Option<i64>,
}

impl Signature {
    /// A request signed in its headers with SigV4. The dashboard's and the developer API's
    /// requests count as one.
    pub const HEADER: Self = Self { by: "REST-HEADER", version: "AWS4-HMAC-SHA256", age_ms: None };

    /// `signed_at`: Unix seconds, of a presigned URL or a form.
    pub fn new(by: &'static str, scheme: Scheme, signed_at: Option<i64>, now_s: i64) -> Self {
        let v2 = scheme == Scheme::V2;
        let age_ms = signed_at.map(|at| if v2 { 0 } else { now_s.saturating_sub(at).max(0).saturating_mul(1000) });
        Self { by, version: if v2 { "AWS" } else { Self::HEADER.version }, age_ms }
    }

    /// The values the condition key `key` (lowercase) can have, if they're only these.
    pub fn values_of(key: &str) -> Option<&'static [&'static str]> {
        match key {
            "s3:authtype" => Some(&["REST-HEADER", "REST-QUERY-STRING", "POST"]),
            "s3:signatureversion" => Some(&["AWS", "AWS4-HMAC-SHA256"]),
            _ => None,
        }
    }
}

pub(crate) struct Auth {
    pub key: AccessKey,
    pub verified: Verified,
    pub signature: Signature,
    /// Who the key stands for (see `identity.rs`).
    pub identity: std::sync::Arc<crate::identity::Identity>,
}

/// The identity behind a verified key (`ServiceUnavailable`/`InternalError` if the metadata
/// can't be read).
pub(crate) fn identity_of(ctx: &Ctx, key: &AccessKey) -> Result<std::sync::Arc<crate::identity::Identity>, S3Error> {
    crate::identity::resolve(ctx.store(), key).map(std::sync::Arc::new).map_err(crate::error::store_error)
}

/// Verify the request's signature (header or presigned URL). `None`: anonymous.
pub(crate) fn authenticate(ctx: &Ctx) -> Result<Option<Auth>, S3Error> {
    let pairs = ctx.header_pairs();
    let headers: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let req = sigv4::Request { method: ctx.method.as_str(), path: &ctx.raw_path, query: &ctx.raw_query, headers: &headers };
    let mut found: Option<AccessKey> = None;
    // Why the key didn't resolve (an unknown key, or a bad session token), to report instead
    // of the generic `InvalidAccessKeyId`.
    let mut failure: Option<S3Error> = None;
    // S3 Express sessions (directory buckets) bring theirs in `x-amz-s3session-token`.
    let (token, express) = match crate::temporary::express_token(&ctx.headers, &ctx.query) {
        Some(t) => (Some(t), true),
        None => (crate::temporary::request_token(&ctx.headers, &ctx.query), false),
    };
    let cx = Context { now: ctx.now_s(), vhost_bucket: ctx.vhost.then(|| ctx.bucket_name()) };
    let verified = s3_proto::auth::authenticate(&req, &cx, |id| match crate::temporary::resolve_as(ctx.store(), id, token, express) {
        Ok(k) => {
            let secret = k.secret.clone();
            found = Some(k);
            Some(secret)
        }
        Err(e) => {
            failure = Some(e);
            None
        }
    }, ecdsa_key)
    .map_err(|e| match failure.take() {
        Some(f) if e.code == Code::InvalidAccessKeyId => f,
        _ => e,
    })?;
    Ok(match (verified, found) {
        (Some((scheme, verified)), Some(key)) => {
            if key.id == crate::cdn::CDN_KEY_ID {
                crate::cdn::check_key(ctx, scheme)?;
            }
            // `Authorization` goes first (`s3_proto::auth::scheme`): with one, the query signs nothing.
            let signature = if ctx.headers.contains_key("authorization") {
                Signature::new("REST-HEADER", scheme, None, ctx.now_s())
            } else {
                // Checked with the signature; a SigV2 URL has none.
                let at = ctx.q("X-Amz-Date").and_then(s3_proto::time::parse_amz_date).unwrap_or_default();
                if [crate::cdn::CDN_KEY_ID, CONTROL_KEY_ID].contains(&key.id.as_str()) {
                    own_link(ctx, at)?;
                }
                Signature::new("REST-QUERY-STRING", scheme, Some(at), ctx.now_s())
            };
            Some(Auth { identity: identity_of(ctx, &key)?, key, verified, signature })
        }
        _ => None,
    })
}

/// The control plane's key, which signs its presigned URLs.
pub const CONTROL_KEY_ID: &str = "RKROLLCONTROLPLANE00";

/// A URL that roll presigned at `at` (Unix seconds) is for the bucket that was there then.
fn own_link(ctx: &Ctx, at: i64) -> Result<(), S3Error> {
    match ctx.store().bucket(ctx.bucket_name()) {
        Ok(b) if b.created_at.div_euclid(1000) > at => Err(S3Error::msg(Code::AccessDenied, "The bucket that this URL was signed for is gone.")),
        _ => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Need {
    Read,
    Write,
    Admin,
}

impl Ctx {
    /// The request may do what it asks on `bucket`: its key has `need` there, or the bucket's
    /// policy, ACLs or `public` flag allow it (see `access.rs`).
    pub fn require(&self, bucket: &str, need: Need) -> Result<(), S3Error> {
        let action = crate::access::action_of(self).ok_or_else(|| S3Error::new(Code::MethodNotAllowed))?;
        crate::access::authorize(self, self.who(), bucket, self.key.as_deref(), action, need)
    }

    /// Reading the source of a copy (`s3:GetObject` on it).
    pub fn require_source(&self, bucket: &str, key: &str) -> Result<(), S3Error> {
        crate::access::authorize(self, self.who(), bucket, Some(key), "s3:GetObject", Need::Read)
    }

    /// Reading an object.
    pub fn require_object_read(&self, bucket: &Bucket) -> Result<(), S3Error> {
        self.require(&bucket.name, Need::Read)
    }
}
