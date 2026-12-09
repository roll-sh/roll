//! roll's sealed boxes (docs/secrets.md, "Sealed boxes"): a value sealed to a public key, so only
//! the process that holds the private half can read it, bound to what it's for (`context`, the
//! associated data). Two formats, told apart by the key (its length) and by the box's `v`, which is
//! compared whole:
//!
//! - **`roll-seal-v1`** (`v: 1`): X25519 between a fresh key pair and the recipient's 32-byte key,
//!   HKDF-SHA256 (salt `epk ‖ recipient`, info `roll-seal-v1`) to an AES-256-GCM key, a random
//!   12-byte nonce. Not in a FIPS build: X25519 isn't an approved key agreement, so a FIPS build
//!   refuses a v1 key and a v1 box ([`Error::Fips`]).
//! - **`roll-seal-v2-p256`** (`v: 2`): ECDH on P-256 between a fresh key pair and the recipient's
//!   65-byte uncompressed SEC1 point, HKDF-SHA256 over the shared x-coordinate (salt `epk ‖
//!   recipient`, info `roll-seal-v2-p256`) to an AES-256-GCM key, a random 12-byte nonce. On aws-lc
//!   in every build, so on its FIPS 140-3 module in a FIPS build (`fips`).
//!
//! Both are `{v, epk, nonce, ct}` in JSON, base64url without padding, `ct` the ciphertext and its
//! 16-byte tag. This is the one implementation of both in Rust: roll secrets (`crypto::seal_to`),
//! the agents' wire (`agent_proto::seal`), the daemon (agent-host's `SealKey`) and roll's CLI use
//! it. Nothing here prints a key, a shared secret or a plaintext; errors never hold their bytes.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use zeroize::Zeroizing;

/// Whether this is a FIPS build: only [`Format::P256`] seals or opens.
pub const FIPS: bool = cfg!(feature = "fips");

/// A box's format, as its `v` and its key say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// `roll-seal-v1`: an X25519 key (32 bytes).
    X25519,
    /// `roll-seal-v2-p256`: a P-256 key (a 65-byte uncompressed point).
    P256,
}

impl Format {
    /// What a key pair is made with when the caller doesn't say: P-256 in a FIPS build, X25519
    /// otherwise (what every client and server before v2 understands).
    pub const fn default() -> Format {
        if FIPS { Format::P256 } else { Format::X25519 }
    }

    /// The `v` of its boxes.
    pub const fn version(self) -> u8 {
        match self {
            Format::X25519 => 1,
            Format::P256 => 2,
        }
    }

    /// The format of a box's `v`, compared whole.
    pub const fn of_version(v: u8) -> Option<Format> {
        match v {
            1 => Some(Format::X25519),
            2 => Some(Format::P256),
            _ => None,
        }
    }

    /// The format's name (`roll-seal-v1`, `roll-seal-v2-p256`): its HKDF info too.
    pub const fn name(self) -> &'static str {
        match self {
            Format::X25519 => "roll-seal-v1",
            Format::P256 => "roll-seal-v2-p256",
        }
    }

    /// A public key's length in bytes (and its ephemeral key's).
    pub const fn public_len(self) -> usize {
        match self {
            Format::X25519 => 32,
            Format::P256 => 65,
        }
    }

    /// A public key's length in base64url characters: 43 or 87.
    pub const fn public_b64_len(self) -> usize {
        (self.public_len() * 4).div_ceil(3)
    }
}

/// Why a key doesn't seal or a box doesn't open. Never holds a key's, a secret's or a value's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not a public key either format takes.
    NotAKey,
    /// An X25519 key or box in a FIPS build.
    Fips,
    /// Another key, another context, a changed box, or not a box at all.
    Open,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::NotAKey => "not a seal key: a base64url X25519 key (32 bytes, roll-seal-v1) or P-256 point (65 bytes uncompressed, roll-seal-v2-p256)",
            Error::Fips => "a FIPS build doesn't use X25519 (roll-seal-v1): use a P-256 key (roll-seal-v2-p256, a 65-byte uncompressed point, base64url)",
            Error::Open => "the box doesn't open",
        })
    }
}

impl std::error::Error for Error {}

/// A sealed box: `v`, the sender's ephemeral public key, the nonce and the ciphertext with its tag,
/// base64url without padding. `v` is a `u8`, so `4294967297` doesn't parse as anything.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sealed {
    pub v: u8,
    pub epk: String,
    pub nonce: String,
    pub ct: String,
}

