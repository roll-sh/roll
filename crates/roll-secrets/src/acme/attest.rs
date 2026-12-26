//! `device-attest-01` (draft-ietf-acme-device-attest-10): a device proves its permanent identifier
//! (a serial number, a UDID, an IMEI) with a hardware attestation of the key its CSR will carry.
//!
//! - `apple`: Managed Device Attestation (an MDM's ACME payload with `HardwareBound` and
//!   `Attest`). `attStmt` is `{x5c}`. Apple's servers certify the Secure Enclave's key before the
//!   account's key is known, so the draft's "token alone" construction applies: the nonce extension
//!   (1.2.840.113635.100.8.11.1) holds SHA-256 of the challenge's token. The serial number
//!   (…100.8.9.1) or the UDID (…100.8.9.2) is the device's identifier.
//! - `android-key`: Android Key Attestation. `attStmt` is `{alg, sig, x5c}`. The device certifies
//!   its own key, so the key authorization construction applies: the key description's
//!   `attestationChallenge` is SHA-256 of the key authorization, and `sig` is the attested key's
//!   signature over the key authorization. The key is generated in a TEE or StrongBox (the CA's
//!   choice), never imported, on a locked bootloader with verified boot. A hardware-enforced
//!   attestation ID is the identifier: the serial (713), an IMEI (714, 723) or the MEID (715).
//!
//! Chains end at the vendors' roots pinned in `roots/` (never fetched); Google's revocation list
//! is the caller's, read through rolld's guarded client. CBOR and DER are read here by hand,
//! bounded by the bytes present: nothing is sized from a length or count a client sent. Errors say
//! why an attestation is refused and never hold it.

use roll_crypto::sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use x509_parser::certificate::X509Certificate;
use x509_parser::time::ASN1Time;

pub(crate) const PERMANENT_IDENTIFIER: &str = "permanent-identifier";
pub(crate) const CHALLENGE: &str = "device-attest-01";
/// The longest device identifier roll takes.
pub(crate) const IDENTIFIER_MAX: usize = 64;
/// The largest attestation object (the whole request is 64 KiB at most anyway).
pub(crate) const ATT_OBJ_MAX: usize = 64 * 1024;
/// The most certificates an attestation's `x5c` holds.
const CHAIN_MAX: usize = 6;
/// The most entries a CBOR array or map holds, how deep they nest, and how many items in all.
const CBOR_ENTRIES_MAX: u64 = 64;
const CBOR_DEPTH_MAX: usize = 6;
const CBOR_ITEMS_MAX: usize = 1024;

/// Which device attestations a CA's ACME server takes (`PATCH …/cas/{id}/acme {device_attest}`):
/// none by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceAttest {
    /// Apple's Managed Device Attestation.
    #[serde(default)]
    pub apple: bool,
    /// Android's Key Attestation, from a TEE or StrongBox.
    #[serde(default)]
    pub android: bool,
    /// Android keys in StrongBox only (a TEE's are refused).
    #[serde(default)]
    pub require_strongbox: bool,
    /// Accounts without an External Account Binding (Apple's MDM ACME payload sends none), which
    /// order only devices on the CA's inventory: only with `apple` or `android`.
    #[serde(default)]
    pub no_binding: bool,
    /// Android keys of these apps only (the key description's `attestationApplicationId`): one of
    /// its package names is among these. Absent: any app's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_packages: Option<Vec<String>>,
    /// Android keys of apps signed by these only: SHA-256 of one of the app's signing
    /// certificates, hex. Absent: any signer's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_signers: Option<Vec<String>>,
}

/// The most package names or signers an Android allowlist names, and the longest package name.
pub(crate) const ANDROID_APPS_MAX: usize = 50;
const PACKAGE_MAX: usize = 255;

impl DeviceAttest {
    pub(crate) fn on(&self) -> bool {
        self.apple || self.android
    }

    /// Accounts without a binding are taken (for the inventory's devices).
    pub(crate) fn without_binding(&self) -> bool {
        self.no_binding && self.on()
    }

    /// Whether it takes a device or an account that `was` refuses, for what a session proves who it
    /// is to allow (docs/secrets.md, "Step-up").
    pub(crate) fn lets_more_in(&self, was: &DeviceAttest) -> bool {
        // An allowlist: none is any app's.
        let wider = |now: &Option<Vec<String>>, was: &Option<Vec<String>>| was.as_ref().is_some_and(|was| now.as_ref().is_none_or(|now| now.iter().any(|x| !was.contains(x))));
        let android = self.android && (!was.android || (was.require_strongbox && !self.require_strongbox) || wider(&self.android_packages, &was.android_packages) || wider(&self.android_signers, &was.android_signers));
        android || (self.apple && !was.apple) || (self.without_binding() && !was.without_binding())
    }

    pub(crate) fn takes(&self, format: &str) -> bool {
        match format {
            "apple" => self.apple,
            "android-key" => self.android,
            _ => false,
        }
    }

