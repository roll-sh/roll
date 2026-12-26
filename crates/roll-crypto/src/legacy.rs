//! MD5 and SHA-1: the one place roll uses them (docs/secrets.md, "A FIPS build", Decided 1).
//!
//! Every use names why, from two lists:
//! - [`Use`]: protocols that need MD5 or SHA-1 for something that protects nothing (an id, a
//!   checksum against accidents, a function a query asked for by name). Every build computes these
//!   (RustCrypto's `md-5` and `sha1`: no module is needed for what isn't security).
//! - [`Protects`]: protocols that use them for security (a MAC, a signature, a password hash,
//!   masking a value). An ordinary build does these as it always has; a FIPS build refuses them
//!   ([`Refused`]), never doing them another way.
//!
//! `tests::md5_and_sha1_only_through_legacy` fails on MD5 or SHA-1 anywhere else in the crates
//! rolld and roll link.

/// Uses of MD5 or SHA-1 that protect nothing; a FIPS build keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// S3's `Content-MD5`, ETags (multipart ETags too), an SSE-C key's MD5, inventory manifests'
    /// and tus uploads' checksums: integrity against accidents, as S3 defines them.
    S3Md5,
    /// S3's `x-amz-checksum-sha1` and BitTorrent's piece hashes.
    S3Sha1,
    /// git's object ids and pack checksums, and roll code's ids derived from them.
    Git,
    /// Redis: a script's SHA-1 (`EVALSHA`, `SCRIPT LOAD`) and `DEBUG DIGEST`.
    Redis,
    /// Painless, ES|QL and ingest processors' `md5`/`sha1` (a query's own choice, as
    /// Elasticsearch computes them), and search connectors' document ids.
    Search,
    /// CQL: name-based UUIDs (v3 and v5), prepared statements' ids and schema versions, as
    /// Cassandra makes them.
    Cql,
    /// roll mysql's `MD5()` and `SHA1()`, which a query asked for by name.
    Mysql,
    /// STOMP's destination hashing.
    Stomp,
    /// An identifier a protocol makes of a key, a certificate or a name: IAM's SSH key
    /// fingerprints (MD5), a certificate's `x5t` thumbprint, OCSP's CertID hashes and AWS's SAML
    /// `namequalifier` (SHA-1).
    Fingerprint,
}

/// Uses of MD5 or SHA-1 that protect something; a FIPS build refuses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protects {
    /// S3's signature version 2 (HMAC-SHA1).
    SigV2,
    /// TOTP over HMAC-SHA1 (RFC 6238's default: IAM's virtual MFA devices, an outside service's
    /// codes in roll secrets, authenticator apps set up in an ordinary build).
    Totp,
    /// SAML signatures with RSA-SHA1, and SHA-1 digests of signed references.
    Saml,
    /// MD5-crypt (`$1$`) password hashes.
    Md5Crypt,
    /// CQL's `mask_hash` with MD5 or SHA-1.
    Masking,
    /// MySQL's `mysql_native_password`: a password's double SHA-1, and the exchange over it.
    MysqlNativePassword,
    /// The password a MySQL client without TLS sends under the server's RSA key (OAEP with SHA-1).
    MysqlRsa,
}

impl Protects {
    fn what(self) -> &'static str {
        match self {
            Protects::SigV2 => "S3 signature version 2 (HMAC-SHA1): sign with SigV4",
            Protects::Totp => "TOTP over HMAC-SHA1: use a TOTP of SHA-256",
            Protects::Saml => "SAML signed with RSA-SHA1 or SHA-1 digests: have the identity provider sign with SHA-256",
            Protects::Md5Crypt => "MD5-crypt password hashes",
            Protects::Masking => "mask_hash with MD5 or SHA-1: use SHA-256",
            Protects::MysqlNativePassword => "mysql_native_password: use caching_sha2_password",
            Protects::MysqlRsa => "a MySQL password under RSA-OAEP with SHA-1: connect over TLS",
        }
    }
}

/// A FIPS build's refusal of a [`Protects`] use. It names the use, nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused(pub Protects);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a FIPS build doesn't use MD5 or SHA-1 to protect anything: {}", self.0.what())
    }
}

impl std::error::Error for Refused {}

fn allowed(why: Protects) -> Result<(), Refused> {
    if crate::FIPS { Err(Refused(why)) } else { Ok(()) }
}

/// MD5, incrementally.
#[derive(Clone, Default)]
pub struct Md5(md5::Md5);

