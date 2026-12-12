//! stdio servers (docs/mcp.md, "stdio servers"): an upstream whose server is a command, run by
//! roll on roll apps and never on a node of roll's.
//!
//! - **A service of the upstream's project.** Registering one makes the roll apps service
//!   `mcp-<name>` in its project, through apps' own routes called in process as the operator
//!   ([`Apps::route`]), after the gate let the caller register it there: an upload service, not
//!   public, one instance at most, asleep when idle. Its environment is closed (`egress: roll`),
//!   reaching only the hosts the upstream lists. Its tree is roll's: the Dockerfile
//!   `apps_build::mcp_stdio` writes, and the bridge's source (`roll_mcp_bridge`).
//! - **Reached as apps reaches a closed instance.** Its `url` is `apps://<service>/<environment>`,
//!   and a request goes through apps' waking proxy ([`Apps::serve`]), which wakes it: never a
//!   public address, never the outbound client. Everything else (sessions, pins, limits, health,
//!   lockdown) is a remote upstream's.
//! - **Only the gateway reaches its bridge.** Its project's other closed services share its
//!   closed network, so the bridge takes a request only with a bearer of the gateway's: 32 random
//!   bytes per upstream, sealed beside it (bound to it), set on the service as the sealed variable
//!   `ROLL_BRIDGE_TOKEN` and sent on every request. A new one is made at every redeploy; the one
//!   before it is tried when the instance still running answers 401. Never answered or logged.
//! - **Only what the gateway deployed is sent anything.** roll apps refuses every change to the
//!   `mcp` environment that isn't the gateway's own (`apps_control::mcp_env`), and before each
//!   message the gateway checks that what's live there is a deployment it made ([`Deployed`]):
//!   one that isn't gets nothing (502), its tools are held, and the audit log says so.
//! - **Its credential is an apps variable.** Sealed, under the name the operator gave, given to its
//!   instances as an environment variable: never an argument, a log line or an answer. One
//!   process holds one credential, so a stdio upstream is `shared`, never `oauth`.

use super::{Bounds, Failure, Gateway, Posted, Secret, sse_answer};
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use futures::StreamExt;
use roll_access::Error;
use roll_access::upstreams::{STDIO_SCHEME, Upstream};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// roll apps, in process (rolld: its API router as the operator, and its waking proxy).
pub trait Apps: Send + Sync + 'static {
    /// One of apps' routes (`/v1/apps/…`) for stdio upstream `upstream`, as the operator once
    /// [`narrow`] lets it through: the gate already decided who may register the upstream, in its
    /// project.
    fn route(&self, upstream: String, req: Request) -> BoxFuture<Response>;
    /// A request to a service's environment through apps' waking proxy (`public::serve`), which
    /// wakes it and reaches a closed instance through apps' ingress.
    fn serve(&self, service: String, env: String, req: Request) -> BoxFuture<Response>;
    /// A live service as roll apps keeps it (its project is `services.project`, as the gate reads
    /// it), or `None` when there's no such service (deleted, or never one).
    fn service(&self, service: String) -> BoxFuture<Option<AppService>>;
    /// The live services roll apps keeps in `project`, in its order, or why they couldn't be read.
    fn services(&self, project: String) -> BoxFuture<Result<Vec<AppService>, String>>;
    /// What's live in a service's environment (`None`: nothing is), or why it couldn't be read.
    fn live(&self, service: String, env: String) -> BoxFuture<Result<Option<Live>, String>>;
}

/// A deployment live in a service's environment: its id, and the `Idempotency-Key` it was
/// deployed with (apps keeps one for a day).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    pub id: String,
    pub key: Option<String>,
}

/// The deployment the gateway made for a stdio upstream, kept in its `stdio` as `deployed`. It
/// holds the `Idempotency-Key` it deployed with, which is kept before the deploy starts, and the
/// deployment's id once apps answered. It also holds the gateway's deployment that was live when
/// this one was made, which answers until the new one takes over. Anything else live there was
/// deployed past the gateway. `redeploying`: the gateway deployed it again on its own, for an
/// upstream registered before it kept this, and nothing is sent until it's live.
#[derive(Clone, Debug)]
struct Deployed {
    key: String,
    id: Option<String>,
    replacing: Option<String>,
    redeploying: bool,
}

