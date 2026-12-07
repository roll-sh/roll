//! HashiCorp Vault's and OpenBao's Transit engine (docs/secrets.md, "The deployment key from Vault
//! Transit"): `<mount>/encrypt/<name>` and `<mount>/decrypt/<name>` over HTTPS.
//!
//! The setting is `<address>/v1/<mount>/keys/<name>#<ciphertext>`: the key's own API URL (which
//! names the server, the mount and the key) and Transit's `vault:v1:…` ciphertext (neither holds a
//! `#`). The context goes as `associated_data` (AEAD keys, Vault 1.15 on) and `context` (derived
//! keys), and is also sealed in front of the key (`roll=secrets`, a NUL, the key) and checked on
//! decrypt, so it binds on servers that ignore `associated_data` too.
//!
//! The operator sets the address, and Vault usually runs on a private network, so private
//! addresses are allowed; plain http only to a loopback one. `VAULT_CACERT` adds a private CA,
//! `VAULT_NAMESPACE` sets the namespace. Credentials: `VAULT_TOKEN`; else AppRole
//! (`VAULT_ROLE_ID` and `VAULT_SECRET_ID`, at `VAULT_APPROLE_PATH`, default `approle`); else
//! Kubernetes auth (`VAULT_KUBERNETES_ROLE`, the pod's service account token, at
//! `VAULT_KUBERNETES_PATH`, default `kubernetes`).

use crate::{Context, Kind, Wrapper, read_bounded};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value as Json, json};
use std::time::Duration;
use zeroize::Zeroizing;

/// Vault's answers are small; anything bigger isn't one.
const MAX_ANSWER: usize = 64 << 10;
const SERVICE_ACCOUNT_TOKEN: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";

pub enum Auth {
    Token(Zeroizing<String>),
    AppRole { path: String, role_id: String, secret_id: Zeroizing<String> },
    /// A Vault role, and the file holding the pod's service account token (read at each login: the
    /// kubelet rotates it).
    Kubernetes { path: String, role: String, token_file: String },
}

pub struct VaultTransit {
    http: reqwest::Client,
    auth: Auth,
    namespace: Option<String>,
}

/// A Transit key's URL: `<address>/v1/<mount>/keys/<name>`.
struct KeyUrl<'a> {
    address: &'a str,
    mount: &'a str,
    name: &'a str,
}

impl VaultTransit {
    /// Vault's standard settings, as the module's doc says.
    pub fn from_env() -> Result<VaultTransit, String> {
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let path = |k: &str, default: &str| env(k).unwrap_or_else(|| default.into()).trim_matches('/').to_string();
        let auth = if let Some(token) = env("VAULT_TOKEN") {
            Auth::Token(Zeroizing::new(token))
        } else if let (Some(role_id), Some(secret_id)) = (env("VAULT_ROLE_ID"), env("VAULT_SECRET_ID")) {
            Auth::AppRole { path: path("VAULT_APPROLE_PATH", "approle"), role_id, secret_id: Zeroizing::new(secret_id) }
        } else if let Some(role) = env("VAULT_KUBERNETES_ROLE") {
            Auth::Kubernetes { path: path("VAULT_KUBERNETES_PATH", "kubernetes"), role, token_file: env("VAULT_KUBERNETES_TOKEN_FILE").unwrap_or_else(|| SERVICE_ACCOUNT_TOKEN.into()) }
        } else {
            return Err("no Vault credentials: set VAULT_TOKEN, VAULT_ROLE_ID and VAULT_SECRET_ID (AppRole), or VAULT_KUBERNETES_ROLE (Kubernetes auth)".into());
        };
        let ca = match env("VAULT_CACERT") {
            Some(p) => Some(std::fs::read(&p).map_err(|e| format!("reading VAULT_CACERT ({p}): {e}"))?),
            None => None,
        };
        VaultTransit::new(auth, env("VAULT_NAMESPACE"), ca.as_deref())
    }

