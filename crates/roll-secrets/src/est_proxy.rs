//! EST behind a customer's own TLS-terminating proxy (docs/secrets.md, "EST", "Behind your own TLS
//! proxy"). RFC 7030 proves a device, and on a reenroll its old key, with TLS client authentication
//! (§3.3.2); a CDN in front of rolld ends TLS, so a client certificate never reaches it. A proxy
//! of the customer's (nginx, Envoy, HAProxy) ends the device's mutual TLS and passes the verified
//! certificate on in a header; a CA trusts it only as a proxy an admin registered on that CA:
//!
//! - **Recognising it.** `hmac` (the default): the proxy sends `Roll-EST-Proxy: v=2, id=…, t=…,
//!   n=…, sig=…`, an HMAC-SHA256 with the proxy's secret (shown once, sealed with the project's
//!   data key) over [`proof_message`]: the method, the CA and operation, a timestamp within
//!   [`SKEW_S`] of roll's clock, a nonce taken once, the certificate header exactly as sent, and
//!   (`v=2`) the SHA-256 of the request's body, so nothing that ends TLS between the proxy and
//!   rolld (a CDN, a load balancer) can swap the CSR. A `v1` proof (no `v=`) covers no body: est.rs
//!   takes it only where a swapped CSR gains nothing (a reenroll onto the same key).
//!   `address`: the TCP peer is one of the proxy's addresses, each a single host (never a range,
//!   where a general load balancer of the self-hoster's could pass anyone's header on); only where
//!   nothing is in front of rolld ([`Secrets::set_behind_proxy`]), refused at registration and at
//!   use otherwise. A reenroll onto a new key through one takes the binding's password too.
//! - **Spoofing.** A request carrying a certificate header (`Roll-EST-Client-Cert` or
//!   `X-Forwarded-Client-Cert`) that no registered proxy of this CA proves is refused, never read
//!   and never ignored; so is one carrying the header the proxy doesn't send. With no proxy at all,
//!   every such request is refused: a header is never a certificate on its own.
//! - **What's read.** One certificate (and Envoy's `Chain=`), URL-encoded PEM, bounded by
//!   [`HEADER_MAX`] and [`CHAIN_MAX`]: never sized from anything the peer wrote. Chains are checked
//!   with rustls-webpki (FIPS: the FIPS provider's algorithms), plus what webpki leaves out: every
//!   issuer a CA with `keyCertSign`, anchors valid now, and a leaf with `digitalSignature`.
//!
//! A forwarded certificate on a reenroll is the one being renewed (est.rs); on an enrolment it's
//! checked against the binding's `client_issuer` when the binding asks for one (`client_cert`).

use crate::access::{Action, Caller, Scope};
use crate::{Error, Result, Secrets, Value, audit, names};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use x509_parser::certificate::X509Certificate;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS est_proxies (
    id TEXT PRIMARY KEY,
    ca_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    label TEXT NOT NULL,
    proof TEXT NOT NULL,
    secret BLOB,
    addresses TEXT,
    header TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS est_proxies_ca ON est_proxies (ca_id);
CREATE TABLE IF NOT EXISTS est_proxy_nonces (
    proxy_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (proxy_id, nonce)
) WITHOUT ROWID;
";

/// The proxy's proof.
pub const PROOF_HEADER: &str = "roll-est-proxy";
/// A URL-encoded PEM certificate (nginx's `$ssl_client_escaped_cert`).
pub const PEM_HEADER: &str = "roll-est-client-cert";
/// Envoy's, `Cert="<URL-encoded PEM>"` (and `Chain=`).
pub const XFCC_HEADER: &str = "x-forwarded-client-cert";
/// How far a proof's timestamp may be from roll's clock, either way.
pub const SKEW_S: i64 = 300;
/// The longest certificate header read (and proof header).
const HEADER_MAX: usize = 32 * 1024;
/// Certificates above a device's that a request may carry (Envoy's `Chain=`).
const CHAIN_MAX: usize = 4;
/// A binding's issuer: its PEM's size and certificates.
pub const ISSUER_PEM_MAX: usize = 64 * 1024;
const ISSUER_CERTS_MAX: usize = 10;
/// Proxies one CA trusts, and addresses one proxy has.
const PROXIES_MAX: i64 = 20;
const ADDRESSES_MAX: usize = 8;

/// How a CA recognises a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Proof {
    /// An HMAC over the request with the proxy's secret.
    Hmac,
    /// The connection's source address (only with nothing in front of rolld).
    Address,
}

/// How a proxy passes the device's certificate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CertHeader {
    /// `Roll-EST-Client-Cert`: URL-encoded PEM.
    Pem,
    /// Envoy's `X-Forwarded-Client-Cert`.
    Xfcc,
}

impl CertHeader {
    fn name(self) -> &'static str {
        match self {
            CertHeader::Pem => PEM_HEADER,
            CertHeader::Xfcc => XFCC_HEADER,
        }
    }
    fn word(self) -> &'static str {
        match self {
            CertHeader::Pem => "pem",
            CertHeader::Xfcc => "xfcc",
        }
    }
}

