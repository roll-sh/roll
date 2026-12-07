//! Which images a check may run on a node shared by tenants (docs/code/ci.md, "Images"). An image
//! on the node's Docker may be roll's own or another tenant's, and a registry host a tenant names
//! is one the daemon would dial. So roll resolves a check's `image` itself before the daemon sees
//! it:
//!
//! - only on a registry the node pulls from (`ROLL_CODE_RUNNER_REGISTRIES`), over HTTPS,
//! - through a client that connects to public addresses only (`roll_net::PublicOnly`, and
//!   `literal_private_host` for literals) and follows no redirect,
//! - asking anonymously for the manifest's digest (a `HEAD`, which Docker Hub doesn't count as a
//!   pull), cached for a few minutes.
//!
//! The check then runs `<name>@sha256:<digest>`. A digest names content, so the node's copy is
//! used when it has that digest (whoever pulled it, it is what the registry gives anyone), and
//! it's pulled by digest when it doesn't. An image a registry gives only with credentials, or one
//! that exists only on the node, never runs.

use crate::isolation::Couldnt;
use code_control::About;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The registries a node pulls check images from unless `ROLL_CODE_RUNNER_REGISTRIES` says
/// otherwise: the public ones CI images come from.
pub const DEFAULT_REGISTRIES: [&str; 10] = ["docker.io", "ghcr.io", "quay.io", "gcr.io", "*.gcr.io", "*.pkg.dev", "public.ecr.aws", "mcr.microsoft.com", "registry.gitlab.com", "registry.k8s.io"];

/// How long a registry's answer stands before it's asked again (a tag can move): after it,
/// checks go by the answer while the registry is asked in the background.
const FRESH: Duration = Duration::from_secs(300);
/// How long an answer stands at most, the registry unreachable or erroring meanwhile: after it, a
/// check waits for the registry's answer.
const STALE: Duration = Duration::from_secs(24 * 3600);
/// Answers kept at most.
const CACHE_MAX: usize = 4096;
/// The most read of a token service's answer, and of a manifest.
const TOKEN_MAX: usize = 64 << 10;
const MANIFEST_MAX: usize = 4 << 20;
const ACCEPT: &str = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

/// An image reference as Docker normalises it: `alpine` is `docker.io/library/alpine:latest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// `docker.io`, `ghcr.io`, `registry.example:5000`.
    pub domain: String,
    pub path: String,
    pub tag: Option<String>,
    /// `sha256:<64 hex>`.
    pub digest: Option<String>,
}

impl Reference {
    /// Docker's grammar, strictly: lowercase path components, a tag of at most 128 characters,
    /// and only `sha256` digests.
    pub fn parse(s: &str) -> Option<Reference> {
        if s.is_empty() || s.len() > 512 {
            return None;
        }
        let (rest, digest) = match s.split_once('@') {
            Some((r, d)) => {
                let hex = d.strip_prefix("sha256:")?;
                if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                    return None;
                }
                (r, Some(d.to_string()))
            }
            None => (s, None),
        };
        // A tag follows the last `:` that has no `/` after it (`host:5000/x` has a port).
        let (name, tag) = match rest.rfind(':') {
            Some(i) if !rest[i + 1..].contains('/') => (&rest[..i], Some(&rest[i + 1..])),
            _ => (rest, None),
        };
        if let Some(t) = tag {
            let ok = (1..=128).contains(&t.len()) && t.bytes().enumerate().all(|(i, b)| b.is_ascii_alphanumeric() || b == b'_' || (i > 0 && (b == b'.' || b == b'-')));
            if !ok {
                return None;
            }
        }
        let (domain, path) = match name.split_once('/') {
            Some((d, p)) if d.contains(['.', ':']) || d == "localhost" || d.bytes().any(|b| b.is_ascii_uppercase()) => (d.to_ascii_lowercase(), p.to_string()),
            _ => ("docker.io".to_string(), name.to_string()),
        };
        let domain = if domain == "index.docker.io" { "docker.io".to_string() } else { domain };
        if !valid_domain(&domain) {
            return None;
        }
        let path = if domain == "docker.io" && !path.contains('/') { format!("library/{path}") } else { path };
        if path.len() > 255 || !path.split('/').all(valid_component) {
            return None;
        }
        Some(Reference { domain, path, tag: tag.map(str::to_string), digest })
    }

    /// What the registry is asked for: the digest when one is named, else the tag.
    fn reference(&self) -> &str {
        self.digest.as_deref().or(self.tag.as_deref()).unwrap_or("latest")
    }

    /// `<domain>/<path>@<digest>`: what the daemon is given.
    pub fn pinned(&self, digest: &str) -> String {
        format!("{}/{}@{digest}", self.domain, self.path)
    }

    fn key(&self) -> String {
        format!("{}/{}@{}", self.domain, self.path, self.reference())
    }

    /// Where its registry's API is.
    fn api_host(&self) -> &str {
        if self.domain == "docker.io" { "registry-1.docker.io" } else { &self.domain }
    }
}

