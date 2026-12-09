//! SSH certificates from a project's own SSH CA (docs/secrets.md, "SSH certificates"), as Vault's
//! SSH engine signs them: a short-lived user certificate per lease for the principals the CA allows,
//! so servers trust one CA key (`TrustedUserCAKeys`) instead of everyone's public keys.
//!
//! - A CA is an Ed25519 key, sealed with the project's data key and bound to the CA; its public key
//!   (`ssh-ed25519 …`) is what servers trust. Its policy lists the principals it signs for and the
//!   longest a certificate lives.
//! - A link to it names its principals (`options.principals`); its fields `certificate` (the
//!   `…-cert.pub` line) and `private_key` (an unencrypted OpenSSH key) are one credential. Each issue
//!   makes a new Ed25519 key and a user certificate for it, for the lease's TTL plus five minutes
//!   and at most the CA's `max_hours` (`dynamic` only: a certificate lives hours, and a managed
//!   rotation counts in days). Linking it asks what `…/sign-user` does, reveal and write on the
//!   whole project, unless the CA names the `environments` it links in (then that environment's);
//!   each issue asks it again of whoever wrote the link, as they are now.
//! - A key someone already has (in an agent, on a hardware token) gets a user certificate too
//!   (`…/sign-user`, `reveal`, as resolving a linked one is; audited): only its public key comes
//!   to roll.
//! - Host certificates too (`…/sign-host`, admin): a server's own public key (Ed25519, ECDSA or
//!   RSA) signed for host names under the CA's `host_domains`, so clients trust the CA
//!   (`@cert-authority` in `known_hosts`) instead of each host on first use. The key never leaves
//!   the server; the certificate lives up to `max_host_days`.
//! - A certificate can't be taken back (no revocation list kept), so lifetimes stay short.
//!
//! The formats are OpenSSH's `PROTOCOL.certkeys` and `PROTOCOL.key`, written here.

use crate::access::{Action, Caller, Scope};
use crate::crypto::Keyring;
use crate::links::{Field, Issued, Link, LinkProvider, Mode};
use crate::{Error, Result, Secrets, Value, audit, names};
use base64::Engine as _;
use code_sql::{Db, OptionalExtension, params};
use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ssh_cas (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    public_key TEXT NOT NULL,
    private_key BLOB NOT NULL,
    policy TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
";

pub(crate) const KIND: &str = "ssh";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SshPolicy {
    /// The principals (server login names) it signs for.
    pub principals: Vec<String>,
    /// The longest a certificate lives, in hours (one week at most).
    #[serde(default = "max_hours")]
    pub max_hours: u32,
    /// DNS domains whose hosts it signs host keys for (a domain and every name under it); none:
    /// it signs no hosts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_domains: Vec<String>,
    /// The longest a host certificate lives, in days (397 at most).
    #[serde(default = "max_host_days")]
    pub max_host_days: u32,
    /// The environments a link to it may be in, each linked by whoever may reveal and write that
    /// environment. None: any environment, linked by whoever may reveal and write the whole
    /// project, as `…/sign-user` asks (its logins are every environment's servers').
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<String>,
    /// The addresses every user certificate it signs logs in from (CIDRs): a link or `sign-user`
    /// without its own gets these, and one of its own must lie within them. None: anywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_address: Vec<String>,
    /// The one command every user certificate it signs runs: a link or `sign-user` may only
    /// repeat it. None: whatever the login asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_command: Option<String>,
}

impl SshPolicy {
    /// What making an SSH CA checks of its policy (normalizing its domains); a restore asks it too.
    fn check(&mut self) -> Result<()> {
        for d in &mut self.host_domains {
            *d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        }
        if self.principals.len() > 64 || !self.principals.iter().all(|p| principal_ok(p)) {
            return Err(Error::BadRequest("principals are the server logins it signs for (letters, digits, . _ -), 64 at most".into()));
        }
        if self.host_domains.len() > 50 || !self.host_domains.iter().all(|d| !d.starts_with("*.") && host_ok(d, std::slice::from_ref(d))) {
            return Err(Error::BadRequest("host_domains are DNS domains whose hosts it signs (svc.internal takes db1.svc.internal), 50 at most".into()));
        }
        // A domain of the project's own, never a top-level or public one: a CA for `com` would
        // stand in for every .com host to whoever trusts it.
        if let Some(d) = self.host_domains.iter().find(|d| public_domain(d)) {
            return Err(Error::BadRequest(format!("{d} is a top-level or public domain: give a domain of your own (svc.example.com)")));
        }
        if self.principals.is_empty() && self.host_domains.is_empty() {
            return Err(Error::BadRequest("an SSH CA signs for users (principals), hosts (host_domains), or both".into()));
        }
        if !(1..=168).contains(&self.max_hours) {
            return Err(Error::BadRequest("max_hours is 1–168 (a week)".into()));
        }
        if !(1..=397).contains(&self.max_host_days) {
            return Err(Error::BadRequest("max_host_days is 1–397".into()));
        }
        Critical::read(self.source_address.clone(), self.force_command.clone())?;
        crate::links::check_environments(&self.environments)
    }
}

/// An SSH CA from a backup checked as making one is: its policy (`policy`, JSON), and its private
/// key (base64 of the Ed25519 seed, as roll seals it) the one its `public_key` names. Answers the
/// policy as checked.
pub(crate) fn admit_archived(public_key: &str, policy: &str, private_key: &str) -> Result<SshPolicy> {
    let bad = |why: &str| Error::BadRequest(why.to_string());
    let mut policy: SshPolicy = serde_json::from_str(policy).map_err(|_| bad("its policy isn't one roll reads"))?;
    policy.check()?;
    let seed = zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(private_key).map_err(|_| bad("its private key isn't one roll reads"))?);
    let seed = zeroize::Zeroizing::new(<[u8; 32]>::try_from(seed.as_slice()).map_err(|_| bad("its private key isn't one roll reads"))?);
    let key = SigningKey::from_bytes(&seed);
    let mut parts = public_key.split_whitespace();
    let named = (parts.next() == Some("ssh-ed25519")).then(|| parts.next()).flatten().and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
    if named.as_deref() != Some(ed25519_blob(&key.verifying_key().to_bytes()).as_slice()) {
        return Err(bad("its public key isn't its private key's"));
    }
    Ok(policy)
}