/// Its version and size only.
impl std::fmt::Debug for Sealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sealed(v{}, {} bytes)", self.v, self.ct.len())
    }
}

impl Sealed {
    /// Its format, by `v` (none for any other `v`).
    pub fn format(&self) -> Option<Format> {
        Format::of_version(self.v)
    }

    /// Its ephemeral public key, decoded: fresh for every box and bound into its key, so it names
    /// the box whatever else a sender changes around it.
    pub fn epk_bytes(&self) -> Option<Vec<u8>> {
        let epk = B64.decode(&self.epk).ok()?;
        (epk.len() == self.format()?.public_len()).then_some(epk)
    }

    /// Its shape: a known `v`, an ephemeral key of that format's length, a 12-byte nonce, at least
    /// a tag, all base64url. Whether it opens only its recipient can tell.
    pub fn check_shape(&self, max_ct: usize) -> Result<Format, Error> {
        let b64 = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let f = self.format().ok_or(Error::Open)?;
        let ok = self.epk.len() == f.public_b64_len() && self.nonce.len() == 16 && (24..=max_ct).contains(&self.ct.len()) && b64(&self.epk) && b64(&self.nonce) && b64(&self.ct);
        if ok { Ok(f) } else { Err(Error::Open) }
    }
}

/// The format of a public key (base64url), checked: the right length, and a key that can be
/// sealed to (on P-256, a point on the curve; on X25519, not a low-order point). What [`seal`]
/// refuses, said before anything is read to seal. An X25519 key is [`Error::Fips`] in a FIPS build.
pub fn check_public(public: &str) -> Result<Format, Error> {
    let raw = B64.decode(public.trim()).map_err(|_| Error::NotAKey)?;
    match raw.len() {
        32 => v1::check(&raw).map(|()| Format::X25519),
        65 => p256::check(&raw).map(|()| Format::P256),
        _ => Err(Error::NotAKey),
    }
}

/// Seals `plain` to `public` (base64url) for `context`, in the format the key is.
pub fn seal(public: &str, context: &str, plain: &[u8]) -> Result<Sealed, Error> {
    let raw = B64.decode(public.trim()).map_err(|_| Error::NotAKey)?;
    match raw.len() {
        32 => v1::seal(&raw, context.as_bytes(), plain),
        65 => p256::seal(&raw, context.as_bytes(), plain),
        _ => Err(Error::NotAKey),
    }
}

/// A recipient's key pair: the 32-byte secret (an X25519 scalar, or a P-256 scalar big-endian) and
/// its public key. Wiped when dropped; its `Debug` shows the format and public key only.
#[derive(Clone)]
pub struct SecretKey {
    format: Format,
    secret: Zeroizing<[u8; 32]>,
    public: Vec<u8>,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretKey({}, {})", self.format.name(), self.public())
    }
}

impl SecretKey {
    /// A fresh key pair.
    pub fn generate(format: Format) -> Result<SecretKey, Error> {
        match format {
            Format::X25519 => v1::generate(),
            Format::P256 => p256::generate(),
        }
    }

    /// A key pair from its 32 secret bytes. A P-256 scalar must be in range.
    pub fn from_bytes(format: Format, secret: &[u8; 32]) -> Result<SecretKey, Error> {
        let public = match format {
            Format::X25519 => v1::public(secret)?,
            Format::P256 => p256::public(secret)?,
        };
        Ok(SecretKey { format, secret: Zeroizing::new(*secret), public })
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// The public key, base64url: what a sender seals to.
    pub fn public(&self) -> String {
        B64.encode(&self.public)
    }

    /// The secret bytes, to store (sealed) and give back to [`SecretKey::from_bytes`].
    pub fn secret_bytes(&self) -> &[u8; 32] {
        &self.secret
    }

    /// Opens a box sealed to this key for `context`, or [`Error::Open`] (another format, key or
    /// context, or a changed box). Never says more about why.
    pub fn open(&self, context: &str, b: &Sealed) -> Result<Zeroizing<Vec<u8>>, Error> {
        if b.format() != Some(self.format) {
            return Err(Error::Open);
        }
        let epk = b.epk_bytes().ok_or(Error::Open)?;
        let nonce: [u8; 12] = B64.decode(&b.nonce).ok().and_then(|n| n.try_into().ok()).ok_or(Error::Open)?;
        let ct = B64.decode(&b.ct).map_err(|_| Error::Open)?;
        if ct.len() < 16 {
            return Err(Error::Open);
        }
        match self.format {
            Format::X25519 => v1::open(&self.secret, &self.public, &epk, &nonce, ct, context.as_bytes()),
            Format::P256 => p256::open(&self.secret, &self.public, &epk, &nonce, ct, context.as_bytes()),
        }
    }
}

/// The salt both formats take: the ephemeral key, then the recipient's.
fn salt(epk: &[u8], recipient: &[u8]) -> Vec<u8> {
    [epk, recipient].concat()
}

fn sealed(format: Format, epk: &[u8], nonce: &[u8], ct: &[u8]) -> Sealed {
    Sealed { v: format.version(), epk: B64.encode(epk), nonce: B64.encode(nonce), ct: B64.encode(ct) }
}

/// `roll-seal-v2-p256` on aws-lc (its FIPS module in a FIPS build): ECDH P-256, HKDF-SHA256,
/// AES-256-GCM with a nonce the module makes.
mod p256 {
    use super::{Error, Format, SecretKey, Zeroizing, salt, sealed};
    use aws_lc_rs::aead::{AES_256_GCM, Aad, Nonce, RandomizedNonceKey};
    use aws_lc_rs::agreement::{self, ECDH_P256, PrivateKey, UnparsedPublicKey};
    use aws_lc_rs::encoding::{AsBigEndian, EcPrivateKeyBin};
    use aws_lc_rs::hkdf;

