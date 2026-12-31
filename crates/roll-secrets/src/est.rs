//! EST (RFC 7030) on a project's CAs (docs/secrets.md, "EST"): routers, 802.1X clients, IoT
//! devices and printers on private networks enrol with a CA where ACME can't prove a name.
//!
//! - Per CA, at `/v1/secrets/est/{ca}/…` (under rolld's public address, as ACME is) and at the
//!   RFC's own `/.well-known/est/{ca}/…` (for clients that build that path themselves, where rolld
//!   serves its host's root): `cacerts` (GET, no credential), `simpleenroll` and `simplereenroll`
//!   (POST). `csrattrs` and `serverkeygen` aren't served (a 404, which RFC 7030 §4.5.2 allows
//!   for `csrattrs`): roll asks for no attribute, and a key roll made would cross the CDN that
//!   ends TLS in front of rolld.
//! - Wire formats are the RFC's: requests are a PKCS#10 CSR, base64 (`application/pkcs10`);
//!   answers a certs-only CMS SignedData, base64 (`application/pkcs7-mime`,
//!   `Content-Transfer-Encoding: base64`); errors plain text that names no secret.
//! - A client authenticates with HTTP Basic (RFC 7030 §3.2.3): an enrolment binding's id and its
//!   password, made by an admin of the CA's project (`est_bindings`), shown once and sealed with
//!   the project's data key. A binding is a one-time code by default (one enrolment, as EJBCA's
//!   and step-ca's are): more uses, or none capped, is the admin's explicit choice. A fleet's codes
//!   are made in one batch (`count`), each binding its own password, audited as one row. TLS client certificates never reach rolld behind a CDN, so nothing
//!   relies on them. Every request looks the binding up, never cached: revoked, past its end, its
//!   uses spent, or its maker no longer reaching the project, and it stops at once. Wrong
//!   passwords are counted on the binding (only bindings that exist), durably.
//! - Enrolling signs through the same path as `…/cas/{id}/sign` (`source: "est"`): the CSR's
//!   signature, then only its key and subjectAltName names, each within the CA's policy and the
//!   binding's names; the CA's usages and lifetime. Each takes one of the binding's uses.
//! - Reenrolling takes the binding too, and renews a certificate that binding issued over EST,
//!   still valid, unrevoked and not renewed before, with exactly the same names (so the same
//!   subject, which roll writes from the names): no use is taken. TLS client authentication, RFC
//!   7030's proof of the old key, never reaches rolld, and no standard EST client proves the old
//!   key any other way. So a binding renews onto the same key only (`renew_same_key`, the default
//!   for new bindings): the CSR must carry the key of the certificate it renews (kept as a hash in
//!   `est_certs.key_hash`), and its self-signature, checked by `pki::read_csr`, proves the device
//!   holds it. A binding that allows a new key (made before, or set so by an admin) has only its
//!   password as the proof. Through a TLS proxy (est_proxy.rs) the certificate the device presented
//!   is the one renewed, under the same rule: onto a new key only where the binding allows one, and
//!   only with a proof that covers the body (`v=2`), so nothing that ends TLS on the way swaps the
//!   CSR. An enrolment that rests on a device certificate (`client_cert`) takes `v=2` too. A
//!   binding's first request through a proxy makes it proxy-only (`proxied_only`, or an admin sets
//!   it), unless an admin turned that off (NULL undecided, 0 an admin's off, 1 on): what ends TLS between the proxy and rolld could otherwise strip the proxy's headers and
//!   pass a request on as a direct one, whose proof is only the password the device sends along. Either way a renewal ends what it renews, in the write that issues the
//!   new one: the old certificate is marked renewed (a second reenroll of it is refused) and
//!   revoked, `superseded`, as EJBCA does. A lineage has one live certificate, a leaked password
//!   renews it at most once, and the device whose certificate was taken over notices. A binding
//!   takes at most [`RENEWS_PER_HOUR`] reenrolls an hour (429 after), so a loop can't grow the
//!   CA's CRL without bound.