    /// Its Android allowlists checked, as stored: package names as Android writes them, signers as
    /// lowercase hex, each once.
    pub(crate) fn checked(mut self) -> Result<DeviceAttest, String> {
        if (self.android_packages.is_some() || self.android_signers.is_some()) && !self.android {
            return Err("android_packages and android_signers are Android's: turn android on with them".into());
        }
        if let Some(list) = &mut self.android_packages {
            if list.is_empty() || list.len() > ANDROID_APPS_MAX {
                return Err(format!("android_packages names 1–{ANDROID_APPS_MAX} packages (leave it out for any app)"));
            }
            for p in list.iter_mut() {
                *p = p.trim().to_string();
                let ok = !p.is_empty() && p.len() <= PACKAGE_MAX && p.split('.').all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
                if !ok {
                    return Err(format!("{p} isn't an Android package name (com.example.app)"));
                }
            }
            list.sort();
            list.dedup();
        }
        if let Some(list) = &mut self.android_signers {
            if list.is_empty() || list.len() > ANDROID_APPS_MAX {
                return Err(format!("android_signers names 1–{ANDROID_APPS_MAX} certificate digests (leave it out for any signer)"));
            }
            for d in list.iter_mut() {
                *d = d.trim().replace(':', "").to_ascii_lowercase();
                if d.len() != 64 || !d.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("android_signers are SHA-256 digests of signing certificates, in hex".into());
                }
            }
            list.sort();
            list.dedup();
        }
        Ok(self)
    }

    /// The column as stored (none: off).
    pub(crate) fn stored(column: Option<&str>) -> DeviceAttest {
        column.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default()
    }

    pub(crate) fn describe(&self) -> String {
        let mut on = vec![];
        if self.apple {
            on.push("Apple");
        }
        if self.android {
            on.push(if self.require_strongbox { "Android (StrongBox)" } else { "Android (TEE or StrongBox)" });
        }
        if on.is_empty() {
            return "off".into();
        }
        let binding = if self.no_binding { "; accounts without a binding for devices on the inventory" } else { "" };
        let packages = self.android_packages.as_ref().map_or_else(String::new, |p| format!("; Android apps {}", p.join(", ")));
        let signers = self.android_signers.as_ref().map_or_else(String::new, |s| format!("; Android apps signed by {}", s.iter().map(|d| &d[..12]).collect::<Vec<_>>().join(", ")));
        format!("{}{binding}{packages}{signers}", on.join(", "))
    }
}

/// The vendors' roots roll pins: the format, the PEM, its SHA-256 fingerprint, and where it's
/// published. Never fetched: a new root is a change here.
pub(crate) const VENDOR_ROOTS: &[(&str, &str, &str, &str)] = &[
    (
        "apple",
        include_str!("roots/apple-enterprise-attestation-root-ca.pem"),
        "ccf59ef8fcb3017d97f8b5fa6fa90e7a3f9283f76b55ac6cf6eda8b8b949f05b",
        "https://www.apple.com/certificateauthority/Apple_Enterprise_Attestation_Root_CA.pem",
    ),
    (
        "android-key",
        include_str!("roots/google-hardware-attestation-root-rsa.pem"),
        "cedb1cb6dc896ae5ec797348bce9286753c2b38ee71ce0fbe34a9a1248800dfc",
        "https://android.googleapis.com/attestation/root",
    ),
    (
        "android-key",
        include_str!("roots/google-key-attestation-ca1-ec.pem"),
        "6d9db4ce6c5c0b293166d08986e05774a8776ceb525d9e4329520de12ba4bcc0",
        "https://android.googleapis.com/attestation/root",
    ),
];

/// Google's revocation list of attestation certificates (its serials, lowercase hex).
pub(crate) const GOOGLE_STATUS: &str = "https://android.googleapis.com/attestation/status";

/// The roots an attestation's chain must end at (DER).
pub(crate) struct Roots {
    apple: Vec<Vec<u8>>,
    google: Vec<Vec<u8>>,
}

impl Roots {
    pub(crate) fn vendors() -> Roots {
        let of = |f: &str| VENDOR_ROOTS.iter().filter(|r| r.0 == f).map(|r| r.1).collect::<Vec<_>>();
        Roots::from_pems(&of("apple"), &of("android-key")).expect("the pinned vendor roots parse")
    }

    pub(crate) fn from_pems(apple: &[&str], google: &[&str]) -> Result<Roots, String> {
        let der = |pem: &&str| -> Result<Vec<u8>, String> {
            let (_, p) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).map_err(|_| "a root isn't a PEM certificate".to_string())?;
            p.parse_x509().map_err(|_| "a root isn't a certificate".to_string())?;
            Ok(p.contents)
        };
        Ok(Roots { apple: apple.iter().map(der).collect::<Result<_, _>>()?, google: google.iter().map(der).collect::<Result<_, _>>()? })
    }
}

/// What a valid attestation proved, kept on the authorization until finalize.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Attested {
    /// `apple` or `android-key`.
    pub format: String,
    /// The attested key ([`key_id`]): the CSR's must be the same.
    pub key: String,
    /// Android's: `tee` or `strongbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
}

/// A device-attest-01 answer and what it must prove.
pub(crate) struct Evidence<'a> {
    pub att_obj: &'a [u8],
    pub token: &'a str,
    pub key_auth: &'a str,
    pub identifier: &'a str,
}

