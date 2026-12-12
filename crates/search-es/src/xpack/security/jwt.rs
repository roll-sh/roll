//! The `jwt` realm (Elasticsearch 9.5.5's `JwtRealm`): services and people call with
//! `Authorization: Bearer <JWT>` that their identity provider signed, plus
//! `ES-Client-Authentication: SharedSecret <secret>` when the realm asks for it, and role
//! mappings ([`super::mapping`]) give the user its roles. docs/search/sso.md is the design.
//!
//! A realm is configured per cluster through [`super::realms`] (`PUT _roll/security/realm/{name}`),
//! with Elasticsearch's setting names. Tokens are checked by `roll_oidc::check`, the one
//! verifier roll's workload identities and accounts' sign-in use too; this module adds only what
//! a realm decides (which keys, which claims, which client) and where its keys come from:
//!
//! - **Keys** are inline (`pkc_jwkset`, what Elasticsearch reads from `pkc_jwkset_path`'s file),
//!   fetched from `pkc_jwkset_path` when it's a URL, or the realm's sealed `hmac_key` for the HS
//!   algorithms (a token's algorithm picks the keyring: an HS token never checks against a
//!   public key). A URL is a tenant's choice, fetched only by [`prepare`], before
//!   authentication: HTTPS, through [`crate::egress`] (public addresses only, the node's deny
//!   lists; `roll.security.jwt.allow_private` for local development), no redirects, at most
//!   `roll_oidc::MAX_JWKS_BYTES`, a 10 s timeout. Keys are kept [`TTL`] and refetched early when a
//!   token names a `kid` they don't have, but a realm fetches at most once per [`REFETCH_MIN`]
//!   whatever tokens arrive, and only for tokens whose `iss` and algorithm it takes: a forged
//!   token can't make roll fetch per request. Keys up to [`STALE_OK`] old keep working while the
//!   issuer is down. Authentication itself never fetches.
//! - **Checked**, in Elasticsearch's order: the client's shared secret (constant time; a realm
//!   with `client_authentication.type: none` refuses a request that sends one), the algorithm
//!   against `allowed_signature_algorithms` (never `none`), `iss` exactly, the signature by
//!   `kid`, `exp` and `iat` (both required) and `nbf` with `allowed_clock_skew` (60 s, at most 5
//!   min), `aud` against `allowed_audiences`, `allowed_subjects` / `allowed_subject_patterns`,
//!   `required_claims`, then the principal claim. Tokens over `roll_oidc::MAX_JWT_BYTES` are
//!   never parsed.
//! - **Nothing is cached** but public keys: every request verifies its token and maps its roles
//!   again, so a role mapping's change applies to the next request.
//!
//! A JWT user is a user of the cluster's own security: its roles are the cluster's roles, never
//! roll's operator, the cluster's owner or another cluster's identity.

use super::{AuthKind, Principal};
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use roll_oidc::{Alg, Jwt, KeySet, Keyring, Policy};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The realm type.
pub const TYPE: &str = "jwt";
/// The node setting that lets realms fetch keys from private addresses over plain HTTP (local
/// development and tests only; never a tenant's).
pub const ALLOW_PRIVATE: &str = "roll.security.jwt.allow_private";
/// The header a client authenticates itself with (`SharedSecret <secret>`).
pub const CLIENT_AUTH_HEADER: &str = "es-client-authentication";
/// How long fetched keys are used before they're fetched again.
pub const TTL: Duration = Duration::from_secs(600);
/// How long fetched keys keep working while their URL fails.
pub const STALE_OK: Duration = Duration::from_secs(86_400);
/// The least time between two fetches of one realm's keys (an unknown `kid`, a failure).
pub const REFETCH_MIN: Duration = Duration::from_secs(30);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The most clock skew a realm may allow.
pub const MAX_SKEW_S: i64 = 300;
/// Claims Elasticsearch reads as dates: never in a user's metadata or a refusal's description.
const DATE_CLAIMS: [&str; 3] = ["exp", "nbf", "iat"];

/// Which token a realm takes (`token_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenType {
    IdToken,
    AccessToken,
}

/// Where a realm's public keys come from.
#[derive(Clone, Debug)]
pub enum Jwks {
    None,
    /// `pkc_jwkset_path` as a URL: fetched by [`prepare`].
    Url(String),
    /// `pkc_jwkset`: the document itself, parsed once.
    Inline(Arc<KeySet>),
}

/// A `jwt` realm's settings, checked ([`Config::parse`]); secrets stay sealed until used.
#[derive(Clone, Debug)]
pub struct Config {
    pub name: String,
    pub order: i64,
    pub enabled: bool,
    pub issuer: String,
    pub audiences: Vec<String>,
    pub algs: Vec<Alg>,
    pub jwks: Jwks,
    /// Sealed `hmac_key`.
    pub hmac_key: Option<String>,
    pub principal_claim: String,
    pub groups_claim: Option<String>,
    pub name_claim: Option<String>,
    pub mail_claim: Option<String>,
    pub dn_claim: Option<String>,
    pub token_type: TokenType,
    pub fallback_sub: Option<String>,
    pub fallback_aud: Option<String>,
    pub subjects: Vec<String>,
    pub subject_patterns: Vec<String>,
    pub required: Vec<(String, Vec<Value>)>,
    /// Sealed `client_authentication.shared_secret`; `None` with `client_authentication.type: none`.
    pub shared_secret: Option<String>,
    pub skew_s: i64,
    pub populate_metadata: bool,
}