fn max_hours() -> u32 {
    24
}

fn max_host_days() -> u32 {
    90
}

#[derive(Debug, Serialize, PartialEq)]
pub struct SshCa {
    pub id: String,
    pub name: String,
    /// `ssh-ed25519 AAAA… roll-secrets:<name>`, for servers' `TrustedUserCAKeys`.
    pub public_key: String,
    #[serde(flatten)]
    pub policy: SshPolicy,
    /// The `known_hosts` line that trusts the hosts it signs, when it signs hosts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
    pub created_at: i64,
    pub created_by: String,
}

/// `@cert-authority *.d,d … <public key>`: clients trust this CA's host certificates for its domains.
fn known_hosts(public_key: &str, policy: &SshPolicy) -> Option<String> {
    (!policy.host_domains.is_empty()).then(|| format!("@cert-authority {} {public_key}", policy.host_domains.iter().flat_map(|d| [format!("*.{d}"), d.clone()]).collect::<Vec<_>>().join(",")))
}

#[derive(Debug, Deserialize)]
pub struct NewSshCa {
    pub name: String,
    #[serde(flatten)]
    pub policy: SshPolicy,
}

const FIELDS: &[Field] = &[
    // Dynamic only: a certificate lives hours, and a managed rotation counts in days.
    Field { field: "certificate", label: "Certificate", modes: &[Mode::Dynamic], secret: false, suggest: "SSH_CERT", credential: Some("login") },
    Field { field: "private_key", label: "Private key", modes: &[Mode::Dynamic], secret: true, suggest: "SSH_KEY", credential: Some("login") },
];

pub(crate) fn aad(project: &str, id: &str) -> String {
    format!("roll-secrets:ssh:{project}:{id}:key")
}

fn principal_ok(p: &str) -> bool {
    (1..=64).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !p.starts_with('-')
}

// ── OpenSSH's wire encoding ──

fn put_string(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

fn ed25519_blob(public: &[u8; 32]) -> Vec<u8> {
    let mut b = Vec::new();
    put_string(&mut b, b"ssh-ed25519");
    put_string(&mut b, public);
    b
}

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// A user certificate for `public`, signed by `ca` (PROTOCOL.certkeys).
fn certificate(ca: &SigningKey, public: &[u8; 32], key_id: &str, principals: &[String], critical: &Critical, valid_after: u64, valid_before: u64) -> String {
    let mut fields = Vec::new();
    put_string(&mut fields, public);
    let cert = Cert { key_type: "ssh-ed25519", key_fields: &fields, host: false, key_id, principals, critical, valid_after, valid_before };
    sign_cert(ca, &cert, &serial()).0
}

fn serial() -> [u8; 8] {
    let mut serial = [0u8; 8];
    getrandom::fill(&mut serial).expect("system randomness");
    serial
}

/// What a certificate certifies: a key (its type and the fields after the type in its public
/// blob, copied as they are), user or host, for whom and when.
struct Cert<'a> {
    key_type: &'a str,
    key_fields: &'a [u8],
    host: bool,
    key_id: &'a str,
    principals: &'a [String],
    critical: &'a Critical,
    valid_after: u64,
    valid_before: u64,
}

/// A user certificate's critical options (PROTOCOL.certkeys), as Vault's SSH roles take them:
/// `source-address` (the addresses it logs in from, CIDRs) and `force-command` (the one command it
/// runs). sshd refuses a certificate whose options it can't honour, so they only ever narrow it.
#[derive(Debug, Default, Clone, PartialEq)]
struct Critical {
    source_address: Vec<String>,
    force_command: Option<String>,
}