/// Whether an enrolment needs a device certificate from the binding's issuer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientCert {
    /// Checked when one is presented; an enrolment without one goes on.
    Optional,
    /// No enrolment without one.
    Required,
}

impl ClientCert {
    pub(crate) fn word(self) -> &'static str {
        match self {
            ClientCert::Optional => "optional",
            ClientCert::Required => "required",
        }
    }
    pub(crate) fn stored(s: Option<&str>) -> Option<ClientCert> {
        match s {
            Some("optional") => Some(ClientCert::Optional),
            Some("required") => Some(ClientCert::Required),
            _ => None,
        }
    }
}

/// A TLS proxy a CA trusts to pass on a device's certificate. Its secret is shown once.
#[derive(Debug, Serialize)]
pub struct Proxy {
    /// `estp_…`, the `id=` in its proof.
    pub id: String,
    pub label: String,
    pub proof: Proof,
    pub header: CertHeader,
    /// `address`: where it connects from.
    pub addresses: Option<Vec<String>>,
    /// Addresses it was registered with that are ranges, from before an address proxy took single
    /// hosts only: they match nothing now. Register the proxy again with its hosts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub too_wide: Vec<String>,
    pub created_at: i64,
    pub created_by: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProxy {
    #[serde(default)]
    pub label: Option<String>,
    /// `hmac` by default.
    #[serde(default)]
    pub proof: Option<Proof>,
    /// `pem` by default.
    #[serde(default)]
    pub header: Option<CertHeader>,
    /// `address`'s: IP addresses of single hosts (an IPv4 /32 or IPv6 /128 at most).
    #[serde(default)]
    pub addresses: Option<Vec<String>>,
}

/// A new proxy and, for `hmac`, its secret, shown this once.
#[derive(Debug, Serialize)]
pub struct NewProxyKey {
    #[serde(flatten)]
    pub proxy: Proxy,
    /// The HMAC key (its text's bytes): in the answer, never in a `Debug`.
    pub secret: Option<Value>,
    /// The header its proof goes in, and the one its certificate goes in.
    pub proof_header: Option<&'static str>,
    pub cert_header: &'static str,
}

pub(crate) fn secret_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:est-proxy:{project}:{id}")
}

/// What a `v1` proof's HMAC covers: the method, the CA and operation (the path's last two
/// segments, the same at every base and behind any prefix), the timestamp and nonce, and the
/// certificate header's value exactly as sent (empty when there's none). No body: see
/// [`proof_message_v2`].
pub fn proof_message(method: &str, ca: &str, op: &str, t: &str, nonce: &str, cert: &str) -> String {
    format!("roll-est-proxy-v1\n{method}\n{ca}/{op}\n{t}\n{nonce}\n{cert}")
}

/// What a `v2` proof's HMAC covers: [`proof_message`]'s lines under `roll-est-proxy-v2`, then the
/// lowercase hex SHA-256 of the request's body as received ([`body_hash`]).
pub fn proof_message_v2(method: &str, ca: &str, op: &str, t: &str, nonce: &str, cert: &str, body_sha256: &str) -> String {
    format!("roll-est-proxy-v2\n{method}\n{ca}/{op}\n{t}\n{nonce}\n{cert}\n{body_sha256}")
}

/// The lowercase hex SHA-256 of a request's body, as a `v2` proof names it.
pub fn body_hash(body: &[u8]) -> String {
    use roll_crypto::sha2::Digest;
    roll_crypto::sha2::Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect()
}

/// A device certificate a proxy passed on, as DER, with what's above it when the proxy sends that.
pub(crate) struct Presented {
    pub leaf: Vec<u8>,
    pub chain: Vec<Vec<u8>>,
}

impl Presented {
    /// Its serial (lowercase hex, as roll keeps them) and issuer, for refusals and the audit log.
    pub(crate) fn describe(&self) -> (String, String) {
        match x509_parser::parse_x509_certificate(&self.leaf) {
            Ok((_, c)) => (crate::pki::hex(c.raw_serial()), c.issuer().to_string()),
            Err(_) => (String::new(), String::new()),
        }
    }
}

/// A request a registered proxy vouched for.
pub(crate) struct Forwarded {
    pub proxy: String,
    pub label: String,
    /// None: the device presented no certificate to the proxy.
    pub cert: Option<Presented>,
    /// The proof covers the body too (a `v2` HMAC, or an address proxy, whose connection is
    /// rolld's own with nothing between): a CSR the proxy passed on is the device's.
    pub covers_body: bool,
    /// An address proxy: recognised only by where it connects from, so a reenroll onto a new key
    /// through it takes the binding's password too.
    pub by_address: bool,
}

impl Forwarded {
    /// How the audit log names it: the proxy, and the certificate when `verified`.
    pub(crate) fn audit(&self, verified: bool) -> String {
        let label = if self.label.is_empty() { String::new() } else { format!(" ({})", self.label) };
        match (&self.cert, verified) {
            (Some(c), true) => {
                let (serial, issuer) = c.describe();
                format!("; through TLS proxy {}{label}, client certificate {serial} from {issuer}", self.proxy)
            }
            _ => format!("; through TLS proxy {}{label}", self.proxy),
        }
    }
}

