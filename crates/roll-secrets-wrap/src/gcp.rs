//! Google Cloud KMS (docs/secrets.md, "The deployment key from Google Cloud KMS"): `cryptoKeys.encrypt`
//! and `cryptoKeys.decrypt` over raw HTTPS, the context as `additionalAuthenticatedData`.
//!
//! The setting is `<key name>:<base64 ciphertext>`, the key name
//! `projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>` (no `:` follows a project id's, and
//! base64 has none). Credentials come from Google's standard sources: `GOOGLE_APPLICATION_CREDENTIALS`
//! naming a service account's JSON key (an RS256 assertion exchanged at Google's token endpoint,
//! never the one the file names), else the metadata server on GCE/GKE (workload identity).

use crate::{Context, Kind, Wrapper, read_bounded};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value as Json, json};
use std::time::Duration;
use zeroize::Zeroizing;

pub const KMS: &str = "https://cloudkms.googleapis.com";
pub const TOKEN: &str = "https://oauth2.googleapis.com/token";
pub const METADATA: &str = "http://metadata.google.internal";
const SCOPE: &str = "https://www.googleapis.com/auth/cloudkms";
/// Google's answers are small; anything bigger isn't one.
const MAX_ANSWER: usize = 64 << 10;

/// Where the client goes: Google's own, or a fake in tests.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub kms: String,
    pub token: String,
    pub metadata: String,
}

impl Default for Endpoints {
    fn default() -> Endpoints {
        Endpoints { kms: KMS.into(), token: TOKEN.into(), metadata: METADATA.into() }
    }
}

enum Credentials {
    /// A service account's email and its RSA key (PKCS#8 DER).
    ServiceAccount { email: String, der: Zeroizing<Vec<u8>> },
    Metadata,
}

pub struct GcpKms {
    http: reqwest::Client,
    at: Endpoints,
    credentials: Credentials,
}