impl Critical {
    /// From a link's options or a `sign-user` request, checked: 1–32 addresses (an IP or
    /// IP/prefix each) and a command of printable text (1,024 characters at most).
    fn read(source_address: Vec<String>, force_command: Option<String>) -> Result<Critical> {
        let cidr = |c: &str| {
            let (ip, prefix) = c.split_once('/').unwrap_or((c, ""));
            match ip.parse::<std::net::IpAddr>() {
                Ok(ip) => prefix.is_empty() || prefix.parse::<u8>().is_ok_and(|p| p <= if ip.is_ipv4() { 32 } else { 128 }),
                Err(_) => false,
            }
        };
        if source_address.len() > 32 || !source_address.iter().all(|c| cidr(c)) {
            return Err(Error::BadRequest("source_address is the addresses a certificate logs in from (10.0.0.0/8, 203.0.113.7), 32 at most".into()));
        }
        if force_command.as_ref().is_some_and(|c| c.trim().is_empty() || c.chars().count() > 1024 || c.chars().any(char::is_control)) {
            return Err(Error::BadRequest("force_command is the one command a certificate runs: one line of text, 1,024 characters at most".into()));
        }
        Ok(Critical { source_address, force_command })
    }

    /// A link's: `options.source_address` (a list, or comma-separated) and `options.force_command`.
    fn of(link: &Link) -> Result<Critical> {
        let addresses = match link.options.get("source_address") {
            Some(Json::Array(a)) => a.iter().filter_map(Json::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            Some(Json::String(s)) => s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
            _ => vec![],
        };
        Critical::read(addresses, link.options.get("force_command").and_then(Json::as_str).map(String::from))
    }

    /// What a certificate from the CA `name` carries: these within its policy's. The CA's own fill
    /// in what isn't asked; an address outside them, or another command, is refused (400).
    fn within(self, name: &str, policy: &SshPolicy) -> Result<Critical> {
        let source_address = match (policy.source_address.is_empty(), self.source_address.is_empty()) {
            (true, _) => self.source_address,
            (false, true) => policy.source_address.clone(),
            (false, false) => match self.source_address.iter().find(|a| !policy.source_address.iter().any(|o| cidr_within(a, o))) {
                Some(a) => return Err(Error::BadRequest(format!("{name} signs only for logins from {}: {a} isn't within them", policy.source_address.join(", ")))),
                None => self.source_address,
            },
        };
        let force_command = match (&policy.force_command, self.force_command) {
            (None, asked) => asked,
            (Some(c), None) => Some(c.clone()),
            (Some(c), Some(asked)) if asked == *c => Some(asked),
            (Some(c), Some(_)) => return Err(Error::BadRequest(format!("{name}'s certificates run only {c}: leave force_command out, or give that one"))),
        };
        Ok(Critical { source_address, force_command })
    }

    /// Encoded as the certificate carries them: sorted by name, each value a string inside a string.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let options = [("force-command", self.force_command.clone()), ("source-address", (!self.source_address.is_empty()).then(|| self.source_address.join(",")))];
        for (name, value) in options {
            if let Some(v) = value {
                let mut data = Vec::new();
                put_string(&mut data, v.as_bytes());
                put_string(&mut out, name.as_bytes());
                put_string(&mut out, &data);
            }
        }
        out
    }
}

/// Whether the address or network `inner` (`10.1.0.0/16`, `203.0.113.7`) lies within `outer`:
/// the same family, a prefix at least as long, and the same bits up to `outer`'s. Both checked
/// already ([`Critical::read`]).
fn cidr_within(inner: &str, outer: &str) -> bool {
    // Each as (IPv4?, its address in the top bits of 128, its prefix length): an IPv4 address sits
    // in the top 32 bits, so a mask of its prefix's length is its network.
    let net = |c: &str| -> Option<(bool, u128, u32)> {
        let (ip, prefix) = c.split_once('/').unwrap_or((c, ""));
        let (v4, bits, max) = match ip.parse::<std::net::IpAddr>().ok()? {
            std::net::IpAddr::V4(a) => (true, u128::from(u32::from(a)) << 96, 32),
            std::net::IpAddr::V6(a) => (false, u128::from(a), 128),
        };
        let len = if prefix.is_empty() { max } else { prefix.parse().ok().filter(|p| *p <= max)? };
        Some((v4, bits, len))
    };
    let (Some((v4_in, bits_in, len_in)), Some((v4_out, bits_out, len_out))) = (net(inner), net(outer)) else { return false };
    let mask = if len_out == 0 { 0 } else { u128::MAX << (128 - len_out) };
    v4_in == v4_out && len_in >= len_out && bits_in & mask == bits_out & mask
}

