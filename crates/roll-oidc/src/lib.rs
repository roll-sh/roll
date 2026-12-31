//! OpenID Connect ID tokens (JWTs, RS256 or ES256) from workloads: a CI job's or a cluster's own
//! short-lived token, verified against its issuer's published keys. roll secrets' workload
//! identities (`roll-secrets/src/identities.rs`), roll-access's trusted machine clients, and roll
//! apps' and roll previews' OIDC rules all check tokens here ([`admits`]), so the rules are one.
//!
//! The same rules as storage's web identity (`s3-server/src/sts/oidc.rs`, which this follows):
//!
//! - Only an issuer an identity names is ever fetched from, over the caller's guarded client
//!   ([`Fetch`]; rolld's: HTTPS, public addresses, no redirects, bounded reads), so a token can't
//!   make roll reach an address of its choosing. The size caps are here, not the caller's.
//! - Keys come from the issuer's discovery document's `jwks_uri`, cached for an hour and fetched
//!   again early (at most every 30 s) when a token names a key id the cache doesn't have. If the
//!   issuer is down, keys up to a day old keep working.
//! - Checked: the signature, `iss` exactly, `aud`, `exp` and `nbf` with 60 s of leeway. The
//!   identity checks `sub` and its other claims.
//!
//! Public keys are cached, never a token or what it maps to.
//!
//! An identity may instead pin its issuer's keys (a JWKS given when it's made, as Vault's
//! `jwt_validation_pubkeys`): then the issuer is only compared with `iss`, never fetched, so an
//! issuer roll can't reach (a cluster's own, `https://kubernetes.default.svc`) works.

use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Why a token didn't check out, or couldn't be checked. Never holds a token.
#[derive(Debug)]
pub enum Error {
    /// The token isn't good (401): its signature, issuer, audience or times.
    Invalid(String),
    /// The issuer's keys couldn't be had (a link problem: 502).
    Unavailable(String),
    /// The caller's fetcher failed: its own error, for the caller to answer as it would.
    Fetch(Box<dyn std::error::Error + Send + Sync>),
    /// Nothing to verify with: no fetcher and no pinned keys.
    Off,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Invalid(m) | Error::Unavailable(m) => f.write_str(m),
            Error::Fetch(e) => e.fmt(f),
            Error::Off => f.write_str("no keys to verify identity tokens with on this server"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// How an issuer's discovery document and keys are fetched: the caller's guarded client, at most
/// `limit` bytes. An issuer is a URL a tenant chose, so this crate relies on its fetcher for SSRF
/// safety: an implementation MUST refuse anything but public addresses (a resolver that drops
/// private ones, and literal private hosts), MUST NOT follow redirects, and MUST stop reading at
/// `limit`. rolld's guarded client (`roll_net::PublicOnly`) is the one both callers hand it.
pub trait Fetch {
    fn get(&self, url: &str, limit: usize) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>;
}

/// Issuers every tenant of theirs shares (every GitHub repo's Actions sign with GitHub's): an
/// identity of theirs names one tenant in its subject, literally, or anyone's job could log in as
/// it. (issuer, subject prefix, whether the tenant is `owner/name`, the shape to show.) A prefix of
/// "" means the whole subject is literal (Google's `sub` is an account's number).
///
/// Each is shared because one issuer URL signs every tenant's jobs: GitHub Actions' signs every
/// repository's workflows, GitLab.com's every project's pipelines on gitlab.com, Terraform Cloud's
/// (app.terraform.io) every organization's runs, Buildkite's every organization's agents, and
/// Google's every account's ID tokens. Issuers one per organization or workspace, but shared by
/// everything in it (Azure Pipelines, Entra, CircleCI, Bitbucket Pipelines), are in
/// [`open_to_others`].
pub const SHARED: &[(&str, &str, bool, &str)] = &[
    (GITHUB_ACTIONS, "repo:", true, "repo:<owner>/<repo>:… (GitHub Actions' sub)"),
    ("https://gitlab.com", "project_path:", true, "project_path:<group>/<project>:… (GitLab CI's sub)"),
    ("https://app.terraform.io", "organization:", false, "organization:<org>:… (Terraform Cloud's sub)"),
    ("https://agent.buildkite.com", "organization:", false, "organization:<org>:… (Buildkite's sub)"),
    ("https://accounts.google.com", "", false, "the service account's numeric id, exactly (Google's sub)"),
];

/// GitHub Actions' issuer.
const GITHUB_ACTIONS: &str = "https://token.actions.githubusercontent.com";

/// Whether `subject` names one tenant of a shared issuer literally.
pub fn pinned(subject: &str, prefix: &str, owner_name: bool) -> bool {
    if prefix.is_empty() {
        return !subject.contains('*');
    }
    let Some((tenant, _)) = subject.strip_prefix(prefix).and_then(|r| r.split_once(':')) else { return false };
    let shaped = if owner_name { tenant.split_once('/').is_some_and(|(o, n)| !o.is_empty() && !n.is_empty()) } else { !tenant.is_empty() };
    shaped && !tenant.contains('*')
}

/// Azure Pipelines' issuer: one per organization (`https://vstoken.dev.azure.com/<organization id>`),
/// signing for every project, pipeline and service connection in it.
const AZURE_DEVOPS: &str = "https://vstoken.dev.azure.com/";
/// Microsoft Entra's v2.0 issuer: one per tenant (`https://login.microsoftonline.com/<tenant>/v2.0`),
/// signing for every app and identity in it, Azure DevOps' newer service connections among them.
const ENTRA: (&str, &str) = ("https://login.microsoftonline.com/", "/v2.0");
/// Entra's v1.0 issuer (`https://sts.windows.net/<tenant>/`): an Azure VM's managed identity's
/// tokens from IMDS, for every app and identity in the tenant too.
const ENTRA_V1: &str = "https://sts.windows.net/";
/// CircleCI's issuer: one per organization (`https://oidc.circleci.com/org/<organization id>`),
/// signing for every project in it. Its `sub` is `org/<org id>/project/<project id>/user/<user
/// id>[/vcs-origin/…/vcs-ref/…]`, or `org:<org id>:project:<project id>:user:…` in its v3 tokens,
/// so an identity names one project there.
const CIRCLECI: &str = "https://oidc.circleci.com/org/";
/// Bitbucket Pipelines' issuer: one per workspace
/// (`https://api.bitbucket.org/2.0/workspaces/<workspace>/pipelines-config/identity/oidc`), signing
/// for every repository in it. Its `sub` is `{<repository uuid>}[:{<environment uuid>}]:{<step
/// uuid>}`, so an identity names one repository's UUID first (`{…}:*`, AWS's per-repository rule).
const BITBUCKET: (&str, &str) = ("https://api.bitbucket.org/2.0/workspaces/", "/pipelines-config/identity/oidc");

/// Why an identity for `issuer` with `subject` would let other tenants in, if it would: a shared
/// issuer's subject must name one tenant literally. Not optional: every identity is checked.
///
/// Azure's issuers are per organization or tenant, but everyone in it shares them: any project's
/// pipeline, any app. So the subject names one pipeline or service connection (`p://` or `sc://`
/// with an organization, a project and a name), or one Entra subject exactly.
pub fn open_to_others(issuer: &str, subject: &str) -> Option<&'static str> {
    let issuer = canonical(issuer);
    if let Some(org) = issuer.strip_prefix(AZURE_DEVOPS) {
        let named = |prefix: &str| subject.strip_prefix(prefix).is_some_and(|r| r.splitn(3, '/').filter(|p| !p.is_empty()).count() == 3);
        let one = !org.is_empty() && !subject.contains('*') && (named("p://") || named("sc://"));
        return (!one).then_some("p://<organization>/<project>/<pipeline> or sc://<organization>/<project>/<service connection>, exactly (Azure Pipelines' sub)");
    }
    if issuer.strip_prefix(CIRCLECI).is_some_and(|org| !org.is_empty() && !org.contains('/')) {
        // `org`, the org id, `project`, the project id: one project, literally, either spelling.
        let named = |sep: char| {
            let mut parts = subject.splitn(5, sep);
            let mut take = || parts.next().filter(|p| !p.is_empty() && !p.contains('*'));
            take() == Some("org") && take().is_some() && take() == Some("project") && take().is_some()
        };
        return (!(named('/') || named(':'))).then_some("org/<organization id>/project/<project id>/… or org:<organization id>:project:<project id>:… (CircleCI's sub)");
    }
    if issuer.strip_prefix(BITBUCKET.0).and_then(|r| r.strip_suffix(BITBUCKET.1)).is_some_and(|ws| !ws.is_empty() && !ws.contains('/')) {
        let repo = subject.strip_prefix('{').and_then(|r| r.split_once('}')).filter(|(uuid, rest)| !uuid.is_empty() && !uuid.contains('*') && (rest.is_empty() || rest.starts_with(':')));
        return repo.is_none().then_some("{<repository uuid>}:… (Bitbucket Pipelines' sub)");
    }
    let v1 = issuer.strip_prefix(ENTRA_V1).map(|t| t.trim_end_matches('/')).is_some_and(|t| !t.is_empty() && !t.contains('/'));
    if (v1 || issuer.strip_prefix(ENTRA.0).and_then(|r| r.strip_suffix(ENTRA.1)).is_some_and(|t| !t.is_empty() && !t.contains('/'))) && subject.contains('*') {
        return Some("the token's sub exactly (Microsoft Entra's: an Azure DevOps service connection's /eid1/…/sc/<organization id>/<connection id>)");
    }
    SHARED.iter().find(|(i, ..)| *i == issuer).filter(|(_, prefix, owner_name, _)| !pinned(subject, prefix, *owner_name)).map(|(.., shape)| *shape)
}

/// The issuer a spelling stands for. As a token's `iss` is compared (trailing slashes trimmed,
/// `verify`), so a spelling of a shared issuer that verifies its tokens is that issuer here too:
/// `…githubusercontent.com/`, `…/v2.0/`, and Google's scheme-less `accounts.google.com`, which its
/// ID tokens also carry. GitHub's customized issuer for an enterprise
/// (`…githubusercontent.com/<enterprise slug>`) signs for every repository in it, so it's GitHub
/// Actions' too.
fn canonical(issuer: &str) -> &str {
    let issuer = issuer.trim().trim_end_matches('/');
    let issuer = if issuer == "accounts.google.com" { "https://accounts.google.com" } else { issuer };
    match issuer.strip_prefix(GITHUB_ACTIONS).and_then(|r| r.strip_prefix('/')) {
        Some(slug) if !slug.is_empty() && !slug.contains('/') => GITHUB_ACTIONS,
        _ => issuer,
    }
}

/// The claims that pin a GitHub Actions identity to a repository by number.
pub const GITHUB_ID_CLAIMS: [&str; 2] = ["repository_owner_id", "repository_id"];

/// Whether a GitHub Actions identity trusts repositories by name only: neither its subject (a
/// customized one, `…:repository_owner_id:<n>:…`) nor its claims pin one of
/// [`GITHUB_ID_CLAIMS`] to a number. Names are reused (an owner renamed or deleted, then
/// registered again by someone else, whose workflows would log in); the numbers never are. A
/// warning for whoever reviews the identity, never a refusal: the subject already names one repo.
pub fn github_names_only(issuer: &str, subject: &str, claims: &BTreeMap<String, String>) -> bool {
    if canonical(issuer) != GITHUB_ACTIONS {
        return false;
    }
    let number = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = subject.split(':').collect();
    let pinned = |key: &str| parts.windows(2).any(|w| w[0] == key && number(w[1])) || claims.iter().any(|(k, v)| k.strip_prefix('/').unwrap_or(k) == key && number(v));
    !GITHUB_ID_CLAIMS.iter().any(|k| pinned(k))
}

/// GitLab.com's issuer.
const GITLAB: &str = "https://gitlab.com";

/// The claims that pin a GitHub Actions or GitLab CI identity to a branch, tag, environment or
/// workflow: (issuer, claims).
const REF_CLAIMS: [(&str, &[&str]); 2] = [(GITHUB_ACTIONS, &["ref", "job_workflow_ref", "workflow_ref", "environment"]), (GITLAB, &["ref", "ref_protected", "environment"])];

/// Whether a GitHub Actions or GitLab CI identity whose subject names one repository or project
/// takes any of its refs: the subject's part after the repository has a wildcard (`repo:o/r:*`,
/// `…:ref:refs/heads/*`), and no claim rule pins one of [`REF_CLAIMS`] without one. Every branch
/// anyone who may push there makes, every tag, and every environment's job then logs in. A
/// warning for whoever reviews the identity, never a refusal (identities made before they were
/// warned about stay as they were): the subject names one repository. The claims to pin answered.
pub fn any_ref(issuer: &str, subject: &str, claims: &BTreeMap<String, String>) -> Option<&'static [&'static str]> {
    let issuer = canonical(issuer);
    let (_, names) = REF_CLAIMS.iter().find(|(i, _)| *i == issuer)?;
    let (_, prefix, owner_name, _) = SHARED.iter().find(|(i, ..)| *i == issuer)?;
    if !pinned(subject, prefix, *owner_name) {
        return None;
    }
    let (_, rest) = subject.strip_prefix(prefix)?.split_once(':')?;
    let pins = claims.iter().any(|(k, v)| names.contains(&k.strip_prefix('/').unwrap_or(k)) && !v.is_empty() && !v.contains('*'));
    (rest.contains('*') && !pins).then_some(*names)
}

