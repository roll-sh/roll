//! Azure Key Vault and Managed HSM (docs/secrets.md, "The deployment key from Azure Key Vault"),
//! over raw HTTPS.
//!
//! - **Key Vault** (`https://<vault>.vault.azure.net/keys/<name>`, an RSA key): `wrapkey` and
//!   `unwrapkey` with RSA-OAEP-256. They take no associated data, so the context is sealed inside
//!   what's wrapped (`roll=secrets`, a NUL, then the key) and checked on unwrap: a key wrapped for
//!   anything else doesn't open as the deployment key.
//! - **Managed HSM** (`https://<hsm>.managedhsm.azure.net/keys/<name>`, an AES-256 key):
//!   `encrypt` and `decrypt` with A256GCM, the context as `aad`.
//!
//! The setting is `<key id with its version>:<payload>`: the wrapped key in base64url, or on a
//! Managed HSM `<iv>.<tag>.<ciphertext>`, each base64url (neither has a `:`). Key ids are only
//! Azure's own vault and HSM domains, so the bearer token never goes anywhere else.
//!
//! Credentials are Azure's standard ones: a service principal (`AZURE_TENANT_ID`,
//! `AZURE_CLIENT_ID` and `AZURE_CLIENT_SECRET`, `AZURE_CLIENT_CERTIFICATE_PATH` or, on AKS with
//! workload identity, `AZURE_FEDERATED_TOKEN_FILE`), else the managed identity (App Service and
//! Container Apps' `IDENTITY_ENDPOINT`, else IMDS; `AZURE_CLIENT_ID` picks a user-assigned one).

use crate::{Context, Kind, Wrapper, read_bounded};
use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde_json::{Value as Json, json};
use std::time::Duration;
use zeroize::Zeroizing;

pub const AUTHORITY: &str = "https://login.microsoftonline.com";
pub const IMDS: &str = "http://169.254.169.254";
const API_VERSION: &str = "7.4";
/// Azure's answers are small; anything bigger isn't one.
const MAX_ANSWER: usize = 64 << 10;
/// Key Vault's and Managed HSM's domains, per cloud: a key id anywhere else is refused.
const VAULTS: [&str; 3] = ["vault.azure.net", "vault.azure.cn", "vault.usgovcloudapi.net"];
const HSMS: [&str; 3] = ["managedhsm.azure.net", "managedhsm.azure.cn", "managedhsm.usgovcloudapi.net"];
/// base64url as Azure writes it (no padding), read with or without it.
const B64: GeneralPurpose = GeneralPurpose::new(&base64::alphabet::URL_SAFE, GeneralPurposeConfig::new().with_encode_padding(false).with_decode_padding_mode(DecodePaddingMode::Indifferent));

/// Where the client goes: Azure's own, or fakes in tests.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// Microsoft Entra ID (`AZURE_AUTHORITY_HOST` for another cloud).
    pub authority: String,
    pub imds: String,
    /// Where vault calls go instead of the key id's own host: a fake in tests.
    pub vault: Option<String>,
}

impl Default for Endpoints {
    fn default() -> Endpoints {
        Endpoints { authority: AUTHORITY.into(), imds: IMDS.into(), vault: None }
    }
}

enum Credentials {
    Secret { tenant: String, client: String, secret: Zeroizing<String> },
    /// The certificate (DER, for its thumbprints) and its RSA key (PKCS#8, else PKCS#1).
    Certificate { tenant: String, client: String, cert: Vec<u8>, key: Zeroizing<Vec<u8>>, pkcs8: bool },
    /// A token the platform writes to a file and refreshes (AKS workload identity).
    Federated { tenant: String, client: String, file: String },
    /// App Service and Container Apps' endpoint and header, else IMDS; `client`: a user-assigned
    /// identity.
    Managed { client: Option<String>, endpoint: Option<(String, Zeroizing<String>)> },
}

pub struct AzureKeyVault {
    http: reqwest::Client,
    at: Endpoints,
    credentials: Credentials,
}

