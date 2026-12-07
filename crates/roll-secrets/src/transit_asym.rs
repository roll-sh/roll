//! Transit keys that aren't AES (docs/secrets.md, "Encryption keys"): RSA (2048, 3072 and 4096
//! bits) and ECDSA P-256, as Vault's transit names them (`rsa-2048`, `ecdsa-p256`…), for tooling
//! that takes RS256, PS256 or ES256 and not EdDSA.
//!
//! - A version is a PKCS#8 private key, made here and sealed exactly as an AES version's bytes are.
//! - RSA signs with PSS (Vault's default) or PKCS#1 v1.5, over SHA-256, SHA-384 or SHA-512, and
//!   encrypts with OAEP (SHA-256, MGF1 SHA-256), the context being OAEP's label; ECDSA P-256 signs
//!   over SHA-256, its signature DER (`asn1`, Vault's default) or `r ‖ s` (`jws`, as a JWS carries).
//! - Everything runs on aws-lc-rs: an ordinary build's aws-lc, and in a FIPS build (`--features
//!   fips`) aws-lc's FIPS 140-3 module, whose approved algorithms these all are. No key type is
//!   refused there.
//! - Private keys never leave this module but sealed: errors say what failed, never with what.

use crate::{Error, Result};
use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeySize, OAEP_SHA256_MGF1SHA256, OaepPrivateDecryptingKey, OaepPublicEncryptingKey, PrivateDecryptingKey, PublicEncryptingKey};
use aws_lc_rs::signature::{self as sig, EcdsaKeyPair, KeyPair as _, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

/// A transit key's type, as Vault's transit names them. Keys made before types were are AES.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyType {
    #[default]
    #[serde(rename = "aes256-gcm96")]
    Aes256Gcm96,
    #[serde(rename = "rsa-2048")]
    Rsa2048,
    #[serde(rename = "rsa-3072")]
    Rsa3072,
    #[serde(rename = "rsa-4096")]
    Rsa4096,
    #[serde(rename = "ecdsa-p256")]
    EcdsaP256,
}

impl KeyType {
    pub fn name(self) -> &'static str {
        match self {
            KeyType::Aes256Gcm96 => "aes256-gcm96",
            KeyType::Rsa2048 => "rsa-2048",
            KeyType::Rsa3072 => "rsa-3072",
            KeyType::Rsa4096 => "rsa-4096",
            KeyType::EcdsaP256 => "ecdsa-p256",
        }
    }

    /// As stored: NULL for AES (every key made before types were).
    pub(crate) fn column(self) -> Option<&'static str> {
        (self != KeyType::Aes256Gcm96).then(|| self.name())
    }

    pub(crate) fn from_column(c: Option<&str>) -> Result<KeyType> {
        match c {
            None => Ok(KeyType::Aes256Gcm96),
            Some(n) => serde_json::from_value(Json::String(n.to_string())).map_err(|_| Error::Internal(format!("a transit key's type {n:?} isn't one roll knows"))),
        }
    }

    pub(crate) fn rsa(self) -> Option<KeySize> {
        match self {
            KeyType::Rsa2048 => Some(KeySize::Rsa2048),
            KeyType::Rsa3072 => Some(KeySize::Rsa3072),
            KeyType::Rsa4096 => Some(KeySize::Rsa4096),
            _ => None,
        }
    }
}

/// How to sign and verify with an RSA or ECDSA key: Vault's `hash_algorithm`,
/// `signature_algorithm` and `marshaling_algorithm`, each with Vault's default when left out.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct SignOptions {
    #[serde(default)]
    pub hash_algorithm: Option<String>,
    #[serde(default)]
    pub signature_algorithm: Option<String>,
    #[serde(default)]
    pub marshaling_algorithm: Option<String>,
}