/// The longest token taken.
pub const MAX_JWT_BYTES: usize = 16 * 1024;
pub const MAX_JWKS_BYTES: usize = 256 * 1024;
/// The largest pinned JWKS (stored with the identity).
pub const MAX_PINNED_BYTES: usize = 64 * 1024;
const MAX_DISCOVERY_BYTES: usize = 64 * 1024;
const MAX_KEYS: usize = 100;
const TTL: Duration = Duration::from_secs(3600);
const STALE_OK: Duration = Duration::from_secs(86_400);
const REFETCH_MIN: Duration = Duration::from_secs(30);
const LEEWAY_S: i64 = 60;
const LIFETIME_MAX_S: i64 = 86_400;
const MAX_CACHED: usize = 1000;

/// A public key from a JWKS, with the one algorithm its `alg` names, if it names one.
#[derive(Clone, Debug)]
enum Key {
    Rsa { kid: Option<String>, alg: Option<Alg>, n: Vec<u8>, e: Vec<u8> },
    /// An uncompressed SEC1 point on P-256 (`p384`: false) or P-384.
    Ec { kid: Option<String>, alg: Option<Alg>, p384: bool, point: Vec<u8> },
}

impl Key {
    fn kid(&self) -> Option<&str> {
        match self {
            Key::Rsa { kid, .. } | Key::Ec { kid, .. } => kid.as_deref(),
        }
    }

    /// Whether the key may sign with `alg`: its type fits, and its own `alg`, if any, is it.
    fn fits(&self, alg: Alg) -> bool {
        match self {
            Key::Rsa { alg: own, .. } => alg.is_rsa() && own.is_none_or(|a| a == alg),
            Key::Ec { alg: own, p384, .. } => alg == if *p384 { Alg::Es384 } else { Alg::Es256 } && own.is_none_or(|a| a == alg),
        }
    }

    fn verify(&self, alg: Alg, msg: &[u8], sig: &[u8]) -> bool {
        use roll_crypto::ring::signature;
        if !self.fits(alg) {
            return false;
        }
        match self {
            Key::Rsa { n, e, .. } => {
                let params: &signature::RsaParameters = match alg {
                    Alg::Rs256 => &signature::RSA_PKCS1_2048_8192_SHA256,
                    Alg::Rs384 => &signature::RSA_PKCS1_2048_8192_SHA384,
                    Alg::Rs512 => &signature::RSA_PKCS1_2048_8192_SHA512,
                    Alg::Ps256 => &signature::RSA_PSS_2048_8192_SHA256,
                    Alg::Ps384 => &signature::RSA_PSS_2048_8192_SHA384,
                    Alg::Ps512 => &signature::RSA_PSS_2048_8192_SHA512,
                    _ => return false,
                };
                signature::RsaPublicKeyComponents { n: n.as_slice(), e: e.as_slice() }.verify(params, msg, sig).is_ok()
            }
            Key::Ec { point, p384, .. } => {
                let params = if *p384 { &signature::ECDSA_P384_SHA384_FIXED } else { &signature::ECDSA_P256_SHA256_FIXED };
                signature::UnparsedPublicKey::new(params, point).verify(msg, sig).is_ok()
            }
        }
    }
}

