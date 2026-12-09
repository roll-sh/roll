//! Image registries over their HTTP API (the distribution spec): an image's digest from a
//! manifest `HEAD`, anonymous, with a pull token, or with a login. Fargate pins images with it
//! (it pulls at each start), and every runtime watches a tag with it without pulling.
//! Registries are tenants' choice: a client that only reaches public addresses, no redirects,
//! and a token service that must be public HTTPS too (unless `base` points everything at one
//! registry, as tests do).

use crate::runtime::RegistryLogin;
use anyhow::{Context, bail};
use std::sync::Arc;
use std::time::Duration;

pub struct Registry {
    http: reqwest::Client,
    /// Every image's registry, instead of its own (tests' fake registry).
    base: Option<String>,
}

impl Registry {
    pub fn new(base: Option<String>) -> anyhow::Result<Registry> {
        let mut http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .user_agent("roll-apps");
        if base.is_none() {
            http = http.dns_resolver(Arc::new(crate::net::PublicOnly));
        }
        Ok(Registry { http: http.build()?, base })
    }

    /// The image's digest from its registry: a manifest `HEAD`, anonymous or with the
    /// registry's pull token (anonymous, or for `login`), or `login` itself on a registry that
    /// asks for Basic.
    pub async fn digest(&self, image: &str, login: Option<&RegistryLogin>) -> anyhow::Result<String> {
        let r = ImageRef::parse(image);
        // A registry named by an address is never a private one (a tenant's Dockerfile names it).
        if self.base.is_none() && url::Url::parse(&format!("https://{}", r.registry)).ok().and_then(|u| u.host_str().map(|h| crate::net::literal_private(h.trim_start_matches('[').trim_end_matches(']')))).unwrap_or(true) {
            anyhow::bail!("{} isn't a public registry", r.registry);
        }
        let base = self.base.clone().unwrap_or_else(|| format!("https://{}", r.registry));
        let url = format!("{}/v2/{}/manifests/{}", base.trim_end_matches('/'), r.repo, r.reference);
        let accept = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.manifest.v1+json";
        let mut resp = self.http.head(&url).header("accept", accept).send().await.with_context(|| format!("asking {} for {image}", r.registry))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            resp = match (challenge.starts_with("Basic"), login) {
                (true, Some(l)) => self.http.head(&url).header("accept", accept).basic_auth(&l.username, Some(&l.password)).send().await?,
                _ => {
                    let token = self.token(&challenge, login).await.with_context(|| format!("{} asked for a login", r.registry))?;
                    self.http.head(&url).header("accept", accept).bearer_auth(token).send().await?
                }
            };
        }
        if !resp.status().is_success() {
            bail!("{} answered {} for {image}", r.registry, resp.status());
        }
        let digest = resp.headers().get("docker-content-digest").and_then(|v| v.to_str().ok()).unwrap_or_default();
        anyhow::ensure!(digest.starts_with("sha256:") && digest.len() == 71, "{} gave no digest for {image}", r.registry);
        Ok(format!("{}@{digest}", r.name))
    }

    /// A GET on the registry's API for `image`'s repository, anonymous or with a pull token or
    /// `login`, as [`Registry::digest`] asks.
    async fn get(&self, r: &ImageRef, path: &str, accept: &str, login: Option<&RegistryLogin>) -> anyhow::Result<reqwest::Response> {
        if self.base.is_none() && url::Url::parse(&format!("https://{}", r.registry)).ok().and_then(|u| u.host_str().map(|h| crate::net::literal_private(h.trim_start_matches('[').trim_end_matches(']')))).unwrap_or(true) {
            anyhow::bail!("{} isn't a public registry", r.registry);
        }
        let base = self.base.clone().unwrap_or_else(|| format!("https://{}", r.registry));
        let url = format!("{}/v2/{}/{path}", base.trim_end_matches('/'), r.repo);
        let mut resp = self.http.get(&url).header("accept", accept).send().await.with_context(|| format!("asking {}", r.registry))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            let challenge = resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            resp = match (challenge.starts_with("Basic"), login) {
                (true, Some(l)) => self.http.get(&url).header("accept", accept).basic_auth(&l.username, Some(&l.password)).send().await?,
                _ => {
                    let token = self.token(&challenge, login).await.with_context(|| format!("{} asked for a login", r.registry))?;
                    self.http.get(&url).header("accept", accept).bearer_auth(token).send().await?
                }
            };
        }
        Ok(resp)
    }

    /// A pinned image's cosign signature (`cosign sign --key`): the signature manifest beside
    /// it (`sha256-<hex>.sig`), each simple-signing layer's payload checked against its digest
    /// and naming exactly this image's digest, its signature (ECDSA P-256, DER) verified with
    /// one of `keys` (PEM public keys). The key that verified it, or why none did.
    pub async fn verify_cosign(&self, pinned: &str, keys: &[String], login: Option<&RegistryLogin>) -> anyhow::Result<usize> {
        use base64::Engine as _;
        use p256::elliptic_curve::sec1::ToEncodedPoint as _;
        use p256::pkcs8::DecodePublicKey;
        use roll_crypto::sha2::Digest;
        let (name, digest) = pinned.split_once('@').context("not a pinned image (repo@sha256:…)")?;
        anyhow::ensure!(digest.starts_with("sha256:") && digest.len() == 71, "not a pinned image (repo@sha256:…)");
        // Each key's SEC1 point, checked by roll_crypto (the module in a FIPS build).
        let verifiers: Vec<Vec<u8>> = keys.iter().map(|k| p256::PublicKey::from_public_key_pem(k.trim()).map(|p| p.to_encoded_point(false).as_bytes().to_vec()).map_err(|e| anyhow::anyhow!("a signing key isn't a P-256 public key in PEM: {e}"))).collect::<anyhow::Result<_>>()?;
        let r = ImageRef::parse(name);
        let tag = format!("manifests/{}.sig", digest.replace(':', "-"));
        let resp = self.get(&r, &tag, "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json", login).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("{name} has no cosign signature for {digest}");
        }
        anyhow::ensure!(resp.status().is_success(), "{} answered {} for {name}'s signature", r.registry, resp.status());
        let body = resp.bytes().await?;
        anyhow::ensure!(body.len() <= 256 << 10, "the signature manifest is too large");
        let manifest: serde_json::Value = serde_json::from_slice(&body)?;
        for layer in manifest["layers"].as_array().into_iter().flatten().take(16) {
            let (Some(blob), Some(sig)) = (layer["digest"].as_str(), layer["annotations"]["dev.cosignproject.cosign/signature"].as_str()) else { continue };
            let resp = self.get(&r, &format!("blobs/{blob}"), "*/*", login).await?;
            if !resp.status().is_success() {
                continue;
            }
            let payload = resp.bytes().await?;
            if payload.len() > 64 << 10 || format!("sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(&payload))) != blob {
                continue;
            }
            let claims: serde_json::Value = serde_json::from_slice(&payload).unwrap_or_default();
            if claims["critical"]["image"]["docker-manifest-digest"] != digest || claims["critical"]["type"] != "cosign container image signature" {
                continue;
            }
            let Ok(der) = base64::engine::general_purpose::STANDARD.decode(sig) else { continue };
            if let Some(i) = verifiers.iter().position(|v| roll_crypto::ecdsa::verify(v, &payload, &der, roll_crypto::ecdsa::Format::Der)) {
                return Ok(i);
            }
        }
        bail!("{name}@{digest} isn't signed by any of the project's keys")
    }

    /// A pull token, from a `Bearer realm=…,service=…,scope=…` challenge: anonymous, or for
    /// `login` (Basic to the token service, as `docker login` does).
    async fn token(&self, challenge: &str, login: Option<&RegistryLogin>) -> anyhow::Result<String> {
        let params = challenge.strip_prefix("Bearer ").context("not a bearer challenge")?;
        let get = |k: &str| {
            params.split(',').find_map(|p| {
                let (n, v) = p.trim().split_once('=')?;
                (n == k).then(|| v.trim_matches('"').to_string())
            })
        };
        let realm = get("realm").context("no realm")?;
        let mut url = reqwest::Url::parse(&realm)?;
        if self.base.is_none() && (url.scheme() != "https" || url.host_str().is_none_or(crate::model::private_host)) {
            bail!("the token service {realm} isn't a public https address");
        }
        for k in ["service", "scope"] {
            if let Some(v) = get(k) {
                url.query_pairs_mut().append_pair(k, &v);
            }
        }
        let mut req = self.http.get(url);
        if let Some(l) = login {
            req = req.basic_auth(&l.username, Some(&l.password));
        }
        let resp = req.send().await?.error_for_status()?;
        anyhow::ensure!(resp.content_length().is_none_or(|n| n <= 64 << 10), "the token answer is too large");
        let body = resp.bytes().await?;
        anyhow::ensure!(body.len() <= 64 << 10, "the token answer is too large");
        let body: serde_json::Value = serde_json::from_slice(&body)?;
        body["token"].as_str().or(body["access_token"].as_str()).map(str::to_string).context("no token in the answer")
    }
}