impl SignOptions {
    fn any(&self) -> bool {
        self.hash_algorithm.is_some() || self.signature_algorithm.is_some() || self.marshaling_algorithm.is_some()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

#[derive(Clone, Copy, PartialEq)]
enum Padding {
    Pss,
    Pkcs1v15,
}

/// What a signature is, decided from the key's type and the options.
#[derive(Clone, Copy)]
enum Scheme {
    Rsa(Padding, Hash),
    Ecdsa { jws: bool },
}

fn scheme(kind: KeyType, o: &SignOptions) -> Result<Scheme> {
    let hash = match o.hash_algorithm.as_deref() {
        None | Some("sha2-256") => Hash::Sha256,
        Some("sha2-384") => Hash::Sha384,
        Some("sha2-512") => Hash::Sha512,
        Some(h) => return Err(Error::BadRequest(format!("hash_algorithm {h:?} isn't one roll signs with: sha2-256, sha2-384 or sha2-512"))),
    };
    let jws = match o.marshaling_algorithm.as_deref() {
        None | Some("asn1") => false,
        Some("jws") => true,
        Some(m) => return Err(Error::BadRequest(format!("marshaling_algorithm {m:?} is asn1 or jws"))),
    };
    match kind {
        KeyType::EcdsaP256 => {
            if hash != Hash::Sha256 {
                return Err(Error::BadRequest("an ecdsa-p256 key signs over sha2-256 only (ES256)".into()));
            }
            if o.signature_algorithm.is_some() {
                return Err(Error::BadRequest("signature_algorithm is an RSA key's (pss or pkcs1v15); an ecdsa-p256 key takes marshaling_algorithm (asn1 or jws)".into()));
            }
            Ok(Scheme::Ecdsa { jws })
        }
        _ => {
            let padding = match o.signature_algorithm.as_deref() {
                None | Some("pss") => Padding::Pss,
                Some("pkcs1v15") => Padding::Pkcs1v15,
                Some(a) => return Err(Error::BadRequest(format!("signature_algorithm {a:?} is pss or pkcs1v15"))),
            };
            // An RSA signature is the same bytes in a JWS: jws is taken and changes nothing.
            Ok(Scheme::Rsa(padding, hash))
        }
    }
}

/// An Ed25519 (AES key's) signature takes no options: say so rather than ignore them.
pub(crate) fn no_options(o: &SignOptions) -> Result<()> {
    if o.any() {
        return Err(Error::BadRequest("hash_algorithm, signature_algorithm and marshaling_algorithm are for RSA and ECDSA keys: this key (aes256-gcm96) signs with Ed25519".into()));
    }
    Ok(())
}

fn internal(what: &str) -> Error {
    Error::Internal(format!("a transit key's {what} failed"))
}

/// A new version's private key, PKCS#8 (DER).
pub(crate) fn generate(kind: KeyType) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    if let Some(size) = kind.rsa() {
        let key = RsaKeyPair::generate(size).map_err(|_| internal("RSA key generation"))?;
        let der = key.as_der().map_err(|_| internal("RSA key encoding"))?;
        return Ok(zeroize::Zeroizing::new(der.as_ref().to_vec()));
    }
    match kind {
        KeyType::EcdsaP256 => {
            let doc = EcdsaKeyPair::generate_pkcs8(&sig::ECDSA_P256_SHA256_ASN1_SIGNING, &aws_lc_rs::rand::SystemRandom::new()).map_err(|_| internal("ECDSA key generation"))?;
            Ok(zeroize::Zeroizing::new(doc.as_ref().to_vec()))
        }
        _ => Err(Error::Internal("an AES key's version isn't made here".into())),
    }
}

fn rsa_pair(der: &[u8]) -> Result<RsaKeyPair> {
    RsaKeyPair::from_pkcs8(der).map_err(|_| Error::Internal("a key version is damaged".into()))
}

fn ec_pair(der: &[u8], jws: bool) -> Result<EcdsaKeyPair> {
    let alg = if jws { &sig::ECDSA_P256_SHA256_FIXED_SIGNING } else { &sig::ECDSA_P256_SHA256_ASN1_SIGNING };
    EcdsaKeyPair::from_pkcs8(alg, der).map_err(|_| Error::Internal("a key version is damaged".into()))
}

pub(crate) fn sign(kind: KeyType, der: &[u8], o: &SignOptions, input: &[u8]) -> Result<Vec<u8>> {
    let rng = aws_lc_rs::rand::SystemRandom::new();
    match scheme(kind, o)? {
        Scheme::Rsa(padding, hash) => {
            let key = rsa_pair(der)?;
            let enc: &'static dyn sig::RsaEncoding = match (padding, hash) {
                (Padding::Pss, Hash::Sha256) => &sig::RSA_PSS_SHA256,
                (Padding::Pss, Hash::Sha384) => &sig::RSA_PSS_SHA384,
                (Padding::Pss, Hash::Sha512) => &sig::RSA_PSS_SHA512,
                (Padding::Pkcs1v15, Hash::Sha256) => &sig::RSA_PKCS1_SHA256,
                (Padding::Pkcs1v15, Hash::Sha384) => &sig::RSA_PKCS1_SHA384,
                (Padding::Pkcs1v15, Hash::Sha512) => &sig::RSA_PKCS1_SHA512,
            };
            let mut out = vec![0u8; key.public_modulus_len()];
            key.sign(enc, &rng, input, &mut out).map_err(|_| internal("RSA signature"))?;
            Ok(out)
        }
        Scheme::Ecdsa { jws } => Ok(ec_pair(der, jws)?.sign(&rng, input).map_err(|_| internal("ECDSA signature"))?.as_ref().to_vec()),
    }
}

