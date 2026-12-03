//! roll secrets' deployment key wrapped by an outside key service (docs/secrets.md, "Encryption":
//! the deployment key from AWS KMS, Google Cloud KMS, Azure Key Vault, Vault Transit or a PKCS#11
//! HSM): a node holds the key
//! encrypted by a key it can't read, and the service decrypts it once at startup. One [`Wrapper`] interface, one setting (and its `_PREVIOUS`, for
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

    pub fn label(self) -> &'static str {
        match self {
            Kind::AwsKms => "AWS KMS",
            Kind::GcpKms => "Google Cloud KMS",
            Kind::AzureKeyVault => "Azure Key Vault",
            Kind::VaultTransit => "Vault Transit",
            Kind::Pkcs11 => "a PKCS#11 HSM",
        }
    }

    /// Every wrapper's settings, previous ones included.
    pub fn settings() -> impl Iterator<Item = &'static str> {
        Kind::ALL.into_iter().flat_map(|k| [k.setting(), k.previous_setting()])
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

/// The wrapper the environment chose, with its settings' values.
pub struct Chosen {
    pub kind: Kind,
    current: Zeroizing<String>,
    previous: Option<Zeroizing<String>>,
}

impl Chosen {
    /// Which wrapper holds the deployment key: the one whose setting is set, or none. Settings of
    /// two wrappers (a `_PREVIOUS` too) are an error that says why: a node takes its key from one
    /// service at a time. A `_PREVIOUS` alone chooses nothing.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Result<Option<Chosen>, String> {
        let env = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        let set: Vec<&str> = Kind::settings().filter(|s| env(s).is_some()).collect();
        let kinds: Vec<Kind> = Kind::ALL.into_iter().filter(|k| set.contains(&k.setting()) || set.contains(&k.previous_setting())).collect();
        if let [a, b, ..] = kinds[..] {
            let name = |k: Kind| *set.iter().find(|s| **s == k.setting() || **s == k.previous_setting()).unwrap_or(&k.setting());
            return Err(format!(
                "{} and {} can't both be set: the deployment key is wrapped by one service at a time ({} or {}). To move it, wrap the same key with the new service and drop the old setting",
                name(a),
                name(b),
                a.label(),
                b.label()
            ));
        }
        let Some(&kind) = kinds.first() else { return Ok(None) };
        let Some(current) = env(kind.setting()) else { return Ok(None) };
        Ok(Some(Chosen { kind, current: Zeroizing::new(current), previous: env(kind.previous_setting()).map(Zeroizing::new) }))
    }

    /// The deployment key and, while a rotation finishes, the previous one, from `wrapper` (the
    /// chosen kind's).
    pub async fn unwrap(&self, wrapper: &dyn Wrapper) -> Result<(Zeroizing<String>, Option<Zeroizing<String>>), String> {
        if wrapper.kind() != self.kind {
            return Err(format!("{} can't open {}", wrapper.kind().label(), self.kind.setting()));
        }
        let key = wrapper.unwrap(&self.current, DEPLOYMENT_KEY).await?;
        let previous = match &self.previous {
            Some(p) => Some(wrapper.unwrap(p, DEPLOYMENT_KEY).await?),
            None => None,
        };
        Ok((key, previous))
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
    async fn one_wrapper_opens_the_key_and_the_previous_one_and_two_are_refused() {
        let key = "fake-deployment-key-0123456789abcdef";
        let old = "fake-previous-key-0123456789abcdef0";
        let setting = Fake.wrap("k1", key, DEPLOYMENT_KEY).await.unwrap();
        assert!(!setting.contains(key));
        let previous = Fake.wrap("k0", old, DEPLOYMENT_KEY).await.unwrap();

        let chosen = Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &previous)])).unwrap().unwrap();
        assert_eq!(chosen.kind, Kind::GcpKms);
        let (k, p) = chosen.unwrap(&Fake).await.unwrap();
        assert_eq!((k.as_str(), p.as_deref().map(String::as_str)), (key, Some(old)));

        // The context binds it: a setting wrapped for something else doesn't open as the key.
        let other = Fake.wrap("k1", key, Context(&[("roll", "apps")])).await.unwrap();
        let chosen = Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", &other)])).unwrap().unwrap();
        assert_eq!(chosen.unwrap(&Fake).await.unwrap_err(), "fake: 400 INVALID_ARGUMENT");
        // The service's refusal of the previous key fails the start too.
        let revoked = Fake.wrap("revoked", old, DEPLOYMENT_KEY).await.unwrap();
        let chosen = Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", &setting), ("ROLL_SECRET_KEY_GCP_KMS_PREVIOUS", &revoked)])).unwrap().unwrap();
        assert_eq!(chosen.unwrap(&Fake).await.unwrap_err(), "fake: 403 PERMISSION_DENIED");
        // Only the chosen service's wrapper opens its setting.
        let aws = Chosen::from_env(env(&[("ROLL_SECRET_KEY_KMS", "AQID")])).unwrap().unwrap();
        assert_eq!(aws.kind, Kind::AwsKms);
        assert!(aws.unwrap(&Fake).await.is_err());

        // Two wrappers, a previous one of another service too, are refused by name.
        let e = Chosen::from_env(env(&[("ROLL_SECRET_KEY_KMS", "AQID"), ("ROLL_SECRET_KEY_GCP_KMS", &setting)])).err().unwrap();
        assert!(e.starts_with("ROLL_SECRET_KEY_KMS and ROLL_SECRET_KEY_GCP_KMS can't both be set"), "{e}");
        let e = Chosen::from_env(env(&[("ROLL_SECRET_KEY_KMS_PREVIOUS", "AQID"), ("ROLL_SECRET_KEY_GCP_KMS", &setting)])).err().unwrap();
        assert!(e.starts_with("ROLL_SECRET_KEY_KMS_PREVIOUS and ROLL_SECRET_KEY_GCP_KMS can't both be set"), "{e}");
        // None, or blank, or a previous one alone: no wrapper (as before).
        assert!(Chosen::from_env(env(&[])).unwrap().is_none());
        assert!(Chosen::from_env(env(&[("ROLL_SECRET_KEY_GCP_KMS", "  ")])).unwrap().is_none());
        assert!(Chosen::from_env(env(&[("ROLL_SECRET_KEY_KMS_PREVIOUS", "AQID")])).unwrap().is_none());
    }
}