const PROXY_COLUMNS: &str = "id, label, proof, header, addresses, created_at, created_by";

fn proxy_row(r: &code_sql::Row<'_>) -> code_sql::Result<Proxy> {
    let proof: String = r.get(2)?;
    let header: String = r.get(3)?;
    let addresses: Option<Vec<String>> = r.get::<_, Option<String>>(4)?.and_then(|a| serde_json::from_str(&a).ok());
    Ok(Proxy {
        too_wide: addresses.iter().flatten().filter(|a| address(a).is_err()).cloned().collect(),
        id: r.get(0)?,
        label: r.get(1)?,
        proof: if proof == "address" { Proof::Address } else { Proof::Hmac },
        header: if header == "xfcc" { CertHeader::Xfcc } else { CertHeader::Pem },
        addresses,
        created_at: r.get(5)?,
        created_by: r.get(6)?,
    })
}

/// A CA's proxies, oldest first.
pub(crate) fn listed(c: &code_sql::Conn<'_>, ca: &str) -> code_sql::Result<Vec<Proxy>> {
    c.query(&format!("SELECT {PROXY_COLUMNS} FROM est_proxies WHERE ca_id = ? ORDER BY created_at, id"), [ca], proxy_row)
}

/// Its rows, when the CA goes.
pub(crate) fn forget_ca(c: &code_sql::Conn<'_>, ca: &str) -> Result<()> {
    c.execute("DELETE FROM est_proxy_nonces WHERE proxy_id IN (SELECT id FROM est_proxies WHERE ca_id = ?)", [ca])?;
    c.execute("DELETE FROM est_proxies WHERE ca_id = ?", [ca])?;
    Ok(())
}

/// An address a proxy connects from: one host, a bare address or an IPv4 /32 or IPv6 /128. Never a
/// range: anything else in it (a self-hoster's general load balancer or nginx that passes client
/// headers through) would pass a device certificate header of anyone's as the proxy's. Never
/// loopback, unspecified or link-local: a proxy on rolld's own host, or anything that reaches it
/// there (a sidecar, another tenant's process), isn't one proven by where it connects from. An
/// IPv4-mapped IPv6 address is its IPv4 one. An entry stored as a range before this (no longer
/// read: [`Proxy::too_wide`]) matches nothing.
fn address(s: &str) -> std::result::Result<ipnet::IpNet, String> {
    let s = s.trim();
    let net = match s.parse::<std::net::IpAddr>() {
        Ok(ip) => ipnet::IpNet::from(ip.to_canonical()),
        Err(_) => match s.parse::<ipnet::IpNet>().map_err(|_| format!("{s} isn't an IP address or network"))? {
            ipnet::IpNet::V6(n) if n.addr().to_ipv4_mapped().is_some() && n.prefix_len() >= 96 => {
                let v4 = n.addr().to_ipv4_mapped().unwrap_or(std::net::Ipv4Addr::UNSPECIFIED);
                ipnet::IpNet::V4(ipnet::Ipv4Net::new(v4, n.prefix_len() - 96).map_err(|_| format!("{s} isn't an IP network"))?)
            }
            n => n,
        },
    };
    let ip = net.network();
    let local = match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified() || v6.is_unicast_link_local(),
    };
    if local {
        return Err(format!("{s} is a loopback, unspecified or link-local address: anything on rolld's own host or link connects from there, so it proves no proxy (use proof hmac)"));
    }
    if net.prefix_len() != net.max_prefix_len() {
        return Err(format!("{s} is a range: an address proxy's addresses are single hosts (an IPv4 /32 or IPv6 /128), since anything else in a range that connects to rolld could pass a device's certificate header as the proxy"));
    }
    Ok(net.trunc())
}

/// The certificates (DER) in a PEM, at most `max`; anything else in it is ignored.
fn pem_certs(pem: &[u8], max: usize, what: &str) -> std::result::Result<Vec<Vec<u8>>, String> {
    let mut out = vec![];
    for p in x509_parser::pem::Pem::iter_from_buffer(pem) {
        let p = p.map_err(|_| format!("{what} isn't PEM"))?;
        if p.label != "CERTIFICATE" {
            continue;
        }
        if out.len() == max {
            return Err(format!("{what} holds more than {max} certificates"));
        }
        out.push(p.contents);
    }
    Ok(out)
}

/// URL-encoded PEM (nginx's `$ssl_client_escaped_cert`, Envoy's `Cert=` and `Chain=`).
fn escaped_pem(v: &str, max: usize, what: &str) -> std::result::Result<Vec<Vec<u8>>, String> {
    let pem: Vec<u8> = percent_encoding::percent_decode_str(v).collect();
    pem_certs(&pem, max, what)
}