/// An image reference split for the registry API.
#[derive(Debug, PartialEq)]
pub(crate) struct ImageRef {
    /// The reference without its tag, as Fargate takes it with `@<digest>`.
    name: String,
    registry: String,
    repo: String,
    reference: String,
}

/// Whether two references name one image: the same registry, repository and tag
/// (`node:22-slim` is `docker.io/library/node:22-slim`).
pub(crate) fn same_image(a: &str, b: &str) -> bool {
    let (a, b) = (ImageRef::parse(a), ImageRef::parse(b));
    (a.registry, a.repo, a.reference) == (b.registry, b.repo, b.reference)
}

impl ImageRef {
    pub(crate) fn parse(image: &str) -> ImageRef {
        let (name, reference) = match image.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, t),
            _ => (image, "latest"),
        };
        let (registry, repo) = match crate::model::registry_host(name) {
            Some(h) => (h.to_string(), name[h.len() + 1..].to_string()),
            None => ("registry-1.docker.io".to_string(), name.to_string()),
        };
        let docker_hub = matches!(registry.as_str(), "registry-1.docker.io" | "docker.io" | "index.docker.io");
        let repo = if docker_hub && !repo.contains('/') { format!("library/{repo}") } else { repo };
        let registry = if docker_hub { "registry-1.docker.io".to_string() } else { registry };
        ImageRef { name: name.to_string(), registry, repo, reference: reference.to_string() }
    }
}