/// A JWS signature algorithm roll verifies. Never `none`; the HMAC ones only with a shared key a
/// caller holds ([`Keyring::Hmac`]), never with a public key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alg {
    Rs256,
    Rs384,
    Rs512,
    Ps256,
    Ps384,
    Ps512,
    Es256,
    Es384,
    Hs256,
    Hs384,
    Hs512,
}

impl Alg {
    pub const ALL: [Alg; 11] = [Alg::Rs256, Alg::Rs384, Alg::Rs512, Alg::Ps256, Alg::Ps384, Alg::Ps512, Alg::Es256, Alg::Es384, Alg::Hs256, Alg::Hs384, Alg::Hs512];

    /// The algorithm a JWS header's `alg` names (exactly, as RFC 7518 spells it).
    pub fn parse(name: &str) -> Option<Alg> {
        Alg::ALL.into_iter().find(|a| a.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Alg::Rs256 => "RS256",
            Alg::Rs384 => "RS384",
            Alg::Rs512 => "RS512",
            Alg::Ps256 => "PS256",
            Alg::Ps384 => "PS384",
            Alg::Ps512 => "PS512",
            Alg::Es256 => "ES256",
            Alg::Es384 => "ES384",
            Alg::Hs256 => "HS256",
            Alg::Hs384 => "HS384",
            Alg::Hs512 => "HS512",
        }
    }

    fn is_rsa(self) -> bool {
        matches!(self, Alg::Rs256 | Alg::Rs384 | Alg::Rs512 | Alg::Ps256 | Alg::Ps384 | Alg::Ps512)
    }

    /// An HMAC algorithm: verified with a shared secret, never a public key.
    pub fn is_hmac(self) -> bool {
        matches!(self, Alg::Hs256 | Alg::Hs384 | Alg::Hs512)
    }

    /// The fewest bytes an HMAC key of this algorithm has (its hash's size, RFC 7518 3.2).
    pub fn min_hmac_key(self) -> usize {
        match self {
            Alg::Hs384 => 48,
            Alg::Hs512 => 64,
            _ => 32,
        }
    }
}