/// The settings a `jwt` realm takes (besides `type`, `order` and `enabled`), and the secret ones.
pub const SETTINGS: &[&str] = &[
    "allowed_issuer",
    "allowed_audiences",
    "allowed_signature_algorithms",
    "pkc_jwkset_path",
    "pkc_jwkset",
    "claims.principal",
    "claims.groups",
    "claims.name",
    "claims.mail",
    "claims.dn",
    "token_type",
    "fallback_claims.sub",
    "fallback_claims.aud",
    "allowed_subjects",
    "allowed_subject_patterns",
    "client_authentication.type",
    "allowed_clock_skew",
    "populate_user_metadata",
];
pub const SECRETS: &[&str] = &["client_authentication.shared_secret", "hmac_key"];
/// `required_claims.<claim>`: a value or a list of them.
pub const REQUIRED_PREFIX: &str = "required_claims.";

fn bad(msg: impl Into<String>) -> EsError {
    EsError::illegal_argument(msg.into())
}

/// A setting's strings: a string (comma-separated, as `elasticsearch.yml` lists may be) or a list.
fn list(v: &Value) -> Vec<String> {
    match v {
        Value::Arr(a) => a.iter().map(Value::to_es_string).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        Value::Null => Vec::new(),
        other => other.to_es_string().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
    }
}

/// `60s`, `2m`, `500ms` or a number of seconds, in whole seconds.
fn seconds(v: &Value) -> Option<i64> {
    let s = v.to_es_string();
    let s = s.trim();
    let (num, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 0)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else {
        (s, 1)
    };
    let n: i64 = num.trim().parse().ok().filter(|n| *n >= 0)?;
    Some(if mult == 0 { n / 1000 } else { n.checked_mul(mult)? })
}

