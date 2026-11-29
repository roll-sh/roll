//! roll secrets' publicly trusted certificates (docs/secrets.md, "Publicly trusted
//! certificates"): the ACME client is the edge's (`roll_edge::acme::order`, dns-01 through
//! `roll_edge::acme::Cloudflare`, `roll_edge::acme::Route53` or `roll_edge::acme::Rfc2136`),
//! talking to the CA through a guarded client: public addresses only (`roll_net::PublicOnly`, the
//! literal-host check), no redirects, no proxy, a timeout and a bounded read. Route 53 is always its
//! fixed public endpoint, through `PublicOnly` with no redirects. An RFC 2136 server is the
//! tenant's: its name is resolved through `PublicOnly` (a literal checked as a URL's is) once per
//! check or order, and that address dialled, all of it within one budget
//! (`roll_dns_update::CHECK_BUDGET`, `ORDER_BUDGET`), so a slow server fails its own check or
//! order and never holds the request thread or the node's certificate job for long. An order's
//! values are waited on at each of the zone's nameservers, resolved the same way. A deployment that allows private addresses
//! (`ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, local development) reaches them, and
//! `ROLL_SECRETS_ACME_CA_FILE` adds a root for a test CA's own HTTPS (Pebble's).

use axum::http::{Request, Response};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use instant_acme::{Account, AccountCredentials, BodyWrapper, BytesResponse, ExternalAccountKey, HttpClient, NewAccount, RevocationReason};
use roll_edge::acme::{AwsKeys, Cloudflare, DnsProvider, Rfc2136, Route53, Solver, Timing};
use roll_secrets::Value;
use roll_secrets::public_certs::{DnsCredential, Order, Ordered, PUBLIC_CAS, PublicCa, Revoke, RevokeReason};
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// The most of one answer from the CA read: directories, orders and certificate chains are a few
/// KiB.
const ANSWER_MAX: usize = 1 << 20;

pub(super) struct RollPublicCa {
    /// Directories besides [`PUBLIC_CAS`] (`ROLL_SECRETS_ACME_ALLOW`).
    allow: Vec<String>,
    allow_private: bool,
    ca_file: Option<PathBuf>,
    /// Cloudflare's API (`ROLL_CLOUDFLARE_API`: a stand-in in tests).
    cloudflare_api: String,
    timing: Timing,
}

