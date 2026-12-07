//! roll secrets' deployment key wrapped by an outside key service (docs/secrets.md, "Encryption":
//! the deployment key from AWS KMS, Google Cloud KMS, Azure Key Vault, Vault Transit or a PKCS#11
//! HSM): a node holds the key
//! encrypted by a key it can't read, and the service decrypts it once at startup. One [`Wrapper`] interface, one setting (and its `_PREVIOUS` and `_NEXT`, for
//! a rotation) per service, and exactly one service at a time ([`Chosen::from_env`]).
//!
//! AWS KMS's implementation is rolld's (it holds the AWS SDK); Google Cloud KMS's is [`gcp`] and
//! Azure Key Vault's (and Managed HSM's) [`azure`] and Vault's (and OpenBao's) Transit [`vault`],
//! raw HTTPS, so `roll secrets key wrap --gcp`, `--azure` and `--vault` make their settings without
//! gcloud, az or the vault CLI; a PKCS#11 HSM's is [`pkcs11`], through the vendor's module. The key shares
//! (`ROLL_SECRET_KEY_SEALED`) stay the recovery path whatever wraps the key.

use zeroize::Zeroizing;

pub mod azure;
pub mod gcp;
#[cfg(not(all(windows, target_arch = "aarch64")))]
pub mod pkcs11;
pub mod vault;

/// What a wrapped key is bound to: it unwraps only with the same context. AWS KMS takes it as
/// the encryption context, Google Cloud KMS and Managed HSM as additional authenticated data
/// ([`Context::text`]); a service with neither (Key Vault's `wrapkey`) binds it inside what it
/// wraps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Context<'a>(pub &'a [(&'a str, &'a str)]);

/// The deployment key's context, `roll=secrets`.
pub const DEPLOYMENT_KEY: Context<'static> = Context(&[("roll", "secrets")]);

impl Context<'_> {
    /// `k=v` pairs joined by `&`, in order: `roll=secrets`.
    pub fn text(&self) -> String {
        self.0.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
    }
}

/// The services that can wrap the deployment key, each with its own setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AwsKms,
    GcpKms,
    AzureKeyVault,
    VaultTransit,
    Pkcs11,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::AwsKms, Kind::GcpKms, Kind::AzureKeyVault, Kind::VaultTransit, Kind::Pkcs11];

    /// The environment variable holding the wrapped key.
    pub fn setting(self) -> &'static str {
        match self {
            Kind::AwsKms => "ROLL_SECRET_KEY_KMS",
            Kind::GcpKms => "ROLL_SECRET_KEY_GCP_KMS",
            Kind::AzureKeyVault => "ROLL_SECRET_KEY_AZURE_KV",
            Kind::VaultTransit => "ROLL_SECRET_KEY_VAULT_TRANSIT",
            Kind::Pkcs11 => "ROLL_SECRET_KEY_PKCS11",
        }
    }

    /// The previous key's, while a rotation finishes (docs/secrets.md, "Key rotation").
    pub fn previous_setting(self) -> &'static str {
        match self {
            Kind::AwsKms => "ROLL_SECRET_KEY_KMS_PREVIOUS",
            Kind::GcpKms => "ROLL_SECRET_KEY_GCP_KMS_PREVIOUS",
            Kind::AzureKeyVault => "ROLL_SECRET_KEY_AZURE_KV_PREVIOUS",
            Kind::VaultTransit => "ROLL_SECRET_KEY_VAULT_TRANSIT_PREVIOUS",
            Kind::Pkcs11 => "ROLL_SECRET_KEY_PKCS11_PREVIOUS",
        }
    }

    /// The next key's, while a fleet moves to it (docs/secrets.md, "Key rotation").
    pub fn next_setting(self) -> &'static str {
        match self {
            Kind::AwsKms => "ROLL_SECRET_KEY_KMS_NEXT",
            Kind::GcpKms => "ROLL_SECRET_KEY_GCP_KMS_NEXT",
            Kind::AzureKeyVault => "ROLL_SECRET_KEY_AZURE_KV_NEXT",
            Kind::VaultTransit => "ROLL_SECRET_KEY_VAULT_TRANSIT_NEXT",
            Kind::Pkcs11 => "ROLL_SECRET_KEY_PKCS11_NEXT",
        }
    }

    /// Its settings for the current, previous and next keys.
    fn slots(self) -> [&'static str; 3] {
        [self.setting(), self.previous_setting(), self.next_setting()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::AwsKms => "AWS KMS",
            Kind::GcpKms => "Google Cloud KMS",
            Kind::AzureKeyVault => "Azure Key Vault",
            Kind::VaultTransit => "Vault Transit",
            Kind::Pkcs11 => "a PKCS#11 HSM",
        }
    }

    /// Every wrapper's settings, previous and next ones included.
    pub fn settings() -> impl Iterator<Item = &'static str> {
        Kind::ALL.into_iter().flat_map(Kind::slots)
    }
}