/// Verify an attestation object against the CA's choice of formats and the pinned roots, at
/// `now` (unix seconds). `revoked` gives Google's revocation list (asked only for Android).
pub(crate) fn verify(e: &Evidence<'_>, policy: &DeviceAttest, roots: &Roots, now: i64, revoked: &mut dyn FnMut() -> Result<std::sync::Arc<HashSet<String>>, String>) -> Result<Attested, String> {
    if e.att_obj.len() > ATT_OBJ_MAX {
        return Err(format!("an attestation object is {} KiB at most", ATT_OBJ_MAX / 1024));
    }
    let obj = Cbor::decode(e.att_obj)?;
    let fmt = obj.get("fmt").and_then(Cbor::text).ok_or("the attestation object is a CBOR map with fmt and attStmt")?;
    let stmt = obj.get("attStmt").filter(|s| matches!(s, Cbor::Map(_))).ok_or("the attestation object is a CBOR map with fmt and attStmt")?;
    let now = ASN1Time::from_timestamp(now).map_err(|_| "the server's clock".to_string())?;
    match fmt {
        "apple" if policy.apple => apple(stmt, e, roots, now),
        "android-key" if policy.android => android(stmt, e, policy, roots, now, revoked),
        "apple" | "android-key" => Err(format!("this CA doesn't take {fmt} attestations")),
        f => Err(format!("roll takes apple and android-key attestations, not {f}")),
    }
}

const APPLE_SERIAL: &str = "1.2.840.113635.100.8.9.1";
const APPLE_UDID: &str = "1.2.840.113635.100.8.9.2";
const APPLE_NONCE: &str = "1.2.840.113635.100.8.11.1";

fn apple(stmt: &Cbor<'_>, e: &Evidence<'_>, roots: &Roots, now: ASN1Time) -> Result<Attested, String> {
    let x5c = x5c(stmt)?;
    let certs = chain(&x5c, &roots.apple, now, true, "Apple's Enterprise Attestation Root CA")?;
    let leaf = &certs[0];
    let nonce = extension(leaf, APPLE_NONCE).ok_or("the attestation has no nonce: the MDM's ACME payload asks for one with Attest")?;
    if !same(nonce, &Sha256::digest(e.token.as_bytes())) {
        return Err("the attestation's nonce isn't SHA-256 of this challenge's token: it was made for another challenge".into());
    }
    let ids = [APPLE_SERIAL, APPLE_UDID];
    if !ids.iter().filter_map(|o| extension(leaf, o)).any(|v| same(v, e.identifier.as_bytes())) {
        return Err(format!("the attestation is of another device: neither its serial number nor its UDID is {}", e.identifier));
    }
    Ok(Attested { format: "apple".into(), key: key_id(leaf.public_key())?, security: None })
}

const KEY_DESCRIPTION: &str = "1.3.6.1.4.1.11129.2.1.17";

fn android(stmt: &Cbor<'_>, e: &Evidence<'_>, policy: &DeviceAttest, roots: &Roots, now: ASN1Time, revoked: &mut dyn FnMut() -> Result<std::sync::Arc<HashSet<String>>, String>) -> Result<Attested, String> {
    let x5c = x5c(stmt)?;
    // A leaf's dates are the app's choice when it made the key; the chain above it is checked.
    let certs = chain(&x5c, &roots.google, now, false, "Google's hardware attestation roots")?;
    let list = revoked()?;
    if certs.iter().any(|c| list.contains(&serial_hex(c.raw_serial()))) {
        return Err("a certificate in the attestation's chain is on Google's revocation list".into());
    }
    let leaf = &certs[0];
    let kd = KeyDescription::parse(extension(leaf, KEY_DESCRIPTION).ok_or("the attestation's certificate has no key description")?)?;
    let need = if policy.require_strongbox { 2 } else { 1 };
    if kd.attestation_security < need || kd.keymint_security < need {
        let level = |l: u64| ["software", "a TEE", "StrongBox"].get(l as usize).copied().unwrap_or("an unknown level");
        let wanted = if policy.require_strongbox { "StrongBox" } else { "a TEE or StrongBox" };
        return Err(format!("the key is attested by {}: this CA takes keys in {wanted}", level(kd.attestation_security.min(kd.keymint_security))));
    }
    if kd.challenge != Sha256::digest(e.key_auth.as_bytes()).as_slice() {
        return Err("the attestation's challenge isn't SHA-256 of this challenge's key authorization: it was made for another challenge or account".into());
    }
    let alg = stmt.get("alg").and_then(Cbor::int).ok_or("android-key's attStmt has alg, sig and x5c")?;
    let sig = stmt.get("sig").and_then(Cbor::bytes).ok_or("android-key's attStmt has alg, sig and x5c")?;
    signed_by_key(leaf, alg, e.key_auth.as_bytes(), sig)?;
    let hw = &kd.hardware;
    if hw.origin != Some(0) {
        return Err("the attested key wasn't generated on the device (its origin isn't GENERATED)".into());
    }
    if !hw.purposes.contains(&2) {
        return Err("the attested key isn't for signing".into());
    }
    if hw.all_applications || kd.software.all_applications {
        return Err("the attested key is shared by every app on the device".into());
    }
    if policy.android_packages.is_some() || policy.android_signers.is_some() {
        // Android puts it with the software-enforced list; a device may put it with the other.
        let app = kd.software.application.or(hw.application).ok_or("the attestation doesn't say which app made the key (attestationApplicationId), and this CA takes only some apps' keys")?;
        let (packages, signers) = application(app)?;
        if let Some(allowed) = &policy.android_packages
            && !packages.iter().any(|p| allowed.iter().any(|a| a.as_bytes() == *p))
        {
            return Err("the key was made by an app this CA doesn't take (its package isn't on the CA's list)".into());
        }
        if let Some(allowed) = &policy.android_signers
            && !signers.iter().any(|d| allowed.iter().any(|a| *a == d.iter().map(|b| format!("{b:02x}")).collect::<String>()))
        {
            return Err("the key was made by an app this CA doesn't take (it isn't signed by a certificate on the CA's list)".into());
        }
    }
    match hw.root_of_trust {
        Some((true, 0)) => {}
        Some((false, _)) => return Err("the device's bootloader is unlocked".into()),
        Some(_) => return Err("the device didn't boot verified".into()),
        None => return Err("the attestation has no root of trust".into()),
    }
    if !hw.ids.contains(&e.identifier.as_bytes()) {
        let none = if hw.ids.is_empty() { " (it attests none: the app needs device ID attestation, which a device owner's app has)" } else { "" };
        return Err(format!("the attestation is of another device: no serial number, IMEI or MEID it attests is {}{none}", e.identifier));
    }
    let security = if kd.attestation_security >= 2 && kd.keymint_security >= 2 { "strongbox" } else { "tee" };
    Ok(Attested { format: "android-key".into(), key: key_id(leaf.public_key())?, security: Some(security.into()) })
}

