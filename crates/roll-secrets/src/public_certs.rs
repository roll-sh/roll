//! Publicly trusted certificates (docs/secrets.md, "Publicly trusted certificates"): a project
//! registers a certificate from a public ACME CA (Let's Encrypt, ZeroSSL, Google Trust Services),
//! its names, and a DNS provider credential roll proves them with (dns-01). Keys link to it as a
//! `managed` link kind (`public_cert`), and get its certificate, key and chain.
//!
//! - The order is slow (DNS has to spread, the CA checks), so it never runs in a request: the
//!   background job ([`Secrets::sweep_public_certs`]) claims a due registration in a write (one node
//!   orders), orders through rolld's [`PublicCa`] outside any transaction, and keeps the result
//!   sealed in the registration's row. Linking a key takes that stored certificate.
//! - Renewing is the registration's: `rotate_days` after it was issued (at most the certificate's
//!   lifetime less 14 days, half of it below 28 days), or at once when asked. Every key linked to
//!   it then rotates through the managed-link path (`rotation.succeeded`, a new version, syncs); a
//!   renewal that fails is `rotation.failed` on each of them, and health's `rotation_failing`.
//! - A leak of a linked key's private key revokes its certificate at the CA at once
//!   (`keyCompromise`, through the project's account), then renews; `…/revoke` does the same by
//!   hand. The certificate a renewal replaced stays sealed on the registration (`previous_*`) until
//!   it ends, so it can still be revoked. Asking happens in a write; the CA is asked outside it,
//!   claimed by one node; a revocation the CA didn't take yet is retried by the job, and is
//!   health's `revoke_failing` meanwhile.
//! - Renewals people (and tools) ask for, and leaks', are capped per registration: one an hour,
//!   three a week, so a loop (or a writer reporting each new key) can't spend the CA's limit for
//!   the names (Let's Encrypt: 5 per exact set a week). The week's first leak renewal comes at
//!   once whatever the count; a leak held by the cap revokes nothing ([`leak_renewal_held`]).
//! - The ACME account is one per project and directory, made on the first order (with the
//!   registration's External Account Binding where the CA asks for one), and kept sealed. Neither it,
//!   the DNS credential, the EAB key nor the certificate's private key is ever answered, logged or
//!   audited: the private key reaches people only through the linked keys' own reveal routes.

use crate::access::{Action, Caller, Scope};
use crate::caller::{Registration, replace_registration_credential};
use crate::crypto::{Dek, Keyring};
use crate::links::{Field, Issued, Link, LinkProvider, Mode};
use crate::{Error, Result, Secrets, Value, audit, names};
use base64::Engine as _;
use code_sql::{Db, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS public_certs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    directory TEXT NOT NULL,
    domains TEXT NOT NULL,
    dns_provider TEXT NOT NULL,
    dns_credential BLOB NOT NULL,
    eab_kid TEXT,
    eab_key BLOB,
    rotate_days INTEGER,
    certificate BLOB,
    serial TEXT,
    not_before INTEGER,
    not_after INTEGER,
    issued_at INTEGER,
    -- How many renewals were asked for (a count: `renew_served` is the last one an order
    -- brought, so one is pending while it's ahead).
    renew_requested INTEGER NOT NULL DEFAULT 0,
    claimed_until INTEGER,
    last_error TEXT,
    failed_at INTEGER,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    previous_certificate BLOB,
    previous_serial TEXT,
    previous_not_after INTEGER,
    asked_renewals TEXT,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS public_cert_accounts (
    project_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    credentials BLOB NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, directory)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS public_cert_revocations (
    cert_id TEXT NOT NULL,
    serial TEXT NOT NULL,
    project_id TEXT NOT NULL,
    directory TEXT NOT NULL,
    certificate BLOB NOT NULL,
    not_after INTEGER NOT NULL,
    reason TEXT NOT NULL,
    asked_by TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    revoked_at INTEGER,
    claimed_until INTEGER,
    last_error TEXT,
    failed_at INTEGER,
    PRIMARY KEY (cert_id, serial)
) WITHOUT ROWID;
";

/// The Route 53 record sets (and RFC 2136 names) orders hold (zone and name), made after lib.rs drops the table they
/// were by name alone in (claims last minutes: none worth keeping goes).
pub(crate) const DNS_CLAIMS: &str = "
CREATE TABLE IF NOT EXISTS public_cert_dns_claims (
    zone TEXT NOT NULL,
    name TEXT NOT NULL,
    holder TEXT NOT NULL,
    until INTEGER NOT NULL,
    PRIMARY KEY (zone, name)
) WITHOUT ROWID;";

/// The columns a registration gained after it shipped (lib.rs adds them to an older table). The
/// sweep's marks: `rolled_serial`, the serial every linked key was rolled to; `rolled_at`, when (or
/// until when a node holds it); `linked_at`, when a key last took the certificate.
pub(crate) const ADDED: &[(&str, &str)] = &[
    ("previous_certificate", "BLOB"),
    ("previous_serial", "TEXT"),
    ("previous_not_after", "INTEGER"),
    ("asked_renewals", "TEXT"),
    ("rolled_serial", "TEXT"),
    ("rolled_at", "INTEGER"),
    ("linked_at", "INTEGER"),
    ("aws_role", "TEXT"),
    ("dns_held_since", "INTEGER"),
    // RFC 2136's server, zone and TSIG key name and algorithm (JSON: `Rfc2136Target`).
    ("dns_target", "TEXT"),
    // The last renewal asked for (`renew_requested`'s count) an order brought: asks after it stay
    // pending whatever the order did.
    ("renew_served", "INTEGER"),
    // When the schedule renews it (set at issue, cleared when rotate_days changes): only narrows
    // the job's read, `Row::due_at` decides.
    ("renew_at", "INTEGER"),
];

/// Indexes on the columns above (made after lib.rs adds them).
pub(crate) const INDEXES: &str = "
CREATE INDEX IF NOT EXISTS public_certs_previous_end ON public_certs (previous_not_after) WHERE previous_not_after IS NOT NULL;";

pub(crate) const KIND: &str = "public_cert";

/// The label of a DNS credential's check (its AWS session: `roll-public-cert-check`, which a
/// certificate role's `sts:RoleSessionName` condition takes, as it does the orders'
/// `roll-public-cert-<id>`; a role's own check uses it too, aws.rs).
pub(crate) const CHECK_LABEL: &str = "public-cert-check";

/// The public CAs roll orders from without the operator naming them (`ROLL_SECRETS_ACME_ALLOW`
/// adds others).
pub const PUBLIC_CAS: &[&str] = &[
    "https://acme-v02.api.letsencrypt.org/directory",
    "https://acme-staging-v02.api.letsencrypt.org/directory",
    "https://acme.zerossl.com/v2/DV90",
    "https://dv.acme-v02.api.pki.goog/directory",
    "https://dv.acme-v02.test-api.pki.goog/directory",
];

/// The most names one certificate holds (Let's Encrypt's limit).
const MAX_NAMES: usize = 100;
/// How long a node holds an order it claimed: past it, another node may take it over.
const CLAIM_MS: i64 = 15 * 60_000;
/// How long a failed order waits before it's tried again (unless asked sooner).
pub(crate) const RETRY_MS: i64 = 60 * 60_000;
/// How long another order may hold a registration's Route 53 record sets (or RFC 2136 names)
/// before that's the registration's problem (`last_error`): an order holds them for minutes.
const HELD_PROBLEM_MS: i64 = 60 * 60_000;
/// How long a node holds rolling a registration's keys to its certificate.
const ROLL_HOLD_MS: i64 = 2 * 60_000;
/// How long after a key took a registration's certificate its keys are looked at again: a key
/// linked as a renewal came in may hold the certificate before it.
const LINK_GRACE_MS: i64 = 2 * 60_000;
/// How often a registration whose keys were all rolled is looked at again anyway.
const RECHECK_MS: i64 = 15 * 60_000;

/// A key linked to a registration: (environment, path, key, link state).
type LinkedKey = (String, String, String, Option<String>);
/// Who orders, renews and rotates the linked keys (the scheduled rotations' principal).
const JOB: &str = "roll:rotation";
/// The margin health's `expiring` warns in: a renewal comes before it.
const MARGIN_DAYS: u64 = crate::insights::EXPIRING_DAYS as u64;
const HOUR_MS: i64 = 3_600_000;
const WEEK_MS: i64 = 7 * 86_400_000;
/// Renewals asked for (leaks' too) a registration may have in a week.
const WEEKLY_RENEWALS: usize = 3;
/// How long a revocation the CA didn't take waits before the job asks again.
pub(crate) const REVOKE_RETRY_MS: i64 = 5 * 60_000;

/// Why a certificate is revoked (RFC 5280's reasons a subscriber may give; Let's Encrypt takes
/// these five).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum RevokeReason {
    #[default]
    Unspecified,
    /// Its private key was exposed: a leak's revocation. Let's Encrypt also refuses that key for
    /// later certificates.
    KeyCompromise,
    AffiliationChanged,
    Superseded,
    CessationOfOperation,
}

impl RevokeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RevokeReason::Unspecified => "unspecified",
            RevokeReason::KeyCompromise => "keyCompromise",
            RevokeReason::AffiliationChanged => "affiliationChanged",
            RevokeReason::Superseded => "superseded",
            RevokeReason::CessationOfOperation => "cessationOfOperation",
        }
    }

    fn parse(s: &str) -> Option<RevokeReason> {
        serde_json::from_value(Json::String(s.to_string())).ok()
    }

    /// RFC 5280's CRLReason code.
    pub fn code(self) -> u8 {
        match self {
            RevokeReason::Unspecified => 0,
            RevokeReason::KeyCompromise => 1,
            RevokeReason::AffiliationChanged => 3,
            RevokeReason::Superseded => 4,
            RevokeReason::CessationOfOperation => 5,
        }
    }
}

/// How the names are proven: a DNS provider roll writes `_acme-challenge` TXT records with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DnsProvider {
    /// Cloudflare's API, with a token that may edit DNS in the names' zones.
    Cloudflare,
    /// Amazon Route 53, as one of the project's AWS roles (`aws_role`: no key stored) or with an
    /// access key (`ACCESS_KEY_ID:SECRET_ACCESS_KEY`).
    Route53,
    /// RFC 2136 DNS UPDATE signed with a TSIG key (BIND, Knot, PowerDNS, Windows DNS): the server
    /// and zone in `rfc2136` ([`Rfc2136Target`]), the key's secret (base64) the credential.
    Rfc2136,
}

impl DnsProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            DnsProvider::Cloudflare => "cloudflare",
            DnsProvider::Route53 => "route53",
            DnsProvider::Rfc2136 => "rfc2136",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<DnsProvider> {
        match s {
            "cloudflare" => Some(DnsProvider::Cloudflare),
            "route53" => Some(DnsProvider::Route53),
            "rfc2136" => Some(DnsProvider::Rfc2136),
            _ => None,
        }
    }

    /// Whether it can prove a wildcard (dns-01 can; an http-01 solver couldn't).
    fn wildcards(self) -> bool {
        match self {
            DnsProvider::Cloudflare | DnsProvider::Route53 | DnsProvider::Rfc2136 => true,
        }
    }

    /// Whether an order holds its records in `public_cert_dns_claims` ([`Secrets::claim_records`]).
    fn claims(self) -> bool {
        matches!(self, DnsProvider::Route53 | DnsProvider::Rfc2136)
    }
}

/// The TSIG algorithms RFC 2136 registrations take (roll-dns-update's).
pub const RFC2136_ALGORITHMS: &[&str] = &["hmac-sha256", "hmac-sha512"];