/// An outside key service holding the deployment key. Errors name the service's own code, never
/// key material.
#[async_trait::async_trait]
pub trait Wrapper: Send + Sync {
    fn kind(&self) -> Kind;

    /// The key from a setting's value (as [`Wrapper::wrap`] made it), bound to `ctx`.
    async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String>;

    /// `key` wrapped by the service's key `target` (an AWS key id or ARN, a Google Cloud KMS
    /// `projects/…/cryptoKeys/…` name, an Azure key id `https://….vault.azure.net/keys/…`, a
    /// Transit key's URL `https://…/v1/transit/keys/…`, a PKCS#11 URI `pkcs11:token=…;object=…`),
    /// as
    /// the setting's value.
    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String>;
}

/// The deployment key's settings in the clear: the current key, the previous one and the next one.
pub const PLAIN: [&str; 3] = ["ROLL_SECRET_KEY", "ROLL_SECRET_KEY_PREVIOUS", "ROLL_SECRET_KEY_NEXT"];

/// One of the deployment key's three keys as set: in the clear, or wrapped by the chosen service.
enum Given {
    Plain(Zeroizing<String>),
    Wrapped(Zeroizing<String>),
}

/// The deployment key's settings as the environment gives them: each of the current, previous
/// and next keys from exactly one setting, in the clear ([`PLAIN`]) or wrapped by one service.
pub struct Chosen {
    /// The service any wrapped key is wrapped by.
    pub kind: Option<Kind>,
    keys: [Option<Given>; 3],
}