use crate::access::{Action, Caller, Scope};
use crate::pki::{self, Policy};
use crate::{Error, Result, Secrets, Value, audit, names};
use axum::Router;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS est_bindings (
    id TEXT PRIMARY KEY,
    ca_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    secret BLOB NOT NULL,
    label TEXT NOT NULL,
    names TEXT,
    expires_at INTEGER,
    max_uses INTEGER,
    uses INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    revoked_at INTEGER,
    revoked_by TEXT,
    used_at INTEGER,
    failures INTEGER NOT NULL,
    failures_from INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS est_bindings_ca ON est_bindings (ca_id);
CREATE TABLE IF NOT EXISTS est_certs (
    ca_id TEXT NOT NULL,
    serial TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    names TEXT NOT NULL,
    not_after INTEGER NOT NULL,
    PRIMARY KEY (ca_id, serial)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS est_certs_binding ON est_certs (binding_id, names);
";

/// The largest request body read (a CSR, base64).
const BODY_MAX: usize = 64 * 1024;
/// Bindings on one CA that can still enrol (unrevoked, before their end, a use left), and names in
/// one binding. A spent one-time binding doesn't count: it only renews its device's certificate.
const BINDINGS_MAX: i64 = 5_000;
/// One-time bindings made in one batch.
pub const BATCH_MAX: u32 = 1_000;
/// Bindings a CA's EST settings list, newest first (`total` counts them all).
const LISTED_MAX: i64 = 2_000;
const BINDING_NAMES_MAX: usize = 50;
/// The most uses a binding may be given.
const USES_MAX: u32 = 100_000;
/// Wrong passwords a binding takes within [`LOCK_MS`] before further wrong ones are answered 429
/// until that window ends. Its right password still works then: it's 32 random bytes, so the lock
/// guards against nothing guessable, and refusing the right one would let anyone who knows a
/// binding's id (it's in listings and on devices) lock its devices out.
const FAILURES_MAX: i64 = 10;
const LOCK_MS: i64 = 15 * 60_000;
/// Reenrolls one binding takes in an hour: each revokes the certificate it renews, which stays on
/// the CA's CRL until it would have expired.
pub const RENEWS_PER_HOUR: i64 = 100;
const HOUR_MS: i64 = 3_600_000;

/// An EST enrolment binding: what a client authenticating with it may enrol. Its password is
/// shown once.
#[derive(Debug, Serialize)]
pub struct Binding {
    /// The Basic username (`est_…`).
    pub id: String,
    pub label: String,
    /// The names it may enrol (each takes itself and every name under it); none: the CA's whole
    /// policy.
    pub names: Option<Vec<String>>,
    pub expires_at: Option<i64>,
    /// How many enrolments it makes (`simpleenroll`): 1 for a one-time code, the default; none: no
    /// cap. Reenrolls take none.
    pub max_uses: Option<i64>,
    pub uses: i64,
    /// A reenroll's CSR must carry the key of the certificate it renews (its signature then proves
    /// the device holds it). Off: a new key, with the password as the only proof.
    pub renew_same_key: bool,
    /// It enrols and reenrolls only through a TLS proxy the CA trusts, with that proxy's proof:
    /// on from its first enrolment through one, or an admin's choice; off only by an admin, and
    /// then it stays off (a later request through a proxy doesn't turn it on again).
    pub proxied_only: bool,
    pub created_at: i64,
    pub created_by: String,
    pub revoked_at: Option<i64>,
    pub revoked_by: Option<String>,
    pub used_at: Option<i64>,
    /// The batch it was made in (`estb_…`), with the others made with it.
    pub batch: Option<String>,
    /// Whether an enrolment needs a device certificate from `client_issuers`, passed on by a TLS
    /// proxy the CA trusts (none: it isn't asked for).
    pub client_cert: Option<crate::est_proxy::ClientCert>,
    /// The subjects of the CA certificates that device certificate is from.
    pub client_issuers: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBinding {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub names: Option<Vec<String>>,
    /// Days until it stops working (none: until revoked).
    #[serde(default)]
    pub days: Option<u32>,
    /// Enrolments it makes (none: one, a one-time code).
    #[serde(default)]
    pub max_uses: Option<u32>,
    /// No cap on its enrolments: an admin's explicit choice, never a default.
    #[serde(default)]
    pub reusable: bool,
    /// Make this many one-time bindings at once (1–[`BATCH_MAX`]), the same names and end, each its
    /// own password: the answer is a list.
    #[serde(default)]
    pub count: Option<u32>,
    /// Reenrolls renew onto the same key only (none: yes).
    #[serde(default)]
    pub renew_same_key: Option<bool>,
    /// Only through a TLS proxy the CA trusts (none: no, until its first enrolment through one;
    /// `false`: no, and it doesn't turn on by itself).
    #[serde(default)]
    pub proxied_only: Option<bool>,
    /// An enrolment needs (`required`) or checks when presented (`optional`) a device certificate
    /// from `client_issuer`, passed on by a TLS proxy the CA trusts. None: not asked.
    #[serde(default)]
    pub client_cert: Option<crate::est_proxy::ClientCert>,
    /// The PEM of the CA certificates that device certificate is from (a manufacturer's IDevID CA).
    #[serde(default)]
    pub client_issuer: Option<String>,
}

/// What an admin changes on a binding (`PATCH …/est/bindings/{id}`): either or both.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditBinding {
    #[serde(default)]
    pub renew_same_key: Option<bool>,
    #[serde(default)]
    pub proxied_only: Option<bool>,
}

/// A new binding and its password, shown this once: what a device's EST settings take.
#[derive(Debug, Serialize)]
pub struct NewKey {
    #[serde(flatten)]
    pub binding: Binding,
    /// The Basic username: the binding's id.
    pub username: String,
    /// The Basic password: in the answer, never in a `Debug`.
    pub password: Value,
    /// The CA's EST base (`…/v1/secrets/est/{ca}`).
    pub base: String,
}

#[derive(Debug, Serialize)]
pub struct Settings {
    /// `<ROLL_CODE_PUBLIC_URL>/v1/secrets/est/{ca}`.
    pub base: String,
    /// The RFC's path, `/.well-known/est/{ca}`, on rolld's host (where rolld serves its root).
    pub well_known: String,
    /// The newest [`LISTED_MAX`] bindings.
    pub bindings: Vec<Binding>,
    /// Every binding the CA has.
    pub total: i64,
    /// The TLS proxies it trusts to pass on a device's certificate (never their secrets).
    pub proxies: Vec<crate::est_proxy::Proxy>,
}

pub(crate) fn secret_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:est-binding:{project}:{id}")
}

const BINDING_COLUMNS: &str = "id, label, names, expires_at, max_uses, uses, created_at, created_by, revoked_at, revoked_by, used_at, renew_same_key, batch, client_cert, client_issuer, COALESCE(proxied_only, 0)";

fn binding_row(r: &code_sql::Row<'_>) -> code_sql::Result<Binding> {
    Ok(Binding {
        id: r.get(0)?,
        label: r.get(1)?,
        names: r.get::<_, Option<String>>(2)?.and_then(|n| serde_json::from_str(&n).ok()),
        expires_at: r.get(3)?,
        max_uses: r.get(4)?,
        uses: r.get(5)?,
        created_at: r.get(6)?,
        created_by: r.get(7)?,
        revoked_at: r.get(8)?,
        revoked_by: r.get(9)?,
        used_at: r.get(10)?,
        renew_same_key: r.get::<_, i64>(11)? != 0,
        batch: r.get(12)?,
        client_cert: crate::est_proxy::ClientCert::stored(r.get::<_, Option<String>>(13)?.as_deref()),
        client_issuers: r.get::<_, Option<String>>(14)?.map(|p| crate::est_proxy::issuer_subjects(&p)),
        proxied_only: r.get::<_, i64>(15)? != 0,
    })
}

/// What a certificate's key is kept as, to tell whether a reenroll's CSR carries it: a hash of
/// its public key's bits.
fn key_hash(key: &impl rcgen::PublicKeyData) -> String {
    key_bits_hash(key.der_bytes())
}

fn key_bits_hash(bits: &[u8]) -> String {
    use roll_crypto::sha2::Digest;
    roll_crypto::sha2::Sha256::digest(bits).iter().map(|b| format!("{b:02x}")).collect()
}

/// The certificate a proxied reenroll renews: the one the device presented, and its key's hash.
struct Presented {
    serial: String,
    binding: String,
    names: String,
    /// Its key's hash, as [`key_hash`] keeps a CSR's.
    key: String,
}

/// Whether a binding's `names` take `name`: an IP address exactly, a DNS name if it is one of
/// them or under one (a wildcard by its base).
fn binding_allows(names: &[String], name: &str) -> bool {
    if name.parse::<std::net::IpAddr>().is_ok() {
        return names.iter().any(|n| n == name);
    }
    let bare = name.strip_prefix("*.").unwrap_or(name);
    names.iter().any(|n| bare == n || bare.ends_with(&format!(".{n}")))
}

/// Why a device's request was refused: an HTTP status and a plain sentence naming no secret.
#[derive(Debug)]
pub(crate) struct Refusal {
    status: u16,
    message: String,
    /// 401: ask for Basic credentials.
    challenge: bool,
    /// 429: seconds until the binding takes attempts again.
    retry_after: Option<i64>,
}

impl Refusal {
    fn new(status: u16, message: impl Into<String>) -> Refusal {
        Refusal { status, message: message.into(), challenge: false, retry_after: None }
    }
    fn unauthorized(message: impl Into<String>) -> Refusal {
        Refusal { challenge: true, ..Refusal::new(401, message) }
    }
}

impl From<Error> for Refusal {
    fn from(e: Error) -> Refusal {
        match e {
            Error::BadRequest(m) => Refusal::new(400, m),
            Error::NotFound(m) => Refusal::new(404, m),
            Error::Unauthorized(m) => Refusal::unauthorized(m),
            Error::Forbidden(m) => Refusal::new(403, m),
            Error::Conflict(_, m) | Error::TooMany(m) => Refusal::new(409, m),
            Error::Db(code_sql::Error::Unfit(why)) => Refusal::new(400, why),
            e => {
                tracing::error!("roll secrets EST: {e}");
                Refusal::new(500, "roll couldn't answer this request; try again")
            }
        }
    }
}

impl From<code_sql::Error> for Refusal {
    fn from(e: code_sql::Error) -> Refusal {
        Refusal::from(Error::from(e))
    }
}

type Est<T> = std::result::Result<T, Refusal>;

/// What a POST asks.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Op {
    Enroll,
    Reenroll,
}