impl RollPublicCa {
    pub(super) fn new(allow_private: bool, cloudflare_api: &str) -> anyhow::Result<RollPublicCa> {
        let allow = std::env::var("ROLL_SECRETS_ACME_ALLOW").unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
        for d in &allow {
            let u = url::Url::parse(d).map_err(|_| anyhow::anyhow!("ROLL_SECRETS_ACME_ALLOW: {d:?} isn't a directory URL"))?;
            anyhow::ensure!(u.scheme() == "https", "ROLL_SECRETS_ACME_ALLOW: {d} isn't HTTPS");
        }
        let ca_file = std::env::var("ROLL_SECRETS_ACME_CA_FILE").ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from);
        let propagation = match std::env::var("ROLL_SECRETS_ACME_PROPAGATION_S") {
            Ok(s) => s.trim().parse().map_err(|_| anyhow::anyhow!("ROLL_SECRETS_ACME_PROPAGATION_S is a number of seconds, not {s:?}"))?,
            Err(_) => 20,
        };
        Ok(RollPublicCa { allow, allow_private, ca_file, cloudflare_api: cloudflare_api.to_string(), timing: Timing { propagation: Duration::from_secs(propagation), timeout: Duration::from_secs(180) } })
    }

    fn client(&self) -> Result<Guarded, String> {
        let mut b = reqwest::Client::builder().timeout(Duration::from_secs(30)).connect_timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).user_agent("roll-secrets-acme");
        if let Some(f) = &self.ca_file {
            let pem = std::fs::read(f).map_err(|e| format!("ROLL_SECRETS_ACME_CA_FILE: {e}"))?;
            b = b.add_root_certificate(reqwest::Certificate::from_pem(&pem).map_err(|_| "ROLL_SECRETS_ACME_CA_FILE isn't a PEM certificate".to_string())?);
        }
        if !self.allow_private {
            b = b.dns_resolver(roll_net::PublicOnly).no_proxy();
        }
        Ok(Guarded { http: b.build().map_err(|e| e.to_string())?, allow_private: self.allow_private })
    }

    /// `budget`: how long an RFC 2136 client's work may take in all.
    async fn solver(&self, dns: &DnsCredential, budget: Duration) -> Result<Dns, String> {
        match dns {
            DnsCredential::Rfc2136 { target, secret } => {
                let key = roll_secrets::public_certs::tsig_secret(secret.expose()).ok_or("the TSIG secret isn't base64")?;
                let addr = dns_addrs(&target.server, self.allow_private).await.map_err(|e| format!("RFC 2136: {e}"))?[0];
                let allow_private = self.allow_private;
                let nameservers: roll_dns_update::Resolve = Arc::new(move |host: String| Box::pin(async move { dns_addrs(&format!("{}:53", host.trim_end_matches('.')), allow_private).await.map_err(anyhow::Error::msg) }));
                Rfc2136::new(addr, &target.zone, &target.key_name, &target.algorithm, &key).map(|r| Dns::Rfc2136(Arc::new(r.with_budget(budget).with_nameservers(nameservers)))).map_err(|e| format!("{e:#}"))
            }
            DnsCredential::Cloudflare(token) => Cloudflare::new(token.expose(), &self.cloudflare_api).map(|c| Dns::Cloudflare(Arc::new(c))).map_err(|e| e.to_string()),
            DnsCredential::Route53 { access_key_id, secret_access_key, session_token } => {
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(30))
                    .connect_timeout(Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent("roll-secrets-acme")
                    .dns_resolver(roll_net::PublicOnly)
                    .no_proxy()
                    .build()
                    .map_err(|e| e.to_string())?;
                let keys = AwsKeys { access_key_id: access_key_id.clone(), secret_access_key: secret_access_key.expose().to_string(), session_token: session_token.as_ref().map(|t| t.expose().to_string()) };
                Route53::new(keys, Route53::API, http).map(|r| Dns::Route53(Arc::new(r))).map_err(|e| e.to_string())
            }
        }
    }

    // The store calls from its blocking threads: wait for the CA there.
    fn block<T>(f: impl Future<Output = T>) -> T {
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
    }

    async fn order_async(&self, o: Order<'_>) -> Result<Ordered, String> {
        roll_edge::install_crypto_provider();
        let http = Box::new(self.client()?);
        let builder = Account::builder_with_http(http);
        let (account, created) = match o.account {
            Some(creds) => {
                let creds: AccountCredentials = serde_json::from_str(creds.expose()).map_err(|_| "the project's ACME account isn't readable".to_string())?;
                (builder.from_credentials(creds).await.map_err(problem)?, None)
            }
            None => {
                let eab = match o.eab {
                    Some((kid, key)) => {
                        use base64::Engine as _;
                        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(key.expose().trim().trim_end_matches('=')).map_err(|_| "the EAB HMAC key isn't base64url".to_string())?;
                        Some(ExternalAccountKey::new(kid.to_string(), &raw))
                    }
                    None => None,
                };
                let new = NewAccount { contact: &[], terms_of_service_agreed: true, only_return_existing: false };
                let (account, creds) = builder.create(&new, o.directory.to_string(), eab.as_ref()).await.map_err(problem)?;
                (account, Some(Value::new(serde_json::to_string(&creds).map_err(|e| e.to_string())?)))
            }
        };
        let solver = Solver::Dns01(self.solver(o.dns, roll_dns_update::ORDER_BUDGET).await?.provider());
        let cert = roll_edge::acme::order(&account, &solver, o.names, self.timing).await.map_err(|e| format!("{e:#}"))?;
        Ok(Ordered { chain: Value::new(cert.chain), private_key: Value::new(cert.key), account: created })
    }

    async fn revoke_async(&self, r: Revoke<'_>) -> Result<RevokeReason, String> {
        roll_edge::install_crypto_provider();
        let creds: AccountCredentials = serde_json::from_str(r.account.expose()).map_err(|_| "the project's ACME account isn't readable".to_string())?;
        let account = Account::builder_with_http(Box::new(self.client()?)).from_credentials(creds).await.map_err(problem)?;
        match roll_edge::acme::revoke(&account, r.certificate, reason(r.reason)).await {
            Ok(()) => Ok(r.reason),
            // A CA that takes keyCompromise only from the certificate's own key: revoked all the
            // same, as unspecified (taking it back is what matters).
            Err(instant_acme::Error::Api(p)) if r.reason == RevokeReason::KeyCompromise && p.r#type.as_deref() == Some("urn:ietf:params:acme:error:badRevocationReason") => {
                roll_edge::acme::revoke(&account, r.certificate, RevocationReason::Unspecified).await.map_err(problem)?;
                Ok(RevokeReason::Unspecified)
            }
            Err(e) => Err(problem(e)),
        }
    }
}