/// `attStmt`'s `x5c`: 1–6 DER certificates, the attested key's first.
fn x5c<'a>(stmt: &Cbor<'a>) -> Result<Vec<&'a [u8]>, String> {
    let list = match stmt.get("x5c") {
        Some(Cbor::Array(l)) if (1..=CHAIN_MAX).contains(&l.len()) => l,
        _ => return Err(format!("attStmt's x5c is 1–{CHAIN_MAX} certificates")),
    };
    list.iter().map(|c| c.bytes().ok_or_else(|| "x5c holds certificates (CBOR byte strings)".to_string())).collect()
}

/// Each certificate signed by the next, the last a pinned root or signed by one; every one valid
/// at `now` (but the leaf, unless `leaf_dates`).
fn chain<'a>(x5c: &[&'a [u8]], roots: &[Vec<u8>], now: ASN1Time, leaf_dates: bool, anchor: &str) -> Result<Vec<X509Certificate<'a>>, String> {
    let mut certs = vec![];
    for der in x5c {
        match x509_parser::parse_x509_certificate(der) {
            Ok(([], c)) => certs.push(c),
            _ => return Err("a certificate in the attestation's x5c doesn't parse".into()),
        }
    }
    if certs.iter().enumerate().any(|(i, c)| (i > 0 || leaf_dates) && !c.validity().is_valid_at(now)) {
        return Err("a certificate in the attestation's chain has expired or isn't valid yet".into());
    }
    if certs.windows(2).any(|w| !signed_by(&w[0], &w[1])) {
        return Err("the attestation's chain is broken: a certificate in x5c isn't signed by the next".into());
    }
    // Only a CA issues: an attested key's own certificate (a device's, which its app can sign
    // anything with) never stands above another one, and a leaf is never a CA.
    if certs[0].basic_constraints().map_or(true, |b| b.is_some_and(|b| b.value.ca)) {
        return Err("the attestation's certificate is a CA's, not a device key's".into());
    }
    if certs.iter().enumerate().skip(1).any(|(i, c)| !may_issue(c, i - 1)) {
        return Err("the attestation's chain is broken: a certificate in x5c that isn't a CA's issues another (an attested key's certificate never does)".into());
    }
    let last_der = x5c[x5c.len() - 1];
    let last = &certs[certs.len() - 1];
    let below = certs.len() - 1;
    let anchored = roots.iter().any(|r| r.as_slice() == last_der)
        || roots.iter().any(|r| x509_parser::parse_x509_certificate(r).is_ok_and(|(_, root)| root.validity().is_valid_at(now) && may_issue(&root, below) && signed_by(last, &root)));
    if !anchored {
        return Err(format!("the attestation doesn't chain to {anchor}"));
    }
    Ok(certs)
}

/// The extensions only an attested key's own certificate carries (Android's key description;
/// Apple's nonce, serial number and UDID): a certificate with one is a device's, never an issuer.
const DEVICE_ONLY: [&str; 4] = [KEY_DESCRIPTION, APPLE_NONCE, APPLE_SERIAL, APPLE_UDID];

/// Whether `c` may issue a certificate with `below` CA certificates under it before the leaf: no
/// device's extension, a CA where it says (basicConstraints `cA`, its `pathLen`), and
/// `keyCertSign` where it has a keyUsage. An extension that doesn't parse refuses it.
fn may_issue(c: &X509Certificate<'_>, below: usize) -> bool {
    let device = c.extensions().iter().any(|x| DEVICE_ONLY.contains(&x.oid.to_id_string().as_str()));
    let ca = match c.basic_constraints() {
        Ok(Some(b)) => b.value.ca && b.value.path_len_constraint.is_none_or(|n| below <= n as usize),
        Ok(None) => true,
        Err(_) => false,
    };
    let signs = match c.key_usage() {
        Ok(Some(k)) => k.value.key_cert_sign(),
        Ok(None) => true,
        Err(_) => false,
    };
    !device && ca && signs
}

