//! One organisation's or repository's scale sets and runners, and the login to GitHub's Actions
//! service that they need (scaleset's `client.go`).

use crate::transport::{Answer, Auth, Request, Transport};
use crate::types::{List, Secret};
use crate::{
    BoxError, ConfigUrl, Error, JitConfig, Label, RegistrationBucket, Result, Runner, RunnerGroup,
    ScaleSet, ScaleSetSpec,
};
use async_trait::async_trait;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use chrono::Utc;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::debug;
use url::Url;

/// The id of the default runner group, which every organisation and repository has.
pub const DEFAULT_RUNNER_GROUP: i64 = 1;

const SCALE_SETS: &str = "_apis/runtime/runnerscalesets";
const RUNNER_GROUPS: &str = "_apis/runtime/runnergroups/";
const RUNNERS: &str = "_apis/distributedtask/pools/0/agents";
/// An admin token is replaced this long before it expires, in seconds.
const EARLY: i64 = 60;

/// Where a [`Client`] gets a GitHub App installation token: asked each time it logs in to the
/// Actions service (about hourly), so a cached one is fine while it's valid. A closure will do.
#[async_trait]
pub trait InstallationTokens: Send + Sync {
    async fn token(&self) -> std::result::Result<Secret, BoxError>;
}

#[async_trait]
impl<F, Fut> InstallationTokens for F
where
    F: Fn() -> Fut + Send + Sync,
    Fut: Future<Output = std::result::Result<Secret, BoxError>> + Send,
{
    async fn token(&self) -> std::result::Result<Secret, BoxError> {
        self().await
    }
}

/// The runners of one [`ConfigUrl`]. Share it (`Arc`): its login and its registrations are counted
/// once for everyone who uses it.
pub struct Client {
    pub(crate) transport: Transport,
    config: ConfigUrl,
    tokens: Box<dyn InstallationTokens>,
    registrations: Arc<RegistrationBucket>,
    /// Held while logging in, so one login serves everyone waiting for it.
    admin: Mutex<Option<Arc<Admin>>>,
}

/// The Actions service's address for this config URL, and the token to it.
struct Admin {
    url: String,
    token: Secret,
    /// Unix seconds.
    expires_at: i64,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// `registrations` is the config URL's bucket: clients for the same URL share one.
    pub fn new(
        transport: Transport,
        config: ConfigUrl,
        tokens: impl InstallationTokens + 'static,
        registrations: Arc<RegistrationBucket>,
    ) -> Self {
        Client {
            transport,
            config,
            tokens: Box::new(tokens),
            registrations,
            admin: Mutex::new(None),
        }
    }

    // ── scale sets ──

    /// A runner group by its name. A repository only has [`DEFAULT_RUNNER_GROUP`].
    pub async fn runner_group(&self, name: &str) -> Result<Option<RunnerGroup>> {
        self.find(
            "finding the runner group",
            RUNNER_GROUPS,
            &[("groupName", name)],
        )
        .await
    }

    pub async fn scale_set(&self, runner_group_id: i64, name: &str) -> Result<Option<ScaleSet>> {
        let group = runner_group_id.to_string();
        self.find(
            "finding the scale set",
            SCALE_SETS,
            &[("runnerGroupId", &group), ("name", name)],
        )
        .await
    }

    pub async fn create_scale_set(&self, spec: &ScaleSetSpec) -> Result<ScaleSet> {
        let mut spec = spec.clone();
        if spec.labels.is_empty() {
            spec.labels.push(spec.name.clone());
        }
        self.service(
            "creating the scale set",
            Method::POST,
            SCALE_SETS,
            &[],
            Some(wire(&spec)),
        )
        .await?
        .json()
    }

    pub async fn update_scale_set(&self, id: i64, spec: &ScaleSetSpec) -> Result<ScaleSet> {
        self.service(
            "updating the scale set",
            Method::PATCH,
            &format!("{SCALE_SETS}/{id}"),
            &[],
            Some(wire(spec)),
        )
        .await?
        .json()
    }