    struct Len32;

    impl hkdf::KeyType for Len32 {
        fn len(&self) -> usize {
            32
        }
    }

    fn aead(shared: &[u8], epk: &[u8], recipient: &[u8]) -> Result<RandomizedNonceKey, Error> {
        let mut okm = Zeroizing::new([0u8; 32]);
        let info = [Format::P256.name().as_bytes()];
        hkdf::Salt::new(hkdf::HKDF_SHA256, &salt(epk, recipient)).extract(shared).expand(&info, Len32).and_then(|o| o.fill(okm.as_mut())).map_err(|_| Error::Open)?;
        RandomizedNonceKey::new(&AES_256_GCM, okm.as_ref()).map_err(|_| Error::Open)
    }

    /// An uncompressed point on the curve (aws-lc checks it when it's used).
    pub(super) fn check(public: &[u8]) -> Result<(), Error> {
        let probe = PrivateKey::generate(&ECDH_P256).map_err(|_| Error::NotAKey)?;
        if public.first() != Some(&4) {
            return Err(Error::NotAKey);
        }
        agreement::agree(&probe, UnparsedPublicKey::new(&ECDH_P256, public), Error::NotAKey, |_| Ok(()))
    }

    pub(super) fn seal(recipient: &[u8], aad: &[u8], plain: &[u8]) -> Result<super::Sealed, Error> {
        if recipient.first() != Some(&4) {
            return Err(Error::NotAKey);
        }
        let esk = PrivateKey::generate(&ECDH_P256).map_err(|_| Error::NotAKey)?;
        let epk = esk.compute_public_key().map_err(|_| Error::NotAKey)?;
        let key = agreement::agree(&esk, UnparsedPublicKey::new(&ECDH_P256, recipient), Error::NotAKey, |shared| aead(shared, epk.as_ref(), recipient))?;
        let mut buf = plain.to_vec();
        let nonce = key.seal_in_place_append_tag(Aad::from(aad), &mut buf).map_err(|_| Error::NotAKey)?;
        Ok(sealed(Format::P256, epk.as_ref(), nonce.as_ref(), &buf))
    }

    pub(super) fn generate() -> Result<SecretKey, Error> {
        let k = PrivateKey::generate(&ECDH_P256).map_err(|_| Error::NotAKey)?;
        let bin: EcPrivateKeyBin<'static> = k.as_be_bytes().map_err(|_| Error::NotAKey)?;
        let secret: &[u8; 32] = bin.as_ref().try_into().map_err(|_| Error::NotAKey)?;
        SecretKey::from_bytes(Format::P256, secret)
    }

    fn private(secret: &[u8; 32]) -> Result<PrivateKey, Error> {
        PrivateKey::from_private_key(&ECDH_P256, secret).map_err(|_| Error::NotAKey)
    }

    pub(super) fn public(secret: &[u8; 32]) -> Result<Vec<u8>, Error> {
        Ok(private(secret)?.compute_public_key().map_err(|_| Error::NotAKey)?.as_ref().to_vec())
    }

    pub(super) fn open(secret: &[u8; 32], public: &[u8], epk: &[u8], nonce: &[u8; 12], mut ct: Vec<u8>, aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let k = private(secret).map_err(|_| Error::Open)?;
        let key = agreement::agree(&k, UnparsedPublicKey::new(&ECDH_P256, epk), Error::Open, |shared| aead(shared, epk, public))?;
        let n = key.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), &mut ct).map_err(|_| Error::Open)?.len();
        ct.truncate(n);
        Ok(Zeroizing::new(ct))
    }
}