/// `host[:port]`, the host a name or an IPv6 literal in brackets (`[::1]:5000`).
fn valid_domain(d: &str) -> bool {
    let (host_ok, port) = match d.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((h, p)) => (!h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.'), Some(p)),
            None => return false,
        },
        None => {
            let (h, p) = match d.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (d, None),
            };
            (!h.is_empty() && h.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')), p)
        }
    };
    // After a bracketed literal, nothing or `:port`; after a name, the part after its `:`.
    let port = match (d.starts_with('['), port) {
        (true, Some("")) | (_, None) => None,
        (true, Some(p)) => match p.strip_prefix(':') {
            Some(p) => Some(p),
            None => return false,
        },
        (false, Some(p)) => Some(p),
    };
    host_ok && port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
}

fn valid_component(c: &str) -> bool {
    let b = c.as_bytes();
    !b.is_empty() && b[0].is_ascii_alphanumeric() && b[b.len() - 1].is_ascii_alphanumeric() && b.iter().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || b"._-".contains(x))
}

/// The registries check images may come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registries {
    /// These hosts (`host[:port]`), or `*.suffix` for any host under a domain.
    Listed(Vec<String>),
    /// Any registry on a public address.
    Public,
}

impl Registries {
    fn allows(&self, domain: &str) -> bool {
        match self {
            Registries::Public => true,
            Registries::Listed(l) => l.iter().any(|e| match e.strip_prefix("*.") {
                Some(suffix) => domain.len() > suffix.len() + 1 && domain.ends_with(suffix) && domain.as_bytes()[domain.len() - suffix.len() - 1] == b'.',
                None => e == domain,
            }),
        }
    }
}

impl std::fmt::Display for Registries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Registries::Public => f.write_str("any registry on a public address"),
            Registries::Listed(l) => f.write_str(&l.join(", ")),
        }
    }
}

/// Resolves check images to digests ([`Images::pin`]), one per process ([`Images::install`]).
pub struct Images {
    registries: Registries,
    /// Development only: registries on private addresses, a private literal over plain HTTP as
    /// Docker reaches one on loopback.
    allow_private: bool,
    client: reqwest::Client,
    /// Reference → (digest, when the registry said it).
    answers: Mutex<HashMap<String, (String, Instant)>>,
    /// References whose registry is being asked again in the background.
    asking: Mutex<HashSet<String>>,
}

static IMAGES: std::sync::OnceLock<Arc<Images>> = std::sync::OnceLock::new();

/// Why a reference didn't resolve: the registry's (or the name's) refusal, or failing on the way.
enum Unresolved {
    Refused(String),
    Failed(String),
}

impl Images {
    pub fn new(registries: Registries, allow_private: bool) -> anyhow::Result<Images> {
        anyhow::ensure!(!(allow_private && registries == Registries::Public), "ROLL_CODE_RUNNER_REGISTRY_ALLOW_PRIVATE needs ROLL_CODE_RUNNER_REGISTRIES to list the registries");
        let mut b = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("roll-ci")
            // A proxy would resolve names itself.
            .no_proxy();
        if !allow_private {
            b = b.dns_resolver(roll_net::PublicOnly);
        }
        Ok(Images { registries, allow_private, client: b.build()?, answers: Mutex::new(HashMap::new()), asking: Mutex::new(HashSet::new()) })
    }