/// A key id: `https://<vault>.<domain>/keys/<name>[/<version>]`.
struct KeyId<'a> {
    host: &'a str,
    domain: &'static str,
    name: &'a str,
    version: Option<&'a str>,
}

impl KeyId<'_> {
    fn hsm(&self) -> bool {
        HSMS.contains(&self.domain)
    }

    /// What its tokens are for: `https://vault.azure.net`, `https://managedhsm.azure.net`.
    fn resource(&self) -> String {
        format!("https://{}", self.domain)
    }
}

impl AzureKeyVault {
    /// Azure's standard credentials, as the module's doc says.
    pub fn from_env() -> Result<AzureKeyVault, String> {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mut at = Endpoints::default();
        if let Some(a) = env("AZURE_AUTHORITY_HOST") {
            at.authority = a.trim_end_matches('/').to_string();
        }
        let client = env("AZURE_CLIENT_ID");
        let managed = |client: Option<String>| Credentials::Managed { client, endpoint: env("IDENTITY_ENDPOINT").zip(env("IDENTITY_HEADER").map(Zeroizing::new)) };
        let credentials = match (env("AZURE_TENANT_ID"), client.clone()) {
            (Some(tenant), Some(client)) => {
                if let Some(secret) = env("AZURE_CLIENT_SECRET") {
                    Credentials::Secret { tenant, client, secret: Zeroizing::new(secret) }
                } else if let Some(path) = env("AZURE_CLIENT_CERTIFICATE_PATH") {
                    let pem = Zeroizing::new(std::fs::read_to_string(&path).map_err(|e| format!("reading AZURE_CLIENT_CERTIFICATE_PATH ({path}): {e}"))?);
                    certificate(tenant, client, &pem)?
                } else if let Some(file) = env("AZURE_FEDERATED_TOKEN_FILE") {
                    Credentials::Federated { tenant, client, file }
                } else {
                    managed(Some(client))
                }
            }
            _ => managed(client),
        };
        AzureKeyVault::new(credentials, at)
    }

