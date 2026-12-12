//! A custom domain's records written at the customer's DNS provider (`…/domains/{host}/configure`
//! with `provider`; docs/apps/README.md, "Custom domains"): Route 53 and Cloud DNS without a key
//! (roll's issuer token for the service, its audience [`DNS_AUDIENCE`], swapped for a session at
//! AWS STS's `AssumeRoleWithWebIdentity` or through Google's workload identity federation),
//! DigitalOcean with the customer's API token (a `roll://` reference read once, as Cloudflare's
//! is, under a use id of its own). Each is a [`DnsWriter`] made for one call: what it exchanged
//! is held for that call and dropped with it, never stored and never logged. Cloudflare's writer
//! is rolld's (roll-edge's client).
//!
//! The hosts are the operator's ([`DnsApis`]: fixed in code; tests point them at their own
//! servers). What a tenant names (a role, a zone, a project) is checked ([`Ask::parse`]) before it
//! goes in a path or a body, no redirect is followed, and an answer is read up to [`MAX_ANSWER`].
//! A record is only ever changed at the name asked for: every listing is filtered here again,
//! whatever the provider's own filter answered.

use std::time::Duration;

use async_trait::async_trait;
use s3_proto::xml::Node;
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};

use crate::integrations::DnsWriter;
use crate::{Error, Result};

/// The most of a provider's answer that's read.
const MAX_ANSWER: usize = 1 << 20;
/// The TTL of a record roll makes (one it adds a value to keeps its own).
const TTL: u64 = 300;
/// How long roll's token for a provider lives: it's swapped at once.
pub(crate) const TOKEN_TTL: Duration = Duration::from_secs(300);
/// The audience of roll's token for a keyless provider, both clouds': a client id of the
/// customer's IAM OIDC provider for roll's issuer at AWS, an allowed audience of the workload
/// identity pool's provider at Google (`--allowed-audiences`, in place of Google's default, the
/// provider's own resource name). Its own, and never an instance's (`public.rs` refuses it
/// there): a role or a provider that accepts only it trusts a person's `…/configure` call through
/// roll, not the app's code, which has the same subject under the audiences `run.oidc_audiences`
/// lists. Nothing a tenant can name is ever an audience here: an environment's writer could list
/// that name for its instances.
pub const DNS_AUDIENCE: &str = "roll-apps-dns";
/// Route 53 is one global service, signed for this region.
const AWS_REGION: &str = "us-east-1";

/// Where the providers' APIs are ([`crate::AppsConfig::dns_apis`]): fixed, never a tenant's URL.
/// Tests point them at their own servers.
#[derive(Clone, Debug)]
pub struct DnsApis {
    pub aws_sts: String,
    pub route53: String,
    pub google_sts: String,
    pub google_iam: String,
    pub cloud_dns: String,
    pub digitalocean: String,
}

impl Default for DnsApis {
    fn default() -> Self {
        DnsApis {
            aws_sts: "https://sts.amazonaws.com".into(),
            route53: "https://route53.amazonaws.com".into(),
            google_sts: "https://sts.googleapis.com".into(),
            google_iam: "https://iamcredentials.googleapis.com".into(),
            cloud_dns: "https://dns.googleapis.com".into(),
            digitalocean: DigitalOcean::API.into(),
        }
    }
}

/// Where a `…/configure` call writes, as its body names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// A `roll://` reference to the customer's Cloudflare API token.
    Cloudflare { token: String },
    /// A `roll://` reference to the customer's DigitalOcean API token.
    DigitalOcean { token: String },
    Route53 { role_arn: String, zone: String },
    CloudDns { provider: String, project: String, zone: String, service_account: Option<String> },
}

impl At {
    /// What the audit trail says of where a call wrote (`audit.domain.configured`): the provider
    /// and, for the keyless ones, what roll acted as there (the role and its zone; the pool's
    /// provider, the zone and the service account). Never a token, nor the reference to one:
    /// roll secrets audits that read itself (`secrets.use`).
    pub(crate) fn audited(&self) -> Value {
        match self {
            At::Cloudflare { .. } => json!({ "provider": "cloudflare" }),
            At::DigitalOcean { .. } => json!({ "provider": "digitalocean" }),
            At::Route53 { role_arn, zone } => json!({ "provider": "route53", "role_arn": role_arn, "hosted_zone_id": zone }),
            At::CloudDns { provider, project, zone, service_account } => json!({ "provider": "clouddns", "workload_identity_provider": provider, "project": project, "managed_zone": zone, "service_account": service_account }),
        }
    }
}

/// A `…/configure` body, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub at: At,
    pub replace: bool,
}

/// Each provider's own fields.
const FIELDS: &[(&str, &[&str])] = &[("cloudflare", &["cloudflare_token"]), ("route53", &["role_arn", "hosted_zone_id"]), ("clouddns", &["workload_identity_provider", "project", "managed_zone", "service_account"]), ("digitalocean", &["digitalocean_token"])];