impl Config {
    /// A stored realm (`settings`: dotted names, no secrets; `secrets`: sealed values) as a
    /// config, checked as [`super::realms`] checks it before storing.
    pub fn parse(name: &str, order: i64, enabled: bool, settings: &Map, secrets: &Map) -> EsResult<Config> {
        let get = |k: &str| settings.get(k);
        let text = |k: &str| get(k).map(Value::to_es_string).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let issuer = text("allowed_issuer").ok_or_else(|| bad(format!("realm [{name}]: [allowed_issuer] is required")))?;
        // Matched byte for byte, as Elasticsearch does, so it's stored as tokens carry it, in the
        // one form an issuer has (OpenID Connect's: an https URL, its host in lower case). A
        // trailing `/` stays: Auth0's and Entra v1's `iss` carry one.
        if !normalized_issuer(&issuer) || get("allowed_issuer").and_then(Value::as_str) != Some(issuer.as_str()) {
            return Err(bad(format!("realm [{name}]: [allowed_issuer] is the issuer exactly as its tokens' iss carries it: an https URL with its host in lower case, no spaces")));
        }
        let audiences = get("allowed_audiences").map(list).unwrap_or_default();
        if audiences.is_empty() {
            return Err(bad(format!("realm [{name}]: [allowed_audiences] is required")));
        }
        let mut algs = Vec::new();
        for a in get("allowed_signature_algorithms").map(list).unwrap_or_else(|| vec!["RS256".into()]) {
            let Some(alg) = Alg::parse(&a) else {
                return Err(bad(format!("realm [{name}]: [allowed_signature_algorithms] can't hold [{a}]: roll takes {}", Alg::ALL.map(|a| a.name()).join(", "))));
            };
            algs.push(alg);
        }
        if algs.is_empty() {
            return Err(bad(format!("realm [{name}]: [allowed_signature_algorithms] is empty")));
        }
        let jwks = match (text("pkc_jwkset_path"), text("pkc_jwkset")) {
            (Some(_), Some(_)) => return Err(bad(format!("realm [{name}]: give [pkc_jwkset_path] or [pkc_jwkset], not both"))),
            (Some(url), None) => {
                let u = reqwest::Url::parse(&url).map_err(|_| bad(format!("realm [{name}]: [pkc_jwkset_path] must be an https URL (roll takes a file's content as [pkc_jwkset])")))?;
                if !matches!(u.scheme(), "https" | "http") || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() {
                    return Err(bad(format!("realm [{name}]: [pkc_jwkset_path] must be an https URL without credentials")));
                }
                Jwks::Url(url)
            }
            (None, Some(doc)) => {
                public_only(&doc).map_err(|e| bad(format!("realm [{name}]: [pkc_jwkset]: {e}")))?;
                let set = KeySet::parse(doc.as_bytes()).map_err(|e| bad(format!("realm [{name}]: [pkc_jwkset]: {e}")))?;
                if set.is_empty() {
                    return Err(bad(format!("realm [{name}]: [pkc_jwkset] has no key roll can verify with")));
                }
                Jwks::Inline(Arc::new(set))
            }
            (None, None) => Jwks::None,
        };
        let hmac_key = secrets.get("hmac_key").and_then(Value::as_str).map(str::to_string);
        let public = algs.iter().any(|a| !a.is_hmac());
        if public && matches!(jwks, Jwks::None) {
            return Err(bad(format!("realm [{name}]: [pkc_jwkset_path] or [pkc_jwkset] is required for the RS, PS and ES algorithms")));
        }
        if algs.iter().any(|a| a.is_hmac()) && hmac_key.is_none() {
            return Err(bad(format!("realm [{name}]: [hmac_key] is required for the HS algorithms")));
        }
        let token_type = match text("token_type").as_deref() {
            None | Some("id_token") => TokenType::IdToken,
            Some("access_token") => TokenType::AccessToken,
            Some(t) => return Err(bad(format!("realm [{name}]: [token_type] is id_token or access_token, not [{t}]"))),
        };
        let (fallback_sub, fallback_aud) = (text("fallback_claims.sub"), text("fallback_claims.aud"));
        if token_type == TokenType::IdToken && (fallback_sub.is_some() || fallback_aud.is_some()) {
            return Err(bad(format!("realm [{name}]: [fallback_claims.*] are for token_type [access_token]")));
        }
        let subjects = get("allowed_subjects").map(list).unwrap_or_default();
        let subject_patterns = get("allowed_subject_patterns").map(list).unwrap_or_default();
        if let Some((p, why)) = subject_patterns.iter().find_map(|p| super::mapping::pattern_ok(p).err().map(|e| (p, e))) {
            return Err(bad(format!("realm [{name}]: [allowed_subject_patterns] holds [{p}], which isn't a pattern: {why}")));
        }
        if token_type == TokenType::AccessToken && subjects.is_empty() && subject_patterns.is_empty() {
            return Err(bad(format!("realm [{name}]: token_type [access_token] needs [allowed_subjects] or [allowed_subject_patterns]")));
        }
        // An issuer that signs for everyone (GitHub Actions, Google, Entra…): the realm names one
        // of its tenants in its subjects, or anyone's token would sign in (roll-oidc's rule).
        //
        // roll-oidc's rule reads `*` globs. A realm's patterns are richer (Lucene's `?` and
        // `/regex/`, `mapping::pattern_matches`), so they reach the rule in its own terms: a
        // regex is refused outright for such an issuer, and every `?` (escaped or not) counts
        // as a `*`, so a tenant part with one is open. `allowed_subjects` compare exactly.
        if roll_oidc::open_to_others(&issuer, "*").is_some() {
            if let Some(p) = subject_patterns.iter().find(|p| p.len() >= 2 && p.starts_with('/') && p.ends_with('/')) {
                return Err(bad(format!("realm [{name}]: {issuer} signs for everyone: [allowed_subject_patterns] can't hold a regular expression ([{p}]) for it; name its tenant literally")));
            }
            let globs: Vec<String> = subject_patterns.iter().map(|p| p.replace('?', "*")).collect();
            let shape = subjects.iter().chain(&globs).find_map(|s| roll_oidc::open_to_others(&issuer, s)).or_else(|| (subjects.is_empty() && subject_patterns.is_empty()).then(|| roll_oidc::open_to_others(&issuer, "*")).flatten());
            if let Some(shape) = shape {
                return Err(bad(format!("realm [{name}]: {issuer} signs for everyone: [allowed_subjects] or [allowed_subject_patterns] must name one of its tenants, {shape}")));
            }
        }
        let mut required = Vec::new();
        for (k, v) in settings {
            if let Some(claim) = k.strip_prefix(REQUIRED_PREFIX) {
                let values = match v {
                    Value::Arr(a) => a.clone(),
                    other => vec![other.clone()],
                };
                if claim.is_empty() || values.is_empty() || ["iss", "aud", "sub", "exp", "nbf", "iat"].contains(&claim) {
                    return Err(bad(format!("realm [{name}]: [{k}] must name a claim other than iss, aud, sub and the times, with a value")));
                }
                required.push((claim.to_string(), values));
            }
        }
        let shared_secret = match text("client_authentication.type").as_deref() {
            None | Some("shared_secret") => Some(secrets.get("client_authentication.shared_secret").and_then(Value::as_str).map(str::to_string).ok_or_else(|| {
                bad(format!("realm [{name}]: [client_authentication.shared_secret] is required with client_authentication.type [shared_secret] (the default; [none] takes no client secret)"))
            })?),
            Some("none") => None,
            Some(t) => return Err(bad(format!("realm [{name}]: [client_authentication.type] is shared_secret or none, not [{t}]"))),
        };
        let skew_s = match get("allowed_clock_skew") {
            None => 60,
            Some(v) => seconds(v).filter(|s| *s <= MAX_SKEW_S).ok_or_else(|| bad(format!("realm [{name}]: [allowed_clock_skew] is a time of at most {MAX_SKEW_S}s")))?,
        };
        let populate_metadata = match get("populate_user_metadata") {
            None => true,
            Some(v) => v.as_bool().or_else(|| v.as_str().and_then(|s| s.parse().ok())).ok_or_else(|| bad(format!("realm [{name}]: [populate_user_metadata] is true or false")))?,
        };
        Ok(Config {
            name: name.to_string(),
            order,
            enabled,
            issuer,
            audiences,
            algs,
            jwks,
            hmac_key,
            principal_claim: text("claims.principal").unwrap_or_else(|| "sub".into()),
            groups_claim: text("claims.groups"),
            name_claim: text("claims.name"),
            mail_claim: text("claims.mail"),
            dn_claim: text("claims.dn"),
            token_type,
            fallback_sub,
            fallback_aud,
            subjects,
            subject_patterns,
            required,
            shared_secret,
            skew_s,
            populate_metadata,
        })
    }
}