pub(crate) fn verify(kind: KeyType, der: &[u8], o: &SignOptions, input: &[u8], signature: &[u8]) -> Result<bool> {
    Ok(match scheme(kind, o)? {
        Scheme::Rsa(padding, hash) => {
            let key = rsa_pair(der)?;
            let params: &'static sig::RsaParameters = match (padding, hash) {
                (Padding::Pss, Hash::Sha256) => &sig::RSA_PSS_2048_8192_SHA256,
                (Padding::Pss, Hash::Sha384) => &sig::RSA_PSS_2048_8192_SHA384,
                (Padding::Pss, Hash::Sha512) => &sig::RSA_PSS_2048_8192_SHA512,
                (Padding::Pkcs1v15, Hash::Sha256) => &sig::RSA_PKCS1_2048_8192_SHA256,
                (Padding::Pkcs1v15, Hash::Sha384) => &sig::RSA_PKCS1_2048_8192_SHA384,
                (Padding::Pkcs1v15, Hash::Sha512) => &sig::RSA_PKCS1_2048_8192_SHA512,
            };
            sig::UnparsedPublicKey::new(params, key.public_key().as_ref()).verify(input, signature).is_ok()
        }
        Scheme::Ecdsa { jws } => {
            let key = ec_pair(der, false)?;
            let alg = if jws { &sig::ECDSA_P256_SHA256_FIXED } else { &sig::ECDSA_P256_SHA256_ASN1 };
            sig::UnparsedPublicKey::new(alg, key.public_key().as_ref()).verify(input, signature).is_ok()
        }
    })
}

/// OAEP's label: the context, when there is one.
fn label(context: Option<&str>) -> Option<&[u8]> {
    context.filter(|c| !c.is_empty()).map(str::as_bytes)
}

fn encrypt_only(kind: KeyType) -> Result<()> {
    if kind.rsa().is_none() {
        return Err(Error::BadRequest(format!("a {} key only signs: encrypt with an aes256-gcm96 or RSA key", kind.name())));
    }
    Ok(())
}

