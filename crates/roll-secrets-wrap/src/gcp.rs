//! Google Cloud KMS (docs/secrets.md, "The deployment key from Google Cloud KMS"): `cryptoKeys.encrypt`
//! and `cryptoKeys.decrypt` over raw HTTPS, the context as `additionalAuthenticatedData`.
//!
//! The setting is `<key name>:<base64 ciphertext>`, the key name
//! `projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>` (no `:` follows a project id's, and
//! base64 has none). Credentials come from Google's standard sources: `GOOGLE_APPLICATION_CREDENTIALS`
//! naming a service account's JSON key (an RS256 assertion exchanged at Google's token endpoint,
//! never the one the file names) or an external account's (workload identity federation, off
//! Google Cloud: a file's token or a signed AWS `GetCallerIdentity`, exchanged at Google's STS and
//! then for the service account's own token), else the metadata server on GCE/GKE (workload
//! identity). Every call goes to Google's own hosts, whatever the file names.
//!
//! Every call carries Cloud KMS's integrity fields (CRC32C of what's sent, checked on what comes
//! back), so a key damaged on the way is refused rather than stored or used.

use crate::{Context, Kind, Wrapper, read_bounded};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value as Json, json};
use std::time::Duration;
use zeroize::Zeroizing;

pub const KMS: &str = "https://cloudkms.googleapis.com";
pub const TOKEN: &str = "https://oauth2.googleapis.com/token";
pub const STS: &str = "https://sts.googleapis.com/v1/token";
pub const IAM: &str = "https://iamcredentials.googleapis.com";
pub const METADATA: &str = "http://metadata.google.internal";
const SCOPE: &str = "https://www.googleapis.com/auth/cloudkms";
/// What Google's STS issues a federated token for (the impersonation call needs it).
const CLOUD_PLATFORM: &str = "https://www.googleapis.com/auth/cloud-platform";
/// Google's answers are small; anything bigger isn't one.
const MAX_ANSWER: usize = 64 << 10;

/// The hosts an EKS Pod Identity or ECS full credentials URI may name: AWS's own container
/// credential agents, never another address the environment names.
pub const AWS_CONTAINERS: &[&str] = &["http://169.254.170.23/", "http://[fd00:ec2::23]/", "http://169.254.170.2/"];

/// Where the client goes: Google's own and AWS's own, or a fake in tests.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub kms: String,
    pub token: String,
    pub sts: String,
    pub iam: String,
    pub metadata: String,
    /// AWS STS for an EKS service account's web identity (`AssumeRoleWithWebIdentity`); `None`:
    /// the region's own (`https://sts.<region>.amazonaws.com`).
    pub aws_sts: Option<String>,
    /// What `AWS_CONTAINER_CREDENTIALS_FULL_URI` may start with ([`AWS_CONTAINERS`]).
    pub aws_containers: Vec<String>,
}

impl Default for Endpoints {
    fn default() -> Endpoints {
        Endpoints { kms: KMS.into(), token: TOKEN.into(), sts: STS.into(), iam: IAM.into(), metadata: METADATA.into(), aws_sts: None, aws_containers: AWS_CONTAINERS.iter().map(|h| h.to_string()).collect() }
    }
}

/// Where AWS's settings are read from: the process's environment, or a fake in tests.
type Env = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

enum Credentials {
    /// A service account's email and its RSA key (PKCS#8 DER).
    ServiceAccount { email: String, der: Zeroizing<Vec<u8>> },
    External(External),
    Metadata,
}

/// Workload identity federation (`type: external_account`): a subject token from `source`,
/// exchanged at Google's STS for the pool's `audience`, then, when it names one, for the service
/// account's own token.
struct External {
    audience: String,
    subject_token_type: String,
    source: Source,
    /// The service account it acts as (`service_account_impersonation_url`'s email); none: the
    /// federated token itself calls Cloud KMS.
    impersonate: Option<String>,
}

enum Source {
    /// A file holding the subject token (a workload's OIDC token), as text or a JSON field.
    File { path: String, field: Option<String> },
    /// AWS (`environment_id: aws1`): a signed `GetCallerIdentity` request is the subject token.
    /// The keys come from the environment, else the ECS task role, else the instance's metadata
    /// server (these URLs, only AWS's own).
    Aws { verification: String, region_url: Option<String>, credentials_url: Option<String>, imdsv2_url: Option<String> },
}

/// AWS keys, the secret and the session token zeroized.
struct AwsKeys {
    id: String,
    secret: Zeroizing<String>,
    token: Option<Zeroizing<String>>,
}

pub struct GcpKms {
    http: reqwest::Client,
    at: Endpoints,
    credentials: Credentials,
    env: Env,
}

impl GcpKms {
    /// Google's standard credentials: `GOOGLE_APPLICATION_CREDENTIALS` (a service account's key
    /// file, or an external account's), else the metadata server (`GCE_METADATA_HOST`, else
    /// metadata.google.internal).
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