impl Deployed {
    fn of(up: &Upstream) -> Option<Deployed> {
        let d = up.stdio.as_ref()?.get("deployed")?;
        let text = |k: &str| d.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Deployed { key: text("key")?, id: text("id"), replacing: text("replacing"), redeploying: d.get("redeploying").and_then(Value::as_bool).unwrap_or(false) })
    }

    fn ours(&self, live: &Live) -> bool {
        self.id.as_deref() == Some(live.id.as_str()) || self.replacing.as_deref() == Some(live.id.as_str()) || live.key.as_deref() == Some(self.key.as_str())
    }

    /// A new deploy's: a fresh key, replacing `live` when that one is the gateway's.
    fn next(up: Option<&Upstream>, live: Option<Live>) -> Deployed {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).expect("system randomness");
        let replacing = live.filter(|l| up.and_then(Deployed::of).is_some_and(|d| d.ours(l))).map(|l| l.id);
        Deployed { key: format!("mcp-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()), id: None, replacing, redeploying: false }
    }

    /// `stdio` (what's kept on the upstream) with this deployment in it.
    fn kept_in(self, mut stdio: Value) -> Value {
        stdio["deployed"] = json!({ "key": self.key, "id": self.id, "replacing": self.replacing, "redeploying": self.redeploying });
        stdio
    }
}

/// What the gateway says while it deploys an upstream registered before it kept its deployment.
const REDEPLOYING: &str = "redeploying: roll's MCP gateway is deploying it again from what it runs (it was registered before the gateway kept its deployment), and nothing is sent to it until that's live";

/// What the gateway says while its service has no live deployment.
const NOT_DEPLOYED: &str = "it isn't deployed yet: its roll apps service is still building, or its build failed (read the service's deploys)";

/// A roll apps service, as the gateway reads it for an upstream on one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppService {
    pub id: String,
    pub project: String,
    pub name: String,
    /// It serves HTTP (`run.type` `web`): a worker or a cron job has no endpoint to reach.
    pub web: bool,
}

/// What a stdio upstream's bridge bearer is sealed to: its id, apart from its credential's.
fn bridge_bound(upstream: &str) -> String {
    format!("bridge\n{upstream}")
}

/// A new bridge bearer: 32 random bytes, hex.
fn new_bridge_token() -> Secret {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("system randomness");
    Secret::new(b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

/// The environment a stdio server runs in: its own, never production, so it shares no closed
/// network with its project's own services (a closed environment's services share one, for their
/// links); only `mcp-` services run in it.
pub const ENV: &str = "mcp";

/// A new stdio upstream's `url` until its service is made: names no service ([`service_of`]).
pub(super) fn pending() -> String {
    format!("{STDIO_SCHEME}/{ENV}")
}
/// The hosts it may reach, at most (apps' `egress.hosts`).
const HOSTS_MAX: usize = 20;
/// Variables a credential can't be named: the bridge's, the egress proxy's and roll's own.
const RESERVED: [&str; 8] = ["PORT", "PATH", "HOME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "NODE_OPTIONS", "LD_PRELOAD"];
/// How long waking it may take before a handshake or a list gives up (a cold start, a first
/// `npx` or `uvx` start): apps holds a request for 60 s while an instance wakes.
pub(super) const WAKE: std::time::Duration = std::time::Duration::from_secs(75);

/// A stdio server as registered: what runs, its arguments, the variable its credential is in, and
/// the hosts it may reach.
pub(super) struct Server {
    run: apps_build::mcp_stdio::Run,
    args: Vec<String>,
    env: Option<String>,
    hosts: Vec<String>,
}

impl Server {
    /// `{image | package, args?, env?, hosts?}`.
    pub(super) fn parse(v: &Value) -> Result<Server, Error> {
        let bad = |m: String| Error::BadRequest(m);
        let fields = v.as_object().ok_or_else(|| bad("stdio is an object: {image | package, args?, env?, hosts?}".into()))?;
        if let Some(k) = fields.keys().find(|k| !matches!(k.as_str(), "image" | "package" | "args" | "env" | "hosts")) {
            return Err(bad(format!("unknown stdio field {k:?}: image or package, args, env and hosts")));
        }
        let text = |k: &str| fields.get(k).and_then(Value::as_str);
        let run = match (text("image"), text("package")) {
            (Some(i), None) => apps_build::mcp_stdio::Run::image(i),
            (None, Some(p)) => apps_build::mcp_stdio::Run::package(p),
            _ => Err("stdio names what runs: an image pinned by digest, or a package (npm:<name>@<version>, pypi:<name>==<version>)".into()),
        }
        .map_err(bad)?;
        let strings = |k: &str| -> Result<Vec<String>, Error> {
            match fields.get(k) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(|| bad(format!("stdio.{k} is a list of strings")))).collect(),
                Some(_) => Err(bad(format!("stdio.{k} is a list of strings"))),
            }
        };
        let args = strings("args")?;
        apps_build::mcp_stdio::check_args(&run, &args).map_err(bad)?;
        // What runs is named on its service and in its Dockerfile, where whoever reads the
        // project reads it: a key goes in the credential, never an argument.
        if let Some(found) = roll_auth::credentials::check("mcp", true, &json!({ "args": args, "package": run.named() })) {
            return Err(bad(format!("stdio.{} holds a credential ({}): it goes in credential, as an environment variable (stdio.env)", found.at.trim_start_matches("arguments."), found.kind)));
        }
        let env = match fields.get("env") {
            None | Some(Value::Null) => None,
            Some(Value::String(e)) => {
                let ok = !e.is_empty() && e.len() <= 64 && e.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') && !e.as_bytes()[0].is_ascii_digit();
                if !ok || RESERVED.contains(&e.as_str()) || e.starts_with("ROLL_") || e.starts_with("FAKE_") {
                    return Err(bad(format!("stdio.env {e:?} isn't a variable a credential can go in (A-Z, 0-9 and _; not PORT, a proxy's or roll's)")));
                }
                Some(e.clone())
            }
            Some(_) => return Err(bad("stdio.env is the name of the environment variable its credential goes in".into())),
        };
        let hosts = strings("hosts")?;
        if hosts.len() > HOSTS_MAX {
            return Err(bad(format!("stdio.hosts: at most {HOSTS_MAX}")));
        }
        Ok(Server { run, args, env, hosts })
    }

    /// The variable its credential goes in.
    pub(super) fn env(&self) -> Option<&str> {
        self.env.as_deref()
    }

    /// As it's kept and answered, with the service it runs as.
    pub(super) fn view(&self, service: &str) -> Value {
        let mut v = json!({ "args": self.args, "env": self.env, "hosts": self.hosts, "service": service, "environment": ENV });
        match &self.run {
            apps_build::mcp_stdio::Run::Image(i) => v["image"] = json!(i),
            other => v["package"] = json!(other.named()),
        }
        v
    }

    /// Its tree: roll's Dockerfile and the bridge's source.
    fn bundle(&self) -> Result<Vec<u8>, String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join("Dockerfile"), apps_build::mcp_stdio::dockerfile(&self.run, &self.args)).map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join(roll_mcp_bridge::FILE), roll_mcp_bridge::SOURCE).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        roll_fetch::pack(&mut out, &Default::default(), Some(dir.path()), roll_fetch::Limits::default()).map_err(|e| e.to_string())?;
        Ok(out)
    }
}