impl GcpKms {
    /// Google's standard credentials: `GOOGLE_APPLICATION_CREDENTIALS` (a service account's key
    /// file), else the metadata server (`GCE_METADATA_HOST`, else metadata.google.internal).
    pub fn from_env() -> Result<GcpKms, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let key = match env("GOOGLE_APPLICATION_CREDENTIALS") {
            Some(path) => Some(Zeroizing::new(std::fs::read_to_string(path.trim()).map_err(|e| format!("reading GOOGLE_APPLICATION_CREDENTIALS ({}): {e}", path.trim()))?)),
            None => None,
        };
        let mut at = Endpoints::default();
        if let Some(host) = env("GCE_METADATA_HOST") {
            at.metadata = format!("http://{}", host.trim());
        }
        GcpKms::new(key.as_deref().map(String::as_str), at)
    }

    /// With a service account's JSON key, else the metadata server's token.
    pub fn new(service_account: Option<&str>, at: Endpoints) -> Result<GcpKms, String> {
        let credentials = match service_account {
            Some(file) => service_account_key(file)?,
            None => Credentials::Metadata,
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            // The bearer token goes only where it was sent.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Google Cloud KMS's HTTP client: {e}"))?;
        Ok(GcpKms { http, at, credentials })
    }

    /// An access token for Cloud KMS.
    async fn token(&self) -> Result<Zeroizing<String>, String> {
        let (who, req) = match &self.credentials {
            Credentials::ServiceAccount { email, der } => {
                let form = format!("grant_type={}&assertion={}", "urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer", assertion(email, der, &self.at.token)?);
                ("Google's token endpoint", self.http.post(&self.at.token).header("content-type", "application/x-www-form-urlencoded").body(form))
            }
            Credentials::Metadata => {
                let url = format!("{}/computeMetadata/v1/instance/service-accounts/default/token", self.at.metadata);
                ("the metadata server", self.http.get(url).header("metadata-flavor", "Google"))
            }
        };
        let resp = req.send().await.map_err(|e| match self.credentials {
            Credentials::Metadata => format!("{who}: {} (off GCE/GKE, set GOOGLE_APPLICATION_CREDENTIALS to a service account's key file)", no_answer(&e)),
            Credentials::ServiceAccount { .. } => format!("{who}: {}", no_answer(&e)),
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

    /// `POST /v1/<key>:<verb>`; `what` says what failed ("decrypt", "encrypt").
    async fn call(&self, key: &str, verb: &str, body: Json, what: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let failed = |e: String| format!("Google Cloud KMS couldn't {what} the deployment key: {e}");
        let token = self.token().await.map_err(failed)?;
        let resp = self.http.post(format!("{}/v1/{key}:{verb}", self.at.kms)).bearer_auth(token.as_str()).json(&body).send().await.map_err(|e| failed(no_answer(&e)))?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(failed)?;
        if !status.is_success() {
            return Err(failed(format!("{} {}", status.as_u16(), code(&body))));
        }
        Ok(body)
    }
}

#[async_trait::async_trait]
impl Wrapper for GcpKms {
    fn kind(&self) -> Kind {
        Kind::GcpKms
    }

    async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String> {
        let (key, ciphertext) = parse_setting(setting)?;
        let body = json!({ "ciphertext": ciphertext, "additionalAuthenticatedData": STANDARD.encode(ctx.text()) });
        let answer = self.call(key, "decrypt", body, "decrypt").await?;
        #[derive(serde::Deserialize)]
        struct Decrypted {
            plaintext: String,
        }
        let d: Decrypted = serde_json::from_slice(&answer).map_err(|_| "Google Cloud KMS answered without a plaintext".to_string())?;
        let d = Zeroizing::new(d.plaintext);
        let mut plain = Zeroizing::new(STANDARD.decode(d.as_bytes()).map_err(|_| "Google Cloud KMS's plaintext isn't base64".to_string())?);
        String::from_utf8(std::mem::take(&mut *plain)).map(Zeroizing::new).map_err(|_| "the Google Cloud KMS-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
        check_key_name(target)?;
        let body = json!({ "plaintext": STANDARD.encode(key), "additionalAuthenticatedData": STANDARD.encode(ctx.text()) });
        let answer = self.call(target, "encrypt", body, "encrypt").await?;
        let v: Json = serde_json::from_slice(&answer).map_err(|_| "Google Cloud KMS answered without a ciphertext".to_string())?;
        let ciphertext = v["ciphertext"].as_str().filter(|c| STANDARD.decode(c).is_ok()).ok_or("Google Cloud KMS answered without a ciphertext")?;
        Ok(format!("{target}:{ciphertext}"))
    }
}

/// `projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>`: a key, not one of its versions.
pub fn check_key_name(name: &str) -> Result<(), String> {
    let parts: Vec<&str> = name.split('/').collect();
    let words = [(0, "projects"), (2, "locations"), (4, "keyRings"), (6, "cryptoKeys")];
    let id = |s: &str| !s.is_empty() && s.len() <= 255 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:".contains(c));
    if parts.len() == 8 && words.iter().all(|(i, w)| parts[*i] == *w) && [1, 3, 5, 7].iter().all(|i| id(parts[*i])) {
        return Ok(());
    }
    Err("a Google Cloud KMS key is projects/<project>/locations/<location>/keyRings/<ring>/cryptoKeys/<key>".into())
}

/// A setting's key name and base64 ciphertext.
fn parse_setting(setting: &str) -> Result<(&str, &str), String> {
    let bad = || format!("{} (or its _PREVIOUS) is <key name>:<base64 ciphertext>, as `roll secrets key wrap --gcp` prints it", Kind::GcpKms.setting());
    let (key, ciphertext) = setting.trim().rsplit_once(':').ok_or_else(bad)?;
    check_key_name(key).map_err(|_| bad())?;
    if ciphertext.is_empty() || STANDARD.decode(ciphertext).is_err() {
        return Err(bad());
    }
    Ok((key, ciphertext))
}

/// A service account's key file: its email and RSA key. Errors never quote the file.
fn service_account_key(file: &str) -> Result<Credentials, String> {
    let v: Json = serde_json::from_str(file).map_err(|_| "GOOGLE_APPLICATION_CREDENTIALS isn't a JSON key file".to_string())?;
    match v["type"].as_str() {
        Some("service_account") => {}
        other => {
            return Err(format!(
                "GOOGLE_APPLICATION_CREDENTIALS holds a{} credential: roll reads a service account's key, or (with it unset) the metadata server's on GCE/GKE",
                other.map(|t| format!(" {}", t.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect::<String>())).unwrap_or_else(|| "n untyped".into())
            ));
        }
    }
    let email = v["client_email"].as_str().filter(|e| !e.is_empty()).ok_or("the service account's key has no client_email")?.to_string();
    let pem = Zeroizing::new(v["private_key"].as_str().unwrap_or_default().lines().filter(|l| !l.starts_with("-----")).collect::<String>());
    let der = Zeroizing::new(STANDARD.decode(pem.trim()).map_err(|_| "the service account's private_key isn't PEM".to_string())?);
    ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| "the service account's private_key isn't an RSA PKCS#8 key".to_string())?;
    Ok(Credentials::ServiceAccount { email, der })
}

/// The service account's RS256 assertion for `audience` (the token endpoint).
fn assertion(email: &str, der: &[u8], audience: &str) -> Result<String, String> {
    let pair = ring::signature::RsaKeyPair::from_pkcs8(der).map_err(|_| "the service account's private_key isn't an RSA PKCS#8 key".to_string())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "the clock is before 1970".to_string())?.as_secs();
    let claims = json!({ "iss": email, "scope": SCOPE, "aud": audience, "iat": now, "exp": now + 3600 });
    let signing = format!("{}.{}", URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let mut sig = vec![0; pair.public().modulus_len()];
    pair.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), signing.as_bytes(), &mut sig).map_err(|_| "signing the token request failed".to_string())?;
    Ok(format!("{signing}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

/// Google's status from an error answer: Cloud KMS's `error.status` (`PERMISSION_DENIED`), or
/// OAuth's `error` (`invalid_grant`). Only the code, never the rest of the answer.
fn code(body: &[u8]) -> String {
    let v: Json = serde_json::from_slice(body).unwrap_or_default();
    let c = v["error"]["status"].as_str().or(v["error"].as_str()).unwrap_or_default();
    c.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect()
}

fn no_answer(e: &reqwest::Error) -> String {
    match () {
        _ if e.is_timeout() => "no answer (timed out)".into(),
        _ if e.is_connect() => "no answer (couldn't connect)".into(),
        _ => "no answer".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<String>>>;

    /// Google's token endpoint and Cloud KMS: a token for a JWT-bearer assertion; `encrypt` and
    /// `decrypt` with that token and the context as AAD (a fake "ciphertext" of both), and 403 for
    /// the key `revoked`.
    async fn fake() -> (String, Seen) {
        let seen = Seen::default();
        async fn token(State(seen): State<Seen>, body: String) -> (StatusCode, String) {
            let form: Vec<(&str, &str)> = body.split('&').filter_map(|p| p.split_once('=')).collect();
            let assertion = form.iter().find(|(k, _)| *k == "assertion").map(|(_, v)| *v).unwrap_or_default();
            let claims: Json = assertion.split('.').nth(1).and_then(|c| URL_SAFE_NO_PAD.decode(c).ok()).and_then(|c| serde_json::from_slice(&c).ok()).unwrap_or_default();
            seen.lock().unwrap().push(format!("token {} {}", claims["iss"].as_str().unwrap_or_default(), claims["scope"].as_str().unwrap_or_default()));
            match form.contains(&("grant_type", "urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer")) && assertion.split('.').count() == 3 {
                true => (StatusCode::OK, json!({ "access_token": "fake-access-token", "expires_in": 3599, "token_type": "Bearer" }).to_string()),
                false => (StatusCode::BAD_REQUEST, json!({ "error": "invalid_grant" }).to_string()),
            }
        }
        async fn kms(State(seen): State<Seen>, Path(call): Path<String>, headers: HeaderMap, body: String) -> (StatusCode, String) {
            seen.lock().unwrap().push(format!("kms {call}"));
            let v: Json = serde_json::from_str(&body).unwrap_or_default();
            let deny = |s: StatusCode, status: &str| (s, json!({ "error": { "code": s.as_u16(), "message": "fake refusal", "status": status } }).to_string());
            if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer fake-access-token") {
                return deny(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED");
            }
            let aad = v["additionalAuthenticatedData"].as_str().unwrap_or_default();
            let (key, verb) = call.rsplit_once(':').unwrap();
            match verb {
                _ if key.ends_with("/cryptoKeys/revoked") => deny(StatusCode::FORBIDDEN, "PERMISSION_DENIED"),
                "encrypt" => (StatusCode::OK, json!({ "name": format!("{key}/cryptoKeyVersions/1"), "ciphertext": STANDARD.encode(format!("{aad}|{}", v["plaintext"].as_str().unwrap())) }).to_string()),
                "decrypt" => {
                    let ct = String::from_utf8(STANDARD.decode(v["ciphertext"].as_str().unwrap()).unwrap()).unwrap();
                    match ct.split_once('|') {
                        Some((bound, plain)) if bound == aad => (StatusCode::OK, json!({ "plaintext": plain }).to_string()),
                        _ => deny(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT"),
                    }
                }
                _ => deny(StatusCode::NOT_FOUND, "NOT_FOUND"),
            }
        }
        let app = axum::Router::new().route("/token", post(token)).route("/v1/{*call}", post(kms)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    #[tokio::test]
    async fn a_service_account_wraps_and_unwraps_the_key_through_cloud_kms() {
        use rsa::pkcs8::{EncodePrivateKey, LineEnding};
        let (base, seen) = fake().await;
        // A key made now: the repository holds none.
        let private = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let pem = private.to_pkcs8_pem(LineEnding::LF).unwrap().to_string();
        let sa = json!({ "type": "service_account", "client_email": "roll@fake-project.iam.gserviceaccount.com", "private_key": pem, "token_uri": "https://elsewhere.invalid/token" }).to_string();
        let at = Endpoints { kms: base.clone(), token: format!("{base}/token"), metadata: "http://127.0.0.1:9".into() };
        let gcp = GcpKms::new(Some(&sa), at).unwrap();

        let name = "projects/fake-project/locations/global/keyRings/roll/cryptoKeys/deployment";
        let key = "fake-deployment-key-0123456789abcdef";
        let setting = gcp.wrap(name, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(setting.starts_with(&format!("{name}:")) && !setting.contains(key), "{setting}");
        let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_GCP_KMS").then(|| setting.clone())).unwrap().unwrap();
        let (got, previous) = chosen.unwrap(&gcp).await.unwrap();
        assert_eq!((got.as_str(), previous), (key, None));
        // The token was asked for with the service account's assertion, at the configured endpoint
        // (never the file's `token_uri`), and Cloud KMS was called with it.
        let token = format!("token roll@fake-project.iam.gserviceaccount.com {SCOPE}");
        assert_eq!(*seen.lock().unwrap(), [token.clone(), format!("kms {name}:encrypt"), token, format!("kms {name}:decrypt")]);

        // The context is bound: the same ciphertext doesn't open for another one.
        let e = gcp.unwrap(&setting, Context(&[("roll", "apps")])).await.unwrap_err();
        assert_eq!(e, "Google Cloud KMS couldn't decrypt the deployment key: 400 INVALID_ARGUMENT");
        // A refusal names Google's status, never the ciphertext.
        let revoked = setting.replace("/cryptoKeys/deployment:", "/cryptoKeys/revoked:");
        let e = gcp.unwrap(&revoked, crate::DEPLOYMENT_KEY).await.unwrap_err();
        assert_eq!(e, "Google Cloud KMS couldn't decrypt the deployment key: 403 PERMISSION_DENIED");
        // A malformed setting, or a key version for a key, is refused before any call.
        for bad in [name.to_string(), format!("{name}/cryptoKeyVersions/1:AQID"), format!("{name}:not base64!")] {
            assert!(gcp.unwrap(&bad, crate::DEPLOYMENT_KEY).await.unwrap_err().contains("<key name>:<base64 ciphertext>"), "{bad}");
        }
    }
}