/// The `<type>-cert-v01@openssh.com …` line, and its serial (hex).
fn sign_cert(ca: &SigningKey, c: &Cert<'_>, serial: &[u8; 8]) -> (String, String) {
    let mut nonce = [0u8; 32];
    getrandom::fill(&mut nonce).expect("system randomness");
    let cert_type = format!("{}-cert-v01@openssh.com", c.key_type);
    let (key_id, principals, valid_after, valid_before) = (c.key_id, c.principals, c.valid_after, c.valid_before);
    let mut body = Vec::new();
    put_string(&mut body, cert_type.as_bytes());
    put_string(&mut body, &nonce);
    body.extend_from_slice(c.key_fields);
    body.extend_from_slice(serial);
    body.extend_from_slice(&(if c.host { 2u32 } else { 1u32 }).to_be_bytes());
    put_string(&mut body, key_id.as_bytes());
    let mut packed = Vec::new();
    for p in principals {
        put_string(&mut packed, p.as_bytes());
    }
    put_string(&mut body, &packed);
    body.extend_from_slice(&valid_after.to_be_bytes());
    body.extend_from_slice(&valid_before.to_be_bytes());
    put_string(&mut body, &c.critical.encode()); // a host certificate's are empty
    // A user's extensions, sorted by name: an interactive session and port forwarding. A host
    // certificate has none.
    let mut ext = Vec::new();
    if !c.host {
        for name in ["permit-port-forwarding", "permit-pty"] {
            put_string(&mut ext, name.as_bytes());
            put_string(&mut ext, b"");
        }
    }
    put_string(&mut body, &ext);
    put_string(&mut body, b""); // reserved
    put_string(&mut body, &ed25519_blob(&ca.verifying_key().to_bytes()));
    let sig = ca.sign(&body);
    let mut sig_blob = Vec::new();
    put_string(&mut sig_blob, b"ssh-ed25519");
    put_string(&mut sig_blob, &sig.to_bytes());
    put_string(&mut body, &sig_blob);
    (format!("{cert_type} {} {key_id}", b64(&body)), serial.iter().map(|b| format!("{b:02x}")).collect())
}

/// A server's public key line (`ssh-ed25519 AAAA… comment`): its type and the fields after the
/// type, checked to be exactly one Ed25519, ECDSA (P-256/384/521) or RSA (2048–16384 bits) key.
fn parse_public_key(line: &str) -> Result<(String, Vec<u8>)> {
    let bad = |why: &str| Error::BadRequest(format!("public_key is a server's key line, such as /etc/ssh/ssh_host_ed25519_key.pub: {why}"));
    let mut parts = line.split_whitespace();
    let (Some(kind), Some(data)) = (parts.next(), parts.next()) else { return Err(bad("type and base64")) };
    if data.len() > 4096 {
        return Err(bad("too long"));
    }
    let blob = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| bad("not base64"))?;
    let mut r = Reader(&blob);
    if r.string()? != kind.as_bytes() {
        return Err(bad("its type doesn't match its key"));
    }
    let fields_at = blob.len() - r.0.len();
    match kind {
        "ssh-ed25519" => {
            if r.string()?.len() != 32 {
                return Err(bad("an Ed25519 key is 32 bytes"));
            }
        }
        "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => {
            let (curve, len) = match kind {
                "ecdsa-sha2-nistp256" => ("nistp256", 65),
                "ecdsa-sha2-nistp384" => ("nistp384", 97),
                _ => ("nistp521", 133),
            };
            if r.string()? != curve.as_bytes() || r.string()?.len() != len {
                return Err(bad("not a valid ECDSA key"));
            }
        }
        "ssh-rsa" => {
            let (e, n) = (r.string()?, r.string()?);
            let bits = n.iter().skip_while(|b| **b == 0).count() * 8;
            if e.is_empty() || !(2048..=16384).contains(&bits) {
                return Err(bad("an RSA key is 2048–16384 bits"));
            }
        }
        _ => return Err(bad("Ed25519, ECDSA or RSA")),
    }
    if !r.0.is_empty() {
        return Err(bad("trailing bytes"));
    }
    Ok((kind.to_string(), blob[fields_at..].to_vec()))
}

/// OpenSSH's length-prefixed strings, read from bytes that are there.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn string(&mut self) -> Result<&'a [u8]> {
        let bad = || Error::BadRequest("public_key's blob is cut short".into());
        let len = u32::from_be_bytes(self.0.get(..4).ok_or_else(bad)?.try_into().expect("4 bytes")) as usize;
        let s = self.0.get(4..4usize.checked_add(len).ok_or_else(bad)?).ok_or_else(bad)?;
        self.0 = &self.0[4 + len..];
        Ok(s)
    }
}