/// Where RFC 2136 writes a registration's records: the server (`host:port`, port 53 unless
/// given; a tenant's choice, so rolld dials public addresses only), the zone every name is in, and
/// the TSIG key's name and algorithm (`hmac-sha256` unless given). The key's secret is the
/// registration's sealed `dns_credential`, never here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rfc2136Target {
    pub server: String,
    pub zone: String,
    pub key_name: String,
    #[serde(default = "default_algorithm")]
    pub algorithm: String,
}

fn default_algorithm() -> String {
    RFC2136_ALGORITHMS[0].to_string()
}

/// `s` as a DNS name: lowercased, no trailing dot, labels of letters, digits, `-` and `_`.
fn dns_name(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches('.').to_ascii_lowercase();
    let ok = !s.is_empty() && s.len() <= 253 && s.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    ok.then_some(s)
}

impl Rfc2136Target {
    /// Checked and in one spelling: `server` as `host:port` (`[v6]:port`), names lowercased.
    fn checked(&self) -> Result<Rfc2136Target> {
        let server = self.server.trim();
        let bad = || Error::BadRequest(format!("rfc2136.server is the DNS server's host and port (ns1.example.com:53, 203.0.113.53, [2001:db8::53]:53), not {server:?}"));
        let (host, port) = match server.strip_prefix('[') {
            Some(rest) => {
                let (h, after) = rest.split_once(']').ok_or_else(bad)?;
                let ip: std::net::Ipv6Addr = h.parse().map_err(|_| bad())?;
                (format!("[{ip}]"), if after.is_empty() { None } else { Some(after.strip_prefix(':').ok_or_else(bad)?) })
            }
            None => match server.parse::<std::net::Ipv6Addr>() {
                Ok(ip) => (format!("[{ip}]"), None),
                Err(_) => {
                    let (h, p) = server.split_once(':').map_or((server, None), |(h, p)| (h, Some(p)));
                    (dns_name(h).ok_or_else(bad)?, p)
                }
            },
        };
        let port: u16 = match port {
            None => 53,
            Some(p) => p.parse().ok().filter(|p| *p != 0).ok_or_else(bad)?,
        };
        let zone = dns_name(&self.zone).ok_or_else(|| Error::BadRequest(format!("rfc2136.zone is the zone the names are in (like example.com), not {:?}", self.zone)))?;
        let key_name = dns_name(&self.key_name).ok_or_else(|| Error::BadRequest(format!("rfc2136.key_name is the TSIG key's name as the server has it (like roll-acme), not {:?}", self.key_name)))?;
        let algorithm = self.algorithm.trim().trim_end_matches('.').to_ascii_lowercase();
        if !RFC2136_ALGORITHMS.contains(&algorithm.as_str()) {
            return Err(Error::BadRequest(format!("rfc2136.algorithm is {}, not {:?}", RFC2136_ALGORITHMS.join(" or "), self.algorithm)));
        }
        Ok(Rfc2136Target { server: format!("{host}:{port}"), zone, key_name, algorithm })
    }
}

/// Every name (a wildcard's base) is the zone or under it, so its `_acme-challenge` record is too.
fn in_zone(domains: &[String], zone: &str) -> Result<()> {
    let under = format!(".{zone}");
    match domains.iter().map(|d| d.strip_prefix("*.").unwrap_or(d)).find(|d| *d != zone && !d.ends_with(&under)) {
        Some(d) => Err(Error::BadRequest(format!("{d} isn't in RFC 2136 zone {zone}: a registration's names are all in its zone"))),
        None => Ok(()),
    }
}

/// A restored registration's RFC 2136 target (backup.rs), checked as registering it checks it:
/// one for RFC 2136, none for the others.
pub(crate) fn restored_target(dns: DnsProvider, target: Option<&str>, domains: &[String]) -> Result<Option<Rfc2136Target>> {
    match (dns, target) {
        (DnsProvider::Rfc2136, Some(t)) => {
            let t = serde_json::from_str::<Rfc2136Target>(t).map_err(|_| Error::BadRequest("its RFC 2136 server and zone aren't readable".into()))?.checked()?;
            in_zone(domains, &t.zone)?;
            Ok(Some(t))
        }
        (DnsProvider::Rfc2136, None) => Err(Error::BadRequest("it holds no RFC 2136 server and zone".into())),
        (_, _) => Ok(None),
    }
}

/// A TSIG secret as tsig-keygen prints it: base64 (padded or not), 1 to 1024 bytes.
pub fn tsig_secret(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(s).ok().filter(|k| !k.is_empty() && k.len() <= 1024)
}

/// What rolld's client proves the names with, opened for one check or order.
pub enum DnsCredential {
    /// A Cloudflare API token.
    Cloudflare(Value),
    /// AWS credentials for Route 53: a session of the project's role (with its token), or the
    /// access key the registration holds.
    Route53 { access_key_id: String, secret_access_key: Value, session_token: Option<Value> },
    /// RFC 2136: the server, zone and key ([`Rfc2136Target`], checked), and the key's secret
    /// (base64: [`tsig_secret`] reads it).
    Rfc2136 { target: Rfc2136Target, secret: Value },
}

impl DnsCredential {
    pub fn provider(&self) -> DnsProvider {
        match self {
            DnsCredential::Cloudflare(_) => DnsProvider::Cloudflare,
            DnsCredential::Route53 { .. } => DnsProvider::Route53,
            DnsCredential::Rfc2136 { .. } => DnsProvider::Rfc2136,
        }
    }

    /// What an RFC 2136 order's records are claimed by: the server and the zone (the zone's
    /// names are one server's to write; another server's zone of the same name is another).
    pub fn rfc2136_zone(&self) -> Option<String> {
        match self {
            DnsCredential::Rfc2136 { target, .. } => Some(format!("rfc2136:{}/{}", target.server, target.zone)),
            _ => None,
        }
    }
}

/// The inline session policy of every session a public certificate takes of a project AWS role
/// (STS's `Policy`): whatever else the role may do, the session may only find the zone, read and
/// write `_acme-challenge` TXT records, and wait on the change. Its name is
/// `roll-public-cert-<id>` (`roll-public-cert-check` for a check), which a trust policy's
/// `sts:RoleSessionName` and a permission's `aws:userid` can match (docs/secrets.md, "Publicly
/// trusted certificates").
pub const ROUTE53_SESSION_POLICY: &str = r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":["route53:ListHostedZonesByName","route53:ListResourceRecordSets","route53:GetChange"],"Resource":"*"},{"Effect":"Allow","Action":"route53:ChangeResourceRecordSets","Resource":"*","Condition":{"ForAllValues:StringLike":{"route53:ChangeResourceRecordSetsNormalizedRecordNames":["_acme-challenge.*"]},"ForAllValues:StringEquals":{"route53:ChangeResourceRecordSetsRecordTypes":["TXT"]}}}]}"#;

/// An AWS access key given as `ACCESS_KEY_ID:SECRET_ACCESS_KEY` (an id is letters and digits; a
/// secret has no colon).
fn aws_key(v: &Value) -> Result<DnsCredential> {
    let bad = || Error::BadRequest("a Route 53 dns_credential is an AWS access key as ACCESS_KEY_ID:SECRET_ACCESS_KEY (or give aws_role, one of the project's AWS roles, and store no key)".into());
    let (id, secret) = v.expose().trim().split_once(':').ok_or_else(bad)?;
    if !(16..=128).contains(&id.len()) || !id.chars().all(|c| c.is_ascii_alphanumeric()) || secret.is_empty() || secret.contains(':') || secret.chars().any(char::is_whitespace) {
        return Err(bad());
    }
    Ok(DnsCredential::Route53 { access_key_id: id.to_string(), secret_access_key: Value::new(secret.to_string()), session_token: None })
}

/// What rolld's ACME client is asked for.
pub struct Order<'a> {
    pub directory: &'a str,
    pub names: &'a [String],
    /// The project's account on this CA, as [`Ordered::account`] gave it; `None`: make one.
    pub account: Option<&'a Value>,
    /// External Account Binding for a new account: the key id and the HMAC key (base64url).
    pub eab: Option<(&'a str, &'a Value)>,
    pub dns: &'a DnsCredential,
}

/// A certificate the CA issued.
pub struct Ordered {
    /// PEM: the certificate, then the chain the CA sent with it.
    pub chain: Value,
    /// PEM (PKCS#8).
    pub private_key: Value,
    /// A new account's credentials (opaque to roll secrets, kept sealed); `None` when the order
    /// used the one it was given.
    pub account: Option<Value>,
}

/// What rolld's ACME client is asked to revoke.
pub struct Revoke<'a> {
    pub directory: &'a str,
    /// The project's account on this CA (the one that ordered the certificate).
    pub account: &'a Value,
    /// The certificate (DER).
    pub certificate: &'a [u8],
    pub reason: RevokeReason,
}