/// Envoy's `X-Forwarded-Client-Cert`: one element (`SANITIZE_SET`), its `Cert=` and `Chain=`. A
/// quoted value may hold `\"` (and `\\`), as Envoy writes a subject's quotes; a key given twice
/// in the element is refused, never one of them picked.
fn xfcc(v: &str) -> std::result::Result<Option<Presented>, String> {
    // Split on `sep` outside double quotes; a backslash inside quotes escapes the next character.
    fn split(s: &str, sep: char) -> Vec<&str> {
        let (mut out, mut quoted, mut escaped, mut from) = (vec![], false, false, 0);
        for (i, ch) in s.char_indices() {
            match ch {
                _ if escaped => escaped = false,
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                c if c == sep && !quoted => {
                    out.push(&s[from..i]);
                    from = i + 1;
                }
                _ => {}
            }
        }
        out.push(&s[from..]);
        out
    }
    // A value, its quotes and escapes taken off.
    fn unquoted(v: &str) -> String {
        let v = v.trim();
        let Some(inner) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else { return v.to_string() };
        let (mut out, mut escaped) = (String::with_capacity(inner.len()), false);
        for ch in inner.chars() {
            match ch {
                _ if escaped => {
                    out.push(ch);
                    escaped = false;
                }
                '\\' => escaped = true,
                c => out.push(c),
            }
        }
        out
    }
    let elements = split(v, ',');
    if elements.len() != 1 {
        return Err(format!("{XFCC_HEADER} holds {} elements, one per proxy it passed: set Envoy's forward_client_cert_details to SANITIZE_SET", elements.len()));
    }
    let (mut cert, mut chain) = (None, None);
    let mut seen = std::collections::HashSet::new();
    for pair in split(elements[0], ';') {
        let Some((k, val)) = pair.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        if !seen.insert(k.clone()) {
            return Err(format!("{XFCC_HEADER} names {k} twice in one element"));
        }
        match k.as_str() {
            "cert" => cert = Some(unquoted(val)),
            "chain" => chain = Some(unquoted(val)),
            _ => {}
        }
    }
    let Some(cert) = cert.filter(|c| !c.is_empty()) else { return Ok(None) };
    let leaf = match escaped_pem(&cert, 1, &format!("{XFCC_HEADER}'s Cert"))?.pop() {
        Some(l) => l,
        None => return Err(format!("{XFCC_HEADER}'s Cert holds no certificate")),
    };
    let chain = match chain {
        Some(c) if !c.is_empty() => escaped_pem(&c, CHAIN_MAX + 1, &format!("{XFCC_HEADER}'s Chain"))?.into_iter().filter(|d| *d != leaf).collect(),
        _ => vec![],
    };
    if chain.len() > CHAIN_MAX {
        return Err(format!("{XFCC_HEADER}'s Chain holds more than {CHAIN_MAX} certificates above the device's"));
    }
    Ok(Some(Presented { leaf, chain }))
}

/// `Roll-EST-Proxy`'s version (`v`: 1 when absent, or 2), `id`, `t`, `n` and `sig`.
struct ProofFields {
    v2: bool,
    id: String,
    t: String,
    n: String,
    sig: Vec<u8>,
}

