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

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// roll apps, in process (rolld: its API router as the operator, and its waking proxy).
pub trait Apps: Send + Sync + 'static {
    /// One of apps' routes (`/v1/apps/…`), as the operator: the gate already decided who may
    /// register the upstream, in its project.
    fn route(&self, req: Request) -> BoxFuture<Response>;
    /// A request to a service's environment through apps' waking proxy (`public::serve`), which
    /// wakes it and reaches a closed instance through apps' ingress.
    fn serve(&self, service: String, env: String, req: Request) -> BoxFuture<Response>;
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

/// The environment a stdio server runs in.
pub const ENV: &str = "production";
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

/// Whether the caller may also run code in `project`'s production, as a stdio server is. apps'
/// routes are called as the operator, so a token (a scoped grant, a person's token within their
/// session) registers or changes one only when it also allows `deploy` on apps there: managing
/// upstreams is never a way into a project's production. A person in their own session is the
/// project's admin, as the gate decided (apps isn't a member product: a role holds no apps rule);
/// no grant is the operator.
pub(super) fn may_deploy(ext: &axum::http::Extensions, project: &str) -> Result<(), Error> {
    use roll_auth::scope::{Action, Outcome, Resource};
    let Some(token) = roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) else { return Ok(()) };
    let there = Resource { product: "apps".into(), project: Some(project.to_string()), environment: Some(ENV.into()), protected: Some(true), ..Default::default() };
    if [Some(token), roll_auth::SessionGrant::on(ext)].into_iter().flatten().all(|g| g.allows(&there, Action::Deploy) == Outcome::Allow) {
        return Ok(());
    }
    Err(Error::Forbidden(format!("a stdio server runs as a roll apps service in project {project}: a token registers or changes one only with deploy on apps' production there too (or its admin does, signed in)")))
}

impl Gateway {
    fn apps(&self) -> Result<&dyn Apps, Error> {
        self.settings.stdio.as_deref().ok_or_else(|| Error::BadRequest("stdio servers run on roll apps, which isn't on this server".into()))
    }

