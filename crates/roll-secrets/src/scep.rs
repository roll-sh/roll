//! SCEP (RFC 8894) on a project's CAs (docs/secrets.md, "SCEP"), as step-ca's, EJBCA's and
//! Smallstep's are: MDMs (Intune, Jamf, Apple's own SCEP payload) enrol fleets of phones, laptops
//! and Wi-Fi clients where ACME and EST don't reach.
//!
//! - Per CA, at `/v1/secrets/scep/{ca}?operation=…` (and `/v1/secrets/scep/{ca}/{binding}`, a
//!   binding's own URL), GET or POST: `GetCACaps`, `GetCACert` and `PKIOperation`. No alias on
//!   rolld's host: every SCEP client takes a whole URL, and a top-level `/scep` would shadow roll
//!   code's owners' pages.
//! - A message is signed by the device and encrypted to the CA's SCEP RA certificate, issued by the
//!   CA: an RSA-2048 key of its own (`scep_ras`), sealed with the project's data key, never the CA's
//!   signing key. The RA is made at its first use, and again when the CA's certificate changes
//!   (a renewal, a rekey, an intermediate's new chain), when it nears its end, or when an admin
//!   revokes it from the CA's list; an older one still opens what was encrypted to it until it
//!   ends. `GetCACert` answers the RA's certificate, then the CA's chain. cms.rs reads the
//!   messages (BER, bounded) and writes the answers.
//! - Every answer is final: SUCCESS with the certificate, or FAILURE with a failInfo and a sentence
//!   (failInfoText) naming no secret. Never PENDING: nothing waits for a person.
//! - A device enrols (PKCSReq) with a binding's challenge password (`scep_bindings`), made by an
//!   admin of the CA's project with EST's rules (a one-time code by default, `max_uses` or
//!   `reusable`, a batch of codes, names, an end): the challenge is the binding's password alone,
//!   found by its hash within the CA (it's 32 random bytes, so the hash is all roll keeps), at
//!   the CA's URL. A binding may instead ask a webhook of the tenant's (Intune's dynamic
//!   challenges): its devices use the binding's own URL, and each request's challenge and CSR are
//!   posted, signed, to the URL the admin chose (rolld's guarded client: HTTPS, public addresses,
//!   no redirects, a timeout, a bounded answer); it enrols only on a 2xx whose JSON says `allow`
//!   for that request's id.
//! - Issuing goes through the CA's signing path as EST's does: only the CSR's key and its
//!   subjectAltName names (DNS names, IP addresses), within the CA's policy and the binding's
//!   names; the CA's usages and lifetime; `source: "scep"`, a use taken in the write that records
//!   it, audited.
//! - A renewal (RenewalReq, or a PKCSReq with no challenge signed by a certificate that isn't
//!   self-signed, as sscep and network gear send it) is signed by the certificate it renews, with its key: that's the proof
//!   of the old key EST lacks without TLS client authentication, so a binding renews onto a new
//!   key too unless its admin made it same-key (`renew_same_key`). The certificate must be this
//!   CA's (its key now, or a rekeyed root's older one), enrolled over SCEP, valid, unrevoked, not
//!   renewed before, and the CSR must have exactly its names. Its binding must still be live; no
//!   use is taken. The renewed certificate is revoked as superseded in the same write, and a
//!   binding takes at most [`RENEWS_PER_HOUR`] renewals an hour.
//! - No TLS proxy: SCEP secures the message itself (the challenge and CSR are encrypted to the RA,
//!   the answer to the device's key), so whatever ends TLS on the way reads nothing and changes
//!   nothing it could use, and a renewal's proof is the old key's signature, not a TLS handshake.

use crate::access::{Action, Caller, Scope};
use crate::pki::{self, Policy};
use crate::{Error, Result, Secrets, Value, audit, names};
use axum::Router;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cms::{FailInfo, Failure, Kind, Status};
use code_sql::{Conn, OptionalExtension, params};
use roll_crypto::sha2::Digest as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use zeroize::Zeroizing;