impl Op {
    /// Its operation's path segment.
    fn path(self) -> &'static str {
        match self {
            Op::Enroll => "simpleenroll",
            Op::Reenroll => "simplereenroll",
        }
    }
}

/// A binding that authenticated and may act now.
struct Live {
    id: String,
    project: String,
    label: String,
    names: Option<Vec<String>>,
    created_by: String,
    policy: Policy,
    ca_name: String,
    renew_same_key: bool,
    proxied_only: bool,
    client_cert: Option<crate::est_proxy::ClientCert>,
    client_issuer: Option<String>,
}

/// Who an EST request says it is: a binding's HTTP Basic credentials (none given: a 401), or, on
/// a proxied reenroll, the binding that enrolled the certificate the proxy passed on.
enum Who<'a> {
    Basic(Option<&'a str>),
    Enrolled(&'a str),
}

impl Live {
    /// Within the CA's policy and the binding's names.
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

/// The certificates in `pem`, as DER.
fn ders(pem: &str) -> Vec<Vec<u8>> {
    x509_parser::pem::Pem::iter_from_buffer(pem.trim().as_bytes()).filter_map(std::result::Result::ok).filter(|p| p.label == "CERTIFICATE").map(|p| p.contents).collect()
}

/// A DER element: `tag`, its length, `content`.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let len = n.to_be_bytes();
        let skip = len.iter().take_while(|b| **b == 0).count();
        out.push(0x80 | (len.len() - skip) as u8);
        out.extend_from_slice(&len[skip..]);
    }
    out.extend_from_slice(content);
    out
}

/// A certs-only CMS SignedData (RFC 5652, "degenerate": no signers), as RFC 7030 answers with.
pub(crate) fn certs_only(certs: &[Vec<u8>]) -> Vec<u8> {
    // id-signedData 1.2.840.113549.1.7.2 and id-data 1.2.840.113549.1.7.1.
    const SIGNED_DATA: &[u8] = &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
    const DATA: &[u8] = &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
    let mut signed = vec![0x02, 0x01, 0x01, 0x31, 0x00];
    signed.extend(tlv(0x30, DATA));
    signed.extend(tlv(0xa0, &certs.concat()));
    signed.extend([0x31, 0x00]);
    let mut info = SIGNED_DATA.to_vec();
    info.extend(tlv(0xa0, &tlv(0x30, &signed)));
    tlv(0x30, &info)
}

/// Base64 in 64-character lines, as RFC 7030's bodies (and PEM) are.
fn base64_lines(der: &[u8]) -> String {
    use base64::Engine;
    let s = base64::engine::general_purpose::STANDARD.encode(der);
    s.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).expect("base64")).collect::<Vec<_>>().join("\r\n")
}

/// A request's CSR as PEM: base64 DER (RFC 7030 §4.2.1; whitespace ignored), or PEM.
fn csr_pem(body: &[u8]) -> Est<String> {
    use base64::Engine;
    let text = std::str::from_utf8(body).map_err(|_| Refusal::new(400, "an EST request is a PKCS#10 CSR, base64"))?;
    if text.trim_start().starts_with("-----BEGIN") {
        return Ok(text.to_string());
    }
    let packed: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(packed).map_err(|_| Refusal::new(400, "an EST request is a PKCS#10 CSR, base64"))?;
    let lines = base64_lines(&der).replace("\r\n", "\n");
    Ok(format!("-----BEGIN CERTIFICATE REQUEST-----\n{lines}\n-----END CERTIFICATE REQUEST-----\n"))
}

/// HTTP Basic's username and password, from an `Authorization` header.
fn basic(header: Option<&str>) -> Option<(String, String)> {
    use base64::Engine;
    let (scheme, rest) = header?.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD.decode(rest.trim()).ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (user, password) = text.split_once(':')?;
    Some((user.to_string(), password.to_string()))
}

/// Who an EST request is in the audit log: the binding, and the client's address.
fn est_caller(binding: &str, ip: &Option<String>) -> Caller {
    let mut c = Caller::consumer(&format!("est:{binding}"));
    c.runtime = false;
    c.ip = ip.clone();
    c
}