    /// With a credentials file (a service account's key or an external account), else the
    /// metadata server's token.
    pub fn new(credentials: Option<&str>, at: Endpoints) -> Result<GcpKms, String> {
        let credentials = match credentials {
            Some(file) => credentials_file(file)?,
            None => Credentials::Metadata,
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            // The bearer token goes only where it was sent.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("Google Cloud KMS's HTTP client: {e}"))?;
        Ok(GcpKms { http, at, credentials, env: std::sync::Arc::new(|k: &str| std::env::var(k).ok()) })
    }

    /// An access token for Cloud KMS.
    async fn token(&self) -> Result<Zeroizing<String>, String> {
        let (who, req) = match &self.credentials {
            Credentials::External(x) => return self.federated(x).await,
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
            Credentials::Metadata => format!("{who}: {} (off GCE/GKE, set GOOGLE_APPLICATION_CREDENTIALS to a service account's key file or an external account's)", no_answer(&e)),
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

    /// Workload identity federation: the subject token exchanged at Google's STS (never the
    /// file's `token_url`), then for the service account's own token (Google's IAM credentials
    /// API, whatever host the file's impersonation URL names).
    async fn federated(&self, x: &External) -> Result<Zeroizing<String>, String> {
        let subject = match &x.source {
            Source::File { path, field } => file_subject(path, field.as_deref())?,
            Source::Aws { verification, region_url, credentials_url, imdsv2_url } => self.aws_subject(&x.audience, verification, region_url.as_deref(), credentials_url.as_deref(), imdsv2_url.as_deref()).await?,
        };
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"),
            ("audience", x.audience.as_str()),
            ("scope", CLOUD_PLATFORM),
            ("requested_token_type", "urn:ietf:params:oauth:token-type:access_token"),
            ("subject_token", subject.as_str()),
            ("subject_token_type", x.subject_token_type.as_str()),
        ];
        let body: String = form.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
        let sts = "Google's STS";
        let answer = self.ask(sts, self.http.post(&self.at.sts).header("content-type", "application/x-www-form-urlencoded").body(body)).await?;
        let federated = token_field(&answer, "access_token", sts)?;
        let Some(email) = &x.impersonate else { return Ok(federated) };
        let iam = "Google's IAM credentials API";
        let url = format!("{}/v1/projects/-/serviceAccounts/{email}:generateAccessToken", self.at.iam);
        let answer = self.ask(iam, self.http.post(url).bearer_auth(federated.as_str()).json(&json!({ "scope": [SCOPE] }))).await?;
        token_field(&answer, "accessToken", iam)
    }

    /// AWS's subject token: a `GetCallerIdentity` request signed with the workload's AWS keys and
    /// naming the pool (`x-goog-cloud-target-resource`), which Google sends on to AWS. The keys
    /// themselves never leave: only the signature does.
    async fn aws_subject(&self, audience: &str, verification: &str, region_url: Option<&str>, credentials_url: Option<&str>, imdsv2_url: Option<&str>) -> Result<String, String> {
        let env = |k: &str| (self.env)(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mut session = None;
        let region = match env("AWS_REGION").or_else(|| env("AWS_DEFAULT_REGION")) {
            Some(r) => r,
            None => {
                let url = region_url.ok_or("AWS's region: set AWS_REGION, or give the credential source a region_url")?;
                let zone = self.imds(url, imdsv2_url, &mut session).await?;
                // An availability zone (`us-east-1a`) is its region and a letter.
                let zone = std::str::from_utf8(&zone).map_err(|_| "AWS's metadata server: an availability zone that isn't text".to_string())?.trim();
                zone.get(..zone.len().saturating_sub(1)).unwrap_or_default().to_string()
            }
        };
        if region.is_empty() || region.len() > 32 || !region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err("AWS's region isn't one (us-east-1)".into());
        }
        // As AWS's SDKs look, but EKS Pod Identity before an EKS service account's web identity:
        // keys in the environment, an EKS pod's identity (or an ECS task's full URI), an ECS task's
        // role, a web identity token (IRSA), then the instance's metadata server.
        let keys = match (env("AWS_ACCESS_KEY_ID"), env("AWS_SECRET_ACCESS_KEY")) {
            (Some(id), Some(secret)) => AwsKeys { id, secret: Zeroizing::new(secret), token: env("AWS_SESSION_TOKEN").map(Zeroizing::new) },
            _ => match (env("AWS_CONTAINER_CREDENTIALS_FULL_URI"), env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"), env("AWS_WEB_IDENTITY_TOKEN_FILE")) {
                (Some(full), _, _) => {
                    if !self.at.aws_containers.iter().any(|h| full.starts_with(h.as_str())) {
                        return Err("AWS_CONTAINER_CREDENTIALS_FULL_URI isn't AWS's container credentials agent (169.254.170.23, fd00:ec2::23 or 169.254.170.2)".into());
                    }
                    let token = match (env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"), env("AWS_CONTAINER_AUTHORIZATION_TOKEN")) {
                        (Some(path), _) => Some(read_small(&path, "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE")?),
                        (None, t) => t.map(Zeroizing::new),
                    };
                    let mut req = self.http.get(full);
                    if let Some(t) = &token {
                        req = req.header("authorization", t.as_str());
                    }
                    aws_keys(&self.ask("AWS's container credentials agent", req).await?)?
                }
                // An ECS task's role (roll's fleet: its tasks don't reach the instance's metadata).
                (None, Some(rel), _) if rel.starts_with('/') => aws_keys(&self.ask("ECS's credentials endpoint", self.http.get(format!("http://169.254.170.2{rel}"))).await?)?,
                (None, Some(_), _) => return Err("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI isn't a path".into()),
                (None, None, Some(path)) => self.web_identity(&region, &path, env("AWS_ROLE_ARN"), env("AWS_ROLE_SESSION_NAME")).await?,
                (None, None, None) => {
                    let url = credentials_url.ok_or("AWS's keys: none in the environment, no ECS task role, and the credential source has no url")?;
                    let role = self.imds(url, imdsv2_url, &mut session).await?;
                    let role = std::str::from_utf8(&role).ok().and_then(|r| r.lines().next()).map(str::trim).unwrap_or_default().to_string();
                    if role.is_empty() || !role.bytes().all(|b| b.is_ascii_alphanumeric() || b"+=,.@_-".contains(&b)) {
                        return Err("AWS's metadata server names no instance role".into());
                    }
                    aws_keys(&self.imds(&format!("{}/{role}", url.trim_end_matches('/')), imdsv2_url, &mut session).await?)?
                }
            },
        };
        let url = verification.replace("{region}", &region);
        let rest = url.strip_prefix("https://").ok_or("the credential source's regional_cred_verification_url isn't https")?;
        let (host, path_query) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        if !host.starts_with("sts.") || !(host.ends_with(".amazonaws.com") || host.ends_with(".amazonaws.com.cn")) {
            return Err("the credential source's regional_cred_verification_url isn't AWS STS's".into());
        }
        let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
        let mut pairs: Vec<&str> = query.split('&').filter(|p| !p.is_empty()).collect();
        pairs.sort_unstable();
        let amz_date = amz_date(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "the clock is before 1970".to_string())?.as_secs());
        let mut headers = vec![("host", host), ("x-amz-date", amz_date.as_str()), ("x-goog-cloud-target-resource", audience)];
        if let Some(t) = &keys.token {
            headers.push(("x-amz-security-token", t.as_str()));
        }
        headers.sort_unstable();
        let auth = sigv4(&keys, &region, "sts", "POST", if path.is_empty() { "/" } else { path }, &pairs.join("&"), &headers, b"", &amz_date);
        let mut listed = vec![json!({ "key": "Authorization", "value": auth })];
        listed.extend(headers.iter().map(|(k, v)| json!({ "key": k, "value": v })));
        // As Google's own libraries send it: the request as JSON, URL-encoded.
        Ok(urlencoding::encode(&json!({ "url": url, "method": "POST", "headers": listed }).to_string()).into_owned())
    }

    /// An EKS service account's keys (IRSA): its projected token exchanged at AWS STS for
    /// `AWS_ROLE_ARN` (`AssumeRoleWithWebIdentity`, which takes no signature), on the region's own
    /// STS host.
    async fn web_identity(&self, region: &str, path: &str, role: Option<String>, session: Option<String>) -> Result<AwsKeys, String> {
        let role = role.filter(|r| r.starts_with("arn:aws") && r.len() <= 2048 && r.bytes().all(|b| b.is_ascii_graphic())).ok_or("AWS_WEB_IDENTITY_TOKEN_FILE needs AWS_ROLE_ARN, the role it assumes")?;
        let session = session.filter(|s| (2..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+=,.@_-".contains(&b))).unwrap_or_else(|| "roll-secrets".into());
        let token = read_small(path, "AWS_WEB_IDENTITY_TOKEN_FILE")?;
        let url = match &self.at.aws_sts {
            Some(u) => u.clone(),
            None => format!("https://sts.{region}.amazonaws.com{}/", if region.starts_with("cn-") { ".cn" } else { "" }),
        };
        let form = [("Action", "AssumeRoleWithWebIdentity"), ("Version", "2011-06-15"), ("RoleArn", role.as_str()), ("RoleSessionName", session.as_str()), ("WebIdentityToken", token.as_str())];
        let body: String = form.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
        let answer = self.ask("AWS STS (AssumeRoleWithWebIdentity)", self.http.post(url).header("content-type", "application/x-www-form-urlencoded").body(body)).await?;
        let text = std::str::from_utf8(&answer).map_err(|_| "AWS STS: an answer that isn't text".to_string())?;
        let tag = |t: &str| text.split_once(&format!("<{t}>")).and_then(|(_, rest)| rest.split_once(&format!("</{t}>"))).map(|(v, _)| v.trim().to_string()).filter(|v| !v.is_empty());
        match (tag("AccessKeyId"), tag("SecretAccessKey")) {
            (Some(id), Some(secret)) => Ok(AwsKeys { id, secret: Zeroizing::new(secret), token: tag("SessionToken").map(Zeroizing::new) }),
            _ => Err("AWS STS answered without keys".into()),
        }
    }

    /// A GET from AWS's metadata server, with an IMDSv2 session token once one is asked for.
    async fn imds(&self, url: &str, v2: Option<&str>, session: &mut Option<Zeroizing<String>>) -> Result<Zeroizing<Vec<u8>>, String> {
        let who = "AWS's metadata server";
        if session.is_none()
            && let Some(t) = v2
        {
            let token = self.ask(who, self.http.put(t).header("x-aws-ec2-metadata-token-ttl-seconds", "300")).await?;
            *session = Some(Zeroizing::new(std::str::from_utf8(&token).map_err(|_| format!("{who}: a session token that isn't text"))?.trim().to_string()));
        }
        let mut req = self.http.get(url);
        if let Some(s) = session.as_ref() {
            req = req.header("x-aws-ec2-metadata-token", s.as_str());
        }
        self.ask(who, req).await
    }

    /// A request's answer, bounded; a refusal names only its status and code.
    async fn ask(&self, who: &str, req: reqwest::RequestBuilder) -> Result<Zeroizing<Vec<u8>>, String> {
        let resp = req.send().await.map_err(|e| format!("{who}: {}", no_answer(&e)))?;
        let status = resp.status();
        let body = read_bounded(resp, MAX_ANSWER).await.map_err(|e| format!("{who}: {e}"))?;
        if !status.is_success() {
            return Err(format!("{who} refused: {} {}", status.as_u16(), code(&body)));
        }
        Ok(body)
    }

    /// `POST /v1/<key>:<verb>`; `what` says what failed ("decrypt", "encrypt").
    async fn call(&self, key: &str, verb: &str, body: Json, what: &str) -> Result<Zeroizing<Vec<u8>>, String> {
        let failed = |e: String| format!("Google Cloud KMS couldn't {what} the deployment key: {e}");
        let token = self.token().await.map_err(failed)?;
        let resp = self.http.post(format!("{}/v1/{key}:{verb}", self.at.kms)).bearer_auth(token.as_str()).json(&body).send().await.map_err(|e| failed(no_answer(&e).to_string()))?;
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
        let aad = ctx.text();
        let sealed = STANDARD.decode(ciphertext).map_err(|_| "the setting's ciphertext isn't base64".to_string())?;
        let body = json!({
            "ciphertext": ciphertext,
            "ciphertextCrc32c": crc32c(&sealed).to_string(),
            "additionalAuthenticatedData": STANDARD.encode(&aad),
            "additionalAuthenticatedDataCrc32c": crc32c(aad.as_bytes()).to_string(),
        });
        let answer = self.call(key, "decrypt", body, "decrypt").await?;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Decrypted {
            plaintext: String,
            #[serde(default)]
            plaintext_crc32c: Json,
        }
        let d: Decrypted = serde_json::from_slice(&answer).map_err(|_| "Google Cloud KMS answered without a plaintext".to_string())?;
        let crc = crc_of(&d.plaintext_crc32c);
        let d = Zeroizing::new(d.plaintext);
        let mut plain = Zeroizing::new(STANDARD.decode(d.as_bytes()).map_err(|_| "Google Cloud KMS's plaintext isn't base64".to_string())?);
        if crc != Some(crc32c(&plain)) {
            return Err("Google Cloud KMS's plaintext arrived damaged (plaintextCrc32c): try again".into());
        }
        String::from_utf8(std::mem::take(&mut *plain)).map(Zeroizing::new).map_err(|_| "the Google Cloud KMS-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: Context<'_>) -> Result<String, String> {
        check_key_name(target)?;
        let aad = ctx.text();
        let body = json!({
            "plaintext": STANDARD.encode(key),
            "plaintextCrc32c": crc32c(key.as_bytes()).to_string(),
            "additionalAuthenticatedData": STANDARD.encode(&aad),
            "additionalAuthenticatedDataCrc32c": crc32c(aad.as_bytes()).to_string(),
        });
        let answer = self.call(target, "encrypt", body, "encrypt").await?;
        let v: Json = serde_json::from_slice(&answer).map_err(|_| "Google Cloud KMS answered without a ciphertext".to_string())?;
        if v["verifiedPlaintextCrc32c"] != true || v["verifiedAdditionalAuthenticatedDataCrc32c"] != true {
            return Err("Google Cloud KMS didn't confirm the key reached it whole (verifiedPlaintextCrc32c): try again".into());
        }
        let ciphertext = v["ciphertext"].as_str().ok_or("Google Cloud KMS answered without a ciphertext")?;
        let sealed = STANDARD.decode(ciphertext).map_err(|_| "Google Cloud KMS answered without a ciphertext".to_string())?;
        // A setting damaged here would never open: refused before it's printed.
        if crc_of(&v["ciphertextCrc32c"]) != Some(crc32c(&sealed)) {
            return Err("Google Cloud KMS's ciphertext arrived damaged (ciphertextCrc32c): try again".into());
        }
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

/// A credentials file: a service account's key, or an external account's. Errors never quote the
/// file.
fn credentials_file(file: &str) -> Result<Credentials, String> {
    let v: Json = serde_json::from_str(file).map_err(|_| "GOOGLE_APPLICATION_CREDENTIALS isn't a JSON key file".to_string())?;
    match v["type"].as_str() {
        Some("service_account") => service_account_key(&v),
        Some("external_account") => external_account(&v),
        other => Err(format!(
            "GOOGLE_APPLICATION_CREDENTIALS holds a{} credential: roll reads a service account's key or an external account's (workload identity federation), or (with it unset) the metadata server's on GCE/GKE",
            other.map(|t| format!(" {}", t.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect::<String>())).unwrap_or_else(|| "n untyped".into())
        )),
    }
}

/// An external account (workload identity federation) with a file or an AWS credential source.
/// Its `token_url` isn't used (Google's STS is), and impersonation goes only to Google's IAM
/// credentials API.
fn external_account(v: &Json) -> Result<Credentials, String> {
    let bad = |why: &str| format!("GOOGLE_APPLICATION_CREDENTIALS's external account {why}");
    let audience = v["audience"].as_str().filter(|a| a.starts_with("//iam.googleapis.com/") && a.len() <= 512).ok_or_else(|| bad("has no workload identity pool audience (//iam.googleapis.com/…)"))?.to_string();
    let subject_token_type = v["subject_token_type"].as_str().filter(|t| t.starts_with("urn:ietf:params:") && t.len() <= 128).ok_or_else(|| bad("has no subject_token_type"))?.to_string();
    let impersonate = match v["service_account_impersonation_url"].as_str() {
        None => None,
        Some(u) => Some(impersonated(u).ok_or_else(|| bad("impersonates through something other than https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/<email>:generateAccessToken"))?),
    };
    let src = &v["credential_source"];
    let source = match (src["environment_id"].as_str(), src["file"].as_str()) {
        (Some("aws1"), _) => {
            let verification = src["regional_cred_verification_url"].as_str().ok_or_else(|| bad("has no regional_cred_verification_url"))?.to_string();
            let imds = |k: &str| match src[k].as_str() {
                None => Ok(None),
                Some(u) if u.starts_with("http://169.254.169.254/") || u.starts_with("http://[fd00:ec2::254]/") => Ok(Some(u.to_string())),
                Some(_) => Err(bad(&format!("has a {k} that isn't AWS's metadata server (169.254.169.254 or fd00:ec2::254)"))),
            };
            Source::Aws { verification, region_url: imds("region_url")?, credentials_url: imds("url")?, imdsv2_url: imds("imdsv2_session_token_url")? }
        }
        (Some(_), _) => return Err(bad("names an environment roll doesn't read (aws1 only)")),
        (None, Some(path)) => {
            let field = match src["format"]["type"].as_str() {
                None | Some("text") => None,
                Some("json") => Some(src["format"]["subject_token_field_name"].as_str().ok_or_else(|| bad("reads a JSON file without subject_token_field_name"))?.to_string()),
                Some(_) => return Err(bad("reads a file format other than text or json")),
            };
            Source::File { path: path.to_string(), field }
        }
        (None, None) => return Err(bad("takes its subject token from neither a file nor AWS (a URL source isn't read)")),
    };
    Ok(Credentials::External(External { audience, subject_token_type, source, impersonate }))
}

/// The service account an impersonation URL names, when it's Google's own.
fn impersonated(url: &str) -> Option<String> {
    let email = url.strip_prefix("https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/")?.strip_suffix(":generateAccessToken")?;
    (email.contains('@') && email.len() <= 254 && email.bytes().all(|b| b.is_ascii_alphanumeric() || b"@.-_".contains(&b))).then(|| email.to_string())
}

/// The subject token in `path` (64 KiB at most): the file's text, or its JSON `field`. Errors name
/// the file, never its contents.
fn file_subject(path: &str, field: Option<&str>) -> Result<String, String> {
    let read = |why: String| format!("the external account's subject token file ({path}): {why}");
    let len = std::fs::metadata(path).map_err(|e| read(e.to_string()))?.len();
    if len > 64 << 10 {
        return Err(read("over 64 KiB".into()));
    }
    let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| read(e.to_string()))?);
    let token = match field {
        None => text.trim().to_string(),
        Some(f) => serde_json::from_str::<Json>(&text).ok().and_then(|v| v[f].as_str().map(str::to_string)).ok_or_else(|| read(format!("no {f} in it")))?,
    };
    if token.is_empty() {
        return Err(read("empty".into()));
    }
    Ok(token)
}

/// An access token field (`name`) from a token answer.
fn token_field(body: &[u8], name: &str, who: &str) -> Result<Zeroizing<String>, String> {
    let v: Json = serde_json::from_slice(body).map_err(|_| format!("{who}: an answer that isn't JSON"))?;
    v[name].as_str().filter(|t| !t.is_empty()).map(|t| Zeroizing::new(t.to_string())).ok_or_else(|| format!("{who}: an answer without {name}"))
}

/// A token file's contents (16 KiB at most), trimmed. Errors name the file, never its contents.
fn read_small(path: &str, what: &str) -> Result<Zeroizing<String>, String> {
    let bad = |why: String| format!("{what} ({path}): {why}");
    if std::fs::metadata(path).map_err(|e| bad(e.to_string()))?.len() > 16 << 10 {
        return Err(bad("over 16 KiB".into()));
    }
    let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?);
    match text.trim() {
        "" => Err(bad("empty".into())),
        t => Ok(Zeroizing::new(t.to_string())),
    }
}

/// AWS keys from ECS's or the metadata server's answer.
fn aws_keys(body: &[u8]) -> Result<AwsKeys, String> {
    let v: Json = serde_json::from_slice(body).map_err(|_| "AWS's credentials answer isn't JSON".to_string())?;
    let field = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    match (field("AccessKeyId"), field("SecretAccessKey")) {
        (Some(id), Some(secret)) => Ok(AwsKeys { id, secret: Zeroizing::new(secret), token: field("Token").map(Zeroizing::new) }),
        _ => Err("AWS's credentials answer has no keys".into()),
    }
}

/// AWS Signature Version 4's `Authorization` for a request; `headers` lowercase, sorted.
#[allow(clippy::too_many_arguments)]
fn sigv4(k: &AwsKeys, region: &str, service: &str, method: &str, path: &str, query: &str, headers: &[(&str, &str)], payload: &[u8], amz_date: &str) -> String {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let sha = |b: &[u8]| hex(roll_crypto::ring::digest::digest(&roll_crypto::ring::digest::SHA256, b).as_ref());
    let mac = |key: &[u8], msg: &str| roll_crypto::ring::hmac::sign(&roll_crypto::ring::hmac::Key::new(roll_crypto::ring::hmac::HMAC_SHA256, key), msg.as_bytes()).as_ref().to_vec();
    let canonical: String = headers.iter().map(|(n, v)| format!("{n}:{}\n", v.trim())).collect();
    let signed = headers.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(";");
    let request = format!("{method}\n{path}\n{query}\n{canonical}\n{signed}\n{}", sha(payload));
    let day = &amz_date[..8];
    let scope = format!("{day}/{region}/{service}/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha(request.as_bytes()));
    let secret = Zeroizing::new(format!("AWS4{}", k.secret.as_str()));
    let key = Zeroizing::new(mac(&mac(&mac(&mac(secret.as_bytes(), day), region), service), "aws4_request"));
    format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}", k.id, hex(&mac(&key, &to_sign)))
}

/// `YYYYMMDDTHHMMSSZ` for unix seconds `secs` (UTC).
fn amz_date(secs: u64) -> String {
    // Howard Hinnant's days-to-civil.
    let z = (secs / 86_400) as i64 + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let t = secs % 86_400;
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", t / 3600, t / 60 % 60, t % 60)
}

/// CRC32C (Castagnoli), as Cloud KMS's integrity fields carry it.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    !crc
}

/// A CRC32C field as Google's JSON sends an int64: a string (or a number).
fn crc_of(v: &Json) -> Option<u32> {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_u64().and_then(|n| u32::try_from(n).ok()))
}

/// A service account's key file: its email and RSA key. Errors never quote the file.
fn service_account_key(v: &Json) -> Result<Credentials, String> {
    let email = v["client_email"].as_str().filter(|e| !e.is_empty()).ok_or("the service account's key has no client_email")?.to_string();
    let pem = Zeroizing::new(v["private_key"].as_str().unwrap_or_default().lines().filter(|l| !l.starts_with("-----")).collect::<String>());
    let der = Zeroizing::new(STANDARD.decode(pem.trim()).map_err(|_| "the service account's private_key isn't PEM".to_string())?);
    roll_crypto::ring::signature::RsaKeyPair::from_pkcs8(&der).map_err(|_| "the service account's private_key isn't an RSA PKCS#8 key".to_string())?;
    Ok(Credentials::ServiceAccount { email, der })
}

/// The service account's RS256 assertion for `audience` (the token endpoint).
fn assertion(email: &str, der: &[u8], audience: &str) -> Result<String, String> {
    let pair = roll_crypto::ring::signature::RsaKeyPair::from_pkcs8(der).map_err(|_| "the service account's private_key isn't an RSA PKCS#8 key".to_string())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_| "the clock is before 1970".to_string())?.as_secs();
    let claims = json!({ "iss": email, "scope": SCOPE, "aud": audience, "iat": now, "exp": now + 3600 });
    let signing = format!("{}.{}", URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let mut sig = vec![0; roll_crypto::ring::rsa_modulus_len(&pair)];
    pair.sign(&roll_crypto::ring::signature::RSA_PKCS1_SHA256, &roll_crypto::ring::rand::SystemRandom::new(), signing.as_bytes(), &mut sig).map_err(|_| "signing the token request failed".to_string())?;
    Ok(format!("{signing}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

/// Google's status from an error answer: Cloud KMS's `error.status` (`PERMISSION_DENIED`), or
/// OAuth's `error` (`invalid_grant`). Only the code, never the rest of the answer.
fn code(body: &[u8]) -> String {
    let v: Json = serde_json::from_slice(body).unwrap_or_default();
    let c = v["error"]["status"].as_str().or(v["error"].as_str()).unwrap_or_default();
    c.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect()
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

    /// Google's token endpoint, STS and IAM credentials API, and Cloud KMS: a token for a JWT-bearer
    /// assertion, or for a federated token exchanged for a service account's; `encrypt` and
    /// `decrypt` with that token and the context as AAD (a fake "ciphertext" of both), checking
    /// and answering the integrity fields (a wrong one for the key `damaged`), and 403 for the
    /// key `revoked`.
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
        async fn sts(State(seen): State<Seen>, body: String) -> (StatusCode, String) {
            let form: std::collections::HashMap<String, String> = body.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), urlencoding::decode(v).unwrap().into_owned())).collect();
            seen.lock().unwrap().push(format!("sts {} {}", form["audience"], form["subject_token"]));
            match form["grant_type"] == "urn:ietf:params:oauth:grant-type:token-exchange" && form["scope"] == CLOUD_PLATFORM {
                true => (StatusCode::OK, json!({ "access_token": "fake-federated-token", "token_type": "Bearer", "expires_in": 3599 }).to_string()),
                false => (StatusCode::BAD_REQUEST, json!({ "error": "invalid_request" }).to_string()),
            }
        }
        async fn iam(State(seen): State<Seen>, Path(call): Path<String>, headers: HeaderMap, body: String) -> (StatusCode, String) {
            seen.lock().unwrap().push(format!("iam {call}"));
            let scoped = serde_json::from_str::<Json>(&body).unwrap_or_default()["scope"] == json!([SCOPE]);
            match headers.get("authorization").and_then(|h| h.to_str().ok()) == Some("Bearer fake-federated-token") && scoped {
                true => (StatusCode::OK, json!({ "accessToken": "fake-access-token", "expireTime": "2026-12-03T12:00:00Z" }).to_string()),
                false => (StatusCode::FORBIDDEN, json!({ "error": { "code": 403, "status": "PERMISSION_DENIED" } }).to_string()),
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
            let crc = |field: &str, b64: &str| crc_of(&v[field]) == Some(crc32c(&STANDARD.decode(b64).unwrap()));
            if !crc("additionalAuthenticatedDataCrc32c", aad) {
                return deny(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT");
            }
            let (key, verb) = call.rsplit_once(':').unwrap();
            match verb {
                _ if key.ends_with("/cryptoKeys/revoked") => deny(StatusCode::FORBIDDEN, "PERMISSION_DENIED"),
                "encrypt" => {
                    let plain = v["plaintext"].as_str().unwrap();
                    let ct = format!("{aad}|{plain}");
                    let ct_crc = crc32c(ct.as_bytes()) ^ u32::from(key.ends_with("/cryptoKeys/damaged"));
                    let ok = crc("plaintextCrc32c", plain);
                    (StatusCode::OK, json!({ "name": format!("{key}/cryptoKeyVersions/1"), "ciphertext": STANDARD.encode(&ct), "ciphertextCrc32c": ct_crc.to_string(), "verifiedPlaintextCrc32c": ok, "verifiedAdditionalAuthenticatedDataCrc32c": true }).to_string())
                }
                "decrypt" => {
                    let ct = String::from_utf8(STANDARD.decode(v["ciphertext"].as_str().unwrap()).unwrap()).unwrap();
                    match ct.split_once('|') {
                        _ if !crc("ciphertextCrc32c", v["ciphertext"].as_str().unwrap()) => deny(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT"),
                        Some((bound, plain)) if bound == aad => (StatusCode::OK, json!({ "plaintext": plain, "plaintextCrc32c": crc32c(&STANDARD.decode(plain).unwrap()).to_string() }).to_string()),
                        _ => deny(StatusCode::BAD_REQUEST, "INVALID_ARGUMENT"),
                    }
                }
                _ => deny(StatusCode::NOT_FOUND, "NOT_FOUND"),
            }
        }
        // AWS's own, for an EKS pod: Pod Identity's agent, and STS's AssumeRoleWithWebIdentity (IRSA).
        async fn aws_creds(State(seen): State<Seen>, headers: HeaderMap) -> (StatusCode, String) {
            seen.lock().unwrap().push("aws pod identity".into());
            match headers.get("authorization").and_then(|h| h.to_str().ok()) == Some("fake-pod-identity-token") {
                true => (StatusCode::OK, json!({ "AccessKeyId": "ASIAFAKEPODIDENTITY", "SecretAccessKey": "fake-pod-secret", "Token": "fake-pod-session", "Expiration": "2026-12-03T12:00:00Z" }).to_string()),
                false => (StatusCode::UNAUTHORIZED, "{}".into()),
            }
        }
        async fn aws_sts(State(seen): State<Seen>, body: String) -> (StatusCode, String) {
            let form: std::collections::HashMap<String, String> = body.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), urlencoding::decode(v).unwrap().into_owned())).collect();
            seen.lock().unwrap().push(format!("aws sts {} {}", form["Action"], form["RoleArn"]));
            match form["WebIdentityToken"] == "fake-irsa-token" {
                true => (StatusCode::OK, "<AssumeRoleWithWebIdentityResponse><AssumeRoleWithWebIdentityResult><Credentials><AccessKeyId>ASIAFAKEIRSA</AccessKeyId><SecretAccessKey>fake-irsa-secret</SecretAccessKey><SessionToken>fake-irsa-session</SessionToken></Credentials></AssumeRoleWithWebIdentityResult></AssumeRoleWithWebIdentityResponse>".into()),
                false => (StatusCode::FORBIDDEN, "<ErrorResponse><Error><Code>InvalidIdentityToken</Code></Error></ErrorResponse>".into()),
            }
        }
        let app = axum::Router::new()
            .route("/token", post(token))
            .route("/sts", post(sts))
            .route("/iam/v1/{*call}", post(iam))
            .route("/v1/{*call}", post(kms))
            .route("/aws/creds", axum::routing::get(aws_creds))
            .route("/aws/sts", post(aws_sts))
            .with_state(seen.clone());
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
        let at = Endpoints { kms: base.clone(), token: format!("{base}/token"), sts: format!("{base}/sts"), iam: format!("{base}/iam"), metadata: "http://127.0.0.1:9".into(), ..Endpoints::default() };
        let gcp = GcpKms::new(Some(&sa), at.clone()).unwrap();

        let name = "projects/fake-project/locations/global/keyRings/roll/cryptoKeys/deployment";
        let key = "fake-deployment-key-0123456789abcdef";
        let setting = gcp.wrap(name, key, crate::DEPLOYMENT_KEY).await.unwrap();
        assert!(setting.starts_with(&format!("{name}:")) && !setting.contains(key), "{setting}");
        let chosen = crate::Chosen::from_env(|k| (k == "ROLL_SECRET_KEY_GCP_KMS").then(|| setting.clone())).unwrap().unwrap();
        let got = chosen.keys(Some(&gcp)).await.unwrap();
        assert_eq!((got.current(), got.previous()), (key, None));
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
        // Integrity fields (CRC32C, Castagnoli's check value): a ciphertext damaged on the way back
        // is refused, not printed as a setting that would never open.
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        let damaged = name.replace("/cryptoKeys/deployment", "/cryptoKeys/damaged");
        assert!(gcp.wrap(&damaged, key, crate::DEPLOYMENT_KEY).await.unwrap_err().contains("ciphertextCrc32c"));

        // Workload identity federation (an external account, off Google Cloud): the subject token
        // from its file, exchanged at Google's STS (never the file's token_url), then for the
        // service account's own token, which calls Cloud KMS.
        let subject = std::env::temp_dir().join(format!("roll-secrets-wrap-subject-{}.json", std::process::id()));
        std::fs::write(&subject, r#"{"id_token":"fake-oidc-subject-token"}"#).unwrap();
        let audience = "//iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/fake-pool/providers/fake-provider";
        let external = json!({
            "type": "external_account",
            "audience": audience,
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": "https://elsewhere.invalid/token",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/roll@fake-project.iam.gserviceaccount.com:generateAccessToken",
            "credential_source": { "file": subject, "format": { "type": "json", "subject_token_field_name": "id_token" } },
        });
        let federated = GcpKms::new(Some(&external.to_string()), at.clone()).unwrap();
        seen.lock().unwrap().clear();
        let got = chosen.keys(Some(&federated)).await.unwrap();
        std::fs::remove_file(&subject).unwrap();
        assert_eq!(got.current(), key);
        let iam = "iam projects/-/serviceAccounts/roll@fake-project.iam.gserviceaccount.com:generateAccessToken";
        assert_eq!(*seen.lock().unwrap(), [format!("sts {audience} fake-oidc-subject-token"), iam.to_string(), format!("kms {name}:decrypt")]);

        // From an EKS pod, as an AWS external account: keys from Pod Identity's agent (with its
        // token file), else the service account's web identity at AWS STS (IRSA). Either signs the
        // GetCallerIdentity Google checks; the agent is only ever AWS's own host.
        let aws = json!({
            "type": "external_account",
            "audience": audience,
            "subject_token_type": "urn:ietf:params:aws:token-type:aws4_request",
            "service_account_impersonation_url": "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/roll@fake-project.iam.gserviceaccount.com:generateAccessToken",
            "credential_source": { "environment_id": "aws1", "regional_cred_verification_url": "https://sts.{region}.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15" },
        })
        .to_string();
        let file = |name: &str, text: &str| {
            let path = std::env::temp_dir().join(format!("roll-secrets-wrap-{name}-{}", std::process::id()));
            std::fs::write(&path, text).unwrap();
            path.to_string_lossy().into_owned()
        };
        let (pod_token, irsa_token) = (file("pod", "fake-pod-identity-token\n"), file("irsa", "fake-irsa-token"));
        let pod = [("AWS_REGION", "us-east-1".to_string()), ("AWS_CONTAINER_CREDENTIALS_FULL_URI", format!("{base}/aws/creds")), ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", pod_token.clone())];
        let irsa = [("AWS_REGION", "us-east-1".to_string()), ("AWS_WEB_IDENTITY_TOKEN_FILE", irsa_token.clone()), ("AWS_ROLE_ARN", "arn:aws:iam::123456789012:role/fake-irsa".to_string())];
        let eks = |vars: &[(&str, String)], at: Endpoints| {
            let vars: std::collections::HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            GcpKms { env: std::sync::Arc::new(move |k: &str| vars.get(k).cloned()), ..GcpKms::new(Some(&aws), at).unwrap() }
        };
        let aws_at = Endpoints { aws_sts: Some(format!("{base}/aws/sts")), aws_containers: vec![format!("{base}/aws/")], ..at.clone() };
        for (vars, keys, first) in [(&pod[..], "ASIAFAKEPODIDENTITY", "aws pod identity".to_string()), (&irsa[..], "ASIAFAKEIRSA", "aws sts AssumeRoleWithWebIdentity arn:aws:iam::123456789012:role/fake-irsa".to_string())] {
            seen.lock().unwrap().clear();
            let got = chosen.keys(Some(&eks(vars, aws_at.clone()))).await.unwrap();
            assert_eq!(got.current(), key);
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen[0], first);
            let subject = urlencoding::decode(seen[1].rsplit(' ').next().unwrap()).unwrap().into_owned();
            assert!(subject.contains(&format!("Credential={keys}/")) && subject.contains("x-goog-cloud-target-resource"), "{subject}");
            assert_eq!(&seen[2..], [iam.to_string(), format!("kms {name}:decrypt")]);
        }
        // A full URI elsewhere than AWS's own agent is refused before it's asked.
        let e = chosen.keys(Some(&eks(&pod, at.clone()))).await.unwrap_err();
        assert!(e.contains("isn't AWS's container credentials agent"), "{e}");
        for path in [pod_token, irsa_token] {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// AWS's subject token is signed as AWS's published Signature Version 4 example is.
    #[test]
    fn signs_as_aws_published_example() {
        let keys = AwsKeys { id: "AKIDEXAMPLE".into(), secret: Zeroizing::new("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into()), token: None };
        let date = amz_date(1_440_938_160);
        assert_eq!(date, "20150830T123600Z");
        let headers = [("content-type", "application/x-www-form-urlencoded; charset=utf-8"), ("host", "iam.amazonaws.com"), ("x-amz-date", date.as_str())];
        let auth = sigv4(&keys, "us-east-1", "iam", "GET", "/", "Action=ListUsers&Version=2010-05-08", &headers, b"", &date);
        assert_eq!(auth, "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7");
    }
}