/// A token for an ECR registry, from GetAuthorizationToken with the service's own access key:
/// the password `docker login` takes (its user is `AWS`) and when it expires (unix ms).
/// `endpoint`: the operator's override (tests); else the region's own API.
pub async fn ecr_token(access_key_id: &str, secret: &str, region: &str, endpoint: Option<&str>) -> anyhow::Result<(String, i64)> {
    use aws_sdk_ecr::config::{BehaviorVersion, Credentials, Region};
    use base64::Engine;
    let creds = Credentials::new(access_key_id, secret, None, None, "roll-apps-registry");
    let mut b = aws_sdk_ecr::Config::builder().behavior_version(BehaviorVersion::latest()).region(Region::new(region.to_string())).credentials_provider(creds);
    if let Some(e) = endpoint {
        b = b.endpoint_url(e);
    }
    let out = aws_sdk_ecr::Client::from_conf(b.build()).get_authorization_token().send().await.map_err(|e| anyhow::anyhow!("ECR refused the access key: {}", aws_sdk_ecr::error::DisplayErrorContext(e)))?;
    let d = out.authorization_data().first().context("ECR answered no token")?;
    let token = d.authorization_token().context("ECR answered no token")?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(token).context("ECR's token isn't base64")?;
    let text = String::from_utf8(decoded).context("ECR's token isn't text")?;
    let password = text.strip_prefix("AWS:").context("ECR's token isn't AWS:<password>")?.to_string();
    let expires = d.expires_at().map(|t| t.secs() * 1000).unwrap_or_else(|| code_sql::now_ms() + 12 * 3600 * 1000);
    Ok((password, expires))
}

impl crate::Apps {
    /// The login a pull of `image` for `service` uses: none unless the service has one for the
    /// registry `image` is pulled from; an ECR login's token, fetched again when it has less
    /// than an hour left.
    pub(crate) async fn pull_login(self: &Arc<Self>, service: &str, image: &str) -> crate::Result<Option<RegistryLogin>> {
        Ok(self.pull_plan(service, image).await?.1)
    }

    /// What a pull of `image` for `service` pulls and with which login: the service's own login
    /// for its registry first (a login by hand, another owner's private roll package too); else,
    /// for an image in roll's own registry, the image pinned in process and the login roll
    /// packages minted for the service (README, "roll apps"); else nothing (anonymous).
    pub(crate) async fn pull_plan(self: &Arc<Self>, service: &str, image: &str) -> crate::Result<(Option<String>, Option<RegistryLogin>)> {
        if let Some(l) = self.stored_login(service, image).await? {
            return Ok((None, Some(l)));
        }
        Ok(match self.roll_pull(service, image).await? {
            Some(p) => (Some(p.pinned), p.login),
            None => (None, None),
        })
    }

    async fn stored_login(self: &Arc<Self>, service: &str, image: &str) -> crate::Result<Option<RegistryLogin>> {
        let sid = service.to_string();
        let Some((r, secret)) = self.db(move |s| s.registry_login(&sid)).await?.filter(|(r, _)| crate::model::registry_key(&r.server) == crate::model::image_registry(image)) else {
            return Ok(None);
        };
        let Some(region) = r.region.as_deref().filter(|_| r.kind.as_deref() == Some("ecr")) else {
            return Ok(Some(RegistryLogin { server: r.server, username: r.username, password: secret }));
        };
        let now = code_sql::now_ms();
        if let Some((token, until)) = self.ecr_tokens.lock().get(service).cloned().filter(|(_, until)| *until - now > 3600 * 1000) {
            let _ = until;
            return Ok(Some(RegistryLogin { server: r.server, username: "AWS".into(), password: token }));
        }
        let (token, until) = ecr_token(&r.username, &secret, region, self.cfg.ecr_endpoint.as_deref()).await.map_err(|e| crate::Error::BadRequest(format!("{e:#}")))?;
        self.ecr_tokens.lock().insert(service.to_string(), (token.clone(), until));
        Ok(Some(RegistryLogin { server: r.server, username: "AWS".into(), password: token }))
    }