/// Public suffixes under which anyone can register a name (the common ones): no CA claims them.
/// Whether `d` is a top-level domain or a public suffix (`com`, `co.uk`): never a CA's to sign
/// under, since it would stand in for every name below it to whoever trusts the CA.
pub(crate) fn public_domain(d: &str) -> bool {
    !d.contains('.') || PUBLIC_SUFFIXES.contains(&d)
}

pub(crate) const PUBLIC_SUFFIXES: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "gov.uk", "com.au", "net.au", "org.au", "co.nz", "co.jp", "ne.jp", "or.jp", "co.kr", "com.br", "com.cn", "com.mx", "co.in", "co.za", "com.tr",
    "com.sg", "com.hk", "com.tw", "github.io", "gitlab.io", "pages.dev", "workers.dev", "vercel.app", "netlify.app", "herokuapp.com", "fly.dev", "onrender.com", "web.app",
    "firebaseapp.com", "azurewebsites.net", "cloudfront.net", "amazonaws.com", "appspot.com", "blogspot.com",
    "com.ar", "com.co", "com.pl", "co.il", "com.vn", "com.ph", "com.my", "co.th", "co.id", "com.ua", "com.eg", "com.pk", "com.ng", "s3.amazonaws.com",
    "elasticbeanstalk.com", "cloudapp.net", "cloudapp.azure.com", "trycloudflare.com", "ngrok.io", "ngrok-free.app", "railway.app", "up.railway.app",
];

/// Whether a host name is one the CA signs (a domain, a name under it, or `*.` one under it).
fn host_ok(name: &str, domains: &[String]) -> bool {
    let bare = name.strip_prefix("*.").unwrap_or(name);
    let label = |l: &str| (1..=63).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !l.starts_with('-') && !l.ends_with('-');
    (1..=253).contains(&bare.len()) && bare.split('.').all(label) && domains.iter().any(|d| bare == d || bare.ends_with(&format!(".{d}")))
}

/// A host key to sign: the server's public key line, its names, and how long (90 days, or the
/// CA's `max_host_days` if shorter, by default).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostKey {
    pub public_key: String,
    pub hosts: Vec<String>,
    #[serde(default)]
    pub days: Option<u32>,
}

/// A user's own key to certify: its public key line, the logins, and for how long (60 minutes by
/// default, the CA's `max_hours` at most).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserKey {
    pub public_key: String,
    pub principals: Vec<String>,
    #[serde(default)]
    pub ttl_minutes: Option<u64>,
    /// The addresses it logs in from (CIDRs); none: anywhere.
    #[serde(default)]
    pub source_address: Vec<String>,
    /// The one command it runs; none: whatever the login asks.
    #[serde(default)]
    pub force_command: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UserCert {
    /// `…-cert-v01@openssh.com …`: next to the key as `<key>-cert.pub`, or `ssh -o CertificateFile=`.
    pub certificate: String,
    pub serial: String,
    pub principals: Vec<String>,
    pub valid_before: i64,
}

#[derive(Debug, Serialize)]
pub struct HostCert {
    /// `…-cert-v01@openssh.com …`: the server's `HostCertificate`.
    pub certificate: String,
    /// What clients put in `known_hosts`.
    pub known_hosts: String,
    pub serial: String,
    pub hosts: Vec<String>,
    pub valid_before: i64,
}

/// An unencrypted OpenSSH private key (PROTOCOL.key) for `key`.
fn private_key(key: &SigningKey, comment: &str) -> zeroize::Zeroizing<String> {
    let public = key.verifying_key().to_bytes();
    let mut check = [0u8; 4];
    getrandom::fill(&mut check).expect("system randomness");
    let mut private = zeroize::Zeroizing::new(Vec::new());
    private.extend_from_slice(&check);
    private.extend_from_slice(&check);
    put_string(&mut private, b"ssh-ed25519");
    put_string(&mut private, &public);
    let mut pair = zeroize::Zeroizing::new(key.to_bytes().to_vec());
    pair.extend_from_slice(&public);
    put_string(&mut private, &pair);
    put_string(&mut private, comment.as_bytes());
    let mut pad = 1u8;
    while private.len() % 8 != 0 {
        private.push(pad);
        pad += 1;
    }
    let mut out = zeroize::Zeroizing::new(Vec::new());
    out.extend_from_slice(b"openssh-key-v1\0");
    put_string(&mut out, b"none");
    put_string(&mut out, b"none");
    put_string(&mut out, b"");
    out.extend_from_slice(&1u32.to_be_bytes());
    put_string(&mut out, &ed25519_blob(&public));
    put_string(&mut out, &private);
    let body = zeroize::Zeroizing::new(b64(&out));
    let mut pem = zeroize::Zeroizing::new(String::from("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
    for line in body.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(line).expect("base64"));
        pem.push('\n');
    }
    pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    pem
}

fn new_key() -> SigningKey {
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::fill(seed.as_mut()).expect("system randomness");
    SigningKey::from_bytes(&seed)
}