/// `child`'s issuer is `parent` and `parent`'s key signed it (never with SHA-1).
fn signed_by(child: &X509Certificate<'_>, parent: &X509Certificate<'_>) -> bool {
    let sha1 = ["1.2.840.113549.1.1.5", "1.2.840.10045.4.1", "1.3.14.3.2.29"];
    child.issuer().as_raw() == parent.subject().as_raw() && !sha1.contains(&child.signature_algorithm.algorithm.to_id_string().as_str()) && child.verify_signature(Some(parent.public_key())).is_ok()
}

/// `sig` is the leaf key's signature over `msg` with COSE algorithm `alg` (ES256, ES384, RS256).
fn signed_by_key(leaf: &X509Certificate<'_>, alg: i128, msg: &[u8], sig: &[u8]) -> Result<(), String> {
    use roll_crypto::ring::signature as rs;
    let verify: &dyn rs::VerificationAlgorithm = match alg {
        -7 => &rs::ECDSA_P256_SHA256_ASN1,
        -35 => &rs::ECDSA_P384_SHA384_ASN1,
        -257 => &rs::RSA_PKCS1_2048_8192_SHA256,
        _ => return Err("android-key's alg is ES256 (-7), ES384 (-35) or RS256 (-257)".into()),
    };
    rs::UnparsedPublicKey::new(verify, leaf.public_key().subject_public_key.data.as_ref()).verify(msg, sig).map_err(|_| "android-key's sig isn't the attested key's signature over the key authorization".to_string())
}

fn extension<'a>(c: &'a X509Certificate<'_>, oid: &str) -> Option<&'a [u8]> {
    c.extensions().iter().find(|x| x.oid.to_id_string() == oid).map(|x| x.value)
}

/// An extension's value is `want`, as raw bytes or DER-wrapped (an OCTET STRING or a string).
fn same(value: &[u8], want: &[u8]) -> bool {
    if value == want {
        return true;
    }
    let mut d = Der(value);
    matches!(d.next(), Ok(t) if t.class == 0 && !t.constructed && [4, 12, 19, 22].contains(&t.tag) && t.body == want && d.0.is_empty())
}

/// Lowercase hex without leading zeros, as Google's revocation list writes serials.
pub(crate) fn serial_hex(raw: &[u8]) -> String {
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let trimmed = hex.trim_start_matches('0');
    if trimmed.is_empty() { "0".into() } else { trimmed.into() }
}

/// Google's revocation list (`{"entries": {"<serial>": {…}}}`): every serial on it, whatever its
/// status (revoked or suspended).
pub(crate) fn status_list(body: &[u8]) -> Result<HashSet<String>, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|_| "Google's revocation list isn't JSON".to_string())?;
    let entries = v.get("entries").and_then(serde_json::Value::as_object).ok_or("Google's revocation list has no entries")?;
    Ok(entries.keys().map(|k| serial_hex(&unhex(k.trim()).unwrap_or_else(|| k.as_bytes().to_vec()))).collect())
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = if s.len() % 2 == 1 { format!("0{s}") } else { s.to_string() };
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A key's identity, the same for the attestation's certificate and the CSR: its algorithm, curve
/// and public key, hashed. ECDSA P-256 or P-384, or RSA.
pub(crate) fn key_id(spki: &x509_parser::x509::SubjectPublicKeyInfo<'_>) -> Result<String, String> {
    let alg = spki.algorithm.algorithm.to_id_string();
    let curve = spki.algorithm.parameters.as_ref().and_then(|p| p.as_oid().ok()).map(|o| o.to_id_string()).unwrap_or_default();
    match (alg.as_str(), curve.as_str()) {
        ("1.2.840.10045.2.1", "1.2.840.10045.3.1.7" | "1.3.132.0.34") | ("1.2.840.113549.1.1.1", _) => {}
        _ => return Err("a device's key is ECDSA P-256 or P-384, or RSA".into()),
    }
    let mut h = Sha256::new();
    h.update(alg.as_bytes());
    h.update([0]);
    h.update(curve.as_bytes());
    h.update([0]);
    h.update(spki.subject_public_key.data.as_ref());
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A device's CSR (DER): its signature checked, and any permanent identifier it names the order's
/// (the draft lets a client leave it out). Nothing else it asks for is read: Apple's ACME payload
/// sends the profile's Subject and SubjectAltName, and the certificate names only what the device
/// attested. Its key, for the certificate, and the key's [`key_id`].
pub(crate) fn device_csr(der: &[u8], identifier: &str) -> Result<(rcgen::SubjectPublicKeyInfo, String), String> {
    use x509_parser::extensions::{GeneralName, ParsedExtension};
    use x509_parser::prelude::FromDer;
    let (rest, csr) = x509_parser::certification_request::X509CertificationRequest::from_der(der).map_err(|_| "that isn't a CSR".to_string())?;
    if !rest.is_empty() {
        return Err("that isn't a CSR".into());
    }
    if ["1.2.840.113549.1.1.5", "1.2.840.10045.4.1"].contains(&csr.signature_algorithm.algorithm.to_id_string().as_str()) || csr.verify_signature().is_err() {
        return Err("the CSR's signature doesn't verify (SHA-256 or better)".into());
    }
    for ext in csr.requested_extensions().into_iter().flatten() {
        if let ParsedExtension::SubjectAlternativeName(san) = ext {
            for name in &san.general_names {
                if let GeneralName::OtherName(oid, v) = name
                    && oid.to_id_string() == "1.3.6.1.5.5.7.8.3"
                    && permanent_identifier(v).as_deref() != Some(identifier.as_bytes())
                {
                    return Err(format!("the CSR names another permanent identifier than the order's, {identifier}"));
                }
            }
        }
    }
    let spki = &csr.certification_request_info.subject_pki;
    let key = key_id(spki)?;
    let public = rcgen::SubjectPublicKeyInfo::from_der(spki.raw).map_err(|_| "a device's key is ECDSA P-256 or P-384, or RSA".to_string())?;
    Ok((public, key))
}

/// An otherName's `[0] EXPLICIT PermanentIdentifier`: its identifierValue, when it has no assigner.
fn permanent_identifier(v: &[u8]) -> Option<Vec<u8>> {
    let mut outer = Der(v);
    let wrapped = outer.next().ok().filter(|t| t.class == 2 && t.constructed && t.tag == 0 && outer.0.is_empty())?;
    let mut seq = Der(wrapped.body);
    let inner = seq.next().ok().filter(|t| t.class == 0 && t.constructed && t.tag == 16 && seq.0.is_empty())?;
    let mut fields = Der(inner.body);
    let value = fields.next().ok().filter(|t| t.class == 0 && !t.constructed && t.tag == 12)?;
    fields.0.is_empty().then(|| value.body.to_vec())
}

/// The subjectAltName (DER) of a device's certificate: its permanent identifier (RFC 4043).
pub(crate) fn permanent_identifier_san(identifier: &str) -> Vec<u8> {
    const OID: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x08, 0x03];
    let value = tlv(0x30, &tlv(0x0c, identifier.as_bytes()));
    let other = [tlv(0x06, OID), tlv(0xa0, &value)].concat();
    tlv(0x30, &tlv(0xa0, &other))
}

fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(body);
    out
}

// ── DER, as far as the key description and an otherName need it ──

struct Der<'a>(&'a [u8]);

struct Tlv<'a> {
    class: u8,
    constructed: bool,
    tag: u32,
    body: &'a [u8],
}

impl<'a> Der<'a> {
    /// The next element: its tag (high tag numbers too) and its body, bounded by the bytes left.
    fn next(&mut self) -> Result<Tlv<'a>, String> {
        let bad = || "the key description isn't DER".to_string();
        let b = self.0;
        let first = *b.first().ok_or_else(bad)?;
        let mut i = 1;
        let mut tag = u32::from(first & 0x1f);
        if tag == 0x1f {
            tag = 0;
            loop {
                let x = *b.get(i).ok_or_else(bad)?;
                i += 1;
                if (tag == 0 && x == 0x80) || i > 5 {
                    return Err(bad());
                }
                tag = (tag << 7) | u32::from(x & 0x7f);
                if x & 0x80 == 0 {
                    break;
                }
            }
        }
        let l0 = *b.get(i).ok_or_else(bad)?;
        i += 1;
        let len = if l0 < 0x80 {
            usize::from(l0)
        } else {
            let n = usize::from(l0 & 0x7f);
            if n == 0 || n > 4 {
                return Err(bad());
            }
            let mut len = 0usize;
            for _ in 0..n {
                len = (len << 8) | usize::from(*b.get(i).ok_or_else(bad)?);
                i += 1;
            }
            len
        };
        let end = i.checked_add(len).filter(|e| *e <= b.len()).ok_or_else(bad)?;
        self.0 = &b[end..];
        Ok(Tlv { class: first >> 6, constructed: first & 0x20 != 0, tag, body: &b[i..end] })
    }

    /// The next element, which must be universal `tag`.
    fn expect(&mut self, tag: u32) -> Result<&'a [u8], String> {
        let t = self.next()?;
        if t.class != 0 || t.tag != tag {
            return Err("the key description isn't what Android writes".into());
        }
        Ok(t.body)
    }

    /// A non-negative INTEGER or ENUMERATED (`tag`) of eight bytes at most.
    fn uint(&mut self, tag: u32) -> Result<u64, String> {
        uint(self.expect(tag)?)
    }
}

fn uint(b: &[u8]) -> Result<u64, String> {
    // Negative, or more than 64 bits.
    if b.is_empty() || b[0] & 0x80 != 0 {
        return Err("a number in the key description is out of range".into());
    }
    let b = if b.len() > 1 && b[0] == 0 { &b[1..] } else { b };
    if b.len() > 8 {
        return Err("a number in the key description is out of range".into());
    }
    Ok(b.iter().fold(0u64, |n, x| (n << 8) | u64::from(*x)))
}