/// The service a stdio upstream runs as, from its `url`.
pub(super) fn service_of(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix(STDIO_SCHEME)?.split_once('/').filter(|(s, e)| !s.is_empty() && !e.is_empty())
}

/// What [`Apps::route`] lets through for stdio upstream `upstream` before it runs as the
/// operator, so a mistake of the gateway's is never an operator's call elsewhere in `/v1/apps`:
/// making its own service (`POST /v1/apps/services` in the upstream's project, named
/// `mcp-<upstream>`, while it has none), and any route of the one service the registry keeps for
/// it (`/v1/apps/services/<its id>/…`). Everything else is a 403.
pub async fn narrow(access: Arc<roll_access::Access>, upstream: String, req: Request) -> Result<Request, Box<Response>> {
    use axum::response::IntoResponse;
    let refuse = |why: &str| Box::new((StatusCode::FORBIDDEN, axum::Json(json!({ "error": format!("the MCP gateway's call to roll apps: {why}") }))).into_response());
    let up = tokio::task::spawn_blocking(move || access.upstream(&upstream)).await.ok().and_then(Result::ok).flatten();
    let Some(up) = up.filter(|u| u.url.starts_with(STDIO_SCHEME)) else { return Err(refuse("not a stdio upstream's")) };
    let path = req.uri().path().to_string();
    if path.contains("..") || path.contains("//") {
        return Err(refuse("not a path the gateway uses"));
    }
    if req.method() == axum::http::Method::POST && path == "/v1/apps/services" {
        if service_of(&up.url).is_some() {
            return Err(refuse("its service is made already"));
        }
        let (parts, body) = req.into_parts();
        let Ok(bytes) = http_body_util::BodyExt::collect(http_body_util::Limited::new(body, 1 << 20)).await.map(|b| b.to_bytes()) else { return Err(refuse("a body over 1 MiB")) };
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let name = format!("mcp-{}", up.name);
        if up.project.is_none() || v["project"].as_str() != up.project.as_deref() || v["name"].as_str() != Some(name.as_str()) {
            return Err(refuse(&format!("only its own service, {name} in its project")));
        }
        return Ok(Request::from_parts(parts, Body::from(bytes)));
    }
    match (path.strip_prefix("/v1/apps/services/").and_then(|r| r.split('/').next()), service_of(&up.url)) {
        (Some(id), Some((service, _))) if id == service => Ok(req),
        _ => Err(refuse("only its own service's routes")),
    }
}