/// Whether `issuer` is an OpenID Connect issuer in its one form: `https://`, a lower-case host,
/// no spaces, query or fragment.
fn normalized_issuer(issuer: &str) -> bool {
    let Some(rest) = issuer.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    !host.is_empty() && host == host.to_ascii_lowercase() && !issuer.chars().any(|c| c.is_whitespace() || c == '?' || c == '#')
}

/// Members of a JWK that hold secret or private key material.
const PRIVATE_MEMBERS: [&str; 8] = ["k", "d", "p", "q", "dp", "dq", "qi", "oth"];

/// Refuses a public JWKS that holds anything secret: it's stored as a setting, shown by `GET`
/// and in audit entries. Symmetric keys go in `hmac_key`, sealed.
fn public_only(doc: &str) -> Result<(), String> {
    let v: serde_json::Value = serde_json::from_str(doc).map_err(|e| format!("the JWKS isn't JSON: {e}"))?;
    for k in v.get("keys").and_then(serde_json::Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        if k.get("kty").and_then(serde_json::Value::as_str) == Some("oct") || PRIVATE_MEMBERS.iter().any(|m| k.get(m).is_some()) {
            return Err("it holds a symmetric or private key: give public keys only (an HMAC key goes in [hmac_key], sealed)".into());
        }
    }
    Ok(())
}

/// Whether a Bearer value is shaped like a JWS (three base64url parts, a JSON header): only those
/// go to the realms.
pub fn looks_like_jwt(token: &str) -> bool {
    token.len() <= roll_oidc::MAX_JWT_BYTES && token.starts_with("eyJ") && token.bytes().filter(|b| *b == b'.').count() == 2 && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.=".contains(&b))
}

/// The Bearer value of an `Authorization` header, if it's shaped like a JWT.
pub fn bearer_jwt(header: Option<&str>) -> Option<&str> {
    let h = header?.trim();
    let (scheme, value) = h.split_once(' ')?;
    let value = value.trim();
    (scheme.eq_ignore_ascii_case("bearer") && looks_like_jwt(value)).then_some(value)
}

/// The cluster's enabled `jwt` realms, in order (none on an OpenSearch-flavor cluster, which may
/// keep an Elasticsearch flavor's realms in its state). Parsed once per cluster state, so a
/// token, whoever sends it, never costs a parse of the realms' settings or keys. A realm whose
/// stored settings no longer parse (it can't happen through the API) is left out.
pub fn realms(cluster: &Cluster) -> Arc<Vec<Config>> {
    if cluster.dialect != crate::cluster::Dialect::Elasticsearch {
        return Arc::default();
    }
    let st = cluster.state();
    if st.metadata.xpack.iter(super::realms::REALMS).next().is_none() {
        return Arc::default();
    }
    let cached = cluster.xpack.jwks.configs.lock().as_ref().filter(|(uuid, _)| *uuid == st.state_uuid).map(|(_, c)| c.clone());
    if let Some(c) = cached {
        return c;
    }
    let parsed: Arc<Vec<Config>> = Arc::new(super::realms::configured(cluster).into_iter().filter_map(|(name, rec)| super::realms::config(&name, &rec).ok()).filter(|c| c.enabled).collect());
    *cluster.xpack.jwks.configs.lock() = Some((st.state_uuid.clone(), parsed.clone()));
    parsed
}

// --- keys --------------------------------------------------------------------------------------

/// Fetched keys of each realm (by realm name and URL), kept while the cluster is loaded.
#[derive(Default)]
pub struct KeyCache {
    entries: parking_lot::Mutex<HashMap<String, Entry>>,
    /// The realms as last parsed, with the state (`state_uuid`) they were read from.
    configs: parking_lot::Mutex<Option<(String, Arc<Vec<Config>>)>>,
    /// One fetch per realm at a time: requests that need it wait for its answer.
    fetching: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Clone)]
struct Entry {
    url: String,
    keys: Option<(Arc<KeySet>, Instant)>,
    /// The last fetch started (whatever came of it).
    tried: Instant,
}

impl KeyCache {
    /// The realm's keys from `url`, if they were fetched less than [`STALE_OK`] ago.
    fn get(&self, realm: &str, url: &str) -> Option<Arc<KeySet>> {
        let e = self.entries.lock();
        let entry = e.get(realm).filter(|e| e.url == url)?;
        entry.keys.as_ref().filter(|(_, at)| at.elapsed() < STALE_OK).map(|(k, _)| k.clone())
    }

    /// Whether `realm` should fetch from `url` now for a token naming `kid`.
    fn due(&self, realm: &str, url: &str, kid: Option<&str>) -> bool {
        let e = self.entries.lock();
        let Some(entry) = e.get(realm).filter(|e| e.url == url) else { return true };
        if entry.tried.elapsed() < REFETCH_MIN {
            return false;
        }
        match &entry.keys {
            None => true,
            Some((keys, at)) => at.elapsed() >= TTL || kid.is_some_and(|k| !keys.has_kid(k)),
        }
    }

    fn started(&self, realm: &str, url: &str) {
        let mut e = self.entries.lock();
        if e.len() >= 64 && !e.contains_key(realm) {
            e.clear();
        }
        let keep = e.get(realm).filter(|x| x.url == url).and_then(|x| x.keys.clone());
        e.insert(realm.to_string(), Entry { url: url.to_string(), keys: keep, tried: Instant::now() });
    }