/// A DNS server (`host:port`: an RFC 2136 server as roll secrets keeps it, or a zone's
/// nameserver) at the addresses the guard allows, at least one.
async fn dns_addrs(server: &str, allow_private: bool) -> Result<Vec<SocketAddr>, String> {
    let u = url::Url::parse(&format!("http://{server}/")).map_err(|_| format!("{server} isn't a host and port"))?;
    let (Some(host), Some(port)) = (u.host_str(), u.port_or_known_default()) else { return Err(format!("{server} isn't a host and port")) };
    if !allow_private && roll_net::literal_private_host(&u) {
        return Err(format!("{host} is a private address"));
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let resolved = async {
        let addrs: Vec<SocketAddr> = if allow_private {
            tokio::net::lookup_host((host, port)).await.map_err(|e| e.to_string())?.collect()
        } else {
            use reqwest::dns::Resolve;
            let n: reqwest::dns::Name = host.parse().map_err(|_| format!("{host} isn't a name"))?;
            roll_net::PublicOnly.resolve(n).await.map_err(|e| e.to_string())?.collect()
        };
        Ok::<_, String>(addrs)
    };
    let mut addrs = tokio::time::timeout(Duration::from_secs(10), resolved).await.map_err(|_| format!("resolving {host} timed out"))??;
    if addrs.is_empty() {
        return Err(format!("{host} has no address"));
    }
    for a in &mut addrs {
        a.set_port(port);
    }
    Ok(addrs)
}

/// A DNS provider's client, for one check or order.
enum Dns {
    Cloudflare(Arc<Cloudflare>),
    Route53(Arc<Route53>),
    Rfc2136(Arc<Rfc2136>),
}

impl Dns {
    fn provider(self) -> Arc<dyn DnsProvider> {
        match self {
            Dns::Cloudflare(c) => c,
            Dns::Route53(r) => r,
            Dns::Rfc2136(r) => r,
        }
    }
}

fn reason(r: RevokeReason) -> RevocationReason {
    match r {
        RevokeReason::Unspecified => RevocationReason::Unspecified,
        RevokeReason::KeyCompromise => RevocationReason::KeyCompromise,
        RevokeReason::AffiliationChanged => RevocationReason::AffiliationChanged,
        RevokeReason::Superseded => RevocationReason::Superseded,
        RevokeReason::CessationOfOperation => RevocationReason::CessationOfOperation,
    }
}

/// The CA's problem, by its type and detail (never a request, which would carry a nonce or a key).
fn problem(e: instant_acme::Error) -> String {
    match e {
        instant_acme::Error::Api(p) => format!("the CA refused: {} {}", p.r#type.unwrap_or_default().trim_start_matches("urn:ietf:params:acme:error:"), p.detail.unwrap_or_default()),
        e => format!("ACME: {e}"),
    }
}

impl PublicCa for RollPublicCa {
    fn allows(&self, directory: &str) -> bool {
        PUBLIC_CAS.contains(&directory) || self.allow.iter().any(|d| d == directory)
    }

    fn check(&self, dns: &DnsCredential, names: &[String]) -> Result<(), String> {
        Self::block(async {
            let dns = self.solver(dns, roll_dns_update::CHECK_BUDGET).await?;
            // A name and its wildcard share one record: each record once.
            let mut records: Vec<String> = Vec::with_capacity(names.len());
            for r in names.iter().map(|n| format!("_acme-challenge.{}", n.trim_start_matches("*.").to_ascii_lowercase())) {
                if !records.contains(&r) {
                    records.push(r);
                }
            }
            if let Dns::Rfc2136(r) = &dns {
                // The zone's authority, and a probe value written and removed at each name.
                return r.check(&records).await.map_err(|e| format!("{e:#}"));
            }
            // The zone the order's TXT record goes in (an apex name's zone is the name itself).
            for record in &records {
                match &dns {
                    Dns::Cloudflare(cf) => cf.zone_for(record).await.map(drop),
                    // Its zone, and the TXT set read: an order keeps the set's other values.
                    Dns::Route53(r53) => r53.check(record).await,
                    Dns::Rfc2136(_) => unreachable!("checked above"),
                }
                .map_err(|e| format!("{e:#}"))?;
            }
            Ok(())
        })
    }

    fn zones(&self, dns: &DnsCredential, records: &[String]) -> Result<Vec<String>, String> {
        if let Some(zone) = dns.rfc2136_zone() {
            return Ok(vec![zone; records.len()]);
        }
        Self::block(async {
            let dns = self.solver(dns, roll_dns_update::CHECK_BUDGET).await?;
            let mut out = Vec::with_capacity(records.len());
            for record in records {
                let zone = match &dns {
                    Dns::Cloudflare(cf) => cf.zone_for(record).await,
                    Dns::Route53(r53) => r53.zone_for(record).await,
                    Dns::Rfc2136(_) => unreachable!("answered above"),
                };
                out.push(zone.map_err(|e| format!("{e:#}"))?);
            }
            Ok(out)
        })
    }

    fn order(&self, o: Order<'_>) -> Result<Ordered, String> {
        Self::block(self.order_async(o))
    }

    fn revoke(&self, r: Revoke<'_>) -> Result<RevokeReason, String> {
        Self::block(self.revoke_async(r))
    }
}

/// instant-acme's HTTP through reqwest, guarded: public addresses only (unless allowed), no
/// redirects, answers bounded.
struct Guarded {
    http: reqwest::Client,
    allow_private: bool,
}

impl HttpClient for Guarded {
    fn request(&self, req: Request<BodyWrapper<Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let http = self.http.clone();
        let allow_private = self.allow_private;
        Box::pin(async move {
            let other = |e: String| instant_acme::Error::Other(e.into());
            let (parts, body) = req.into_parts();
            let url = url::Url::parse(&parts.uri.to_string()).map_err(|e| other(e.to_string()))?;
            if url.scheme() != "https" || (!allow_private && roll_net::literal_private_host(&url)) {
                return Err(other(format!("{} isn't a public HTTPS address", url.host_str().unwrap_or_default())));
            }
            let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            let mut resp = http.request(parts.method, url).headers(parts.headers).body(body).send().await.map_err(|e| other(e.without_url().to_string()))?;
            let mut out = Response::builder().status(resp.status());
            for (k, v) in resp.headers() {
                out = out.header(k, v);
            }
            if resp.content_length().is_some_and(|n| n > ANSWER_MAX as u64) {
                return Err(other(format!("the CA's answer is over {ANSWER_MAX} bytes")));
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| other(e.without_url().to_string()))? {
                if bytes.len() + chunk.len() > ANSWER_MAX {
                    return Err(other(format!("the CA's answer is over {ANSWER_MAX} bytes")));
                }
                bytes.extend_from_slice(&chunk);
            }
            let resp = out.body(Full::new(Bytes::from(bytes))).map_err(|e| other(e.to_string()))?;
            Ok(BytesResponse::from(resp))
        })
    }
}