pub(crate) mod cms;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scep_bindings (
    id TEXT PRIMARY KEY,
    ca_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    challenge_hash TEXT,
    label TEXT NOT NULL,
    names TEXT,
    expires_at INTEGER,
    max_uses INTEGER,
    uses INTEGER NOT NULL,
    renew_same_key INTEGER NOT NULL,
    batch TEXT,
    webhook_host TEXT,
    webhook_url BLOB,
    webhook_secret BLOB,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    revoked_at INTEGER,
    revoked_by TEXT,
    used_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS scep_bindings_ca ON scep_bindings (ca_id);
CREATE UNIQUE INDEX IF NOT EXISTS scep_bindings_challenge ON scep_bindings (challenge_hash);
CREATE TABLE IF NOT EXISTS scep_certs (
    ca_id TEXT NOT NULL,
    serial TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    names TEXT NOT NULL,
    not_after INTEGER NOT NULL,
    key_hash TEXT NOT NULL,
    renewed_at INTEGER,
    PRIMARY KEY (ca_id, serial)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS scep_certs_binding ON scep_certs (binding_id, renewed_at);
CREATE TABLE IF NOT EXISTS scep_ras (
    id TEXT PRIMARY KEY,
    ca_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    certificate BLOB NOT NULL,
    serial TEXT NOT NULL,
    private_key BLOB NOT NULL,
    issuer TEXT NOT NULL,
    not_after INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS scep_ras_ca ON scep_ras (ca_id, created_at);
";

/// The largest request read: a pkiMessage (DER), or GET's base64 of one.
const BODY_MAX: usize = 64 * 1024;
/// Bindings on one CA that can still enrol, as EST's.
const BINDINGS_MAX: i64 = 5_000;
pub const BATCH_MAX: u32 = 1_000;
const LISTED_MAX: i64 = 2_000;
const BINDING_NAMES_MAX: usize = 50;
const USES_MAX: u32 = 100_000;
/// Renewals one binding takes in an hour: each revokes what it renews, which stays on the CRL.
pub const RENEWS_PER_HOUR: i64 = 100;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// An RA certificate lives a year at most (never past the CA's), and a new one is made 30 days
/// before it ends.
const RA_DAYS: i64 = 365;
const RA_RENEW_MS: i64 = 30 * DAY_MS;
/// A challenge is a binding's password (64 hex digits), or a webhook binding's (Intune's are a
/// few KiB).
const CHALLENGE_MAX: usize = 8 * 1024;
/// A webhook's answer.
const WEBHOOK_ANSWER_MAX: usize = 4 * 1024;

/// What `GetCACaps` answers: only what roll does. `SCEPStandard` says AES, SHA-256 and POST.
const CAPS: &str = "POSTPKIOperation\nSHA-256\nSHA-512\nAES\nRenewal\nSCEPStandard\n";

/// A SCEP binding: what a device enrolling with its challenge may enrol. Its challenge is shown
/// once.
#[derive(Debug, Serialize)]
pub struct Binding {
    /// `scep_…`; a webhook binding's devices use its own URL, which names it.
    pub id: String,
    pub label: String,
    /// The names it may enrol (each takes itself and every name under it); none: the CA's policy.
    pub names: Option<Vec<String>>,
    pub expires_at: Option<i64>,
    /// Enrolments it makes: 1 for a one-time code, the default; none: no cap. Renewals take none.
    pub max_uses: Option<i64>,
    pub uses: i64,
    /// A renewal keeps the key it renews. Off (the default): a new key too, which the request's
    /// signature by the old key allows.
    pub renew_same_key: bool,
    /// The host a webhook binding asks about each challenge (the URL itself is kept sealed).
    pub webhook: Option<String>,
    pub batch: Option<String>,
    pub created_at: i64,
    pub created_by: String,
    pub revoked_at: Option<i64>,
    pub revoked_by: Option<String>,
    pub used_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBinding {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub names: Option<Vec<String>>,
    #[serde(default)]
    pub days: Option<u32>,
    #[serde(default)]
    pub max_uses: Option<u32>,
    #[serde(default)]
    pub reusable: bool,
    #[serde(default)]
    pub count: Option<u32>,
    #[serde(default)]
    pub renew_same_key: Option<bool>,
    /// An HTTPS URL that decides each challenge (Intune's dynamic ones): the binding has no
    /// challenge of its own, and a cap (`max_uses`) or `reusable` must be said.
    #[serde(default)]
    pub webhook: Option<String>,
}

/// A new binding, its challenge or its webhook's secret shown this once, and the URL a device's
/// profile takes.
#[derive(Debug, Serialize)]
pub struct NewKey {
    #[serde(flatten)]
    pub binding: Binding,
    /// The challenge password (a static-challenge binding's): in the answer, never in a `Debug`.
    pub challenge: Option<Value>,
    /// The key the webhook's requests are signed with (`X-Roll-Signature-256`).
    pub webhook_secret: Option<Value>,
    /// The SCEP URL: the CA's, or the binding's own for a webhook binding.
    pub url: String,
}

#[derive(Debug, Serialize)]
pub struct Settings {
    /// `<ROLL_CODE_PUBLIC_URL>/v1/secrets/scep/{ca}`.
    pub url: String,
    pub bindings: Vec<Binding>,
    pub total: i64,
    /// The RA certificate devices encrypt to now, once one is made.
    pub ra: Option<RaInfo>,
}

#[derive(Debug, Serialize)]
pub struct RaInfo {
    pub serial: String,
    pub not_after: i64,
    /// Its certificate (PEM).
    pub certificate: String,
}

pub(crate) fn ra_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:scep-ra:{project}:{id}")
}

pub(crate) fn webhook_aad(project: &str, id: &str, what: &str) -> String {
    format!("roll-secrets:scep-webhook:{project}:{id}:{what}")
}

/// A challenge as kept: its hash, within its CA.
fn challenge_hash(ca: &str, challenge: &str) -> String {
    hex(&roll_crypto::sha2::Sha256::digest(format!("roll-secrets:scep-challenge\0{ca}\0{challenge}").as_bytes()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

const BINDING_COLUMNS: &str = "id, label, names, expires_at, max_uses, uses, renew_same_key, webhook_host, batch, created_at, created_by, revoked_at, revoked_by, used_at";

fn binding_row(r: &code_sql::Row<'_>) -> code_sql::Result<Binding> {
    Ok(Binding {
        id: r.get(0)?,
        label: r.get(1)?,
        names: r.get::<_, Option<String>>(2)?.and_then(|n| serde_json::from_str(&n).ok()),
        expires_at: r.get(3)?,
        max_uses: r.get(4)?,
        uses: r.get(5)?,
        renew_same_key: r.get::<_, i64>(6)? != 0,
        webhook: r.get(7)?,
        batch: r.get(8)?,
        created_at: r.get(9)?,
        created_by: r.get(10)?,
        revoked_at: r.get(11)?,
        revoked_by: r.get(12)?,
        used_at: r.get(13)?,
    })
}

/// Whether a binding's `names` take `name` (as EST's).
fn binding_allows(names: &[String], name: &str) -> bool {
    if name.parse::<std::net::IpAddr>().is_ok() {
        return names.iter().any(|n| n == name);
    }
    let bare = name.strip_prefix("*.").unwrap_or(name);
    names.iter().any(|n| bare == n || bare.ends_with(&format!(".{n}")))
}

fn ders(pem: &str) -> Vec<Vec<u8>> {
    x509_parser::pem::Pem::iter_from_buffer(pem.trim().as_bytes()).filter_map(std::result::Result::ok).filter(|p| p.label == "CERTIFICATE").map(|p| p.contents).collect()
}

fn pem(der: &[u8]) -> String {
    use base64::Engine;
    let s = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = s.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).expect("base64")).collect();
    format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n"))
}

/// An answer that isn't a CertRep: an HTTP status and a plain sentence naming no secret.
#[derive(Debug)]
pub(crate) struct Refused {
    status: u16,
    message: String,
}

impl Refused {
    fn new(status: u16, message: impl Into<String>) -> Refused {
        Refused { status, message: message.into() }
    }
}

impl From<Error> for Refused {
    fn from(e: Error) -> Refused {
        match e {
            Error::NotFound(m) => Refused::new(404, m),
            Error::BadRequest(m) => Refused::new(400, m),
            Error::Unavailable(m) => Refused::new(503, m),
            e => {
                tracing::error!("roll secrets SCEP: {e}");
                Refused::new(500, "roll couldn't answer this request; try again")
            }
        }
    }
}

impl From<code_sql::Error> for Refused {
    fn from(e: code_sql::Error) -> Refused {
        Refused::from(Error::from(e))
    }
}

/// Why a request stops: a CertRep saying FAILURE, or (roll's own trouble) an HTTP error a client
/// tries again after.
enum Stop {
    Fail(Failure),
    Http(Refused),
}

impl From<Failure> for Stop {
    fn from(f: Failure) -> Stop {
        Stop::Fail(f)
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        match e {
            Error::BadRequest(m) | Error::Forbidden(m) | Error::NotFound(m) | Error::Conflict(_, m) | Error::TooMany(m) => Stop::Fail(Failure::new(FailInfo::BadRequest, m)),
            e => Stop::Http(Refused::from(e)),
        }
    }
}

impl From<code_sql::Error> for Stop {
    fn from(e: code_sql::Error) -> Stop {
        Stop::from(Error::from(e))
    }
}

fn refuse(text: impl Into<String>) -> Stop {
    Stop::Fail(Failure::new(FailInfo::BadRequest, text))
}

/// The CA's SCEP RA, opened: its certificate (DER) and key (PKCS#8 DER).
struct Ra {
    certificate: Vec<u8>,
    key: Zeroizing<Vec<u8>>,
}

/// A new RA: its id, certificate (DER), serial, sealed key and end.
type MadeRa = (String, Vec<u8>, String, Vec<u8>, i64);

/// A CSR read for SCEP: checked, its key, its names and its challenge.
struct Csr {
    der: Vec<u8>,
    spki: Vec<u8>,
    key_hash: String,
    names: Vec<String>,
    challenge: Option<String>,
}

/// A PKCS#10 CSR (DER): its signature checked with its own key through roll_crypto (RSA, ECDSA
/// P-256 or P-384), its subjectAltName's DNS names and IP addresses (anything else named there is
/// refused, as EST's; other extensions are the CA's to decide and aren't read), and its
/// challengePassword.
fn read_csr(der: &[u8]) -> std::result::Result<Csr, Failure> {
    use x509_parser::prelude::*;
    let bad = |t: &str| Failure::new(FailInfo::BadRequest, t);
    let (rest, csr) = X509CertificationRequest::from_der(der).map_err(|_| bad("the request's content isn't a PKCS#10 CSR"))?;
    if !rest.is_empty() {
        return Err(bad("the request's content isn't a PKCS#10 CSR"));
    }
    let info = &csr.certification_request_info;
    let spki = info.subject_pki.raw;
    let sig = csr.signature_algorithm.algorithm.to_id_string();
    let key = info.subject_pki.algorithm.algorithm.to_id_string();
    let curve = info.subject_pki.algorithm.parameters.as_ref().and_then(|p| p.as_oid().ok()).map(|o| o.to_id_string());
    let bits = info.subject_pki.subject_public_key.data.as_ref();
    let signed = info.raw;
    let sig_value = csr.signature_value.data.as_ref();
    let ok = match (key.as_str(), curve.as_deref(), sig.as_str()) {
        ("1.2.840.113549.1.1.1", _, "1.2.840.113549.1.1.11") => cms::rsa_verifies(spki, cms::Hash::Sha256, signed, sig_value),
        ("1.2.840.113549.1.1.1", _, "1.2.840.113549.1.1.12") => cms::rsa_verifies(spki, cms::Hash::Sha384, signed, sig_value),
        ("1.2.840.113549.1.1.1", _, "1.2.840.113549.1.1.13") => cms::rsa_verifies(spki, cms::Hash::Sha512, signed, sig_value),
        ("1.2.840.10045.2.1", Some("1.2.840.10045.3.1.7"), "1.2.840.10045.4.3.2") => {
            roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1, bits).verify(signed, sig_value).is_ok()
        }
        ("1.2.840.10045.2.1", Some("1.3.132.0.34"), "1.2.840.10045.4.3.3") => {
            roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P384_SHA384_ASN1, bits).verify(signed, sig_value).is_ok()
        }
        _ => return Err(Failure::new(FailInfo::BadAlg, "a CSR is signed with SHA-256, SHA-384 or SHA-512 by an RSA key, or by an ECDSA P-256 or P-384 key with its own curve's hash")),
    };
    if !ok {
        return Err(Failure::new(FailInfo::BadMessageCheck, "the CSR's signature doesn't verify with its own key"));
    }
    let mut names = vec![];
    for ext in csr.requested_extensions().into_iter().flatten() {
        if let ParsedExtension::SubjectAlternativeName(san) = ext {
            for n in &san.general_names {
                names.push(match n {
                    GeneralName::DNSName(d) => d.to_ascii_lowercase(),
                    GeneralName::IPAddress(b) => match b.len() {
                        4 => std::net::IpAddr::from(<[u8; 4]>::try_from(*b).expect("4")).to_string(),
                        16 => std::net::IpAddr::from(<[u8; 16]>::try_from(*b).expect("16")).to_string(),
                        _ => return Err(bad("an IP address in the CSR's subjectAltName is 4 or 16 bytes")),
                    },
                    _ => return Err(bad("a CSR's names are DNS names and IP addresses (subjectAltName), nothing else: set the profile's subject alternative name to DNS")),
                });
            }
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Err(bad("a CSR names what it's for in subjectAltName (DNS names, or IP addresses where the CA allows them); the subject's CN isn't read"));
    }
    let mut challenge = None;
    for a in info.iter_attributes() {
        if let ParsedCriAttribute::ChallengePassword(c) = a.parsed_attribute() {
            if challenge.is_some() || c.0.len() > CHALLENGE_MAX {
                return Err(bad("a CSR has one challengePassword, 8 KiB at most"));
            }
            challenge = Some(c.0.clone());
        }
    }
    Ok(Csr { der: der.to_vec(), spki: spki.to_vec(), key_hash: hex(&roll_crypto::sha2::Sha256::digest(bits)), names, challenge })
}

/// A binding that may act now.
struct Live {
    id: String,
    project: String,
    label: String,
    names: Option<Vec<String>>,
    created_by: String,
    policy: Policy,
    ca_name: String,
    renew_same_key: bool,
    /// Its webhook's URL and secret, opened.
    webhook: Option<(Value, Value)>,
}

impl Live {
    fn takes(&self, name: &str) -> std::result::Result<(), String> {
        if !self.policy.allows(name) {
            let ips = if self.policy.allow_ip { " and IP addresses" } else { "" };
            return Err(format!("{} doesn't sign for {name}: it takes names under {}{ips}", self.ca_name, self.policy.domains.join(", ")));
        }
        if let Some(names) = &self.names
            && !binding_allows(names, name)
        {
            return Err(format!("this binding doesn't take {name}: it takes {}", names.join(", ")));
        }
        Ok(())
    }
}

/// How a request names its binding.
enum Find<'a> {
    /// Its challenge, at the CA's URL: a static binding's, by hash.
    Challenge(&'a str),
    /// The binding's own URL, and the enrolment's challenge (a static binding's must match it).
    Named(&'a str, &'a str),
    /// A renewal: the binding that enrolled the certificate it renews.
    Enrolled(&'a str),
}

fn scep_caller(binding: &str, ip: &Option<String>) -> Caller {
    let mut c = Caller::consumer(&format!("scep:{binding}"));
    c.runtime = false;
    c.ip = ip.clone();
    c
}

impl Secrets {
    fn scep_url(&self, ca: &str) -> Result<String> {
        let api = self.public_api.get().ok_or_else(|| Error::Unavailable("SCEP needs rolld's public address (ROLL_CODE_PUBLIC_URL)".into()))?;
        Ok(format!("{}/v1/secrets/scep/{ca}", api.trim_end_matches('/')))
    }

    pub fn scep_settings(&self, project: &str, ca: &str, caller: &Caller) -> Result<Settings> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.est_ca(Some(project), ca)?;
        let now = self.db.now_ms()?;
        let (bindings, total, ra) = self.db.read(|c| {
            let listed = c.query(&format!("SELECT {BINDING_COLUMNS} FROM scep_bindings WHERE ca_id = ? ORDER BY created_at DESC, id LIMIT ?"), params![ca, LISTED_MAX], binding_row)?;
            let total: i64 = c.query_row("SELECT COUNT(*) FROM scep_bindings WHERE ca_id = ?", [ca], |r| r.get(0))?;
            let ra: Option<(Vec<u8>, String, i64)> = c
                .query_row(
                    "SELECT r.certificate, r.serial, r.not_after FROM scep_ras r LEFT JOIN ca_certs k ON k.ca_id = r.ca_id AND k.serial = r.serial WHERE r.ca_id = ? AND r.not_after > ? AND k.revoked_at IS NULL ORDER BY r.created_at DESC, r.id LIMIT 1",
                    params![ca, now],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok::<_, Error>((listed, total, ra))
        })?;
        let ra = ra.map(|(der, serial, not_after)| RaInfo { serial, not_after, certificate: pem(&der) });
        Ok(Settings { url: self.scep_url(ca)?, bindings, total, ra })
    }

    /// New bindings for `ca` (admin, audited): one, or `count` one-time ones made together. Each
    /// answers its challenge (or its webhook's secret), shown once; roll keeps the challenge's
    /// hash only, and the webhook's URL and secret sealed with the project's data key.
    pub fn add_scep_binding(&self, project: &str, ca: &str, n: NewBinding, caller: &Caller) -> Result<Vec<NewKey>> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let dek = self.project(project)?;
        let (_, ca_name, policy) = self.est_ca(Some(project), ca)?;
        let label = n.label.unwrap_or_default().trim().to_string();
        if label.chars().count() > 64 || label.chars().any(char::is_control) {
            return Err(Error::BadRequest("a binding's label is 64 characters at most".into()));
        }
        let names = match n.names {
            None => None,
            Some(list) => {
                let list: Vec<String> = list.iter().map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
                if list.is_empty() || list.len() > BINDING_NAMES_MAX {
                    return Err(Error::BadRequest(format!("a binding's names are 1–{BINDING_NAMES_MAX} DNS names or IP addresses (leave them out for the CA's whole policy)")));
                }
                if let Some(bad) = list.iter().find(|s| s.starts_with("*.") || !policy.allows(s)) {
                    return Err(Error::BadRequest(format!("{ca_name} doesn't sign for {bad}: a binding's names are within {} (each takes itself and every name under it)", policy.domains.join(", "))));
                }
                Some(list)
            }
        };
        let now = self.db.now_ms()?;
        let expires_at = match n.days {
            Some(d) if !(1..=3650).contains(&d) => return Err(Error::BadRequest("days is 1–3650 (leave it out for a binding that lasts until it's revoked)".into())),
            Some(d) => Some(now + i64::from(d) * DAY_MS),
            None => None,
        };
        let webhook = match n.webhook.as_deref().map(str::trim) {
            None => None,
            Some(url) => {
                let deliver = self.deliver.as_ref().ok_or_else(|| Error::BadRequest("challenge webhooks aren't on this server".into()))?;
                if url.len() > 2048 {
                    return Err(Error::BadRequest("a webhook's URL is 2048 characters at most".into()));
                }
                deliver.check(url)?;
                let host = url.split_once("://").map(|(_, r)| r.split(['/', '?', '#']).next().unwrap_or_default()).unwrap_or_default();
                let host = host.rsplit_once('@').map_or(host, |(_, h)| h).to_string();
                Some((url.to_string(), host))
            }
        };
        let max_uses = match (n.max_uses, n.reusable) {
            (Some(_), true) => return Err(Error::BadRequest("a binding takes max_uses or reusable, not both".into())),
            (Some(u), false) if !(1..=USES_MAX).contains(&u) => return Err(Error::BadRequest(format!("max_uses is 1–{USES_MAX} (leave it out for a one-time binding)"))),
            (Some(u), false) => Some(i64::from(u)),
            (None, true) => None,
            // A webhook decides each enrolment, for a fleet: how many is the admin's to say.
            (None, false) if webhook.is_some() => return Err(Error::BadRequest("a webhook binding enrols a fleet: give max_uses, or reusable for no cap".into())),
            (None, false) => Some(1),
        };
        let count = match n.count {
            None => 1,
            Some(_) if webhook.is_some() => return Err(Error::BadRequest("a webhook binding is one binding: leave count out".into())),
            Some(k) if !(1..=BATCH_MAX).contains(&k) => return Err(Error::BadRequest(format!("count is 1–{BATCH_MAX}"))),
            Some(_) if max_uses != Some(1) => return Err(Error::BadRequest("a batch's bindings are one-time codes: leave max_uses and reusable out".into())),
            Some(k) => k,
        };
        let batch = n.count.map(|_| names::new_id("scepb", 20));
        let renew_same_key = n.renew_same_key.unwrap_or(false);
        // 32 random bytes in hex: a challenge goes in a PrintableString, which has no `_` or `+`.
        let random = || Value::new(hex(&roll_crypto::random_array::<32>()));
        // (id, challenge, its hash, webhook secret, sealed URL, sealed secret)
        type Made = (String, Option<Value>, Option<String>, Option<Value>, Option<Vec<u8>>, Option<Vec<u8>>);
        let made: Vec<Made> = (0..count)
            .map(|_| {
                let id = names::new_id("scep", 20);
                match &webhook {
                    None => {
                        let challenge = random();
                        let hash = challenge_hash(ca, challenge.expose());
                        (id, Some(challenge), Some(hash), None, None, None)
                    }
                    Some((url, _)) => {
                        let secret = random();
                        let sealed_url = dek.seal(&webhook_aad(project, &id, "url"), &Value::new(url.clone()));
                        let sealed_secret = dek.seal(&webhook_aad(project, &id, "secret"), &secret);
                        (id, None, None, Some(secret), Some(sealed_url), Some(sealed_secret))
                    }
                }
            })
            .collect();
        let names_json = names.as_ref().map(crate::json);
        let host = webhook.as_ref().map(|(_, h)| h.clone());
        let wanted = i64::from(count);
        self.db.write(|c| {
            let live: i64 = c.query_row(
                "SELECT COUNT(*) FROM scep_bindings WHERE ca_id = ? AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?) AND (max_uses IS NULL OR uses < max_uses)",
                params![ca, now],
                |r| r.get(0),
            )?;
            if live + wanted > BINDINGS_MAX {
                let room = (BINDINGS_MAX - live).max(0);
                return Err(Error::Conflict("limit", format!("{ca_name} has {live} SCEP bindings that can still enrol, of {BINDINGS_MAX}: revoke some first (room for {room})")));
            }
            for (id, _, hash, _, url, secret) in &made {
                c.execute(
                    "INSERT INTO scep_bindings (id, ca_id, project_id, challenge_hash, label, names, expires_at, max_uses, uses, renew_same_key, batch, webhook_host, webhook_url, webhook_secret, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?, ?)",
                    params![id, ca, project, hash, label, names_json, expires_at, max_uses, i64::from(renew_same_key), batch, host, url, secret, now, caller.did()],
                )?;
            }
            let scope = names.as_ref().map_or_else(|| "the CA's whole policy".to_string(), |n| n.join(", "));
            let label = if label.is_empty() { String::new() } else { format!(" ({label})") };
            let cap = match max_uses {
                None => ", no cap on enrolments".to_string(),
                Some(1) => ", one enrolment".to_string(),
                Some(u) => format!(", {u} enrolments"),
            };
            let rekey = if renew_same_key { ", renewing onto the same key only" } else { "" };
            let how = host.as_ref().map(|h| format!(", each challenge decided by a webhook at {h}")).unwrap_or_default();
            let what = match &batch {
                Some(b) => format!("made {count} one-time SCEP binding{} in batch {b}", if count == 1 { "" } else { "s" }),
                None => format!("made SCEP binding {}", made[0].0),
            };
            audit::record(c, self.keys()?, project, caller, "ca.scep.add", None, None, &[], &format!("{ca_name}: {what}{label} for {scope}{cap}{rekey}{how}"), now)
        })?;
        let url = self.scep_url(ca)?;
        Ok(made
            .into_iter()
            .map(|(id, challenge, _, secret, _, _)| {
                let binding = Binding { id: id.clone(), label: label.clone(), names: names.clone(), expires_at, max_uses, uses: 0, renew_same_key, webhook: host.clone(), batch: batch.clone(), created_at: now, created_by: caller.did().to_string(), revoked_at: None, revoked_by: None, used_at: None };
                let url = if secret.is_some() { format!("{url}/{id}") } else { url.clone() };
                NewKey { binding, challenge, webhook_secret: secret, url }
            })
            .collect())
    }

    /// Revoke a binding (admin, audited): its next request is refused, a renewal's too.
    pub fn revoke_scep_binding(&self, project: &str, ca: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let (_, ca_name, _) = self.est_ca(Some(project), ca)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let revoked: Option<Option<i64>> = c.query_row("SELECT revoked_at FROM scep_bindings WHERE id = ? AND ca_id = ?", [id, ca], |r| r.get(0)).optional()?;
            match revoked {
                None => Err(Error::NotFound(format!("{ca_name} has no SCEP binding {id}"))),
                Some(Some(_)) => Ok(()),
                Some(None) => {
                    c.execute("UPDATE scep_bindings SET revoked_at = ?, revoked_by = ? WHERE id = ?", params![now, caller.principal, id])?;
                    audit::record(c, self.keys()?, project, caller, "ca.scep.revoke", None, None, &[], &format!("{ca_name}: revoked SCEP binding {id}; it enrols and renews nothing more"), now)
                }
            }
        })
    }

    /// The CA's RAs that open requests, the one to encrypt to now first: made (and recorded in
    /// the CA's list) when there's none for the CA's current certificate that's unrevoked and
    /// more than [`RA_RENEW_MS`] from its end (or as long as the CA's own certificate lasts).
    fn scep_ras(&self, ca: &str) -> std::result::Result<Vec<Ra>, Refused> {
        type Row = (String, Vec<u8>, Vec<u8>, String, i64);
        let now = self.db.now_ms()?;
        let read = |c: &Conn<'_>| -> code_sql::Result<Vec<Row>> {
            c.query(
                "SELECT r.id, r.certificate, r.private_key, r.issuer, r.not_after FROM scep_ras r LEFT JOIN ca_certs k ON k.ca_id = r.ca_id AND k.serial = r.serial
                 WHERE r.ca_id = ? AND r.not_after > ? AND k.revoked_at IS NULL ORDER BY r.created_at DESC, r.id",
                params![ca, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
        };
        let ca_row: Option<(String, String, String)> = self.db.read(|c| c.query_row("SELECT project_id, name, certificate FROM cas WHERE id = ?", [ca], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
        let (project, ca_name, certificate) = ca_row.ok_or_else(|| Refused::new(404, format!("no CA {ca}")))?;
        if certificate.is_empty() {
            return Err(Refused::new(503, "this CA is an intermediate waiting for its certificate"));
        }
        let ca_end = pki::not_after(&certificate)?.unix_timestamp() * 1000;
        let fresh = |rows: &[Row]| rows.first().is_some_and(|(_, _, _, issuer, end)| *issuer == certificate && (*end - now > RA_RENEW_MS || *end >= ca_end - DAY_MS));
        let mut rows = self.db.read(read)?;
        if !fresh(&rows) {
            let made = self.make_ra(ca, &project, &ca_name)?;
            let made_ref = &made;
            let certificate = &certificate;
            rows = self.db.write(|c| {
                let rows = read(c)?;
                // Another node made one meanwhile: theirs.
                if rows.first().is_some_and(|(_, _, _, issuer, end)| issuer == certificate && (*end - now > RA_RENEW_MS || *end >= ca_end - DAY_MS)) {
                    return Ok::<_, Error>(rows);
                }
                let (id, der, serial, sealed, not_after) = made_ref;
                c.execute(
                    "INSERT INTO scep_ras (id, ca_id, project_id, certificate, serial, private_key, issuer, not_after, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![id, ca, project, der, serial, sealed, certificate, not_after, now],
                )?;
                pki::record_in(c, ca, &project, serial, &["SCEP RA".to_string()], "scep-ra", *not_after, "roll", now)?;
                Ok(read(c)?)
            })?;
        }
        let dek = self.project(&project)?;
        let mut out = Vec::new();
        for (id, certificate, sealed, _, _) in rows {
            use base64::Engine;
            // One that doesn't open (a damaged row) is left out, never the reason SCEP stops.
            let Ok(key) = dek.open(&ra_aad(&project, &id), &sealed) else {
                tracing::warn!(ca = %ca, ra = %id, "a SCEP RA's key doesn't open: left out");
                continue;
            };
            let Ok(key) = base64::engine::general_purpose::STANDARD.decode(key.expose()) else { continue };
            out.push(Ra { certificate, key: Zeroizing::new(key) });
        }
        if out.is_empty() {
            return Err(Refused::new(503, "this CA's SCEP key doesn't open"));
        }
        Ok(out)
    }

    /// A new RA: an RSA-2048 key, sealed, and its certificate from the CA (key and data
    /// encipherment, digital signature; a year, never past the CA's own end).
    fn make_ra(&self, ca: &str, project: &str, ca_name: &str) -> Result<MadeRa> {
        use rsa::pkcs8::{DecodePrivateKey as _, EncodePublicKey as _};
        let opened = self.pki()?.open(ca)?;
        let pkcs8 = roll_crypto::rsa::generate_pkcs8(2048).map_err(Error::Internal)?;
        // Its public half, by structure only (RustCrypto's parser; no RSA operation).
        let spki = rsa::RsaPrivateKey::from_pkcs8_der(&pkcs8).map_err(|_| Error::Internal("an RA's key".into()))?.to_public_key().to_public_key_der().map_err(|_| Error::Internal("an RA's key".into()))?;
        let spki = rcgen::SubjectPublicKeyInfo::from_der(spki.as_bytes()).map_err(|e| Error::Internal(format!("an RA's key: {e}")))?;
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, format!("roll secrets {ca_name} SCEP RA"));
        params.distinguished_name.push(rcgen::DnType::OrganizationName, "roll");
        params.is_ca = rcgen::IsCa::ExplicitNoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature, rcgen::KeyUsagePurpose::KeyEncipherment, rcgen::KeyUsagePurpose::DataEncipherment];
        let start = time::OffsetDateTime::now_utc();
        params.not_before = start - time::Duration::minutes(1);
        params.not_after = (start + time::Duration::days(RA_DAYS)).min(opened.end);
        let serial = pki::serial();
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
        params.use_authority_key_identifier_extension = true;
        let ca_key = rcgen::KeyPair::from_pem(opened.key.expose()).map_err(|e| Error::Internal(format!("the CA's key: {e}")))?;
        let issuer = rcgen::Issuer::from_ca_cert_pem(&opened.certificate, &ca_key).map_err(|e| Error::Internal(format!("the CA's certificate: {e}")))?;
        let cert = params.signed_by(&spki, &issuer).map_err(|e| Error::Internal(format!("an RA's certificate: {e}")))?;
        let not_after = (params.not_after.unix_timestamp_nanos() / 1_000_000) as i64;
        let id = names::new_id("scepra", 16);
        let sealed = {
            use base64::Engine;
            self.project(project)?.seal(&ra_aad(project, &id), &Value::new(base64::engine::general_purpose::STANDARD.encode(&pkcs8)))
        };
        Ok((id, cert.der().to_vec(), pki::hex(&serial), sealed, not_after))
    }

    /// `GetCACert`: the RA's certificate, then the CA's and every one above it, as a certs-only
    /// SignedData (DER).
    pub(crate) fn scep_ca_cert(&self, ca: &str) -> std::result::Result<Vec<u8>, Refused> {
        let ras = self.scep_ras(ca)?;
        let row: Option<(String, Option<String>)> = self.db.read(|c| c.query_row("SELECT certificate, chain FROM cas WHERE id = ?", [ca], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let (certificate, parents) = row.ok_or_else(|| Refused::new(404, format!("no CA {ca}")))?;
        let mut certs = vec![ras[0].certificate.clone()];
        certs.extend(ders(&format!("{certificate}{}", parents.unwrap_or_default())));
        Ok(crate::est::certs_only(&certs))
    }

    /// `PKIOperation`: the message read, its envelope opened with the RA it was encrypted to,
    /// then an enrolment or a renewal. Answers a CertRep (DER), signed by that RA: SUCCESS or
    /// FAILURE. Only a message that can't be answered at all (no transaction id), or roll's own
    /// trouble, is an HTTP error.
    pub(crate) fn scep_operation(&self, ca: &str, named: Option<&str>, body: &[u8], ip: Option<String>) -> std::result::Result<Vec<u8>, Refused> {
        self.est_ca(None, ca)?;
        let request = cms::read_request(body).map_err(|e| Refused::new(400, format!("not a SCEP pkiMessage: {e}")))?;
        let ras = self.scep_ras(ca)?;
        let mut used = 0;
        let status = match request.checked {
            Err(f) => Status::Failure(f),
            Ok(signed) => match self.scep_answer(ca, named, &request.echo, signed, &ras, &mut used, &ip) {
                Ok(s) => s,
                Err(Stop::Fail(f)) => Status::Failure(f),
                Err(Stop::Http(r)) => return Err(r),
            },
        };
        cms::cert_rep(&request.echo, &status, &ras[used].certificate, &ras[used].key).map_err(|e| Refused::from(Error::Internal(e)))
    }

    #[allow(clippy::too_many_arguments)]
    fn scep_answer(&self, ca: &str, named: Option<&str>, echo: &cms::Echo, signed: cms::Signed, ras: &[Ra], used: &mut usize, ip: &Option<String>) -> std::result::Result<Status, Stop> {
        let keys: Vec<cms::Ra<'_>> = ras.iter().map(|r| cms::Ra { certificate: &r.certificate, key: &r.key }).collect();
        let opened = cms::open(&signed.envelope, &keys)?;
        *used = opened.ra;
        let csr = read_csr(&opened.content)?;
        // A PKCSReq with no challenge, signed by a certificate that isn't its own (sscep's and
        // network gear's renewal, from before RenewalReq) is a renewal, under the same rules.
        let renewal = signed.kind == Kind::Renew || (csr.challenge.is_none() && !self_signed(&signed.signer));
        let issued = if renewal { self.scep_renew(ca, named, &signed.signer, &csr, ip)? } else { self.scep_enrol(ca, named, echo, &csr, ip)? };
        Ok(Status::Success { issued, to: signed.signer, key_len: opened.key_len })
    }

    /// The binding a request names, looked up now: live (unrevoked, before its end, its maker
    /// still an admin of the project, the project not deleted), and for an enrolment with a use
    /// left. A challenge that names no binding of this CA is refused alike, whatever it is.
    fn scep_live(&self, ca: &str, find: Find<'_>, kind: Kind) -> std::result::Result<Live, Stop> {
        type Row = (String, String, String, Option<String>, Option<i64>, Option<i64>, String, Option<i64>, i64, String, String, i64, i64, Option<String>, Option<Vec<u8>>, Option<Vec<u8>>);
        const COLUMNS: &str = "b.id, b.project_id, b.label, b.names, b.expires_at, b.revoked_at, b.created_by, b.max_uses, b.uses, a.policy, a.name,
            (SELECT COUNT(*) FROM projects p WHERE p.project_id = b.project_id AND p.forgotten_at IS NULL), b.renew_same_key, b.challenge_hash, b.webhook_url, b.webhook_secret";
        let get = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?));
        let (by, key) = match find {
            Find::Challenge(challenge) => ("b.challenge_hash", challenge_hash(ca, challenge)),
            Find::Named(id, _) | Find::Enrolled(id) => ("b.id", id.to_string()),
        };
        let row: Option<Row> = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM scep_bindings b JOIN cas a ON a.id = b.ca_id WHERE {by} = ? AND b.ca_id = ?"), [key.as_str(), ca], get).optional())?;
        let unknown = || refuse("the challenge password isn't one of this CA's SCEP bindings");
        let (id, project, label, names, expires_at, revoked_at, created_by, max_uses, uses, policy, ca_name, live, renew_same_key, hash, url, secret) = row.ok_or_else(unknown)?;
        // A static binding's challenge at its own URL, before anything about the binding is said:
        // its hash, compared in constant time.
        if let (Find::Named(_, challenge), Some(hash)) = (&find, &hash)
            && !same(hash, &challenge_hash(ca, challenge))
        {
            return Err(unknown());
        }
        if live == 0 {
            return Err(refuse("the CA's project was deleted"));
        }
        if revoked_at.is_some() {
            return Err(refuse("this SCEP binding was revoked"));
        }
        let now = self.db.now_ms()?;
        if expires_at.is_some_and(|t| t <= now) {
            return Err(refuse("this SCEP binding has expired"));
        }
        if !self.maker_reaches(&created_by, &[(Action::Admin, Scope::whole(&project))])? {
            return Err(refuse("whoever made this SCEP binding can no longer reach its project"));
        }
        if kind == Kind::Enrol && max_uses.is_some_and(|m| uses >= m) {
            return Err(refuse(format!("this SCEP binding has made all {} of its enrolments", max_uses.unwrap_or_default())));
        }
        let webhook = match (url, secret) {
            (Some(url), Some(secret)) => {
                let dek = self.project(&project)?;
                Some((dek.open(&webhook_aad(&project, &id, "url"), &url).map_err(Error::from)?, dek.open(&webhook_aad(&project, &id, "secret"), &secret).map_err(Error::from)?))
            }
            _ => None,
        };
        let policy = serde_json::from_str(&policy).map_err(|_| Error::Internal("a CA's policy isn't JSON".into()))?;
        Ok(Live { id, project, label, names: names.and_then(|n| serde_json::from_str(&n).ok()), created_by, policy, ca_name, renew_same_key: renew_same_key != 0, webhook })
    }

    /// A PKCSReq: the binding its challenge (or URL) names, its names, the webhook where it has
    /// one, then the CA's signing path, taking a use in the write that records the certificate.
    fn scep_enrol(&self, ca: &str, named: Option<&str>, echo: &cms::Echo, csr: &Csr, ip: &Option<String>) -> std::result::Result<Vec<u8>, Stop> {
        let challenge = csr.challenge.as_deref().filter(|c| !c.is_empty()).ok_or_else(|| refuse("an enrolment's CSR carries its binding's challenge password (challengePassword)"))?;
        let live = match named {
            None => self.scep_live(ca, Find::Challenge(challenge), Kind::Enrol)?,
            Some(id) => self.scep_live(ca, Find::Named(id, challenge), Kind::Enrol)?,
        };
        for n in &csr.names {
            live.takes(n).map_err(refuse)?;
        }
        let checked = match &live.webhook {
            Some((url, secret)) => {
                self.scep_webhook(ca, &live, url, secret, echo, challenge, csr)?;
                "; its webhook allowed it"
            }
            None => "",
        };
        self.scep_issue(ca, &live, csr, None, ip, checked)
    }

    /// Asks a binding's webhook about a challenge: a signed POST (as every roll webhook's,
    /// `X-Roll-Signature-256: sha256=HMAC(secret, "ts.body")`) with the challenge, the CSR (base64
    /// DER), its names and a fresh request id. Allowed only on a 2xx whose JSON is `{"allow":
    /// true, "id": <that id>}`: anything else, an error or no answer in time, refuses.
    #[allow(clippy::too_many_arguments)]
    fn scep_webhook(&self, ca: &str, live: &Live, url: &Value, secret: &Value, echo: &cms::Echo, challenge: &str, csr: &Csr) -> std::result::Result<(), Stop> {
        use base64::Engine;
        use roll_crypto::hmac::Mac as _;
        let deliver = self.deliver.as_ref().ok_or_else(|| refuse("challenge webhooks aren't on this server"))?;
        let id = names::new_id("scepq", 20);
        let body = Value::new(
            json!({
                "type": "scep.challenge",
                "id": id,
                "ca": ca,
                "binding": live.id,
                "transaction_id": echo.transaction_id,
                "challenge": challenge,
                "csr": base64::engine::general_purpose::STANDARD.encode(&csr.der),
                "names": csr.names,
            })
            .to_string(),
        );
        let ts = (self.db.now_ms()? / 1000).to_string();
        let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.expose().as_bytes()).expect("any key length");
        mac.update(ts.as_bytes());
        mac.update(b".");
        mac.update(body.expose().as_bytes());
        let sig = Value::new(format!("sha256={}", hex(&mac.finalize().into_bytes())));
        let (ts, binding) = (Value::new(ts), Value::new(live.id.clone()));
        let headers = [("x-roll-timestamp", &ts), ("x-roll-signature-256", &sig), ("x-roll-scep-binding", &binding)];
        let no = |why: &str| refuse(format!("this SCEP binding's webhook didn't allow the challenge ({why})"));
        let (status, answer) = deliver.request("POST", url.expose(), &headers, Some(("application/json", &body)), WEBHOOK_ANSWER_MAX).map_err(|e| {
            // The error names the host and what failed, never the URL's path or the secret.
            tracing::info!(binding = %live.id, "a SCEP challenge webhook failed: {e}");
            no("it didn't answer")
        })?;
        if !(200..300).contains(&status) {
            return Err(no(&format!("it answered {status}")));
        }
        let v: serde_json::Value = serde_json::from_slice(&answer).map_err(|_| no("its answer isn't JSON"))?;
        if v["allow"] != true || v["id"] != id.as_str() {
            return Err(no("its answer doesn't say allow for this request's id"));
        }
        Ok(())
    }

    /// A RenewalReq: signed by `signer`, the certificate it renews, with its key (cms.rs checked
    /// that signature). Its binding must be live, the CSR must have exactly its names, and a
    /// same-key binding keeps its key.
    fn scep_renew(&self, ca: &str, named: Option<&str>, signer: &[u8], csr: &Csr, ip: &Option<String>) -> std::result::Result<Vec<u8>, Stop> {
        let now = self.db.now_ms()?;
        // Issued by this CA: its key now, or a rekeyed root's older one while that lasts.
        let anchors: Vec<Vec<u8>> = self
            .db
            .read(|c| {
                let mut pems: Vec<String> = c.query("SELECT certificate FROM cas WHERE id = ?", [ca], |r| r.get(0))?;
                pems.extend(c.query("SELECT certificate FROM ca_previous WHERE ca_id = ? AND not_after > ?", params![ca, now], |r| r.get::<_, String>(0))?);
                Ok::<_, Error>(pems)
            })?
            .iter()
            .flat_map(|p| ders(p))
            .collect();
        let presented = crate::est_proxy::Presented { leaf: signer.to_vec(), chain: vec![] };
        crate::est_proxy::verify_chain(&presented, &anchors, now, "this CA").map_err(|m| Stop::Fail(Failure::new(FailInfo::BadCertId, format!("a RenewalReq is signed by the certificate it renews: {m}"))))?;
        let (serial, _) = presented.describe();
        type Row = (String, String, String, Option<i64>, Option<i64>);
        let row: Option<Row> = self.db.read(|c| {
            c.query_row(
                "SELECT e.binding_id, e.names, e.key_hash, e.renewed_at, k.revoked_at FROM scep_certs e JOIN ca_certs k ON k.ca_id = e.ca_id AND k.serial = e.serial WHERE e.ca_id = ? AND e.serial = ?",
                [ca, serial.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })?;
        let (binding, names, old_key, renewed, revoked) = row.ok_or_else(|| Stop::Fail(Failure::new(FailInfo::BadCertId, format!("the signing certificate ({serial}) isn't one this CA enrolled over SCEP: enrol with PKCSReq"))))?;
        if renewed.is_some() {
            return Err(Stop::Fail(Failure::new(FailInfo::BadCertId, format!("the signing certificate ({serial}) was renewed before: a certificate is renewed once"))));
        }
        if revoked.is_some() {
            return Err(Stop::Fail(Failure::new(FailInfo::BadCertId, format!("the signing certificate ({serial}) is revoked"))));
        }
        let signer_key = x509_parser::parse_x509_certificate(signer).map(|(_, c)| hex(&roll_crypto::sha2::Sha256::digest(c.public_key().subject_public_key.data.as_ref()))).map_err(|_| refuse("the signing certificate doesn't parse"))?;
        if signer_key != old_key {
            return Err(Stop::Fail(Failure::new(FailInfo::BadCertId, format!("the signing certificate ({serial}) doesn't carry the key roll issued it for"))));
        }
        if named.is_some_and(|n| n != binding) {
            return Err(refuse(format!("the signing certificate ({serial}) was enrolled by another binding than this URL's")));
        }
        let live = self.scep_live(ca, Find::Enrolled(&binding), Kind::Renew)?;
        if crate::json(&csr.names) != names {
            let had: Vec<String> = serde_json::from_str(&names).unwrap_or_default();
            return Err(refuse(format!("a renewal keeps exactly the names of the certificate it renews ({}); this CSR has {}", had.join(", "), csr.names.join(", "))));
        }
        if live.renew_same_key && csr.key_hash != old_key {
            return Err(refuse(format!("this SCEP binding renews onto the same key only, and the CSR's key isn't the one in {serial}")));
        }
        for n in &csr.names {
            live.takes(n).map_err(refuse)?;
        }
        let recent: Option<i64> = self.db.read(|c| {
            c.query_row(
                "SELECT MIN(renewed_at) FROM (SELECT renewed_at FROM scep_certs WHERE binding_id = ? AND renewed_at > ? ORDER BY renewed_at DESC LIMIT ?) r HAVING COUNT(*) >= ?",
                params![live.id, now - HOUR_MS, RENEWS_PER_HOUR, RENEWS_PER_HOUR],
                |r| r.get(0),
            )
            .optional()
        })?
        .flatten();
        if let Some(oldest) = recent {
            let wait = (oldest + HOUR_MS - now + 59_999) / 60_000;
            return Err(refuse(format!("this SCEP binding renewed {RENEWS_PER_HOUR} certificates in the last hour: try again in {wait} minutes")));
        }
        self.scep_issue(ca, &live, csr, Some(&serial), ip, "")
    }

    /// Signs the CSR's key for its names through the CA's path (`source: "scep"`), and in the same
    /// write: a use taken (an enrolment) or what it renews marked renewed and revoked as
    /// superseded, the certificate kept for its renewals, and the audit row.
    fn scep_issue(&self, ca: &str, live: &Live, csr: &Csr, renews: Option<&str>, ip: &Option<String>, checked: &str) -> std::result::Result<Vec<u8>, Stop> {
        let caller = scep_caller(&live.id, ip);
        let principal = caller.principal.clone();
        let names_json = crate::json(&csr.names);
        let label = if live.label.is_empty() { String::new() } else { format!(" {}", live.label) };
        let key = rcgen::SubjectPublicKeyInfo::from_der(&csr.spki).map_err(|_| refuse("the CSR's key isn't one this CA signs"))?;
        let signed = self.sign_key(&live.project, ca, key, csr.names.clone(), "scep", &principal, |c, s, at| {
            // Revoked or spent since it was read: nothing is issued.
            let took = match renews {
                None => c.execute("UPDATE scep_bindings SET uses = uses + 1, used_at = ? WHERE id = ? AND revoked_at IS NULL AND (max_uses IS NULL OR uses < max_uses)", params![at, live.id])?,
                Some(_) => c.execute("UPDATE scep_bindings SET used_at = ? WHERE id = ? AND revoked_at IS NULL", params![at, live.id])?,
            };
            if took == 0 {
                return Err(Error::Forbidden("this SCEP binding was revoked, or made all its enrolments, meanwhile".into()));
            }
            if let Some(old) = renews {
                if c.execute("UPDATE scep_certs SET renewed_at = ? WHERE ca_id = ? AND serial = ? AND renewed_at IS NULL", params![at, ca, old])? == 0 {
                    return Err(Error::Forbidden(format!("{old} was renewed meanwhile: a certificate is renewed once")));
                }
                c.execute("UPDATE ca_certs SET revoked_at = ?, revoked_by = ?, reason = ? WHERE ca_id = ? AND serial = ? AND revoked_at IS NULL", params![at, principal, pki::CaRevokeReason::Superseded.code(), ca, old])?;
            }
            c.execute("INSERT INTO scep_certs (ca_id, serial, binding_id, names, not_after, key_hash) VALUES (?, ?, ?, ?, ?, ?)", params![ca, s.serial, live.id, names_json, s.not_after, csr.key_hash])?;
            let (action, what) = match renews {
                None => ("ca.scep.enroll", "enrolled".to_string()),
                Some(old) => ("ca.scep.renew", format!("renewed (renewing {old}, revoked as superseded)")),
            };
            let summary = format!("{} {what} {} over SCEP for {} (binding {}{label}, made by {}){checked}", live.ca_name, s.serial, s.names.join(", "), live.id, live.created_by);
            audit::record(c, self.keys()?, &live.project, &caller, action, None, None, &[], &summary, at)
        })?;
        if renews.is_some() {
            self.crls.lock().expect("crls").revoked(ca);
        }
        ders(&signed.certificate).into_iter().next().ok_or_else(|| Stop::Http(Refused::new(500, "roll couldn't answer this request; try again")))
    }

    /// Certificates' rows past their end, and RAs past theirs.
    pub(crate) fn sweep_scep(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute("DELETE FROM scep_certs WHERE not_after < ?", [now])?;
            c.execute("DELETE FROM scep_ras WHERE not_after < ?", [now])?;
            Ok::<_, Error>(())
        })
    }
}

/// Whether a certificate (DER) names itself as its issuer: a device's first request is signed by
/// one it made itself.
fn self_signed(cert: &[u8]) -> bool {
    x509_parser::parse_x509_certificate(cert).is_ok_and(|(_, c)| c.issuer().as_raw() == c.subject().as_raw())
}

/// SCEP's rows for a CA, when the CA goes.
pub(crate) fn forget_ca(c: &Conn<'_>, ca: &str) -> Result<()> {
    c.execute("DELETE FROM scep_bindings WHERE ca_id = ?", [ca])?;
    c.execute("DELETE FROM scep_certs WHERE ca_id = ?", [ca])?;
    c.execute("DELETE FROM scep_ras WHERE ca_id = ?", [ca])?;
    Ok(())
}

// ── the routes ──

type S = State<Arc<Secrets>>;

pub(crate) fn routes() -> Router<Arc<Secrets>> {
    Router::new().route("/v1/secrets/scep/{ca}", get(at_ca).post(at_ca)).route("/v1/secrets/scep/{ca}/{binding}", get(at_binding).post(at_binding))
}

async fn at_ca(State(s): S, Path(ca): Path<String>, q: RawQuery, req: Request) -> Response {
    scep(s, ca, None, q, req).await
}

async fn at_binding(State(s): S, Path((ca, binding)): Path<(String, String)>, q: RawQuery, req: Request) -> Response {
    scep(s, ca, Some(binding), q, req).await
}

/// A query parameter's value, percent-decoded (`+` kept: base64 has it, and a client that
/// didn't encode it meant it).
fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == name).then(|| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
    })
}