    /// One of apps' routes, its JSON answer, and apps' own error as the gateway's.
    async fn apps_call(&self, method: &str, path: &str, content_type: &str, body: Vec<u8>, message: Option<&str>) -> Result<Value, Error> {
        let mut req = Request::builder().method(method).uri(path).header("content-type", content_type);
        if let Some(m) = message {
            req = req.header("x-roll-message", m);
        }
        let req = req.body(Body::from(body)).map_err(|e| Error::Internal(e.to_string()))?;
        let resp = self.apps()?.route(req).await;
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

    /// Its environment's egress (closed, the listed hosts), then a deploy of its tree.
    /// A new bridge bearer for upstream `id`, sealed to it: the bearer and its sealed form.
    fn bridge_token(&self, id: &str) -> Result<(Secret, String), Error> {
        let token = new_bridge_token();
        let seal = self.settings.seal.as_ref().ok_or_else(|| Error::BadRequest("stdio servers need this server's ROLL_SECRET_KEY: their bridge's token is sealed with it".into()))?;
        let sealed = seal.seal(&bridge_bound(id), &token.0).map_err(Error::Internal)?;
        Ok((token, sealed))
    }

    async fn stdio_deploy(&self, service: &str, server: &Server, upstream: &str) -> Result<(), Error> {
        let egress = json!({ "egress": { "mode": "roll", "hosts": server.hosts } });
        self.apps_call("PUT", &format!("/v1/apps/services/{service}/environments/{ENV}"), "application/json", egress.to_string().into_bytes(), None).await?;
        let bundle = server.bundle().map_err(|e| Error::Internal(format!("its tree couldn't be packed: {e}")))?;
        let message = format!("roll%20MCP%20gateway%3A%20{upstream}");
        self.apps_call("POST", &format!("/v1/apps/services/{service}/environments/{ENV}/deploys"), "application/gzip", bundle, Some(&message)).await?;
        Ok(())
    }

    /// A new stdio upstream (registered already, `up`): its service made, closed and deployed,
    /// then kept on the upstream. Anything that fails removes what was made, the upstream too.
    pub(super) async fn stdio_create(&self, up: Upstream, server: Server, credential: Option<Secret>) -> Result<Upstream, Error> {
        let made = match self.bridge_token(&up.id) {
            Ok((token, sealed)) => self.stdio_make(&up, &server, credential, token).await.map(|s| (s, sealed)),
            Err(e) => Err(e),
        };
        let kept = match made {
            Ok((service, sealed)) => {
                let (a, id, url, view) = (self.access.clone(), up.id.clone(), format!("{STDIO_SCHEME}{service}/{ENV}"), server.view(&service));
                match super::blocking(move || {
                    a.set_upstream_bridge(&id, &sealed)?;
                    a.set_upstream_stdio(&id, &url, &view)
                })
                .await
                {
                    Ok(up) => return Ok(up),
                    Err(e) => {
                        let _ = self.apps_call("DELETE", &format!("/v1/apps/services/{service}"), "application/json", Vec::new(), None).await;
                        Err(e)
                    }
                }
            }
            Err(e) => Err(e),
        };
        let (a, id) = (self.access.clone(), up.id.clone());
        let _ = super::blocking(move || a.delete_upstream(&id)).await;
        kept
    }

    async fn stdio_make(&self, up: &Upstream, server: &Server, credential: Option<Secret>, bridge: Secret) -> Result<String, Error> {
        let project = up.project.clone().ok_or_else(|| Error::BadRequest("a stdio server runs on roll apps in its project: register it in one (project)".into()))?;
        let mut new = json!({
            "project": project,
            "name": format!("mcp-{}", up.name),
            "source": { "kind": "upload" },
            "run": { "type": "web", "port": apps_build::mcp_stdio::PORT, "public": false, "min_instances": 0, "max_instances": 1 },
        });
        // Its bridge's bearer, and its credential under the name given: sealed, its instances' alone.
        let mut variables = serde_json::Map::from_iter([(roll_mcp_bridge::TOKEN_VAR.to_string(), json!(bridge.0))]);
        if let (Some(env), Some(value)) = (&server.env, credential) {
            variables.insert(env.clone(), json!(value.0));
        }
        new["sealed"] = json!(variables.keys().collect::<Vec<_>>());
        new["variables"] = Value::Object(variables);
        let svc = self.apps_call("POST", "/v1/apps/services", "application/json", new.to_string().into_bytes(), None).await?;
        let service = svc["id"].as_str().ok_or_else(|| Error::Internal("roll apps answered no service id".into()))?.to_string();
        if let Err(e) = self.stdio_deploy(&service, server, &up.name).await {
            let _ = self.apps_call("DELETE", &format!("/v1/apps/services/{service}"), "application/json", Vec::new(), None).await;
            return Err(e);
        }
        Ok(service)
    }

    /// What a stdio upstream runs, changed: deployed again (its credential stays its variable).
    pub(super) async fn stdio_update(&self, up: &Upstream, server: Server) -> Result<Upstream, Error> {
        let (service, _) = service_of(&up.url).ok_or_else(|| Error::BadRequest(format!("{} isn't a stdio server", up.name)))?;
        let kept_env = up.stdio.as_ref().and_then(|s| s["env"].as_str()).map(str::to_string);
        if server.env != kept_env {
            return Err(Error::BadRequest("stdio.env stays as it was registered: register it again to move its credential".into()));
        }
        let service = service.to_string();
        // A new bearer for what's deployed next: set on the service and kept (the old one stays
        // the previous, for the instance still running) before the deploy starts, so a failed
        // deploy leaves both working.
        let (token, sealed) = self.bridge_token(&up.id)?;
        let vars = json!({ "set": { roll_mcp_bridge::TOKEN_VAR: token.0 }, "seal": [roll_mcp_bridge::TOKEN_VAR] });
        self.apps_call("PATCH", &format!("/v1/apps/services/{service}/environments/{ENV}/variables"), "application/json", vars.to_string().into_bytes(), None).await?;
        let (a, id) = (self.access.clone(), up.id.clone());
        super::blocking(move || a.set_upstream_bridge(&id, &sealed)).await?;
        self.stdio_deploy(&service, &server, &up.name).await?;
        let (a, id, url, view) = (self.access.clone(), up.id.clone(), up.url.clone(), server.view(&service));
        let up = super::blocking(move || a.set_upstream_stdio(&id, &url, &view)).await?;
        self.forget(&up.id);
        Ok(up)
    }

    /// A stdio upstream's service, removed with it. One already gone is done.
    pub(super) async fn stdio_remove(&self, up: &Upstream) -> Result<(), Error> {
        let Some((service, _)) = service_of(&up.url) else { return Ok(()) };
        match self.apps_call("DELETE", &format!("/v1/apps/services/{service}"), "application/json", Vec::new(), None).await {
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
            // The current bearer; the previous one when the instance still running has it (401).
            let mut resp = apps.serve(service.to_string(), env.to_string(), request(&bearers[0])?).await;
            if resp.status() == StatusCode::UNAUTHORIZED
                && let Some(prev) = bearers.get(1)
            {
                resp = apps.serve(service.to_string(), env.to_string(), request(prev)?).await;
            }
            if resp.status() == StatusCode::UNAUTHORIZED {
                return Err(Failure::Unreachable("its bridge refused roll's token: change it (PATCH its stdio) to deploy it again with a new one".into()));
            }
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
                    404 => "it isn't deployed yet: its roll apps service is still building, or its build failed (read the service's deploys)".to_string(),
                    503 => "roll apps is starting it: try again in a moment".to_string(),
                    s => format!("roll apps answered HTTP {s} for it"),
                };
                return Err(Failure::Unreachable(why));
            }
            let Some(id) = msg.get("id") else { return Ok(Posted { status, session, retry_after, answer: None }) };
            let mut body = body.into_data_stream();
            let (mut buf, mut from) = (Vec::new(), 0);
            while let Some(chunk) = body.next().await {
                let c = chunk.map_err(|_| Failure::Unreachable("the connection failed".into()))?;
                if buf.len() + c.len() > bounds.limit {
                    return Err(Failure::Unreachable(format!("it answered more than the {} KiB roll reads", bounds.limit >> 10)));
                }
                buf.extend_from_slice(&c);
                if sse && let Some(answer) = sse_answer(&buf, &mut from, id, false) {
                    return Ok(Posted { status, session, retry_after, answer: Some(answer) });
                }
            }
            let answer = if sse { sse_answer(&buf, &mut from, id, true) } else { serde_json::from_slice::<Value>(&buf).ok().filter(Value::is_object) };
            Ok(Posted { status, session, retry_after, answer })
        };
        tokio::time::timeout(bounds.timeout.max(WAKE), read).await.unwrap_or_else(|_| Err(Failure::Unreachable("it timed out".into())))
    }
}