/// Android's KeyDescription (attestation versions 1 to 400): what roll reads of it.
struct KeyDescription<'a> {
    attestation_security: u64,
    keymint_security: u64,
    challenge: &'a [u8],
    software: Auths<'a>,
    hardware: Auths<'a>,
}

#[derive(Default)]
struct Auths<'a> {
    purposes: Vec<u64>,
    all_applications: bool,
    origin: Option<u64>,
    /// deviceLocked, verifiedBootState.
    root_of_trust: Option<(bool, u64)>,
    /// attestationIdSerial, attestationIdImei, attestationIdMeid, attestationIdSecondImei.
    ids: Vec<&'a [u8]>,
    /// attestationApplicationId: its DER ([`application`]).
    application: Option<&'a [u8]>,
}

/// Package names and signers' digests, as an attestation names them.
type App<'a> = (Vec<&'a [u8]>, Vec<&'a [u8]>);

/// An `AttestationApplicationId`'s package names and signing certificates' SHA-256 digests:
/// `SEQUENCE { SET OF SEQUENCE { packageName OCTET STRING, version INTEGER }, SET OF OCTET STRING }`.
fn application(der: &[u8]) -> Result<App<'_>, String> {
    let bad = || "the attestation's application id isn't what Android writes".to_string();
    let mut outer = Der(der);
    let mut d = Der(outer.expect(16).map_err(|_| bad())?);
    let mut infos = Der(d.expect(17).map_err(|_| bad())?);
    let mut packages = vec![];
    while !infos.0.is_empty() {
        let mut info = Der(infos.expect(16).map_err(|_| bad())?);
        packages.push(info.expect(4).map_err(|_| bad())?);
    }
    let mut digests = Der(d.expect(17).map_err(|_| bad())?);
    let mut signers = vec![];
    while !digests.0.is_empty() {
        signers.push(digests.expect(4).map_err(|_| bad())?);
    }
    Ok((packages, signers))
}

impl<'a> KeyDescription<'a> {
    fn parse(value: &'a [u8]) -> Result<KeyDescription<'a>, String> {
        let mut outer = Der(value);
        let body = outer.expect(16)?;
        if !outer.0.is_empty() {
            return Err("the key description isn't DER".into());
        }
        let mut d = Der(body);
        d.uint(2)?;
        let attestation_security = d.uint(10)?;
        d.uint(2)?;
        let keymint_security = d.uint(10)?;
        let challenge = d.expect(4)?;
        d.expect(4)?;
        let software = Auths::parse(d.expect(16)?)?;
        let hardware = Auths::parse(d.expect(16)?)?;
        Ok(KeyDescription { attestation_security, keymint_security, challenge, software, hardware })
    }
}

impl<'a> Auths<'a> {
    fn parse(body: &'a [u8]) -> Result<Auths<'a>, String> {
        let mut a = Auths::default();
        let mut seen: Vec<u32> = vec![];
        let mut d = Der(body);
        while !d.0.is_empty() {
            let t = d.next()?;
            if t.class != 2 || !t.constructed || seen.contains(&t.tag) {
                return Err("the key description's authorization list isn't what Android writes".into());
            }
            seen.push(t.tag);
            let mut inner = Der(t.body);
            match t.tag {
                1 => {
                    let mut set = Der(inner.expect(17)?);
                    while !set.0.is_empty() {
                        a.purposes.push(set.uint(2)?);
                    }
                }
                600 => a.all_applications = true,
                702 => a.origin = Some(inner.uint(2)?),
                704 => {
                    let mut rot = Der(inner.expect(16)?);
                    rot.expect(4)?;
                    let locked = rot.expect(1)?;
                    let state = rot.uint(10)?;
                    a.root_of_trust = Some((locked.len() == 1 && locked[0] != 0, state));
                }
                709 => a.application = Some(inner.expect(4)?),
                713 | 714 | 715 | 723 => a.ids.push(inner.expect(4)?),
                _ => {}
            }
        }
        Ok(a)
    }
}

// ── CBOR (RFC 8949), as far as an attestation object needs it ──

/// A decoded item; byte and text strings borrow the input.
pub(crate) enum Cbor<'a> {
    Int(i128),
    Bytes(&'a [u8]),
    Text(&'a str),
    Array(Vec<Cbor<'a>>),
    Map(Vec<(Cbor<'a>, Cbor<'a>)>),
    /// false, true or null.
    Simple,
}

impl<'a> Cbor<'a> {
    /// One item filling `b`: definite lengths only, no tags or floats, every length bounded by
    /// the bytes left, 64 entries a container, 6 deep, 1024 items in all, no repeated text key.
    pub(crate) fn decode(b: &'a [u8]) -> Result<Cbor<'a>, String> {
        let mut r = Reader { b, at: 0, items: 0 };
        let v = r.item(0)?;
        if r.at != b.len() {
            return Err("the attestation object has bytes after its CBOR".into());
        }
        Ok(v)
    }

    fn get(&self, key: &str) -> Option<&Cbor<'a>> {
        match self {
            Cbor::Map(m) => m.iter().find(|(k, _)| matches!(k, Cbor::Text(t) if *t == key)).map(|(_, v)| v),
            _ => None,
        }
    }

    fn text(&self) -> Option<&'a str> {
        match self {
            Cbor::Text(t) => Some(t),
            _ => None,
        }
    }

    fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Cbor::Bytes(b) => Some(b),
            _ => None,
        }
    }

