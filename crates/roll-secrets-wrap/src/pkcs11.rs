//! A PKCS#11 token (docs/secrets.md, "The deployment key from a PKCS#11 HSM"): AWS CloudHSM,
//! Thales Luna, YubiHSM 2, SoftHSM. The vendor's module is loaded at run time from
//! `ROLL_PKCS11_MODULE` (nothing PKCS#11 is linked at build time), and the user logs in with
//! `ROLL_PKCS11_PIN` (or `ROLL_PKCS11_PIN_FILE`).
//!
//! The key is named by an RFC 7512 URI, `pkcs11:token=<token label>;object=<key label>`:
//! - **an AES key** (a secret key): `CKM_AES_GCM`, a 96-bit IV and a 128-bit tag, with the context
//!   as the additional authenticated data. The setting's payload is `aes-gcm:<iv>.<ciphertext>`.
//! - **an RSA key pair**: `CKM_RSA_PKCS_OAEP` with SHA-256, the public key to wrap and the private
//!   key to unwrap. OAEP takes no associated data, so the context is sealed in front of the key
//!   (`roll=secrets`, a NUL, the key) and checked on unwrap. The payload is `rsa-oaep:<ciphertext>`;
//!   a token whose OAEP knows only SHA-1 (SoftHSM 2.6) refuses SHA-256's parameters, and then wrap
//!   uses SHA-1 and says so in the payload, `rsa-oaep-sha1:`. A FIPS build (docs/secrets.md, "A FIPS
//!   build") never does: it refuses to wrap there, and refuses an `rsa-oaep-sha1:` setting.
//!
//! The setting is `<URI>#<payload>`, each part base64. A PIN in the URI isn't read: it would put the
//! PIN in the setting.

use crate::{Context, Kind, Wrapper};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cryptoki::context::{CInitializeArgs, CInitializeFlags, Pkcs11 as Module};
use cryptoki::error::{Error as CkError, RvError};
use cryptoki::mechanism::rsa::{PkcsMgfType, PkcsOaepParams, PkcsOaepSource};
use cryptoki::mechanism::{Mechanism, MechanismType, aead::GcmParams};
use cryptoki::object::{Attribute, KeyType, ObjectClass, ObjectHandle};
use cryptoki::session::{Session, UserType};
use cryptoki::types::AuthPin;
use zeroize::Zeroizing;

pub struct Pkcs11 {
    module: Module,
    pin: Zeroizing<String>,
}

/// A key's RFC 7512 URI: its token's label and its own.
struct KeyUri {
    token: String,
    object: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mech {
    AesGcm,
    /// OAEP with SHA-256, or SHA-1 (`true`).
    RsaOaep { sha1: bool },
}

impl Mech {
    fn name(self) -> &'static str {
        match self {
            Mech::AesGcm => "aes-gcm",
            Mech::RsaOaep { sha1: false } => "rsa-oaep",
            Mech::RsaOaep { sha1: true } => "rsa-oaep-sha1",
        }
    }

    fn parse(s: &str) -> Option<Mech> {
        [Mech::AesGcm, Mech::RsaOaep { sha1: false }, Mech::RsaOaep { sha1: true }].into_iter().find(|m| m.name() == s)
    }

    /// Whether this build may use it: a FIPS build doesn't do OAEP with SHA-1.
    fn usable(self) -> Result<Mech, String> {
        match self {
            Mech::RsaOaep { sha1: true } if roll_tls::FIPS => Err("it's wrapped with RSA-OAEP and SHA-1 (rsa-oaep-sha1), which a FIPS build doesn't use: wrap the key again with an AES key, or an RSA key on a token whose OAEP does SHA-256".into()),
            m => Ok(m),
        }
    }
}

impl Pkcs11 {
    /// `ROLL_PKCS11_MODULE` and `ROLL_PKCS11_PIN` (or `ROLL_PKCS11_PIN_FILE`).
    pub fn from_env() -> Result<Pkcs11, String> {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let module = env("ROLL_PKCS11_MODULE").ok_or("ROLL_PKCS11_MODULE names the HSM vendor's PKCS#11 module (a .so, .dylib or .dll)")?;
        let pin = match (env("ROLL_PKCS11_PIN"), env("ROLL_PKCS11_PIN_FILE")) {
            (Some(p), _) => Zeroizing::new(p),
            (None, Some(f)) => Zeroizing::new(std::fs::read_to_string(&f).map_err(|e| format!("reading ROLL_PKCS11_PIN_FILE ({f}): {e}"))?.trim().to_string()),
            (None, None) => return Err("the PKCS#11 token's user PIN is ROLL_PKCS11_PIN or ROLL_PKCS11_PIN_FILE".into()),
        };
        Pkcs11::new(&module, pin)
    }