pub(crate) struct Provider {
    pub db: Db,
    pub keys: Keyring,
    pub unwrap: crate::kms::Unwrapper,
}

impl Provider {
    fn open(&self, id: &str) -> Result<(String, SigningKey, SshPolicy)> {
        type Row = (String, String, Vec<u8>, String, String);
        let row: Option<Row> = self.db.read(|c| {
            Ok::<_, Error>(
                c.query_row("SELECT a.project_id, a.name, a.private_key, a.policy, p.dek FROM ssh_cas a JOIN projects p ON p.project_id = a.project_id WHERE a.id = ?", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
                .optional()?,
            )
        })?;
        let (project, name, key, policy, dek) = row.ok_or_else(|| Error::Link(format!("SSH CA {id} doesn't exist any more")))?;
        let inner = self.unwrap.inner(&project, &dek)?;
        let (dek, _) = self.keys.open_dek(&project, &inner)?;
        let seed = zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(dek.open(&aad(&project, id), &key)?.expose()).map_err(|_| Error::Internal("an SSH CA's key is damaged".into()))?);
        let seed = zeroize::Zeroizing::new(<[u8; 32]>::try_from(seed.as_slice()).map_err(|_| Error::Internal("an SSH CA's key is damaged".into()))?);
        Ok((name, SigningKey::from_bytes(&seed), serde_json::from_str(&policy).map_err(|_| Error::Internal("an SSH CA's policy isn't JSON".into()))?))
    }
}

/// Principals a link asks for, all of which the CA signs for.
fn allowed(name: &str, principals: &[String], policy: &SshPolicy) -> Result<()> {
    if principals.is_empty() || principals.len() > 32 {
        return Err(Error::BadRequest("an SSH certificate link names its principals (the server logins it's for): options.principals, 1–32 of them".into()));
    }
    match principals.iter().find(|p| !policy.principals.contains(p)) {
        Some(p) => Err(Error::BadRequest(format!("{name} doesn't sign for {p}: it takes {}", policy.principals.join(", ")))),
        None => Ok(()),
    }
}