impl Secrets {
    /// The CA's project, name and policy; 404 unless it's `project`'s (any project's for none).
    pub(crate) fn est_ca(&self, project: Option<&str>, ca: &str) -> Result<(String, String, Policy)> {
        let row: Option<(String, String, String)> = self.db.read(|c| c.query_row("SELECT project_id, name, policy FROM cas WHERE id = ?", [ca], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
        match row {
            Some((p, name, policy)) if project.is_none_or(|x| x == p) => Ok((p, name, serde_json::from_str(&policy).map_err(|_| Error::Internal("a CA's policy isn't JSON".into()))?)),
            _ => Err(Error::NotFound(format!("no CA {ca}"))),
        }
    }

    /// Where EST clients reach a CA, under rolld's public address.
    fn est_base(&self, ca: &str) -> Result<String> {
        let api = self.public_api.get().ok_or_else(|| Error::Unavailable("EST needs rolld's public address (ROLL_CODE_PUBLIC_URL)".into()))?;
        Ok(format!("{}/v1/secrets/est/{ca}", api.trim_end_matches('/')))
    }

    fn est_well_known(&self, ca: &str) -> Result<String> {
        let api = self.public_api.get().ok_or_else(|| Error::Unavailable("EST needs rolld's public address (ROLL_CODE_PUBLIC_URL)".into()))?;
        // The host's root: `/.well-known` is never under a path.
        let origin = api.find("://").and_then(|i| api[i + 3..].find('/').map(|j| &api[..i + 3 + j])).unwrap_or(api.trim_end_matches('/'));
        Ok(format!("{origin}/.well-known/est/{ca}"))
    }

    pub fn est_settings(&self, project: &str, ca: &str, caller: &Caller) -> Result<Settings> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.est_ca(Some(project), ca)?;
        let (bindings, total, proxies) = self.db.read(|c| {
            let listed = c.query(&format!("SELECT {BINDING_COLUMNS} FROM est_bindings WHERE ca_id = ? ORDER BY created_at DESC, id LIMIT ?"), params![ca, LISTED_MAX], binding_row)?;
            let total: i64 = c.query_row("SELECT COUNT(*) FROM est_bindings WHERE ca_id = ?", [ca], |r| r.get(0))?;
            Ok::<_, Error>((listed, total, crate::est_proxy::listed(c, ca)?))
        })?;
        Ok(Settings { base: self.est_base(ca)?, well_known: self.est_well_known(ca)?, bindings, total, proxies })
    }

    /// New bindings for `ca` (admin, audited): one, or `count` one-time ones made together (one
    /// audit row naming the count). Each answers its id and password, shown once; the password is
    /// kept sealed with the project's data key, bound to its binding.
    pub fn add_est_binding(&self, project: &str, ca: &str, n: NewBinding, caller: &Caller) -> Result<Vec<NewKey>> {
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
            Some(d) => Some(now + i64::from(d) * 86_400_000),
            None => None,
        };
        // One enrolment unless the admin says otherwise: a leaked code enrols nothing more.
        let max_uses = match (n.max_uses, n.reusable) {
            (Some(_), true) => return Err(Error::BadRequest("a binding takes max_uses or reusable, not both".into())),
            (Some(u), false) if !(1..=USES_MAX).contains(&u) => return Err(Error::BadRequest(format!("max_uses is 1–{USES_MAX} (leave it out for a one-time binding)"))),
            (Some(u), false) => Some(i64::from(u)),
            (None, true) => None,
            (None, false) => Some(1),
        };
        let count = match n.count {
            None => 1,
            Some(k) if !(1..=BATCH_MAX).contains(&k) => return Err(Error::BadRequest(format!("count is 1–{BATCH_MAX}"))),
            Some(_) if max_uses != Some(1) => return Err(Error::BadRequest("a batch's bindings are one-time codes: leave max_uses and reusable out".into())),
            Some(k) => k,
        };
        let batch = n.count.map(|_| names::new_id("estb", 20));
        let renew_same_key = n.renew_same_key.unwrap_or(true);
        let proxied_only = n.proxied_only.unwrap_or(false);
        // Stored as asked: NULL undecided (on at its first request through a proxy), 0 an admin's
        // off, 1 on.
        let proxied_stored = n.proxied_only.map(i64::from);
        let client_issuers = match (n.client_cert, &n.client_issuer) {
            (None, None) => None,
            (None, Some(_)) => return Err(Error::BadRequest("client_issuer goes with client_cert: required or optional".into())),
            (Some(_), None) => return Err(Error::BadRequest("client_cert needs client_issuer: the PEM of the CA certificates a device's certificate is from".into())),
            (Some(_), Some(pem)) => {
                // This CA's own certificates (and what's above them, its older roots' and their
                // cross-signed ones) chain every certificate it issued: never a device's issuer.
                let own: Vec<Vec<u8>> = self.db.read(|c| {
                    let mut pems: Vec<String> = c.query("SELECT certificate FROM cas WHERE id = ?", [ca], |r| r.get(0))?;
                    pems.extend(c.query("SELECT certificate FROM ca_previous WHERE ca_id = ?", [ca], |r| r.get::<_, String>(0))?);
                    pems.extend(c.query("SELECT cross_signed FROM ca_previous WHERE ca_id = ? AND cross_signed IS NOT NULL", [ca], |r| r.get::<_, String>(0))?);
                    Ok::<_, Error>(pems)
                })?.iter().flat_map(|p| ders(p)).collect();
                Some(crate::est_proxy::check_issuer(pem, now, &own).map_err(Error::BadRequest)?)
            }
        };
        let client_cert = n.client_cert;
        let client_issuer = n.client_issuer;
        caller.need_fresh_at("making an EST binding, whose password gets certificates,", "in this project")?;
        let made: Vec<(String, Value, Vec<u8>)> = (0..count)
            .map(|_| {
                let id = names::new_id("est", 20);
                let mut raw = [0u8; 32];
                roll_crypto::random(&mut raw);
                let password = Value::new({
                    use base64::Engine;
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
                });
                let sealed = dek.seal(&secret_aad(project, &id), &password);
                (id, password, sealed)
            })
            .collect();
        let names_json = names.as_ref().map(crate::json);
        let wanted = i64::from(count);
        self.db.write(|c| {
            let live: i64 = c.query_row(
                "SELECT COUNT(*) FROM est_bindings WHERE ca_id = ? AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?) AND (max_uses IS NULL OR uses < max_uses)",
                params![ca, now],
                |r| r.get(0),
            )?;
            if live + wanted > BINDINGS_MAX {
                let room = (BINDINGS_MAX - live).max(0);
                return Err(Error::Conflict("limit", format!("{ca_name} has {live} EST bindings that can still enrol, of {BINDINGS_MAX}: revoke some first (room for {room})")));
            }
            for (id, _, sealed) in &made {
                c.execute(
                    "INSERT INTO est_bindings (id, ca_id, project_id, secret, label, names, expires_at, max_uses, uses, created_at, created_by, failures, failures_from, renew_same_key, batch, client_cert, client_issuer, proxied_only) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, 0, 0, ?, ?, ?, ?, ?)",
                    params![id, ca, project, sealed, label, names_json, expires_at, max_uses, now, caller.did(), i64::from(renew_same_key), batch, client_cert.map(|c| c.word()), client_issuer, proxied_stored],
                )?;
            }
            let scope = names.as_ref().map_or_else(|| "the CA's whole policy".to_string(), |n| n.join(", "));
            let label = if label.is_empty() { String::new() } else { format!(" ({label})") };
            let cap = match max_uses {
                None => ", no cap on enrolments".to_string(),
                Some(1) => ", one enrolment".to_string(),
                Some(u) => format!(", {u} enrolments"),
            };
            let rekey = if renew_same_key { ", renewing onto the same key only" } else { ", renewing onto a new key too" };
            let rekey = if proxied_only { format!("{rekey}, only through a TLS proxy the CA trusts") } else { rekey.to_string() };
            let device = match (&client_cert, &client_issuers) {
                (Some(m), Some(subjects)) => format!(", a device certificate from {} {}", subjects.join(" or "), m.word()),
                _ => String::new(),
            };
            let what = match &batch {
                Some(b) => format!("made {count} one-time EST binding{} in batch {b}", if count == 1 { "" } else { "s" }),
                None => format!("made EST binding {}", made[0].0),
            };
            audit::record(c, self.keys()?, project, caller, "ca.est.add", None, None, &[], &format!("{ca_name}: {what}{label} for {scope}{cap}{rekey}{device}"), now)
        })?;
        let base = self.est_base(ca)?;
        Ok(made
            .into_iter()
            .map(|(id, password, _)| {
                let binding = Binding { id: id.clone(), label: label.clone(), names: names.clone(), expires_at, max_uses, uses: 0, created_at: now, created_by: caller.did().to_string(), revoked_at: None, revoked_by: None, used_at: None, renew_same_key, proxied_only, batch: batch.clone(), client_cert, client_issuers: client_issuers.clone() };
                NewKey { binding, username: id, password, base: base.clone() }
            })
            .collect())
    }