    pub fn new(module: &str, pin: Zeroizing<String>) -> Result<Pkcs11, String> {
        let m = Module::new(module).map_err(|e| format!("loading the PKCS#11 module {module}: {}", rv(&e)))?;
        match m.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK)) {
            Ok(()) | Err(CkError::Pkcs11(RvError::CryptokiAlreadyInitialized, _)) => {}
            Err(e) => return Err(format!("the PKCS#11 module {module} didn't start: {}", rv(&e))),
        }
        Ok(Pkcs11 { module: m, pin })
    }

    /// A logged-in session on the token labelled `token`.
    fn session(&self, token: &str) -> Result<Session, String> {
        let slots = self.module.get_slots_with_token().map_err(|e| rv(&e))?;
        let mut found = None;
        for slot in slots {
            if self.module.get_token_info(slot).map_err(|e| rv(&e))?.label().trim_end() == token {
                if found.is_some() {
                    return Err(format!("two PKCS#11 tokens are labelled {token}"));
                }
                found = Some(slot);
            }
        }
        let slot = found.ok_or_else(|| format!("no PKCS#11 token is labelled {token}"))?;
        let session = self.module.open_ro_session(slot).map_err(|e| rv(&e))?;
        match session.login(UserType::User, Some(&AuthPin::from(self.pin.as_str()))) {
            Ok(()) | Err(CkError::Pkcs11(RvError::UserAlreadyLoggedIn, _)) => Ok(session),
            Err(e) => Err(format!("logging in to {token}: {}", rv(&e))),
        }
    }

    /// The one key of `class` labelled `object`; `None` if there's none.
    fn key(session: &Session, object: &str, class: ObjectClass, key_type: KeyType) -> Result<Option<ObjectHandle>, String> {
        let template = [Attribute::Class(class), Attribute::KeyType(key_type), Attribute::Label(object.as_bytes().to_vec())];
        match session.find_objects(&template).map_err(|e| rv(&e))?[..] {
            [] => Ok(None),
            [k] => Ok(Some(k)),
            _ => Err(format!("two PKCS#11 keys are labelled {object}")),
        }
    }

    fn wrap_now(&self, uri: &KeyUri, key: &str, aad: &str) -> Result<String, String> {
        let s = self.session(&uri.token)?;
        if let Some(k) = Pkcs11::key(&s, &uri.object, ObjectClass::SECRET_KEY, KeyType::AES)? {
            let mut iv = [0u8; 12];
            roll_crypto::ring::rand::SecureRandom::fill(&roll_crypto::ring::rand::SystemRandom::new(), &mut iv).map_err(|_| "no randomness".to_string())?;
            let ct = {
                // Some HSMs (CloudHSM) write their own IV into the buffer: it's read back after.
                let params = GcmParams::new(&mut iv, aad.as_bytes(), 128.into()).map_err(|e| rv(&e))?;
                s.encrypt(&Mechanism::AesGcm(params), k, key.as_bytes()).map_err(|e| rv(&e))?
            };
            return Ok(format!("aes-gcm:{}.{}", STANDARD.encode(iv), STANDARD.encode(ct)));
        }
        if let Some(k) = Pkcs11::key(&s, &uri.object, ObjectClass::PUBLIC_KEY, KeyType::RSA)? {
            let sealed = Zeroizing::new(format!("{aad}\0{key}"));
            let mut mech = Mech::RsaOaep { sha1: false };
            let ct = match s.encrypt(&oaep(false), k, sealed.as_bytes()) {
                // The token's OAEP knows only SHA-1: an ordinary build uses it, a FIPS build says so.
                Err(CkError::Pkcs11(RvError::ArgumentsBad | RvError::MechanismParamInvalid, _)) if roll_tls::FIPS => {
                    return Err(format!("the token {} refuses RSA-OAEP with SHA-256 (its OAEP knows only SHA-1), and a FIPS build won't use SHA-1: use an AES key, or a token whose OAEP does SHA-256", uri.token));
                }
                Err(CkError::Pkcs11(RvError::ArgumentsBad | RvError::MechanismParamInvalid, _)) => {
                    mech = Mech::RsaOaep { sha1: true };
                    s.encrypt(&oaep(true), k, sealed.as_bytes())
                }
                r => r,
            }
            .map_err(|e| rv(&e))?;
            return Ok(format!("{}:{}", mech.name(), STANDARD.encode(ct)));
        }
        Err(format!("the token {} has no AES key or RSA public key labelled {}", uri.token, uri.object))
    }

    fn unwrap_now(&self, uri: &KeyUri, mech: Mech, payload: &str, aad: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let s = self.session(&uri.token)?;
        let (class, key_type) = match mech {
            Mech::AesGcm => (ObjectClass::SECRET_KEY, KeyType::AES),
            Mech::RsaOaep { .. } => (ObjectClass::PRIVATE_KEY, KeyType::RSA),
        };
        let what = if mech == Mech::AesGcm { "AES key" } else { "RSA private key" };
        let k = Pkcs11::key(&s, &uri.object, class, key_type)?.ok_or_else(|| format!("the token {} has no {what} labelled {}", uri.token, uri.object))?;
        let plain = match mech {
            Mech::AesGcm => {
                let (iv, ct) = payload.split_once('.').ok_or_else(bad_setting)?;
                let mut iv = STANDARD.decode(iv).map_err(|_| bad_setting())?;
                let ct = STANDARD.decode(ct).map_err(|_| bad_setting())?;
                let params = GcmParams::new(&mut iv, aad.as_bytes(), 128.into()).map_err(|e| rv(&e))?;
                Zeroizing::new(s.decrypt(&Mechanism::AesGcm(params), k, &ct).map_err(|e| rv(&e))?)
            }
            Mech::RsaOaep { sha1 } => {
                let ct = STANDARD.decode(payload).map_err(|_| bad_setting())?;
                let plain = Zeroizing::new(s.decrypt(&oaep(sha1), k, &ct).map_err(|e| rv(&e))?);
                let key = plain.strip_prefix(format!("{aad}\0").as_bytes()).ok_or_else(|| format!("the PKCS#11 token opened it, but it wasn't wrapped for {aad}: not the deployment key"))?;
                Zeroizing::new(key.to_vec())
            }
        };
        Ok(plain)
    }
}