/// The principals a link asks for: `options.principals`, a list or a comma-separated string.
fn principals_of(link: &Link) -> Vec<String> {
    match link.options.get("principals") {
        Some(Json::Array(a)) => a.iter().filter_map(Json::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        Some(Json::String(s)) => s.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        _ => vec![],
    }
}

impl LinkProvider for Provider {
    fn kind(&self) -> &str {
        KIND
    }

    fn fields(&self) -> &[Field] {
        FIELDS
    }

    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("certificate", Mode::Dynamic), ("private_key", Mode::Dynamic)]
    }

    fn maker(&self, r#ref: &str) -> Option<(String, String)> {
        self.db.read(|c| c.query_row("SELECT project_id, created_by FROM ssh_cas WHERE id = ?", [r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional()).ok().flatten()
    }

    fn name(&self, r#ref: &str) -> Option<String> {
        self.db.read(|c| c.query_row("SELECT name FROM ssh_cas WHERE id = ?", [r#ref], |r| r.get::<_, String>(0)).optional()).ok().flatten()
    }

    fn read(&self, _: &str, _: &str, _: &Link) -> Result<Value> {
        Err(Error::BadRequest("an SSH certificate is issued per lease: link it dynamic".into()))
    }

    /// The logins the CA signs for: refused when the link is written.
    fn check(&self, link: &Link) -> Result<()> {
        let (name, _, policy) = self.open(&link.r#ref)?;
        allowed(&name, &principals_of(link), &policy)?;
        Critical::of(link)?.within(&name, &policy).map(|_| ())
    }

    /// What `…/sign-user` asks (reveal and write), on the whole project unless the CA names the
    /// environments it links in: a link's certificates are logins on every server that trusts it.
    fn link_needs(&self, link: &Link, env: &str) -> Result<Option<crate::links::LinkNeeds>> {
        let row: Option<(String, String)> = self.db.read(|c| c.query_row("SELECT name, policy FROM ssh_cas WHERE id = ?", [&link.r#ref], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        let (name, policy) = row.ok_or_else(|| Error::Link(format!("SSH CA {} doesn't exist any more", link.r#ref)))?;
        let policy: SshPolicy = serde_json::from_str(&policy).map_err(|_| Error::Internal("an SSH CA's policy isn't JSON".into()))?;
        crate::links::needs_in(&policy.environments, env, &[Action::Reveal, Action::Write], &format!("SSH CA {name}"))
    }

    fn issue(&self, r#ref: &str, _credential: &str, link: &Link, label: &str, ttl_minutes: Option<u64>) -> Result<Issued> {
        let (name, ca, policy) = self.open(r#ref)?;
        let principals = principals_of(link);
        allowed(&name, &principals, &policy)?;
        let minutes = (ttl_minutes.unwrap_or(60) + 5).min(u64::from(policy.max_hours) * 60);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
        let (after, before) = (now.saturating_sub(60), now + minutes * 60);
        let user = new_key();
        // The key id names the lease's label (what it's for), as sshd logs it.
        let key_id: String = label.chars().map(|c| if c.is_ascii_graphic() { c } else { '-' }).take(128).collect();
        let cert = certificate(&ca, &user.verifying_key().to_bytes(), &key_id, &principals, &Critical::of(link)?.within(&name, &policy)?, after, before);
        let key = private_key(&user, &key_id);
        let parts = BTreeMap::from([("certificate".to_string(), Value::new(cert)), ("private_key".to_string(), Value::new(key.to_string()))]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "principals": principals, "valid_before": before }) })
    }

    /// A certificate can't be taken back: it ends at its own expiry.
    fn revoke(&self, _: &str, _: &Json) -> Result<()> {
        Ok(())
    }

    fn renew(&self, _: &str, _: &Json, _: i64) -> Result<()> {
        Err(Error::BadRequest("an SSH certificate can't be extended: resolve again for a new one".into()))
    }
}

impl Secrets {
    pub fn ssh_cas(&self, project: &str, caller: &Caller) -> Result<Vec<SshCa>> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        self.db.read(|c| {
            Ok(c.query("SELECT id, name, public_key, policy, created_at, created_by FROM ssh_cas WHERE project_id = ? ORDER BY name", [project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get(4)?, r.get(5)?))
            })?
            .into_iter()
            .filter_map(|(id, name, public_key, policy, created_at, created_by)| {
                let policy: SshPolicy = serde_json::from_str(&policy).ok()?;
                Some(SshCa { id, name, known_hosts: known_hosts(&public_key, &policy), public_key, policy, created_at, created_by })
            })
            .collect())
        })
    }

    pub fn add_ssh_ca(&self, project: &str, n: NewSshCa, caller: &Caller) -> Result<SshCa> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if n.name.is_empty() || n.name.len() > 64 || !n.name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) {
            return Err(Error::BadRequest("an SSH CA's name is letters, digits, - and _ (64 at most)".into()));
        }
        let mut policy = n.policy;
        policy.check()?;
        let dek = self.project(project)?;
        let key = new_key();
        let id = names::new_id("sca", 16);
        let public_key = format!("ssh-ed25519 {} roll-secrets:{}", b64(&ed25519_blob(&key.verifying_key().to_bytes())), n.name);
        let sealed = dek.seal(&aad(project, &id), &Value::new(b64(&key.to_bytes())));
        let now = self.db.now_ms()?;
        let ca = SshCa { id: id.clone(), name: n.name, known_hosts: known_hosts(&public_key, &policy), public_key, policy, created_at: now, created_by: caller.made_by().to_string() };
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM ssh_cas WHERE project_id = ? AND name = ?", [project, &ca.name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("an SSH CA named {} exists", ca.name)));
            }
            c.execute(
                "INSERT INTO ssh_cas (id, project_id, name, public_key, private_key, policy, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                params![id, project, ca.name, ca.public_key, sealed, serde_json::to_string(&ca.policy).expect("JSON"), now, ca.created_by],
            )?;
            let what: Vec<String> = ca.policy.principals.iter().cloned().chain(ca.policy.host_domains.iter().map(|d| format!("hosts under {d}"))).collect();
            audit::record(c, self.keys()?, project, caller, "ssh_ca.add", None, None, &[], &format!("made SSH CA {} for {}", ca.name, what.join(", ")), now)
        })?;
        Ok(ca)
    }

    pub fn delete_ssh_ca(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let name: String = c.query_row("SELECT name FROM ssh_cas WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?.ok_or_else(|| Error::NotFound(format!("no SSH CA {id}")))?;
            let linked: Vec<String> =
                c.query("SELECT key FROM secrets WHERE project_id = ? AND link LIKE ? AND link LIKE ? ORDER BY key LIMIT 5", params![project, format!("%\"kind\":\"{KIND}\"%"), format!("%\"ref\":\"{id}\"%")], |r| r.get(0))?;
            if !linked.is_empty() {
                return Err(Error::Conflict("in_use", format!("{name} still issues {}: unlink them first", linked.join(", "))));
            }
            c.execute("DELETE FROM ssh_cas WHERE id = ?", [id])?;
            audit::record(c, self.keys()?, project, caller, "ssh_ca.delete", None, None, &[], &format!("deleted SSH CA {name}"), now)
        })
    }

    /// Certify a user's own key for logins the CA allows: `reveal`, as resolving an SSH link is
    /// (a certificate is a login), and audited.
    pub fn sign_user_key(&self, project: &str, id: &str, req: UserKey, caller: &Caller) -> Result<UserCert> {
        // Reveal (a certificate is a login) and write, on the whole project: what linking the CA
        // asks too (`link_needs`), since a link's resolves get the same logins.
        caller.need(Action::Reveal, &Scope::project(project))?;
        caller.need(Action::Write, &Scope::project(project))?;
        self.project(project)?;
        let mine: Option<String> = self.db.read(|c| c.query_row("SELECT name FROM ssh_cas WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional())?;
        mine.ok_or_else(|| Error::NotFound(format!("no SSH CA {id}")))?;
        let (name, ca, policy) = Provider { db: self.db.clone(), keys: self.keys()?.clone(), unwrap: self.unwrap.clone() }.open(id)?;
        let principals: Vec<String> = req.principals.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
        allowed(&name, &principals, &policy)?;
        let minutes = req.ttl_minutes.unwrap_or(60);
        if !(5..=u64::from(policy.max_hours) * 60).contains(&minutes) {
            return Err(Error::BadRequest(format!("a certificate from {name} lives 5 minutes to {} hours", policy.max_hours)));
        }
        let critical = Critical::read(req.source_address.clone(), req.force_command.clone())?.within(&name, &policy)?;
        let (key_type, key_fields) = parse_public_key(&req.public_key)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
        let (after, before) = (now.saturating_sub(60), now + minutes * 60);
        // The key id names who asked, as sshd logs it: an admin account's session as its person.
        let key_id: String = format!("roll-secrets:{name}:{}", caller.did()).chars().map(|c| if c.is_ascii_graphic() { c } else { '-' }).take(128).collect();
        let (certificate, serial) = sign_cert(&ca, &Cert { key_type: &key_type, key_fields: &key_fields, host: false, key_id: &key_id, principals: &principals, critical: &critical, valid_after: after, valid_before: before }, &serial());
        self.audit_or_fail(project, caller, "ssh_ca.sign_user", &format!("{name} signed a {key_type} key for {} (serial {serial}, {minutes} min)", principals.join(", ")))?;
        Ok(UserCert { certificate, serial, principals, valid_before: before as i64 * 1000 })
    }

    /// Sign a server's host key for names under the CA's `host_domains`. Admin: a host
    /// certificate is what lets a server stand in for those names. Audited.
    pub fn sign_host_key(&self, project: &str, id: &str, req: HostKey, caller: &Caller) -> Result<HostCert> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let mine: Option<String> = self.db.read(|c| c.query_row("SELECT public_key FROM ssh_cas WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional())?;
        let ca_public = mine.ok_or_else(|| Error::NotFound(format!("no SSH CA {id}")))?;
        let (name, ca, policy) = Provider { db: self.db.clone(), keys: self.keys()?.clone(), unwrap: self.unwrap.clone() }.open(id)?;
        if policy.host_domains.is_empty() {
            return Err(Error::BadRequest(format!("{name} signs no hosts: give it host_domains")));
        }
        let hosts: Vec<String> = req.hosts.iter().map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase()).filter(|h| !h.is_empty()).collect();
        if hosts.is_empty() || hosts.len() > 32 {
            return Err(Error::BadRequest("hosts are the names clients reach the server by, 1–32 of them".into()));
        }
        if let Some(h) = hosts.iter().find(|h| !host_ok(h, &policy.host_domains)) {
            return Err(Error::BadRequest(format!("{name} doesn't sign for {h}: it takes hosts under {}", policy.host_domains.join(", "))));
        }
        let days = req.days.unwrap_or(90.min(policy.max_host_days));
        if !(1..=policy.max_host_days).contains(&days) {
            return Err(Error::BadRequest(format!("a host certificate from {name} lives 1–{} days", policy.max_host_days)));
        }
        let (key_type, key_fields) = parse_public_key(&req.public_key)?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
        let (after, before) = (now.saturating_sub(300), now + u64::from(days) * 86_400);
        let key_id = format!("roll-secrets:{name}:{}", hosts[0]);
        let (certificate, serial) = sign_cert(&ca, &Cert { key_type: &key_type, key_fields: &key_fields, host: true, key_id: &key_id, principals: &hosts, critical: &Critical::default(), valid_after: after, valid_before: before }, &serial());
        self.audit_or_fail(project, caller, "ssh_ca.sign_host", &format!("{name} signed a {key_type} host key for {} (serial {serial})", hosts.join(", ")))?;
        Ok(HostCert { certificate, known_hosts: known_hosts(&ca_public, &policy).expect("host domains"), serial, hosts, valid_before: before as i64 * 1000 })
    }

    /// An audit row that must be written: signing hands out nothing it couldn't record.
    fn audit_or_fail(&self, project: &str, caller: &Caller, action: &str, summary: &str) -> Result<()> {
        let now = self.db.now_ms()?;
        self.db.write(|c| audit::record(c, self.keys()?, project, caller, action, None, None, &[], summary, now))
    }

    pub(crate) fn ssh_ca_refs(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.db.read(|c| Ok(c.query("SELECT id, name FROM ssh_cas WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?)))?))
    }
}