/// rolld's ACME client: orders over its guarded client (public addresses, no redirects), proving
/// names through the DNS provider's API.
pub trait PublicCa: Send + Sync {
    /// Whether roll may order from `directory`: [`PUBLIC_CAS`] and the operator's list.
    fn allows(&self, directory: &str) -> bool;
    /// Check the DNS credential before it's kept: it sees each name's zone (read only), or for
    /// RFC 2136 it may write each name's `_acme-challenge` record (a probe value added and
    /// removed: only an update shows that).
    fn check(&self, dns: &DnsCredential, names: &[String]) -> std::result::Result<(), String>;
    /// The hosted zone (its id) each of `records` (`_acme-challenge` names) is written in with
    /// `dns`, in order: what an order's records are claimed by (read only). Not asked for RFC 2136,
    /// whose zone is the registration's ([`DnsCredential::rfc2136_zone`]).
    fn zones(&self, dns: &DnsCredential, records: &[String]) -> std::result::Result<Vec<String>, String>;
    /// Order a certificate (blocks, minutes at most). Errors never hold a credential.
    fn order(&self, order: Order<'_>) -> std::result::Result<Ordered, String>;
    /// Revoke a certificate the account ordered (blocks; one already revoked counts as revoked),
    /// answering the reason the CA took: `unspecified` from a CA that takes `keyCompromise` only
    /// when the certificate's own key signs. Errors never hold a credential.
    fn revoke(&self, revoke: Revoke<'_>) -> std::result::Result<RevokeReason, String>;
}

/// A registration, as listed: never a credential, the EAB key or the certificate's key.
#[derive(Debug, Serialize, PartialEq)]
pub struct PublicCert {
    pub id: String,
    pub name: String,
    pub directory_url: String,
    pub domains: Vec<String>,
    pub dns_provider: DnsProvider,
    /// Route 53 as this project AWS role (no key stored); none: the key it was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aws_role: Option<String>,
    /// RFC 2136's server, zone and key name and algorithm (never the key's secret).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rfc2136: Option<Rfc2136Target>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eab_kid: Option<String>,
    /// As set; none: two thirds of the certificate's lifetime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotate_days: Option<u64>,
    /// `pending` (never issued), `issued`, or `failing` (the last order failed).
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued_at: Option<i64>,
    /// When the next renewal is due (now, if one was asked for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renews_at: Option<i64>,
    /// Renewals asked for (and leaks') in the last 7 days, of the 3 a week the caps allow.
    pub renewals_asked: usize,
    /// While the caps hold a renewal asked for now (one an hour, three a week): when one may come.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renew_after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<i64>,
    /// The certificate the last renewal replaced, kept until it ends so it can still be revoked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_serial: Option<String>,
    /// Revocations of its certificates that haven't ended, newest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub revocations: Vec<Revocation>,
    pub created_at: i64,
    pub created_by: String,
}

/// A certificate roll revoked, or is still asking the CA to.
#[derive(Debug, Serialize, PartialEq)]
pub struct Revocation {
    pub serial: String,
    pub reason: RevokeReason,
    /// `revoked`, or `pending` (the CA hasn't taken it yet: roll asks again every few minutes).
    pub state: &'static str,
    pub asked_at: i64,
    pub asked_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// `POST …/public-certs/{id}/revoke`: which certificate (`current`, the default, or `previous`)
/// and why (default `unspecified`).
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RevokeRequest {
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub reason: Option<RevokeReason>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPublicCert {
    pub name: String,
    pub directory_url: String,
    pub domains: Vec<String>,
    pub dns_provider: String,
    /// Cloudflare's API token, Route 53's `ACCESS_KEY_ID:SECRET_ACCESS_KEY` (none with
    /// `aws_role`), or RFC 2136's TSIG secret (base64).
    #[serde(default)]
    pub dns_credential: Option<Value>,
    /// Route 53 only: the project's AWS role (`…/aws-roles`) roll writes the records as.
    #[serde(default)]
    pub aws_role: Option<String>,
    /// RFC 2136 only (and needed): the server, zone and TSIG key name and algorithm.
    #[serde(default)]
    pub rfc2136: Option<Rfc2136Target>,
    #[serde(default)]
    pub eab_kid: Option<String>,
    #[serde(default)]
    pub eab_hmac_key: Option<Value>,
    #[serde(default)]
    pub rotate_days: Option<u64>,
}

/// `PATCH …/public-certs/{id}`: what's absent stays. New domains or a new credential order a new
/// certificate at once.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicCertChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub domains: Option<Vec<String>>,
    #[serde(default)]
    pub dns_credential: Option<Value>,
    /// Route 53 only: write the records as this project AWS role from now on, instead of a key.
    #[serde(default)]
    pub aws_role: Option<String>,
    /// RFC 2136 only: another server, zone or key (the secret stays unless `dns_credential` comes
    /// too).
    #[serde(default)]
    pub rfc2136: Option<Rfc2136Target>,
    /// `null` goes back to the default.
    #[serde(default, deserialize_with = "some")]
    pub rotate_days: Option<Option<u64>>,
}

fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
        return Err(Error::BadRequest("a public certificate's name is letters, digits, - and _ (64 at most)".into()));
    }
    Ok(())
}

/// The names, lowercased and without a trailing dot: DNS names of at least two labels (no IP
/// addresses: dns-01 proves names), a wildcard only as a whole first label and only where the
/// solver proves one.
pub(crate) fn check_domains(domains: &[String], dns: DnsProvider) -> Result<Vec<String>> {
    let mut out: Vec<String> = vec![];
    for d in domains {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        let base = match d.strip_prefix("*.") {
            Some(base) if dns.wildcards() => base,
            Some(_) => return Err(Error::BadRequest(format!("{d}: {} can't prove a wildcard", dns.as_str()))),
            None => d.as_str(),
        };
        let labels: Vec<&str> = base.split('.').collect();
        let label_ok = |l: &&str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let numeric = labels.last().is_some_and(|l| l.chars().all(|c| c.is_ascii_digit()));
        if d.len() > 253 || labels.len() < 2 || !labels.iter().all(label_ok) || numeric {
            return Err(Error::BadRequest(format!("{d:?} isn't a DNS name a public CA issues for (like api.example.com or *.example.com)")));
        }
        if !out.contains(&d) {
            out.push(d);
        }
    }
    if out.is_empty() || out.len() > MAX_NAMES {
        return Err(Error::BadRequest(format!("a public certificate has 1 to {MAX_NAMES} names")));
    }
    Ok(out)
}

fn check_rotate_days(d: Option<u64>) -> Result<()> {
    match d {
        Some(0) | Some(3651..) => Err(Error::BadRequest("rotate_days is 1 to 3650".into())),
        _ => Ok(()),
    }
}

/// The most days a certificate of `lifetime_days` may go before its renewal, so it's renewed
/// before health would warn of it (#857's rule, as SaaS keys').
fn rotate_within(lifetime_days: u64) -> u64 {
    if lifetime_days >= 2 * MARGIN_DAYS { lifetime_days - MARGIN_DAYS } else { lifetime_days / 2 }
}

/// Days until the renewal: as set, or two thirds of the lifetime, never past [`rotate_within`].
fn renew_days(rotate_days: Option<u64>, lifetime_days: u64) -> u64 {
    let most = rotate_within(lifetime_days).max(1);
    rotate_days.unwrap_or(lifetime_days * 2 / 3).clamp(1, most)
}

/// The `_acme-challenge` TXT record names an order writes: one per name, a wildcard's its base's.
fn challenge_records(domains: &[String]) -> Vec<String> {
    let mut out: Vec<String> = domains.iter().map(|d| format!("_acme-challenge.{}", d.strip_prefix("*.").unwrap_or(d))).collect();
    out.sort();
    out.dedup();
    out
}

pub(crate) fn aad(project: &str, id: &str, what: &str) -> String {
    format!("roll-secrets:public-cert:{project}:{id}:{what}")
}

pub(crate) fn account_aad(project: &str, directory: &str) -> String {
    format!("roll-secrets:public-cert-account:{project}:{directory}")
}

/// A certificate's parts, as stored sealed in its registration.
#[derive(Serialize, Deserialize)]
struct Stored {
    certificate: String,
    ca_chain: String,
    private_key: String,
}

/// The certificate's facts, read from the leaf the CA sent.
struct Leaf {
    serial: String,
    not_before: i64,
    not_after: i64,
    names: Vec<String>,
}

/// Split a PEM chain into the leaf and the rest, and read the leaf.
fn split_chain(chain: &str) -> Result<(String, String, Leaf)> {
    let bad = |why: &str| Error::Link(format!("the CA's certificate {why}"));
    let mut blocks = vec![];
    for pem in x509_parser::pem::Pem::iter_from_buffer(chain.as_bytes()) {
        let pem = pem.map_err(|_| bad("isn't PEM"))?;
        if pem.label == "CERTIFICATE" {
            blocks.push(pem.contents);
        }
    }
    let leaf_der = blocks.first().ok_or_else(|| bad("is missing"))?;
    let (_, x) = x509_parser::parse_x509_certificate(leaf_der).map_err(|_| bad("doesn't parse"))?;
    let mut names = vec![];
    if let Ok(Some(san)) = x.subject_alternative_name() {
        for n in &san.value.general_names {
            if let x509_parser::extensions::GeneralName::DNSName(d) = n {
                names.push(d.to_ascii_lowercase());
            }
        }
    }
    let leaf = Leaf { serial: x.raw_serial_as_string().replace(':', ""), not_before: x.validity().not_before.timestamp() * 1000, not_after: x.validity().not_after.timestamp() * 1000, names };
    let pem = |der: &Vec<u8>| format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", base64::engine::general_purpose::STANDARD.encode(der).as_bytes().chunks(64).map(|c| std::str::from_utf8(c).expect("base64")).collect::<Vec<_>>().join("\n"));
    let rest: String = blocks[1..].iter().map(pem).collect();
    Ok((pem(leaf_der), rest, leaf))
}

const FIELDS: &[Field] = &[
    Field { field: "certificate", label: "Certificate", modes: &[Mode::Managed], secret: false, suggest: "TLS_CERT", credential: Some("cert") },
    Field { field: "private_key", label: "Private key", modes: &[Mode::Managed], secret: true, suggest: "TLS_KEY", credential: Some("cert") },
    // The CA's certificates above the leaf, as the CA sent them.
    Field { field: "ca_chain", label: "CA chain", modes: &[Mode::Managed], secret: false, suggest: "TLS_CA_CHAIN", credential: Some("cert") },
    // The leaf then the chain: what nginx, HAProxy and most servers take as one file.
    Field { field: "fullchain", label: "Full chain", modes: &[Mode::Managed], secret: false, suggest: "TLS_FULLCHAIN", credential: Some("cert") },
];

/// The link provider for `public_cert`: hands out the registration's current certificate. It
/// never orders: the background job does.
pub(crate) struct Provider {
    pub db: Db,
    pub keys: Keyring,
    pub unwrap: crate::kms::Unwrapper,
}

impl Provider {
    fn dek(&self, project: &str) -> Result<Dek> {
        let dek: String = self.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get(0)).optional())?.ok_or_else(|| Error::NotFound(format!("no project {project}")))?;
        let inner = self.unwrap.inner(project, &dek)?;
        Ok(self.keys.open_dek(project, &inner)?.0)
    }
}