impl Ask {
    /// `{provider?, replace?, …the provider's fields}`: `provider` left out is `cloudflare`.
    /// Another provider's field is refused, so a call never half-means two.
    pub(crate) fn parse(body: &Value) -> Result<Ask> {
        let bad = |why: String| Error::BadRequest(why);
        let o = body.as_object().cloned().unwrap_or_default();
        let provider = match o.get("provider") {
            None | Some(Value::Null) => "cloudflare",
            Some(v) => v.as_str().unwrap_or_default(),
        };
        let Some((_, mine)) = FIELDS.iter().find(|(p, _)| *p == provider) else {
            return Err(bad("provider is cloudflare, route53, clouddns or digitalocean".into()));
        };
        if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "provider" | "replace") && !mine.contains(&k.as_str())) {
            return Err(bad(match FIELDS.iter().find(|(_, fs)| fs.contains(&k.as_str())) {
                Some((other, _)) => format!("{k} is {other}'s, and provider is {provider}"),
                None => crate::unknown_field(k, &[&["provider", "replace"], *mine].concat()),
            }));
        }
        let replace = match o.get("replace") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(bad("replace is a boolean".into())),
        };
        let text = |k: &str| o.get(k).and_then(Value::as_str);
        // A reference by roll secrets' own rule (` roll://…` and `ROLL://…` are errors, not text).
        let reference = |k: &str, what: &str| match text(k).map(|v| (v, roll_secrets_ref::Reference::parse(v))) {
            None => Err(bad(format!("{k} is a roll:// reference to {what}"))),
            Some((v, Ok(Some(_)))) => Ok(v.to_string()),
            Some((_, Ok(None))) => Err(bad(format!("{k} is a roll:// reference, never the token itself"))),
            Some((_, Err(e))) => Err(bad(format!("{k}: {e}"))),
        };
        let at = match provider {
            "cloudflare" => At::Cloudflare { token: reference("cloudflare_token", "a Cloudflare API token (Zone:DNS:Edit on the domain's zone)")? },
            "digitalocean" => At::DigitalOcean { token: reference("digitalocean_token", "a DigitalOcean API token (the domain scope: read, create, update and delete)")? },
            "route53" => At::Route53 {
                role_arn: text("role_arn").filter(|a| role_arn(a)).ok_or_else(|| bad("role_arn is the role roll assumes there (arn:aws:iam::<account>:role/<name>)".into()))?.to_string(),
                zone: text("hosted_zone_id").and_then(hosted_zone).ok_or_else(|| bad("hosted_zone_id is the domain's hosted zone in Route 53 (Z…)".into()))?,
            },
            _ => At::CloudDns {
                provider: text("workload_identity_provider").and_then(identity_provider).ok_or_else(|| bad("workload_identity_provider is the pool's provider that trusts roll's issuer (projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>)".into()))?,
                project: text("project").filter(|p| label(p, 6, 30) && p.as_bytes()[0].is_ascii_lowercase()).ok_or_else(|| bad("project is the Google Cloud project id the zone is in".into()))?.to_string(),
                zone: text("managed_zone").filter(|z| label(z, 1, 63)).ok_or_else(|| bad("managed_zone is the zone's name in Cloud DNS".into()))?.to_string(),
                service_account: match o.get("service_account") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_str().filter(|a| service_account(a)).ok_or_else(|| bad("service_account is the service account to act as (<name>@<project>.iam.gserviceaccount.com)".into()))?.to_string()),
                },
            },
        };
        Ok(Ask { at, replace })
    }
}

/// `min`–`max` of `a-z`, `0-9` and `-`: what Google's ids are, and safe in a path.
fn label(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `arn:aws:iam::<account>:role/[path/]<name>`, in the one partition these STS and Route 53
/// endpoints are.
fn role_arn(s: &str) -> bool {
    let Some((account, role)) = s.strip_prefix("arn:aws:iam::").and_then(|r| r.split_once(":role/")) else { return false };
    s.len() <= 2048 && account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit()) && role.split('/').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"+=,.@_-".contains(&b)))
}

/// A hosted zone's id (`Z…`, or as the console shows it, `/hostedzone/Z…`).
fn hosted_zone(s: &str) -> Option<String> {
    let id = s.strip_prefix("/hostedzone/").unwrap_or(s);
    ((1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())).then(|| id.to_string())
}

/// A workload identity pool's provider, as its resource name (the console's
/// `//iam.googleapis.com/…` form too).
fn identity_provider(s: &str) -> Option<String> {
    let s = s.strip_prefix("https://iam.googleapis.com/").or_else(|| s.strip_prefix("//iam.googleapis.com/")).unwrap_or(s);
    match s.split('/').collect::<Vec<_>>().as_slice() {
        ["projects", n, "locations", "global", "workloadIdentityPools", pool, "providers", p] if (1..=20).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) && label(pool, 4, 32) && label(p, 4, 32) => Some(s.to_string()),
        _ => None,
    }
}

fn service_account(s: &str) -> bool {
    let Some((name, domain)) = s.split_once('@') else { return false };
    label(name, 1, 64) && domain.len() <= 100 && domain.ends_with(".gserviceaccount.com") && domain.split('.').all(|l| label(l, 1, 63))
}

/// One call: its status and at most [`MAX_ANSWER`] of its answer. An error names no URL.
async fn send(req: reqwest::RequestBuilder, what: &str) -> anyhow::Result<(reqwest::StatusCode, Vec<u8>)> {
    let res = req.send().await.map_err(|e| anyhow::anyhow!("{what}: {}", e.without_url()))?;
    let status = res.status();
    Ok((status, crate::net::read_bounded(res, MAX_ANSWER).await))
}