    /// Revoke a binding (admin, audited): its next request is refused.
    pub fn revoke_est_binding(&self, project: &str, ca: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let (_, ca_name, _) = self.est_ca(Some(project), ca)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let revoked: Option<Option<i64>> = c.query_row("SELECT revoked_at FROM est_bindings WHERE id = ? AND ca_id = ?", [id, ca], |r| r.get(0)).optional()?;
            match revoked {
                None => Err(Error::NotFound(format!("{ca_name} has no EST binding {id}"))),
                Some(Some(_)) => Ok(()),
                Some(None) => {
                    c.execute("UPDATE est_bindings SET revoked_at = ?, revoked_by = ? WHERE id = ?", params![now, caller.principal, id])?;
                    audit::record(c, self.keys()?, project, caller, "ca.est.revoke", None, None, &[], &format!("{ca_name}: revoked EST binding {id}; it enrols nothing more"), now)
                }
            }
        })
    }

    /// Change a binding (admin, audited, a row per change): whether its reenrolls renew onto the
    /// same key only, and whether it takes requests only through a TLS proxy the CA trusts
    /// (turning that off is the admin's explicit act, from their signed-in session: it turned on by
    /// itself, or was chosen; and it stays off, a
    /// request through a proxy never turning it on again). Turning either off lets the password do more, so a session
    /// proves who it is; turning one on never asks. Its next request follows it.
    pub fn edit_est_binding(&self, project: &str, ca: &str, id: &str, e: EditBinding, caller: &Caller) -> Result<Binding> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if e.renew_same_key.is_none() && e.proxied_only.is_none() {
            return Err(Error::BadRequest("say what changes: renew_same_key, proxied_only, or both".into()));
        }
        self.project(project)?;
        let (_, ca_name, _) = self.est_ca(Some(project), ca)?;
        if e.proxied_only == Some(false) {
            let what = "letting an EST binding take requests straight to roll, with its password as the only proof";
            self.needs_session_at(caller, &format!("/dashboard/projects/{project}/secrets?tab=credentials"), what)?;
            caller.need_fresh_at(what, "in this project")?;
        }
        if e.renew_same_key == Some(false) {
            caller.need_fresh_at("letting an EST binding renew onto a new key", "in this project")?;
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            // `proxied_only`: NULL undecided (it turns on at its first request through a proxy), 0
            // an admin's off (it stays off), 1 on.
            let was: Option<(i64, Option<i64>)> = c.query_row("SELECT renew_same_key, proxied_only FROM est_bindings WHERE id = ? AND ca_id = ?", [id, ca], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (same_key, proxied) = was.ok_or_else(|| Error::NotFound(format!("{ca_name} has no EST binding {id}")))?;
            if let Some(on) = e.renew_same_key
                && (same_key != 0) != on
            {
                c.execute("UPDATE est_bindings SET renew_same_key = ? WHERE id = ?", params![i64::from(on), id])?;
                let what = if on { "renews onto the same key only" } else { "renews onto a new key too, with its password as the only proof where it isn't proxy-only" };
                audit::record(c, self.keys()?, project, caller, "ca.est.edit", None, None, &[], &format!("{ca_name}: EST binding {id} {what}"), now)?;
            }
            if let Some(on) = e.proxied_only
                && proxied != Some(i64::from(on))
            {
                c.execute("UPDATE est_bindings SET proxied_only = ? WHERE id = ?", params![i64::from(on), id])?;
                let what = match (on, proxied) {
                    (true, _) => "takes enrolments and reenrolls only through a TLS proxy the CA trusts",
                    (false, Some(1)) => "is no longer proxy-only: a request straight to roll, with the binding's password, enrols and reenrolls again, and a request through a proxy doesn't turn that back on",
                    (false, _) => "stays off proxy-only: a request through a TLS proxy no longer turns it on",
                };
                audit::record(c, self.keys()?, project, caller, "ca.est.edit", None, None, &[], &format!("{ca_name}: EST binding {id} {what}"), now)?;
            }
            Ok::<_, Error>(())
        })?;
        Ok(self.db.read(|c| c.query_row(&format!("SELECT {BINDING_COLUMNS} FROM est_bindings WHERE id = ?"), [id], binding_row))?)
    }

    /// `GET …/cacerts`: the CA's certificate and every one above it, and across a rekeyed root's
    /// rollover the old root and both cross-signed certificates (RFC 7030 §4.1.3). No credential.
    pub(crate) fn est_cacerts(&self, ca: &str) -> Est<Vec<u8>> {
        type Row = (String, Option<String>, Option<String>);
        let now = self.db.now_ms()?;
        let (row, previous) = self.db.read(|c| {
            let row: Option<Row> = c.query_row("SELECT certificate, chain, cross_signed FROM cas WHERE id = ?", [ca], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let previous: Vec<(String, Option<String>)> = c.query("SELECT certificate, cross_signed FROM ca_previous WHERE ca_id = ? AND not_after > ? ORDER BY generation DESC", params![ca, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok::<_, Error>((row, previous))
        })?;
        let (certificate, parents, cross) = row.ok_or_else(|| Refusal::new(404, format!("no CA {ca}")))?;
        if certificate.is_empty() {
            return Err(Refusal::new(503, "this CA is an intermediate waiting for its certificate"));
        }
        let mut pem = format!("{certificate}{}", parents.unwrap_or_default());
        for (old, old_cross) in previous {
            pem.push_str(&old);
            pem.push_str(&old_cross.unwrap_or_default());
        }
        pem.push_str(&cross.unwrap_or_default());
        Ok(certs_only(&ders(&pem)))
    }

    /// The binding a request authenticates with, looked up now: a wrong password is counted (on
    /// a binding that exists), then it must be live, its maker still reaching the project, and
    /// (for an enrolment) a use left. On a proxied reenroll with no credentials, the binding is the
    /// one that enrolled the certificate the proxy passed on (the TLS handshake proved its key).
    fn est_live(&self, ca: &str, who: Who<'_>, op: Op) -> Est<Live> {
        let (user, password) = match who {
            Who::Basic(authorization) => {
                let (user, password) = basic(authorization).ok_or_else(|| Refusal::unauthorized("EST here takes HTTP Basic: an enrolment binding's id and password"))?;
                (user, Some(password))
            }
            Who::Enrolled(binding) => (binding.to_string(), None),
        };
        type Row = (String, String, Option<String>, Option<i64>, Option<i64>, String, Vec<u8>, Option<i64>, i64, i64, i64, String, String, i64, i64, Option<String>, Option<String>, i64);
        let row: Option<Row> = self.db.read(|c| {
            c.query_row(
                "SELECT b.project_id, b.label, b.names, b.expires_at, b.revoked_at, b.created_by, b.secret, b.max_uses, b.uses, b.failures, b.failures_from, a.policy, a.name,
                        (SELECT COUNT(*) FROM projects p WHERE p.project_id = b.project_id AND p.forgotten_at IS NULL), b.renew_same_key, b.client_cert, b.client_issuer, COALESCE(b.proxied_only, 0)
                 FROM est_bindings b JOIN cas a ON a.id = b.ca_id WHERE b.id = ? AND b.ca_id = ?",
                [user.as_str(), ca],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?, r.get(17)?)),
            )
            .known()
        })?;
        let wrong = || Refusal::unauthorized("those EST credentials aren't a binding's of this CA");
        // A binding that doesn't exist counts nothing: there's nothing to lock.
        let (project, label, names, expires_at, revoked_at, created_by, sealed, max_uses, uses, failures, failures_from, policy, ca_name, live, renew_same_key, client_cert, client_issuer, proxied_only) = row.ok_or_else(wrong)?;
        let now = self.db.now_ms()?;
        let locked = (failures >= FAILURES_MAX && failures_from > now - LOCK_MS).then_some((failures_from + LOCK_MS - now + 999) / 1000);
        if live == 0 {
            return Err(Refusal::new(403, "the CA's project was deleted"));
        }
        let dek = self.project(&project).map_err(Refusal::from)?;
        let stored = dek.open(&secret_aad(&project, &user), &sealed).map_err(|e| Refusal::from(Error::from(e)))?;
        // Compared as MACs keyed by each, so the comparison takes the same time wherever they differ.
        const LABEL: &[u8] = b"roll-secrets:est-password";
        if let Some(password) = password
            && !roll_crypto::hmac::sha256_verify(stored.expose().as_bytes(), LABEL, &roll_crypto::hmac::sha256(password.as_bytes(), LABEL))
        {
            // One statement: the count and its window move together, whichever node counts.
            self.db.write(|c| {
                c.execute(
                    "UPDATE est_bindings SET failures = CASE WHEN failures_from > ? THEN failures + 1 ELSE 1 END, failures_from = CASE WHEN failures_from > ? THEN failures_from ELSE ? END WHERE id = ?",
                    params![now - LOCK_MS, now - LOCK_MS, now, user],
                )
            })?;
            return Err(match locked {
                Some(wait) => Refusal { retry_after: Some(wait), ..Refusal::new(429, format!("too many wrong passwords for this binding: try again in {} minutes", (wait + 59) / 60)) },
                None => wrong(),
            });
        }
        if revoked_at.is_some() {
            return Err(Refusal::new(403, "this EST binding was revoked"));
        }
        if expires_at.is_some_and(|t| t <= now) {
            return Err(Refusal::new(403, "this EST binding has expired"));
        }
        // A binding is the project admin's: it works while its maker still is one.
        if !self.maker_reaches(&created_by, &[(Action::Admin, Scope::whole(&project))])? {
            return Err(Refusal::new(403, "whoever made this EST binding can no longer reach its project"));
        }
        if op == Op::Enroll && max_uses.is_some_and(|m| uses >= m) {
            return Err(Refusal::new(403, format!("this EST binding has made all {} of its enrolments", max_uses.unwrap_or_default())));
        }
        let policy = serde_json::from_str(&policy).map_err(|_| Error::Internal("a CA's policy isn't JSON".into()))?;
        Ok(Live { id: user, project, label, names: names.and_then(|n| serde_json::from_str(&n).ok()), created_by, policy, ca_name, renew_same_key: renew_same_key != 0, proxied_only: proxied_only != 0, client_cert: crate::est_proxy::ClientCert::stored(client_cert.as_deref()), client_issuer })
    }

    /// The certificate a proxy passed on for a reenroll, as the one it renews: signed by this CA
    /// (its key now, or a rekeyed root's older one while that lasts), valid now, enrolled over EST,
    /// unrevoked, not renewed before, and carrying the key roll issued it for.
    fn est_presented(&self, ca: &str, cert: &crate::est_proxy::Presented, now: i64) -> Est<Presented> {
        let pems: Vec<String> = self.db.read(|c| {
            let mut pems: Vec<String> = c.query("SELECT certificate FROM cas WHERE id = ?", [ca], |r| r.get(0))?;
            pems.extend(c.query("SELECT certificate FROM ca_previous WHERE ca_id = ? AND not_after > ?", params![ca, now], |r| r.get::<_, String>(0))?);
            Ok::<_, Error>(pems)
        })?;
        let anchors: Vec<Vec<u8>> = pems.iter().flat_map(|p| ders(p)).collect();
        crate::est_proxy::verify_chain(cert, &anchors, now, "this CA").map_err(|m| Refusal::new(403, m))?;
        let (serial, _) = cert.describe();
        type Row = (String, String, Option<String>, Option<i64>, Option<i64>);
        let row: Option<Row> = self.db.read(|c| {
            c.query_row(
                "SELECT e.binding_id, e.names, e.key_hash, e.renewed_at, k.revoked_at FROM est_certs e JOIN ca_certs k ON k.ca_id = e.ca_id AND k.serial = e.serial WHERE e.ca_id = ? AND e.serial = ?",
                [ca, serial.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })?;
        let (binding, names, key, renewed, revoked) = row.ok_or_else(|| Refusal::new(403, format!("the client certificate ({serial}) isn't one this CA enrolled over EST: enrol it with simpleenroll")))?;
        if renewed.is_some() {
            return Err(Refusal::new(403, format!("the client certificate ({serial}) was renewed before: a certificate is reenrolled once")));
        }
        if revoked.is_some() {
            return Err(Refusal::new(403, format!("the client certificate ({serial}) is revoked")));
        }
        let bits = x509_parser::parse_x509_certificate(&cert.leaf).map(|(_, c)| key_bits_hash(c.public_key().subject_public_key.data.as_ref())).map_err(|_| Refusal::new(400, "the client certificate doesn't parse"))?;
        if key.is_some_and(|k| k != bits) {
            return Err(Refusal::new(403, format!("the client certificate ({serial}) doesn't carry the key roll issued it for")));
        }
        Ok(Presented { serial, binding, names, key: bits })
    }

    /// `POST …/simpleenroll` or `…/simplereenroll`: the proxy it came through (if any), the
    /// binding, the CSR, then the CA's own signing path. Answers the certificate as a certs-only
    /// SignedData (DER).
    pub(crate) fn est_enroll(&self, ca: &str, op: Op, parts: &axum::http::request::Parts, body: &[u8], ip: Option<String>) -> Est<Vec<u8>> {
        self.est_ca(None, ca)?;
        let authorization = parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        let forwarded = self.est_forwarded(ca, op.path(), parts, body)?;
        // A proof that doesn't cover the body (v1) lets whatever ends TLS between the proxy and
        // rolld swap the CSR: taken only where that gains nothing.
        let body_proven = || -> Est<()> {
            match &forwarded {
                Some(f) if !f.covers_body => Err(Refusal::new(
                    403,
                    format!("TLS proxy {}'s proof doesn't cover the request's body (v1), and this request rests on the certificate it passed on: sign with v2 (Roll-EST-Proxy: v=2, …, the body's SHA-256 in the HMAC; docs/secrets.md \"Behind your own TLS proxy\")", f.proxy),
                )),
                _ => Ok(()),
            }
        };
        let device = forwarded.as_ref().and_then(|f| f.cert.as_ref());
        let now = self.db.now_ms()?;
        // A proxied reenroll renews the certificate the device presented: the TLS handshake with
        // the proxy proved its key (RFC 7030 §3.3.2). Credentials, if given, must be its binding's.
        let presented = match (op, device) {
            (Op::Reenroll, Some(cert)) => Some(self.est_presented(ca, cert, now)?),
            _ => None,
        };
        let live = match (&presented, authorization) {
            (Some(old), None) => self.est_live(ca, Who::Enrolled(&old.binding), op)?,
            (Some(old), Some(a)) => {
                let live = self.est_live(ca, Who::Basic(Some(a)), op)?;
                if live.id != old.binding {
                    return Err(Refusal::new(403, format!("the client certificate ({}) was enrolled by another binding than these credentials'", old.serial)));
                }
                live
            }
            (None, a) => self.est_live(ca, Who::Basic(a), op)?,
        };
        // A proxy-only binding takes nothing that didn't come through a TLS proxy the CA trusts,
        // proven: whatever ends TLS between that proxy and rolld could otherwise strip the proxy's
        // headers and pass the request on as a direct one, whose only proof is the password the
        // device sends along.
        if live.proxied_only && forwarded.is_none() {
            return Err(Refusal::new(403, "this EST binding is proxy-only: it takes enrolments and reenrolls only through a TLS proxy the CA trusts, with that proxy's proof (docs/secrets.md \"Behind your own TLS proxy\")"));
        }
        // An enrolment's device certificate (an IDevID), where the binding asks for one.
        let mut verified = presented.is_some();
        if op == Op::Enroll
            && let Some(mode) = live.client_cert
        {
            let issuer = live.client_issuer.as_deref().unwrap_or_default();
            match device {
                Some(cert) => {
                    crate::est_proxy::verify_chain(cert, &ders(issuer), now, "this binding's client_issuer").map_err(|m| Refusal::new(403, m))?;
                    body_proven()?;
                    verified = true;
                }
                None if mode == crate::est_proxy::ClientCert::Required => {
                    let from = crate::est_proxy::issuer_subjects(issuer).join(" or ");
                    return Err(Refusal::new(403, format!("this EST binding enrols only a device that presents a certificate from {from} to a TLS proxy this CA trusts")));
                }
                None => {}
            }
        }
        let (csr, mut names) = pki::read_csr(&csr_pem(body)?)?;
        names.sort();
        names.dedup();
        for n in &names {
            live.takes(n).map_err(|m| Refusal::new(403, m))?;
        }
        let names_json = crate::json(&names);
        let key = key_hash(&csr.public_key);
        let renews: Option<String> = match op {
            Op::Enroll => None,
            Op::Reenroll => {
                let found = match &presented {
                    // The certificate presented: its key was proven in TLS to the proxy, not to
                    // rolld, so the binding's same-key rule holds as on a direct reenroll; onto a
                    // new key only where the binding allows one, and only with a proof that covers
                    // the CSR (v2), or whatever ends TLS on the way could put its own key there.
                    Some(old) => {
                        if old.names != names_json {
                            let had: Vec<String> = serde_json::from_str(&old.names).unwrap_or_default();
                            return Err(Refusal::new(403, format!("a reenroll renews the certificate presented with exactly its names ({}); this CSR has {}", had.join(", "), names.join(", "))));
                        }
                        if old.key != key {
                            if live.renew_same_key {
                                return Err(Refusal::new(403, format!("this EST binding renews onto the same key only, and the CSR's key isn't the one in {}: reenroll with that key, or enrol a new key with simpleenroll", old.serial)));
                            }
                            body_proven()?;
                            // An address proxy is recognised only by where it connects from: onto a
                            // new key, the binding's password too (checked above when it's sent).
                            if forwarded.as_ref().is_some_and(|f| f.by_address) && authorization.is_none() {
                                return Err(Refusal::new(403, format!("a reenroll onto a new key through an address proxy takes the binding's password too (HTTP Basic), not only the certificate it passed on ({})", old.serial)));
                            }
                        }
                        old.serial.clone()
                    }
                    None => {
                        let found: Option<(String, Option<String>)> = self.db.read(|c| {
                            c.query_row(
                                "SELECT e.serial, e.key_hash FROM est_certs e JOIN ca_certs k ON k.ca_id = e.ca_id AND k.serial = e.serial
                                 WHERE e.ca_id = ? AND e.binding_id = ? AND e.names = ? AND e.not_after > ? AND e.renewed_at IS NULL AND k.revoked_at IS NULL ORDER BY e.not_after DESC LIMIT 1",
                                params![ca, live.id, names_json, now],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .optional()
                        })?;
                        let (found, old_key) = found.ok_or_else(|| {
                            Refusal::new(403, format!("simplereenroll renews a certificate this binding enrolled that is still valid, unrevoked and not renewed before, with exactly the same names; none has {}: enrol it with simpleenroll", names.join(", ")))
                        })?;
                        // The CSR's signature proves the device holds the key it carries: on a
                        // same-key binding, that's the proof it holds the old certificate's.
                        let new_key = old_key.as_deref() != Some(key.as_str());
                        if live.renew_same_key && new_key {
                            let why = if old_key.is_some() { format!("the CSR's key isn't the one in {found}") } else { format!("{found} was issued before roll kept its key") };
                            return Err(Refusal::new(403, format!("this EST binding renews onto the same key only, and {why}: reenroll with that key, or enrol a new key with simpleenroll")));
                        }
                        // Through a proxy onto a new key, a proof that covers the CSR, presented
                        // certificate or not: a v1 one leaves the key to whatever is on the way.
                        if new_key {
                            body_proven()?;
                        }
                        found
                    }
                };
                // Counted before signing: racing reenrolls may pass it by a few, never by a loop.
                let recent: Option<i64> = self.db.read(|c| c.query_row("SELECT MIN(renewed_at) FROM (SELECT renewed_at FROM est_certs WHERE binding_id = ? AND renewed_at > ? ORDER BY renewed_at DESC LIMIT ?) r HAVING COUNT(*) >= ?", params![live.id, now - HOUR_MS, RENEWS_PER_HOUR, RENEWS_PER_HOUR], |r| r.get(0)).optional())?.flatten();
                if let Some(oldest) = recent {
                    let wait = (oldest + HOUR_MS - now + 999) / 1000;
                    return Err(Refusal { retry_after: Some(wait.max(1)), ..Refusal::new(429, format!("this EST binding reenrolled {RENEWS_PER_HOUR} certificates in the last hour: try again in {} minutes", (wait + 59) / 60)) });
                }
                Some(found)
            }
        };
        let through = forwarded.as_ref().map(|f| f.audit(verified)).unwrap_or_default();
        let caller = est_caller(&live.id, &ip);
        let principal = caller.principal.clone();
        let label = if live.label.is_empty() { String::new() } else { format!(" {}", live.label) };
        let signed = self.sign_read(&live.project, ca, csr, names, None, "est", &principal, |c, s, at| {
            // Revoked or spent since it was read, or (a request straight to roll) turned proxy-only
            // by a request through a proxy meanwhile: nothing is issued.
            let direct = if forwarded.is_none() { " AND COALESCE(proxied_only, 0) <> 1" } else { "" };
            let took = match op {
                Op::Enroll => c.execute(&format!("UPDATE est_bindings SET uses = uses + 1, used_at = ? WHERE id = ? AND revoked_at IS NULL AND (max_uses IS NULL OR uses < max_uses){direct}"), params![at, live.id])?,
                Op::Reenroll => c.execute(&format!("UPDATE est_bindings SET used_at = ? WHERE id = ? AND revoked_at IS NULL{direct}"), params![at, live.id])?,
            };
            if took == 0 {
                return Err(Error::Forbidden("this EST binding was revoked, made all its enrolments, or turned proxy-only meanwhile".into()));
            }
            // Its first request through a TLS proxy makes it proxy-only, in this write: from now on
            // a request that comes straight to roll (or whose proxy headers were stripped on the
            // way) is refused. Only while it's undecided (NULL): an admin's off stays off.
            let became = forwarded.is_some() && !live.proxied_only && c.execute("UPDATE est_bindings SET proxied_only = 1 WHERE id = ? AND proxied_only IS NULL", [&live.id])? == 1;
            let became = if became { "; the binding is proxy-only from now on (its first request through a TLS proxy): a request straight to roll is refused until an admin turns that off" } else { "" };
            // What it renews ends here: renewed once (a racing reenroll of it issues nothing), and
            // revoked as superseded.
            if let Some(old) = &renews {
                if c.execute("UPDATE est_certs SET renewed_at = ? WHERE ca_id = ? AND serial = ? AND renewed_at IS NULL", params![at, ca, old])? == 0 {
                    return Err(Error::Forbidden(format!("{old} was renewed meanwhile: a certificate is reenrolled once")));
                }
                c.execute("UPDATE ca_certs SET revoked_at = ?, revoked_by = ?, reason = ? WHERE ca_id = ? AND serial = ? AND revoked_at IS NULL", params![at, principal, pki::CaRevokeReason::Superseded.code(), ca, old])?;
            }
            c.execute("INSERT INTO est_certs (ca_id, serial, binding_id, names, not_after, key_hash) VALUES (?, ?, ?, ?, ?, ?)", params![ca, s.serial, live.id, names_json, s.not_after, key])?;
            let (action, what) = match &renews {
                None => ("ca.est.enroll", "enrolled".to_string()),
                Some(old) => ("ca.est.reenroll", format!("reenrolled (renewing {old}, revoked as superseded)")),
            };
            let summary = format!("{} {what} {} over EST for {} (binding {}{label}, made by {}{through}){became}", live.ca_name, s.serial, s.names.join(", "), live.id, live.created_by);
            audit::record(c, self.keys()?, &live.project, &caller, action, None, None, &[], &summary, at)
        })?;
        if renews.is_some() {
            // This node's next CRL and OCSP answers have the old one at once; another node's within a minute.
            self.crls.lock().expect("crls").revoked(ca);
        }
        let der = ders(&signed.certificate);
        Ok(certs_only(&der))
    }

    /// Certificates' rows past their end.
    pub(crate) fn sweep_est(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM est_certs WHERE not_after < ?", [now])?))?;
        self.sweep_est_proxies()
    }
}

/// EST's rows for a CA, when the CA goes.
pub(crate) fn forget_ca(c: &Conn<'_>, ca: &str) -> Result<()> {
    c.execute("DELETE FROM est_bindings WHERE ca_id = ?", [ca])?;
    c.execute("DELETE FROM est_certs WHERE ca_id = ?", [ca])?;
    crate::est_proxy::forget_ca(c, ca)
}

// ── the routes ──

type S = State<Arc<Secrets>>;

pub(crate) fn routes() -> Router<Arc<Secrets>> {
    let mut r = Router::new();
    for base in ["/v1/secrets/est/{ca}", "/.well-known/est/{ca}"] {
        r = r
            .route(&format!("{base}/cacerts"), get(cacerts))
            .route(&format!("{base}/simpleenroll"), post(|State(s): S, Path(ca): Path<String>, req: Request| enroll(s, ca, Op::Enroll, req)))
            .route(&format!("{base}/simplereenroll"), post(|State(s): S, Path(ca): Path<String>, req: Request| enroll(s, ca, Op::Reenroll, req)));
    }
    r
}

async fn cacerts(State(s): S, Path(ca): Path<String>) -> Response {
    respond(tokio::task::spawn_blocking(move || s.est_cacerts(&ca)).await)
}

async fn enroll(s: Arc<Secrets>, ca: String, op: Op, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, BODY_MAX).await else {
        return respond(Ok(Err(Refusal::new(413, format!("an EST request is {} KiB at most", BODY_MAX / 1024)))));
    };
    respond(
        tokio::task::spawn_blocking(move || {
            let ip = s.client_ip(&parts);
            s.est_enroll(&ca, op, &parts, &bytes, ip)
        })
        .await,
    )
}

fn respond(out: std::result::Result<Est<Vec<u8>>, tokio::task::JoinError>) -> Response {
    let out = out.unwrap_or_else(|e| Err(Refusal::from(Error::Internal(e.to_string()))));
    let mut r = match out {
        Ok(der) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/pkcs7-mime; smime-type=certs-only"), (header::HeaderName::from_static("content-transfer-encoding"), "base64")],
            format!("{}\r\n", base64_lines(&der)),
        )
            .into_response(),
        Err(f) => {
            let status = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut r = (status, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], format!("{}\n", f.message)).into_response();
            if f.challenge {
                r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"roll EST\", charset=\"UTF-8\""));
            }
            if let Some(v) = f.retry_after.and_then(|w| HeaderValue::from_str(&w.to_string()).ok()) {
                r.headers_mut().insert(header::RETRY_AFTER, v);
            }
            r
        }
    };
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