/// `roll-seal-v1`: X25519 (curve25519-dalek), HKDF-SHA256 and AES-256-GCM (RustCrypto).
#[cfg(not(feature = "fips"))]
mod v1 {
    use super::{Error, Format, SecretKey, Zeroizing, salt, sealed};
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use curve25519_dalek::montgomery::MontgomeryPoint;

    fn cipher(shared: &[u8; 32], epk: &[u8], recipient: &[u8]) -> aes_gcm::Aes256Gcm {
        let mut okm = Zeroizing::new([0u8; 32]);
        hkdf::Hkdf::<sha2::Sha256>::new(Some(&salt(epk, recipient)), shared).expand(Format::X25519.name().as_bytes(), okm.as_mut()).expect("32 bytes is a valid HKDF length");
        aes_gcm::Aes256Gcm::new_from_slice(okm.as_ref()).expect("a 32-byte key")
    }

    fn point(raw: &[u8]) -> Result<MontgomeryPoint, Error> {
        raw.try_into().map(MontgomeryPoint).map_err(|_| Error::NotAKey)
    }

    fn random<const N: usize>() -> Zeroizing<[u8; N]> {
        let mut b = Zeroizing::new([0u8; N]);
        getrandom::fill(b.as_mut()).expect("system randomness");
        b
    }

    /// Not a low-order point: every clamped scalar is a multiple of the cofactor, so one times any
    /// scalar is zero.
    pub(super) fn check(public: &[u8]) -> Result<(), Error> {
        if point(public)?.mul_clamped([0x42; 32]).to_bytes().iter().all(|b| *b == 0) {
            return Err(Error::NotAKey);
        }
        Ok(())
    }

    pub(super) fn seal(recipient: &[u8], aad: &[u8], plain: &[u8]) -> Result<super::Sealed, Error> {
        let to = point(recipient)?;
        let esk = random::<32>();
        let epk = MontgomeryPoint::mul_base_clamped(*esk).to_bytes();
        let shared = Zeroizing::new(to.mul_clamped(*esk).to_bytes());
        // A low-order point gives an all-zero secret anyone could compute.
        if shared.iter().all(|b| *b == 0) {
            return Err(Error::NotAKey);
        }
        let nonce = random::<12>();
        let ct = cipher(&shared, &epk, recipient).encrypt(nonce.as_ref().into(), Payload { msg: plain, aad }).map_err(|_| Error::NotAKey)?;
        Ok(sealed(Format::X25519, &epk, nonce.as_ref(), &ct))
    }

    pub(super) fn generate() -> Result<SecretKey, Error> {
        SecretKey::from_bytes(Format::X25519, &random::<32>())
    }

    pub(super) fn public(secret: &[u8; 32]) -> Result<Vec<u8>, Error> {
        Ok(MontgomeryPoint::mul_base_clamped(*secret).to_bytes().to_vec())
    }

    pub(super) fn open(secret: &[u8; 32], public: &[u8], epk: &[u8], nonce: &[u8; 12], ct: Vec<u8>, aad: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let shared = Zeroizing::new(point(epk).map_err(|_| Error::Open)?.mul_clamped(*secret).to_bytes());
        if shared.iter().all(|b| *b == 0) {
            return Err(Error::Open);
        }
        cipher(&shared, epk, public).decrypt(nonce.into(), Payload { msg: &ct, aad }).map(Zeroizing::new).map_err(|_| Error::Open)
    }
}

/// A FIPS build has no X25519: every v1 key and box is refused, saying so.
#[cfg(feature = "fips")]
mod v1 {
    use super::{Error, SecretKey, Zeroizing};

    pub(super) fn check(_: &[u8]) -> Result<(), Error> {
        Err(Error::Fips)
    }

    pub(super) fn seal(_: &[u8], _: &[u8], _: &[u8]) -> Result<super::Sealed, Error> {
        Err(Error::Fips)
    }

    pub(super) fn generate() -> Result<SecretKey, Error> {
        Err(Error::Fips)
    }

    pub(super) fn public(_: &[u8; 32]) -> Result<Vec<u8>, Error> {
        Err(Error::Fips)
    }