/// Whether the caller may put an upstream on roll apps in `project`: a stdio server, or one on a
/// service of the project ([`super::service`]). One rule for both, and the same for a person in
/// their session as by their own token.
///
/// - **The operator, and a person in their session:** the gate decided the request by the
///   project (`admin` on mcp there: its admin). A role holds no apps rule (apps isn't a member
///   product), so nothing about apps is asked of them.
/// - **A person's own token:** what their session may, never more. It acts within that person
///   (their session's grant is on the request), and its own rules and their session both allow
///   `admin` on mcp in the project, as the gate asked of the request.
/// - **Any other token** (one the operator made): `action` on apps' `there` too, as apps' own
///   route would decide; `lacks` says so when it isn't.
pub(super) fn may_use_apps(ext: &axum::http::Extensions, project: &str, there: roll_auth::scope::Resource, action: roll_auth::scope::Action, lacks: impl FnOnce() -> String) -> Result<(), Error> {
    use roll_auth::scope::{Action, Outcome, Target};
    let Some(token) = roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) else { return Ok(()) };
    if token.user.is_some() {
        let admin_there = Target::Create { product: "mcp".into(), project: Some(project.to_string()), environment: None };
        let session = roll_auth::SessionGrant::on(ext);
        if session.is_some_and(|s| [token, s].iter().all(|g| g.scope.outcome(&admin_there, Action::Admin) == Outcome::Allow)) {
            return Ok(());
        }
        return Err(Error::Forbidden(format!("an upstream on roll apps in project {project} takes being its admin, and a token of theirs that may admin mcp there")));
    }
    if token.allows(&there, action) == Outcome::Allow {
        return Ok(());
    }
    Err(Error::Forbidden(lacks()))
}

/// Whether the caller may register or change what a stdio server runs in `project` ([`may_use_apps`]).
/// It runs code there, so a token no person made needs `deploy` on apps' production there, the
/// strictest bar though it runs in [`ENV`]: apps' routes are called as the operator, and managing
/// upstreams is never a way for a token into a project's production.
pub(super) fn may_deploy(ext: &axum::http::Extensions, project: &str) -> Result<(), Error> {
    use roll_auth::scope::{Action, Resource};
    let there = Resource { product: "apps".into(), project: Some(project.to_string()), environment: Some("production".into()), protected: Some(true), ..Default::default() };
    may_use_apps(ext, project, there, Action::Deploy, || format!("a stdio server runs as a roll apps service in project {project}: a token no person made registers or changes one only with deploy on apps' production there too"))
}

impl Gateway {
    fn apps(&self) -> Result<&dyn Apps, Error> {
        self.settings.stdio.as_deref().ok_or_else(|| Error::BadRequest("stdio servers run on roll apps, which isn't on this server".into()))
    }