    fn fetched(&self, realm: &str, url: &str, keys: KeySet) {
        let mut e = self.entries.lock();
        if let Some(x) = e.get_mut(realm).filter(|x| x.url == url) {
            x.keys = Some((Arc::new(keys), Instant::now()));
        }
    }

    /// Forgets a realm's keys (it was changed or deleted).
    pub fn forget(&self, realm: &str) {
        self.entries.lock().remove(realm);
    }
}

/// Fetches the keys a request's JWT needs, when they're due ([`KeyCache`]'s rules), before the
/// request is authenticated: only for realms that take the token's `iss` and algorithm. Never
/// fails a request: a token whose keys couldn't be had fails authentication.
pub async fn prepare(cluster: &Cluster, authorization: Option<&str>) {
    let Some(token) = bearer_jwt(authorization) else { return };
    let realms = realms(cluster);
    if realms.is_empty() {
        return;
    }
    let Ok(jwt) = Jwt::parse(token) else { return };
    let iss = jwt.str("iss").map(str::to_string);
    let kid = jwt.kid().map(str::to_string);
    let cache = &cluster.xpack.jwks;
    let due: Vec<(String, String)> = realms
        .iter()
        .filter_map(|realm| match &realm.jwks {
            Jwks::Url(url) if iss.as_deref() == Some(realm.issuer.as_str()) && realm.algs.contains(&jwt.alg()) && !jwt.alg().is_hmac() => Some((realm.name.clone(), url.clone())),
            _ => None,
        })
        .filter(|(name, url)| cache.due(name, url, kid.as_deref()))
        .collect();
    if due.is_empty() {
        return;
    }
    // Boxed: the common case (keys at hand) adds nothing to every request's future. A remote
    // wait, the wait for another request's fetch of the same realm's keys included: that
    // request waits without its slots and needs them back after (`thread_pool::remote`).
    Box::pin(crate::thread_pool::remote(async move {
        for (name, url) in due {
            let lock = cache.fetching.lock().entry(name.clone()).or_default().clone();
            let _one = lock.lock().await;
            // Someone else may just have fetched, or tried to.
            if !cache.due(&name, &url, kid.as_deref()) {
                continue;
            }
            cache.started(&name, &url);
            if let Ok(keys) = fetch(cluster, &url).await {
                cache.fetched(&name, &url, keys);
            }
        }
    }))
    .await;
}

/// Why a realm's keys couldn't be fetched (never shown to a client: their token just fails).
async fn fetch(cluster: &Cluster, url: &str) -> Result<KeySet, String> {
    let egress = crate::egress::Egress::of_cluster(cluster, ALLOW_PRIVATE);
    let u = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if u.scheme() != "https" && !egress.allow_private() {
        return Err("keys are fetched over https only".into());
    }
    egress.check_url_now(&u).await.map_err(|e| e.to_string())?;
    let client = reqwest::Client::builder()
        .connect_timeout(FETCH_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(egress.resolver())
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(u).header("accept", "application/json").send().await.map_err(|e| e.to_string())?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("the JWKS URL answered {}", resp.status()));
    }
    let mut resp = resp;
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > roll_oidc::MAX_JWKS_BYTES {
            return Err("the JWKS is too large".into());
        }
        body.extend_from_slice(&chunk);
    }
    let set = KeySet::parse(&body)?;
    if set.is_empty() {
        return Err("the JWKS has no key roll can verify with".into());
    }
    Ok(set)
}

// --- authentication ----------------------------------------------------------------------------

/// Authenticates a Bearer JWT against the cluster's `jwt` realms, in order (`client_auth`: the
/// `ES-Client-Authentication` header). `None`: no enabled realm, or not a JWT (other Bearer
/// credentials, an unsigned token), so the request goes on to the token service as before.
pub fn authenticate(cluster: &Cluster, token: &str, client_auth: Option<&str>, uri: &str) -> Option<EsResult<Principal>> {
    if !looks_like_jwt(token) {
        return None;
    }
    let realms = realms(cluster);
    if realms.is_empty() {
        return None;
    }
    let jwt = Jwt::parse(token).ok()?;
    let now = crate::time::now_millis() / 1000;
    for realm in realms.iter() {
        if let Ok(p) = verify(cluster, realm, &jwt, client_auth, now) {
            return Some(Ok(p));
        }
    }
    Some(Err(super::unauthorized(format!("unable to authenticate user [{}] for REST request [{uri}]", describe(&jwt))).with_meta("additional_unsuccessful_credentials", "oauth2 token: invalid token")))
}

/// How Elasticsearch names an unauthenticated JWT in its refusal: its claims by name, each
/// `'name:value'` (a list's values joined by commas), dates left out.
fn describe(jwt: &Jwt<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (k, v) in &jwt.claims {
        if DATE_CLAIMS.contains(&k.as_str()) {
            continue;
        }
        let one = |v: &serde_json::Value| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(_) | serde_json::Value::Bool(_) => Some(v.to_string()),
            _ => None,
        };
        let text = match v {
            serde_json::Value::Array(a) => a.iter().map(one).collect::<Option<Vec<_>>>().map(|v| v.join(",")),
            other => one(other),
        };
        if let Some(t) = text {
            parts.push(format!("'{k}:{t}'"));
        }
    }
    parts.sort();
    parts.join(" ")
}