    pub(super) fn open(_: &[u8; 32], _: &[u8], _: &[u8], _: &[u8; 12], _: Vec<u8>, _: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        Err(Error::Fips)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The secret key whose bytes are 1..32, the key of every client's vectors.
    fn vector_secret() -> [u8; 32] {
        std::array::from_fn(|i| i as u8 + 1)
    }

    /// The v2 vector `packages/secrets/test/seal.test.ts` sealed (and every client opens): values
    /// sealed by the TypeScript client to the P-256 key whose secret is bytes 1..32.
    fn v2_vector() -> (&'static str, Sealed) {
        let b: Sealed = serde_json::from_str(include_str!("../../../sdk/testdata/seal-v2-p256.json")).map(|v: serde_json::Value| serde_json::from_value(v["sealed"].clone()).unwrap()).unwrap();
        ("roll-secrets:v2:prj_fzuo337olof3:sdk-vector:/api:app:web", b)
    }

    #[test]
    fn a_p256_box_opens_only_with_its_key_and_context() {
        let k = SecretKey::generate(Format::P256).unwrap();
        assert_eq!(check_public(&k.public()), Ok(Format::P256));
        assert_eq!(k.public().len(), 87);
        let b = seal(&k.public(), "ctx", b"s3cret").unwrap();
        assert_eq!((b.v, b.epk.len(), b.nonce.len()), (2, 87, 16));
        assert_eq!(b.check_shape(1 << 20), Ok(Format::P256));
        assert_eq!(k.open("ctx", &b).unwrap().as_slice(), b"s3cret");
        assert_eq!(k.open("other", &b), Err(Error::Open));
        assert_eq!(SecretKey::generate(Format::P256).unwrap().open("ctx", &b), Err(Error::Open));
        // `v` is the format: a P-256 box called v1 doesn't open.
        assert_eq!(k.open("ctx", &Sealed { v: 1, ..b.clone() }), Err(Error::Open));
        // The same key back from its bytes.
        assert_eq!(SecretKey::from_bytes(Format::P256, k.secret_bytes()).unwrap().public(), k.public());
        // Not a point on the curve; a compressed one.
        let mut off = B64.decode(k.public()).unwrap();
        off[64] ^= 1;
        assert!(check_public(&B64.encode(&off)).is_err() && seal(&B64.encode(&off), "ctx", b"").is_err());
        assert!(check_public(&B64.encode(&off[..33])).is_err());
        assert!(!format!("{k:?}{b:?}").contains(&B64.encode(k.secret_bytes())));
    }

    #[test]
    fn the_typescript_clients_v2_vector_opens() {
        let (context, b) = v2_vector();
        let k = SecretKey::from_bytes(Format::P256, &vector_secret()).unwrap();
        assert_eq!(k.open(context, &b).unwrap().as_slice(), br#"{"DATABASE_URL":"postgres://app:hunter2@db/main"}"#);
        assert_eq!(k.open("roll-secrets:v2:prj_fzuo337olof3:sdk-vector:/:app:web", &b), Err(Error::Open));
    }

    #[cfg(not(feature = "fips"))]
    #[test]
    fn an_x25519_box_opens_only_with_its_key_and_context() {
        let k = SecretKey::from_bytes(Format::X25519, &vector_secret()).unwrap();
        // packages/secrets' v1 vector key.
        assert_eq!(k.public(), "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw");
        let b = seal(&k.public(), "ctx", b"s3cret").unwrap();
        assert_eq!((b.v, b.epk.len()), (1, 43));
        assert_eq!(k.open("ctx", &b).unwrap().as_slice(), b"s3cret");
        assert_eq!(k.open("other", &b), Err(Error::Open));
        assert_eq!(k.open("ctx", &Sealed { v: 2, ..b.clone() }), Err(Error::Open));
        // A short key, and a low-order point.
        let mut one = [0u8; 32];
        one[0] = 1;
        for bad in ["", "AAAA", &B64.encode([0u8; 32]), &B64.encode(one)] {
            assert!(check_public(bad).is_err() && seal(bad, "ctx", b"").is_err(), "{bad:?}");
        }
    }

    #[cfg(feature = "fips")]
    #[test]
    fn a_fips_build_refuses_x25519() {
        aws_lc_rs::try_fips_mode().expect("aws-lc's FIPS module");
        let public = "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw";
        assert_eq!(check_public(public), Err(Error::Fips));
        assert_eq!(seal(public, "ctx", b"s3cret"), Err(Error::Fips));
        assert_eq!(SecretKey::generate(Format::X25519).unwrap_err(), Error::Fips);
        assert_eq!(Format::default(), Format::P256);
        assert!(Error::Fips.to_string().contains("P-256"));
    }
}