fn b64(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

/// The usable signing keys of a JWKS document.
fn parse_jwks(doc: &[u8]) -> std::result::Result<Vec<Key>, String> {
    let v: Json = serde_json::from_slice(doc).map_err(|e| format!("the JWKS isn't JSON: {e}"))?;
    let keys = v.get("keys").and_then(Json::as_array).ok_or("the JWKS has no keys")?;
    let mut out = Vec::new();
    for k in keys.iter().take(MAX_KEYS) {
        let s = |n: &str| k.get(n).and_then(Json::as_str);
        if s("use").is_some_and(|u| u != "sig") {
            continue;
        }
        let kid = s("kid").map(str::to_string);
        // A key naming an algorithm roll doesn't verify is skipped, never used for another one.
        let alg = match s("alg") {
            None => None,
            Some(a) => match Alg::parse(a).filter(|a| !a.is_hmac()) {
                Some(a) => Some(a),
                None => continue,
            },
        };
        match s("kty") {
            Some("RSA") if alg.is_none_or(Alg::is_rsa) => {
                let (Some(n), Some(e)) = (s("n").and_then(b64), s("e").and_then(b64)) else { continue };
                out.push(Key::Rsa { kid, alg, n, e });
            }
            Some("EC") => {
                let (p384, size) = match s("crv") {
                    Some("P-256") => (false, 32),
                    Some("P-384") => (true, 48),
                    _ => continue,
                };
                let (Some(x), Some(y)) = (s("x").and_then(b64), s("y").and_then(b64)) else { continue };
                if x.len() != size || y.len() != size || alg.is_some_and(|a| a != if p384 { Alg::Es384 } else { Alg::Es256 }) {
                    continue;
                }
                let mut point = vec![4u8];
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                out.push(Key::Ec { kid, alg, p384, point });
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The usable public signing keys of a JWKS document, parsed once: what a caller that fetches
/// and caches an issuer's keys itself hands [`check`] ([`Keyring::Jwks`]).
#[derive(Clone, Debug)]
pub struct KeySet(Vec<Key>);

impl KeySet {
    /// At most [`MAX_JWKS_BYTES`] of JSON; keys of other types, curves or algorithms are skipped.
    pub fn parse(doc: &[u8]) -> std::result::Result<KeySet, String> {
        if doc.len() > MAX_JWKS_BYTES {
            return Err(format!("the JWKS is over {} KiB", MAX_JWKS_BYTES / 1024));
        }
        parse_jwks(doc).map(KeySet)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether a key has id `kid`.
    pub fn has_kid(&self, kid: &str) -> bool {
        self.0.iter().any(|k| k.kid() == Some(kid))
    }

    /// Whether a key may sign with `alg`.
    pub fn signs(&self, alg: Alg) -> bool {
        self.0.iter().any(|k| k.fits(alg))
    }
}

/// What a token's signature is checked with.
pub enum Keyring<'a> {
    /// Public keys: a key whose id is the token's `kid` (any key when either has none).
    Jwks(&'a KeySet),
    /// A shared HMAC secret (the HS algorithms only).
    Hmac(&'a [u8]),
}

/// What [`check`] holds a token to besides its signature. The workload rules
/// ([`Keys::verify`]) are one policy; a search cluster's JWT realm is another.
pub struct Policy<'a> {
    /// The issuer `iss` must be: exactly with `exact_issuer`, else a trailing `/` aside.
    pub issuer: &'a str,
    /// Match `iss` byte for byte (Elasticsearch's `allowed_issuer`); without it trailing slashes
    /// are ignored on both sides (workload identities, whose Entra v1 tokens carry one).
    pub exact_issuer: bool,
    /// The token's `aud` (a string or a list) must hold one of these, exactly.
    pub audiences: &'a [&'a str],
    /// The algorithms taken; anything else is refused before any key is tried.
    pub algs: &'a [Alg],
    /// Clock skew allowed on `exp`, `nbf` and `iat`, in seconds.
    pub leeway_s: i64,
    /// The longest a token may still have to live (`exp` from now), if bounded.
    pub max_lifetime_s: Option<i64>,
    /// `iat` must be there, a number, and not in the future.
    pub require_iat: bool,
    /// The claim the audiences are read from: `aud`, or an access token's fallback (`scope`).
    pub audience_claim: &'a str,
}

/// Checks `jwt` against `keys` and `policy` at `now_s` (Unix seconds): its algorithm first, then
/// the issuer, the signature, `exp` (always required), `nbf`, `iat` and the audience. Reads
/// nothing but its arguments: callers fetch and cache keys as they must.
pub fn check(jwt: &Jwt<'_>, keys: Keyring<'_>, policy: &Policy<'_>, now_s: i64) -> Result<()> {
    if !policy.algs.contains(&jwt.alg) {
        let taken: Vec<&str> = policy.algs.iter().map(|a| a.name()).collect();
        return Err(invalid(format!("the identity token is signed with {}: {} are taken", jwt.alg.name(), taken.join(" and "))));
    }
    let same_issuer = match jwt.str("iss") {
        Some(iss) if policy.exact_issuer => iss == policy.issuer,
        Some(iss) => iss.trim_end_matches('/') == policy.issuer.trim_end_matches('/'),
        None => false,
    };
    if !same_issuer {
        return Err(invalid("the identity token is from another issuer"));
    }
    let signed = jwt.signed.as_bytes();
    let verified = match keys {
        // An HMAC token never verifies against a public key, nor an RSA or EC one against a
        // shared secret: the algorithm picks the keyring, never the other way round.
        Keyring::Hmac(secret) => jwt.alg.is_hmac() && hmac_ok(jwt.alg, secret, signed, &jwt.signature),
        Keyring::Jwks(set) => {
            !jwt.alg.is_hmac()
                && set
                    .0
                    .iter()
                    .filter(|k| match (&jwt.kid, k.kid()) {
                        (Some(want), Some(have)) => want == have,
                        _ => true,
                    })
                    .any(|k| k.verify(jwt.alg, signed, &jwt.signature))
        }
    };
    if !verified {
        return Err(invalid("the identity token's signature doesn't verify"));
    }
    check_claims(jwt, policy, now_s)
}

fn hmac_ok(alg: Alg, secret: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    use roll_crypto::ring::hmac;
    let algorithm = match alg {
        Alg::Hs256 => hmac::HMAC_SHA256,
        Alg::Hs384 => hmac::HMAC_SHA384,
        Alg::Hs512 => hmac::HMAC_SHA512,
        _ => return false,
    };
    // A short secret is guessable offline from one token: never verify with one.
    secret.len() >= alg.min_hmac_key() && hmac::verify(&hmac::Key::new(algorithm, secret), msg, sig).is_ok()
}

fn check_claims(jwt: &Jwt<'_>, policy: &Policy<'_>, now_s: i64) -> Result<()> {
    let leeway = policy.leeway_s;
    let exp = jwt.time("exp")?.ok_or_else(|| invalid("the identity token has no exp"))?;
    if now_s >= exp.saturating_add(leeway) {
        return Err(invalid("the identity token has expired"));
    }
    if policy.max_lifetime_s.is_some_and(|max| exp.saturating_sub(now_s) > max) {
        return Err(invalid("the identity token lives longer than a day"));
    }
    if jwt.time("nbf")?.is_some_and(|nbf| now_s.saturating_add(leeway) < nbf) {
        return Err(invalid("the identity token isn't valid yet"));
    }
    if policy.require_iat {
        let iat = jwt.time("iat")?.ok_or_else(|| invalid("the identity token has no iat"))?;
        if now_s.saturating_add(leeway) < iat {
            return Err(invalid("the identity token was issued in the future"));
        }
    }
    let have = jwt.list(policy.audience_claim);
    if !policy.audiences.iter().any(|a| have.contains(a)) {
        return Err(invalid(format!("the identity token isn't for audience {}", policy.audiences.join(" or "))));
    }
    Ok(())
}

fn invalid(m: impl Into<String>) -> Error {
    Error::Invalid(m.into())
}

/// A JWT, decoded but not verified.
pub struct Jwt<'a> {
    alg: Alg,
    kid: Option<String>,
    /// The header's `typ` (`oauth-id-jag+jwt` for an identity assertion grant), as given.
    pub typ: Option<String>,
    pub claims: Map<String, Json>,
    signed: &'a str,
    signature: Vec<u8>,
}

impl<'a> Jwt<'a> {
    pub fn parse(token: &'a str) -> Result<Self> {
        let token = token.trim();
        if token.len() > MAX_JWT_BYTES {
            return Err(invalid("the identity token is too long"));
        }
        let mut parts = token.split('.');
        let (Some(h), Some(p), Some(s), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(invalid("the identity token isn't a signed JWT"));
        };
        let header: Json = b64(h).and_then(|b| serde_json::from_slice(&b).ok()).ok_or_else(|| invalid("the identity token's header isn't valid"))?;
        let alg = match header.get("alg").and_then(Json::as_str) {
            Some(a) => Alg::parse(a).ok_or_else(|| invalid(format!("the identity token is signed with {a}, which roll doesn't verify")))?,
            None => return Err(invalid("the identity token's header has no alg")),
        };
        if header.get("crit").is_some() {
            return Err(invalid("the identity token has critical header parameters"));
        }
        let kid = header.get("kid").and_then(Json::as_str).map(str::to_string);
        let typ = header.get("typ").and_then(Json::as_str).map(str::to_string);
        let claims = match b64(p).and_then(|b| serde_json::from_slice::<Json>(&b).ok()) {
            Some(Json::Object(m)) => m,
            _ => return Err(invalid("the identity token's claims aren't valid")),
        };
        let signature = b64(s).ok_or_else(|| invalid("the identity token's signature isn't valid"))?;
        let signed = &token[..h.len() + 1 + p.len()];
        Ok(Self { alg, kid, typ, claims, signed, signature })
    }

    pub fn str(&self, name: &str) -> Option<&str> {
        self.claims.get(name).and_then(Json::as_str)
    }

    /// The header's `alg`.
    pub fn alg(&self) -> Alg {
        self.alg
    }

    /// The header's `kid`, if any.
    pub fn kid(&self) -> Option<&str> {
        self.kid.as_deref()
    }

    /// The first of an identity's `claims` (name or pointer → pattern) the token doesn't match,
    /// if any. See [`claim`] for what a key names and what a value matches.
    pub fn unmatched<'c>(&self, claims: &'c BTreeMap<String, String>) -> Option<&'c str> {
        claims.iter().find(|(key, want)| !self.matches(key, want)).map(|(key, _)| key.as_str())
    }

    /// Whether the claim `key` names (see [`claim`]) matches `pattern`.
    ///
    /// A plain name (`ref`) matches only a string claim by [`wildcard`], exactly as rules did
    /// before pointers: a rule made then never starts matching a list or a number it used to
    /// refuse. A pointer (`/groups`) opts into more: a string by [`wildcard`], a number or a
    /// boolean by its JSON text (`true`, `42`), an array when any of its first
    /// [`MAX_CLAIM_ELEMENTS`] elements does (one level: an array in an array, an object or null
    /// never matches). A missing claim never matches.
    pub fn matches(&self, key: &str, pattern: &str) -> bool {
        if !key.starts_with('/') {
            return self.str(key).is_some_and(|s| wildcard(pattern, s));
        }
        let one = |v: &Json| match v {
            Json::String(s) => wildcard(pattern, s),
            Json::Number(_) | Json::Bool(_) => wildcard(pattern, &v.to_string()),
            _ => false,
        };
        match claim(&self.claims, key) {
            Some(Json::Array(a)) => a.iter().take(MAX_CLAIM_ELEMENTS).any(one),
            Some(v) => one(v),
            None => false,
        }
    }

    fn time(&self, name: &str) -> Result<Option<i64>> {
        match self.claims.get(name) {
            None => Ok(None),
            Some(v) => v.as_f64().map(|f| Some(f as i64)).ok_or_else(|| invalid(format!("the identity token's {name} isn't a number"))),
        }
    }

    /// `aud` as a list (a string is one).
    pub fn audiences(&self) -> Vec<&str> {
        self.list("aud")
    }

    /// A claim's strings as a list (a string is one; other values are none).
    pub fn list(&self, name: &str) -> Vec<&str> {
        match self.claims.get(name) {
            Some(Json::String(s)) => vec![s.as_str()],
            Some(Json::Array(a)) => a.iter().filter_map(Json::as_str).collect(),
            _ => Vec::new(),
        }
    }
}

struct Cached {
    keys: Arc<KeySet>,
    fetched: Instant,
}

/// Issuers' cached keys.
#[derive(Default)]
pub struct Keys {
    cache: Mutex<HashMap<String, Cached>>,
    /// One fetch per issuer at a time: logins that need it wait for its answer.
    fetching: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// When an issuer's last fetch failed: none is tried again for [`REFETCH_MIN`], so a login
    /// flood while it's down costs no fetches.
    failed: Mutex<HashMap<String, Instant>>,
}

impl Keys {
    fn download(&self, get: &dyn Fetch, issuer: &str) -> Result<KeySet> {
        let url = format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'));
        let doc: Json = serde_json::from_slice(&get.get(&url, MAX_DISCOVERY_BYTES).map_err(Error::Fetch)?).map_err(|_| Error::Unavailable(format!("{url} isn't JSON")))?;
        let jwks = doc.get("jwks_uri").and_then(Json::as_str).ok_or_else(|| Error::Unavailable(format!("{url} has no jwks_uri")))?;
        parse_jwks(&get.get(jwks, MAX_JWKS_BYTES).map_err(Error::Fetch)?).map(KeySet).map_err(Error::Unavailable)
    }

    /// An issuer's keys: cached, or fetched when they're old (or `refresh` and not fetched in the
    /// last 30 s).
    fn keys(&self, get: &dyn Fetch, issuer: &str, refresh: bool) -> Result<Arc<KeySet>> {
        let fresh = |c: &Cached| {
            let age = c.fetched.elapsed();
            age < TTL && !(refresh && age >= REFETCH_MIN)
        };
        if let Some(c) = self.cache.lock().unwrap().get(issuer).filter(|c| fresh(c)) {
            return Ok(c.keys.clone());
        }
        let stale = || self.cache.lock().unwrap().get(issuer).filter(|c| c.fetched.elapsed() < STALE_OK).map(|c| c.keys.clone());
        let lock = self.fetching.lock().unwrap().entry(issuer.to_string()).or_default().clone();
        let _one = lock.lock().unwrap();
        // Someone else may just have fetched, or failed to.
        if let Some(c) = self.cache.lock().unwrap().get(issuer).filter(|c| c.fetched.elapsed() < REFETCH_MIN) {
            return Ok(c.keys.clone());
        }
        if self.failed.lock().unwrap().get(issuer).is_some_and(|at| at.elapsed() < REFETCH_MIN) {
            return stale().ok_or_else(|| Error::Unavailable(format!("{issuer}'s keys are unavailable just now: try again shortly")));
        }
        match self.download(get, issuer) {
            Ok(keys) => {
                let keys = Arc::new(keys);
                let mut cache = self.cache.lock().unwrap();
                // Full: the issuer fetched longest ago goes, not everyone's keys (a tenant with many
                // issuers would otherwise make every login fetch again).
                if cache.len() >= MAX_CACHED && !cache.contains_key(issuer)
                    && let Some(oldest) = cache.iter().min_by_key(|(_, c)| c.fetched).map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest);
                }
                cache.insert(issuer.to_string(), Cached { keys: keys.clone(), fetched: Instant::now() });
                self.failed.lock().unwrap().remove(issuer);
                Ok(keys)
            }
            Err(e) => {
                let mut failed = self.failed.lock().unwrap();
                if failed.len() >= MAX_CACHED && !failed.contains_key(issuer)
                    && let Some(oldest) = failed.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone())
                {
                    failed.remove(&oldest);
                }
                failed.insert(issuer.to_string(), Instant::now());
                drop(failed);
                match stale() {
                    Some(k) => {
                        tracing::warn!(issuer, "refreshing an OIDC issuer's keys failed; using the cached ones: {e}");
                        Ok(k)
                    }
                    None => Err(e),
                }
            }
        }
    }

    /// Verify `jwt`'s signature, issuer, audience and times at `now_s` (Unix seconds), with the
    /// issuer's published keys, or with `pinned` (a JWKS) when the identity carries its own: the
    /// workload policy (RS256 or ES256, one audience, 60 s of leeway, a day's lifetime at most).
    pub fn verify(&self, get: Option<&dyn Fetch>, pinned: Option<&str>, jwt: &Jwt<'_>, issuer: &str, audience: &str, now_s: i64) -> Result<()> {
        self.verify_any(get, pinned, jwt, issuer, &[audience], now_s)
    }

    /// [`Keys::verify`], for a token whose `aud` holds any one of `audiences` (spellings of one
    /// audience: an authorization server's issuer with or without its `/`, or its token endpoint).
    pub fn verify_any(&self, get: Option<&dyn Fetch>, pinned: Option<&str>, jwt: &Jwt<'_>, issuer: &str, audiences: &[&str], now_s: i64) -> Result<()> {
        let policy = Policy { issuer, exact_issuer: false, audiences, algs: &[Alg::Rs256, Alg::Es256], leeway_s: LEEWAY_S, max_lifetime_s: Some(LIFETIME_MAX_S), require_iat: false, audience_claim: "aud" };
        // Identities keep their issuer without a trailing `/`; Entra's v1 tokens (an Azure VM's
        // managed identity, `https://sts.windows.net/<tenant>/`) carry one. Checked before any
        // fetch, so a token from elsewhere never makes roll reach an issuer.
        if !policy.algs.contains(&jwt.alg) || jwt.str("iss").map(|i| i.trim_end_matches('/')) != Some(issuer.trim_end_matches('/')) {
            return check(jwt, Keyring::Jwks(&KeySet(Vec::new())), &policy, now_s);
        }
        match (pinned, get) {
            (Some(doc), _) => {
                let set = parse_jwks(doc.as_bytes()).map(KeySet).map_err(|_| invalid("the identity's keys don't parse"))?;
                check(jwt, Keyring::Jwks(&set), &policy, now_s)
            }
            (None, Some(get)) => {
                let keys = self.keys(get, issuer, false)?;
                let keys: Arc<KeySet> = keys;
                let first = check(jwt, Keyring::Jwks(&keys), &policy, now_s);
                let known_kid = jwt.kid.as_ref().is_none_or(|want| keys.has_kid(want));
                match first {
                    Err(Error::Invalid(m)) if !known_kid && m.contains("signature") => {
                        let fresh: Arc<KeySet> = self.keys(get, issuer, true)?;
                        check(jwt, Keyring::Jwks(&fresh), &policy, now_s)
                    }
                    other => other,
                }
            }
            (None, None) => Err(Error::Off),
        }
    }
}