/// What a provider said, short, with nothing of `secrets` in it should it echo one.
fn said(text: &str, secrets: &[&str]) -> String {
    let mut text = text.trim().to_string();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        text = text.replace(s, "…");
    }
    match text.char_indices().nth(300) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None if text.is_empty() => "no reason given".into(),
        None => text,
    }
}

/// A TXT record's value as zone files write it.
fn txt(content: &str) -> String {
    format!("\"{}\"", content.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A CNAME at a zone's apex: none of these providers holds one (none flattens it).
fn apex(name: &str, provider: &str) -> anyhow::Error {
    anyhow::anyhow!("{name} is its zone's apex, where {provider} holds no CNAME: use a name under it (www.{name}) and redirect the apex to that one")
}

/// A session at the customer's AWS account: used for the call and dropped with it. No `Debug`.
struct AwsSession {
    key: String,
    secret: String,
    token: String,
}

/// Route 53, keyless: roll's issuer token (`put_record`'s `token`) is swapped for a session of the
/// customer's role (`AssumeRoleWithWebIdentity`), and `ChangeResourceRecordSets` is signed with it
/// (s3-proto's SigV4). The role's trust names roll's issuer, [`DNS_AUDIENCE`] and the environment's
/// subject, so only that environment's calls get a session; its policy needs
/// `route53:ListResourceRecordSets` and `route53:ChangeResourceRecordSets` on the zone.
pub struct Route53 {
    http: reqwest::Client,
    sts: String,
    api: String,
    role_arn: String,
    zone: String,
    /// What CloudTrail names the session.
    session_name: String,
    session: tokio::sync::OnceCell<AwsSession>,
}

impl Route53 {
    pub fn new(http: reqwest::Client, apis: &DnsApis, role_arn: &str, zone: &str, service: &str) -> Route53 {
        let session_name: String = format!("roll-{service}").chars().filter(|c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(*c)).take(64).collect();
        Route53 { http, sts: apis.aws_sts.trim_end_matches('/').to_string(), api: apis.route53.trim_end_matches('/').to_string(), role_arn: role_arn.to_string(), zone: zone.to_string(), session_name, session: tokio::sync::OnceCell::new() }
    }

    async fn assume(&self, jwt: &str) -> anyhow::Result<AwsSession> {
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("Action", "AssumeRoleWithWebIdentity")
            .append_pair("Version", "2011-06-15")
            .append_pair("RoleArn", &self.role_arn)
            .append_pair("RoleSessionName", &self.session_name)
            .append_pair("DurationSeconds", "900")
            .append_pair("WebIdentityToken", jwt)
            .finish();
        let (status, body) = send(self.http.post(format!("{}/", self.sts)).header("content-type", "application/x-www-form-urlencoded").body(form), "AWS STS").await?;
        if !status.is_success() {
            anyhow::bail!("AWS STS gave roll no session of {} ({}): its trust policy names roll's issuer, the audience {DNS_AUDIENCE} and this environment's subject", self.role_arn, said(&aws_error(&body), &[jwt]));
        }
        let root = s3_proto::xml::parse(&body).map_err(|_| anyhow::anyhow!("AWS STS's answer isn't XML"))?;
        let creds = root.child("AssumeRoleWithWebIdentityResult").and_then(|r| r.child("Credentials"));
        let field = |k: &str| creds.and_then(|c| c.text_of(k)).filter(|v| !v.is_empty()).map(str::to_string).ok_or_else(|| anyhow::anyhow!("AWS STS's answer has no {k}"));
        Ok(AwsSession { key: field("AccessKeyId")?, secret: field("SecretAccessKey")?, token: field("SessionToken")? })
    }

    /// One signed call: its answer, parsed.
    async fn call(&self, s: &AwsSession, method: reqwest::Method, url: &str, body: Option<String>, what: &str) -> anyhow::Result<Node> {
        let parsed = url::Url::parse(url)?;
        let body = body.unwrap_or_default();
        let mut req = self.http.request(method.clone(), parsed.clone());
        for (k, v) in aws_headers(method.as_str(), &parsed, body.as_bytes(), s, "route53", code_sql::now_ms() / 1000) {
            req = req.header(k, v);
        }
        if !body.is_empty() {
            req = req.header("content-type", "application/xml").body(body);
        }
        let (status, answer) = send(req, "Route 53").await?;
        if !status.is_success() {
            anyhow::bail!("Route 53 refused to {what}: {}", said(&aws_error(&answer), &[s.secret.as_str(), s.token.as_str()]));
        }
        s3_proto::xml::parse(&answer).map_err(|_| anyhow::anyhow!("Route 53's answer isn't XML"))
    }
}

/// SigV4 for one request (s3-proto's, for `service`): what to send with it. The session's token
/// is signed too.
fn aws_headers(method: &str, url: &url::Url, body: &[u8], s: &AwsSession, service: &str, now_s: i64) -> Vec<(&'static str, String)> {
    use s3_proto::sigv4;
    let amz_date = s3_proto::time::amz_date(now_s);
    let host = match url.port() {
        Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_string(),
    };
    let hash = hex::encode(Sha256::digest(body));
    // Sorted, as the canonical request lists them.
    let headers = [("host", host.as_str()), ("x-amz-date", amz_date.as_str()), ("x-amz-security-token", s.token.as_str())];
    let signed = sigv4::Signed {
        credential: sigv4::Credential { access_key: s.key.clone(), date: amz_date[..8].to_string(), region: AWS_REGION.into(), service: service.into() },
        signed_headers: headers.iter().map(|(k, _)| k.to_string()).collect(),
        signature: String::new(),
        amz_date: amz_date.clone(),
        timestamp: now_s,
        payload: sigv4::Payload::Sha256(hash),
        presigned_expires: None,
    };
    let req = sigv4::Request { method, path: url.path(), query: url.query().unwrap_or_default(), headers: &headers };
    let scope = signed.credential.scope();
    let signature = sigv4::sign(&sigv4::signing_key(&s.secret, &signed.credential.date, AWS_REGION, service), &sigv4::string_to_sign(&amz_date, &scope, &sigv4::canonical_request(&req, &signed)));
    vec![("authorization", format!("{} Credential={}/{scope}, SignedHeaders={}, Signature={signature}", sigv4::ALGORITHM, s.key, signed.signed_headers.join(";"))), ("x-amz-date", amz_date), ("x-amz-security-token", s.token.clone())]
}

/// Why AWS refused, from its XML (`ErrorResponse/Error`, or Route 53's `InvalidChangeBatch`).
fn aws_error(body: &[u8]) -> String {
    let Ok(root) = s3_proto::xml::parse(body) else { return String::new() };
    if let Some(e) = root.child("Error") {
        return format!("{}: {}", e.text_of("Code").unwrap_or("error"), e.text_of("Message").unwrap_or_default());
    }
    match root.child("Messages") {
        Some(m) => m.all("Message").map(|m| m.text.as_str()).collect::<Vec<_>>().join("; "),
        None => root.text_of("Message").unwrap_or_default().to_string(),
    }
}

/// A name as Route 53 lists it (`\052` for `*`, a trailing dot), plain.
fn listed_name(n: &str) -> String {
    let b = n.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        if b[i] == b'\\' && i + 4 <= b.len() && b[i + 1] <= b'3' && b[i + 1..i + 4].iter().all(|d| (b'0'..=b'7').contains(d)) {
            out.push(((b[i + 1] - b'0') << 6) | ((b[i + 2] - b'0') << 3) | (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).trim_end_matches('.').to_ascii_lowercase()
}

/// A listed record set as XML again: a `DELETE` names it exactly as Route 53 holds it (an alias's
/// target, a routing policy's fields).
fn record_set_xml(n: &Node, out: &mut String) {
    out.push_str(&format!("<{}>", n.name));
    if n.children.is_empty() {
        out.push_str(&s3_proto::xml::escape(&n.text));
    }
    for c in &n.children {
        record_set_xml(c, out);
    }
    out.push_str(&format!("</{}>", n.name));
}

/// A plain record set of `values`.
fn record_set(name: &str, kind: &str, ttl: u64, values: &[String]) -> String {
    let values: String = values.iter().map(|v| format!("<ResourceRecord><Value>{}</Value></ResourceRecord>", s3_proto::xml::escape(v))).collect();
    format!("<ResourceRecordSet><Name>{}.</Name><Type>{kind}</Type><TTL>{ttl}</TTL><ResourceRecords>{values}</ResourceRecords></ResourceRecordSet>", s3_proto::xml::escape(name))
}

/// `ChangeResourceRecordSets`' body: `(action, record set)` each, applied together or not at all.
fn change_batch(changes: &[(&str, String)]) -> String {
    let changes: String = changes.iter().map(|(action, set)| format!("<Change><Action>{action}</Action>{set}</Change>")).collect();
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><ChangeResourceRecordSetsRequest xmlns=\"https://route53.amazonaws.com/doc/2013-04-01/\"><ChangeBatch><Comment>roll apps: this domain's records</Comment><Changes>{changes}</Changes></ChangeBatch></ChangeResourceRecordSetsRequest>")
}

/// A record set's values (none for an alias).
fn values(set: &Node) -> Vec<String> {
    set.child("ResourceRecords").into_iter().flat_map(|r| r.all("ResourceRecord")).filter_map(|r| r.text_of("Value")).map(str::to_string).collect()
}

#[async_trait]
impl DnsWriter for Route53 {
    async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(matches!(kind, "CNAME" | "TXT"), "only CNAME and TXT records");
        let s = self.session.get_or_try_init(|| self.assume(token)).await?;
        let base = format!("{}/2013-04-01/hostedzone/{}/rrset", self.api, self.zone);
        // Names are DNS names (checked when the domain was added): nothing in them needs escaping.
        let listed = self.call(s, reqwest::Method::GET, &format!("{base}?name={name}.&maxitems=100"), None, &format!("list {name}'s records")).await?;
        let sets: Vec<&Node> = listed.child("ResourceRecordSets").into_iter().flat_map(|l| l.all("ResourceRecordSet")).filter(|r| r.text_of("Name").is_some_and(|n| listed_name(n) == name)).collect();
        let mut changes: Vec<(&str, String)> = Vec::new();
        if kind == "TXT" {
            // The name's other values stay: roll's is added beside them.
            let old = sets.iter().copied().find(|r| r.text_of("Type") == Some("TXT") && r.child("SetIdentifier").is_none());
            let mut all = old.map(values).unwrap_or_default();
            if all.contains(&txt(content)) {
                return Ok(Vec::new());
            }
            all.push(txt(content));
            changes.push(("UPSERT", record_set(name, "TXT", old.and_then(|r| r.text_of("TTL")).and_then(|t| t.parse().ok()).unwrap_or(TTL), &all)));
        } else {
            if sets.iter().any(|r| r.text_of("Type") == Some("SOA")) {
                return Err(apex(name, "Route 53"));
            }
            // What a CNAME can't stand beside: the name's addresses, the old host's usually (an
            // alias to a load balancer or a distribution as often as plain values).
            let others: Vec<&Node> = sets.iter().copied().filter(|r| matches!(r.text_of("Type"), Some("A" | "AAAA"))).collect();
            if !others.is_empty() && !replace {
                return Ok(others
                    .iter()
                    .flat_map(|r| {
                        let kind = r.text_of("Type").unwrap_or_default();
                        match r.child("AliasTarget").and_then(|a| a.text_of("DNSName")) {
                            Some(to) => vec![format!("{kind} alias {}", said(to, &[]))],
                            None => values(r).iter().map(|v| format!("{kind} {}", said(v, &[]))).collect(),
                        }
                    })
                    .collect());
            }
            for r in others {
                let mut set = String::new();
                record_set_xml(r, &mut set);
                changes.push(("DELETE", set));
            }
            changes.push(("UPSERT", record_set(name, "CNAME", TTL, &[content.to_string()])));
        }
        self.call(s, reqwest::Method::POST, &format!("{base}/"), Some(change_batch(&changes)), &format!("write {kind} {name}")).await?;
        Ok(Vec::new())
    }

    fn api(&self) -> &'static str {
        "https://route53.amazonaws.com"
    }
}

/// Cloud DNS, keyless, through workload identity federation: roll's issuer token (its `aud`
/// [`DNS_AUDIENCE`], as Route 53's) is exchanged at Google's STS for a federated access token
/// (then, with `service_account`, for that account's), and `changes.create` writes with it. The
/// exchange names the pool's provider (its `audience` parameter: which provider checks the
/// token), and the provider accepts only [`DNS_AUDIENCE`] (`--allowed-audiences`) and only this
/// environment's subject (an attribute condition: roll's issuer is every tenant's). The subject's
/// principal (`principal://…/subject/…`, never the pool or a `principalSet`), or the service
/// account, holds `roles/dns.admin` on the zone. A principal there is its pool and subject,
/// whatever the provider: a pool the app's instances also log in through gives them the zone too,
/// so DNS gets a pool of its own.
pub struct CloudDns {
    http: reqwest::Client,
    apis: DnsApis,
    provider: String,
    project: String,
    zone: String,
    service_account: Option<String>,
    access: tokio::sync::OnceCell<String>,
}

impl CloudDns {
    pub fn new(http: reqwest::Client, apis: &DnsApis, provider: &str, project: &str, zone: &str, service_account: Option<&str>) -> CloudDns {
        let trim = |s: &str| s.trim_end_matches('/').to_string();
        let apis = DnsApis { google_sts: trim(&apis.google_sts), google_iam: trim(&apis.google_iam), cloud_dns: trim(&apis.cloud_dns), ..apis.clone() };
        CloudDns { http, apis, provider: provider.to_string(), project: project.to_string(), zone: zone.to_string(), service_account: service_account.map(str::to_string), access: tokio::sync::OnceCell::new() }
    }

    async fn access(&self, jwt: &str) -> anyhow::Result<String> {
        let ask = json!({
            "grantType": "urn:ietf:params:oauth:grant-type:token-exchange",
            "audience": format!("//iam.googleapis.com/{}", self.provider),
            "scope": "https://www.googleapis.com/auth/cloud-platform",
            "requestedTokenType": "urn:ietf:params:oauth:token-type:access_token",
            "subjectTokenType": "urn:ietf:params:oauth:token-type:jwt",
            "subjectToken": jwt,
        });
        let trust = "its provider trusts roll's issuer, allows the audience roll-apps-dns and maps this environment's subject";
        let v = google(self.http.post(format!("{}/v1/token", self.apis.google_sts)).json(&ask), "Google's token exchange", &[jwt]).await.map_err(|e| anyhow::anyhow!("{e:#} ({trust})"))?;
        let federated = v["access_token"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| anyhow::anyhow!("Google's token exchange answered no access token"))?.to_string();
        let Some(account) = &self.service_account else { return Ok(federated) };
        let ask = json!({ "scope": ["https://www.googleapis.com/auth/ndev.clouddns.readwrite"], "lifetime": "300s" });
        let v = google(self.http.post(format!("{}/v1/projects/-/serviceAccounts/{account}:generateAccessToken", self.apis.google_iam)).bearer_auth(&federated).json(&ask), &format!("acting as {account}"), &[federated.as_str()]).await?;
        Ok(v["accessToken"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| anyhow::anyhow!("Google answered no access token for {account}"))?.to_string())
    }
}

/// One call to a Google API: its JSON, or why it refused (`error.message`, or OAuth's
/// `error_description`).
async fn google(req: reqwest::RequestBuilder, what: &str, secrets: &[&str]) -> anyhow::Result<Value> {
    let (status, body) = send(req, what).await?;
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        let why = v.pointer("/error/message").or_else(|| v.get("error_description")).or_else(|| v.get("error")).and_then(Value::as_str).unwrap_or_default();
        anyhow::bail!("{what}: {status}: {}", said(why, secrets));
    }
    Ok(v)
}