impl Chosen {
    /// The deployment key's settings, or none set. Refused, naming the settings, so none is ever
    /// ignored: two services' settings (a node takes its keys from one service at a time), one key
    /// set twice (`ROLL_SECRET_KEY` beside `ROLL_SECRET_KEY_KMS`, or `_PREVIOUS` beside
    /// `_KMS_PREVIOUS`), and a previous or next key without a current one. A previous or next key
    /// in the clear beside a wrapped current one is fine (moving onto a key service and a new key
    /// at once), and the other way round.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Option<Chosen>, String> {
        let env = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        let set: Vec<&str> = Kind::settings().filter(|s| env(s).is_some()).collect();
        let kinds: Vec<Kind> = Kind::ALL.into_iter().filter(|k| k.slots().iter().any(|s| set.contains(s))).collect();
        if let [a, b, ..] = kinds[..] {
            let name = |k: Kind| *set.iter().find(|s| k.slots().contains(s)).unwrap_or(&k.setting());
            return Err(format!(
                "{} and {} can't both be set: the deployment key is wrapped by one service at a time ({} or {}). To move it, wrap the same key with the new service and drop the old setting",
                name(a),
                name(b),
                a.label(),
                b.label()
            ));
        }
        let kind = kinds.first().copied();
        let mut keys: [Option<Given>; 3] = [None, None, None];
        for (i, plain) in PLAIN.into_iter().enumerate() {
            let wrapped = kind.map(|k| k.slots()[i]);
            keys[i] = match (env(plain), wrapped.and_then(|w| env(w).map(|v| (w, v)))) {
                (Some(_), Some((w, _))) => return Err(format!("{plain} and {w} can't both be set: each of the deployment key's keys comes from one setting, in the clear or wrapped")),
                (Some(v), None) => Some(Given::Plain(Zeroizing::new(v))),
                (None, Some((_, v))) => Some(Given::Wrapped(Zeroizing::new(v))),
                (None, None) => None,
            };
        }
        if keys[0].is_none() {
            let lone = PLAIN[1..].iter().chain(&set).find(|s| env(s).is_some());
            return match lone {
                Some(s) => Err(format!("{s} is set without a deployment key: set ROLL_SECRET_KEY or a key service's setting ({}) too", Kind::ALL.map(Kind::setting).join(", "))),
                None => Ok(None),
            };
        }
        Ok(Some(Chosen { kind, keys }))
    }

    /// The service the current key is wrapped by (none: it's in the clear).
    pub fn wrapped_current(&self) -> Option<Kind> {
        matches!(self.keys[0], Some(Given::Wrapped(_))).then_some(self.kind).flatten()
    }

    /// The deployment keys: each wrapped one unwrapped by `wrapper` (the chosen kind's; none is
    /// needed when every key is in the clear).
    pub async fn keys(&self, wrapper: Option<&dyn Wrapper>) -> Result<roll_keyring::DeploymentKeys, String> {
        let mut out: [Option<Zeroizing<String>>; 3] = [None, None, None];
        for (slot, given) in out.iter_mut().zip(&self.keys) {
            *slot = match given {
                None => None,
                Some(Given::Plain(k)) => Some(k.clone()),
                Some(Given::Wrapped(setting)) => {
                    let kind = self.kind.expect("a wrapped key has its service");
                    let w = wrapper.filter(|w| w.kind() == kind).ok_or_else(|| format!("{} can't be opened without {}", kind.setting(), kind.label()))?;
                    Some(w.unwrap(setting, DEPLOYMENT_KEY).await?)
                }
            };
        }
        let [current, previous, next] = out;
        roll_keyring::DeploymentKeys::new(current.expect("from_env checked it"), previous, next)
    }
}