    fn new(credentials: Credentials, at: Endpoints) -> Result<AzureKeyVault, String> {
        match &credentials {
            Credentials::Secret { tenant, client, .. } | Credentials::Certificate { tenant, client, .. } | Credentials::Federated { tenant, client, .. } => {
                if !ident(tenant) || !ident(client) {
                    return Err("AZURE_TENANT_ID and AZURE_CLIENT_ID are ids (a GUID, or the tenant's domain)".into());
                }
            }
            Credentials::Managed { client, .. } => {
                if client.as_deref().is_some_and(|c| !ident(c)) {
                    return Err("AZURE_CLIENT_ID is a managed identity's client id (a GUID)".into());
                }
            }
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            // The bearer token goes only where it was sent.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Azure Key Vault's HTTP client: {e}"))?;
        Ok(AzureKeyVault { http, at, credentials })
    }

    /// An access token for `resource` (Key Vault's or Managed HSM's).
    async fn token(&self, resource: &str) -> Result<Zeroizing<String>, String> {
        let scope = format!("{resource}/.default");
        let entra = |tenant: &str, form: Zeroizing<String>| {
            let url = format!("{}/{tenant}/oauth2/v2.0/token", self.at.authority.trim_end_matches('/'));
            ("Microsoft Entra ID", self.http.post(url).header("content-type", "application/x-www-form-urlencoded").body(form.to_string()))
        };
        const ASSERTION: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";
        let (who, req) = match &self.credentials {
            Credentials::Secret { tenant, client, secret } => entra(tenant, form(&[("grant_type", "client_credentials"), ("client_id", client), ("client_secret", secret), ("scope", &scope)])),
            Credentials::Certificate { tenant, client, cert, key, pkcs8 } => {
                let audience = format!("{}/{tenant}/oauth2/v2.0/token", self.at.authority.trim_end_matches('/'));
                let assertion = client_assertion(client, cert, key, *pkcs8, &audience)?;
                entra(tenant, form(&[("grant_type", "client_credentials"), ("client_id", client), ("client_assertion_type", ASSERTION), ("client_assertion", &assertion), ("scope", &scope)]))
            }
            Credentials::Federated { tenant, client, file } => {
                // Read at every use: the platform refreshes it.
                let token = Zeroizing::new(std::fs::read_to_string(file).map_err(|e| format!("reading AZURE_FEDERATED_TOKEN_FILE ({file}): {e}"))?);
                entra(tenant, form(&[("grant_type", "client_credentials"), ("client_id", client), ("client_assertion_type", ASSERTION), ("client_assertion", token.trim()), ("scope", &scope)]))
            }
            Credentials::Managed { client, endpoint } => {
                let client = client.as_deref().map(|c| format!("&client_id={}", urlencoding::encode(c))).unwrap_or_default();
                match endpoint {
                    Some((url, header)) => {
                        let url = format!("{url}?api-version=2019-08-01&resource={}{client}", urlencoding::encode(resource));
                        ("the managed identity endpoint (IDENTITY_ENDPOINT)", self.http.get(url).header("x-identity-header", header.as_str()))
                    }
                    None => {
                        let url = format!("{}/metadata/identity/oauth2/token?api-version=2018-02-01&resource={}{client}", self.at.imds, urlencoding::encode(resource));
                        ("the instance metadata service", self.http.get(url).header("metadata", "true"))
                    }
                }
            }
        };
        let resp = req.send().await.map_err(|e| match self.credentials {
            Credentials::Managed { .. } => format!("{who}: {} (off Azure, set AZURE_TENANT_ID, AZURE_CLIENT_ID and AZURE_CLIENT_SECRET or AZURE_CLIENT_CERTIFICATE_PATH)", no_answer(&e)),
            _ => format!("{who}: {}", no_answer(&e)),
        })?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(|e| format!("{who}: {e}"))?;
        if !status.is_success() {
            return Err(format!("{who} refused: {} {}", status.as_u16(), code(&body)));
        }
        #[derive(serde::Deserialize)]
        struct Token {
            access_token: String,
        }
        let t: Token = serde_json::from_slice(&body).map_err(|_| format!("{who}: an answer without an access_token"))?;
        Ok(Zeroizing::new(t.access_token))
    }

    /// `POST <key>/<op>`; `what` says what failed ("wrap", "unwrap").
    async fn call(&self, key: &KeyId<'_>, op: &str, body: Json, what: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let failed = |e: String| format!("Azure Key Vault couldn't {what} the deployment key: {e}");
        let token = self.token(&key.resource()).await.map_err(failed)?;
        let base = self.at.vault.clone().unwrap_or_else(|| format!("https://{}", key.host));
        let version = key.version.map(|v| format!("/{v}")).unwrap_or_default();
        let url = format!("{base}/keys/{}{version}/{op}?api-version={API_VERSION}", key.name);
        let resp = self.http.post(url).bearer_auth(token.as_str()).json(&body).send().await.map_err(|e| failed(no_answer(&e).to_string()))?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(failed)?;
        if !status.is_success() {
            return Err(failed(format!("{} {}", status.as_u16(), code(&body))));
        }
        Ok(body)
    }
}

#[async_trait::async_trait]
impl Wrapper for AzureKeyVault {
    fn kind(&self) -> Kind {
        Kind::AzureKeyVault
    }