    /// `ca`: PEM certificates to trust beside the system's.
    pub fn new(auth: Auth, namespace: Option<String>, ca: Option<&[u8]>) -> Result<VaultTransit, String> {
        let segment = |s: &str| !s.is_empty() && s.split('/').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
        let mount = match &auth {
            Auth::Token(_) => None,
            Auth::AppRole { path, .. } | Auth::Kubernetes { path, .. } => Some(path),
        };
        if mount.is_some_and(|p| !segment(p)) || namespace.as_deref().is_some_and(|n| !segment(n.trim_matches('/'))) {
            return Err("VAULT_APPROLE_PATH, VAULT_KUBERNETES_PATH and VAULT_NAMESPACE are paths of letters, digits, - _ and .".into());
        }
        let mut http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            // The token goes only where it was sent.
            .redirect(reqwest::redirect::Policy::none());
        if let Some(pem) = ca {
            http = http.tls_certs_merge(reqwest::Certificate::from_pem_bundle(pem).map_err(|_| "VAULT_CACERT isn't PEM certificates".to_string())?);
        }
        let http = http.build().map_err(|e| format!("Vault's HTTP client: {e}"))?;
        Ok(VaultTransit { http, auth, namespace })
    }

    fn post(&self, url: String) -> reqwest::RequestBuilder {
        let req = self.http.post(url);
        match &self.namespace {
            Some(ns) => req.header("x-vault-namespace", ns.as_str()),
            None => req,
        }
    }

    /// A token for `address`: `VAULT_TOKEN`, or a login.
    async fn token(&self, address: &str) -> Result<Zeroizing<String>, String> {
        let (who, path, body) = match &self.auth {
            Auth::Token(t) => return Ok(t.clone()),
            Auth::AppRole { path, role_id, secret_id } => ("Vault's login (approle)", path, json!({ "role_id": role_id, "secret_id": secret_id.as_str() })),
            Auth::Kubernetes { path, role, token_file } => {
                let jwt = Zeroizing::new(std::fs::read_to_string(token_file).map_err(|e| format!("reading the service account token ({token_file}): {e}"))?);
                ("Vault's login (kubernetes)", path, json!({ "role": role, "jwt": jwt.trim() }))
            }
        };
        let resp = self.post(format!("{address}/v1/auth/{path}/login")).json(&body).send().await.map_err(|e| format!("{who}: {}", no_answer(&e)))?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(|e| format!("{who}: {e}"))?;
        if !status.is_success() {
            return Err(format!("{who} refused: {} {}", status.as_u16(), error(&body)));
        }
        #[derive(serde::Deserialize)]
        struct Login {
            auth: LoginAuth,
        }
        #[derive(serde::Deserialize)]
        struct LoginAuth {
            client_token: String,
        }
        let l: Login = serde_json::from_slice(&body).map_err(|_| format!("{who}: an answer without a client_token"))?;
        Ok(Zeroizing::new(l.auth.client_token))
    }

    /// `POST <mount>/<op>/<name>`'s `data`; `what` says what failed ("wrap", "unwrap").
    async fn call(&self, key: &KeyUrl<'_>, op: &str, body: Json, what: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let failed = |e: String| format!("Vault couldn't {what} the deployment key: {e}");
        let token = self.token(key.address).await.map_err(failed)?;
        let url = format!("{}/v1/{}/{op}/{}", key.address, key.mount, key.name);
        let resp = self.post(url).header("x-vault-token", token.as_str()).json(&body).send().await.map_err(|e| failed(no_answer(&e).to_string()))?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(failed)?;
        if !status.is_success() {
            return Err(failed(format!("{} {}", status.as_u16(), error(&body))));
        }
        Ok(body)
    }
}

#[async_trait::async_trait]
impl Wrapper for VaultTransit {
    fn kind(&self) -> Kind {
        Kind::VaultTransit
    }