impl Md5 {
    pub fn new(_why: Use) -> Md5 {
        Md5::default()
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        md5::Digest::update(&mut self.0, data.as_ref());
    }

    pub fn finalize(self) -> [u8; 16] {
        md5::Digest::finalize(self.0).into()
    }
}

/// SHA-1, incrementally.
#[derive(Clone, Default)]
pub struct Sha1(sha1::Sha1);

impl Sha1 {
    pub fn new(_why: Use) -> Sha1 {
        Sha1::default()
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        sha1::Digest::update(&mut self.0, data.as_ref());
    }

    pub fn finalize(self) -> [u8; 20] {
        sha1::Digest::finalize(self.0).into()
    }
}

impl std::io::Write for Sha1 {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn md5(why: Use, data: impl AsRef<[u8]>) -> [u8; 16] {
    let mut h = Md5::new(why);
    h.update(data);
    h.finalize()
}

pub fn sha1(why: Use, data: impl AsRef<[u8]>) -> [u8; 20] {
    let mut h = Sha1::new(why);
    h.update(data);
    h.finalize()
}

/// MD5 where it protects something: refused in a FIPS build.
pub fn md5_protecting(why: Protects, data: &[u8]) -> Result<[u8; 16], Refused> {
    allowed(why)?;
    Ok(md5::Digest::finalize(<md5::Md5 as md5::Digest>::new_with_prefix(data)).into())
}

/// SHA-1 where it protects something: refused in a FIPS build.
pub fn sha1_protecting(why: Protects, data: &[u8]) -> Result<[u8; 20], Refused> {
    allowed(why)?;
    Ok(sha1::Digest::finalize(<sha1::Sha1 as sha1::Digest>::new_with_prefix(data)).into())
}

/// HMAC-SHA1: refused in a FIPS build.
pub fn hmac_sha1(why: Protects, key: &[u8], data: &[u8]) -> Result<[u8; 20], Refused> {
    allowed(why)?;
    use hmac::Mac as _;
    let mut m = hmac::Hmac::<sha1::Sha1>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(data);
    Ok(m.finalize().into_bytes().into())
}

/// RSA PKCS#1 v1.5 signatures over SHA-1 (2048 to 8192 bits), for [`crate::ring::signature`]'s
/// `UnparsedPublicKey`: refused in a FIPS build.
pub fn rsa_pkcs1_sha1(why: Protects) -> Result<&'static crate::ring::signature::RsaParameters, Refused> {
    allowed(why)?;
    Ok(&crate::ring::signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY)
}

/// An RSA key that opens what was sealed to it with OAEP over SHA-1: only [`Protects::MysqlRsa`]
/// needs it. On aws-lc, whose decryption takes the same time whatever the message (RustCrypto's
/// `rsa` doesn't). A FIPS build refuses to make one.
#[cfg(feature = "oaep")]
pub struct OaepSha1Key {
    private: aws_lc_rs::rsa::OaepPrivateDecryptingKey,
    pem: String,
}

#[cfg(feature = "oaep")]
impl OaepSha1Key {
    /// A new 2048-bit key (some tens of milliseconds of CPU).
    pub fn generate(why: Protects) -> Result<OaepSha1Key, String> {
        use aws_lc_rs::encoding::AsDer as _;
        use aws_lc_rs::rsa::{KeySize, OaepPrivateDecryptingKey, PrivateDecryptingKey};
        use base64::Engine as _;
        allowed(why).map_err(|e| e.to_string())?;
        let failed = |_| "making an RSA key".to_string();
        let private = PrivateDecryptingKey::generate(KeySize::Rsa2048).map_err(failed)?;
        let spki = private.public_key().as_der().map_err(failed)?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(spki.as_ref());
        let lines: String = b64.as_bytes().chunks(64).map(|l| format!("{}\n", String::from_utf8_lossy(l))).collect();
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{lines}-----END PUBLIC KEY-----\n");
        Ok(OaepSha1Key { private: OaepPrivateDecryptingKey::new(private).map_err(failed)?, pem })
    }

    pub fn public_pem(&self) -> &str {
        &self.pem
    }

    pub fn open(&self, sealed: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0; self.private.min_output_size()];
        let n = self.private.decrypt(&aws_lc_rs::rsa::OAEP_SHA1_MGF1SHA1, sealed, &mut out, None).ok()?.len();
        out.truncate(n);
        Some(out)
    }
}