    async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String> {
        let (key, payload) = parse_setting(setting)?;
        let aad = ctx.text();
        let (op, body) = match key.hsm() {
            true => {
                let [iv, tag, value] = <[&str; 3]>::try_from(payload.split('.').collect::<Vec<_>>()).map_err(|_| bad_setting())?;
                ("decrypt", json!({ "alg": "A256GCM", "value": value, "iv": iv, "tag": tag, "aad": B64.encode(&aad) }))
            }
            false => ("unwrapkey", json!({ "alg": "RSA-OAEP-256", "value": payload })),
        };
        let answer = self.call(&key, op, body, "unwrap").await?;
        #[derive(serde::Deserialize)]
        struct Opened {
            value: String,
        }
        let o: Opened = serde_json::from_slice(&answer).map_err(|_| "Azure Key Vault answered without a value".to_string())?;
        let o = Zeroizing::new(o.value);
        let plain = Zeroizing::new(B64.decode(o.as_bytes()).map_err(|_| "Azure Key Vault's value isn't base64url".to_string())?);
        let key = match key.hsm() {
            true => &plain[..],
            // Key Vault's wrap took no context: it's sealed in front of the key.
            false => plain.strip_prefix(format!("{aad}\0").as_bytes()).ok_or_else(|| format!("Azure Key Vault opened it, but it wasn't wrapped for {aad}: not the deployment key"))?,
        };
        String::from_utf8(key.to_vec()).map(Zeroizing::new).map_err(|_| "the Azure Key Vault-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
        let id = parse_key_id(target.trim())?;
        let (op, body) = match id.hsm() {
            true => ("encrypt", json!({ "alg": "A256GCM", "value": B64.encode(key), "aad": B64.encode(ctx.text()) })),
            false => {
                let sealed = Zeroizing::new(format!("{}\0{key}", ctx.text()));
                ("wrapkey", json!({ "alg": "RSA-OAEP-256", "value": B64.encode(sealed.as_bytes()) }))
            }
        };
        let answer = self.call(&id, op, body, "wrap").await?;
        let v: Json = serde_json::from_slice(&answer).map_err(|_| "Azure Key Vault answered without a wrapped key".to_string())?;
        // The id of the version that wrapped it: unwrapping needs that one.
        let kid = v["kid"].as_str().unwrap_or_default();
        match parse_key_id(kid) {
            Ok(k) if k.host == id.host && k.name == id.name && k.version.is_some() && id.version.is_none_or(|v| k.version == Some(v)) => {}
            _ => return Err("Azure Key Vault answered with another key's id".into()),
        }
        let piece = |f: &str| v[f].as_str().filter(|s| !s.is_empty() && B64.decode(s).is_ok()).ok_or_else(|| format!("Azure Key Vault answered without its {f}"));
        let payload = match id.hsm() {
            true => format!("{}.{}.{}", piece("iv")?, piece("tag")?, piece("value")?),
            false => piece("value")?.to_string(),
        };
        Ok(format!("{kid}:{payload}"))
    }
}

/// `https://<vault>.vault.azure.net/keys/<name>[/<version>]`, or a Managed HSM's
/// `https://<hsm>.managedhsm.azure.net/keys/…` (and their Azure China and US Government clouds').
pub fn check_key_id(id: &str) -> Result<(), String> {
    parse_key_id(id).map(drop)
}

fn parse_key_id(id: &str) -> Result<KeyId<'_>, String> {
    let bad = || "an Azure key is https://<vault>.vault.azure.net/keys/<name>[/<version>], or a Managed HSM's https://<hsm>.managedhsm.azure.net/keys/<name>[/<version>]".to_string();
    let mut parts = id.strip_prefix("https://").ok_or_else(bad)?.trim_end_matches('/').split('/');
    let host = parts.next().unwrap_or_default();
    let (vault, domain) = host.split_once('.').ok_or_else(bad)?;
    let domain = VAULTS.into_iter().chain(HSMS).find(|d| *d == domain).ok_or_else(bad)?;
    let label = |s: &str, max: usize| !s.is_empty() && s.len() <= max && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !label(vault, 24) || parts.next() != Some("keys") {
        return Err(bad());
    }
    let name = parts.next().filter(|n| label(n, 127)).ok_or_else(bad)?;
    let version = parts.next();
    if version.is_some_and(|v| v.is_empty() || v.len() > 64 || !v.chars().all(|c| c.is_ascii_alphanumeric())) || parts.next().is_some() {
        return Err(bad());
    }
    Ok(KeyId { host, domain, name, version })
}

fn bad_setting() -> String {
    format!("{} (or its _PREVIOUS) is <key id with its version>:<wrapped key>, as `roll secrets key wrap --azure` prints it", Kind::AzureKeyVault.setting())
}

/// A setting's key (with its version) and payload.
fn parse_setting(setting: &str) -> Result<(KeyId<'_>, &str), String> {
    let (kid, payload) = setting.trim().rsplit_once(':').ok_or_else(bad_setting)?;
    let key = parse_key_id(kid).map_err(|_| bad_setting())?;
    let pieces = if key.hsm() { 3 } else { 1 };
    if key.version.is_none() || payload.split('.').count() != pieces || payload.split('.').any(|p| p.is_empty() || B64.decode(p).is_err()) {
        return Err(bad_setting());
    }
    Ok((key, payload))
}

/// A tenant or client id: a GUID, or a tenant's domain.
fn ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

/// A form body (it can hold a secret).
fn form(pairs: &[(&str, &str)]) -> Zeroizing<String> {
    Zeroizing::new(pairs.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&"))
}

/// A service principal's certificate from a PEM file: the certificate (DER) and its RSA key
/// (PKCS#8, else PKCS#1). Errors never quote it.
fn certificate(tenant: String, client: String, pem: &str) -> Result<Credentials, String> {
    let block = |label: &str| -> Option<Zeroizing<Vec<u8>>> {
        let begin = format!("-----BEGIN {label}-----");
        let start = pem.find(&begin)? + begin.len();
        let end = pem[start..].find(&format!("-----END {label}-----"))? + start;
        let b64 = Zeroizing::new(pem[start..end].split_whitespace().collect::<String>());
        base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).ok().map(Zeroizing::new)
    };
    let cert = block("CERTIFICATE").ok_or("AZURE_CLIENT_CERTIFICATE_PATH has no certificate (PEM, with its private key)")?.to_vec();
    let (key, pkcs8) = match (block("PRIVATE KEY"), block("RSA PRIVATE KEY")) {
        (Some(k), _) => (k, true),
        (None, Some(k)) => (k, false),
        _ => return Err("AZURE_CLIENT_CERTIFICATE_PATH has no private key (PEM, beside the certificate)".into()),
    };
    rsa_pair(&key, pkcs8)?;
    Ok(Credentials::Certificate { tenant, client, cert, key, pkcs8 })
}

fn rsa_pair(key: &[u8], pkcs8: bool) -> Result<roll_crypto::ring::signature::RsaKeyPair, String> {
    let pair = if pkcs8 { roll_crypto::ring::signature::RsaKeyPair::from_pkcs8(key) } else { roll_crypto::ring::signature::RsaKeyPair::from_der(key) };
    pair.map_err(|_| "the certificate's private key isn't an RSA key".to_string())
}

/// A certificate's client assertion for `audience` (the token endpoint): RS256, naming the
/// certificate by its thumbprints.
fn client_assertion(client: &str, cert: &[u8], key: &[u8], pkcs8: bool, audience: &str) -> Result<String, String> {
    use roll_crypto::ring::rand::SecureRandom as _;
    let pair = rsa_pair(key, pkcs8)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "the clock is before 1970".to_string())?.as_secs();
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let mut jti = [0u8; 16];
    rng.fill(&mut jti).map_err(|_| "no randomness".to_string())?;
    let sha1 = roll_crypto::legacy::sha1(roll_crypto::legacy::Use::Fingerprint, cert);
    let sha256 = roll_crypto::ring::digest::digest(&roll_crypto::ring::digest::SHA256, cert);
    let header = json!({ "alg": "RS256", "typ": "JWT", "x5t": B64.encode(sha1), "x5t#S256": B64.encode(sha256) });
    let claims = json!({ "aud": audience, "iss": client, "sub": client, "jti": B64.encode(jti), "nbf": now, "iat": now, "exp": now + 600 });
    let signing = format!("{}.{}", B64.encode(header.to_string()), B64.encode(claims.to_string()));
    let mut sig = vec![0; roll_crypto::ring::rsa_modulus_len(&pair)];
    pair.sign(&roll_crypto::ring::signature::RSA_PKCS1_SHA256, &rng, signing.as_bytes(), &mut sig).map_err(|_| "signing the token request failed".to_string())?;
    Ok(format!("{signing}.{}", B64.encode(sig)))
}

