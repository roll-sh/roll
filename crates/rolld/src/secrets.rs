//! roll secrets in rolld (docs/secrets.md). Always on: not a product in `ROLL_PRODUCTS`.
//!
//! On a node of its own the data is `secrets.db` under `--home`; with the system database
//! (`ROLL_SYSTEM_DATABASE`) it's that database's `secrets` schema, shared by every node. The
//! deployment key is `ROLL_SECRET_KEY` (`ROLL_SECRET_KEY_PREVIOUS` while rotating it); a single
//! node without one keeps a generated key in `<home>/secrets.key`.
//!
//! Links (docs/secrets.md, "Links") are providers that call each product's own API in process,
//! as the operator, on the router of every product's routes: roll-secrets knows no product.
//! Syncs' kinds (docs/secrets.md, "Syncs") are in [`syncs`].

use axum::body::Body;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use roll_secrets::links::{Field, Issued, Link, LinkProvider, Links, Mode, Planted, ReadMemo, ResourceAsks, SourceFailed, named};
use roll_secrets::{Error, KeySource, Keyring, Secrets, Value};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tower::ServiceExt;
mod acme;
mod clouds;
mod directory;
pub mod gateway;
mod github;

pub(crate) mod outside;
mod public_ca;
mod relay;
mod syncs;

/// roll search's inference endpoints keyed by a project's secret (`syncs::search`).
pub use syncs::search::router as search_inference;

/// What roll secrets knows of a call through roll's MCP server (roll-access's `McpCall`, which only
/// roll MCP's in-process requests carry, or a fleet's forward of one:
/// `roll_auth::mcp::through_mcp_server`). Every such call is [`roll_secrets::ThroughMcp`]: a
/// person's own call for others refuses it, even on their session. `X-Roll-Guard` (a credential
/// guard's scan, audited apart as `secrets.guard`) is kept only on a request its guard tool makes
/// (`McpCall` with tool `guard`), removed from anyone else's, so no caller can file deliberate scans
/// under the guard's name.
pub async fn from_roll_mcp(req: Request<Body>) -> Request<Body> {
    mark_roll_mcp(req)
}

fn mark_roll_mcp(mut req: Request<Body>) -> Request<Body> {
    let call = req.extensions().get::<roll_access::evaluate::McpCall>().map(|m| &*m.tool == "guard");
    if roll_auth::mcp::through_mcp_server(req.extensions()) {
        req.extensions_mut().insert(roll_secrets::ThroughMcp);
    }
    if call != Some(true) {
        req.headers_mut().remove("x-roll-guard");
    }
    req
}

/// The router of every product's routes (no gate), set once rolld has built it; the same routes
/// behind rolld's gate, for a call made as someone ([`Api::rotate_as`]); and a test's own wait for
/// every rotation's product call, in place of [`ROTATE_PASSWORD_WAIT`] and
/// [`ROTATE_THROUGH_APPS_WAIT`].
#[derive(Clone, Default)]
pub struct Api(Arc<OnceLock<axum::Router>>, Arc<OnceLock<axum::Router>>, Option<Duration>);

/// How long a product may take to give a resource a new password of its own (a Redis or NoSQL
/// database's, a Postgres branch's role) before roll stops waiting. The call is then dropped, and
/// the rotation is recorded as one that may have changed the credential. Well under roll secrets'
/// 45-minute heartbeat ceiling, so the claim is let go as the call ends, never by lapsing.
const ROTATE_PASSWORD_WAIT: Duration = Duration::from_secs(5 * 60);
/// [`ROTATE_PASSWORD_WAIT`] for a Postgres credential rotated through roll apps, which redeploys the
/// service first and follows its redeploys for 15 minutes (`apps_control::rotate`'s `FOLLOW`).
/// roll apps' rotation runs on a task of its own and ends by itself: only roll secrets' wait ends.
const ROTATE_THROUGH_APPS_WAIT: Duration = Duration::from_secs(20 * 60);

/// Who a call to another product's route is made as, for a roll secrets caller.
enum Acting {
    /// The operator: the deployment's own token, or roll's own work (a leak's rotation).
    Operator,
    /// A person (`usr_…`, an admin's session as its person), as their session is now.
    Person(String),
    /// A roll-access grant (a token), as its rules are now.
    Grant(String),
}

impl Acting {
    /// `None`: someone roll can't act as through the gate (a workload identity's login, a sync).
    fn of(c: &roll_secrets::Caller) -> Option<Acting> {
        if c.bare_operator() || (c.runtime && c.principal.starts_with("roll:")) {
            return Some(Acting::Operator);
        }
        let did = c.did();
        if did.starts_with("usr_") {
            return Some(Acting::Person(did.to_string()));
        }
        did.strip_prefix("token:").map(|id| Acting::Grant(id.to_string()))
    }

    /// Who a rotation of `what`'s own credential is asked as: the product's route decides it
    /// through rolld's gate, as it would the caller's own request (an admin of a roll secrets
    /// folder isn't thereby anyone on the product).
    fn rotating(c: &roll_secrets::Caller, what: &str) -> roll_secrets::Result<Acting> {
        Acting::of(c).ok_or_else(|| Error::Forbidden(format!("rotating {what}'s credential is asked of its product as whoever asks, and {} isn't someone roll can ask as: a person or their token is", c.did())))
    }
}

/// A product's answer to rotating a resource's own credential: its JSON, or what failed.
/// `swapped`: the statuses the product may answer after the credential changed (a 5xx, and roll
/// apps' 409 for a redeploy that failed), which roll secrets records as a rotation.
fn rotation_answer((status, v): (axum::http::StatusCode, Json), what: &str, swapped: impl Fn(u16) -> bool) -> Result<Json, SourceFailed> {
    if status.is_success() {
        return Ok(v);
    }
    // Products' errors name resources, never a credential.
    let why = format!("{what}: {}", v["error"].as_str().unwrap_or(status.as_str()));
    let error = match status.as_u16() {
        400 => Error::BadRequest(why),
        // A product's step-up (roll apps' rotating a link): the person is asked to confirm it's them.
        403 if v["code"] == "step_up_required" => Error::StepUpRequired(why),
        403 => Error::Forbidden(why),
        404 => Error::NotFound(why),
        409 => Error::Conflict("conflict", why),
        s => Error::Link(format!("{why} ({s})")),
    };
    Err(SourceFailed { error, changed: swapped(status.as_u16()) })
}

/// A request to `router` (one of [`Api`]'s), carrying whoever `who` puts on it.
fn request(router: &OnceLock<axum::Router>, method: Method, path: &str, content_type: &str, body: Body, who: impl FnOnce(&mut axum::http::Extensions)) -> roll_secrets::Result<(axum::Router, Request<Body>)> {
    let router = router.get().ok_or_else(|| Error::Link("the product APIs aren't up yet".into()))?.clone();
    let mut req = Request::builder().method(method).uri(path).header("content-type", content_type);
    req.extensions_mut().map(who);
    let req = req.body(body).map_err(|e| Error::Internal(e.to_string()))?;
    Ok((router, req))
}

/// `req`'s status and JSON answer, whatever the status. In process, so dropping this future drops
/// the product's handler with it (and on a fleet, the hop to another node).
async fn answer(router: axum::Router, req: Request<Body>) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
    let Ok(resp) = router.oneshot(req).await;
    let status = resp.status();
    let bytes = resp.into_body().collect().await.map_err(|e| Error::Link(e.to_string()))?.to_bytes();
    Ok((status, if bytes.is_empty() { Json::Null } else { serde_json::from_slice(&bytes).unwrap_or(Json::Null) }))
}

/// What rolld puts on a call it makes in process for roll's own work: the operator (products
/// answer it as theirs), marked as roll's own (roll search names it `roll` in a cluster's audit
/// log, and no cluster's IP allowlist asks it).
fn roll_own(e: &mut axum::http::Extensions) {
    e.insert(roll_auth::Operator);
    e.insert(search_control::audit::InProcess);
}

impl Api {
    pub fn set(&self, router: axum::Router) {
        let _ = self.0.set(router);
    }

    /// Where every product's routes (no gate) will be, for another of rolld's callers.
    pub fn routes(&self) -> Arc<OnceLock<axum::Router>> {
        self.0.clone()
    }

    /// The same routes behind rolld's gate, set once rolld has built it.
    pub fn set_gated(&self, router: axum::Router) {
        let _ = self.1.set(router);
    }

    /// `POST path` with `body` as `who` asked it: the operator on the routes as they are (roll's
    /// own work for the operator), a person or a grant through rolld's gate, as roll's own work for
    /// them (`roll_auth::ActAsPerson`, `roll_auth::ActAs`), so roll-access decides it as it would
    /// their own request, the product audits it as them, and on a fleet the hop to the resource's
    /// owner carries them. Its status and JSON answer. roll apps' rollback with its data calls its
    /// databases' restore routes so, and its Data tab a linked Postgres' query route, never with
    /// roll apps' rights. `tool`: the roll apps tool an agent's call stands for, and its arguments
    /// (never a value: they're in the decision's record).
    pub async fn post_as(&self, path: &str, body: Json, who: &apps_control::integrations::Acting, tool: (&str, Json)) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        let (status, bytes) = self.post_as_raw(path, body, who, tool).await?;
        Ok((status, if bytes.is_empty() { Json::Null } else { serde_json::from_slice(&bytes).unwrap_or(Json::Null) }))
    }

    /// [`Self::post_as`]'s answer as it came, for a caller that reads it straight into its own
    /// types (a Postgres read's rows, held once).
    pub async fn post_as_raw(&self, path: &str, body: Json, who: &apps_control::integrations::Acting, tool: (&str, Json)) -> roll_secrets::Result<(axum::http::StatusCode, bytes::Bytes)> {
        use apps_control::integrations::Acting as A;
        let content = Body::from(body.to_string());
        let (router, req) = match who {
            A::Operator => request(&self.0, Method::POST, path, "application/json", content, roll_own)?,
            A::Person(user) => request(&self.1, Method::POST, path, "application/json", content, |e| {
                let person = roll_auth::ActAsPerson(user.as_str().into());
                e.insert(roll_cluster::Acting(person.hop()));
                e.insert(person);
            })?,
            A::Grant(id) => request(&self.1, Method::POST, path, "application/json", content, |e| {
                e.insert(roll_auth::ActAs(id.as_str().into()));
            })?,
            // An agent's: held by the policy's agent rules as its own call would be, and never
            // waiting on a person (nobody is asked mid-call: `unattended`).
            A::Agent(id) => request(&self.1, Method::POST, path, "application/json", content, |e| {
                e.insert(roll_auth::ActAs(id.as_str().into()));
                e.insert(roll_access::evaluate::McpCall {
                    tool: tool.0.into(),
                    args: std::sync::Arc::new(tool.1),
                    ip: None,
                    elicits: false,
                    client: None,
                    connection: None,
                    quiet: false,
                    unattended: true,
                    egress: false,
                    sent: None,
                });
            })?,
        };
        let Ok(resp) = router.oneshot(req).await;
        let status = resp.status();
        Ok((status, resp.into_body().collect().await.map_err(|e| Error::Link(e.to_string()))?.to_bytes()))
    }

    /// `method path` as the operator, on the routes as they are (roll's own work): its status and
    /// JSON answer, whatever the status. For async callers (roll apps' layer cache).
    pub(crate) async fn call_async(&self, method: Method, path: &str, body: Option<Json>) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        let (router, req) = request(&self.0, method, path, "application/json", body.map_or(Body::empty(), |b| Body::from(b.to_string())), roll_own)?;
        answer(router, req).await
    }

    /// Ask a product to rotate a resource's own credential (`POST path`) as `who`, waiting `limit`
    /// at most: [`rotation_answer`] of its answer. The operator goes as [`Api::call_status`]; a
    /// person or a grant through rolld's gate, as roll's own work for them
    /// (`roll_auth::ActAsPerson`, `roll_auth::ActAs`): roll-access decides it as it would their
    /// own request, the product audits it as them, and on a fleet the hop to the resource's owner
    /// carries them. Past `limit` the call is dropped, and with it the hop to another node. The
    /// product may have swapped the credential before then, so that's a failure that may have
    /// changed it.
    fn rotate_as(&self, path: &str, body: Json, who: &Acting, what: &str, limit: Duration, swapped: impl Fn(u16) -> bool) -> Result<Json, SourceFailed> {
        let limit = self.2.unwrap_or(limit);
        let asked = match who {
            Acting::Operator => self.call_within(&self.0, path, body, roll_own, limit),
            Acting::Person(user) => self.call_within(&self.1, path, body, |e| {
                let person = roll_auth::ActAsPerson(user.as_str().into());
                e.insert(roll_cluster::Acting(person.hop()));
                e.insert(person);
            }, limit),
            Acting::Grant(id) => self.call_within(&self.1, path, body, |e| {
                e.insert(roll_auth::ActAs(id.as_str().into()));
            }, limit),
        }?;
        let Some(answer) = asked else {
            let waited = match limit.as_secs() {
                s if s >= 60 => format!("{} minutes", s / 60),
                _ => format!("{limit:?}"),
            };
            return Err(SourceFailed { error: Error::Link(format!("{what}: its product didn't answer within {waited}, so the credential may or may not have changed")), changed: true });
        };
        rotation_answer(answer, what, swapped)
    }

    /// `POST path` as [`Api::call_on`] does, waiting `limit` at most: `None` once it passed, the
    /// call dropped (whatever the product did by then stays done).
    fn call_within(&self, router: &OnceLock<axum::Router>, path: &str, body: Json, who: impl FnOnce(&mut axum::http::Extensions), limit: Duration) -> roll_secrets::Result<Option<(axum::http::StatusCode, Json)>> {
        let (router, req) = request(router, Method::POST, path, "application/json", Body::from(body.to_string()), who)?;
        tokio::runtime::Handle::current().block_on(async move {
            match tokio::time::timeout(limit, answer(router, req)).await {
                Ok(answered) => answered.map(Some),
                Err(_) => Ok(None),
            }
        })
    }

    /// Call a product's route as the operator: its status and JSON answer, whatever the status.
    /// Runs on the store's blocking threads. roll's own work: roll search records it as `roll`
    /// (`search_control::audit::InProcess`), not as the operator's token.
    pub(crate) fn call_status(&self, method: Method, path: &str, body: Option<Json>) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        self.call_status_as(method, path, body, roll_own)
    }

    /// [`Api::call_status`] as whoever `who` puts on the request (`Operator`, `SignedIn`), so the
    /// product scopes the answer to them (roll search: a person's own clusters).
    fn call_status_as(&self, method: Method, path: &str, body: Option<Json>, who: impl FnOnce(&mut axum::http::Extensions)) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        self.call_on(&self.0, method, path, body, who)
    }

    fn call_on(&self, router: &OnceLock<axum::Router>, method: Method, path: &str, body: Option<Json>, who: impl FnOnce(&mut axum::http::Extensions)) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        let (router, req) = request(router, method, path, "application/json", body.map_or(Body::empty(), |b| Body::from(b.to_string())), who)?;
        tokio::runtime::Handle::current().block_on(answer(router, req))
    }

    /// POST `body` as is (`content_type`) to a product's route as the operator: its status and JSON
    /// answer (roll search's bulk takes NDJSON).
    fn post_raw(&self, path: &str, content_type: &str, body: Vec<u8>) -> roll_secrets::Result<(axum::http::StatusCode, Json)> {
        let (router, req) = request(&self.0, Method::POST, path, content_type, Body::from(body), roll_own)?;
        tokio::runtime::Handle::current().block_on(answer(router, req))
    }

    /// Call a product's route as the operator; a status other than 2xx is an error naming it.
    fn call(&self, method: Method, path: &str, body: Option<Json>) -> roll_secrets::Result<Json> {
        let (status, v) = self.call_status(method.clone(), path, body)?;
        if !status.is_success() {
            // Product errors name resources, not credentials.
            let why = v.get("error").and_then(Json::as_str).unwrap_or(status.as_str()).to_string();
            return Err(Error::Link(format!("{method} {}: {} {why}", path.split('?').next().unwrap_or(path), status.as_u16())));
        }
        Ok(v)
    }

    /// GET a product's route as the operator, reading at most `limit` bytes of its answer (JSON,
    /// 2xx only): for objects whose size the caller knows, never the whole of whatever is there.
    pub(crate) fn get_bounded(&self, path: &str, limit: usize) -> roll_secrets::Result<Json> {
        let router = self.0.get().ok_or_else(|| Error::Link("the product APIs aren't up yet".into()))?.clone();
        let mut req = Request::builder().method(Method::GET).uri(path);
        if let Some(e) = req.extensions_mut() {
            roll_own(e);
        }
        let req = req.body(Body::empty()).map_err(|e| Error::Internal(e.to_string()))?;
        let route = path.split('?').next().unwrap_or(path).to_string();
        tokio::runtime::Handle::current().block_on(async move {
            let Ok(resp) = router.oneshot(req).await;
            if !resp.status().is_success() {
                return Err(Error::Link(format!("GET {route}: {}", resp.status().as_u16())));
            }
            let bytes = http_body_util::Limited::new(resp.into_body(), limit).collect().await.map_err(|_| Error::Link(format!("GET {route}: an answer over {limit} bytes")))?.to_bytes();
            serde_json::from_slice(&bytes).map_err(|_| Error::Link(format!("GET {route}: not JSON")))
        })
    }

    /// Delete a product's resource; one its product says is already gone ([`product_gone`]) is
    /// done. A 404 that isn't the product's (it's off on this node) is an error: the caller tries
    /// again later, and the credential is never counted revoked while it may still work.
    fn delete_gone(&self, path: &str) -> roll_secrets::Result<()> {
        let route = path.split('?').next().unwrap_or(path);
        match self.call_status(Method::DELETE, path, None)? {
            (s, _) if s.is_success() => Ok(()),
            (s, v) if product_gone(s, &v) => Ok(()),
            (s, v) => Err(not_done(&format!("DELETE {route}"), s, &v)),
        }
    }
}

/// Whether a 404 is the product saying the resource is gone: its own error answer (JSON with an
/// `error`). A product that's off on this node (`ROLL_PRODUCTS`) has no routes in [`Api`]'s
/// router, which answers an empty 404, and a node's answer for a product that's off names the
/// product ([`crate::products::Products::off_routes`]). Neither says anything about the resource.
pub(crate) fn product_gone(status: axum::http::StatusCode, v: &Json) -> bool {
    status == axum::http::StatusCode::NOT_FOUND && v["error"].is_string() && v.get("product").is_none()
}

/// A product's answer that isn't a success, as an error naming `what` was asked: a 404 that isn't
/// the product's own ([`product_gone`]) says the product is off here, so the work is tried again.
fn not_done(what: &str, s: axum::http::StatusCode, v: &Json) -> Error {
    if s == axum::http::StatusCode::NOT_FOUND && !product_gone(s, v) {
        return Error::Link(format!("{what}: its product isn't running on this node (ROLL_PRODUCTS), so roll tries again later"));
    }
    Error::Link(format!("{what}: {} {}", s.as_u16(), v.get("error").and_then(Json::as_str).unwrap_or(s.as_str())))
}

/// roll secrets' key-encryption keys: the deployment key rolld unwrapped at startup
/// ([`deployment_key`], or a sealed start's shares), else (one node) a generated key file of
/// roll secrets' own.
fn keyring(args: &crate::Args, home: &Path, shared: bool) -> (Result<Keyring, String>, KeySource) {
    if let Some(keys) = args.deployment_key() {
        let keyring = Keyring::new(keys.current(), keys.previous()).and_then(|k| k.with_next(keys.next())).map_err(|e| e.to_string());
        return (keyring, args.key_source.unwrap_or(KeySource::Env));
    }
    if shared {
        return (Err("roll secrets needs ROLL_SECRET_KEY on every node that shares the system database".into()), KeySource::Missing);
    }
    let path = home.join("secrets.key");
    let key = match std::fs::read_to_string(&path) {
        Ok(k) => k,
        Err(_) => {
            let k = roll_secrets::names::new_id("key", 48);
            if let Err(e) = write_private(&path, &k) {
                return (Err(format!("writing {}: {e}", path.display())), KeySource::Missing);
            }
            tracing::warn!("roll secrets: no ROLL_SECRET_KEY, so a key was generated in {} (back it up, or set ROLL_SECRET_KEY)", path.display());
            k
        }
    };
    (Keyring::new(&key, None).map_err(|e| e.to_string()), KeySource::File)
}

/// The deployment key from the environment (docs/secrets.md, "Encryption"): `ROLL_SECRET_KEY`,
/// or one key service's setting (`ROLL_SECRET_KEY_KMS`, `_GCP_KMS`, `_AZURE_KV`, `_VAULT_TRANSIT`,
/// `_PKCS11`: a ciphertext), with a rotation's `_PREVIOUS` and `_NEXT` keys, each in the clear or
/// wrapped. A wrapped one is unwrapped here, once, before any product starts; a node whose key
/// service won't unwrap it doesn't start, and says why (the service's code, never key material).
/// None when nothing is set.
pub async fn deployment_key() -> anyhow::Result<Option<(roll_keyring::DeploymentKeys, KeySource)>> {
    use roll_secrets_wrap::{Chosen, Kind};
    let Some(chosen) = Chosen::from_env(|k| std::env::var(k).ok()).map_err(anyhow::Error::msg)? else { return Ok(None) };
    let wrapper: Option<Box<dyn roll_secrets_wrap::Wrapper>> = match chosen.kind {
        None => None,
        Some(Kind::AwsKms) => Some(Box::new(AwsKms(aws_kms_config(aws_config::defaults(aws_config::BehaviorVersion::latest()).load().await)))),
        Some(Kind::GcpKms) => Some(Box::new(roll_secrets_wrap::gcp::GcpKms::from_env().map_err(anyhow::Error::msg)?)),
        Some(Kind::AzureKeyVault) => Some(Box::new(roll_secrets_wrap::azure::AzureKeyVault::from_env().map_err(anyhow::Error::msg)?)),
        Some(Kind::VaultTransit) => Some(Box::new(roll_secrets_wrap::vault::VaultTransit::from_env().map_err(anyhow::Error::msg)?)),
        Some(Kind::Pkcs11) => Some(Box::new(roll_secrets_wrap::pkcs11::Pkcs11::from_env().map_err(anyhow::Error::msg)?)),
    };
    let keys = chosen.keys(wrapper.as_deref()).await.map_err(|e| anyhow::anyhow!("the deployment key: {e}"))?;
    let source = match chosen.wrapped_current() {
        None => KeySource::Env,
        Some(Kind::AwsKms) => KeySource::Kms,
        Some(Kind::GcpKms) => KeySource::GcpKms,
        Some(Kind::AzureKeyVault) => KeySource::AzureKv,
        Some(Kind::VaultTransit) => KeySource::VaultTransit,
        Some(Kind::Pkcs11) => KeySource::Pkcs11,
    };
    Ok(Some((keys, source)))
}

pub use syncs::check_fake;

/// Refuse to start with the deployment key's settings in conflict (two key services, one key set
/// twice, a previous or next key without a current one): none is ever ignored.
pub fn check_wrappers() -> anyhow::Result<()> {
    roll_secrets_wrap::Chosen::from_env(|k| std::env::var(k).ok()).map(drop).map_err(anyhow::Error::msg)
}

/// AWS KMS calls end after [`KMS_TIMEOUT`] (the SDK's default has a connect timeout only): a KMS
/// that accepts and then stalls fails the call, rather than holding startup or a request's thread.
const KMS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

fn aws_kms_config(conf: aws_config::SdkConfig) -> aws_config::SdkConfig {
    let timeouts = aws_config::timeout::TimeoutConfig::builder().operation_timeout(KMS_TIMEOUT).build();
    conf.into_builder().timeout_config(timeouts).build()
}

/// AWS KMS holding the deployment key (`ROLL_SECRET_KEY_KMS`: the base64 `CiphertextBlob` of `aws
/// kms encrypt --encryption-context roll=secrets`), with the standard AWS credentials. The context
/// binds it to roll secrets, and the plaintext lives only in memory (zeroized). Errors name KMS's
/// code, never key material.
struct AwsKms(aws_config::SdkConfig);

impl AwsKms {
    fn context(ctx: roll_secrets_wrap::Context<'_>) -> std::collections::HashMap<String, String> {
        ctx.0.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }
}

#[async_trait::async_trait]
impl roll_secrets_wrap::Wrapper for AwsKms {
    fn kind(&self) -> roll_secrets_wrap::Kind {
        roll_secrets_wrap::Kind::AwsKms
    }

    async fn unwrap(&self, setting: &str, ctx: roll_secrets_wrap::Context<'_>) -> Result<zeroize::Zeroizing<String>, String> {
        use base64::Engine as _;
        let blob = base64::engine::general_purpose::STANDARD.decode(setting.trim()).map_err(|_| "ROLL_SECRET_KEY_KMS isn't base64 (the CiphertextBlob of aws kms encrypt)".to_string())?;
        let out = aws_sdk_kms::Client::new(&self.0)
            .decrypt()
            .ciphertext_blob(aws_sdk_kms::primitives::Blob::new(blob))
            .set_encryption_context(Some(AwsKms::context(ctx)))
            .send()
            .await
            .map_err(|e| format!("KMS couldn't decrypt the deployment key: {}", aws_sdk_kms::error::ProvideErrorMetadata::code(&e).unwrap_or("no answer")))?;
        let plain = zeroize::Zeroizing::new(out.plaintext.ok_or("KMS answered without a plaintext")?.into_inner());
        String::from_utf8(plain.to_vec()).map(zeroize::Zeroizing::new).map_err(|_| "the KMS-decrypted deployment key isn't text".to_string())
    }

    async fn wrap(&self, target: &str, key: &str, ctx: roll_secrets_wrap::Context<'_>) -> Result<String, String> {
        use base64::Engine as _;
        let out = aws_sdk_kms::Client::new(&self.0)
            .encrypt()
            .key_id(target)
            .plaintext(aws_sdk_kms::primitives::Blob::new(key.as_bytes()))
            .set_encryption_context(Some(AwsKms::context(ctx)))
            .send()
            .await
            .map_err(|e| format!("KMS couldn't encrypt the deployment key: {}", aws_sdk_kms::error::ProvideErrorMetadata::code(&e).unwrap_or("no answer")))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(out.ciphertext_blob.ok_or("KMS answered without a ciphertext")?.into_inner()))
    }
}

/// Customers' own KMS keys for their projects' data keys (docs/secrets.md, "Customer-managed
/// keys"): AWS KMS in the key's own region, with roll's credentials (the customer's key policy
/// grants roll's role), the encryption context naming roll secrets and the project. Errors name
/// KMS's code, never key material.
pub struct CustomerKms {
    conf: tokio::sync::OnceCell<aws_config::SdkConfig>,
}

impl CustomerKms {
    pub fn new(conf: Option<aws_config::SdkConfig>) -> CustomerKms {
        CustomerKms { conf: tokio::sync::OnceCell::new_with(conf.map(aws_kms_config)) }
    }

    async fn client(&self, key: &str) -> Result<aws_sdk_kms::Client, String> {
        let conf = self.conf.get_or_init(|| async { aws_kms_config(aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await) }).await;
        // arn:aws:kms:<region>:<account>:key/<id>: the key's own region.
        let region = key.split(':').nth(3).filter(|r| !r.is_empty()).ok_or("the key's ARN names no region")?;
        Ok(aws_sdk_kms::Client::from_conf(aws_sdk_kms::config::Builder::from(conf).region(aws_sdk_kms::config::Region::new(region.to_string())).build()))
    }

    // The store calls from its blocking threads (and nothing else may): wait for KMS there.
    fn block<T>(f: impl std::future::Future<Output = T>) -> T {
        steps::aside(|| tokio::runtime::Handle::current().block_on(f))
    }
}

fn kms_code<E: aws_sdk_kms::error::ProvideErrorMetadata>(e: &E) -> String {
    e.code().unwrap_or("no answer").to_string()
}

impl roll_secrets::kms::ProjectKms for CustomerKms {
    fn encrypt(&self, key: &str, project: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
        Self::block(async {
            let out = self
                .client(key)
                .await?
                .encrypt()
                .key_id(key)
                .plaintext(aws_sdk_kms::primitives::Blob::new(plain))
                .encryption_context("roll", "secrets")
                .encryption_context("project", project)
                .send()
                .await
                .map_err(|e| kms_code(&e))?;
            out.ciphertext_blob.map(|b| b.into_inner()).ok_or_else(|| "KMS answered without a ciphertext".to_string())
        })
    }

    fn decrypt(&self, key: &str, project: &str, ciphertext: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
        Self::block(async {
            let out = self
                .client(key)
                .await?
                .decrypt()
                .key_id(key)
                .ciphertext_blob(aws_sdk_kms::primitives::Blob::new(ciphertext))
                .encryption_context("roll", "secrets")
                .encryption_context("project", project)
                .send()
                .await
                .map_err(|e| kms_code(&e))?;
            out.plaintext.map(|b| zeroize::Zeroizing::new(b.into_inner())).ok_or_else(|| "KMS answered without a plaintext".to_string())
        })
    }
}

/// STS for dynamic AWS credentials from roles projects register (roll-secrets' aws.rs): roll's own
/// credentials assume the customer's role with the project's ExternalId. Errors are STS's code.
pub struct RollSts {
    conf: tokio::sync::OnceCell<aws_config::SdkConfig>,
}

impl RollSts {
    pub fn new(conf: Option<aws_config::SdkConfig>) -> RollSts {
        RollSts { conf: tokio::sync::OnceCell::new_with(conf) }
    }
}

impl roll_secrets::aws::Sts for RollSts {
    fn assume(&self, role_arn: &str, external_id: &str, session_name: &str, seconds: i32, policy: Option<&str>) -> Result<roll_secrets::aws::Session, String> {
        // The store calls from its blocking threads (and nothing else may): wait for STS there.
        steps::aside(|| {
            tokio::runtime::Handle::current().block_on(async {
                let conf = self.conf.get_or_init(|| aws_config::load_defaults(aws_config::BehaviorVersion::latest())).await;
                let out = aws_sdk_sts::Client::new(conf)
                    .assume_role()
                    .role_arn(role_arn)
                    .external_id(external_id)
                    .role_session_name(session_name)
                    .duration_seconds(seconds)
                    .set_policy(policy.map(String::from))
                    .send()
                    .await
                    .map_err(|e| aws_sdk_sts::error::ProvideErrorMetadata::code(&e).unwrap_or("no answer").to_string())?;
                let c = out.credentials.ok_or("STS answered without credentials")?;
                Ok(roll_secrets::aws::Session {
                    expires_at: c.expiration.to_millis().map_err(|_| "STS answered an expiry roll can't read")?,
                    access_key_id: Value::new(c.access_key_id),
                    secret_access_key: Value::new(c.secret_access_key),
                    session_token: Value::new(c.session_token),
                })
            })
        })
    }

    /// AssumeRoleWithWebIdentity isn't signed: AWS trusts roll's issuer's token, not a credential
    /// of roll's (none is needed on the server).
    fn assume_web_identity(&self, role_arn: &str, token: &str, session_name: &str, seconds: i32, policy: Option<&str>) -> Result<roll_secrets::aws::Session, String> {
        steps::aside(|| {
            tokio::runtime::Handle::current().block_on(async {
                let conf = self.conf.get_or_init(|| aws_config::load_defaults(aws_config::BehaviorVersion::latest())).await;
                // A server with no AWS settings at all still calls STS: the role's partition's
                // global endpoint when no region is set.
                let region = conf.region().cloned().unwrap_or_else(|| {
                    aws_config::Region::from_static(match role_arn.split(':').nth(1) {
                        Some("aws-cn") => "cn-north-1",
                        Some("aws-us-gov") => "us-gov-west-1",
                        _ => "us-east-1",
                    })
                });
                let out = aws_sdk_sts::Client::from_conf(aws_sdk_sts::config::Builder::from(conf).region(region).build())
                    .assume_role_with_web_identity()
                    .role_arn(role_arn)
                    .web_identity_token(token)
                    .role_session_name(session_name)
                    .duration_seconds(seconds)
                    .set_policy(policy.map(String::from))
                    .send()
                    .await
                    .map_err(|e| sts_failure(&e))?;
                let c = out.credentials.ok_or("STS answered without credentials")?;
                Ok(roll_secrets::aws::Session {
                    expires_at: c.expiration.to_millis().map_err(|_| "STS answered an expiry roll can't read")?,
                    access_key_id: Value::new(c.access_key_id),
                    secret_access_key: Value::new(c.secret_access_key),
                    session_token: Value::new(c.session_token),
                })
            })
        })
    }

    fn iam_keys(&self, role_arn: &str, external_id: &str, user: &str) -> Result<Vec<String>, String> {
        let iam = self.iam(role_arn, external_id)?;
        Self::wait(async move {
            let out = iam.list_access_keys().user_name(user).send().await.map_err(|e| aws_code(&e))?;
            Ok(out.access_key_metadata.into_iter().filter_map(|k| k.access_key_id).collect())
        })
    }

    fn iam_create_key(&self, role_arn: &str, external_id: &str, user: &str) -> Result<(Value, Value), String> {
        let iam = self.iam(role_arn, external_id)?;
        Self::wait(async move {
            let k = iam.create_access_key().user_name(user).send().await.map_err(|e| aws_code(&e))?.access_key.ok_or("IAM answered without a key")?;
            Ok((Value::new(k.access_key_id), Value::new(k.secret_access_key)))
        })
    }

    fn iam_delete_key(&self, role_arn: &str, external_id: &str, user: &str, key_id: &str) -> Result<(), String> {
        let iam = self.iam(role_arn, external_id)?;
        Self::wait(async move {
            match iam.delete_access_key().user_name(user).access_key_id(key_id).send().await {
                Ok(_) => Ok(()),
                Err(e) if aws_code(&e) == "NoSuchEntity" => Ok(()),
                Err(e) => Err(aws_code(&e)),
            }
        })
    }
}

impl RollSts {
    /// The store calls from its blocking threads (and nothing else may): wait for AWS there.
    fn wait<T>(f: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
        steps::aside(|| tokio::runtime::Handle::current().block_on(f))
    }

    /// IAM as `role_arn`, assumed for a quarter of an hour with the project's ExternalId (IAM is
    /// global: us-east-1).
    fn iam(&self, role_arn: &str, external_id: &str) -> Result<aws_sdk_iam::Client, String> {
        use roll_secrets::aws::Sts;
        let s = self.assume(role_arn, external_id, "roll-iam", 900, None)?;
        let conf = Self::wait(async { Ok(self.conf.get_or_init(|| aws_config::load_defaults(aws_config::BehaviorVersion::latest())).await.clone()) })?;
        let creds = aws_sdk_iam::config::Credentials::new(s.access_key_id.expose(), s.secret_access_key.expose(), Some(s.session_token.expose().to_string()), None, "roll-secrets");
        Ok(aws_sdk_iam::Client::from_conf(aws_sdk_iam::config::Builder::from(&conf).credentials_provider(creds).region(aws_sdk_iam::config::Region::new("us-east-1")).build()))
    }
}

/// AWS's error code, never the request (it may hold a key).
/// Why an STS call failed: AWS's error code, else what kept it from answering (never the request).
fn sts_failure<E: aws_sdk_sts::error::ProvideErrorMetadata, R>(e: &aws_sdk_sts::error::SdkError<E, R>) -> String {
    use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
    if let Some(code) = e.code() {
        return code.to_string();
    }
    match e {
        SdkError::ConstructionFailure(_) => "the request couldn't be made (is a region set?)",
        SdkError::TimeoutError(_) => "STS timed out",
        SdkError::DispatchFailure(_) => "STS couldn't be reached",
        _ => "no answer",
    }
    .to_string()
}

fn aws_code<E: aws_sdk_iam::error::ProvideErrorMetadata>(e: &E) -> String {
    e.code().unwrap_or("no answer").to_string()
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(path)?.write_all(text.as_bytes())
}

/// How roll-access's trusted machine clients fetch their issuers' keys: the guarded client roll
/// secrets' identities use, private addresses only where webhooks may go to them.
pub fn oidc_fetch(args: &crate::Args, open: bool) -> Arc<dyn roll_oidc::Fetch + Send + Sync> {
    Arc::new(syncs::OidcFetch::new(args.code_webhook_allow_private.unwrap_or(open)))
}

/// How roll previews fetches what a page names on another site (a replay's other sites' fonts):
/// the same guarded client, private addresses only where webhooks may go to them
/// (`allow_private`: `ROLL_CODE_WEBHOOK_ALLOW_PRIVATE`, else an open daemon).
pub fn page_fetch(allow_private: bool) -> Arc<dyn roll_oidc::Fetch + Send + Sync> {
    Arc::new(syncs::PageFetch::new(allow_private))
}

/// Where roll secrets keeps its data: the system database's `secrets` schema, else
/// `<home>/secrets.db`.
pub fn store(args: &crate::Args, home: &Path) -> anyhow::Result<(code_sql::Target, code_sql::PgOptions)> {
    let target = match args.code.cluster.system_database.as_deref().filter(|u| !u.is_empty()) {
        Some(url) => code_sql::Target::Postgres { url: url.to_string(), schema: "secrets".into() },
        None => code_sql::Target::Sqlite(home.join("secrets.db")),
    };
    Ok((target, code_sql::PgOptions { max_connections: args.db_budget()?.secrets, ca: args.code.code_db_ca.clone(), ..Default::default() }))
}

#[allow(clippy::too_many_arguments)]
pub fn open(args: &crate::Args, home: &Path, workspace: Arc<roll_workspace::Workspace>, open: bool, api: Api, access: Arc<roll_access::Access>, people: People, gateways: Arc<gateway::Gateways>, cluster: Arc<roll_cluster::Cluster>, apps: AppsAt, pg_sql: Option<PgSql>) -> anyhow::Result<Arc<Secrets>> {
    let (target, pg) = store(args, home)?;
    let (keyring, key_source) = keyring(args, home, matches!(target, code_sql::Target::Postgres { .. }));
    if let Err(why) = &keyring {
        tracing::error!("roll secrets is unavailable: {why}");
    }
    let web_url = std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty());
    let notify = Notify { accounts: people.accounts.clone(), code: people.code.clone() };
    // Syncs' webhooks go to private addresses only where roll code's may (local development).
    let allow_private = args.code_webhook_allow_private.unwrap_or(open);
    let guard = people.search.clone().map(|search| Arc::new(SearchGuard { workspace: workspace.clone(), search }));
    let opts = roll_secrets::Options { keyring, key_source, links: links(api.clone(), guard, Some(apps), pg_sql), syncs: syncs::kinds(api.clone(), allow_private), open, trust_forwarded_for: args.code_trust_forwarded_for, web_url, deliver: Some(Arc::new(syncs::AuditDeliver::new(allow_private, api))),
        // Grants are looked up when a sync made by one pushes; identities' logins mint workload tokens.
        grants: Some(access.clone() as Arc<dyn roll_auth::Grants>),
        workloads: Some(Arc::new(Workloads(access.clone()))),
        people: Some(Arc::new(people)),
        kms: Some(Arc::new(CustomerKms::new(None))), sts: Some(Arc::new(RollSts::new(None))), outside: Some(Arc::new(outside::Guarded { allow_private, gateways: gateways.clone() })), directory: Some(Arc::new(directory::Guarded { allow_private, gateways: gateways.clone() })), github: Some(Arc::new(github::RollGitHub::new(allow_private))), clouds: Some(roll_secrets::clouds::Clouds { issuer: issuer_url(args), tokens: Arc::new(clouds::RollClouds::new()) }),
        // A deleted gateway, or a revoked credential that opened one, closes its link at once.
        gateways: Some(gateways.clone()),
    };
    // Opening blocks on the database.
    let secrets = Arc::new(steps::aside(|| Secrets::open(&target, pg, workspace.clone(), opts))?);
    gateways.set_secrets(secrets.clone());
    secrets.set_notifier(Arc::new(notify));
    // How many reads of values a token or a person makes a minute on this node (0: no limit).
    if let Ok(n) = std::env::var("ROLL_SECRETS_READS_PER_MINUTE") {
        secrets.set_reads_per_minute(n.trim().parse().map_err(|_| anyhow::anyhow!("ROLL_SECRETS_READS_PER_MINUTE is a number of reads a minute (0: no limit), not {n:?}"))?);
    }
    // Reads of values (reveals, exports, resolves, backups) answer only once their audit row is
    // committed, else 503 (docs/secrets.md, "Audit log"): off unless set.
    secrets.set_audit_required(match std::env::var("ROLL_SECRETS_AUDIT_REQUIRED").unwrap_or_default().trim() {
        "" | "0" | "false" | "off" => false,
        "1" | "true" | "on" => true,
        v => anyhow::bail!("ROLL_SECRETS_AUDIT_REQUIRED is on or off, not {v:?}"),
    });
    // Where clients reach rolld: a CA's certificates name its CRL there.
    secrets.set_public_api(args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port())));
    // Something in front of rolld, decided as roll-access decides it (roll's edge), or a proxy
    // whose X-Forwarded-For rolld trusts: an EST proxy's connection address proves nothing then.
    secrets.set_behind_proxy(crate::auth::edge() || args.code_trust_forwarded_for);
    // How often roll's issuer key rotates (90 days unless set).
    if let Ok(days) = std::env::var("ROLL_SECRETS_OIDC_ROTATE_DAYS") {
        match days.trim().parse::<u32>() {
            Ok(d) => secrets.set_issuer_rotation_days(d),
            Err(_) => tracing::warn!("ROLL_SECRETS_OIDC_ROTATE_DAYS isn't a number of days: rotating every {}", roll_secrets::issuer::ROTATE_DAYS),
        }
    }
    // And the audit log's digest key (90 days unless set).
    if let Ok(days) = std::env::var("ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS") {
        match days.trim().parse::<u32>() {
            Ok(d) => secrets.set_audit_key_rotation_days(d),
            Err(_) => tracing::warn!("ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS isn't a number of days: rotating every {}", roll_secrets::audit_key::ROTATE_DAYS),
        }
    }
    // What AWS identities' signed requests name (X-Roll-Server-ID): ROLL_SECRETS_AWS_SERVER_ID, or
    // the configured public URL. Never the host and port made up above, which two deployments can
    // share: unset, roll-secrets derives one from the deployment key.
    if let Some(id) = std::env::var("ROLL_SECRETS_AWS_SERVER_ID").ok().filter(|v| !v.trim().is_empty()).or_else(|| args.code_public_url.clone()) {
        secrets.set_aws_server_id(id);
    }
    // Validity checks (docs/secrets.md, "Is it live?"): AWS keys are tried only when the operator
    // says so, and never a canary's.
    let aws_live = match std::env::var("ROLL_SECRETS_VALIDITY_AWS_LIVE").unwrap_or_default().trim() {
        "" | "0" | "false" | "off" => false,
        "1" | "true" | "on" => true,
        v => anyhow::bail!("ROLL_SECRETS_VALIDITY_AWS_LIVE is on or off, not {v:?}"),
    };
    let canaries = roll_secrets::validity::Canaries::parse(&std::env::var("ROLL_SECRETS_VALIDITY_CANARIES").unwrap_or_default()).map_err(|e| anyhow::anyhow!("ROLL_SECRETS_VALIDITY_CANARIES: {e}"))?;
    secrets.set_validity_settings(roll_secrets::validity::Settings { aws_live, canaries });
    tell_decoys(&access, secrets.clone());
    tell_elevations(&access, secrets.clone());
    cap_token_lifetimes(&access, secrets.clone());
    step_up_grants(&access, secrets.clone());
    // ACME's http-01 and dns-01 checks: public addresses only, as webhooks.
    secrets.set_acme_checks(Arc::new(acme::Checks::new(allow_private)));
    // Publicly trusted certificates: the edge's ACME client, over a guarded client, dns-01 through
    // the project's DNS provider credential.
    secrets.set_public_ca(Arc::new(public_ca::RollPublicCa::new(allow_private, &args.edge.cloudflare_api)?));
    // A member removed, demoted or gone (docs/members.md), or narrowed by a group change (one
    // `group.lost` per person, naming the projects, docs/members-v1-1.md; an org's `org.lost`, docs/orgs.md): their shared folders, one-time
    // shares and leases end once they no longer hold what those need.
    let s = secrets.clone();
    workspace.on_event(Box::new(move |e| match (e.action.as_str(), &e.subject) {
        ("member.remove" | "member.leave" | "member.role", Some(user)) => s.member_changed(&e.project, user).map_err(|e| e.to_string()),
        ("group.lost" | "org.lost", Some(user)) => e.lost_projects().iter().filter(|p| !p.starts_with(roll_auth::roles::ORG_PREFIX)).try_for_each(|p| s.member_changed(p, user)).map_err(|e| e.to_string()),
        _ => Ok(()),
    }));
    // A workspace project that holds secrets goes only when a secrets admin confirms; then its
    // secrets are kept for a recovery window (1–90 days, 7 unless set), and purged after it.
    if let Ok(days) = std::env::var("ROLL_SECRETS_DELETE_WINDOW_DAYS") {
        let days: u32 = days.trim().parse().map_err(|_| anyhow::anyhow!("ROLL_SECRETS_DELETE_WINDOW_DAYS is a number of days (1–{}), not {days:?}", roll_secrets::deleted::WINDOW_DAYS_MAX))?;
        secrets.set_delete_window_days(days).map_err(|e| anyhow::anyhow!("ROLL_SECRETS_DELETE_WINDOW_DAYS: {e}"))?;
    }
    // How long the purge waits for an audit sink that hasn't taken a closed project's last rows.
    if let Ok(hours) = std::env::var("ROLL_SECRETS_PURGE_SINK_GRACE_HOURS") {
        let hours: u32 = hours.trim().parse().map_err(|_| anyhow::anyhow!("ROLL_SECRETS_PURGE_SINK_GRACE_HOURS is a number of hours, not {hours:?}"))?;
        secrets.set_purge_sink_grace_hours(hours).map_err(|e| anyhow::anyhow!("ROLL_SECRETS_PURGE_SINK_GRACE_HOURS: {e}"))?;
    }
    // A read region's replica writes nothing: the home's nodes watch and sweep
    // (docs/secrets/multi-region.md).
    if secrets.read_only() {
        return Ok(secrets);
    }
    secrets.watch_workspace();
    // Two sweepers: work in roll (expired leases and environments, due rotations, old audit
    // rows), and deliveries outside it (notices, syncs, backups), so a slow platform holds up neither.
    sweeper(secrets.clone(), cluster.clone(), "local", Secrets::sweep_local);
    sweeper(secrets.clone(), cluster.clone(), "outbound", Secrets::sweep_outbound);
    sweeper(secrets.clone(), cluster.clone(), "rotations", Secrets::sweep_lapsed_rotations);
    // Keep slow SIEMs and product redeploys independent. Each queue has one
    // lease holder, with the same concurrent claims as before on that node.
    use roll_secrets::Sweep;
    for (queue, workers) in [
        (Sweep::Sinks, roll_secrets::sinks::SINK_WORKERS),
        (Sweep::Leaks, LEAK_ROTATIONS_PER_NODE),
        (Sweep::Certificates, 1),
        (Sweep::Notifications, 1),
        (Sweep::Syncs, 1),
    ] {
        for _ in 0..workers {
            queue_worker(secrets.clone(), cluster.clone(), queue);
        }
    }
    Ok(secrets)
}

/// roll secrets' step-up (docs/secrets.md, "Step-up"): a session makes or changes a roll-access
/// grant that could reveal where it's asked for only while the session is fresh.
fn step_up_grants(access: &roll_access::Access, secrets: Arc<Secrets>) {
    let reach: roll_access::StepUpReach = Box::new(move |rules| secrets.step_up_reached(rules));
    let _ = access.step_up_reach.set(reach);
}

/// roll secrets' policy caps the lifetime of roll-access tokens with a secrets rule (or every
/// product's): roll-access makes and changes every token, so it asks on each (guardrails.rs).
fn cap_token_lifetimes(access: &roll_access::Access, secrets: Arc<Secrets>) {
    let cap: roll_access::LifetimeCap = Box::new(move |rules| {
        if !reaches_secrets(rules) {
            return None;
        }
        secrets.token_days_cap().unwrap_or_else(|e| {
            tracing::warn!("reading roll secrets' policy for a token's lifetime: {e}");
            None
        })
    });
    let _ = access.lifetime_cap.set(cap);
}

/// Whether a grant's rules reach roll secrets, for its policy's `max_token_days`: a `secrets` or
/// `*` rule.
fn reaches_secrets(rules: &roll_auth::scope::Scope) -> bool {
    rules.0.iter().any(|r| r.product == "secrets" || r.product == "*")
}

/// A time-boxed elevation started or ended (roll-access's outbox, docs/members-v1-1.md "Audit"):
/// roll secrets writes it in the project's chain, and an end re-checks what the person made. An
/// error has roll-access tell it again on its next round.
fn tell_elevations(access: &roll_access::Access, secrets: Arc<Secrets>) {
    access.on_elevation(move |row, end| {
        let ended = row.ended_at.map(|_| roll_secrets::Ended { by: row.ended_by.as_deref(), why: row.ended_why.as_deref() }).or_else(|| end.then_some(roll_secrets::Ended { by: None, why: None }));
        let e = roll_secrets::ElevationChange {
            id: &row.id,
            user: &row.user_id,
            project: &row.project_id,
            role: &row.role,
            environment: row.environment.as_deref(),
            reason: &row.reason,
            approved_by: &row.approved_by,
            until: row.until,
            ended: if end { ended } else { None },
        };
        secrets.elevation_changed(&e).map_err(|e| e.to_string())
    });
}

/// A decoy key's token was used: roll-access tells roll secrets, which raises `decoy_used` on its
/// project (off the request's task: it writes).
fn tell_decoys(access: &roll_access::Access, secrets: Arc<Secrets>) {
    access.on_decoy(move |used| {
        let (s, used) = (secrets.clone(), used.clone());
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn_blocking(move || {
            if let Err(e) = s.decoy_used("rlt", &used.grant, used.ip.as_deref(), &used.route) {
                tracing::warn!(grant = %used.grant, "raising a decoy key's alert failed: {e}");
            }
        });
    });
}

/// A decoy role's login, refused by roll Postgres' proxy: roll secrets raises `decoy_used` on its
/// key (off the login's task: it writes). The address and the endpoint, never the role's name.
pub fn tell_postgres_decoys(control: &pg_control::Control, secrets: Arc<Secrets>) {
    control.on_decoy_login(move |login| {
        let (s, login) = (secrets.clone(), login.clone());
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn_blocking(move || {
            let ip = login.peer.map(|p| p.to_string());
            if let Err(e) = s.decoy_used("postgres", &decoy_handle(&login.project_id, &login.role), ip.as_deref(), &login.endpoint_id) {
                tracing::warn!(endpoint = %login.endpoint_id, "raising a decoy role's alert failed: {e}");
            }
        });
    });
}

/// How roll secrets names a Postgres decoy role: what it's planted as and what its logins report.
fn decoy_handle(project: &str, role: &str) -> String {
    format!("{project}/{role}")
}

/// roll's OIDC issuer for GCP and Azure (roll-secrets' issuer.rs): where clouds reach rolld.
fn issuer_url(args: &crate::Args) -> String {
    let api = args.code_public_url.clone().unwrap_or_else(|| format!("http://{}:{}", args.public_host, args.api.port()));
    format!("{}/v1/secrets/oidc", api.trim_end_matches('/'))
}

/// How many leaked live links' rotations one node runs at once (each waits on its product).
const LEAK_ROTATIONS_PER_NODE: usize = 4;

fn queue_worker(secrets: Arc<Secrets>, cluster: Arc<roll_cluster::Cluster>, queue: roll_secrets::Sweep) {
    let mut work = secrets.worker(queue);
    tokio::spawn(async move {
        loop {
            let mut delay = code_sql::Worker::SAFETY;
            if cluster.singleton(queue.channel()) {
                let s = secrets.clone();
                let pass = tokio::task::spawn_blocking(move || {
                    let swept = s.sweep_queue(queue)?;
                    if swept.failed > 0 {
                        tracing::warn!(?queue, ?swept, "roll secrets: some background work failed");
                    }
                    s.sweep_delay(queue)
                }).await;
                delay = match pass {
                    Ok(Ok(d)) => d,
                    Ok(Err(Error::Unavailable(_))) => code_sql::Worker::SAFETY,
                    Ok(Err(e)) => {
                        tracing::warn!(?queue, "roll secrets: sweeping failed: {e}");
                        std::time::Duration::from_secs(5)
                    }
                    Err(e) => {
                        tracing::warn!(?queue, "roll secrets: sweeping panicked: {e}");
                        std::time::Duration::from_secs(5)
                    }
                };
            }
            work.wait(delay).await;
        }
    });
}

fn sweeper(s: Arc<Secrets>, cluster: Arc<roll_cluster::Cluster>, what: &'static str, pass: fn(&Secrets) -> roll_secrets::Result<roll_secrets::Swept>) {
    tokio::spawn(async move {
        let key = format!("secrets:{what}");
        code_sql::started().await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if !cluster.singleton(&key) {
                continue;
            }
            let s = s.clone();
            match tokio::task::spawn_blocking(move || pass(&s)).await {
                Ok(Ok(w)) if w.failed > 0 => tracing::warn!(?w, what, "roll secrets: some background work failed"),
                Ok(Err(Error::Unavailable(_))) | Ok(Ok(_)) => {}
                Ok(Err(e)) => tracing::warn!(what, "roll secrets: sweeping failed: {e}"),
                Err(e) => tracing::warn!(what, "roll secrets: sweeping panicked: {e}"),
            }
        }
    });
}

/// The provider for a kind roll apps links with credentials of its own (a bucket's key, a
/// stream's or a NoSQL database's), over rolld's own API: issued and revoked as roll secrets'
/// managed links are (`apps::RollResources`). `search`: the guard a search link reads and issues
/// through ([`SearchGuard`]); only revoking goes without it, since ending a credential always
/// works.
pub fn link_provider(api: &Api, kind: &str, search: Option<Arc<SearchGuard>>) -> Option<Arc<dyn LinkProvider>> {
    match kind {
        "bucket" => Some(Arc::new(Bucket(api.clone()))),
        "stream" => Some(Arc::new(Stream(api.clone()))),
        "nosql" => Some(Arc::new(Nosql(api.clone()))),
        // A token, and a user, of the link's own.
        "sqlite" => Some(Arc::new(Sqlite(api.clone()))),
        "mysql" => Some(Arc::new(Mysql(api.clone()))),
        // A vhost user of the link's own (`AMQP_URL`), never the vhost's admin.
        "queue" => Some(Arc::new(Queue(api.clone()))),
        // A data-only key of the cluster's own (`ELASTICSEARCH_API_KEY`, or an OpenSearch-flavor
        // cluster's internal user), never its password.
        "search" => Some(Arc::new(Search(api.clone(), Default::default(), search))),
        _ => None,
    }
}

/// Where roll apps runs, whose deployments may log in with a Postgres link's credential
/// ([`Postgres`]'s rotation).
#[derive(Clone)]
pub enum AppsAt {
    /// On this node: it says which services link a database, and which environments run with a
    /// branch of it.
    Here(Arc<apps_control::Apps>),
    /// Not on this node: the fleet says whether another node runs it ([`apps_control::rotate::runs_on`]).
    Not(Arc<roll_cluster::Cluster>),
}

/// The link providers of every product rolld serves.
fn links(api: Api, search: Option<Arc<SearchGuard>>, apps: Option<AppsAt>, pg: Option<PgSql>) -> Links {
    let mut l = Links::default();
    l.register(Arc::new(Postgres(api.clone(), apps, pg)));
    l.register(Arc::new(Redis(api.clone())));
    l.register(Arc::new(Stream(api.clone())));
    l.register(Arc::new(Bucket(api.clone())));
    l.register(Arc::new(Nosql(api.clone())));
    l.register(Arc::new(Sqlite(api.clone())));
    l.register(Arc::new(Mysql(api.clone())));
    l.register(Arc::new(Queue(api.clone())));
    l.register(Arc::new(Search(api, Default::default(), search)));
    l
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn text(v: &Json, field: &str) -> roll_secrets::Result<Value> {
    v.pointer(field).and_then(Json::as_str).map(Value::new).ok_or_else(|| Error::Link(format!("the product didn't return {}", field.trim_start_matches('/'))))
}

/// A URL's parts: user, password, host, port, path without `/`.
fn url_part(u: &str, part: &str) -> roll_secrets::Result<Value> {
    let parsed = url::Url::parse(u).map_err(|_| Error::Link("the product's URL doesn't parse".into()))?;
    let s = match part {
        "host" => parsed.host_str().unwrap_or_default().to_string(),
        "port" => parsed.port_or_known_default().map(|p| p.to_string()).unwrap_or_default(),
        "user" => url::form_urlencoded::parse(parsed.username().as_bytes()).map(|(k, _)| k.into_owned()).next().unwrap_or_default(),
        "password" => parsed.password().map(|p| url::form_urlencoded::parse(p.as_bytes()).map(|(k, _)| k.into_owned()).collect::<String>()).unwrap_or_default(),
        "database" => parsed.path().trim_start_matches('/').to_string(),
        _ => return Err(Error::BadRequest(format!("no URL part {part}"))),
    };
    Ok(Value::new(s))
}

/// Random lowercase letters and digits for names and passwords the provider makes.
fn random(n: usize) -> String {
    roll_secrets::names::new_id("x", n)[2..].to_string()
}

const LIVE: &[Mode] = &[Mode::Live];
const ISSUED: &[Mode] = &[Mode::Managed, Mode::Dynamic];

const fn live(field: &'static str, label: &'static str, secret: bool, suggest: &'static str) -> Field {
    Field { field, label, modes: LIVE, secret, suggest, credential: None }
}

const fn issued(field: &'static str, label: &'static str, secret: bool, suggest: &'static str, credential: &'static str) -> Field {
    Field { field, label, modes: ISSUED, secret, suggest, credential: Some(credential) }
}

/// What linking `link` to a resource of one of roll's products asks of its writer on that resource
/// ([`LinkProvider::link_asks`]), named as roll apps' links name it (`catalog::link_target`):
/// `read` for where it is (a host, a bucket's name), `reveal` for a credential, live or issued, as
/// a roll apps link does, and `more` beside it for an issued one that may do more than read and
/// write the data (a bucket's admin key, a search key that deletes indices).
fn canvas_asks(kind: &str, fields: &[Field], link: &Link, more: &[roll_auth::scope::Action]) -> Option<ResourceAsks> {
    use roll_auth::scope::Action as A;
    let (product, rkind) = roll_access::catalog::link_target(kind)?;
    let credential = link.mode != Mode::Live || fields.iter().any(|f| f.field == link.field && f.secret);
    let mut actions = vec![if credential { A::Reveal } else { A::Read }];
    if link.mode != Mode::Live {
        for a in more {
            if !actions.contains(a) {
                actions.push(*a);
            }
        }
    }
    Some(ResourceAsks { product, kind: rkind, actions })
}

/// A Postgres link's `permission`: `read`, or `write` (the default), which also has the branch's
/// own role's rights. Anything else is refused, never taken for write.
fn pg_writes(link: &Link) -> roll_secrets::Result<bool> {
    match link.options.get("permission") {
        None | Some(Json::Null) => Ok(true),
        Some(Json::String(p)) if p == "read" => Ok(false),
        Some(Json::String(p)) if p == "write" => Ok(true),
        Some(_) => Err(Error::BadRequest("a postgres link's permission is read or write (left out: write)".into())),
    }
}

/// A bucket link's `permission`: `read`, `write` (the default) or `admin`, as roll storage's keys
/// take it. Anything else is refused when the link is written.
fn bucket_permission(link: &Link) -> roll_secrets::Result<&str> {
    match link.options.get("permission") {
        None | Some(Json::Null) => Ok("write"),
        Some(Json::String(p)) if matches!(p.as_str(), "read" | "write" | "admin") => Ok(p.as_str()),
        Some(_) => Err(Error::BadRequest("a bucket link's permission is read, write or admin (left out: write)".into())),
    }
}

/// Postgres: the branch's connection string (live), and roles of their own (managed or dynamic,
/// made with `CREATE ROLE … VALID UNTIL` through the console's query route). Option `branch`
/// (default `main`); option `permission` `read` or `write` (default) for a role.
///
/// Never the project's superuser `roll`: a linked value goes to code, and a superuser's
/// `COPY … PROGRAM` is a shell in the compute. Every credential is the branch's own role's
/// (pg-control's app role: it owns the app's database and objects, isn't a superuser and holds
/// none of the roles that run programs or read the server's files) or a role made for the link.
/// Rotating a live link re-passwords the branch's role ([`LinkProvider::rotate_source`]), through
/// roll apps when one of its services holds it. `.1`: where roll apps runs (`None`: a provider
/// that never rotates, a data copy's). `.2`: roll Postgres' own SQL on this node
/// (`SqlAs::Internal`, [`PgSql`]), which a role link's roles are made, renewed and dropped with;
/// `None` where roll Postgres doesn't run here.
struct Postgres(Api, Option<AppsAt>, Option<PgSql>);

/// roll's own SQL on one endpoint as the project's superuser, through pg-control's
/// `SqlAs::Internal` in process: its session resolves only the catalog's names and fires no
/// trigger of the owner's. Never the console's query route: that's the operator's SQL, which on a
/// project with members runs as the branch's own role (docs/members.md), and roll's would fail
/// there. `None` when the endpoint is gone.
pub type PgSql = Arc<dyn Fn(&str, &str) -> roll_secrets::Result<Option<Rows>> + Send + Sync>;

/// [`PgSql`] on this node's roll Postgres. Made on the runtime, called from a blocking thread.
pub fn pg_sql(c: Arc<pg_control::Control>) -> PgSql {
    let rt = tokio::runtime::Handle::current();
    Arc::new(move |endpoint: &str, sql: &str| match rt.block_on(c.query(endpoint, sql, pg_control::SqlAs::Internal)) {
        Ok(results) => Ok(Some(results.into_iter().flat_map(|r| r.rows).collect())),
        Err(pg_control::control::ControlError::NotFound(_)) => Ok(None),
        Err(e) => Err(Error::Link(e.to_string())),
    })
}

impl Postgres {
    /// roll's own SQL on `endpoint` ([`PgSql`]).
    fn sql(&self, endpoint: &str, sql: &str) -> roll_secrets::Result<Option<Rows>> {
        match &self.2 {
            Some(f) => f(endpoint, sql),
            None => Err(Error::Link("roll Postgres doesn't run on this node: a role link's roles are made where it does".into())),
        }
    }

    fn branch(&self, project: &str, link: &Link) -> roll_secrets::Result<Json> {
        Self::branch_of(&self.0.call(Method::GET, &format!("/v1/projects/{}", enc(project)), None)?, project, link)
    }

    /// The link's branch in `p`, the project as `GET /v1/projects/{project}` answers it.
    fn branch_of(p: &Json, project: &str, link: &Link) -> roll_secrets::Result<Json> {
        let want = link.options.get("branch").and_then(Json::as_str).unwrap_or("main");
        p["branches"].as_array().into_iter().flatten().find(|b| b["name"] == want || b["id"] == want).cloned().ok_or_else(|| Error::Link(format!("postgres {project} has no branch {want}")))
    }

    /// The branch's connection string as its own role, made the first time a link needs it
    /// (which also gives it what the superuser made in the app's schemas). `again`: ask for
    /// the role again even if the branch has one, so it takes what the superuser made since.
    /// A read doesn't: asking wakes the compute, and a read happens on every resolve.
    fn app_uri(&self, project: &str, branch: &Json, again: bool) -> roll_secrets::Result<String> {
        if let (false, Some(uri)) = (again, branch["app_connection_uri"].as_str()) {
            return Ok(uri.to_string());
        }
        let id = branch["id"].as_str().ok_or_else(|| Error::Link(format!("postgres {project}'s branch has no id")))?;
        let made = self.0.call(Method::POST, &format!("/v1/projects/{}/branches/{}/app-role", enc(project), enc(id)), Some(json!({})))?;
        made["app_connection_uri"].as_str().map(str::to_string).ok_or_else(|| Error::Link(format!("postgres {project}'s branch has no role of its own")))
    }

    /// A lease's handle, checked before any SQL runs on its word as the superuser: its role is
    /// one `issue` makes ([`issued_role`]) and its endpoint is a branch's of the linked project.
    /// One that names neither is an error. [`Held::Gone`]: the project
    /// (roll Postgres's own 404, [`product_gone`]) or the branch is gone, and its endpoint with
    /// every role on it, so there's nothing left to end. A role name roll didn't make is refused
    /// whatever else is gone.
    fn handle<'a>(&self, project: &str, h: &'a Json) -> roll_secrets::Result<Held<'a>> {
        let of = format!("postgres {project}");
        let (role, endpoint) = (named(h, "role", &of)?, named(h, "endpoint", &of)?);
        if !issued_role(role) {
            return Err(Error::Internal("a lease names a role roll didn't make".into()));
        }
        let path = format!("/v1/projects/{}", enc(project));
        let p = match self.0.call_status(Method::GET, &path, None)? {
            (s, v) if product_gone(s, &v) => return Ok(Held::Gone),
            (s, v) if !s.is_success() => return Err(not_done("GET /v1/projects/{id}", s, &v)),
            (_, v) => v,
        };
        if !p["branches"].as_array().into_iter().flatten().any(|b| b["endpoint"]["id"] == endpoint) {
            return Ok(Held::Gone);
        }
        Ok(Held::Role(role, endpoint))
    }

    /// A data copy's role on the link's branch, by the name it was given before it exists
    /// ([`postgres_copy_handle`]), not made yet: the endpoint it goes on, the SQL that makes it,
    /// and its connection string. It writes rows anywhere (`pg_write_all_data`, which reads
    /// nothing), reads the app's tables as `roll_reader` does (never `pg_read_all_data`, which
    /// reads the catalogs' credentials: a subscription's connection string, `pg_authid`), creates
    /// in `public` and in the database (schemas, trusted extensions), as loading a dump needs,
    /// and `roll_reader` reads what it makes. Never a member of the branch's own role: what it
    /// makes goes to `roll_owner` when it ends, and the tables already there aren't a copy's.
    fn copy_role_sql(&self, r#ref: &str, role: &str, ttl_minutes: u64) -> roll_secrets::Result<(String, String, String)> {
        let b = self.branch(r#ref, &copy_link(r#ref))?;
        let endpoint = b["endpoint"]["id"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no endpoint")))?.to_string();
        // The branch's database, by the name its URL connects to (quoted as an identifier).
        let uri = b["connection_uri"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no endpoint")))?;
        let db = url::Url::parse(uri).ok().map(|u| u.path().trim_start_matches('/').to_string()).filter(|d| !d.is_empty()).ok_or_else(|| Error::Link("the branch's URL names no database".into()))?;
        let password = random(32);
        let until = chrono::Utc::now().checked_add_signed(chrono::Duration::minutes(ttl_minutes as i64 + 5)).unwrap_or_else(chrono::Utc::now).to_rfc3339();
        let url = role_url(&b, role, &password)?;
        // The SCRAM verifier, not the password: a statement that fails is logged by the compute.
        let sql = format!(
            "{} CREATE ROLE {role} LOGIN PASSWORD '{}' VALID UNTIL '{until}'; GRANT roll_reader, pg_write_all_data TO {role}; GRANT ALL ON SCHEMA public TO {role}; GRANT CREATE ON DATABASE \"{}\" TO {role}; {}{}",
            pg_control::roles::READER_SQL,
            pg_control::roles::scram_verifier(&password),
            db.replace('"', "\"\""),
            pg_control::roles::reader_reads_sql(role),
            pg_control::roles::no_predefined_but_sql(role, &["pg_write_all_data"]),
        );
        Ok((endpoint, sql, url))
    }
}

/// What a Postgres lease's handle names now ([`Postgres::handle`]).
enum Held<'a> {
    /// Its project or branch is gone, and the role with its endpoint.
    Gone,
    /// The role, on this endpoint of the linked project.
    Role(&'a str, &'a str),
}

/// Whether `role` is a name `issue` makes: `roll_` and 12 lowercase letters and digits, which
/// also means nothing to escape. No other role is altered or dropped on a handle's word: not
/// `roll_owner`, a branch's own role, or a role roll Postgres makes for a query.
fn issued_role(role: &str) -> bool {
    role.strip_prefix("roll_").is_some_and(|r| r.len() == 12 && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// A branch's connection string with `role` and `password` in place of its own (its own role's
/// string where it has one, and no role is made to read it): what a role's URL and a decoy's
/// both are, so one reads as the other.
fn role_url(branch: &Json, role: &str, password: &str) -> roll_secrets::Result<String> {
    let base = branch["app_connection_uri"].as_str().or(branch["connection_uri"].as_str()).ok_or_else(|| Error::Link("the branch has no endpoint".into()))?;
    let mut url = url::Url::parse(base).map_err(|_| Error::Link("the branch's URL doesn't parse".into()))?;
    let _ = url.set_username(role);
    let _ = url.set_password(Some(password));
    Ok(url.to_string())
}

/// roll's own SQL on one endpoint as the project's superuser, for a data copy: pg-control's
/// `SqlAs::Internal` (rolld's `apps` runs it in process), whose session resolves only the
/// catalog's names from its first statement on (`pg_control::roles::CATALOG_ONLY`, set at
/// connect). Never the console's query route: its superuser SQL is the operator's
/// (`SqlAs::Owner`) and keeps the `search_path` the database's owner, a role the app has, may
/// set. Every row of every statement's result; `None` when the endpoint is gone.
pub type Internal<'a> = &'a dyn Fn(&str, &str) -> roll_secrets::Result<Option<Rows>>;

/// Every row of every statement's result, as text.
pub type Rows = Vec<Vec<Option<String>>>;

/// What starts every statement a copy runs as the superuser ([`Internal`]): the catalog's names
/// only (as the connection already has it), and no trigger the database's owner made fires.
const COPY_SESSION: &str = "SET search_path = pg_catalog, pg_temp; SET session_replication_role = replica;";

/// What ends a data copy's role on a Postgres project's main branch (roll apps' `data copy`),
/// named before the role exists, so whoever records it can end the role whatever happens to
/// the process that makes it: the role's name, its endpoint, and `app_roles` (the roles the app
/// signs in to this database as, which [`postgres_end_copy_role`] lets change what the copy
/// made). Nothing is made here.
pub fn postgres_copy_handle(api: &Api, r#ref: &str, app_roles: &[String]) -> roll_secrets::Result<Json> {
    let b = Postgres(api.clone(), None, None).branch(r#ref, &copy_link(r#ref))?;
    let endpoint = b["endpoint"]["id"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no endpoint")))?;
    Ok(json!({ "role": format!("roll_{}", random(12)), "endpoint": endpoint, "app_roles": app_roles.iter().filter(|r| plain_role(r)).take(8).collect::<Vec<_>>() }))
}

/// The role [`postgres_copy_handle`] named, made ([`Internal`]): as a managed link's role with
/// `write`, and it may create in the database, good for `ttl_minutes` (the role's `VALID UNTIL`,
/// should nothing end it: that stops its logins, the role stays until
/// [`postgres_end_copy_role`]). Its connection string.
pub fn postgres_copy_role(api: &Api, internal: Internal, r#ref: &str, handle: &Json, ttl_minutes: u64) -> roll_secrets::Result<Value> {
    let (role, endpoint) = copy_handle(handle)?;
    let (made_on, sql, url) = Postgres(api.clone(), None, None).copy_role_sql(r#ref, role, ttl_minutes)?;
    // Made only where the handle says, or its end would look for it somewhere else.
    if made_on != endpoint {
        return Err(Error::Link(format!("postgres {ref}'s endpoint changed before the copy's role was made")));
    }
    internal(endpoint, &format!("{COPY_SESSION} {sql}"))?.ok_or_else(|| Error::Link(format!("postgres {ref}'s endpoint is gone")))?;
    Ok(Value::new(url))
}

/// A copy's role as a link: the main branch's, with write.
fn copy_link(r#ref: &str) -> Link {
    Link { kind: "postgres".into(), r#ref: r#ref.to_string(), field: "role_url".into(), mode: Mode::Dynamic, options: Default::default() }
}

/// A role's name that needs no quoting anywhere (lowercase letters, digits and `_`, as Postgres
/// folds an unquoted one), and isn't one of Postgres' own.
fn plain_role(role: &str) -> bool {
    let b = role.as_bytes();
    !b.is_empty() && b.len() <= 63 && !b[0].is_ascii_digit() && !role.starts_with("pg_") && b.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// A copy's role and endpoint from its handle: only a role roll made ([`issued_role`]), as
/// `revoke` checks a lease's.
fn copy_handle(handle: &Json) -> roll_secrets::Result<(&str, &str)> {
    let (Some(role), Some(endpoint)) = (handle["role"].as_str(), handle["endpoint"].as_str()) else { return Err(Error::Internal("a copy's handle names no role".into())) };
    if !issued_role(role) {
        return Err(Error::Internal("a copy's handle names a role roll didn't make".into()));
    }
    Ok((role, endpoint))
}

/// The extensions a copy's source uses (`name`, the schema it's in there), made on the copy's
/// endpoint before the restore, as the project's owner ([`Internal`]): the copy's own role may
/// only make trusted ones, and a dump's `CREATE EXTENSION` fails on one that's there already
/// (its `COMMENT ON EXTENSION` is the owner's). Only extensions the compute has
/// (`pg_available_extensions`), each in its source's schema, made when it isn't `public`. An
/// extension's own objects stay the project's `roll`'s, as any extension's are. The
/// names come from the source's server: they're only ever compared with the compute's own list
/// or written as quoted identifiers of plain characters. What couldn't be made, each with why;
/// when any is missing nothing is made.
pub fn postgres_copy_extensions(internal: Internal, handle: &Json, extensions: &[(String, String)]) -> roll_secrets::Result<Vec<(String, String)>> {
    let (_, endpoint) = copy_handle(handle)?;
    let query = |sql: &str| internal(endpoint, sql)?.ok_or_else(|| Error::Link("the copy's database is gone".into()));
    let plain = |s: &str, more: &[u8]| !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || more.contains(&b));
    let has = query("SELECT name FROM pg_catalog.pg_available_extensions")?;
    let has: Vec<&str> = has.iter().filter_map(|row| row.first()?.as_deref()).collect();
    let mut unmade: Vec<(String, String)> = Vec::new();
    for (name, schema) in extensions {
        if !plain(name, b"-") || !plain(schema, b"") || (schema.starts_with("pg_") && schema != "pg_catalog") {
            unmade.push((name.clone(), "its name or its schema's isn't one a copy makes".into()));
        } else if !has.contains(&name.as_str()) {
            unmade.push((name.clone(), "roll Postgres doesn't have it".into()));
        }
    }
    if !unmade.is_empty() {
        return Ok(unmade);
    }
    for (name, schema) in extensions {
        if let Err(e) = query(&copy_extension_sql(name, schema)) {
            unmade.push((name.clone(), e.to_string()));
        }
    }
    Ok(unmade)
}

/// One of a copy's extensions made as the superuser (`name` and `schema` are plain, checked by
/// [`postgres_copy_extensions`]). An extension in `pg_catalog` on the source sets its own
/// schema, or was put there: no other is named. A schema made for one is the owner role's, as
/// what the copy makes will be.
///
/// An extension's script runs as the superuser with `search_path` set to its schema (then
/// `pg_temp`), and `public`, or a schema that's there already, is the app's to write: a function
/// or an operator of its own there that fits an unqualified call better than `pg_catalog`'s
/// would run as the superuser. So one is made only while its schema holds no routine, operator
/// or type that's neither a superuser's nor an extension's (an enum, a domain, a table's own row
/// type and an array bring no code, and can't stand in for a name the script means), checked
/// under a lock on the catalogs that hold them (`SHARE`: nobody adds one, or moves one in, until
/// the extension is made, and one being added now is waited for), and refused otherwise. Making
/// it in a schema of roll's own and moving it after was the other way, but PostGIS and
/// TimescaleDB, the extensions people most often bring, can't be moved. One that's there
/// already is left as it is.
fn copy_extension_sql(name: &str, schema: &str) -> String {
    if schema == "pg_catalog" {
        return format!("{COPY_SESSION} CREATE EXTENSION IF NOT EXISTS \"{name}\" CASCADE");
    }
    let make_schema = if schema == "public" { String::new() } else { format!("{OWNER_ROLE} EXECUTE 'CREATE SCHEMA IF NOT EXISTS \"{schema}\" AUTHORIZATION roll_owner';") };
    let foreign = |catalog: &str, oid: &str, namespace: &str, owner: &str, more: &str| {
        format!(
            "SELECT x.{oid} FROM pg_catalog.{catalog} x JOIN pg_catalog.pg_namespace n ON n.oid = x.{namespace} JOIN pg_catalog.pg_roles o ON o.oid = x.{owner} \
             WHERE n.nspname = '{schema}' AND NOT o.rolsuper {more} \
             AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.{catalog}'::pg_catalog.regclass AND d.objid = x.{oid} AND d.deptype = 'e')"
        )
    };
    let types = "AND x.typtype NOT IN ('e', 'd') AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_type el WHERE el.typarray = x.oid) \
                 AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class c WHERE c.oid = x.typrelid AND c.relkind <> 'c')";
    format!(
        "{COPY_SESSION} SET lock_timeout = '10s'; \
         DO $roll$ DECLARE n bigint; BEGIN \
           IF EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = '{name}') THEN RETURN; END IF; \
           {make_schema} \
           LOCK TABLE pg_catalog.pg_proc, pg_catalog.pg_operator, pg_catalog.pg_type IN SHARE MODE; \
           SELECT count(*) INTO n FROM ({} UNION ALL {} UNION ALL {}) f; \
           IF n > 0 THEN \
             RAISE EXCEPTION '{schema} holds % routines, operators or types of the app''s own, which a superuser''s CREATE EXTENSION would see: move them out, or make it yourself', n; \
           END IF; \
           EXECUTE 'CREATE EXTENSION \"{name}\" WITH SCHEMA \"{schema}\" CASCADE'; \
         END $roll$;",
        foreign("pg_proc", "oid", "pronamespace", "proowner", ""),
        foreign("pg_operator", "oid", "oprnamespace", "oprowner", ""),
        foreign("pg_type", "oid", "typnamespace", "typowner", types),
    )
}

/// End a role [`postgres_copy_role`] made, in one transaction ([`Internal`]): its sessions
/// ended, what it made (a dump's tables, functions, schemas) given to the database's owner role,
/// then dropped. A role that was never made, or is gone already, is ended too: it runs any
/// number of times.
///
/// Never to the project's superuser this runs as: a dump holds whatever its source's server
/// said, and a `SECURITY DEFINER` function owned by a superuser is the superuser's rights for
/// whoever may call it. `roll_owner` is no superuser and has no login; SQL that may write runs
/// as a member of it. Only the role is made here ([`OWNER_ROLE`], as a lease's `revoke` makes
/// it), never all of `pg_control::roles::OWNER_SQL`: that takes the database and the
/// superuser's own objects and sets the drop guard, which is a writer's query's to ask for, not
/// a copy's.
///
/// Who changes what was moved in afterwards joins `roll_owner`: the database's owner (`datdba`:
/// the link's own `DATABASE_URL`, the main branch's role), which [`OWNER_ROLE`] grants it
/// whether or not `roll_owner` was there when that role was made; and the handle's
/// `app_roles`, those that are logins of the database with write on all its data already and
/// no attribute above that.
pub fn postgres_end_copy_role(internal: Internal, handle: &Json) -> roll_secrets::Result<()> {
    let (role, endpoint) = copy_handle(handle)?;
    let apps: Vec<&str> = handle["app_roles"].as_array().into_iter().flatten().filter_map(Json::as_str).filter(|r| plain_role(r) && *r != role).collect();
    let sql = format!(
        "{COPY_SESSION} \
         DO $roll$ DECLARE r record; BEGIN \
           {OWNER_ROLE} \
           IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN \
             PERFORM pg_terminate_backend(pid, 5000) FROM pg_stat_activity WHERE usename = '{role}'; \
             EXECUTE 'REASSIGN OWNED BY {role} TO roll_owner'; EXECUTE 'DROP OWNED BY {role}'; EXECUTE 'DROP ROLE {role}'; \
           END IF; \
           FOR r IN SELECT rolname FROM pg_roles WHERE rolname = ANY ('{{{apps}}}'::text[]) AND rolcanlogin \
               AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls) \
               AND pg_has_role(oid, 'pg_write_all_data', 'MEMBER') AND NOT pg_has_role(oid, 'roll_owner', 'MEMBER') LOOP \
             EXECUTE format('GRANT roll_owner TO %I' || CASE WHEN current_setting('server_version_num')::int >= 160000 THEN ' WITH INHERIT TRUE, SET FALSE' ELSE '' END, r.rolname); \
           END LOOP; \
         END $roll$;",
        apps = apps.join(","),
    );
    // An endpoint that's gone took its roles with it: nothing is left to end.
    internal(endpoint, &sql).map(drop)
}

impl LinkProvider for Postgres {
    fn kind(&self) -> &str {
        "postgres"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("url", "Connection string", true, "DATABASE_URL"),
            live("host", "Host", false, "PGHOST"),
            live("port", "Port", false, "PGPORT"),
            live("user", "User", false, "PGUSER"),
            live("password", "Password", true, "PGPASSWORD"),
            live("database", "Database", false, "PGDATABASE"),
            issued("role_url", "Connection string for a role of its own", true, "DATABASE_URL", "role"),
            issued("role_user", "Role name", false, "PGUSER", "role"),
            issued("role_password", "Role password", true, "PGPASSWORD", "role"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        // A role of the app's own, never the project's password.
        &[("role_url", Mode::Managed)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/projects/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    /// `reveal` for a credential, and `write` too where the role it hands out can write: the
    /// branch's own role (`url`, `user`, `password`, which owns the app's objects) and an issued
    /// role with `permission: write` (the default). A member who may only read the database
    /// never links a role that writes it (docs/members.md).
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        let mut asks = canvas_asks(self.kind(), self.fields(), link, &[])?;
        let writes = match link.field.as_str() {
            "url" | "user" | "password" => true,
            f if f.starts_with("role_") => pg_writes(link).unwrap_or(true),
            _ => false,
        };
        if writes && !asks.actions.contains(&roll_auth::scope::Action::Write) {
            asks.actions.push(roll_auth::scope::Action::Write);
        }
        Some(asks)
    }
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        if link.options.get("branch").is_some_and(|b| !b.is_string()) {
            return Err(Error::BadRequest("a postgres link's branch is a branch's name or id".into()));
        }
        pg_writes(link).map(|_| ())
    }
    fn read(&self, r#ref: &str, field: &str, link: &Link) -> roll_secrets::Result<Value> {
        self.read_in(r#ref, field, link, &mut ReadMemo::default())
    }
    /// A folder's `url`, `host`, `user`… read in one resolve ask for the project (and the
    /// branch's role) once.
    fn read_in(&self, r#ref: &str, field: &str, link: &Link, reads: &mut ReadMemo) -> roll_secrets::Result<Value> {
        let p = reads.get(format!("GET /v1/projects/{ref}"), || self.0.call(Method::GET, &format!("/v1/projects/{}", enc(r#ref)), None))?;
        let b = Self::branch_of(&p, r#ref, link)?;
        match field {
            // Where the branch is, which names no role: read as it is, and no role is made for it.
            "host" | "port" | "database" => url_part(b["connection_uri"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no endpoint")))?, field),
            // Who to be: the branch's own role, never the project's superuser.
            "url" | "user" | "password" => {
                let uri = reads.get(format!("app role {ref} {}", b["id"]), || self.app_uri(r#ref, &b, false).map(Json::String))?;
                let uri = uri.as_str().unwrap_or_default();
                if field == "url" { Ok(Value::new(uri)) } else { url_part(uri, field) }
            }
            f => Err(Error::BadRequest(format!("postgres has no field {f}"))),
        }
    }
    fn issue(&self, r#ref: &str, _: &str, link: &Link, _: &str, ttl: Option<u64>) -> roll_secrets::Result<Issued> {
        let b = self.branch(r#ref, link)?;
        let endpoint = b["endpoint"]["id"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no endpoint")))?.to_string();
        // Only letters and digits we made: nothing to escape.
        let role = format!("roll_{}", random(12));
        let password = random(32);
        let until = match ttl {
            Some(m) => format!("VALID UNTIL '{}'", chrono::Utc::now().checked_add_signed(chrono::Duration::minutes(m as i64 + 5)).unwrap_or_else(chrono::Utc::now).to_rfc3339()),
            None => String::new(),
        };
        // Never a predefined role (checked once the grants are made): `pg_read_all_data` reads
        // the catalogs' credentials (a subscription's connection string, user mappings' options,
        // `pg_authid`'s verifiers), and `pg_write_all_data` would make it a role no writer may
        // join once a migration made it an owner.
        // A role that may write has the branch's role's rights (and through it `roll_owner`'s,
        // which takes what revoked roles made): it reads and writes the app's tables, and a
        // migration alters tables it didn't make. Its rights, not its name (`SET FALSE`): what
        // this role makes is its own until it's revoked, and `roll_reader` reads it.
        // A role that only reads is `roll_reader`'s (`pg_control::roles::READER_SQL`): `SELECT`
        // on what the app's roles own, row security as theirs, no owner's rights. The branch's
        // own role isn't made (or asked to take the superuser's tables) for it, so a table the
        // superuser still owns isn't readable until it is.
        let grants = match pg_writes(link)? {
            false => format!("{} GRANT roll_reader TO {{r}};", pg_control::roles::READER_SQL),
            true => {
                let owner = url_part(&self.app_uri(r#ref, &b, true)?, "user")?;
                let owner = format!("\"{}\"", owner.expose().replace('"', "\"\""));
                format!("{} GRANT ALL ON SCHEMA public TO {{r}}; GRANT {owner} TO {{r}} WITH INHERIT TRUE, SET FALSE; {}", pg_control::roles::READER_SQL, pg_control::roles::reader_reads_sql("{r}"))
            }
        }
        .replace("{r}", &role);
        let url = role_url(&b, &role, &password)?;
        // The SCRAM verifier, not the password: a statement that fails is logged by the compute.
        let sql = format!("{CATALOG_ONLY} CREATE ROLE {role} LOGIN PASSWORD '{}' {until}; {grants} {}", pg_control::roles::scram_verifier(&password), pg_control::roles::no_predefined_sql(&role));
        self.sql(&endpoint, &sql)?.ok_or_else(|| Error::Link(format!("postgres {ref}'s endpoint is gone")))?;
        let parts = BTreeMap::from([
            ("role_url".to_string(), Value::new(url)),
            ("role_user".to_string(), Value::new(role.clone())),
            ("role_password".to_string(), Value::new(password)),
        ]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "role": role, "endpoint": endpoint }) })
    }
    /// A decoy role (docs/secrets.md, "Decoys"): named and passworded as `issue`'s roles are, in
    /// the root branch's connection string ([`role_url`], as theirs: the same host and shape,
    /// and nothing of the project's own role). roll Postgres keeps no password for it: the proxy
    /// refuses every login, as a wrong password, and reports it ([`tell_postgres_decoys`]).
    fn plant_decoy(&self, r#ref: &str) -> roll_secrets::Result<Planted> {
        let p = self.0.call(Method::GET, &format!("/v1/projects/{}", enc(r#ref)), None)?;
        let root = p["branches"].as_array().into_iter().flatten().find(|b| b["parent_id"].is_null());
        let role = format!("roll_{}", random(12));
        let value = role_url(root.ok_or_else(|| Error::Link(format!("postgres {ref} has no endpoint")))?, &role, &random(32))?;
        self.0.call(Method::POST, &format!("/v1/projects/{}/decoy-roles", enc(r#ref)), Some(json!({ "role": role })))?;
        Ok(Planted { value: Value::new(value), handle: decoy_handle(r#ref, &role) })
    }
    fn remove_decoy(&self, handle: &str) -> roll_secrets::Result<()> {
        let (project, role) = handle.split_once('/').ok_or_else(|| Error::Internal("a postgres decoy's handle is project/role".into()))?;
        self.0.delete_gone(&format!("/v1/projects/{}/decoy-roles/{}", enc(project), enc(role)))
    }
    /// A renewed lease: the role's `VALID UNTIL` follows (with the same 5 minutes of slack).
    fn renew(&self, r#ref: &str, h: &Json, until: i64) -> roll_secrets::Result<()> {
        let (role, endpoint) = match self.handle(r#ref, h)? {
            Held::Gone => return Err(Error::Link(format!("postgres {ref}: the lease's branch is gone, and its role with it"))),
            Held::Role(role, endpoint) => (role, endpoint),
        };
        let at = chrono::DateTime::from_timestamp_millis(until + 5 * 60_000).ok_or_else(|| Error::BadRequest("a time out of range".into()))?.to_rfc3339();
        self.sql(endpoint, &format!("{CATALOG_ONLY} ALTER ROLE {role} VALID UNTIL '{at}'"))?.map(drop).ok_or_else(|| Error::Link(format!("postgres {ref}: the lease's endpoint is gone, and its role with it")))
    }
    /// Ends the role's sessions and drops it. What it made (tables from a migration) is given to
    /// the database's owner role first, so revoking a credential never drops data. Never to the
    /// superuser this runs as: a `SECURITY DEFINER` function the role left would then run as
    /// `roll` for every login that may call it (`PUBLIC`, by default), and a view or a trigger
    /// function likewise. Nor to the branch's own role, which owns the whole app: such a function
    /// would run as it for a role that may only read. The branch's role is a member of
    /// `roll_owner` ([`OWNER_ROLE`]), so the tables stay the app's to change.
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        self.revoke_or_gone(r#ref, h).map(|_| ())
    }
    /// A lease whose project or branch is gone ended with it: its role was on that endpoint.
    fn revoke_or_gone(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<bool> {
        let (role, endpoint) = match self.handle(r#ref, h)? {
            Held::Gone => return Ok(true),
            Held::Role(role, endpoint) => (role, endpoint),
        };
        let sql = format!(
            "{CATALOG_ONLY} \
             SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename = '{role}'; \
             DO $$ BEGIN IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN {OWNER_ROLE} EXECUTE 'REASSIGN OWNED BY {role} TO roll_owner'; EXECUTE 'DROP OWNED BY {role}'; EXECUTE 'DROP ROLE {role}'; END IF; END $$;"
        );
        // An endpoint that's gone took the role with it.
        self.sql(endpoint, &sql).map(|rows| rows.is_none())
    }
    /// A new password for the link's branch's own role, which `url`, `user` and `password` then
    /// read, asked as the caller (roll-access decides it on the product, as their own request).
    /// The root branch's role is also every roll apps service's that links the database (one
    /// role, one password, which stops working for new logins at once): with one, the rotation is
    /// roll apps' own (`…/links/postgres/{ref}/rotate`), so it redeploys the service with the new
    /// password before it ends the old one's sessions, and the person needs deploy on the service
    /// as well. With none, pg-control's `app-role {"rotate": true}` (admin on the project, since #1585), which
    /// ends no session. Refused when something of roll apps' runs with the role and it can't
    /// redeploy it: an environment with data of its own on the branch, or roll apps on other
    /// nodes only (this one can't ask which services link it).
    fn rotate_source(&self, r#ref: &str, link: &Link, caller: &roll_secrets::Caller) -> Result<Option<Vec<String>>, SourceFailed> {
        let who = Acting::rotating(caller, &format!("postgres {ref}"))?;
        let b = self.branch(r#ref, link)?;
        let name = b["name"].as_str().unwrap_or_default().to_string();
        let id = b["id"].as_str().ok_or_else(|| Error::Link(format!("postgres {ref}'s branch has no id")))?;
        let services = match &self.1 {
            Some(AppsAt::Here(apps)) => {
                let rt = tokio::runtime::Handle::current();
                let asking = |e: apps_control::Error| Error::Link(format!("asking roll apps what runs with postgres {ref}: {e}"));
                // An environment with data of its own runs with its own branch's role, which
                // roll apps never rotates.
                let held = rt.block_on(apps.environments_holding("postgres", id)).map_err(asking)?;
                if !held.is_empty() {
                    return Err(Error::Conflict("conflict", apps_control::rotate::held_by_environments_refusal(r#ref, &name, &held)).into());
                }
                match b["parent_id"].is_null() {
                    true => rt.block_on(apps.services_linking("postgres", r#ref)).map_err(asking)?,
                    false => vec![],
                }
            }
            Some(AppsAt::Not(cluster)) => {
                if apps_control::rotate::runs_on(cluster).map_err(|e| Error::Unavailable(e.to_string()))? {
                    return Err(Error::Conflict("conflict", apps_control::rotate::runs_elsewhere_refusal(r#ref)).into());
                }
                vec![]
            }
            None => vec![],
        };
        let Some(service) = services.first() else {
            let path = format!("/v1/projects/{}/branches/{}/app-role", enc(r#ref), enc(id));
            let what = format!("rotating postgres {ref}'s branch {name}'s role");
            // A branch that has no role of its own yet gets one first (nobody holds its password).
            if b["app_connection_uri"].as_str().is_none() {
                self.0.rotate_as(&path, json!({}), &who, &what, ROTATE_PASSWORD_WAIT, |_| false)?;
            }
            self.0.rotate_as(&path, json!({ "rotate": true }), &who, &what, ROTATE_PASSWORD_WAIT, |s| s >= 500)?;
            return Ok(Some(vec![format!("postgres {ref}'s branch {name} has a new password for its own role, and no roll apps service links it: anything else {RECONNECT}; sessions open with the old one stay until they disconnect")]));
        };
        // roll apps answers a 409 for a redeploy that failed, which may keep the new password.
        let through = format!("rotating postgres {ref}'s credential through roll apps' service {service}");
        let v = self.0.rotate_as(&format!("/v1/apps/services/{}/links/postgres/{}/rotate", enc(service), enc(r#ref)), json!({}), &who, &through, ROTATE_THROUGH_APPS_WAIT, |s| s == 409 || s >= 500)?;
        Ok(Some(rotated_through_apps(service, &v)))
    }
}

/// What a Postgres link's caller is told after roll apps rotated the credential its service holds
/// (`v`: apps' answer, `{deployments: [{environment, id, status}], live}`; it refuses a database's
/// credential while an environment it doesn't redeploy runs with it, so nothing is `waiting`).
fn rotated_through_apps(service: &str, v: &Json) -> Vec<String> {
    let deployments: Vec<String> = v["deployments"].as_array().into_iter().flatten().map(|d| format!("{} ({}, {})", d["environment"].as_str().unwrap_or_default(), d["id"].as_str().unwrap_or_default(), d["status"].as_str().unwrap_or_default())).collect();
    let first = match (deployments.is_empty(), v["live"].as_bool().unwrap_or(false)) {
        (true, _) => format!("roll apps' service {service} has no deployment running: its next deploy takes the new password"),
        (false, true) => format!("roll apps redeployed service {service} with the new password: {}; the old one's sessions end once nothing runs with it", deployments.join(", ")),
        (false, false) => format!("roll apps is redeploying service {service} with the new password: {} (still going, or waiting for an approval); the old one's sessions end once those are live", deployments.join(", ")),
    };
    vec![first, format!("Anything else {RECONNECT}")]
}

/// Who else a rotated Postgres password reaches only by being told.
const RECONNECT: &str = "that holds the old URL (a `roll run`, a script, a value someone exported) connects again with the new one";

/// What every statement the provider sends through the console's query route starts with: only
/// the catalog's names resolve, and no trigger fires ([`pg_control::roles::NO_TRIGGERS`]). The
/// route runs the operator's SQL as the project's superuser under the database's own
/// `search_path` and with its triggers. The database's owner (the branch's own role, handed to
/// code) can set that path to a schema of its own, and can own the function of an event trigger,
/// which runs as the superuser whose DDL fires it (`GRANT`, `REASSIGN OWNED`, `DROP OWNED`).
const CATALOG_ONLY: &str = pg_control::roles::NO_TRIGGERS;

/// Makes the database's owner role where no query has yet (inside a `DO` block): the role
/// `pg_control::roles::OWNER_SQL` makes, with its attributes. Only the role: `OWNER_SQL` also
/// takes the database and the superuser's own objects, which is a writer's query's to ask for,
/// not a revoked credential's. The database's own owner (a branch's role from before every one
/// was made a member) joins it, so what a revoked role made is still the app's to change.
const OWNER_ROLE: &str = "IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'roll_owner') THEN \
     BEGIN CREATE ROLE roll_owner NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS; \
     EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END; END IF; \
     EXECUTE COALESCE((SELECT format('GRANT roll_owner TO %I', o.rolname) FROM pg_database d JOIN pg_roles o ON o.oid = d.datdba \
       WHERE d.datname = current_database() AND o.rolname <> 'roll_owner' AND o.rolname NOT LIKE 'pg\\_%' \
         AND NOT (o.rolsuper OR o.rolcreaterole OR o.rolcreatedb OR o.rolreplication OR o.rolbypassrls)), 'SELECT 1');";

/// Redis: the database's URLs and token (live); rotating resets its password.
struct Redis(Api);

impl LinkProvider for Redis {
    fn kind(&self) -> &str {
        "redis"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("url", "redis:// URL", true, "REDIS_URL"),
            live("host", "Host", false, "REDIS_HOST"),
            live("port", "Port", false, "REDIS_PORT"),
            live("password", "Password", true, "REDIS_PASSWORD"),
            live("rest_url", "REST URL", false, "UPSTASH_REDIS_REST_URL"),
            live("rest_token", "REST token", true, "UPSTASH_REDIS_REST_TOKEN"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("url", Mode::Live)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/redis/databases/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        canvas_asks(self.kind(), self.fields(), link, &[])
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let d = self.0.call(Method::GET, &format!("/v1/redis/databases/{}", enc(r#ref)), None)?;
        match field {
            "url" => text(&d, "/redis_url"),
            "host" => text(&d, "/host"),
            "port" => Ok(Value::new(d["port"].to_string())),
            "password" => url_part(text(&d, "/redis_url")?.expose(), "password"),
            "rest_url" => text(&d, "/rest_url"),
            "rest_token" => text(&d, "/rest_token"),
            f => Err(Error::BadRequest(format!("redis has no field {f}"))),
        }
    }
    /// A new password, asked as the caller (reveal on the database).
    fn rotate_source(&self, r#ref: &str, _: &Link, caller: &roll_secrets::Caller) -> Result<Option<Vec<String>>, SourceFailed> {
        let who = Acting::rotating(caller, &format!("redis {ref}"))?;
        self.0.rotate_as(&format!("/v1/redis/databases/{}/password", enc(r#ref)), json!({}), &who, &format!("rotating redis {ref}'s password"), ROTATE_PASSWORD_WAIT, |s| s >= 500)?;
        Ok(Some(vec![]))
    }
}

/// Streams: the bootstrap servers (live), and API keys of their own (managed or dynamic).
struct Stream(Api);

impl LinkProvider for Stream {
    fn kind(&self) -> &str {
        "stream"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("bootstrap", "Bootstrap servers", false, "KAFKA_BROKERS"),
            live("security_protocol", "Security protocol", false, "KAFKA_SECURITY_PROTOCOL"),
            issued("username", "SASL username", false, "KAFKA_USERNAME", "key"),
            issued("password", "SASL password", true, "KAFKA_PASSWORD", "key"),
            issued("properties", "Client properties", true, "KAFKA_PROPERTIES", "key"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("bootstrap", Mode::Live), ("username", Mode::Managed), ("password", Mode::Managed)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/streams/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        canvas_asks(self.kind(), self.fields(), link, &[])
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let s = self.0.call(Method::GET, &format!("/v1/streams/{}", enc(r#ref)), None)?;
        text(&s, &format!("/{field}"))
    }
    fn issue(&self, r#ref: &str, _: &str, _: &Link, label: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        let k = self.0.call(Method::POST, &format!("/v1/streams/{}/keys", enc(r#ref)), Some(json!({ "label": label.chars().take(64).collect::<String>() })))?;
        let username = text(&k, "/username")?;
        let parts = BTreeMap::from([
            ("username".to_string(), username.clone()),
            ("password".to_string(), text(&k, "/secret")?),
            ("properties".to_string(), text(&k, "/connect/properties")?),
        ]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "username": username.expose() }) })
    }
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let u = named(h, "username", &format!("stream {ref}"))?;
        self.0.delete_gone(&format!("/v1/streams/{}/keys/{}", enc(r#ref), enc(u)))
    }
}

/// Buckets: the S3 endpoint, region and name (live), and access keys limited to the bucket
/// (managed or dynamic). Option `permission`: `read`, `write` (default) or `admin`.
struct Bucket(Api);

impl LinkProvider for Bucket {
    fn kind(&self) -> &str {
        "bucket"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("bucket", "Bucket name", false, "S3_BUCKET"),
            live("endpoint", "S3 endpoint", false, "AWS_ENDPOINT_URL"),
            live("region", "Region", false, "AWS_REGION"),
            issued("access_key_id", "Access key id", false, "AWS_ACCESS_KEY_ID", "key"),
            issued("secret_access_key", "Secret access key", true, "AWS_SECRET_ACCESS_KEY", "key"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("bucket", Mode::Live), ("endpoint", Mode::Live), ("region", Mode::Live), ("access_key_id", Mode::Managed), ("secret_access_key", Mode::Managed)]
    }
    fn read(&self, r#ref: &str, field: &str, link: &Link) -> roll_secrets::Result<Value> {
        self.read_in(r#ref, field, link, &mut ReadMemo::default())
    }
    fn read_in(&self, r#ref: &str, field: &str, _: &Link, reads: &mut ReadMemo) -> roll_secrets::Result<Value> {
        if field == "bucket" {
            return Ok(Value::new(r#ref));
        }
        let s = reads.get("GET /v1/storage".into(), || self.0.call(Method::GET, "/v1/storage", None))?;
        text(&s, &format!("/{field}"))
    }
    fn issue(&self, r#ref: &str, _: &str, link: &Link, label: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        let permission = bucket_permission(link)?;
        let k = self.0.call(Method::POST, "/v1/storage/keys", Some(json!({ "name": label.chars().take(64).collect::<String>(), "permission": permission, "buckets": [r#ref] })))?;
        let id = text(&k, "/id")?;
        let parts = BTreeMap::from([("access_key_id".to_string(), id.clone()), ("secret_access_key".to_string(), text(&k, "/secret_access_key")?)]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "id": id.expose() }) })
    }
    /// Deletes the key, once roll storage shows it's one `issue` makes for this bucket: an account
    /// key (no IAM user) limited to exactly this bucket. The route deletes any key of the account
    /// (the root's, another bucket's), so a handle's word alone never does. One that's gone
    /// already is done.
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let id = named(h, "id", &format!("bucket {ref}"))?;
        let keys = self.0.call(Method::GET, "/v1/storage/keys", None)?;
        let Some(k) = keys.as_array().into_iter().flatten().find(|k| k["id"] == id) else { return Ok(()) };
        if k["buckets"] != json!([r#ref]) || !k["user"].is_null() {
            return Err(Error::Internal("a lease names a storage key roll secrets didn't make for its bucket".into()));
        }
        self.0.delete_gone(&format!("/v1/storage/keys/{}", enc(id)))
    }
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        bucket_permission(link).map(|_| ())
    }
    /// An admin key configures and deletes the bucket; a write key changes its objects.
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        use roll_auth::scope::Action as A;
        let more: &[A] = match bucket_permission(link) {
            Ok("read") => &[],
            Ok("write") => &[A::Write],
            _ => &[A::Admin],
        };
        canvas_asks(self.kind(), self.fields(), link, more)
    }
}

/// NoSQL: the CQL endpoint and credentials, the Alternator endpoint (live); rotating resets the
/// password.
struct Nosql(Api);

impl LinkProvider for Nosql {
    fn kind(&self) -> &str {
        "nosql"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("cql", "CQL contact point", false, "CASSANDRA_CONTACT_POINTS"),
            live("username", "Username", false, "CASSANDRA_USERNAME"),
            live("password", "Password", true, "CASSANDRA_PASSWORD"),
            live("http_token", "HTTP token", true, "NOSQL_TOKEN"),
            live("alternator", "Alternator (DynamoDB) endpoint", false, "DYNAMODB_ENDPOINT"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("cql", Mode::Live), ("username", Mode::Live), ("password", Mode::Live)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/nosql/databases/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        canvas_asks(self.kind(), self.fields(), link, &[])
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let d = self.0.call(Method::GET, &format!("/v1/nosql/databases/{}", enc(r#ref)), None)?;
        let pointer = match field {
            "cql" => "/endpoints/cql",
            "username" => "/credentials/username",
            "password" => "/credentials/password",
            "http_token" => "/http_token",
            "alternator" => "/endpoints/alternator",
            f => return Err(Error::BadRequest(format!("nosql has no field {f}"))),
        };
        text(&d, pointer)
    }
    /// A new password, asked as the caller (reveal on the database).
    fn rotate_source(&self, r#ref: &str, _: &Link, caller: &roll_secrets::Caller) -> Result<Option<Vec<String>>, SourceFailed> {
        let who = Acting::rotating(caller, &format!("nosql {ref}"))?;
        self.0.rotate_as(&format!("/v1/nosql/databases/{}/password", enc(r#ref)), json!({}), &who, &format!("rotating nosql {ref}'s password"), ROTATE_PASSWORD_WAIT, |s| s >= 500)?;
        Ok(Some(vec![]))
    }
}

/// `read` or `write` (left out: write), as a roll sqlite token's or a roll mysql user's `access`.
fn database_access(kind: &str, link: &Link) -> roll_secrets::Result<&'static str> {
    match link.options.get("permission") {
        None | Some(Json::Null) => Ok("full"),
        Some(Json::String(p)) if p == "write" => Ok("full"),
        Some(Json::String(p)) if p == "read" => Ok("read_only"),
        Some(_) => Err(Error::BadRequest(format!("a {kind} link's permission is read or write (left out: write)"))),
    }
}

/// What making a credential with full access asks beside `reveal`, as roll-access's rows do.
fn database_asks(kind: &str, fields: &[Field], link: &Link) -> Option<ResourceAsks> {
    let more: &[roll_auth::scope::Action] = if matches!(database_access(kind, link), Ok("read_only")) { &[] } else { &[roll_auth::scope::Action::Write] };
    canvas_asks(kind, fields, link, more)
}

/// roll sqlite: the database's URL (live), and tokens of their own (managed or dynamic), under the
/// names libSQL's clients read. Option `permission`: `read` or `write` (default).
struct Sqlite(Api);

impl LinkProvider for Sqlite {
    fn kind(&self) -> &str {
        "sqlite"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("url", "Database URL", false, "DATABASE_URL"),
            live("http_url", "HTTP URL", false, "DATABASE_HTTP_URL"),
            issued("token", "Token", true, "DATABASE_AUTH_TOKEN", "token"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("url", Mode::Live), ("token", Mode::Managed)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/sqlite/databases/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        database_access("sqlite", link).map(|_| ())
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        database_asks(self.kind(), self.fields(), link)
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let d = self.0.call(Method::GET, &format!("/v1/sqlite/databases/{}", enc(r#ref)), None)?;
        text(&d, &format!("/{field}"))
    }
    fn issue(&self, r#ref: &str, _: &str, link: &Link, label: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        let body = json!({ "name": label.chars().take(63).collect::<String>(), "access": database_access("sqlite", link)? });
        let t = self.0.call(Method::POST, &format!("/v1/sqlite/databases/{}/tokens", enc(r#ref)), Some(body))?;
        Ok(Issued { expires_at: None, parts: BTreeMap::from([("token".to_string(), text(&t, "/token")?)]), handle: json!({ "id": text(&t, "/id")?.expose() }) })
    }
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let id = named(h, "id", &format!("sqlite {ref}"))?;
        self.0.delete_gone(&format!("/v1/sqlite/databases/{}/tokens/{}", enc(r#ref), enc(id)))
    }
}

/// roll mysql: where the database is (live), and users of their own (managed or dynamic). Option
/// `permission`: `read` or `write` (default).
struct Mysql(Api);

impl LinkProvider for Mysql {
    fn kind(&self) -> &str {
        "mysql"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("host", "Host", false, "MYSQL_HOST"),
            live("port", "Port", false, "MYSQL_PORT"),
            live("database", "Database", false, "MYSQL_DATABASE"),
            issued("url", "Connection URL", true, "DATABASE_URL", "user"),
            issued("user", "User", false, "MYSQL_USER", "user"),
            issued("password", "Password", true, "MYSQL_PASSWORD", "user"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("url", Mode::Managed)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/mysql/databases/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        database_access("mysql", link).map(|_| ())
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        database_asks(self.kind(), self.fields(), link)
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let d = self.0.call(Method::GET, &format!("/v1/mysql/databases/{}", enc(r#ref)), None)?;
        match field {
            "host" => text(&d, "/connection/host"),
            "port" => Ok(Value::new(d["connection"]["port"].to_string())),
            "database" => text(&d, "/connection/schema"),
            f => Err(Error::BadRequest(format!("mysql has no field {f}"))),
        }
    }
    /// A user's name says nothing of the link it's for: `label` has characters a name can't.
    fn issue(&self, r#ref: &str, _: &str, link: &Link, _: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        let body = json!({ "name": format!("link_{}", random(10)), "access": database_access("mysql", link)? });
        let u = self.0.call(Method::POST, &format!("/v1/mysql/databases/{}/users", enc(r#ref)), Some(body))?;
        let parts = BTreeMap::from([("url".to_string(), text(&u, "/url")?), ("user".to_string(), text(&u, "/login")?), ("password".to_string(), text(&u, "/password")?)]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "name": text(&u, "/name")?.expose() }) })
    }
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let name = named(h, "name", &format!("mysql {ref}"))?;
        self.0.delete_gone(&format!("/v1/mysql/databases/{}/users/{}", enc(r#ref), enc(name)))
    }
}

/// Queues (a roll queues vhost, by its name or its id): where clients reach it (live), and a user of its own
/// (managed or dynamic) made through `/v1/queues/users` with permissions on that vhost only. The
/// vhost's own user can't be read back (`…/credentials` shows its password once, and every call
/// makes a new one), so no credential is live. Option `permission`: `read` (consume), `write`
/// (publish and consume) or `configure` (default: also declare and delete queues, exchanges and
/// bindings, as the vhost's own user may).
struct Queue(Api);

impl Queue {
    /// The AMQP URL of a vhost as roll queues answers it (the admin's user in it: only its scheme,
    /// host, port, path and query are used, never edited into a link's value).
    fn amqp_url(v: &Json) -> roll_secrets::Result<url::Url> {
        let u = v["amqp_url"].as_str().ok_or_else(|| Error::Link("the product didn't return amqp_url".into()))?;
        url::Url::parse(u).map_err(|_| Error::Link("the vhost's AMQP URL doesn't parse".into()))
    }

    /// The vhost that a link stands for: by its id, or by a name that's sure to be meant for it
    /// (`Broker::kept_vhost`). One that somebody else made since under that name isn't it.
    fn vhost(&self, vhost: &str) -> roll_secrets::Result<Json> {
        let list = self.0.call(Method::GET, "/v1/queues/vhosts", None)?;
        let all = || list.as_array().into_iter().flatten();
        let by_name = || all().find(|v| v["name"] == vhost && v["goes_by_name"] == true);
        all().find(|v| v["id"] == vhost).or_else(by_name).cloned().ok_or_else(|| Error::Link(format!("roll queues has no vhost {vhost}")))
    }

    /// RabbitMQ's `configure`, `write` and `read` patterns for `permission`. A pattern that
    /// matches nothing is `$.`, not empty: an empty pattern matches the default exchange's name.
    fn patterns(permission: &str) -> Option<(&'static str, &'static str, &'static str)> {
        match permission {
            "read" => Some(("$.", "$.", ".*")),
            "write" => Some(("$.", ".*", ".*")),
            "configure" => Some((".*", ".*", ".*")),
            _ => None,
        }
    }

    fn permission(link: &Link) -> &str {
        link.options.get("permission").and_then(Json::as_str).unwrap_or("configure")
    }

    /// `user`'s URL for the vhost `admin` reaches, built from its scheme, host, port, path and
    /// query: the admin's user and password are never in it, and anything that doesn't come out
    /// exactly as built is refused rather than handed out.
    fn user_url(admin: &url::Url, user: &str, password: &str) -> roll_secrets::Result<String> {
        let bad = || Error::Link("the vhost's AMQP URL can't carry a user of its own".into());
        let host = admin.host_str().filter(|h| !h.is_empty()).ok_or_else(bad)?;
        let port = admin.port().map(|p| format!(":{p}")).unwrap_or_default();
        let query = admin.query().map(|q| format!("?{q}")).unwrap_or_default();
        let u = url::Url::parse(&format!("{}://{user}:{password}@{host}{port}{}{query}", admin.scheme(), admin.path())).map_err(|_| bad())?;
        if u.username() != user || u.password() != Some(password) || u.host_str() != Some(host) || u.port() != admin.port() || u.path() != admin.path() {
            return Err(bad());
        }
        Ok(u.to_string())
    }

    /// Only a user this provider made (`roll-` and its random part): a lease never names another.
    fn ours(user: &str) -> bool {
        user.strip_prefix("roll-").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
    }
}

impl LinkProvider for Queue {
    fn kind(&self) -> &str {
        "queue"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            live("host", "Host", false, "AMQP_HOST"),
            live("port", "Port", false, "AMQP_PORT"),
            live("vhost", "Virtual host", false, "AMQP_VHOST"),
            issued("url", "AMQP URL", true, "AMQP_URL", "user"),
            issued("username", "Username", false, "AMQP_USERNAME", "user"),
            issued("password", "Password", true, "AMQP_PASSWORD", "user"),
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        // A user of the app's own, never the vhost's.
        &[("url", Mode::Managed)]
    }
    fn read(&self, r#ref: &str, field: &str, _: &Link) -> roll_secrets::Result<Value> {
        let v = self.vhost(r#ref)?;
        if field == "vhost" {
            // What clients know it by is its name.
            return Ok(Value::new(v["name"].as_str().unwrap_or(r#ref)));
        }
        let u = Self::amqp_url(&v)?;
        match field {
            "host" => Ok(Value::new(u.host_str().unwrap_or_default())),
            "port" => Ok(Value::new(u.port().unwrap_or(if u.scheme() == "amqps" { 5671 } else { 5672 }).to_string())),
            f => Err(Error::BadRequest(format!("queue has no live field {f}"))),
        }
    }
    fn issue(&self, r#ref: &str, _: &str, link: &Link, _: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        let (configure, write, read) = Self::patterns(Self::permission(link)).ok_or_else(|| Error::BadRequest("a queue link's permission is read, write or configure".into()))?;
        let v = self.vhost(r#ref)?;
        // (By its id from here on: if it's deleted meanwhile, the next one of its name gets no user.)
        let id = v["id"].as_str().unwrap_or(r#ref);
        let admin = Self::amqp_url(&v)?;
        // Only letters and digits we made: nothing to escape.
        let user = format!("roll-{}", random(12));
        let password = random(32);
        // Before the user exists: a URL that can't carry it is refused, never handed out.
        let url = Self::user_url(&admin, &user, &password)?;
        // No tags: the user can't sign in to the management API.
        self.0.call(Method::PUT, &format!("/v1/queues/users/{}", enc(&user)), Some(json!({ "password": password, "tags": [] })))?;
        let granted = self.0.call(Method::PUT, &format!("/v1/queues/permissions/{}/{}", enc(id), enc(&user)), Some(json!({ "configure": configure, "write": write, "read": read })));
        if let Err(e) = granted {
            // A user without its permission is no use: it goes again.
            let _ = self.0.delete_gone(&format!("/v1/queues/users/{}", enc(&user)));
            return Err(e);
        }
        let parts = BTreeMap::from([
            ("url".to_string(), Value::new(url)),
            ("username".to_string(), Value::new(user.clone())),
            ("password".to_string(), Value::new(password)),
        ]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "user": user }) })
    }
    /// Deletes the user, which closes its connections and drops its permissions.
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let user = named(h, "user", &format!("queue {ref}"))?;
        if !Self::ours(user) {
            return Err(Error::Internal("a lease names a queue user roll didn't make".into()));
        }
        self.0.delete_gone(&format!("/v1/queues/users/{}", enc(user)))
    }
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        canvas_asks(self.kind(), self.fields(), link, &[])
    }
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        if link.mode != Mode::Live && Self::patterns(Self::permission(link)).is_none() {
            return Err(Error::BadRequest("a queue link's permission is read, write or configure".into()));
        }
        Ok(())
    }
}

/// Search clusters (roll search): where clients reach one (live), and credentials of their own
/// (managed or dynamic) from `POST /v1/search/clusters/{id}/keys`: an API key on an Elasticsearch
/// cluster, an internal user (`user`, `password`) on an OpenSearch one, which has no API keys.
/// Never the cluster's own password, which rotating would take from everyone else.
/// The product's API, and clusters' flavors as last read (`(when, flavor)`), so naming a
/// cluster's fields for one request asks roll search once.
/// The guard, when rolld has roll search and the workspace ([`SearchGuard`]).
struct Search(Api, std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, String)>>, Option<Arc<SearchGuard>>);

/// A search cluster a person owns is linked only from the project it's at home in, and only while
/// they're in that project (docs/members.md): otherwise its owner, outside the project, would
/// read whatever the project's links write into it. A project trusts a cluster through its home or
/// as one of its owners' own, so this is the cluster owned by a stranger and homed there (homed
/// before homes handed clusters over, or set by hand), or its owner removed since. Checked when a
/// link is written and on every read and issue; a failed lookup is a no.
pub struct SearchGuard {
    pub workspace: Arc<roll_workspace::Workspace>,
    pub search: Arc<search_control::Control>,
}

impl SearchGuard {
    fn check(&self, r#ref: &str) -> roll_secrets::Result<()> {
        let refused = || Error::Forbidden(format!("search cluster {ref} belongs to someone who isn't in the project it's at home in: it can't be linked", ref = r#ref));
        let id = match self.search.store.id_of(r#ref) {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(()),
            Err(_) => return Err(refused()),
        };
        // By its id only: a name could be taken by another cluster once this one is gone.
        if id != r#ref {
            return Err(Error::Forbidden(format!("search cluster {ref}: a link names a cluster by its id, never by a name another cluster could take later", ref = r#ref)));
        }
        let owner = match self.search.store.owner_of(&id) {
            Ok(Some(Some(owner))) => owner,
            Ok(_) => return Ok(()),
            Err(_) => return Err(refused()),
        };
        match self.workspace.home_of(roll_workspace::Kind::Search, &id) {
            Ok(None) => Ok(()),
            Ok(Some(home)) if self.workspace.reaches(&home, &owner).unwrap_or(false) => Ok(()),
            _ => Err(refused()),
        }
    }
}

const SEARCH_FIELDS: &[Field] = &[
    live("url", "URL", false, "ELASTICSEARCH_URL"),
    live("host", "Host", false, "ELASTICSEARCH_HOST"),
    live("port", "Port", false, "ELASTICSEARCH_PORT"),
    live("username", "Cluster name", false, "ELASTICSEARCH_USERNAME"),
    issued("api_key", "API key (Authorization: ApiKey …)", true, "ELASTICSEARCH_API_KEY", "key"),
    // OpenSearch's: a user of its own (`<user>@<cluster>`, which the node routes).
    issued("user", "User (OpenSearch)", false, "OPENSEARCH_USERNAME", "key"),
    issued("password", "Password (OpenSearch)", true, "OPENSEARCH_PASSWORD", "key"),
];

/// The same fields as an OpenSearch cluster's clients name them.
const OPENSEARCH_FIELDS: &[Field] = &[
    live("url", "URL", false, "OPENSEARCH_URL"),
    live("host", "Host", false, "OPENSEARCH_HOST"),
    live("port", "Port", false, "OPENSEARCH_PORT"),
    live("username", "Cluster name", false, "OPENSEARCH_CLUSTER"),
    issued("api_key", "API key (Elasticsearch only)", true, "ELASTICSEARCH_API_KEY", "key"),
    issued("user", "User", false, "OPENSEARCH_USERNAME", "key"),
    issued("password", "Password", true, "OPENSEARCH_PASSWORD", "key"),
];

impl Search {
    /// What a link's options ask the keys route for: `permission` (`read`, `append`; left out,
    /// today's `data`) as its `access`, and `names` (index names or patterns: a list or a
    /// comma-separated string, as a certificate link's names) as its `indices`. An append link
    /// names its data streams exactly.
    fn key_options(link: &Link) -> roll_secrets::Result<(&'static str, Option<Vec<String>>)> {
        let access = match link.options.get("permission") {
            None | Some(Json::Null) => "data",
            Some(Json::String(p)) if p == "read" => "read",
            Some(Json::String(p)) if p == "append" => "append",
            Some(_) => return Err(Error::BadRequest("a search link's permission is read or append (left out: data, which also writes)".into())),
        };
        let bad = || Error::BadRequest("a search link's names are index names or patterns: a list, or a comma-separated string".into());
        let names: Option<Vec<String>> = match link.options.get("names") {
            None | Some(Json::Null) => None,
            Some(Json::Array(a)) => Some(a.iter().map(|n| n.as_str().map(|n| n.trim().to_string()).ok_or_else(bad)).collect::<Result<Vec<_>, _>>()?),
            Some(Json::String(s)) => Some(s.split(',').map(|n| n.trim().to_string()).collect()),
            Some(_) => return Err(bad()),
        };
        let names = names.map(|n| n.into_iter().filter(|n| !n.is_empty()).collect::<Vec<_>>());
        if names.as_ref().is_some_and(Vec::is_empty) {
            return Err(bad());
        }
        if access == "append" {
            match &names {
                None => return Err(Error::BadRequest("an append link names its data streams (names)".into())),
                Some(n) if n.iter().any(|n| n.contains(['*', '?'])) => return Err(Error::BadRequest("an append link names its data streams exactly: no patterns in names".into())),
                _ => {}
            }
        }
        Ok((access, names))
    }

    /// The cluster's flavor (`elasticsearch`, `opensearch`), when roll search says; kept 30 s.
    fn flavor(&self, r#ref: &str) -> Option<String> {
        if let Some((at, f)) = self.1.lock().expect("flavors").get(r#ref)
            && at.elapsed() < std::time::Duration::from_secs(30)
        {
            return Some(f.clone());
        }
        let f = self.0.call(Method::GET, &format!("/v1/search/clusters/{}", enc(r#ref)), None).ok()?["flavor"].as_str().map(String::from)?;
        let mut m = self.1.lock().expect("flavors");
        if m.len() > 1_000 {
            m.retain(|_, (at, _)| at.elapsed() < std::time::Duration::from_secs(30));
        }
        m.insert(r#ref.to_string(), (std::time::Instant::now(), f.clone()));
        Some(f)
    }
}

impl LinkProvider for Search {
    fn kind(&self) -> &str {
        "search"
    }
    fn fields(&self) -> &[Field] {
        SEARCH_FIELDS
    }
    /// An OpenSearch cluster's fields are named as its clients read them (`OPENSEARCH_URL`).
    fn fields_for(&self, r#ref: &str) -> Vec<Field> {
        if self.flavor(r#ref).as_deref() == Some("opensearch") { OPENSEARCH_FIELDS.to_vec() } else { SEARCH_FIELDS.to_vec() }
    }
    fn suggested_for(&self, r#ref: &str) -> Vec<(&'static str, Mode)> {
        match self.flavor(r#ref).as_deref() {
            Some("opensearch") => vec![("url", Mode::Live), ("user", Mode::Managed), ("password", Mode::Managed)],
            Some(_) => self.suggested().to_vec(),
            // Not known (roll search didn't answer): where it is, never a guess at a credential.
            None => vec![("url", Mode::Live)],
        }
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("url", Mode::Live), ("api_key", Mode::Managed)]
    }
    fn name(&self, r#ref: &str) -> Option<String> {
        self.0.call(Method::GET, &format!("/v1/search/clusters/{}", enc(r#ref)), None).ok()?["name"].as_str().map(Into::into)
    }
    /// What making its key asks on roll search (catalog's `search_key_action`): `write` for an
    /// append key, `delete` for a data key (it deletes indices and sets lifecycle policies), and
    /// `admin` for anything `key_options` refuses.
    fn link_asks(&self, link: &Link) -> Option<ResourceAsks> {
        use roll_auth::scope::Action as A;
        let more: &[A] = match Self::key_options(link) {
            Ok(("read", _)) => &[],
            Ok(("append", _)) => &[A::Write],
            Ok(("data", _)) => &[A::Delete],
            _ => &[A::Admin],
        };
        canvas_asks(self.kind(), SEARCH_FIELDS, link, more)
    }
    fn read(&self, r#ref: &str, field: &str, link: &Link) -> roll_secrets::Result<Value> {
        self.read_in(r#ref, field, link, &mut ReadMemo::default())
    }
    /// The guard and the cluster asked once for every field one resolve reads.
    fn read_in(&self, r#ref: &str, field: &str, _: &Link, reads: &mut ReadMemo) -> roll_secrets::Result<Value> {
        let c = reads.get(format!("GET /v1/search/clusters/{ref}"), || {
            if let Some(g) = &self.2 {
                g.check(r#ref)?;
            }
            self.0.call(Method::GET, &format!("/v1/search/clusters/{}", enc(r#ref)), None)
        })?;
        match field {
            "port" => Ok(Value::new(c["port"].to_string())),
            f => text(&c, &format!("/{f}")),
        }
    }
    fn issue(&self, r#ref: &str, _: &str, link: &Link, label: &str, ttl: Option<u64>) -> roll_secrets::Result<Issued> {
        // Never admin: a leaked app key can't make more keys or users. `data` (indices,
        // templates, pipelines, lifecycle) unless the link narrows it ([`Search::key_options`]).
        let (access, names) = Self::key_options(link)?;
        if let Some(g) = &self.2 {
            g.check(r#ref)?;
        }
        let mut body = json!({ "name": label.chars().take(64).collect::<String>(), "access": access });
        if let Some(n) = &names {
            body["indices"] = json!(n);
        }
        // A dynamic key expires by itself a little after its lease, should a revoke fail.
        if let Some(m) = ttl {
            body["expires_in_s"] = json!((m + 5) * 60);
        }
        let k = self.0.call(Method::POST, &format!("/v1/search/clusters/{}/keys", enc(r#ref)), Some(body))?;
        let id = text(&k, "/id")?;
        // roll search says what it made (#29): a key of another access or other indices than
        // asked, or one that doesn't say, is deleted and refused (docs/secrets.md, "Links": search).
        let indices_ok = names.as_ref().is_none_or(|n| k["indices"] == json!(n));
        if k["access"].as_str() != Some(access) || !indices_ok {
            let _ = self.0.delete_gone(&format!("/v1/search/clusters/{}/keys/{}", enc(r#ref), enc(id.expose())));
            let made = k["access"].as_str().map_or("a key without its access".to_string(), |a| format!("a {a} key on {}", k["indices"]));
            return Err(Error::Link(format!("roll search made {made}, not the {access} key asked for: refused (and deleted)")));
        }
        Ok(Issued { expires_at: None, parts: search_parts(&k)?, handle: json!({ "id": id.expose() }) })
    }
    /// A field the cluster's flavor doesn't issue (an API key from OpenSearch, a user from
    /// Elasticsearch) is refused when the link is written. A build of roll search that doesn't
    /// say its flavor is taken at its word later, at the first issue.
    fn check(&self, link: &Link) -> roll_secrets::Result<()> {
        let (access, _) = Self::key_options(link)?;
        if let Some(g) = &self.2 {
            g.check(&link.r#ref)?;
        }
        let c = self.0.call(Method::GET, &format!("/v1/search/clusters/{}", enc(&link.r#ref)), None)?;
        if c["flavor"].as_str() == Some("opensearch") && access == "append" {
            return Err(Error::BadRequest("an OpenSearch cluster has no append keys (its index action also overwrites): link data with names".into()));
        }
        match (c["flavor"].as_str(), link.field.as_str()) {
            (Some("opensearch"), "api_key") => Err(Error::BadRequest("an OpenSearch cluster has no API keys: link user and password (OPENSEARCH_USERNAME, OPENSEARCH_PASSWORD)".into())),
            (Some("elasticsearch"), "user" | "password") => Err(Error::BadRequest("an Elasticsearch cluster issues API keys: link api_key (ELASTICSEARCH_API_KEY)".into())),
            _ => Ok(()),
        }
    }
    /// A key's expiry is set when it's made (roll search has no way to move it), so a renewal
    /// would leave a lease that outlives its key.
    fn renew(&self, _: &str, _: &Json, _: i64) -> roll_secrets::Result<()> {
        Err(Error::BadRequest("search keys can't be renewed: resolve again for a new key".into()))
    }
    fn revoke(&self, r#ref: &str, h: &Json) -> roll_secrets::Result<()> {
        let id = named(h, "id", &format!("search {ref}"))?;
        self.0.delete_gone(&format!("/v1/search/clusters/{}/keys/{}", enc(r#ref), enc(id)))
    }
}

/// What `…/keys` answered, by field: an API key (Elasticsearch), or a user and its password
/// (OpenSearch).
fn search_parts(k: &Json) -> roll_secrets::Result<BTreeMap<String, Value>> {
    if k["api_key"].is_string() {
        return Ok(BTreeMap::from([("api_key".to_string(), text(k, "/api_key")?)]));
    }
    Ok(BTreeMap::from([("user".to_string(), text(k, "/username")?), ("password".to_string(), text(k, "/password")?)]))
}

/// roll code for roll secrets' health: whether a repository's default branch mentions each key
/// (`code` check), from roll code's trigram index, and where a repository is public (roll code's
/// visibility, or its GitHub mirror's as last seen). Any error (code search off, the index not
/// ready, the repository not on this node) is "can't tell": nothing gets flagged. Who may run the
/// check is roll-access's and roll code's: what a `GET` of each repository would get now.
pub struct CodeRefs {
    pub code: Arc<code_control::Code>,
    pub access: Arc<roll_access::Access>,
    pub accounts: Arc<roll_accounts::Accounts>,
}

impl CodeRefs {
    /// Whether person `user`, as they are now (an account that can sign in), reads `owner/name`
    /// by roll code's own rule: their own owner and their orgs', or a public repository.
    fn person_reads(&self, user: &str, owner: &str, name: &str) -> bool {
        let u = match self.accounts.user(user) {
            Ok(u) if !u.disabled => u,
            _ => return false,
        };
        let Ok(code_owner) = self.accounts.code_owner_id(user) else { return false };
        let person = roll_auth::SignedIn { user: u.id, handle: u.handle, admin: u.admin, code_owner, fresh_until: 0, session: String::new() };
        self.code.session_caller(&person).is_ok_and(|c| self.code.readable(&c, owner, name).is_ok())
    }
}

impl roll_secrets::health::CodeRefs for CodeRefs {
    fn referenced(&self, repo: &str, keys: &[String]) -> Option<std::collections::BTreeSet<String>> {
        let (owner, name) = repo.split_once('/')?;
        let r = self.code.find_repo(owner, name).ok()?;
        tokio::runtime::Handle::current().block_on(async {
            let mut found = std::collections::BTreeSet::new();
            for k in keys {
                // Not found only once every file was looked at.
                let mut after = None::<String>;
                loop {
                    let v = self.code.search_code_with(&code_control::places::Asker::roll(), &r, k, false, true, None, 1, None, 0, after.as_deref()).await.ok()?;
                    if v["matches"].as_array().is_some_and(|m| !m.is_empty()) {
                        found.insert(k.clone());
                        break;
                    }
                    let Some(next) = v["next"].as_str() else { break };
                    after = Some(next.to_string());
                }
            }
            Some(found)
        })
    }

    /// From the control database every node shares (a GitHub link's `private` included), so any
    /// node can tell. A database that doesn't answer is said in the log, not taken for private.
    fn public(&self, repo: &str) -> Option<String> {
        let (owner, name) = repo.split_once('/')?;
        match self.code.find_repo(owner, name) {
            Ok(r) => code_control::github::public_at(&r),
            Err(code_control::Error::NotFound(_) | code_control::Error::Moved(_)) => None,
            Err(e) => {
                tracing::warn!(repo, error = %e, "roll secrets' Health couldn't check whether a repository is public");
                None
            }
        }
    }

    /// As that request would go, decided by the gate (`Access::acting_may` on roll code's read of
    /// the repository, the catalogue's `code` read of it). A person's session: the gate asks roll
    /// code about the person (`Resolvers::person_reach`: `Code::session_caller` + `readable`), so
    /// that's all of it; it's never held to the policy's agent rules, at the gate as here (a
    /// session is a person, never an agent). A token: its rules, standing and the policy's
    /// guardrails (an agent's too), then roll code reads it as the token's person when it's a
    /// person's, which the gate doesn't ask on a product people aren't members of.
    fn may_read(&self, acting: &str, agent: bool, repo: &str) -> bool {
        let Some((owner, name)) = repo.split_once('/') else { return false };
        if [owner, name].iter().any(|p| p.is_empty() || p.contains(['/', '?', '#', '%'])) {
            return false;
        }
        let path = format!("/v1/code/repos/{owner}/{name}");
        let session = acting.starts_with("usr_");
        let held = tokio::runtime::Handle::current().block_on(async {
            if !self.access.acting_may(acting, agent, "GET", &path, None).await {
                return None;
            }
            if session {
                return Some(None);
            }
            self.access.grant_now(acting, false).await.ok().flatten().map(|(_, user, _)| user)
        });
        match held {
            // A session the gate passed (roll code decided it), or the operator's token (the
            // gate's word is roll code's: it acts as the operator).
            Some(None) => true,
            Some(Some(user)) => self.person_reads(&user, owner, name),
            None => false,
        }
    }
}

/// Where roll secrets' notifications go (docs/secrets.md, "Being told"): a channel through one of
/// roll code's chat installs, only the person's own roll code owner's, or mail to the person's own
/// account address. Called from the worker's blocking thread.
struct Notify {
    accounts: Arc<roll_accounts::Accounts>,
    code: Option<Arc<code_control::Code>>,
}

impl roll_secrets::Notifier for Notify {
    fn may_use(&self, user: &str, platform: &str, install: &str) -> roll_secrets::Result<bool> {
        let Some(code) = &self.code else { return Ok(false) };
        let Some((owner, on)) = code.chat_install_owner(install).map_err(Error::Internal)? else { return Ok(false) };
        if on != platform {
            return Ok(false);
        }
        let mine = self.accounts.code_owner_id(user).map_err(|e| Error::Internal(e.to_string()))?;
        Ok(mine.as_deref() == Some(owner.as_str()))
    }

    fn mail_on(&self) -> bool {
        self.accounts.mail_available()
    }

    fn chat(&self, install: &str, channel: &str, text: &str) -> roll_secrets::Result<()> {
        let code = self.code.as_ref().ok_or_else(|| Error::Link("roll code isn't running on this server".into()))?;
        tokio::runtime::Handle::current().block_on(code.post_access_notice(install, channel, text)).map_err(Error::Link)
    }

    fn mail(&self, user: &str, subject: &str, text: &str) -> roll_secrets::Result<()> {
        tokio::runtime::Handle::current().block_on(self.accounts.mail_user(user, subject, text)).map_err(|e| Error::Link(e.to_string()))
    }
}

/// People's accounts for roll secrets and the workspace (docs/accounts.md): whether a person can
/// still sign in, their roll code owner's name, and what of a canvas is theirs. Looked up on every
/// use.
#[derive(Clone)]
pub struct People {
    pub accounts: Arc<roll_accounts::Accounts>,
    pub code: Option<Arc<code_control::Code>>,
    pub search: Option<Arc<search_control::Control>>,
    pub queues: Option<Arc<mq_core::Broker>>,
    /// The workspace, for an org's own resources (docs/orgs.md): weak, as the workspace holds
    /// this.
    pub workspace: std::sync::Weak<roll_workspace::Workspace>,
    /// roll apps, which keeps what project a service is in itself: weak, as it holds the workspace.
    pub apps: Option<std::sync::Weak<apps_control::Apps>>,
}

impl People {
    /// The name of org `org`'s roll code owner (`org_…`), now.
    fn org_code_owner(&self, org: &str) -> Option<String> {
        let ws = self.workspace.upgrade()?;
        let id = ws.org(roll_workspace::Scope::All, org).ok()?.code_owner?;
        self.code.as_ref()?.db.owner_by_id(&id).ok()??.name.into()
    }

    /// The person behind `user`, for what's theirs.
    fn holder(&self, user: &str) -> roll_workspace::Result<Option<roll_secrets::Person>> {
        roll_secrets::People::person(self, user).map_err(|e| roll_workspace::Error::Internal(format!("who {user} is: {e}")))
    }
}

impl roll_secrets::People for People {
    fn person(&self, user: &str) -> Result<Option<roll_secrets::Person>, String> {
        let u = match self.accounts.user(user) {
            Ok(u) if !u.disabled => u,
            Ok(_) | Err(roll_accounts::Error::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let owner_id = self.accounts.code_owner_id(user).map_err(|e| e.to_string())?;
        let code_owner = match (owner_id, &self.code) {
            (Some(id), Some(code)) => code.db.owner_by_id(&id).map_err(|e| e.to_string())?.map(|o| o.name),
            _ => None,
        };
        Ok(Some(roll_secrets::Person { admin: u.admin, code_owner }))
    }

    fn admins(&self) -> Result<Option<usize>, String> {
        let users = self.accounts.users().map_err(|e| e.to_string())?;
        Ok(Some(users.iter().filter(|u| u.admin && !u.disabled).count()))
    }
}

/// What roll apps and roll code hold of a project's secrets, for roll secrets' reach: services
/// the project stands for (their environments and `roll://` variables) and live sandboxes with a
/// copy. Names and metadata only: a variable's text goes back only when it's a reference.
pub struct ReachHolders {
    pub workspace: Arc<roll_workspace::Workspace>,
    pub apps: Option<Arc<apps_control::Apps>>,
    pub code: Option<Arc<code_control::Code>>,
}

impl roll_secrets::reach::Holders for ReachHolders {
    fn services(&self, project: &str) -> Result<Vec<roll_secrets::reach::ServiceUse>, String> {
        let Some(apps) = &self.apps else { return Ok(vec![]) };
        let Ok(p) = self.workspace.get(roll_workspace::Scope::All, project) else { return Ok(vec![]) };
        let mut out = vec![];
        for svc in apps.store.services(Some(project)).map_err(|e| e.to_string())? {
            // As `ForApps::resolve`: a project that doesn't stand for the service gives it nothing.
            if !self.workspace.trusts(&p, roll_workspace::Kind::Service, &svc.id) {
                continue;
            }
            for env in apps.store.environments(&svc.id).map_err(|e| e.to_string())? {
                let last_deployed_at = env.active.as_deref().and_then(|d| apps.store.deployment(d).ok()).map(|d| d.finished_at.unwrap_or(d.created_at));
                // Its `roll://` references, as roll apps keeps them beside the values (roll
                // secrets' parser decided when each was set): no value is opened.
                let references = apps.store.variable_references(&svc.id, &env.name).map_err(|e| e.to_string())?.into_values().collect();
                out.push(roll_secrets::reach::ServiceUse { service: svc.id.clone(), name: svc.name.clone(), environment: env.name, last_deployed_at, references });
            }
        }
        Ok(out)
    }

    fn sandboxes(&self, project: &str) -> Result<Vec<roll_secrets::reach::SandboxCopy>, String> {
        let Some(code) = &self.code else { return Ok(vec![]) };
        let rows = code_control::agents::sandbox::store::holding_secrets_of(code.db.sql(), project).map_err(|e| e.to_string())?;
        let mut out = vec![];
        for r in rows {
            let Some(from) = r.secrets_from else { continue };
            let owner = code.db.owner_by_id(&r.owner_id).map_err(|e| e.to_string())?.map_or(r.owner_id, |o| o.name);
            out.push(roll_secrets::reach::SandboxCopy { id: r.id, name: r.name, owner, by: r.secrets_by.unwrap_or_default(), from: from.environment, keys: from.keys });
        }
        Ok(out)
    }
}

/// Who people are for the workspace's members (docs/members.md): their handle and address, while
/// they can sign in. An invite is mailed only to an address that has an account (roll accounts
/// mails people, never an address a caller names).
impl roll_workspace::People for People {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let u = self.accounts.user(user).ok().filter(|u| !u.disabled)?;
        Some(roll_workspace::Person { handle: u.handle, email: Some(u.email).filter(|e| !e.is_empty()), admin: u.admin })
    }

    fn address(&self, user: &str) -> Result<Option<String>, String> {
        match self.accounts.user(user) {
            Ok(u) => Ok(Some(u.email).filter(|e| !e.is_empty())),
            Err(roll_accounts::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn user_by_handle(&self, handle: &str) -> Option<String> {
        self.accounts.user_by_handle(handle).ok().flatten()
    }

    fn scim_groups_on(&self, connection: &str) -> bool {
        self.accounts.scim_groups_on(connection)
    }

    fn connection_gone(&self, connection: &str) -> bool {
        self.accounts.sso_connection_gone(connection)
    }

    fn mail(&self, email: &str, subject: &str, text: &str) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (accounts, email, subject, text) = (self.accounts.clone(), email.to_string(), subject.to_string(), text.to_string());
        rt.spawn(async move {
            if let Ok(Some(p)) = accounts.sessions().person_by_email(&email).await
                && let Err(e) = accounts.mail_user(&p.user, &subject, &text).await
            {
                tracing::warn!(error = %e, "mailing a project invite");
            }
        });
    }
}

/// Whose a search cluster is couldn't be read.
fn whose_unread(r#ref: &str, e: impl std::fmt::Display) -> roll_workspace::Error {
    roll_workspace::Error::Internal(format!("whose {ref} is: {e}"))
}

/// What of a person's canvas is theirs: everything for an admin; a repo under their roll code
/// owner; a search cluster they own; nothing else until each product says who owns its resources.
/// A failed lookup is a no.
impl roll_workspace::Owners for People {
    fn trusts(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        self.trusts_read(user, kind, r#ref).unwrap_or(false)
    }

    /// Theirs whatever their account is: an admin account added as an owner of someone else's
    /// project adds only what's its own (docs/members.md, "The canvas rule").
    fn owns(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        self.owns_read(user, kind, r#ref).unwrap_or(false)
    }

    fn trusts_read(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<bool> {
        // An org's projects stand for its own repos (docs/orgs.md).
        if user.starts_with(roll_auth::roles::ORG_PREFIX) {
            return Ok(kind == roll_workspace::Kind::Repo && roll_secrets::access::owns_repo(self.org_code_owner(user).as_deref(), r#ref));
        }
        let Some(p) = self.holder(user)? else { return Ok(false) };
        Ok(p.admin || self.owns_read(user, kind, r#ref)?)
    }

    fn owns_read(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<bool> {
        let Some(p) = self.holder(user)? else { return Ok(false) };
        Ok(match kind {
            roll_workspace::Kind::Repo => roll_secrets::access::owns_repo(p.code_owner.as_deref(), r#ref),
            // By its id only (`Workspace::owned_by` resolves a name first): a name a canvas or a
            // consumer passes could be another cluster's by now.
            roll_workspace::Kind::Search => {
                let s = self.search.as_ref().ok_or_else(|| whose_unread(r#ref, "roll search isn't on this node"))?;
                s.store.id_of(r#ref).map_err(|e| whose_unread(r#ref, e))?.as_deref() == Some(r#ref) && s.store.owner_of(r#ref).map_err(|e| whose_unread(r#ref, e))?.flatten().as_deref() == Some(user)
            }
            _ => false,
        })
    }

    /// A search cluster is kept by its id (a name is resolved; a later cluster could take it). A
    /// node without roll search can't tell, so it refuses one.
    fn canonical(&self, kind: roll_workspace::Kind, r#ref: &str) -> Option<String> {
        match kind {
            roll_workspace::Kind::Search => self.search.as_ref()?.store.id_of(r#ref).ok().flatten(),
            // By its id only: an upstream's name can be registered again by someone else.
            roll_workspace::Kind::McpUpstream => r#ref.starts_with("mcpu_").then(|| r#ref.to_string()),
            // By its name still, where that's good for it: nodes of the version before this one look for nothing else.
            roll_workspace::Kind::Queue => self.refs(kind, r#ref).into_iter().next(),
            _ => Some(r#ref.to_string()),
        }
    }

    /// A vhost's name and its id, or only its id if the name could have been somebody else's (`Broker::kept_vhost`).
    fn refs(&self, kind: roll_workspace::Kind, r#ref: &str) -> Vec<String> {
        let given = || vec![r#ref.to_string()];
        let Some(b) = self.queues.as_ref().filter(|_| kind == roll_workspace::Kind::Queue) else { return given() };
        match b.kept_vhost(r#ref) {
            Some(v) => b.goes_by_name(&v).then(|| v.name.clone()).into_iter().chain(v.id).collect(),
            None if b.vhost_exists(r#ref) => Vec::new(),
            None => given(),
        }
    }
    /// A service is in the project roll apps keeps it in (`Access`'s own reading of it), and a
    /// deleted one in none.
    fn kept_in(&self, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<Option<String>> {
        let Some(apps) = self.apps.as_ref().filter(|_| kind == roll_workspace::Kind::Service) else { return Ok(None) };
        let unread = |e: String| roll_workspace::Error::Internal(format!("the project {ref} is in: {e}"));
        match apps.upgrade().ok_or_else(|| unread("roll apps stopped".into()))?.store.service_any(r#ref) {
            Ok((s, deleted)) => Ok(deleted.is_none().then_some(s.project)),
            Err(apps_control::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(unread(e.to_string())),
        }
    }

    /// A search cluster with an owner is a person's (a project's has none), live or kept for
    /// restoring (a deleted one's kept home trusts nothing either). A node that can't read it says
    /// so (a move then waits for one that can).
    fn has_person_owner(&self, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        self.has_person_owner_read(kind, r#ref).unwrap_or(true)
    }

    fn has_person_owner_read(&self, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<bool> {
        if kind != roll_workspace::Kind::Search {
            return Ok(false);
        }
        let s = self.search.as_ref().ok_or_else(|| whose_unread(r#ref, "roll search isn't on this node"))?;
        Ok(matches!(s.store.owner_and_made(r#ref).map_err(|e| whose_unread(r#ref, e))?, Some((Some(_), ..))))
    }
}

/// After a product's own route changes a resource's credential (a password reset, a restore),
/// tell roll secrets, so every folder linking it live moves its digest at once (watches, syncs,
/// apps' redeploys and conditional reads see it). Without this they'd still see it within
/// seconds: a digest reads live values' fingerprints. It also ends what Health says of a leaked
/// password. Only the route's pattern is looked at, and whether a Postgres branch's role is given
/// another password (`{"rotate": true}`) or only shown.
pub async fn source_changes(axum::extract::State((s, api)): axum::extract::State<(Arc<Secrets>, Api)>, mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let post = req.method() == Method::POST;
    let changed = post.then(|| changed_source(req.uri().path())).flatten();
    let mut role = post.then(|| branch_role(req.uri().path())).flatten();
    if role.is_some() {
        let (parts, body) = req.into_parts();
        let Ok(body) = axum::body::to_bytes(body, ROLE_BODY_MAX).await else { return axum::response::IntoResponse::into_response(axum::http::StatusCode::PAYLOAD_TOO_LARGE) };
        role = role.filter(|_| serde_json::from_slice::<Json>(&body).is_ok_and(|b| b["rotate"] == true));
        req = Request::from_parts(parts, Body::from(body));
    }
    let resp = next.run(req).await;
    if !resp.status().is_success() {
        return resp;
    }
    if let Some((project, branch)) = role {
        let s = s.clone();
        tokio::task::spawn_blocking(move || {
            // The project's own password is its main branch's: another branch's new one leaves a
            // leaked one working.
            let main = api.call(Method::GET, &format!("/v1/projects/{}", enc(&project)), None).map(|p| p["branches"].as_array().into_iter().flatten().any(|b| b["name"] == "main" && (branch == "main" || b["id"] == *branch)));
            if let Err(e) = main.and_then(|main| if main { s.source_changed("postgres", &project) } else { Ok(()) }) {
                tracing::warn!("telling roll secrets a Postgres password changed failed: {e}");
            }
        });
    }
    if let Some((kind, r#ref, new)) = changed {
        tokio::task::spawn_blocking(move || {
            if let Err(e) = if new { s.source_changed(kind, &r#ref) } else { s.source_may_have_changed(kind, &r#ref) } {
                tracing::warn!(%kind, "telling roll secrets a credential changed failed: {e}");
            }
        });
    }
    resp
}

/// The most of a branch role's request [`source_changes`] reads: its body is one flag.
const ROLE_BODY_MAX: usize = 64 * 1024;

/// The project and branch whose role a Postgres route shows, or gives another password.
fn branch_role(path: &str) -> Option<(String, String)> {
    match path.trim_matches('/').split('/').collect::<Vec<_>>().as_slice() {
        ["v1", "projects", id, "branches", branch, "app-role"] => Some((id.to_string(), branch.to_string())),
        _ => None,
    }
}

/// The link kind and resource a credential-changing product route names, and whether it always
/// gives another credential: a restore or a reset may leave the one it had, so a leak of that one
/// isn't over.
fn changed_source(path: &str) -> Option<(&'static str, String, bool)> {
    let p: Vec<&str> = path.trim_matches('/').split('/').collect();
    match p.as_slice() {
        ["v1", "redis", "databases", id, how @ ("password" | "restore")] => Some(("redis", id.to_string(), *how == "password")),
        ["v1", "nosql", "databases", id, how @ ("password" | "reset" | "restore")] => Some(("nosql", id.to_string(), *how == "password")),
        ["v1", "projects", id, "branches", _, "restore" | "reset"] => Some(("postgres", id.to_string(), false)),
        ["v1", "apps", "services", _, "links", "postgres", id, "rotate"] => Some(("postgres", id.to_string(), true)),
        _ => None,
    }
}

/// roll secrets for roll apps' deploys (`apps_control::integrations::SecretSource`), set once the
/// store is open (it opens after roll apps starts).
#[derive(Clone, Default)]
pub struct ForApps(Arc<OnceLock<(Arc<Secrets>, Arc<roll_workspace::Workspace>)>>, Arc<std::sync::Mutex<std::collections::HashMap<String, roll_secrets::intercept::InterceptCa>>>, Arc<OnceLock<AppsPeople>>);

/// Who people are now, for binding a reference to a person outside their request
/// ([`ForApps::bind_ref_person`]): their account, and their session's grant.
type AppsPeople = (Arc<roll_accounts::Accounts>, Arc<roll_access::Access>);

/// A closed environment's placeholders' consumer: one a project environment (its services share
/// the network and the project's secrets there), so one interception CA covers them.
fn closed_consumer(project: &str, env: &str) -> String {
    format!("apps:{project}/{env}")
}

/// `Values.links` as roll apps' `SecretVar::link`: each linked key's `(kind, ref)`.
fn app_links(links: Vec<roll_secrets::Linked>) -> std::collections::HashMap<String, (String, String)> {
    links.into_iter().map(|l| (l.name, (l.kind, l.r#ref))).collect()
}

/// [`ForApps::digest_for`]: the digest, and (when the service's folder holds keys) each folder's
/// own, root then folder, to long-poll. None: no such project or environment.
type ServiceDigest = Option<(String, Option<(String, String)>)>;

fn service_digest(secrets: &Secrets, project: &str, env: &str, service: &str) -> anyhow::Result<ServiceDigest> {
    let caller = roll_secrets::Caller::consumer("roll:apps");
    let [root, folder] = service_paths(service);
    let r = match secrets.digest(project, env, &root, &caller) {
        Ok(d) => d,
        Err(roll_secrets::Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if secrets.secrets(project, env, &folder, &caller)?.is_empty() {
        return Ok(Some((r, None)));
    }
    let f = secrets.digest(project, env, &folder, &caller)?;
    use roll_crypto::sha2::Digest;
    let both = format!("svc:{:x}", roll_crypto::sha2::Sha256::digest(format!("{r}|{f}")));
    Ok(Some((both, Some((r, f)))))
}

/// The folders a service's deploy reads, in order: the environment's root, then the service's own
/// (`/services/<id>`, apps' `service_folder`), which wins on a clash. Exactly these two: never
/// `/services` itself or a sibling's folder (a folder read is that path's keys alone, nothing
/// under it), so one service's variables never reach another's resolve.
fn service_paths(service: &str) -> [String; 2] {
    ["/".to_string(), apps_control::model::service_folder(service)]
}

/// The service's two folders ([`service_paths`]) read by `read` as one answer, and the names its
/// own folder gave. A name the folder has, whatever came of it there (a value, a problem, a key
/// withheld, dynamic or bound to hosts), is the folder's: the root's of that name is dropped.
fn read_service<F: Fn(&str) -> roll_secrets::Result<roll_secrets::Values>>(service: &str, read: F) -> roll_secrets::Result<(roll_secrets::Values, std::collections::HashSet<String>)> {
    let [root, own] = service_paths(service);
    Ok(over_root(read(&root)?, read(&own)?))
}

fn over_root(mut root: roll_secrets::Values, own: roll_secrets::Values) -> (roll_secrets::Values, std::collections::HashSet<String>) {
    let mut names: std::collections::HashSet<String> = own.values.keys().cloned().collect();
    names.extend(own.problems.iter().map(|p| p.key.clone()));
    names.extend(own.dynamic.iter().chain(&own.withheld).chain(&own.bound).cloned());
    names.extend(own.followed.iter().map(|f| f.name.clone()));
    names.extend(own.placeholders.iter().map(|p| p.key.clone()));
    let mine: std::collections::HashSet<String> = own.values.keys().cloned().collect();
    let theirs = |k: &String| !names.contains(k);
    root.values.retain(|k, _| theirs(k));
    root.problems.retain(|p| theirs(&p.key));
    root.dynamic.retain(theirs);
    root.withheld.retain(theirs);
    root.bound.retain(theirs);
    root.sensitive.retain(theirs);
    root.linked.retain(theirs);
    root.links.retain(|l| theirs(&l.name));
    root.plain.retain(theirs);
    root.followed.retain(|f| theirs(&f.name));
    root.placeholders.retain(|p| theirs(&p.key));
    root.values.extend(own.values);
    root.problems.extend(own.problems);
    root.leases.extend(own.leases);
    root.lease_ends.extend(own.lease_ends);
    root.dynamic.extend(own.dynamic);
    root.withheld.extend(own.withheld);
    root.bound.extend(own.bound);
    root.sensitive.extend(own.sensitive);
    root.linked.extend(own.linked);
    root.links.extend(own.links);
    root.plain.extend(own.plain);
    root.followed.extend(own.followed);
    root.placeholders.extend(own.placeholders);
    (root, mine)
}

/// A service's resolve with roll apps' live link keys in its folder that failed taken out (its
/// own `no-inherit` links, docs/apps/links-in-secrets.md): a linked resource deleted, not
/// answering, or no longer reached by the link's maker leaves the link's variables out of the
/// deploy, and roll apps, reading the link itself when the folder's keys are missing, says so in
/// its notices, as before the keys moved.
///
/// Only that: a `live` key reads nothing stored, so its problem is its read of the resource, and a
/// failed read leaves no value (a type rule's misfit has the value, and stays a problem).
/// A `managed` key's problem is its stored value's (a decrypt or integrity failure) and always
/// stays, as does any other key's; a refusal of the whole resolve (a protected environment, a
/// freeze, an untrusted caller) is an `Err` before this. Logged by name and class, never the
/// problem's words (a link's error can name a host).
fn not_app_links(secrets: &Secrets, project: &str, env: &str, service: &str, v: &mut roll_secrets::Values) {
    if v.problems.is_empty() {
        return;
    }
    let folder = apps_control::model::service_folder(service);
    let listed = secrets.secrets(project, env, &folder, &roll_secrets::Caller::consumer("roll:apps")).unwrap_or_default();
    let live_links: std::collections::HashSet<String> = listed
        .into_iter()
        .filter(|s| s.link.as_ref().is_some_and(|l| l.mode == roll_secrets::links::Mode::Live) && s.source == roll_secrets::Source::Own && s.tags.iter().any(|t| t == roll_secrets::names::NO_INHERIT))
        .map(|s| s.key)
        .collect();
    let failed_read = |p: &roll_secrets::Problem| live_links.contains(&p.key) && !v.values.contains_key(&p.key);
    let (left_out, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut v.problems).into_iter().partition(failed_read);
    v.problems = rest;
    for p in &left_out {
        tracing::info!(%project, %env, key = %p.key, class = "link_unresolved", "apps: a live link key in the service's folder didn't resolve (its resource gone, not answering, or out of its maker's reach), so it's left out");
        v.links.retain(|l| l.name != p.key);
        v.linked.retain(|n| *n != p.key);
        v.plain.retain(|n| *n != p.key);
    }
}

/// A service's read is complete, or it's an error naming the first key that fails and why, which
/// fails the deploy and leaves what runs with what it has: a key that doesn't resolve, or a dynamic
/// credential (it ends with its lease). Every read of [`ForApps`] goes through here, open or closed.
/// An untrusted preview starts without those keys instead, each logged. Answers the keys held back
/// because they reference one bound to hosts (`Secrets::values_without_bound`), for the notice that
/// says those are.
fn complete(secrets: &Secrets, project: &str, env: &str, service: &str, untrusted: bool, v: &mut roll_secrets::Values) -> anyhow::Result<Vec<String>> {
    not_app_links(secrets, project, env, service, v);
    let (held, failed): (Vec<_>, Vec<_>) = v.problems.iter().partition(|p| v.withheld.contains(&p.key));
    if untrusted {
        for p in failed.iter().filter(|p| !v.values.contains_key(&p.key)) {
            tracing::info!(%project, %env, key = %p.key, "apps: an untrusted preview's secret didn't resolve, so it's left out: {}", p.problem);
        }
    } else if let Some(p) = failed.first() {
        anyhow::bail!("{} of {env}'s secrets didn't resolve ({}: {})", failed.len(), p.key, p.problem);
    } else if let Some(k) = v.dynamic.first() {
        anyhow::bail!("{k} in {env} is a dynamic credential, which ends with its lease: link it as managed or live for a service");
    }
    Ok(held.into_iter().map(|p| p.key.clone()).collect())
}

/// A service's variables where no placeholder can stand for a key bound to hosts: those keys are
/// left out, never their values, and so is any that references one. Answers what the environment's
/// notice says was withheld, by name. One bound in the service's own folder that the environment's
/// root sets too fails instead: the service would go without its own key while another of that name
/// is there. An untrusted preview starts without it.
fn without_bound(secrets: &Secrets, project: &str, env: &str, service: &str, untrusted: bool, caller: &roll_secrets::Caller) -> anyhow::Result<(Vec<apps_control::integrations::SecretVar>, String)> {
    let read = |path: &str| secrets.values_without_bound(project, env, path, &format!("app:{service}"), false, caller);
    let [root, own] = service_paths(service);
    let (root, own) = (read(&root)?, read(&own)?);
    if let Some(k) = own.bound.iter().find(|k| root.values.contains_key(*k)) {
        anyhow::ensure!(untrusted, "{k} is bound to hosts in the service's own folder, and {env} can't give it as a placeholder now. The root of {env} has another {k}, which isn't the service's: whoever may reveal {env} sets its egress again, or one of the two is deleted");
        tracing::info!(%project, %env, key = %k, "apps: an untrusted preview's key is bound to hosts, so it's left out, and so is the root's of that name");
    }
    let (mut v, mine) = over_root(root, own);
    let held = complete(secrets, project, env, service, untrusted, &mut v)?;
    let mut what = "keys bound to hosts".to_string();
    if !v.bound.is_empty() {
        v.bound.sort();
        what += &format!(" ({})", v.bound.join(", "));
    }
    if !held.is_empty() {
        what += &format!(", and {}, which reference one", held.join(", "));
    }
    let (sensitive, links): (std::collections::HashSet<String>, _) = (v.sensitive.into_iter().collect(), app_links(v.links));
    let vars = v.values.into_iter().map(|(name, value)| apps_control::integrations::SecretVar { binding: None, link: links.get(&name).cloned(), sensitive: sensitive.contains(&name), plain: false, folder: mine.contains(&name), value: value.expose().to_string(), name }).collect();
    Ok((vars, what))
}

/// A CA kept no closer than this to its end: a newer one is asked for, and apps redeploys to it.
const CA_RENEW_MS: i64 = 3 * 3_600_000;

/// The project whose secrets `service` gets, `None` for one that's gone or doesn't stand for the
/// service. A look-up that fails is an error, never a no: the service would start with none of its
/// variables and nobody would be told.
fn stands_for(ws: &roll_workspace::Workspace, project: &str, service: &str) -> anyhow::Result<Option<roll_workspace::Project>> {
    match ws.get(roll_workspace::Scope::All, project) {
        Ok(p) => Ok(ws.trusts_read(project, roll_workspace::Kind::Service, service)?.then_some(p)),
        Err(roll_workspace::Error::NotFound(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl ForApps {
    pub fn set(&self, secrets: Arc<Secrets>, workspace: Arc<roll_workspace::Workspace>) {
        let _ = self.0.set((secrets, workspace));
    }

    /// roll's accounts and roll-access, once both are open.
    pub fn set_people(&self, accounts: Arc<roll_accounts::Accounts>, access: Arc<roll_access::Access>) {
        let _ = self.2.set((accounts, access));
    }
}

/// roll secrets' answer to roll apps acting as a person, in its own words: its step-up as
/// [`apps_control::integrations::StepUp`], which roll apps answers as its own
/// `step_up_required` so the person is asked to confirm it's them (never a plain refusal).
fn for_apps(e: Error) -> anyhow::Error {
    match e {
        Error::StepUpRequired(why) => apps_control::integrations::StepUp(why).into(),
        // A person whose reveals wait on another person's approval: told to ask, as roll secrets says.
        Error::RevealApprovalRequired(why) => apps_control::integrations::Approval { code: "reveal_approval_required", why, lasting: None, link: None }.into(),
        Error::LastingApprovalRequired(why, ask) => apps_control::integrations::Approval { code: "lasting_approval_required", why, lasting: serde_json::to_value(&ask.lasting).ok(), link: None }.into(),
        e => anyhow::anyhow!("{e}"),
    }
}

/// [`for_apps`] for a reference's refusal.
fn refused_for_apps(e: roll_secrets::Refusal) -> anyhow::Error {
    match e {
        roll_secrets::Refusal::Failed(e) => for_apps(e),
        e => anyhow::anyhow!("{e}"),
    }
}

/// roll secrets' caller for roll apps' asker (`Secrets::caller_of`), marked as a tool call through
/// roll's MCP server where it was one (`Asker::mcp`, from `roll_access::evaluate::McpCall`): an
/// apps door that asks roll secrets' rule answers as roll secrets' own routes do (review 33,
/// finding 1: an approved reveal is the person's to spend, never their agent's).
fn apps_caller(secrets: &Secrets, who: apps_control::integrations::Asker<'_>) -> Result<roll_secrets::Caller, Error> {
    let caller = secrets.caller_of(who.operator, who.user, who.grant)?;
    Ok(if who.mcp { caller.through_mcp() } else { caller })
}

#[async_trait::async_trait]
impl apps_control::integrations::SecretSource for ForApps {
    fn name(&self) -> &'static str {
        "roll secrets"
    }

    /// The service's project's `env`, resolved as `app:<svc>`. A project or environment roll
    /// secrets doesn't have is no variables (a service needn't use secrets), and so is a project
    /// that doesn't stand for the service (`Workspace::trusts_read`); where either can't be looked
    /// up, it's an error, not no variables. An unresolved reference fails the deploy, and so does a dynamic credential: it ends with its lease, and a service that scales
    /// to zero can't renew it. An untrusted ephemeral environment (a preview of code nobody vetted)
    /// reads as roll previews' own resolve does: no protected environment, no sensitive key, no
    /// dynamic credential, and what doesn't resolve is left out rather than failing the deploy.
    async fn resolve(&self, project: &str, env: &str, service: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: deploy again in a moment"))?;
        let (project, env, service) = (project.to_string(), env.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            if stands_for(&ws, &project, &service)?.is_none() {
                tracing::warn!(%project, %service, "apps: the project is gone or doesn't stand for the service, so it gets none of the project's secrets");
                return Ok(Vec::new());
            }
            let consumer = format!("app:{service}");
            let caller = roll_secrets::Caller::consumer(&consumer);
            let untrusted = match secrets.environment(&project, &env, &caller) {
                Ok(e) => e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted,
                Err(roll_secrets::Error::NotFound(_)) => return Ok(Vec::new()),
                Err(e) => return Err(e.into()),
            };
            // roll secrets narrows an untrusted environment's reader itself (no protected
            // environment, no sensitive key). Dynamic keys are never issued here: a service's
            // credential can't end with a lease, so one refuses the deploy below, and nothing is
            // minted (a role made, a lease kept) for a deploy that's refused.
            let (mut v, own) = read_service(&service, |path| secrets.values_for(&project, &env, path, true, Some(&consumer), false, &caller))?;
            complete(&secrets, &project, &env, &service, untrusted, &mut v)?;
            // Linked keys are addresses as rolld sees them: apps rewrites them for the container,
            // and leaves out of an environment with data of its own those that reach what it branched.
            let links = app_links(v.links);
            // Sensitive keys (and keys holding one through a reference) are flagged: apps seals
            // them and never shows them, not even to whoever may reveal the environment.
            let sensitive: std::collections::HashSet<String> = v.sensitive.into_iter().collect();
            // Link fields that aren't credentials (a host, a port): apps' logs may show these.
            let plain: std::collections::HashSet<String> = v.plain.into_iter().collect();
            Ok(v.values.into_iter().map(|(name, value)| apps_control::integrations::SecretVar { binding: None, link: links.get(&name).cloned(), sensitive: sensitive.contains(&name), plain: plain.contains(&name), folder: own.contains(&name), value: value.expose().to_string(), name }).collect())
        })
        .await?
    }

    /// A closed environment's secrets as [`Self::resolve`] reads them, but every key bound to hosts
    /// a placeholder for the project environment's consumer ([`closed_consumer`]), made by the
    /// project's owner (the operator for the operator's projects): it swaps only while they may
    /// reveal there.
    async fn resolve_closed(&self, project: &str, env: &str, service: &str, maker: Option<&str>, mint: bool) -> anyhow::Result<apps_control::integrations::ClosedSecrets> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: deploy again in a moment"))?;
        let (project, env, service, asked) = (project.to_string(), env.to_string(), service.to_string(), maker.map(str::to_string));
        tokio::task::spawn_blocking(move || {
            let none = apps_control::integrations::ClosedSecrets::default();
            let Some(p) = stands_for(&ws, &project, &service)? else { return Ok(none) };
            let consumer_caller = roll_secrets::Caller::consumer(&format!("app:{service}"));
            let untrusted = match secrets.environment(&project, &env, &consumer_caller) {
                Ok(e) => e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted,
                Err(roll_secrets::Error::NotFound(_)) => return Ok(none),
                Err(e) => return Err(e.into()),
            };
            // Who closed it, else (before that was kept) the project's owner; the operator only
            // for the operator's own projects, never as the maker of a person's.
            // Named as no one (`closed_by: null`, roll previews' rules saved by the operator): the
            // keys bound to hosts are withheld before anything of them is decrypted
            // (`values_without_bound`), and so is a key whose value references one.
            if asked.as_deref() == Some("") {
                let (vars, what) = without_bound(&secrets, &project, &env, &service, untrusted, &consumer_caller)?;
                return Ok(apps_control::integrations::ClosedSecrets { vars, notice: Some(format!("{what} withheld: no one who may reveal {env} closed it")) });
            }
            let maker = match asked {
                Some(m) if m != "operator" || p.owner.is_empty() => m,
                _ if p.owner.is_empty() => "operator".to_string(),
                _ => p.owner.clone(),
            };
            // An untrusted preview (a fork's) reads as code nobody vetted: no protected
            // environment, and placeholders only where a binding opts in.
            let caller = if untrusted { secrets.untrusted(&project, &consumer_caller)? } else { consumer_caller };
            // A listing or a staleness check: no placeholder made (each is a record, an audit row
            // and a new random text), a key bound to hosts a marker with its binding.
            if !mint {
                // Each folder's keys, the service's own over the root's of the same name; of them,
                // those bound to hosts, with the hosts as its placeholder's record names them
                // (what a deploy's binding is).
                let [root, folder] = service_paths(&service);
                let mut listed: std::collections::HashMap<String, (Option<String>, bool)> = std::collections::HashMap::new();
                for (path, mine) in [(&root, false), (&folder, true)] {
                    for s in secrets.secrets(&project, &env, path, &caller)? {
                        let hosts = s.hosts.map(|h| {
                            let mut h = h.hosts;
                            h.sort();
                            h.join(",")
                        });
                        listed.insert(s.key, (hosts, mine));
                    }
                }
                // The rest without decrypting a bound key, or resolving a reference to one.
                let (mut v, own) = read_service(&service, |path| secrets.values_without_bound(&project, &env, path, &format!("app:{service}"), false, &caller))?;
                complete(&secrets, &project, &env, &service, untrusted, &mut v)?;
                let (links, sensitive, plain): (_, std::collections::HashSet<String>, std::collections::HashSet<String>) = (app_links(v.links), v.sensitive.into_iter().collect(), v.plain.into_iter().collect());
                let bound: Vec<(String, String, bool)> = listed.into_iter().filter_map(|(k, (h, mine))| Some((k, h?, mine))).collect();
                let mut vars: Vec<apps_control::integrations::SecretVar> = v
                    .values
                    .into_iter()
                    .filter(|(name, _)| !bound.iter().any(|(k, _, _)| k == name))
                    .map(|(name, value)| apps_control::integrations::SecretVar { binding: None, link: links.get(&name).cloned(), sensitive: sensitive.contains(&name), plain: plain.contains(&name), folder: own.contains(&name), value: value.expose().to_string(), name })
                    .collect();
                vars.extend(bound.into_iter().map(|(name, hosts, mine)| apps_control::integrations::SecretVar { binding: Some(hosts), link: None, sensitive: false, plain: false, folder: mine, value: "rlph_(made at deploy)".into(), name }));
                return Ok(apps_control::integrations::ClosedSecrets { vars, notice: None });
            }
            // Two days: past one CA renewal (they're made again with each), so an environment
            // asleep across one wakes with live ones; each swap still checks everything.
            let ask = roll_secrets::placeholders::Ask { minutes: Some(48 * 60), maker: Some(&maker) };
            let v = match read_service(&service, |path| secrets.values_with_placeholders(&project, &env, path, &closed_consumer(&project, &env), false, ask, &caller)) {
                Ok(v) => v,
                // Its maker can't reveal here now (`maker_unreachable`: demoted, removed, a token
                // revoked or narrowed): the keys bound to hosts are withheld (never their values
                // instead), the rest read as they would be, and said. Any other refusal surfaces.
                Err(roll_secrets::Error::MakerUnreachable(why)) => {
                    let (vars, what) = without_bound(&secrets, &project, &env, &service, untrusted, &caller)?;
                    let notice = format!("{what} withheld: {maker}, who closed {env}, can no longer reveal it ({why}); whoever may sets its egress again to turn them back on");
                    return Ok(apps_control::integrations::ClosedSecrets { vars, notice: Some(notice) });
                }
                Err(e) => return Err(e.into()),
            };
            let (mut v, own) = v;
            complete(&secrets, &project, &env, &service, untrusted, &mut v)?;
            let links = app_links(v.links);
            let sensitive: std::collections::HashSet<String> = v.sensitive.into_iter().collect();
            let plain: std::collections::HashSet<String> = v.plain.into_iter().collect();
            // Each placeholder's binding: what its staleness is judged by.
            let bindings: std::collections::HashMap<String, String> = v
                .placeholders
                .iter()
                .map(|p| {
                    let mut h = p.hosts.clone();
                    h.sort();
                    (p.key.clone(), h.join(","))
                })
                .collect();
            Ok(apps_control::integrations::ClosedSecrets { vars: v.values.into_iter().map(|(name, value)| apps_control::integrations::SecretVar { binding: bindings.get(&name).cloned(), link: links.get(&name).cloned(), sensitive: sensitive.contains(&name), plain: plain.contains(&name), folder: own.contains(&name), value: value.expose().to_string(), name }).collect(), notice: None })
        })
        .await?
    }

    /// The project environment's interception CA (roll secrets' `intercept_ca`), kept while it
    /// stands and isn't near its end, and roll secrets' filter (rolld's `CaInterception`). None:
    /// no live placeholder of a key bound to hosts.
    async fn intercept(&self, project: &str, env: &str, hosts: &[String]) -> anyhow::Result<Option<apps_control::integrations::Intercept>> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let consumer = closed_consumer(project, env);
        let cache = self.1.clone();
        let hosts: Vec<String> = hosts.iter().map(|h| h.trim().to_ascii_lowercase()).collect();
        tokio::task::spawn_blocking(move || {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
            let kept = cache.lock().unwrap_or_else(|p| p.into_inner()).get(&consumer).cloned();
            let ca = match kept {
                // Kept while it stands, isn't near its end, and names every host its placeholders
                // are bound to now (one bound since gets a CA that names it).
                Some(ca) if ca.expires_at - now > CA_RENEW_MS && hosts.iter().all(|h| ca.hosts.contains(h)) && secrets.intercept_ca_live(&ca.id).unwrap_or(false) => ca,
                _ => match secrets.intercept_ca(&consumer, None) {
                    Ok(ca) => {
                        cache.lock().unwrap_or_else(|p| p.into_inner()).insert(consumer.clone(), ca.clone());
                        ca
                    }
                    Err(roll_secrets::Error::NotFound(_)) => return Ok(None),
                    Err(e) => return Err(anyhow::anyhow!("{e}")),
                },
            };
            Ok(Some(apps_control::integrations::Intercept { ca_pem: ca.cert_pem.clone(), expires_at: ca.expires_at, interception: Arc::new(crate::intercept::CaInterception::new(secrets.clone(), ca)) }))
        })
        .await?
    }

    async fn end_intercept(&self, project: &str, env: &str) -> anyhow::Result<()> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let consumer = closed_consumer(project, env);
        self.1.lock().unwrap_or_else(|p| p.into_inner()).remove(&consumer);
        tokio::task::spawn_blocking(move || secrets.end_consumer(&consumer).map(|_| ()).map_err(|e| anyhow::anyhow!("{e}"))).await?
    }

    /// apps' `…/variables/values` shows secrets' values: only to whoever may reveal `env` by roll
    /// secrets' own rules (a token's scope, a person's own projects, protected environments).
    /// A variable's `roll://` reference to its own environment (apps refuses another's), read as
    /// the service through `resolve_for`: the project is the one whose canvas holds the service
    /// and stands for it, and the read is audited as `apps:service:<id>`. An untrusted preview
    /// reads as an untrusted copy (no protected environment, no sensitive key).
    async fn resolve_ref(&self, project: &str, env: &str, service: &str, reference: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: deploy again in a moment"))?;
        let (project, env, service, reference) = (project.to_string(), env.to_string(), service.to_string(), reference.to_string());
        tokio::task::spawn_blocking(move || {
            let caller = roll_secrets::Caller::consumer(&format!("app:{service}"));
            let untrusted = matches!(secrets.environment(&project, &env, &caller), Ok(e) if e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted);
            let mut r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            if untrusted {
                r = r.untrusted();
            }
            secrets.resolve_for(&r, &reference).map(|v| v.value.expose().to_string()).map_err(|e| anyhow::anyhow!("{e}"))
        })
        .await?
    }

    /// The environment's digest (versions and keyed fingerprints, nothing decrypted): apps keeps
    /// it with each live deployment and says when the secrets changed since. None for a project
    /// or environment roll secrets doesn't have.
    async fn digest(&self, project: &str, env: &str) -> anyhow::Result<Option<String>> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(None) };
        let (project, env) = (project.to_string(), env.to_string());
        tokio::task::spawn_blocking(move || match secrets.digest(&project, &env, "/", &roll_secrets::Caller::consumer("roll:apps")) {
            Ok(d) => Ok(Some(d)),
            Err(roll_secrets::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        })
        .await?
    }

    async fn wait_digest(&self, project: &str, env: &str, since: &str, wait: std::time::Duration) -> anyhow::Result<Option<String>> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(None) };
        // Held polls are counted per principal: one per environment, so a service's watch never
        // crowds out another's (the node's cap still holds).
        let caller = roll_secrets::Caller::consumer(&format!("roll:apps:{project}/{env}"));
        match roll_secrets::api::wait_digest(secrets, project.into(), env.into(), "/".into(), Some(since.into()), wait.as_secs(), caller).await {
            Ok(d) => Ok(Some(d)),
            Err(roll_secrets::Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The root's digest while the service's folder holds nothing (what every deployment from
    /// before folders went live with), else one over both folders.
    async fn digest_for(&self, project: &str, env: &str, service: &str) -> anyhow::Result<Option<String>> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(None) };
        let (project, env, service) = (project.to_string(), env.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || service_digest(&secrets, &project, &env, &service).map(|d| d.map(|d| d.0))).await?
    }

    /// Either folder moving wakes it (roll secrets' long poll on each), then the digest over both.
    async fn wait_digest_for(&self, project: &str, env: &str, service: &str, since: &str, wait: std::time::Duration) -> anyhow::Result<Option<String>> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(None) };
        let (p, e, svc) = (project.to_string(), env.to_string(), service.to_string());
        let s2 = secrets.clone();
        let Some((now, parts)) = tokio::task::spawn_blocking(move || service_digest(&s2, &p, &e, &svc)).await?? else { return Ok(None) };
        if now != since {
            return Ok(Some(now));
        }
        let caller = roll_secrets::Caller::consumer(&format!("roll:apps:{project}/{env}"));
        let [root, folder] = service_paths(service);
        let watch = |path: String, at: String| roll_secrets::api::wait_digest(secrets.clone(), project.into(), env.into(), path, Some(at), wait.as_secs(), caller.clone());
        match parts {
            // Nothing in the folder: its digest is the root's alone, and its first key wakes no
            // one before the wait ends (then it's looked at again).
            None => drop(watch(root, now).await),
            Some((r, f)) => {
                tokio::select! {
                    _ = watch(root, r) => {}
                    _ = watch(folder, f) => {}
                }
            }
        }
        self.digest_for(project, env, service).await
    }

    /// The project's `env` in roll secrets, not a preview's, and a project that stands for the
    /// service: where its variables can go.
    async fn folder_available(&self, project: &str, env: &str, service: &str) -> bool {
        let Some((secrets, ws)) = self.0.get().cloned() else { return false };
        let (project, env, service) = (project.to_string(), env.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            let Ok(p) = ws.get(roll_workspace::Scope::All, &project) else { return false };
            ws.trusts(&p, roll_workspace::Kind::Service, &service) && matches!(secrets.environment(&project, &env, &roll_secrets::Caller::consumer("roll:apps")), Ok(e) if e.kind != roll_secrets::EnvironmentKind::Ephemeral)
        })
        .await
        .unwrap_or(false)
    }

    /// One change in the service's folder, as the person or token asking (`caller_of`: their
    /// grant, never the operator for them): written where they may write; a change request opened
    /// as them where the environment or a folder policy needs approval; else refused, in roll
    /// secrets' words (a value is never in them: `Op`'s `Debug` redacts it).
    async fn write_folder(&self, who: apps_control::integrations::Asker<'_>, project: &str, env: &str, service: &str, set: Vec<apps_control::integrations::FolderVar>, unset: Vec<String>, retire_now: bool, message: &str) -> anyhow::Result<apps_control::integrations::FolderWrite> {
        use apps_control::integrations::FolderWrite;
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let (project, env, service, message) = (project.to_string(), env.to_string(), service.to_string(), message.to_string());
        tokio::task::spawn_blocking(move || {
            let p = ws.get(roll_workspace::Scope::All, &project).map_err(|e| anyhow::anyhow!("{e}"))?;
            anyhow::ensure!(ws.trusts(&p, roll_workspace::Kind::Service, &service), "project {project} doesn't stand for {service}, so its secrets hold none of its variables");
            let batch = || roll_secrets::Batch {
                path: Some(apps_control::model::service_folder(&service)),
                message: Some(message.clone()),
                ops: set
                    .iter()
                    .map(|v| match &v.link {
                        // A link's key (docs/apps/links-in-secrets.md): roll secrets' own link, live
                        // or issued for this environment's keys (`managed`), never inherited by an
                        // environment based on this one (a preview's).
                        Some(l) => {
                            let mode = if l.managed { roll_secrets::links::Mode::Managed } else { roll_secrets::links::Mode::Live };
                            let link = roll_secrets::Link { kind: l.kind.as_str().to_string(), r#ref: l.r#ref.clone(), field: l.field.clone(), mode, options: l.options.clone() };
                            roll_secrets::Op::Set { key: v.name.clone(), value: None, comment: None, tags: Some(vec![roll_secrets::names::NO_INHERIT.to_string()]), kind: None, link: Some(Some(link)), path: None, expires_at: None, if_version: None }
                        }
                        None => roll_secrets::Op::Set { key: v.name.clone(), value: Some(v.value.clone()), comment: None, tags: v.sensitive.then(|| vec![roll_secrets::names::SENSITIVE.to_string()]), kind: None, link: None, path: None, expires_at: None, if_version: None },
                    })
                    // Deleted links' issued credentials end at once where asked (an unlink, a
                    // deleted service), not after the grace kept for rotations.
                    .chain(unset.iter().map(|k| roll_secrets::Op::Delete { key: k.clone(), kind: None, path: None, if_version: None, retire_now }))
                    .collect(),
                if_seq: None,
                confirm: None,
            };
            match secrets.batch(&project, &env, batch(), &caller) {
                Ok(a) => match (a.change, a.request) {
                    (_, Some(r)) => Ok(FolderWrite::Requested { id: r.id }),
                    (Some(c), None) => Ok(FolderWrite::Applied { seq: c.seq }),
                    (None, None) => Ok(FolderWrite::Applied { seq: 0 }),
                },
                Err(roll_secrets::Error::Conflict("approval_required", _)) => Ok(FolderWrite::Requested { id: secrets.open_request(&project, &env, batch(), &caller).map_err(for_apps)?.id }),
                Err(e) => Err(for_apps(e)),
            }
        })
        .await?
    }

    /// The root's and the service's folder's keys as roll apps lists them (no value read).
    async fn service_keys(&self, project: &str, env: &str, service: &str) -> anyhow::Result<Vec<apps_control::integrations::ServiceKey>> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(Vec::new()) };
        let (project, env, service) = (project.to_string(), env.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            let caller = roll_secrets::Caller::consumer("roll:apps");
            let [root, folder] = service_paths(&service);
            let mut out = Vec::new();
            for (path, mine) in [(root, false), (folder, true)] {
                let listed = match secrets.secrets(&project, &env, &path, &caller) {
                    Ok(l) => l,
                    Err(roll_secrets::Error::NotFound(_)) => Vec::new(),
                    Err(e) => return Err(anyhow::anyhow!("{e}")),
                };
                out.extend(listed.into_iter().map(|s| apps_control::integrations::ServiceKey {
                    folder: mine,
                    own: s.source == roll_secrets::Source::Own,
                    no_inherit: s.tags.iter().any(|t| t == roll_secrets::names::NO_INHERIT),
                    managed: s.link.as_ref().is_some_and(|l| l.mode == roll_secrets::links::Mode::Managed),
                    link: s.link.and_then(|l| Some((apps_control::model::LinkKind::parse(&l.kind).ok()?, l.r#ref))),
                    version: s.version,
                    name: s.key,
                }));
            }
            Ok(out)
        })
        .await?
    }

    /// A moved service's link keys out of its folder in a project it left, as whoever made or
    /// offered the move (`Secrets::delete_keys_as_maker`: their rights checked now, audited as
    /// `apps:move:<id>` acting for them), their issued credentials ending at once. Unlike a folder
    /// write, this doesn't ask whether the project still stands for the service (after a transfer
    /// it doesn't): it deletes only, in the maker's own project at their own rights, and only keys
    /// roll apps listed as its links' there.
    async fn delete_keys_as_maker(&self, maker: &str, project: &str, env: &str, service: &str, keys: Vec<String>) -> anyhow::Result<Result<usize, String>> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let (maker, project, env, service) = (maker.to_string(), project.to_string(), env.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            let folder = apps_control::model::service_folder(&service);
            match secrets.delete_keys_as_maker(&project, &env, &folder, &keys, &maker, &format!("apps:move:{service}"), true) {
                Ok(Ok(n)) => Ok(Ok(n)),
                Ok(Err(kept)) => Ok(Err(format!("{}: {}", kept.name(), kept.why()))),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            }
        })
        .await?
    }

    /// The service's folder in each of the project's environments that has one, deleted through
    /// roll secrets' folder delete as `who`: the asker's grant (`caller_of`), or whoever deleted
    /// the service at their rights now (`Secrets::delete_folder_as_maker`, audited as the purge
    /// `apps:purge:<id>` acting for them). Its syncs pause in the same write. Where they can't, or
    /// the project no longer stands for the service, the folder stays and roll secrets' refusal
    /// (never a value) says why. The service is gone, so what roll secrets issued for its keys
    /// ends with the folder (`retire_now`), not after their grace.
    async fn delete_folders(&self, who: apps_control::integrations::Deleter<'_>, project: &str, service: &str) -> anyhow::Result<Vec<apps_control::integrations::FolderGone>> {
        use apps_control::integrations::{Deleter, FolderGone};
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        enum By {
            Caller(Result<roll_secrets::Caller, String>),
            Maker(String),
            Nobody,
        }
        let by = match who {
            Deleter::Asking(a) => By::Caller(apps_caller(&secrets, a).map_err(|e| e.to_string())),
            Deleter::Maker(m) => By::Maker(m.to_string()),
            Deleter::Nobody => By::Nobody,
        };
        let (project, service) = (project.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            let apps = roll_secrets::Caller::consumer("roll:apps");
            let envs = match secrets.environments(&project, &apps) {
                Ok(e) => e,
                Err(roll_secrets::Error::NotFound(_)) => return Ok(Vec::new()),
                Err(e) => return Err(anyhow::anyhow!("{e}")),
            };
            let folder = apps_control::model::service_folder(&service);
            // Only where it is: a listing roll apps can't read (a frozen environment) is tried.
            let there = |slug: &str| secrets.folders(&project, slug, "/services", &apps).map_or(true, |fs| fs.iter().any(|f| f.path == folder));
            let present: Vec<String> = envs.into_iter().map(|e| e.slug).filter(|slug| there(slug)).collect();
            if present.is_empty() {
                return Ok(Vec::new());
            }
            let stands = ws.get(roll_workspace::Scope::All, &project).is_ok_and(|p| ws.trusts(&p, roll_workspace::Kind::Service, &service));
            let caller = match by {
                _ if !stands => Err(format!("project {project} doesn't stand for {service}, so nothing deletes its folder through it")),
                By::Caller(c) => c,
                By::Maker(m) => {
                    let done = secrets.delete_folder_as_maker(&project, &folder, &m, &format!("apps:purge:{service}"), true)?;
                    let deleted = done.deleted.into_iter().map(|environment| FolderGone { environment, kept: None });
                    let kept = done.kept.into_iter().map(|k| FolderGone { kept: Some(format!("{}: {}", k.kept.name(), k.kept.why())), environment: k.environment });
                    return Ok(deleted.chain(kept).collect());
                }
                By::Nobody => Err("roll apps doesn't know who deleted the service, so nobody's rights can delete its folder".to_string()),
            };
            let mut out = Vec::new();
            for slug in present {
                let kept = match &caller {
                    Err(why) => Some(why.clone()),
                    Ok(c) => match secrets.delete_folder(&project, &slug, &folder, true, c) {
                        Ok(_) => None,
                        // Gone meanwhile; else the caller can't see the project (its 404).
                        Err(roll_secrets::Error::NotFound(_)) if !there(&slug) => continue,
                        Err(e) => Some(e.to_string()),
                    },
                };
                out.push(FolderGone { environment: slug, kept });
            }
            Ok(out)
        })
        .await?
    }

    /// A managed link key in the service's folder rotated as the person or token asking
    /// (`caller_of`), with the keys sharing its credential: its version before, read as roll apps
    /// just before, and who asked as roll secrets records a maker.
    async fn rotate_key(&self, who: apps_control::integrations::Asker<'_>, project: &str, env: &str, service: &str, key: &str) -> anyhow::Result<apps_control::integrations::RotatedKey> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let (project, env, key, folder) = (project.to_string(), env.to_string(), key.to_string(), apps_control::model::service_folder(service));
        tokio::task::spawn_blocking(move || {
            let apps = roll_secrets::Caller::consumer("roll:apps");
            let version = secrets.secrets(&project, &env, &folder, &apps)?.into_iter().find(|s| s.key == key && s.source == roll_secrets::Source::Own).map(|s| s.version).ok_or_else(|| anyhow::anyhow!("no key {key} in {env}'s {folder}"))?;
            secrets.rotate(&project, &env, &folder, &key, &caller).map_err(for_apps)?;
            Ok(apps_control::integrations::RotatedKey { version, by: caller.made_by().to_string() })
        })
        .await?
    }

    /// The check [`Self::rotate_key`]'s rotation makes first (write on the key), without rotating.
    async fn may_rotate_key(&self, who: apps_control::integrations::Asker<'_>, project: &str, env: &str, service: &str, key: &str) -> anyhow::Result<()> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let folder = apps_control::model::service_folder(service);
        caller.need(roll_secrets::Action::Write, &roll_secrets::Scope::at(project, env, &folder).key(key)).map_err(for_apps)
    }

    /// roll secrets' `retire_previous_now` in the service's folder, as `by`.
    async fn retire_previous(&self, project: &str, env: &str, service: &str, key: &str, version: i64, by: &str) -> anyhow::Result<bool> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (project, env, key, by, folder) = (project.to_string(), env.to_string(), key.to_string(), by.to_string(), apps_control::model::service_folder(service));
        tokio::task::spawn_blocking(move || Ok(secrets.retire_previous_now(&project, &env, &folder, &key, version, &by).map_err(|e| anyhow::anyhow!("{e}"))?.revoked)).await?
    }

    async fn folder_request(&self, project: &str, env: &str, id: &str) -> anyhow::Result<apps_control::integrations::RequestState> {
        use apps_control::integrations::RequestState;
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (project, env, id) = (project.to_string(), env.to_string(), id.to_string());
        tokio::task::spawn_blocking(move || {
            let r = secrets.request(&project, &env, &id, &roll_secrets::Caller::consumer("roll:apps")).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(match r.state.as_str() {
                "applied" => RequestState::Applied,
                "open" | "approved" => RequestState::Open,
                _ => RequestState::Ended,
            })
        })
        .await?
    }

    /// A new apps environment's own in roll secrets (`qa`), made as roll apps: a standard
    /// environment, no keys. The defaults (`production`, `staging`, `development`) come with the
    /// project whenever it's first used, so they're left to that.
    async fn ensure(&self, project: &str, env: &str) -> anyhow::Result<()> {
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(()) };
        if roll_secrets::DEFAULT_ENVIRONMENTS.iter().any(|(slug, _)| *slug == env) {
            return Ok(());
        }
        let (project, env) = (project.to_string(), env.to_string());
        tokio::task::spawn_blocking(move || {
            let caller = roll_secrets::Caller::consumer("roll:apps");
            match secrets.environments(&project, &caller) {
                Ok(_) => secrets.ensure_environment(&project, &env, roll_secrets::Ensure::default(), &caller).map(drop).map_err(anyhow::Error::from),
                Err(roll_secrets::Error::NotFound(_)) => Ok(()),
                Err(e) => Err(e.into()),
            }
        })
        .await?
    }

    /// An instance's token from roll's issuer, only for a service its project stands for
    /// (`Workspace::trusts`, as `resolve`), and only for an environment roll secrets has that
    /// isn't an untrusted preview (`Secrets::issue` refuses one: where `resolve` gives a fork's
    /// preview a narrowed read, it gets no token at all). None where the issuer isn't (no public
    /// URL).
    /// roll-oidc's one verifier, with roll's own keys pinned (in process, never fetched).
    async fn verify_issued(&self, token: &str, aud: &str) -> Option<String> {
        let (secrets, _) = self.0.get().cloned()?;
        let (token, aud) = (token.to_string(), aud.to_string());
        tokio::task::spawn_blocking(move || {
            let issuer = secrets.oidc_discovery().ok()?.get("issuer")?.as_str()?.to_string();
            let jwks = secrets.oidc_jwks().ok()?.to_string();
            let jwt = roll_oidc::Jwt::parse(&token).ok()?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
            roll_oidc::Keys::default().verify(None, Some(&jwks), &jwt, &issuer, &aud, now).ok()?;
            jwt.str("sub").map(str::to_string)
        })
        .await
        .ok()
        .flatten()
    }

    async fn issue(&self, project: &str, service: &str, env: &str, aud: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let subject = roll_secrets::Subject::App { project: project.to_string(), service: service.to_string(), env: env.to_string() };
        let (aud, service) = (aud.to_string(), service.to_string());
        tokio::task::spawn_blocking(move || {
            let project = subject.project().to_string();
            let (project, service) = (&project, &service);
            let p = ws.get(roll_workspace::Scope::All, project).map_err(|e| anyhow::anyhow!("{e}"))?;
            if !ws.trusts(&p, roll_workspace::Kind::Service, service) {
                anyhow::bail!("project {project} doesn't stand for {service}, so roll signs no token for it");
            }
            if !secrets.issues() {
                return Ok(None);
            }
            Ok(Some(secrets.issue(subject, &aud, ttl)?))
        })
        .await?
    }

    /// A variable's reference into another environment, bound to whoever writes it
    /// (`Secrets::bind_ref`: they may reveal it for the service now): the maker to keep.
    async fn bind_ref(&self, who: apps_control::integrations::Asker<'_>, project: &str, service: &str, reference: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let (service, reference, _project) = (service.to_string(), reference.to_string(), project.to_string());
        tokio::task::spawn_blocking(move || {
            let r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            let maker = secrets.bind_ref(&r, &reference, &caller).map_err(refused_for_apps)?;
            Ok(serde_json::to_value(&maker)?.as_str().unwrap_or_default().to_string())
        })
        .await?
    }

    /// A Git login's reference, bound as the service's runtime read in `runtime_env`
    /// (`Secrets::bind_ref_runtime`; the gate asked for deploy on the service).
    async fn bind_ref_runtime(&self, who: apps_control::integrations::Asker<'_>, _project: &str, service: &str, reference: &str, runtime_env: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let (service, reference, runtime_env) = (service.to_string(), reference.to_string(), runtime_env.to_string());
        tokio::task::spawn_blocking(move || {
            let r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            let maker = secrets.bind_ref_runtime(&r, &reference, &caller, &runtime_env).map_err(refused_for_apps)?;
            Ok(serde_json::to_value(&maker)?.as_str().unwrap_or_default().to_string())
        })
        .await?
    }

    /// A reference kept before roll apps bound its own environment's, bound as `user` (who the
    /// audit log says set it) would be writing it now: their account as roll's accounts have it
    /// now (gone, disabled or outside the allowed domains refuses), their session's rules as
    /// roll-access builds them now. With deploy on the service in `env` (an admin always), a
    /// runtime binding (`Secrets::bind_ref_runtime`), else `Secrets::bind_ref`.
    async fn bind_ref_person(&self, user: &str, project: &str, service: &str, reference: &str, env: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let (accounts, access) = self.2.get().cloned().ok_or_else(|| anyhow::anyhow!("roll's accounts aren't open yet"))?;
        let (user, project, service, reference, env) = (user.to_string(), project.to_string(), service.to_string(), reference.to_string(), env.to_string());
        tokio::task::spawn_blocking(move || {
            let person = accounts.person(&user).map_err(|e| anyhow::anyhow!("{e}"))?.ok_or_else(|| anyhow::anyhow!("{user} can no longer sign in"))?;
            let deploys = person.admin || {
                let grant = access.session_grant(&user, None).map_err(|e| anyhow::anyhow!("{e}"))?;
                // Its protection as roll apps says it (rolld's resolver asks `Apps::env_protected`).
                let protected = access.resolvers.protected("apps", &service, &env);
                grant.allows(&apps_control::gate_resource(&project, Some(&service), &env, false, protected), roll_auth::scope::Action::Deploy) == roll_auth::scope::Outcome::Allow
            };
            // As their request would be: a signed-in person, their session's grant built now. No
            // session is behind it (they set it before roll apps bound references), so step-up
            // doesn't ask it, as it doesn't ask what someone registered before it was on.
            let caller = secrets.person_now(&person).map_err(|e| anyhow::anyhow!("{e}"))?;
            let r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            let maker = match deploys {
                true => secrets.bind_ref_runtime(&r, &reference, &caller, &env),
                false => secrets.bind_ref(&r, &reference, &caller),
            }
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(serde_json::to_value(&maker)?.as_str().unwrap_or_default().to_string())
        })
        .await?
    }

    /// The digest of the folder a bound reference reads, as its maker may now.
    async fn digest_as(&self, project: &str, env: &str, service: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (project, env, service, reference) = (project.to_string(), env.to_string(), service.to_string(), reference.to_string());
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let caller = roll_secrets::Caller::consumer(&format!("app:{service}"));
            let untrusted = matches!(secrets.environment(&project, &env, &caller), Ok(e) if e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted);
            let mut r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            if untrusted {
                r = r.untrusted();
            }
            secrets.digest_as(&r, &reference, &maker).map_err(|e| anyhow::anyhow!("{e}"))
        })
        .await?
    }

    /// That reference's value for the service in `env`, read as its maker may now (untrusted in an
    /// untrusted preview, as `resolve_ref`).
    async fn resolve_as(&self, project: &str, env: &str, service: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: deploy again in a moment"))?;
        let (project, env, service, reference) = (project.to_string(), env.to_string(), service.to_string(), reference.to_string());
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let caller = roll_secrets::Caller::consumer(&format!("app:{service}"));
            let untrusted = matches!(secrets.environment(&project, &env, &caller), Ok(e) if e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted);
            let mut r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            if untrusted {
                r = r.untrusted();
            }
            secrets.resolve_as(&r, &reference, &maker).map(|v| v.value.expose().to_string()).map_err(|e| anyhow::anyhow!("{e}"))
        })
        .await?
    }

    /// A reference read once for the asker's request on the service (`Secrets::use_once`: as
    /// them, no maker kept, a sensitive key only when opted in for `use_id` and only for `to`, the
    /// fixed host it goes to; untrusted in an untrusted preview, as `resolve_as`).
    async fn use_once(&self, who: apps_control::integrations::Asker<'_>, project: &str, env: &str, service: &str, reference: &str, use_id: &'static str, purpose: &str, to: Option<&'static str>) -> anyhow::Result<String> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting: try again in a moment"))?;
        let caller = apps_caller(&secrets, who).map_err(for_apps)?;
        let (project, env, service, reference, purpose) = (project.to_string(), env.to_string(), service.to_string(), reference.to_string(), purpose.to_string());
        tokio::task::spawn_blocking(move || {
            let untrusted = matches!(secrets.environment(&project, &env, &roll_secrets::Caller::consumer(&format!("app:{service}"))), Ok(e) if e.kind == roll_secrets::EnvironmentKind::Ephemeral && !e.trusted);
            let mut r = roll_secrets::ResourceRef::new(roll_workspace::Kind::Service, &service);
            if untrusted {
                r = r.untrusted();
            }
            secrets.use_once(&r, &reference, &caller, use_id, &purpose, to).map(|v| v.value.expose().to_string()).map_err(refused_for_apps)
        })
        .await?
    }

    /// Read as the asker (`Secrets::values_seen_by`: the service's read, with their rights), not
    /// as the service: the service follows the environment's base, imports and references into
    /// folders the asker may not reveal (production's, a protected environment's). Every key must
    /// resolve for them, and every `roll://` reference's key in its own folder; a shell's ask
    /// counts sensitive values too. Roll secrets asking their session to confirm it's them is a
    /// [`apps_control::integrations::StepUp`], never a no: they have the rights.
    async fn may_reveal(&self, who: apps_control::integrations::Asker<'_>, project: &str, env: &str, asks: &[(&str, apps_control::integrations::Reveal<'_>)]) -> anyhow::Result<bool> {
        // A step-up, or an approval to wait on, passes through; any other refusal is a no.
        let refused = |e: Error| match e {
            Error::StepUpRequired(_) | Error::RevealApprovalRequired(_) => Err(for_apps(e)),
            _ => Ok(false),
        };
        let Some((secrets, _)) = self.0.get().cloned() else { return Ok(false) };
        // One caller for the whole request: its approved reveal, used by its first read, covers
        // the rest of the answer.
        let caller = match apps_caller(&secrets, who) {
            Ok(c) => c,
            Err(e) => return refused(e),
        };
        // (consumer, env, folder, keys, sensitive)
        let mut folders: Vec<(String, String, String, Vec<String>, bool)> = Vec::new();
        for (service, ask) in asks {
            let consumer = format!("app:{service}");
            let [root, own] = service_paths(service);
            if !ask.keys.is_empty() {
                folders.push((consumer.clone(), env.to_string(), root, ask.keys.to_vec(), ask.sensitive));
            }
            if !ask.folder_keys.is_empty() {
                folders.push((consumer.clone(), env.to_string(), own, ask.folder_keys.to_vec(), ask.sensitive));
            }
            for r in ask.refs {
                match roll_secrets::Reference::parse(r) {
                    Ok(Some(r)) if r.project.is_none() => folders.push((consumer.clone(), r.env, r.path, vec![r.key], ask.sensitive)),
                    _ => return Ok(false),
                }
            }
        }
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            for (consumer, env, path, keys, sensitive) in &folders {
                match secrets.values_seen_by(&project, env, path, consumer, *sensitive, &caller) {
                    Ok(v) if keys.iter().all(|k| v.values.contains_key(k) && !v.problems.iter().any(|p| &p.key == k)) => {}
                    Ok(_) => return Ok(false),
                    // Where to ask, filled in with what was refused (review 32, nit 1).
                    Err(Error::RevealApprovalRequired(why)) => {
                        let link = apps_control::reveal_request_link(&project, env, Some(path), keys);
                        return Err(apps_control::integrations::Approval { code: "reveal_approval_required", why, lasting: None, link: Some(link) }.into());
                    }
                    Err(e) => return refused(e),
                }
            }
            Ok(true)
        })
        .await
        .unwrap_or(Ok(false))
    }
}

/// roll secrets for roll storage's replication targets (`s3_server::TargetCredentials`): a
/// target's `roll://` references resolve for the source bucket, the canvas resource asking
/// (`Secrets::resolve_for`: its project must stand for it; audited as `storage:bucket:<name>`).
/// Set once the store is open (it opens after storage starts).
#[derive(Clone, Default)]
pub struct ForStorage(Arc<OnceLock<Arc<Secrets>>>);

impl ForStorage {
    pub fn set(&self, secrets: Arc<Secrets>) {
        let _ = self.0.set(secrets);
    }

    async fn run<T: Send + 'static>(&self, bucket: &str, reference: &str, f: fn(&Secrets, &roll_secrets::ResourceRef, &str) -> Result<T, roll_secrets::Refusal>) -> Result<T, String> {
        let secrets = self.0.get().cloned().ok_or("roll secrets is starting")?;
        let (resource, reference) = (roll_secrets::ResourceRef::new(roll_workspace::Kind::Bucket, bucket), reference.to_string());
        tokio::task::spawn_blocking(move || f(&secrets, &resource, &reference).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())?
    }
}

impl s3_server::TargetCredentials for ForStorage {
    fn resolve<'a>(&'a self, bucket: &'a str, reference: &'a str) -> futures::future::BoxFuture<'a, Result<s3_store::Secret, String>> {
        Box::pin(async move { self.run(bucket, reference, |s, r, x| s.resolve_for(r, x).map(|v| s3_store::Secret::new(v.value.expose()))).await })
    }

    fn digest<'a>(&'a self, bucket: &'a str, reference: &'a str) -> futures::future::BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { self.run(bucket, reference, |s, r, x| s.digest_for(r, x)).await })
    }
}

/// A reference's refusal that waits on another person's approval, as another product answers it
/// (`roll_secrets::Error::approval`).
fn refused_approval(e: &roll_secrets::Refusal) -> Option<roll_auth::approval::Approval> {
    match e {
        roll_secrets::Refusal::Failed(e) => e.approval(),
        _ => None,
    }
}

/// roll secrets for roll's MCP gateway (`roll_mcp::gateway::SecretRefs`): a project upstream's
/// `roll://` credential is bound by whoever registers it (`Secrets::bind_ref`, the caller as a
/// request to secrets would be) and read as that maker at every request (`resolve_as`, their
/// rights looked up again), for the upstream (`mcp:mcp_upstream:<id>` in the audit log). A
/// reference reads only into the project the upstream is at home in.
pub struct ForMcp(pub Arc<Secrets>);

impl ForMcp {
    fn resource(upstream: &str) -> roll_secrets::ResourceRef {
        roll_secrets::ResourceRef::new(roll_workspace::Kind::McpUpstream, upstream)
    }

    /// Whether `reference` reads into `project` for the upstream: the one project that holds it
    /// and stands for it (`Secrets::project_for`) must be its home, never another canvas's.
    fn in_home(&self, resource: &roll_secrets::ResourceRef, reference: &str, project: &str) -> Result<(), roll_secrets::Refusal> {
        let named = roll_secrets::Reference::parse(reference)?.ok_or_else(|| roll_secrets::Refusal::BadReference("it doesn't start with roll://".into()))?;
        match self.0.project_for(resource, named.project.as_deref())? {
            p if p == project => Ok(()),
            p => Err(roll_secrets::Refusal::NotTrusted(format!("{reference} reads from project {p}, and the upstream is at home in {project}"))),
        }
    }
}

/// roll secrets' caller for whoever registers a gateway upstream's `roll://` credential, marked as
/// a tool call through roll's MCP server where it was one (`Who::mcp`, as [`apps_caller`]): binding
/// is lasting access, whose approval is the person's to spend, never their agent's.
fn gateway_caller(secrets: &Secrets, who: &roll_mcp::gateway::Who) -> Result<roll_secrets::Caller, Error> {
    let caller = secrets.caller_of(who.operator, who.user.as_ref(), who.grant.as_ref())?;
    Ok(if who.mcp { caller.through_mcp() } else { caller })
}

impl roll_mcp::gateway::SecretRefs for ForMcp {
    fn bind(&self, upstream: &str, project: &str, reference: &str, who: &roll_mcp::gateway::Who) -> Result<String, roll_access::Error> {
        use roll_access::Error as A;
        let resource = Self::resource(upstream);
        let caller = gateway_caller(&self.0, who).map_err(|e| A::Forbidden(e.to_string()))?;
        let maker = self.in_home(&resource, reference, project).and_then(|()| self.0.bind_ref(&resource, reference, &caller)).map_err(|e| {
            // Lasting access where approved reveals are asked: another person approves it first,
            // asked for with what the refusal carries.
            if let Some(a) = refused_approval(&e) {
                return A::ApprovalRequired(Box::new(a));
            }
            match e {
                roll_secrets::Refusal::NotAllowed(_) | roll_secrets::Refusal::MakerUnreachable(_) | roll_secrets::Refusal::Protected(_) => A::Forbidden(e.to_string()),
                // A stale session binding one where step-up is asked: confirm it's you, as roll-access asks.
                roll_secrets::Refusal::Failed(e @ Error::StepUpRequired(_)) => A::ReauthRequired(e.to_string()),
                roll_secrets::Refusal::Failed(e) => A::Internal(e.to_string()),
                e => A::BadRequest(e.to_string()),
            }
        })?;
        serde_json::to_value(&maker).ok().and_then(|v| v.as_str().map(str::to_string)).ok_or_else(|| A::Internal("a maker that isn't a string".into()))
    }

    fn resolve(&self, upstream: &str, project: &str, reference: &str, maker: &str) -> Result<roll_mcp::gateway::Secret, String> {
        let resource = Self::resource(upstream);
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string())).map_err(|_| "nobody roll knows chose it".to_string())?;
        self.in_home(&resource, reference, project).map_err(|e| e.to_string())?;
        let v = self.0.resolve_as(&resource, reference, &maker).map_err(|e| e.to_string())?;
        Ok(roll_mcp::gateway::Secret::new(v.value.expose()))
    }
}

/// roll secrets for roll search's snapshot repositories (`search_control::secret_refs`): a
/// repository's `roll://` credentials are bound by the caller who writes them
/// (`Secrets::bind_ref`, the caller as a request to secrets would be), and read as that maker
/// (`resolve_as`/`digest_as`, their rights looked up again on every use) for the cluster, the
/// canvas resource asking (`search:search:<id>` in the audit log; a branch asks as the cluster it
/// came from, untrusted).
pub struct ForSearch(pub Arc<Secrets>);

impl ForSearch {
    fn resource(holder: &search_control::secret_refs::Holder) -> roll_secrets::ResourceRef {
        let resource = roll_secrets::ResourceRef::new(roll_workspace::Kind::Search, holder.id.clone());
        if holder.copy { resource.untrusted() } else { resource }
    }

    /// What a refusal says. A branch learns nothing about which keys a protected environment
    /// holds: protected and missing read alike.
    fn refusal(resource: &roll_secrets::ResourceRef, reference: &str, e: roll_secrets::Refusal) -> String {
        match e {
            roll_secrets::Refusal::Protected(_) | roll_secrets::Refusal::NoSuchKey(_) if resource.is_untrusted() => format!("not available to a branch: {reference} is protected or doesn't exist"),
            e => e.to_string(),
        }
    }

    /// `f` for the reference, as its stored maker (a string only roll's control plane writes).
    async fn as_maker<T: Send + 'static>(&self, holder: &search_control::secret_refs::Holder, reference: &str, f: fn(&Secrets, &roll_secrets::ResourceRef, &str, &roll_secrets::Maker) -> Result<T, roll_secrets::Refusal>) -> Result<T, String> {
        let resource = Self::resource(holder);
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(holder.maker.clone())).map_err(|_| "nobody roll knows chose it".to_string())?;
        let (secrets, reference) = (self.0.clone(), reference.to_string());
        tokio::task::spawn_blocking(move || f(&secrets, &resource, &reference, &maker).map_err(|e| Self::refusal(&resource, &reference, e))).await.map_err(|e| e.to_string())?
    }
}

/// roll secrets' caller for roll search's writer (`Secrets::caller_of`), marked as a tool call
/// through roll's MCP server where it was one (`Who::mcp`, as [`apps_caller`]): a repository's
/// binding is lasting access, whose approval is the person's to spend, never their agent's.
fn search_caller(secrets: &Secrets, who: &search_control::secret_refs::Who) -> Result<roll_secrets::Caller, Error> {
    let caller = secrets.caller_of(who.operator, who.user.as_ref(), who.grant.as_ref())?;
    Ok(if who.mcp { caller.through_mcp() } else { caller })
}

#[async_trait::async_trait]
impl search_control::secret_refs::ResourceSecrets for ForSearch {
    async fn may_write(&self, who: &search_control::secret_refs::Who, holder: &search_control::secret_refs::Holder, reference: &str) -> Result<String, search_control::secret_refs::Refused> {
        use search_control::secret_refs::Refused;
        let resource = Self::resource(holder);
        let (secrets, reference, who) = (self.0.clone(), reference.to_string(), who.clone());
        tokio::task::spawn_blocking(move || {
            let caller = search_caller(&secrets, &who).map_err(|e| Refused::Forbidden(e.to_string()))?;
            let maker = secrets.bind_ref(&resource, &reference, &caller).map_err(|e| {
                if let Some(a) = refused_approval(&e) {
                    return Refused::ApprovalRequired(Box::new(a));
                }
                match e {
                    roll_secrets::Refusal::NotAllowed(_) | roll_secrets::Refusal::MakerUnreachable(_) | roll_secrets::Refusal::NotTrusted(_) | roll_secrets::Refusal::Protected(_) | roll_secrets::Refusal::Failed(Error::StepUpRequired(_)) => Refused::Forbidden(e.to_string()),
                    e => Refused::Invalid(e.to_string()),
                }
            })?;
            Ok(maker.to_string())
        })
        .await
        .map_err(|e| Refused::Invalid(e.to_string()))?
    }

    async fn resolve(&self, holder: &search_control::secret_refs::Holder, reference: &str) -> Result<search_control::secret_refs::Revealed, String> {
        self.as_maker(holder, reference, |s, r, x, m| s.resolve_as(r, x, m).map(|v| search_control::secret_refs::Revealed::new(v.value.expose()))).await
    }

    async fn digest(&self, holder: &search_control::secret_refs::Holder, reference: &str) -> Result<String, String> {
        self.as_maker(holder, reference, |s, r, x, m| s.digest_as(r, x, m)).await
    }

    /// A cluster's admin password kept in its project (`POST …/password` with `secret`): the
    /// project whose canvas holds the cluster and stands for it, and the write checked as the
    /// caller would make it (roll secrets' `check_batch`: rights, names, guardrails, types, a
    /// protected environment or a folder policy that would turn it into a change request), so a
    /// store that would be refused is refused before anything rotates. The key's shared slot's
    /// version now, which the write is then made at.
    async fn store_target(
        &self,
        who: &search_control::secret_refs::Who,
        holder: &search_control::secret_refs::Holder,
        to: &search_control::secret_refs::StoreTo,
        value: &search_control::secret_refs::Revealed,
    ) -> Result<search_control::secret_refs::StoreTarget, search_control::secret_refs::Refused> {
        use search_control::secret_refs::Refused;
        let resource = Self::resource(holder);
        let (secrets, who, to, value) = (self.0.clone(), who.clone(), to.clone(), search_control::secret_refs::Revealed::new(value.expose()));
        tokio::task::spawn_blocking(move || {
            let caller = search_caller(&secrets, &who).map_err(|e| Refused::Forbidden(e.to_string()))?;
            let project = secrets.project_for(&resource, to.project.as_deref()).map_err(|e| Refused::Invalid(e.to_string()))?;
            // Checked with the password about to be set: a password or pattern rule judges it now.
            let batch = store_batch(&to, store_tags(&secrets, &project, &to, &caller), value.expose().to_string(), None);
            drop(value);
            let slot = secrets.check_batch(&project, &to.environment, &batch, &caller).map_err(store_refusal)?.first().copied().unwrap_or(roll_secrets::SlotNow { version: 0, linked: false });
            // A link's value comes from the link (a live or dynamic one stores nothing written, a
            // managed one's next rotation replaces it): the password would be lost.
            if slot.linked {
                return Err(Refused::Invalid(format!("{} in {}{} is linked to a resource: keep the password in a key of its own", to.key, to.environment, to.path)));
            }
            Ok(search_control::secret_refs::StoreTarget { project, version: slot.version })
        })
        .await
        .map_err(|e| Refused::Invalid(e.to_string()))?
    }

    /// Writes it as the caller (`PUT …/secrets/{key}`'s own path: their rights, protection,
    /// guardrails and the audit), if the key's shared slot is still at the version
    /// [`Self::store_target`] read.
    async fn store(
        &self,
        who: &search_control::secret_refs::Who,
        _holder: &search_control::secret_refs::Holder,
        to: &search_control::secret_refs::StoreTo,
        target: &search_control::secret_refs::StoreTarget,
        value: search_control::secret_refs::Revealed,
    ) -> Result<i64, search_control::secret_refs::Refused> {
        use search_control::secret_refs::Refused;
        let (secrets, who, to, target) = (self.0.clone(), who.clone(), to.clone(), target.clone());
        tokio::task::spawn_blocking(move || {
            let caller = search_caller(&secrets, &who).map_err(|e| Refused::Forbidden(e.to_string()))?;
            let batch = store_batch(&to, store_tags(&secrets, &target.project, &to, &caller), value.expose().to_string(), Some(target.version));
            drop(value);
            secrets.batch(&target.project, &to.environment, batch, &caller).map_err(store_refusal)?;
            // Written at `target.version`: one past it, or what a read shows (a caller who may
            // write and reveal but not read still stored it).
            Ok(secrets.secret(&target.project, &to.environment, &to.path, &to.key, Some(roll_secrets::SecretType::Shared), &caller).map_or(target.version + 1, |s| s.version))
        })
        .await
        .map_err(|e| Refused::Invalid(e.to_string()))?
    }
}

/// The tags a store sets: none (the key keeps its own) unless the caller chose some, and then
/// theirs with the key's opt-ins and `sensitive` kept (`names::carried_tags`): choosing tags for a
/// cluster's password never opts its key in or out. A key the caller can't read keeps no tags.
fn store_tags(secrets: &roll_secrets::Secrets, project: &str, to: &search_control::secret_refs::StoreTo, caller: &roll_secrets::Caller) -> Option<Vec<String>> {
    let chosen = to.tags.as_ref()?;
    let now = secrets.secret(project, &to.environment, &to.path, &to.key, Some(roll_secrets::SecretType::Shared), caller).map(|s| s.tags).unwrap_or_default();
    Some(roll_secrets::names::carried_tags(chosen, &now))
}

/// The one-key change that keeps a cluster's password (`if_version`: the slot's version read).
fn store_batch(to: &search_control::secret_refs::StoreTo, tags: Option<Vec<String>>, value: String, if_version: Option<i64>) -> roll_secrets::Batch {
    let op = roll_secrets::Op::Set {
        key: to.key.clone(),
        value: Some(value),
        comment: Some("the search cluster's admin password, kept here by roll search".into()),
        tags,
        kind: Some(roll_secrets::SecretType::Shared),
        link: None,
        path: None,
        expires_at: None,
        if_version,
    };
    roll_secrets::Batch { path: Some(to.path.clone()), message: Some("roll search: a cluster's admin password".into()), ops: vec![op], if_seq: None, confirm: None }
}

/// A refusal of roll secrets as search says it: what the caller may not do is 403, the rest 400.
/// Never carries a value (roll secrets' errors don't).
fn store_refusal(e: Error) -> search_control::secret_refs::Refused {
    if let Some(a) = e.approval() {
        return search_control::secret_refs::Refused::ApprovalRequired(Box::new(a));
    }
    match e {
        Error::Forbidden(m) | Error::Unauthorized(m) => search_control::secret_refs::Refused::Forbidden(m),
        Error::Conflict(_, m) => search_control::secret_refs::Refused::Conflict(m),
        e => search_control::secret_refs::Refused::Invalid(e.to_string()),
    }
}

/// Workload identities' logins get roll-access workload tokens (`Access::mint_workload`): the
/// identity's scope, its addresses, for its minutes, owned by whoever made it.
pub struct Workloads(pub Arc<roll_access::Access>);

impl roll_secrets::Workloads for Workloads {
    fn mint(&self, name: &str, within: roll_auth::scope::Scope, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>) -> roll_secrets::Result<roll_secrets::Minted> {
        let new = roll_access::store::NewGrant { name: name.chars().take(64).collect(), rules: within.clone(), expires_at: None, ip_allow: ip_allow.unwrap_or_default(), rate_per_minute: None, ask_otherwise: false, ..Default::default() };
        let (access, owner) = (self.0.clone(), owner.map(str::to_string));
        // Logins run on the store's blocking threads (`blocking` in roll-secrets' api.rs), inside
        // the runtime: never call this from an async task, where `block_on` panics.
        let made = tokio::runtime::Handle::current().block_on(async move { access.mint_workload(new, &within, minutes, owner.as_deref()).await });
        match made {
            Ok((g, secret)) => Ok(roll_secrets::Minted { id: g.id, secret, expires_at: g.expires_at.unwrap_or_default() }),
            Err(roll_access::Error::Forbidden(m)) => Err(Error::Forbidden(m)),
            Err(roll_access::Error::BadRequest(m)) => Err(Error::BadRequest(m)),
            Err(roll_access::Error::Conflict(m) | roll_access::Error::TooMany(m)) => Err(Error::TooMany(m)),
            Err(e) => Err(Error::Internal(format!("minting a workload token: {e}"))),
        }
    }

    /// Only a live workload grant, with why and an audit row (`false`: it had already ended).
    fn revoke(&self, id: &str) -> roll_secrets::Result<()> {
        self.0.revoke_workload(id, "its workload identity was deleted").map(|_| ()).map_err(|e| Error::Internal(format!("revoking a workload token: {e}")))
    }

    /// A gateway's token, made for the request's caller as `POST /v1/access/tokens` makes one.
    /// Refusals are said in the gateway form's words: roll-access's are about its own callers and
    /// fields.
    fn token(&self, ext: &axum::http::Extensions, name: &str, rule: roll_auth::scope::Rule) -> roll_secrets::Result<roll_secrets::Minted> {
        let new = roll_access::store::NewGrant { name: name.chars().take(64).collect(), rules: roll_auth::scope::Scope(vec![rule]), ..Default::default() };
        let mut ext = ext.clone();
        // A person's session reaches products as a session grant (the gate's), which isn't a
        // stored token: roll-access makes their token as theirs, from `SignedIn` (with its recent
        // sign-in check), as `POST /v1/access/tokens` does, never as a token's child.
        if roll_auth::Grant::on(&ext).is_some_and(|g| g.kind == roll_auth::GrantKind::Session) {
            ext.remove::<roll_auth::Grant>();
        }
        let access = self.0.clone();
        // On the store's blocking threads, as `mint`.
        match tokio::runtime::Handle::current().block_on(async move { access.create_grant(&ext, new).await }) {
            Ok((g, secret)) => Ok(roll_secrets::Minted { id: g.id, secret, expires_at: g.expires_at.unwrap_or_default() }),
            Err(roll_access::Error::Forbidden(m)) if m.starts_with("roll secrets' policy") => {
                Err(Error::Forbidden(format!("{m}: a gateway's token lasts until the gateway is deleted, so add the gateway without a token and log it in through a workload identity")))
            }
            Err(roll_access::Error::Forbidden(_) | roll_access::Error::Unauthorized(_)) => {
                Err(Error::Forbidden("roll couldn't tell whose this gateway's token would be: sign in, or add the gateway without a token and log it in through a workload identity".into()))
            }
            Err(roll_access::Error::BadRequest(m)) if m.starts_with("roll's policy") => {
                Err(Error::BadRequest("roll's token policy has every token expire, and a gateway's lasts until the gateway is deleted: add the gateway without a token and log it in through a workload identity".into()))
            }
            Err(roll_access::Error::BadRequest(m)) => Err(Error::BadRequest(m)),
            Err(roll_access::Error::Conflict(m) | roll_access::Error::TooMany(m)) => Err(Error::TooMany(m)),
            Err(e) => Err(Error::Internal(format!("making a gateway's token: {e}"))),
        }
    }

    fn revoke_token(&self, id: &str, why: &str) -> roll_secrets::Result<()> {
        match self.0.store.revoke(id) {
            Ok(_) | Err(roll_access::Error::NotFound(_)) => Ok(()),
            Err(e) => Err(Error::Internal(format!("revoking {id} ({why}): {e}"))),
        }
    }

    /// A decoy token for a decoy key: roll-access's own decoys, owned by whoever planted it.
    fn mint_decoy(&self, name: &str, rule: roll_auth::scope::Rule, owner: Option<&str>) -> roll_secrets::Result<roll_secrets::Minted> {
        match self.0.mint_decoy(name, roll_auth::scope::Scope(vec![rule]), owner.unwrap_or("operator"), owner) {
            Ok((g, secret)) => Ok(roll_secrets::Minted { id: g.id, secret, expires_at: 0 }),
            Err(roll_access::Error::BadRequest(m)) => Err(Error::BadRequest(m)),
            Err(roll_access::Error::Conflict(m) | roll_access::Error::TooMany(m)) => Err(Error::TooMany(m)),
            Err(e) => Err(Error::Internal(format!("minting a decoy token: {e}"))),
        }
    }

    fn revoke_decoy(&self, id: &str) -> roll_secrets::Result<()> {
        self.0.revoke_decoy(id, "its decoy key was changed or deleted").map(|_| ()).map_err(|e| Error::Internal(format!("revoking a decoy token: {e}")))
    }

    fn decoys_revoked(&self, ids: &[String]) -> roll_secrets::Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for id in ids {
            match self.0.store.get(id) {
                Ok(g) if g.revoked_at.is_some() => out.push((id.clone(), g.revoked_why.unwrap_or_else(|| "revoked".into()))),
                Ok(_) => {}
                Err(roll_access::Error::NotFound(_)) => out.push((id.clone(), "gone".into())),
                Err(e) => return Err(Error::Internal(format!("reading a decoy token: {e}"))),
            }
        }
        Ok(out)
    }

    /// roll's own secrets in text roll secrets saw leave: what roll code's landings and GitHub's
    /// secret scanning do with theirs (`Access::revoke_leaked`: audited, its person mailed).
    fn revoke_leaked(&self, text: &[String], found_at: &str) -> usize {
        let mut found: Vec<String> = text.iter().flat_map(|t| roll_access::find_secrets(t)).collect();
        found.sort();
        found.dedup();
        if found.is_empty() {
            return 0;
        }
        self.0.revoke_leaked(&found, found_at).map(|g| g.len()).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "revoking leaked tokens");
            0
        })
    }

    /// An incident's cut-off: `Access::revoke_many`, one write, all or none, an audit row per grant
    /// with why and who. Called from roll secrets' blocking threads, as `mint` is.
    fn revoke_many(&self, ids: &[String], why: &str, by: &str) -> roll_secrets::Result<()> {
        let (access, ids, why, by) = (self.0.clone(), ids.to_vec(), why.to_string(), by.to_string());
        match tokio::runtime::Handle::current().block_on(async move { access.revoke_many(ids, &why, &by).await }) {
            Ok(_) => Ok(()),
            Err(roll_access::Error::NotFound(m)) => Err(Error::NotFound(m)),
            Err(roll_access::Error::BadRequest(m)) => Err(Error::BadRequest(m)),
            Err(e) => Err(Error::Internal(format!("revoking tokens: {e}"))),
        }
    }

    fn outliving(&self, days: u32) -> roll_secrets::Result<Vec<roll_secrets::guardrails::Outliving>> {
        // Every unrevoked one, whole: the operator's report names each token that outlives the
        // guardrail, and a page would leave some out.
        let list = self.0.store.unrevoked().map_err(|e| Error::Internal(format!("listing roll-access's tokens: {e}")))?;
        let (now, past) = (code_sql::now_ms(), code_sql::now_ms() + i64::from(days) * 86_400_000);
        Ok(list
            .into_iter()
            .filter(|g| g.kind != "workload" && !g.decoy && !g.pending && g.live(now) && reaches_secrets(&g.rules) && g.expires_at.is_none_or(|e| e > past))
            .map(|g| roll_secrets::guardrails::Outliving { kind: g.kind.to_string(), id: g.id, name: g.name, user: g.user, created_at: g.created_at, expires_at: g.expires_at })
            .collect())
    }

    /// A machine identity's bootstrap token: roll-access's chain, owned as the identity's logins are.
    fn bootstrap(&self, name: &str, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>) -> roll_secrets::Result<roll_secrets::Chained> {
        let (access, name, owner) = (self.0.clone(), name.chars().take(64).collect::<String>(), owner.map(str::to_string));
        // On the store's blocking threads, as `mint`.
        match tokio::runtime::Handle::current().block_on(async move { access.mint_bootstrap(&name, minutes, ip_allow.unwrap_or_default(), owner.as_deref()).await }) {
            Ok(i) => Ok(roll_secrets::Chained { chain: i.chain, secret: i.secret, issued_at: i.issued_at, expires_at: i.expires_at }),
            Err(e) => Err(access_error(e, "making a bootstrap token")),
        }
    }

    fn chain_of(&self, secret: &str) -> roll_secrets::Result<Option<String>> {
        self.0.store.chain_of(secret).map_err(|e| access_error(e, "reading a machine credential"))
    }

    fn redeem(&self, secret: &str, from_bootstrap: bool, ip: Option<&str>, hours: u32) -> roll_secrets::Result<roll_secrets::Step<roll_secrets::Chained>> {
        let from = if from_bootstrap { roll_access::store::ChainSecret::Bootstrap } else { roll_access::store::ChainSecret::Machine };
        match self.0.redeem(secret, from, ip.and_then(|i| i.parse().ok()), hours) {
            Ok(roll_access::store::Presented::Live(i)) => Ok(roll_secrets::Step::Live(roll_secrets::Chained { chain: i.chain, secret: i.secret, issued_at: i.issued_at, expires_at: i.expires_at })),
            Ok(roll_access::store::Presented::Reused { chain }) => Ok(roll_secrets::Step::Reused { chain }),
            Err(e) => Err(access_error(e, "replacing a machine credential")),
        }
    }

    fn machine(&self, secret: &str, ip: Option<&str>) -> roll_secrets::Result<roll_secrets::Step<(String, String)>> {
        match self.0.present_machine(secret, ip.and_then(|i| i.parse().ok())) {
            Ok(roll_access::store::Presented::Live(m)) => Ok(roll_secrets::Step::Live((m.grant, m.chain))),
            Ok(roll_access::store::Presented::Reused { chain }) => Ok(roll_secrets::Step::Reused { chain }),
            Err(e) => Err(access_error(e, "reading a machine credential")),
        }
    }

    fn mint_via(&self, name: &str, within: roll_auth::scope::Scope, ip_allow: Option<Vec<String>>, minutes: u32, owner: Option<&str>, via: &str) -> roll_secrets::Result<roll_secrets::Minted> {
        let new = roll_access::store::NewGrant { name: name.chars().take(64).collect(), rules: within.clone(), expires_at: None, ip_allow: ip_allow.unwrap_or_default(), rate_per_minute: None, ask_otherwise: false, ..Default::default() };
        let (access, owner, via) = (self.0.clone(), owner.map(str::to_string), via.to_string());
        match tokio::runtime::Handle::current().block_on(async move { access.mint_workload_via(new, &within, minutes, owner.as_deref(), Some(&via)).await }) {
            Ok((g, secret)) => Ok(roll_secrets::Minted { id: g.id, secret, expires_at: g.expires_at.unwrap_or_default() }),
            Err(e) => Err(access_error(e, "minting a workload token")),
        }
    }

    fn revoke_chain(&self, chain: &str, why: &str) -> roll_secrets::Result<()> {
        self.0.revoke_chain(chain, why).map(|_| ()).map_err(|e| access_error(e, "revoking a machine's credentials"))
    }

    fn chains(&self, chains: &[String]) -> roll_secrets::Result<Vec<roll_secrets::ChainState>> {
        let states = self.0.store.chain_states(chains).map_err(|e| access_error(e, "reading a machine's credentials"))?;
        Ok(states.into_iter().map(|s| roll_secrets::ChainState { chain: s.chain, state: s.state, refreshed_at: s.refreshed_at, expires_at: s.expires_at, revoked_at: s.revoked_at, revoked_why: s.revoked_why }).collect())
    }

    /// As the gate decides a request about the resource: resolved as one (`Access::resource_as`), a
    /// person's session with what they own of the product (`Access::own_rule`), as its `judge` adds.
    fn grant_allows(&self, g: &roll_auth::Grant, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> bool {
        if self.0.off_to(product, g.user.as_deref()) {
            return false;
        }
        let mut scope = (*g.scope).clone();
        if g.kind == roll_auth::GrantKind::Session
            && let Some(user) = g.user.as_deref()
        {
            scope.0.extend(self.0.own_rule(product, user));
        }
        let r = self.0.resource_as(g.user.is_some(), product, kind, id);
        scope.outcome(&roll_auth::scope::Target::One(r), action) == roll_auth::scope::Outcome::Allow
    }

    fn person_reaches(&self, user: &str, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> Result<bool, String> {
        self.0.person_reaches(user, product, kind, id, action)
    }

    fn token_reaches(&self, grant: &str, product: &str, kind: &str, id: &str, action: roll_auth::scope::Action) -> Result<bool, String> {
        self.0.grant_reaches(grant, product, kind, id, action)
    }

    /// Only tokens whose rules (and rules approved for a while) can name `project` are read
    /// (`Store::naming`, one indexed read whatever the number of tokens) and resolved.
    fn grants_naming(&self, project: &str) -> roll_secrets::Result<Vec<roll_auth::Grant>> {
        let names = |r: &roll_auth::scope::Rule| roll_secrets::access::rule_may_name(r, project);
        let list = self.0.store.naming("secrets", project).map_err(|e| Error::Internal(format!("listing roll-access's tokens: {e}")))?;
        let naming = list.into_iter().filter(|g| g.rules.0.iter().chain(g.temporary.iter().map(|t| &t.rule)).any(names));
        Ok(self.now(naming).into_iter().filter(|g| g.scope.0.iter().any(names)).collect())
    }
}

/// roll-access's refusal as roll secrets'.
fn access_error(e: roll_access::Error, doing: &str) -> Error {
    match e {
        roll_access::Error::Unauthorized(m) => Error::Unauthorized(m),
        roll_access::Error::Forbidden(m) => Error::Forbidden(m),
        roll_access::Error::BadRequest(m) => Error::BadRequest(m),
        roll_access::Error::NotFound(m) => Error::NotFound(m),
        roll_access::Error::Conflict(m) | roll_access::Error::TooMany(m) => Error::TooMany(m),
        e => Error::Internal(format!("{doing}: {e}")),
    }
}

impl Workloads {
    /// Each of roll-access's tokens as its grant now (gone: revoked, expired, its person can't sign in).
    fn now(&self, list: impl Iterator<Item = roll_access::store::Grant>) -> Vec<roll_auth::Grant> {
        list.filter_map(|g| roll_auth::Grants::grant(&*self.0, &g.id)).collect()
    }
}

/// roll secrets for roll code's checks and sandboxes (`code_control::SecretEnv`), set once the
/// store is open (it opens after roll code starts).
#[derive(Clone, Default)]
pub struct ForCode(Arc<OnceLock<(Arc<Secrets>, Arc<roll_workspace::Workspace>)>>);

impl ForCode {
    pub fn set(&self, secrets: Arc<Secrets>, workspace: Arc<roll_workspace::Workspace>) {
        let _ = self.0.set((secrets, workspace));
    }

    /// `environment` (`env` or `env:/folder`) of `project` for `consumer`: never a protected
    /// environment, never with an unresolved reference. With `asker` (a person or a token), as
    /// far as their own rules reach, and the audit row is `<consumer> for <principal>`; the
    /// principal comes back with the values.
    async fn resolve(&self, project: String, environment: &str, consumer: &str, asker: Option<Asker>) -> anyhow::Result<(String, Vec<(String, String)>)> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (slug, path) = environment.split_once(':').unwrap_or((environment, "/"));
        let (slug, path, consumer) = (slug.to_string(), path.to_string(), consumer.to_string());
        // A check (no asker) names its environment in its repo's roll.toml: one that's missing,
        // protected or doesn't resolve is refused, so the check says it's the table's.
        let check = asker.is_none();
        let refuse = move |m: String| -> anyhow::Error { if check { code_control::Refused(m).into() } else { anyhow::anyhow!(m) } };
        tokio::task::spawn_blocking(move || {
            let (base, consumer) = match asker {
                // As the person or token that asked: managing a code owner isn't revealing a
                // project's values. Their rules decide references and imports too.
                Some(a) => {
                    let caller = a.caller(&secrets)?;
                    let at = roll_secrets::Scope::at(&project, &slug, &path);
                    let may_not = || -> anyhow::Error { code_control::Refused(format!("{} may not reveal {environment}", caller.principal, environment = if path == "/" { slug.clone() } else { format!("{slug}:{path}") })).into() };
                    if !caller.allows(roll_secrets::Action::Reveal, &at) {
                        return Err(may_not());
                    }
                    // A protected environment is refused before anything is asked of the person:
                    // it never goes to a sandbox, so an approved reveal of theirs is never used up
                    // on one (only a protected environment asks for approved reveals).
                    if !secrets.untrusted(&project, &caller.clone().not_runtime())?.allows(roll_secrets::Action::Reveal, &at) {
                        return Err(refuse(format!("{slug} is protected: protected environments never go to checks or sandboxes")));
                    }
                    match caller.need(roll_secrets::Action::Reveal, &at) {
                        Ok(()) => {
                            let consumer = format!("{consumer} for {}", caller.principal);
                            (caller, consumer)
                        }
                        Err(roll_secrets::Error::Forbidden(_)) => return Err(may_not()),
                        Err(e) => return Err(e.into()),
                    }
                }
                None => (roll_secrets::Caller::consumer(&consumer), consumer),
            };
            // Never a protected environment: not asked for, nor through a reference, an import or
            // an ephemeral environment's base.
            // Not a runtime: a sandbox is a terminal, so sensitive keys stay out (checks too).
            // Who made the copy: the person behind an admin's session, so it stops with them.
            let principal = base.made_by().to_string();
            let caller = secrets.untrusted(&project, &base.not_runtime())?;
            if !caller.allows(roll_secrets::Action::Reveal, &roll_secrets::Scope::at(&project, &slug, &path)) {
                return Err(refuse(format!("{slug} is protected: protected environments never go to checks or sandboxes")));
            }
            let v = secrets.values(&project, &slug, &path, true, Some(&consumer), &caller).map_err(|e| match e {
                roll_secrets::Error::Forbidden(m) => code_control::Refused(m).into(),
                roll_secrets::Error::NotFound(m) => refuse(m),
                e => anyhow::Error::from(e),
            })?;
            if let Some(p) = v.problems.first() {
                return Err(refuse(format!("{} of {slug} didn't resolve ({}: {})", v.problems.len(), p.key, p.problem)));
            }
            Ok((principal, v.values.into_iter().map(|(k, v)| (k, v.expose().to_string())).collect()))
        })
        .await?
    }

    /// The project roll secrets reads repo `owner/name`'s checks from: the first with it on its
    /// canvas that may reach it. A person's project counts only for their own repositories: anyone
    /// may put any repository on their canvas, and its checks and previews would get their values.
    /// [`code_control::Refused`] when there's none.
    async fn repo_project(&self, repo: &str) -> anyhow::Result<String> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let r = repo.to_string();
        tokio::task::spawn_blocking(move || ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r).map(|ps| ps.into_iter().find(|p| secrets.counts_for_repo(p, &r))))
            .await??
            .ok_or_else(|| code_control::Refused(format!("{repo} isn't on a workspace project's canvas, so it has no secrets")).into())
    }

    fn workspace(&self) -> anyhow::Result<Arc<roll_workspace::Workspace>> {
        Ok(self.0.get().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?.1.clone())
    }
}

/// Who asked roll code for an environment's values ([`code_control::Asker`], owned to cross onto
/// the store's blocking threads).
struct Asker {
    operator: bool,
    user: Option<roll_auth::SignedIn>,
    grant: Option<roll_auth::Grant>,
    mcp: bool,
}

impl Asker {
    /// As roll secrets answers a request of theirs; one it wouldn't answer at all (a roll code
    /// owner token is no one to roll secrets) is refused.
    fn caller(&self, secrets: &Secrets) -> anyhow::Result<roll_secrets::Caller> {
        let caller = secrets.caller_of(self.operator, self.user.as_ref(), self.grant.as_ref()).map_err(|e| match e {
            roll_secrets::Error::Unauthorized(_) => code_control::Refused("copying secrets into a sandbox needs a session, the operator token or a roll token (rlt_…) that may reveal them".into()).into(),
            e => anyhow::Error::from(e),
        })?;
        // A tool call through roll's MCP server never uses an approved reveal (as [`apps_caller`]).
        Ok(if self.mcp { caller.through_mcp() } else { caller })
    }
}

#[async_trait::async_trait]
impl code_preview::Homes for ForCode {
    async fn at_home(&self, repo: &[String], db: code_preview::Database<'_>) -> anyhow::Result<bool> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (kind, id) = match db {
            code_preview::Database::Postgres(id) => (roll_workspace::Kind::Postgres, id.to_string()),
            code_preview::Database::Redis(id) => (roll_workspace::Kind::Redis, id.to_string()),
        };
        let repo = repo.to_vec();
        tokio::task::spawn_blocking(move || crate::workspace::at_home_for(&ws, |project, repo| secrets.counts_for_repo(project, repo), &repo, kind, &id)).await?
    }
}

#[async_trait::async_trait]
impl code_control::SecretEnv for ForCode {
    async fn missing(&self, repo: &str, keys: Vec<String>) -> anyhow::Result<Vec<(String, Vec<String>)>> {
        let ws = self.workspace()?;
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let r = repo.to_string();
        tokio::task::spawn_blocking(move || {
            // Every project with the repo on its canvas that may reach it: a key missing from any of
            // their environments.
            let mut out: std::collections::BTreeMap<String, Vec<String>> = Default::default();
            for p in ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r)?.into_iter().filter(|p| secrets.counts_for_repo(p, &r)) {
                for (k, envs) in secrets.keys_missing(&p, &keys)? {
                    out.entry(k).or_default().extend(envs);
                }
            }
            Ok(out.into_iter().collect())
        })
        .await?
    }

    async fn for_repo(&self, repo: &str, environment: &str, consumer: &str) -> anyhow::Result<Vec<(String, String)>> {
        let project = self.repo_project(repo).await?;
        Ok(self.resolve(project, environment, consumer, None).await?.1)
    }

    /// Registered as `asker` (`Secrets::register_reveal`): they may reveal it now, and the maker
    /// comes back (the person behind a session or a person's token).
    async fn enable_for_runner(&self, repo: &str, environment: &str, asker: &code_control::SecretsAsker) -> code_control::Result<String> {
        let secrets = self.secrets()?;
        let project = self.repo_project(repo).await.map_err(|e| match e.downcast::<code_control::Refused>() {
            Ok(r) => code_control::Error::Unprocessable(r.0),
            Err(e) => code_control::Error::Internal(e),
        })?;
        let (environment, asker) = (environment.to_string(), asker.clone());
        tokio::task::spawn_blocking(move || {
            let caller = code_caller(&secrets, &asker).map_err(|e| match e {
                // A roll code owner token is no one to roll secrets.
                Error::Unauthorized(_) => code_control::Error::Forbidden("a runner's secrets environments are chosen by someone roll secrets knows: a session, the operator token or a roll token (rlt_…) that may reveal them".into()),
                e => for_code(e),
            })?;
            let (slug, path) = environment.split_once(':').unwrap_or((&environment, "/"));
            secrets.register_reveal(&caller, &project, slug, path).map_err(|e| match e {
                // Not seeing the project is not being allowed to reveal it.
                Error::NotFound(_) => code_control::Error::Forbidden(format!("{} may not reveal {environment}", caller.principal)),
                e => for_code(e),
            })
        })
        .await
        .map_err(|e| code_control::Error::Internal(e.into()))?
    }

    /// As roll secrets answers that registration now (`Secrets::registration_reveals`).
    async fn enabler_reveals(&self, repo: &str, environment: &str, enabler: &str) -> anyhow::Result<()> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let project = self.repo_project(repo).await?;
        let (environment, enabler) = (environment.to_string(), enabler.to_string());
        tokio::task::spawn_blocking(move || {
            let (slug, path) = environment.split_once(':').unwrap_or((&environment, "/"));
            secrets.registration_reveals(&enabler, &project, slug, path).map_err(|e| match e {
                Error::MakerUnreachable(_) => code_control::Refused(format!("{enabler}, who let it receive {environment}, may no longer reveal it or can no longer sign in")).into(),
                Error::Forbidden(m) | Error::NotFound(m) | Error::BadRequest(m) => code_control::Refused(m).into(),
                e => anyhow::Error::from(e),
            })
        })
        .await?
    }

    async fn for_owner(&self, owner: &str, project: &str, environment: &str, consumer: &str, who: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        let asker = Asker { operator: who.operator, user: who.user.cloned(), grant: who.grant.cloned(), mcp: who.mcp };
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let prefix = format!("{owner}/");
        // One of the owner's repositories on its canvas, which the project may reach.
        let has_repo = |p: &roll_workspace::Project| p.resources.iter().any(|x| x.kind == roll_workspace::Kind::Repo && x.r#ref.starts_with(&prefix) && secrets.counts_for_repo(&p.id, &x.r#ref));
        // Names are unique per account, not across them: the one named that holds the owner's repos.
        let named: Vec<roll_workspace::Project> = tokio::task::spawn_blocking(move || ws.list(roll_workspace::Scope::All))
            .await??
            .into_iter()
            .filter(|p| p.id == project || p.name == project)
            .collect();
        if named.is_empty() {
            anyhow::bail!("no project {project}");
        }
        let p = named.iter().find(|p| has_repo(p)).cloned().ok_or_else(|| anyhow::anyhow!("project {project} has none of {owner}'s repos on its canvas"))?;
        let (by, values) = self.resolve(p.id.clone(), environment, consumer, Some(asker)).await?;
        Ok(code_control::Revealed { by, project: p.id, values })
    }

    /// As roll secrets answers `by` now (`maker_may_reveal`: they reach the project and may reveal
    /// the environment as an untrusted reader), or for a copy whose source wasn't kept, whether
    /// they can act at all.
    async fn still_reveals(&self, by: &str, source: Option<(&str, &str)>) -> anyhow::Result<()> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (by, source) = (by.to_string(), source.map(|(p, e)| (p.to_string(), e.to_string())));
        tokio::task::spawn_blocking(move || {
            let r = match &source {
                Some((project, environment)) => {
                    let (slug, path) = environment.split_once(':').unwrap_or((environment, "/"));
                    secrets.maker_may_reveal(&by, project, slug, path)
                }
                None => secrets.maker_acts(&by),
            };
            r.map_err(|e| match e {
                roll_secrets::Error::Forbidden(m) | roll_secrets::Error::NotFound(m) => code_control::Refused(m).into(),
                e => anyhow::Error::from(e),
            })
        })
        .await?
    }

    /// As roll secrets reads for `by` now (`values_as_maker`: the check and the read in one), what a
    /// sandbox it copied into starts with. Never a protected environment or an unresolved reference:
    /// those keys come back as unresolved, for the sandbox to leave out the ones it copied. An
    /// environment deleted but still in its recovery window leaves the answer open (a recovery
    /// brings the values back); one purged is refused.
    async fn reveal_as(&self, by: &str, project: &str, environment: &str, consumer: &str) -> anyhow::Result<code_control::Reread> {
        let (secrets, _) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (by, project, environment, consumer) = (by.to_string(), project.to_string(), environment.to_string(), consumer.to_string());
        tokio::task::spawn_blocking(move || {
            let (slug, path) = environment.split_once(':').unwrap_or((&environment, "/"));
            let v = match secrets.values_as_maker(&by, &project, slug, path, &consumer) {
                Ok(v) => v,
                // Where it stands first: a deleted project fails the maker check too, and its
                // recovery brings both back.
                Err(e) => {
                    return Err(match secrets.environment_standing(&project, slug)? {
                        roll_secrets::deleted_envs::Standing::Kept { .. } => anyhow::anyhow!("{slug}, or its project, is deleted and kept for its recovery window: its values come back if it's recovered"),
                        roll_secrets::deleted_envs::Standing::Gone => code_control::Refused(format!("{slug} no longer exists")).into(),
                        roll_secrets::deleted_envs::Standing::Live => match e {
                            roll_secrets::Error::MakerUnreachable(m) | roll_secrets::Error::Forbidden(m) | roll_secrets::Error::NotFound(m) => code_control::Refused(m).into(),
                            e => anyhow::Error::from(e),
                        },
                    });
                }
            };
            Ok(code_control::Reread {
                values: v.values.into_iter().map(|(k, v)| (k, v.expose().to_string())).collect(),
                unresolved: v.problems.into_iter().map(|p| (p.key, p.problem)).collect(),
            })
        })
        .await?
    }

    /// The first project with the repo on its canvas that may reach it and has validity checks on
    /// asks (and keeps, and audits, as `roll:code`); none: nothing is asked.
    async fn validity(&self, repo: &str, found: Vec<(String, Option<String>)>) -> anyhow::Result<Vec<code_control::model::CredentialValidity>> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let r = repo.to_string();
        tokio::task::spawn_blocking(move || {
            let projects = ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r)?;
            let Some(p) = projects.into_iter().find(|p| secrets.counts_for_repo(p, &r) && secrets.validity_checks(p).unwrap_or(false)) else { return Ok(Vec::new()) };
            let probes = found.into_iter().map(|(value, pair)| roll_secrets::validity::Probe { value: roll_secrets::Value::new(value), pair: pair.map(roll_secrets::Value::new) }).collect();
            let checked = secrets.check_validity(&p, probes, &roll_secrets::Caller::consumer("roll:code"))?.unwrap_or_default();
            Ok(checked
                .into_iter()
                .map(|c| code_control::model::CredentialValidity {
                    fingerprint: c.fingerprint,
                    result: c.result.as_str().to_string(),
                    account: c.account,
                    checked_at: c.checked_at,
                    rotator: c.rotator.map(str::to_string),
                })
                .collect())
        })
        .await?
    }

    async fn leaks(&self, repo: &str, candidates: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let r = repo.to_string();
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            for p in ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r)?.into_iter().filter(|p| secrets.counts_for_repo(p, &r)) {
                out.extend(secrets.leaks_in_code(&p, &candidates, &r)?.into_iter().map(|(index, l, rotatable)| code_control::FoundLeak { index, key: l.key, environment: l.environment, folder: l.path, rotatable }));
            }
            Ok(out)
        })
        .await?
    }

    async fn scans_pushes(&self, repo: &str) -> anyhow::Result<bool> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let r = repo.to_string();
        tokio::task::spawn_blocking(move || Ok(ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r)?.iter().any(|p| secrets.counts_for_repo(p, &r)))).await?
    }

    /// Each project roll secrets trusts the repo for, asked by the App's installation as a scanner
    /// of that project only (`Secrets::scan_pushed`), decided here in process: no token is made.
    async fn scan_push(&self, repo: &str, push: &code_control::PushScan, candidates: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        let (secrets, ws) = self.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (r, push) = (repo.to_string(), push.clone());
        tokio::task::spawn_blocking(move || {
            // One principal per installation (or host connection) and repo: an installation spans
            // tenants, so one repo's pushes never spend another's scan limits.
            let principal = format!("{}:{r}", push.principal);
            let said = roll_secrets::leaks::Push { breakglass: false, pusher: push.pusher.clone(), refs: vec![push.r#ref.clone()] };
            let mut out = Vec::new();
            for p in ws.projects_of(roll_workspace::Kind::Repo.as_str(), &r)?.into_iter().filter(|p| secrets.counts_for_repo(p, &r)) {
                out.extend(secrets.scan_pushed(&p, &r, &principal, &candidates, &said)?.into_iter().map(|(index, l, rotatable)| code_control::FoundLeak { index, key: l.key, environment: l.environment, folder: l.path, rotatable }));
            }
            Ok(out)
        })
        .await?
    }

    async fn store_target(&self, repo: &str, asker: &code_control::SecretsAsker, prefer: Option<&str>) -> code_control::Result<code_control::StoreTarget> {
        let secrets = self.secrets()?;
        let (repo, asker, prefer) = (repo.to_string(), asker.clone(), prefer.map(str::to_string));
        let t = tokio::task::spawn_blocking(move || {
            let caller = code_caller(&secrets, &asker)?;
            secrets.found_target(&repo, prefer.as_deref(), &caller)
        })
        .await
        .map_err(|e| code_control::Error::Internal(e.into()))?
        .map_err(for_code)?;
        Ok(code_control::StoreTarget { project: t.project, project_name: t.project_name, environments: t.environments, environment: t.environment })
    }

    async fn store(&self, repo: &str, asker: &code_control::SecretsAsker, c: code_control::StoreCredential) -> code_control::Result<code_control::StoredCredential> {
        let secrets = self.secrets()?;
        let (repo, asker) = (repo.to_string(), asker.clone());
        let s = tokio::task::spawn_blocking(move || {
            let caller = code_caller(&secrets, &asker)?;
            secrets.store_found(&repo, c.environment.as_deref(), c.prefer.as_deref(), &c.path, &c.key, c.value.0, c.message, &caller)
        })
        .await
        .map_err(|e| code_control::Error::Internal(e.into()))?
        .map_err(for_code)?;
        Ok(code_control::StoredCredential { project: s.project, environment: s.environment, path: s.path, change: s.change, request: s.request })
    }

    /// An owner's reviewer key that's a `roll://` reference: bound to whoever sets it
    /// (`Secrets::bind_ref` for `code:review:<owner>`), never a runtime read.
    async fn bind_owner_key(&self, owner: &str, reference: &str, asker: &code_control::SecretsAsker) -> code_control::Result<String> {
        let secrets = self.secrets()?;
        let (resource, reference, asker) = (roll_secrets::ResourceRef::code_owner(owner), reference.to_string(), asker.clone());
        tokio::task::spawn_blocking(move || bind_for_code(&secrets, &resource, &reference, &asker)).await.map_err(|e| code_control::Error::Internal(e.into()))?
    }

    /// An agent machine's endpoint key that's a `roll://` reference: bound to whoever sets it
    /// (`Secrets::bind_ref` for `agent:<machine>`), as an owner's reviewer key is.
    async fn bind_machine_key(&self, owner: &str, machine: &str, reference: &str, asker: &code_control::SecretsAsker) -> code_control::Result<String> {
        let secrets = self.secrets()?;
        let (resource, reference, asker) = (roll_secrets::ResourceRef::agent_machine(owner, machine), reference.to_string(), asker.clone());
        tokio::task::spawn_blocking(move || bind_for_code(&secrets, &resource, &reference, &asker)).await.map_err(|e| code_control::Error::Internal(e.into()))?
    }

    /// That key for the machine's daemon, as its maker may read it now (audited as `agent:<machine>`).
    async fn machine_key(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<code_control::CredentialValue> {
        let secrets = self.secrets().map_err(|e| anyhow::anyhow!("{e}"))?;
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string()))?;
        let (resource, reference) = (roll_secrets::ResourceRef::agent_machine(owner, machine), reference.to_string());
        tokio::task::spawn_blocking(move || {
            let v = secrets.resolve_as(&resource, &reference, &maker).map_err(machine_refusal)?;
            Ok(code_control::CredentialValue(v.value.expose().to_string()))
        })
        .await?
    }

    /// Its digest as its maker may read it now: no value, not audited.
    async fn machine_key_digest(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
        let secrets = self.secrets().map_err(|e| anyhow::anyhow!("{e}"))?;
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string()))?;
        let (resource, reference) = (roll_secrets::ResourceRef::agent_machine(owner, machine), reference.to_string());
        tokio::task::spawn_blocking(move || secrets.digest_as(&resource, &reference, &maker).map_err(machine_refusal)).await?
    }

    /// That key for a review, as its maker may read it now (audited as `code:review:<owner>`).
    async fn owner_key(&self, owner: &str, reference: &str, maker: &str) -> anyhow::Result<code_control::CredentialValue> {
        let secrets = self.secrets().map_err(|e| anyhow::anyhow!("{e}"))?;
        let maker: roll_secrets::Maker = serde_json::from_value(serde_json::Value::String(maker.to_string()))?;
        let (owner, reference) = (owner.to_string(), reference.to_string());
        tokio::task::spawn_blocking(move || {
            let v = secrets.resolve_as(&roll_secrets::ResourceRef::code_owner(&owner), &reference, &maker).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(code_control::CredentialValue(v.value.expose().to_string()))
        })
        .await?
    }
}

impl ForCode {
    fn secrets(&self) -> code_control::Result<Arc<Secrets>> {
        Ok(self.0.get().ok_or_else(|| code_control::Error::Unavailable("roll secrets is starting".into()))?.0.clone())
    }
}

/// roll secrets' caller for roll code's asker (`Secrets::caller_of`), marked as a tool call through
/// roll's MCP server where it was one (`SecretsAsker::mcp`, as [`apps_caller`]): a runner's
/// environment, a found credential's store and a `roll://` key's binding never use the approved
/// reveal that's the person's to spend, never their agent's.
fn code_caller(secrets: &Secrets, asker: &code_control::SecretsAsker) -> Result<roll_secrets::Caller, Error> {
    let caller = secrets.caller_of(asker.operator, asker.user.as_ref(), asker.grant.as_ref())?;
    Ok(if asker.mcp { caller.through_mcp() } else { caller })
}

/// A `roll://` key roll code keeps for `resource` (an owner's reviewer, an agent machine's
/// endpoint), bound to the request's caller (`Secrets::bind_ref`): the maker to keep, as roll
/// code's API answers a refusal. On the store's blocking threads.
fn bind_for_code(secrets: &Secrets, resource: &roll_secrets::ResourceRef, reference: &str, asker: &code_control::SecretsAsker) -> code_control::Result<String> {
    let caller = code_caller(secrets, asker).map_err(|e| match e {
        // A roll code owner token is no one to roll secrets.
        Error::Unauthorized(_) => code_control::Error::Forbidden("a roll:// key is set by someone roll secrets knows: a session, the operator token or a roll token (rlt_…) that may reveal it".into()),
        e => for_code(e),
    })?;
    let maker = secrets.bind_ref(resource, reference, &caller).map_err(|e| match e {
        roll_secrets::Refusal::NotAllowed(_) | roll_secrets::Refusal::MakerUnreachable(_) | roll_secrets::Refusal::NotTrusted(_) | roll_secrets::Refusal::Protected(_) => code_control::Error::Forbidden(e.to_string()),
        roll_secrets::Refusal::Failed(e) => for_code(e),
        e => code_control::Error::Invalid(e.to_string()),
    })?;
    Ok(serde_json::to_value(&maker).map_err(|e| code_control::Error::Internal(e.into()))?.as_str().unwrap_or_default().to_string())
}

/// Why an agent machine's `roll://` key didn't read, as roll code's relay acts on it: a refusal
/// (`code_control::Refused`: the daemon drops the key it held) only when roll secrets refused; a
/// database, a KMS or a product that didn't answer, or too many reads, leave the daemon's key as
/// it is until the relay asks again (so does "roll secrets is starting", before this is reached).
fn machine_refusal(e: roll_secrets::Refusal) -> anyhow::Error {
    match e {
        roll_secrets::Refusal::Failed(e @ (Error::Db(_) | Error::Internal(_) | Error::Unavailable(_) | Error::TooMany(_) | Error::Link(_) | Error::Throttled(..))) => e.into(),
        e => code_control::Refused(e.to_string()).into(),
    }
}

/// roll secrets' answer as roll code's API answers it (the same statuses).
fn for_code(e: Error) -> code_control::Error {
    use code_control::Error as C;
    if let Some(a) = e.approval() {
        return C::ApprovalRequired(Box::new(a));
    }
    match e {
        Error::BadRequest(m) => C::Invalid(m),
        Error::Unauthorized(_) => C::Unauthorized,
        Error::Forbidden(m) | Error::PolicyNever(m, _) | Error::MakerUnreachable(m) | Error::NeedsSession(m) | Error::StepUpRequired(m) | Error::RevealApprovalRequired(m) | Error::LastingApprovalRequired(m, _) | Error::AuthorLastingApprovalRequired(m) => C::Forbidden(m),
        // "no environment staging" reads "environment staging not found".
        Error::NotFound(m) => C::NotFound(m.strip_prefix("no ").map(str::to_string).unwrap_or(m)),
        Error::Conflict("no_project", m) => C::Unprocessable(m),
        Error::Conflict(_, m) => C::Conflict(m),
        Error::Unavailable(m) => C::Unavailable(m),
        e => C::Internal(anyhow::anyhow!(e.to_string())),
    }
}

/// A person's profile secrets for roll code (docs/code/bots.md §7.9): the person's own workspace
/// project that holds them, made on first use in their namespace and kept by id, and whether a key
/// is there. roll code never reads or writes a value through it.
pub struct ProfileFor {
    pub secrets: ForCode,
    pub accounts: Arc<roll_accounts::Accounts>,
}

/// A project is the person's profile's only while it's in their namespace and they're its only
/// member.
fn profile_alone(ws: &roll_workspace::Workspace, project: &roll_workspace::Project, user: &str) -> anyhow::Result<bool> {
    let members = ws.members(roll_workspace::Scope::All, &project.id, false)?;
    Ok(project.owner == user && members.iter().all(|m| m.user == user))
}

#[async_trait::async_trait]
impl code_control::ProfileSecrets for ProfileFor {
    async fn ensure_project(&self, person: &str, known: Option<&str>, environment: &str) -> anyhow::Result<String> {
        let (secrets, ws) = self.secrets.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (accounts, person, known, environment) = (self.accounts.clone(), person.to_string(), known.map(str::to_string), environment.to_string());
        tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
            let user = accounts.user_of_code_owner(&person)?.ok_or_else(|| code_control::Refused("this person has no account to keep a project in".into()))?;
            let ensure_env = |id: &str| -> anyhow::Result<()> {
                let e = roll_secrets::Ensure { name: Some("Profile".into()), ..Default::default() };
                secrets.ensure_environment(id, &environment, e, &roll_secrets::Caller::operator())?;
                Ok(())
            };
            if let Some(id) = known {
                match ws.get(roll_workspace::Scope::All, &id) {
                    Ok(p) if profile_alone(&ws, &p, &user)? => {
                        ensure_env(&p.id)?;
                        return Ok(p.id);
                    }
                    Ok(_) => return Err(code_control::Refused(format!("{id} isn't yours alone any more (another member or owner): nothing is written into it")).into()),
                    Err(roll_workspace::Error::NotFound(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            for n in 1..=20 {
                let name = if n == 1 { "profile".to_string() } else { format!("profile-{n}") };
                match ws.create(&user, &name, "Your own profile's secrets: what you asked your bots to keep.", None) {
                    Ok(p) => {
                        ensure_env(&p.id)?;
                        return Ok(p.id);
                    }
                    Err(roll_workspace::Error::Conflict(_)) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            anyhow::bail!("no free name for a profile project")
        })
        .await?
    }

    async fn has_key(&self, project: &str, environment: &str, key: &str) -> anyhow::Result<bool> {
        let (secrets, _) = self.secrets.0.get().cloned().ok_or_else(|| anyhow::anyhow!("roll secrets is starting"))?;
        let (project, environment, key) = (project.to_string(), environment.to_string(), key.to_string());
        tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let op = roll_secrets::Caller::operator();
            if !secrets.environments(&project, &op)?.iter().any(|e| e.slug == environment) {
                return Ok(false);
            }
            let missing = secrets.keys_missing(&project, std::slice::from_ref(&key))?;
            Ok(!missing.iter().any(|(k, envs)| *k == key && envs.contains(&environment)))
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    /// Which resets end a leaked password's finding: a Postgres project's own page asks its branch.
    #[test]
    fn the_products_own_password_resets_are_heard() {
        let heard = |path: &str| super::changed_source(path).map(|(kind, r, new)| format!("{kind} {r}{}", if new { "" } else { ", maybe" })).or(super::branch_role(path).map(|(p, b)| format!("{b} of {p}"))).unwrap_or_default();
        for (path, what) in [
            ("/v1/redis/databases/rdb_1/password", "redis rdb_1"),
            ("/v1/redis/databases/rdb_1/restore", "redis rdb_1, maybe"),
            ("/v1/nosql/databases/ndb_1/password", "nosql ndb_1"),
            ("/v1/nosql/databases/ndb_1/reset", "nosql ndb_1, maybe"),
            ("/v1/projects/prj_1/branches/br_1/restore", "postgres prj_1, maybe"),
            ("/v1/projects/prj_1/branches/br_1/app-role", "br_1 of prj_1"),
            ("/v1/apps/services/svc_1/links/postgres/prj_1/rotate", "postgres prj_1"),
            ("/v1/redis/databases/rdb_1", ""),
        ] {
            assert_eq!(heard(path), what);
        }
    }

    #[test]
    fn a_postgres_lease_names_only_a_role_issue_makes() {
        assert!(super::issued_role(&format!("roll_{}", super::random(12))));
        for other in ["roll_owner", "roll_no_drop", "roll", "roll_", "br_abcdefgh2345", "roll_abcdefgh234", "roll_abcdefgh23456", "roll_ABCDEFGH2345", "roll_abcdefgh234\"", "roll_wr_abcdefgh"] {
            assert!(!super::issued_role(other), "{other}");
        }
    }

    #[test]
    fn a_search_branch_resolves_as_its_root_untrusted() {
        let holder = |copy| search_control::secret_refs::Holder { id: "srch_root".into(), copy, maker: "usr_ada".into() };
        assert_eq!(super::ForSearch::resource(&holder(false)).consumer(), "search:search:srch_root");
        assert_eq!(super::ForSearch::resource(&holder(true)).consumer(), "search:search:srch_root (untrusted)");
        // A branch can't tell a protected key from a missing one.
        let said = |copy, e| super::ForSearch::refusal(&super::ForSearch::resource(&holder(copy)), "roll://production/K", e);
        let protected = said(true, roll_secrets::Refusal::Protected("production is protected".into()));
        assert_eq!(protected, said(true, roll_secrets::Refusal::NoSuchKey("K".into())));
        assert_ne!(said(false, roll_secrets::Refusal::NoSuchKey("K".into())), protected);
    }

    /// Step-up crosses between roll secrets and roll apps as itself, both ways: never a plain 403.
    #[test]
    fn step_up_reaches_the_person_between_secrets_and_apps() {
        use apps_control::integrations::StepUp;
        let asked = super::for_apps(roll_secrets::Error::StepUpRequired("confirm it's you".into()));
        assert_eq!(StepUp::of(&asked).as_deref(), Some("confirm it's you"));
        assert!(StepUp::of(&super::refused_for_apps(roll_secrets::Refusal::Failed(roll_secrets::Error::StepUpRequired("x".into())))).is_some());
        assert!(StepUp::of(&super::for_apps(roll_secrets::Error::Forbidden("no".into()))).is_none());
        let rotated = |code| super::rotation_answer((axum::http::StatusCode::FORBIDDEN, json!({ "error": "no", "code": code })), "a link", |_| false).err().unwrap().error;
        assert!(matches!(rotated("step_up_required"), roll_secrets::Error::StepUpRequired(_)));
        assert!(matches!(rotated("forbidden"), roll_secrets::Error::Forbidden(_)));
    }

    #[test]
    fn only_roll_mcps_guard_keeps_the_guard_header_and_mcp_calls_are_marked() {
        let req = || super::Request::builder().uri("/v1/secrets/projects/p/leaks").header("x-roll-guard", "1").body(super::Body::empty()).unwrap();
        let own = super::mark_roll_mcp(req());
        assert!(own.headers().get("x-roll-guard").is_none(), "a caller's own header is dropped");
        assert!(own.extensions().get::<roll_secrets::ThroughMcp>().is_none(), "a caller's own request isn't MCP's");
        let call = |tool: &str| roll_access::evaluate::McpCall { tool: tool.into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None };
        let mut other = req();
        other.extensions_mut().insert(call("secrets_scan"));
        let other = super::mark_roll_mcp(other);
        assert!(other.headers().get("x-roll-guard").is_none(), "another tool's isn't the guard");
        assert!(other.extensions().get::<roll_secrets::ThroughMcp>().is_some(), "a tool's call is MCP's (a person's own calls refuse it)");
        let mut guard = req();
        guard.extensions_mut().insert(call("guard"));
        assert!(super::mark_roll_mcp(guard).headers().get("x-roll-guard").is_some(), "the guard's stays");
    }

    use axum::http::HeaderMap;
    use serde_json::{Value as Json, json};
    use std::sync::{Arc, Mutex};
    struct NoClouds;
    impl roll_secrets::clouds::CloudTokens for NoClouds {
        fn gcp(&self, _: &str, _: &str, _: &roll_secrets::Value, _: u32) -> Result<(roll_secrets::Value, i64), String> {
            Err("no clouds here".into())
        }
        fn azure(&self, _: &str, _: &str, _: &str, _: &roll_secrets::Value) -> Result<(roll_secrets::Value, i64), String> {
            Err("no clouds here".into())
        }
    }

    /// roll secrets with rolld's providers and the operator's project `shop` (`svc_web` on it,
    /// `production` and an untrusted `pv-7`), as apps' `ForApps` reads it: the dir, the project,
    /// secrets' router and `ForApps`.
    async fn apps_secrets() -> (tempfile::TempDir, String, axum::Router, super::ForApps) {
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Service, "svc_web", 0.0, 0.0).unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: super::links(super::Api::default(), None, None, None),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: None,
            people: None,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: Some(roll_secrets::clouds::Clouds { issuer: "https://roll.test/v1/secrets/oidc".into(), tokens: Arc::new(NoClouds) }),
            workloads: None,
            gateways: None,
        };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
        let router = roll_secrets::router(secrets.clone());
        for body in [json!({ "slug": "production" }), json!({ "slug": "pv-7", "base": "production" })] {
            let (st, e) = send(&router, "POST", &format!("/v1/secrets/projects/{project}/environments"), Some(body)).await;
            assert!(st == 201 || st == 200 || st == 409, "{st} {e}");
        }
        let apps = super::ForApps::default();
        apps.set(secrets, ws.clone());
        (dir, project, router, apps)
    }

    /// A closed environment's keys through the real roll secrets: a key bound to hosts resolves
    /// to a placeholder (the project environment's consumer, made by the operator), the
    /// interception CA covers its host, and ending it leaves no CA.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closed_apps_environment_gets_placeholders_and_an_interception_ca() {
        use apps_control::integrations::SecretSource;
        let (_dir, project, router, apps) = apps_secrets().await;
        let at = format!("/v1/secrets/projects/{project}/environments/production/secrets/STRIPE_KEY");
        assert!(send(&router, "PUT", &at, Some(json!({ "value": "sk_test_apps_closed" }))).await.0 < 300);
        assert!(send(&router, "PUT", &format!("{at}/hosts"), Some(json!({ "hosts": ["api.stripe.com"] }))).await.0 < 300);
        let open = apps.resolve(&project, "production", "svc_web").await.unwrap();
        assert_eq!(open.iter().find(|v| v.name == "STRIPE_KEY").map(|v| v.value.as_str()), Some("sk_test_apps_closed"), "open: the value");
        let closed = apps.resolve_closed(&project, "production", "svc_web", Some("operator"), true).await.unwrap();
        let v = closed.vars.iter().find(|v| v.name == "STRIPE_KEY").map(|v| v.value.clone()).unwrap();
        assert!(v.starts_with("rlph_") && !v.contains("sk_test"), "closed: a placeholder: {v}");
        let i = apps.intercept(&project, "production", &[]).await.unwrap().expect("a CA for its bound host");
        assert!(i.ca_pem.contains("BEGIN CERTIFICATE") && i.interception.covers("api.stripe.com") && !i.interception.covers("evil.example"));
        assert!(i.interception.live().unwrap());
        apps.end_intercept(&project, "production").await.unwrap();
        assert!(!i.interception.live().unwrap(), "ended with its consumer");
        assert!(apps.intercept(&project, "production", &[]).await.unwrap().is_none(), "no placeholders left, no CA");
    }

    /// A key that doesn't resolve is never handed to a service as an empty text. A closed
    /// environment's read fails naming it, whoever closed it and for a listing too, so the deploy
    /// fails and what runs stays; an untrusted preview, open or closed, gets everything but that
    /// key. One saved empty arrives empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_service_never_gets_an_empty_text_for_a_key_that_fails() {
        use apps_control::integrations::SecretSource;
        let (_dir, project, router, apps) = apps_secrets().await;
        // Saved in the preview too: it reads nothing of production, which is protected.
        let set = async |key: &str, value: &str| {
            for env in ["production", "pv-7"] {
                let at = format!("/v1/secrets/projects/{project}/environments/{env}/secrets/{key}");
                assert!(send(&router, "PUT", &at, Some(json!({ "value": value }))).await.0 < 300, "{env} {key}");
            }
        };
        set("EMPTY", "").await;
        set("API_URL", "https://${GONE}/v1").await;
        let named = |vars: &[apps_control::integrations::SecretVar], name: &str| vars.iter().find(|v| v.name == name).map(|v| v.value.clone());
        for (maker, mint) in [(Some("operator"), true), (Some("operator"), false), (Some(""), true), (Some("usr_gone"), true)] {
            let e = apps.resolve_closed(&project, "production", "svc_web", maker, mint).await.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(e.contains("API_URL") && e.contains("GONE"), "{maker:?} {mint}: it fails, naming the key and why: {e:?}");
            let preview = apps.resolve_closed(&project, "pv-7", "svc_web", maker, mint).await.unwrap().vars;
            assert_eq!((named(&preview, "API_URL"), named(&preview, "EMPTY")), (None, Some(String::new())), "{maker:?} {mint}: a closed preview");
        }
        let preview = apps.resolve(&project, "pv-7", "svc_web").await.unwrap();
        assert_eq!((named(&preview, "API_URL"), named(&preview, "EMPTY")), (None, Some(String::new())), "an open preview");
        // Nothing fails: the empty one arrives, and a key that references one bound to hosts is
        // held back with it, said and no failure.
        set("API_URL", "https://api.example/v1").await;
        set("STRIPE_KEY", "sk_test_fake").await;
        set("AUTH", "Bearer ${STRIPE_KEY}").await;
        let at = format!("/v1/secrets/projects/{project}/environments/production/secrets/STRIPE_KEY/hosts");
        assert!(send(&router, "PUT", &at, Some(json!({ "hosts": ["api.stripe.com"] }))).await.0 < 300);
        let closed = apps.resolve_closed(&project, "production", "svc_web", Some(""), true).await.unwrap();
        assert_eq!((named(&closed.vars, "EMPTY"), named(&closed.vars, "API_URL"), named(&closed.vars, "AUTH")), (Some(String::new()), Some("https://api.example/v1".into()), None));
        assert!(closed.notice.is_some_and(|n| n.contains("(STRIPE_KEY), and AUTH, which reference one")));
    }

    /// A key bound to hosts in a service's own folder, where no placeholder can be made for it (no
    /// one who may reveal closed the environment, or who did can't any more): the root's key of the
    /// same name never takes its place unsaid. The start fails naming it; an untrusted preview goes
    /// without it; and where a placeholder is made, the service gets its own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_withheld_bound_key_never_lets_the_roots_of_its_name_through() {
        use apps_control::integrations::SecretSource;
        let (_dir, project, router, apps) = apps_secrets().await;
        let folder = apps_control::model::service_folder("svc_web");
        let at = |env: &str, rest: &str, path: &str| format!("/v1/secrets/projects/{project}/environments/{env}/secrets/STRIPE_KEY{rest}?path={path}");
        for env in ["production", "pv-7"] {
            for (path, value) in [("/", "sk_test_of_the_root"), (folder.as_str(), "sk_test_of_the_service")] {
                let (s, v) = send(&router, "PUT", &at(env, "", path), Some(json!({ "value": value }))).await;
                assert!(s < 300, "{env} {path}: {v}");
            }
            let (s, v) = send(&router, "PUT", &at(env, "/hosts", &folder), Some(json!({ "hosts": ["api.stripe.com"] }))).await;
            assert!(s < 300, "{env}: {v}");
        }
        let got = |vars: &[apps_control::integrations::SecretVar]| vars.iter().find(|v| v.name == "STRIPE_KEY").map(|v| v.value.clone());
        for maker in ["", "usr_gone"] {
            let e = apps.resolve_closed(&project, "production", "svc_web", Some(maker), true).await.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(e.contains("STRIPE_KEY") && e.contains("bound to hosts") && !e.contains("sk_test"), "{maker:?}: it fails, naming the key: {e:?}");
        }
        let preview = apps.resolve_closed(&project, "pv-7", "svc_web", Some(""), true).await.unwrap();
        assert_eq!(got(&preview.vars), None, "a closed preview goes without it");
        assert!(preview.notice.is_some_and(|n| n.contains("(STRIPE_KEY)")));
        let closed = apps.resolve_closed(&project, "production", "svc_web", Some("operator"), true).await.unwrap();
        assert!(got(&closed.vars).is_some_and(|v| v.starts_with("rlph_")), "its own, as a placeholder");
    }

    /// Whose `svc_theirs` is can't be read while it's set; otherwise it's `usr_ada`'s.
    #[derive(Default)]
    struct Away(std::sync::atomic::AtomicBool);

    impl roll_workspace::Owners for Away {
        fn trusts(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
            self.trusts_read(user, kind, r#ref).unwrap_or(false)
        }
        fn owns(&self, user: &str, _: roll_workspace::Kind, r#ref: &str) -> bool {
            user == "usr_ada" && r#ref == "svc_theirs"
        }
        fn trusts_read(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> roll_workspace::Result<bool> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(roll_workspace::Error::Internal(format!("whose {ref} is can't be read")));
            }
            Ok(self.owns(user, kind, r#ref))
        }
    }

    /// Whether a person's project stands for a service, when that can't be looked up: an error to
    /// roll apps, open or closed, never a service with none of its variables. A no, and a project
    /// that's gone, are still no variables.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_look_up_of_the_project_is_never_no_variables() {
        use apps_control::integrations::SecretSource;
        let (_dir, _, router, apps) = apps_secrets().await;
        let ws = apps.0.get().unwrap().1.clone();
        let owners = Arc::new(Away::default());
        ws.set_owners(owners.clone());
        let project = ws.create("usr_ada", "theirs", "", None).unwrap().id;
        let (st, e) = send(&router, "POST", &format!("/v1/secrets/projects/{project}/environments"), Some(json!({ "slug": "production" }))).await;
        assert!(st < 300 || st == 409, "{st} {e}");
        let at = format!("/v1/secrets/projects/{project}/environments/production/secrets/API_KEY");
        assert!(send(&router, "PUT", &at, Some(json!({ "value": "not-a-real-key" }))).await.0 < 300);
        for away in [false, true, false] {
            owners.0.store(away, std::sync::atomic::Ordering::SeqCst);
            let open = apps.resolve(&project, "production", "svc_theirs").await;
            let closed = apps.resolve_closed(&project, "production", "svc_theirs", Some(""), true).await.map(|c| c.vars);
            for (how, got) in [("open", open), ("closed", closed)] {
                match got {
                    Ok(vars) => assert!(!away && vars.iter().any(|v| v.name == "API_KEY" && v.value == "not-a-real-key"), "{how}, away {away}: {} variables", vars.len()),
                    Err(e) => assert!(away && e.to_string().contains("can't be read"), "{how}, away {away}: {e}"),
                }
            }
        }
        assert!(apps.resolve(&project, "production", "svc_other").await.unwrap().is_empty(), "not theirs");
        assert!(apps.resolve("wp_gone", "production", "svc_theirs").await.unwrap().is_empty(), "no such project");
        assert!(apps.resolve_closed("wp_gone", "production", "svc_theirs", Some(""), true).await.unwrap().vars.is_empty());
    }

    /// A search link takes whichever credential the cluster's flavor issues (an API key, or an
    /// OpenSearch user). Narrowed by `names` and `permission`, it refuses a key roll search made
    /// wider than asked (another access, other indices, or one that doesn't say) and deletes it;
    /// the key asked for is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_search_link_refuses_and_deletes_a_wider_key() {
        use super::LinkProvider as _;
        let es = super::search_parts(&json!({ "id": "k1", "api_key": "abc" })).unwrap();
        assert_eq!(es.keys().collect::<Vec<_>>(), ["api_key"]);
        let os = super::search_parts(&json!({ "id": "roll-key-x", "username": "roll-key-x@logs", "password": "pw" })).unwrap();
        assert_eq!((os["user"].expose(), os["password"].expose()), ("roll-key-x@logs", "pw"));
        assert!(super::search_parts(&json!({ "id": "x" })).is_err());
        use axum::routing::{delete, post};
        let answer: Arc<Mutex<Json>> = Arc::new(Mutex::new(Json::Null));
        let asked: Arc<Mutex<Vec<Json>>> = Default::default();
        let deleted: Arc<Mutex<Vec<String>>> = Default::default();
        let (a, q, d) = (answer.clone(), asked.clone(), deleted.clone());
        let router = axum::Router::new()
            .route(
                "/v1/search/clusters/{id}/keys",
                post(move |axum::Json(body): axum::Json<Json>| {
                    q.lock().unwrap().push(body);
                    let v = a.lock().unwrap().clone();
                    async move { axum::Json(v) }
                }),
            )
            .route(
                "/v1/search/clusters/{id}/keys/{key}",
                delete(move |axum::extract::Path((_, key)): axum::extract::Path<(String, String)>| {
                    d.lock().unwrap().push(key);
                    async { axum::http::StatusCode::NO_CONTENT }
                }),
            );
        let api = super::Api::default();
        api.set(router);
        let search = super::Search(api, Default::default(), None);
        let link: super::Link = serde_json::from_value(json!({ "kind": "search", "ref": "srch_logs", "field": "api_key", "mode": "managed", "options": { "names": ["logs-app"], "permission": "read" } })).unwrap();
        let issue = |made: Json| {
            *answer.lock().unwrap() = made;
            let (search, link) = (&search, &link);
            steps::aside(|| search.issue("srch_logs", "api_key", link, "roll secrets ELASTICSEARCH_API_KEY", None).map(|i| i.handle))
        };
        for wider in [
            json!({ "id": "k_data", "access": "data", "indices": ["logs-app"], "api_key": "x" }),
            json!({ "id": "k_all", "access": "read", "indices": ["*"], "api_key": "x" }),
            json!({ "id": "k_mute", "api_key": "x" }),
        ] {
            let e = issue(wider.clone()).expect_err("a wider key is refused");
            assert!(e.to_string().contains("refused (and deleted)"), "{e}");
            assert!(!e.to_string().contains("\"x\""), "no key in the error: {e}");
        }
        assert_eq!(*deleted.lock().unwrap(), ["k_data", "k_all", "k_mute"]);
        assert_eq!(asked.lock().unwrap()[0]["access"], "read");
        assert_eq!(asked.lock().unwrap()[0]["indices"], json!(["logs-app"]));
        assert_eq!(issue(json!({ "id": "k_ok", "access": "read", "indices": ["logs-app"], "api_key": "x" })).unwrap(), json!({ "id": "k_ok" }));
        assert_eq!(deleted.lock().unwrap().len(), 3, "the key asked for is kept");
    }

    /// roll queues in process (a broker with an AMQP listener, mq-control's routes behind the
    /// links' `Api`) and roll secrets with rolld's providers, a vhost `orders` and the operator's
    /// project `shop` with it on the canvas.
    struct Queues {
        broker: Arc<mq_core::Broker>,
        /// roll queues' own API, as the operator.
        queues: axum::Router,
        secrets: Arc<roll_secrets::Secrets>,
        ws: Arc<roll_workspace::Workspace>,
        project: String,
        _dir: tempfile::TempDir,
    }

    impl Queues {
        async fn start(mut people: Option<super::People>) -> Queues {
            let dir = tempfile::tempdir().unwrap();
            let broker = mq_core::Broker::start(mq_core::BrokerConfig::default(), mq_core::meta::MemMeta::new(), mq_core::log::MemStore::new()).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let b = broker.clone();
            tokio::spawn(async move {
                let _ = mq_amqp::serve_listener(b, listener, mq_amqp::ServerConfig { listen: addr, amqp10: None }).await;
            });
            let endpoints = mq_control::Endpoints { amqp: Some(format!("amqp://{addr}")), ..Default::default() };
            let control = mq_control::QueuesControl::with_config(broker.clone(), endpoints, mq_control::ControlConfig::default()).unwrap();
            let router = mq_control::api::router(control);
            assert_eq!(send(&router, "POST", "/v1/queues/vhosts", Some(json!({ "name": "orders" }))).await.0, 201);
            let api = super::Api::default();
            api.set(router.clone());
            if let Some(p) = &mut people {
                p.queues = Some(broker.clone());
            }
            let (secrets, ws, project) = secrets_on(dir.path(), api, roll_workspace::Kind::Queue, "orders", people);
            Queues { broker, queues: router, secrets, ws, project, _dir: dir }
        }

        /// A request to the project's routes (`/environments/…`) as the operator.
        async fn call(&self, method: &str, path: &str, body: Option<Json>) -> (u16, Json) {
            send(&roll_secrets::router(self.secrets.clone()), method, &format!("/v1/secrets/projects/{}{path}", self.project), body).await
        }

        async fn ok(&self, method: &str, path: &str, body: Option<Json>) -> Json {
            let (s, v) = self.call(method, path, body).await;
            assert!((200..300).contains(&s), "{method} {path}: {s} {v}");
            v
        }

        /// `AMQP_URL` as `env` resolves it.
        async fn amqp_url(&self, env: &str) -> String {
            self.ok("GET", &format!("/environments/{env}/values"), None).await["values"]["AMQP_URL"].as_str().unwrap().to_string()
        }

        /// Users roll made on the broker, with their permissions on `orders`.
        fn users(&self) -> Vec<(String, Option<String>)> {
            let mut out: Vec<_> = self.broker.users().into_iter().filter(|u| u.name.starts_with("roll-")).map(|u| (u.name.clone(), self.broker.permission("orders", &u.name).map(|p| format!("{} {} {}", p.configure, p.write, p.read)))).collect();
            out.sort();
            out
        }
    }

    /// roll secrets in `dir` with rolld's providers on `api`, and the operator's project `shop` with
    /// `kind` `r#ref` on its canvas.
    fn secrets_on(dir: &std::path::Path, api: super::Api, kind: roll_workspace::Kind, r#ref: &str, people: Option<super::People>) -> (Arc<roll_secrets::Secrets>, Arc<roll_workspace::Workspace>, String) {
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        if let Some(p) = &people {
            ws.set_owners(Arc::new(p.clone()));
        }
        let project = ws.create("", "shop", "", None).unwrap().id;
        ws.place(roll_workspace::Scope::All, &project, kind, r#ref, 0.0, 0.0).unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: super::links(api, None, None, None),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: None,
            people: people.map(|p| Arc::new(p) as Arc<dyn roll_secrets::People>),
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: None,
            gateways: None,
        };
        (Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap()), ws, project)
    }

    async fn send(router: &axum::Router, method: &str, path: &str, body: Option<Json>) -> (u16, Json) {
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map_or(axum::body::Body::empty(), |b| axum::body::Body::from(b.to_string()))).unwrap();
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Json::Null))
    }

    fn queue_link(field: &str, mode: &str, options: Json) -> Json {
        json!({ "link": { "kind": "queue", "ref": "orders", "field": field, "mode": mode, "options": options } })
    }

    /// Whether `url`'s user can publish to a queue `jobs` on its vhost (a broker confirm).
    async fn publishes(url: &str) -> bool {
        let conn = lapin::Connection::connect(url, lapin::ConnectionProperties::default()).await.unwrap();
        let ch = conn.create_channel().await.unwrap();
        ch.confirm_select(Default::default()).await.unwrap();
        match ch.basic_publish("".into(), "jobs".into(), Default::default(), b"job 1", Default::default()).await {
            Ok(confirm) => confirm.await.is_ok_and(|c| c.is_ack()),
            Err(_) => false,
        }
    }

    /// Once others can make vhosts, a link by a name stands only for a vhost that's sure to be meant: not for one
    /// that somebody made since. One by an id always stands for the same.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_to_a_queue_is_never_for_a_strangers_vhost() {
        let meta = mq_core::meta::MemMeta::new();
        mq_core::meta::MetaStore::put(&*meta, mq_core::meta::kind::VHOST_IDS, "opened", &json!({ "at": 1 })).await.unwrap();
        let broker = mq_core::Broker::start(mq_core::BrokerConfig::default(), meta, mq_core::log::MemStore::new()).await.unwrap();
        let endpoints = mq_control::Endpoints { amqp: Some("amqp://127.0.0.1:5672".into()), ..Default::default() };
        let control = mq_control::QueuesControl::with_config(broker.clone(), endpoints, mq_control::ControlConfig::default()).unwrap();
        let api = super::Api::default();
        api.set(mq_control::api::router(control));
        let make = async |name: &str, by: Option<&'static str>| {
            let info = mq_core::vhost::VHostInfo { name: name.into(), ..Default::default() };
            broker.make_vhost(info, by).await.unwrap();
            broker.of(name).unwrap().id.unwrap()
        };
        let (ours, theirs) = (make("orders", Some(mq_core::vhost::OPERATOR)).await, make("theirs", None).await);
        // Whether a link by `r#ref` gets a login, and the vhost's name.
        let link = async |r#ref: &str| {
            let (q, r#ref) = (super::Queue(api.clone()), r#ref.to_string());
            let link: roll_secrets::Link = serde_json::from_value(json!({ "kind": "queue", "ref": r#ref, "field": "url", "mode": "managed" })).unwrap();
            let both = move || {
                use roll_secrets::LinkProvider as _;
                (q.issue(&r#ref, "url", &link, "", None).is_ok(), q.read(&r#ref, "vhost", &link).ok().map(|v| v.expose().to_string()), q.read(&r#ref, "host", &link).is_ok())
            };
            tokio::task::spawn_blocking(both).await.unwrap()
        };
        let named = |name: &str| (true, Some(name.to_string()), true);
        let none = (false, None, false);
        assert_eq!((link("orders").await, link(&ours).await), (named("orders"), named("orders")));
        assert_eq!((link("theirs").await, link(&theirs).await), (none.clone(), named("theirs")));
        broker.delete_vhost("orders").await.unwrap();
        let next = make("orders", None).await;
        assert_eq!((link("orders").await, link(&ours).await, link(&next).await), (none.clone(), none, named("orders")));
        // Who was refused left no user behind.
        assert_eq!(broker.users().iter().filter(|u| u.name.starts_with("roll-")).count(), 4);
    }

    /// A queue links live (where it is), managed (a user of its own, rotated by replacing it) and
    /// dynamic (a user per lease, deleted when the lease ends); a linked user connects with the URL
    /// alone, with only the access its link asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_queue_links_live_managed_and_dynamic() {
        let q = Queues::start(None).await;
        let targets = q.ok("GET", "/links", None).await;
        assert_eq!(targets[0]["kind"], "queue", "{targets}");
        q.ok("PUT", "/environments/production/secrets/AMQP_VHOST", Some(queue_link("vhost", "live", json!({})))).await;
        q.ok("PUT", "/environments/production/secrets/AMQP_PORT", Some(queue_link("port", "live", json!({})))).await;
        q.ok("PUT", "/environments/production/secrets/AMQP_URL", Some(queue_link("url", "managed", json!({})))).await;
        let v = q.ok("GET", "/environments/production/values", None).await["values"].clone();
        assert_eq!(v["AMQP_VHOST"], "orders");
        assert!(v["AMQP_PORT"].as_str().unwrap().parse::<u16>().is_ok(), "{v}");
        let users = q.users();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].1.as_deref(), Some(".* .* .*"), "configure by default, on its vhost only");
        let first = users[0].0.clone();
        assert!(v["AMQP_URL"].as_str().unwrap().starts_with(&format!("amqp://{first}:")), "{v}");
        // roll queues won't re-password the link's user (nor widen it to `.*`): the link rotates it.
        assert_eq!(send(&q.queues, "POST", "/v1/queues/vhosts/orders/credentials", Some(json!({ "user": first }))).await.0, 409);

        // Rotating makes a new user; the old one is a retired lease until its grace ends, then goes.
        q.ok("POST", "/environments/production/secrets/AMQP_URL/rotate", None).await;
        assert_eq!(q.users().len(), 2);
        let retired = q.ok("GET", "/leases", None).await[0]["id"].as_str().unwrap().to_string();
        q.ok("DELETE", &format!("/leases/{retired}"), None).await;
        let users = q.users();
        assert!(users.len() == 1 && users[0].0 != first, "{users:?}");

        // Dynamic: each resolve makes a user, deleted when its lease ends.
        q.ok("PUT", "/environments/staging/secrets/WORKER_AMQP_URL", Some(queue_link("url", "dynamic", json!({ "ttl_minutes": 15 })))).await;
        let r = q.ok("POST", "/environments/staging/resolve", Some(json!({ "consumer": "app:worker" }))).await;
        assert_eq!(q.users().len(), 2);
        q.ok("DELETE", &format!("/leases/{}", r["leases"][0].as_str().unwrap()), None).await;
        assert_eq!(q.users().len(), 1, "the lease's user is deleted");

        // A linked user connects with the URL alone, with only the access its link asked for
        // (production's is the managed one above).
        q.ok("PUT", "/environments/staging/secrets/AMQP_URL", Some(queue_link("url", "managed", json!({ "permission": "read" })))).await;
        let (writer, reader) = (q.amqp_url("production").await, q.amqp_url("staging").await);
        let conn = lapin::Connection::connect(&writer, lapin::ConnectionProperties::default()).await.unwrap();
        conn.create_channel().await.unwrap().queue_declare("jobs".into(), Default::default(), Default::default()).await.unwrap();
        assert!(publishes(&writer).await);
        assert!(!publishes(&reader).await, "a read link's user can't publish");
        let (s, e) = q.call("PUT", "/environments/development/secrets/AMQP_URL", Some(queue_link("url", "managed", json!({ "permission": "admin" })))).await;
        assert_eq!((s, e["error"].as_str()), (400, Some("a queue link's permission is read, write or configure")));
    }

    /// A person's project stands for a queue only where rolld trusts it (queues say no owner, so an
    /// admin's): a link to one on anyone else's canvas is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_queue_the_project_isnt_trusted_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config = roll_accounts::Config {
            api_url: "http://api.example.com".into(),
            web_url: "http://roll.example.com".into(),
            mail: roll_accounts::MailConfig::Off,
            github: None,
            google: None,
            secret_key: None,
            open: false,
            sso_allow_private: false,
        };
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("accounts.db")), "accounts").unwrap();
        let accounts = Arc::new(roll_accounts::Accounts::new(db, config, None).await.unwrap());
        let (_, invite, _) = accounts.invite("operator", "dev@example.com", false, None).unwrap();
        let mail = accounts.email_start("chal-test", "dev@example.com", Some(&invite), None, None).unwrap().unwrap();
        let (user, _) = accounts.email_verify("chal-test", mail.subject.split(' ').next().unwrap()).unwrap();
        let q = Queues::start(Some(super::People { accounts: accounts.clone(), code: None, search: None, queues: None, workspace: std::sync::Weak::new(), apps: None })).await;
        let mine = q.ws.create(&user, "side-project", "", None).unwrap().id;
        q.ws.place(roll_workspace::Scope::Member(&user), &mine, roll_workspace::Kind::Queue, "orders", 0.0, 0.0).unwrap();
        let path = format!("/v1/secrets/projects/{mine}/environments/production/secrets/AMQP_URL");
        let (s, e) = send(&roll_secrets::router(q.secrets.clone()), "PUT", &path, Some(queue_link("url", "managed", json!({})))).await;
        assert!(s == 400 && e["error"].as_str().is_some_and(|m| m.starts_with("queue orders is on this project's canvas, but roll can't tell it's yours")), "{s} {e}");
        assert!(q.users().is_empty(), "nothing issued");
        // The same canvas once its person is an admin.
        accounts.update_user(&user, Some(true), None).unwrap();
        let (s, e) = send(&roll_secrets::router(q.secrets.clone()), "PUT", &path, Some(queue_link("url", "managed", json!({})))).await;
        assert!((200..300).contains(&s), "{s} {e}");

        // A link with the vhost's id is one to the same, and what it gives an app is the vhost's name.
        let id = q.broker.vhost_info("orders").unwrap().id.unwrap();
        for (key, field, mode) in [("HOST", "vhost", "live"), ("AMQP_URL", "url", "managed")] {
            q.ok("PUT", &format!("/environments/production/secrets/{key}"), Some(json!({ "link": { "kind": "queue", "ref": id, "field": field, "mode": mode } }))).await;
        }
        assert_eq!(q.ok("GET", "/environments/production/values", None).await["values"]["HOST"], "orders");
        assert_eq!(q.ok("GET", "/links", None).await.as_array().unwrap().iter().filter(|t| t["kind"] == "queue").count(), 1);
        // Put on a canvas by its id, it's kept by its name, and found by both.
        assert_eq!(q.ws.place(roll_workspace::Scope::All, &q.project, roll_workspace::Kind::Queue, &id, 0.0, 0.0).unwrap().r#ref, "orders");
        for r in ["orders", id.as_str()] {
            assert!(q.ws.projects_of("queue", r).unwrap().contains(&q.project), "{r}");
        }
        // Once people make vhosts, a stranger's of that name isn't what the canvas and the link had.
        q.broker.meta.put("vhost_ids", "opened", &json!({ "at": 1 })).await.unwrap();
        q.broker.apply_change("vhost_ids", "opened").await.unwrap();
        let (s, e) = q.call("PUT", "/environments/staging/secrets/AMQP_URL", Some(queue_link("url", "managed", json!({})))).await;
        assert_eq!(s, 400, "{e}");
    }


    /// A product that never answers a rotation: rolld stops waiting (5 minutes, here 300 ms) and
    /// drops the call, and it's recorded as a rotation that may have changed the credential. A
    /// leak's frees its sweeper slot and the resource's claim, and health lists the key as failing;
    /// the next rotation is asked of the product again, not answered "pending".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rotation_whose_product_never_answers_is_dropped_and_may_have_changed() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        /// Rotations asked of the fake, and those whose handler was dropped.
        #[derive(Clone, Default)]
        struct Calls(Arc<AtomicUsize>, Arc<AtomicUsize>);
        struct Dropped(Arc<AtomicUsize>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.fetch_add(1, SeqCst);
            }
        }
        let calls = Calls::default();
        let url = "redis://default:first-password-0001@cache.internal:6379";
        let router = axum::Router::new()
            .route("/v1/redis/databases/{id}", axum::routing::get(move || async move { axum::Json(json!({ "name": "cache", "redis_url": url, "host": "cache.internal", "port": 6379 })) }))
            .route(
                "/v1/redis/databases/{id}/password",
                axum::routing::post(|axum::extract::State(c): axum::extract::State<Calls>| async move {
                    c.0.fetch_add(1, SeqCst);
                    let _dropped = Dropped(c.1.clone());
                    std::future::pending::<axum::Json<Json>>().await
                }),
            )
            .with_state(calls.clone());
        let dir = tempfile::tempdir().unwrap();
        let api = super::Api { 2: Some(std::time::Duration::from_millis(300)), ..Default::default() };
        api.set(router);
        let (secrets, _ws, project) = secrets_on(dir.path(), api, roll_workspace::Kind::Redis, "cache", None);
        let call = |method: &'static str, path: &str, body: Option<Json>| {
            let (secrets, path) = (secrets.clone(), format!("/v1/secrets/projects/{project}{path}"));
            async move { send(&roll_secrets::router(secrets), method, &path, body).await }
        };
        let link = json!({ "link": { "kind": "redis", "ref": "cache", "field": "url", "mode": "live" } });
        assert_eq!(call("PUT", "/environments/production/secrets/REDIS_URL", Some(link)).await.0, 200);
        assert_eq!(call("GET", "/environments/production/digest", None).await.0, 200);
        assert_eq!(call("PATCH", "", Some(json!({ "leaks": { "rotate": "managed" } }))).await.0, 200);

        // Leaked: one sweeper slot's pass takes it, and is free again once rolld stops waiting.
        let (s, p) = (secrets.clone(), project.clone());
        tokio::task::spawn_blocking(move || s.leaks_in_code(&p, &[url.to_string()], "acme/web").unwrap()).await.unwrap();
        let s = secrets.clone();
        let swept = tokio::time::timeout(std::time::Duration::from_secs(30), tokio::task::spawn_blocking(move || s.sweep_leak_rotations().unwrap())).await.expect("the slot is let go").unwrap();
        assert_eq!((swept.rotated, swept.failed), (0, 1), "{swept:?}");
        assert_eq!((calls.0.load(SeqCst), calls.1.load(SeqCst)), (1, 1), "asked once, and the call dropped");
        let health = call("GET", "/health", None).await.1;
        let failing = health.as_array().unwrap().iter().find(|f| f["issue"] == "rotation_failing" && f["key"] == "REDIS_URL");
        assert!(failing.is_some_and(|f| f["detail"].as_str().unwrap().contains("may or may not have changed")), "{health}");

        // The claim was let go: a person's rotation asks the product again, and fails the same way.
        let (s, e) = call("POST", "/environments/production/secrets/REDIS_URL/rotate", None).await;
        assert!(s == 502 && e["error"].as_str().unwrap().contains("may or may not have changed"), "{s} {e}");
        assert_eq!((calls.0.load(SeqCst), calls.1.load(SeqCst)), (2, 2));
    }

    /// A service's deploy gets its project's environment as `app:<svc>`; where roll secrets has no
    /// such project or environment it gets nothing (a service needn't use secrets), never a failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_gets_its_projects_environment_and_nothing_where_there_is_none() {
        use apps_control::integrations::SecretSource;
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: Default::default(),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: None,
            people: None,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: None,
            gateways: None,
        };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
        let set = axum::http::Request::put(format!("/v1/secrets/projects/{project}/environments/production/secrets/DB_URL"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({ "value": "postgres://db/shop" }).to_string()))
            .unwrap();
        assert!(roll_secrets::router(secrets.clone()).oneshot(set).await.unwrap().status().is_success());
        // A sensitive key reaches the service flagged, so apps seals it and never shows it.
        let ops = json!({ "ops": [{ "op": "set", "key": "PAYMENTS_KEY", "value": "sk_live_x", "tags": ["sensitive"] }] });
        let set = axum::http::Request::post(format!("/v1/secrets/projects/{project}/environments/production/changes")).header("content-type", "application/json").body(axum::body::Body::from(ops.to_string())).unwrap();
        assert!(roll_secrets::router(secrets.clone()).oneshot(set).await.unwrap().status().is_success());
        let apps = super::ForApps::default();
        apps.set(secrets.clone(), ws.clone());
        let got = apps.resolve(&project, "production", "svc_web").await.unwrap();
        assert_eq!(got.iter().map(|v| (v.name.as_str(), v.value.as_str(), v.link.is_some(), v.sensitive)).collect::<Vec<_>>(), [("DB_URL", "postgres://db/shop", false, false), ("PAYMENTS_KEY", "sk_live_x", false, true)]);
        assert!(apps.resolve(&project, "pr-9", "svc_web").await.unwrap().is_empty());
        assert!(apps.resolve("prj_gone", "production", "svc_web").await.unwrap().is_empty());
        // Seeing them in the clear in apps is roll secrets' call: the operator may, a stranger's
        // token for another project may not.
        let operator = apps_control::integrations::Asker { operator: true, user: None, grant: None, mcp: false };
        let keys = ["DB_URL".to_string()];
        let ask = apps_control::integrations::Reveal { keys: &keys, folder_keys: &[], refs: &[], sensitive: false };
        assert!(apps.may_reveal(operator, &project, "production", &[("svc_web", ask)]).await.unwrap());
        let rule = roll_auth::scope::Rule { product: "secrets".into(), resources: roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Project { project: "prj_other".into() }]), environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: std::collections::BTreeMap::from([(roll_auth::scope::Action::Reveal, roll_auth::scope::Effect::Allow)]) };
        let grant = roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_x".into(), name: "x".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(roll_auth::scope::Scope(vec![rule])) };
        assert!(!apps.may_reveal(apps_control::integrations::Asker { operator: true, user: None, grant: Some(&grant), mcp: false }, &project, "production", &[("svc_web", ask)]).await.unwrap());
        // The read is the service's in the audit log.
        let audit = secrets.audit(&project, roll_secrets::AuditFilter::default(), &roll_secrets::Caller::operator()).unwrap();
        assert!(audit.iter().any(|a| a.actor == "app:svc_web"), "{audit:?}");
        // Apps learns a deploy's secrets changed since: the digest moves with a value, nothing
        // decrypted, and there's none for an environment roll secrets doesn't have.
        let before = apps.digest(&project, "production").await.unwrap().expect("a digest");
        let set = axum::http::Request::put(format!("/v1/secrets/projects/{project}/environments/production/secrets/DB_URL"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({ "value": "postgres://db/shop2" }).to_string()))
            .unwrap();
        assert!(roll_secrets::router(secrets.clone()).oneshot(set).await.unwrap().status().is_success());
        assert_ne!(apps.digest(&project, "production").await.unwrap(), Some(before));
        assert_eq!(apps.digest(&project, "pr-9").await.unwrap(), None);
        // A variable's roll:// reference, read as the service (resolve_for): only once a project
        // that stands for it holds it on its canvas.
        let reference = "roll://production/DB_URL";
        assert!(apps.resolve_ref(&project, "production", "svc_web", reference).await.is_err(), "on no canvas");
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Service, "svc_web", 0.0, 0.0).unwrap();
        assert_eq!(apps.resolve_ref(&project, "production", "svc_web", reference).await.unwrap(), "postgres://db/shop2");
        let audit = secrets.audit(&project, roll_secrets::AuditFilter::default(), &roll_secrets::Caller::operator()).unwrap();
        assert!(audit.iter().any(|a| a.actor.contains("apps:service:svc_web")), "{audit:?}");
    }

    /// A decoy key's token, used where it was planted: roll-access refuses it and roll secrets
    /// raises `decoy_used` on the key; deleting the key revokes the token (rolld's wiring). Text
    /// reported published revokes roll's own tokens in it, but never disarms a decoy; a decoy
    /// revoked on roll access's tokens page ends in roll secrets too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_decoy_keys_token_raises_decoy_used_and_dies_with_its_key() {
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let access = roll_access::Access::with_db(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("access.db")), "access").unwrap(), Default::default(), Default::default()).unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: Default::default(),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: Some(access.clone() as Arc<dyn roll_auth::Grants>),
            people: None,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: Some(Arc::new(super::Workloads(access.clone()))),
            gateways: None,
        };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws, opts).unwrap());
        super::tell_decoys(&access, secrets.clone());
        let call = |method: &str, path: &str, body: Option<Json>| {
            let req = axum::http::Request::builder().method(method).uri(format!("/v1/secrets/projects/{project}/environments/production{path}")).header("content-type", "application/json");
            let req = req.body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap();
            roll_secrets::router(secrets.clone()).oneshot(req)
        };
        let made = call("POST", "/decoys", Some(json!({ "key": "OLD_DEPLOY_TOKEN", "kind": "rlt" }))).await.unwrap();
        assert_eq!(made.status(), axum::http::StatusCode::CREATED);
        let operator = roll_secrets::Caller::operator();
        let value = secrets.reveal(&project, "production", "/", "OLD_DEPLOY_TOKEN", false, &operator).unwrap();
        // roll-access's own decoy: never a grant a product acts on.
        let g = access.store.by_secret(value.expose()).unwrap().expect("a decoy grant");
        assert!(g.decoy);
        assert!(roll_auth::Grants::grant(&*access, &g.id).is_none());
        // The gate's decoy path.
        access.decoy_tripped(&g, Some("198.51.100.4".into()), "/v1/secrets/whoami", None);
        let mut first = None;
        for _ in 0..50 {
            first = secrets.project_health(&project, &operator, false).unwrap().into_iter().next();
            if first.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let first = first.expect("a finding");
        assert_eq!((first.issue, first.key.as_str()), (roll_secrets::health::Issue::DecoyUsed, "OLD_DEPLOY_TOKEN"));
        assert!(first.detail.contains("198.51.100.4"), "{}", first.detail);
        assert_eq!(first.decoy.as_ref().and_then(|d| d.used_route.as_deref()), Some("/v1/secrets/whoami"));

        // Text someone reports published: a live roll token in it is revoked (roll-access's
        // leak path); the decoy beside it stays armed, and a token's answer is a normal key's.
        let rule = roll_secrets::access::rule(&project, None, None, &[roll_secrets::Action::Read]);
        let new = roll_access::store::NewGrant { name: "ci deploy".into(), rules: roll_auth::scope::Scope(vec![rule]), ..Default::default() };
        let (live, secret) = access.store.create(&new, roll_auth::GrantKind::Token, "operator", None, None).unwrap();
        let (s2, p2) = (secrets.clone(), project.clone());
        let (report, decoy) = (vec![format!("ROLL_TOKEN={secret}"), value.expose().to_string()], value.expose().to_string());
        let found = tokio::task::spawn_blocking(move || s2.scan_as(&p2, &report, &roll_secrets::Caller::operator(), false, true)).await.unwrap().unwrap();
        assert_eq!(found.iter().map(|f| f.leak.key.as_str()).collect::<Vec<_>>(), ["OLD_DEPLOY_TOKEN"]);
        assert!(access.store.get(&live.id).unwrap().revoked_at.is_some() && access.store.by_secret(&secret).unwrap().is_none(), "the leaked token is revoked");
        let armed = access.store.by_secret(&decoy).unwrap().expect("the decoy is still there");
        assert!(armed.decoy && armed.revoked_at.is_none(), "found is what a decoy is for");
        let health = secrets.project_health(&project, &operator, false).unwrap();
        assert!(!health.iter().any(|f| f.issue == roll_secrets::health::Issue::Leaked), "no one rotates a decoy: {health:?}");

        assert!(call("DELETE", "/secrets/OLD_DEPLOY_TOKEN", None).await.unwrap().status().is_success());
        assert!(access.store.by_secret(value.expose()).unwrap().is_none());
        assert!(access.store.get(&g.id).unwrap().revoked_at.is_some());

        // Another decoy, revoked on roll access's tokens page: roll secrets shows it armed no more.
        let made = call("POST", "/decoys", Some(json!({ "key": "SPARE_DEPLOY_TOKEN", "kind": "rlt" }))).await.unwrap();
        assert_eq!(made.status(), axum::http::StatusCode::CREATED);
        let spare = secrets.reveal(&project, "production", "/", "SPARE_DEPLOY_TOKEN", false, &operator).unwrap();
        let sg = access.store.by_secret(spare.expose()).unwrap().expect("a decoy grant");
        let shown = |s: &Arc<roll_secrets::Secrets>| s.secret(&project, "production", "/", "SPARE_DEPLOY_TOKEN", None, &operator).unwrap().decoy.is_some();
        assert!(shown(&secrets));
        access.store.revoke(&sg.id).unwrap();
        let s2 = secrets.clone();
        tokio::task::spawn_blocking(move || s2.sweep().unwrap()).await.unwrap();
        assert!(!shown(&secrets), "ended with its token");
        let audit = secrets.audit(&project, roll_secrets::AuditFilter::default(), &operator).unwrap();
        assert!(audit.iter().any(|a| a.action == "secrets.alert.decoy_ended" && a.summary.contains("SPARE_DEPLOY_TOKEN")), "{audit:?}");
    }

    /// A frozen folder stops roll's own readers, which do everything in-process: a service's
    /// deploy (`ForApps`) and a check or sandbox (`ForCode`, untrusted) both get 423 `frozen`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_frozen_folder_stops_services_checks_and_sandboxes() {
        use apps_control::integrations::SecretSource;
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: Default::default(),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: None,
            people: None,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: None,
            gateways: None,
        };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
        let post = |method: &str, path: &str, body: Json| {
            axum::http::Request::builder().method(method).uri(format!("/v1/secrets/projects/{project}/environments/staging{path}")).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap()
        };
        let set = roll_secrets::router(secrets.clone()).oneshot(post("PUT", "/secrets/STRIPE_KEY", json!({ "value": "sk_test_fake_staging" }))).await.unwrap();
        assert!(set.status().is_success());
        let cut = roll_secrets::router(secrets.clone()).oneshot(post("POST", "/reach/cut-off?path=/", json!({ "why": "fake incident", "tokens": false, "freeze": true }))).await.unwrap();
        assert!(cut.status().is_success(), "{}", cut.status());
        let frozen = |e: anyhow::Error| matches!(e.downcast_ref::<roll_secrets::Error>(), Some(roll_secrets::Error::Frozen(_)));
        let apps = super::ForApps::default();
        apps.set(secrets.clone(), ws.clone());
        assert!(frozen(apps.resolve(&project, "staging", "svc_web").await.unwrap_err()), "a service's deploy");
        let code = super::ForCode::default();
        code.set(secrets.clone(), ws);
        assert!(frozen(code.resolve(project.clone(), "staging", "check:acme/web", None).await.unwrap_err()), "a check or a sandbox");
    }

    /// An incident's cut-off revokes through roll-access's own bulk revoke: every token that
    /// reaches the folder, 500 a call (one write each, all or none), each with why; none other.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cut_off_revokes_tokens_through_roll_access_500_at_a_time() {
        use tower::ServiceExt;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let access = roll_access::Access::open(&code_sql::Target::Sqlite(dir.path().join("access.db")), Default::default(), Default::default(), Default::default()).unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: Default::default(),
            syncs: Default::default(),
            open: true,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: Some(access.clone() as Arc<dyn roll_auth::Grants>),
            people: None,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: Some(Arc::new(super::Workloads(access.clone()))),
            gateways: None,
        };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws, opts).unwrap());
        let token = |env: &str, n: usize| {
            let rule = roll_secrets::access::rule(&project, Some(vec![env.into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]);
            let new = roll_access::store::NewGrant { name: format!("fake-{env}-{n}"), rules: roll_auth::scope::Scope(vec![rule]), ..Default::default() };
            access.store.create(&new, roll_auth::GrantKind::Token, "operator", None, None).unwrap().0.id
        };
        let reaching: Vec<String> = (0..501).map(|n| token("production", n)).collect();
        let other = token("staging", 0);
        let cut = axum::http::Request::post(format!("/v1/secrets/projects/{project}/environments/production/reach/cut-off?path=/"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({ "why": "incident 9: a fake leak" }).to_string()))
            .unwrap();
        let resp = roll_secrets::router(secrets).oneshot(cut).await.unwrap();
        assert!(resp.status().is_success(), "{}", resp.status());
        let r: Json = serde_json::from_slice(&http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes()).unwrap();
        assert_eq!((r["tokens"].as_array().unwrap().len(), r["batches"].as_u64(), r["failed"].clone()), (501, Some(2), json!([])));
        for id in [&reaching[0], &reaching[500]] {
            let g = access.store.get(id).unwrap();
            assert!(g.revoked_at.is_some() && g.revoked_why.as_deref().is_some_and(|w| w.contains("incident 9")), "{g:?}");
        }
        assert!(access.store.get(&other).unwrap().revoked_at.is_none(), "a token that doesn't reach it stays");
    }

    /// A sandbox gets a project's environment only as far as whoever creates it may reveal it in
    /// roll secrets: managing the code owner isn't enough, and the audit row names them. Neither a
    /// sandbox nor a check gets a new project's production.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sandbox_gets_an_environment_only_for_someone_who_may_reveal_it() {
        use code_control::SecretEnv;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Repo, "acme/api", 0.0, 0.0).unwrap();
        let secrets = bare_secrets(dir.path(), ws.clone(), None);
        as_operator(&secrets, "PUT", &format!("/v1/secrets/projects/{project}/environments/development/secrets/DB_URL"), json!({ "value": "postgres://dev" })).await;
        let code = super::ForCode::default();
        code.set(secrets.clone(), ws);
        let grant = |id: &str, on: &str| {
            let rule = roll_auth::scope::Rule { product: "secrets".into(), resources: roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Project { project: on.into() }]), environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: std::collections::BTreeMap::from([(roll_auth::scope::Action::Reveal, roll_auth::scope::Effect::Allow)]) };
            roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: id.into(), name: id.into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(roll_auth::scope::Scope(vec![rule])) }
        };
        let refused = |r: anyhow::Result<code_control::Revealed>| r.err().and_then(|e| e.downcast::<code_control::Refused>().ok()).map(|r| r.0);
        // A token with code manage but no reveal here, and a code owner token (no one to roll
        // secrets): refused, and nothing read.
        let other = grant("tok_other", "prj_other");
        let asker = code_control::Asker { operator: true, user: None, grant: Some(&other), mcp: false };
        assert!(refused(code.for_owner("acme", "shop", "development", "sandbox:sbx_1", asker).await).is_some_and(|m| m.contains("may not reveal development")));
        assert!(refused(code.for_owner("acme", "shop", "development", "sandbox:sbx_1", code_control::Asker::default()).await).is_some());
        // A token that may reveal it, and the operator: the values, and who copied them.
        let mine = grant("tok_mine", &project);
        let got = code.for_owner("acme", "shop", "development", "sandbox:sbx_2", code_control::Asker { operator: true, user: None, grant: Some(&mine), mcp: false }).await.unwrap();
        assert_eq!((got.by.as_str(), got.values), ("token:tok_mine", vec![("DB_URL".to_string(), "postgres://dev".to_string())]));
        let got = code.for_owner("acme", "shop", "development", "sandbox:sbx_3", code_control::Asker { operator: true, user: None, grant: None, mcp: false }).await.unwrap();
        assert_eq!(got.by, "operator");
        // Never production as a project starts (protected, nobody set it so), not even the
        // operator's copy, and not for a check naming it.
        let protected = |e: Option<anyhow::Error>| e.is_some_and(|e| e.to_string().contains("production is protected"));
        assert!(protected(code.for_owner("acme", "shop", "production", "sandbox:sbx_4", code_control::Asker { operator: true, user: None, grant: None, mcp: false }).await.err()));
        assert!(protected(code.resolve(project.clone(), "production", "check:acme/api#deploy", None).await.err()));
        let audit = secrets.audit(&project, roll_secrets::AuditFilter::default(), &roll_secrets::Caller::operator()).unwrap();
        // The read is the person's or token's own, for the sandbox.
        let reads: Vec<(&str, &str)> = audit.iter().filter(|a| a.summary.contains("sandbox:")).map(|a| (a.actor.as_str(), a.summary.as_str())).collect();
        assert!(reads.contains(&("token:tok_mine", "resolved 1 value for sandbox:sbx_2 for token:tok_mine")), "{reads:?}");
        assert!(reads.contains(&("operator", "resolved 1 value for sandbox:sbx_3 for operator")), "{reads:?}");
        assert!(!reads.iter().any(|(_, s)| s.contains("sbx_1")), "a refused copy read nothing: {reads:?}");
    }

    /// Every `usr_…` is an admin who can sign in.
    struct Admins;

    impl roll_secrets::People for Admins {
        fn person(&self, user: &str) -> Result<Option<roll_secrets::Person>, String> {
            Ok(user.starts_with("usr_").then_some(roll_secrets::Person { admin: true, code_owner: None }))
        }
    }

    /// roll secrets with no outside services, on `ws`, in `dir`, knowing `people`.
    fn bare_secrets(dir: &std::path::Path, ws: Arc<roll_workspace::Workspace>, people: Option<Arc<dyn roll_secrets::People>>) -> Arc<roll_secrets::Secrets> {
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("secrets.db")), "secrets").unwrap();
        let opts = roll_secrets::Options {
            keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()),
            key_source: roll_secrets::KeySource::Env,
            links: Default::default(),
            syncs: Default::default(),
            open: false,
            trust_forwarded_for: false,
            web_url: None,
            deliver: None,
            grants: None,
            people,
            kms: None,
            sts: None,
            outside: None,
            directory: None,
            github: None,
            clouds: None,
            workloads: None,
            gateways: None,
        };
        Arc::new(roll_secrets::Secrets::new(db, ws, opts).unwrap())
    }

    /// A request of the operator's to roll secrets' own routes, which must succeed.
    async fn as_operator(secrets: &Arc<roll_secrets::Secrets>, method: &str, path: &str, body: Json) {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        let r = roll_secrets::router(secrets.clone()).oneshot(req).await.unwrap();
        assert!(r.status().is_success(), "{method} {path}: {}", r.status());
    }

    /// Two fleet nodes in process (`roll_cluster`, one Memory backend): a request with `sent`'s
    /// extensions forwarded from `a` to `b` arrives with what `b`'s handler sees behind
    /// `accept_forwarded` (rolld's outermost layer), plus the person `b`'s gate signs in from the
    /// forwarded cookie. Also the owner's answer to a forged hop mark.
    struct Fleet {
        a: Arc<roll_cluster::Cluster>,
        b: Arc<roll_cluster::Cluster>,
        url: String,
        seen: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<axum::http::Extensions>>,
    }

    impl Fleet {
        const SECRET: &'static [u8] = b"0123456789abcdef0123456789abcdef";

        async fn start() -> Fleet {
            let store = roll_cluster::MemoryStore::new();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let join = |id: &'static str, url: String| {
                let store = store.clone();
                tokio::task::spawn_blocking(move || roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::new(store)), roll_cluster::ClusterConfig::for_tests(id, url, Fleet::SECRET)).unwrap())
            };
            let b = join("b", url.clone()).await.unwrap();
            let a = join("a", "http://127.0.0.1:9".into()).await.unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let app = axum::Router::new()
                .route(
                    "/v1/code/repos/acme/api",
                    axum::routing::any(move |req: axum::extract::Request| {
                        let _ = tx.send(req.extensions().clone());
                        async { "ok" }
                    }),
                )
                .layer(axum::middleware::from_fn_with_state(b.clone(), roll_cluster::accept_forwarded));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            Fleet { a, b, url, seen: tokio::sync::Mutex::new(rx) }
        }

        async fn hop(&self, sent: &axum::http::Extensions, person: &roll_auth::SignedIn) -> axum::http::Extensions {
            let mut req = axum::http::Request::post("/v1/code/repos/acme/api").body(axum::body::Body::empty()).unwrap();
            *req.extensions_mut() = sent.clone();
            req.extensions_mut().remove::<roll_auth::SignedIn>();
            let r = self.a.forward(&self.b.node(), req, 0).await;
            assert_eq!(r.status(), 200);
            let mut got = self.seen.lock().await.recv().await.unwrap();
            assert_eq!(got.get::<roll_cluster::Forwarded>().map(|f| f.node.as_str()), Some("a"), "it hopped");
            assert!(got.get::<roll_auth::mcp::McpCall>().is_none(), "no McpCall crosses");
            got.insert(person.clone());
            got
        }

        /// The owner's answer to a hop whose mark nobody signed: added to a signed hop, or sent alone.
        async fn forged(&self, mark: &str) -> u16 {
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let path = "/v1/code/repos/acme/api";
            let mut signed = self.a.sign(&axum::http::Method::POST, path);
            signed.insert("x-roll-code-mcp", mark.parse().unwrap());
            let added = http.post(format!("{}{path}", self.url)).headers(signed).send().await.unwrap().status().as_u16();
            let alone = http.post(format!("{}{path}", self.url)).header("x-roll-code-mcp", mark).send().await.unwrap().status().as_u16();
            assert_eq!(added, alone);
            added
        }
    }

    /// A call through roll's MCP server into roll code or roll search
    /// (`roll_auth::mcp::through_mcp_server`: roll-mcp's `McpCall`, or, on the owner a fleet's
    /// forward reaches, the hop's signed mark as `McpHop` or `AgentCall`) never uses a person's
    /// approved reveal, as secrets' own routes don't (docs/secrets.md, "Approved reveals"). Where
    /// production asks for approved reveals, an admin's look approval isn't spent by her agent
    /// enabling a runner's production secrets, nor her lasting approval by its binding a search
    /// repository's reference to production, on the node that took the call or on the owner it's
    /// forwarded to (her session's call included): all are refused, the approvals stay unspent, and
    /// her own calls (forwarded too) then use them. A hop mark nobody signed is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_through_roll_mcp_never_spends_a_persons_approval_in_code_or_search() {
        use code_control::SecretEnv;
        use search_control::secret_refs::ResourceSecrets;
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Repo, "acme/api", 0.0, 0.0).unwrap();
        ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Search, "srch_logs", 0.0, 0.0).unwrap();
        let secrets = bare_secrets(dir.path(), ws.clone(), Some(Arc::new(Admins)));
        let production = format!("/v1/secrets/projects/{project}/environments/production");
        as_operator(&secrets, "PUT", &format!("{production}/secrets/DB_URL"), json!({ "value": "fake-production-url" })).await;
        as_operator(&secrets, "PUT", &format!("{production}/policy"), json!({ "protected": true, "approvals": 0, "reveal_approval": true })).await;
        let person = |id: &str| roll_auth::SignedIn { user: id.into(), handle: id.into(), admin: true, code_owner: None, fresh_until: 0, session: format!("ses_{id}") };
        let (ada, bob) = (person("usr_ada"), person("usr_bob"));
        let caller = |u: &roll_auth::SignedIn| secrets.caller_of(false, Some(u), None).unwrap();
        // Ada asks (`look` or `lasting`), Bob approves: the request's id.
        let approved = |asked: Json| {
            let (secrets, project, ada, bob) = (secrets.clone(), project.clone(), caller(&ada), caller(&bob));
            let new: roll_secrets::reveal_requests::NewRevealRequest = serde_json::from_value(asked).unwrap();
            let r = secrets.open_reveal_request(&project, "production", new, &ada).unwrap();
            let decided = secrets.decide_reveal_request(&project, "production", &r.id, true, serde_json::from_value(json!({})).unwrap(), &bob).unwrap();
            assert_eq!(decided.state, "approved");
            r.id
        };
        let state = |id: &str| secrets.reveal_request(&project, "production", id, &caller(&ada)).unwrap().state;
        // Ada's own request, and her agent's: roll MCP's call on her session.
        let mut hers = axum::http::Extensions::new();
        hers.insert(ada.clone());
        let mut agents = hers.clone();
        agents.insert(roll_auth::mcp::McpCall { tool: "code_enable_runner".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
        // Forwarded to the repo's or cluster's owner on a fleet: her agent's call on her session
        // (no `AgentCall`: a session is a person to the gate), and a call the gate decided as an
        // agent's; her own call arrives unmarked.
        let fleet = Fleet::start().await;
        let sessions_hop = fleet.hop(&agents, &ada).await;
        assert!(sessions_hop.get::<roll_auth::mcp::McpHop>().is_some());
        let mut decided = agents.clone();
        decided.insert(roll_auth::AgentCall);
        let agents_hop = fleet.hop(&decided, &ada).await;
        assert!(agents_hop.get::<roll_auth::AgentCall>().is_some());
        let hers_hop = fleet.hop(&hers, &ada).await;
        assert!(!roll_auth::mcp::through_mcp_server(&hers_hop), "unmarked stays unmarked");
        for mark in ["mcp", "agent"] {
            assert_eq!(fleet.forged(mark).await, 401, "a hop mark nobody signed");
        }
        let no_spend = |e: &str| assert!(e.contains("never uses one") && !e.contains("fake-production-url"), "{e}");

        // roll code: enabling a runner's production secrets reveals production as whoever asks.
        let code = super::ForCode::default();
        code.set(secrets.clone(), ws.clone());
        let look = approved(json!({ "reason": "the runner deploys production" }));
        for ext in [&agents, &sessions_hop, &agents_hop] {
            let asker = code_control::SecretsAsker::of(ext);
            assert!(asker.mcp);
            match code.enable_for_runner("acme/api", "production", &asker).await {
                Err(code_control::Error::ApprovalRequired(a)) => no_spend(&a.why),
                other => panic!("an agent's call spent or skipped her approval: {:?}", other.map_err(|e| e.to_string())),
            }
            assert_eq!(state(&look), "approved", "unspent");
        }
        let asker = code_control::SecretsAsker::of(&hers_hop);
        assert!(!asker.mcp);
        assert_eq!(code.enable_for_runner("acme/api", "production", &asker).await.map_err(|e| e.to_string()).unwrap(), "usr_ada");
        assert_eq!(state(&look), "used");

        // roll search: a snapshot repository's reference to production is lasting access, bound to
        // whoever writes it.
        let search = super::ForSearch(secrets.clone());
        let holder = search_control::secret_refs::Holder { id: "srch_logs".into(), copy: false, maker: String::new() };
        let reference = "roll://production/DB_URL";
        let lasting = match secrets.bind_ref(&roll_secrets::ResourceRef::new(roll_workspace::Kind::Search, "srch_logs"), reference, &caller(&ada)) {
            Err(roll_secrets::Refusal::Failed(roll_secrets::Error::LastingApprovalRequired(_, ask))) => serde_json::to_value(&ask.lasting).unwrap(),
            other => panic!("binding production waits on a lasting approval: {:?}", other.map(|m| m.to_string())),
        };
        // Refused to Ada herself, roll search answers what she asks with, as roll secrets would.
        let refused = search.may_write(&search_control::secret_refs::Who::of(&hers), &holder, reference).await.unwrap_err();
        let answer = axum::response::IntoResponse::into_response(search_control::control::ControlError::from(refused.about(reference)));
        assert_eq!(answer.status(), 403);
        let body: Json = serde_json::from_slice(&axum::body::to_bytes(answer.into_body(), 1 << 20).await.unwrap()).unwrap();
        assert_eq!((&body["code"], &body["lasting"], &body["project"]), (&json!("lasting_approval_required"), &lasting, &json!(project)), "{body}");
        assert!(body["error"].as_str().unwrap().starts_with(reference), "{body}");
        let kept = approved(json!({ "kind": "lasting", "lasting": lasting, "reason": "the logs cluster's snapshots" }));
        for ext in [&agents, &sessions_hop, &agents_hop] {
            match search.may_write(&search_control::secret_refs::Who::of(ext), &holder, reference).await {
                Err(search_control::secret_refs::Refused::ApprovalRequired(a)) => no_spend(&a.why),
                other => panic!("an agent's call spent or skipped her approval: {other:?}"),
            }
            assert_eq!(state(&kept), "approved", "unspent");
        }
        assert_eq!(search.may_write(&search_control::secret_refs::Who::of(&hers_hop), &holder, reference).await.unwrap(), "usr_ada");
        assert_eq!(state(&kept), "used");
    }

    /// An instance's token from roll's issuer goes only to a service its project stands for, in an
    /// environment roll secrets has, and never to an untrusted preview (a fork's code).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_service_gets_an_issuer_token_only_from_a_project_that_stands_for_it() {
        use apps_control::integrations::SecretSource;
        use tower::ServiceExt;
        struct Nobody;
        impl roll_workspace::Owners for Nobody {
            fn trusts(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
                false
            }
            fn owns(&self, _: &str, _: roll_workspace::Kind, _: &str) -> bool {
                false
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        ws.set_owners(Arc::new(Nobody));
        let (operators, adas) = (ws.create("", "shop", "", None).unwrap().id, ws.create("usr_ada", "mine", "", None).unwrap().id);
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let clouds = roll_secrets::clouds::Clouds { issuer: "https://roll.example/v1/secrets/oidc".into(), tokens: Arc::new(super::clouds::RollClouds::new()) };
        let opts = roll_secrets::Options { keyring: Ok(roll_secrets::Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, github: None, clouds: Some(clouds), workloads: None, directory: None, gateways: None };
        let secrets = Arc::new(roll_secrets::Secrets::new(db, ws.clone(), opts).unwrap());
        let apps = super::ForApps::default();
        apps.set(secrets.clone(), ws.clone());
        let ttl = std::time::Duration::from_secs(900);
        let token = apps.issue(&operators, "svc_web", "production", "sts.amazonaws.com", ttl).await.unwrap().expect("a token");
        use base64::Engine as _;
        let claims: Json = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!((&claims["sub"], &claims["environment"], &claims["aud"]), (&json!(format!("roll-apps:{operators}:svc_web:production")), &json!("production"), &json!("sts.amazonaws.com")), "{claims}");
        // A person's project stands only for their own services.
        assert!(apps.issue(&adas, "svc_theirs", "production", "sts.amazonaws.com", ttl).await.is_err());
        // Previews: a fork's (untrusted) gets no token, a vetted one does, under its own slug; an
        // environment roll secrets doesn't have gets none either.
        for (slug, trusted) in [("pv-fork", false), ("pv-vetted", true)] {
            let new = axum::http::Request::post(format!("/v1/secrets/projects/{operators}/environments")).header("content-type", "application/json").body(axum::body::Body::from(json!({ "slug": slug, "base": "production", "trusted": trusted }).to_string())).unwrap();
            assert!(roll_secrets::router(secrets.clone()).oneshot(new).await.unwrap().status().is_success());
        }
        let refused = apps.issue(&operators, "svc_web", "pv-fork", "sts.amazonaws.com", ttl).await.unwrap_err();
        assert!(refused.to_string().contains("untrusted preview"), "{refused}");
        let token = apps.issue(&operators, "svc_web", "pv-vetted", "sts.amazonaws.com", ttl).await.unwrap().expect("a vetted preview's token");
        let claims: Json = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!((claims["sub"].clone(), claims["environment"].clone()), (json!(format!("roll-apps:{operators}:svc_web:pv-vetted")), json!("pv-vetted")));
        assert!(apps.issue(&operators, "svc_web", "nowhere", "sts.amazonaws.com", ttl).await.is_err());
        // A preview's own service (roll previews' `roll.toml` services, `PreviewIssuer`): a subject
        // of its own in the preview's environment, for a repo the project stands for; a fork's
        // preview gets none.
        use roll_previews::ports::Issuer as _;
        let previews = crate::previews::PreviewIssuer { secrets: secrets.clone(), workspace: ws };
        let token = previews.issue(&operators, "acme/web", "pv_vetted", "web", "sts.amazonaws.com", ttl).await.unwrap().expect("a vetted preview's service's token");
        let claims: Json = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!((claims["sub"].clone(), claims["environment"].clone(), claims["preview"].clone()), (json!(format!("roll-previews:{operators}:pv_vetted:web")), json!("pv-vetted"), json!(true)));
        let refused = previews.issue(&operators, "acme/web", "pv_fork", "web", "sts.amazonaws.com", ttl).await.unwrap_err();
        assert!(refused.to_string().contains("untrusted preview"), "{refused}");
        assert!(previews.issue(&adas, "acme/web", "pv_vetted", "web", "sts.amazonaws.com", ttl).await.is_err(), "a person's project stands only for its own repos");
    }

    /// A customer's key wraps a project's data key: Encrypt and Decrypt name the key and carry the
    /// project in the encryption context, in the key's own region; a refusal is KMS's code.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_customer_key_wraps_with_the_project_as_its_context() {
        use base64::Engine as _;
        use roll_secrets::kms::ProjectKms;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let seen: Arc<Mutex<Vec<(String, String, Json)>>> = Default::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |headers: HeaderMap, body: axum::body::Bytes| {
            let s = s.clone();
            async move {
                let req: Json = serde_json::from_slice(&body).unwrap_or_default();
                let target = headers.get("x-amz-target").and_then(|t| t.to_str().ok()).unwrap_or_default().to_string();
                let region = headers.get("authorization").and_then(|a| a.to_str().ok()).and_then(|a| a.split('/').nth(2)).unwrap_or_default().to_string();
                s.lock().unwrap().push((target.clone(), region, req.clone()));
                let ok = req["KeyId"] == "arn:aws:kms:ap-south-1:999999999999:key/c1" && req["EncryptionContext"] == json!({ "roll": "secrets", "project": "prj_a" });
                match (target.as_str(), ok) {
                    ("TrentService.Encrypt", true) => (axum::http::StatusCode::OK, axum::Json(json!({ "KeyId": req["KeyId"], "CiphertextBlob": b64(b"wrapped") }))),
                    ("TrentService.Decrypt", true) if req["CiphertextBlob"] == json!(b64(b"wrapped")) => (axum::http::StatusCode::OK, axum::Json(json!({ "KeyId": req["KeyId"], "Plaintext": b64(b"v1:inner") }))),
                    _ => (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({ "__type": "AccessDeniedException", "message": "no" }))),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let conf = aws_config::SdkConfig::builder()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new("eu-west-1"))
            .endpoint_url(&base)
            .credentials_provider(aws_sdk_kms::config::SharedCredentialsProvider::new(aws_sdk_kms::config::Credentials::new("AKIATEST", "secret", None, None, "test")))
            .build();
        let kms = super::CustomerKms::new(Some(conf));
        let key = "arn:aws:kms:ap-south-1:999999999999:key/c1";
        let ct = kms.encrypt(key, "prj_a", b"v1:inner").unwrap();
        assert_eq!(kms.decrypt(key, "prj_a", &ct).unwrap().as_slice(), b"v1:inner");
        assert_eq!(kms.decrypt(key, "prj_other", &ct).unwrap_err(), "AccessDeniedException", "another project's context");
        let regions: Vec<String> = seen.lock().unwrap().iter().map(|(_, r, _)| r.clone()).collect();
        assert!(regions.iter().all(|r| r == "ap-south-1"), "the key's own region: {regions:?}");
    }

    /// A project's AWS role is assumed with its ExternalId and the session's name and duration;
    /// a refusal is STS's code.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_aws_role_is_assumed_with_the_projects_external_id() {
        use roll_secrets::aws::Sts;
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |body: axum::body::Bytes| {
            let s = s.clone();
            async move {
                let form = String::from_utf8_lossy(&body).to_string();
                s.lock().unwrap().push(form.clone());
                if form.contains("ExternalId=roll-secrets%3Aprj_a") && form.contains("RoleArn=arn%3Aaws%3Aiam%3A%3A123456789012%3Arole%2Froll") {
                    let xml = r#"<AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><AssumeRoleResult><Credentials><AccessKeyId>ASIATEST</AccessKeyId><SecretAccessKey>secret</SecretAccessKey><SessionToken>token</SessionToken><Expiration>2030-01-01T00:00:00Z</Expiration></Credentials><AssumedRoleUser><Arn>arn:aws:sts::123456789012:assumed-role/roll/s</Arn><AssumedRoleId>AROA:s</AssumedRoleId></AssumedRoleUser></AssumeRoleResult></AssumeRoleResponse>"#;
                    (axum::http::StatusCode::OK, [("content-type", "text/xml")], xml.to_string())
                } else {
                    let xml = r#"<ErrorResponse><Error><Type>Sender</Type><Code>AccessDenied</Code><Message>no</Message></Error></ErrorResponse>"#;
                    (axum::http::StatusCode::FORBIDDEN, [("content-type", "text/xml")], xml.to_string())
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let conf = aws_config::SdkConfig::builder()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new("eu-west-1"))
            .endpoint_url(&base)
            .credentials_provider(aws_sdk_sts::config::SharedCredentialsProvider::new(aws_sdk_sts::config::Credentials::new("AKIATEST", "secret", None, None, "test")))
            .build();
        let sts = super::RollSts::new(Some(conf));
        let s = sts.assume("arn:aws:iam::123456789012:role/roll", "roll-secrets:prj_a", "roll-app-web", 1200, Some(r#"{"Version":"2012-10-17"}"#)).unwrap();
        assert_eq!((s.access_key_id.expose(), s.session_token.expose(), s.expires_at), ("ASIATEST", "token", 1_893_456_000_000));
        let form = seen.lock().unwrap()[0].clone();
        assert!(form.contains("RoleSessionName=roll-app-web") && form.contains("DurationSeconds=1200") && form.contains("Policy=%7B%22Version%22%3A%222012-10-17%22%7D"), "{form}");
        assert_eq!(sts.assume("arn:aws:iam::123456789012:role/roll", "roll-secrets:prj_other", "x", 900, None).err().as_deref(), Some("AccessDenied"));
    }

    /// A KMS that decrypts one ciphertext, and only with roll secrets' encryption context.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_deployment_key_comes_from_kms_with_roll_secrets_context() {
        use base64::Engine as _;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let seen: Arc<Mutex<Vec<Json>>> = Default::default();
        let s = seen.clone();
        let app = axum::Router::new().fallback(move |headers: HeaderMap, body: axum::body::Bytes| {
            let s = s.clone();
            async move {
                let req: Json = serde_json::from_slice(&body).unwrap_or_default();
                s.lock().unwrap().push(req.clone());
                let decrypt = headers.get("x-amz-target").is_some_and(|t| t == "TrentService.Decrypt");
                if decrypt && req["EncryptionContext"] == json!({ "roll": "secrets" }) && req["CiphertextBlob"] == json!(b64(b"sealed")) {
                    (axum::http::StatusCode::OK, axum::Json(json!({ "KeyId": "arn:aws:kms:eu-west-1:1:key/k", "Plaintext": b64(b"a-deployment-key-of-32-characters!!") })))
                } else {
                    (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({ "__type": "InvalidCiphertextException", "message": "no" })))
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let conf = aws_config::SdkConfig::builder()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(aws_config::Region::new("eu-west-1"))
            .endpoint_url(&base)
            .credentials_provider(aws_sdk_kms::config::SharedCredentialsProvider::new(aws_sdk_kms::config::Credentials::new("AKIATEST", "secret", None, None, "test")))
            .build();
        use roll_secrets_wrap::Wrapper as _;
        let kms = super::AwsKms(conf);
        let key = kms.unwrap(&b64(b"sealed"), roll_secrets_wrap::DEPLOYMENT_KEY).await.unwrap();
        assert_eq!(key.as_str(), "a-deployment-key-of-32-characters!!");
        assert!(roll_secrets::Keyring::new(&key, None).is_ok());
        let wrong = kms.unwrap(&b64(b"other"), roll_secrets_wrap::DEPLOYMENT_KEY).await.unwrap_err();
        assert_eq!(wrong, "KMS couldn't decrypt the deployment key: InvalidCiphertextException");
    }

    /// What names no credential isn't ended, whatever the kind: it may still work. No product is asked.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_handle_that_names_nothing_ends_nothing() {
        use super::{Api, LinkProvider, Postgres, link_provider};
        let api = Api::default();
        let postgres: Arc<dyn LinkProvider> = Arc::new(Postgres(api.clone(), None, None));
        let kinds = ["bucket", "stream", "sqlite", "mysql", "queue", "search"].map(|k| link_provider(&api, k, None).unwrap());
        for p in kinds.iter().chain([&postgres]) {
            for handle in [Json::Null, json!({}), json!({ "id": "", "username": "", "user": "", "name": "", "role": "", "endpoint": "" }), json!({ "of_a_later_release": "k-1" })] {
                let why = p.revoke("r-1", &handle).unwrap_err().to_string();
                assert!(why.contains("doesn't say which it is") && why.contains("r-1"), "{} {handle}: {why}", p.kind());
            }
        }
    }
}