#[async_trait]
impl DnsWriter for CloudDns {
    async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(matches!(kind, "CNAME" | "TXT"), "only CNAME and TXT records");
        let access = self.access.get_or_try_init(|| self.access(token)).await?;
        let base = format!("{}/dns/v1/projects/{}/managedZones/{}", self.apis.cloud_dns, self.project, self.zone);
        let fqdn = format!("{name}.");
        let listed = google(self.http.get(format!("{base}/rrsets?name={fqdn}&maxResults=100")).bearer_auth(access), &format!("Cloud DNS: list {name}'s records"), &[access.as_str()]).await?;
        let sets: Vec<&Value> = listed["rrsets"].as_array().into_iter().flatten().filter(|r| r["name"].as_str().is_some_and(|n| n.trim_end_matches('.').eq_ignore_ascii_case(name))).collect();
        let of = |k: &str| sets.iter().copied().find(|r| r["type"] == k);
        // A deletion names the set exactly as Cloud DNS holds it; both go in one change.
        let (mut additions, mut deletions): (Vec<Value>, Vec<Value>) = (Vec::new(), Vec::new());
        if kind == "TXT" {
            // The name's other values stay: roll's is added beside them.
            let old = of("TXT");
            let (mut all, quoted): (Vec<Value>, String) = (old.and_then(|r| r["rrdatas"].as_array().cloned()).unwrap_or_default(), txt(content));
            if all.iter().any(|v| v.as_str() == Some(quoted.as_str())) {
                return Ok(Vec::new());
            }
            all.push(json!(quoted));
            deletions.extend(old.cloned());
            additions.push(json!({ "name": fqdn, "type": "TXT", "ttl": old.and_then(|r| r["ttl"].as_u64()).unwrap_or(TTL), "rrdatas": all }));
        } else {
            if of("SOA").is_some() {
                return Err(apex(name, "Cloud DNS"));
            }
            let target = json!([format!("{}.", content.trim_end_matches('.'))]);
            let old = of("CNAME");
            if old.is_some_and(|r| r["rrdatas"] == target) {
                return Ok(Vec::new());
            }
            let others: Vec<&Value> = sets.iter().copied().filter(|r| matches!(r["type"].as_str(), Some("A" | "AAAA"))).collect();
            if !others.is_empty() && !replace {
                return Ok(others
                    .iter()
                    .flat_map(|r| {
                        let kind = r["type"].as_str().unwrap_or_default();
                        match r["rrdatas"].as_array().filter(|a| !a.is_empty()) {
                            Some(a) => a.iter().map(|v| format!("{kind} {}", said(v.as_str().unwrap_or_default(), &[]))).collect(),
                            None => vec![format!("{kind} (a routing policy)")],
                        }
                    })
                    .collect());
            }
            deletions.extend(others.into_iter().chain(old).cloned());
            additions.push(json!({ "name": fqdn, "type": "CNAME", "ttl": TTL, "rrdatas": target }));
        }
        google(self.http.post(format!("{base}/changes")).bearer_auth(access).json(&json!({ "additions": additions, "deletions": deletions })), &format!("Cloud DNS: write {kind} {name}"), &[access.as_str()]).await?;
        Ok(Vec::new())
    }

    fn api(&self) -> &'static str {
        "https://dns.googleapis.com"
    }
}