async fn scep(s: Arc<Secrets>, ca: String, binding: Option<String>, RawQuery(query): RawQuery, req: Request) -> Response {
    let query = query.unwrap_or_default();
    let method = req.method().clone();
    let (parts, body) = req.into_parts();
    let operation = param(&query, "operation").unwrap_or_default();
    let out = match (method, operation.as_str()) {
        (Method::GET, "GetCACaps") => Ok((CAPS.as_bytes().to_vec(), "text/plain; charset=utf-8")),
        (Method::GET, "GetCACert") => spawn(move || s.scep_ca_cert(&ca).map(|d| (d, "application/x-x509-ca-ra-cert"))).await,
        (Method::POST, "PKIOperation") => match axum::body::to_bytes(body, BODY_MAX).await {
            Ok(bytes) => {
                let ip = s.client_ip(&parts);
                spawn(move || s.scep_operation(&ca, binding.as_deref(), &bytes, ip).map(|d| (d, "application/x-pki-message"))).await
            }
            Err(_) => Err(Refused::new(413, format!("a SCEP request is {} KiB at most", BODY_MAX / 1024))),
        },
        // GET's message is the pkiMessage, base64 (RFC 8894 §4.1).
        (Method::GET, "PKIOperation") => {
            use base64::Engine;
            let message: String = param(&query, "message").unwrap_or_default().chars().filter(|c| !c.is_ascii_whitespace()).collect();
            match base64::engine::general_purpose::STANDARD.decode(message.replace(' ', "+")) {
                Ok(bytes) if bytes.len() <= BODY_MAX => {
                    let ip = s.client_ip(&parts);
                    spawn(move || s.scep_operation(&ca, binding.as_deref(), &bytes, ip).map(|d| (d, "application/x-pki-message"))).await
                }
                Ok(_) => Err(Refused::new(413, format!("a SCEP request is {} KiB at most", BODY_MAX / 1024))),
                Err(_) => Err(Refused::new(400, "PKIOperation over GET takes the pkiMessage in message=, base64")),
            }
        }
        (_, "GetCACaps" | "GetCACert" | "PKIOperation") => Err(Refused::new(405, format!("{operation} takes {}", if operation == "PKIOperation" { "GET or POST" } else { "GET" }))),
        _ => Err(Refused::new(400, "roll's SCEP answers operation=GetCACaps, GetCACert and PKIOperation")),
    };
    let mut r = match out {
        Ok((body, content_type)) => (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response(),
        Err(f) => (StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], format!("{}\n", f.message)).into_response(),
    };
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn spawn(f: impl FnOnce() -> std::result::Result<(Vec<u8>, &'static str), Refused> + Send + 'static) -> std::result::Result<(Vec<u8>, &'static str), Refused> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(Refused::from(Error::Internal(e.to_string()))))
}