fn proof_fields(v: &str) -> Option<ProofFields> {
    let (mut version, mut id, mut t, mut n, mut sig) = (None, None, None, None, None);
    for part in v.split(',') {
        let (k, val) = part.split_once('=')?;
        let val = val.trim().to_string();
        let slot = match k.trim() {
            "v" => &mut version,
            "id" => &mut id,
            "t" => &mut t,
            "n" => &mut n,
            "sig" => &mut sig,
            _ => return None,
        };
        if slot.replace(val).is_some() {
            return None;
        }
    }
    let v2 = match version.as_deref() {
        None | Some("1") => false,
        Some("2") => true,
        Some(_) => return None,
    };
    let n = n.filter(|n| (8..=128).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))?;
    let t = t.filter(|t| (1..=12).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()))?;
    let sig = sig.filter(|s| s.len() == 64)?;
    let sig = (0..64).step_by(2).map(|i| u8::from_str_radix(sig.get(i..i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>()?;
    Some(ProofFields { v2, id: id?, t, n, sig })
}

/// Whether `c` may stand above another certificate: a CA (basicConstraints `cA`, required), with
/// `keyCertSign` where it has a keyUsage. An extension that doesn't parse refuses it.
fn issues(c: &X509Certificate<'_>) -> bool {
    let ca = matches!(c.basic_constraints(), Ok(Some(b)) if b.value.ca);
    let signs = match c.key_usage() {
        Ok(Some(k)) => k.value.key_cert_sign(),
        Ok(None) => true,
        Err(_) => false,
    };
    ca && signs
}

/// A binding's `client_issuer`: 1–[`ISSUER_CERTS_MAX`] CA certificates (a manufacturer's IDevID
/// CA, and its root), each a CA with `keyCertSign`, valid now, and none of them for a key of
/// `own` (the CA's own certificates, current and earlier, and what's above them: every
/// certificate it issued chains to those, so a device would prove nothing by presenting one).
/// Answers their subjects.
pub(crate) fn check_issuer(pem: &str, now_ms: i64, own: &[Vec<u8>]) -> std::result::Result<Vec<String>, String> {
    if pem.len() > ISSUER_PEM_MAX {
        return Err(format!("client_issuer is {} KiB at most", ISSUER_PEM_MAX / 1024));
    }
    let ders = pem_certs(pem.as_bytes(), ISSUER_CERTS_MAX, "client_issuer")?;
    if ders.is_empty() {
        return Err("client_issuer is the PEM of the CA certificates a device's certificate is from (its manufacturer's IDevID CA)".into());
    }
    let now = x509_parser::time::ASN1Time::from_timestamp(now_ms / 1000).map_err(|_| "roll's clock".to_string())?;
    let own_keys: Vec<Vec<u8>> = own.iter().filter_map(|d| x509_parser::parse_x509_certificate(d).ok().map(|(_, c)| c.public_key().raw.to_vec())).collect();
    let mut subjects = vec![];
    for der in &ders {
        let c = match x509_parser::parse_x509_certificate(der) {
            Ok(([], c)) => c,
            _ => return Err("a certificate in client_issuer doesn't parse".into()),
        };
        if own_keys.iter().any(|k| k.as_slice() == c.public_key().raw) {
            return Err(format!("{} in client_issuer is this CA's own (or above it): every certificate the CA issued chains to it, so it proves no device's maker", c.subject()));
        }
        if !issues(&c) {
            return Err(format!("{} in client_issuer isn't a CA's certificate that signs others (basicConstraints cA, keyCertSign)", c.subject()));
        }
        if !c.validity().is_valid_at(now) {
            return Err(format!("{} in client_issuer has expired or isn't valid yet", c.subject()));
        }
        subjects.push(c.subject().to_string());
    }
    Ok(subjects)
}

/// The subjects of a stored `client_issuer`, for listings.
pub(crate) fn issuer_subjects(pem: &str) -> Vec<String> {
    pem_certs(pem.as_bytes(), ISSUER_CERTS_MAX, "client_issuer").unwrap_or_default().iter().filter_map(|d| x509_parser::parse_x509_certificate(d).ok().map(|(_, c)| c.subject().to_string())).collect()
}

/// `p.leaf` chains through `p.chain` to one of `anchors` at `now_ms`: rustls-webpki's path
/// building (signatures, validity, basic constraints, path lengths, name constraints, and the
/// clientAuth extended usage where a certificate lists extended usages), plus what it leaves out:
/// anchors valid now and CAs that sign others, intermediates the same, and the device's own a
/// key that signs (`digitalSignature`, where it has a keyUsage).
pub(crate) fn verify_chain(p: &Presented, anchors: &[Vec<u8>], now_ms: i64, to: &str) -> std::result::Result<(), String> {
    use rustls_pki_types::{CertificateDer, UnixTime};
    let now = x509_parser::time::ASN1Time::from_timestamp(now_ms / 1000).map_err(|_| "roll's clock".to_string())?;
    let leaf = match x509_parser::parse_x509_certificate(&p.leaf) {
        Ok(([], c)) => c,
        _ => return Err("the client certificate doesn't parse".into()),
    };
    if let Ok(Some(k)) = leaf.key_usage()
        && !k.value.digital_signature()
    {
        return Err("the client certificate's key usage doesn't take digitalSignature, which TLS client authentication needs".into());
    }
    for der in &p.chain {
        match x509_parser::parse_x509_certificate(der) {
            Ok(([], c)) if issues(&c) => {}
            _ => return Err("a certificate in the client's chain isn't a CA's that signs others".into()),
        }
    }
    let anchors: Vec<&Vec<u8>> = anchors.iter().filter(|d| matches!(x509_parser::parse_x509_certificate(d), Ok(([], c)) if issues(&c) && c.validity().is_valid_at(now))).collect();
    let anchor_ders: Vec<CertificateDer<'_>> = anchors.iter().map(|d| CertificateDer::from(d.as_slice())).collect();
    let anchors: Vec<_> = anchor_ders.iter().filter_map(|c| webpki::anchor_from_trusted_cert(c).ok()).collect();
    if anchors.is_empty() {
        return Err(format!("{to} has no CA certificate valid now"));
    }
    let intermediates: Vec<CertificateDer<'_>> = p.chain.iter().map(|d| CertificateDer::from(d.as_slice())).collect();
    let leaf_der = CertificateDer::from(p.leaf.as_slice());
    let ee = webpki::EndEntityCert::try_from(&leaf_der).map_err(|_| "the client certificate doesn't parse".to_string())?;
    // A FIPS build checks the chain with the FIPS provider's algorithms only, not webpki's ring ones.
    let algs = if roll_tls::FIPS { roll_tls::provider(roll_tls::rustls::crypto::ring::default_provider).signature_verification_algorithms.all } else { webpki::ALL_VERIFICATION_ALGS };
    let at = UnixTime::since_unix_epoch(std::time::Duration::from_secs((now_ms / 1000).max(0) as u64));
    ee.verify_for_usage(algs, &anchors, &intermediates, at, webpki::KeyUsage::client_auth(), None, None).map(|_| ()).map_err(|e| {
        let why = match e {
            webpki::Error::CertExpired { .. } => "it has expired",
            webpki::Error::CertNotValidYet { .. } => "it isn't valid yet",
            webpki::Error::CaUsedAsEndEntity => "it's a CA's certificate, not a device's",
            webpki::Error::RequiredEkuNotFoundContext(_) => "its extended key usage doesn't take TLS client authentication",
            _ => "its chain doesn't reach it",
        };
        format!("the client certificate isn't from {to}: {why}")
    })
}

impl Secrets {
    /// Whether something ends rolld's connections before they reach it: roll's edge (`ROLL_EDGE`,
    /// as roll-access decides it), or a proxy rolld trusts X-Forwarded-For from. rolld says so at
    /// startup; `Options::trust_forwarded_for` says it too. Then a connection's address proves no
    /// EST proxy: `proof: address` is refused when it's registered and never matched.
    pub fn set_behind_proxy(&self, behind: bool) {
        self.behind_proxy.fetch_or(behind, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn behind_proxy(&self) -> bool {
        self.behind_proxy.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Register a TLS proxy on `ca` (admin, audited). An `hmac` proxy's secret is in this answer only.
    pub fn add_est_proxy(&self, project: &str, ca: &str, n: NewProxy, caller: &Caller) -> Result<NewProxyKey> {
        caller.need(Action::Admin, &Scope::project(project))?;
        let dek = self.project(project)?;
        let (_, ca_name, _) = self.est_ca(Some(project), ca)?;
        let label = n.label.unwrap_or_default().trim().to_string();
        if label.chars().count() > 64 || label.chars().any(char::is_control) {
            return Err(Error::BadRequest("a proxy's label is 64 characters at most".into()));
        }
        let proof = n.proof.unwrap_or(Proof::Hmac);
        let header = n.header.unwrap_or(CertHeader::Pem);
        let addresses = match (proof, n.addresses) {
            (Proof::Hmac, None) => None,
            (Proof::Hmac, Some(_)) => return Err(Error::BadRequest("addresses are an address proxy's (proof: address); an hmac proxy is recognised by its secret wherever it is".into())),
            (Proof::Address, _) if self.behind_proxy() => {
                return Err(Error::BadRequest("rolld here is behind something that ends its connections (roll's edge, a CDN or a load balancer), so a connection's address proves nothing: use proof hmac".into()));
            }
            (Proof::Address, list) => {
                let list = list.unwrap_or_default();
                if list.is_empty() || list.len() > ADDRESSES_MAX {
                    return Err(Error::BadRequest(format!("an address proxy has 1–{ADDRESSES_MAX} addresses")));
                }
                Some(list.iter().map(|a| address(a).map(|n| n.to_string())).collect::<std::result::Result<Vec<_>, _>>().map_err(Error::BadRequest)?)
            }
        };
        // Whoever holds its secret, or comes from its address, says which device is asking.
        caller.need_fresh_at("trusting a TLS proxy", "in this project")?;
        let id = names::new_id("estp", 20);
        let secret = (proof == Proof::Hmac).then(|| {
            let mut raw = [0u8; 32];
            roll_crypto::random(&mut raw);
            Value::new({
                use base64::Engine;
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
            })
        });
        let sealed = secret.as_ref().map(|s| dek.seal(&secret_aad(project, &id), s));
        let now = self.db.now_ms()?;
        let addresses_json = addresses.as_ref().map(crate::json);
        let proof_word = if proof == Proof::Hmac { "hmac" } else { "address" };
        self.db.write(|c| {
            let have: i64 = c.query_row("SELECT COUNT(*) FROM est_proxies WHERE ca_id = ?", [ca], |r| r.get(0))?;
            if have >= PROXIES_MAX {
                return Err(Error::Conflict("limit", format!("{ca_name} trusts {have} TLS proxies, the most it takes: remove one first")));
            }
            c.execute(
                "INSERT INTO est_proxies (id, ca_id, project_id, label, proof, secret, addresses, header, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, ca, project, label, proof_word, sealed, addresses_json, header.word(), now, caller.did()],
            )?;
            let how = match &addresses {
                Some(a) => format!("from {}", a.join(", ")),
                None => "by an HMAC with its secret".to_string(),
            };
            let label = if label.is_empty() { String::new() } else { format!(" ({label})") };
            audit::record(c, self.keys()?, project, caller, "ca.est.proxy.add", None, None, &[], &format!("{ca_name}: trusts TLS proxy {id}{label}, recognised {how}, passing client certificates in {}", header.name()), now)
        })?;
        let proxy = Proxy { id, label, proof, header, addresses, too_wide: vec![], created_at: now, created_by: caller.did().to_string() };
        Ok(NewProxyKey { proxy, proof_header: secret.is_some().then_some(PROOF_HEADER), secret, cert_header: header.name() })
    }

    /// Stop trusting a proxy (admin, audited): its next request is refused.
    pub fn remove_est_proxy(&self, project: &str, ca: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let (_, ca_name, _) = self.est_ca(Some(project), ca)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if c.execute("DELETE FROM est_proxies WHERE id = ? AND ca_id = ?", [id, ca])? == 0 {
                return Err(Error::NotFound(format!("{ca_name} trusts no TLS proxy {id}")));
            }
            c.execute("DELETE FROM est_proxy_nonces WHERE proxy_id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "ca.est.proxy.remove", None, None, &[], &format!("{ca_name}: no longer trusts TLS proxy {id}"), now)
        })
    }

    /// The proxy an EST request came through, proven, and the certificate it passed on; none for a
    /// request that carries no proxy header at all. A certificate header that no registered proxy
    /// of `ca` proves is refused (403), never read or ignored. `body` is the request's, already
    /// bounded by EST's cap: a `v2` proof covers its hash.
    pub(crate) fn est_forwarded(&self, ca: &str, op: &str, parts: &axum::http::request::Parts, body: &[u8]) -> Result<Option<Forwarded>> {
        let h = &parts.headers;
        let all = |name: &str| -> Result<Vec<&str>> {
            h.get_all(name)
                .iter()
                .map(|v| {
                    if v.len() > HEADER_MAX {
                        return Err(Error::BadRequest(format!("{name} is {} KiB at most", HEADER_MAX / 1024)));
                    }
                    v.to_str().map_err(|_| Error::BadRequest(format!("{name} isn't visible ASCII")))
                })
                .collect()
        };
        let (proofs, pems, xfccs) = (all(PROOF_HEADER)?, all(PEM_HEADER)?, all(XFCC_HEADER)?);
        if proofs.is_empty() && pems.is_empty() && xfccs.is_empty() {
            return Ok(None);
        }
        let carried = if !pems.is_empty() { PEM_HEADER } else { XFCC_HEADER };
        let unproven = || Error::Forbidden(format!("this request carries {carried} but no proof from a TLS proxy this CA trusts: roll never takes a client certificate from a header alone (docs/secrets.md, \"Behind your own TLS proxy\")"));
        type Row = (String, String, String, String, Option<Vec<u8>>, Option<String>, String, String);
        let row_of = |r: &code_sql::Row<'_>| -> code_sql::Result<Row> { Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)) };
        const COLS: &str = "id, project_id, label, proof, secret, addresses, header, created_by";
        let now = self.db.now_ms()?;
        let (row, proof) = match proofs.as_slice() {
            [] => {
                // No HMAC: only an address proxy, where the TCP peer is the proxy itself.
                if self.behind_proxy() {
                    return Err(unproven());
                }
                let peer = parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_canonical());
                let Some(peer) = peer else { return Err(unproven()) };
                let rows: Vec<Row> = self.db.read(|c| c.query(&format!("SELECT {COLS} FROM est_proxies WHERE ca_id = ? AND proof = 'address' ORDER BY id"), [ca], row_of))?;
                let hit = rows.into_iter().find(|r| r.5.as_deref().and_then(|a| serde_json::from_str::<Vec<String>>(a).ok()).unwrap_or_default().iter().any(|n| address(n).is_ok_and(|n| n.contains(&peer))));
                (hit.ok_or_else(unproven)?, None)
            }
            [one] => {
                let f = proof_fields(one).ok_or_else(|| Error::BadRequest(format!("{PROOF_HEADER} is `v=2, id=<proxy>, t=<unix seconds>, n=<nonce>, sig=<hex HMAC-SHA256>`")))?;
                let row: Option<Row> = self.db.read(|c| c.query_row(&format!("SELECT {COLS} FROM est_proxies WHERE id = ? AND ca_id = ? AND proof = 'hmac'"), [f.id.as_str(), ca], row_of).optional())?;
                (row.ok_or_else(|| Error::Forbidden(format!("{} isn't a TLS proxy this CA trusts", f.id)))?, Some(f))
            }
            _ => return Err(Error::BadRequest(format!("one {PROOF_HEADER} header, not {}", proofs.len()))),
        };
        let (id, project, label, _, sealed, _, header, created_by) = row;
        let header = if header == "xfcc" { CertHeader::Xfcc } else { CertHeader::Pem };
        let (mine, other) = match header {
            CertHeader::Pem => (&pems, &xfccs),
            CertHeader::Xfcc => (&xfccs, &pems),
        };
        if !other.is_empty() {
            let theirs = if header == CertHeader::Pem { XFCC_HEADER } else { PEM_HEADER };
            return Err(Error::Forbidden(format!("TLS proxy {id} passes certificates in {}; this request also carries {theirs}, which nothing proves", header.name())));
        }
        if mine.len() > 1 {
            return Err(Error::BadRequest(format!("one {} header, not {}", header.name(), mine.len())));
        }
        let value = mine.first().copied().unwrap_or("");
        // An address proxy's connection is rolld's own, nothing between: what it sent is the body.
        let covers_body = proof.as_ref().is_none_or(|f| f.v2);
        let by_address = proof.is_none();
        if let Some(ProofFields { v2, t, n: nonce, sig, .. }) = proof {
            let secret = match sealed {
                Some(s) => self.project(&project)?.open(&secret_aad(&project, &id), &s)?,
                None => return Err(Error::Internal("an hmac proxy has no secret".into())),
            };
            let msg = if v2 { proof_message_v2(parts.method.as_str(), ca, op, &t, &nonce, value, &body_hash(body)) } else { proof_message(parts.method.as_str(), ca, op, &t, &nonce, value) };
            if !roll_crypto::hmac::sha256_verify(secret.expose().as_bytes(), msg.as_bytes(), &sig) {
                let what = if v2 { " (v2: the body's SHA-256 too, of the body exactly as sent on)" } else { "" };
                return Err(Error::Forbidden(format!("TLS proxy {id}'s proof doesn't verify{what}: sign the request with its secret ({PROOF_HEADER}, docs/secrets.md \"Behind your own TLS proxy\")")));
            }
            let at: i64 = t.parse().unwrap_or_default();
            if (at - now / 1000).abs() > SKEW_S {
                return Err(Error::Forbidden(format!("TLS proxy {id}'s proof is from {at}, more than {SKEW_S} seconds from roll's clock: check the proxy's")));
            }
            // A proof is taken once: a replay of it (a CDN's copy, a log's) proves nothing more. That
            // stops replays, not a change in flight: only a v2 proof binds the body.
            let fresh = self.db.write(|c| {
                c.execute("DELETE FROM est_proxy_nonces WHERE proxy_id = ? AND expires_at < ?", params![id, now])?;
                Ok::<_, Error>(c.execute("INSERT INTO est_proxy_nonces (proxy_id, nonce, expires_at) VALUES (?, ?, ?) ON CONFLICT (proxy_id, nonce) DO NOTHING", params![id, nonce, now + 2 * SKEW_S * 1000])?)
            })?;
            if fresh == 0 {
                return Err(Error::Forbidden(format!("TLS proxy {id}'s proof was used before: each request takes a new nonce")));
            }
        }
        // Trusting a proxy is its maker's registration: it works while they're an admin of the project.
        if !self.maker_reaches(&created_by, &[(Action::Admin, Scope::whole(&project))])? {
            return Err(Error::Forbidden(format!("whoever registered TLS proxy {id} can no longer reach its project")));
        }
        let cert = match (value, header) {
            ("", _) => None,
            (v, CertHeader::Pem) => {
                let mut ders = escaped_pem(v, 1, PEM_HEADER).map_err(Error::BadRequest)?;
                Some(Presented { leaf: ders.pop().ok_or_else(|| Error::BadRequest(format!("{PEM_HEADER} holds no certificate")))?, chain: vec![] })
            }
            (v, CertHeader::Xfcc) => xfcc(v).map_err(Error::BadRequest)?,
        };
        Ok(Some(Forwarded { proxy: id, label, cert, covers_body, by_address }))
    }

    /// Old proofs' nonces, past when their proof could still be taken.
    pub(crate) fn sweep_est_proxies(&self) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM est_proxy_nonces WHERE expires_at < ?", [now])?))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envoys_header_gives_one_certificate_and_its_chain() {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["fake-device.example".to_string()]).unwrap().signed_by(&rcgen::KeyPair::generate().unwrap(), &rcgen::Issuer::from_params(&ca, &ca_key)).unwrap();
        let enc = |pem: &str| percent_encoding::utf8_percent_encode(pem, percent_encoding::NON_ALPHANUMERIC).to_string();
        let v = format!("By=spiffe://fake.example/roll;Hash=00ff;Cert=\"{}\";Chain=\"{}\";Subject=\"CN=fake,O=a;b\";URI=", enc(&leaf.pem()), enc(&format!("{}{}", leaf.pem(), ca_cert.pem())));
        let p = xfcc(&v).unwrap().unwrap();
        assert_eq!((p.leaf.as_slice(), p.chain.len()), (leaf.der().as_ref(), 1), "the leaf, and the chain without it");
        assert!(xfcc(&format!("{v},By=other")).err().unwrap().contains("SANITIZE_SET"));
        assert!(xfcc("By=spiffe://fake.example/roll;Hash=00ff").unwrap().is_none(), "no Cert: no certificate");
        // A quoted subject may hold an escaped quote (and the separators inside it), and a key
        // named twice is refused, never one of them picked.
        let escaped = format!("Subject=\"CN=fake \\\"a,b;c\\\" O=x\";Cert=\"{}\"", enc(&leaf.pem()));
        assert_eq!(xfcc(&escaped).unwrap().unwrap().leaf.as_slice(), leaf.der().as_ref());
        let twice = format!("Cert=\"{}\";Cert=\"{}\"", enc(&leaf.pem()), enc(&ca_cert.pem()));
        assert!(xfcc(&twice).err().unwrap().contains("twice"));
    }
}