/// DigitalOcean's DNS with the customer's API token (`put_record`'s `token`, from their `roll://`
/// reference): the domain is the account's that holds the name. Its API changes one record a
/// call, so `replace` (the name's addresses deleted, then the CNAME written) isn't one change as
/// it is at Route 53 and Cloud DNS: nothing is deleted while anything else is in the CNAME's way,
/// and a call that fails after a delete says what it deleted.
pub struct DigitalOcean {
    http: reqwest::Client,
    api: String,
    zone: tokio::sync::OnceCell<String>,
}

impl DigitalOcean {
    /// The one host the token goes to.
    pub const API: &'static str = "https://api.digitalocean.com";

    pub fn new(http: reqwest::Client, apis: &DnsApis) -> DigitalOcean {
        DigitalOcean { http, api: apis.digitalocean.trim_end_matches('/').to_string(), zone: tokio::sync::OnceCell::new() }
    }

    /// One call's JSON, or DigitalOcean's `message`.
    async fn call(&self, token: &str, req: reqwest::RequestBuilder, what: &str) -> anyhow::Result<(reqwest::StatusCode, Value)> {
        let (status, body) = send(req.bearer_auth(token), "DigitalOcean").await?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
            anyhow::bail!("DigitalOcean refused to {what}: {status}: {}", said(v["message"].as_str().unwrap_or_default(), &[token]));
        }
        Ok((status, v))
    }

    /// Make or change one record of `name`'s.
    async fn write(&self, token: &str, req: reqwest::RequestBuilder, record: Value, name: &str) -> anyhow::Result<Vec<String>> {
        let (status, _) = self.call(token, req.json(&record), &format!("write {name}'s {} record", record["type"].as_str().unwrap_or_default())).await?;
        anyhow::ensure!(status.is_success(), "DigitalOcean: {name}'s record went while it was written");
        Ok(Vec::new())
    }

    /// The account's domain that holds `name`: the longest of the name's own suffixes that is one
    /// (a lookup each, so nothing is paged through).
    async fn find_zone(&self, token: &str, name: &str) -> anyhow::Result<String> {
        let labels: Vec<&str> = name.split('.').collect();
        for from in (0..labels.len().saturating_sub(1)).take(8) {
            let candidate = labels[from..].join(".");
            if candidate.starts_with('_') {
                continue;
            }
            if self.call(token, self.http.get(format!("{}/v2/domains/{candidate}", self.api)), &format!("look {candidate} up")).await?.0.is_success() {
                return Ok(candidate);
            }
        }
        anyhow::bail!("DigitalOcean: no domain for {name} (does the token see it?)")
    }
}