    async fn unwrap(&self, setting: &str, ctx: Context<'_>) -> Result<Zeroizing<String>, String> {
        let (key, ciphertext) = parse_setting(setting)?;
        let aad = ctx.text();
        let body = json!({ "ciphertext": ciphertext, "context": STANDARD.encode(&aad), "associated_data": STANDARD.encode(&aad) });
        let answer = self.call(&key, "decrypt", body, "unwrap").await?;
        #[derive(serde::Deserialize)]
        struct Decrypted {
            data: Plain,
        }
        #[derive(serde::Deserialize)]
        struct Plain {
            plaintext: String,
        }
        let d: Decrypted = serde_json::from_slice(&answer).map_err(|_| "Vault answered without a plaintext".to_string())?;
        let d = Zeroizing::new(d.data.plaintext);
        let plain = Zeroizing::new(STANDARD.decode(d.as_bytes()).map_err(|_| "Vault's plaintext isn't base64".to_string())?);
        let key = plain.strip_prefix(format!("{aad}\0").as_bytes()).ok_or_else(|| format!("Vault opened it, but it wasn't wrapped for {aad}: not the deployment key"))?;
        String::from_utf8(key.to_vec()).map(Zeroizing::new).map_err(|_| "the Vault-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
        let url = target.trim();
        let k = parse_key_url(url)?;
        let aad = ctx.text();
        let sealed = Zeroizing::new(format!("{aad}\0{key}"));
        let body = json!({ "plaintext": STANDARD.encode(sealed.as_bytes()), "context": STANDARD.encode(&aad), "associated_data": STANDARD.encode(&aad) });
        let answer = self.call(&k, "encrypt", body, "wrap").await?;
        let v: Json = serde_json::from_slice(&answer).map_err(|_| "Vault answered without a ciphertext".to_string())?;
        let ciphertext = v["data"]["ciphertext"].as_str().filter(|c| ciphertext_ok(c)).ok_or("Vault answered without a ciphertext")?;
        Ok(format!("{url}#{ciphertext}"))
    }
}

/// `<address>/v1/<mount>/keys/<name>`: `https://…`, or `http://` to a loopback address only.
pub fn check_key_url(url: &str) -> Result<(), String> {
    parse_key_url(url).map(drop)
}

fn parse_key_url(url: &str) -> Result<KeyUrl<'_>, String> {
    let bad = || "a Vault Transit key is <address>/v1/<mount>/keys/<name>, such as https://vault.internal:8200/v1/transit/keys/roll-deployment".to_string();
    let (address, rest) = url.split_once("/v1/").ok_or_else(bad)?;
    let (scheme, authority) = address.split_once("://").ok_or_else(bad)?;
    if authority.is_empty() || authority.contains(['@', '/', '?', '#', ' ']) {
        return Err(bad());
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').ok_or_else(bad)?.0,
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback = host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match scheme {
        "https" => {}
        "http" if loopback => {}
        "http" => return Err(format!("Vault's address {address} is plain http: use https (http only to a loopback address)")),
        _ => return Err(bad()),
    }
    let (mount, name) = rest.rsplit_once("/keys/").ok_or_else(bad)?;
    let segment = |s: &str| !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if !mount.split('/').all(segment) || !segment(name) {
        return Err(bad());
    }
    Ok(KeyUrl { address, mount, name })
}

/// Transit's `vault:v<n>:<base64>`.
fn ciphertext_ok(c: &str) -> bool {
    c.starts_with("vault:v") && c.len() <= 16 << 10 && c.chars().all(|c| c.is_ascii_alphanumeric() || ":+/=-_".contains(c))
}

/// A setting's key and ciphertext.
fn parse_setting(setting: &str) -> Result<(KeyUrl<'_>, &str), String> {
    let bad = || format!("{} (or its _PREVIOUS) is <address>/v1/<mount>/keys/<name>#<vault:v1:… ciphertext>, as `roll secrets key wrap --vault` prints it", Kind::VaultTransit.setting());
    let (url, ciphertext) = setting.trim().split_once('#').ok_or_else(bad)?;
    if !ciphertext_ok(ciphertext) {
        return Err(bad());
    }
    let key = parse_key_url(url).map_err(|e| if e.contains("plain http") { e } else { bad() })?;
    Ok((key, ciphertext))
}

/// Vault's first error, printable and short (Vault's messages name no key material).
fn error(body: &[u8]) -> String {
    let v: Json = serde_json::from_slice(body).unwrap_or_default();
    v["errors"][0].as_str().unwrap_or_default().chars().filter(|c| c.is_ascii_graphic() || *c == ' ').take(120).collect()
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
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<String>>>;

    /// Vault with AppRole and Transit at `transit`: a token for one role and secret; `encrypt` and
    /// `decrypt` in a namespace with that token, the ciphertext bound to its `associated_data`
    /// (ignored for the key `old`, as a server without it), and 403 for the key `revoked`.
    async fn fake() -> (String, Seen) {
        let seen = Seen::default();
        async fn login(State(seen): State<Seen>, Path(mount): Path<String>, body: String) -> (StatusCode, String) {
            seen.lock().unwrap().push(format!("login {mount}"));
            let v: Json = serde_json::from_str(&body).unwrap_or_default();
            match (v["role_id"].as_str(), v["secret_id"].as_str()) {
                (Some("fake-role"), Some("fake-secret")) => (StatusCode::OK, json!({ "auth": { "client_token": "fake-vault-token", "lease_duration": 3600 } }).to_string()),
                _ => (StatusCode::BAD_REQUEST, json!({ "errors": ["invalid role or secret ID"] }).to_string()),
            }
        }
        async fn transit(State(seen): State<Seen>, Path((op, name)): Path<(String, String)>, headers: HeaderMap, body: String) -> (StatusCode, String) {
            seen.lock().unwrap().push(format!("{op} {name}"));
            let deny = |s: StatusCode, e: &str| (s, json!({ "errors": [e] }).to_string());
            let header = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            if header("x-vault-token") != "fake-vault-token" || header("x-vault-namespace") != "fake-ns" {
                return deny(StatusCode::FORBIDDEN, "permission denied");
            }
            let v: Json = serde_json::from_str(&body).unwrap_or_default();
            let ad = if name == "old" { String::new() } else { v["associated_data"].as_str().unwrap_or_default().to_string() };
            match op.as_str() {
                _ if name == "revoked" => deny(StatusCode::FORBIDDEN, "permission denied"),
                "encrypt" => (StatusCode::OK, json!({ "data": { "ciphertext": format!("vault:v1:{}", STANDARD.encode(format!("{ad}|{}", v["plaintext"].as_str().unwrap()))), "key_version": 1 } }).to_string()),
                "decrypt" => {
                    let raw = v["ciphertext"].as_str().unwrap().trim_start_matches("vault:v1:");
                    let ct = String::from_utf8(STANDARD.decode(raw).unwrap()).unwrap();
                    match ct.split_once('|') {
                        Some((bound, plain)) if bound == ad => (StatusCode::OK, json!({ "data": { "plaintext": plain } }).to_string()),
                        _ => deny(StatusCode::BAD_REQUEST, "cipher: message authentication failed"),
                    }
                }
                _ => deny(StatusCode::NOT_FOUND, "unsupported path"),
            }
        }
        let app = axum::Router::new().route("/v1/auth/{mount}/login", post(login)).route("/v1/transit/{op}/{name}", post(transit)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    /// A real OpenBao: `pnpm test:secrets --docker` runs its dev mode in Docker with transit on and the
    /// key `roll-test`, and passes its address and dev root token (ROLL_TEST_VAULT_ADDR,
    /// ROLL_TEST_VAULT_TOKEN) and what `roll secrets key wrap --vault` printed for it
    /// (ROLL_TEST_VAULT_CLI_SETTING). Without them the test says so and passes.
    #[tokio::test]
    async fn a_real_openbao_wraps_unwraps_and_rotates() {
        let (Ok(addr), Ok(token)) = (std::env::var("ROLL_TEST_VAULT_ADDR"), std::env::var("ROLL_TEST_VAULT_TOKEN")) else {
            eprintln!("skipped: no ROLL_TEST_VAULT_ADDR (pnpm test:secrets --docker runs it on OpenBao)");
            return;
        };
        let bao = VaultTransit::new(Auth::Token(Zeroizing::new(token.clone())), None, None).unwrap();
        let target = format!("{addr}/v1/transit/keys/roll-test");
        let key = "fake-deployment-key-0123456789abcdef";

        // Every field roll sends (plaintext, context, associated_data) is accepted, and binds.
        let v1 = bao.wrap(&target, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(v1.starts_with(&format!("{target}#vault:v1:")) && !v1.contains(key), "{v1}");
        let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_VAULT_TRANSIT").then(|| v1.clone())).unwrap().unwrap();
        assert_eq!(chosen.keys(Some(&bao)).await.unwrap().current(), key);
        let e = bao.unwrap(&v1, Context(&[("roll", "apps")])).await.unwrap_err();
        assert!(e.starts_with("Vault couldn't unwrap the deployment key: 400 ") && e.contains("message authentication failed"), "{e}");

        // Rotating the Transit key: what the old version wrapped still unwraps; new wraps use the new one.
        let rotated = reqwest::Client::new().post(format!("{target}/rotate")).header("x-vault-token", token).send().await.unwrap();
        assert!(rotated.status().is_success(), "rotate: {}", rotated.status());
        let v2 = bao.wrap(&target, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(v2.starts_with(&format!("{target}#vault:v2:")), "{v2}");
        for setting in [&v1, &v2] {
            assert_eq!(bao.unwrap(setting, crate::DEPLOYMENT_KEY).await.unwrap().as_str(), key);
        }

        // `roll secrets key wrap --vault`'s setting opens too.
        let cli = std::env::var("ROLL_TEST_VAULT_CLI_SETTING").expect("ROLL_TEST_VAULT_CLI_SETTING: what roll secrets key wrap --vault printed");
        assert!(cli.starts_with(&format!("{target}#vault:v1:")), "{cli}");
        assert_eq!(bao.unwrap(&cli, crate::DEPLOYMENT_KEY).await.unwrap().as_str(), key);
    }

    #[tokio::test]
    async fn an_approle_wraps_and_unwraps_the_key_through_transit() {
        let (base, seen) = fake().await;
        let approle = |secret: &str| Auth::AppRole { path: "approle".into(), role_id: "fake-role".into(), secret_id: Zeroizing::new(secret.into()) };
        let vault = VaultTransit::new(approle("fake-secret"), Some("fake-ns".into()), None).unwrap();
        let key = "fake-deployment-key-0123456789abcdef";

        let target = format!("{base}/v1/transit/keys/deployment");
        let setting = vault.wrap(&target, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(setting.starts_with(&format!("{target}#vault:v1:")) && !setting.contains(key), "{setting}");
        let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_VAULT_TRANSIT").then(|| setting.clone())).unwrap().unwrap();
        assert_eq!(chosen.keys(Some(&vault)).await.unwrap().current(), key);
        assert_eq!(*seen.lock().unwrap(), ["login approle", "encrypt deployment", "login approle", "decrypt deployment"]);

        // The context binds, through associated_data, and on a server that ignores it too.
        let e = vault.unwrap(&setting, Context(&[("roll", "apps")])).await.unwrap_err();
        assert_eq!(e, "Vault couldn't unwrap the deployment key: 400 cipher: message authentication failed");
        let old = vault.wrap(&format!("{base}/v1/transit/keys/old"), key, Context(&[("roll", "apps")])).await.unwrap();
        assert_eq!(vault.unwrap(&old, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Vault opened it, but it wasn't wrapped for roll=secrets: not the deployment key");

        // Refusals name Vault's error, never the ciphertext.
        let revoked = setting.replace("/keys/deployment#", "/keys/revoked#");
        assert_eq!(vault.unwrap(&revoked, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Vault couldn't unwrap the deployment key: 403 permission denied");
        let wrong = VaultTransit::new(approle("not-it"), Some("fake-ns".into()), None).unwrap();
        assert_eq!(wrong.unwrap(&setting, crate::DEPLOYMENT_KEY).await.unwrap_err(), "Vault couldn't unwrap the deployment key: Vault's login (approle) refused: 400 invalid role or secret ID");

        // Plain http beyond loopback, credentials in the address and malformed settings make no call.
        let n = seen.lock().unwrap().len();
        let ct = setting.split_once('#').unwrap().1;
        let e = vault.unwrap(&format!("http://vault.internal:8200/v1/transit/keys/deployment#{ct}"), crate::DEPLOYMENT_KEY).await.unwrap_err();
        assert!(e.contains("plain http"), "{e}");
        for bad in [target.clone(), format!("https://user@vault.internal/v1/transit/keys/deployment#{ct}"), format!("{target}#not-a-ciphertext")] {
            assert!(vault.unwrap(&bad, crate::DEPLOYMENT_KEY).await.unwrap_err().contains("<address>/v1/<mount>/keys/<name>#"), "{bad}");
        }
        assert_eq!(seen.lock().unwrap().len(), n);
    }
}