/// Azure's code from an error answer: Key Vault's `error.code` and its `innererror`
/// (`Forbidden (ForbiddenByRbac)`), or Entra ID's `error` and first `error_codes`
/// (`invalid_client (AADSTS7000215)`). Only codes, never the message.
fn code(body: &[u8]) -> String {
    let v: Json = serde_json::from_slice(body).unwrap_or_default();
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect::<String>();
    let inner = v["error"]["innererror"]["code"].as_str().map(clean).or_else(|| v["error_codes"][0].as_u64().map(|n| format!("AADSTS{n}")));
    let outer = v["error"]["code"].as_str().or(v["error"].as_str()).map(clean).unwrap_or_default();
    match inner {
        Some(i) => format!("{outer} ({i})"),
        None => outer,
    }
}

fn no_answer(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "no answer (timed out)"
    } else if e.is_connect() {
        "no answer (couldn't connect)"
    } else {
        "no answer"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<String>>>;
    const VERSION: &str = "0123456789abcdef0123456789abcdef";

    /// Entra ID's token endpoint for one service principal, and a vault: `wrapkey`/`unwrapkey`
    /// (a fake "RSA" that returns what it was given), `encrypt`/`decrypt` (a fake GCM whose tag is
    /// the aad), 403 for the key `revoked`, and a token only for its own resource.
    async fn fake() -> (String, Seen) {
        let seen = Seen::default();
        async fn token(State(seen): State<Seen>, Path(tenant): Path<String>, body: String) -> (StatusCode, String) {
            let form: HashMap<String, String> = body.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), urlencoding::decode(v).unwrap().into_owned())).collect();
            let scope = form.get("scope").cloned().unwrap_or_default();
            seen.lock().unwrap().push(format!("token {tenant} {scope}"));
            match (form.get("client_id").map(String::as_str), form.get("client_secret").map(String::as_str)) {
                (Some("fake-client"), Some("fake-secret")) => (StatusCode::OK, json!({ "token_type": "Bearer", "expires_in": 3599, "access_token": format!("fake-token for {scope}") }).to_string()),
                _ => (StatusCode::UNAUTHORIZED, json!({ "error": "invalid_client", "error_description": "fake", "error_codes": [7000215] }).to_string()),
            }
        }
        async fn vault(State(seen): State<Seen>, Path(call): Path<String>, Query(q): Query<HashMap<String, String>>, headers: HeaderMap, body: String) -> (StatusCode, String) {
            seen.lock().unwrap().push(format!("vault {call}"));
            let deny = |s: StatusCode, code: &str, inner: &str| (s, json!({ "error": { "code": code, "message": "fake refusal", "innererror": { "code": inner } } }).to_string());
            let v: Json = serde_json::from_str(&body).unwrap_or_default();
            let (key, op) = call.rsplit_once('/').unwrap();
            let name = key.split('/').next().unwrap();
            let resource = if op == "encrypt" || op == "decrypt" { "https://managedhsm.azure.net/.default" } else { "https://vault.azure.net/.default" };
            if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(&format!("Bearer fake-token for {resource}")) || q.get("api-version").map(String::as_str) != Some(API_VERSION) {
                return deny(StatusCode::UNAUTHORIZED, "Unauthorized", "AKV10000");
            }
            let host = if resource.contains("managedhsm") { "roll-fake.managedhsm.azure.net" } else { "roll-fake.vault.azure.net" };
            let kid = format!("https://{host}/keys/{name}/{VERSION}");
            let field = |f: &str| v[f].as_str().unwrap_or_default().to_string();
            match op {
                _ if name == "revoked" => deny(StatusCode::FORBIDDEN, "Forbidden", "ForbiddenByRbac"),
                "wrapkey" | "unwrapkey" if field("alg") == "RSA-OAEP-256" => (StatusCode::OK, json!({ "kid": kid, "value": field("value") }).to_string()),
                "encrypt" if field("alg") == "A256GCM" => (StatusCode::OK, json!({ "kid": kid, "value": field("value"), "iv": "ZmFrZS1pdg", "tag": field("aad") }).to_string()),
                "decrypt" if field("tag") == field("aad") => (StatusCode::OK, json!({ "kid": kid, "value": field("value") }).to_string()),
                _ => deny(StatusCode::BAD_REQUEST, "BadParameter", "InvalidTag"),
            }
        }
        let app = axum::Router::new().route("/{tenant}/oauth2/v2.0/token", post(token)).route("/keys/{*call}", post(vault)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    #[tokio::test]
    async fn a_service_principal_wraps_and_unwraps_the_key_on_key_vault_and_managed_hsm() {
        let (base, seen) = fake().await;
        let at = Endpoints { authority: base.clone(), imds: "http://127.0.0.1:9".into(), vault: Some(base.clone()) };
        let principal = |secret: &str| Credentials::Secret { tenant: "fake-tenant".into(), client: "fake-client".into(), secret: Zeroizing::new(secret.into()) };
        let azure = AzureKeyVault::new(principal("fake-secret"), at.clone()).unwrap();
        let key = "fake-deployment-key-0123456789abcdef";

        // Key Vault: the context is sealed inside what's wrapped, and the setting names the version.
        let target = "https://roll-fake.vault.azure.net/keys/deployment";
        let setting = azure.wrap(target, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(setting.starts_with(&format!("{target}/{VERSION}:")) && !setting.contains(key), "{setting}");
        let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_AZURE_KV").then(|| setting.clone())).unwrap().unwrap();
        assert_eq!(chosen.keys(Some(&azure)).await.unwrap().current(), key);
        let other = azure.wrap(target, key, Context(&[("roll", "apps")])).await.unwrap();
        assert_eq!(azure.unwrap(&other, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Azure Key Vault opened it, but it wasn't wrapped for roll=secrets: not the deployment key");

        // Managed HSM: AES-GCM with the context as aad.
        let hsm = "https://roll-fake.managedhsm.azure.net/keys/deployment";
        let sealed = azure.wrap(hsm, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(sealed.starts_with(&format!("{hsm}/{VERSION}:")) && sealed.split(':').next_back().unwrap().split('.').count() == 3, "{sealed}");
        assert_eq!(azure.unwrap(&sealed, crate::DEPLOYMENT_KEY).await.unwrap().as_str(), key);
        let e = azure.unwrap(&sealed, Context(&[("roll", "apps")])).await.unwrap_err();
        assert_eq!(e, "Azure Key Vault couldn't unwrap the deployment key: 400 BadParameter (InvalidTag)");

        // Each call asked Entra ID for its own resource's token.
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls[..2], ["token fake-tenant https://vault.azure.net/.default".to_string(), "vault deployment/wrapkey".into()]);
        assert!(calls.contains(&format!("vault deployment/{VERSION}/decrypt")) && calls.contains(&"token fake-tenant https://managedhsm.azure.net/.default".to_string()), "{calls:?}");

        // Refusals name Azure's codes, never the wrapped key; malformed settings make no call.
        let revoked = setting.replace("/keys/deployment/", "/keys/revoked/");
        assert_eq!(azure.unwrap(&revoked, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Azure Key Vault couldn't unwrap the deployment key: 403 Forbidden (ForbiddenByRbac)");
        let wrong = AzureKeyVault::new(principal("not-it"), at).unwrap();
        assert_eq!(wrong.unwrap(&setting, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Azure Key Vault couldn't unwrap the deployment key: Microsoft Entra ID refused: 401 invalid_client (AADSTS7000215)");
        let n = seen.lock().unwrap().len();
        for bad in [target.to_string(), format!("{target}:AQID"), format!("https://roll-fake.vault.example.com/keys/deployment/{VERSION}:AQID"), format!("{hsm}/{VERSION}:AQID")] {
            assert!(azure.unwrap(&bad, crate::DEPLOYMENT_KEY).await.unwrap_err().contains("<key id with its version>"), "{bad}");
        }
        assert_eq!(seen.lock().unwrap().len(), n);
    }
}