    fn int(&self) -> Option<i128> {
        match self {
            Cbor::Int(i) => Some(*i),
            _ => None,
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    items: usize,
}

impl<'a> Reader<'a> {
    fn bad<T>(why: &str) -> Result<T, String> {
        Err(format!("the attestation object isn't CBOR roll reads: {why}"))
    }

    fn take(&mut self, n: u64) -> Result<&'a [u8], String> {
        let end = usize::try_from(n).ok().and_then(|n| self.at.checked_add(n)).filter(|e| *e <= self.b.len());
        let Some(end) = end else { return Reader::bad("a length runs past its end") };
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn item(&mut self, depth: usize) -> Result<Cbor<'a>, String> {
        self.items += 1;
        if depth > CBOR_DEPTH_MAX || self.items > CBOR_ITEMS_MAX {
            return Reader::bad("it nests too deep or holds too much");
        }
        let ib = self.take(1)?[0];
        let (major, info) = (ib >> 5, ib & 0x1f);
        let arg = match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.take(1)?[0]),
            25 => self.take(2)?.iter().fold(0, |n, x| (n << 8) | u64::from(*x)),
            26 => self.take(4)?.iter().fold(0, |n, x| (n << 8) | u64::from(*x)),
            27 => self.take(8)?.iter().fold(0, |n, x| (n << 8) | u64::from(*x)),
            _ => return Reader::bad("indefinite lengths"),
        };
        match major {
            0 => Ok(Cbor::Int(i128::from(arg))),
            1 => Ok(Cbor::Int(-1 - i128::from(arg))),
            2 => Ok(Cbor::Bytes(self.take(arg)?)),
            3 => std::str::from_utf8(self.take(arg)?).map(Cbor::Text).or_else(|_| Reader::bad("a text string isn't UTF-8")),
            4 | 5 if arg > CBOR_ENTRIES_MAX => Reader::bad("a container holds too many entries"),
            4 => {
                let mut v = vec![];
                for _ in 0..arg {
                    v.push(self.item(depth + 1)?);
                }
                Ok(Cbor::Array(v))
            }
            5 => {
                let mut m: Vec<(Cbor<'a>, Cbor<'a>)> = vec![];
                for _ in 0..arg {
                    let k = self.item(depth + 1)?;
                    if let Cbor::Text(t) = k
                        && m.iter().any(|(x, _)| matches!(x, Cbor::Text(y) if *y == t))
                    {
                        return Reader::bad("a map repeats a key");
                    }
                    let v = self.item(depth + 1)?;
                    m.push((k, v));
                }
                Ok(Cbor::Map(m))
            }
            7 if (20..=22).contains(&info) => Ok(Cbor::Simple),
            _ => Reader::bad("tags and floats"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pinned_roots_are_the_documented_ones() {
        for (format, pem, fingerprint, _) in VENDOR_ROOTS {
            let (_, p) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).unwrap();
            let got: String = Sha256::digest(&p.contents).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(&got, fingerprint, "{format}");
        }
        Roots::vendors();
    }

    #[test]
    fn settings_let_more_in_only_when_they_take_what_was_refused() {
        let set = |json: &str| serde_json::from_str::<DeviceAttest>(json).unwrap();
        let one = r#"{"android":true,"android_packages":["com.example.a"]}"#;
        for (was, now, more) in [
            ("{}", r#"{"android":true}"#, true),
            (r#"{"apple":true}"#, r#"{"apple":true,"no_binding":true}"#, true),
            (r#"{"android":true,"require_strongbox":true}"#, r#"{"android":true}"#, true),
            (r#"{"android":true}"#, r#"{"android":true,"require_strongbox":true}"#, false),
            (one, r#"{"android":true}"#, true),
            (one, r#"{"android":true,"android_packages":["com.example.a","com.example.b"]}"#, true),
            (r#"{"android":true,"android_packages":["com.example.a","com.example.b"]}"#, one, false),
            (r#"{"android":true,"android_signers":["aa"]}"#, r#"{"android":true,"android_signers":["bb"]}"#, true),
            (r#"{"android":true}"#, one, false),
            (one, one, false),
            (one, r#"{"apple":true}"#, true),
            (r#"{"apple":true,"android":true,"no_binding":true}"#, "{}", false),
        ] {
            assert_eq!(set(now).lets_more_in(&set(was)), more, "{was} to {now}");
        }
    }

    #[test]
    fn cbor_lengths_are_bounded_by_the_bytes_present() {
        // A byte string claiming 2^64-1 bytes, an array claiming 2^32 entries, a map nested past
        // the limit: refused, nothing allocated for them.
        assert!(Cbor::decode(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(Cbor::decode(&[0x9a, 0xff, 0xff, 0xff, 0xff]).is_err());
        assert!(Cbor::decode(&[0xa1, 0x61, b'a'].repeat(10)).is_err());
        assert!(Cbor::decode(&[0x9f, 0xff]).is_err(), "indefinite lengths");
        assert!(matches!(Cbor::decode(&[0xa1, 0x63, b'f', b'm', b't', 0x40]).unwrap().get("fmt"), Some(Cbor::Bytes(b""))));
    }
}