    /// ECR logins of the services this node owns, given a token whenever the one kept has less than
    /// an hour left or there is none (after a restart or a takeover: the node that had it is
    /// gone), and handed to what runs with them (wakes, new instances, Fargate's copy). The
    /// reaper's pass.
    pub(crate) async fn ecr_refresh_pass(self: &Arc<Self>, services: &[crate::store::ServiceRow]) {
        let now = code_sql::now_ms();
        for svc in services.iter().filter(|s| self.owns(&s.id)) {
            let crate::model::Source::Image { image } = &svc.source else { continue };
            // roll's own registry: a login minted for the service lasts an hour, so the next is
            // minted after half of it, for instances that pull later (wakes, new instances).
            if self.roll_registry_of(image).is_some() {
                let stale = self.roll_logins.lock().get(&svc.id).is_none_or(|at| now - at > 1800 * 1000);
                if stale {
                    match self.pull_plan(&svc.id, image).await {
                        Ok((_, login)) => self.registry_changed(&svc.id, login.as_ref()).await,
                        Err(e) => tracing::warn!(service = %svc.id, error = %e, "apps: a roll registry login for a service"),
                    }
                }
                continue;
            }
            let fresh = self.ecr_tokens.lock().get(&svc.id).is_some_and(|(_, until)| *until - now > 3600 * 1000);
            if fresh {
                continue;
            }
            let sid = svc.id.clone();
            let ecr = self.db(move |s| s.registry(&sid)).await.ok().flatten().is_some_and(|r| r.kind.as_deref() == Some("ecr"));
            if !ecr {
                continue;
            }
            match self.pull_login(&svc.id, image).await {
                Ok(login) => self.registry_changed(&svc.id, login.as_ref()).await,
                Err(e) => tracing::warn!(service = %svc.id, error = %e, "apps: refreshing an ECR login"),
            }
        }
    }
}

#[cfg(test)]
mod cosign_tests {
    use super::*;
    use base64::Engine as _;
    use p256::ecdsa::signature::Signer;
    use p256::pkcs8::EncodePublicKey;
    use roll_crypto::sha2::Digest;

    /// A registry with one image's cosign signature, as `cosign sign --key` pushes it.
    async fn registry(digest: &str, sign_for: &str, key: &p256::ecdsa::SigningKey) -> String {
        let payload = serde_json::json!({ "critical": { "identity": { "docker-reference": "acme/api" }, "image": { "docker-manifest-digest": sign_for }, "type": "cosign container image signature" }, "optional": null }).to_string();
        let sig: p256::ecdsa::Signature = key.sign(payload.as_bytes());
        let blob = format!("sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(payload.as_bytes())));
        let manifest = serde_json::json!({ "schemaVersion": 2, "layers": [{ "mediaType": "application/vnd.dev.cosign.simplesigning.v1+json", "digest": blob, "size": payload.len(), "annotations": { "dev.cosignproject.cosign/signature": base64::engine::general_purpose::STANDARD.encode(sig.to_der().as_bytes()) } }] });
        let tag = format!("/v2/acme/api/manifests/{}.sig", digest.replace(':', "-"));
        let app = axum::Router::new()
            .route(&tag, axum::routing::get(move || async move { axum::Json(manifest) }))
            .route(&format!("/v2/acme/api/blobs/{blob}"), axum::routing::get(move || async move { payload }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(axum::serve(l, app).into_future());
        base
    }

    #[tokio::test]
    async fn a_cosign_signature_verifies_only_for_its_digest_and_key() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let key = p256::ecdsa::SigningKey::from_bytes(&[7u8; 32].into()).unwrap();
        let pem = key.verifying_key().to_public_key_pem(Default::default()).unwrap();
        let other = p256::ecdsa::SigningKey::from_bytes(&[9u8; 32].into()).unwrap().verifying_key().to_public_key_pem(Default::default()).unwrap();
        let reg = Registry::new(Some(registry(&digest, &digest, &key).await)).unwrap();
        let pinned = format!("ghcr.io/acme/api@{digest}");
        assert_eq!(reg.verify_cosign(&pinned, &[other.clone(), pem.clone()], None).await.unwrap(), 1, "the key that signed it");
        assert!(reg.verify_cosign(&pinned, &[other], None).await.is_err(), "another key's isn't");
        // A signature made for another digest, served beside this one, isn't this image's.
        let reg = Registry::new(Some(registry(&digest, &format!("sha256:{}", "b".repeat(64)), &key).await)).unwrap();
        assert!(reg.verify_cosign(&pinned, &[pem], None).await.unwrap_err().to_string().contains("isn't signed"));
    }
}