impl LinkProvider for Provider {
    fn kind(&self) -> &str {
        KIND
    }

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        self.db.read(|c| c.query_row("SELECT project_id, created_by FROM public_certs WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten()
    }

    fn name(&self, r#ref: &str) -> Option<String> {
        self.db.read(|c| c.query_row("SELECT name FROM public_certs WHERE id = ?", [r#ref], |r| r.get::<_, String>(0)).optional()).ok().flatten()
    }

    fn read(&self, _: &str, _: &str, _: &Link) -> Result<Value> {
        Err(Error::BadRequest("a public certificate is managed: roll keeps what the CA issued".into()))
    }

    fn issue(&self, r#ref: &str, _credential: &str, _link: &Link, _label: &str, _ttl: Option<u64>) -> Result<Issued> {
        type Held = (String, String, Option<Vec<u8>>, Option<String>, Option<i64>, Option<String>);
        let row: Option<Held> = self.db.read(|c| {
            c.query_row("SELECT project_id, name, certificate, serial, not_after, last_error FROM public_certs WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional()
        })?;
        let (project, name, sealed, serial, not_after, error) = row.ok_or_else(|| Error::Link(format!("public certificate {ref} doesn't exist any more", ref = r#ref)))?;
        let (Some(sealed), Some(serial)) = (sealed, serial) else {
            let why = error.map(|e| format!(": its last order failed ({e})")).unwrap_or_default();
            return Err(Error::Conflict("not_issued", format!("public certificate {name} has no certificate yet{why}; roll orders it in the background, link it once it's issued")));
        };
        let stored = self.dek(&project)?.open(&aad(&project, r#ref, "certificate"), &sealed)?;
        let s: Stored = serde_json::from_str(stored.expose()).map_err(|_| Error::Internal("a stored public certificate isn't JSON".into()))?;
        // The sweep looks at its keys again for a while (`LINK_GRACE_MS`).
        let now = self.db.now_ms()?;
        self.db.write(|c| c.execute("UPDATE public_certs SET linked_at = ? WHERE id = ?", params![now, r#ref]))?;
        let fullchain = format!("{}{}", s.certificate, s.ca_chain);
        let parts = BTreeMap::from([
            ("certificate".to_string(), Value::new(s.certificate)),
            ("ca_chain".to_string(), Value::new(s.ca_chain)),
            ("fullchain".to_string(), Value::new(fullchain)),
            ("private_key".to_string(), Value::new(s.private_key)),
        ]);
        Ok(Issued { parts, handle: json!({ "serial": serial }), expires_at: not_after })
    }

    /// A renewal leaves the certificate it replaces valid until it ends (and kept, as
    /// `previous_*`): only a leak or `…/revoke` takes one back at the CA
    /// ([`Secrets::revoke_public_cert`]), which needs the project's account, not this handle.
    fn revoke(&self, _: &str, _: &Json) -> Result<()> {
        Ok(())
    }

    /// `reveal` and `write` on the whole project, as a CA's link asks: its key is the one every
    /// environment that links it serves (production's names, publicly trusted), so a writer of
    /// one environment never reads it through a link of their own. A `confirm` is no stand-in.
    fn link_needs(&self, _: &Link, _: &str) -> Result<Option<crate::links::LinkNeeds>> {
        Ok(Some(crate::links::LinkNeeds { actions: &[Action::Reveal, Action::Write], in_env: false }))
    }

    /// The registration renews on its own schedule; a link only takes what it has.
    fn check(&self, link: &Link) -> Result<()> {
        if link.options.contains_key("rotate_days") || link.options.contains_key("rotate_window") {
            return Err(Error::BadRequest("a public certificate renews on its own schedule: set rotate_days on the public certificate, not on the link".into()));
        }
        Ok(())
    }
}

/// A registration's row, as the job and the routes read it.
struct Row {
    id: String,
    project: String,
    name: String,
    directory: String,
    domains: Vec<String>,
    dns: DnsProvider,
    eab_kid: Option<String>,
    rotate_days: Option<u64>,
    has_cert: bool,
    serial: Option<String>,
    not_before: Option<i64>,
    not_after: Option<i64>,
    issued_at: Option<i64>,
    /// Renewals asked for, and the last of them an order brought: one is pending while ahead.
    asks: i64,
    served: i64,
    last_error: Option<String>,
    failed_at: Option<i64>,
    created_at: i64,
    created_by: String,
    previous_serial: Option<String>,
    previous_not_after: Option<i64>,
    aws_role: Option<String>,
    /// Renewals asked for: (when, for a leak).
    asked: Vec<(i64, bool)>,
    target: Option<Rfc2136Target>,
}

/// 1 while a renewal asked for is still to come, else 0.
const PENDING: &str = "CASE WHEN renew_requested > COALESCE(renew_served, 0) THEN 1 ELSE 0 END";

const COLUMNS: &str = "id, project_id, name, directory, domains, dns_provider, eab_kid, rotate_days, CASE WHEN certificate IS NULL THEN 0 ELSE 1 END, serial, not_before, not_after, issued_at, renew_requested, last_error, failed_at, created_at, created_by, previous_serial, previous_not_after, aws_role, asked_renewals, dns_target, COALESCE(renew_served, 0)";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    let domains: String = r.get(4)?;
    let dns: String = r.get(5)?;
    Ok(Row {
        id: r.get(0)?,
        project: r.get(1)?,
        name: r.get(2)?,
        directory: r.get(3)?,
        domains: serde_json::from_str(&domains).unwrap_or_default(),
        dns: DnsProvider::parse(&dns).unwrap_or(DnsProvider::Cloudflare),
        eab_kid: r.get(6)?,
        rotate_days: r.get::<_, Option<i64>>(7)?.map(|d| d as u64),
        has_cert: r.get::<_, i64>(8)? != 0,
        serial: r.get(9)?,
        not_before: r.get(10)?,
        not_after: r.get(11)?,
        issued_at: r.get(12)?,
        asks: r.get(13)?,
        served: r.get(23)?,
        last_error: r.get(14)?,
        failed_at: r.get(15)?,
        created_at: r.get(16)?,
        created_by: r.get(17)?,
        previous_serial: r.get(18)?,
        previous_not_after: r.get(19)?,
        aws_role: r.get(20)?,
        asked: r.get::<_, Option<String>>(21)?.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default(),
        target: r.get::<_, Option<String>>(22)?.and_then(|t| serde_json::from_str(&t).ok()),
    })
}

impl Row {
    /// Whether a renewal asked for is still to come (an order that failed or was superseded leaves
    /// it pending).
    fn pending(&self) -> bool {
        self.asks > self.served
    }

    /// When the next order is due: at once while it has none or a renewal was asked for (a failed
    /// one an hour after it failed, until it succeeds), else `renew_days` after it was issued.
    fn due_at(&self) -> i64 {
        let retry = self.failed_at.map_or(0, |f| f + RETRY_MS);
        if self.pending() {
            return retry;
        }
        match (self.has_cert, self.issued_at, self.not_before, self.not_after) {
            (true, Some(at), Some(nb), Some(na)) => scheduled(at, nb, na, self.rotate_days).max(retry),
            _ => retry,
        }
    }

    /// The previous certificate's serial while it hasn't ended.
    fn previous(&self, now: i64) -> Option<&str> {
        self.previous_serial.as_deref().filter(|_| self.previous_not_after.is_some_and(|t| t > now))
    }

    fn public(&self, now: i64, revocations: Vec<Revocation>) -> PublicCert {
        let status = match (self.has_cert, self.last_error.is_some()) {
            (_, true) => "failing",
            (true, false) => "issued",
            (false, false) => "pending",
        };
        PublicCert {
            id: self.id.clone(),
            name: self.name.clone(),
            directory_url: self.directory.clone(),
            domains: self.domains.clone(),
            dns_provider: self.dns,
            aws_role: self.aws_role.clone(),
            rfc2136: self.target.clone(),
            eab_kid: self.eab_kid.clone(),
            rotate_days: self.rotate_days,
            status,
            serial: self.serial.clone(),
            not_after: self.not_after,
            issued_at: self.issued_at,
            renews_at: self.has_cert.then(|| self.due_at()),
            renewals_asked: self.asked.iter().filter(|(at, _)| *at > now - WEEK_MS).count(),
            renew_after: renewal_cap(&self.asked, now, false),
            last_error: self.last_error.clone(),
            failed_at: self.failed_at,
            previous_serial: self.previous(now).map(String::from),
            revocations,
            created_at: self.created_at,
            created_by: self.created_by.clone(),
        }
    }
}

/// When the schedule renews a certificate issued at `at` (valid `nb` to `na`): `renew_days` later.
fn scheduled(at: i64, nb: i64, na: i64, rotate_days: Option<u64>) -> i64 {
    at + renew_days(rotate_days, ((na - nb) / 86_400_000).max(1) as u64) as i64 * 86_400_000
}

/// When a renewal asked for now may come instead, if it can't now: one an hour and three a week,
/// leaks' counted with people's. The week's first leak renewal comes at once whatever was asked
/// (a leaked key must be replaced); a later one is held like any other, so a writer who keeps
/// reporting the new key can't spend the CA's limit for the names. `asked`: (when, for a leak).
fn renewal_cap(asked: &[(i64, bool)], now: i64, leak: bool) -> Option<i64> {
    let mut week: Vec<(i64, bool)> = asked.iter().copied().filter(|(at, _)| *at > now - WEEK_MS).collect();
    if leak && !week.iter().any(|(_, l)| *l) {
        return None;
    }
    let hourly = week.iter().filter(|(at, _)| *at > now - HOUR_MS).map(|(at, _)| at + HOUR_MS).max();
    if hourly.is_some() {
        return hourly;
    }
    week.sort();
    (week.len() >= WEEKLY_RENEWALS).then(|| week[week.len() - WEEKLY_RENEWALS].0 + WEEK_MS)
}

/// Why a renewal is asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Renewal {
    /// A person's or a tool's (`…/renew`, a linked key's rotation): under [`renewal_cap`].
    Asked,
    /// A leaked key's: under [`renewal_cap`] as a leak, and nothing to do while one is on its way.
    Leak,
    /// An admin's revocation of the certificate in use (`…/revoke`): their call, never held, but
    /// counted.
    Revocation,
}

/// Whether a leak of key `path`/`key` in environment `env_id`, linked to a public certificate,
/// can't renew it now ([`renewal_cap`]): its registration's name and when the next may come.
/// Read in the leak's write before anything is claimed, so a held leak revokes nothing (a revoked
/// certificate with no replacement is the outage the cap prevents) and answers `already rotated`.
pub(crate) fn leak_renewal_held(c: &code_sql::Conn<'_>, env_id: &str, path: &str, key: &str, now: i64) -> Result<Option<(String, i64)>> {
    let link: Option<Option<String>> = c.query_row("SELECT link FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [env_id, path, key], |r| r.get(0)).optional()?;
    let Some(link) = link.flatten().and_then(|l| serde_json::from_str::<Link>(&l).ok()).filter(|l| l.kind == KIND) else { return Ok(None) };
    let row: Option<(String, Option<String>, i64)> = c.query_row(&format!("SELECT name, asked_renewals, {PENDING} FROM public_certs WHERE id = ?"), [&link.r#ref], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).optional()?;
    // A renewal on its way already brings a new key: revoking the current one spends nothing.
    let Some((name, asked, 0)) = row else { return Ok(None) };
    let asked: Vec<(i64, bool)> = asked.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default();
    Ok(renewal_cap(&asked, now, true).map(|next| (name, next)))
}

/// Why a leak's renewal was held, for its event and its error.
pub(crate) fn leak_held_why(name: &str, next: i64) -> String {
    format!("public certificate {name} was already renewed for a leak this week, and each renewal spends the CA's limit for its names (Let's Encrypt issues 5 a week): roll doesn't revoke or renew it again before {} (an admin may still revoke it by hand)", day_time(next))
}

fn day_time(ms: i64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000)).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!("{} {:02}:{:02} UTC", t.date(), t.hour(), t.minute())
}

/// A credential that couldn't be used, as the request's fault (a check before anything is kept).
fn as_bad_request(e: Error) -> Error {
    match e {
        Error::Link(m) => Error::BadRequest(m),
        e => e,
    }
}

/// The leaf's DER from its PEM.
fn leaf_der(pem: &str) -> Result<Vec<u8>> {
    x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()).filter_map(|p| p.ok()).find(|p| p.label == "CERTIFICATE").map(|p| p.contents).ok_or_else(|| Error::Internal("a stored public certificate has no certificate".into()))
}

/// The serial of the certificate a key linked to a public certificate holds (its link state's
/// handle), read in a write: a leak's event names what it revokes.
pub(crate) fn held_serial(link: Option<&str>, state: Option<&str>) -> Option<(String, String)> {
    let link: Link = serde_json::from_str(link?).ok()?;
    if link.kind != KIND {
        return None;
    }
    let state: Json = serde_json::from_str(state?).ok()?;
    Some((link.r#ref, state.get("handle")?.get("serial")?.as_str()?.to_string()))
}

/// Whether registration `id`'s certificate `serial` was revoked: a rotation off it says so.
pub(crate) fn revoked(c: &code_sql::Conn<'_>, id: &str, serial: &str) -> Result<bool> {
    Ok(c.query_row("SELECT 1 FROM public_cert_revocations WHERE cert_id = ? AND serial = ? AND revoked_at IS NOT NULL", [id, serial], |_| Ok(())).optional()?.is_some())
}

impl Secrets {
    /// rolld's ACME client: public certificates work once it's set. Set once, at startup.
    pub fn set_public_ca(&self, ca: std::sync::Arc<dyn PublicCa>) {
        let _ = self.public_ca.set(ca);
    }

    pub(crate) fn public_ca(&self) -> Result<&std::sync::Arc<dyn PublicCa>> {
        self.public_ca.get().ok_or_else(|| Error::BadRequest("publicly trusted certificates aren't on this server".into()))
    }

    fn public_cert_row(&self, project: &str, id: &str) -> Result<Row> {
        self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM public_certs WHERE id = ? AND project_id = ?"), [id, project], row).optional())?.ok_or_else(|| Error::NotFound(format!("no public certificate {id}")))
    }

    /// A registration as answered: with its revocations of certificates that haven't ended.
    fn public_cert(&self, project: &str, id: &str) -> Result<PublicCert> {
        let r = self.public_cert_row(project, id)?;
        let now = self.db.now_ms()?;
        Ok(r.public(now, self.revocations(project, Some(id), now)?.remove(id).unwrap_or_default()))
    }

    /// Revocations of certificates that haven't ended, by registration, newest first.
    fn revocations(&self, project: &str, id: Option<&str>, now: i64) -> Result<BTreeMap<String, Vec<Revocation>>> {
        type R = (String, String, String, i64, String, Option<i64>, Option<String>, bool);
        let rows: Vec<R> = self.db.read(|c| {
            c.query(
                "SELECT cert_id, serial, reason, asked_at, asked_by, revoked_at, COALESCE(held, last_error), CASE WHEN held IS NULL THEN 0 ELSE 1 END FROM public_cert_revocations WHERE project_id = ? AND (? = '' OR cert_id = ?) AND not_after > ? ORDER BY asked_at DESC, serial",
                params![project, id.unwrap_or_default(), id.unwrap_or_default(), now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get::<_, i64>(7)? != 0)),
            )
        })?;
        let mut out: BTreeMap<String, Vec<Revocation>> = BTreeMap::new();
        for (cert, serial, reason, asked_at, asked_by, revoked_at, last_error, held) in rows {
            // `held`: a leak's, waiting for an admin's `…/revoke` (`last_error` says why).
            let state = if revoked_at.is_some() { "revoked" } else if held { "held" } else { "pending" };
            out.entry(cert).or_default().push(Revocation { serial, reason: RevokeReason::parse(&reason).unwrap_or_default(), state, asked_at, asked_by, revoked_at, last_error: last_error.filter(|_| revoked_at.is_none()) });
        }
        Ok(out)
    }

    pub fn public_certs(&self, project: &str, caller: &Caller) -> Result<Vec<PublicCert>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM public_certs WHERE project_id = ? ORDER BY name"), [project], row))?;
        let now = self.db.now_ms()?;
        let mut revoked = self.revocations(project, None, now)?;
        Ok(rows.iter().map(|r| r.public(now, revoked.remove(&r.id).unwrap_or_default())).collect())
    }

    /// Register a public certificate. The DNS credential is checked first (it may edit each name's
    /// zone), outside any transaction; the order itself comes from the background job.
    pub fn add_public_cert(&self, project: &str, n: NewPublicCert, caller: &Caller) -> Result<PublicCert> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let ca = self.public_ca()?.clone();
        check_name(&n.name)?;
        let directory = n.directory_url.trim().to_string();
        if !ca.allows(&directory) {
            return Err(Error::BadRequest(format!("{directory} isn't a CA roll orders from: one of {} (the operator adds others with ROLL_SECRETS_ACME_ALLOW)", PUBLIC_CAS.join(", "))));
        }
        let dns = DnsProvider::parse(&n.dns_provider).ok_or_else(|| Error::BadRequest(format!("dns_provider is cloudflare, route53 or rfc2136, not {:?}", n.dns_provider)))?;
        let domains = check_domains(&n.domains, dns)?;
        check_rotate_days(n.rotate_days)?;
        let role = n.aws_role.as_deref().map(str::trim);
        let target = n.rfc2136.as_ref().map(Rfc2136Target::checked).transpose()?;
        if let Some(t) = &target {
            in_zone(&domains, &t.zone)?;
        }
        let eab = match (&n.eab_kid, &n.eab_hmac_key) {
            (None, None) => None,
            (Some(kid), Some(key)) if !kid.trim().is_empty() && base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(key.expose().trim().trim_end_matches('=')).is_ok_and(|k| !k.is_empty()) => Some((kid.trim().to_string(), key)),
            _ => return Err(Error::BadRequest("External Account Binding is eab_kid and eab_hmac_key (base64url), both or neither".into())),
        };
        let dek = self.project(project)?;
        let cred = self.resolve_dns(project, dns, n.dns_credential.as_ref(), role, target.as_ref(), CHECK_LABEL).map_err(as_bad_request)?;
        ca.check(&cred, &domains).map_err(|e| Error::BadRequest(format!("roll couldn't use this {} credential: {e}", dns.as_str())))?;
        let id = names::new_id("pcr", 16);
        // A role's registration holds no key: its sealed credential is empty.
        let kept = if role.is_some() { Value::new(String::new()) } else { n.dns_credential.clone().unwrap_or_else(|| Value::new(String::new())) };
        let credential = dek.seal(&aad(project, &id, &format!("dns:{}", dns.as_str())), &kept);
        let eab_key = eab.as_ref().map(|(_, k)| dek.seal(&aad(project, &id, &format!("eab:{directory}")), &Value::new(k.expose().trim().to_string())));
        let by = self.maker_of(caller)?;
        let now = self.db.now_ms()?;
        let domains_json = crate::json(&domains);
        let target_json = target.as_ref().map(crate::json);
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM public_certs WHERE project_id = ? AND name = ?", [project, &n.name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("a public certificate named {} exists", n.name)));
            }
            c.wake("roll_secrets_certs");
            c.execute(
                "INSERT INTO public_certs (id, project_id, name, directory, domains, dns_provider, dns_credential, aws_role, dns_target, eab_kid, eab_key, rotate_days, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, n.name, directory, domains_json, dns.as_str(), credential, role, target_json, eab.as_ref().map(|(k, _)| k.clone()), eab_key, n.rotate_days.map(|d| d as i64), now, by],
            )?;
            audit::record(c, self.keys()?, project, caller, "public_cert.add", None, None, &[], &format!("added public certificate {} for {} from {directory}", n.name, domains.join(", ")), now)
        })?;
        self.public_cert(project, &id)
    }

    /// Change a registration in place. New domains or a new DNS credential (checked first, as
    /// adding one checks it) order a new certificate at once; a new `rotate_days` within what the
    /// current certificate allows moves the next renewal. A new DNS credential also makes the
    /// caller the registration's maker (orders act at their rights now); a name, domains or
    /// `rotate_days` change keeps the maker.
    pub fn update_public_cert(&self, project: &str, id: &str, ch: PublicCertChange, caller: &Caller) -> Result<PublicCert> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let ca = self.public_ca()?.clone();
        let dek = self.project(project)?;
        let r = self.public_cert_row(project, id)?;
        if let Some(n) = &ch.name {
            check_name(n)?;
        }
        let domains = ch.domains.as_deref().map(|d| check_domains(d, r.dns)).transpose()?;
        if let Some(d) = ch.rotate_days {
            check_rotate_days(d)?;
            if let (Some(days), Some(nb), Some(na)) = (d, r.not_before, r.not_after) {
                let life = ((na - nb) / 86_400_000).max(1) as u64;
                let most = rotate_within(life);
                if days > most {
                    return Err(Error::BadRequest(format!("rotate_days is {days}, but {}'s certificates last {life} days: at most {most}, so roll renews each one before it ends", r.name)));
                }
            }
        }
        let role = ch.aws_role.as_deref().map(str::trim);
        let target = match (&ch.rfc2136, r.dns) {
            (Some(t), DnsProvider::Rfc2136) => Some(t.checked()?),
            (Some(_), _) => return Err(Error::BadRequest(format!("rfc2136 is an RFC 2136 registration's, and {} proves names through {}", r.name, r.dns.as_str()))),
            (None, _) => None,
        };
        // RFC 2136's names stay in its zone, whichever of the two changes.
        if let Some(t) = target.as_ref().or(r.target.as_ref()) {
            in_zone(domains.as_deref().unwrap_or(r.domains.as_slice()), &t.zone)?;
        }
        let fresh = ch.dns_credential.is_some() || role.is_some() || target.is_some();
        let replacer = fresh.then(|| self.replacer(caller)).transpose()?;
        // A new credential (a token, a key, a role instead, or RFC 2136's server, zone or key):
        // sealed, with the role or target it names.
        let credential = match fresh {
            true => {
                // RFC 2136's target alone keeps the secret it has.
                let key = match (&ch.dns_credential, r.dns) {
                    (Some(k), _) => Some(k.clone()),
                    (None, DnsProvider::Rfc2136) => Some(self.stored_dns_key(&dek, &r)?),
                    (None, _) => None,
                };
                let cred = self.resolve_dns(project, r.dns, key.as_ref(), role, target.as_ref().or(r.target.as_ref()), CHECK_LABEL).map_err(as_bad_request)?;
                let names = domains.as_deref().unwrap_or(r.domains.as_slice());
                ca.check(&cred, names).map_err(|e| Error::BadRequest(format!("roll couldn't use this {} credential: {e}", r.dns.as_str())))?;
                let kept = if role.is_some() { Value::new(String::new()) } else { key.unwrap_or_else(|| Value::new(String::new())) };
                Some((dek.seal(&aad(project, id, &format!("dns:{}", r.dns.as_str())), &kept), role.map(String::from)))
            }
            false => {
                if let Some(d) = &domains {
                    // The credential in use must reach the new names' zones too.
                    let cred = self.dns_credential(&dek, &r, CHECK_LABEL).map_err(as_bad_request)?;
                    ca.check(&cred, d).map_err(|e| Error::BadRequest(format!("roll couldn't use {}'s {} credential for these names: {e}", r.name, r.dns.as_str())))?;
                }
                None
            }
        };
        let now = self.db.now_ms()?;
        let mut changed: Vec<&str> = vec![];
        self.db.write(|c| {
            changed.clear();
            let name: String = c.query_row("SELECT name FROM public_certs WHERE id = ? AND project_id = ?", [id, project], |x| x.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no public certificate {id}")))?;
            if let Some(n) = ch.name.as_ref().filter(|n| **n != name) {
                if c.query_row("SELECT 1 FROM public_certs WHERE project_id = ? AND name = ?", [project, n.as_str()], |_| Ok(())).optional()?.is_some() {
                    return Err(Error::Conflict("exists", format!("a public certificate named {n} exists")));
                }
                c.execute("UPDATE public_certs SET name = ? WHERE id = ?", [n.as_str(), id])?;
                changed.push("name");
            }
            if let Some(d) = domains.as_ref().filter(|d| **d != r.domains) {
                c.wake("roll_secrets_certs");
                c.execute("UPDATE public_certs SET domains = ?, renew_requested = renew_requested + 1, failed_at = NULL WHERE id = ?", params![crate::json(d), id])?;
                changed.push("domains");
            }
            let mut moved = String::new();
            if let (Some((sealed, role)), Some(by)) = (&credential, &replacer) {
                moved = replace_registration_credential(c, Registration::PublicCertDns, id, sealed, by)?;
                c.wake("roll_secrets_certs");
                c.execute("UPDATE public_certs SET aws_role = ?, renew_requested = renew_requested + 1, failed_at = NULL WHERE id = ?", params![role, id])?;
                if let Some(t) = &target {
                    c.execute("UPDATE public_certs SET dns_target = ? WHERE id = ?", params![crate::json(t), id])?;
                    changed.push("RFC 2136 server, zone and key");
                }
                if role.is_some() {
                    changed.push("AWS role");
                } else if ch.dns_credential.is_some() {
                    changed.push("DNS credential");
                }
            }
            if let Some(d) = ch.rotate_days.filter(|d| *d != r.rotate_days) {
                c.wake("roll_secrets_certs");
                c.execute("UPDATE public_certs SET rotate_days = ?, renew_at = NULL WHERE id = ?", params![d.map(|d| d as i64), id])?;
                changed.push("rotate_days");
            }
            if !changed.is_empty() {
                audit::record(c, self.keys()?, project, caller, "public_cert.update", None, None, &[], &format!("changed public certificate {name}'s {}{moved}", changed.join(", ")), now)?;
            }
            Ok(())
        })?;
        self.public_cert(project, id)
    }

    /// Order a new certificate now (the background job's next pass), as a linked key's rotation
    /// or `…/public-certs/{id}/renew` asks: at most one an hour and three a week (a 429 saying
    /// when), since each one spends the CA's limit for the names.
    pub fn renew_public_cert(&self, project: &str, id: &str, caller: &Caller) -> Result<PublicCert> {
        caller.need(Action::Write, &Scope::project(project))?;
        self.project(project)?;
        self.request_renewal(project, id, caller, Renewal::Asked)?;
        self.public_cert(project, id)
    }

    /// Ask the job for a new certificate, under [`renewal_cap`] (an admin's revocation is never
    /// held). A leak's or a revocation's has nothing to do while one is already on its way (its
    /// certificate has a new key too).
    pub(crate) fn request_renewal(&self, project: &str, id: &str, caller: &Caller, why: Renewal) -> Result<()> {
        let urgent = why != Renewal::Asked;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let row: Option<(String, Option<String>, i64)> = c.query_row(&format!("SELECT name, asked_renewals, {PENDING} FROM public_certs WHERE id = ? AND project_id = ?"), [id, project], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?))).optional()?;
            let (name, asked, pending) = row.ok_or_else(|| Error::NotFound(format!("no public certificate {id}")))?;
            if urgent && pending != 0 {
                return Ok(());
            }
            let mut asked: Vec<(i64, bool)> = asked.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default();
            asked.retain(|(at, _)| *at > now - WEEK_MS);
            if let Some(next) = renewal_cap(&asked, now, urgent).filter(|_| why != Renewal::Revocation) {
                if why == Renewal::Leak {
                    return Err(Error::TooMany(leak_held_why(&name, next)));
                }
                let why = if next - now > HOUR_MS { format!("{WEEKLY_RENEWALS} renewals were asked for this week") } else { "a renewal was asked for within the hour".to_string() };
                return Err(Error::TooMany(format!("public certificate {name}: {why}, and each spends the CA's limit for these names (Let's Encrypt issues 5 a week): ask again after {}", day_time(next))));
            }
            asked.push((now, urgent));
            c.wake("roll_secrets_certs");
            c.execute("UPDATE public_certs SET renew_requested = renew_requested + 1, failed_at = NULL, asked_renewals = ? WHERE id = ?", params![crate::json(&asked), id])?;
            audit::record(c, self.keys()?, project, caller, "public_cert.renew", None, None, &[], &format!("asked for a new certificate for public certificate {name}"), now)
        })
    }

    /// `POST …/public-certs/{id}/revoke` (admin): revoke its current certificate (then renew it,
    /// as a leak's revocation does) or the previous one, at the CA now.
    pub fn revoke_public_cert(&self, project: &str, id: &str, req: RevokeRequest, caller: &Caller) -> Result<PublicCert> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let r = self.public_cert_row(project, id)?;
        let now = self.db.now_ms()?;
        let which = req.serial.as_deref().unwrap_or("current");
        let serial = match which {
            "current" => r.serial.clone().ok_or_else(|| Error::BadRequest(format!("public certificate {} has no certificate yet", r.name)))?,
            "previous" => r.previous(now).map(String::from).ok_or_else(|| Error::BadRequest(format!("public certificate {} has no previous certificate that hasn't ended", r.name)))?,
            other => return Err(Error::BadRequest(format!("serial is current or previous, not {other:?}"))),
        };
        let reason = req.reason.unwrap_or_default();
        let revoked = self.revoke_serial(project, id, &serial, reason, caller, None);
        // A revoked certificate in use is a broken one: its replacement comes at once.
        if which == "current" {
            self.request_renewal(project, id, caller, Renewal::Revocation)?;
        }
        revoked?;
        self.public_cert(project, id)
    }

    /// Revoke registration `id`'s certificate `serial` (its current or previous one): asked for
    /// in a write (once: asking again for one revoked is a no-op), then claimed and sent to the CA
    /// outside it. `Ok`: revoked. An error leaves it pending: the job asks again. `hold` (why):
    /// kept, not sent, until an admin asks for it (`…/revoke`, which sends a held one): a leak
    /// reported by someone who may not link the certificate.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn revoke_serial(&self, project: &str, id: &str, serial: &str, reason: RevokeReason, caller: &Caller, hold: Option<&str>) -> Result<()> {
        let ca = self.public_ca()?.clone();
        let dek = self.project(project)?;
        let r = self.public_cert_row(project, id)?;
        let now = self.db.now_ms()?;
        let column = if r.serial.as_deref() == Some(serial) {
            "certificate"
        } else if r.previous(now) == Some(serial) {
            "previous_certificate"
        } else {
            return Err(Error::BadRequest(format!("{serial} isn't public certificate {}'s current or previous certificate (or it has ended)", r.name)));
        };
        let not_after = if column == "certificate" { r.not_after } else { r.previous_not_after }.unwrap_or_default();
        if not_after <= now {
            return Err(Error::BadRequest(format!("certificate {serial} has ended: nothing to revoke")));
        }
        let sealed: Option<Vec<u8>> = self.db.read(|c| c.query_row(&format!("SELECT {column} FROM public_certs WHERE id = ? AND COALESCE({}, '') = ?", if column == "certificate" { "serial" } else { "previous_serial" }), [id, serial], |x| x.get(0)).optional())?.flatten();
        let sealed = sealed.ok_or_else(|| Error::Conflict("stale", format!("public certificate {} was renewed meanwhile", r.name)))?;
        let stored = dek.open(&aad(project, id, "certificate"), &sealed)?;
        let s: Stored = serde_json::from_str(stored.expose()).map_err(|_| Error::Internal("a stored public certificate isn't JSON".into()))?;
        let der = leaf_der(&s.certificate)?;
        let by = caller.did().to_string();
        self.db.write(|c| {
            // A held one is sent once someone asks without holding it (an admin's `…/revoke`).
            c.wake("roll_secrets_certs");
            let n = c.execute(
                "INSERT INTO public_cert_revocations (cert_id, serial, project_id, directory, certificate, not_after, reason, asked_by, asked_at, held) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (cert_id, serial) DO UPDATE SET held = NULL, reason = excluded.reason, asked_by = excluded.asked_by, asked_at = excluded.asked_at
                 WHERE public_cert_revocations.held IS NOT NULL AND excluded.held IS NULL",
                params![id, serial, project, r.directory, der, not_after, reason.as_str(), by, now, hold],
            )?;
            if n == 1 {
                let summary = match hold {
                    Some(why) => format!("held the revocation of public certificate {}'s certificate {serial} for an admin: {why}", r.name),
                    None => format!("asked to revoke public certificate {}'s certificate {serial} ({})", r.name, reason.as_str()),
                };
                audit::record(c, self.keys()?, project, caller, "public_cert.revoke", None, None, &[], &summary, now)?;
            }
            Ok::<_, Error>(())
        })?;
        if hold.is_some() {
            return Ok(());
        }
        match self.send_revocation(ca.as_ref(), id, serial)? {
            Sent::Revoked | Sent::Held => Ok(()),
            Sent::Failed(why) => Err(Error::Link(format!("the CA didn't revoke public certificate {}'s certificate {serial} yet (roll asks again every few minutes): {why}", r.name))),
        }
    }

    /// Claim a pending revocation and send it to the CA through the project's account; keep the
    /// outcome (and audit it).
    fn send_revocation(&self, ca: &dyn PublicCa, id: &str, serial: &str) -> Result<Sent> {
        let now = self.db.now_ms()?;
        type Pending = (String, String, Vec<u8>, String, Option<i64>);
        let pending: Option<Pending> = self.db.write(|c| {
            let p: Option<Pending> = c
                .query_row("SELECT project_id, directory, certificate, reason, revoked_at FROM public_cert_revocations WHERE cert_id = ? AND serial = ?", [id, serial], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)))
                .optional()?;
            let claimed = c.execute("UPDATE public_cert_revocations SET claimed_until = ? WHERE cert_id = ? AND serial = ? AND revoked_at IS NULL AND held IS NULL AND (claimed_until IS NULL OR claimed_until <= ?)", params![now + CLAIM_MS, id, serial, now])? == 1;
            Ok::<_, Error>(p.filter(|p| p.4.is_some() || claimed))
        })?;
        let Some((project, directory, der, reason, revoked_at)) = pending else { return Ok(Sent::Held) };
        if revoked_at.is_some() {
            return Ok(Sent::Revoked);
        }
        let reason = RevokeReason::parse(&reason).unwrap_or_default();
        let name: String = self.db.read(|c| c.query_row("SELECT name FROM public_certs WHERE id = ?", [id], |x| x.get(0)).optional())?.unwrap_or_else(|| id.to_string());
        let outcome = (|| {
            let dek = self.project(&project)?;
            let account: Option<Vec<u8>> = self.db.read(|c| c.query_row("SELECT credentials FROM public_cert_accounts WHERE project_id = ? AND directory = ?", [&project, &directory], |x| x.get(0)).optional())?;
            let account = dek.open(&account_aad(&project, &directory), &account.ok_or_else(|| Error::Link(format!("no ACME account on {directory} for this project")))?)?;
            ca.revoke(Revoke { directory: &directory, account: &account, certificate: &der, reason }).map_err(Error::Link)
        })();
        let now = self.db.now_ms()?;
        let caller = Caller::consumer(JOB);
        match outcome {
            Ok(took) => {
                self.db.write(|c| {
                    c.execute("UPDATE public_cert_revocations SET revoked_at = ?, reason = ?, claimed_until = NULL, last_error = NULL, failed_at = NULL WHERE cert_id = ? AND serial = ?", params![now, took.as_str(), id, serial])?;
                    audit::record(c, self.keys()?, &project, &caller, "public_cert.revoked", None, None, &[], &format!("{directory} revoked public certificate {name}'s certificate {serial} ({})", took.as_str()), now)
                })?;
                Ok(Sent::Revoked)
            }
            Err(e) => {
                let why: String = e.to_string().chars().take(300).collect();
                self.db.write(|c| {
                    c.execute("UPDATE public_cert_revocations SET claimed_until = NULL, last_error = ?, failed_at = ? WHERE cert_id = ? AND serial = ?", params![why, now, id, serial])?;
                    audit::record(c, self.keys()?, &project, &caller, "public_cert.revoke_failed", None, None, &[], &format!("revoking public certificate {name}'s certificate {serial} failed: {why}"), now)
                })?;
                Ok(Sent::Failed(why))
            }
        }
    }

    /// The job's retries of revocations the CA didn't take: each a few minutes after it failed.
    /// The first failure of each is `rotation.failed` on the keys linked to its registration.
    fn retry_revocations(&self, ca: &dyn PublicCa, out: &mut crate::Swept) -> Result<()> {
        let now = self.db.now_ms()?;
        let due: Vec<(String, String, String, bool)> = self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT cert_id, serial, project_id, CASE WHEN failed_at IS NULL THEN 0 ELSE 1 END FROM public_cert_revocations WHERE revoked_at IS NULL AND held IS NULL AND not_after > ? AND (claimed_until IS NULL OR claimed_until <= ?) AND (failed_at IS NULL OR failed_at <= ?) AND {} ORDER BY asked_at LIMIT 5",
                    crate::deleted::live("public_cert_revocations.project_id")
                ),
                params![now, now, now - REVOKE_RETRY_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
            )
        })?;
        for (id, serial, project, failed_before) in due {
            match self.send_revocation(ca, &id, &serial)? {
                Sent::Revoked => out.rotated += 1,
                Sent::Held => {}
                Sent::Failed(why) => {
                    out.failed += 1;
                    tracing::warn!(%project, cert = %id, %serial, "revoking a public certificate failed (retried): {why}");
                    if !failed_before {
                        for (slug, path, key, _) in self.public_cert_keys(&project, &id)? {
                            self.note_rotation(&project, &slug, &path, &key, Some(&format!("revoking certificate {serial} failed (roll keeps trying): {why}")), false);
                        }
                    }
                }
            }
        }
        Ok(())
    }


    /// Delete a registration no key links to (its certificates stay valid until they end). Not
    /// while a revocation of one of them is held for an admin (a leak's): only `…/revoke` on the
    /// registration sends it, so deleting it first would leave a leaked, publicly trusted
    /// certificate valid at the CA. A pending one the CA didn't take yet is still retried after.
    pub fn delete_public_cert(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM public_certs WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no public certificate {id}")))?;
            let held: Vec<String> = c.query("SELECT serial FROM public_cert_revocations WHERE cert_id = ? AND held IS NOT NULL AND revoked_at IS NULL AND not_after > ? ORDER BY serial", params![id, now], |r| r.get(0))?;
            if !held.is_empty() {
                return Err(Error::Conflict(
                    "in_use",
                    format!("{name}'s revocation of certificate {} is held for an admin (a leak): send it first (POST …/public-certs/{id}/revoke with its serial, current or previous), then delete", held.join(", ")),
                ));
            }
            crate::rotators::in_use(c, project, KIND, id, &name)?;
            c.execute("DELETE FROM public_certs WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "public_cert.delete", None, None, &[], &format!("deleted public certificate {name}"), now)
        })
    }

    /// The project's public certificates, as link targets' (ref, name).
    pub(crate) fn public_cert_refs(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.db.read(|c| Ok(c.query("SELECT id, name FROM public_certs WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?)))?))
    }

    /// Registration `r`'s DNS credential, opened: its token or key, or a session of its AWS role
    /// (`label` names the session).
    fn dns_credential(&self, dek: &Dek, r: &Row, label: &str) -> Result<DnsCredential> {
        if r.aws_role.is_some() {
            return self.resolve_dns(&r.project, r.dns, None, r.aws_role.as_deref(), None, label);
        }
        let key = self.stored_dns_key(dek, r)?;
        self.resolve_dns(&r.project, r.dns, Some(&key), None, r.target.as_ref(), label)
    }

    /// The token, key or secret registration `r` keeps (empty for an AWS role's), opened.
    fn stored_dns_key(&self, dek: &Dek, r: &Row) -> Result<Value> {
        let sealed: Vec<u8> = self.db.read(|c| c.query_row("SELECT dns_credential FROM public_certs WHERE id = ?", [&r.id], |x| x.get(0)))?;
        Ok(dek.open(&aad(&r.project, &r.id, &format!("dns:{}", r.dns.as_str())), &sealed)?)
    }

    /// `dns`'s credential from the token or key given, or a session of the project's AWS role
    /// `role` (Route 53's, which needs no stored key: #945's roles, through roll's issuer or an
    /// ExternalId). Exactly one of them. RFC 2136 takes its target and the key's secret.
    fn resolve_dns(&self, project: &str, dns: DnsProvider, key: Option<&Value>, role: Option<&str>, target: Option<&Rfc2136Target>, label: &str) -> Result<DnsCredential> {
        match (dns, target) {
            (DnsProvider::Rfc2136, Some(t)) => {
                return match (key, role) {
                    (Some(k), None) if tsig_secret(k.expose()).is_some() => Ok(DnsCredential::Rfc2136 { target: t.clone(), secret: Value::new(k.expose().trim().to_string()) }),
                    (_, Some(_)) => Err(Error::BadRequest("aws_role is Route 53's: RFC 2136 takes the TSIG key's secret as dns_credential".into())),
                    _ => Err(Error::BadRequest("an RFC 2136 dns_credential is the TSIG key's secret in base64, as tsig-keygen prints it (1 to 1024 bytes)".into())),
                };
            }
            (DnsProvider::Rfc2136, None) => return Err(Error::BadRequest("RFC 2136 needs rfc2136: {server, zone, key_name, algorithm?}".into())),
            (_, Some(_)) => return Err(Error::BadRequest(format!("rfc2136 is RFC 2136's, not {}'s", dns.as_str()))),
            (_, None) => {}
        }
        match (dns, key, role) {
            (DnsProvider::Cloudflare, Some(t), None) if !t.expose().trim().is_empty() => Ok(DnsCredential::Cloudflare(Value::new(t.expose().to_string()))),
            (DnsProvider::Cloudflare, _, _) => Err(Error::BadRequest("a Cloudflare dns_credential is an API token with Zone DNS edit on the names' zones (aws_role is Route 53's)".into())),
            (DnsProvider::Route53, Some(k), None) => aws_key(k),
            (DnsProvider::Route53, None, Some(role)) => {
                let s = self.aws_role_session(project, role, label, Some(ROUTE53_SESSION_POLICY))?;
                Ok(DnsCredential::Route53 { access_key_id: s.access_key_id.expose().to_string(), secret_access_key: s.secret_access_key, session_token: Some(s.session_token) })
            }
            (DnsProvider::Route53, _, _) => Err(Error::BadRequest("Route 53 takes aws_role (one of the project's AWS roles: no key stored) or dns_credential (an access key as ACCESS_KEY_ID:SECRET_ACCESS_KEY), not both".into())),
            (DnsProvider::Rfc2136, _, _) => unreachable!("RFC 2136 is answered above"),
        }
    }

    /// The background job: every public certificate that's due (never issued, asked for, or at its
    /// renewal) is claimed by one node and ordered, then each key linked to one whose certificate
    /// it doesn't have yet is rotated to it. rolld runs it on its own task: an order waits on DNS
    /// and the CA, so nothing else waits on it.
    pub fn sweep_public_certs(&self) -> Result<crate::Swept> {
        let mut out = crate::Swept::default();
        let Some(ca) = self.public_ca.get().cloned() else { return Ok(out) };
        // Revocations first: a compromised key is worse than a late renewal.
        self.retry_revocations(ca.as_ref(), &mut out)?;
        let now = self.db.now_ms()?;
        // Only rows that may be due: a renewal asked for, none issued, a failed order (each tried
        // again an hour after), or the schedule passed (or not known: issued before renew_at was
        // kept, or rotate_days just changed). `due_at` decides below.
        let rows = self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT {COLUMNS} FROM public_certs WHERE (claimed_until IS NULL OR claimed_until <= ?)
                     AND (renew_requested > COALESCE(renew_served, 0) OR certificate IS NULL OR failed_at IS NOT NULL OR renew_at IS NULL OR renew_at <= ?) AND {}",
                    crate::deleted::live("public_certs.project_id")
                ),
                params![now, now],
                row,
            )
        })?;
        // A replaced certificate that ended has nothing left to revoke.
        if self.db.read(|c| c.query_row("SELECT 1 FROM public_certs WHERE previous_not_after <= ? LIMIT 1", [now], |_| Ok(())).optional())?.is_some() {
            self.db.write(|c| c.execute("UPDATE public_certs SET previous_certificate = NULL, previous_serial = NULL, previous_not_after = NULL WHERE previous_not_after <= ?", [now]))?;
        }
        // The longest due first (then by id), so rows that keep failing, each tried again an hour
        // later, never keep the others out of a pass's five.
        let mut due: Vec<_> = rows.into_iter().filter(|r| r.due_at() <= now).collect();
        due.sort_by(|a, b| (a.due_at(), &a.id).cmp(&(b.due_at(), &b.id)));
        for r in due.into_iter().take(5) {
            match self.order_public_cert(ca.as_ref(), &r) {
                Ok(true) => out.rotated += 1,
                Ok(false) => {}
                Err(e) => {
                    out.failed += 1;
                    tracing::warn!(project = %r.project, cert = %r.id, "a public certificate's order failed: {e}");
                }
            }
        }
        // Keys whose certificate isn't their registration's current one: just renewed, left behind
        // by a node that stopped halfway, or linked as a renewal came in. Only registrations that
        // may have one are looked at (none on a server without issued certificates), each in its
        // own project's keys, and by one node at a time.
        let now = self.db.now_ms()?;
        let due: Vec<(String, String, String, Option<i64>)> = self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT id, project_id, serial, rolled_at FROM public_certs WHERE serial IS NOT NULL AND COALESCE(rolled_at, 0) <= ?
                     AND (COALESCE(rolled_serial, '') <> serial OR COALESCE(linked_at, 0) + ? >= COALESCE(rolled_at, 0) OR COALESCE(rolled_at, 0) + ? <= ?) AND {}",
                    crate::deleted::live("public_certs.project_id")
                ),
                params![now, LINK_GRACE_MS, RECHECK_MS, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        let mut seen = std::collections::BTreeSet::new();
        for (id, project, serial, rolled_at) in due {
            let hold = self.db.now_ms()? + ROLL_HOLD_MS;
            if self.db.write(|c| c.execute("UPDATE public_certs SET rolled_at = ? WHERE id = ? AND serial = ? AND COALESCE(rolled_at, 0) = ?", params![hold, id, serial, rolled_at.unwrap_or(0)]))? != 1 {
                continue;
            }
            let mut rolled = true;
            for (slug, path, key, state) in self.public_cert_keys(&project, &id)? {
                let Some(state) = state.and_then(|s| serde_json::from_str::<Json>(&s).ok()) else { continue };
                let has = state.get("handle").and_then(|h| h.get("serial")).and_then(Json::as_str);
                let cred = state.get("credential").and_then(Json::as_str).unwrap_or_default().to_string();
                if has == Some(serial.as_str()) || !self.first_of(&mut seen, &project, &slug, &path, &key, &cred)? {
                    continue;
                }
                match self.rotate_stored(&project, &slug, &path, &key) {
                    Ok(_) => out.rotated += 1,
                    Err(e) => {
                        rolled = false;
                        out.failed += 1;
                        tracing::warn!(%project, env = %slug, %key, "rotating a key to its renewed public certificate failed: {e}");
                        self.note_rotation(&project, &slug, &path, &key, Some(&e.to_string()), false);
                    }
                }
            }
            // Rolled: settled until a renewal, a link or the recheck. Not: tried again next pass.
            let done = self.db.now_ms()?;
            self.db.write(|c| match rolled {
                true => c.execute("UPDATE public_certs SET rolled_at = ?, rolled_serial = ? WHERE id = ? AND rolled_at = ?", params![done, serial, id, hold]),
                false => c.execute("UPDATE public_certs SET rolled_at = ? WHERE id = ? AND rolled_at = ?", params![done, id, hold]),
            })?;
        }
        Ok(out)
    }

    /// Claim, order and keep one registration's certificate. `Ok(false)`: another node holds it,
    /// or another order holds one of its Route 53 record sets or RFC 2136 names.
    fn order_public_cert(&self, ca: &dyn PublicCa, r: &Row) -> Result<bool> {
        let now = self.db.now_ms()?;
        let claimed = self.db.write(|c| {
            Ok::<_, Error>(
                c.execute(
                    "UPDATE public_certs SET claimed_until = ? WHERE id = ? AND (claimed_until IS NULL OR claimed_until <= ?) AND COALESCE(serial, '') = ? AND renew_requested = ?",
                    params![now + CLAIM_MS, r.id, now, r.serial.clone().unwrap_or_default(), r.asks],
                )? == 1,
            )
        })?;
        if !claimed {
            return Ok(false);
        }
        let holder = names::new_id("dnc", 12);
        let result = self.order_claimed(ca, r, &holder);
        if r.dns.claims() {
            let _ = self.db.write(|c| c.execute("DELETE FROM public_cert_dns_claims WHERE holder = ?", [&holder]));
        }
        let now = self.db.now_ms()?;
        match result {
            Ok(true) => Ok(true),
            Ok(false) => {
                // Held: the next pass tries again. Held past an hour, it's the registration's
                // problem, as a failed order is (with the hour's wait before the next try).
                let since: Option<i64> = self.db.read(|c| c.query_row("SELECT dns_held_since FROM public_certs WHERE id = ?", [&r.id], |x| x.get(0)).optional())?.flatten();
                if since.is_some_and(|t| now - t >= HELD_PROBLEM_MS) {
                    let why = match r.dns {
                        DnsProvider::Rfc2136 => "another order has held its RFC 2136 challenge records for over an hour (a registration of the same names on the same server and zone)",
                        _ => "another order has held its Route 53 challenge records for over an hour (a registration of the same names in the same hosted zone)",
                    };
                    self.order_failed(r, why, false, now)?;
                }
                Ok(false)
            }
            Err(e) => {
                // Never the order's details beyond what the error says (it names no credential).
                let why: String = e.to_string().chars().take(300).collect();
                self.order_failed(r, &why, true, now)?;
                Err(e)
            }
        }
    }

    /// An order that failed (`ordered`: it was claimed and tried) or was held too long, as `why`:
    /// on the registration (`last_error`, the hour's wait), in the audit log, and on every key it
    /// renews (rotation.failed, and health's rotation_failing). A renewal asked for stays asked for
    /// (tried again after the hour, until one succeeds); a held one has no claim to let go.
    fn order_failed(&self, r: &Row, why: &str, ordered: bool, now: i64) -> Result<()> {
        let caller = Caller::consumer(JOB);
        let _ = self.db.write(|c| {
            match ordered {
                true => c.execute("UPDATE public_certs SET claimed_until = NULL, last_error = ?, failed_at = ? WHERE id = ?", params![why, now, r.id])?,
                false => c.execute("UPDATE public_certs SET last_error = ?, failed_at = ? WHERE id = ?", params![why, now, r.id])?,
            };
            audit::record(c, self.keys()?, &r.project, &caller, "public_cert.failed", None, None, &[], &format!("ordering public certificate {} failed: {why}", r.name), now)
        });
        if r.has_cert {
            for (slug, path, key, _) in self.public_cert_keys(&r.project, &r.id)? {
                self.note_rotation(&r.project, &slug, &path, &key, Some(&format!("renewing public certificate {} failed: {why}", r.name)), false);
            }
        }
        Ok(())
    }

    /// Route 53 keeps a name's values in one set per hosted zone, read and written whole: two of
    /// roll's orders writing it at once would drop one's value. So an order holds its record sets
    /// (zone and name: a same-named zone in another account is another set) for as long as it
    /// holds the registration (released after cleanup). `false`: another order holds one; the
    /// registration is let go, and when it was first held kept. RFC 2136 adds and removes single
    /// values, so its orders can't drop each other's; they hold their names all the same (by server
    /// and zone), so one name never carries two of roll's challenges at once.
    fn claim_records(&self, r: &Row, holder: &str, records: &[(String, String)]) -> Result<bool> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            for (zone, name) in records {
                if c.query_row("SELECT 1 FROM public_cert_dns_claims WHERE zone = ? AND name = ? AND until > ?", params![zone, name, now], |_| Ok(())).optional()?.is_some() {
                    c.execute("UPDATE public_certs SET claimed_until = NULL, dns_held_since = COALESCE(dns_held_since, ?) WHERE id = ?", params![now, r.id])?;
                    return Ok::<_, Error>(false);
                }
            }
            for (zone, name) in records {
                c.execute(
                    "INSERT INTO public_cert_dns_claims (zone, name, holder, until) VALUES (?, ?, ?, ?) ON CONFLICT (zone, name) DO UPDATE SET holder = excluded.holder, until = excluded.until",
                    params![zone, name, holder, now + CLAIM_MS],
                )?;
            }
            c.execute("UPDATE public_certs SET dns_held_since = NULL WHERE id = ?", [&r.id])?;
            Ok(true)
        })
    }

    /// `false`: another order holds one of its Route 53 record sets or RFC 2136 names
    /// ([`Secrets::claim_records`]).
    fn order_claimed(&self, ca: &dyn PublicCa, r: &Row, holder: &str) -> Result<bool> {
        let dek = self.project(&r.project)?;
        // Ordering acts for whoever registered it, as they are now.
        if !self.registration_reaches(&r.created_by, &[(Action::Admin, Scope::whole(&r.project))])? {
            return Err(Error::Link(format!("public certificate {} was registered by {}, who may no longer manage this project: an admin registers it again", r.name, r.created_by)));
        }
        let dns = self.dns_credential(&dek, r, &format!("public-cert-{}", r.id))?;
        if r.dns.claims() {
            let records = challenge_records(&r.domains);
            let zones = match dns.rfc2136_zone() {
                Some(zone) => vec![zone; records.len()],
                None => ca.zones(&dns, &records).map_err(Error::Link)?,
            };
            if zones.len() != records.len() {
                return Err(Error::Link("the DNS provider didn't name a zone for every challenge record".into()));
            }
            if !self.claim_records(r, holder, &zones.into_iter().zip(records).collect::<Vec<_>>())? {
                return Ok(false);
            }
        }
        let eab_key: Option<Vec<u8>> = self.db.read(|c| c.query_row("SELECT eab_key FROM public_certs WHERE id = ?", [&r.id], |x| x.get(0)))?;
        let eab_key = eab_key.map(|k| dek.open(&aad(&r.project, &r.id, &format!("eab:{}", r.directory)), &k)).transpose()?;
        let account: Option<Vec<u8>> = self.db.read(|c| c.query_row("SELECT credentials FROM public_cert_accounts WHERE project_id = ? AND directory = ?", [&r.project, &r.directory], |x| x.get(0)).optional())?;
        let account = account.map(|a| dek.open(&account_aad(&r.project, &r.directory), &a)).transpose()?;
        let ordered = ca
            .order(Order { directory: &r.directory, names: &r.domains, account: account.as_ref(), eab: r.eab_kid.as_deref().zip(eab_key.as_ref()), dns: &dns })
            .map_err(Error::Link)?;
        let now = self.db.now_ms()?;
        // The account first: a certificate kept without it would make the next order a new account.
        if let Some(a) = &ordered.account {
            let sealed = dek.seal(&account_aad(&r.project, &r.directory), a);
            self.db.write(|c| c.execute("INSERT INTO public_cert_accounts (project_id, directory, credentials, created_at) VALUES (?, ?, ?, ?) ON CONFLICT (project_id, directory) DO NOTHING", params![r.project, r.directory, sealed, now]))?;
        }
        let (certificate, ca_chain, leaf) = split_chain(ordered.chain.expose())?;
        // What the CA signed must be what was asked for, and current.
        let mut asked = r.domains.clone();
        asked.sort();
        let mut got = leaf.names.clone();
        got.sort();
        got.dedup();
        if asked != got {
            return Err(Error::Link(format!("the CA's certificate names {}, not {}", got.join(", "), asked.join(", "))));
        }
        if leaf.not_after <= now {
            return Err(Error::Link("the CA's certificate has already ended".into()));
        }
        let stored = Value::new(serde_json::to_string(&Stored { certificate, ca_chain, private_key: ordered.private_key.expose().to_string() }).expect("JSON"));
        let sealed = dek.seal(&aad(&r.project, &r.id, "certificate"), &stored);
        let caller = Caller::consumer(JOB);
        let end = time::OffsetDateTime::from_unix_timestamp(leaf.not_after / 1000).map(|t| t.date().to_string()).unwrap_or_default();
        let renew_at = scheduled(now, leaf.not_before, leaf.not_after, r.rotate_days);
        let kept = self.db.write(|c| {
            // Its names changed while it was ordered: a certificate for the old ones isn't kept, and
            // the change's renewal stays asked for (the next pass orders the new names).
            let domains: Option<String> = c.query_row("SELECT domains FROM public_certs WHERE id = ?", [&r.id], |x| x.get(0)).optional()?;
            if domains.and_then(|d| serde_json::from_str::<Vec<String>>(&d).ok()).as_ref() != Some(&r.domains) {
                c.execute("UPDATE public_certs SET claimed_until = NULL WHERE id = ?", [&r.id])?;
                return Ok::<_, Error>(false);
            }
            c.execute(
                // The certificate it replaces stays (sealed) until it ends: it may still need revoking.
                // The renewals asked for up to the one it was claimed for are served; later ones stay.
                // The schedule is kept unless rotate_days changed meanwhile (the next statement: then
                // due_at decides).
                "UPDATE public_certs SET previous_certificate = certificate, previous_serial = serial, previous_not_after = not_after, certificate = ?, serial = ?, not_before = ?, not_after = ?, issued_at = ?,
                 renew_served = ?, renew_at = ?, claimed_until = NULL, last_error = NULL, failed_at = NULL WHERE id = ?",
                params![sealed, leaf.serial, leaf.not_before, leaf.not_after, now, r.asks, renew_at, r.id],
            )?;
            c.execute("UPDATE public_certs SET renew_at = NULL WHERE id = ? AND COALESCE(rotate_days, -1) <> ?", params![r.id, r.rotate_days.map_or(-1, |d| d as i64)])?;
            audit::record(c, self.keys()?, &r.project, &caller, "public_cert.issued", None, None, &[], &format!("{} issued public certificate {} (serial {}, until {end})", r.directory, r.name, leaf.serial), now)?;
            Ok(true)
        })?;
        if !kept {
            tracing::info!(project = %r.project, cert = %r.id, "a public certificate's names changed while it was ordered: the new names are ordered next");
        }
        Ok(kept)
    }

    /// The keys linked to registration `id`.
    fn public_cert_keys(&self, project: &str, id: &str) -> Result<Vec<LinkedKey>> {
        let rows: Vec<(String, LinkedKey)> = self.db.read(|c| {
            c.query(
                "SELECT e.slug, s.path, s.key, s.link, s.link_state FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL WHERE s.project_id = ? AND s.owner = '' AND s.link IS NOT NULL AND s.link LIKE ? AND s.link LIKE ?",
                params![project, format!("%\"kind\":\"{KIND}\"%"), format!("%\"ref\":\"{id}\"%")],
                |r| Ok((r.get(3)?, (r.get(0)?, r.get(1)?, r.get(2)?, r.get(4)?))),
            )
        })?;
        Ok(rows.into_iter().filter(|(l, _)| serde_json::from_str::<Link>(l).is_ok_and(|l| l.kind == KIND && l.r#ref == id)).map(|(_, k)| k).collect())
    }
}

/// What became of a revocation sent to the CA.
enum Sent {
    Revoked,
    /// Another node holds it (claimed), or it's gone.
    Held,
    Failed(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewals_asked_for_are_capped() {
        let (h, now) = (HOUR_MS, 100 * WEEK_MS);
        assert_eq!(renewal_cap(&[], now, false), None);
        // One an hour, whoever asked.
        assert_eq!(renewal_cap(&[(now - h / 2, false)], now, false), Some(now + h / 2));
        assert_eq!(renewal_cap(&[(now - h / 2, true)], now, false), Some(now + h / 2));
        // Three a week.
        let week = [(now - 5 * 86_400_000, false), (now - 3 * 86_400_000, false), (now - 2 * h, false)];
        assert_eq!(renewal_cap(&week, now, false), Some(now - 5 * 86_400_000 + WEEK_MS));
        // The week's first leak renewal comes at once, even after a person's just before it.
        assert_eq!(renewal_cap(&week, now, true), None, "the week's first leak renewal isn't held by the count");
        assert_eq!(renewal_cap(&[(now - h / 2, false)], now, true), None);
        // Leaks count with the rest: a later one is held by the hour and by the week.
        assert_eq!(renewal_cap(&[(now - h / 2, true)], now, true), Some(now + h / 2));
        let leaky = [(now - 5 * 86_400_000, true), (now - 3 * 86_400_000, true), (now - 2 * h, false)];
        assert_eq!(renewal_cap(&leaky, now, true), Some(now - 5 * 86_400_000 + WEEK_MS));
        assert_eq!(renewal_cap(&leaky, now, false), Some(now - 5 * 86_400_000 + WEEK_MS), "leaks count toward people's cap");
        assert_eq!(renewal_cap(&leaky[..2], now, true), None, "two of three: one more may come");
    }

    #[test]
    fn names_and_renewals() {
        let d = |v: &[&str]| check_domains(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), DnsProvider::Cloudflare);
        assert_eq!(d(&["API.Example.com.", "*.example.com", "api.example.com"]).unwrap(), vec!["api.example.com", "*.example.com"]);
        for bad in ["localhost", "10.0.0.1", "a.*.example.com", "-x.example.com", "x_y.example.com", ""] {
            assert!(d(&[bad]).is_err(), "{bad}");
        }
        // Let's Encrypt's 90 days: two thirds by default, at most 76; six-day ones at most 3.
        assert_eq!((renew_days(None, 90), renew_days(Some(80), 90), renew_days(Some(30), 90)), (60, 76, 30));
        assert_eq!(renew_days(None, 6), 3);
    }
}