/// A JWKS an identity pins, checked when it's given: how many signing keys roll can use in it.
pub fn pinned_keys(doc: &str) -> std::result::Result<usize, String> {
    if doc.len() > MAX_PINNED_BYTES {
        return Err(format!("jwks is at most {} KiB", MAX_PINNED_BYTES / 1024));
    }
    let n = parse_jwks(doc.as_bytes())?.iter().filter(|k| k.fits(Alg::Rs256) || k.fits(Alg::Es256)).count();
    if n == 0 {
        return Err("jwks has no RS256 or ES256 (P-256) signing key".into());
    }
    Ok(n)
}

/// The most claim rules one identity has.
pub const MAX_CLAIMS: usize = 10;
/// The most segments a claim's JSON pointer has.
pub const MAX_POINTER_DEPTH: usize = 8;
/// The most elements of an array claim a rule looks at; later ones never match.
pub const MAX_CLAIM_ELEMENTS: usize = 256;
/// Checked by [`Keys::verify`] or the identity's own fields; never a claim rule.
const RESERVED: [&str; 6] = ["iss", "aud", "sub", "exp", "nbf", "iat"];

/// The value a claim rule's key names in a token's claims. A key starting with `/` is a JSON
/// pointer (RFC 6901: `~1` is `/`, `~0` is `~`) into nested objects, with a decimal index for an
/// array element (`/realm_access/roles`, `/groups/0`); any other key is a top-level claim's name,
/// as it always was. Walks at most [`MAX_POINTER_DEPTH`] segments; a malformed pointer names
/// nothing.
pub fn claim<'j>(claims: &'j Map<String, Json>, key: &str) -> Option<&'j Json> {
    let Some(pointer) = key.strip_prefix('/') else { return claims.get(key) };
    let mut segments = pointer.split('/');
    let mut at = claims.get(&unescape(segments.next()?)?)?;
    for (n, segment) in segments.enumerate() {
        if n + 1 >= MAX_POINTER_DEPTH {
            return None;
        }
        let segment = unescape(segment)?;
        at = match at {
            Json::Object(m) => m.get(&segment)?,
            Json::Array(a) => a.get(index(&segment)?)?,
            _ => return None,
        };
    }
    Some(at)
}

/// A pointer segment with its escapes undone; None for a `~` not followed by `0` or `1`.
fn unescape(segment: &str) -> Option<String> {
    let mut out = String::with_capacity(segment.len());
    let mut chars = segment.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '~' => match chars.next()? {
                '0' => '~',
                '1' => '/',
                _ => return None,
            },
            c => c,
        });
    }
    Some(out)
}

/// RFC 6901's array index: `0`, or digits without a leading zero.
fn index(segment: &str) -> Option<usize> {
    let digits = !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit());
    (digits && (segment == "0" || !segment.starts_with('0'))).then(|| segment.parse().ok()).flatten()
}