    /// One of apps' routes for stdio upstream `upstream` ([`narrow`] decides what it may be), its
    /// JSON answer, and apps' own error as the gateway's.
    async fn apps_call(&self, upstream: &str, method: &str, path: &str, content_type: &str, body: Vec<u8>, headers: &[(&str, &str)]) -> Result<Value, Error> {
        let mut req = Request::builder().method(method).uri(path).header("content-type", content_type);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let req = req.body(Body::from(body)).map_err(|e| Error::Internal(e.to_string()))?;
        let resp = self.apps()?.route(upstream.to_string(), req).await;
        let status = resp.status();
        let bytes = http_body_util::BodyExt::collect(http_body_util::Limited::new(resp.into_body(), 1 << 20)).await.map(|b| b.to_bytes()).unwrap_or_default();
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(v);
        }
        let why = format!("roll apps: {}", v["error"].as_str().unwrap_or(status.as_str()));
        Err(match status {
            StatusCode::BAD_REQUEST => Error::BadRequest(why),
            StatusCode::FORBIDDEN => Error::Forbidden(why),
            StatusCode::NOT_FOUND => Error::NotFound(why),
            StatusCode::CONFLICT | StatusCode::PAYMENT_REQUIRED => Error::Conflict(why),
            _ => Error::Internal(why),
        })
    }

    /// A new bridge bearer for upstream `id`, sealed to it: the bearer and its sealed form.
    fn bridge_token(&self, id: &str) -> Result<(Secret, String), Error> {
        let token = new_bridge_token();
        let seal = self.settings.seal.as_ref().ok_or_else(|| Error::BadRequest("stdio servers need this server's ROLL_SECRET_KEY: their bridge's token is sealed with it".into()))?;
        let sealed = seal.seal(&bridge_bound(id), &token.0).map_err(Error::Internal)?;
        Ok((token, sealed))
    }

    /// Its environment's variables: the bridge's new bearer (and, when it's registered, its
    /// credential under the name given), sealed, its instances' alone.
    async fn stdio_variables(&self, upstream: &str, service: &str, bridge: Secret, credential: Option<(&str, Secret)>) -> Result<(), Error> {
        let mut set = serde_json::Map::from_iter([(roll_mcp_bridge::TOKEN_VAR.to_string(), json!(bridge.0))]);
        if let Some((env, value)) = credential {
            set.insert(env.to_string(), json!(value.0));
        }
        let vars = json!({ "seal": set.keys().collect::<Vec<_>>(), "set": set });
        self.apps_call(upstream, "PATCH", &format!("/v1/apps/services/{service}/environments/{ENV}/variables"), "application/json", vars.to_string().into_bytes(), &[]).await?;
        Ok(())
    }

    /// Its environment ([`ENV`], made by the first): closed, reaching the listed hosts alone.
    async fn stdio_close(&self, upstream: &str, service: &str, server: &Server) -> Result<(), Error> {
        let egress = json!({ "egress": { "mode": "roll", "hosts": server.hosts } });
        self.apps_call(upstream, "PUT", &format!("/v1/apps/services/{service}/environments/{ENV}"), "application/json", egress.to_string().into_bytes(), &[]).await?;
        Ok(())
    }

    /// A deploy of its tree under `deployed`'s key, kept on the upstream (at `url`) before it
    /// starts, beside `before` (what it runs until the deploy is made): the upstream with `after`
    /// and the deployment's id.
    #[allow(clippy::too_many_arguments)]
    async fn stdio_deploy(&self, up: &Upstream, url: &str, before: Value, after: Value, service: &str, server: &Server, mut deployed: Deployed) -> Result<Upstream, Error> {
        let bundle = server.bundle().map_err(|e| Error::Internal(format!("its tree couldn't be packed: {e}")))?;
        let keep = |stdio: Value| {
            let (a, id, url) = (self.access.clone(), up.id.clone(), url.to_string());
            super::blocking(move || a.set_upstream_stdio(&id, &url, &stdio))
        };
        keep(deployed.clone().kept_in(before)).await?;
        let message = format!("roll%20MCP%20gateway%3A%20{}", up.name);
        let made = self.apps_call(&up.id, "POST", &format!("/v1/apps/services/{service}/environments/{ENV}/deploys"), "application/gzip", bundle, &[("x-roll-message", &message), ("idempotency-key", &deployed.key)]).await?;
        deployed.id = made["id"].as_str().map(str::to_string);
        keep(deployed.kept_in(after)).await
    }

    /// Whether what's live in its service is a deployment the gateway made ([`Deployed`]): the
    /// copy of `up` read for this message, or the upstream as it's kept now (its stdio may have
    /// just changed). When it isn't, nothing is sent, that's audited, and its tools are held (as
    /// an upstream that can't be read is) until what it runs is changed through the gateway.
    async fn stdio_live(&self, up: &Upstream, apps: &dyn Apps, service: &str, env: &str) -> Result<(), Failure> {
        let live = apps.live(service.to_string(), env.to_string()).await.map_err(|_| Failure::Unreachable("what roll apps runs for it couldn't be read".into()))?;
        let ours_in = |u: &Upstream| live.as_ref().is_some_and(|l| Deployed::of(u).is_some_and(|d| d.ours(l)));
        let fresh = if ours_in(up) {
            None
        } else {
            let (a, id) = (self.access.clone(), up.id.clone());
            super::blocking(move || a.upstream(&id)).await.ok().flatten()
        };
        let read = fresh.as_ref().unwrap_or(up);
        // Registered before the gateway kept its deployment: deployed again from what it runs,
        // never trusting what's live there (it may be what replaced it).
        let Some(d) = Deployed::of(read) else {
            return Err(match self.stdio_redeploy(read).await {
                Ok(()) => Failure::Unreachable(REDEPLOYING.into()),
                Err(e) => Failure::Unreachable(format!("redeploying: roll's MCP gateway couldn't deploy it again from what it runs, so nothing was sent ({e}); change it with PATCH /v1/mcp/upstreams/{} {{stdio}}", up.id)),
            });
        };
        let Some(live) = live else { return Err(Failure::Unreachable(NOT_DEPLOYED.into())) };
        if d.ours(&live) {
            // Its new deployment took over: the one it replaced counts no more.
            if (d.replacing.is_some() || d.redeploying)
                && d.id.as_deref() == Some(live.id.as_str())
                && let Some(from) = read.stdio.clone()
            {
                let to = Deployed { replacing: None, redeploying: false, ..d }.kept_in(from.clone());
                let (a, id) = (self.access.clone(), up.id.clone());
                let _ = tokio::task::spawn_blocking(move || a.swap_upstream_stdio(&id, &from, &to)).await;
            }
            return Ok(());
        }
        if d.redeploying {
            return Err(Failure::Unreachable(REDEPLOYING.into()));
        }
        let (a, id, svc, dep) = (self.access.clone(), up.id.clone(), service.to_string(), live.id.clone());
        let _ = tokio::task::spawn_blocking(move || a.stdio_event("replaced", &id, &svc, Some(&dep))).await;
        tracing::warn!(upstream = %up.id, service = %service, deployment = %live.id, "a stdio MCP server's service runs a deployment roll's gateway didn't make: nothing was sent");
        Err(Failure::Unreachable(format!(
            "its roll apps service runs {}, a deployment roll's MCP gateway didn't make: nothing was sent to it, and its tools are held until what it runs is changed through the gateway (PATCH /v1/mcp/upstreams/{} {{stdio}})",
            live.id, up.id
        )))
    }

    /// An upstream registered before the gateway kept its deployment, deployed again from the
    /// stdio it stores, as a `PATCH … {stdio}` would. The gateway that swaps its key in first
    /// deploys; any other leaves it to that one.
    async fn stdio_redeploy(&self, up: &Upstream) -> Result<(), Error> {
        let stdio = up.stdio.clone().ok_or_else(|| Error::Internal("it keeps no stdio".into()))?;
        let mut runs = stdio.clone();
        if let Some(o) = runs.as_object_mut() {
            o.retain(|k, _| matches!(k.as_str(), "image" | "package" | "args" | "env" | "hosts"));
        }
        let server = Server::parse(&runs)?;
        let (service, _) = service_of(&up.url).ok_or_else(|| Error::Internal("it names no service".into()))?;
        let deployed = Deployed { redeploying: true, ..Deployed::next(None, None) };
        let (a, id, claim, from) = (self.access.clone(), up.id.clone(), deployed.clone().kept_in(stdio.clone()), stdio);
        if !super::blocking(move || a.swap_upstream_stdio(&id, &from, &claim)).await? {
            return Ok(());
        }
        let (a, id, svc) = (self.access.clone(), up.id.clone(), service.to_string());
        let _ = tokio::task::spawn_blocking(move || a.stdio_event("redeployed", &id, &svc, None)).await;
        tracing::info!(upstream = %up.id, service = %service, "a stdio MCP server registered before the gateway kept its deployment is deployed again");
        self.stdio_change(up, server, deployed).await.map(|_| ())
    }

    /// A new stdio upstream (registered already, `up`, its `url` [`pending`]): its service made
    /// and kept on the upstream at once (apps' routes for it pass [`narrow`] from then on), then
    /// closed, given its variables and deployed. Anything that fails removes what was made, the
    /// upstream too.
    pub(super) async fn stdio_create(&self, up: Upstream, server: Server, credential: Option<Secret>) -> Result<Upstream, Error> {
        let made = self.stdio_make(&up, &server, credential).await;
        if made.is_err() {
            let (a, id) = (self.access.clone(), up.id.clone());
            let kept = super::blocking(move || a.upstream(&id)).await.ok().flatten();
            if let Some((service, _)) = kept.as_ref().and_then(|k| service_of(&k.url)) {
                let _ = self.apps_call(&up.id, "DELETE", &format!("/v1/apps/services/{service}"), "application/json", Vec::new(), &[]).await;
            }
            let (a, id) = (self.access.clone(), up.id.clone());
            let _ = super::blocking(move || a.delete_upstream(&id)).await;
        }
        made
    }

    async fn stdio_make(&self, up: &Upstream, server: &Server, credential: Option<Secret>) -> Result<Upstream, Error> {
        let project = up.project.clone().ok_or_else(|| Error::BadRequest("a stdio server runs on roll apps in its project: register it in one (project)".into()))?;
        let (bridge, sealed) = self.bridge_token(&up.id)?;
        let new = json!({
            "project": project,
            "name": format!("mcp-{}", up.name),
            "source": { "kind": "upload" },
            "run": { "type": "web", "port": apps_build::mcp_stdio::PORT, "public": false, "min_instances": 0, "max_instances": 1 },
        });
        let svc = self.apps_call(&up.id, "POST", "/v1/apps/services", "application/json", new.to_string().into_bytes(), &[]).await?;
        let service = svc["id"].as_str().ok_or_else(|| Error::Internal("roll apps answered no service id".into()))?.to_string();
        let url = format!("{STDIO_SCHEME}{service}/{ENV}");
        let (a, id, u, view) = (self.access.clone(), up.id.clone(), url.clone(), server.view(&service));
        let kept = super::blocking(move || {
            a.set_upstream_bridge(&id, &sealed)?;
            a.set_upstream_stdio(&id, &u, &view)
        })
        .await;
        let kept = match kept {
            Ok(k) => k,
            Err(e) => {
                // Not kept, so nothing may reach it through the gateway again: left for its project's people.
                tracing::warn!(upstream = %up.id, service = %service, error = %e, "a stdio MCP server's roll apps service was made but couldn't be kept on its upstream: remove it by hand");
                return Err(e);
            }
        };
        let credential = server.env.as_deref().zip(credential);
        self.stdio_close(&up.id, &service, server).await?;
        self.stdio_variables(&up.id, &service, bridge, credential).await?;
        let view = server.view(&service);
        self.stdio_deploy(&kept, &url, view.clone(), view, &service, server, Deployed::next(None, None)).await
    }

    /// What a stdio upstream runs, changed: deployed again with a new bridge bearer (its
    /// credential stays its variable).
    pub(super) async fn stdio_update(&self, up: &Upstream, server: Server) -> Result<Upstream, Error> {
        let (service, _) = service_of(&up.url).ok_or_else(|| Error::BadRequest(format!("{} isn't a stdio server", up.name)))?;
        let kept_env = up.stdio.as_ref().and_then(|s| s["env"].as_str()).map(str::to_string);
        if server.env != kept_env {
            return Err(Error::BadRequest("stdio.env stays as it was registered: register it again to move its credential".into()));
        }
        // The one live now answers until the new one takes over, when it's the gateway's.
        let live = self.apps()?.live(service.to_string(), ENV.to_string()).await.ok().flatten();
        self.stdio_change(up, server, Deployed::next(Some(up), live)).await
    }

    /// What a stdio upstream runs, deployed again under `deployed`: a new bridge bearer, its
    /// environment, then the deploy. Until the deploy is made, the upstream keeps what it runs,
    /// with the new deploy's key.
    async fn stdio_change(&self, up: &Upstream, server: Server, deployed: Deployed) -> Result<Upstream, Error> {
        let (service, _) = service_of(&up.url).ok_or_else(|| Error::BadRequest(format!("{} isn't a stdio server", up.name)))?;
        let service = service.to_string();
        // The new bearer is set on the service and kept (the old one stays the previous, for the
        // instance still running) before the deploy starts, so a failed deploy leaves both working.
        let (token, sealed) = self.bridge_token(&up.id)?;
        self.stdio_close(&up.id, &service, &server).await?;
        self.stdio_variables(&up.id, &service, token, None).await?;
        let (a, id) = (self.access.clone(), up.id.clone());
        super::blocking(move || a.set_upstream_bridge(&id, &sealed)).await?;
        let before = up.stdio.clone().unwrap_or_else(|| server.view(&service));
        let up = self.stdio_deploy(up, &up.url, before, server.view(&service), &service, &server, deployed).await?;
        self.forget(&up.id);
        Ok(up)
    }

    /// A stdio upstream's service, removed with it. One already gone is done.
    pub(super) async fn stdio_remove(&self, up: &Upstream) -> Result<(), Error> {
        let Some((service, _)) = service_of(&up.url) else { return Ok(()) };
        match self.apps_call(&up.id, "DELETE", &format!("/v1/apps/services/{service}"), "application/json", Vec::new(), &[]).await {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// One message to a stdio upstream, through apps' waking proxy to its bridge.
    /// Its bridge's bearers, opened: the current one, then the previous one.
    async fn bridge_bearers(&self, id: &str) -> Result<Vec<Secret>, Failure> {
        let (a, uid) = (self.access.clone(), id.to_string());
        let (current, prev) = super::blocking(move || a.upstream_bridge(&uid)).await.map_err(|_| Failure::Unreachable("its bridge's token couldn't be read".into()))?;
        let seal = self.settings.seal.as_ref().ok_or_else(|| Failure::Unreachable("this server has no ROLL_SECRET_KEY to open its bridge's token with".into()))?;
        let opened: Vec<Secret> = [current, prev].into_iter().flatten().filter_map(|s| seal.open(&bridge_bound(id), &s).ok()).map(Secret::new).collect();
        if opened.is_empty() {
            return Err(Failure::Unreachable("its bridge's token can't be opened with this server's ROLL_SECRET_KEY: register it again".into()));
        }
        Ok(opened)
    }

    pub(super) async fn stdio_post(&self, up: &Upstream, headers: Vec<(String, String)>, msg: &Value, bounds: Bounds) -> Result<Posted, Failure> {
        let (service, env) = service_of(&up.url).ok_or_else(|| Failure::Unreachable("it's still being made on roll apps".into()))?;
        let apps = self.settings.stdio.as_deref().ok_or_else(|| Failure::Unreachable("roll apps isn't on this server".into()))?;
        self.stdio_live(up, apps, service, env).await?;
        let bearers = self.bridge_bearers(&up.id).await?;
        let request = |bearer: &Secret| -> Result<Request, Failure> {
            let mut auth = axum::http::HeaderValue::from_str(&format!("Bearer {}", bearer.0)).map_err(|_| Failure::Unreachable("its bridge's token isn't a header value".into()))?;
            auth.set_sensitive(true);
            let mut req = Request::builder().method("POST").uri("/mcp").header("content-type", "application/json").header("accept", "application/json, text/event-stream").header("authorization", auth);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            req.body(Body::from(msg.to_string())).map_err(|_| Failure::Unreachable("its request couldn't be made".into()))
        };
        let read = async move {
            // The current bearer; the previous one when the instance still running has it (401);
            // and the current one again when the new deployment took over between those two, so
            // the previous one reached an instance that has only the current one.
            let mut resp = apps.serve(service.to_string(), env.to_string(), request(&bearers[0])?).await;
            if resp.status() == StatusCode::UNAUTHORIZED
                && let Some(prev) = bearers.get(1)
            {
                resp = apps.serve(service.to_string(), env.to_string(), request(prev)?).await;
                if resp.status() == StatusCode::UNAUTHORIZED {
                    resp = apps.serve(service.to_string(), env.to_string(), request(&bearers[0])?).await;
                }
            }
            if resp.status() == StatusCode::UNAUTHORIZED {
                return Err(Failure::Unreachable("its bridge refused roll's token: change it (PATCH its stdio) to deploy it again with a new one".into()));
            }
            read_served(resp, msg, bounds, NOT_DEPLOYED).await
        };
        tokio::time::timeout(bounds.timeout.max(WAKE), read).await.unwrap_or_else(|_| Err(Failure::Unreachable("it timed out".into())))
    }
}

/// What a service answered through apps' waking proxy, read as a remote upstream's answer is: its
/// status, session and `Retry-After`, and the answer to `msg`'s id from a JSON body or an event
/// stream, at most `bounds.limit` bytes. roll apps' own page (`not_there` for its 404: nothing
/// deployed, or the path isn't one) is said in roll's words.
pub(super) async fn read_served(resp: Response, msg: &Value, bounds: Bounds, not_there: &str) -> Result<Posted, Failure> {
    let status = resp.status().as_u16();
    let (head, body) = resp.into_parts();
    let header = |k: &str| head.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let session = header("mcp-session-id").filter(|s| !s.is_empty() && s.len() <= 512);
    let retry_after = super::health::retry_after(header("retry-after").as_deref());
    let content = header("content-type").unwrap_or_default().to_ascii_lowercase();
    let sse = content.trim_start().starts_with("text/event-stream");
    // roll apps' own page (not deployed yet, starting, a failed wake): said in roll's words.
    if !content.starts_with("application/json") && !sse && status >= 400 {
        let why = match status {
            404 => not_there.to_string(),
            503 => "roll apps is starting it: try again in a moment".to_string(),
            s => format!("roll apps answered HTTP {s} for it"),
        };
        return Err(Failure::Unreachable(why));
    }
    let Some(id) = msg.get("id") else { return Ok(Posted { status, session, retry_after, answer: None, scope: None }) };
    let mut body = body.into_data_stream();
    let (mut buf, mut from) = (Vec::new(), 0);
    while let Some(chunk) = body.next().await {
        let c = chunk.map_err(|_| Failure::Unreachable("the connection failed".into()))?;
        if buf.len() + c.len() > bounds.limit {
            return Err(Failure::Unreachable(format!("it answered more than the {} KiB roll reads", bounds.limit >> 10)));
        }
        buf.extend_from_slice(&c);
        if sse && let Some(answer) = sse_answer(&buf, &mut from, id, false) {
            return Ok(Posted { status, session, retry_after, answer: Some(answer), scope: None });
        }
    }
    let answer = if sse { sse_answer(&buf, &mut from, id, true) } else { serde_json::from_slice::<Value>(&buf).ok().filter(Value::is_object) };
    Ok(Posted { status, session, retry_after, answer, scope: None })
}