#[async_trait]
impl DnsWriter for DigitalOcean {
    async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(matches!(kind, "CNAME" | "TXT"), "only CNAME and TXT records");
        anyhow::ensure!(!token.trim().is_empty(), "the secret holding the DigitalOcean token is empty");
        let zone = self.zone.get_or_try_init(|| self.find_zone(token, name)).await?;
        // A record's name there is what's left of it before the domain (`@` at its apex).
        let relative = match name.strip_suffix(zone.as_str()).map(|r| r.strip_suffix('.')) {
            Some(Some(r)) => r.to_string(),
            Some(None) if name == zone => "@".to_string(),
            _ => anyhow::bail!("DigitalOcean: {name} isn't under {zone}"),
        };
        let base = format!("{}/v2/domains/{zone}/records", self.api);
        // Names are DNS names (checked when the domain was added): nothing in them needs escaping.
        let (found, listed) = self.call(token, self.http.get(format!("{base}?name={name}&per_page=200")), &format!("list {name}'s records")).await?;
        anyhow::ensure!(found.is_success(), "DigitalOcean: no records of {zone}");
        let all: Vec<&Value> = listed["domain_records"].as_array().into_iter().flatten().filter(|r| r["name"].as_str() == Some(&relative)).collect();
        if kind == "TXT" {
            // The name's other values stay: roll's is a record of its own beside them.
            if all.iter().any(|r| r["type"] == "TXT" && r["data"].as_str() == Some(content)) {
                return Ok(Vec::new());
            }
            return self.write(token, self.http.post(&base), json!({ "type": "TXT", "name": relative, "data": content, "ttl": TTL }), name).await;
        }
        if name == zone {
            return Err(apex(name, "DigitalOcean"));
        }
        let shown = |r: &Value| format!("{} {}", r["type"].as_str().unwrap_or_default(), said(r["data"].as_str().unwrap_or_default(), &[]));
        // A CNAME stands beside nothing. roll deletes only the name's addresses (its old host),
        // so anything else there (mail's MX, a TXT) refuses the call before a record is touched:
        // deleting the addresses for a CNAME that then can't be written would only take the name
        // down.
        let foreign: Vec<String> = all.iter().filter(|r| !matches!(r["type"].as_str(), Some("A" | "AAAA" | "CNAME"))).map(|r| shown(r)).collect();
        anyhow::ensure!(foreign.is_empty(), "{name} also holds {} at DigitalOcean, which a CNAME can't stand beside: roll only replaces a name's A and AAAA records, so nothing was changed. Move those to another name or remove them there, then ask again", foreign.join(", "));
        let others: Vec<&Value> = all.iter().copied().filter(|r| matches!(r["type"].as_str(), Some("A" | "AAAA"))).collect();
        if !others.is_empty() && !replace {
            return Ok(others.iter().map(|r| shown(r)).collect());
        }
        // One record a call there, so not one change: what's gone when a later call fails is said,
        // for the person to put back.
        let mut deleted: Vec<String> = Vec::new();
        let gone = |deleted: &[String], e: anyhow::Error| match deleted {
            [] => e,
            _ => anyhow::anyhow!("{e:#}. Before that, roll deleted {name}'s {} at DigitalOcean, and its CNAME isn't written: add them back there to restore the name, or ask again", deleted.join(", ")),
        };
        for r in &others {
            let Some(id) = r["id"].as_u64() else { continue };
            match self.call(token, self.http.delete(format!("{base}/{id}")), &format!("delete {name}'s address")).await {
                // Already gone (a 404) isn't roll's delete.
                Ok((status, _)) if status.is_success() => deleted.push(shown(r)),
                Ok(_) => {}
                Err(e) => return Err(gone(&deleted, e)),
            }
        }
        // A CNAME's target there is relative to the domain unless it ends in a dot.
        let body = json!({ "type": "CNAME", "name": relative, "data": format!("{}.", content.trim_end_matches('.')), "ttl": TTL });
        let wrote = match all.iter().find(|r| r["type"] == "CNAME").and_then(|r| r["id"].as_u64()) {
            Some(id) => self.write(token, self.http.put(format!("{base}/{id}")), body, name).await,
            None => self.write(token, self.http.post(&base), body, name).await,
        };
        wrote.map_err(|e| gone(&deleted, e))
    }

    fn api(&self) -> &'static str {
        Self::API
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configure_body_names_one_provider_and_only_its_fields() {
        let at = |b: Value| Ask::parse(&b).map(|a| a.at);
        assert_eq!(at(json!({"cloudflare_token": "roll://production/CF"})).unwrap(), At::Cloudflare { token: "roll://production/CF".into() }, "cloudflare when none is named");
        let role = "arn:aws:iam::123456789012:role/dns/roll-apps";
        assert_eq!(at(json!({"provider": "route53", "role_arn": role, "hosted_zone_id": "/hostedzone/Z0123ABC"})).unwrap(), At::Route53 { role_arn: role.into(), zone: "Z0123ABC".into() });
        let pool = "projects/1234/locations/global/workloadIdentityPools/roll/providers/roll-apps";
        let google = json!({"provider": "clouddns", "workload_identity_provider": format!("//iam.googleapis.com/{pool}"), "project": "acme-prod", "managed_zone": "acme-dev", "service_account": "dns@acme-prod.iam.gserviceaccount.com"});
        assert_eq!(at(google).unwrap(), At::CloudDns { provider: pool.into(), project: "acme-prod".into(), zone: "acme-dev".into(), service_account: Some("dns@acme-prod.iam.gserviceaccount.com".into()) });
        // Nothing a tenant names can leave its place in a path or name another host.
        for bad in [
            json!({"provider": "route53", "role_arn": role, "hosted_zone_id": "Z1/../../x"}),
            json!({"provider": "route53", "role_arn": "arn:aws:iam::123456789012:user/me", "hosted_zone_id": "Z1"}),
            json!({"provider": "route53", "role_arn": role, "hosted_zone_id": "Z1", "cloudflare_token": "roll://production/CF"}),
            json!({"provider": "clouddns", "workload_identity_provider": "https://evil.example/projects/1/locations/global/workloadIdentityPools/roll/providers/roll", "project": "acme-prod", "managed_zone": "z"}),
            json!({"provider": "clouddns", "workload_identity_provider": pool, "project": "acme-prod/x", "managed_zone": "z"}),
            json!({"provider": "clouddns", "workload_identity_provider": pool, "project": "acme-prod", "managed_zone": "z", "service_account": "dns@evil.example"}),
            json!({"provider": "digitalocean", "digitalocean_token": "dop_v1_secret"}),
            json!({"provider": "gandi"}),
        ] {
            assert!(matches!(Ask::parse(&bad), Err(Error::BadRequest(_))), "{bad}");
        }
    }

    #[test]
    fn a_route_53_change_names_what_it_deletes_exactly() {
        let listed = s3_proto::xml::parse(
            b"<ListResourceRecordSetsResponse><ResourceRecordSets>\
              <ResourceRecordSet><Name>www.acme.dev.</Name><Type>A</Type><AliasTarget><HostedZoneId>Z2FDTNDATAQYW2</HostedZoneId><DNSName>d1.cloudfront.net.</DNSName><EvaluateTargetHealth>false</EvaluateTargetHealth></AliasTarget></ResourceRecordSet>\
              <ResourceRecordSet><Name>\\052.acme.dev.</Name><Type>TXT</Type><TTL>60</TTL><ResourceRecords><ResourceRecord><Value>\"a &amp; b\"</Value></ResourceRecord></ResourceRecords></ResourceRecordSet>\
              </ResourceRecordSets></ListResourceRecordSetsResponse>",
        )
        .unwrap();
        let sets: Vec<&Node> = listed.child("ResourceRecordSets").unwrap().all("ResourceRecordSet").collect();
        assert_eq!((listed_name(sets[0].text_of("Name").unwrap()), listed_name(sets[1].text_of("Name").unwrap())), ("www.acme.dev".to_string(), "*.acme.dev".to_string()));
        assert_eq!(values(sets[1]), ["\"a & b\""]);
        let mut alias = String::new();
        record_set_xml(sets[0], &mut alias);
        let batch = change_batch(&[("DELETE", alias), ("UPSERT", record_set("www.acme.dev", "CNAME", TTL, &["web.up.roll.site".into()]))]);
        assert!(batch.contains("<Change><Action>DELETE</Action><ResourceRecordSet><Name>www.acme.dev.</Name><Type>A</Type><AliasTarget><HostedZoneId>Z2FDTNDATAQYW2</HostedZoneId><DNSName>d1.cloudfront.net.</DNSName><EvaluateTargetHealth>false</EvaluateTargetHealth></AliasTarget></ResourceRecordSet></Change>"), "{batch}");
        assert!(batch.contains("<Change><Action>UPSERT</Action><ResourceRecordSet><Name>www.acme.dev.</Name><Type>CNAME</Type><TTL>300</TTL><ResourceRecords><ResourceRecord><Value>web.up.roll.site</Value></ResourceRecord></ResourceRecords></ResourceRecordSet></Change>"), "{batch}");
        assert_eq!(said("token eyJhbGciOi was refused", &["eyJhbGciOi"]), "token … was refused");
    }
}