/// An identity's subject and claim rules, checked when it's made: the shared-issuer rule first
/// ([`open_to_others`], never optional: a claim rule narrows a subject, it never stands in for
/// one), then the rules themselves. Roll secrets' identities and roll-access's trusted machine
/// clients both call this, so their rules are one. The error is the caller's message to show.
pub fn check_identity(issuer: &str, subject: &str, claims: &BTreeMap<String, String>) -> std::result::Result<(), String> {
    if let Some(shape) = open_to_others(issuer, subject) {
        return Err(format!("{issuer} signs for everyone: the subject must name one of its tenants, {shape}"));
    }
    let usage = || format!("claims are at most {MAX_CLAIMS} other claims (not iss, aud, sub or the times), each a name or a JSON pointer (/realm_access/roles, at most {MAX_POINTER_DEPTH} segments) to a value or a pattern");
    if claims.len() > MAX_CLAIMS {
        return Err(usage());
    }
    for (key, want) in claims {
        let first = match key.strip_prefix('/') {
            Some(pointer) => {
                let segments: Vec<&str> = pointer.split('/').collect();
                if segments.len() > MAX_POINTER_DEPTH || segments.iter().any(|s| s.is_empty() || unescape(s).is_none()) {
                    return Err(format!("{key}: {}", usage()));
                }
                unescape(segments[0]).unwrap_or_default()
            }
            None => key.clone(),
        };
        if key.is_empty() || key.len() > 256 || want.is_empty() || want.len() > 256 || RESERVED.contains(&first.as_str()) {
            return Err(usage());
        }
    }
    Ok(())
}

/// Attempts per key in a sliding minute (in memory, per node: a cap on work, not an audit).
#[derive(Default)]
pub struct Window {
    /// By the hash of their keys, whatever the length of those.
    hits: Mutex<HashMap<u64, Hits>>,
    hasher: std::hash::RandomState,
}

struct Hits {
    since: Instant,
    n: u32,
    /// How many there may be.
    max: u32,
}

const MINUTE: Duration = Duration::from_secs(60);
/// Keys counted at once ([`budget::counts::room`]).
const KEYS: usize = 10_000;

impl Window {
    /// Count an attempt for `key`; false past `max` in the current minute.
    pub fn allow(&self, key: &str, max: u32) -> bool {
        let mut hits = self.hits.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = std::hash::BuildHasher::hash_one(&self.hasher, key);
        budget::counts::room(&mut hits, &key, KEYS, |h| (h.since.elapsed() < MINUTE).then(|| u64::from(h.n) * 1_000 / u64::from(h.max.max(1))));
        let e = hits.entry(key).or_insert_with(|| Hits { since: Instant::now(), n: 0, max });
        if e.since.elapsed() >= MINUTE {
            (e.since, e.n) = (Instant::now(), 0);
        }
        e.max = max;
        e.n = e.n.saturating_add(1);
        e.n <= max
    }
}

/// GitHub Actions events that run the base repository's workflow, with its permissions and its
/// `sub`, on something anyone can start: `pull_request_target` (a fork's pull request) and
/// `workflow_run` (a fork's pull request's workflow finishing). A rule takes such a run only when
/// it names `event_name` ([`admits`]).
pub const BASE_CONTEXT_EVENTS: [&str; 2] = ["pull_request_target", "workflow_run"];