/// RSA-OAEP (SHA-256) under the key's public half.
pub(crate) fn encrypt(kind: KeyType, der: &[u8], plain: &[u8], context: Option<&str>) -> Result<Vec<u8>> {
    encrypt_only(kind)?;
    let private = PrivateDecryptingKey::from_pkcs8(der).map_err(|_| Error::Internal("a key version is damaged".into()))?;
    let public = OaepPublicEncryptingKey::new(private.public_key()).map_err(|_| internal("OAEP"))?;
    let most = public.max_plaintext_size(&OAEP_SHA256_MGF1SHA256);
    if plain.len() > most {
        return Err(Error::BadRequest(format!("a {} key encrypts {most} bytes at most (RSA-OAEP): encrypt a data key (…/datakey) with it and the data with that", kind.name())));
    }
    let mut out = vec![0u8; public.ciphertext_size()];
    let n = public.encrypt(&OAEP_SHA256_MGF1SHA256, plain, &mut out, label(context)).map_err(|_| internal("OAEP"))?.len();
    out.truncate(n);
    Ok(out)
}

pub(crate) fn decrypt(kind: KeyType, der: &[u8], ct: &[u8], context: Option<&str>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    encrypt_only(kind)?;
    let private = PrivateDecryptingKey::from_pkcs8(der).map_err(|_| Error::Internal("a key version is damaged".into()))?;
    let key = OaepPrivateDecryptingKey::new(private).map_err(|_| internal("OAEP"))?;
    let mut out = zeroize::Zeroizing::new(vec![0u8; key.min_output_size()]);
    let n = key
        .decrypt(&OAEP_SHA256_MGF1SHA256, ct, &mut out, label(context))
        .map_err(|_| Error::BadRequest("the ciphertext doesn't open under this key and context".into()))?
        .len();
    out.truncate(n);
    Ok(out)
}

/// A version's public key: SPKI (base64), PEM and a JWK (`kid` `<name>:v<version>`).
pub(crate) fn public(kind: KeyType, der: &[u8], kid: &str) -> Result<(String, String, Json)> {
    let (spki, jwk) = if kind.rsa().is_some() {
        let private = PrivateDecryptingKey::from_pkcs8(der).map_err(|_| Error::Internal("a key version is damaged".into()))?;
        let public: PublicEncryptingKey = private.public_key();
        let spki = public.as_der().map_err(|_| internal("public key encoding"))?.as_ref().to_vec();
        let (n, e) = rsa_numbers(&spki)?;
        // No `alg`: the same key signs RS256 and PS256 (and encrypts), as the caller chooses.
        (spki, json!({ "kty": "RSA", "n": URL_SAFE_NO_PAD.encode(n), "e": URL_SAFE_NO_PAD.encode(e), "kid": kid }))
    } else {
        let key = ec_pair(der, false)?;
        let point = key.public_key().as_ref();
        if point.len() != 65 || point[0] != 4 {
            return Err(internal("public key encoding"));
        }
        // SPKI for a P-256 key (RFC 5480): a fixed 26-byte header, then the uncompressed point.
        let mut spki = vec![0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00];
        spki.extend_from_slice(point);
        (spki, json!({ "kty": "EC", "crv": "P-256", "x": URL_SAFE_NO_PAD.encode(&point[1..33]), "y": URL_SAFE_NO_PAD.encode(&point[33..]), "kid": kid, "alg": "ES256", "use": "sig" }))
    };
    let b64 = STANDARD.encode(&spki);
    let pem = format!("-----BEGIN PUBLIC KEY-----\n{}-----END PUBLIC KEY-----\n", b64.as_bytes().chunks(64).map(|l| format!("{}\n", String::from_utf8_lossy(l))).collect::<String>());
    Ok((b64, pem, jwk))
}

/// An RSA public key's modulus and exponent, big-endian, from its SPKI.
fn rsa_numbers(spki: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    use rsa::pkcs8::DecodePublicKey;
    use rsa::traits::PublicKeyParts;
    let key = rsa::RsaPublicKey::from_public_key_der(spki).map_err(|_| internal("public key encoding"))?;
    Ok((key.n().to_bytes_be(), key.e().to_bytes_be()))
}