    /// `false`: it was gone already.
    pub async fn delete_scale_set(&self, id: i64) -> Result<bool> {
        self.delete("deleting the scale set", &format!("{SCALE_SETS}/{id}"))
            .await
    }

    // ── runners ──

    /// Register a runner that takes one job of the scale set, waiting first for a token of the
    /// bucket. `name` must be new: a name that's taken is
    /// [`ApiErrorKind::RunnerExists`](crate::ApiErrorKind::RunnerExists), also when GitHub registered
    /// it in an earlier attempt whose answer was lost, so try again with another.
    pub async fn jit_config(
        &self,
        scale_set_id: i64,
        name: &str,
        work_folder: &str,
    ) -> Result<JitConfig> {
        self.registrations.take().await;
        let body = json!({ "name": name, "workFolder": work_folder });
        let path = format!("{SCALE_SETS}/{scale_set_id}/generatejitconfig");
        self.service(
            "registering the runner",
            Method::POST,
            &path,
            &[],
            Some(body),
        )
        .await?
        .json()
    }

    pub async fn runner(&self, id: i64) -> Result<Option<Runner>> {
        match self
            .service(
                "finding the runner",
                Method::GET,
                &format!("{RUNNERS}/{id}"),
                &[],
                None,
            )
            .await
        {
            Ok(answer) => answer.json(),
            Err(e) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn runner_by_name(&self, name: &str) -> Result<Option<Runner>> {
        self.find("finding the runner", RUNNERS, &[("agentName", name)])
            .await
    }

    /// `false`: it was gone already, as a runner that ran its job is. One whose job still runs is
    /// [`ApiErrorKind::JobStillRunning`](crate::ApiErrorKind::JobStillRunning).
    pub async fn remove_runner(&self, id: i64) -> Result<bool> {
        self.delete("removing the runner", &format!("{RUNNERS}/{id}"))
            .await
    }

    pub async fn remove_runner_by_name(&self, name: &str) -> Result<bool> {
        match self.runner_by_name(name).await? {
            Some(runner) => self.remove_runner(runner.id).await,
            None => Ok(false),
        }
    }

    // ── the Actions service ──

    async fn find<T: serde::de::DeserializeOwned>(
        &self,
        what: &'static str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>> {
        let answer = self.service(what, Method::GET, path, query, None).await?;
        let mut found = answer.json::<List<T>>()?.value;
        if found.len() > 1 {
            return Err(answer.unusable("several of that name"));
        }
        Ok(found.pop())
    }

    async fn delete(&self, what: &'static str, path: &str) -> Result<bool> {
        match self.service(what, Method::DELETE, path, &[], None).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A request to the Actions service as its admin, logging in again once if it refuses the login.
    pub(crate) async fn service(
        &self,
        what: &'static str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Answer> {
        let admin = self.admin(None).await?;
        let first = self
            .service_with(
                &admin,
                &admin.token,
                what,
                method.clone(),
                path,
                query,
                body.as_ref(),
            )
            .await;
        match first {
            Err(e) if e.status() == Some(StatusCode::UNAUTHORIZED) => {
                let admin = self.admin(Some(&admin)).await?;
                self.service_with(
                    &admin,
                    &admin.token,
                    what,
                    method,
                    path,
                    query,
                    body.as_ref(),
                )
                .await
            }
            answer => answer,
        }
    }

    /// A request to the Actions service with a message queue's token.
    pub(crate) async fn service_as(
        &self,
        token: &Secret,
        what: &'static str,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<Answer> {
        let admin = self.admin(None).await?;
        self.service_with(&admin, token, what, method, path, &[], Some(body))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn service_with(
        &self,
        admin: &Admin,
        token: &Secret,
        what: &'static str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Answer> {
        let mut url = self.github_url(what, &format!("{}/{path}", admin.url))?;
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("api-version", "6.0-preview");
        let request = Request {
            what,
            method,
            url,
            auth: Auth::Bearer(token),
            headers: HeaderMap::from_iter([(
                CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )]),
            body: body.map(|b| b.to_string().into_bytes()),
            timeout: self.transport.timing.request,
        };
        self.transport.send(request).await
    }

    /// A URL GitHub gave, checked before a token goes to it.
    pub(crate) fn github_url(&self, what: &'static str, url: &str) -> Result<Url> {
        match Url::parse(url) {
            Ok(url) if self.config.trusts(&url) => Ok(url),
            _ => Err(Error::Decode {
                what,
                reason: "a URL no token can be sent to".into(),
            }),
        }
    }

    /// The current login, or a new one when it's about to expire or is the `refused` one.
    async fn admin(&self, refused: Option<&Arc<Admin>>) -> Result<Arc<Admin>> {
        let mut current = self.admin.lock().await;
        if let Some(admin) = &*current
            && Utc::now().timestamp() + EARLY < admin.expires_at
            && refused.is_none_or(|r| !Arc::ptr_eq(r, admin))
        {
            return Ok(admin.clone());
        }
        let admin = Arc::new(self.log_in().await?);
        debug!(
            config = self.config.as_str(),
            expires_at = admin.expires_at,
            "logged in to GitHub's Actions service"
        );
        *current = Some(admin.clone());
        Ok(admin)
    }

    /// The installation token gets a runner registration token, and that the admin connection.
    async fn log_in(&self) -> Result<Admin> {
        #[derive(Deserialize)]
        struct Registration {
            token: Secret,
        }
        #[derive(Deserialize)]
        struct Connection {
            url: String,
            token: Secret,
        }
        let installation = self
            .tokens
            .token()
            .await
            .map_err(Error::InstallationToken)?;
        let what = "getting a runner registration token";
        let registration: Registration = self
            .transport
            .send(Request {
                what,
                method: Method::POST,
                url: self.github_url(what, &self.config.registration_token())?,
                auth: Auth::Bearer(&installation),
                headers: HeaderMap::from_iter([(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/vnd.github.v3+json"),
                )]),
                body: None,
                timeout: self.transport.timing.request,
            })
            .await?
            .json()?;
        let what = "logging in to the Actions service";
        let answer = self
            .transport
            .send(Request {
                what,
                method: Method::POST,
                url: self.github_url(what, &self.config.api("/actions/runner-registration"))?,
                auth: Auth::Registration(&registration.token),
                headers: HeaderMap::from_iter([(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )]),
                body: Some(
                    json!({ "url": self.config.as_str(), "runner_event": "register" })
                        .to_string()
                        .into_bytes(),
                ),
                timeout: self.transport.timing.request,
            })
            .await?;
        let Connection { url, token } = answer.json()?;
        let expires_at =
            expiry(&token).ok_or_else(|| answer.unusable("a token without an expiry"))?;
        Ok(Admin {
            url: url.trim_end_matches('/').to_owned(),
            token,
            expires_at,
        })
    }
}

/// A JWT's `exp`. Its signature is the Actions service's business.
fn expiry(jwt: &Secret) -> Option<i64> {
    let claims = BASE64_URL_SAFE_NO_PAD
        .decode(jwt.expose().split('.').nth(1)?)
        .ok()?;
    let claims: Value = serde_json::from_slice(&claims).ok()?;
    claims["exp"].as_f64().map(|exp| exp as i64)
}

/// `RunnerSetting` is capitalised, and there even when empty, in what the Go client sends.
fn wire(spec: &ScaleSetSpec) -> Value {
    let mut out = json!({ "RunnerSetting": if spec.disable_update { json!({ "disableUpdate": true }) } else { json!({}) } });
    if !spec.name.is_empty() {
        out["name"] = json!(spec.name);
    }
    if let Some(id) = spec.runner_group_id {
        out["runnerGroupId"] = json!(id);
    }
    if !spec.labels.is_empty() {
        let labels: Vec<Label> = spec
            .labels
            .iter()
            .map(|name| Label {
                kind: "System".into(),
                name: name.clone(),
            })
            .collect();
        out["labels"] = json!(labels);
    }
    out
}