/// Why a verified token isn't one a rule takes ([`admits`]). Never holds a token.
#[derive(Debug, PartialEq, Eq)]
pub enum Unadmitted<'c> {
    /// `sub` doesn't match the rule's subject.
    Subject,
    /// This claim of the rule's doesn't match.
    Claim(&'c str),
    /// A GitHub run of this [`BASE_CONTEXT_EVENTS`] event, under a rule that doesn't name
    /// `event_name`.
    Event(&'static str),
}

/// Whether a token whose signature, issuer, audience and times have been checked is one a rule
/// (`issuer`, `subject`, `claims`) takes: its `sub` by [`wildcard`], then each claim rule, then
/// the base-context rule: a GitHub Actions run of a [`BASE_CONTEXT_EVENTS`] event counts only
/// under a rule that names `event_name` (`"*"`, or the event). Such a run is the base repo's
/// workflow, with the base branch's `sub`, started by anyone's pull request, so a rule that names
/// only the repository or a branch never takes one.
///
/// Every gate that takes workload tokens asks this, so the rule is one: roll secrets' identity
/// logins, roll-access's trusted machine clients, roll apps' and roll previews' OIDC rules.
pub fn admits<'c>(issuer: &str, subject: &str, claims: &'c BTreeMap<String, String>, jwt: &Jwt<'_>) -> std::result::Result<(), Unadmitted<'c>> {
    if !jwt.str("sub").is_some_and(|sub| wildcard(subject, sub)) {
        return Err(Unadmitted::Subject);
    }
    if let Some(k) = jwt.unmatched(claims) {
        return Err(Unadmitted::Claim(k));
    }
    let github = issuer.trim_end_matches('/').starts_with(GITHUB_ACTIONS);
    let named = claims.keys().any(|k| k == "event_name" || k == "/event_name");
    match jwt.str("event_name").and_then(|e| BASE_CONTEXT_EVENTS.iter().find(|b| **b == e)) {
        Some(event) if github && !named => Err(Unadmitted::Event(event)),
        _ => Ok(()),
    }
}

/// Claims that say which run a workload token came from, for a login's audit row: GitHub's run,
/// commit, workflow, actor and event, GitLab's pipeline and user, a Kubernetes pod. Only these
/// names, only strings and numbers, each at most 128 printable characters; never the token.
pub fn run_claims(jwt: &Jwt<'_>) -> Vec<(&'static str, String)> {
    const NAMES: [(&str, &str); 9] = [
        ("event_name", "event_name"),
        ("run_id", "run_id"),
        ("sha", "sha"),
        ("workflow_ref", "workflow_ref"),
        ("actor", "actor"),
        ("pipeline_id", "pipeline_id"),
        ("user_login", "user_login"),
        ("/kubernetes.io/pod/name", "pod"),
        ("/kubernetes.io/pod/uid", "pod_uid"),
    ];
    let mut out = Vec::new();
    for (key, label) in NAMES {
        let text = match claim(&jwt.claims, key) {
            Some(Json::String(s)) => s.clone(),
            Some(Json::Number(n)) => n.to_string(),
            _ => continue,
        };
        let text: String = text.chars().filter(|c| !c.is_control()).take(128).collect();
        if !text.is_empty() {
            out.push((label, text));
        }
    }
    out
}

/// Whether `text` matches `pattern`, where `*` stands for any run of characters (none too). No
/// other wildcards; linear in practice (the classic two-pointer match, no recursion).
pub fn wildcard(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == t[j] {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::{Jwt, KEYS, MAX_CLAIM_ELEMENTS, Window, check_identity, open_to_others, wildcard};
    use serde_json::{Value as Json, json};
    use std::collections::BTreeMap;

    /// A token with `claims` (unsigned: matching never looks at the signature).
    fn jwt(claims: Json) -> Jwt<'static> {
        use base64::Engine;
        let b64 = |v: Json| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
        let token = format!("{}.{}.c2ln", b64(json!({ "alg": "ES256" })), b64(claims));
        Jwt::parse(Box::leak(token.into_boxed_str())).unwrap()
    }

    fn rules(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// `header.claims.signature` with `sign` over the first two parts.
    fn signed(header: Json, claims: Json, sign: impl Fn(&[u8]) -> Vec<u8>) -> String {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let si = format!("{}.{}", b64(header.to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        format!("{si}.{}", b64(&sign(si.as_bytes())))
    }

    /// One policy, the rules every caller relies on: the algorithm picks the keyring (an HMAC
    /// token never verifies against public keys, whatever bytes it was signed with), short HMAC
    /// secrets never verify, a key's own `alg` binds it, and exp, iat and aud are checked.
    #[test]
    fn a_policy_holds_algorithms_keys_and_times() {
        use super::{Alg, KeySet, Keyring, Policy, check};
        use base64::Engine;
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let point = pair.public_key().as_ref();
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string();
        let set = KeySet::parse(jwks.as_bytes()).unwrap();
        let now = 1_800_000_000;
        let claims = json!({ "iss": "https://idp.example", "aud": ["a", "b"], "exp": now + 600, "iat": now - 5, "sub": "s" });
        let es = |c: &Json, kid: &str| signed(json!({ "alg": "ES256", "kid": kid }), c.clone(), |m| pair.sign(&rng, m).unwrap().as_ref().to_vec());
        let hs = |c: &Json, key: &[u8]| signed(json!({ "alg": "HS256" }), c.clone(), |m| roll_crypto::ring::hmac::sign(&roll_crypto::ring::hmac::Key::new(roll_crypto::ring::hmac::HMAC_SHA256, key), m).as_ref().to_vec());
        let policy = Policy { issuer: "https://idp.example/", exact_issuer: false, audiences: &["b"], algs: &[Alg::Es256, Alg::Hs256], leeway_s: 60, max_lifetime_s: None, require_iat: true, audience_claim: "aud" };
        let ok = |t: &str, keys: Keyring| check(&Jwt::parse(t).unwrap(), keys, &policy, now);
        let secret = [7u8; 32];
        assert!(ok(&es(&claims, "k1"), Keyring::Jwks(&set)).is_ok());
        assert!(ok(&hs(&claims, &secret), Keyring::Hmac(&secret)).is_ok());
        // Alg confusion: an HS256 token "signed" with the public key's bytes, against the JWKS.
        assert!(ok(&hs(&claims, jwks.as_bytes()), Keyring::Jwks(&set)).is_err());
        assert!(ok(&es(&claims, "k1"), Keyring::Hmac(&secret)).is_err(), "an ES256 token never checks against a secret");
        assert!(ok(&hs(&claims, &secret[..16]), Keyring::Hmac(&secret[..16])).is_err(), "a 128-bit HMAC secret never verifies");
        assert!(ok(&es(&claims, "k2"), Keyring::Jwks(&set)).is_err(), "another kid");
        let es384 = KeySet::parse(jwks.replace("\"kid\"", "\"alg\":\"ES384\",\"kid\"").as_bytes()).unwrap();
        assert!(es384.is_empty(), "a P-256 key naming ES384 is no key");
        for bad in [json!({ "exp": now - 61 }), json!({ "iat": now + 120 }), json!({ "aud": "c" }), json!({ "iss": "https://other" })] {
            let mut c = claims.clone();
            c.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
            assert!(ok(&es(&c, "k1"), Keyring::Jwks(&set)).is_err(), "{bad}");
        }
        let mut no_iat = claims.clone();
        no_iat.as_object_mut().unwrap().remove("iat");
        assert!(ok(&es(&no_iat, "k1"), Keyring::Jwks(&set)).is_err());
        let exact = Policy { exact_issuer: true, ..policy };
        assert!(check(&Jwt::parse(&es(&claims, "k1")).unwrap(), Keyring::Jwks(&set), &exact, now).is_err(), "an exact issuer takes no trailing slash");
        let rs_only = Policy { algs: &[Alg::Rs256], ..exact };
        assert!(check(&Jwt::parse(&es(&claims, "k1")).unwrap(), Keyring::Jwks(&set), &rs_only, now).is_err(), "an algorithm the policy doesn't take");
        assert!(Jwt::parse(&format!("{}.e30.", b64(br#"{"alg":"none"}"#))).is_err());
    }

    #[test]
    fn a_window_counts_each_key_apart() {
        let w = Window::default();
        assert!(w.allow("identity:a", 2) && w.allow("identity:a", 2) && !w.allow("identity:a", 2));
        assert!(w.allow("identity:b", 2), "another key has its own count");
        // Also when many others come, each of whom is counted too.
        assert!((0..3 * KEYS).all(|i| w.allow(&format!("ip:{i}"), 240)));
        assert!(!w.allow("identity:a", 2) && w.hits.lock().unwrap().len() <= KEYS);
        assert!(w.allow("identity:c", 1) && !w.allow("identity:c", 1));
    }

    #[test]
    fn a_shared_issuer_needs_one_tenant_named() {
        let gh = "https://token.actions.githubusercontent.com";
        assert!(open_to_others(gh, "repo:acme/web:ref:refs/heads/main").is_none() && open_to_others(gh, "repo:acme/web:*").is_none());
        assert!(open_to_others(gh, "repo:*").is_some() && open_to_others(gh, "repo:acme/*:ref:x").is_some() && open_to_others(gh, "*").is_some());
        assert!(open_to_others("https://accounts.google.com", "1234*").is_some() && open_to_others("https://issuer.example.com", "*").is_none());
        // Azure: one issuer per organization or tenant, so one pipeline or service connection.
        let ado = "https://vstoken.dev.azure.com/00000000-0000-0000-0000-00000000a0b1";
        assert!(open_to_others(ado, "p://acme/shop/deploy").is_none() && open_to_others(ado, "sc://acme/shop/roll-prod").is_none());
        assert!(open_to_others(ado, "p://acme/shop/*").is_some() && open_to_others(ado, "p://acme/shop").is_some() && open_to_others(ado, "repo:acme/web:*").is_some());
        let entra = "https://login.microsoftonline.com/00000000-0000-0000-0000-00000000c0d2/v2.0";
        assert!(open_to_others(entra, "/eid1/c/pub/t/dGVzdA/a/dGVzdA/sc/org-1/sc-1").is_none() && open_to_others(entra, "/eid1/*").is_some());
        let vm = "https://sts.windows.net/00000000-0000-0000-0000-00000000c0d2";
        assert!(open_to_others(vm, "00000000-0000-0000-0000-0000000000e1").is_none() && open_to_others(vm, "*").is_some());
        // Every spelling whose tokens verify is the shared issuer: a trailing slash, Google's
        // scheme-less form, padding.
        for open in ["https://token.actions.githubusercontent.com/", " https://token.actions.githubusercontent.com// ", "https://accounts.google.com/", "accounts.google.com", "accounts.google.com/", &format!("{entra}/")] {
            assert!(open_to_others(open, "*").is_some(), "{open}");
        }
        assert!(open_to_others("https://token.actions.githubusercontent.com/", "repo:acme/web:ref:refs/heads/main").is_none());
        // An enterprise's own issuer signs for all its repositories.
        assert!(open_to_others("https://token.actions.githubusercontent.com/acme-corp", "repo:*").is_some());
        assert!(open_to_others("https://token.actions.githubusercontent.com/acme-corp/", "repo:acme/web:ref:refs/heads/main").is_none());
    }

    /// CircleCI: one issuer per organization, shared by its projects; the subject names one.
    #[test]
    fn a_circleci_identity_names_one_project() {
        let org = "00000000-0000-0000-0000-0000000c1c1e";
        let iss = format!("https://oidc.circleci.com/org/{org}");
        assert!(open_to_others(&iss, &format!("org/{org}/project/00000000-0000-0000-0000-00000000f00d/user/*")).is_none());
        assert!(open_to_others(&iss, &format!("org:{org}:project:00000000-0000-0000-0000-00000000f00d:*")).is_none());
        for open in [format!("org/{org}/project/*"), format!("org/{org}/*"), format!("org:{org}:project::user:x"), "*".into()] {
            assert!(open_to_others(&iss, &open).is_some(), "{open}");
        }
    }

    /// Bitbucket Pipelines: one issuer per workspace, shared by its repositories; the subject
    /// starts with one repository's UUID.
    #[test]
    fn a_bitbucket_identity_names_one_repository() {
        let iss = "https://api.bitbucket.org/2.0/workspaces/acme-example/pipelines-config/identity/oidc";
        assert!(open_to_others(iss, "{00000000-0000-0000-0000-0000000b0b0b}:*").is_none());
        for open in ["{*}:*", "*", "{00000000-0000-0000-0000-0000000b0b0b}*", "{}:*"] {
            assert!(open_to_others(iss, open).is_some(), "{open}");
        }
    }

    #[test]
    fn claim_rules_reach_nested_and_list_claims() {
        let t = jwt(json!({
            "sub": "svc", "realm_access": { "roles": ["viewer", "deployer"] }, "groups": ["ops", "team-web"],
            "ref": "refs/heads/main", "a/b": { "c~d": "x" }, "run_attempt": 2, "email_verified": true, "nested": [["deployer"]],
        }));
        // A nested array (Keycloak's), a top-level one (Entra's groups, GitLab's groups_direct),
        // a plain name as before, and, by pointer, numbers and booleans by their JSON text.
        assert_eq!(t.unmatched(&rules(&[("/realm_access/roles", "deployer"), ("/groups", "team-*"), ("ref", "refs/heads/*")])), None);
        assert!(t.matches("/groups", "ops") && t.matches("/run_attempt", "2") && t.matches("/email_verified", "true") && t.matches("/groups/1", "team-web"));
        // A plain name matches only a string, as rules made before pointers did: one on a claim a
        // token sends as a list or a number doesn't start letting it in.
        assert!(!t.matches("groups", "ops") && !t.matches("run_attempt", "2") && !t.matches("email_verified", "true"));
        // No match: a role it doesn't have, a missing claim, an object, an array in an array.
        assert_eq!(t.unmatched(&rules(&[("/groups", "ops"), ("/realm_access/roles", "admin")])), Some("/realm_access/roles"));
        assert!(!t.matches("/realm_access/missing", "*") && !t.matches("/realm_access", "*") && !t.matches("/nested", "deployer"));
        assert!(!t.matches("/groups/01", "team-web") && !t.matches("/ref/0", "*"), "no leading zeros; a string has no elements");
        // Escapes: ~1 is /, ~0 is ~; anything else after ~ names nothing.
        assert!(t.matches("/a~1b/c~0d", "x") && !t.matches("/a/b/c~d", "x") && !t.matches("/a~2b/c~0d", "x"));
    }

    /// One rule for every gate: the subject, then the claims, then a base-context run
    /// (`pull_request_target`, `workflow_run`: the base repo's workflow on a fork's trigger) taken
    /// only by a rule that names `event_name`.
    #[test]
    fn a_base_context_run_is_taken_only_when_asked_for() {
        let gh = "https://token.actions.githubusercontent.com";
        let main = "repo:acme/site:ref:refs/heads/main";
        let run = |event: &str| jwt(json!({ "sub": main, "event_name": event, "run_id": 7, "sha": "1a2b\n3c", "kubernetes.io": { "pod": { "name": "web-0" } } }));
        let repo_only = rules(&[("/repository_id", "1")]);
        let t = jwt(json!({ "sub": main, "event_name": "pull_request_target", "repository_id": "1" }));
        assert_eq!(super::admits(gh, main, &repo_only, &t), Err(super::Unadmitted::Event("pull_request_target")));
        assert_eq!(super::admits(gh, main, &rules(&[]), &run("workflow_run")), Err(super::Unadmitted::Event("workflow_run")));
        // Named, it's the rule's call; another issuer has no such event; a push is a push.
        assert_eq!(super::admits(gh, main, &rules(&[("event_name", "*")]), &t), Ok(()));
        assert_eq!(super::admits(&format!("{gh}/acme/"), main, &rules(&[("/event_name", "pull_request_target")]), &t), Ok(()));
        assert_eq!(super::admits(&format!("{gh}/acme"), main, &rules(&[]), &t), Err(super::Unadmitted::Event("pull_request_target")), "an enterprise's own issuer");
        assert_eq!(super::admits("https://gitlab.com", main, &rules(&[]), &t), Ok(()));
        assert_eq!(super::admits(gh, main, &rules(&[]), &run("push")), Ok(()));
        // The subject and the claims first, as before.
        assert_eq!(super::admits(gh, "repo:acme/web:*", &rules(&[]), &run("push")), Err(super::Unadmitted::Subject));
        assert_eq!(super::admits(gh, main, &rules(&[("ref", "x")]), &run("push")), Err(super::Unadmitted::Claim("ref")));
        // What a login's audit row keeps of the run: listed names only, printable.
        assert_eq!(super::run_claims(&run("push")), vec![("event_name", "push".to_string()), ("run_id", "7".to_string()), ("sha", "1a2b3c".to_string()), ("pod", "web-0".to_string())]);
    }

    #[test]
    fn claim_rules_are_bounded() {
        // Depth: eight segments walk, a ninth doesn't (and isn't accepted when made).
        let deep = |n: usize| (0..n).fold(json!("x"), |v, _| json!({ "k": v }));
        let t = jwt(json!({ "d": deep(7), "many": (0..MAX_CLAIM_ELEMENTS + 1).map(|i| i.to_string()).collect::<Vec<_>>() }));
        assert!(t.matches(&format!("/d{}", "/k".repeat(7)), "x"));
        let t9 = jwt(json!({ "d": deep(8) }));
        assert!(!t9.matches(&format!("/d{}", "/k".repeat(8)), "x"));
        let issuer = "https://sso.example.com/realms/acme";
        assert!(check_identity(issuer, "svc", &rules(&[(&format!("/d{}", "/k".repeat(7)), "x")])).is_ok());
        assert!(check_identity(issuer, "svc", &rules(&[(&format!("/d{}", "/k".repeat(8)), "x")])).is_err());
        // Length: only the first 256 elements are looked at.
        assert!(t.matches("/many", "255") && !t.matches("/many", "256"));
        // Count, empty segments, bad escapes and the claims the token's checks own.
        let eleven: Vec<(String, String)> = (0..11).map(|i| (format!("c{i}"), "x".into())).collect();
        assert!(check_identity(issuer, "svc", &eleven.into_iter().collect()).is_err());
        for key in ["/a//b", "/a~2", "/", "/sub", "aud", "/exp/x"] {
            assert!(check_identity(issuer, "svc", &rules(&[(key, "x")])).is_err(), "{key}");
        }
    }

    #[test]
    fn a_one_repo_identity_that_takes_any_ref_is_named() {
        let rules = |r: &[(&str, &str)]| r.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let gh = "https://token.actions.githubusercontent.com";
        assert!(super::any_ref(gh, "repo:acme/web:*", &rules(&[])).is_some());
        assert!(super::any_ref(gh, "repo:acme/web:ref:refs/heads/*", &rules(&[("repository_id", "42")])).is_some());
        assert!(super::any_ref(&format!("{gh}/"), "repo:acme/web:*", &rules(&[("/environment", "*")])).is_some(), "a wildcard pins nothing");
        assert!(super::any_ref(gh, "repo:acme/web:*", &rules(&[("job_workflow_ref", "acme/web/.github/workflows/deploy.yml@refs/heads/main")])).is_none());
        assert!(super::any_ref(gh, "repo:acme/web:ref:refs/heads/main", &rules(&[])).is_none());
        assert!(super::any_ref(gh, "repo:acme/*", &rules(&[])).is_none(), "wider than one repo: refused, not warned");
        assert!(super::any_ref("https://gitlab.com", "project_path:acme/web:ref_type:branch:ref:*", &rules(&[])).is_some());
        assert!(super::any_ref("https://gitlab.com", "project_path:acme/web:ref_type:branch:ref:*", &rules(&[("ref_protected", "true")])).is_none());
        assert!(super::any_ref("https://app.terraform.io", "organization:acme:*", &rules(&[])).is_none(), "not a repository's");
    }

    #[test]
    fn claim_rules_never_stand_in_for_a_shared_issuers_subject() {
        let gh = "https://token.actions.githubusercontent.com";
        let narrowing = rules(&[("/repository_owner", "acme"), ("repository", "acme/web")]);
        assert!(check_identity(gh, "repo:*", &narrowing).is_err() && check_identity(gh, "*", &narrowing).is_err());
        assert!(check_identity("https://gitlab.com", "project_path:*", &rules(&[("/groups_direct", "acme")])).is_err());
        assert!(check_identity(gh, "repo:acme/web:*", &narrowing).is_ok());
    }

    #[test]
    fn wildcards_match_any_run_and_nothing_else() {
        assert!(wildcard("repo:acme/web:ref:refs/heads/*", "repo:acme/web:ref:refs/heads/main"));
        assert!(wildcard("repo:acme/web:*", "repo:acme/web:environment:production"));
        assert!(!wildcard("repo:acme/web:*", "repo:acme/website:ref:refs/heads/main"));
        assert!(wildcard("a*b*c", "abc") && wildcard("a*b*c", "a-b-b-c") && !wildcard("a*b*c", "a-c-b"));
        assert!(!wildcard("exact", "exactly") && wildcard("*", ""));
    }
}