    /// `ROLL_CODE_RUNNER_REGISTRIES` (hosts, `*.suffix`es, or `public`; the defaults are
    /// [`DEFAULT_REGISTRIES`]) and `ROLL_CODE_RUNNER_REGISTRY_ALLOW_PRIVATE`.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Images> {
        let registries = match get("ROLL_CODE_RUNNER_REGISTRIES").map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) {
            None => Registries::Listed(DEFAULT_REGISTRIES.map(String::from).to_vec()),
            Some(v) if v == "public" => Registries::Public,
            Some(v) => {
                let mut l = Vec::new();
                for e in v.split(',').map(str::trim).filter(|e| !e.is_empty()) {
                    let host = e.strip_prefix("*.").unwrap_or(e);
                    anyhow::ensure!(valid_domain(host) && !host.starts_with('['), "ROLL_CODE_RUNNER_REGISTRIES lists registry hosts (ghcr.io, registry.example:5000, *.pkg.dev) or is public, not {e:?}");
                    l.push(if e == "index.docker.io" { "docker.io".to_string() } else { e.to_string() });
                }
                Registries::Listed(l)
            }
        };
        let allow_private = get("ROLL_CODE_RUNNER_REGISTRY_ALLOW_PRIVATE").is_some_and(|v| matches!(v.trim(), "1" | "true"));
        Images::new(registries, allow_private)
    }

    /// Use these for every check this process runs (once, at startup).
    pub fn install(self) {
        let _ = IMAGES.set(Arc::new(self));
    }

    pub fn current() -> Arc<Images> {
        IMAGES.get_or_init(|| Arc::new(Images::new(Registries::Listed(DEFAULT_REGISTRIES.map(String::from).to_vec()), false).expect("an HTTP client"))).clone()
    }

    /// The reference a check's `image` runs as: `<name>@sha256:<digest>`, the digest its registry
    /// gives anyone. Refused (the table's `image`) when the name isn't one, its registry isn't one
    /// this node pulls from, is on a private address, redirects, or doesn't give the image without
    /// credentials. A registry that can't be reached or errors is roll's, unless it answered
    /// within the last day.
    pub async fn pin(self: &Arc<Self>, image: &str) -> Result<String, Couldnt> {
        let spec = |why: String| Couldnt::spec(About::Image, why);
        let r = Reference::parse(image.trim()).ok_or_else(|| spec(format!("{image:?} isn't an image reference (lowercase name[:tag][@sha256:digest])")))?;
        if !self.registries.allows(&r.domain) {
            return Err(spec(format!("{image} is on {}; this node pulls check images only from {} (ROLL_CODE_RUNNER_REGISTRIES)", r.domain, self.registries)));
        }
        let key = r.key();
        let known = self.answers.lock().get(&key).cloned();
        match known {
            Some((d, at)) if at.elapsed() < FRESH => return Ok(r.pinned(&d)),
            // Older: this check goes by it while the registry is asked again (once per reference
            // at a time), so no check waits on a registry that has answered before.
            Some((d, at)) if at.elapsed() < STALE => {
                if self.asking.lock().insert(key.clone()) {
                    let (images, again) = (self.clone(), r.clone());
                    tokio::spawn(async move {
                        let key = again.key();
                        match images.resolve(&again).await {
                            Ok(d) => images.keep(key.clone(), d),
                            // Refused now: the next check is refused too.
                            Err(Unresolved::Refused(_)) => {
                                images.answers.lock().remove(&key);
                            }
                            Err(Unresolved::Failed(why)) => tracing::warn!(image = %key, why = %why, "roll CI: an image's registry didn't answer; its answer from {} s ago stands", at.elapsed().as_secs()),
                        }
                        images.asking.lock().remove(&key);
                    });
                }
                return Ok(r.pinned(&d));
            }
            _ => {}
        }
        match self.resolve(&r).await {
            Ok(d) => {
                self.keep(key, d.clone());
                Ok(r.pinned(&d))
            }
            Err(Unresolved::Refused(why)) => {
                self.answers.lock().remove(&key);
                Err(spec(format!("{image}: {why}")))
            }
            Err(Unresolved::Failed(why)) => Err(Couldnt::roll(format!("resolving {image}: {why}"))),
        }
    }

    /// A registry's answer, kept: the oldest goes when [`CACHE_MAX`] are.
    fn keep(&self, key: String, digest: String) {
        let mut a = self.answers.lock();
        if a.len() >= CACHE_MAX && !a.contains_key(&key) {
            let oldest = a.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                a.remove(&k);
            }
        }
        a.insert(key, (digest, Instant::now()));
    }

    /// Where the registry's API is: HTTPS, never a private address (unless development allows
    /// them, over plain HTTP for a private literal).
    fn base(&self, r: &Reference) -> Result<String, Unresolved> {
        let host = r.api_host();
        let url = url::Url::parse(&format!("https://{host}/v2/")).map_err(|_| Unresolved::Refused(format!("{} isn't a registry host", r.domain)))?;
        match roll_net::literal_private_host(&url) {
            false => Ok(url.to_string()),
            true if self.allow_private => Ok(format!("http://{host}/v2/")),
            true => Err(Unresolved::Refused(format!("{} is a private address", r.domain))),
        }
    }

    async fn resolve(&self, r: &Reference) -> Result<String, Unresolved> {
        let url = format!("{}{}/manifests/{}", self.base(r)?, r.path, r.reference());
        let mut token = None;
        let mut res = self.send(self.client.head(&url), None, r).await?;
        if res.status() == reqwest::StatusCode::UNAUTHORIZED {
            let challenge = res.headers().get(reqwest::header::WWW_AUTHENTICATE).and_then(|h| h.to_str().ok()).map(str::to_string);
            token = Some(self.token(r, challenge.as_deref()).await?);
            res = self.send(self.client.head(&url), token.as_deref(), r).await?;
        }
        self.answered(r, res.status())?;
        if let Some(d) = &r.digest {
            return Ok(d.clone());
        }
        let said = res.headers().get("docker-content-digest").and_then(|h| h.to_str().ok()).filter(|d| Reference::parse(&format!("x@{d}")).is_some());
        if let Some(d) = said {
            return Ok(d.to_string());
        }
        // No digest in its answer: the manifest itself, bounded, hashed.
        let res = self.send(self.client.get(&url), token.as_deref(), r).await?;
        self.answered(r, res.status())?;
        let body = read(res, MANIFEST_MAX, &r.domain).await?;
        use sha2::Digest;
        Ok(format!("sha256:{}", hex::encode(sha2::Sha256::digest(&body))))
    }

    async fn send(&self, req: reqwest::RequestBuilder, token: Option<&str>, r: &Reference) -> Result<reqwest::Response, Unresolved> {
        let req = req.header(reqwest::header::ACCEPT, ACCEPT);
        let req = match token {
            Some(t) => req.bearer_auth(t),
            None => req,
        };
        req.send().await.map_err(|e| unreachable(&r.domain, &e))
    }

    /// What a manifest's status says: its registry gives it to anyone, or doesn't.
    fn answered(&self, r: &Reference, status: reqwest::StatusCode) -> Result<(), Unresolved> {
        match status.as_u16() {
            200 => Ok(()),
            401 | 403 | 404 => Err(Unresolved::Refused(format!("{} doesn't give it without credentials, or it doesn't exist ({}); roll CI runs public images", r.domain, status.as_u16()))),
            300..=399 => Err(Unresolved::Refused(format!("{} answered with a redirect, which roll doesn't follow", r.domain))),
            s => Err(Unresolved::Failed(format!("{} answered {s}", r.domain))),
        }
    }

    /// An anonymous pull token, from the token service the registry's challenge names (a URL the
    /// registry chose: HTTPS and public, as the registry itself).
    async fn token(&self, r: &Reference, challenge: Option<&str>) -> Result<String, Unresolved> {
        let wants = || Unresolved::Refused(format!("{} wants credentials for it; roll CI runs public images", r.domain));
        let params = challenge.and_then(|c| c.get(..7).filter(|p| p.eq_ignore_ascii_case("bearer ")).map(|_| &c[7..])).ok_or_else(wants)?;
        let params = challenge_params(params);
        let realm = params.iter().find(|(k, _)| k == "realm").map(|(_, v)| v.as_str()).ok_or_else(wants)?;
        let mut url = url::Url::parse(realm).map_err(|_| Unresolved::Failed(format!("{}'s token service isn't a URL", r.domain)))?;
        let private = roll_net::literal_private_host(&url);
        match (url.scheme(), private) {
            ("https", false) => {}
            ("https" | "http", true) if self.allow_private => {}
            (_, true) => return Err(Unresolved::Refused(format!("{}'s token service is on a private address", r.domain))),
            _ => return Err(Unresolved::Refused(format!("{}'s token service isn't on HTTPS", r.domain))),
        }
        {
            let mut q = url.query_pairs_mut();
            if let Some((_, s)) = params.iter().find(|(k, _)| k == "service") {
                q.append_pair("service", s);
            }
            q.append_pair("scope", &format!("repository:{}:pull", r.path));
        }
        let res = self.client.get(url).send().await.map_err(|e| unreachable(&r.domain, &e))?;
        match res.status().as_u16() {
            200 => {}
            401 | 403 | 404 => return Err(wants()),
            s => return Err(Unresolved::Failed(format!("{}'s token service answered {s}", r.domain))),
        }
        #[derive(serde::Deserialize)]
        struct Token {
            token: Option<String>,
            access_token: Option<String>,
        }
        let body = read(res, TOKEN_MAX, &r.domain).await?;
        let t: Token = serde_json::from_slice(&body).map_err(|_| Unresolved::Failed(format!("{}'s token service answered something that isn't a token", r.domain)))?;
        t.token.or(t.access_token).filter(|t| !t.is_empty()).ok_or_else(|| Unresolved::Failed(format!("{}'s token service answered no token", r.domain)))
    }
}