#[async_trait::async_trait]
impl Wrapper for Pkcs11 {
    fn kind(&self) -> Kind {
        Kind::Pkcs11
    }

    // PKCS#11 calls block; they run once, at startup or from the CLI.
    async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String> {
        let (uri, rest) = setting.trim().split_once('#').ok_or_else(bad_setting)?;
        let uri = parse_uri(uri).map_err(|_| bad_setting())?;
        let (mech, payload) = rest.split_once(':').and_then(|(m, p)| Some((Mech::parse(m)?, p))).ok_or_else(bad_setting)?;
        let mech = mech.usable().map_err(|e| format!("{} can't be unwrapped: {e}", Kind::Pkcs11.setting()))?;
        let plain = self.unwrap_now(&uri, mech, payload, &ctx.text()).map_err(|e| format!("the PKCS#11 token couldn't unwrap the deployment key ({}): {e}", mech.name()))?;
        String::from_utf8(plain.to_vec()).map(Zeroizing::new).map_err(|_| "the PKCS#11-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
        let target = target.trim();
        let uri = parse_uri(target)?;
        let payload = self.wrap_now(&uri, key, &ctx.text()).map_err(|e| format!("the PKCS#11 token couldn't wrap the deployment key: {e}"))?;
        Ok(format!("{target}#{payload}"))
    }
}

/// `pkcs11:token=<token label>;object=<key label>` (RFC 7512, percent-encoded values).
pub fn check_uri(uri: &str) -> Result<(), String> {
    parse_uri(uri).map(drop)
}

fn parse_uri(uri: &str) -> Result<KeyUri, String> {
    let bad = || "a PKCS#11 key is pkcs11:token=<token label>;object=<key label> (RFC 7512)".to_string();
    let path = uri.strip_prefix("pkcs11:").ok_or_else(bad)?;
    if path.contains(['?', '#']) {
        return Err("the PKCS#11 URI takes no query: the PIN is ROLL_PKCS11_PIN, the module ROLL_PKCS11_MODULE".into());
    }
    let (mut token, mut object) = (None, None);
    for attr in path.split(';') {
        let (k, v) = attr.split_once('=').ok_or_else(bad)?;
        let v = urlencoding::decode(v).map_err(|_| bad())?.into_owned();
        if v.is_empty() || v.len() > 64 || v.chars().any(char::is_control) {
            return Err(bad());
        }
        match k {
            "token" if token.is_none() => token = Some(v),
            "object" if object.is_none() => object = Some(v),
            _ => return Err(bad()),
        }
    }
    Ok(KeyUri { token: token.ok_or_else(bad)?, object: object.ok_or_else(bad)? })
}

fn bad_setting() -> String {
    format!("{} (or its _PREVIOUS) is pkcs11:token=…;object=…#<aes-gcm:…, rsa-oaep:… or rsa-oaep-sha1:…>, as `roll secrets key wrap --pkcs11` prints it", Kind::Pkcs11.setting())
}

fn oaep(sha1: bool) -> Mechanism<'static> {
    let params = match sha1 {
        false => PkcsOaepParams::new(MechanismType::SHA256, PkcsMgfType::MGF1_SHA256, PkcsOaepSource::empty()),
        true => PkcsOaepParams::new(MechanismType::SHA1, PkcsMgfType::MGF1_SHA1, PkcsOaepSource::empty()),
    };
    Mechanism::RsaPkcsOaep(params)
}