/// Why a realm didn't take a token (kept from clients, who get one refusal for every realm).
#[derive(Debug)]
struct Refused(#[allow(dead_code)] String);

fn refused(m: impl Into<String>) -> Refused {
    Refused(m.into())
}

/// Equal in constant time (by their SHA-256s, so the lengths don't show either).
fn same_secret(a: &str, b: &str) -> bool {
    use roll_crypto::sha2::{Digest, Sha256};
    let (x, y) = (Sha256::digest(a.as_bytes()), Sha256::digest(b.as_bytes()));
    x.iter().zip(y.iter()).fold(0u8, |acc, (p, q)| acc | (p ^ q)) == 0
}

fn verify(cluster: &Cluster, realm: &Config, jwt: &Jwt<'_>, client_auth: Option<&str>, now: i64) -> Result<Principal, Refused> {
    let open = |kind: &str, sealed: &str| crate::seal::open(cluster, &super::realms::secret_kind(cluster, &realm.name, kind), sealed).map_err(|_| refused(format!("the realm's {kind} can't be opened here")));
    // The client first (`JwtRealm`'s order).
    let given = client_auth.map(str::trim).filter(|h| !h.is_empty());
    match (&realm.shared_secret, given) {
        (Some(sealed), Some(h)) => {
            let secret = open("client_authentication.shared_secret", sealed)?;
            let ok = h.split_once(' ').is_some_and(|(scheme, value)| scheme.eq_ignore_ascii_case("sharedsecret") && same_secret(value.trim(), &secret));
            if !ok {
                return Err(refused("the client's shared secret doesn't match"));
            }
        }
        (Some(_), None) => return Err(refused("the realm needs the client's shared secret")),
        (None, Some(_)) => return Err(refused("the realm takes no client secret")),
        (None, None) => {}
    }
    let audience_claim = match (realm.token_type, &realm.fallback_aud) {
        (TokenType::AccessToken, Some(f)) if !jwt.claims.contains_key("aud") => f.as_str(),
        _ => "aud",
    };
    let audiences: Vec<&str> = realm.audiences.iter().map(String::as_str).collect();
    let policy = Policy { issuer: &realm.issuer, exact_issuer: true, audiences: &audiences, algs: &realm.algs, leeway_s: realm.skew_s, max_lifetime_s: None, require_iat: true, audience_claim };
    let secret;
    let keys;
    let keyring = if jwt.alg().is_hmac() {
        let sealed = realm.hmac_key.as_deref().ok_or_else(|| refused("the realm has no hmac_key"))?;
        secret = open("hmac_key", sealed)?;
        Keyring::Hmac(secret.as_bytes())
    } else {
        keys = match &realm.jwks {
            Jwks::Inline(set) => set.clone(),
            Jwks::Url(url) => cluster.xpack.jwks.get(&realm.name, url).ok_or_else(|| refused("the realm's keys haven't been fetched"))?,
            Jwks::None => return Err(refused("the realm has no public keys")),
        };
        Keyring::Jwks(&keys)
    };
    roll_oidc::check(jwt, keyring, &policy, now).map_err(|e| refused(e.to_string()))?;
    let claim_str = |name: &str| jwt.claims.get(name).and_then(serde_json::Value::as_str).filter(|s| !s.is_empty());
    let sub = match (realm.token_type, &realm.fallback_sub) {
        (TokenType::AccessToken, Some(f)) if !jwt.claims.contains_key("sub") => claim_str(f),
        _ => claim_str("sub"),
    };
    if !realm.subjects.is_empty() || !realm.subject_patterns.is_empty() {
        let Some(sub) = sub else { return Err(refused("the token has no subject")) };
        if !realm.subjects.iter().any(|s| s == sub) && !realm.subject_patterns.iter().any(|p| super::mapping::pattern_matches(p, sub)) {
            return Err(refused("the token's subject isn't allowed"));
        }
    }
    for (claim, want) in &realm.required {
        let have = jwt.claims.get(claim).map(|v| match v {
            serde_json::Value::Array(a) => a.iter().take(roll_oidc::MAX_CLAIM_ELEMENTS).cloned().collect(),
            other => vec![other.clone()],
        });
        let matches = have.is_some_and(|have| have.iter().any(|h| want.iter().any(|w| crate::scripting::to_serde(w) == *h)));
        if !matches {
            return Err(refused(format!("the token's [{claim}] isn't a required value")));
        }
    }
    // `sub` is the access token's fallback claim when it has none (`fallback_claims.sub`).
    let principal = if realm.principal_claim == "sub" { sub } else { claim_str(&realm.principal_claim) };
    let username = principal.ok_or_else(|| refused(format!("the token has no [{}] to name its user", realm.principal_claim)))?.to_string();
    let groups: Vec<String> = match realm.groups_claim.as_deref().and_then(|g| jwt.claims.get(g)) {
        Some(serde_json::Value::String(s)) => vec![s.clone()],
        Some(serde_json::Value::Array(a)) => a.iter().take(roll_oidc::MAX_CLAIM_ELEMENTS).filter_map(serde_json::Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    };
    let opt = |c: &Option<String>| c.as_deref().and_then(claim_str).map(str::to_string);
    let dn = opt(&realm.dn_claim);
    let mut metadata = Map::new();
    if realm.populate_metadata {
        for (k, v) in &jwt.claims {
            if DATE_CLAIMS.contains(&k.as_str()) {
                continue;
            }
            let scalar = |v: &serde_json::Value| matches!(v, serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_));
            let v = match (k.as_str(), v) {
                // `aud` is a list once parsed, as Elasticsearch's claims set has it.
                ("aud", serde_json::Value::String(s)) => serde_json::Value::Array(vec![serde_json::Value::String(s.clone())]),
                (_, serde_json::Value::Array(a)) if a.iter().all(scalar) => serde_json::Value::Array(a.iter().take(roll_oidc::MAX_CLAIM_ELEMENTS).cloned().collect()),
                (_, v) if scalar(v) => v.clone(),
                _ => continue,
            };
            if let Ok(Some(v)) = crate::json::parse(v.to_string().as_bytes()) {
                metadata.insert(format!("jwt_claim_{k}"), v);
            }
        }
        metadata.insert("jwt_token_type".into(), (if realm.token_type == TokenType::IdToken { "id_token" } else { "access_token" }).into());
    }
    let metadata = Value::Obj(metadata);
    let user = super::mapping::User { username: &username, dn: dn.as_deref(), groups: &groups, realm: &realm.name, metadata: &metadata };
    let roles = super::mapping::roles(cluster, &user).map_err(|e| refused(e.reason()))?;
    let text = |v: Option<String>| v.map(Value::from).unwrap_or(Value::Null);
    Ok(Principal {
        username,
        roles,
        full_name: text(opt(&realm.name_claim)),
        email: text(opt(&realm.mail_claim)),
        metadata: metadata.clone(),
        realm_name: realm.name.clone().into(),
        realm_type: TYPE,
        kind: AuthKind::Realm,
        authenticating: None,
        mapped_from: Some(Box::new(super::MappedFrom { groups, dn, metadata })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shared issuer's tenant must be literal in the realm's own pattern language: `?` and
    /// `/regex/` open it as `*` does (round 2's M1), on every shared issuer.
    #[test]
    fn subject_patterns_name_a_shared_issuers_tenant_literally() {
        let parse = |issuer: &str, patterns: &[&str]| {
            let mut s = Map::new();
            for (k, v) in [("allowed_issuer", Value::from(issuer)), ("allowed_audiences", Value::from("svc")), ("allowed_signature_algorithms", Value::from("HS256")), ("client_authentication.type", Value::from("none"))] {
                s.insert(k.into(), v);
            }
            s.insert("allowed_subject_patterns".into(), Value::Arr(patterns.iter().map(|p| Value::from(*p)).collect()));
            let mut secrets = Map::new();
            secrets.insert("hmac_key".into(), Value::from("sealed"));
            Config::parse("idp", 1, true, &s, &secrets)
        };
        let google_qs = "?".repeat(21);
        let entra = "https://login.microsoftonline.com/00000000-0000-0000-0000-00000000c0d2/v2.0";
        let ado = "https://vstoken.dev.azure.com/00000000-0000-0000-0000-00000000a0b1";
        for (issuer, open, pinned) in [
            ("https://token.actions.githubusercontent.com", vec!["repo:?????/app:*", "/repo:acme.+/", "repo:acme/?pp:*"], "repo:acme/app:*"),
            ("https://token.actions.githubusercontent.com/acme-corp", vec!["repo:?????/app:*", "/.+/"], "repo:acme/app:ref:refs/heads/main"),
            ("https://gitlab.com", vec!["project_path:????/app:*", "/project_path:.+/"], "project_path:acme/app:*"),
            ("https://app.terraform.io", vec!["organization:???:*", "/organization:[a-z]+:.*/"], "organization:acme:*"),
            ("https://agent.buildkite.com", vec!["organization:???:*", "/.+/"], "organization:acme:*"),
            ("https://accounts.google.com", vec!["/[0-9]+/", google_qs.as_str(), "1?"], "112233445566778899001"),
            (entra, vec!["/.+/", "/eid1/?"], "/eid1/c/pub/t/dGVzdA/a/dGVzdA/sc/org-1/sc-1"),
            (ado, vec!["sc://o/proj/???", "p://o/proj/?", "/sc:.+/"], "sc://o/proj/conn"),
        ] {
            for p in open {
                assert!(parse(issuer, &[p]).is_err(), "{issuer} took [{p}]");
            }
            assert!(parse(issuer, &[pinned]).is_ok(), "{issuer} refused its own tenant [{pinned}]");
        }
        // Not a shared issuer: the realm's whole pattern language.
        assert!(parse("https://idp.example.com", &["/svc-.+/", "svc-???"]).is_ok());
    }

    #[test]
    fn only_jws_shaped_bearer_values_reach_the_realms() {
        assert!(looks_like_jwt("eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ4In0.c2ln"));
        for not in ["c1_secret", "dGtu", "eyJhbGciOiJSUzI1NiJ9.eyJ9", "eyJ.a.b.c", "eyJ a.b.c"] {
            assert!(!looks_like_jwt(not), "{not}");
        }
        assert!(!looks_like_jwt(&format!("eyJ{}.a.b", "x".repeat(roll_oidc::MAX_JWT_BYTES))));
        assert_eq!(seconds(&Value::from("2m")), Some(120));
        assert_eq!(seconds(&Value::from("1500ms")), Some(1));
    }

    async fn put(c: &Cluster, uri: &str, body: serde_json::Value) -> u16 {
        crate::handle(c, crate::EsRequest::json("PUT", uri, body.to_string())).await.status
    }

    fn hs256(claims: serde_json::Value) -> String {
        use base64::Engine;
        use roll_crypto::hmac::Mac;
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let si = format!("{}.{}", b64(br#"{"alg":"HS256","typ":"JWT"}"#), b64(claims.to_string().as_bytes()));
        let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(KEY.as_bytes()).unwrap();
        mac.update(si.as_bytes());
        format!("{si}.{}", b64(&mac.finalize().into_bytes()))
    }

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    /// A realm is refused when saved if its tokens couldn't be checked as it says: another
    /// spelling of a shared issuer (no subjects), padding, secret material in its public keys,
    /// a key-set URL that isn't https or is private. And a JWT user's background job runs only
    /// while its realm is there and the mappings still give it its roles (the maker's rights now).
    #[tokio::test]
    async fn realms_are_checked_when_saved_and_their_users_jobs_follow_them() {
        use crate::xpack::internal::{principal_of, principal_problem, stored_user};
        let mut cfg = crate::ClusterConfig::new("t");
        cfg.unsealed_secrets = true;
        let c = Cluster::open(cfg, Arc::new(crate::MemoryStore::new())).await.unwrap();
        let realm = |extra: serde_json::Value| {
            let mut r = serde_json::json!({ "type": "jwt", "order": 1, "allowed_issuer": "https://idp.test", "allowed_audiences": ["svc"], "allowed_signature_algorithms": ["HS256"], "hmac_key": KEY, "claims.groups": "groups", "client_authentication.type": "none" });
            r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            r
        };
        let es256 = serde_json::json!({ "allowed_signature_algorithms": ["ES256"], "hmac_key": serde_json::Value::Null });
        let with = |a: &serde_json::Value, b: serde_json::Value| { let mut a = a.clone(); a.as_object_mut().unwrap().extend(b.as_object().unwrap().clone()); a.as_object_mut().unwrap().retain(|_, v| !v.is_null()); a };
        for (why, extra) in [
            ("GitHub's issuer with a slash", serde_json::json!({ "allowed_issuer": "https://token.actions.githubusercontent.com/" })),
            ("Google's scheme-less issuer", serde_json::json!({ "allowed_issuer": "accounts.google.com" })),
            ("a GitHub Enterprise issuer", serde_json::json!({ "allowed_issuer": "https://token.actions.githubusercontent.com/acme-corp" })),
            ("a GitHub Enterprise issuer, any subject", serde_json::json!({ "allowed_issuer": "https://token.actions.githubusercontent.com/acme-corp", "allowed_subjects": ["*"] })),
            ("a padded issuer", serde_json::json!({ "allowed_issuer": " https://idp.test" })),
            ("an issuer in another case", serde_json::json!({ "allowed_issuer": "https://IdP.test" })),
            ("an issuer over http", serde_json::json!({ "allowed_issuer": "http://idp.test" })),
            ("an oct key in the public keys", with(&es256, serde_json::json!({ "pkc_jwkset": r#"{"keys":[{"kty":"oct","k":"c2VjcmV0"}]}"# }))),
            ("a key-set URL over http", with(&es256, serde_json::json!({ "pkc_jwkset_path": "http://idp.test/jwks" }))),
            ("a private key-set URL", with(&es256, serde_json::json!({ "pkc_jwkset_path": "https://169.254.169.254/jwks" }))),
        ] {
            let mut r = realm(extra);
            r.as_object_mut().unwrap().retain(|_, v| !v.is_null());
            assert_eq!(put(&c, "/_roll/security/realm/idp", r).await, 400, "{why}");
        }
        assert_eq!(put(&c, "/_roll/security/realm/idp", realm(serde_json::json!({}))).await, 200);
        assert_eq!(put(&c, "/_security/role/r1", serde_json::json!({ "cluster": ["monitor"] })).await, 200);
        let mapping = |group: &str| serde_json::json!({ "enabled": true, "roles": ["r1"], "rules": { "field": { "groups": group } } });
        assert_eq!(put(&c, "/_security/role_mapping/m", mapping("ops")).await, 200);
        let now = crate::time::now_millis() / 1000;
        let claims = |iss: &str| serde_json::json!({ "iss": iss, "aud": "svc", "sub": "ci", "groups": ["ops"], "iat": now, "exp": now + 600 });
        assert!(authenticate(&c, &hs256(claims("https://idp.test/")), None, "").unwrap().is_err(), "iss is matched exactly");
        let p = authenticate(&c, &hs256(claims("https://idp.test")), None, "").unwrap().unwrap();
        assert_eq!(p.roles, vec!["r1".to_string()]);
        let job = principal_of(&stored_user(&p).unwrap()).unwrap();
        assert_eq!(principal_problem(&c, &job), None);
        assert_eq!(put(&c, "/_security/role_mapping/m", mapping("other")).await, 200);
        assert!(principal_problem(&c, &job).is_some_and(|w| w.contains("no longer mapped to role [r1]")));
        assert_eq!(put(&c, "/_security/role_mapping/m", mapping("ops")).await, 200);
        assert_eq!(principal_problem(&c, &job), None);
        let r = crate::handle(&c, crate::EsRequest::new("DELETE", "/_roll/security/realm/idp")).await;
        assert_eq!(r.status, 200);
        assert!(principal_problem(&c, &job).is_some_and(|w| w.contains("no longer exists or is disabled")));
    }
}