/// A request that failed on the way: a private address refused ([`roll_net::PrivateAddress`]) is
/// the name's; anything else (unreachable, a timeout, TLS) isn't.
fn unreachable(domain: &str, e: &reqwest::Error) -> Unresolved {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = source {
        if s.downcast_ref::<roll_net::PrivateAddress>().is_some() {
            return Unresolved::Refused(format!("{domain} resolves to a private address"));
        }
        source = s.source();
    }
    let why = if e.is_timeout() { "it didn't answer in time".to_string() } else if e.is_connect() { "it couldn't be reached".to_string() } else { "the request failed".to_string() };
    Unresolved::Failed(format!("{domain}: {why}"))
}

/// At most `max` bytes of an answer, by what arrives (never by what it says it holds).
async fn read(mut res: reqwest::Response, max: usize, domain: &str) -> Result<Vec<u8>, Unresolved> {
    let mut out = Vec::new();
    while let Some(c) = res.chunk().await.map_err(|_| Unresolved::Failed(format!("{domain}'s answer broke off")))? {
        if out.len() + c.len() > max {
            return Err(Unresolved::Failed(format!("{domain} answered more than {} KiB", max >> 10)));
        }
        out.extend_from_slice(&c);
    }
    Ok(out)
}

/// A challenge's `key="value"` pairs (values may hold commas: `scope="repository:x:pull,push"`).
fn challenge_params(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while let Some((k, after)) = rest.split_once('=') {
        let k = k.trim().trim_start_matches(',').trim().to_ascii_lowercase();
        let (v, next) = match after.strip_prefix('"') {
            Some(q) => match q.find('"') {
                Some(end) => (&q[..end], &q[end + 1..]),
                None => (q, ""),
            },
            None => match after.find(',') {
                Some(end) => (&after[..end], &after[end..]),
                None => (after, ""),
            },
        };
        out.push((k, v.to_string()));
        rest = next.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> Option<(String, String, Option<String>)> {
        Reference::parse(s).map(|r| (r.domain, r.path, r.tag))
    }

    #[test]
    fn references_normalise_as_dockers_do() {
        let some = |d: &str, p: &str, t: Option<&str>| Some((d.to_string(), p.to_string(), t.map(str::to_string)));
        assert_eq!(r("alpine"), some("docker.io", "library/alpine", None));
        assert_eq!(r("rust:1"), some("docker.io", "library/rust", Some("1")));
        assert_eq!(r("acme/app:v1"), some("docker.io", "acme/app", Some("v1")));
        assert_eq!(r("index.docker.io/acme/app"), some("docker.io", "acme/app", None));
        assert_eq!(r("ghcr.io/acme/app:v1"), some("ghcr.io", "acme/app", Some("v1")));
        assert_eq!(r("localhost:5000/x"), some("localhost:5000", "x", None));
        assert_eq!(r("127.0.0.1:5000/acme/app:v1"), some("127.0.0.1:5000", "acme/app", Some("v1")));
        assert_eq!(r("[::1]:5000/x"), some("[::1]:5000", "x", None));
        let d = "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
        let p = Reference::parse(d).unwrap();
        assert_eq!(p.reference(), "sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec");
        assert_eq!(p.pinned(p.digest.as_deref().unwrap()), "docker.io/library/busybox@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec");
        for bad in ["", "Not-A-Reference:1", "a:", "a@sha256:12", "a@md5:00", "-a", "a//b", "a/B", "a:b c", "x:5000a/b", "[::1/x"] {
            assert_eq!(r(bad), None, "{bad}");
        }
    }

    #[test]
    fn listed_registries_match_hosts_and_suffixes() {
        let l = Registries::Listed(vec!["docker.io".into(), "*.pkg.dev".into(), "registry.example:5000".into()]);
        assert!(l.allows("docker.io") && l.allows("us-docker.pkg.dev") && l.allows("registry.example:5000"));
        assert!(!l.allows("pkg.dev") && !l.allows("evilpkg.dev") && !l.allows("registry.example") && !l.allows("127.0.0.1:5000"));
    }

    #[test]
    fn challenges_keep_commas_inside_quotes() {
        let p = challenge_params(r#"realm="https://auth.example/token",service="registry.example",scope="repository:a/b:pull,push""#);
        assert_eq!(p, [("realm".into(), "https://auth.example/token".into()), ("service".into(), "registry.example".into()), ("scope".into(), "repository:a/b:pull,push".into())]);
    }
}