/// An HTTP answer's body, at most `limit` bytes, in memory that's zeroized (it can hold a key).
async fn read_bounded(mut resp: reqwest::Response, limit: usize) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut out = Zeroizing::new(Vec::with_capacity(limit));
    while let Some(chunk) = resp.chunk().await.map_err(|_| "the answer broke off".to_string())? {
        if out.len() + chunk.len() > limit {
            return Err(format!("an answer over {limit} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Wraps by reversing the key behind its context, so a setting opens only with the same one.
    struct Fake;

    #[async_trait::async_trait]
    impl Wrapper for Fake {
        fn kind(&self) -> Kind {
            Kind::GcpKms
        }
        async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String> {
            let (target, rest) = setting.split_once(':').ok_or("no target")?;
            match rest.strip_prefix(&format!("{}|", ctx.text())) {
                Some(_) if target == "revoked" => Err("fake: 403 PERMISSION_DENIED".into()),
                Some(k) => Ok(Zeroizing::new(k.chars().rev().collect())),
                None => Err("fake: 400 INVALID_ARGUMENT".into()),
            }
        }
        async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
            Ok(format!("{target}:{}|{}", ctx.text(), key.chars().rev().collect::<String>()))
        }
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[tokio::test]
    async fn one_wrapper_opens_the_keys_and_nothing_set_is_ignored() {
        let key = "fake-deployment-key-0123456789abcdef";
        let old = "fake-previous-key-0123456789abcdef0";
        let next = "fake-next-key-0123456789abcdef0123";
        let setting = Fake.wrap("k1", key, DEPLOYMENT_KEY).await.unwrap();
        assert!(!setting.contains(key));
        let previous = Fake.wrap("k0", old, DEPLOYMENT_KEY).await.unwrap();
        let opened = |env_: &[(&str, &str)]| {
            let chosen = Chosen::from_env(env(env_)).unwrap().unwrap();
            async move { chosen.keys(Some(&Fake)).await.map(|k| (k.current().to_string(), k.previous().map(String::from), k.next().map(String::from))) }
        };
        let some = |s: &str| Some(s.to_string());

        let chosen = Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", &setting)])).unwrap().unwrap();
        assert_eq!(chosen.kind, Some(Kind::GcpKms));
        assert_eq!(opened(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &previous)]).await.unwrap(), (key.into(), some(old), None));
        // A previous or next key in the clear beside a wrapped one, and the other way round.
        assert_eq!(opened(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_PREVIOUS", old), ("ROLL_SECRET_KEY_NEXT", next)]).await.unwrap(), (key.into(), some(old), some(next)));
        assert_eq!(opened(&[("ROLL_SECRET_KEY", key), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &previous)]).await.unwrap(), (key.into(), some(old), None));
        // Every key in the clear needs no service.
        let plain = Chosen::from_env(env(&[("ROLL_SECRET_KEY", key), ("ROLL_SECRET_KEY_NEXT", next)])).unwrap().unwrap();
        assert_eq!(plain.kind, None);
        assert_eq!(plain.keys(None).await.unwrap().next(), Some(next));

        // The context binds it: a setting wrapped for something else doesn't open as the key.
        let other = Fake.wrap("k1", key, Context(&[("roll", "apps")])).await.unwrap();
        assert_eq!(opened(&[("ROLL_SECRET_KEY_GCP_KMS", &other)]).await.unwrap_err(), "fake: 400 INVALID_ARGUMENT");
        // The service's refusal of the previous key fails the start too.
        let revoked = Fake.wrap("revoked", old, DEPLOYMENT_KEY).await.unwrap();
        assert_eq!(opened(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &revoked)]).await.unwrap_err(), "fake: 403 PERMISSION_DENIED");
        // Only the chosen service's wrapper opens its setting.
        let aws = Chosen::from_env(env(&[("ROLL_SECRET_KEY_KMS", "AQID")])).unwrap().unwrap();
        assert_eq!(aws.kind, Some(Kind::AwsKms));
        assert!(aws.keys(Some(&Fake)).await.is_err());

        // Refused by name: two services (a previous one of another service too), one key set twice,
        // a previous or next key with no current one.
        let refused = |env_: &[(&str, &str)]| Chosen::from_env(env(env_)).err().unwrap();
        let e = refused(&[("ROLL_SECRET_KEY_KMS", "AQID"), ("ROLL_SECRET_KEY_GCP_KMS", &setting)]);
        assert!(e.starts_with("ROLL_SECRET_KEY_KMS and ROLL_SECRET_KEY_GCP_KMS can't both be set"), "{e}");
        let e = refused(&[("ROLL_SECRET_KEY_KMS_PREVIOUS", "AQID"), ("ROLL_SECRET_KEY_GCP_KMS", &setting)]);
        assert!(e.starts_with("ROLL_SECRET_KEY_KMS_PREVIOUS and ROLL_SECRET_KEY_GCP_KMS can't both be set"), "{e}");
        let e = refused(&[("ROLL_SECRET_KEY", key), ("ROLL_SECRET_KEY_GCP_KMS", &setting)]);
        assert!(e.starts_with("ROLL_SECRET_KEY and ROLL_SECRET_KEY_GCP_KMS can't both be set"), "{e}");
        let e = refused(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_PREVIOUS", old), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &previous)]);
        assert!(e.starts_with("ROLL_SECRET_KEY_PREVIOUS and ROLL_SECRET_KEY_GCP_KMS_PREVIOUS can't both be set"), "{e}");
        let e = refused(&[("ROLL_SECRET_KEY_KMS_PREVIOUS", "AQID")]);
        assert!(e.starts_with("ROLL_SECRET_KEY_KMS_PREVIOUS is set without a deployment key"), "{e}");
        let e = refused(&[("ROLL_SECRET_KEY_NEXT", next)]);
        assert!(e.starts_with("ROLL_SECRET_KEY_NEXT is set without a deployment key"), "{e}");
        // None, or blank: no key from the environment.
        assert!(Chosen::from_env(env(&[])).unwrap().is_none());
        assert!(Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", "  ")])).unwrap().is_none());
    }
}