/// A PKCS#11 error as its function and return value (`C_Decrypt: EncryptedDataInvalid`).
fn rv(e: &CkError) -> String {
    match e {
        CkError::Pkcs11(rv, f) => format!("C_{f:?}: {rv:?}"),
        e => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fips_build_refuses_sha1_oaep() {
        assert_eq!(Mech::RsaOaep { sha1: true }.usable().is_err(), roll_tls::FIPS);
        assert!(Mech::RsaOaep { sha1: false }.usable().is_ok() && Mech::AesGcm.usable().is_ok());
    }

    /// A real token: SoftHSM in Docker (`pnpm test:secrets --docker` sets ROLL_TEST_PKCS11_MODULE
    /// and makes the token `roll` with the user PIN 1234). Without it the test says so and passes.
    #[tokio::test]
    async fn an_hsm_wraps_and_unwraps_the_key_with_aes_gcm_and_rsa_oaep() {
        let Ok(module) = std::env::var("ROLL_TEST_PKCS11_MODULE") else {
            eprintln!("skipped: no ROLL_TEST_PKCS11_MODULE (pnpm test:secrets --docker runs it on SoftHSM)");
            return;
        };
        let hsm = Pkcs11::new(&module, Zeroizing::new("1234".into())).unwrap();
        // The keys, made on the token: never extractable.
        let s = hsm.session("roll").unwrap();
        let rw = hsm.module.open_rw_session(s.get_session_info().unwrap().slot_id()).unwrap();
        let label = |l: &str| Attribute::Label(l.as_bytes().to_vec());
        let common = [Attribute::Token(true), Attribute::Sensitive(true), Attribute::Extractable(false)];
        rw.generate_key(&Mechanism::AesKeyGen, &[&common[..], &[label("deployment-aes"), Attribute::ValueLen(32.into()), Attribute::Encrypt(true), Attribute::Decrypt(true)]].concat()).unwrap();
        rw.generate_key_pair(
            &Mechanism::RsaPkcsKeyPairGen,
            &[Attribute::Token(true), label("deployment-rsa"), Attribute::ModulusBits(2048.into()), Attribute::PublicExponent(vec![1, 0, 1]), Attribute::Encrypt(true)],
            &[&common[..], &[label("deployment-rsa"), Attribute::Decrypt(true), Attribute::Private(true)]].concat(),
        )
        .unwrap();
        let key = "fake-deployment-key-0123456789abcdef";

        for (object, mech) in [("deployment-aes", "aes-gcm"), ("deployment-rsa", "rsa-oaep")] {
            let target = format!("pkcs11:token=roll;object={object}");
            let setting = hsm.wrap(&target, key, crate::DEPLOYMENT_KEY).await.unwrap();
            // (SoftHSM's OAEP is SHA-1's: rsa-oaep-sha1.)
            assert!(setting.starts_with(&format!("{target}#{mech}")) && !setting.contains(key), "{setting}");
            let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_PKCS11").then(|| setting.clone())).unwrap().unwrap();
            assert_eq!(chosen.keys(Some(&hsm)).await.unwrap().current(), key, "{mech}");
            // The context binds: as GCM's associated data (tokens differ on the code they answer:
            // SoftHSM's is GeneralError), or sealed in front of the key for OAEP.
            let e = hsm.unwrap(&setting, Context(&[("roll", "apps")])).await.unwrap_err();
            let want = if mech == "aes-gcm" { "C_Decrypt: " } else { "it wasn't wrapped for roll=apps" };
            assert!(e.starts_with(&format!("the PKCS#11 token couldn't unwrap the deployment key ({mech}")) && e.contains(want), "{e}");
        }
        // A key that isn't there, or a PIN in the URI, is refused by name.
        let e = hsm.wrap("pkcs11:token=roll;object=missing", key, crate::DEPLOYMENT_KEY).await.unwrap_err();
        assert!(e.ends_with("the token roll has no AES key or RSA public key labelled missing"), "{e}");
        assert!(check_uri("pkcs11:token=roll;object=x?pin-value=1234").unwrap_err().contains("takes no query"));
    }
}
