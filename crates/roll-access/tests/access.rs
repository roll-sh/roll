//! Scoped tokens end to end in process (docs/permissions.md): rolld's gate with the evaluator in
//! front of `/v1/access`, the workspace and a stand-in for Postgres's routes, on SQLite.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::{delete, get, post};
use http_body_util::BodyExt;
use roll_access::{Access, Config, LetIn, Resolved, Resolver, Resolvers, WorkspaceResolver};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";

/// Postgres's endpoints belong to its projects: `ep_<project>`.
struct Endpoints;

impl Resolver for Endpoints {
    fn resolve(&self, _kind: &str, id: &str) -> Option<Resolved> {
        id.strip_prefix("ep_").map(|p| Resolved { id: p.to_string(), ..Default::default() })
    }
}

/// The workspace, while the flag isn't set: then it can't be read.
struct Away(Arc<dyn Resolver>, Arc<std::sync::atomic::AtomicBool>);

impl Resolver for Away {
    fn projects_of(&self, workspace_kind: &str, r#ref: &str) -> Result<Vec<String>, String> {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) { Err("the database is down".into()) } else { self.0.projects_of(workspace_kind, r#ref) }
    }
}

/// Postgres projects named `prod-…` are production's.
struct PostgresProjects;

impl Resolver for PostgresProjects {
    fn resolve(&self, _kind: &str, id: &str) -> Option<Resolved> {
        id.starts_with("prod-").then(|| Resolved { id: id.to_string(), environment: Some("production".into()), ..Default::default() })
    }
}

/// Every repo's default branch is `main`.
struct DefaultBranch;

impl Resolver for DefaultBranch {
    fn resolve(&self, _kind: &str, _repo: &str) -> Option<Resolved> {
        Some(Resolved { id: "main".into(), ..Default::default() })
    }
}

/// Signed-in people: a cookie `rls_<user>` is that user's session; a user taken out is disabled.
/// The people accounts knows, what they've been mailed (`user: subject`), and its SSO connections.
/// Then: accounts' own lookups fail (its database didn't answer); people's second factors; and
/// whose sessions ended (signed out everywhere).
#[derive(Default)]
struct People(std::sync::Mutex<std::collections::HashMap<String, roll_auth::SignedIn>>, std::sync::Mutex<Vec<String>>, std::sync::Mutex<std::collections::HashMap<String, roll_auth::SsoTrust>>, std::sync::Mutex<std::collections::HashSet<String>>, std::sync::atomic::AtomicBool, std::sync::Mutex<Factors>, std::sync::Mutex<std::collections::HashSet<String>>);

/// People's second factors, as accounts checks them: who has which, the passkey challenges made
/// (id → the binding it was made for, taken once), and the codes used.
#[derive(Default)]
struct Factors {
    has: std::collections::HashMap<String, &'static str>,
    challenges: std::collections::HashMap<String, String>,
    used: std::collections::HashSet<String>,
}

impl People {
    fn add(&self, user: &str, handle: &str) {
        let p = roll_auth::SignedIn { user: user.into(), handle: handle.into(), admin: false, code_owner: None, fresh_until: 0, session: String::new() };
        self.0.lock().unwrap().insert(user.into(), p);
    }
    fn remove(&self, user: &str) {
        self.0.lock().unwrap().remove(user);
    }
    /// An SSO connection `id` for `issuer` with these proven domains (`None`: removed).
    fn sso(&self, id: &str, at: Option<(&str, &[&str])>) {
        let mut all = self.2.lock().unwrap();
        match at {
            Some((issuer, verified)) => all.insert(id.into(), roll_auth::SsoTrust { name: "Okta".into(), issuer: issuer.into(), verified: verified.iter().map(|d| d.to_string()).collect() }),
            None => all.remove(id),
        };
    }
    fn set_admin(&self, user: &str, admin: bool) {
        if let Some(p) = self.0.lock().unwrap().get_mut(user) {
            p.admin = admin;
        }
    }
}

/// A session token shaped as roll-accounts makes them (`rls_` and 64 hex digits) for `user`:
/// what a read region sends home when its replica doesn't know it (`roll_auth::session_shaped`).
fn session_cookie(user: &str) -> String {
    let hex: String = user.bytes().map(|b| format!("{b:02x}")).collect();
    format!("rls_{hex:0<64}")
}

impl roll_auth::Sessions for People {
    fn cookie(&self) -> &str {
        "roll_session"
    }
    fn resolve<'a>(&'a self, token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
        // `rls_<user>`, or a session-shaped token for one (`session_cookie`, as a read region
        // forwards only those home).
        let user = token.strip_prefix("rls_").map(|u| match roll_auth::session_shaped(token) {
            true => self.0.lock().unwrap().keys().find(|k| session_cookie(k) == token).cloned().unwrap_or_default(),
            false => u.to_string(),
        });
        let p = user.filter(|u| !self.6.lock().unwrap().contains(u)).and_then(|u| self.0.lock().unwrap().get(&u).cloned());
        // Fresh as `fresh` says, as the gate resolves it: unless the test made them stale.
        let fresh_until = p.as_ref().map_or(0, |p| if self.3.lock().unwrap().contains(&p.user) { 0 } else { i64::MAX });
        Box::pin(async move { Ok(p.map(|p| roll_auth::Session::Full(roll_auth::SignedIn { session: "ses_1".into(), fresh_until, ..p }))) })
    }
    fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        let p = self.0.lock().unwrap().get(user).cloned();
        Box::pin(async move { Ok(p) })
    }
    fn person_now(&self, user: &str) -> Result<Option<roll_auth::SignedIn>, String> {
        if self.4.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("accounts database: it didn't answer".into());
        }
        Ok(self.0.lock().unwrap().get(user).cloned())
    }
    /// Everyone's address is `<handle>@acme.test`.
    fn person_by_email<'a>(&'a self, email: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        let p = self.0.lock().unwrap().values().find(|p| format!("{}@acme.test", p.handle) == email.to_lowercase()).cloned();
        Box::pin(async move { Ok(p) })
    }
    fn sso_trust<'a>(&'a self, id: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SsoTrust>, String>> {
        let t = self.2.lock().unwrap().get(id).cloned();
        Box::pin(async move { Ok(t) })
    }
    /// Fresh unless the test made the person's sessions stale.
    fn fresh<'a>(&'a self, user: &'a str, _session: &'a str) -> roll_auth::BoxFuture<'a, Result<bool, String>> {
        let stale = self.3.lock().unwrap().contains(user);
        Box::pin(async move { Ok(!stale) })
    }
    fn admins(&self) -> roll_auth::BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(vec!["usr_root".to_string()]) })
    }
    fn fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str) -> roll_auth::BoxFuture<'a, Result<roll_auth::FreshFactor, String>> {
        let mut f = self.5.lock().unwrap();
        let out = match f.has.get(user).copied() {
            Some("passkey") => {
                let id = format!("pkc_{}", f.challenges.len());
                f.challenges.insert(id.clone(), binding.to_string());
                roll_auth::FreshFactor::Passkey(json!({ "id": id, "publicKey": { "challenge": binding } }))
            }
            Some(_) => roll_auth::FreshFactor::Totp,
            None => roll_auth::FreshFactor::None,
        };
        Box::pin(async move { Ok(out) })
    }
    fn check_fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str, proof: &'a roll_auth::FactorProof) -> roll_auth::BoxFuture<'a, Result<Result<roll_auth::Factor, String>, String>> {
        let mut f = self.5.lock().unwrap();
        let out = match (f.has.get(user).copied(), proof) {
            (Some("passkey"), roll_auth::FactorProof::Passkey { id, credential }) => match f.challenges.get(id) {
                Some(b) if b == binding && credential["challenge"] == binding => {
                    f.challenges.remove(id);
                    Ok(roll_auth::Factor::Passkey)
                }
                _ => Err("that passkey request was made for another approval".to_string()),
            },
            (Some("totp"), roll_auth::FactorProof::Totp(code)) if code == "123456" && f.used.insert(format!("{user}:{code}")) => Ok(roll_auth::Factor::Totp),
            _ => Err("refused".to_string()),
        };
        Box::pin(async move { Ok(out) })
    }

    fn tell<'a>(&'a self, user: &'a str, subject: &'a str, _text: &'a str) -> roll_auth::BoxFuture<'a, Result<(), String>> {
        self.1.lock().unwrap().push(format!("{user}: {subject}"));
        Box::pin(async { Ok(()) })
    }
}

/// The workspace's view of people: their handle and `<handle>@acme.test`.
struct Addresses(Arc<People>);

impl roll_workspace::People for Addresses {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let p = self.0.0.lock().unwrap().get(user).cloned()?;
        Some(roll_workspace::Person { email: Some(format!("{}@acme.test", p.handle)), handle: p.handle, admin: p.admin })
    }
}

struct Daemon {
    router: Router,
    access: Arc<Access>,
    people: Arc<People>,
    workspace: Arc<roll_workspace::Workspace>,
    _dir: tempfile::TempDir,
}

/// What the stand-in products saw: the operator's marker and a grant.
fn seen(ext: &axum::http::Extensions) -> Value {
    let approved = roll_auth::Approved::on(ext).map(|a| json!({ "id": &*a.id, "by": a.by.iter().map(|b| &**b).collect::<Vec<_>>(), "until": a.until }));
    json!({ "operator": roll_auth::Operator::on(ext), "grant": roll_auth::Grant::on(ext).map(|g| g.id.to_string()), "approved": approved, "acting": ext.get::<roll_cluster::Acting>().map(|a| a.0.clone()), "decided": ext.get::<roll_cluster::Decided>().map(|d| d.0.clone()), "came_with": ext.get::<roll_auth::TokenSecret>().map(|s| json!({ "hash": &*s.hash, "access": s.access.map(|t| [t.until, t.generation]) })) })
}

/// As roll secrets asks the grant again about what it copies: which environments it may reveal
/// there, and whether it may write here.
async fn copied(ext: axum::http::Extensions, axum::extract::Path((project, env)): axum::extract::Path<(String, String)>) -> axum::Json<Value> {
    use roll_auth::scope::Action::{Reveal, Write};
    let g = roll_auth::Grant::on(&ext).unwrap();
    let may = |env: &str, action| {
        let r = roll_auth::scope::Resource { product: "secrets".into(), id: Some(project.clone()), project: Some(project.clone()), environment: Some(env.into()), path: Some("/".into()), ..Default::default() };
        g.allows(&r, action) == roll_auth::scope::Outcome::Allow
    };
    let reveal: Vec<&str> = ["staging", "development", "production"].into_iter().filter(|e| may(e, Reveal)).collect();
    axum::Json(json!({ "reveal": reveal, "write": may(&env, Write) }))
}

/// A setting that sends into bucket `media`, here and in an account: what the gate says about it.
fn sends(ext: &axum::http::Extensions) -> axum::Json<Value> {
    let may = |id: &str| roll_auth::Reach::on(ext).map(|r| r.allows(id, roll_auth::scope::Action::Admin));
    axum::Json(json!({ "media": may("media"), "acme/media": may("acme/media"), "unheld": roll_auth::Unheld::on(ext) }))
}

fn postgres() -> Router {
    Router::new()
        .route(
            "/v1/projects",
            get(|| async {
                axum::Json(json!([
                    { "id": "pa", "branches": [{ "connection_uri": "postgres://roll:secret@db:5432/main" }] },
                    { "id": "pb", "branches": [{ "connection_uri": "postgres://roll:other@db:5432/main" }] },
                ]))
            })
            .post(|| async { (StatusCode::CREATED, axum::Json(json!({ "id": "pnew", "password": "fresh" }))) }),
        )
        .route("/v1/projects/{id}", delete(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        // What the gate says the caller may do beside the SQL's own action (`roll_auth::Capable`).
        .route("/v1/endpoints/{id}/query", post(|ext: axum::http::Extensions, body: String| async move { axum::Json(json!({ "ran": body, "may": ext.get::<roll_auth::Capable>().map(|c| c.0.clone()).unwrap_or_default() })) }))
        .route("/v1/queues/overview", get(|| async { "{}" }))
        // A vhost's password, as roll queues answers it: only when the gate says it may be seen.
        .route("/v1/queues/vhosts", get(|| async { axum::Json(json!([{ "name": "shop", "id": "vh_shop" }, { "name": "theirs", "id": "vh_theirs" }])) }))
        .route("/v1/queues/vhosts/{vhost}/credentials", post(|ext: axum::http::Extensions| async move { axum::Json(json!({ "may": ext.get::<roll_auth::Capable>().map(|c| c.0.clone()).unwrap_or_default() })) }))
        .route("/v1/unclassified", get(|| async { "{}" }))
        .route("/v1/mcp/upstreams", get(|| async { "[]" }))
        .route("/v1/previews/{id}", get(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/previews/{id}/connect", get(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/previews/{id}/shell/sessions", post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/open", get(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/storage/keys", post(|| async { axum::Json(json!({ "id": "RK1", "secret_access_key": "fresh" })) }))
        .route("/v1/storage/roles/{name}/sessions", post(|| async { axum::Json(json!({ "session_token": "fresh" })) }))
        .route("/v1/storage/api", get(|| async { axum::Json(json!({ "anon_key": "anon-1", "service_key": "service-1" })) }))
        .route("/v1/storage/api/keys/rotate", post(|| async { axum::Json(json!({ "service_key": "service-2" })) }))
        // roll code's: a work item, and its comments (a person's or a bot's).
        .route("/v1/code/work/{id}", axum::routing::patch(|| async { axum::Json(json!({})) }))
        .route("/v1/code/work/{id}/comments", post(|| async { (StatusCode::CREATED, axum::Json(json!({}))) }))
        .route("/v1/tasks/{*rest}", axum::routing::any(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        // roll code's: a command for an owner's machine.
        .route("/v1/code/agents/{owner}/machines/{machine}/commands", post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/code/repos/{owner}/{repo}", axum::routing::patch(|| async { "{}" }))
        .route("/v1/code/repos/{owner}/{repo}/transfer", post(|| async { "{}" }))
        .route("/v1/code/repos/{owner}/{repo}/work", post(|| async { "{}" }))
        .route("/v1/apps/services/{id}/move", post(|| async { "{}" }))
        .route("/v1/apps/services/{id}/transfer", post(|| async { "{}" }))
        .route("/v1/apps/transfers/{tid}/accept", post(|| async { "{}" }))
        .route("/internal/tasks", axum::routing::any(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/git/{owner}/{repo}/git-receive-pack", post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/storage/buckets/{name}", get(|| async { axum::Json(json!({ "name": "logs" })) }))
        .route("/v1/storage/buckets", get(|| async { axum::Json(json!([{ "name": "logs" }, { "name": "media" }])) }))
        .route("/v1/apps/services", post(|| async { axum::Json(json!({ "id": "svc_new" })) }))
        .route("/v1/redis/databases", post(|| async { (StatusCode::CREATED, axum::Json(json!({ "id": "rds_new", "password": "fresh", "redis_url": "redis://default:fresh@rds-new:6379" }))) }))
        .route("/v1/redis/databases/{id}", delete(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }).patch(|| async { "{}" }))
        .route("/v1/apps/plan", post(|| async { axum::Json(json!({ "builder": "node" })) }))
        .route("/v1/storage/iam", post(|| async { "{}" }))
        .route("/v1/storage/buckets/{name}", axum::routing::patch(|ext: axum::http::Extensions| async move { sends(&ext) }))
        // The same, on the node that owns storage.
        .route("/internal/storage/control", axum::routing::any(|ext: axum::http::Extensions| async move { sends(&ext) }))
        .route("/v1/storage/buckets/{name}/url", post(|| async { axum::Json(json!({ "url": "https://s3.test/logs/a.txt" })) }))
        .route("/v1/storage/buckets/{name}/presign", post(|| async { axum::Json(json!({ "url": "https://s3.test/logs/a.txt?X-Amz-Signature=0" })) }))
        .route("/v1/storage/api/auth", axum::routing::put(|| async { axum::Json(json!({ "anon_key": "anon-1", "service_key": "service-1", "auth": { "jwt_issuer": "https://id.test" } })) }))
        // As storage answers with the keys asked for and without, and what the gate told it.
        .route("/v1/storage/cdn/worker", get(|axum::extract::RawQuery(query): axum::extract::RawQuery, ext: axum::http::Extensions| async move {
            let mut vars = json!({ "ROLL_ORIGIN": "https://s3.test" });
            if query.is_some_and(|q| q.contains("secrets=true")) {
                vars["ROLL_CDN_PRESIGN_SECRET"] = json!("sign-1");
                vars["ROLL_CDN_JWT_SECRET"] = json!("sign-2");
            }
            axum::Json(json!({ "vars": vars, "may": ext.get::<roll_auth::Capable>().map(|c| c.0.clone()).unwrap_or_default() }))
        }))
        .route("/v1/apps/projects/{project}/services", post(|| async { axum::Json(json!({ "id": "svc_in" })) }))
        .route("/v1/apps/services/{id}", axum::routing::patch(|| async { axum::Json(json!({ "ok": true })) }))
        .route("/v1/apps/services/{id}/links/{kind}/{ref}", axum::routing::put(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/apps/services/{id}/environments/{env}", axum::routing::put(|| async { axum::Json(json!({ "ok": true })) }))
        .route("/v1/apps/services/{id}/environments/{env}/redeploy", post(|| async { axum::Json(json!({ "ok": true })) }))
        .route("/v1/apps/services/{id}/environments/{env}/volume/backups/{bid}/restore", post(|| async { axum::Json(json!({ "ok": true })) }))
        .route("/v1/apps/services/{id}/environments/{env}/domains/{host}/configure", post(|| async { axum::Json(json!({ "status": "active" })) }))
        .route("/v1/search/clusters/{id}/indices/{index}/search", post(|| async { axum::Json(json!({ "hits": [] })) }))
        .route("/v1/search/clusters/{id}/connectors/roll-postgres", post(|| async { (StatusCode::CREATED, axum::Json(json!({ "id": "pg-1" }))) }))
        .route("/v1/search/clusters/{id}/esql", post(|ext: axum::http::Extensions| async move { axum::Json(json!({ "index_scope": roll_auth::IndexScope::on(&ext).map(|s| s.0.clone()) })) }))
        .route("/v1/search/clusters/{id}/judgments", get(|ext: axum::http::Extensions| async move { axum::Json(json!({ "index_scope": roll_auth::IndexScope::on(&ext).map(|s| s.0.clone()) })) }))
        .route("/v1/search/clusters/{id}/judgments/{name}", get(|| async { "{}" }).put(|| async { "{}" }))
        // Search's evaluate reads a judgment list's index beside the one it evaluates.
        .route("/v1/search/clusters/{id}/indices/{index}/evaluate", post(|ext: axum::http::Extensions| async move { axum::Json(json!({ "list": roll_auth::OtherIndex::reaches(&ext, "roll-judgments-q", roll_auth::scope::Action::Read) })) }))
        .route(
            "/v1/search/clusters",
            post(|| async { axum::Json(json!({ "id": "cl_new", "password": "fresh" })) })
                // Every cluster the stand-in knows: the gate keeps what the caller's grant reaches.
                .get(|| async { axum::Json(json!(["cl_home", "cl_foreign", "cl_bobs", "cl_other"].map(|id| json!({ "id": id, "password": format!("pw-{id}") })))) }),
        )
        .route("/v1/search/clusters/{id}", get(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }).delete(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/search/clusters/{id}/branches", post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        // What roll secrets would answer the caller inside, for a password stored in a secret: the
        // grant handed over, on the folder the body names and on two it doesn't.
        .route(
            "/v1/search/clusters/{id}/password",
            post(|ext: axum::http::Extensions, body: axum::body::Bytes| async move {
                let reveal = ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Reveal));
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let Some(project) = body["secret"]["project"].as_str().map(String::from) else { return axum::Json(json!({ "reveal": reveal })) };
                let g = roll_auth::Grant::on(&ext).unwrap();
                // As roll secrets asks: a write of the one key the body names, a read of the folder.
                let key = body["secret"]["key"].as_str().map(String::from);
                let at = |env: &str, path: &str, action: roll_auth::scope::Action| {
                    let key = (action == roll_auth::scope::Action::Write).then(|| key.clone()).flatten();
                    let r = roll_auth::scope::Resource { product: "secrets".into(), id: Some(project.clone()), project: Some(project.clone()), environment: Some(env.into()), path: Some(path.into()), key, ..Default::default() };
                    g.allows(&r, action) == roll_auth::scope::Outcome::Allow
                };
                use roll_auth::scope::Action::{Read, Write};
                // And another key of the same folder, which nothing lent.
                let other = {
                    let r = roll_auth::scope::Resource { product: "secrets".into(), id: Some(project.clone()), project: Some(project.clone()), environment: Some("production".into()), path: Some("/ai".into()), key: Some("NOT_LENT".into()), ..Default::default() };
                    g.allows(&r, Write) == roll_auth::scope::Outcome::Allow
                };
                axum::Json(json!({ "here": at("production", "/ai", Write), "read": at("production", "/ai", Read), "below": at("production", "/ai/x", Write), "elsewhere": at("production", "/", Write), "staging": at("staging", "/ai", Write), "other": other }))
            }),
        )
        .route("/v1/search/clusters/{id}/keys", post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        // A product saying what it did, in its own words, for the audit log (`roll_auth::Audit`):
        // who did it isn't the handler's to say. Its detail names a credential it shouldn't.
        .route(
            "/v1/search/clusters/{id}/reset",
            post(|ext: axum::http::Extensions, axum::extract::Path(id): axum::extract::Path<String>| async move {
                roll_auth::Audit::on(&ext).record(roll_auth::ProductEvent::new("search", "cluster.reset").resource(id).detail(json!({ "indices": 3, "password": "hunter2" })));
                StatusCode::NO_CONTENT
            }),
        )
        .route("/v1/search/clusters/{id}/indices", get(|| async { axum::Json(json!([])) }))
        .route("/v1/search/clusters/{id}/request", post(|ext: axum::http::Extensions| async move { axum::Json(json!({ "reveal": ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Reveal)) })) }))
        .route("/v1/search/clusters/{id}/indices/{index}/bulk", post(|body: String| async move { axum::Json(json!({ "lines": body.lines().count() })) }))
        .route("/v1/search/clusters/{id}/indices/{index}/settings", axum::routing::put(|| async { axum::Json(json!({ "acknowledged": true })) }))
        .route("/v1/search/clusters/{id}/indices/{index}/update_by_query", post(|| async { axum::Json(json!({ "task": "n:1" })) }))
        .route("/v1/search/clusters/{id}/tasks/{task}", get(|| async { axum::Json(json!({ "completed": true })) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/secrets", get(|| async { axum::Json(json!([])) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/value", get(|| async { axum::Json(json!({ "value": "x" })) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/digest", get(|| async { axum::Json(json!({ "digest": "00" })) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/secrets/{key}", axum::routing::put(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/health", get(|| async { axum::Json(json!({ "findings": [] })) }))
        .route("/v1/secrets/projects/{project}/transit", get(|| async { axum::Json(json!([])) }))
        .route("/v1/secrets/projects/{project}/transit/{name}/encrypt", axum::routing::post(|| async { axum::Json(json!({ "ciphertext": "roll:v1:x" })) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/values", get(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp", get(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/requests/{id}/review", axum::routing::post(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/policy", axum::routing::put(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/promote", axum::routing::post(copied))
        .route("/v1/secrets/projects/{project}/environments/{env}/resolve", axum::routing::post(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/diff", axum::routing::post(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/import", axum::routing::post(|| async { axum::Json(json!({})) }))
        .route("/v1/secrets/projects/{project}/environments/{env}/imports", axum::routing::put(copied))
        // Routes a body decides, of each product that has one (`a_body_the_gate_cant_read_is_refused`).
        .route("/v1/apps/services/{id}/links/{kind}/{ref}/rotate", post(|| async { "{}" }))
        .route("/v1/redis/databases/{id}/command", post(|| async { "{}" }))
        .route("/v1/streams/{s}", axum::routing::patch(|| async { "{}" }))
        .route("/v1/streams/{s}/topics/{t}", axum::routing::patch(|| async { "{}" }))
        .route("/v1/nosql/databases/{id}", axum::routing::patch(|| async { "{}" }))
        .route("/v1/nosql/databases/{id}/cql", post(|| async { "{}" }))
        .route("/v1/code/repos", post(|| async { "{}" }))
        .route("/v1/apps/services/{id}/environments/{env}/template/queries/{q}", axum::routing::patch(|| async { "{}" }))
}

/// A test daemon's database: Postgres when `ROLL_CODE_TEST_DATABASE` says so, else SQLite with one
/// reader, not production's four. Every test runs a daemon with two of these at once, so five
/// connections each ran a gate inside a systemd user unit (1,024 open files) out of descriptors.
fn test_db(path: std::path::PathBuf, name: &str) -> code_sql::Db {
    if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|u| !u.is_empty()) {
        return code_sql::Db::open_or_test(&code_sql::Target::Sqlite(path), name).unwrap();
    }
    code_sql::Db::open_sqlite(&path, code_sql::SqliteOptions { readers: 1, cache_kib: 2048 }).unwrap()
}

impl Daemon {
    fn new(wait_ms: u64) -> Daemon {
        Daemon::with(wait_ms, |_| {})
    }

    fn with(wait_ms: u64, configure: impl FnOnce(&mut Config)) -> Daemon {
        Daemon::with_resolvers(wait_ms, configure, |_| {})
    }

    /// [`Daemon::with`], its resolvers changed by `resolve` last (a node without roll code: none
    /// for a turn's crossing).
    fn with_resolvers(wait_ms: u64, configure: impl FnOnce(&mut Config), resolve: impl FnOnce(&mut Resolvers)) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let ws_db = test_db(dir.path().join("workspace.db"), "workspace");
        let workspace = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let mut resolvers = Resolvers::default();
        resolvers.by_kind.insert("endpoint", Arc::new(Endpoints));
        // roll code's answer for a bot's turn: bot_rev reads acme/web, nothing else.
        resolvers.turn_reach_fn("code", |bot: &str, _grant: &str, repo: &str, _| matches!(bot, "bot_rev" | "bot_shut") && repo == "acme/web");
        // roll code's answer for a turn's crossing: bot_shut works in no org (its `personal_bots` is off).
        resolvers.turn_space = Some(Arc::new(|bot: &str, _grant: &str, namespace: &str| !(bot == "bot_shut" && namespace.starts_with("org_"))));
        resolvers.by_kind.insert("default-branch", Arc::new(DefaultBranch));
        resolvers.by_kind.insert("postgres-project", Arc::new(PostgresProjects));
        resolvers.workspace = Some(Arc::new(WorkspaceResolver(workspace.clone())));
        // Previews keep each preview's project themselves: `pv_in_<project>` is in `<project>`.
        resolvers.project_fn("previews", |id: &str| Ok(id.strip_prefix("pv_in_").map(String::from)));
        resolvers.protected_fn("previews", |_, _| Some(false));
        // Search: bob owns `cl_bobs` himself; clusters have no environments, and only
        // `cl_foreign` is marked protected.
        resolvers.owned_fn("search", |user: &str| Ok(if user == "usr_bob" { vec!["cl_bobs".to_string()] } else { Vec::new() }));
        resolvers.protected_whole("search", |id: &str| Some(id == "cl_foreign"));
        // roll apps: web's staging follows its repo's default branch and asks for no approvals
        // (docs/mcp.md, "A service's own deploy"); its `gated` environment asks for approvals.
        // It pins what it checked (`<head> <live deployment>`). It also says yes for production
        // here, so only the gate's own production check keeps production out.
        resolvers.by_fn("apps-own-deploy", |key: &str| matches!(key, "svc_web/staging" | "svc_web/production").then(|| "abc123 dep_1".to_string()));
        // Metadata documents from 127.0.0.1 (the test's own server) are allowed here only.
        let mut config = Config { locked: true, approval_wait: std::time::Duration::from_millis(wait_ms), metadata_allow_private: true, ..Config::default() };
        configure(&mut config);
        resolve(&mut resolvers);
        let access = Access::with_db(test_db(dir.path().join("access.db"), "access"), config, resolvers).unwrap();
        let rules = vec![
            roll_auth::Rule { route: "/v1/open", access: roll_auth::Access::Public("a shared link") },
            roll_auth::Rule { route: "/v1/workspace", access: roll_auth::Access::User("a user's own projects") },
            roll_auth::Rule { route: "/v1/access", access: roll_auth::Access::User("a user's own tokens") },
            roll_auth::Rule { route: "/v1/secrets", access: roll_auth::Access::UserOrCredential("a project's members, or a token") },
            roll_auth::Rule { route: "/v1/previews", access: roll_auth::Access::User("a project's members") },
            roll_auth::Rule { route: "/v1/search", access: roll_auth::Access::User("a person's own clusters, and their projects'") },
            roll_auth::Rule { route: "/v1/endpoints", access: roll_auth::Access::User("their projects' databases") },
            roll_auth::Rule { route: "/v1/apps/services", access: roll_auth::Access::User("their projects' services") },
            roll_auth::Rule { route: "/internal", access: roll_auth::Access::Product("signed hops") },
        ];
        let people = Arc::new(People::default());
        let _ = access.people.set(people.clone());
        // People's sessions are their memberships (docs/members.md), and changes reach the audit
        // log and revoke what a removal confines, as rolld wires them.
        let _ = access.workspace.set(workspace.clone());
        workspace.set_people(Arc::new(Addresses(people.clone())));
        let a = access.clone();
        workspace.on_event(Box::new(move |e| a.member_event(e).map_err(|e| e.to_string())));
        let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), rules, people.clone(), roll_auth::Origins::Local, "http://localhost:3000");
        gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
        gate.set_audit(Arc::new(roll_access::audit::Products(access.clone())));
        let gated = postgres()
            .route(
                "/v1/apps/services/{id}/environments/{env}/deploys",
                post(|ext: axum::http::Extensions, headers: axum::http::HeaderMap| async move {
                    let mut v = seen(&ext);
                    v["pin"] = json!(headers.get(roll_auth::OWN_DEPLOY_HEADER).and_then(|h| h.to_str().ok()));
                    (StatusCode::ACCEPTED, axum::Json(v))
                }),
            )
            .route("/v1/apps/services/{id}/environments/{env}/variables", axum::routing::patch(|ext: axum::http::Extensions| async move { axum::Json(seen(&ext)) }))
            .merge(roll_workspace::router(workspace.clone()))
            .merge(roll_access::api::router(access.clone()))
            .layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
        let router = roll_access::oauth::public_router(access.clone()).merge(gated);
        let access = access.clone();
        Daemon { router, access, people, workspace, _dir: dir }
    }

    /// The audit log at `path` once `until` holds of it (rows go through a batching writer), at
    /// most 5 s.
    async fn audit_until(&self, path: &str, until: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..50 {
            let (_, log) = self.call(OPERATOR, Method::GET, path, None).await;
            if until(&log) {
                return log;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        self.call(OPERATOR, Method::GET, path, None).await.1
    }

    async fn call(&self, token: &str, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(token, method, path, body, &[]).await
    }

    async fn send(&self, token: &str, method: Method, path: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
        let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
        self.raw(token, method, path, body, headers, None).await
    }

    /// A token `user` makes whose rules leave nothing out: every product, every resource.
    async fn everything(&self, user: &str) -> String {
        let rules = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "admin": "allow", "reveal": "allow" } }]);
        let (s, t) = self.as_user(user, Method::POST, "/v1/access/tokens", Some(json!({ "name": "everything", "rules": rules }))).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        t["token"].as_str().unwrap().to_string()
    }

    /// As a signed-in user (their session cookie, and the CSRF header a write needs).
    async fn as_user(&self, user: &str, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.user_raw(user, method, path, body.map_or(Body::empty(), |b| Body::from(b.to_string()))).await
    }

    async fn user_raw(&self, user: &str, method: Method, path: &str, body: Body) -> (StatusCode, Value) {
        let token = format!("rls_{user}");
        let (cookie, csrf) = (format!("roll_session={token}"), roll_auth::csrf_token(&token));
        self.raw("", method, path, body, &[("cookie", &cookie), ("x-roll-csrf", &csrf)], None).await
    }

    /// A request with any body, and (a signed hop from another node) a `Forwarded` extension.
    /// A GET's answer headers.
    async fn head_of(&self, token: &str, path: &str) -> axum::http::HeaderMap {
        let req = Request::builder().method(Method::GET).uri(path).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        self.router.clone().oneshot(req).await.unwrap().headers().clone()
    }

    async fn raw(&self, token: &str, method: Method, path: &str, body: Body, headers: &[(&str, &str)], hop: Option<roll_cluster::Forwarded>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json");
        if !token.is_empty() {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let mut req = req.body(body).unwrap();
        if let Some(f) = hop {
            req.extensions_mut().insert(f);
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())))
    }

    /// [`Daemon::via_mcp`] with the answer's body.
    async fn via_mcp_body(&self, token: &str, method: Method, path: &str) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: "test_tool".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// A request roll's MCP server makes for a tool call (its `McpCall` extension), with `token`.
    async fn via_mcp(&self, token: &str, method: Method, path: &str) -> StatusCode {
        let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: "test_tool".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
        self.router.clone().oneshot(req).await.unwrap().status()
    }

    async fn form(&self, path: &str, form: &[(&str, &str)]) -> (StatusCode, Value) {
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
        let req = Request::builder().method(Method::POST).uri(path).header("content-type", "application/x-www-form-urlencoded").body(Body::from(body)).unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// A tool call roll's MCP server makes with `token`: `tool`, open-world (`egress`) or not,
    /// with a JSON body.
    async fn tool_call(&self, token: &str, tool: &str, egress: bool, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}")).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: tool.into(), args: Arc::new(body), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress, sent: None });
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn token(&self, rules: Value, extra: Value) -> (String, String) {
        let mut body = json!({ "name": "agent", "rules": rules });
        body.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
        let (s, out) = self.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{out}");
        (out["token"].as_str().unwrap().to_string(), out["grant"]["id"].as_str().unwrap().to_string())
    }
}

fn ids(list: &Value) -> Vec<&str> {
    list.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect()
}

/// A token sees and does exactly what its rules allow: lists filtered to its project, credentials
/// hidden without `reveal`, other actions and products refused, routes nobody classified the
/// operator's, the wrong address refused, read-only SQL decided by its body, a rotated token's old
/// secret and a revoked token dead on their next request. A refusal says where a person can allow
/// it, and a token's row says what its secret looks like.
#[tokio::test]
async fn a_scoped_token_does_only_what_its_rules_say() {
    {
        let d = Daemon::new(50);
        let project = d.workspace.create("", "billing", "", None).unwrap();
        d.workspace.place(roll_workspace::Scope::All, &project.id, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
        let (token, grant) = d.token(json!([{ "product": "postgres", "resources": [{ "project": project.id }], "actions": { "read": "allow" } }]), json!({})).await;
        assert!(token.starts_with("rlt_"));

        let (s, list) = d.call(&token, Method::GET, "/v1/projects", None).await;
        assert_eq!((s, ids(&list)), (StatusCode::OK, vec!["pa"]));
        assert_eq!(list[0]["branches"][0]["connection_uri"], "postgres://roll:redacted@db:5432/main");
        // Reveal on one database, read on all: the list shows only that one's credentials (a list is
        // judged item by item, not as a whole).
        let (some, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "reveal": "allow" } }]), json!({})).await;
        let (_, both) = d.call(&some, Method::GET, "/v1/projects", None).await;
        let uri = |id: &str| both.as_array().unwrap().iter().find(|p| p["id"] == id).unwrap()["branches"][0]["connection_uri"].clone();
        assert_eq!((uri("pa"), uri("pb")), (json!("postgres://roll:secret@db:5432/main"), json!("postgres://roll:redacted@db:5432/main")), "{both}");

        let (s, e) = d.call(&token, Method::DELETE, "/v1/projects/pa", None).await;
        assert_eq!((s, e["code"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden"), Some("delete")));
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&token, Method::GET, "/v1/queues/overview", None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&token, Method::GET, "/v1/unclassified", None).await.1["code"], "operator_only");
        // Read-only SQL is a read; SQL that may write is a write.
        let (s, _) = d.call(&token, Method::POST, "/v1/endpoints/ep_pa/query", Some(json!({ "sql": "select 1", "read_only": true }))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(d.call(&token, Method::POST, "/v1/endpoints/ep_pa/query", Some(json!({ "sql": "drop table t" }))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&token, Method::POST, "/v1/endpoints/ep_pb/query", Some(json!({ "sql": "select 1", "read_only": true }))).await.0, StatusCode::FORBIDDEN);

        // A signed hop to the tasks leader is decided as the request it carries.
        let hop = d.send(&token, Method::GET, "/internal/tasks", None, &[("x-roll-tasks-uri", "/v1/tasks/queues")]).await;
        assert_eq!(hop.1["needs"]["product"], "tasks", "{}", hop.1);
        // A tasks token for one queue reaches that queue, not another, nor a topic of its name.
        let (queue, _) = d.token(json!([{ "product": "tasks", "resources": [{ "id": "queue:emails" }], "actions": { "read": "allow" } }]), json!({})).await;
        for (uri, status) in [("/v1/tasks/queues/emails", StatusCode::OK), ("/v1/tasks/queues/billing", StatusCode::FORBIDDEN), ("/v1/tasks/topics/emails", StatusCode::FORBIDDEN)] {
            assert_eq!(d.send(&queue, Method::GET, "/internal/tasks", None, &[("x-roll-tasks-uri", uri)]).await.0, status, "{uri}");
        }

        // A public route is public for it too, as anyone (no grant, not the operator).
        let (s, open) = d.call(&token, Method::GET, "/v1/open", None).await;
        assert_eq!((s, open["operator"].as_bool(), open["grant"].is_null()), (StatusCode::OK, Some(false), true));

        // It can ask what it may do without doing it.
        let (_, c) = d.call(&token, Method::POST, "/v1/access/check", Some(json!({ "method": "DELETE", "path": "/v1/projects/pa" }))).await;
        assert_eq!((c["decision"].as_str(), c["action"].as_str()), (Some("deny"), Some("delete")), "{c}");
        // Rules nobody holds yet are decided as a token made with them would be (`rules`): the
        // operator's any, a token's only within its own, and nothing is made of them.
        let tokens = async || d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await.1["tokens"].as_array().map(Vec::len);
        let before = tokens().await;
        let proposed = |rules: Value| json!({ "method": "DELETE", "path": "/v1/projects/pa", "rules": rules });
        let (_, c) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(proposed(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "ask" } }])))).await;
        assert_eq!((c["decision"].as_str(), c["action"].as_str()), (Some("ask"), Some("delete")), "{c}");
        let own = json!([{ "product": "postgres", "resources": [{ "project": project.id }], "actions": { "read": "allow" } }]);
        let (s, c) = d.call(&token, Method::POST, "/v1/access/check", Some(proposed(own))).await;
        assert_eq!((s, c["decision"].as_str()), (StatusCode::OK, Some("deny")), "{c}");
        let (s, c) = d.call(&token, Method::POST, "/v1/access/check", Some(proposed(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "allow" } }])))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "wider than its own: {c}");
        let (s, _) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "GET", "path": "/v1/projects", "token": grant, "rules": [] }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "a token or rules, never both");
        assert_eq!(tokens().await, before, "a check stores nothing");

        // The operator's routes stay the operator's, and the token's own info is its own.
        let (s, me) = d.call(&token, Method::GET, "/v1/access", None).await;
        assert_eq!((s, me["grant"]["id"].as_str()), (StatusCode::OK, Some(grant.as_str())));
        assert_eq!(d.call(&token, Method::GET, "/v1/access/tokens", None).await.0, StatusCode::FORBIDDEN);

        // Moving the database out of the project takes it out of reach at once.
        d.workspace.remove(roll_workspace::Scope::All, &project.id, roll_workspace::Kind::Postgres, "pa").unwrap();
        let (_, list) = d.call(&token, Method::GET, "/v1/projects", None).await;
        assert_eq!(ids(&list), Vec::<&str>::new());

        // An address outside the allowlist (an in-process request has none) is refused.
        // A search bulk is decided by its lines: indexing is write, a delete line needs delete; the body
        // goes on untouched.
        let (indexer, _) = d.token(json!([{ "product": "search", "resources": "*", "actions": { "write": "allow" } }]), json!({})).await;
        let bulk = |ndjson: &'static str| d.raw(&indexer, Method::POST, "/v1/search/clusters/c1/indices/logs/bulk", Body::from(ndjson), &[], None);
        assert_eq!(bulk("{\"index\":{}}\n{\"msg\":\"hi\"}\n").await, (StatusCode::OK, json!({ "lines": 2 })));
        let (s, e) = bulk("{\"index\":{}}\n{\"msg\":\"hi\"}\n{\"delete\":{\"_id\":\"1\"}}\n").await;
        assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("delete")));
        // An index's settings are write, but a lifecycle policy can delete the index: it needs delete.
        let settings = |body: &'static str| d.raw(&indexer, Method::PUT, "/v1/search/clusters/c1/indices/logs/settings", Body::from(body), &[], None);
        assert_eq!(settings(r#"{"index.roll.suggestions.enabled": true}"#).await.0, StatusCode::OK);
        let (s, e) = settings(r#"{"index.lifecycle.name": "30-days-default", "index.lifecycle.indexing_complete": true, "index.lifecycle.origination_date": 0}"#).await;
        assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("delete")));
        // Re-indexing an index by query is write (a script, which can delete, needs delete); its
        // task is a read, which a read-only token has and can't re-index with.
        let daemon = &d;
        let reindex = |token: String, body: &'static str| async move { daemon.raw(&token, Method::POST, "/v1/search/clusters/c1/indices/logs/update_by_query?wait_for_completion=false", Body::from(body), &[], None).await };
        assert_eq!(reindex(indexer.clone(), "{}").await.0, StatusCode::OK);
        let (s, e) = reindex(indexer.clone(), r#"{"script": {"source": "ctx.op = 'delete'"}}"#).await;
        assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("delete")));
        let (reader, _) = d.token(json!([{ "product": "search", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let (s, e) = reindex(reader.clone(), "{}").await;
        assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("write")));
        assert_eq!(d.call(&reader, Method::GET, "/v1/search/clusters/c1/tasks/n:1", None).await.0, StatusCode::OK);

        // A bucket in another storage account is `<account>/<bucket>`: a rule for one doesn't reach
        // the same name in the default account or in a third.
        let (bucket, _) = d.token(json!([{ "product": "storage", "resources": [{ "id": "acme/logs" }], "actions": { "read": "allow" } }]), json!({})).await;
        assert_eq!(d.send(&bucket, Method::GET, "/v1/storage/buckets/logs", None, &[("x-roll-account", "acme")]).await.0, StatusCode::OK);
        assert_eq!(d.send(&bucket, Method::GET, "/v1/storage/buckets/logs", None, &[("x-roll-account", "other")]).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&bucket, Method::GET, "/v1/storage/buckets/logs", None).await.0, StatusCode::FORBIDDEN);
        let (s, list) = d.send(&bucket, Method::GET, "/v1/storage/buckets", None, &[("x-roll-account", "acme")]).await;
        assert_eq!((s, list), (StatusCode::OK, json!([{ "name": "logs" }])), "the account's list, filtered to its bucket");

        let (fenced, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]), json!({ "ip_allow": ["10.0.0.0/8"] })).await;
        assert_eq!(d.call(&fenced, Method::GET, "/v1/projects", None).await.1["code"], "ip_not_allowed");

        // A token limited to 2 requests a minute: told how many are left, then 429 with when to retry.
        let (slow, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "rate_per_minute": 2 })).await;
        let get = || async {
            let req = Request::get("/v1/projects").header("authorization", format!("Bearer {slow}")).body(Body::empty()).unwrap();
            let resp = d.router.clone().oneshot(req).await.unwrap();
            let h = |n: &str| resp.headers().get(n).map(|v| v.to_str().unwrap().to_string());
            (resp.status(), h("ratelimit-remaining"), h("retry-after"))
        };
        assert_eq!(get().await, (StatusCode::OK, Some("1".into()), None));
        assert_eq!(get().await, (StatusCode::OK, Some("0".into()), None));
        assert_eq!(get().await, (StatusCode::TOO_MANY_REQUESTS, Some("0".into()), Some("30".into())));
        // On three nodes each enforces a third of the rate, so the fleet allows about the rate.
        let _ = d.access.nodes.set(Box::new(|| 3));
        let (six, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "rate_per_minute": 6 })).await;
        let mut codes = Vec::new();
        for _ in 0..3 {
            codes.push(d.call(&six, Method::GET, "/v1/projects", None).await.0);
        }
        assert_eq!(codes, [StatusCode::OK, StatusCode::OK, StatusCode::TOO_MANY_REQUESTS], "two here: this node's share of six");

        // Secrets are per project and environment: a rule for the project's development environment
        // reaches those and only those, names but not values.
        let (secrets, _) = d
            .token(json!([{ "product": "secrets", "resources": [{ "project": project.id }], "environments": ["development"], "actions": { "read": "allow" } }]), json!({}))
            .await;
        let at = |env: &str, rest: &str| format!("/v1/secrets/projects/{}/environments/{env}/{rest}", project.id);
        assert_eq!(d.call(&secrets, Method::GET, &at("development", "secrets"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&secrets, Method::GET, &at("production", "secrets"), None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&secrets, Method::GET, &at("development", "values"), None).await.0, StatusCode::FORBIDDEN);
        // Health spans every environment and filters itself by the token's grant (roll-secrets' tests
        // check that it hears only of development): the gate lets it in.
        assert_eq!(d.call(&secrets, Method::GET, &format!("/v1/secrets/projects/{}/health", project.id), None).await.0, StatusCode::OK);

        // Rotated: the old secret is dead at once, the new one has the same rules.
        let (s, rotated) = d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{grant}/rotate"), None).await;
        assert_eq!(s, StatusCode::OK, "{rotated}");
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
        let token = rotated["token"].as_str().unwrap().to_string();
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
        // Rotated with a grace (Stripe's roll key): both work until it ends; rotated again without one,
        // the old ones stop at once. At most a week.
        let (_, graced) = d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{grant}/rotate"), Some(json!({ "keep_old_for_s": 3600 }))).await;
        let newer = graced["token"].as_str().unwrap().to_string();
        assert_eq!((d.call(&token, Method::GET, "/v1/projects", None).await.0, d.call(&newer, Method::GET, "/v1/projects", None).await.0), (StatusCode::OK, StatusCode::OK));
        // The old one, in its grace, calls products but manages no tokens (it may have leaked).
        let (s, e) = d.call(&token, Method::POST, &format!("/v1/access/tokens/{grant}/rotate"), None).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("rotated_secret")), "{e}");
        assert_eq!(d.call(&token, Method::POST, "/v1/access/tokens", Some(json!({ "name": "child", "rules": [] }))).await.0, StatusCode::FORBIDDEN);
        let (_, plain) = d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{grant}/rotate"), None).await;
        assert_eq!((d.call(&token, Method::GET, "/v1/projects", None).await.0, d.call(&newer, Method::GET, "/v1/projects", None).await.0), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED));
        let token = plain["token"].as_str().unwrap().to_string();
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{grant}/rotate"), Some(json!({ "keep_old_for_s": 604_801 }))).await.0, StatusCode::BAD_REQUEST);

        // Revoked: dead on the next request; the audit log has every decision.
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{grant}"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
        let has = |l: &Value, d: &str| l.as_array().is_some_and(|a| a.iter().any(|e| e["decision"] == d));
        let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| has(l, "allow") && has(l, "deny")).await;
        let decisions: Vec<_> = log.as_array().unwrap().iter().map(|e| e["decision"].as_str().unwrap()).collect();
        assert!(decisions.contains(&"allow") && decisions.contains(&"deny"), "{log}");
        assert!(log.as_array().unwrap().iter().all(|e| e["route"].as_str().unwrap().starts_with('/')), "routes, not paths: {log}");
        // The list says what each token did lately.
        let (_, grants) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
        let mine = grants["tokens"].as_array().unwrap().iter().find(|g| g["id"] == grant.as_str()).unwrap();
        assert!(mine["activity"]["allowed"].as_i64().unwrap() > 0 && mine["activity"]["denied"].as_i64().unwrap() > 0, "{mine}");
    }
    {
        // A refusal says where a person can allow it: the token's own page with the refused rule
        // proposed (product, action, the resource), which they decide on; nothing widens by itself.
        let d = Daemon::new(50);
        let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let (s, e) = d.call(&token, Method::DELETE, "/v1/projects/prj_a", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let widen = url::Url::parse(e["widen"].as_str().unwrap_or_else(|| panic!("{e}"))).unwrap();
        let q: std::collections::HashMap<String, String> = widen.query_pairs().into_owned().collect();
        assert!(widen.path().ends_with(&format!("/dashboard/access/tokens/{id}")), "{widen}");
        assert_eq!((q.get("add").map(String::as_str), q.get("id").map(String::as_str)), (Some("postgres:delete"), Some("prj_a")), "{widen}");
        // Its token stays as it was: the link only proposes.
        assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/prj_a", None).await.0, StatusCode::FORBIDDEN);
    }
    {
        // A token's row says what its secret looks like (`rlt_…a1b2`, as Stripe lists keys), so one found
        // in a config can be matched to it, and rotating it changes the hint with the secret.
        let d = Daemon::new(0);
        let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let shown = |t: &str| format!("rlt_…{}", &t[t.len() - 4..]);
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
        assert_eq!(g["hint"].as_str(), Some(shown(&token).as_str()), "{g}");
        let (_, rotated) = d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{id}/rotate"), Some(json!({}))).await;
        let fresh = rotated["token"].as_str().unwrap();
        assert_eq!(rotated["grant"]["hint"].as_str(), Some(shown(fresh).as_str()), "{rotated}");
    }
}

/// The ways around a token's rules stay shut: pulling another resource into its project, a list
/// with an `ask` rule beside a narrower `allow`, and an approval reused with different headers.
#[tokio::test]
async fn escalation_paths_are_shut() {
    let d = Daemon::new(50);
    let a = d.workspace.create("", "a", "", None).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &a.id, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    // "This project only": write everything in project a, including the workspace's own routes.
    let (scoped, _) = d.token(json!([{ "product": "*", "resources": [{ "project": a.id }], "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
    let pull = format!("/v1/workspace/projects/{}/resources/postgres/pb", a.id);
    assert_eq!(d.call(&scoped, Method::PUT, &pull, Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::FORBIDDEN, "pulled pb into its project");
    assert!(d.workspace.projects_of("postgres", "pb").unwrap().is_empty());
    // With admin on Postgres everywhere it may move it.
    let (admin, _) = d
        .token(json!([{ "product": "*", "resources": [{ "project": a.id }], "actions": { "write": "allow" } }, { "product": "postgres", "resources": "*", "actions": { "admin": "allow" } }]), json!({}))
        .await;
    assert_eq!(d.call(&admin, Method::PUT, &pull, Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::OK);
    d.workspace.remove(roll_workspace::Scope::All, &a.id, roll_workspace::Kind::Postgres, "pb").unwrap();

    // Each user places resources in their own projects: a token for one user's project reaches
    // what's in it, even when the operator's project has it too.
    let mine = d.workspace.create("usr_alice", "mine", "", None).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &mine.id, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    let (alice, _) = d.token(json!([{ "product": "postgres", "resources": [{ "project": mine.id }], "actions": { "read": "allow" } }]), json!({})).await;
    let (s, list) = d.call(&alice, Method::GET, "/v1/projects", None).await;
    assert_eq!((s, ids(&list)), (StatusCode::OK, vec!["pa"]));

    // A narrower allow doesn't turn an ask for every project into a free full list.
    let (mixed, _) = d
        .token(json!([{ "product": "postgres", "resources": [{ "project": a.id }], "actions": { "read": "allow" } }, { "product": "postgres", "resources": "*", "actions": { "read": "ask" } }]), json!({}))
        .await;
    let (s, list) = d.call(&mixed, Method::GET, "/v1/projects", None).await;
    assert_eq!((s, ids(&list)), (StatusCode::OK, vec!["pa"]));

    // An approval runs the request it was asked for, not the same path with other headers.
    let (asker, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let (_, pending) = d.call(&asker, Method::DELETE, "/v1/projects/pa", None).await;
    let id = pending["approval"].as_str().unwrap().to_string();
    d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await;
    let other = d.send(&asker, Method::DELETE, "/v1/projects/pa", None, &[("x-roll-approval", &id), ("x-roll-project", &a.id)]).await;
    assert_eq!(other.1["code"], "approval_mismatch");
    assert_eq!(d.send(&asker, Method::DELETE, "/v1/projects/pa", None, &[("x-roll-approval", &id)]).await.0, StatusCode::OK);

    // A push needs every action its ref updates take; refs/land/main lands on main: a deploy.
    let pkt = |s: String| format!("{:04x}{s}", s.len() + 4);
    let (z, c) = ("0".repeat(40), "c".repeat(40));
    let push = |updates: &[String]| Body::from(format!("{}0000PACK", updates.iter().map(|u| pkt(u.clone())).collect::<String>()));
    let git = "/git/acme/site/git-receive-pack";
    let code = |actions: Value| d.token(json!([{ "product": "code", "resources": [{ "id": "acme/site" }], "actions": actions }]), json!({}));
    let (writer, _) = code(json!({ "write": "allow" })).await;
    let (s, e) = d.raw(&writer, Method::POST, git, push(&[format!("{z} {c} refs/land/main\0report-status\n")]), &[], None).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("deploy")), "{e}");
    let (cleaner, _) = code(json!({ "delete": "allow" })).await;
    let mixed = || push(&[format!("{c} {z} refs/heads/old\0report-status\n"), format!("{z} {c} refs/heads/new\n")]);
    let (s, e) = d.raw(&cleaner, Method::POST, git, mixed(), &[], None).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("write")), "a delete doesn't carry a new branch in: {e}");
    let (both, _) = code(json!({ "write": "allow", "delete": "ask" })).await;
    let (s, e) = d.raw(&both, Method::POST, git, mixed(), &[], None).await;
    assert_eq!(e["code"], "approval_pending", "{s} {e}");
    let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", e["approval"].as_str().unwrap()), None).await;
    assert_eq!(asked["args"]["updates"][0]["ref"], "refs/heads/old", "the approval shows the ref updates: {asked}");
    // The same push again, its pack different (repacked, or split otherwise), finds that approval.
    let repacked = push(&[format!("{c} {z} refs/heads/old\0report-status\n"), format!("{z} {c} refs/heads/new\n")]);
    let repacked = Body::from(format!("{}MORE", String::from_utf8(axum::body::to_bytes(repacked, 1 << 20).await.unwrap().to_vec()).unwrap()));
    let (_, again) = d.raw(&both, Method::POST, git, repacked, &[], None).await;
    assert_eq!(again["approval"], e["approval"], "{again}");
    assert_eq!(d.raw(&cleaner, Method::POST, git, Body::from("garbage"), &[], None).await.0, StatusCode::FORBIDDEN);

    // A signed hop from a node that decided it for this grant: no second approval, and the
    // client's address is the one that node saw. A hop that names another grant is decided again.
    let (fleet, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({ "ip_allow": ["10.1.2.0/24"] })).await;
    let hop = |decided: &str| Some(roll_cluster::Forwarded { node: "n1".into(), hops: 1, client: Some("10.1.2.3".into()), decided: Some(decided.into()), acting: None, mark: None, mcp: None, pin: None, whose: roll_cluster::Whose::Passed });
    let (s, out) = d.raw(&fleet, Method::DELETE, "/v1/projects/pa", Body::empty(), &[], hop(&grant)).await;
    assert_eq!((s, out["grant"].as_str()), (StatusCode::OK, Some(grant.as_str())), "{out}");
    // A forward says whether the decision was an approval of the `ask` (an owner skipping the ask
    // can't tell an approval from an allow otherwise), and passes that on.
    assert_eq!(out["decided"].as_str(), Some(grant.as_str()), "allowed by the node before: {out}");
    let asked = format!("{grant}:asked");
    let (s, out) = d.raw(&fleet, Method::DELETE, "/v1/projects/pa", Body::empty(), &[], hop(&asked)).await;
    assert_eq!((s, out["decided"].as_str()), (StatusCode::OK, Some(asked.as_str())), "{out}");
    let (here, here_grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let (_, out) = d.raw(&here, Method::DELETE, "/v1/projects/pa", Body::empty(), &[], None).await;
    let id = out["approval"].as_str().unwrap_or_else(|| panic!("{out}")).to_string();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
    let (s, out) = d.raw(&here, Method::DELETE, "/v1/projects/pa", Body::empty(), &[("x-roll-approval", &id)], None).await;
    assert_eq!((s, out["decided"].as_str()), (StatusCode::OK, Some(format!("{here_grant}:asked").as_str())), "approved here: {out}");
    let (_, out) = d.raw(&fleet, Method::DELETE, "/v1/projects/pa", Body::empty(), &[], hop("tok_other")).await;
    assert_eq!(out["code"], "approval_pending", "{out}");
    let stranger = Some(roll_cluster::Forwarded { node: "n1".into(), hops: 1, client: Some("192.0.2.9".into()), decided: Some(grant.clone()), acting: None, mark: None, mcp: None, pin: None, whose: roll_cluster::Whose::Passed });
    let (_, out) = d.raw(&fleet, Method::DELETE, "/v1/projects/pa", Body::empty(), &[], stranger).await;
    assert_eq!(out["code"], "ip_not_allowed", "{out}");

    // roll's own work for a grant (ActAs: an MCP Events delivery reading a feed, no token) is marked
    // for a forward to carry signed, and the owner, acting for the hop's grant again, serves it as
    // that grant. A token's own request is never marked.
    let acting = |id: String, hop: Option<roll_cluster::Forwarded>| {
        let d = &d;
        async move {
            let mut req = Request::builder().method(Method::GET).uri("/v1/previews/pv1").body(Body::empty()).unwrap();
            req.extensions_mut().insert(roll_auth::ActAs(id.as_str().into()));
            if let Some(f) = hop {
                req.extensions_mut().insert(f);
            }
            let resp = d.router.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            (status, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (viewer, viewer_id) = d.token(json!([{ "product": "previews", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    let (s, out) = acting(viewer_id.clone(), None).await;
    assert_eq!((s, out["grant"].as_str(), out["acting"].as_str()), (StatusCode::OK, Some(viewer_id.as_str()), Some(viewer_id.as_str())), "{out}");
    let (_, out) = d.raw(&viewer, Method::GET, "/v1/previews/pv1", Body::empty(), &[], None).await;
    assert!(out["grant"].is_string() && out["acting"].is_null(), "{out}");
    let owner_hop = Some(roll_cluster::Forwarded { node: "n1".into(), hops: 1, client: None, decided: Some(viewer_id.clone()), acting: Some(viewer_id.clone()), mark: None, mcp: None, pin: None, whose: roll_cluster::Whose::Passed });
    let (s, out) = acting(viewer_id.clone(), owner_hop).await;
    assert_eq!((s, out["grant"].as_str(), out["acting"].as_str()), (StatusCode::OK, Some(viewer_id.as_str()), Some(viewer_id.as_str())), "on the owner: {out}");
}

/// An `ask` action waits for a person: approved, the request runs as sent (once); denied, it's
/// refused; undecided, the caller gets the approval and can send the request again with it. A
/// deploy's approval is never one past a freeze, and the policy's `agents_ask` makes an agent's
/// calls ask whatever its token allows. Nothing asks about a call the product refuses the token.
#[tokio::test]
async fn ask_waits_for_a_person() {
    {
        let d = Daemon::new(3000);
        let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;

        let pending = || async {
            for _ in 0..100 {
                let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
                if let Some(a) = list.as_array().and_then(|l| l.first()) {
                    return a.clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("no approval appeared");
        };
        // Approved while the request waits: it runs as the operator's, with the grant.
        let req = d.call(&token, Method::DELETE, "/v1/projects/pa", None);
        let decide = async {
            let a = pending().await;
            assert_eq!((a["action"].as_str(), a["resource"].as_str()), (Some("delete"), Some("pa")));
            // A grant never decides; the operator does.
            assert_eq!(d.call(&token, Method::POST, &format!("/v1/access/approvals/{}/approve", a["id"].as_str().unwrap()), None).await.0, StatusCode::FORBIDDEN);
            d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{}/approve", a["id"].as_str().unwrap()), None).await
        };
        let ((s, out), (ds, _)) = tokio::join!(req, decide);
        assert_eq!((s, ds, out["operator"].as_bool()), (StatusCode::OK, StatusCode::OK, Some(true)), "{out}");
        assert!(out["grant"].as_str().unwrap().starts_with("tok_"));

        // Denied.
        let req = d.call(&token, Method::DELETE, "/v1/projects/pb", None);
        let decide = async {
            let a = pending().await;
            d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{}/deny", a["id"].as_str().unwrap()), Some(json!({ "reason": "not today" }))).await
        };
        let ((s, out), _) = tokio::join!(req, decide);
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("denied")), "{out}");
        assert!(out["error"].as_str().unwrap().contains("not today"));

        // Undecided: the approval comes back; approved later, the same request runs once with it.
        let d = Daemon::new(50);
        let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
        let (s, out) = d.call(&token, Method::DELETE, "/v1/projects/pc", None).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let id = out["approval"].as_str().unwrap().to_string();
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        // Not for another request.
        let other = d.send(&token, Method::DELETE, "/v1/projects/pd", None, &[("x-roll-approval", &id)]).await;
        assert_eq!(other.1["code"], "approval_mismatch");
        let (s, _) = d.send(&token, Method::DELETE, "/v1/projects/pc", None, &[("x-roll-approval", &id)]).await;
        assert_eq!(s, StatusCode::OK);
        let again = d.send(&token, Method::DELETE, "/v1/projects/pc", None, &[("x-roll-approval", &id)]).await;
        assert_eq!(again.1["code"], "approval_used");
    }
    {
        // A deploy past a freeze (`X-Roll-Override: 1`) is admin, and a deploy's approval is never one
        // for the same request with the override: it's another request, asked about on its own.
        let d = Daemon::new(50);
        let (token, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "deploy": "ask", "admin": "ask" } }]), json!({})).await;
        let path = "/v1/apps/services/svc_a/environments/production/redeploy";
        let (s, out) = d.call(&token, Method::POST, path, Some(json!({}))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let id = out["approval"].as_str().unwrap().to_string();
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
        assert_eq!(list[0]["action"], "deploy", "{list}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        // The same request with the override: not what was approved.
        let over = d.send(&token, Method::POST, path, Some(json!({})), &[("x-roll-approval", &id), ("x-roll-override", "1")]).await;
        assert_eq!(over.1["code"], "approval_mismatch", "{over:?}");
        // Asked on its own, it's about admin.
        let (s, out) = d.send(&token, Method::POST, path, Some(json!({})), &[("x-roll-override", "1")]).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
        assert!(list.as_array().unwrap().iter().any(|a| a["action"] == "admin"), "{list}");
        // The approved request itself still runs once.
        assert_eq!(d.send(&token, Method::POST, path, Some(json!({})), &[("x-roll-approval", &id)]).await.0, StatusCode::OK);
    }
    {
        // The policy's `agents_ask`: what an agent does through roll's MCP server asks a person first,
        // whatever its token allows; the same token calling the API itself doesn't (CI isn't an agent).
        let d = Daemon::new(0);
        let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
        let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "agents_ask": [{ "product": "nope" }] }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_wait_minutes": 0 }))).await.0, StatusCode::BAD_REQUEST);
        // Agents ask first, and a person has two hours to answer (the policy's wait).
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "agents_ask": [{ "product": "postgres", "actions": ["delete"] }], "approval_wait_minutes": 120 }))).await.0, StatusCode::OK);
        let (_, now) = d.call(&token, Method::GET, "/v1/access/approvals/decided?latest=1", None).await;
        let (s, pending) = d.via_mcp_body(&token, Method::DELETE, "/v1/projects/pa").await;
        assert_eq!((s, pending["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{pending}");
        // Decided, it's in the connection's feed of decisions (MCP Events' access.approval), after the
        // place it started from; another connection's feed hasn't it.
        let id = pending["approval"].as_str().unwrap();
        let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
        assert_eq!(asked["expires_at"].as_i64().unwrap() - asked["created_at"].as_i64().unwrap(), 2 * 3_600_000, "{asked}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        let (_, feed) = d.call(&token, Method::GET, &format!("/v1/access/approvals/decided?after={}", now["next"]), None).await;
        assert_eq!((feed["events"][0]["id"].as_str(), feed["events"][0]["state"].as_str()), (Some(id), Some("approved")), "{feed}");
        let (other, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&other, Method::GET, "/v1/access/approvals/decided?after=0", None).await.1["events"], json!([]));
        assert_ne!(d.via_mcp(&token, Method::GET, "/v1/projects").await, StatusCode::FORBIDDEN, "reads go on");
        assert_ne!(d.call(&token, Method::DELETE, "/v1/projects/pb", None).await.0, StatusCode::FORBIDDEN, "the API itself: not an agent");
    }
    {
        // A call the product refuses to the token anyway asks nobody: roll code's comments are a
        // person's or a bot's, so an operator-made token's comment, which the flow guard would ask
        // about once the token read outside text, gets roll code's own 403 from the gate instead.
        let d = Daemon::new(0);
        let (token, grant) = d.token(json!([{ "product": "code", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "flow_guard_acts": ["delete", "write"] }))).await.0, StatusCode::OK);
        d.access.mark(&grant, roll_access::flow::Mark::Untrusted, "an issue").await;
        let (s, asked) = d.via_mcp_body(&token, Method::PATCH, "/v1/code/work/wrk_1").await;
        assert_eq!((s, asked["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "the guard asks about another write: {asked}");
        let (s, out) = d.via_mcp_body(&token, Method::POST, "/v1/code/work/wrk_1/comments").await;
        assert_eq!((s, out["code"].as_str(), out["error"].as_str()), (StatusCode::FORBIDDEN, Some(roll_auth::person_only::CODE), Some(roll_auth::person_only::COMMENTS)), "{out}");
    }
}

/// An approval tells every header that changes what a request does, in roll's words or by its value
/// (never a secret's), and a yes is for the request with those alone: what a client, a proxy or
/// roll's own nodes send anew at every try is neither told nor part of it.
#[tokio::test]
async fn an_approval_tells_what_its_headers_change() {
    const HOME: &str = "111122223333";
    const SENT: [(&str, &str); 2] = [("roll-callback", "https://a.test/done"), ("roll-forward-authorization", "Bearer abc")];
    const ANEW: [&str; 26] = [
        "accept", "accept-encoding", "amz-sdk-invocation-id", "amz-sdk-request", "baggage", "cdn-loop", "cf-connecting-ip", "cf-ray", "cookie", "forwarded", "idempotency-key", "sec-fetch-mode", "sentry-trace", "traceparent",
        "tracestate", "user-agent", "via", "x-amz-date", "x-amzn-trace-id", "x-forwarded-for", "x-forwarded-port", "x-real-ip", "x-request-id", "x-roll-code-ts", "x-roll-hop-time", "x-stainless-retry-count",
    ];
    let d = Daemon::with_resolvers(0, |_| {}, |r| r.default_account_fn(|| Box::pin(async { Ok(HOME.to_string()) })));
    let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }, { "product": "storage", "resources": "*", "actions": { "read": "ask" } }, { "product": "apps", "resources": "*", "actions": { "deploy": "ask", "admin": "ask" } }, { "product": "tasks", "resources": "*", "actions": { "write": "ask" } }]);
    let (token, _) = d.token(rules, json!({})).await;
    let token = token.as_str();
    let d = &d;
    let ask = |method: Method, path: &'static str, headers: Vec<(&'static str, &'static str)>| async move {
        let (_, out) = d.send(token, method, path, None, &headers).await;
        assert_eq!(out["code"], "approval_pending", "{path} {headers:?}: {out}");
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
        list.as_array().unwrap().iter().find(|a| a["id"] == out["approval"]).unwrap().clone()
    };
    let past = "goes past the deploy freeze and the environment's approvals";
    let deploy = "/v1/apps/services/svc_a/environments/production/redeploy";
    let a = ask(Method::POST, deploy, vec![("x-roll-override", "1")]).await;
    assert_eq!(a["carries"], json!([{ "says": past }]), "{a}");
    assert!(a["summary"].as_str().unwrap().contains(&format!("; {past} (POST ")), "{a}");
    // Storage's account: the default one too when it's named, and never twice.
    let logs = "/v1/storage/buckets/logs";
    let a = ask(Method::GET, logs, vec![("x-roll-account", HOME)]).await;
    assert_eq!((&a["resource"], &a["carries"]), (&json!("logs"), &json!([{ "says": format!("in the storage account {HOME}") }])), "{a}");
    let a = ask(Method::GET, logs, vec![("x-roll-account", "acme")]).await;
    assert_eq!((&a["resource"], &a["carries"]), (&json!("acme/logs"), &Value::Null), "{a}");
    // The id an event gets, whichever header gives it.
    for id in ["roll-event-id", "idempotency-key"] {
        let a = ask(Method::POST, "/v1/tasks/e/paid", vec![(id, "order-1")]).await;
        assert_eq!(a["carries"], json!([{ "says": format!("sent with {id}"), "value": "order-1" }]), "{a}");
    }
    // A URL loses its password, and all of it goes when what's left holds a token.
    let signed: &'static str = format!("https://ghp_{}:x-oauth-basic@a.test/done", "a1B2".repeat(9)).leak();
    let done = "https://a.test/done";
    for (sent, told) in [
        (vec!["https://ci:hunter2@a.test/done"], "https://ci:redacted@a.test/done"),
        (vec![signed], "[redacted]"),
        (vec![done, "https://ci:hunter2@b.test/done"], "https://a.test/done, https://ci:redacted@b.test/done"),
        (vec![done, "Bearer abc"], "[redacted]"),
    ] {
        let a = ask(Method::DELETE, "/v1/projects/pa", sent.into_iter().map(|v| ("roll-callback", v)).collect()).await;
        assert_eq!(a["carries"], json!([{ "says": "sent with roll-callback", "value": told }]), "{a}");
    }
    // One roll has no words for is told by its value, and a yes isn't for another.
    let a = ask(Method::DELETE, "/v1/projects/pa", SENT.into_iter().chain(ANEW.map(|n| (n, "1"))).collect()).await;
    assert_eq!(a["carries"], json!([{ "says": "sent with roll-callback", "value": "https://a.test/done" }, { "says": "sent with roll-forward-authorization", "value": "[redacted]" }]), "{a}");
    assert!(a["summary"].as_str().unwrap().contains("; sent with roll-callback, roll-forward-authorization (DELETE "), "{a}");
    let id = a["id"].as_str().unwrap();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
    let again = |name: &'static str, value: &'static str| {
        let mut headers: Vec<(&str, &str)> = SENT.into_iter().map(|(n, v)| if n == name { (n, value) } else { (n, v) }).chain(ANEW.map(|n| (n, "2"))).collect();
        headers.push(("x-roll-approval", id));
        async move { d.send(token, Method::DELETE, "/v1/projects/pa", None, &headers).await }
    };
    for (name, value) in [("roll-callback", "https://b.test/done"), ("roll-forward-authorization", "Bearer abd")] {
        assert_eq!(again(name, value).await.1["code"], "approval_mismatch", "{name}");
    }
    assert_eq!(again("roll-callback", SENT[0].1).await.0, StatusCode::OK, "the same request, with what is new at every try");
}

/// Storage's default account named by its id (`X-Roll-Account`, `?account=`) is the account a
/// request that names none acts in, so a bucket there is one bucket to the rules, the lists and the
/// audit log however it's asked for; a rule that says `<its id>/logs` is about it too. Until
/// storage has said which account that is, nothing of storage is decided.
#[tokio::test]
async fn naming_the_default_storage_account_is_naming_none() {
    const HOME: &str = "111122223333";
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let says = up.clone();
    let d = Daemon::with_resolvers(0, |_| {}, move |r| {
        r.default_account_fn(move || {
            let up = says.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { if up { Ok(HOME.to_string()) } else { Err("no owner".into()) } })
        })
    });
    let d = &d;
    let (every, id) = d.token(json!([{ "product": "storage", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    let by_header = [("x-roll-account", HOME)];
    let by_query = format!("?account={HOME}");
    let ways: [(&str, &[(&str, &str)]); 3] = [("", &[]), (&by_query, &[]), ("", &by_header)];
    let logs = "/v1/storage/buckets/logs";
    // A service's link hands a bucket over on a route that isn't storage's.
    let (linker, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "write": "allow" } }, { "product": "storage", "resources": "*", "actions": { "reveal": "allow" } }]), json!({})).await;
    let linker = linker.as_str();
    let link = |bucket: &'static str| async move { d.call(linker, Method::PUT, &format!("/v1/apps/services/svc_a/links/bucket/{bucket}"), Some(json!({}))).await.0 };
    assert_eq!(link("logs").await, StatusCode::SERVICE_UNAVAILABLE, "storage hasn't said");
    for (query, headers) in ways {
        assert_eq!(d.send(&every, Method::GET, &format!("{logs}{query}"), None, headers).await.0, StatusCode::SERVICE_UNAVAILABLE, "{query} {headers:?}: storage hasn't said");
    }
    up.store(true, std::sync::atomic::Ordering::SeqCst);
    for never in ["logs".to_string(), format!("{HOME}/logs")] {
        let policy = json!({ "never": [{ "product": "storage", "resources": [{ "id": never }], "actions": ["read", "reveal"] }] });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(policy)).await.0, StatusCode::OK);
        for (query, headers) in ways {
            let how = format!("never {never}, asked {query} {headers:?}");
            assert_eq!(d.send(&every, Method::GET, &format!("{logs}{query}"), None, headers).await.0, StatusCode::FORBIDDEN, "{how}");
            assert_eq!(d.send(&every, Method::GET, &format!("/v1/storage/buckets/media{query}"), None, headers).await.0, StatusCode::OK, "{how}");
            assert_eq!(d.send(&every, Method::GET, &format!("/v1/storage/buckets{query}"), None, headers).await, (StatusCode::OK, json!([{ "name": "media" }])), "{how}");
        }
        assert_eq!((link("logs").await, link("media").await), (StatusCode::FORBIDDEN, StatusCode::OK), "never {never}, linked");
    }
    // The log has it under one name.
    let refused = |l: &Value| l.as_array().map_or(0, |a| a.iter().filter(|e| e["decision"] == "deny" && e["resource"] == "logs").count());
    let log = d.audit_until(&format!("/v1/access/audit?grant={id}"), |l| refused(l) == 6).await;
    assert_eq!(refused(&log), 6, "{log}");
    assert!(log.as_array().unwrap().iter().all(|e| !e["resource"].as_str().unwrap_or_default().contains(HOME)), "{log}");
    // A token for the bucket has it all three ways, whichever name its rule says; another account's
    // bucket stays another.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [] }))).await.0, StatusCode::OK);
    for rule in ["logs".to_string(), format!("{HOME}/logs")] {
        let (one, _) = d.token(json!([{ "product": "storage", "resources": [{ "id": rule }], "actions": { "read": "allow" } }]), json!({})).await;
        for (query, headers) in ways {
            assert_eq!(d.send(&one, Method::GET, &format!("{logs}{query}"), None, headers).await.0, StatusCode::OK, "{rule}, asked {query} {headers:?}");
        }
        assert_eq!(d.call(&one, Method::GET, &format!("{logs}?account=444455556666"), None).await.0, StatusCode::FORBIDDEN, "{rule}");
    }
}

/// Requests that come while storage has no owner (a release moves it) wait for one side by side, as
/// they do in storage itself, and are answered; only when storage gives up are they refused, all
/// after one wait. What only writes an audit row doesn't ask: an admin's request goes on, its row
/// naming the account as it was asked for. A server learns the account from its start, so that
/// hardly any request asks.
#[tokio::test]
async fn first_requests_wait_for_the_default_storage_account_together() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::time::Instant;
    let reads = json!([{ "product": "storage", "resources": "*", "actions": { "read": "allow" } }]);
    let logs = "/v1/storage/buckets/logs";
    let said = || Ok("111122223333".to_string());

    let owner = Instant::now() + Duration::from_secs(4);
    let d = Daemon::with_resolvers(0, |_| {}, move |r| {
        r.default_account_fn(move || {
            Box::pin(async move {
                tokio::time::sleep_until(owner).await;
                said()
            })
        })
    });
    let (every, _) = d.token(reads.clone(), json!({})).await;
    let five = futures::future::join_all((0..5).map(|_| d.call(&every, Method::GET, logs, None))).await;
    assert!(Instant::now() >= owner && five.iter().all(|(status, _)| *status == StatusCode::OK), "{five:?}");

    // Storage gives up after 2 s: five in a row would take 10.
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let d = Daemon::with_resolvers(0, |_| {}, move |r| {
        r.default_account_fn(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Err("no owner".into())
            })
        })
    });
    let (every, _) = d.token(reads.clone(), json!({})).await;
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let five = futures::future::join_all((0..5).map(|_| d.call(&every, Method::GET, logs, None)));
    let five = tokio::time::timeout(Duration::from_secs(6), five).await.expect("one wait for all of them");
    assert!(five.iter().all(|(status, _)| *status == StatusCode::SERVICE_UNAVAILABLE), "{five:?}");
    let before = asked.load(Ordering::SeqCst);
    assert_eq!(d.as_user("usr_root", Method::POST, &format!("{logs}/presign?account=acme"), Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(asked.load(Ordering::SeqCst), before, "an audit row asks nothing");
    let named = |l: &Value| l.as_array().is_some_and(|a| a.iter().any(|e| e["user"] == "usr_root" && e["resource"] == "acme/logs"));
    let log = d.audit_until("/v1/access/audit?source=session", named).await;
    assert!(named(&log), "{log}");

    // From the start: asked again after a refusal, and not once it's known.
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let d = Daemon::with_resolvers(0, |_| {}, move |r| {
        r.default_account_fn(move || {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move { if first { Err("no owner".into()) } else { said() } })
        })
    });
    d.access.start_default_account();
    let until = Instant::now() + Duration::from_secs(20);
    while asked.load(Ordering::SeqCst) < 2 && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (every, _) = d.token(reads, json!({})).await;
    assert_eq!(d.call(&every, Method::GET, logs, None).await.0, StatusCode::OK);
    assert_eq!(asked.load(Ordering::SeqCst), 2, "asked twice in the background, by no request");
}

/// A token allowed to manage access makes only tokens it covers, for no longer than it lives; a
/// token for one project makes resources only in it; and a product's own lifetime cap binds every
/// grant roll-access makes or widens (consents and remembered approvals too).
#[tokio::test(flavor = "multi_thread")]
async fn a_token_never_makes_a_stronger_one() {
    {
        let d = Daemon::new(50);
        let end = code_sql::now_ms() + 3_600_000;
        let (admin, _) = d
            .token(
                json!([
                    { "product": "access", "resources": "*", "actions": { "admin": "allow", "read": "allow" } },
                    { "product": "postgres", "resources": "*", "actions": { "read": "allow" } }
                ]),
                json!({ "expires_at": end }),
            )
            .await;
        let make = |rules: Value, expires: Option<i64>| {
            let body = json!({ "name": "child", "rules": rules, "expires_at": expires });
            d.call(&admin, Method::POST, "/v1/access/tokens", Some(body))
        };
        let read = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]);
        // The operator's policy: tokens live at most a week, a new secret for an old token too.
        let (_, old) = d.token(read.clone(), json!({})).await;
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "max_days": 7 }))).await.0, StatusCode::OK);
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{old}/rotate"), None).await.0, StatusCode::BAD_REQUEST);
        let forever = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "forever", "rules": read }))).await;
        assert_eq!(forever.0, StatusCode::BAD_REQUEST, "{}", forever.1);
        let month = json!({ "name": "month", "rules": read, "expires_at": code_sql::now_ms() + 30 * 86_400_000 });
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(month)).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({}))).await.0, StatusCode::OK);
        // A name reaches consent screens and agents' instructions: one hiding text (tag characters) is
        // refused.
        let hidden = json!({ "name": "ci\u{e0072}\u{e006d}", "rules": read, "expires_at": code_sql::now_ms() + 86_400_000 });
        let (s, e) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(hidden)).await;
        assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("invisible"), "{e}");
        // A token can start later (Cloudflare's TTL start): refused until then, as an unknown one is.
        let later = json!({ "name": "release-window", "rules": read, "not_before": code_sql::now_ms() + 3_600_000, "expires_at": code_sql::now_ms() + 86_400_000 });
        let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(later)).await;
        assert_eq!(s, StatusCode::CREATED, "{made}");
        let early = made["token"].as_str().unwrap().to_string();
        let (s, e) = d.call(&early, Method::GET, "/v1/projects", None).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("not_yet_valid")), "not yet, and it says so: {e}");
        let id = made["grant"]["id"].as_str().or(made["id"].as_str()).unwrap().to_string();
        assert_eq!(d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(json!({ "not_before": null }))).await.0, StatusCode::OK);
        assert_eq!(d.call(&early, Method::GET, "/v1/projects", None).await.0, StatusCode::OK, "started");
        // Every answer says when it stops (GitHub's GitHub-Authentication-Token-Expiration).
        let h = d.head_of(&early, "/v1/projects").await;
        assert!(h.get("roll-token-expiration").and_then(|v| v.to_str().ok()).is_some_and(|v| v.ends_with('Z') && v.contains('T')), "{h:?}");
        let backwards = json!({ "name": "backwards", "rules": read, "not_before": code_sql::now_ms() + 86_400_000, "expires_at": code_sql::now_ms() + 3_600_000 });
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(backwards)).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(make(json!([{ "product": "postgres", "resources": "*", "actions": { "write": "allow" } }]), Some(end)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(make(read.clone(), None).await.0, StatusCode::FORBIDDEN, "outlives its maker");
        // A limited maker makes only tokens limited as tightly.
        let (limited, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow" } }, { "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "rate_per_minute": 60 })).await;
        let child = |rate: Value| d.call(&limited, Method::POST, "/v1/access/tokens", Some(json!({ "name": "child", "rules": read, "rate_per_minute": rate })));
        assert_eq!(child(Value::Null).await.0, StatusCode::FORBIDDEN, "unlimited from a limited maker");
        assert_eq!(child(json!(61)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(child(json!(60)).await.0, StatusCode::CREATED);
        assert_eq!(make(read, Some(end - 1000)).await.0, StatusCode::CREATED);

        let project = d.workspace.create("", "app", "", None).unwrap();
        let (scoped, _) = d.token(json!([{ "product": "postgres", "resources": [{ "project": project.id }], "actions": { "write": "allow", "read": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&scoped, Method::POST, "/v1/projects", Some(json!({ "name": "x" }))).await.0, StatusCode::FORBIDDEN);
        let (s, made) = d.send(&scoped, Method::POST, "/v1/projects", Some(json!({ "name": "x" })), &[("x-roll-project", &project.id)]).await;
        assert_eq!((s, made["password"].as_str()), (StatusCode::CREATED, Some("[redacted]")));
        assert_eq!(d.workspace.projects_of("postgres", "pnew").unwrap(), vec![project.id.clone()]);
    }
    {
        // A product's own cap on the grants that reach it (rolld: roll secrets' `max_token_days`) binds
        // every grant roll-access makes or widens, not only `/v1/access/tokens`: an MCP client's consent
        // with no end gets the cap's (as the consent screen says), and an approval remembered for good on
        // a token that never expires is remembered until then. Neither is refused.
        let d = Daemon::new(50);
        let cap: roll_access::LifetimeCap = Box::new(|rules| rules.0.iter().any(|r| r.product == "secrets").then(|| (30, "roll secrets' policy: at most 30 days".to_string())));
        let _ = d.access.lifetime_cap.set(cap);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let within = |t: &Value| t.as_i64().is_some_and(|t| t > now + 29 * 86_400_000 && t <= now + 31 * 86_400_000);
        let (_, catalog) = d.call(OPERATOR, Method::GET, "/v1/access/catalog", None).await;
        assert_eq!(catalog["lifetime_caps"], json!([{ "product": "secrets", "days": 30, "why": "roll secrets' policy: at most 30 days" }]));

        let redirect = "http://127.0.0.1:43111/callback";
        let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Claude Code", "redirect_uris": [redirect] }))).await;
        let consent = json!({ "client_id": client["client_id"], "redirect_uri": redirect, "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "code_challenge_method": "S256", "rules": [{ "product": "secrets", "resources": "*", "actions": { "read": "allow" } }] });
        let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let conn = d.access.store.list().unwrap().into_iter().find(|g| g.kind == "oauth").unwrap();
        assert!(within(&json!(conn.expires_at)), "a connection with no end ends at the cap: {:?}", conn.expires_at);

        // A token that never expires, with no secrets rule, asks for the rest: a secrets read of one
        // folder remembered for good is remembered for the cap's 30 days, its rules unchanged (the
        // root's, every folder, is 8 hours at most whatever the cap).
        let (token, id) = d.token(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]), json!({ "ask_otherwise": true })).await;
        // A folder roll secrets would refuse (`//` reads as every folder) is refused before anyone is asked.
        let (s, out) = d.call(&token, Method::GET, "/v1/secrets/projects/pa/environments/development/secrets?path=//", None).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")), "{out}");
        // Taken as roll secrets spells it: `/api/` is remembered as `/api`.
        let (_, pending) = d.call(&token, Method::GET, "/v1/secrets/projects/pa/environments/development/secrets?path=/api/", None).await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        let (s, out) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "always" }))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
        assert_eq!((g["rules"].as_array().map(Vec::len), g["expires_at"].is_null()), (Some(1), true), "{g}");
        assert!(within(&g["temporary"][0]["until"]), "{g}");
        assert_eq!(g["temporary"][0]["rule"]["paths"], json!(["/api"]), "{g}");
        // The root is the whole environment: 8 hours at most.
        let (_, pending) = d.call(&token, Method::GET, "/v1/secrets/projects/pa/environments/development/secrets?path=/", None).await;
        let root = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        let approve = |remember: &str| {
            let (d, url, body) = (&d, format!("/v1/access/approvals/{root}/approve"), json!({ "remember": remember }));
            async move { d.call(OPERATOR, Method::POST, &url, Some(body)).await.0 }
        };
        assert_eq!(approve("always").await, StatusCode::BAD_REQUEST);
        assert_eq!(approve("8h").await, StatusCode::OK);
    }
}

/// Records what would be posted to chat. A post answers once `posted` lets it, as a slow chat
/// API would: until then roll has no reference to the message.
struct FakeChat(std::sync::Mutex<Vec<String>>, Arc<tokio::sync::Semaphore>);

impl Default for FakeChat {
    fn default() -> Self {
        FakeChat(Default::default(), Arc::new(tokio::sync::Semaphore::new(0)))
    }
}

impl roll_access::ApprovalChat for FakeChat {
    fn post(&self, install: String, channel: String, a: roll_access::store::Approval) -> futures::future::BoxFuture<'static, Result<String, String>> {
        self.0.lock().unwrap().push(format!("post {install} {channel} {} {}", a.id, a.state));
        let posted = self.1.clone();
        Box::pin(async move {
            posted.acquire().await.unwrap().forget();
            Ok("1700.1".to_string())
        })
    }
    fn update(&self, install: String, channel: String, ts: String, a: roll_access::store::Approval) -> futures::future::BoxFuture<'static, Result<(), String>> {
        self.0.lock().unwrap().push(format!("update {install} {channel} {ts} {} {}", a.id, a.state));
        Box::pin(async { Ok(()) })
    }
    fn notice(&self, install: String, channel: String, text: String) -> futures::future::BoxFuture<'static, Result<(), String>> {
        self.0.lock().unwrap().push(format!("notice {install} {channel} {text}"));
        Box::pin(async { Ok(()) })
    }
}

/// With approvals going to a chat channel, a new approval is posted there; a press from another
/// workspace, or from someone the operator didn't name, decides nothing; an approver's decides
/// it, and the card follows, even when it was decided before the chat API answered the post.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_are_posted_to_chat_and_decided_there() {
    let d = Daemon::new(50);
    let chat = Arc::new(FakeChat::default());
    let _ = d.access.chat.set(chat.clone());
    let (s, _) = d.call(OPERATOR, Method::PUT, "/v1/access/notify", Some(json!({ "chat": { "install": "chi_a", "channel": "C9", "approvers": ["U1"] } }))).await;
    assert_eq!(s, StatusCode::OK);
    let (asker, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask", "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&asker, Method::PUT, "/v1/access/notify", Some(json!({ "chat": null }))).await.0, StatusCode::FORBIDDEN, "a token never moves approvals");
    let (_, pending) = d.call(&asker, Method::DELETE, "/v1/projects/pa", None).await;
    let id = pending["approval"].as_str().unwrap().to_string();
    let seen = |what: String| {
        let chat = chat.clone();
        async move {
            // Up to 15 s (it returns as soon as it's there): the delivery is a background task, slow
            // when the machine is loaded.
            for _ in 0..750 {
                if chat.0.lock().unwrap().iter().any(|l| l.starts_with(&what)) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("never {what}: {:?}", chat.0.lock().unwrap());
        }
    };
    seen(format!("post chi_a C9 {id} pending")).await;
    let other = d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_other".into()).await;
    assert!(other.is_err());
    let stranger = d.access.decide_from_chat(id.clone(), true, "slack:U2".into(), "chi_a".into()).await;
    assert!(stranger.is_err(), "only the approvers the operator named decide");
    // Decided while the post is still on its way (its card edit, in the background, finds no
    // message yet): the card catches up once the post answers.
    d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_a".into()).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    chat.1.add_permits(1);
    seen(format!("update chi_a C9 1700.1 {id} approved")).await;
    // From here on posts answer at once.
    chat.1.add_permits(1_000);
    let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
    assert_eq!((a["state"].as_str(), a["decided_by"].as_str()), (Some("approved"), Some("slack:U1")));

    // Under a two-person rule a chat press counts only as the account the operator linked it to,
    // and never for that person's own token's request.
    let notify = json!({ "chat": { "install": "chi_a", "channel": "C9", "approvers": ["U1", "U3"], "people": { "U1": "usr_ana", "U3": "usr_ben" } } });
    // Linked accounts count while they can sign in (a rule naming nobody: the people the operator chose).
    d.people.add("usr_ana", "ana");
    d.people.add("usr_ben", "ben");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/notify", Some(json!({ "chat": { "install": "chi_a", "channel": "C9", "approvers": ["U1"], "people": { "U2": "usr_x" } } }))).await.0, StatusCode::BAD_REQUEST, "people are approvers");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/notify", Some(notify)).await.0, StatusCode::OK);
    d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": [{ "product": "postgres", "actions": ["delete"], "approvals": 2 }] }))).await;
    let (_, pending) = d.call(&asker, Method::DELETE, "/v1/projects/pb", None).await;
    let id = pending["approval"].as_str().unwrap().to_string();
    d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_a".into()).await.unwrap();
    assert!(d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_a".into()).await.is_err(), "once");
    d.access.decide_from_chat(id.clone(), true, "slack:U3".into(), "chi_a".into()).await.unwrap();
    let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
    assert_eq!((a["state"].as_str(), a["approved_by"].clone()), (Some("approved"), json!(["usr_ana", "usr_ben"])), "{a}");

    // Once a day, the tokens about to expire are posted there too.
    d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "name": "ci-deploy", "expires_at": code_sql::now_ms() + 2 * 86_400_000 })).await;
    assert!(d.access.expiry_digest().await.unwrap());
    assert!(chat.0.lock().unwrap().iter().any(|l| l.starts_with("notice chi_a C9 One roll token expires within a week: ci-deploy (")), "{:?}", chat.0.lock().unwrap());
    assert!(!d.access.expiry_digest().await.unwrap(), "once a day");
}

/// DPoP (RFC 9449): a client that proves a key at the token endpoint gets tokens bound to it. The
/// access token works only as `DPoP` with a fresh proof by that key for that very request (never
/// as Bearer, never a replayed proof, never one for another token, URL or key); its refresh token
/// spends only with the key and keeps the binding; a bound token narrows only with the key.
#[tokio::test(flavor = "multi_thread")]
async fn dpop_binds_a_connections_tokens_to_its_key() {
    use roll_auth::dpop::Key;
    let d = Daemon::new(50);
    let (_, meta) = d.call("", Method::GET, "/.well-known/oauth-authorization-server", None).await;
    assert!(meta["dpop_signing_alg_values_supported"].as_array().is_some_and(|a| a.iter().any(|v| v == "ES256")), "{meta}");
    let redirect = "http://127.0.0.1:43111/callback";
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "bound", "redirect_uris": [redirect] }))).await;
    let client_id = client["client_id"].as_str().unwrap().to_string();
    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let consent = json!({ "client_id": client_id, "redirect_uri": redirect, "code_challenge": challenge, "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let code = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
    let (key, other) = (Key::generate().unwrap(), Key::generate().unwrap());
    const API: &str = "http://127.0.0.1:7070";
    let token_url = format!("{API}/v1/access/oauth/token");
    let token_req = |form: &[(&str, &str)], proof: Option<String>| {
        let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
        let mut req = Request::builder().method(Method::POST).uri("/v1/access/oauth/token").header("content-type", "application/x-www-form-urlencoded");
        if let Some(p) = proof {
            req = req.header("dpop", p);
        }
        let req = req.body(Body::from(body)).unwrap();
        let router = d.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            (status, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (s, tokens) = token_req(&[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", &client_id), ("code_verifier", verifier)], Some(key.proof("POST", &token_url, None))).await;
    assert_eq!((s, tokens["token_type"].as_str()), (StatusCode::OK, Some("DPoP")), "{tokens}");
    let access = tokens["access_token"].as_str().unwrap().to_string();
    // A request with the token (`DPoP <token>`, or Bearer) and a proof: its status and challenge.
    let get = |token: &str, scheme: &str, proof: Option<String>| {
        let mut req = Request::builder().method(Method::GET).uri("/v1/projects").header("authorization", format!("{scheme} {token}"));
        if let Some(p) = proof {
            req = req.header("dpop", p);
        }
        let req = req.body(Body::empty()).unwrap();
        let router = d.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            (resp.status(), resp.headers().get("www-authenticate").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string())
        }
    };
    let projects = format!("{API}/v1/projects");
    let proof = key.proof("GET", &projects, Some(&access));
    assert_eq!(get(&access, "DPoP", Some(proof.clone())).await.0, StatusCode::OK, "a bound token with its proof");
    let (s, challenge) = get(&access, "Bearer", None).await;
    assert!(s == StatusCode::UNAUTHORIZED && challenge.starts_with("DPoP error=\"invalid_token\""), "as Bearer: {s} {challenge}");
    let (s, challenge) = get(&access, "DPoP", Some(proof)).await;
    assert!(s == StatusCode::UNAUTHORIZED && challenge.contains("invalid_dpop_proof") && challenge.contains("jti"), "replayed: {s} {challenge}");
    for (why, proof) in [
        ("another token's ath", key.proof("GET", &projects, Some("rlo_someone_elses"))),
        ("another URL", key.proof("GET", &format!("{API}/v1/projects/pa"), Some(&access))),
        ("another key", other.proof("GET", &projects, Some(&access))),
        ("no proof", String::new()),
    ] {
        let (s, challenge) = get(&access, "DPoP", Some(proof).filter(|p| !p.is_empty())).await;
        assert!(s == StatusCode::UNAUTHORIZED && challenge.contains("invalid_dpop_proof"), "{why}: {s} {challenge}");
    }
    // The refresh token: only with the key (nothing spent otherwise), and the new pair is bound.
    let refresh = tokens["refresh_token"].as_str().unwrap().to_string();
    let form = [("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", client_id.as_str())];
    assert_eq!(token_req(&form, None).await.1["error"], "invalid_dpop_proof");
    assert_eq!(token_req(&form, Some(other.proof("POST", &token_url, None))).await.1["error"], "invalid_dpop_proof");
    let (s, next) = token_req(&form, Some(key.proof("POST", &token_url, None))).await;
    assert_eq!((s, next["token_type"].as_str()), (StatusCode::OK, Some("DPoP")), "{next}");
    let fresh = next["access_token"].as_str().unwrap();
    assert_eq!(get(fresh, "DPoP", Some(key.proof("GET", &projects, Some(fresh)))).await.0, StatusCode::OK);
    assert_eq!(get(fresh, "Bearer", None).await.0, StatusCode::UNAUTHORIZED, "a refresh keeps the binding");
    // Narrowing it (RFC 8693) takes the key too: a copy of the token alone makes no bearer child.
    let exchange = [("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"), ("subject_token", fresh), ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token")];
    assert_eq!(token_req(&exchange, None).await.1["error"], "invalid_dpop_proof");
}

/// An MCP client connects with OAuth: it registers (at most 20 a minute from one network) or is
/// known by its metadata document, the operator consents (narrowing what it gets), the code is
/// exchanged once with PKCE, the access token works within the consented rules, refreshing rotates
/// the refresh token, revoking the connection ends it, and ended connections are forgotten.
#[tokio::test(flavor = "multi_thread")]
async fn oauth_connects_an_mcp_client() {
    {
        // No grace for a spent refresh token here: presented again, it's a stolen copy.
        let d = Daemon::with(50, |c| c.refresh_grace = std::time::Duration::ZERO);
        let (s, meta) = d.call("", Method::GET, "/.well-known/oauth-authorization-server", None).await;
        assert_eq!((s, meta["code_challenge_methods_supported"][0].as_str()), (StatusCode::OK, Some("S256")));
        let (s, pr) = d.call("", Method::GET, "/.well-known/oauth-protected-resource/v1/mcp", None).await;
        assert_eq!((s, pr["resource"].as_str()), (StatusCode::OK, Some("http://127.0.0.1:7070/v1/mcp")));

        let redirect = "http://127.0.0.1:43111/callback";
        let (s, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Claude Code", "redirect_uris": [redirect] }))).await;
        assert_eq!(s, StatusCode::CREATED, "{client}");
        assert!(client.as_object().unwrap().values().all(|v| !v.is_null()), "RFC 7591: unset fields are left out: {client}");
        let client_id = client["client_id"].as_str().unwrap();
        // Registration stores nothing (a flood has nothing to fill): the id is the client, signed, and
        // a forged one is no client.
        assert!(client_id.starts_with("rlc_"), "{client_id}");
        assert!(d.access.store.list_clients().unwrap().is_empty(), "nothing kept before consent");
        let (body, _) = client_id.split_once('.').unwrap();
        let forged = format!("{body}.AAAA");
        assert!(d.access.store.client(&forged).unwrap().is_none(), "a forged id is no client");
        let bad = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "redirect_uris": ["http://evil.example/cb"] }))).await;
        assert_eq!(bad.1["error"], "invalid_redirect_uri");
        // 2026-07-28 clients say what they are (SEP-837): a native one with a loopback redirect is
        // echoed, a web one has https redirects only.
        let native = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "redirect_uris": [redirect], "application_type": "native" }))).await;
        assert_eq!((native.0, native.1["application_type"].as_str()), (StatusCode::CREATED, Some("native")), "{}", native.1);
        let web = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "redirect_uris": [redirect], "application_type": "web" }))).await;
        assert_eq!(web.1["error"], "invalid_redirect_uri");

        // RFC 7636's example pair.
        let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let consent = json!({
            "client_id": client_id, "redirect_uri": redirect, "code_challenge": challenge, "code_challenge_method": "S256", "state": "xyz",
            "resource": "http://127.0.0.1:7070/v1/mcp",
            "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }],
        });
        let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert_eq!(d.access.store.list_clients().unwrap().len(), 1, "kept once a person consented");
        let url = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["state"], "xyz");
        let code = q["code"].clone();

        let d = &d;
        let exchange = |verifier: &'static str, code: String| async move {
            d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", client_id), ("code_verifier", verifier), ("resource", "http://127.0.0.1:7070/v1/mcp")]).await
        };
        let (s, tokens) = exchange(verifier, code.clone()).await;
        assert_eq!(s, StatusCode::OK, "{tokens}");
        assert_eq!(exchange(verifier, code).await.1["error"], "invalid_grant", "a code works once");
        let access = tokens["access_token"].as_str().unwrap().to_string();
        assert!(access.starts_with("rlo_"));
        assert_eq!(tokens["token_type"], "Bearer", "no DPoP proof, a bearer token as before");
        // It asked for the MCP server (RFC 8707), so it works through that server only: the API
        // directly refuses it (lockdown, the credential guard and a read-only URL can't be stepped
        // around), and a token request for another resource is refused.
        assert_eq!(d.via_mcp(&access, Method::GET, "/v1/projects").await, StatusCode::OK);
        assert_eq!(d.via_mcp(&access, Method::DELETE, "/v1/projects/pa").await, StatusCode::FORBIDDEN);
        let (s, direct) = d.call(&access, Method::GET, "/v1/projects", None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{direct}");
        assert!(direct.to_string().contains("MCP server"), "{direct}");
        let elsewhere = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", "x"), ("redirect_uri", redirect), ("client_id", client_id), ("code_verifier", verifier), ("resource", "https://elsewhere.example/mcp")]).await;
        assert_eq!(elsewhere.1["error"], "invalid_target");

        let refresh = tokens["refresh_token"].as_str().unwrap();
        assert_eq!(d.call(refresh, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED, "a refresh token opens nothing");
        let (s, next) = d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client_id)]).await;
        assert_eq!(s, StatusCode::OK, "{next}");
        assert_eq!(d.via_mcp(next["access_token"].as_str().unwrap(), Method::GET, "/v1/projects").await, StatusCode::OK);
        assert_eq!(d.call(next["access_token"].as_str().unwrap(), Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED, "a refresh keeps the audience");
        // A spent refresh token used again: someone else has a copy (OAuth 2.1), so the whole
        // connection is revoked, the fresh tokens with it, and it says why.
        let reuse = d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client_id)]).await;
        assert_eq!(reuse.1["error"], "invalid_grant", "refresh tokens rotate");
        assert_eq!(d.via_mcp(next["access_token"].as_str().unwrap(), Method::GET, "/v1/projects").await, StatusCode::UNAUTHORIZED);
        let grant = next["grant_id"].as_str().unwrap();
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
        assert!(g["revoked_why"].as_str().is_some_and(|w| w.contains("used again")), "{g}");
    }
    {
        // An MCP client known by its metadata document (MCP 2025-11-25: its client_id is the document's
        // URL) connects without registering; a document that names another client is refused.
        let d = Daemon::new(50);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (b1, b2, b3, b4) = (base.clone(), base.clone(), base.clone(), base.clone());
        let docs = Router::new()
            .route("/client.json", get(move || async move { axum::Json(json!({ "client_id": format!("{b1}/client.json"), "client_name": "Doc Client", "redirect_uris": ["http://127.0.0.1:43111/cb"] })) }))
            .route("/liar.json", get(move || async move { axum::Json(json!({ "client_id": format!("{b2}/other.json"), "redirect_uris": ["http://127.0.0.1:43111/cb"] })) }))
            // Draft -03: a confidential client's document, by its secret or by its only method.
            .route("/secret.json", get(move || async move { axum::Json(json!({ "client_id": format!("{b3}/secret.json"), "client_secret": "s", "redirect_uris": ["http://127.0.0.1:43111/cb"] })) }))
            .route("/basic.json", get(move || async move { axum::Json(json!({ "client_id": format!("{b4}/basic.json"), "token_endpoint_auth_methods_supported": ["client_secret_basic"], "redirect_uris": ["http://127.0.0.1:43111/cb"] })) }));
        tokio::spawn(async move { axum::serve(listener, docs).await.unwrap() });
        let id = format!("{base}/client.json");
        let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
        let (s, c) = d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/clients/{}", enc(&id)), None).await;
        assert_eq!((s, c["name"].as_str()), (StatusCode::OK, Some("Doc Client")), "{c}");
        // Refused: one naming another client, a confidential one, and an id with a user in it or not in
        // normal form (the URL fetched is the one compared).
        let userinfo = base.replace("http://", "http://u:p@");
        for doc in [format!("{base}/liar.json"), format!("{base}/secret.json"), format!("{base}/basic.json"), format!("{userinfo}/client.json"), format!("{base}/x/../client.json")] {
            let (s, e) = d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/clients/{}", enc(&doc)), None).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{doc}: {e}");
        }

        let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        // Its loopback redirect on whatever port the app listens on today (RFC 8252 7.3).
        let consent = json!({ "client_id": id, "redirect_uri": "http://127.0.0.1:50123/cb", "code_challenge": challenge, "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] });
        let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let code = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
        let (s, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", "http://127.0.0.1:50123/cb"), ("client_id", &id), ("code_verifier", verifier)]).await;
        assert_eq!(s, StatusCode::OK, "{tokens}");
        assert_eq!(d.call(tokens["access_token"].as_str().unwrap(), Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    }
    {
        // Open registration (RFC 7591) can't be flooded: a network registers at most 20 clients a minute
        // on a node, then 429 with Retry-After.
        let d = Daemon::new(50);
        let register = || d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "flood", "redirect_uris": ["http://127.0.0.1:9/cb"] })));
        for _ in 0..20 {
            assert_eq!(register().await.0, StatusCode::CREATED);
        }
        let (s, e) = register().await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("too_many_requests")), "{e}");
    }
    {
        // An OAuth connection that ended long ago is forgotten with its client (each `roll login` is a
        // connection and a client), so neither piles up; a scoped token stays listed.
        let d = Daemon::new(0);
        let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "roll CLI", "redirect_uris": [], "grant_types": ["urn:ietf:params:oauth:grant-type:device_code"] }))).await;
        let client_id = client["client_id"].as_str().unwrap();
        let (_, dev) = d.form("/v1/access/oauth/device_authorization", &[("client_id", client_id)]).await;
        let rules = json!({ "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
        let (_, ok) = d.call(OPERATOR, Method::POST, &format!("/v1/access/oauth/devices/{}", dev["user_code"].as_str().unwrap()), Some(rules)).await;
        let (_, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", dev["device_code"].as_str().unwrap()), ("client_id", client_id)]).await;
        let (_, scoped) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{scoped}"), None).await.0, StatusCode::OK);
        d.form("/v1/access/oauth/revoke", &[("token", tokens["refresh_token"].as_str().unwrap())]).await;
        assert_eq!(d.access.store.list_clients().unwrap().len(), 1);
        // Ended "0 days ago" is ended long enough here.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        d.access.store.prune(0).unwrap();
        let connection = ok["grant_id"].as_str().unwrap();
        assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{connection}"), None).await.0, StatusCode::NOT_FOUND);
        assert!(d.access.store.list_clients().unwrap().is_empty(), "its client went with it");
        assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{scoped}"), None).await.0, StatusCode::OK, "a scoped token stays listed");
    }
}

/// A website connects people with nothing to register (docs/mcp.md, "Connect your site"): its address
/// is its client id, the consent screen shows the name and icon its own page has, and a code only ever
/// goes back to that address, to a page made for it, with PKCE.
#[tokio::test]
async fn a_website_connects_with_its_own_address() {
    let png = b"\x89PNG\r\n\x1a\nthe rest".to_vec();
    let serve = async |page: &'static str| {
        let png = png.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let site = Router::new()
            .route("/", get(move || async move { axum::response::Html(page) }))
            // Called a PNG by its server, and it isn't one.
            .route("/fake.png", get(|| async { ([("content-type", "image/png")], "<svg onload=alert(1)>") }))
            .route("/icon.png", get(move || async move { png }));
        tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });
        base
    };
    let d = Daemon::new(50);
    d.people.add("usr_alice", "alice");
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    let site = serve("<head><meta property='og:site_name' content='Northwind'><link rel=apple-touch-icon href=/fake.png><link rel=icon href=/icon.png></head>").await;
    let (s, c) = d.as_user("usr_alice", Method::GET, &format!("/v1/access/oauth/clients/{}", enc(&format!("{site}/"))), None).await;
    assert_eq!((s, c["id"].as_str(), c["name"].as_str(), c["site"].as_bool()), (StatusCode::OK, Some(site.as_str()), Some("Northwind"), Some(true)), "{c}");
    assert!(c["logo"].as_str().is_some_and(|l| l.starts_with("data:image/png;base64,")), "{c}");
    // One that calls itself roll's is shown by its address, and roll itself is never a client.
    let posing = serve("<meta property='og:site_name' content='roll CLI'>").await;
    let (_, c) = d.as_user("usr_alice", Method::GET, &format!("/v1/access/oauth/clients/{}", enc(&posing)), None).await;
    assert_eq!((c["name"].as_str(), c["logo"].as_str()), (posing.strip_prefix("http://"), None), "{c}");
    assert_eq!(d.as_user("usr_alice", Method::GET, &format!("/v1/access/oauth/clients/{}", enc("http://localhost:3000")), None).await.0, StatusCode::BAD_REQUEST);

    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let consent = |redirect: &str, challenge: Option<&str>| {
        let mut c = json!({ "client_id": format!("{site}/"), "redirect_uri": redirect, "state": "s", "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] });
        if let Some(ch) = challenge {
            c["code_challenge"] = json!(ch);
        }
        c
    };
    let back = format!("{site}/api/roll/callback");
    for (redirect, ch) in [(format!("{posing}/api/roll/callback"), Some(challenge)), (format!("{site}/blog"), Some(challenge)), (format!("{back}?next=x"), Some(challenge)), (back.clone(), None)] {
        let (s, e) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent(&redirect, ch))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{redirect}: {e}");
    }
    let (s, out) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent(&back, Some(challenge)))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let redirect = out["redirect"].as_str().unwrap();
    assert!(redirect.starts_with(&format!("{back}?code=")), "{redirect}");
    let code = url::Url::parse(redirect).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
    // The address with or without its slash is the same client.
    let (s, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", &back), ("client_id", &format!("{site}/")), ("code_verifier", verifier)]).await;
    assert_eq!(s, StatusCode::OK, "{tokens}");
    let (s, again) = d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", tokens["refresh_token"].as_str().unwrap()), ("client_id", &site)]).await;
    assert_eq!(s, StatusCode::OK, "{again}");
    assert_eq!(d.call(again["access_token"].as_str().unwrap(), Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
}

/// Asking again when a client changes (docs/permissions.md, "When a client changes"): a
/// connection remembers what its client said it was when its person consented. A metadata
/// document read again unchanged changes nothing; once it says something else, the connection is
/// held (its access token 401 `client_changed`, its refresh token unspent and answered with the
/// approval), its audit row names the fields only, approving takes the client as it is now, and
/// declining revokes it. A registered client's new `software_version` (RFC 7592) holds it too.
#[tokio::test]
async fn a_changed_client_holds_its_connection_for_its_person() {
    let d = Daemon::with(0, |c| c.metadata_ttl = std::time::Duration::ZERO);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let id = format!("{base}/agent.json");
    let version = Arc::new(std::sync::Mutex::new("1.0.0".to_string()));
    let (v, id2) = (version.clone(), id.clone());
    let docs = Router::new().route(
        "/agent.json",
        get(move || {
            let (v, id) = (v.lock().unwrap().clone(), id2.clone());
            async move { axum::Json(json!({ "client_id": id, "client_name": "Agent", "redirect_uris": ["http://127.0.0.1:43120/cb"], "software_id": "agent", "software_version": v })) }
        }),
    );
    let read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let docs = docs.fallback({
        let read = read.clone();
        move || async move { read.store(true, std::sync::atomic::Ordering::SeqCst) }
    });
    tokio::spawn(async move { axum::serve(listener, docs).await.unwrap() });
    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let connect = |client: String, redirect: &'static str| {
        let (d, rules) = (&d, rules.clone());
        async move {
            let consent = json!({ "client_id": client, "redirect_uri": redirect, "code_challenge": challenge, "rules": rules });
            let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
            assert_eq!(s, StatusCode::OK, "{out}");
            let code = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
            let (s, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", &client), ("code_verifier", verifier)]).await;
            assert_eq!(s, StatusCode::OK, "{tokens}");
            tokens
        }
    };
    let refresh = |client: String, token: String| {
        let d = &d;
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", &token), ("client_id", &client)]).await }
    };
    let works = |token: String| {
        let d = &d;
        async move { d.call(&token, Method::GET, "/v1/workspace/projects", None).await }
    };
    // A client that nobody connected has nothing to refresh, and its document isn't read for that.
    let (s, e) = refresh(format!("{base}/other.json"), "rlor_none".into()).await;
    assert_eq!((s, read.load(std::sync::atomic::Ordering::SeqCst)), (StatusCode::BAD_REQUEST, false), "{e}");
    let tokens = connect(id.clone(), "http://127.0.0.1:43120/cb").await;
    let grant = tokens["grant_id"].as_str().unwrap().to_string();

    // Read again and the same: nothing changes (the refresh reads it, its cache being up).
    let (s, tokens) = refresh(id.clone(), tokens["refresh_token"].as_str().unwrap().into()).await;
    assert_eq!(s, StatusCode::OK, "{tokens}");
    assert_eq!(works(tokens["access_token"].as_str().unwrap().into()).await.0, StatusCode::OK);
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
    assert_eq!(list.as_array().unwrap().len(), 0, "{list}");

    // The agent was updated: its connection is held, its token says why and which approval.
    *version.lock().unwrap() = "1.1.0".into();
    let refresh_token = tokens["refresh_token"].as_str().unwrap().to_string();
    let (s, held) = refresh(id.clone(), refresh_token.clone()).await;
    assert_eq!((s, held["error"].as_str()), (StatusCode::BAD_REQUEST, Some("client_changed")), "{held}");
    assert_eq!(held["changed"], json!(["software_version"]));
    let approval = held["approval"].as_str().unwrap().to_string();
    let (s, denied) = works(tokens["access_token"].as_str().unwrap().into()).await;
    assert_eq!((s, denied["code"].as_str(), denied["approval"].as_str()), (StatusCode::UNAUTHORIZED, Some("client_changed"), Some(approval.as_str())), "one approval per change: {denied}");
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
    assert_eq!((g["client_changed"]["was"]["software_version"].as_str(), g["client_changed"]["now"]["software_version"].as_str()), (Some("1.0.0"), Some("1.1.0")), "{g}");
    // Its audit row names the fields, never a value.
    let log = d.audit_until("/v1/access/audit", |l| l.as_array().unwrap().iter().any(|e| e["method"] == "CLIENT")).await;
    let row = log.as_array().unwrap().iter().find(|e| e["method"] == "CLIENT").unwrap().clone();
    assert_eq!((row["decision"].as_str(), row["args"].clone(), row["approval"].as_str()), (Some("ask"), json!({ "changed": ["software_version"] }), Some(approval.as_str())));
    assert!(!row.to_string().contains("1.1.0") && !row.to_string().contains("1.0.0"), "{row}");

    // Approved: the connection takes the client as it is now, and the refresh token it kept works.
    let (s, a) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{approval}/approve"), None).await;
    assert_eq!((s, a["state"].as_str()), (StatusCode::OK, Some("used")), "{a}");
    assert_eq!(works(tokens["access_token"].as_str().unwrap().into()).await.0, StatusCode::OK);
    let (s, tokens) = refresh(id.clone(), refresh_token).await;
    assert_eq!(s, StatusCode::OK, "{tokens}");

    // Changed again and declined: the connection is revoked.
    *version.lock().unwrap() = "2.0.0".into();
    let (_, held) = refresh(id.clone(), tokens["refresh_token"].as_str().unwrap().into()).await;
    let approval = held["approval"].as_str().unwrap().to_string();
    assert_ne!(approval, a["id"].as_str().unwrap(), "a new version asks again");
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{approval}/deny"), None).await.0, StatusCode::OK);
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
    assert!(g["revoked_at"].is_i64(), "{g}");
    assert_eq!(works(tokens["access_token"].as_str().unwrap().into()).await.0, StatusCode::UNAUTHORIZED);
    let decided = d.audit_until("/v1/access/audit", |l| l.as_array().unwrap().iter().any(|e| e["method"] == "CLIENT" && e["decision"] == "revoke")).await;
    assert!(decided.as_array().unwrap().iter().any(|e| e["method"] == "CLIENT" && e["decision"] == "revoke" && e["args"]["changed"] == json!(["software_version"])), "{decided}");

    // A registered client's update (RFC 7592) with a new software_version holds its connection.
    let (s, reg) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Cursor", "redirect_uris": ["http://127.0.0.1:43121/cb"], "software_id": "cursor", "software_version": "3.1" }))).await;
    assert_eq!((s, reg["software_version"].as_str()), (StatusCode::CREATED, Some("3.1")), "{reg}");
    let client = reg["client_id"].as_str().unwrap().to_string();
    let tokens = connect(client.clone(), "http://127.0.0.1:43121/cb").await;
    let path = url::Url::parse(reg["registration_client_uri"].as_str().unwrap()).unwrap().path().to_string();
    let mut update = reg.clone();
    update["software_version"] = json!("3.2");
    for k in ["registration_access_token", "registration_client_uri", "client_id_issued_at"] {
        update.as_object_mut().unwrap().remove(k);
    }
    assert_eq!(d.call("rlcr_wrong", Method::PUT, &path, Some(update.clone())).await.0, StatusCode::UNAUTHORIZED);
    let (s, out) = d.call(reg["registration_access_token"].as_str().unwrap(), Method::PUT, &path, Some(update)).await;
    assert_eq!((s, out["client_id"].as_str(), out["software_version"].as_str()), (StatusCode::OK, Some(client.as_str()), Some("3.2")), "{out}");
    let (s, denied) = works(tokens["access_token"].as_str().unwrap().into()).await;
    assert_eq!((s, denied["code"].as_str(), denied["changed"].clone()), (StatusCode::UNAUTHORIZED, Some("client_changed"), json!(["software_version"])), "{denied}");
}

/// Step-up (MCP's `insufficient_scope` challenge): an OAuth connection's refused MCP call records
/// the one rule it needed; its person's consent adds that rule to the same connection (its old
/// token widens, nothing new is made, nothing else changes). The id is the only thing a client
/// carries: used once, its person's alone.
#[tokio::test]
async fn step_up_widens_the_connection() {
    let d = Daemon::new(0);
    d.people.add("usr_bob", "bob");
    let redirect = "http://127.0.0.1:33418/callback";
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Claude Code", "redirect_uris": [redirect] }))).await;
    let client_id = client["client_id"].as_str().unwrap();
    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let consent = |extra: Value| {
        let mut c = json!({ "client_id": client_id, "redirect_uri": redirect, "code_challenge": challenge, "resource": "http://127.0.0.1:7070/v1/mcp", "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
        c.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
        c
    };
    let d = &d;
    let tokens = |out: Value| async move {
        let url = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap();
        let code = url.query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
        d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", client_id), ("code_verifier", verifier), ("resource", "http://127.0.0.1:7070/v1/mcp")]).await.1
    };
    let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "rate_per_minute": 30 })))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let first = tokens(out).await;
    let (old, grant) = (first["access_token"].as_str().unwrap().to_string(), first["grant_id"].as_str().unwrap().to_string());

    // Refused, it carries a step-up: the rule it needed, on that resource.
    let (s, refused) = d.via_mcp_body(&old, Method::DELETE, "/v1/projects/pa").await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{refused}");
    let id = refused["step_up"].as_str().unwrap().to_string();
    // Never for access's own rules (tokens and approvals): one click wouldn't hand those out.
    let (s, own) = d.via_mcp_body(&old, Method::DELETE, &format!("/v1/access/tokens/{grant}")).await;
    assert!(s == StatusCode::FORBIDDEN && own["step_up"].is_null(), "{own}");
    let (s, view) = d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/step-ups/{id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{view}");
    assert_eq!((view["connection"]["id"].as_str(), &view["rule"]), (Some(grant.as_str()), &json!({ "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "delete": "allow" } })), "{view}");
    assert_eq!(d.as_user("usr_bob", Method::GET, &format!("/v1/access/oauth/step-ups/{id}"), None).await.0, StatusCode::BAD_REQUEST, "someone else's");

    // Allowed: the same connection, its old token widened, nothing new, its other settings kept.
    let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "step_up": id, "rules": [{ "product": "*", "resources": "*", "actions": { "admin": "allow" } }] })))).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let second = tokens(out).await;
    assert_eq!(second["grant_id"], grant.as_str(), "the same connection: {second}");
    assert_ne!(d.via_mcp(&old, Method::DELETE, "/v1/projects/pa").await, StatusCode::FORBIDDEN, "its old token widened too");
    assert_eq!(d.via_mcp(&old, Method::DELETE, "/v1/projects/pb").await, StatusCode::FORBIDDEN, "only on that resource, whatever the form sent");
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
    assert_eq!((g["rules"].as_array().map(Vec::len), g["rate_per_minute"].as_u64()), (Some(2), Some(30)), "{g}");
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
    assert_eq!(list["tokens"].as_array().unwrap().iter().filter(|g| g["kind"] == "oauth").count(), 1, "nothing new made: {list}");

    // Used once; a revoked connection's step-up is no one's.
    let (s, _) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "step_up": id })))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, again) = d.via_mcp_body(&old, Method::DELETE, "/v1/projects/pb").await;
    let next = again["step_up"].as_str().unwrap().to_string();
    d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{grant}"), None).await;
    let (s, e) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "step_up": next })))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
}

/// A rule can grant part of a resource, decided on what the product reads: a secrets folder (a
/// body's, spelled as roll secrets spells it, never hidden in an array body), one encryption key,
/// some secret keys, some indices of a search cluster; the search console is decided without its
/// body.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_can_grant_part_of_a_resource() {
    {
        // A secrets folder is the one the product reads (a body's when resolving, comparing or importing,
        // never `?path=`), spelled as roll secrets spells it (`/api/` is `/api`), or refused before
        // anyone is asked.
        let d = Daemon::new(50);
        let (token, _) = d.token(json!([{ "product": "secrets", "resources": "*", "paths": ["/api/"], "actions": { "reveal": "allow" } }]), json!({})).await;
        let resolve = "/v1/secrets/projects/pa/environments/development/resolve";
        let (s, out) = d.call(&token, Method::POST, resolve, Some(json!({ "path": "/api/stripe", "text": "x" }))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let (s, out) = d.call(&token, Method::POST, &format!("{resolve}?path=/api"), Some(json!({ "text": "x" }))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "the body's folder (none: /), not the query's: {out}");
        let (s, out) = d.call(&token, Method::POST, resolve, Some(json!({ "path": "//", "text": "x" }))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")), "{out}");
        assert_eq!(d.call(&token, Method::POST, "/v1/secrets/projects/pa/environments/development/diff", Some(json!({ "path": "/api", "dotenv": "A=1" }))).await.0, StatusCode::OK);
        // `/v1/access/check` says what the gate would: a folder secrets refuses is a deny.
        let (_, c) = d.call(&token, Method::POST, "/v1/access/check", Some(json!({ "method": "GET", "path": "/v1/secrets/projects/pa/environments/development/values?path=//" }))).await;
        assert_eq!(c["decision"], "deny", "{c}");
        // A .env import that replaces the folder deletes its other keys: delete, and write.
        let (writes, _) = d.token(json!([{ "product": "secrets", "resources": "*", "paths": ["/api"], "actions": { "write": "allow" } }]), json!({})).await;
        let import = "/v1/secrets/projects/pa/environments/development/import";
        assert_eq!(d.call(&writes, Method::POST, import, Some(json!({ "path": "/api", "dotenv": "A=1" }))).await.0, StatusCode::OK);
        assert_eq!(d.call(&writes, Method::POST, import, Some(json!({ "path": "/api", "dotenv": "A=1", "replace": true }))).await.0, StatusCode::FORBIDDEN);
        let (deletes, _) = d.token(json!([{ "product": "secrets", "resources": "*", "paths": ["/api"], "actions": { "delete": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&deletes, Method::POST, import, Some(json!({ "path": "/api", "dotenv": "A=1", "replace": true }))).await.0, StatusCode::FORBIDDEN, "and write");
        // The same fields as an array (a typed body takes them in order) hide them from the gate.
        let (s, out) = d.call(&writes, Method::POST, import, Some(json!(["A=1", null, "/api", false, null, false, true]))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_request")), "{out}");
    }
    {
        // A rule can grant one encryption key of a secrets project: its routes are decided key by key,
        // and the project's list stays shut to it (secrets doesn't filter the list by key yet).
        let d = Daemon::new(50);
        let (pay, _) = d.token(json!([{ "product": "secrets", "resources": [{ "id": "prj_a", "index": "payments" }], "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
        let encrypt = |key: &str| {
            let (d, t, path) = (&d, pay.clone(), format!("/v1/secrets/projects/prj_a/transit/{key}/encrypt"));
            async move { d.call(&t, Method::POST, &path, Some(json!({ "plaintext": "aGk=" }))).await.0 }
        };
        assert_eq!(encrypt("payments").await, StatusCode::OK);
        assert_eq!(encrypt("billing").await, StatusCode::FORBIDDEN);
        // The list lets it through: roll secrets shows it only the keys it names (its own test).
        assert_eq!(d.call(&pay, Method::GET, "/v1/secrets/projects/prj_a/transit", None).await.0, StatusCode::OK);
        // A rule on the whole project still reaches every key.
        let (all, _) = d.token(json!([{ "product": "secrets", "resources": [{ "id": "prj_a" }], "actions": { "write": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&all, Method::POST, "/v1/secrets/projects/prj_a/transit/billing/encrypt", Some(json!({ "plaintext": "aGk=" }))).await.0, StatusCode::OK);
    }
    {
        // A rule can grant some indices of a search cluster: index routes are decided name by name, the
        // cluster's own (the index list, the console) stay shut, and a remembered approval keeps to the
        // index it was about.
        let d = Daemon::new(50);
        let (logs, logs_id) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1", "index": "logs-*" }], "actions": { "read": "allow" } }]), json!({})).await;
        let search = |t: &str, index: &str| {
            let (d, t, path) = (&d, t.to_string(), format!("/v1/search/clusters/cl_1/indices/{index}/search"));
            async move { d.call(&t, Method::POST, &path, Some(json!({}))).await.0 }
        };
        assert_eq!(search(&logs, "logs-2025").await, StatusCode::OK);
        assert_eq!(search(&logs, "logs-*,-logs-old").await, StatusCode::OK);
        assert_eq!(search(&logs, "logs-a,users").await, StatusCode::FORBIDDEN);
        assert_eq!(search(&logs, "*").await, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&logs, Method::GET, "/v1/search/clusters/cl_1/indices", None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&logs, Method::POST, "/v1/search/clusters/cl_1/request", Some(json!({}))).await.0, StatusCode::FORBIDDEN);
        // A judgment list's routes are about its index, `roll-judgments-<name>`; the list of lists
        // answers the lists the grant reaches.
        let (shop, _) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1", "index": "roll-judgments-shop-*" }], "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&shop, Method::PUT, "/v1/search/clusters/cl_1/judgments/shop-a", Some(json!({}))).await.0, StatusCode::OK);
        assert_eq!(d.call(&shop, Method::GET, "/v1/search/clusters/cl_1/judgments/blog", None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&logs, Method::GET, "/v1/search/clusters/cl_1/judgments/shop-a", None).await.0, StatusCode::FORBIDDEN);
        let (s, v) = d.call(&shop, Method::GET, "/v1/search/clusters/cl_1/judgments", None).await;
        assert_eq!((s, &v["index_scope"]), (StatusCode::OK, &json!(["roll-judgments-shop-*"])), "{v}");
        // Tightened to what it used: the two expressions it searched, nothing else.
        // Who touched cl_1: the cluster and what's under it; an index alone; a pattern is literal.
        let who = |q: &str| {
            let (d, path) = (&d, format!("/v1/access/audit?{q}"));
            async move { d.call(OPERATOR, Method::GET, &path, None).await.1.as_array().unwrap().iter().map(|e| e["resource"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>() }
        };
        // The audit writer batches: wait for the searches' rows rather than a fixed time.
        // Both rows asserted below: the cluster's own (the later refusals) and an index's.
        d.audit_until("/v1/access/audit?resource=cl_1", |l| l.as_array().is_some_and(|a| ["cl_1", "cl_1/logs-2025"].iter().all(|r| a.iter().any(|e| e["resource"] == *r)))).await;
        let all = who("resource=cl_1").await;
        assert!(all.contains(&"cl_1".to_string()) && all.contains(&"cl_1/logs-2025".to_string()), "{all:?}");
        assert!(who("resource=cl_1/logs-2025&action=read").await.iter().all(|r| r == "cl_1/logs-2025"));
        assert!(who("resource=cl_%25").await.is_empty(), "a % is a percent sign");
        assert!(who("resource=CL_1").await.is_empty(), "exact, case and all");
        let (_, t) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{logs_id}/tighten"), None).await;
        assert_eq!(t["narrower"], true, "{t}");
        // An expression's exclusions aren't a rule's: what covers that request is its patterns.
        assert_eq!(t["rules"][0]["resources"], json!([{ "id": "cl_1", "index": "logs-*" }, { "id": "cl_1", "index": "logs-2025" }]), "{t}");
        // Applied only over the rules it was made from: a change in between is a conflict.
        let apply = |from: Value| {
            let (d, path) = (&d, format!("/v1/access/tokens/{logs_id}/tighten"));
            async move { d.call(OPERATOR, Method::POST, &path, Some(json!({ "from": from }))).await }
        };
        assert_eq!(apply(json!([{ "product": "search", "resources": "*", "actions": { "read": "allow" } }])).await.0, StatusCode::CONFLICT);
        let (s, g) = apply(t["from"].clone()).await;
        assert_eq!((s, &g["rules"]), (StatusCode::OK, &t["rules"]), "{g}");

        // Asked about one index and remembered: that index, not its neighbours.
        let (asker, _) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "read": "ask" } }]), json!({})).await;
        let (_, pending) = d.call(&asker, Method::POST, "/v1/search/clusters/cl_1/indices/logs-a/search", Some(json!({}))).await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        let (s, _) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "1h" }))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(search(&asker, "logs-a").await, StatusCode::OK);
        let (_, again) = d.call(&asker, Method::POST, "/v1/search/clusters/cl_1/indices/logs-b/search", Some(json!({}))).await;
        assert_eq!(again["code"], "approval_pending", "logs-b still asks: {again}");
        // A request says what made it (its User-Agent), and the log keeps it.
        d.send(&logs, Method::POST, "/v1/search/clusters/cl_1/indices/logs-ua/search", Some(json!({})), &[("user-agent", "roll-cli/0.9\tforged")]).await;
        let ua = d.audit_until("/v1/access/audit?resource=cl_1/logs-ua", |l| !l[0]["client"].is_null()).await;
        assert_eq!(ua[0]["client"], "roll-cli/0.9forged", "one line: {ua}");
    }
    {
        // The search console is decided from its route alone: the gate reads no body (a large `_bulk`
        // through it isn't refused as too large), and tells search whether the grant may also reveal
        // (`capable`), for a request search finds answers a credential.
        let d = Daemon::new(50);
        let (admin, _) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "admin": "allow" } }]), json!({})).await;
        let (both, _) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "admin": "allow", "reveal": "allow" } }]), json!({})).await;
        let big = json!({ "method": "POST", "path": "/_bulk", "body": "x".repeat(6 << 20) });
        let (s, v) = d.call(&admin, Method::POST, "/v1/search/clusters/cl_1/request", Some(big)).await;
        assert_eq!((s, v["reveal"].as_bool()), (StatusCode::OK, Some(false)), "{v}");
        let (s, v) = d.call(&both, Method::POST, "/v1/search/clusters/cl_1/request", Some(json!({ "method": "GET", "path": "/" }))).await;
        assert_eq!((s, v["reveal"].as_bool()), (StatusCode::OK, Some(true)), "{v}");
    }
    {
        // A rule limited to some secret keys: a request about one key is decided by it, a folder's
        // list, values and digest (answered key by key) let it through, and what's answered only
        // per environment and folder (a diff, health), a list or a create don't. Keys are secrets'
        // only.
        let d = Daemon::new(50);
        let (stripe, _) = d.token(json!([{ "product": "secrets", "resources": [{ "id": "prj_a" }], "environments": ["production"], "keys": ["STRIPE_KEY"], "actions": { "read": "allow", "reveal": "allow", "write": "allow" } }]), json!({})).await;
        let at = |rest: &str| format!("/v1/secrets/projects/prj_a/environments/production{rest}");
        assert_eq!(d.call(&stripe, Method::GET, &at("/secrets/STRIPE_KEY/value"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&stripe, Method::GET, &at("/secrets/DB_PASSWORD/value"), None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&stripe, Method::PUT, &at("/secrets/STRIPE_KEY"), Some(json!({ "value": "x" }))).await.0, StatusCode::OK);
        assert_eq!(d.call(&stripe, Method::PUT, &at("/secrets/DB_PASSWORD"), Some(json!({ "value": "x" }))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.call(&stripe, Method::GET, &at("/values"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&stripe, Method::GET, &at("/secrets"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&stripe, Method::GET, "/v1/secrets/projects/prj_a/health", None).await.0, StatusCode::FORBIDDEN);
        // A watch's digest is worked out over its keys; a diff of the whole folder says why not:
        // the folder, never a key.
        assert_eq!(d.call(&stripe, Method::GET, &at("/digest?path=/api"), None).await.0, StatusCode::OK);
        let (s, why) = d.call(&stripe, Method::POST, &at("/diff"), Some(json!({ "path": "/api", "text": "" }))).await;
        let why = why["error"].as_str().unwrap_or_default().to_string();
        assert_eq!(s, StatusCode::FORBIDDEN);
        assert!(why.contains("only some keys of production:/api; a diff reads the whole folder") && !why.contains("STRIPE"), "{why}");
        assert_eq!(d.call(&stripe, Method::GET, "/v1/secrets/projects/prj_a/environments/staging/secrets/STRIPE_KEY/value", None).await.0, StatusCode::FORBIDDEN);
        let (s, _) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "x", "rules": [{ "product": "postgres", "resources": "*", "keys": ["A"], "actions": { "read": "allow" } }] }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // An approval of one key's reveal, remembered, is that key's rule: the next key asks again.
        let (asks, id) = d.token(json!([{ "product": "secrets", "resources": [{ "id": "prj_a" }], "environments": ["production"], "actions": { "reveal": "ask" } }]), json!({})).await;
        let (_, pending) = d.call(&asks, Method::GET, &at("/secrets/STRIPE_KEY/value?path=/api"), None).await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "1h" }))).await.0, StatusCode::OK);
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
        assert_eq!(g["temporary"][0]["rule"]["keys"], json!(["STRIPE_KEY"]), "{g}");
        assert_eq!(d.call(&asks, Method::GET, &at("/secrets/STRIPE_KEY/value?path=/api"), None).await.0, StatusCode::OK);
        let (s, out) = d.call(&asks, Method::GET, &at("/secrets/DB_PASSWORD/value?path=/api"), None).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
    }
}

/// The policy's `oauth_clients`: a client it leaves out can't be consented to, sign a device in,
/// refresh, or use the connection it already has (at once, nothing revoked), and it's back when
/// the list allows it again.
#[tokio::test]
async fn only_the_clients_the_policy_lists_connect() {
    let d = Daemon::new(0);
    let redirect = "http://127.0.0.1:43113/callback";
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Claude Code", "redirect_uris": [redirect] }))).await;
    let client_id = client["client_id"].as_str().unwrap();
    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let consent = json!({ "client_id": client_id, "redirect_uri": redirect, "code_challenge": challenge, "resource": "http://127.0.0.1:7070/v1/mcp", "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "search", "resources": "*", "actions": { "read": "allow" } }] });
    let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent.clone())).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let code = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.to_string();
    let (_, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", client_id), ("code_verifier", verifier), ("resource", "http://127.0.0.1:7070/v1/mcp")]).await;
    let (access, refresh) = (tokens["access_token"].as_str().unwrap(), tokens["refresh_token"].as_str().unwrap());
    assert_eq!(d.via_mcp(access, Method::GET, "/v1/projects").await, StatusCode::OK);
    // What the connection set up that acts later (a search alert rule) stops with it.
    let grant = d.via_mcp_body(access, Method::GET, "/v1/access").await.1["grant"]["id"].as_str().unwrap().to_string();
    let reaches = || d.access.grant_reaches(&grant, "search", "cluster", "cl_x", roll_auth::scope::Action::Read).unwrap();
    assert!(reaches());

    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "oauth_clients": ["claude.ai"] }))).await.0, StatusCode::OK);
    let (s, e) = d.via_mcp_body(access, Method::GET, "/v1/projects").await;
    assert!(s == StatusCode::UNAUTHORIZED && e.to_string().contains("policy"), "a loopback app isn't claude.ai: {s} {e}");
    assert!(!reaches(), "its client isn't allowed");
    let refused = d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client_id)]).await;
    assert_eq!(refused.1["error"], "unauthorized_client", "{}", refused.1);
    assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent)).await.0, StatusCode::FORBIDDEN);
    let (_, seen) = d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/clients/{client_id}"), None).await;
    assert!(seen["not_allowed"].is_string(), "the consent screen says so first: {seen}");
    let (_, dev) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "roll CLI", "redirect_uris": [], "grant_types": ["urn:ietf:params:oauth:grant-type:device_code"] }))).await;
    let start = d.form("/v1/access/oauth/device_authorization", &[("client_id", dev["client_id"].as_str().unwrap())]).await;
    assert_eq!(start.1["error"], "unauthorized_client", "devices need `device`: {}", start.1);

    // Allowed again: the connection works, its refresh token too (refusing it spent nothing).
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "oauth_clients": ["claude.ai", "localhost"] }))).await.0, StatusCode::OK);
    assert_eq!(d.via_mcp(access, Method::GET, "/v1/projects").await, StatusCode::OK);
    let (s, next) = d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", client_id)]).await;
    assert_eq!(s, StatusCode::OK, "{next}");
}

/// What an operator's token set up that acts later (a search alert rule) acts only while the gate
/// would honour the token (`Access::standing`, the gate's own test) and its rules allow it: a
/// live token reading the cluster does; one narrowed to another cluster, asking, not started yet,
/// revoked, expired, idle past the policy, a person's or unknown doesn't.
#[tokio::test]
async fn a_tokens_later_work_stops_when_the_gate_would_refuse_it() {
    use roll_access::Standing;
    use roll_auth::scope::Action;
    let d = Daemon::new(50);
    d.people.add("usr_alice", "alice");
    let read = |cluster: &str, answer: &str| json!([{ "product": "search", "resources": [{ "id": cluster }], "actions": { "read": answer } }]);
    let reaches = |id: &str| d.access.grant_reaches(id, "search", "cluster", "cl_x", Action::Read).unwrap();
    let now = code_sql::now_ms();
    let (_, live) = d.token(read("cl_x", "allow"), json!({})).await;
    let (_, other) = d.token(read("cl_y", "allow"), json!({})).await;
    let (_, asks) = d.token(read("cl_x", "ask"), json!({})).await;
    let (_, later) = d.token(read("cl_x", "allow"), json!({ "not_before": now + 3_600_000, "expires_at": now + 86_400_000 })).await;
    let (_, revoked) = d.token(read("cl_x", "allow"), json!({})).await;
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{revoked}"), None).await.0, StatusCode::OK);
    let (_, expires) = d.token(read("cl_x", "allow"), json!({ "expires_at": now + 3_600_000 })).await;
    let (_, hers) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "hers", "rules": read("cl_x", "allow") }))).await;
    assert!(reaches(&live) && reaches(&expires));
    // Expired: on a clock the test holds (`standing` is what `grant_reaches` asks).
    let e = d.access.store.get(&expires).unwrap();
    assert_eq!((d.access.standing(&e, now + 3_599_000).unwrap(), d.access.standing(&e, now + 3_600_000).unwrap()), (Standing::Honoured, Standing::Unusable));
    for (why, id) in [("another cluster", other.as_str()), ("ask", &asks), ("not started", &later), ("revoked", &revoked), ("a person's", hers["grant"]["id"].as_str().unwrap()), ("unknown", "grt_none")] {
        assert!(!reaches(id), "{why}");
    }
    // Idle past the policy: the gate's answer and the later work's are one test.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "max_idle_days": 30 }))).await.0, StatusCode::OK);
    let g = d.access.store.get(&live).unwrap();
    assert_eq!((d.access.standing(&g, now).unwrap(), d.access.standing(&g, now + 31 * 86_400_000).unwrap()), (Standing::Honoured, Standing::Idle));
    assert!(reaches(&live));
}

/// What a person or a token set up acts later only while they reach the resource, and a lookup that
/// failed is told from a no (`Access::person_reaches`, `grant_reaches`): what ends for good on a no
/// doesn't on that. What's allowed whatever the lookup would say stays a yes.
#[tokio::test]
async fn whether_someone_still_reaches_a_resource_says_when_it_couldnt_be_read() {
    use roll_auth::scope::Action;
    use std::sync::atomic::Ordering::SeqCst;
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let away = down.clone();
    let d = Daemon::with_resolvers(50, |_| {}, move |r| r.workspace = r.workspace.take().map(|w| Arc::new(Away(w, away)) as Arc<dyn Resolver>));
    for who in ["alice", "carol", "root"] {
        d.people.add(&format!("usr_{who}"), who);
    }
    d.people.set_admin("usr_root", true);
    let mine = d.workspace.create("usr_alice", "mine", "", None).unwrap();
    d.workspace.set_home(&roll_workspace::Actor::operator(), &mine.id, roll_workspace::Kind::Postgres, "pa", false).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &mine.id, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    d.workspace.set_home(&roll_workspace::Actor::operator(), &mine.id, roll_workspace::Kind::Search, "cl_shop", false).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &mine.id, roll_workspace::Kind::Search, "cl_shop", 0.0, 0.0).unwrap();
    let person = |user: &str| d.access.person_reaches(user, "search", "cluster", "cl_shop", Action::Read).map_err(|_| "unread");
    let database = |user: &str| d.access.person_reaches(user, "postgres", "postgres-project", "pa", Action::Read).map_err(|_| "unread");
    let grant = |id: &str| d.access.grant_reaches(id, "postgres", "postgres-project", "pa", Action::Read).map_err(|_| "unread");
    let read = |resources: Value| json!([{ "product": "postgres", "resources": resources, "actions": { "read": "allow" } }]);
    let (_, here) = d.token(read(json!([{ "project": mine.id }])), json!({})).await;
    let (_, all) = d.token(read(json!("*")), json!({})).await;
    assert_eq!([person("usr_alice"), person("usr_carol"), person("usr_root"), grant(&here), grant(&all)], [Ok(true), Ok(false), Ok(true), Ok(true), Ok(true)]);
    down.store(true, SeqCst);
    assert_eq!([person("usr_alice"), person("usr_root"), grant(&here), grant(&all)], [Err("unread"), Ok(true), Err("unread"), Ok(true)]);
    // A person's database is theirs through its home, which was read: the canvas doesn't matter.
    assert_eq!(database("usr_alice"), Ok(true));
    down.store(false, SeqCst);
    assert_eq!([person("usr_alice"), grant(&here)], [Ok(true), Ok(true)]);
    // The accounts didn't answer: whether they can still sign in is unknown.
    d.people.4.store(true, SeqCst);
    assert_eq!(person("usr_alice"), Err("unread"));
}

/// A device signs in with a code (RFC 8628, `roll login` over SSH): it registers without a
/// redirect, gets a short code, polls (too fast is `slow_down`), a person enters the code and
/// allows it, and its next poll takes the tokens, once. A token never looks a code up, wrong codes
/// are capped per caller, and a refused device is told so.
#[tokio::test]
async fn a_device_signs_in_with_a_code() {
    // The default interval (5 s): two polls in a row are always inside it, however slow the
    // machine, and an allowed, refused or expired request answers whatever the interval.
    let d = Daemon::new(0);
    let (_, meta) = d.call("", Method::GET, "/.well-known/oauth-authorization-server", None).await;
    assert!(meta["device_authorization_endpoint"].as_str().is_some_and(|e| e.ends_with("/v1/access/oauth/device_authorization")), "{meta}");
    let (s, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "roll CLI", "redirect_uris": [], "grant_types": ["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{client}");
    let client_id = client["client_id"].as_str().unwrap().to_string();
    let start = || {
        let (d, client_id) = (&d, client_id.clone());
        async move { d.form("/v1/access/oauth/device_authorization", &[("client_id", &client_id), ("scope", "development")]).await }
    };
    let (s, dev) = start().await;
    assert_eq!(s, StatusCode::OK, "{dev}");
    let user_code = dev["user_code"].as_str().unwrap().to_string();
    assert!(user_code.len() == 9 && user_code.as_bytes()[4] == b'-', "{user_code}");
    let device_code = dev["device_code"].as_str().unwrap().to_string();
    let poll = |code: String| {
        let client_id = client_id.clone();
        let d = &d;
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", &code), ("client_id", &client_id)]).await }
    };
    assert_eq!(poll(device_code.clone()).await.1["error"], "authorization_pending");
    assert_eq!(poll(device_code.clone()).await.1["error"], "slow_down", "polled within the interval");

    // A token never signs a device in, whatever its rules.
    let (token, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&token, Method::GET, &format!("/v1/access/oauth/devices/{user_code}"), None).await.0, StatusCode::FORBIDDEN);
    // The person types it as they like; the page shows what asks and from where.
    let typed = user_code.to_lowercase().replace('-', " ");
    let (s, seen) = d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/devices/{}", urlencoding(&typed)), None).await;
    assert_eq!((s, seen["client"]["name"].as_str(), seen["scope"].as_str()), (StatusCode::OK, Some("roll CLI"), Some("development")), "{seen}");
    let allow = json!({ "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let (s, ok) = d.call(OPERATOR, Method::POST, &format!("/v1/access/oauth/devices/{user_code}"), Some(allow.clone())).await;
    assert_eq!(s, StatusCode::OK, "{ok}");
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/oauth/devices/{user_code}"), Some(allow)).await.0, StatusCode::NOT_FOUND, "a code is used once");
    let (s, tokens) = poll(device_code.clone()).await;
    assert_eq!(s, StatusCode::OK, "{tokens}");
    assert_eq!(tokens["grant_id"], ok["grant_id"]);
    let access = tokens["access_token"].as_str().unwrap();
    assert_eq!(d.call(access, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    assert_eq!(d.call(access, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::FORBIDDEN, "only what was allowed");
    assert_eq!(poll(device_code).await.1["error"], "invalid_grant", "the tokens are taken once");

    // Refused: the device hears it.
    let (_, dev) = start().await;
    let refused = dev["user_code"].as_str().unwrap();
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/oauth/devices/{refused}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(poll(dev["device_code"].as_str().unwrap().to_string()).await.1["error"], "access_denied");

    // Only a client registered without a redirect signs devices in.
    let (_, redirecting) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "web app", "redirect_uris": ["http://127.0.0.1:9/cb"] }))).await;
    let (_, refused_client) = d.form("/v1/access/oauth/device_authorization", &[("client_id", redirecting["client_id"].as_str().unwrap())]).await;
    assert_eq!(refused_client["error"], "unauthorized_client", "{refused_client}");

    // Guessing: ten wrong codes a minute (the used code above was one), then 429 for every code,
    // a live one too, so nothing tells a hit from a miss.
    let (_, live) = start().await;
    for _ in 0..9 {
        assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/oauth/devices/BCDF-GHJK", None).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/oauth/devices/BCDF-GHJK", None).await.0, StatusCode::TOO_MANY_REQUESTS);
    let live = live["user_code"].as_str().unwrap();
    assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/oauth/devices/{live}"), None).await.0, StatusCode::TOO_MANY_REQUESTS);
}

fn urlencoding(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20")
}

/// A delivery: its headers and body.
type Sent = (Vec<(String, String)>, Vec<u8>);

/// Records what a sink would be sent; fails while `fail` is set.
#[derive(Default)]
struct FakeSink {
    sent: std::sync::Mutex<Vec<Sent>>,
    fail: std::sync::atomic::AtomicBool,
}

impl roll_access::sinks::SinkTransport for FakeSink {
    fn check(&self, url: &str) -> Result<(), String> {
        if url.starts_with("https://") { Ok(()) } else { Err("a sink is an https URL".into()) }
    }
    fn seal(&self, id: &str, secret: &str) -> Result<String, String> {
        Ok(format!("{id}|{secret}"))
    }
    fn open(&self, id: &str, sealed: &str) -> Result<String, String> {
        sealed.strip_prefix(&format!("{id}|")).map(str::to_string).ok_or_else(|| "sealed for another sink".into())
    }
    fn post(&self, _url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<Vec<u8>, String>> {
        let failing = self.fail.load(std::sync::atomic::Ordering::SeqCst);
        if !failing {
            self.sent.lock().unwrap().push((headers, body));
        }
        Box::pin(async move { if failing { Err("siem.example answered 503".to_string()) } else { Ok(Vec::new()) } })
    }
}

/// The audit log has changes as well as requests, keeps its days (pruned in batches), and streams to
/// a SIEM sink.
#[tokio::test(flavor = "multi_thread")]
async fn the_audit_log_keeps_changes_for_its_days_and_streams_them() {
    {
        // Changes are in the audit log as well as requests (GitHub's `personal_access_token.create`,
        // Stripe's key history): a token's log tells who made, changed and revoked it, a person's own
        // change names them, the policy's says who set it, and a grant's own request isn't written twice.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        let read = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]);
        let (_, made) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": read }))).await;
        let id = made["grant"]["id"].as_str().unwrap().to_string();
        assert_eq!(d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(json!({ "name": "ci-2" }))).await.0, StatusCode::OK);
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{id}"), None).await.0, StatusCode::OK);
        let story = |log: &Value| log.as_array().unwrap().iter().filter(|e| e["source"] == "access").map(|e| (e["decision"].as_str().unwrap().to_string(), e["args"]["by"].as_str().unwrap_or_default().to_string())).collect::<Vec<_>>();
        let log = d.audit_until(&format!("/v1/access/audit?grant={id}"), |l| story(l).len() >= 3).await;
        let mut got = story(&log);
        got.sort();
        assert_eq!(got, [("change", "operator"), ("create", "operator"), ("revoke", "operator")].map(|(a, b)| (a.to_string(), b.to_string())), "{log}");

        let (_, hers) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "mine", "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] }))).await;
        let hers = hers["grant"]["id"].as_str().unwrap().to_string();
        let log = d.audit_until(&format!("/v1/access/audit?grant={hers}"), |l| !story(l).is_empty()).await;
        assert_eq!(story(&log), [("create".to_string(), "usr_alice".to_string())], "{log}");
        // A change to a token isn't something it did: its last day's activity stays empty.
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
        let row = list["tokens"].as_array().unwrap().iter().find(|g| g["id"] == hers.as_str()).unwrap().clone();
        assert_eq!(row["activity"], json!({ "allowed": 0, "denied": 0, "asked": 0 }), "{row}");

        // A grant that manages tokens: its request is the gate's row, not a second one.
        let (admin, admin_id) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }]), json!({})).await;
        let (s, sub) = d.call(&admin, Method::POST, "/v1/access/tokens", Some(json!({ "name": "sub", "rules": read }))).await;
        assert_eq!(s, StatusCode::CREATED, "{sub}");
        let log = d.audit_until(&format!("/v1/access/audit?grant={admin_id}"), |l| l.as_array().unwrap().iter().any(|e| e["source"] == "api" && e["route"] == "/v1/access/tokens")).await;
        assert!(log.as_array().unwrap().iter().any(|e| e["source"] == "api" && e["status"] == 201), "the gate's row: {log}");
        let sub_id = sub["grant"]["id"].as_str().unwrap();
        let (_, sub_log) = d.call(OPERATOR, Method::GET, &format!("/v1/access/audit?grant={sub_id}"), None).await;
        assert!(sub_log.as_array().unwrap().iter().all(|e| e["source"] != "access"), "{sub_log}");

        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "max_days": 90 }))).await.0, StatusCode::OK);
        let log = d.audit_until("/v1/access/audit", |l| l.as_array().unwrap().iter().any(|e| e["decision"] == "policy")).await;
        assert!(log.as_array().unwrap().iter().any(|e| e["decision"] == "policy" && e["args"]["by"] == "operator"), "{log}");
    }
    {
        // The audit log keeps its days and drops what's older, however much there is (in batches, so a
        // big prune never holds the database).
        let d = Daemon::new(50);
        let day = 24 * 3600 * 1000;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let row = |n: i64, at: i64| roll_access::store::AuditEvent {
            id: format!("aud_{n:06}"),
            at,
            grant_id: None,
            grant_name: None,
            source: "api".into(),
            tool: None,
            method: "GET".into(),
            route: "/v1/projects".into(),
            product: Some("postgres".into()),
            action: Some("read".into()),
            resource: None,
            decision: "allow".into(),
            approval: None,
            status: 200,
            args: None,
            ip: None,
            duration_ms: 1,
            client: None,
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        };
        // One more than a prune's batch (store.rs `PRUNE_BATCH`), so it takes two.
        for n in 0..5_001 {
            d.access.store.audit(&row(n, now - 91 * day + n));
        }
        for n in 0..3 {
            d.access.store.audit(&row(100_000 + n, now - day));
        }
        d.access.store.prune(90).unwrap();
        let (_, kept) = d.call(OPERATOR, Method::GET, "/v1/access/audit?limit=1000", None).await;
        assert_eq!(kept.as_array().map(Vec::len), Some(3), "only the last 90 days");
        // A NUL (a path's `%00`) is dropped from what's kept, never the row (Postgres refuses NULs).
        let mut nul = row(200_000, now);
        nul.resource = Some("prj_\0x".into());
        assert!(d.access.store.queue_audit(nul).is_none());
        assert!(d.access.store.flush_audit(std::time::Duration::from_secs(5)));
        let (_, kept) = d.call(OPERATOR, Method::GET, "/v1/access/audit?resource=prj_x", None).await;
        assert_eq!(kept.as_array().map(Vec::len), Some(1), "{kept}");
    }
    {
        // The audit log streams to a SIEM: only the operator adds a sink; rows arrive in order, signed
        // with the secret shown once, each once; a failed batch is kept for later.
        let d = Daemon::new(50);
        let fake = Arc::new(FakeSink::default());
        let _ = d.access.sinks.set(fake.clone());
        let (token, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow", "read": "allow" } }]), json!({})).await;
        let new = json!({ "url": "https://siem.example/roll", "from_start": true });
        assert_eq!(d.call(&token, Method::POST, "/v1/access/audit/sinks", Some(new.clone())).await.0, StatusCode::FORBIDDEN, "a token never moves the log");
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/audit/sinks", Some(json!({ "url": "http://siem.example" }))).await.0, StatusCode::BAD_REQUEST);
        let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/audit/sinks", Some(new)).await;
        assert_eq!(s, StatusCode::CREATED, "{made}");
        let (id, secret) = (made["sink"]["id"].as_str().unwrap().to_string(), made["secret"].as_str().unwrap().to_string());
        assert!(!d.call(OPERATOR, Method::GET, "/v1/access/audit/sinks", None).await.1.to_string().contains(&secret), "the secret is shown once");

        // Rows old enough to have settled (a row is written just after its request).
        let old = code_sql::now_ms() - 60_000;
        let row = |n: i64| roll_access::store::AuditEvent {
            id: format!("aud_{n:03}"),
            at: old + n,
            grant_id: None,
            grant_name: None,
            source: "api".into(),
            tool: None,
            method: "GET".into(),
            route: "/v1/projects".into(),
            product: Some("postgres".into()),
            action: Some("read".into()),
            resource: None,
            decision: "allow".into(),
            approval: None,
            status: 200,
            args: None,
            ip: None,
            duration_ms: 1,
            client: None,
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        };
        let mut worker = d.access.sink_worker();
        for n in 0..3 {
            d.access.store.audit(&row(n));
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("audit wakes the sink worker");
        assert!(d.access.sink_delay().unwrap() < std::time::Duration::from_secs(1));
        fake.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 1));
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/audit/sinks", None).await;
        assert_eq!((list[0]["status"].as_str(), list[0]["error"].as_str()), (Some("error"), Some("siem.example answered 503")));
        // Kept for later: once the retry is due, the same rows go.
        fake.fail.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 0), "not before its retry");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/audit/sinks/{id}/retry"), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(d.access.sweep_sinks().await.unwrap(), (1, 0));
        let (headers, body) = fake.sent.lock().unwrap()[0].clone();
        let h = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(h("x-roll-sink"), id);
        assert_eq!(h("x-roll-signature-256"), roll_access::sinks::signature(&secret, h("x-roll-timestamp").parse().unwrap(), &body));
        let sent: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(ids(&sent["events"]), vec!["aud_000", "aud_001", "aud_002"]);
        // Nothing twice; the next rows next time.
        assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 0));
        d.access.store.audit(&row(3));
        assert_eq!(d.access.sweep_sinks().await.unwrap(), (1, 0));
        let sent: Value = serde_json::from_slice(&fake.sent.lock().unwrap()[1].1).unwrap();
        assert_eq!(ids(&sent["events"]), vec!["aud_003"]);
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/audit/sinks/{id}"), None).await.0, StatusCode::NO_CONTENT);
    }
}

/// Posts as rolld's sink transport does with `ROLL_ACCESS_SINK_ALLOW_PRIVATE` (no redirects, 10 s,
/// the answer read to 64 KiB), to the test's own collector on 127.0.0.1.
struct Loopback(reqwest::Client);

impl roll_access::sinks::SinkTransport for Loopback {
    fn check(&self, url: &str) -> Result<(), String> {
        if url.starts_with("http://127.0.0.1:") { Ok(()) } else { Err("a sink is on this machine here".into()) }
    }
    fn seal(&self, id: &str, secret: &str) -> Result<String, String> {
        Ok(format!("{id}|{}", secret.chars().rev().collect::<String>()))
    }
    fn open(&self, id: &str, sealed: &str) -> Result<String, String> {
        let rest = sealed.strip_prefix(&format!("{id}|")).ok_or("sealed for another sink")?;
        Ok(rest.chars().rev().collect())
    }
    fn post(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<Vec<u8>, String>> {
        let mut req = self.0.post(url).body(body);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        Box::pin(async move {
            let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
            let status = resp.status();
            let answer = resp.bytes().await.map_err(|e| e.to_string())?;
            if status.is_success() { Ok(answer[..answer.len().min(64 << 10)].to_vec()) } else { Err(format!("answered {status}")) }
        })
    }
    fn post_answered(&self, url: String, headers: Vec<(String, String)>, body: Vec<u8>) -> futures::future::BoxFuture<'static, Result<roll_access::sinks::Answered, String>> {
        let mut req = self.0.post(url).body(body);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        Box::pin(async move {
            let resp = req.send().await.map_err(|e| e.without_url().to_string())?;
            let status = resp.status().as_u16();
            let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_string);
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(roll_access::sinks::Answered { status, retry_after, body })
        })
    }
}

/// An audit sink of kind `otlp` (docs/permissions.md, "Audit sinks"): a collector gets OTLP/HTTP
/// JSON logs, a record a row with its chain `seq` and `hash` and never its arguments, the hourly
/// digest a record too, with its sealed header, which the sink's GET never shows; a 2xx whose
/// `partialSuccess` rejected records is never sent again (OTLP's rule): the cursor moves on, the
/// sink says `partial` with the collector's words, and the operator's feed hears of it. The sink
/// keeps that partial until a batch is taken whole; a 4xx holds the batch, with the collector's
/// message, until an admin skips it; a 503's `Retry-After` is when it goes again.
#[tokio::test(flavor = "multi_thread")]
async fn audit_rows_reach_an_otlp_collector_with_its_sealed_header() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
    let d = Daemon::with(50, |c| c.audit_key = roll_access::audit_chain::AuditKey::new("deployment-key-0123456789abcdef-0123"));
    let got: Arc<std::sync::Mutex<Vec<Sent>>> = Default::default();
    // What the collector answers: 1 takes it in part, 2 refuses it (400), 3 is busy (503), 0 takes it.
    let mode = Arc::new(AtomicU8::new(1));
    let (g, r) = (got.clone(), mode.clone());
    let collector = Router::new().route(
        "/v1/logs",
        post(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| async move {
            g.lock().unwrap().push((headers.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string())).collect(), body.to_vec()));
            match r.load(SeqCst) {
                1 => axum::Json(json!({ "partialSuccess": { "rejectedLogRecords": "2", "errorMessage": "over quota" } })).into_response(),
                2 => (StatusCode::BAD_REQUEST, axum::Json(json!({ "code": 3, "message": "log record\n too large" }))).into_response(),
                3 => (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")], "busy").into_response(),
                _ => axum::Json(json!({})).into_response(),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/logs", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, collector).await.unwrap() });
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).no_proxy().build().unwrap();
    let _ = d.access.sinks.set(Arc::new(Loopback(client)));

    let add = |body: Value| d.call(OPERATOR, Method::POST, "/v1/access/audit/sinks", Some(body));
    assert_eq!(add(json!({ "url": url, "headers": { "Authorization": "Bearer k" } })).await.0, StatusCode::BAD_REQUEST, "a webhook is signed instead");
    assert_eq!(add(json!({ "kind": "otlp", "url": url, "headers": { "Content-Type": "text/plain" } })).await.0, StatusCode::BAD_REQUEST, "roll sets it");
    let (s, made) = add(json!({ "kind": "otlp", "url": url, "from_start": true, "headers": { "Authorization": "Bearer otlp-key-1" } })).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert_eq!((&made["secret"], &made["sink"]["kind"], &made["sink"]["headers"]), (&Value::Null, &json!("otlp"), &json!(["authorization"])), "{made}");
    let id = made["sink"]["id"].as_str().unwrap().to_string();
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/audit/sinks", None).await;
    assert!(!list.to_string().contains("otlp-key-1") && !made.to_string().contains("otlp-key-1"), "{list}");

    // Two settled rows with arguments, then the hour's digest.
    let old = code_sql::now_ms() - 60_000;
    for n in 0..2 {
        let mut row = audit_row(n, old + n);
        row.args = Some(json!({ "sql": "select 'arg-value-1'" }));
        d.access.store.audit(&row);
    }
    let days90 = 90 * 86_400_000;
    assert!(d.access.store.sweep_audit_chain_at(old + 10, days90, days90).unwrap());

    // Taken only in part: never again (OTLP's rule), past it, and said so. On the chain a batch is
    // every committed row in `seq` order (the daemon's own rows too), with no wait to settle. The
    // rows this test's calls queued are written first: one the writer commits after the sweep is a
    // new row, rightly sent next time, which "nothing twice" below would take for the batch again.
    assert!(d.access.store.flush_audit(std::time::Duration::from_secs(5)));
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (1, 0));
    let batch: Value = serde_json::from_slice(&got.lock().unwrap()[0].1).unwrap();
    let n = batch["resourceLogs"][0]["scopeLogs"][0]["logRecords"].as_array().unwrap().len();
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/audit/sinks", None).await;
    assert_eq!((list[0]["status"].as_str(), list[0]["error"].as_str()), (Some("partial"), Some(format!("127.0.0.1 rejected 2 of {n} log records: over quota").as_str())), "{list}");
    // Never again: no row of the partly taken batch is sent twice. A row written since (this test's
    // own audited calls, such as the GET above) is new, and may rightly go in a later batch.
    d.access.sweep_sinks().await.unwrap();
    let seqs_of = |body: &[u8]| -> Vec<i64> {
        let v: Value = serde_json::from_slice(body).unwrap();
        v["resourceLogs"][0]["scopeLogs"][0]["logRecords"].as_array().map(|rs| rs.iter().filter_map(|r| r["attributes"].as_array()?.iter().find(|a| a["key"] == "seq")?["value"]["intValue"].as_str()?.parse().ok()).collect()).unwrap_or_default()
    };
    let bodies: Vec<Vec<u8>> = got.lock().unwrap().iter().map(|(_, b)| b.clone()).collect();
    let first = seqs_of(&bodies[0]);
    let later: Vec<i64> = bodies[1..].iter().flat_map(|b| seqs_of(b)).collect();
    assert!(first.iter().all(|s| !later.contains(s)), "nothing twice: {first:?} sent again in {later:?}");
    let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
    assert!(feed["events"].as_array().unwrap().iter().any(|e| e["kind"] == "sink_partial" && e["sink"] == id.as_str()), "{feed}");
    let sent = got.lock().unwrap().clone();

    let (headers, body) = &sent[0];
    let h = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    assert_eq!((h("authorization"), h("content-type")), (Some("Bearer otlp-key-1"), Some("application/json")));
    assert!(h("x-roll-signature-256").is_none() && h("x-roll-sink").is_none(), "the collector's key authenticates it");
    assert!(!String::from_utf8_lossy(body).contains("arg-value-1"), "never arguments");
    let logs: Value = serde_json::from_slice(body).unwrap();
    let resource = &logs["resourceLogs"][0];
    assert_eq!(resource["resource"]["attributes"], json!([{ "key": "service.name", "value": { "stringValue": "roll" } }]));
    assert_eq!(resource["scopeLogs"][0]["scope"]["name"], "roll.access");
    let records = resource["scopeLogs"][0]["logRecords"].as_array().unwrap();
    let attr = |r: &Value, k: &str| r["attributes"].as_array().unwrap().iter().find(|a| a["key"] == k).map(|a| a["value"].clone());
    // Their places in the chain, in order (the daemon's own rows among them).
    let seqs: Vec<i64> = records.iter().map(|r| attr(r, "seq").unwrap()["intValue"].as_str().unwrap().parse().unwrap()).collect();
    assert!(seqs.len() >= 3 && seqs.windows(2).all(|w| w[1] == w[0] + 1), "{logs}");
    assert!(records.iter().all(|r| attr(r, "hash").is_some() && attr(r, "args").is_none()), "{logs}");
    let first = records.iter().find(|r| attr(r, "id") == Some(json!({ "stringValue": "aud_000" }))).unwrap();
    assert_eq!((&first["timeUnixNano"], &first["body"]), (&json!((i128::from(old) * 1_000_000).to_string()), &json!({ "stringValue": "allow tool postgres_query (200)" })));
    assert_eq!(attr(first, "status"), Some(json!({ "intValue": "200" })));
    assert!(records.iter().any(|r| attr(r, "digest").is_some()), "the digest is a record too: {logs}");

    // A refused batch is held, with the collector's words, and the last partial is still said.
    let sink = || async { d.call(OPERATOR, Method::GET, "/v1/access/audit/sinks", None).await.1[0].clone() };
    let next_row = |n: i64, s: &Value| {
        let row = audit_row(n, s["cursor_at"].as_i64().unwrap() + 1);
        d.access.store.audit(&row);
    };
    next_row(10, &sink().await);
    mode.store(2, SeqCst);
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 1));
    let s = sink().await;
    assert_eq!((s["status"].as_str(), s["error"].as_str()), (Some("error"), Some("127.0.0.1 answered 400 Bad Request: log record too large")), "{s}");
    assert_eq!((&s["last_partial_rejected"], s["last_partial_at"].is_i64()), (&json!(2), true), "{s}");
    // Held, never skipped on its own; an admin skips it, audited, and only the operator.
    let skip = format!("/v1/access/audit/sinks/{id}/skip");
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 0), "it waits");
    d.people.add("usr_sam", "sam");
    assert_eq!(d.as_user("usr_sam", Method::POST, &skip, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::POST, &skip, None).await, (StatusCode::OK, json!({ "skipped": 1 })));
    assert_eq!(d.call(OPERATOR, Method::POST, &skip, None).await.0, StatusCode::CONFLICT, "nothing held now");
    let log = d.audit_until("/v1/access/audit?source=access", |l| l.to_string().contains("skip_sink_batch")).await;
    assert!(log.to_string().contains("skip_sink_batch"), "{log}");
    // A busy collector's Retry-After (0 here) is when it goes again, not 5 minutes later.
    next_row(11, &sink().await);
    mode.store(3, SeqCst);
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 1));
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (0, 1), "Retry-After: 0 goes again at once");
    // Taken whole: the last partial is over.
    mode.store(0, SeqCst);
    assert_eq!(d.access.sweep_sinks().await.unwrap(), (1, 0));
    let s = sink().await;
    assert_eq!((s["status"].as_str(), &s["last_partial_at"], &s["last_partial_rejected"]), (Some("ok"), &Value::Null, &Value::Null), "{s}");
}

/// An MCP call's audit row, `aud_<n>` at `at`, as roll-access records one.
fn audit_row(n: i64, at: i64) -> roll_access::store::AuditEvent {
    roll_access::store::AuditEvent {
        id: format!("aud_{n:03}"),
        at,
        grant_id: Some("tok_1".into()),
        grant_name: Some("ci".into()),
        source: "mcp".into(),
        tool: Some("postgres_query".into()),
        method: "POST".into(),
        route: "/v1/projects/{id}/query".into(),
        product: Some("postgres".into()),
        action: Some("read".into()),
        resource: Some("prj_a".into()),
        decision: "allow".into(),
        approval: None,
        status: 200,
        args: Some(json!({ "sql": "select 1", "a": [1, 2.5] })),
        ip: Some("192.0.2.1".into()),
        duration_ms: 3,
        client: None,
        user: None,
        connection: Some("conn_1".into()),
        rule: (n % 2 == 0).then_some(roll_access::decided::Decided::AskOtherwise),
        outcome: (n % 2 == 1).then(|| "tool_error".into()),
    }
}

/// The chain's key, as rolld derives it from `ROLL_SECRET_KEY`.
const CHAIN_KEY: &str = "deployment-key-0123456789abcdef-0123";

/// The rows `aud_<nnn>` a sink was sent, in order (the store's own rows left out).
fn sent_rows(fake: &FakeSink) -> Vec<String> {
    let sent = fake.sent.lock().unwrap();
    sent.iter()
        .flat_map(|(_, body)| serde_json::from_slice::<Value>(body).unwrap()["events"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect::<Vec<_>>())
        .filter(|id| id.len() == 7 && id.starts_with("aud_"))
        .collect()
}

/// With the chain on, a sink's cursor is the chain's `seq` (commit order, no gaps): a row written
/// late, with a time before rows already sent (held by a database failover, or from a node whose
/// clock lags), still reaches the sink, once. A sink made before the chain was on moves onto it.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_written_late_still_reaches_a_sink_on_the_chain() {
    let dir = tempfile::tempdir().unwrap();
    let open = |key: Option<&str>| {
        let config = Config { audit_key: key.and_then(roll_access::audit_chain::AuditKey::new), ..Config::default() };
        let access = Access::with_db(test_db(dir.path().join("access.db"), "access"), config, Resolvers::default()).unwrap();
        let fake = Arc::new(FakeSink::default());
        let _ = access.sinks.set(fake.clone());
        (access, fake)
    };
    let now = code_sql::now_ms();
    // Made with the chain off: its cursor is a time and id, and only settled rows go.
    let (before, fake) = open(None);
    let new = roll_access::sinks::NewSink { url: "https://siem.example/roll".into(), from_start: true, kind: Default::default(), headers: Default::default() };
    before.create_sink(new, "operator").unwrap();
    before.store.audit(&audit_row(1, now - 60_000));
    assert_eq!(before.sweep_sinks().await.unwrap(), (1, 0));
    assert_eq!(sent_rows(&fake), ["aud_001"]);

    // The chain on: the sink moves onto it, and rows go as they're committed, a late one too.
    let (access, fake) = open(Some(CHAIN_KEY));
    access.store.audit(&audit_row(2, now));
    access.store.audit(&audit_row(3, now - 120_000));
    assert_eq!(access.sweep_sinks().await.unwrap(), (1, 0));
    access.store.audit(&audit_row(4, now - 180_000));
    assert_eq!(access.sweep_sinks().await.unwrap(), (1, 0));
    assert_eq!(access.sweep_sinks().await.unwrap(), (0, 0), "nothing twice");
    assert_eq!(sent_rows(&fake), ["aud_002", "aud_003", "aud_004"]);
}

/// The audit writer keeps a batch the database refused (an outage, a failover) and writes it once
/// the database takes it again, however long that is: no row is dropped.
#[test]
fn audit_rows_the_database_refused_are_kept_until_it_takes_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = roll_access::store::Store::with_audit_key(test_db(dir.path().join("access.db"), "access"), roll_access::audit_chain::AuditKey::new(CHAIN_KEY)).unwrap();
    // The database refuses every audit row while its table is away.
    let db = test_db(dir.path().join("access.db"), "access");
    db.write(|c| c.execute("ALTER TABLE audit RENAME TO audit_away", ())).unwrap();
    let now = code_sql::now_ms();
    for n in 0..3 {
        assert!(store.queue_audit(audit_row(n, now + n)).is_none());
    }
    assert!(!store.flush_audit(std::time::Duration::from_millis(500)), "held while the database refuses them");
    db.write(|c| c.execute("ALTER TABLE audit_away RENAME TO audit", ())).unwrap();
    assert!(store.flush_audit(std::time::Duration::from_secs(10)), "written once it takes them");
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.rows == 3, "every row, chained: {v:?}");
}

/// rolld restarting keeps the audit log's chain: a store reopened on the same database with the
/// deployment's key verifies what the last one wrote and chains on from its head; with another key
/// nothing it signed is vouched for.
#[test]
fn the_audit_chain_verifies_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let open = |secret: &str| roll_access::store::Store::with_audit_key(test_db(dir.path().join("access.db"), "access"), roll_access::audit_chain::AuditKey::new(secret)).unwrap();
    let key = "deployment-key-0123456789abcdef-0123";
    let now = code_sql::now_ms();
    let (hour, days90) = (3_600_000, 90 * 86_400_000);
    {
        let store = open(key);
        for n in 0..3 {
            store.audit(&audit_row(n, now - hour + n));
        }
        assert!(store.sweep_audit_chain_at(now - hour + 10, days90, days90).unwrap());
    }
    let store = open(key);
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.rows == 4 && v.digests == 1, "what the last process wrote: {v:?}");
    for n in 10..13 {
        store.audit(&audit_row(n, now + n));
    }
    assert!(store.sweep_audit_chain_at(now + 20, days90, days90).unwrap());
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.rows == 8 && v.digests == 2 && v.through == Some(7), "chained on from its head: {v:?}");
    drop(store);
    let v = open("another-key-0123456789abcdef-01234567").verify_audit_chain().unwrap();
    assert!(!v.ok && v.broken.is_some(), "another key vouches for nothing: {v:?}");
}

/// The audit log is a hash chain roll signs hourly (docs/permissions.md, "Tamper evidence"): a row
/// edited or deleted in the database shows, and retention's cut doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn the_audit_log_is_a_chain_roll_signs() {
    let d = Daemon::with(50, |c| c.audit_key = roll_access::audit_chain::AuditKey::new("deployment-key-0123456789abcdef-0123"));
    let store = &d.access.store;
    let (hour, days90) = (3_600_000, 90 * 86_400_000);
    let now = code_sql::now_ms();
    let row = audit_row;
    // Three spells of rows, the sweeper signing after each (its clock moved): #1-3, digest #4,
    // #5-7, digest #8, #9-11, digest #12.
    for (i, at) in [now - 3 * hour, now - 3 * hour / 2, now].into_iter().enumerate() {
        for n in 0..3 {
            store.audit(&row(i as i64 * 10 + n, at + n));
        }
        assert!(store.sweep_audit_chain_at(at + 10, days90, days90).unwrap());
    }
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.rows == 12 && v.digests == 3 && v.through == Some(11), "{v:?}");

    // A row changed in the database: verify names it.
    let db = test_db(d._dir.path().join("access.db"), "access");
    let set = |resource: &str| db.write(|c| c.execute("UPDATE audit SET resource = ? WHERE seq = 6", [resource])).unwrap();
    set("prj_b");
    let v = store.verify_audit_chain().unwrap();
    let broken = v.broken.unwrap();
    assert_eq!((broken.reason.as_str(), broken.seq), ("edited", Some(6)), "{}", broken.detail);
    set("prj_a");
    assert!(store.verify_audit_chain().unwrap().ok);
    // How it ended is under the chain as the rest is: taken off, the row is no longer roll's.
    let ended = |code: Option<&str>| db.write(|c| c.execute("UPDATE audit SET outcome = ? WHERE seq = 6", [code])).unwrap();
    assert_eq!(store.audit_log(&Default::default()).unwrap().iter().filter(|e| e.outcome.as_deref() == Some("tool_error")).count(), 3);
    ended(None);
    assert_eq!(store.verify_audit_chain().unwrap().broken.map(|b| (b.reason, b.seq)), Some(("edited".into(), Some(6))));
    ended(Some("tool_error"));
    assert!(store.verify_audit_chain().unwrap().ok);

    // A row deleted: a gap.
    db.write(|c| c.execute("DELETE FROM audit WHERE seq = 2", ())).unwrap();
    let broken = store.verify_audit_chain().unwrap().broken.unwrap();
    assert_eq!((broken.reason.as_str(), broken.seq), ("missing", Some(2)), "{}", broken.detail);

    // Retention cuts at the newest digest older than the log's days (here two hours: digest #4),
    // which is then where the log starts; what's before it goes, and the log verifies again.
    assert!(store.sweep_audit_chain_at(now + 20, 2 * hour, days90).unwrap());
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.from == Some(4) && v.digests == 4, "{v:?}");
    assert_eq!(db.read(|c| c.query_row("SELECT COUNT(*) FROM audit WHERE seq < 4", (), |r| r.get::<_, i64>(0))).unwrap(), 0);
}

/// The policy's caps per person (gap review 9: rate limits are per grant, so 20 tokens got 20 times
/// the allowance): `max_tokens_per_person` refuses the token past it with a 409 counted in the write
/// that makes it, `max_rate_per_minute` refuses a token asked for with more (a consent gets it set),
/// and grants made before either keep working while the checkup names them.
#[tokio::test(flavor = "multi_thread")]
async fn caps_per_person_hold_new_grants_and_the_checkup_names_old_ones() {
    let d = Daemon::new(50);
    d.people.add("usr_ana", "ana");
    let read = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let make = |rate: Value| d.as_user("usr_ana", Method::POST, "/v1/access/tokens", Some(json!({ "name": "t", "rules": read, "rate_per_minute": rate })));
    let mut hers = Vec::new();
    for _ in 0..4 {
        let (s, made) = make(Value::Null).await;
        assert_eq!(s, StatusCode::CREATED, "{made}");
        hers.push(made["grant"]["id"].as_str().unwrap().to_string());
    }
    for bad in [json!({ "max_tokens_per_person": 0 }), json!({ "max_tokens_per_person": 101 }), json!({ "max_rate_per_minute": 0 })] {
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "max_tokens_per_person": 3, "max_rate_per_minute": 60 }))).await.0, StatusCode::OK);

    // Past the count: refused, naming the cap and how many she has.
    let (s, e) = make(json!(60)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("at most 3") && m.contains("you have 4") && m.contains("revoke")), "{e}");
    // Her old tokens still work; the checkup names each one's rate, and the least used one to revoke.
    assert_eq!(d.as_user("usr_ana", Method::PATCH, &format!("/v1/access/tokens/{}", hers[3]), Some(json!({ "name": "renamed" }))).await.0, StatusCode::OK);
    let (_, checkup) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    let over = |id: &str| checkup["tokens"].as_array().unwrap().iter().find(|c| c["grant"]["id"] == json!(id)).and_then(|c| c["findings"].as_array().unwrap().iter().find(|f| f["kind"] == "over_cap").map(|f| f["fix"].as_str().unwrap().to_string()));
    let mut fixes: Vec<_> = hers.iter().map(|id| over(id)).collect();
    fixes.sort();
    assert_eq!(fixes, [Some("limit_rate".to_string()), Some("limit_rate".into()), Some("limit_rate".into()), Some("revoke".into())], "one to revoke (she's one over), every one's rate: {checkup}");

    // Under the count: the rate is held to the cap, on a new token and a changed one.
    for id in &hers[..2] {
        assert_eq!(d.as_user("usr_ana", Method::DELETE, &format!("/v1/access/tokens/{id}"), None).await.0, StatusCode::OK);
    }
    for rate in [Value::Null, json!(61)] {
        let (s, e) = make(rate).await;
        assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().is_some_and(|m| m.contains("at most 60 requests a minute")), "{s} {e}");
    }
    assert_eq!(d.as_user("usr_ana", Method::PATCH, &format!("/v1/access/tokens/{}", hers[2]), Some(json!({ "rate_per_minute": null }))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(make(json!(60)).await.0, StatusCode::CREATED);
    // A consent isn't refused: its connection gets the cap.
    assert_eq!(d.as_user("usr_ana", Method::DELETE, &format!("/v1/access/tokens/{}", hers[2]), None).await.0, StatusCode::OK);
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Cursor", "redirect_uris": ["http://127.0.0.1:43113/cb"] }))).await;
    let consent = json!({ "client_id": client["client_id"], "redirect_uri": "http://127.0.0.1:43113/cb", "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "rules": read });
    assert_eq!(d.as_user("usr_ana", Method::POST, "/v1/access/oauth/authorize", Some(consent)).await.0, StatusCode::OK);
    let connection = d.access.store.live_of_user("usr_ana").unwrap().into_iter().find(|g| g.kind == "oauth").unwrap();
    assert_eq!(connection.rate_per_minute, Some(60));
}

/// A person's token that reaches what the policy has an admin approve waits for one (GitHub's
/// organization approval of fine-grained tokens): it doesn't work, says why, and only an admin
/// decides; widening an approved one waits again.
#[tokio::test(flavor = "multi_thread")]
async fn a_persons_token_past_the_policy_waits_for_an_admin() {
    let d = Daemon::new(50);
    d.people.add("usr_alice", "alice");
    // Made before the policy asked: it works, and an admin's checkup says it was never approved.
    let early_rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }]);
    let (_, early) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "early", "rules": early_rules }))).await;
    let early_id = early["grant"]["id"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approve_people": ["reveal", "admin"] }))).await.0, StatusCode::OK);
    let kinds = |list: &Value, id: &str| list["tokens"].as_array().unwrap().iter().find(|c| c["grant"]["id"] == json!(id)).map(|c| c["findings"].as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()).unwrap_or_default();
    let (_, admins) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!(kinds(&admins, &early_id).first().map(String::as_str), Some("unapproved"), "{admins}");
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{early_id}/approve"), None).await.0, StatusCode::OK);
    let (_, admins) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert!(!kinds(&admins, &early_id).iter().any(|k| k == "unapproved"), "approved now: {admins}");
    // Her OAuth connection past the policy waits too, as her tokens do.
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Cursor", "redirect_uris": ["http://127.0.0.1:43112/cb"] }))).await;
    let consent = json!({ "client_id": client["client_id"], "redirect_uri": "http://127.0.0.1:43112/cb", "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }] });
    assert_eq!(d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent)).await.0, StatusCode::OK);
    let (_, hers) = d.as_user("usr_alice", Method::GET, "/v1/access/tokens", None).await;
    let connection = hers["tokens"].as_array().unwrap().iter().find(|g| g["kind"] == "oauth" && g["pending"] == true).unwrap_or_else(|| panic!("{hers}"));
    // She allowed it herself, on the consent screen; a token she made is hers, but nobody's sign-in.
    let consented = |id: &Value| d.access.store.get(id.as_str().unwrap()).unwrap().consented;
    assert_eq!((consented(&connection["id"]), consented(&early["grant"]["id"])), (true, false));
    let read = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let reveal = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }]);
    // She's told first what waits (the builder and consent screen say so before she makes one).
    let (_, me) = d.as_user("usr_alice", Method::GET, "/v1/access", None).await;
    assert_eq!(me["approve_people"], json!(["reveal", "admin"]), "{me}");
    // Within the policy: it works at once.
    let (_, plain) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "reader", "rules": read }))).await;
    assert!(plain["grant"]["pending"].is_null(), "{plain}");
    // Past it: made, but waiting.
    let (s, made) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "revealer", "rules": reveal }))).await;
    assert_eq!((s, made["grant"]["pending"].as_bool()), (StatusCode::CREATED, Some(true)), "{made}");
    let (token, id) = (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string());
    let (s, e) = d.call(&token, Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("pending_approval")), "{e}");
    // On MCP too: a 403, so an OAuth client doesn't send her through sign-in again.
    let (s, e) = d.call(&token, Method::POST, "/v1/mcp", Some(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("pending_approval")), "{e}");
    // What the admin will decide doesn't change under them.
    assert_eq!(d.as_user("usr_alice", Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(json!({ "rules": [{ "product": "*", "resources": "*", "actions": { "admin": "allow" } }] }))).await.0, StatusCode::CONFLICT);
    // It leads an admin's checkup; hers doesn't list it (she sees it waits, and it isn't hers to decide).
    let (_, admins) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    let first = admins["tokens"].as_array().unwrap().iter().find(|c| c["grant"]["id"] == json!(id)).map(|c| c["findings"][0]["kind"].clone());
    assert_eq!(first, Some(json!("pending")), "{admins}");
    let (_, hers) = d.as_user("usr_alice", Method::GET, "/v1/access/checkup", None).await;
    assert!(hers["tokens"].as_array().unwrap().iter().all(|c| c["findings"].as_array().unwrap().iter().all(|f| f["kind"] != "pending")), "{hers}");
    // She can't approve her own, nor can a token; an admin can.
    assert_eq!(d.as_user("usr_alice", Method::POST, &format!("/v1/access/tokens/{id}/approve"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(plain["token"].as_str().unwrap(), Method::POST, &format!("/v1/access/tokens/{id}/approve"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{id}/approve"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK, "approved, it works");
    // Who decided is kept, and the audit log has it (GitHub's request_approved).
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
    assert_eq!(g["decided_by"].as_str(), Some("operator"), "{g}");
    let log = d.audit_until(&format!("/v1/access/audit?grant={id}"), |l| l.as_array().is_some_and(|a| a.iter().any(|e| e["decision"] == "approve"))).await;
    assert!(log.as_array().unwrap().iter().any(|e| e["decision"] == "approve" && e["source"] == "access"), "{log}");
    // Widening the approved one past the policy waits again.
    let admin = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }]);
    let plain_id = plain["grant"]["id"].as_str().unwrap();
    let (_, widened) = d.as_user("usr_alice", Method::PATCH, &format!("/v1/access/tokens/{plain_id}"), Some(json!({ "rules": admin }))).await;
    assert_eq!(widened["pending"].as_bool(), Some(true), "{widened}");
    // Denied, it's revoked and says why; she hears both decisions.
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{plain_id}/deny"), None).await.0, StatusCode::OK);
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{plain_id}"), None).await;
    assert_eq!(g["revoked_why"].as_str(), Some("an admin denied it"), "{g}");
    // Mail goes out on its own tasks: wait for the last ones this checks.
    let mails = || d.people.1.lock().unwrap().clone();
    for _ in 0..50 {
        let got = mails();
        if got.iter().any(|m| m.contains("\"reader\" was denied")) && got.iter().any(|m| m.contains("waits for your approval: \"reader\"")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let got = mails();
    assert!(got.iter().any(|m| m.contains("\"revealer\" was approved")) && got.iter().any(|m| m.contains("\"reader\" was denied")), "{got:?}");
    // And an admin heard each time one waited.
    assert!(got.iter().any(|m| m == "usr_root: A roll token waits for your approval: \"revealer\" (alice)"), "{got:?}");
    assert!(got.iter().any(|m| m == "usr_root: A roll token waits for your approval: \"reader\" (alice)"), "{got:?}");
}

/// A signed-in user's own token acts as them (docs/permissions.md, "Users' own tokens"): it
/// reaches only what their account does, whatever its rules say; they see and manage only their
/// own tokens and decide their own token's approvals; and it stops when their account does.
async fn approve_with(d: &Daemon, who: &str, apr: &str, body: Value) -> (StatusCode, Value) {
    d.as_user(who, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(body)).await
}

/// The approval a request is waiting on now.
async fn next_asked(d: &Daemon) -> Value {
    for _ in 0..100 {
        if let Some(asked) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await.1.as_array().and_then(|l| l.first().cloned()) {
            return asked;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no approval appeared")
}

/// A token asks for one more rule for a while, saying why (docs/permissions.md, "Access
/// requests"): a person approves it, the policy's gates apply, and it's a rule until it lapses.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_asks_for_access_for_a_while() {
    let d = Daemon::new(50);
    let ask = json!({ "product": "postgres", "action": "delete", "resource": "pa", "for": "1h", "reason": "drop the scratch database I made" });
    // A token made never to ask a person doesn't ask for more either.
    let (fixed, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&fixed, Method::POST, "/v1/access/requests", Some(ask.clone())).await.0, StatusCode::FORBIDDEN);
    let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "workspace", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(json!({ "product": "postgres", "action": "delete", "for": "1y", "reason": "x" }))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/requests", Some(ask.clone())).await.0, StatusCode::BAD_REQUEST, "only a token asks");
    let tokens = json!({ "product": "access", "action": "admin", "for": "15m", "reason": "let me fix my own rules" });
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(tokens)).await.0, StatusCode::FORBIDDEN, "never tokens and approvals");
    // A whole environment's secrets (a folder's rule reaches every folder under it) for 8 hours at
    // most; one folder for longer.
    let secrets = |path: Option<&str>| json!({ "product": "secrets", "action": "read", "resource": "web", "environment": "production", "path": path, "for": "1d", "reason": "look into the outage" });
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(secrets(None))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(secrets(Some("/api")))).await.0, StatusCode::ACCEPTED);
    // The root spelled another way is the root: `//` would reach every folder.
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(secrets(Some("//")))).await.0, StatusCode::BAD_REQUEST);
    let (s, apr) = d.call(&token, Method::POST, "/v1/access/requests", Some(ask.clone())).await;
    assert_eq!((s, apr["state"].as_str(), apr["args"]["reason"].as_str()), (StatusCode::ACCEPTED, Some("pending"), Some("drop the scratch database I made")), "{apr}");
    assert!(apr["summary"].as_str().is_some_and(|s| s.contains("every environment")), "the person reads its whole reach: {apr}");
    let apr = apr["id"].as_str().unwrap().to_string();
    assert_eq!(d.call(&token, Method::POST, "/v1/access/requests", Some(ask)).await.1["id"], json!(apr), "the same request again is the one waiting");
    // It can't be approved for longer, and a token never decides it.
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "always" }))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.call(&token, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await.0, StatusCode::FORBIDDEN);
    // Decided anywhere (chat decides through the same call), it's the rule at once.
    assert_eq!(d.access.decide(&apr, true, "operator", None, None).unwrap().state, "approved");
    // Now it may, on that one database, for the hour; never another.
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pb", None).await.0, StatusCode::FORBIDDEN);
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
    assert_eq!(g["temporary"][0]["approval"], json!(apr), "{g}");

    // Under a two-person rule, what two people approved is usable: the gate doesn't ask again.
    d.people.add("usr_bob", "bob");
    d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": [{ "product": "postgres", "actions": ["delete"], "approvals": 2, "approvers": ["operator", "usr_bob"] }] }))).await;
    let ask = json!({ "product": "postgres", "action": "delete", "resource": "pc", "for": "15m", "reason": "and this one" });
    let apr = d.call(&token, Method::POST, "/v1/access/requests", Some(ask)).await.1["id"].as_str().unwrap().to_string();
    assert_eq!(d.access.decide(&apr, true, "operator", None, None).unwrap().state, "pending");
    assert_eq!(d.access.decide(&apr, true, "usr_bob", None, None).unwrap().state, "approved");
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pc", None).await.0, StatusCode::OK);
    // And the one approved by one person before the gate asks again.
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.1["code"], "approval_pending");
}

/// What roll's policy names needs several people (docs/permissions.md, "Two-person approvals"):
/// each approves once, the person whose token asked never counts, it stays pending until there
/// are enough, it's never remembered, and the product is told who approved it.
#[tokio::test(flavor = "multi_thread")]
async fn two_people_approve_what_the_policy_names() {
    let d = Daemon::new(50);
    for (u, h) in [("usr_alice", "alice"), ("usr_bob", "bob"), ("usr_carol", "carol")] {
        d.people.add(u, h);
    }
    d.people.set_admin("usr_bob", true);
    d.people.set_admin("usr_carol", true);
    let policy = |rules: Value| {
        let d = &d;
        async move { d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": rules }))).await }
    };
    assert_eq!(policy(json!([{ "product": "postgres", "approvals": 2, "approvers": ["usr_bob"] }])).await.0, StatusCode::BAD_REQUEST, "two approvals from one approver");
    assert_eq!(policy(json!([{ "product": "nope", "approvals": 2 }])).await.0, StatusCode::BAD_REQUEST);
    let (s, p) = policy(json!([{ "product": "postgres", "actions": ["delete"], "approvals": 2 }])).await;
    assert_eq!(s, StatusCode::OK, "{p}");

    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.1["approval"].as_str().unwrap().to_string();
    let approve = |who: &'static str, body: Value| {
        let (d, apr) = (&d, apr.clone());
        async move { d.as_user(who, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(body)).await }
    };
    // The operator's token isn't one person: it counts only where a rule names it.
    let (s, e) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    // One person isn't enough, and approves once; it can't be remembered.
    let (s, a) = approve("usr_bob", json!({})).await;
    assert_eq!((s, a["state"].as_str(), a["approved_by"].clone()), (StatusCode::OK, Some("pending"), json!(["usr_bob"])), "{a}");
    assert_eq!(a["gates"], json!([{ "approvals": 2, "approved": 1 }]), "what it still needs");
    // An admin acts as the operator and is still named (the page knows they've approved).
    let (_, me) = d.as_user("usr_bob", Method::GET, "/v1/access", None).await;
    assert_eq!((me["kind"].as_str(), me["user"]["id"].as_str()), (Some("operator"), Some("usr_bob")), "{me}");
    assert_eq!(approve("usr_bob", json!({})).await.0, StatusCode::CONFLICT);
    assert_eq!(approve("usr_carol", json!({ "remember": "1h" })).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.send(&token, Method::DELETE, "/v1/projects/pa", None, &[("x-roll-approval", &apr)]).await.1["code"], "approval_pending");
    // The second: it runs, and the product hears both.
    let (s, a) = approve("usr_carol", json!({})).await;
    assert_eq!((s, a["state"].as_str()), (StatusCode::OK, Some("approved")), "{a}");
    let (s, ran) = d.send(&token, Method::DELETE, "/v1/projects/pa", None, &[("x-roll-approval", &apr)]).await;
    assert_eq!((s, ran["approved"]["by"].clone()), (StatusCode::OK, json!(["usr_bob", "usr_carol"])), "{ran}");

    // A rule remembered for a while before a gate covered it asks again: the gate isn't skipped.
    policy(json!([])).await;
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pr", None).await.1["approval"].as_str().unwrap().to_string();
    assert_eq!(approve_with(&d, "usr_bob", &apr, json!({ "remember": "1h" })).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pr", None).await.0, StatusCode::OK, "remembered");
    policy(json!([{ "product": "postgres", "actions": ["delete"], "approvals": 2 }])).await;
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pr", None).await.1["code"], "approval_pending", "a gate came since");
    // Denied after one approval: denied.
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pd", None).await.1["approval"].as_str().unwrap().to_string();
    approve_with(&d, "usr_bob", &apr, json!({})).await;
    assert_eq!(d.as_user("usr_carol", Method::POST, &format!("/v1/access/approvals/{apr}/deny"), Some(json!({}))).await.1["state"], "denied");

    // Named approvers: only they count, and a named person who isn't an admin sees and decides it.
    policy(json!([{ "product": "postgres", "actions": ["delete"], "approvals": 1, "approvers": ["usr_carol", "usr_alice"] }])).await;
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pb", None).await.1["approval"].as_str().unwrap().to_string();
    let (s, e) = d.as_user("usr_bob", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("usr_carol")), "{e}");
    let (_, hers) = d.as_user("usr_alice", Method::GET, "/v1/access/approvals?state=pending", None).await;
    assert!(hers.as_array().unwrap().iter().any(|x| x["id"] == json!(apr)), "{hers}");
    assert_eq!(d.as_user("usr_alice", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await.1["state"], "approved");

    // A person's own token: someone else approves its request, never them.
    policy(json!([{ "product": "workspace", "actions": ["delete"], "approvals": 1 }])).await;
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "write": "allow", "delete": "ask" } }]);
    let (_, made) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "agent", "rules": rules }))).await;
    let hers = made["token"].as_str().unwrap().to_string();
    let (_, p) = d.call(&hers, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "scratch" }))).await;
    let (_, asked) = d.call(&hers, Method::DELETE, &format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap()), None).await;
    let apr = asked["approval"].as_str().unwrap_or_else(|| panic!("{asked}")).to_string();
    let (s, e) = d.as_user("usr_alice", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    assert_eq!(d.as_user("usr_bob", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({}))).await.1["state"], "approved");
}

/// What a header or a field makes `admin` is still what it was (docs/permissions.md, "Two-person
/// approvals"): a deploy past a freeze, or a change to production that lifts one, is held by a rule
/// about deploys, by a guardrail on them, and by an approval that names both.
#[tokio::test(flavor = "multi_thread")]
async fn a_deploy_past_a_freeze_is_held_as_a_deploy() {
    let d = Daemon::with_resolvers(50, |_| {}, |r| r.protected_fn("apps", |_, env| Some(env == "vault")));
    for (u, h) in [("usr_bob", "bob"), ("usr_carol", "carol")] {
        d.people.add(u, h);
        d.people.set_admin(u, true);
    }
    let policy = |p: Value| {
        let d = &d;
        async move { assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(p)).await.0, StatusCode::OK) }
    };
    let (token, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "write": "ask", "deploy": "ask", "admin": "ask" } }]), json!({})).await;
    let past = [("x-roll-override", "1")];
    let redeploy = |env: &str| format!("/v1/apps/services/svc_a/environments/{env}/redeploy");
    let card = |out: Value| {
        let d = &d;
        async move {
            assert_eq!(out["code"], "approval_pending", "{out}");
            d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", out["approval"].as_str().unwrap()), None).await.1
        }
    };

    // With no rule about it, one yes covers both actions, and says so; remembered, neither asks again.
    let asked = card(d.send(&token, Method::POST, &redeploy("staging"), Some(json!({})), &past).await.1).await;
    assert_eq!(asked["action"], "admin", "{asked}");
    assert!(asked["summary"].as_str().is_some_and(|s| s.starts_with("admin and write apps svc_a; goes past the deploy freeze ")), "{asked}");
    let id = asked["id"].as_str().unwrap().to_string();
    assert_eq!(approve_with(&d, "usr_bob", &id, json!({ "remember": "1h" })).await.0, StatusCode::OK);
    assert_eq!(d.send(&token, Method::POST, &redeploy("staging"), Some(json!({})), &past).await.0, StatusCode::OK);
    assert_eq!(d.send(&token, Method::POST, &redeploy("staging"), Some(json!({})), &past).await.0, StatusCode::OK, "remembered");
    // One person's yes from before the rule came.
    let before = card(d.send(&token, Method::POST, &redeploy("production"), Some(json!({})), &past).await.1).await["id"].as_str().unwrap().to_string();
    assert_eq!(approve_with(&d, "usr_bob", &before, json!({})).await.1["state"], "approved");

    policy(json!({ "approval_rules": [{ "product": "apps", "actions": ["deploy"], "approvals": 2 }] })).await;
    let again = card(d.send(&token, Method::POST, &redeploy("production"), Some(json!({})), &[past[0], ("x-roll-approval", &before)]).await.1).await;
    assert_eq!((again["action"].as_str(), again["state"].as_str()), (Some("deploy"), Some("pending")), "{again}");
    let environment = "/v1/apps/services/svc_a/environments/production".to_string();
    for (method, path, body, headers) in [(Method::POST, redeploy("production"), json!({ "message": "now" }), &past[..]), (Method::PUT, environment, json!({ "freeze": null }), &[][..])] {
        let send = |extra: Vec<(&'static str, String)>| {
            let (d, token, method, path, body) = (&d, &token, method.clone(), path.clone(), body.clone());
            async move {
                let all: Vec<(&str, &str)> = headers.iter().copied().chain(extra.iter().map(|(k, v)| (*k, v.as_str()))).collect();
                d.send(token, method, &path, Some(body), &all).await
            }
        };
        let asked = card(send(Vec::new()).await.1).await;
        assert_eq!(asked["action"], "deploy", "{path}: {asked}");
        assert!(asked["summary"].as_str().is_some_and(|s| s.starts_with("deploy and admin apps svc_a")), "{path}: {asked}");
        let id = asked["id"].as_str().unwrap().to_string();
        assert_eq!(approve_with(&d, "usr_bob", &id, json!({ "remember": "1h" })).await.0, StatusCode::BAD_REQUEST, "{path}: a rule's yes is given once");
        assert_eq!(approve_with(&d, "usr_bob", &id, json!({})).await.1["state"], "pending", "{path}: one of two");
        assert_eq!(send(vec![("x-roll-approval", id.clone())]).await.1["code"], "approval_pending", "{path}");
        assert_eq!(approve_with(&d, "usr_carol", &id, json!({})).await.1["state"], "approved", "{path}");
        assert_eq!(send(vec![("x-roll-approval", id)]).await.0, StatusCode::OK, "{path}");
    }

    // Asked at `write`, for that rule's people, it's `admin` still: a protected environment's takes
    // a fresh second factor, as every `admin` there does.
    policy(json!({ "approval_rules": [{ "product": "apps", "actions": ["write"], "approvals": 2 }] })).await;
    let written = card(d.send(&token, Method::POST, &redeploy("vault"), Some(json!({})), &past).await.1).await;
    assert_eq!((written["action"].as_str(), written["fresh_factor_required"].as_bool()), (Some("write"), Some(true)), "{written}");
    policy(json!({ "approval_rules": [] })).await;

    // A guardrail on deploys refuses it, and a token without `deploy` never gets there with `admin`.
    let (admin, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }]), json!({})).await;
    let (s, out) = d.send(&admin, Method::POST, &redeploy("production"), Some(json!({})), &past).await;
    assert_eq!((s, out["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("deploy")), "{out}");
    policy(json!({ "approval_rules": [], "never": [{ "product": "apps", "actions": ["deploy"] }] })).await;
    let (s, out) = d.send(&token, Method::POST, &redeploy("production"), Some(json!({})), &past).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{out}");
}

/// A credential made through storage's IAM API needs `reveal` before it's made (docs/permissions.md,
/// "Credentials in answers"); the API's other calls don't.
#[tokio::test]
async fn a_storage_credential_needs_reveal_before_it_is_made() {
    let d = Daemon::new(50);
    let path = "/v1/storage/iam";
    let rules = |actions: Value| json!([{ "product": "storage", "resources": "*", "actions": actions }]);
    let (asks, _) = d.token(rules(json!({ "read": "allow", "admin": "allow", "reveal": "ask" })), json!({})).await;
    let (never, _) = d.token(rules(json!({ "read": "allow", "admin": "allow" })), json!({})).await;
    for action in ["ListUsers", "CreateUser"] {
        for token in [&asks, &never] {
            let (s, out) = d.call(token, Method::POST, path, Some(json!({ "Action": action, "UserName": "ana" }))).await;
            assert_eq!(s, StatusCode::OK, "{action}: {out}");
        }
    }
    for action in ["CreateAccessKey", "CreateLoginProfile", "CreateVirtualMFADevice", "NotListed"] {
        let body = || Some(json!({ "Action": action, "UserName": "ana", "Password": "correct horse" }));
        let (s, out) = d.call(&never, Method::POST, path, body()).await;
        assert_eq!((s, out["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("reveal")), "{action}: {out}");
        let (_, out) = d.call(&asks, Method::POST, path, body()).await;
        assert_eq!(out["code"], "approval_pending", "{action}: {out}");
        let id = out["approval"].as_str().unwrap().to_string();
        let card = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await.1;
        assert_eq!(card["action"], "reveal", "{action}: {card}");
        assert!(!card.to_string().contains("correct horse"), "{action}: {card}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        let (s, out) = d.send(&asks, Method::POST, path, body(), &[("x-roll-approval", &id)]).await;
        assert_eq!(s, StatusCode::OK, "{action}: {out}");
    }
}

/// A presigned link takes what it does (docs/permissions.md): one to download, `reveal`; one to
/// upload, `write` too, which waits for a person where the rule asks.
#[tokio::test]
async fn a_presigned_upload_needs_write_too() {
    let d = Daemon::new(50);
    let path = "/v1/storage/buckets/logs/presign";
    let rules = |actions: Value| json!([{ "product": "storage", "resources": "*", "actions": actions }]);
    let (reads, _) = d.token(rules(json!({ "read": "allow", "reveal": "allow" })), json!({})).await;
    let (writes, _) = d.token(rules(json!({ "read": "allow", "reveal": "allow", "write": "allow" })), json!({})).await;
    let (asks, _) = d.token(rules(json!({ "read": "allow", "reveal": "allow", "write": "ask" })), json!({})).await;
    for body in [json!({ "key": "a.txt" }), json!({ "key": "a.txt", "method": null }), json!({ "key": "a.txt", "method": "GET" }), json!({ "key": "a.txt", "method": "get" })] {
        for token in [&reads, &writes, &asks] {
            let (s, out) = d.call(token, Method::POST, path, Some(body.clone())).await;
            assert_eq!(s, StatusCode::OK, "{body}: {out}");
        }
    }
    for method in ["PUT", "put"] {
        let body = || Some(json!({ "key": "a.txt", "method": method }));
        let (s, out) = d.call(&reads, Method::POST, path, body()).await;
        assert_eq!((s, out["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("write")), "{method}: {out}");
        let (s, out) = d.call(&writes, Method::POST, path, body()).await;
        assert_eq!(s, StatusCode::OK, "{method}: {out}");
        let (_, out) = d.call(&asks, Method::POST, path, body()).await;
        assert_eq!(out["code"], "approval_pending", "{method}: {out}");
        let id = out["approval"].as_str().unwrap().to_string();
        let card = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await.1;
        assert_eq!(card["action"], "write", "{method}: {card}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        let (s, out) = d.send(&asks, Method::POST, path, body(), &[("x-roll-approval", &id)]).await;
        assert_eq!(s, StatusCode::OK, "{method}: {out}");
    }
}

/// A link to a file hands out what's in it (docs/permissions.md): `read` as well as `reveal`, for a
/// token, an admin's session and `/check` alike. One to upload hands out nothing.
#[tokio::test]
async fn a_link_to_a_file_needs_read_too() {
    let d = Daemon::new(50);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let rules = |actions: Value| json!([{ "product": "storage", "resources": "*", "actions": actions }]);
    let (blind, _) = d.token(rules(json!({ "reveal": "allow", "write": "allow" })), json!({})).await;
    let (all, grant) = d.token(rules(json!({ "read": "allow", "reveal": "allow", "write": "allow" })), json!({})).await;
    let links = |bucket: &str| [("presign", json!({ "key": "a.txt" })), ("presign", json!({ "key": "a.txt", "method": "get" })), ("url", json!({ "key": "a.txt" }))].map(|(to, body)| (format!("/v1/storage/buckets/{bucket}/{to}"), body));
    let upload = || Some(json!({ "key": "a.txt", "method": "PUT" }));
    for (path, body) in links("logs") {
        let (s, out) = d.call(&blind, Method::POST, &path, Some(body.clone())).await;
        assert_eq!((s, out["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("read")), "{path} {body}: {out}");
        assert_eq!(d.call(&all, Method::POST, &path, Some(body)).await.0, StatusCode::OK, "{path}");
    }
    assert_eq!(d.call(&blind, Method::POST, "/v1/storage/buckets/logs/presign", upload()).await.0, StatusCode::OK);

    // One bucket nobody reads from.
    let never = json!({ "never": [{ "product": "storage", "resources": [{ "id": "logs" }], "actions": ["read"] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never)).await.0, StatusCode::OK);
    for (path, body) in links("logs") {
        for (_, out) in [d.call(&all, Method::POST, &path, Some(body.clone())).await, d.as_user("usr_root", Method::POST, &path, Some(body.clone())).await] {
            assert_eq!(out["code"], "policy_never", "{path} {body}: {out}");
        }
        let (_, check) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "POST", "path": path, "body": body, "token": grant }))).await;
        assert_eq!(check["guardrail"]["index"], 0, "{path} {body}: {check}");
    }
    for (path, body) in links("media") {
        assert_eq!(d.as_user("usr_root", Method::POST, &path, Some(body)).await.0, StatusCode::OK, "{path}: another bucket");
    }
    assert_eq!(d.call(&all, Method::POST, "/v1/storage/buckets/logs/presign", upload()).await.0, StatusCode::OK, "it reads nothing");
}

/// Storage settings whose answer holds keys: `admin` still changes and reads them, and only a token
/// that may `reveal` sees the keys (docs/permissions.md, "Credentials in answers").
#[tokio::test]
async fn storage_settings_show_their_keys_only_with_reveal() {
    let d = Daemon::new(50);
    let rules = |actions: Value| json!([{ "product": "storage", "resources": "*", "actions": actions }]);
    let set = Some(json!({ "jwt_issuer": "https://id.test" }));
    let worker = "/v1/storage/cdn/worker?secrets=true";
    for actions in [json!({ "admin": "allow" }), json!({ "admin": "allow", "reveal": "ask" })] {
        let (t, _) = d.token(rules(actions.clone()), json!({})).await;
        let (s, out) = d.call(&t, Method::PUT, "/v1/storage/api/auth", set.clone()).await;
        assert_eq!((s, &out["service_key"], &out["anon_key"]), (StatusCode::OK, &json!("[redacted]"), &json!("[redacted]")), "{actions}: {out}");
        assert_eq!(out["auth"]["jwt_issuer"], "https://id.test", "{actions}: {out}");
        let (s, out) = d.call(&t, Method::GET, worker, None).await;
        assert_eq!((s, &out["may"]), (StatusCode::OK, &json!([])), "{actions}: storage is told it may not: {out}");
        assert!(!out.to_string().contains("sign-"), "{actions}: {out}");
        assert_eq!(out["vars"]["ROLL_ORIGIN"], "https://s3.test", "{actions}: {out}");
    }
    let (sees, _) = d.token(rules(json!({ "admin": "allow", "reveal": "allow" })), json!({})).await;
    let (_, out) = d.call(&sees, Method::PUT, "/v1/storage/api/auth", set).await;
    assert_eq!(out["service_key"], "service-1", "{out}");
    let (_, out) = d.call(&sees, Method::GET, worker, None).await;
    assert_eq!((&out["may"], &out["vars"]["ROLL_CDN_PRESIGN_SECRET"]), (&json!(["reveal"]), &json!("sign-1")), "{out}");
}

/// Storage's credentials take what they may do (docs/permissions.md): a key or a session that reads,
/// `reveal`; any other, `write`, `delete` and `admin` too. The developer API's keys are `admin` and
/// `reveal`: its service key does everything.
#[tokio::test]
async fn storage_credentials_need_what_they_may_do() {
    let d = Daemon::new(50);
    let token = async |actions: &[&str]| {
        let actions: serde_json::Map<_, _> = actions.iter().map(|a| (a.to_string(), json!("allow"))).collect();
        d.token(json!([{ "product": "storage", "resources": "*", "actions": actions }]), json!({})).await.0
    };
    let needs = |v: &Value| v["needs"]["action"].as_str().unwrap_or_default().to_string();
    let reads = json!({ "name": "ci", "permission": "read" });
    let others = [json!({ "name": "ci", "permission": "write" }), json!({ "name": "ci", "permission": "admin" }), json!({ "name": "ci", "permission": "owner" }), json!({ "name": "ci" })];
    let all = token(&["read", "reveal", "write", "delete", "admin"]).await;
    let blind = token(&["read", "write", "delete", "admin"]).await;
    let opens = token(&["read", "reveal"]).await;
    let lacking = [(&["read", "reveal", "write", "delete"][..], "admin"), (&["read", "reveal", "write", "admin"], "delete"), (&["read", "reveal", "delete", "admin"], "write")];
    for path in ["/v1/storage/keys", "/v1/storage/roles/uploader/sessions"] {
        for t in [&all, &opens] {
            assert_eq!(d.call(t, Method::POST, path, Some(reads.clone())).await.0, StatusCode::OK, "{path}");
        }
        let (s, v) = d.call(&blind, Method::POST, path, Some(reads.clone())).await;
        assert_eq!((s, needs(&v)), (StatusCode::FORBIDDEN, "reveal".into()), "{path}: {v}");
        for body in &others {
            let (s, v) = d.call(&all, Method::POST, path, Some(body.clone())).await;
            assert_eq!(s, StatusCode::OK, "{path} {body}: {v}");
            for t in [&opens, &blind] {
                assert_eq!(d.call(t, Method::POST, path, Some(body.clone())).await.0, StatusCode::FORBIDDEN, "{path} {body}");
            }
            for (has, lacks) in lacking {
                let (s, v) = d.call(&token(has).await, Method::POST, path, Some(body.clone())).await;
                assert_eq!((s, needs(&v)), (StatusCode::FORBIDDEN, lacks.into()), "{path} {body}: {v}");
            }
        }
        // The refusal says all it takes, what's missing, and that one that only reads is there.
        for (t, missing, reads) in [(&opens, "write, delete and admin", "works without them"), (&token(lacking[0].0).await, "admin", "works without it"), (&blind, "reveal", "needs reveal alone")] {
            let (_, v) = d.call(t, Method::POST, path, Some(others[0].clone())).await;
            let says = v["error"].as_str().unwrap_or_default();
            assert!(says.contains(&format!(" needs write, delete, reveal and admin, and this token has no {missing}; ")), "{path}: {v}");
            assert!(says.contains(&format!(" that only reads {reads} (")) && says.contains("--permission read"), "{path}: {v}");
        }
    }
    let api = "/v1/storage/api";
    assert_eq!(d.call(&all, Method::GET, api, None).await.1["service_key"], "service-1");
    for (t, lacks) in [(&opens, "admin"), (&blind, "reveal")] {
        let (s, v) = d.call(t, Method::GET, api, None).await;
        assert_eq!((s, needs(&v)), (StatusCode::FORBIDDEN, lacks.into()), "{v}");
        assert!(v["error"].as_str().is_some_and(|e| e.ends_with(&format!("needs reveal and admin, and this token has no {lacks}"))), "{v}");
    }
}

/// A storage credential is held by the guardrails about each bucket it opens, for a token and an
/// admin's session alike: the ones it names, and every one an entry could be about when it names
/// none. One that can do nothing an entry keeps, for other buckets or in another account, is made,
/// and `/check` says the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_storage_credential_asks_the_guardrails_about_the_buckets_it_opens() {
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let away = down.clone();
    let d = Daemon::with_resolvers(50, |_| {}, move |r| r.workspace = r.workspace.take().map(|w| Arc::new(Away(w, away)) as Arc<dyn Resolver>));
    let shop = d.workspace.create("", "shop", "", None).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &shop.id, roll_workspace::Kind::Bucket, "receipts", 0.0, 0.0).unwrap();
    let all = json!([{ "product": "storage", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow", "admin": "allow" } }]);
    let (token, grant) = d.token(all, json!({})).await;
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let d = &d;
    let never = |entry: Value| async move { assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [entry] }))).await.0, StatusCode::OK) };
    // What the token gets: an admin's session and `/check` of the token have to agree.
    let (token, grant) = (token.as_str(), grant.as_str());
    let asked = |method: Method, path: String, body: Value| async move {
        let sent = || Some(body.clone()).filter(|b| !b.is_null());
        let (s, by_token) = d.call(token, method.clone(), &path, sent()).await;
        let (as_admin, _) = d.as_user("usr_root", method.clone(), &path, sent()).await;
        let mut ask = json!({ "method": method.as_str(), "path": path, "token": grant });
        if !body.is_null() {
            ask["body"] = body.clone();
        }
        let (c, check) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(ask)).await;
        assert_eq!(as_admin, s, "{path} {body}: an admin");
        let same = match s {
            StatusCode::OK => check["decision"] == "allow",
            StatusCode::FORBIDDEN => check["guardrail"]["index"] == 0 && by_token["code"] == "policy_never" && by_token["guardrail"]["index"] == 0,
            _ => c == s,
        };
        assert!(same, "{path} {body}: {by_token}, checked {check}");
        (s, by_token["error"].as_str().unwrap_or_default().to_string())
    };
    fn key(permission: &str, buckets: Value) -> Value {
        json!({ "name": "ci", "permission": permission, "buckets": buckets })
    }
    fn session(permission: &str, buckets: Value) -> Value {
        json!({ "permission": permission, "buckets": buckets })
    }
    let (keys, sessions) = ("/v1/storage/keys", "/v1/storage/roles/uploader/sessions");

    // One bucket nobody deletes from.
    never(json!({ "product": "storage", "resources": [{ "id": "logs" }], "actions": ["delete"] })).await;
    for (path, body) in [(keys, key as fn(&str, Value) -> Value), (sessions, session as fn(&str, Value) -> Value)] {
        for buckets in [json!(["logs"]), json!(["media", "logs"])] {
            let (s, why) = asked(Method::POST, path.into(), body("write", buckets.clone())).await;
            assert!(s == StatusCode::FORBIDDEN && why.contains("never delete storage logs"), "{path} {buckets}: {s} {why}");
        }
        // None named, or none roll can read: it opens that one too, and the refusal says the way on.
        for buckets in [Value::Null, json!([]), json!("media"), json!(["media", 1])] {
            let (s, why) = asked(Method::POST, path.into(), body("admin", buckets.clone())).await;
            assert!(s == StatusCode::FORBIDDEN && why.contains("--bucket <name>") && why.contains("(guardrail never[0], never delete storage logs)"), "{path} {buckets}: {s} {why}");
        }
        assert_eq!(asked(Method::POST, path.into(), body("write", json!(["media"]))).await.0, StatusCode::OK, "{path}: another bucket");
        assert_eq!(asked(Method::POST, path.into(), body("read", Value::Null)).await.0, StatusCode::OK, "{path}: it deletes nothing");
        assert_eq!(asked(Method::POST, format!("{path}?account=acme"), body("write", Value::Null)).await.0, StatusCode::OK, "{path}: another account's buckets");
        assert_eq!(d.call(OPERATOR, Method::POST, path, Some(body("write", Value::Null))).await.0, StatusCode::OK, "{path}: the operator's own token");
    }
    // The developer API's service key does everything in every bucket: its settings open without it,
    // saying which rule keeps it out and whose that is; a rotation, which would only show it, doesn't
    // run.
    let settings = [(Method::GET, "/v1/storage/api", Value::Null), (Method::PUT, "/v1/storage/api/auth", json!({}))];
    let both = |method: &Method, path: String, body: &Value| {
        let (method, sent) = (method.clone(), Some(body.clone()).filter(|b| !b.is_null()));
        async move { [d.call(token, method.clone(), &path, sent.clone()).await.1, d.as_user("usr_root", method, &path, sent).await.1] }
    };
    let without = |out: &Value, entry: &str| {
        let why = out["left_out"]["service_key"].as_str().unwrap_or_default();
        assert_eq!((&out["service_key"], &out["anon_key"]), (&json!("[redacted]"), &json!("anon-1")), "{out}");
        assert!(why.contains(&format!("only whoever holds roll's operator token can change that rule (guardrail never[0], {entry})")), "{out}");
    };
    for (method, path, body) in &settings {
        assert_eq!(asked(method.clone(), path.to_string(), body.clone()).await.0, StatusCode::OK, "{path}");
        for out in both(method, path.to_string(), body).await {
            without(&out, "never delete storage logs");
        }
        for out in both(method, format!("{path}?account=acme"), body).await {
            assert!(out["service_key"] == "service-1" && out["left_out"].is_null(), "{path}: another account's: {out}");
        }
    }
    let rotate = "/v1/storage/api/keys/rotate";
    let (s, why) = asked(Method::POST, rotate.into(), Value::Null).await;
    assert!(s == StatusCode::FORBIDDEN && why.contains("only whoever holds roll's operator token can change that rule (guardrail never[0], never delete storage logs)"), "{s} {why}");
    assert_eq!(asked(Method::POST, format!("{rotate}?account=acme"), Value::Null).await.0, StatusCode::OK);
    never(json!({ "product": "storage", "resources": [{ "id": "acme/logs" }], "actions": ["delete"] })).await;
    for (path, buckets, want) in [("?account=acme", json!(["logs"]), 403u16), ("?account=acme", Value::Null, 403), ("", json!(["logs"]), 200), ("", Value::Null, 200)] {
        assert_eq!(asked(Method::POST, format!("{keys}{path}"), key("write", buckets.clone())).await.0, want, "{path} {buckets}");
    }

    // A project's: a key that only reads opens what's in it, and what comes into it later.
    never(json!({ "product": "storage", "resources": [{ "project": shop.id }], "actions": ["read"] })).await;
    for (buckets, want) in [(json!(["receipts"]), 403u16), (Value::Null, 403), (json!(["media"]), 200)] {
        assert_eq!(asked(Method::POST, keys.into(), key("read", buckets.clone())).await.0, want, "{buckets}");
    }
    down.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(asked(Method::POST, keys.into(), key("read", json!(["media"]))).await.0, StatusCode::SERVICE_UNAVAILABLE, "which project it's in can't be read");
    down.store(false, std::sync::atomic::Ordering::SeqCst);

    // About all of storage: naming buckets is no way on, and the refusal doesn't say it is.
    never(json!({ "product": "storage", "actions": ["read"] })).await;
    for buckets in [json!(["media"]), Value::Null] {
        let (s, why) = asked(Method::POST, keys.into(), key("read", buckets.clone())).await;
        assert!(s == StatusCode::FORBIDDEN && !why.contains("--bucket"), "{buckets}: {s} {why}");
    }

    // The settings still open when it's what may be shown that's kept.
    never(json!({ "product": "storage", "actions": ["reveal"] })).await;
    let (method, path, body) = &settings[0];
    assert_eq!(asked(method.clone(), path.to_string(), body.clone()).await.0, StatusCode::OK);
    for out in both(method, path.to_string(), body).await {
        without(&out, "never reveal storage");
    }

    // An entry about another product is no bucket's.
    never(json!({ "product": "postgres", "resources": [{ "id": "logs" }], "actions": ["delete"] })).await;
    assert_eq!(asked(Method::POST, keys.into(), key("admin", Value::Null)).await.0, StatusCode::OK);
}

/// The CDN Worker's keys sign links to every account's files: an entry about any bucket or project
/// keeps them out of the Worker's settings, for a token and an admin's session, and says which. The
/// other settings stay, and an answer that never had the keys is as it was.
#[tokio::test]
async fn the_cdn_workers_keys_ask_the_guardrails_about_every_bucket() {
    let d = Daemon::new(50);
    let shop = d.workspace.create("", "shop", "", None).unwrap();
    let (token, _) = d.token(json!([{ "product": "storage", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow", "admin": "allow" } }]), json!({})).await;
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let d = &d;
    let both = |path: &'static str| {
        let token = token.clone();
        async move { [d.call(&token, Method::GET, path, None).await, d.as_user("usr_root", Method::GET, path, None).await] }
    };
    let keys = ["ROLL_CDN_PRESIGN_SECRET", "ROLL_CDN_JWT_SECRET"];
    let (worker, plain) = ("/v1/storage/cdn/worker?secrets=true", "/v1/storage/cdn/worker");
    for resources in [json!([{ "id": "logs" }]), json!([{ "id": "acme/logs" }]), json!([{ "project": shop.id }]), json!("*")] {
        let entry = json!({ "product": "storage", "resources": resources, "actions": ["delete"] });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [entry] }))).await.0, StatusCode::OK);
        // Naming an account changes nothing: the keys are every account's.
        for path in [worker, "/v1/storage/cdn/worker?secrets=true&account=acme"] {
            for (s, out) in both(path).await {
                assert_eq!((s, &out["vars"]["ROLL_ORIGIN"]), (StatusCode::OK, &json!("https://s3.test")), "{path} {entry}: {out}");
                assert!(!out.to_string().contains("sign-"), "{path} {entry}: {out}");
                for k in keys {
                    let why = out["left_out"][k].as_str().unwrap_or_default();
                    assert!(why.contains("only whoever holds roll's operator token can change that rule (guardrail never[0], never delete storage"), "{path} {entry}: {out}");
                }
            }
        }
        for (s, out) in both(plain).await {
            assert_eq!((s, &out["left_out"]), (StatusCode::OK, &Value::Null), "{entry}: {out}");
        }
        assert_eq!(d.call(OPERATOR, Method::GET, worker, None).await.1["vars"][keys[0]], "sign-1", "the operator's own token");
    }
    // One about another product keeps nothing here.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [{ "product": "redis", "actions": ["delete"] }] }))).await.0, StatusCode::OK);
    for (s, out) in both(worker).await {
        assert_eq!((s, &out["vars"][keys[1]], &out["left_out"]), (StatusCode::OK, &json!("sign-2"), &Value::Null), "{out}");
    }
}

/// A vhost is one thing under its id and its name. A rule with a name isn't good for one that somebody else may have made since
/// (`theirs`); a project's is for what's on its canvas by either.
#[tokio::test]
async fn a_rule_with_a_vhosts_name_is_not_for_a_strangers() {
    let d = Daemon::with_resolvers(0, |_| {}, |r| {
        r.named_fn("vhost", |given| match given {
            "shop" | "vh_shop" => Some(("shop".into(), Some("vh_shop".into()))),
            "theirs" | "vh_theirs" => Some(("vh_theirs".into(), None)),
            _ => None,
        })
    });
    let ok = |token: String, vhost: &'static str| {
        let d = &d;
        async move { d.call(&token, Method::POST, &format!("/v1/queues/vhosts/{vhost}/credentials"), Some(json!({}))).await.0 == StatusCode::OK }
    };
    let listed = |token: String| {
        let d = &d;
        async move {
            let (_, all) = d.call(&token, Method::GET, "/v1/queues/vhosts", None).await;
            all.as_array().into_iter().flatten().map(|v| v["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        }
    };
    for (rule, shop, theirs) in [("shop", true, false), ("vh_shop", true, false), ("theirs", false, false), ("vh_theirs", false, true)] {
        let (token, _) = d.token(json!([{ "product": "queues", "resources": [{ "id": rule }], "actions": { "read": "allow", "reveal": "allow" } }]), json!({})).await;
        let seen = listed(token.clone()).await;
        assert_eq!((seen.contains(&"shop".into()), seen.contains(&"theirs".into())), (shop, theirs), "a rule for {rule}: {seen:?}");
        for (vhost, may) in [("shop", shop), ("vh_shop", shop), ("theirs", theirs), ("vh_theirs", theirs), ("nowhere", false)] {
            assert_eq!(ok(token.clone(), vhost).await, may, "a rule for {rule}, asked for {vhost}");
        }
    }
    // What people read has the name, also if the request had the id.
    let (asks, _) = d.token(json!([{ "product": "queues", "resources": "*", "actions": { "reveal": "ask" } }]), json!({})).await;
    assert!(!ok(asks, "vh_shop").await);
    let (_, waiting) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
    assert_eq!(waiting[0]["resource"], "shop", "{waiting}");
    // A guardrail with the name holds the id as well, and the other way round.
    let (all, _) = d.token(json!([{ "product": "queues", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }]), json!({})).await;
    assert_eq!(listed(all.clone()).await, ["shop", "theirs"]);
    for id in ["shop", "vh_shop"] {
        let never = json!({ "never": [{ "product": "queues", "actions": ["read", "reveal"], "resources": [{ "id": id }] }] });
        let (s, out) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        assert!(!ok(all.clone(), "vh_shop").await && !ok(all.clone(), "shop").await && ok(all.clone(), "vh_theirs").await);
        assert_eq!(listed(all.clone()).await, ["theirs"], "never {id}");
    }
}

/// What the policy says about seeing a password holds however it's asked for (docs/permissions.md,
/// "Guardrails"): a new one for a user the body names is `admin`, and shown still.
#[tokio::test]
async fn a_guardrail_on_revealing_holds_a_new_password() {
    let d = Daemon::new(0);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let (token, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "reveal": "allow", "admin": "allow" } }]), json!({})).await;
    let path = "/v1/queues/vhosts/shop/credentials";
    let named = || Some(json!({ "user": "worker" }));
    let policy = |p: Value| {
        let d = &d;
        async move { assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(p)).await.0, StatusCode::OK) }
    };
    assert_eq!(d.call(&token, Method::POST, path, named()).await.1["may"], json!(["admin", "reveal"]));
    // Agents ask a person first: what one is told it may do isn't more than it may ask for.
    policy(json!({ "agents_ask": [{ "product": "queues", "actions": ["reveal"] }] })).await;
    assert_eq!(tool_call(&d, &token, Method::POST, path, named(), &[]).await.1["may"], json!(["admin"]));
    policy(json!({ "agents_ask": [], "never": [{ "product": "queues", "actions": ["reveal"] }, { "product": "search", "actions": ["reveal"] }] })).await;
    assert_eq!(d.call(&token, Method::POST, path, Some(json!({}))).await.1["code"], "policy_never");
    assert_eq!(d.call(&token, Method::POST, path, named()).await, (StatusCode::OK, json!({ "may": ["admin"] })));
    // An admin signed in is asked nothing by the product, so it's refused here; a console request
    // isn't a password.
    for (path, body) in [(path, named()), ("/v1/search/clusters/cl_home/password", None)] {
        assert_eq!(d.as_user("usr_root", Method::POST, path, body).await.1["code"], "policy_never", "{path}");
    }
    assert_eq!(d.as_user("usr_root", Method::POST, "/v1/search/clusters/cl_home/request", Some(json!({ "method": "GET", "path": "/" }))).await.0, StatusCode::OK);
    // Nor is their bulk held for what its lines don't do.
    for (never, code) in [("write", Some("policy_never")), ("delete", None)] {
        policy(json!({ "never": [{ "product": "search", "actions": [never] }] })).await;
        let (_, out) = d.user_raw("usr_root", Method::POST, "/v1/search/clusters/cl_home/indices/logs/bulk", Body::from("{\"index\":{}}\n{\"a\":1}\n")).await;
        assert_eq!(out["code"].as_str(), code, "never {never}: {out}");
    }
}

/// A body that deletes as well as writes is held by a rule about writes too, and the log has both
/// actions of a request, so "Tighten to what it used" keeps them.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_does_two_things_is_held_and_logged_as_both() {
    let d = Daemon::new(50);
    let rule = json!({ "approval_rules": [{ "product": "search", "actions": ["write"], "approvals": 2 }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(rule)).await.0, StatusCode::OK);
    let (token, _) = d.token(json!([{ "product": "search", "resources": "*", "actions": { "write": "ask", "delete": "ask" } }]), json!({})).await;
    let bulk = |lines: &'static str| d.raw(&token, Method::POST, "/v1/search/clusters/cl_home/indices/logs/bulk", Body::from(lines), &[], None);
    for (lines, action, approvals) in [
        ("{\"index\":{}}\n{\"a\":1}\n{\"delete\":{\"_id\":\"1\"}}\n", "write", Some(2)),
        ("{\"delete\":{\"_id\":\"1\"}}\n", "delete", None),
    ] {
        let (_, out) = bulk(lines).await;
        assert_eq!(out["code"], "approval_pending", "{out}");
        let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", out["approval"].as_str().unwrap()), None).await;
        assert_eq!((asked["action"].as_str(), asked["gates"][0]["approvals"].as_u64()), (Some(action), approvals), "{asked}");
    }
    // Approved while it waits, it's decided again by the lines it sent: one that only deletes, or
    // only writes, isn't refused for the other.
    let patient = Daemon::new(3000);
    for (lines, action) in [("{\"delete\":{\"_id\":\"1\"}}\n", "delete"), ("{\"index\":{}}\n{\"a\":1}\n", "write")] {
        let (token, _) = patient.token(json!([{ "product": "search", "resources": "*", "actions": { action: "ask" } }]), json!({})).await;
        let sent = patient.raw(&token, Method::POST, "/v1/search/clusters/cl_home/indices/logs/bulk", Body::from(lines), &[], None);
        let yes = async {
            let asked = next_asked(&patient).await;
            assert_eq!(asked["action"], action, "{asked}");
            patient.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{}/approve", asked["id"].as_str().unwrap()), Some(json!({}))).await.0
        };
        let ((s, out), approved) = tokio::join!(sent, yes);
        assert_eq!((s, approved), (StatusCode::OK, StatusCode::OK), "{action}: {out}");
    }

    let (token, id) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "write": "allow", "deploy": "allow", "admin": "allow" } }]), json!({})).await;
    assert_eq!(d.send(&token, Method::POST, "/v1/apps/services/svc_a/environments/production/redeploy", Some(json!({})), &[("x-roll-override", "1")]).await.0, StatusCode::OK);
    let both = |l: &Value| ["admin", "deploy"].iter().all(|a| l.as_array().is_some_and(|l| l.iter().any(|e| e["grant_id"] == id.as_str() && e["action"] == *a)));
    let log = d.audit_until("/v1/access/audit?product=apps", both).await;
    assert!(both(&log), "{log}");
    let (_, t) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}/tighten"), None).await;
    assert_eq!(t["rules"][0]["actions"], json!({ "deploy": "allow", "admin": "allow" }), "{t}");
}

/// One request that needs a yes for several things ("One yes for several actions"): its approval
/// names each, everyone a rule names for any of them decides it, somebody named for two counts for
/// both, and a yes from a server that knew only the first is no yes for the rest.
#[tokio::test(flavor = "multi_thread")]
async fn one_yes_for_several_actions_takes_the_people_of_each() {
    // `prj_kept` is a protected database.
    let d = Daemon::with_resolvers(50, |_| {}, |r| r.protected_whole("postgres", |id| Some(id == "prj_kept")));
    for (u, h) in [("usr_ben", "ben"), ("usr_cleo", "cleo")] {
        d.people.add(u, h);
    }
    let project = d.workspace.create("", "shop", "", None).unwrap().id;
    d.workspace.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Service, "svc_web", 0.0, 0.0).unwrap();
    let every = json!({ "read": "allow", "write": "ask", "delete": "ask", "deploy": "ask", "reveal": "ask", "admin": "ask" });
    let (login, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": every }]), json!({})).await;
    let policy = |first: Value, second: Value| {
        let d = &d;
        async move {
            let (s, p) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": [first, second] }))).await;
            assert_eq!(s, StatusCode::OK, "{p}");
        }
    };
    let rule = |product: &str, action: &str, who: &str| json!({ "product": product, "actions": [action], "approvals": 1, "approvers": [who] });
    let shown = |asked: &Value| {
        let (d, id) = (&d, asked["approval"].as_str().unwrap_or_else(|| panic!("{asked}")).to_string());
        async move { d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await.1 }
    };
    let (z, a, b) = ("0".repeat(40), "a".repeat(40), "b".repeat(40));
    let lines = [format!("{a} {z} refs/heads/old\0report-status\n"), format!("{a} {b} refs/heads/new\n")];
    let push: String = lines.iter().map(|l| format!("{:04x}{l}", l.len() + 4)).chain(["0000PACK".to_string()]).collect();

    // A domain set up in production with a DNS token kept in secrets; a database linked to a
    // service; a push that deletes one branch and writes another.
    let domain = ("/v1/apps/services/svc_web/environments/production/domains/acme.dev/configure", json!({ "cloudflare_token": "roll://production/dns/CF_TOKEN" }).to_string());
    let link = ("/v1/apps/services/svc_web/links/postgres/prj_y", "{}".to_string());
    let git = ("/git/acme/site/git-receive-pack", push);
    for (method, (path, body), (one, two), names) in [
        (Method::POST, domain, (("apps", "deploy"), ("secrets", "reveal")), ["reveal secrets", "deploy apps svc_web"]),
        (Method::PUT, link, (("apps", "write"), ("postgres", "reveal")), ["write apps svc_web", "reveal postgres prj_y"]),
        (Method::POST, git, (("code", "delete"), ("code", "write")), ["delete and write code acme/site", "acme/site"]),
    ] {
        let send = |yes: Option<String>| {
            let (d, login, method, body) = (&d, &login, method.clone(), body.clone());
            async move {
                let headers: Vec<(&str, &str)> = yes.as_deref().map(|y| ("x-roll-approval", y)).into_iter().collect();
                d.raw(login, method, path, Body::from(body), &headers, None).await
            }
        };
        policy(rule(one.0, one.1, "usr_ben"), rule(two.0, two.1, "usr_cleo")).await;
        let (_, asked) = send(None).await;
        let card = shown(&asked).await;
        let summary = card["summary"].as_str().unwrap_or_default();
        assert!(names.iter().all(|n| summary.contains(n)), "{path} names each: {card}");
        assert_eq!(card["gates"].as_array().map(Vec::len), Some(2), "{path}: {card}");
        let id = card["id"].as_str().unwrap().to_string();
        assert_eq!(approve_with(&d, "usr_ben", &id, json!({})).await.1["state"], "pending", "{path}: Ben alone isn't enough");
        let (s, no) = approve_with(&d, "usr_cleo", &id, json!({ "remember": "1h" })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{path}: never for a while: {no}");
        assert_eq!(approve_with(&d, "usr_cleo", &id, json!({})).await.1["state"], "approved", "{path}");
        assert_eq!(send(Some(id)).await.0, StatusCode::OK, "{path}");

        // Asked and approved by a server from before: it kept only the first action, and Ben's yes
        // was enough for it. Here it isn't, and the others are asked.
        let (_, asked) = send(None).await;
        let id = asked["approval"].as_str().unwrap_or_else(|| panic!("{asked}")).to_string();
        let kept = id.clone();
        let db = d.access.store.db_for_tests().clone();
        db.write(move |c| c.execute("UPDATE approvals SET also = NULL, state = 'approved', decided_by = 'usr_ben', approved_by = '[\"usr_ben\"]' WHERE id = ?", [&kept])).unwrap();
        let (_, again) = send(Some(id.clone())).await;
        assert_eq!(again["code"], "approval_pending", "{path}: {again}");
        assert_ne!(again["approval"], json!(id), "{path}");

        // One person named for both: one yes of theirs.
        policy(rule(one.0, one.1, "usr_ben"), rule(two.0, two.1, "usr_ben")).await;
        let id = again["approval"].as_str().unwrap().to_string();
        assert_eq!(approve_with(&d, "usr_ben", &id, json!({})).await.1["state"], "approved", "{path}");
        assert_eq!(send(Some(id)).await.0, StatusCode::OK, "{path}");
    }

    // Two databases linked at once are two things: the card names both, and the protected one's
    // yes takes a fresh factor, whichever comes first. One given without it, by a server from
    // before, asks again.
    policy(rule("apps", "write", "usr_ben"), rule("postgres", "reveal", "usr_ben")).await;
    let service = |dbs: &[&str]| json!({ "project": project, "name": "api", "source": { "kind": "upload" }, "links": dbs.iter().map(|r| json!({ "kind": "postgres", "ref": r })).collect::<Vec<_>>() });
    let make = |dbs: &[&str], yes: Option<String>| {
        let (d, login, body) = (&d, &login, service(dbs));
        async move { d.send(login, Method::POST, "/v1/apps/services", Some(body), &yes.as_deref().map(|y| ("x-roll-approval", y)).into_iter().collect::<Vec<_>>()).await }
    };
    let open = shown(&make(&["prj_x"], None).await.1).await;
    assert_ne!(open["fresh_factor_required"], true, "{open}");
    for dbs in [["prj_x", "prj_kept"], ["prj_kept", "prj_x"]] {
        let card = shown(&make(&dbs, None).await.1).await;
        assert!(dbs.iter().all(|r| card["summary"].as_str().unwrap_or_default().contains(&format!("reveal postgres {r}"))), "{card}");
        assert_eq!(card["fresh_factor_required"], true, "{card}");
        let id = card["id"].as_str().unwrap().to_string();
        let given = id.clone();
        d.access.store.db_for_tests().write(move |c| c.execute("UPDATE approvals SET state = 'approved', decided_by = 'usr_ben', approved_by = '[\"usr_ben\"]' WHERE id = ?", [&given])).unwrap();
        assert_eq!(make(&dbs, Some(id)).await.1["code"], "approval_pending");
    }
    // What agents always ask about is one of them, though the token allows it: a production domain
    // with a secret that asks takes the deploy's people too.
    let (agent, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "deploy": "allow" } }, { "product": "secrets", "resources": "*", "actions": { "reveal": "ask" } }]), json!({})).await;
    let asks = json!({ "agents_ask": [{ "product": "apps", "actions": ["deploy"] }], "approval_rules": [{ "product": "apps", "actions": ["deploy"], "approvals": 2 }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(asks)).await.0, StatusCode::OK);
    let card = shown(&tool_call(&d, &agent, Method::POST, "/v1/apps/services/svc_web/environments/production/domains/acme.dev/configure", Some(json!({ "cloudflare_token": "roll://production/dns/CF_TOKEN" })), &[]).await.1).await;
    assert!(card["summary"].as_str().is_some_and(|s| s.contains("reveal secrets") && s.contains(", and deploy apps svc_web in production")), "{card}");
    assert_eq!(card["gates"][0]["approvals"], 2, "{card}");
    // Nor does it matter who asks: a token that allows everything, or asks about one of the two,
    // while the policy has agents ask about both (each action named, or the whole product). The
    // approval has both, and one action's people never decide the other's. A deploy past a freeze
    // is asked about as both when the policy asks about either.
    let import = (format!("/v1/secrets/projects/{project}/environments/staging/import"), json!({ "replace": true, "text": "A=1" }));
    let domain = ("/v1/apps/services/svc_web/environments/production/domains/acme.dev/configure".to_string(), json!({ "cloudflare_token": "roll://production/dns/CF_TOKEN" }));
    let past_freeze = ("/v1/apps/services/svc_web/environments/production/redeploy".to_string(), json!({}));
    for (own, (path, body), (one, two), asks) in [
        ("allow", &import, (("secrets", "delete"), ("secrets", "write")), json!([{ "product": "secrets", "actions": ["delete", "write"] }])),
        ("allow", &import, (("secrets", "delete"), ("secrets", "write")), json!([{ "product": "secrets" }])),
        ("ask", &import, (("secrets", "delete"), ("secrets", "write")), json!([{ "product": "secrets", "actions": ["write"] }])),
        ("allow", &domain, (("apps", "deploy"), ("secrets", "reveal")), json!([{ "product": "apps" }, { "product": "secrets" }])),
        ("allow", &past_freeze, (("apps", "deploy"), ("apps", "admin")), json!([{ "product": "apps", "actions": ["deploy"] }])),
        ("allow", &past_freeze, (("apps", "deploy"), ("apps", "admin")), json!([{ "product": "apps", "actions": ["admin"] }])),
    ] {
        let over = (path == &past_freeze.0).then_some(("x-roll-override", "1"));
        let (agent, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "write": "allow", "deploy": "allow", "reveal": "allow", "admin": "allow", "delete": own } }]), json!({})).await;
        let policy = json!({ "agents_ask": asks, "approval_rules": [rule(one.0, one.1, "usr_ben"), rule(two.0, two.1, "usr_cleo")] });
        let (s, p) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(policy)).await;
        assert_eq!(s, StatusCode::OK, "{p}");
        for (first, last) in [("usr_ben", "usr_cleo"), ("usr_cleo", "usr_ben")] {
            let card = shown(&tool_call(&d, &agent, Method::POST, path, Some(body.clone()), &over.into_iter().collect::<Vec<_>>()).await.1).await;
            assert!([one, two].iter().all(|(_, a)| card["summary"].as_str().is_some_and(|s| s.contains(a))), "{asks}: {card}");
            let id = card["id"].as_str().unwrap().to_string();
            assert_eq!(approve_with(&d, first, &id, json!({})).await.1["state"], "pending", "{asks}: {first} alone isn't enough");
            assert_eq!(approve_with(&d, last, &id, json!({})).await.1["state"], "approved", "{asks}");
            let (s, v) = tool_call(&d, &agent, Method::POST, path, Some(body.clone()), &over.into_iter().chain([("x-roll-approval", &*id)]).collect::<Vec<_>>()).await;
            assert_eq!(s, StatusCode::OK, "{asks}: {v}");
        }
    }

    // A yes given while the token's rules asked about less isn't one for what they ask about now.
    let rules = |write: &str| json!([{ "product": "apps", "resources": "*", "actions": { "write": write, "admin": "ask" } }]);
    let (token, id) = d.token(rules("allow"), json!({})).await;
    let past = || d.send(&token, Method::PUT, "/v1/apps/services/svc_web/links/postgres/prj_y", Some(json!({})), &[]);
    let reveal = json!({ "product": "postgres", "resources": "*", "actions": { "reveal": "ask" } });
    let with = |write: &str| { let mut r = rules(write); r.as_array_mut().unwrap().push(reveal.clone()); json!({ "rules": r }) };
    assert_eq!(d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(with("allow"))).await.0, StatusCode::OK);
    let first = shown(&past().await.1).await["id"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(with("ask"))).await.0, StatusCode::OK);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "agents_ask": [], "approval_rules": [] }))).await.0, StatusCode::OK);
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{first}/approve"), Some(json!({}))).await.0, StatusCode::OK);
    let (_, again) = past().await;
    assert!(again["code"] == "approval_pending" && again["approval"] != json!(first), "{again}");

    // What's copied is handed on with the yes, each source and nothing else, also where another
    // node than the one that asked runs it: roll secrets asks the grant about each again.
    let (copier, id) = d.token(json!([{ "product": "secrets", "resources": "*", "actions": { "write": "ask", "reveal": "ask" } }]), json!({})).await;
    let from_two = json!([{ "environment": "staging" }, { "environment": "development" }]);
    for (method, path, body, reveal) in [
        (Method::POST, "/v1/secrets/projects/prj_s/environments/production/promote?from=staging", json!({}), json!(["staging"])),
        (Method::PUT, "/v1/secrets/projects/prj_s/environments/production/imports", from_two, json!(["staging", "development"])),
    ] {
        let asked = d.call(&copier, method.clone(), path, Some(body.clone())).await.1["approval"].as_str().unwrap().to_string();
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{asked}/approve"), Some(json!({}))).await.0, StatusCode::OK);
        let ran = d.send(&copier, method.clone(), path, Some(body.clone()), &[("x-roll-approval", &asked)]).await;
        assert_eq!(ran, (StatusCode::OK, json!({ "reveal": reveal, "write": true })), "{path}");
        let hop = roll_cluster::Forwarded { node: "n1".into(), hops: 1, client: None, decided: Some(format!("{id}:asked")), acting: None, mark: None, mcp: None, pin: None, whose: roll_cluster::Whose::Passed };
        assert_eq!(d.raw(&copier, method, path, Body::from(body.to_string()), &[], Some(hop)).await, ran, "{path}: on its owner");
    }
    // A route any token may call asks only about the repo it reads.
    let (planner, _) = d.token(json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "read": "allow" } }, { "product": "code", "resources": "*", "actions": { "read": "ask" } }]), json!({})).await;
    let card = shown(&d.call(&planner, Method::POST, "/v1/apps/plan", Some(json!({ "repo": "acme/site" }))).await.1).await;
    assert!(card["summary"].as_str().is_some_and(|s| s.contains("read code acme/site") && !s.contains(" apps")), "{card}");

    // More than a person reads on one card is refused before anybody is asked.
    let many: Vec<String> = (0..51).map(|i| format!("prj_{i}")).collect();
    let (s, no) = make(&many.iter().map(String::as_str).collect::<Vec<_>>(), None).await;
    assert_eq!((s, no["code"].as_str()), (StatusCode::BAD_REQUEST, Some("asks_too_much")), "{no}");
}

/// A request that waits is held to the rules as they are when its yes comes: one person's, for a
/// deploy past a freeze that two decide by then, doesn't run it.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_from_before_the_rule_never_runs_a_request_that_waited() {
    let d = Daemon::new(8000);
    d.people.add("usr_bob", "bob");
    d.people.set_admin("usr_bob", true);
    let (token, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "deploy": "ask", "admin": "ask" } }]), json!({})).await;
    let again = || d.send(&token, Method::POST, "/v1/apps/services/svc_a/environments/production/redeploy", Some(json!({})), &[("x-roll-override", "1")]);
    let decide = async {
        let asked = next_asked(&d).await;
        assert_eq!(asked["action"], "admin", "{asked}");
        let rule = json!({ "approval_rules": [{ "product": "apps", "actions": ["deploy"], "approvals": 2 }] });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(rule)).await.0, StatusCode::OK);
        // The approval names the deploy too, so here one person's yes leaves it waiting for the other's.
        let id = asked["id"].as_str().unwrap().to_string();
        assert_eq!(approve_with(&d, "usr_bob", &id, json!({})).await.1["state"], "pending");
        // On a server from before, which knows it as an admin's alone, that yes was enough.
        d.access.store.db_for_tests().write(move |c| c.execute("UPDATE approvals SET state = 'approved', decided_by = 'usr_bob' WHERE id = ?", [&id])).unwrap();
    };
    let ((s, out), ()) = tokio::join!(again(), decide);
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_short")), "{out}");
    let (s, out) = again().await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
    let (_, next) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", out["approval"].as_str().unwrap()), None).await;
    assert_eq!(next["action"], "deploy", "{next}");

    // Nor one whose token came to ask about more of it while it waited.
    let d = Daemon::new(20_000);
    let rules = |write: &str| json!([{ "product": "apps", "resources": "*", "actions": { "write": write } }, { "product": "postgres", "resources": "*", "actions": { "reveal": "ask" } }]);
    let (token, id) = d.token(rules("allow"), json!({})).await;
    let link = d.send(&token, Method::PUT, "/v1/apps/services/svc_web/links/postgres/prj_y", Some(json!({})), &[]);
    let decide = async {
        let asked = next_asked(&d).await;
        assert_eq!(d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(json!({ "rules": rules("ask") }))).await.0, StatusCode::OK);
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{}/approve", asked["id"].as_str().unwrap()), Some(json!({}))).await.0, StatusCode::OK);
    };
    let ((s, out), ()) = tokio::join!(link, decide);
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_short")), "{out}");
}

/// What `people` has been mailed, once `done` holds (mail goes out in the background).
async fn mailed(people: &People, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    for _ in 0..100 {
        if done(&people.1.lock().unwrap()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    people.1.lock().unwrap().clone()
}

/// A token with no person (the operator's) asks: nobody else can decide, so roll's admins are
/// mailed, and the approval says which of its rules asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_personless_tokens_approval_mails_the_admins_and_names_the_rule_that_asked() {
    let d = Daemon::new(0);
    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.1["approval"].as_str().unwrap().to_string();
    let told = mailed(&d.people, |m| m.iter().any(|m| m.starts_with("usr_root: "))).await;
    assert_eq!(told, vec!["usr_root: roll token \"agent\" waits on your approval".to_string()]);
    let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
    assert_eq!((a["asked_because"]["kind"].as_str(), a["asked_because"]["rule"]["kind"].as_str(), a["asked_because"]["rule"]["index"].as_u64()), (Some("rule"), Some("rule"), Some(1)), "{a}");
}

/// An approval the policy hands to named approvers mails them, never the person whose token asked
/// (they don't count), and not the admins (someone named can decide).
#[tokio::test(flavor = "multi_thread")]
async fn named_approvers_are_mailed_and_the_requester_is_not() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_alice", "alice"), ("usr_carol", "carol")] {
        d.people.add(u, h);
    }
    let rules = json!([{ "product": "workspace", "actions": ["delete"], "approvals": 1, "approvers": ["usr_carol", "usr_alice", "operator"] }]);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": rules }))).await.0, StatusCode::OK);
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "write": "allow", "delete": "ask" } }]);
    let (_, made) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "agent", "rules": rules }))).await;
    let hers = made["token"].as_str().unwrap().to_string();
    let (_, p) = d.call(&hers, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "scratch" }))).await;
    let (_, asked) = d.call(&hers, Method::DELETE, &format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap()), None).await;
    assert!(asked["approval"].is_string(), "{asked}");
    mailed(&d.people, |m| m.iter().any(|m| m.contains("waits on your approval"))).await;
    // A moment more for a mail that shouldn't come.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let told: Vec<String> = d.people.1.lock().unwrap().iter().filter(|m| m.contains("waits on your approval")).cloned().collect();
    assert_eq!(told, vec!["usr_carol: roll token \"agent\" waits on your approval".to_string()], "{told:?}");
}

/// An approval's mail goes once per token and person across a fleet: a second node on the same
/// database announcing the same approval mails nobody (the mail is claimed through the store).
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_mail_goes_once_from_two_nodes() {
    let d = Daemon::new(0);
    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let apr = d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.1["approval"].as_str().unwrap().to_string();
    let told = mailed(&d.people, |m| m.iter().any(|m| m.starts_with("usr_root: "))).await;
    assert_eq!(told, vec!["usr_root: roll token \"agent\" waits on your approval".to_string()]);
    let other = Access::with_db(test_db(d._dir.path().join("access.db"), "access"), Config::default(), Resolvers::default()).unwrap();
    let people = Arc::new(People::default());
    let _ = other.people.set(people.clone());
    other.announce(&d.access.store.approval(&apr).unwrap(), None);
    // A moment for a mail that shouldn't come.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(people.1.lock().unwrap().is_empty(), "{:?}", people.1.lock().unwrap());
}

/// Two approvers deciding one two-person request at the same moment both count: it ends approved,
/// never stuck pending with each write having missed the other (decided as elevations are,
/// counted again when the approvals moved underneath).
#[tokio::test(flavor = "multi_thread")]
async fn two_approvals_at_once_both_count() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_bob", "bob"), ("usr_carol", "carol")] {
        d.people.add(u, h);
        d.people.set_admin(u, true);
    }
    d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approval_rules": [{ "product": "postgres", "actions": ["delete"], "approvals": 2 }] }))).await;
    d.access.policy().unwrap();
    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    for round in 0..8 {
        let apr = d.call(&token, Method::DELETE, &format!("/v1/projects/race{round}"), None).await.1["approval"].as_str().unwrap().to_string();
        let both = Arc::new(std::sync::Barrier::new(2));
        let decide = |who: &'static str| {
            let (access, apr, both) = (d.access.clone(), apr.clone(), both.clone());
            tokio::task::spawn_blocking(move || {
                both.wait();
                access.decide(&apr, true, who, None, None)
            })
        };
        let (a, b) = tokio::join!(decide("usr_bob"), decide("usr_carol"));
        a.unwrap().unwrap();
        b.unwrap().unwrap();
        let (_, got) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
        assert_eq!(got["state"], "approved", "round {round}: {got}");
    }
}

/// A person's own token and machine client act as them: within their account's reach, theirs alone
/// to see and revoke, made from a session only with a recent proof, and stopped when they can't
/// sign in.
#[tokio::test(flavor = "multi_thread")]
async fn a_persons_token_acts_as_them() {
    {
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        d.people.add("usr_bob", "bob");
        d.workspace.create("usr_bob", "bobs", "", None).unwrap();
        let rules = json!([
            { "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "ask" } },
            { "product": "queues", "resources": "*", "actions": { "read": "allow" } }
        ]);
        let (s, made) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "cursor", "rules": rules }))).await;
        assert_eq!((s, made["grant"]["user"].as_str()), (StatusCode::CREATED, Some("usr_alice")), "{made}");
        let (token, id) = (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string());

        // As alice: what it makes is hers, and it sees her projects, not bob's.
        let (s, p) = d.call(&token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "agent-made" }))).await;
        assert_eq!(s, StatusCode::CREATED, "{p}");
        let (_, list) = d.call(&token, Method::GET, "/v1/workspace/projects", None).await;
        let names: Vec<&str> = list.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["agent-made"]);
        // Never more than her account: an operator's route is refused though the rules name it.
        let (s, e) = d.call(&token, Method::GET, "/v1/queues/overview", None).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("operator_only")));
        // And it says so when asked what it may do (MCP's roll://access/me reads this).
        let (_, me) = d.call(&token, Method::GET, "/v1/access", None).await;
        assert_eq!((me["as_user"].as_str(), me["reach"].as_array().map(Vec::len)), (Some("alice"), Some(roll_access::USER_REACH.len())), "{me}");
        assert!(me["reach"].as_array().unwrap().iter().any(|p| p == "redis") && !me["reach"].to_string().contains("queues"), "{me}");

        // She sees and manages only her own tokens; bob can't touch hers.
        let (_, op_id) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let (_, mine) = d.as_user("usr_alice", Method::GET, "/v1/access/tokens", None).await;
        assert_eq!(ids(&mine["tokens"]), vec![id.as_str()]);
        assert_eq!(d.as_user("usr_alice", Method::DELETE, &format!("/v1/access/tokens/{op_id}"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/tokens/{id}"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(d.as_user("usr_bob", Method::GET, &format!("/v1/access/tokens/{id}/tighten"), None).await.0, StatusCode::NOT_FOUND, "nor read what it did");
        assert_eq!(d.as_user("usr_bob", Method::GET, &format!("/v1/access/tokens/{id}/networks"), None).await.0, StatusCode::NOT_FOUND, "nor where from");
        let (_, bobs) = d.as_user("usr_bob", Method::GET, "/v1/access/checkup", None).await;
        assert!(bobs["tokens"].as_array().unwrap().iter().all(|e| e["grant"]["id"] != json!(id)), "nor its checkup: {bobs}");
        assert_eq!(d.as_user("usr_bob", Method::POST, &format!("/v1/access/tokens/{id}/tighten"), Some(json!({ "from": [] }))).await.0, StatusCode::NOT_FOUND, "nor tighten it");

        // Her token's `ask` is hers to decide (bob can't); approved, it runs once.
        let path = format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap());
        let (_, pending) = d.call(&token, Method::DELETE, &path, None).await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        // She's mailed that it waits for her (her token's approvals are hers to decide).
        for _ in 0..100 {
            if d.people.1.lock().unwrap().iter().any(|m| m == "usr_alice: Your roll token \"cursor\" waits on your approval") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(d.people.1.lock().unwrap().iter().any(|m| m == "usr_alice: Your roll token \"cursor\" waits on your approval"), "{:?}", d.people.1.lock().unwrap());
        assert_eq!(d.as_user("usr_bob", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/tokens/{id}/temporary/{apr}"), None).await.0, StatusCode::NOT_FOUND, "nor takes back hers");
        assert_eq!(d.as_user("usr_alice", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await.0, StatusCode::OK);
        assert!(d.send(&token, Method::DELETE, &path, None, &[("x-roll-approval", &apr)]).await.0.is_success());

        // On a signed hop, the request it carries is judged as hers too (tasks is the operator's), and
        // a hop carries only its own product's routes.
        let hop = |carried: &'static str| {
            let (d, t) = (&d, token.clone());
            async move { d.send(&t, Method::GET, "/internal/tasks", None, &[("x-roll-tasks-uri", carried)]).await }
        };
        assert_eq!(hop("/v1/tasks/queues").await.1["code"], "operator_only");
        let (s, e) = hop("/v1/workspace/projects").await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{e}");

        // Her account turned off: the token stops on its next request, and for a product's own
        // background work (a sync it made looks its grant up), at once too.
        use roll_auth::Grants as _;
        assert!(d.access.grant(&id).is_some());
        // Accounts not answering for a moment isn't her gone: the lookup failed, and says so, so a
        // product ends nothing for good on it.
        d.people.4.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(d.access.try_grant(&id).is_err() && d.access.try_session("usr_alice").is_err());
        d.people.4.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(d.access.try_grant(&id), Ok(Some(_))) && matches!(d.access.try_session("usr_alice"), Ok(Some(_))));
        d.people.remove("usr_alice");
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
        assert!(d.access.grant(&id).is_none());
        assert!(matches!(d.access.try_grant(&id), Ok(None)) && matches!(d.access.try_session("usr_alice"), Ok(None)), "gone, not an error");

        // An admin's token is theirs too: the operator's reach while they're an admin, their own once
        // they aren't, nothing once they're gone.
        d.people.add("usr_root", "root");
        d.people.set_admin("usr_root", true);
        let read_all = json!({ "name": "admin's", "rules": [{ "product": "*", "resources": "*", "actions": { "read": "allow" } }] });
        let (s, made) = d.as_user("usr_root", Method::POST, "/v1/access/tokens", Some(read_all)).await;
        assert_eq!((s, made["grant"]["user"].as_str()), (StatusCode::CREATED, Some("usr_root")), "{made}");
        let admins = made["token"].as_str().unwrap().to_string();
        assert_eq!(d.call(&admins, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
        d.people.set_admin("usr_root", false);
        assert_eq!(d.call(&admins, Method::GET, "/v1/projects", None).await.1["code"], "operator_only");
        d.people.remove("usr_root");
        assert_eq!(d.call(&admins, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
    }
    {
        // A person's own machine client acts as them, as their tokens do: within their account's reach,
        // theirs alone to see and revoke, past the policy only once an admin approves, and it stops when
        // they can't sign in.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        d.people.add("usr_bob", "bob");
        d.workspace.create("usr_alice", "alices", "", None).unwrap();
        d.workspace.create("usr_bob", "bobs", "", None).unwrap();
        let read = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]);
        let (s, made) = d.as_user("usr_alice", Method::POST, "/v1/access/clients", Some(json!({ "name": "nightly", "rules": read }))).await;
        assert_eq!((s, made["grant"]["user"].as_str()), (StatusCode::CREATED, Some("usr_alice")), "{made}");
        let id = made["client_id"].as_str().unwrap().to_string();
        let trade = |id: String, secret: String| {
            let d = &d;
            async move { d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &id), ("client_secret", &secret)]).await }
        };
        let (_, got) = trade(id.clone(), made["client_secret"].as_str().unwrap().to_string()).await;
        let token = got["access_token"].as_str().unwrap_or_else(|| panic!("{got}")).to_string();
        let (_, list) = d.call(&token, Method::GET, "/v1/workspace/projects", None).await;
        assert_eq!(list.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["alices"]);
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::FORBIDDEN, "never past her account");
        assert!(d.people.1.lock().unwrap().iter().any(|m| m == "usr_alice: A machine client was added to your roll account: \"nightly\""));

        // Hers alone: bob neither sees nor revokes it; the operator sees it.
        let clients = |list: &Value| list.as_array().unwrap().iter().map(|c| c["client_id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert!(clients(&d.as_user("usr_bob", Method::GET, "/v1/access/clients", None).await.1).is_empty());
        assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/clients/{id}"), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(clients(&d.as_user("usr_alice", Method::GET, "/v1/access/clients", None).await.1), vec![id.clone()]);
        assert_eq!(clients(&d.call(OPERATOR, Method::GET, "/v1/access/clients", None).await.1), vec![id.clone()]);

        // Past the policy, it waits for an admin: no token until one approves.
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approve_people": ["admin"] }))).await.0, StatusCode::OK);
        let admin = json!([{ "product": "workspace", "resources": "*", "actions": { "admin": "allow" } }]);
        let (_, wide) = d.as_user("usr_alice", Method::POST, "/v1/access/clients", Some(json!({ "name": "wide", "rules": admin }))).await;
        assert_eq!(wide["grant"]["pending"], true, "{wide}");
        let (wide_id, wide_secret) = (wide["client_id"].as_str().unwrap().to_string(), wide["client_secret"].as_str().unwrap().to_string());
        assert_eq!(trade(wide_id.clone(), wide_secret.clone()).await.0, StatusCode::UNAUTHORIZED);
        let grant = wide["grant"]["id"].as_str().unwrap();
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{grant}/approve"), None).await.0, StatusCode::OK);
        assert_eq!(trade(wide_id, wide_secret).await.0, StatusCode::OK);

        // She can't sign in any more: its token stops at once.
        d.people.remove("usr_alice");
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    }
    {
        // Sudo mode (docs/accounts.md): a token made from a person's session needs a recent proof; the
        // operator's token, which has no session, doesn't.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
        d.people.3.lock().unwrap().insert("usr_alice".into());
        let (s, e) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": rules }))).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{e}");
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": rules }))).await.0, StatusCode::CREATED);
        // Connecting a client asks it of rules that reveal or administer anything, an `ask` too
        // (roll apps' production values, not only roll secrets'); a read doesn't. An admin's
        // session, which reaches apps, is asked as anyone's.
        d.people.set_admin("usr_alice", true);
        let redirect = "http://127.0.0.1:43112/callback";
        let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "mine", "redirect_uris": [redirect] }))).await;
        let consent = |actions: Value| json!({ "client_id": client["client_id"], "redirect_uri": redirect, "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "resource": "http://127.0.0.1:7070/v1/mcp", "rules": [{ "product": "apps", "resources": "*", "actions": actions }] });
        let (s, e) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "reveal": "ask" })))).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{e}");
        let (s, out) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "read": "allow" })))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        // Approving a token's access request widens it as much as changing its rules: asked too
        // (denying never), and approved once she's confirmed it's her.
        let (agent, _) = d.token(json!([{ "product": "agents", "resources": "*", "actions": { "read": "ask" } }]), json!({})).await;
        let request = |for_: &'static str| {
            let (d, agent) = (&d, agent.clone());
            async move {
                let (s, a) = d.call(&agent, Method::POST, "/v1/access/requests", Some(json!({ "product": "agents", "action": "admin", "resource": "alice", "for": for_, "reason": "to steer my threads" }))).await;
                assert_eq!(s, StatusCode::ACCEPTED, "{a}");
                a["id"].as_str().unwrap().to_string()
            }
        };
        // Two requests (the same one again is the one already waiting).
        let (wanted, unwanted) = (request("8h").await, request("1h").await);
        let decide = |id: &str, verdict: &str| {
            let (d, path) = (&d, format!("/v1/access/approvals/{id}/{verdict}"));
            async move { d.as_user("usr_alice", Method::POST, &path, None).await }
        };
        let (s, e) = decide(&wanted, "approve").await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{e}");
        let (s, e) = decide(&unwanted, "deny").await;
        assert_eq!((s, e["state"].as_str()), (StatusCode::OK, Some("denied")), "{e}");
        // A new secret for rules that reveal is asked the same: a token's rotation, a machine
        // client's making (its secret is a token).
        let reveal = json!([{ "product": "apps", "resources": "*", "actions": { "reveal": "allow" } }]);
        let (_, ci) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": reveal }))).await;
        let (s, e) = d.as_user("usr_alice", Method::POST, &format!("/v1/access/tokens/{}/rotate", ci["grant"]["id"].as_str().unwrap()), None).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{e}");
        let (s, e) = d.as_user("usr_alice", Method::POST, "/v1/access/clients", Some(json!({ "name": "nightly", "rules": reveal }))).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{e}");
        d.people.3.lock().unwrap().clear();
        let (s, a) = decide(&wanted, "approve").await;
        assert_eq!((s, a["state"].as_str()), (StatusCode::OK, Some("approved")), "{a}");
        assert_eq!(d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": rules }))).await.0, StatusCode::CREATED);
        let (s, out) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent(json!({ "reveal": "allow" })))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
    }
}

/// A leaked token (docs/permissions.md, "Leaked tokens") is revoked as soon as roll finds it, or
/// GitHub's secret scanning reports it: it stops on its next request, says where it was found, the
/// audit log has it, and its person hears of it (as of one about to expire).
#[tokio::test(flavor = "multi_thread")]
async fn a_leaked_token_is_revoked() {
    {
        let d = Daemon::new(50);
        let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert!(roll_access::checksum_ok(&token), "new tokens carry a checksum");
        let found = roll_access::find_secrets(&format!("ROLL_TOKEN={token}\n"));
        let revoked = d.access.revoke_leaked(&found, "acme/site .env at 1a2b3c4d5e6f").unwrap();
        assert_eq!(revoked.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), vec![id.as_str()]);
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
        assert_eq!(g["revoked_why"], "found in acme/site .env at 1a2b3c4d5e6f");
        let (_, log) = d.call(OPERATOR, Method::GET, &format!("/v1/access/audit?grant={id}"), None).await;
        assert!(log.as_array().unwrap().iter().any(|e| e["source"] == "leak" && e["decision"] == "revoke"), "{log}");
        assert!(d.access.revoke_leaked(&found, "again").unwrap().is_empty(), "once");
        // The operator's feed has it (which token and where it was found, never the secret).
        let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
        let e = &feed["events"][0];
        assert_eq!((e["kind"].as_str(), e["grant"].as_str(), e["found_at"].as_str()), (Some("token_revoked"), Some(id.as_str()), Some("acme/site .env at 1a2b3c4d5e6f")), "{feed}");
        assert!(!feed.to_string().contains(&token), "never the secret");

        // Another product's secret (apps' deploy hooks) found the same way goes to its revoker.
        let hook = roll_access::new_secret("rlk_");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        d.access.on_leaked("rlk_", move |secret, why| {
            s2.lock().unwrap().push((secret.to_string(), why.to_string()));
            Some("svc_a's production deploy hook".into())
        });
        let found = roll_access::find_secrets(&format!("curl https://api.roll.sh/v1/apps/hooks/svc_a/production/{hook}"));
        assert_eq!(found, vec![hook.clone()]);
        assert!(d.access.revoke_leaked(&found, "acme/site deploy.sh").unwrap().is_empty(), "no grant of ours");
        assert_eq!(seen.lock().unwrap().as_slice(), [(hook, "found in acme/site deploy.sh".to_string())]);
        let (_, log) = d.call(OPERATOR, Method::GET, "/v1/access/audit?product=apps", None).await;
        assert!(log.as_array().unwrap().iter().any(|e| e["decision"] == "revoke"), "{log}");
    }
    {
        // GitHub's secret scanning partner program reports roll tokens it finds in public code: a report
        // signed with one of GitHub's published keys revokes each live token and answers which were real;
        // an unsigned or wrongly signed one changes nothing.
        use base64::Engine as _;
        use roll_crypto::ring::signature::KeyPair as _;
        // GitHub's key list, served locally: one P-256 key as SubjectPublicKeyInfo PEM.
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let pkcs8 = roll_crypto::ring::signature::EcdsaKeyPair::generate_pkcs8(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = roll_crypto::ring::signature::EcdsaKeyPair::from_pkcs8(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let mut spki = vec![0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00];
        spki.extend_from_slice(pair.public_key().as_ref());
        let pem = format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----", base64::engine::general_purpose::STANDARD.encode(&spki));
        let keys = json!({ "public_keys": [{ "key_identifier": "k1", "key": pem, "is_current": true }] });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/keys", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, Router::new().route("/keys", get(move || async move { axum::Json(keys) }))).await.unwrap() });

        let d = Daemon::with(50, |c| c.github_keys_url = url);
        let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let report = json!([
            { "token": token, "type": "roll_token", "url": "https://github.com/someone/thing/blob/main/.env", "source": "content" },
            { "token": format!("rlt_{}", "a".repeat(40)), "type": "roll_token", "url": "https://github.com/x/y", "source": "content" }
        ])
        .to_string();
        let post = |sig: String| {
            let req = Request::post("/v1/access/leaks/github")
                .header("content-type", "application/json")
                .header("github-public-key-identifier", "k1")
                .header("github-public-key-signature", sig)
                .body(Body::from(report.clone()))
                .unwrap();
            d.router.clone().oneshot(req)
        };
        let forged = base64::engine::general_purpose::STANDARD.encode(pair.sign(&rng, b"something else").unwrap().as_ref());
        assert_eq!(post(forged).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK, "a forged report revokes nothing");

        let sig = base64::engine::general_purpose::STANDARD.encode(pair.sign(&rng, report.as_bytes()).unwrap().as_ref());
        let resp = post(sig).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let answer: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let labels: Vec<&str> = answer.as_array().unwrap().iter().map(|a| a["label"].as_str().unwrap()).collect();
        assert_eq!(labels, vec!["true_positive", "false_positive"], "{answer}");
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
        assert_eq!(g["revoked_why"], "found in https://github.com/someone/thing/blob/main/.env (GitHub secret scanning)");
    }
    {
        // A person hears of their own tokens by mail (GitHub mails a token's owner): when one is about to
        // expire and when roll revokes one as leaked. Nobody else hears of them, and an operator's token
        // mails no one.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        d.people.add("usr_bob", "bob");
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
        let soon = code_sql::now_ms() + 2 * 86_400_000;
        let (s, made) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "cursor", "rules": rules, "expires_at": soon }))).await;
        assert_eq!(s, StatusCode::CREATED, "{made}");
        d.token(rules.clone(), json!({ "name": "ci", "expires_at": soon })).await;

        let told = |want: Vec<&'static str>| {
            let people = d.people.clone();
            async move {
                for _ in 0..100 {
                    if *people.1.lock().unwrap() == want {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                panic!("told {:?}, not {want:?}", people.1.lock().unwrap());
            }
        };
        // Added to her account: she hears at once (a token from a stolen session is noticed).
        told(vec!["usr_alice: A token was added to your roll account: \"cursor\""]).await;
        assert!(d.access.expiry_digest().await.unwrap());
        told(vec!["usr_alice: A token was added to your roll account: \"cursor\"", "usr_alice: Your roll token \"cursor\" expires within a week"]).await;

        let token = made["token"].as_str().unwrap().to_string();
        assert_eq!(d.access.revoke_leaked(&[token], "a public gist").unwrap().len(), 1);
        told(vec![
            "usr_alice: A token was added to your roll account: \"cursor\"",
            "usr_alice: Your roll token \"cursor\" expires within a week",
            "usr_alice: roll revoked your token \"cursor\"",
        ])
        .await;

        // A device signed in with a code she entered (or was tricked into entering): she hears it.
        let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "roll CLI", "redirect_uris": [], "grant_types": ["urn:ietf:params:oauth:grant-type:device_code"] }))).await;
        let (_, dev) = d.form("/v1/access/oauth/device_authorization", &[("client_id", client["client_id"].as_str().unwrap())]).await;
        let code = dev["user_code"].as_str().unwrap();
        assert_eq!(d.as_user("usr_alice", Method::POST, &format!("/v1/access/oauth/devices/{code}"), Some(json!({ "rules": rules }))).await.0, StatusCode::OK);
        told(vec![
            "usr_alice: A token was added to your roll account: \"cursor\"",
            "usr_alice: Your roll token \"cursor\" expires within a week",
            "usr_alice: roll revoked your token \"cursor\"",
            "usr_alice: A device was signed in to your roll account",
        ])
        .await;
    }
}

/// Which rule decided (docs/permissions.md, "Which rule decided"): each request a token's rules
/// allowed names the rule that did, in its audit row and in `/check`'s answer (its index, the
/// rules' hash, the rule itself), whoever checks; a denial names none.
#[tokio::test(flavor = "multi_thread")]
async fn the_rule_that_decided_is_named() {
    let d = Daemon::new(50);
    let rules = json!([
        { "product": "postgres", "resources": "*", "actions": { "read": "allow" } },
        { "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "delete": "allow" } }
    ]);
    let (token, grant) = d.token(rules, json!({})).await;
    let (_, stored) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
    assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pb", None).await.0, StatusCode::FORBIDDEN);
    // Its three requests and its making (`create`).
    let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().is_some_and(|l| l.len() >= 4)).await;
    let row = |action: &str, decision: &str| log.as_array().unwrap().iter().find(|e| e["action"] == action && e["decision"] == decision).map(|e| e["rule"].clone()).unwrap_or_else(|| panic!("{log}"));
    let (read, delete) = (row("read", "allow"), row("delete", "allow"));
    assert_eq!((&read["kind"], &read["index"], &read["text"]), (&json!("rule"), &json!(0), &stored["rules"][0]), "{log}");
    assert_eq!((&delete["index"], &delete["text"]), (&json!(1), &stored["rules"][1]), "{log}");
    assert!(read["hash"].as_str().is_some_and(|h| h.len() == 12) && read["hash"] == delete["hash"], "{log}");
    assert!(row("delete", "deny").is_null(), "{log}");
    // `/check` names the same, the token checking itself and the operator checking it; a denial none.
    for (who, extra) in [(token.as_str(), json!({})), (OPERATOR, json!({ "token": grant }))] {
        let check = |path: &str| {
            let mut body = json!({ "method": "DELETE", "path": path });
            body.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
            d.call(who, Method::POST, "/v1/access/check", Some(body))
        };
        let (_, c) = check("/v1/projects/pa").await;
        assert_eq!((&c["decision"], &c["rule"]), (&json!("allow"), &delete), "{c}");
        let (_, c) = check("/v1/projects/pb").await;
        assert_eq!((&c["decision"], &c["rule"]), (&json!("deny"), &Value::Null), "{c}");
    }
}

/// Approving can also allow what's asked again (docs/permissions.md, "Remembered approvals"): the
/// same action on the same resource for a while or for good. Another resource still asks, and a
/// while never becomes for good through a token the token makes.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_can_be_remembered() {
    let d = Daemon::new(50);
    let rules = json!([
        { "product": "postgres", "resources": "*", "actions": { "delete": "ask" } },
        { "product": "access", "resources": "*", "actions": { "admin": "allow" } }
    ]);
    let (token, id) = d.token(rules, json!({})).await;
    let ask = |project: &'static str| {
        let (d, token) = (&d, token.clone());
        async move { d.call(&token, Method::DELETE, &format!("/v1/projects/{project}"), None).await }
    };
    let apr = ask("pa").await.1["approval"].as_str().unwrap().to_string();
    let approve = |apr: String, remember: Value| {
        let d = &d;
        async move { d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": remember }))).await }
    };
    assert_eq!(approve(apr.clone(), json!("forever")).await.0, StatusCode::BAD_REQUEST, "nothing is decided");
    // For 30 days (a developer's own CLI): the longest a while lasts.
    assert_eq!(approve(apr.clone(), json!("30d")).await.0, StatusCode::OK);
    // The product is told which approval let the request run, who decided it and, for a
    // remembered rule, until when (its audit names them).
    let (s, ran) = d.send(&token, Method::DELETE, "/v1/projects/pa", None, &[("x-roll-approval", &apr)]).await;
    assert_eq!((s, ran["approved"]["id"].as_str(), ran["approved"]["by"][0].as_str()), (StatusCode::OK, Some(apr.as_str()), Some("operator")), "{ran}");
    let hour = apr.clone();
    // For 30 days: the same request runs without asking; another project still asks.
    let (s, ran) = ask("pa").await;
    let until = ran["approved"]["until"].as_i64().unwrap_or(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert_eq!((s, ran["approved"]["id"].as_str()), (StatusCode::OK, Some(hour.as_str())), "{ran}");
    assert!(until > now + 29 * 24 * 3_600_000 && until <= now + 30 * 24 * 3_600_000, "until in 30 days: {ran}");
    // Its audit row names the rule that approval lent, not one of the token's: the token's own
    // `ask` rule decided the approved run before it.
    let log = d.audit_until(&format!("/v1/access/audit?grant={id}&action=delete"), |l| l.as_array().is_some_and(|l| l.iter().any(|e| e["decision"] == "allow"))).await;
    let rule_of = |decision: &str| log.as_array().unwrap().iter().find(|e| e["decision"] == decision && e["approval"].is_string()).map(|e| e["rule"].clone());
    let lent = rule_of("allow").unwrap_or_else(|| panic!("{log}"));
    assert_eq!((&lent["kind"], &lent["approval"], &lent["text"]["actions"]), (&json!("temporary"), &json!(hour), &json!({ "delete": "allow" })), "{log}");
    let asked = rule_of("ask").unwrap_or_else(|| panic!("{log}"));
    assert_eq!((&asked["kind"], &asked["index"]), (&json!("rule"), &json!(0)), "{log}");
    let (_, pending) = ask("pb").await;
    assert_eq!(pending["code"], "approval_pending");
    // Approved once: that request alone (no until).
    let once = pending["approval"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{once}/approve"), Some(json!({}))).await.0, StatusCode::OK);
    let (s, ran) = d.send(&token, Method::DELETE, "/v1/projects/pb", None, &[("x-roll-approval", &once)]).await;
    assert_eq!((s, ran["approved"]["id"].as_str(), ran["approved"]["until"].is_null()), (StatusCode::OK, Some(once.as_str()), true), "{ran}");
    // A while never becomes for good through a token it makes.
    let child = json!({ "name": "child", "rules": [{ "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "delete": "allow" } }] });
    assert_eq!(d.call(&token, Method::POST, "/v1/access/tokens", Some(child)).await.0, StatusCode::FORBIDDEN);
    // Always: a rule of the token.
    let apr = ask("pc").await.1["approval"].as_str().unwrap().to_string();
    assert_eq!(approve(apr, json!("always")).await.0, StatusCode::OK);
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await;
    assert_eq!((g["temporary"].as_array().map(Vec::len), g["rules"].as_array().map(Vec::len)), (Some(1), Some(3)), "{g}");
    assert_eq!(g["temporary"][0]["approval"].as_str(), Some(hour.as_str()), "a while names the approval that allowed it");
    assert_eq!(ask("pc").await.0, StatusCode::OK);
    // Taken back before it's up: asking again.
    assert_eq!(d.call(&token, Method::DELETE, &format!("/v1/access/tokens/{id}/temporary/{hour}"), None).await.0, StatusCode::FORBIDDEN, "only the operator");
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{id}/temporary/{hour}"), None).await.0, StatusCode::OK);
    // (The approval itself is taken back too: it never ran the request, the rule did.)
    let again = ask("pa").await;
    assert_eq!(again.1["code"], "approval_pending", "{again:?}");

    // "Ask for anything else": what the rules don't allow asks instead of being refused, and an
    // approval remembered for good grows the token. The operator's routes stay shut.
    let (asks, asks_id) = d.token(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]), json!({ "ask_otherwise": true })).await;
    let (_, pending) = d.call(&asks, Method::DELETE, "/v1/projects/pd", None).await;
    let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
    assert_eq!(approve(apr, json!("always")).await.0, StatusCode::OK);
    assert_eq!(d.call(&asks, Method::DELETE, "/v1/projects/pd", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&asks, Method::GET, "/v1/unclassified", None).await.1["code"], "operator_only");
    // Its dry run says what the gate would: ask.
    let (_, c) = d.call(&asks, Method::POST, "/v1/access/check", Some(json!({ "method": "DELETE", "path": "/v1/projects/pz" }))).await;
    assert_eq!(c["decision"], "ask", "{c}");
    let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{asks_id}"), None).await;
    assert_eq!(g["rules"].as_array().map(Vec::len), Some(2), "{g}");
    // A token's page lists its own approvals, however many others there are.
    // (`id`'s approvals are older than `asks`' just now.)
    let (_, its) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals?grant={id}&limit=1"), None).await;
    assert_eq!(its.as_array().map(|l| l.iter().filter(|x| x["grant_id"] == json!(id)).count()), Some(1), "{its}");
    // Only a token that asks may make one that asks.
    let child = |ask: bool| json!({ "name": "child", "rules": [{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }], "ask_otherwise": ask });
    assert_eq!(d.call(&token, Method::POST, "/v1/access/tokens", Some(child(false))).await.0, StatusCode::CREATED);
    let (s, e) = d.call(&token, Method::POST, "/v1/access/tokens", Some(child(true))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");

    // Copying another environment's variables is reading them: it needs reveal there too.
    let (dev, _) = d.token(json!([{ "product": "apps", "resources": "*", "environments": ["dev", "dev2"], "actions": { "write": "allow", "reveal": "allow" } }]), json!({})).await;
    let put = |from: Value| {
        let (d, t) = (&d, dev.clone());
        async move { d.call(&t, Method::PUT, "/v1/apps/services/svc_a/environments/dev2", Some(json!({ "variables_from": from }))).await }
    };
    let (s, e) = put(json!("production")).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("reveal")), "{e}");
    assert_eq!(put(json!("dev")).await.0, StatusCode::OK);
    // Where a copy asks, the approval is about the environment copied from.
    let (copier, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "write": "allow", "reveal": "ask" } }]), json!({})).await;
    let (_, pending) = d.call(&copier, Method::PUT, "/v1/apps/services/svc_a/environments/staging", Some(json!({ "variables_from": "production" }))).await;
    let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
    let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
    assert_eq!((asked["action"].as_str(), asked["environment"].as_str()), (Some("reveal"), Some("production")), "{asked}");
    assert_eq!(d.call(&dev, Method::PUT, "/v1/apps/services/svc_a/environments/dev2", Some(json!({}))).await.0, StatusCode::OK);
    // So is restoring another environment's volume backup: its data (a template's users) comes too.
    let (restorer, _) = d.token(json!([{ "product": "apps", "resources": "*", "environments": ["dev", "dev2"], "actions": { "delete": "allow", "reveal": "allow" } }]), json!({})).await;
    let (s, e) = d.call(&restorer, Method::POST, "/v1/apps/services/svc_a/environments/dev2/volume/backups/bk_a/restore", Some(json!({ "from": "production" }))).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("reveal")), "{e}");
    // Secrets' promote names where it copies from in the query: the same rule.
    let (promoter, _) = d.token(json!([{ "product": "secrets", "resources": "*", "environments": ["development", "staging"], "actions": { "write": "allow", "reveal": "allow" } }]), json!({})).await;
    let promote = |from: &'static str| {
        let (d, t) = (&d, promoter.clone());
        async move { d.call(&t, Method::POST, &format!("/v1/secrets/projects/prj_s/environments/staging/promote?from={from}"), Some(json!({}))).await }
    };
    let (s, e) = promote("production").await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("reveal")), "{e}");
    // A parameter the decision reads is given once (secrets would read another copy of it).
    assert_eq!(promote("development&from=production").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(promote("development").await.0, StatusCode::OK);
    // Imports read each in-project source (reveal there); another project's folder is admin.
    let import = |list: Value| {
        let (d, t) = (&d, promoter.clone());
        async move { d.call(&t, Method::PUT, "/v1/secrets/projects/prj_s/environments/staging/imports?path=/api", Some(list)).await }
    };
    let (s, e) = import(json!([{ "environment": "development", "path": "/" }, { "environment": "production", "path": "/" }])).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("reveal")), "{e}");
    assert_eq!(import(json!([{ "environment": "development", "path": "/" }])).await.0, StatusCode::OK);
    let (s, e) = import(json!([{ "project": "prj_o", "environment": "development", "path": "/" }])).await;
    assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("admin")), "{e}");
    // Asked about an import, the approval is about the folder imported; denied, asking again
    // answers the denial instead of asking the person again.
    let (asks, _) = d.token(json!([{ "product": "secrets", "resources": "*", "actions": { "write": "allow", "reveal": "ask" } }]), json!({})).await;
    let put = || {
        let (d, t) = (&d, asks.clone());
        async move { d.call(&t, Method::PUT, "/v1/secrets/projects/prj_s/environments/staging/imports?path=/app", Some(json!([{ "environment": "production", "path": "/db" }]))).await }
    };
    let apr = put().await.1["approval"].as_str().unwrap().to_string();
    let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
    assert_eq!((asked["environment"].as_str(), asked["scope_path"].as_str()), (Some("production"), Some("/db")), "{asked}");
    d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/deny"), Some(json!({ "reason": "not prod" }))).await;
    let (_, again) = put().await;
    assert_eq!((again["code"].as_str(), again["approval"].as_str()), (Some("denied"), Some(apr.as_str())), "{again}");

    // Remembered where it was asked: development's values, never production's.
    let (secrets, _) = d.token(json!([{ "product": "secrets", "resources": "*", "actions": { "reveal": "ask" } }]), json!({})).await;
    let values = |env: &'static str| {
        let (d, t) = (&d, secrets.clone());
        async move { d.call(&t, Method::GET, &format!("/v1/secrets/projects/prj_s/environments/{env}/values"), None).await }
    };
    let apr = values("development").await.1["approval"].as_str().unwrap().to_string();
    assert_eq!(approve(apr, json!("1h")).await.0, StatusCode::OK);
    assert_eq!(values("development").await.0, StatusCode::OK);
    assert_eq!(values("production").await.1["code"], "approval_pending");
}

/// Machine clients (OAuth client credentials): the operator makes one with rules; it trades its
/// secret, or a JWT it signs with its key, for an hour's token that does what its rules allow and
/// nothing more; an assertion works once; and revoking the client ends its tokens.
#[tokio::test]
async fn a_machine_client_trades_its_credential_for_a_token_its_rules_bound() {
    use base64::Engine;
    let d = Daemon::new(50);
    let rules = json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "read": "allow" } }]);
    let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "ci", "rules": rules }))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let (id, secret) = (made["client_id"].as_str().unwrap().to_string(), made["client_secret"].as_str().unwrap().to_string());
    let (s, wrong) = d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &id), ("client_secret", "rlc_nope")]).await;
    assert_eq!((s, wrong["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_client")));
    let (s, got) = d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &id), ("client_secret", &secret)]).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    let token = got["access_token"].as_str().unwrap().to_string();
    let search = |t: String| {
        let d = &d;
        async move { d.call(&t, Method::POST, "/v1/search/clusters/cl_1/indices/logs/search", Some(json!({}))).await.0 }
    };
    assert_eq!(search(token.clone()).await, StatusCode::OK);
    assert_eq!(d.call(&token, Method::GET, "/v1/secrets/projects/prj_a/transit", None).await.0, StatusCode::FORBIDDEN, "only what its rules allow");
    assert_eq!(d.call(&token, Method::GET, "/v1/access/clients", None).await.0, StatusCode::FORBIDDEN, "a client never manages clients");
    // A token can be asked for narrower: scope=read-only keeps only its rules' reads.
    let wide = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]);
    let (_, w) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "wide", "rules": wide }))).await;
    let (wid, wsecret) = (w["client_id"].as_str().unwrap().to_string(), w["client_secret"].as_str().unwrap().to_string());
    let trade = |scope: &'static str| {
        let (d, wid, wsecret) = (&d, wid.clone(), wsecret.clone());
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &wid), ("client_secret", &wsecret), ("scope", scope)]).await }
    };
    let (_, ro) = trade("read-only").await;
    assert_eq!(ro["scope"], "read-only", "{ro}");
    let ro = ro["access_token"].as_str().unwrap().to_string();
    assert_eq!(d.call(&ro, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&ro, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "nope" }))).await.0, StatusCode::FORBIDDEN, "read-only can't write");
    let full = trade("granted").await.1["access_token"].as_str().unwrap().to_string();
    assert_eq!(d.call(&full, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "yes" }))).await.0, StatusCode::CREATED, "its rules otherwise");
    assert_eq!(trade("full").await.1["error"], "invalid_scope", "never wider");
    // Each sign-in is in the audit log on the client's grant: who, with what (never a secret);
    // and its making is too, named for what it was.
    let wgrant = w["grant"]["id"].as_str().unwrap().to_string();
    // (Audit rows are written off the request: wait for the making's too, not only the sign-ins.)
    let log = d
        .audit_until(&format!("/v1/access/audit?grant={wgrant}"), |l| {
            let rows = l.as_array().unwrap();
            rows.iter().filter(|e| e["decision"] == "sign_in").count() >= 2 && rows.iter().any(|e| e["decision"] == "create_client")
        })
        .await;
    let sign_in = log.as_array().unwrap().iter().find(|e| e["decision"] == "sign_in").unwrap();
    assert_eq!((sign_in["args"]["by"].as_str(), sign_in["args"]["credential"].as_str()), (Some(wid.as_str()), Some("secret")), "{sign_in}");
    assert!(!log.to_string().contains(&wsecret), "no secret in the log");
    assert!(log.as_array().unwrap().iter().any(|e| e["decision"] == "create_client"), "{log}");
    // The list says when it last signed in (never, for one that hasn't).
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/clients", None).await;
    let seen = |c: &str| list.as_array().unwrap().iter().find(|e| e["client_id"] == c).map(|e| e["last_sign_in"].is_i64());
    assert_eq!((seen(&wid), seen(&id)), (Some(true), Some(true)), "{list}");
    // Its id is no ordinary OAuth client's: no device or consent flow may hang another grant on
    // it (someone else's, which its sign-ins could then land on).
    let (s, e) = d.form("/v1/access/oauth/device_authorization", &[("client_id", &id)]).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_client")), "{e}");

    // A key it signs with: nothing secret is stored, and an assertion works once.
    let mut seed = [0u8; 32];
    roll_crypto::random(&mut seed);
    let public = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
    let jwk = json!({ "kty": "OKP", "crv": "Ed25519", "x": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public.as_bytes()) });
    let (s, keyed) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "deployer", "rules": rules, "public_jwk": jwk }))).await;
    assert!(s == StatusCode::CREATED && keyed.get("client_secret").is_none(), "{keyed}");
    let kid = keyed["client_id"].as_str().unwrap().to_string();
    let mut der = vec![0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
    der.extend_from_slice(&seed);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let claims = json!({ "iss": kid, "sub": kid, "aud": made["token_endpoint"], "exp": now + 60, "jti": "one" });
    let jwt = roll_crypto::jwt::encode(&roll_crypto::jwt::Header::new(roll_crypto::jwt::Algorithm::EdDSA), &claims, &roll_crypto::jwt::EncodingKey::from_ed_der(&der)).unwrap();
    let assert_with = |jwt: String| {
        let d = &d;
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_assertion_type", "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"), ("client_assertion", &jwt)]).await }
    };
    let (s, signed) = assert_with(jwt.clone()).await;
    assert_eq!(s, StatusCode::OK, "{signed}");
    assert_eq!(search(signed["access_token"].as_str().unwrap().to_string()).await, StatusCode::OK);
    assert_eq!(assert_with(jwt).await.0, StatusCode::UNAUTHORIZED, "a replayed assertion");
    // The checkup nudges a client on a secret toward a key (or CI's own identity), not one on a key.
    let (_, check) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    let kinds = |grant: &Value| check["tokens"].as_array().unwrap().iter().find(|c| c["grant"]["id"] == *grant).map(|c| c["findings"].as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()).unwrap_or_default();
    assert!(kinds(&made["grant"]["id"]).contains(&"secret_client".to_string()) && !kinds(&keyed["grant"]["id"]).contains(&"secret_client".to_string()), "{check}");

    // Rotated, it keeps its id: kept a minute, the old secret works beside the new one; rotated
    // again keeping nothing, the old ones stop at once, and so do the tokens they got.
    let (_, rot) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "rotating", "rules": rules }))).await;
    let rid = rot["client_id"].as_str().unwrap().to_string();
    let trade = |s: String| {
        let (d, rid) = (&d, rid.clone());
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &rid), ("client_secret", &s)]).await }
    };
    let first = rot["client_secret"].as_str().unwrap().to_string();
    let early = trade(first.clone()).await.1["access_token"].as_str().unwrap().to_string();
    let rotate = |body: Value| {
        let (d, path) = (&d, format!("/v1/access/clients/{rid}/rotate"));
        async move { d.call(OPERATOR, Method::POST, &path, Some(body)).await.1["client_secret"].as_str().unwrap().to_string() }
    };
    let second = rotate(json!({ "keep_old_for_s": 60 })).await;
    assert_eq!((trade(first.clone()).await.0, trade(second.clone()).await.0), (StatusCode::OK, StatusCode::OK));
    let third = rotate(json!({})).await;
    assert_eq!((trade(first).await.0, trade(second).await.0, trade(third).await.0), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED, StatusCode::OK));
    assert_eq!(search(early).await, StatusCode::UNAUTHORIZED, "what the old secret got stops too");

    // A leaked secret (found in a push, say) revokes the client, and so its tokens, at once.
    assert!(roll_access::checksum_ok(&secret));
    assert_eq!(d.access.revoke_leaked(std::slice::from_ref(&secret), "a test").unwrap().len(), 1);
    assert_eq!(search(token).await, StatusCode::UNAUTHORIZED);
    // Revoking one by hand does the same.
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/clients/{kid}"), None).await.0, StatusCode::OK);
    assert_eq!(search(signed["access_token"].as_str().unwrap().to_string()).await, StatusCode::UNAUTHORIZED);
}

/// A machine client can trust CI's own OIDC token instead of holding a credential (trusted
/// publishing): a token from its repository and branch signs in for an hour's token within its
/// rules; anyone else's, another audience, an expired one or one another key signed doesn't, and a
/// shared issuer's identity must name one repository.
/// An agent narrows its own token for a sub-agent (RFC 8693 token exchange): the child does only
/// what it asked for, never more than its parent, never past its parent's end, at most two
/// exchanges deep, and its parent's revoke stops it (and its own child) at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_narrows_itself_for_a_sub_agent() {
    let d = Daemon::new(50);
    let ends = chrono::Utc::now().timestamp_millis() + 30 * 60_000;
    let both = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]);
    let (parent, parent_id) = d.token(both.clone(), json!({ "expires_at": ends })).await;
    // The flow guard's marks are the family's (docs/mcp.md, "Flow guard"): a child starts with its
    // parent's, so a fresh child never sends out what its parent read.
    d.access.mark(&parent_id, roll_access::flow::Mark::Untrusted, "an issue").await;
    let reads = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let exchange = |subject: String, rules: Value| {
        let d = &d;
        async move {
            let rules = rules.to_string();
            d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"), ("subject_token", &subject), ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token"), ("rules", &rules)]).await
        }
    };
    let (s, got) = exchange(parent.clone(), reads.clone()).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    assert_eq!((got["issued_token_type"].as_str(), got["token_type"].as_str()), (Some("urn:ietf:params:oauth:token-type:access_token"), Some("Bearer")), "{got}");
    assert!(got.get("refresh_token").is_none(), "{got}");
    // An hour asked (the default), its parent's end given: never past it.
    let left = got["expires_in"].as_i64().unwrap();
    assert!((1700..=1800).contains(&left), "{got}");
    let (child, child_id) = (got["access_token"].as_str().unwrap().to_string(), got["grant_id"].as_str().unwrap().to_string());
    let (_, row) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{child_id}"), None).await;
    assert_eq!((row["created_by"].as_str(), row["expires_at"].as_i64()), (Some(format!("exchange:{parent_id}").as_str()), Some(ends)), "{row}");

    // Within its rules it works; outside them it's refused.
    assert_eq!(d.call(&child, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&child, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "nope" }))).await.0, StatusCode::FORBIDDEN);
    // Wider than its parent, or than itself, is invalid_scope.
    let search = json!([{ "product": "search", "resources": "*", "actions": { "read": "allow" } }]);
    assert_eq!(exchange(parent.clone(), search).await.1["error"], "invalid_scope");
    assert_eq!(exchange(child.clone(), both).await.1["error"], "invalid_scope");

    // A child of a child, and no deeper.
    let (s, got) = exchange(child.clone(), reads.clone()).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    let grandchild = got["access_token"].as_str().unwrap().to_string();
    assert_eq!(d.call(&grandchild, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    assert_eq!(exchange(grandchild.clone(), reads).await.1["error"], "invalid_grant", "two deep at most");
    // A grandchild's read marks the whole family: its answers reach its parents' agents.
    let grandchild_id = got["grant_id"].as_str().unwrap().to_string();
    d.access.mark(&grandchild_id, roll_access::flow::Mark::Private(roll_access::flow::ROLL), "a query").await;
    let now = chrono::Utc::now().timestamp_millis();
    for id in [&parent_id, &child_id, &grandchild_id] {
        assert_eq!(d.access.store.get(id).unwrap().taint.both(now), Some(("an issue", "a query")), "{id}");
    }

    // The exchange is on the parent's audit log, naming the child.
    let log = d.audit_until(&format!("/v1/access/audit?grant={parent_id}"), |l| l.as_array().is_some_and(|r| r.iter().any(|e| e["decision"] == "exchange"))).await;
    assert!(log.as_array().unwrap().iter().any(|e| e["decision"] == "exchange" && e["args"]["child"] == child_id.as_str()), "{log}");
    assert!(!log.to_string().contains(&child), "no token in the log");

    // Revoking the parent revokes its children, theirs too, in the same write.
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{parent_id}"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&child, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(d.call(&grandchild, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    let (_, row) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{child_id}"), None).await;
    assert!(row["revoked_at"].is_i64(), "{row}");
}

#[tokio::test]
async fn a_ci_job_signs_in_with_its_own_oidc_token() {
    use base64::Engine;
    use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let d = Daemon::new(50);
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let pair = |rng: &roll_crypto::ring::rand::SystemRandom| {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, rng).unwrap();
        let point = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), rng).unwrap().public_key().as_ref().to_vec();
        (pkcs8.as_ref().to_vec(), point)
    };
    let (ci_key, ci_point) = pair(&rng);
    let (other_key, _) = pair(&rng);
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    // GitHub's issuer, its keys pinned (no fetch in a test).
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "gh1", "x": b64(&ci_point[1..33]), "y": b64(&ci_point[33..]) }] }).to_string();
    let gh = "https://token.actions.githubusercontent.com";
    let rules = json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "read": "allow" } }]);
    let open = json!({ "name": "deploy", "rules": rules, "oidc": { "issuer": gh, "subject": "repo:*", "jwks": jwks } });
    assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(open)).await.0, StatusCode::BAD_REQUEST, "a shared issuer's identity names one repository");
    let body = json!({ "name": "deploy", "rules": rules, "oidc": { "issuer": gh, "subject": "repo:acme/web:ref:refs/heads/main", "claims": { "repository_owner_id": "42" }, "jwks": jwks } });
    let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(body)).await;
    assert!(s == StatusCode::CREATED && made.get("client_secret").is_none(), "{made}");
    let id = made["client_id"].as_str().unwrap().to_string();
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/clients", None).await;
    let trusts = &list.as_array().unwrap().iter().find(|c| c["client_id"] == id.as_str()).unwrap()["trusts"];
    assert_eq!((trusts["subject"].as_str(), trusts["pinned_keys"].as_u64()), (Some("repo:acme/web:ref:refs/heads/main"), Some(1)), "{trusts}");
    let aud = trusts["audience"].as_str().unwrap().to_string();

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mint = |key: &[u8], claims: Value| {
        let mut h = roll_crypto::jwt::Header::new(roll_crypto::jwt::Algorithm::ES256);
        h.kid = Some("gh1".into());
        roll_crypto::jwt::encode(&h, &claims, &roll_crypto::jwt::EncodingKey::from_ec_der(key)).unwrap()
    };
    let claims = |sub: &str, aud: &str, exp: i64| json!({ "iss": gh, "sub": sub, "aud": aud, "exp": exp, "iat": now, "repository_owner_id": "42" });
    let sign_in = |jwt: String| {
        let (d, id) = (&d, id.clone());
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("client_id", &id), ("assertion", &jwt)]).await }
    };
    let (s, got) = sign_in(mint(&ci_key, claims("repo:acme/web:ref:refs/heads/main", &aud, now + 300))).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    let token = got["access_token"].as_str().unwrap().to_string();
    assert_eq!(d.call(&token, Method::POST, "/v1/search/clusters/cl_1/indices/logs/search", Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::GET, "/v1/secrets/projects/prj_a/transit", None).await.0, StatusCode::FORBIDDEN, "only what its rules allow");
    // The audit log says which CI run signed in: the token's subject, never the token.
    let grant = made["grant"]["id"].as_str().unwrap();
    let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().unwrap().iter().any(|e| e["decision"] == "sign_in")).await;
    let row = log.as_array().unwrap().iter().find(|e| e["decision"] == "sign_in").unwrap();
    assert_eq!((row["args"]["credential"].as_str(), row["args"]["subject"].as_str()), (Some("oidc"), Some("repo:acme/web:ref:refs/heads/main")), "{row}");

    for (why, jwt) in [
        ("another repository", mint(&ci_key, claims("repo:evil/web:ref:refs/heads/main", &aud, now + 300))),
        ("another branch", mint(&ci_key, claims("repo:acme/web:ref:refs/heads/dev", &aud, now + 300))),
        ("another audience", mint(&ci_key, claims("repo:acme/web:ref:refs/heads/main", "https://elsewhere.example", now + 300))),
        ("expired", mint(&ci_key, claims("repo:acme/web:ref:refs/heads/main", &aud, now - 600))),
        ("another key", mint(&other_key, claims("repo:acme/web:ref:refs/heads/main", &aud, now + 300))),
    ] {
        let (s, e) = sign_in(jwt).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "{why}: {e}");
    }
    // An identity stored before roll-oidc knew a spelling of a shared issuer (`…com/`, #1650) is
    // checked again at every sign-in: another repository's run stays out.
    if std::env::var(code_sql::TEST_DATABASE_ENV).map_or(true, |u| u.is_empty()) {
        let db = code_sql::Db::open_sqlite(&d._dir.path().join("access.db"), code_sql::SqliteOptions { readers: 1, cache_kib: 2048 }).unwrap();
        let stored = json!({ "issuer": format!("{gh}/"), "audience": aud, "subject": "repo:*", "jwks": jwks }).to_string();
        db.write(|c| c.execute("UPDATE oauth_clients SET oidc = ? WHERE id = ?", code_sql::params![stored, id])).unwrap();
        let (s, e) = sign_in(mint(&ci_key, claims("repo:evil/web:ref:refs/heads/main", &aud, now + 300))).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "a stored open identity: {e}");
    }
}

/// SEP-1933 (Workload Identity Federation), as its draft and the conformance suite's
/// `auth/wif-jwt-bearer` scenario put it: a workload trades its platform's token with RFC 7523's
/// `jwt-bearer` grant, `grant_type`, `assertion` and `resource` only, no client id; its `aud` names
/// roll's authorization server (the issuer, with or without its `/`, or the token endpoint); an
/// expired, misaddressed, foreign or untrusted token is `invalid_grant`.
#[tokio::test]
async fn a_workload_signs_in_as_sep_1933_profiles_it() {
    use base64::Engine;
    use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let d = Daemon::new(50);
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let pair = |rng: &roll_crypto::ring::rand::SystemRandom| {
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, rng).unwrap();
        let point = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), rng).unwrap().public_key().as_ref().to_vec();
        (pkcs8.as_ref().to_vec(), point)
    };
    let ((key, point), (other_key, _)) = (pair(&rng), pair(&rng));
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string();
    let (_, meta) = d.call("", Method::GET, "/.well-known/oauth-authorization-server", None).await;
    assert!(meta["grant_types_supported"].as_array().unwrap().iter().any(|g| g == "urn:ietf:params:oauth:grant-type:jwt-bearer"), "{meta}");
    let issuer = meta["issuer"].as_str().unwrap().trim_end_matches('/').to_string();
    let endpoint = meta["token_endpoint"].as_str().unwrap().to_string();
    // A cluster's own issuer (a Kubernetes service account), its keys pinned; the default audience.
    let k8s = "https://k8s.example";
    let sa = "system:serviceaccount:ci:deployer";
    let rules = json!([{ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "read": "allow" } }]);
    let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "deployer", "rules": rules, "oidc": { "issuer": k8s, "subject": sa, "jwks": jwks } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mint = |key: &[u8], sub: &str, aud: &str, exp: i64| {
        let claims = json!({ "iss": k8s, "sub": sub, "aud": aud, "exp": exp, "iat": now, "jti": format!("{sub}-{aud}-{exp}") });
        roll_crypto::jwt::encode(&roll_crypto::jwt::Header::new(roll_crypto::jwt::Algorithm::ES256), &claims, &roll_crypto::jwt::EncodingKey::from_ec_der(key)).unwrap()
    };
    let mcp = format!("{issuer}/v1/mcp");
    let sign_in = |jwt: String, extra: Vec<(&'static str, String)>| {
        let (d, mcp) = (&d, mcp.clone());
        async move {
            let mut form = vec![("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer".to_string()), ("resource", mcp)];
            if !jwt.is_empty() {
                form.push(("assertion", jwt));
            }
            form.extend(extra);
            let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
            d.form("/v1/access/oauth/token", &form).await
        }
    };
    // No client id: the one client that trusts the token. Each spelling of roll's own audience.
    for aud in [issuer.clone(), format!("{issuer}/"), endpoint.clone()] {
        let (s, got) = sign_in(mint(&key, sa, &aud, now + 300), vec![]).await;
        assert_eq!((s, got["token_type"].as_str()), (StatusCode::OK, Some("Bearer")), "aud {aud}: {got}");
        let token = got["access_token"].as_str().unwrap();
        assert_eq!(d.call(token, Method::POST, "/v1/search/clusters/cl_1/indices/logs/search", Some(json!({}))).await.0, StatusCode::OK);
    }
    for (why, jwt, error) in [
        ("another audience", mint(&key, sa, "https://wrong.example", now + 300), "invalid_grant"),
        ("expired", mint(&key, sa, &issuer, now - 600), "invalid_grant"),
        ("another key", mint(&other_key, sa, &issuer, now + 300), "invalid_grant"),
        ("a workload nobody trusts", mint(&key, "system:serviceaccount:ci:intruder", &issuer, now + 300), "invalid_grant"),
        ("malformed", "not.a.jwt".to_string(), "invalid_grant"),
        ("no assertion", String::new(), "invalid_request"),
    ] {
        let (s, e) = sign_in(jwt, vec![]).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some(error)), "{why}: {e}");
    }
    let (_, e) = sign_in(mint(&key, sa, &issuer, now + 300), vec![("resource", "https://elsewhere.example/mcp".into())]).await;
    assert_eq!(e["error"], "invalid_target", "{e}");
    // A second client trusting the same workload: the token alone can't say which, so it names one.
    let (_, second) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "deployer-2", "rules": rules, "oidc": { "issuer": k8s, "subject": sa, "jwks": jwks } }))).await;
    let (s, e) = sign_in(mint(&key, sa, &issuer, now + 300), vec![]).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_grant")), "{e}");
    assert!(e["error_description"].as_str().unwrap().contains("client_id"), "{e}");
    let (s, got) = sign_in(mint(&key, sa, &issuer, now + 300), vec![("client_id", second["client_id"].as_str().unwrap().to_string())]).await;
    assert_eq!(s, StatusCode::OK, "{got}");
}

/// roll sqlite is only tried out here (`Config::trial`), roll mysql isn't, and the project a developer is in has one of each at home.
/// Of the first no answer speaks to them, and no link of theirs hands them its credentials.
#[tokio::test]
async fn what_is_tried_out_is_off_to_a_person_in_every_answer() {
    let d = Daemon::with(50, |c| c.trial = vec!["sqlite".into()]);
    d.people.add("usr_ada", "ada");
    d.people.add("usr_bob", "bob");
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    join(&d, "usr_ada", &id, "usr_bob", "bob", "admin").await;
    let all = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow", "deploy": "allow" } }]);
    let (s, t) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "wide", "rules": all }))).await;
    assert!(s.is_success(), "{t}");
    let token = t["token"].as_str().unwrap();
    let canvas = WorkspaceResolver(d.workspace.clone());
    canvas.place(&id, "service", "svc_a").unwrap();
    d.workspace.set_home(&roll_workspace::Actor::operator(), &id, roll_workspace::Kind::Service, "svc_a", false).unwrap();
    for (kind, r, on) in [("sqlite", "sq-1", false), ("mysql", "my-1", true)] {
        canvas.place(&id, kind, r).unwrap();
        d.workspace.set_home(&roll_workspace::Actor::operator(), &id, roll_workspace::Kind::parse(kind).unwrap(), r, false).unwrap();
        let link = format!("/v1/apps/services/svc_a/links/{kind}/{r}");
        let by = [d.as_user("usr_bob", Method::PUT, &link, Some(json!({}))).await, d.call(token, Method::PUT, &link, Some(json!({}))).await];
        for (s, e) in by {
            assert_eq!(s.is_success(), on, "a link to {kind}: {s} {e}");
        }
        assert!(d.call(OPERATOR, Method::PUT, &link, Some(json!({}))).await.0.is_success(), "the operator's link to {kind}");
        let can = format!("/v1/workspace/projects/{id}/can");
        for (_, v) in [d.as_user("usr_bob", Method::GET, &can, None).await, d.call(token, Method::GET, &can, None).await] {
            assert_eq!(v["resources"].get(format!("{kind}:{r}")).is_some(), on, "{kind}: {v}");
        }
        let check = json!({ "method": "GET", "path": format!("/v1/{kind}/databases/{r}") });
        let (_, v) = d.call(token, Method::POST, "/v1/access/check", Some(check)).await;
        assert_eq!(v["decision"], if on { "allow" } else { "deny" }, "{kind}: {v}");
        let reach = format!("/v1/access/reach?product={kind}&resource={r}&action=read");
        let (s, v) = d.as_user("usr_bob", Method::GET, &reach, None).await;
        assert_eq!(s, if on { StatusCode::OK } else { StatusCode::NOT_FOUND }, "who reaches {kind}: {v}");
    }
}

/// What a request takes from another resource needs rights on it: a link hands over the linked
/// resource's credentials (reveal on it), and a search branch copies its parent (write on it).
#[tokio::test]
async fn a_link_or_a_branch_needs_rights_on_what_it_takes() {
    {
        // A link hands the linked resource's credentials to a service (its variables): it needs reveal
        // on that resource, by path or in a new service's body, and an approval for it is about that
        // resource (remembering it allows revealing exactly that one).
        let d = Daemon::new(50);
        let (apps, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "write": "allow", "deploy": "allow" } }]), json!({})).await;
        let link = |t: &str, kind: &str, r: &str| {
            let (d, t, path) = (&d, t.to_string(), format!("/v1/apps/services/svc_a/links/{kind}/{r}"));
            async move { d.call(&t, Method::PUT, &path, Some(json!({}))).await }
        };
        let (s, e) = link(&apps, "postgres", "prj_x").await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("postgres"), Some("reveal")), "{e}");
        assert_eq!(link(&apps, "mystery", "x").await.0, StatusCode::FORBIDDEN, "a kind roll doesn't know");
        // A search connector fed from roll Postgres reads the database as a role roll makes there:
        // write on the cluster and read on the database aren't enough, reveal on it is.
        let feed = json!({ "project": "prj_x", "table": "products" });
        let (search, _) = d.token(json!([
            { "product": "search", "resources": "*", "actions": { "read": "allow", "write": "allow" } },
            { "product": "postgres", "resources": "*", "actions": { "read": "allow" } },
        ]), json!({})).await;
        let (s, e) = d.call(&search, Method::POST, "/v1/search/clusters/cl_1/connectors/roll-postgres", Some(feed.clone())).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("postgres"), Some("reveal")), "{e}");
        let (lender, _) = d.token(json!([
            { "product": "search", "resources": "*", "actions": { "read": "allow", "write": "allow" } },
            { "product": "postgres", "resources": [{ "id": "prj_x" }], "actions": { "read": "allow", "reveal": "allow" } },
        ]), json!({})).await;
        assert_eq!(d.call(&lender, Method::POST, "/v1/search/clusters/cl_1/connectors/roll-postgres", Some(feed)).await.0, StatusCode::CREATED);
        let other = json!({ "project": "prj_y", "table": "products" });
        assert_eq!(d.call(&lender, Method::POST, "/v1/search/clusters/cl_1/connectors/roll-postgres", Some(other)).await.0, StatusCode::FORBIDDEN, "reveal on another database");
        let create = json!({ "project": "p", "name": "web", "source": { "image": "nginx" }, "links": [{ "kind": "redis", "ref": "rdb_9" }] });
        let (s, e) = d.call(&apps, Method::POST, "/v1/apps/services", Some(create)).await;
        assert_eq!((s, e["needs"]["product"].as_str()), (StatusCode::FORBIDDEN, Some("redis")), "{e}");
        // A worker scaled on a stream group's lag: apps reads that stream for it, so read there too.
        let scale = json!({ "run": { "scale": { "stream": "st_9", "group": "workers", "per_instance": 100 } } });
        let (s, e) = d.call(&apps, Method::PATCH, "/v1/apps/services/svc_a", Some(scale.clone())).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("streams"), Some("read")), "{e}");
        let (reader, _) = d.token(json!([
            { "product": "apps", "resources": "*", "actions": { "write": "allow" } },
            { "product": "streams", "resources": [{ "id": "st_9" }], "actions": { "read": "allow" } },
        ]), json!({})).await;
        assert_eq!(d.call(&reader, Method::PATCH, "/v1/apps/services/svc_a", Some(scale)).await.0, StatusCode::OK);
        // Or on a queue's depth: read on that vhost.
        let scale = json!({ "run": { "scale": { "vhost": "orders", "queue": "jobs" } } });
        let (s, e) = d.call(&reader, Method::PATCH, "/v1/apps/services/svc_a", Some(scale)).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("queues"), Some("read")), "{e}");
        // Or on a Redis queue's length: read on that Redis.
        let scale = json!({ "run": { "scale": { "redis": "rd_jobs", "sidekiq": "default" } } });
        let (s, e) = d.call(&reader, Method::PATCH, "/v1/apps/services/svc_a", Some(scale)).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("redis"), Some("read")), "{e}");
        // A stream pushed to a web service: read on it (apps consumes it for the service), and write
        // with a dead-letter topic (apps appends to it).
        let push = |dead: bool| {
            let mut rule = json!({ "stream": "st_9", "topic": "orders", "group": "web", "path": "/events" });
            if dead {
                rule["dead_letter"] = json!("orders-dead");
            }
            json!({ "run": { "push": [rule] } })
        };
        let (s, e) = d.call(&apps, Method::PATCH, "/v1/apps/services/svc_a", Some(push(false))).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("streams"), Some("read")), "{e}");
        // (A setting that changes what production does, `push` is deploy-level, not `write`.)
        let (pusher, _) = d.token(json!([
            { "product": "apps", "resources": "*", "actions": { "write": "allow", "deploy": "allow" } },
            { "product": "streams", "resources": [{ "id": "st_9" }], "actions": { "read": "allow" } },
        ]), json!({})).await;
        assert_eq!(d.call(&pusher, Method::PATCH, "/v1/apps/services/svc_a", Some(push(false))).await.0, StatusCode::OK);
        let (s, e) = d.call(&pusher, Method::PATCH, "/v1/apps/services/svc_a", Some(push(true))).await;
        assert_eq!((s, e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("write")), "{e}");
        // A roll code repo apps reads for the caller (a service built from it, a plan of it): read on
        // that repo too, so no apps grant reaches a repo's code, head or stack by itself.
        let from_repo = json!({ "project": "p", "name": "api", "source": { "kind": "repo", "repo": "acme/secret" } });
        let (s, e) = d.call(&apps, Method::POST, "/v1/apps/services", Some(from_repo.clone())).await;
        assert_eq!((s, e["needs"]["product"].as_str(), e["needs"]["action"].as_str()), (StatusCode::FORBIDDEN, Some("code"), Some("read")), "{e}");
        let (s, e) = d.call(&apps, Method::POST, "/v1/apps/plan", Some(json!({ "repo": "acme/secret" }))).await;
        assert_eq!((s, e["needs"]["product"].as_str()), (StatusCode::FORBIDDEN, Some("code")), "{e}");
        let (coder, _) = d.token(json!([
            { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow" } },
            { "product": "code", "resources": [{ "id": "acme/secret" }], "actions": { "read": "allow" } },
        ]), json!({})).await;
        assert_eq!(d.call(&coder, Method::POST, "/v1/apps/services", Some(from_repo)).await.0, StatusCode::OK);
        assert_eq!(d.call(&coder, Method::POST, "/v1/apps/plan", Some(json!({ "repo": "acme/secret" }))).await.0, StatusCode::OK);

        let (both, both_id) = d.token(json!([
            { "product": "apps", "resources": "*", "actions": { "write": "allow", "deploy": "allow" } },
            { "product": "postgres", "resources": [{ "id": "prj_x" }], "actions": { "reveal": "allow" } },
            { "product": "postgres", "resources": [{ "id": "prj_y" }, { "id": "prj_z" }], "actions": { "reveal": "ask" } },
        ]), json!({})).await;
        assert_eq!(link(&both, "postgres", "prj_x").await.0, StatusCode::OK);
        // The link's reveal is what the token used too: tightening keeps it. Usage is recorded after
        // the answer, so it's waited for (a fixed 100 ms wasn't enough under a loaded gate).
        let used = |t: &Value| t["used"].as_array().is_some_and(|u| u.iter().any(|u| u["product"] == "postgres" && u["action"] == "reveal" && u["resource"] == "prj_x"));
        let mut t = Value::Null;
        for _ in 0..50 {
            t = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{both_id}/tighten"), None).await.1;
            if used(&t) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(used(&t), "{t}");
        let (_, pending) = link(&both, "postgres", "prj_y").await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
        assert_eq!((asked["product"].as_str(), asked["action"].as_str(), asked["resource"].as_str()), (Some("postgres"), Some("reveal"), Some("prj_y")), "{asked}");
        // Several links it may not reveal outright: the approval names each, and remembers each.
        let two = json!({ "project": "p", "name": "web", "source": { "image": "nginx" }, "links": [{ "kind": "postgres", "ref": "prj_y" }, { "kind": "postgres", "ref": "prj_z" }] });
        let (_, pending) = d.call(&both, Method::POST, "/v1/apps/services", Some(two.clone())).await;
        let apr = pending["approval"].as_str().unwrap_or_else(|| panic!("{pending}")).to_string();
        let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{apr}"), None).await;
        assert!(asked["summary"].as_str().is_some_and(|s| s.starts_with("reveal postgres prj_y, and reveal postgres prj_z (")), "{asked}");
        let (s, _) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "1h" }))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(d.call(&both, Method::POST, "/v1/apps/services", Some(two)).await.0, StatusCode::OK);
    }
    {
        // A search cluster made with a `parent` is a branch of it, a copy of its indices: it needs `write`
        // on the parent too, as `…/{id}/branches` does, so a token for one project's clusters can't
        // branch (and read) any other cluster.
        let d = Daemon::new(50);
        let project = d.workspace.create("", "app", "", None).unwrap();
        let mine = json!({ "product": "search", "resources": [{ "project": project.id }], "actions": { "write": "allow" } });
        let (scoped, _) = d.token(json!([mine.clone()]), json!({})).await;
        let create = |t: &str, body: Value| {
            let (d, t, p) = (&d, t.to_string(), project.id.clone());
            async move { d.send(&t, Method::POST, "/v1/search/clusters", Some(body), &[("x-roll-project", &p)]).await }
        };
        assert_eq!(create(&scoped, json!({ "name": "fresh" })).await.0, StatusCode::OK);
        let (s, e) = create(&scoped, json!({ "name": "copy", "parent": "cl_9" })).await;
        assert_eq!((s, e["needs"]["action"].as_str(), e["needs"]["resource"].as_str()), (StatusCode::FORBIDDEN, Some("write"), Some("cl_9")), "{e}");
        let (both, _) = d.token(json!([mine, { "product": "search", "resources": [{ "id": "cl_9" }], "actions": { "write": "allow" } }]), json!({})).await;
        assert_eq!(create(&both, json!({ "name": "copy", "parent": "cl_9" })).await.0, StatusCode::OK);
    }
}

/// What the gate costs a request: a token's request against the same one by the operator (no
/// evaluator), on a list and on one resource. Run by hand, in release:
/// `cargo test --release -p roll-access --test access gate_latency -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn gate_latency() {
    let d = Daemon::new(50);
    let (token, token_id) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    let (narrow, _) = d.token(json!([{ "product": "postgres", "resources": [{ "id": "pa" }, { "id": "pb" }], "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    for (what, method, path) in [("list", Method::GET, "/v1/projects"), ("one", Method::DELETE, "/v1/projects/pa")] {
        for (who, t) in [("operator", OPERATOR), ("token *", token.as_str()), ("token ids", narrow.as_str())] {
            let mut lat = Vec::new();
            for i in 0..2200 {
                let start = std::time::Instant::now();
                let (s, _) = d.call(t, method.clone(), path, None).await;
                assert!(s.is_success(), "{who} {what}: {s}");
                if i >= 200 {
                    lat.push(start.elapsed().as_micros() as u64);
                }
            }
            lat.sort_unstable();
            println!("{what:5} {who:10} p50 {:>5} µs  p99 {:>5} µs", lat[lat.len() / 2], lat[lat.len() * 99 / 100]);
        }
    }
    // Throughput: 32 callers at once, each request audited (a token's) or not (the operator's).
    let d = Arc::new(d);
    for (who, t) in [("operator", OPERATOR.to_string()), ("token *", token.clone())] {
        let start = std::time::Instant::now();
        let tasks: Vec<_> = (0..32)
            .map(|_| {
                let (d, t) = (d.clone(), t.clone());
                tokio::spawn(async move {
                    for _ in 0..300 {
                        assert!(d.call(&t, Method::DELETE, "/v1/projects/pa", None).await.0.is_success());
                    }
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        println!("32 at once {who:10} {:>6.0} requests/s", 9600.0 / start.elapsed().as_secs_f64());
    }
    // Every request audited: none lost in the writer's queue.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let activity = d.access.store.activity(std::slice::from_ref(&token_id), code_sql::now_ms()).unwrap();
    assert_eq!(activity.get(&token_id).map(|a| a.0), Some(2 * 2200 + 9600), "every request of the token is in the log");
}

/// The access checkup names the tokens that need attention and why, each finding with its fix:
/// admin over everything and never expiring; used for less than its rules allow (the hourly scan's
/// stored finding, answered with when it was worked out); a well-scoped, expiring token that uses
/// what it has only wants a sponsor (the operator's tokens have none). A revoked token leaves the
/// answer at once, stored findings and all.
#[tokio::test]
async fn the_checkup_names_what_needs_attention() {
    let d = Daemon::new(50);
    let week = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 7 * 86_400_000;
    let (_, root) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "admin": "allow" } }]), json!({})).await;
    let (wide, wide_id) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]), json!({ "expires_at": week })).await;
    let (fit, fit_id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "expires_at": week })).await;
    for t in [&wide, &fit] {
        assert_eq!(d.call(t, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    }
    used_and_audited(&d, &[&wide_id, &fit_id]).await;
    let kinds = |list: &Value, id: &str| -> Vec<String> {
        list["tokens"].as_array().unwrap().iter().find(|e| e["grant"]["id"] == id).map(|e| e["findings"].as_array().unwrap().iter().map(|f| f["kind"].as_str().unwrap().to_string()).collect()).unwrap_or_default()
    };
    // Before any scan the answer is the live findings alone, and says nothing was worked out yet.
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert!(list["computed_at"].is_null(), "{list}");
    assert_eq!(kinds(&list, &root), ["everything", "never_expires", "no_sponsor"], "{list}");
    assert_eq!(kinds(&list, &wide_id), ["no_sponsor"], "{list}");
    // After a scan it answers the stored findings, with when.
    d.access.checkup_scan().unwrap();
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert!(list["computed_at"].is_i64(), "{list}");
    assert_eq!(kinds(&list, &root), ["everything", "never_expires", "no_sponsor"], "{list}");
    assert_eq!(kinds(&list, &wide_id), ["narrower", "no_sponsor"], "{list}");
    assert_eq!(kinds(&list, &fit_id), ["no_sponsor"], "{list}");
    // Revoked, it's gone from the answer at once, though the scan that found it hasn't run again.
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{wide_id}"), None).await.0, StatusCode::OK);
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert!(!list["tokens"].as_array().unwrap().iter().any(|e| e["grant"]["id"] == wide_id.as_str()), "{list}");

    // The hourly look keeps what it saw: the first only remembers; a token made broad since is new,
    // on the operator's alert feed with its fix; looking again finds nothing new.
    assert_eq!(d.access.checkup_alerts_every(0).unwrap(), 0, "what was already there isn't news");
    let (_, broad) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "admin": "allow" } }]), json!({})).await;
    assert!(d.access.checkup_alerts_every(0).unwrap() >= 2);
    let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
    let mut new: Vec<&str> = feed["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "checkup_finding" && e["grant"] == broad.as_str()).map(|e| e["finding"].as_str().unwrap()).collect();
    new.sort_unstable();
    assert_eq!(new, ["everything", "never_expires"], "{feed}");
    let before = feed["next"].as_i64().unwrap();
    d.access.checkup_alerts_every(0).unwrap();
    let (_, again) = d.call(OPERATOR, Method::GET, &format!("/v1/access/alerts?after={before}"), None).await;
    assert!(!again["events"].as_array().unwrap().iter().any(|e| e["grant"] == broad.as_str()), "not again: {again}");

    // A disabled person's tokens are dead already: the checkup leaves them out.
    d.people.add("usr_gone", "gone");
    let (s, made) = d.as_user("usr_gone", Method::POST, "/v1/access/tokens", Some(json!({ "name": "theirs", "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let theirs = made["grant"]["id"].as_str().unwrap().to_string();
    let listed = |l: &Value| l["tokens"].as_array().unwrap().iter().any(|e| e["grant"]["id"] == theirs.as_str());
    assert!(listed(&d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await.1), "a live person's token is checked");
    d.people.remove("usr_gone");
    assert!(!listed(&d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await.1), "a disabled person's token isn't");
}

/// The audit writer records calls after they're answered, and when each token was last used is
/// written by another task (the checkup reads both): wait for all of it, not a fixed time.
async fn used_and_audited(d: &Daemon, ids: &[&str]) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let audited = ids.iter().all(|id| d.access.store.activity(&[id.to_string()], code_sql::now_ms()).unwrap().contains_key(*id));
        let mut used = true;
        for id in ids {
            used &= d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await.1["last_used_at"].is_i64();
        }
        if audited && used {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "the calls were never audited");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Each checkup scan checks a batch of the recently used tokens, never-checked ones first and then
/// the longest since checked, keeping the others' last checks: with more used tokens than a batch,
/// two scans together cover every one of them.
#[tokio::test]
async fn checkup_scans_take_turns_over_every_used_token() {
    let d = Daemon::with(50, |c| c.checkup_batch = 2);
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (t, id) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert_eq!(d.call(&t, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
        ids.push(id);
    }
    used_and_audited(&d, &ids.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let narrower = |list: &Value| ids.iter().filter(|id| list["tokens"].as_array().unwrap().iter().any(|e| e["grant"]["id"] == id.as_str() && e["findings"].as_array().unwrap().iter().any(|f| f["kind"] == "narrower"))).count();
    d.access.checkup_scan().unwrap();
    let (_, first) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!(narrower(&first), 2, "one batch: {first}");
    d.access.checkup_scan().unwrap();
    let (_, second) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!(narrower(&second), 3, "the next batch starts with the one left: {second}");
    // The answer's time is its oldest check: the first scan's, still kept for one of them.
    assert_eq!(second["computed_at"], first["computed_at"], "{first} {second}");
}

/// A machine client trusting a CI identity that the shared-issuer rule refuses now (CircleCI became
/// shared after it was made, and its subject names every project in the organization) is named in
/// the checkup, with the fix to rotate it, before its next sign-in fails.
#[tokio::test]
async fn the_checkup_names_a_machine_client_a_shared_issuer_now_refuses() {
    use roll_access::store::{ClientKey, Issuer, NewGrant};
    let d = Daemon::new(50);
    let new = |name: &str| serde_json::from_value::<NewGrant>(json!({ "name": name, "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] })).unwrap();
    let identity = |subject: &str| ClientKey::Oidc(json!({ "issuer": "https://oidc.circleci.com/org/0f1e2d3c", "audience": "roll", "subject": subject }).to_string());
    let by = || Issuer { created_by: "operator", user: None };
    let broad = d.access.store.create_machine_client(&new("every project"), identity("org/0f1e2d3c/project/*"), by()).unwrap().1.id;
    let one = d.access.store.create_machine_client(&new("one project"), identity("org/0f1e2d3c/project/9a8b7c6d/user/*"), by()).unwrap().1.id;
    let (s, rows) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!(s, StatusCode::OK, "{rows}");
    let kinds = |id: &str| rows["tokens"].as_array().unwrap().iter().find(|r| r["grant"]["id"] == id).map(|r| r["findings"].as_array().unwrap().iter().map(|f| (f["kind"].as_str().unwrap().to_string(), f["fix"].as_str().unwrap().to_string())).collect::<Vec<_>>()).unwrap_or_default();
    // First of its findings: its next sign-in fails, before it never expiring matters.
    assert_eq!(kinds(&broad).first(), Some(&("refused_identity".to_string(), "rotate_identity".to_string())), "{rows}");
    assert!(!kinds(&one).iter().any(|(k, _)| k == "refused_identity"), "{rows}");
}

/// What a product asks to list the tokens made for, or that may reach, one of its resources (roll
/// secrets' project tokens and reach).
#[tokio::test(flavor = "multi_thread")]
async fn a_product_lists_the_tokens_that_reach_its_resource() {
    {
        // A product's page lists the tokens made for one of its resources (roll secrets' project tokens):
        // those with a rule on that product naming it, not every token that reaches it.
        let d = Daemon::new(50);
        let rule = |resources: Value| json!([{ "product": "secrets", "resources": resources, "environments": ["staging"], "actions": { "read": "allow" } }]);
        let (_, ci) = d.token(rule(json!([{ "project": "prj_a" }])), json!({ "name": "ci" })).await;
        d.token(rule(json!([{ "project": "prj_b" }])), json!({ "name": "other" })).await;
        d.token(rule(json!("*")), json!({ "name": "everything" })).await;
        let (s, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens?product=secrets&resource=prj_a", None).await;
        assert_eq!(s, StatusCode::OK, "{list}");
        assert_eq!(ids(&list["tokens"]), vec![ci.as_str()]);
        assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/tokens?resource=prj_a", None).await.0, StatusCode::BAD_REQUEST);
    }
    {
        // What a product asks to list the tokens that may reach one project (roll secrets' reach): every
        // all-projects rule for it, every rule naming the project by slug or id (temporary ones too), and
        // no other token, whatever the number of tokens. Tokens made before the index get theirs on start.
        use roll_access::store::{GrantChange, NewGrant, Store};
        let dir = tempfile::tempdir().unwrap();
        let db = test_db(dir.path().join("naming.db"), "naming");
        let store = Store::new(db.clone()).unwrap();
        let scope = |rules: Value| serde_json::from_value::<roll_auth::scope::Scope>(rules).unwrap();
        let rule = |product: &str, resources: Value| json!({ "product": product, "resources": resources, "actions": { "read": "allow" } });
        let make = |name: &str, rules: Value| store.create(&NewGrant { name: name.into(), rules: scope(rules), ..Default::default() }, roll_auth::GrantKind::Token, "operator", None, None).unwrap().0.id;
        let every = make("every project", json!([rule("secrets", json!("*"))]));
        let any_product = make("any product, this one", json!([rule("*", json!([{ "project": "prj_a" }]))]));
        let by_slug = make("by slug", json!([rule("postgres", json!("*")), rule("secrets", json!([{ "project": "web" }]))]));
        let by_id = make("by id", json!([rule("secrets", json!([{ "id": "prj_a" }]))]));
        let moved = make("moved here", json!([rule("secrets", json!([{ "project": "other" }]))]));
        let for_a_while = make("for a while", json!([rule("secrets", json!([{ "project": "other" }]))]));
        let revoked = make("revoked", json!([rule("secrets", json!("*"))]));
        make("another project", json!([rule("secrets", json!([{ "project": "other" }]))]));
        make("another product", json!([rule("postgres", json!([{ "project": "prj_a" }]))]));
        let moved_away = make("moved away", json!([rule("secrets", json!([{ "project": "web" }]))]));
        store.update(&moved_away, &GrantChange { rules: Some(scope(json!([rule("secrets", json!([{ "project": "other" }]))]))), ..Default::default() }).unwrap();
        store.update(&moved, &GrantChange { rules: Some(scope(json!([rule("secrets", json!([{ "id": "prj_a" }]))]))), ..Default::default() }).unwrap();
        let until = code_sql::now_ms() + 3_600_000;
        store.remember(&for_a_while, &[serde_json::from_value(rule("secrets", json!([{ "project": "web" }]))).unwrap()], Some(until), "apr_1").unwrap();
        store.revoke(&revoked).unwrap();
        let mut want = vec![every, any_product, by_slug, by_id, moved, for_a_while];
        want.sort();
        let named = |store: &Store| {
            let mut both: Vec<String> = store.naming("secrets", "web").unwrap().into_iter().map(|g| g.id).collect();
            both.extend(store.naming("secrets", "prj_a").unwrap().into_iter().map(|g| g.id));
            both.sort();
            both.dedup();
            both
        };
        assert_eq!(named(&store), want);
        let ids = |list: Vec<roll_access::store::Grant>| list.into_iter().map(|g| g.name).collect::<Vec<_>>();
        assert_eq!(ids(store.naming("secrets", "nowhere").unwrap()), vec!["every project"], "only all-projects rules name a project nothing names");
        // Tokens from before the index: a start gives them theirs.
        db.write(|c| {
            c.execute("DELETE FROM grant_names", ())?;
            c.execute("UPDATE grants SET named = NULL", ())
        })
        .unwrap();
        assert_eq!(ids(store.naming("secrets", "web").unwrap()), Vec::<String>::new());
        drop(store);
        assert_eq!(named(&Store::new(db).unwrap()), want);
    }
}

/// The token list pages on the server: every grant exactly once across its pages, newest first;
/// found by person, hint, words and state; each with its last day's activity as the audit log has
/// it (from the audit writer's counters, not a scan of the log).
#[tokio::test(flavor = "multi_thread")]
async fn the_token_list_pages_and_searches_on_the_server() {
    use roll_access::store::NewGrant;
    let d = Daemon::new(50);
    let rules: roll_auth::scope::Scope = serde_json::from_value(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }])).unwrap();
    let new = |name: String| NewGrant { name, rules: rules.clone(), expires_at: None, not_before: None, ip_allow: vec![], rate_per_minute: None, ask_otherwise: false, pending: false, decoy: false, sponsor: None };
    let mut made = std::collections::HashSet::new();
    for i in 0..1200 {
        made.insert(d.access.store.create(&new(format!("bulk-{i}")), roll_auth::GrantKind::Token, "operator", None, None).unwrap().0.id);
    }
    let (hers, secret) = d.access.store.create(&new("alice-ci".into()), roll_auth::GrantKind::Token, "operator", None, Some("usr_alice")).unwrap();
    made.insert(hers.id.clone());

    // 1,201 grants in pages of 500: none repeated, none missed, newest first, and the last page ends.
    let (mut seen, mut order, mut after, mut pages) = (std::collections::HashSet::new(), Vec::new(), String::new(), 0);
    loop {
        let (s, page) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens?limit=500{after}"), None).await;
        assert_eq!(s, StatusCode::OK, "{page}");
        pages += 1;
        for g in page["tokens"].as_array().unwrap() {
            assert!(seen.insert(g["id"].as_str().unwrap().to_string()), "repeated: {}", g["id"]);
            order.push(g["created_at"].as_i64().unwrap());
        }
        match page["next"].as_str() {
            Some(n) => after = format!("&after={n}"),
            None => break,
        }
    }
    assert_eq!((pages, &seen), (3, &made));
    assert!(order.windows(2).all(|w| w[0] >= w[1]), "newest first");
    // No limit: 500; past the cap, or a cursor it didn't give, is refused.
    assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await.1["tokens"].as_array().map(Vec::len), Some(500));
    assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/tokens?limit=1001", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/tokens?after=nope", None).await.0, StatusCode::BAD_REQUEST);

    // A person's, a hint's (never the token's) and words in a name, on the server.
    let found = async |q: &str| ids(&d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens?{q}"), None).await.1["tokens"]).into_iter().map(String::from).collect::<Vec<_>>();
    assert_eq!(found("user=usr_alice").await, vec![hers.id.clone()]);
    let hint = roll_access::store::hint(&secret);
    assert_eq!(found(&format!("hint={}", url::form_urlencoded::byte_serialize(hint.as_bytes()).collect::<String>())).await, vec![hers.id.clone()]);
    assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens?hint={secret}"), None).await.0, StatusCode::BAD_REQUEST, "never the token itself");
    let cut = &secret[..secret.len() - 6];
    assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens?q=ROLL_TOKEN%3D{cut}"), None).await.0, StatusCode::BAD_REQUEST, "nor most of it");
    assert_eq!(found("q=BULK-119").await.len(), 11, "bulk-119 and bulk-1190 to 1199");
    // By state: one revoked, the rest live.
    d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{}", hers.id), None).await;
    assert_eq!(found("status=revoked").await, vec![hers.id.clone()]);
    assert!(!found("status=live,suspended&q=alice").await.contains(&hers.id));

    // Activity: what the audit log has for the token's last day, allowed and denied.
    let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({ "name": "busy" })).await;
    for _ in 0..3 {
        assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    }
    for _ in 0..2 {
        assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::FORBIDDEN);
    }
    // The token's own requests, not a row count: its creation is in the log too.
    let count = |log: &Value, d: &str| log.as_array().map_or(0, |a| a.iter().filter(|e| e["decision"] == d && matches!(e["source"].as_str(), Some("api" | "mcp"))).count() as i64);
    let log = d.audit_until(&format!("/v1/access/audit?grant={id}"), |l| (count(l, "allow"), count(l, "deny")) == (3, 2)).await;
    let audited = json!({ "allowed": count(&log, "allow"), "denied": count(&log, "deny"), "asked": 0 });
    assert_eq!(audited, json!({ "allowed": 3, "denied": 2, "asked": 0 }), "{log}");
    let mut listed = Value::Null;
    for _ in 0..50 {
        listed = d.call(OPERATOR, Method::GET, "/v1/access/tokens?q=busy", None).await.1["tokens"][0]["activity"].clone();
        if listed == audited {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(listed, audited);
}

/// Only a connection its person signed in themselves is consented (`roll_auth::Grant::consented`:
/// roll secrets' personal values follow it), and connections made before roll kept that get the
/// same answer on the next start.
#[tokio::test(flavor = "multi_thread")]
async fn connections_from_before_consent_was_kept_get_theirs_on_start() {
    use roll_access::store::{ClientKey, Issuer, NewGrant, Store};
    let dir = tempfile::tempdir().unwrap();
    let db = test_db(dir.path().join("consented.db"), "consented");
    let store = Store::new(db.clone()).unwrap();
    let new = |name: &str| NewGrant { name: name.into(), rules: serde_json::from_value(json!([{ "product": "secrets", "resources": "*", "actions": { "read": "allow" } }])).unwrap(), ..Default::default() };
    let client = store.register_client("roll CLI", None, &["http://127.0.0.1:43113/cb".to_string()]).unwrap();
    let code_flow = |name: &str, by: Issuer<'_>| store.issue_code(&client, &new(name), by, "http://127.0.0.1:43113/cb", "challenge", None).unwrap().1;
    let hers = code_flow("her CLI", Issuer { created_by: "usr_alice", user: Some("usr_alice") });
    let operators = code_flow("the operator's", Issuer { created_by: "operator", user: None });
    let machine = store.create_machine_client(&new("her CI"), ClientKey::Secret, Issuer { created_by: "usr_alice", user: Some("usr_alice") }).unwrap().1.id;
    let enterprise = store.create(&new("Claude (via Okta)"), roll_auth::GrantKind::Oauth, "enterprise:https://acme.okta.example", Some("ent_claude"), Some("usr_alice")).unwrap().0.id;
    let token = store.create(&new("her token"), roll_auth::GrantKind::Token, "usr_alice", None, Some("usr_alice")).unwrap().0.id;
    let consented = |store: &Store| [&hers, &operators, &machine, &enterprise, &token].map(|id| store.get(id).unwrap().consented);
    let want = [true, false, false, false, false];
    assert_eq!(consented(&store), want, "as each is made");
    db.write(|c| c.execute("UPDATE grants SET consented = NULL", ())).unwrap();
    assert_eq!(consented(&store), [false; 5], "no answer is no consent");
    drop(store);
    assert_eq!(consented(&Store::new(db).unwrap()), want, "from before the column: by how each was made");
}

/// Workloads' tokens: a workload that proved who it is gets one for minutes; a machine's secret
/// zero (store/bootstrap.rs) is exchanged once, and a spent one presented again ends its whole
/// chain; and a fleet's machines leave the workload token caps to CI logins.
#[tokio::test(flavor = "multi_thread")]
async fn a_spent_bootstrap_token_or_machine_credential_ends_its_chain() {
    {
        use roll_access::store::{ChainSecret, Presented};
        let d = Daemon::new(50);
        let at = |ip: &str| Some(ip.parse().unwrap());
        let within = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }])).unwrap();
        let new = || serde_json::from_value::<roll_access::store::NewGrant>(json!({ "name": "rack-1", "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] })).unwrap();
        let live = |p: Presented<roll_access::store::Issued>| match p {
            Presented::Live(i) => i,
            Presented::Reused { .. } => panic!("spent"),
        };

        let boot = d.access.mint_bootstrap("rack-1", 10, vec!["10.0.0.0/8".into()], None).await.unwrap();
        assert!(boot.secret.starts_with("rlbt_") && roll_access::checksum_ok(&boot.secret));
        assert_eq!(d.call(&boot.secret, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED, "it opens nothing");
        assert!(matches!(d.access.redeem(&boot.secret, ChainSecret::Bootstrap, at("192.0.2.1"), 24), Err(roll_access::Error::Forbidden(_))), "not from another address, and not spent by trying");
        let first = live(d.access.redeem(&boot.secret, ChainSecret::Bootstrap, at("10.1.2.3"), 24).unwrap());
        assert!(first.secret.starts_with("rlmc_") && first.chain == boot.chain);
        assert_eq!(d.call(&first.secret, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED, "a credential opens nothing either");
        let Presented::Live(m) = d.access.present_machine(&first.secret, at("10.1.2.3")).unwrap() else { panic!("live") };
        let (_, token) = d.access.mint_workload_via(new(), &within, 15, None, Some(&m.grant)).await.unwrap();
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);

        // The bootstrap token a second time: the chain ends, the login's token too, and no login after.
        assert!(matches!(d.access.redeem(&boot.secret, ChainSecret::Bootstrap, at("10.1.2.3"), 24).unwrap(), Presented::Reused { .. }));
        assert!(matches!(d.access.present_machine(&first.secret, at("10.1.2.3")), Err(roll_access::Error::Unauthorized(_))));
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
        assert!(d.access.mint_workload_via(new(), &within, 15, None, Some(&m.grant)).await.is_err());

        // Replaced at half its life: the next one works, and the old one presented again ends the chain.
        let other = d.access.mint_bootstrap("rack-2", 10, vec![], None).await.unwrap();
        let one = live(d.access.redeem(&other.secret, ChainSecret::Bootstrap, None, 24).unwrap());
        let two = live(d.access.redeem(&one.secret, ChainSecret::Machine, None, 24).unwrap());
        assert!(matches!(d.access.present_machine(&two.secret, None).unwrap(), Presented::Live(_)));
        assert!(matches!(d.access.present_machine(&one.secret, None).unwrap(), Presented::Reused { .. }));
        assert!(d.access.present_machine(&two.secret, None).is_err());
        d.access.store.prune(30).unwrap();
    }
    {
        // The 40th review's item 4 and the 42nd's: a fleet's machines don't take the workload token room
        // every CI login shares. Their bootstrap tokens and credentials open nothing and live as long as
        // the machine (roll secrets caps chains per identity), and their logins count toward their own
        // chain, a few at once: with an owner's cap of machines live, each logged in, that owner's CI
        // still logs in.
        use roll_access::store::{CHAIN_MAX_LOGINS, ChainSecret, OWNER_MAX_WORKLOADS, Presented};
        let d = Daemon::new(50);
        let new = |name: &str| serde_json::from_value::<roll_access::store::NewGrant>(json!({ "name": name, "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] })).unwrap();
        let mut machine = String::new();
        for n in 0..OWNER_MAX_WORKLOADS {
            let boot = d.access.store.create_bootstrap(&format!("rack-{n}"), 10, &[], "operator", None).unwrap();
            let Presented::Live(m) = d.access.store.redeem(&boot.secret, ChainSecret::Bootstrap, None, 24).unwrap() else { panic!("live") };
            d.access.store.create_workload(&new("rack"), 15, "operator", None, Some(&m.grant)).unwrap();
            machine = m.grant;
        }
        let within = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }])).unwrap();
        d.access.mint_workload(new("ci"), &within, 15, None).await.expect("a CI login still gets its token");
        // One machine holds a few live logins, no more.
        for _ in 1..CHAIN_MAX_LOGINS {
            d.access.store.create_workload(&new("rack"), 15, "operator", None, Some(&machine)).unwrap();
        }
        assert!(matches!(d.access.store.create_workload(&new("rack"), 15, "operator", None, Some(&machine)), Err(roll_access::Error::Conflict(_))));
    }
    {
        // A workload that proved who it is (roll secrets' identity logins) gets a token for minutes,
        // within its identity's scope and owned by whoever set it up: not while that person can't sign
        // in, kept out of the token list, and working like any token until it ends.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        let scope = |actions: Value| serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": actions }])).unwrap();
        let new = |actions: Value| serde_json::from_value::<roll_access::store::NewGrant>(json!({ "name": "ci: acme/site main", "rules": [{ "product": "workspace", "resources": "*", "actions": actions }] })).unwrap();
        let within = scope(json!({ "read": "allow" }));

        assert!(d.access.mint_workload(new(json!({ "write": "allow" })), &within, 15, Some("usr_alice")).await.is_err(), "beyond the identity's scope");
        assert!(d.access.mint_workload(new(json!({ "read": "allow" })), &within, 240, Some("usr_alice")).await.is_err(), "for hours");
        let (g, secret) = d.access.mint_workload(new(json!({ "read": "allow" })), &within, 15, Some("usr_alice")).await.unwrap();
        assert_eq!((g.kind, g.user.as_deref()), ("workload", Some("usr_alice")));
        assert!(g.expires_at.unwrap() <= code_sql::now_ms() + 15 * 60_000);
        assert_eq!(d.call(&secret, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);

        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
        assert!(!ids(&list["tokens"]).contains(&g.id.as_str()), "not in the token list");
        let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens?kind=workload", None).await;
        assert_eq!(ids(&list["tokens"]), vec![g.id.as_str()]);

        // It makes no tokens, even short ones within its rules.
        let maker = serde_json::from_value::<roll_access::store::NewGrant>(json!({ "name": "ci: maker", "rules": [{ "product": "access", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }] })).unwrap();
        let access_scope = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "access", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }])).unwrap();
        let (_, maker_secret) = d.access.mint_workload(maker, &access_scope, 15, None).await.unwrap();
        let child = json!({ "name": "child", "rules": [{ "product": "access", "resources": "*", "actions": { "read": "allow" } }], "expires_at": code_sql::now_ms() + 5 * 60_000 });
        let (s, e) = d.call(&maker_secret, Method::POST, "/v1/access/tokens", Some(child)).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::FORBIDDEN, Some("a workload token can't make or change tokens")), "{e}");

        // Fixed: never given longer, rotated or grown.
        let edit = d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{}", g.id), Some(json!({ "expires_at": null }))).await;
        assert_eq!(edit.0, StatusCode::CONFLICT, "{}", edit.1);
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{}/rotate", g.id), None).await.0, StatusCode::CONFLICT);

        // Its identity gone, it stops at once; only a workload grant is revoked this way.
        let (_, op_id) = d.token(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert!(!d.access.revoke_workload(&op_id, "identity deleted").unwrap(), "a person's token isn't a workload's");
        assert!(d.access.revoke_workload(&g.id, "identity deleted").unwrap());
        assert_eq!(d.call(&secret, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);

        d.people.remove("usr_alice");
        assert!(d.access.mint_workload(new(json!({ "read": "allow" })), &within, 15, Some("usr_alice")).await.is_err(), "its owner can't sign in");
        d.access.store.prune(30).unwrap();
    }
}

/// An admin who signed in hours ago confirms it's them before changing who signs people in, what
/// decides about tokens or where the audit log goes, and nothing changes until then. The operator's
/// token has no session and isn't asked; ending an app isn't either.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_confirms_its_them_to_change_how_people_get_in() {
    let d = Daemon::new(50);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let idps = |domain: &str| json!({ "idps": [{ "issuer": "https://acme.okta.example", "domains": [domain] }] });
    let policy = |days: i64| json!({ "max_days": days });
    let chat = |who: &str| json!({ "chat": { "install": "chi_a", "channel": "C9", "approvers": [who] } });
    let app = |name: &str| json!({ "name": name, "rules": rules });
    for (method, path, body) in [(Method::PUT, "enterprise/idps", idps("acme.test")), (Method::PUT, "policy", policy(30)), (Method::PUT, "notify", chat("U1"))] {
        assert_eq!(d.call(OPERATOR, method, &format!("/v1/access/{path}"), Some(body)).await.0, StatusCode::OK, "{path}");
    }
    let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/enterprise/apps", Some(app("Okta's"))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let id = made["client_id"].as_str().unwrap();
    let consent = json!({
        "client_id": "https://claude.ai/oauth/mcp-oauth-client-metadata", "redirect_uri": "https://claude.ai/api/mcp/auth_callback",
        "code_challenge": "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "ema_domains": ["acme.test"], "rules": rules,
    });
    let changes = [
        (Method::PUT, "enterprise/idps".to_string(), idps("elsewhere.test")),
        (Method::POST, "enterprise/apps".into(), app("another")),
        (Method::PATCH, format!("enterprise/apps/{id}"), json!({ "name": "renamed" })),
        (Method::POST, format!("enterprise/apps/{id}/rotate"), json!({})),
        (Method::POST, "oauth/authorize".into(), consent),
        (Method::PUT, "policy".into(), policy(90)),
        (Method::PUT, "notify".into(), chat("U2")),
    ];
    // Refused before the sink is looked at: there's none here.
    let sinks = [
        (Method::POST, "audit/sinks".to_string(), json!({ "url": "http://siem.example" })),
        (Method::POST, "audit/sinks/snk_none/skip".into(), json!({})),
        (Method::DELETE, "audit/sinks/snk_none".into(), json!({})),
    ];
    let now = async || {
        let mut all = vec![];
        for path in ["enterprise", "policy", "notify"] {
            all.push(d.call(OPERATOR, Method::GET, &format!("/v1/access/{path}"), None).await.1);
        }
        // An app's secret isn't listed; the hash is what a rotation would change.
        (all, d.access.enterprise().unwrap().apps[0].secret_hash.clone())
    };
    let before = now().await;
    d.people.3.lock().unwrap().insert("usr_root".into());
    for (method, path, body) in changes.iter().chain(&sinks) {
        let (s, e) = d.as_user("usr_root", method.clone(), &format!("/v1/access/{path}"), Some(body.clone())).await;
        assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{path}: {e}");
    }
    assert_eq!(now().await, before, "nothing changed");
    // Once they've confirmed it, each goes through.
    d.people.3.lock().unwrap().clear();
    for (method, path, body) in changes {
        let (s, e) = d.as_user("usr_root", method, &format!("/v1/access/{path}"), Some(body)).await;
        assert!(s.is_success(), "{path}: {s} {e}");
    }
    for (method, path, body) in sinks {
        let (_, e) = d.as_user("usr_root", method, &format!("/v1/access/{path}"), Some(body)).await;
        assert_ne!(e["code"], "reauth_required", "{path}: {e}");
    }
    d.people.3.lock().unwrap().insert("usr_root".into());
    assert_eq!(d.as_user("usr_root", Method::DELETE, &format!("/v1/access/enterprise/apps/{id}"), None).await.0, StatusCode::OK, "ending one isn't asked");
}

/// A company's identity provider signs a person in to an app (SEP-990, the ID-JAG grant): the app
/// authenticates, the provider's assertion names the person, and the token acts as them within
/// the app's rules. Replays, another client's assertion, another audience and an unknown person
/// are refused; removing the app ends its people's tokens.
#[tokio::test(flavor = "multi_thread")]
async fn an_enterprise_idp_signs_a_person_in_to_an_app() {
    use base64::Engine;
    use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let d = Daemon::new(50);
    d.people.add("usr_alice", "alice");
    d.people.add("usr_bob", "bob");
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let point = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap().public_key().as_ref().to_vec();
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "okta1", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string();
    let okta = "https://acme.okta.example";
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": [{ "issuer": "http://acme.okta.example", "jwks": jwks }] }))).await.0, StatusCode::BAD_REQUEST, "an https issuer");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": [{ "issuer": okta, "jwks": jwks }] }))).await.0, StatusCode::BAD_REQUEST, "email matching names its domains");
    let trust = |admins: bool| {
        let (d, jwks) = (&d, jwks.clone());
        async move { d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": [{ "issuer": okta, "jwks": jwks, "name": "Okta", "domains": ["acme.test"], "admins": admins }] }))).await.0 }
    };
    assert_eq!(trust(false).await, StatusCode::OK);
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]);
    let (s, app) = d.call(OPERATOR, Method::POST, "/v1/access/enterprise/apps", Some(json!({ "name": "Claude", "rules": rules }))).await;
    assert_eq!(s, StatusCode::CREATED, "{app}");
    let (client_id, secret) = (app["client_id"].as_str().unwrap().to_string(), app["client_secret"].as_str().unwrap().to_string());
    let (_, listed) = d.call(OPERATOR, Method::GET, "/v1/access/enterprise", None).await;
    assert!(listed["apps"][0].get("client_secret").is_none() && listed["apps"][0].get("secret_hash").is_none(), "never its secret: {listed}");

    let api = d.access.config.api_url.trim_end_matches('/').to_string();
    assert_eq!((listed["audience"].as_str(), listed["token_endpoint"].as_str()), (Some(api.as_str()), Some(format!("{api}/v1/access/oauth/token").as_str())), "what the provider is set up with");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let idjag = |claims: Value| {
        let mut h = roll_crypto::jwt::Header::new(roll_crypto::jwt::Algorithm::ES256);
        h.kid = Some("okta1".into());
        h.typ = Some("oauth-id-jag+jwt".into());
        roll_crypto::jwt::encode(&h, &claims, &roll_crypto::jwt::EncodingKey::from_ec_der(pkcs8.as_ref())).unwrap()
    };
    let claims = |jti: &str, email: &str, aud: &str, client: &str| json!({ "iss": okta, "sub": "00u1alice", "aud": aud, "client_id": client, "jti": jti, "exp": now + 300, "iat": now, "email": email, "email_verified": true, "resource": api });
    let sign_in = |assertion: String, secret: String| {
        let (d, id) = (&d, client_id.clone());
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", &assertion), ("client_id", &id), ("client_secret", &secret)]).await }
    };
    let (s, got) = sign_in(idjag(claims("j1", "alice@acme.test", &api, &client_id)), secret.clone()).await;
    assert_eq!((s, got.get("refresh_token")), (StatusCode::OK, None), "{got}");
    let token = got["access_token"].as_str().unwrap().to_string();
    let (_, me) = d.call(&token, Method::GET, "/v1/access", None).await;
    assert_eq!((me["grant"]["user"].as_str(), me["grant"]["created_by"].as_str()), (Some("usr_alice"), Some(format!("enterprise:{okta}").as_str())), "it acts as alice: {me}");
    // Her company signed it in, not she: a product is told so (roll secrets' personal values).
    let asked = roll_auth::Grants::grant(&*d.access, me["grant"]["id"].as_str().unwrap()).map(|g| g.consented);
    assert_eq!(asked, Some(false), "nobody was asked");
    assert_eq!(d.call(&token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "from-claude" }))).await.0, StatusCode::CREATED);
    // A policy that requires an end and names no length doesn't stop sign-ins: the connection is
    // made again, ending in a day.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "require_expiry": true }))).await.0, StatusCode::OK);
    let (s, again) = sign_in(idjag(claims("j60", "alice@acme.test", &api, &client_id)), secret.clone()).await;
    assert_eq!(s, StatusCode::OK, "{again}");
    let (_, me) = d.call(again["access_token"].as_str().unwrap(), Method::GET, "/v1/access", None).await;
    let ends = me["grant"]["expires_at"].as_i64().unwrap_or(0) - std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert!(ends > 23 * 3_600_000 && ends <= 24 * 3_600_000, "{me}");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({}))).await.0, StatusCode::OK);
    // An assertion for roll's MCP server alone: its token works through that server, never on the
    // API directly (draft -06: the token is held to the assertion's resources).
    let mut for_mcp = claims("j40", "alice@acme.test", &api, &client_id);
    for_mcp["resource"] = json!(format!("{api}/v1/mcp"));
    let (_, mcp_only) = sign_in(idjag(for_mcp), secret.clone()).await;
    let mcp_token = mcp_only["access_token"].as_str().unwrap_or_else(|| panic!("{mcp_only}")).to_string();
    assert_eq!(d.via_mcp(&mcp_token, Method::GET, "/v1/workspace/projects").await, StatusCode::OK);
    assert_eq!(d.call(&mcp_token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED, "the MCP server's only");
    // The gateway's routes sit under the server's path, and are the API's all the same.
    assert_eq!(d.call(&mcp_token, Method::GET, "/v1/mcp/upstreams", None).await.0, StatusCode::UNAUTHORIZED, "an upstream called directly would skip lockdown and the guard");
    // Refusals: a replay, the wrong secret, no client authentication, another client's assertion,
    // another audience, someone with no account.
    assert_eq!(sign_in(idjag(claims("j1", "alice@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "invalid_grant");
    assert_eq!(sign_in(idjag(claims("j2", "alice@acme.test", &api, &client_id)), "rlc_wrong".into()).await.1["error"], "invalid_client");
    let bare = d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", &idjag(claims("j3", "alice@acme.test", &api, &client_id)))]).await;
    assert_eq!(bare.1["error"], "invalid_client", "{bare:?}");
    assert_eq!(sign_in(idjag(claims("j4", "alice@acme.test", &api, "ent_other")), secret.clone()).await.1["error"], "invalid_grant");
    assert_eq!(sign_in(idjag(claims("j5", "alice@acme.test", "https://elsewhere.example", &client_id)), secret.clone()).await.1["error"], "invalid_grant");
    assert_eq!(sign_in(idjag(claims("j6", "mallory@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied");
    // An email the provider didn't say it verified, or outside its domains: no.
    let mut unverified = claims("j8", "alice@acme.test", &api, &client_id);
    unverified.as_object_mut().unwrap().remove("email_verified");
    assert_eq!(sign_in(idjag(unverified), secret.clone()).await.1["error"], "access_denied");
    assert_eq!(sign_in(idjag(claims("j9", "alice@elsewhere.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied");
    // An admin acts as the operator: only from a provider the operator lets sign admins in.
    assert_eq!(sign_in(idjag(claims("j10", "root@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied");
    trust(true).await;
    assert_eq!(sign_in(idjag(claims("j11", "root@acme.test", &api, &client_id)), secret.clone()).await.0, StatusCode::OK);
    trust(false).await;
    // The same provider as people's SSO connection: its issuer, and the domains its DNS records
    // proved, as they are at each sign-in (never typed domains).
    let tie = |idp: Value| {
        let d = &d;
        async move { d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": [idp] }))).await.0 }
    };
    d.people.sso("sso_okta", Some((okta, &["acme.test"])));
    d.people.sso("sso_other", Some(("https://other.example", &["acme.test"])));
    assert_eq!(tie(json!({ "issuer": okta, "jwks": jwks, "sso": "sso_nope" })).await, StatusCode::BAD_REQUEST, "no such connection");
    assert_eq!(tie(json!({ "issuer": okta, "jwks": jwks, "sso": "sso_other" })).await, StatusCode::BAD_REQUEST, "another issuer's connection");
    assert_eq!(tie(json!({ "issuer": okta, "jwks": jwks, "sso": "sso_okta", "domains": ["acme.test"] })).await, StatusCode::BAD_REQUEST, "its domains are the connection's");
    assert_eq!(tie(json!({ "issuer": okta, "jwks": jwks, "sso": "sso_okta" })).await, StatusCode::OK);
    assert_eq!(sign_in(idjag(claims("j50", "alice@acme.test", &api, &client_id)), secret.clone()).await.0, StatusCode::OK);
    d.people.sso("sso_okta", Some((okta, &[])));
    assert_eq!(sign_in(idjag(claims("j51", "alice@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied", "the domain's proof is gone");
    d.people.sso("sso_okta", None);
    assert_eq!(sign_in(idjag(claims("j52", "alice@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied", "the connection is gone");
    trust(false).await;
    // Exactly one audience (draft-ietf-oauth-identity-assertion-authz-grant-06 §4.4.1): an array
    // of one is roll's, a second audience is refused.
    let mut two = claims("j30", "alice@acme.test", &api, &client_id);
    two["aud"] = json!([api, "https://elsewhere.example"]);
    assert_eq!(sign_in(idjag(two), secret.clone()).await.1["error"], "invalid_grant", "two audiences");
    let mut one = claims("j31", "alice@acme.test", &api, &client_id);
    one["aud"] = json!([api]);
    assert_eq!(sign_in(idjag(one), secret.clone()).await.0, StatusCode::OK, "an array of one");
    // A multi-tenant issuer: trusted with one tenant, never its others; an assertion naming a
    // tenant from a provider trusted without one is refused.
    let tenant_of = |jti: &str, tenant: &str| {
        let mut c = claims(jti, "alice@acme.test", &api, &client_id);
        c["tenant"] = json!(tenant);
        c
    };
    assert_eq!(sign_in(idjag(tenant_of("j32", "t-acme")), secret.clone()).await.1["error"], "invalid_grant", "a tenant roll wasn't told about");
    let put = d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": [{ "issuer": okta, "jwks": jwks, "domains": ["acme.test"], "tenant": "t-acme" }] }))).await;
    assert_eq!(put.0, StatusCode::OK, "{put:?}");
    assert_eq!(sign_in(idjag(tenant_of("j33", "t-acme")), secret.clone()).await.0, StatusCode::OK, "the trusted tenant");
    assert_eq!(sign_in(idjag(tenant_of("j34", "t-evil")), secret.clone()).await.1["error"], "invalid_grant", "another tenant at the same issuer");
    assert_eq!(sign_in(idjag(claims("j35", "alice@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "invalid_grant", "no tenant, from a tenant-pinned provider");
    trust(false).await;
    let (_, meta) = d.call(OPERATOR, Method::GET, "/.well-known/oauth-authorization-server", None).await;
    assert_eq!(meta["authorization_grant_profiles_supported"], json!(["urn:ietf:params:oauth:grant-profile:id-jag"]), "{meta}");
    // The assertion's read-only scope: the token reads, never writes.
    let mut reads = claims("j12", "bob@acme.test", &api, &client_id);
    reads["scope"] = json!("read-only");
    let (_, ro) = sign_in(idjag(reads), secret.clone()).await;
    let ro_token = ro["access_token"].as_str().unwrap_or_else(|| panic!("{ro}")).to_string();
    assert_eq!(d.call(&ro_token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "nope" }))).await.0, StatusCode::FORBIDDEN, "read-only");
    // Revoked in roll: the provider can't hand it back.
    let bobs = d.call(&ro_token, Method::GET, "/v1/access", None).await.1["grant"]["id"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{bobs}"), None).await.0, StatusCode::OK);
    assert_eq!(sign_in(idjag(claims("j13", "bob@acme.test", &api, &client_id)), secret.clone()).await.1["error"], "access_denied");
    // Again later: the same connection, a new token.
    let (_, again) = sign_in(idjag(claims("j7", "ALICE@acme.test", &api, &client_id)), secret.clone()).await;
    let token2 = again["access_token"].as_str().unwrap_or_else(|| panic!("{again}")).to_string();
    let (_, me2) = d.call(&token2, Method::GET, "/v1/access", None).await;
    assert_eq!(me2["grant"]["id"], me["grant"]["id"], "one connection per person and app");
    // Narrowing the app narrows every live token at once (its people's connections take its rules).
    let reads_only = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let (s, changed) = d.call(OPERATOR, Method::PATCH, &format!("/v1/access/enterprise/apps/{client_id}"), Some(json!({ "rules": reads_only }))).await;
    assert_eq!(s, StatusCode::OK, "{changed}");
    assert_eq!(d.call(&token2, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "after-narrowing" }))).await.0, StatusCode::FORBIDDEN, "narrowed at once");
    assert_eq!(d.call(&token2, Method::GET, "/v1/access", None).await.0, StatusCode::OK, "the connection stays");
    // A rotation keeping the old secret a while: both sign in; the new one is answered once.
    let (s, rotated) = d.call(OPERATOR, Method::POST, &format!("/v1/access/enterprise/apps/{client_id}/rotate"), Some(json!({ "keep_old_for_s": 3600 }))).await;
    let secret2 = rotated["client_secret"].as_str().unwrap_or_else(|| panic!("{s} {rotated}")).to_string();
    assert!(rotated["old_until"].as_i64().is_some(), "{rotated}");
    let (_, fresh) = sign_in(idjag(claims("j21", "alice@acme.test", &api, &client_id)), secret2.clone()).await;
    let token3 = fresh["access_token"].as_str().unwrap_or_else(|| panic!("{fresh}")).to_string();
    // What the old one opens meanwhile ends with it, and nothing the new one does: on a connection
    // from before the rotation, on one made since, and whichever of the two made that one.
    d.people.add("usr_dora", "dora");
    d.people.add("usr_emil", "emil");
    let ends = |token: &str| {
        let g = d.access.store.by_secret(token).unwrap().unwrap();
        let with = roll_auth::TokenSecret { hash: roll_access::hash(token).into(), access: g.access };
        let (now, end) = d.access.store.opened_with(&g.id, Some(&with)).unwrap().expect("still held");
        end.filter(|end| Some(*end) != now.expires_at)
    };
    for (n, (who, with, old)) in [("alice", &secret, true), ("dora", &secret, true), ("dora", &secret2, false), ("emil", &secret2, false), ("emil", &secret, true), ("emil", &secret2, false)].into_iter().enumerate() {
        let (s, got) = sign_in(idjag(claims(&format!("j7{n}"), &format!("{who}@acme.test"), &api, &client_id)), with.clone()).await;
        assert_eq!(s, StatusCode::OK, "{n}: {got}");
        assert_eq!(ends(got["access_token"].as_str().unwrap()), rotated["old_until"].as_i64().filter(|_| old), "{n} {who}");
    }
    assert_eq!(ends(&token3), None);
    // Leaked (found by a scan, or GitHub's): the secret, the kept one and every token go at once,
    // and what they opened, though the connections stay.
    let opened = roll_auth::TokenSecret { hash: roll_access::hash(&token3).into(), access: d.access.store.by_secret(&token3).unwrap().unwrap().access };
    let holds = || d.access.store.opened_with(me["grant"]["id"].as_str().unwrap(), Some(&opened)).unwrap().is_some();
    assert!(holds());
    assert!(d.access.revoke_leaked(std::slice::from_ref(&secret2), "a public gist").unwrap().is_empty(), "no grant is revoked: the connections stay");
    assert_eq!(d.call(&token3, Method::GET, "/v1/access", None).await.0, StatusCode::UNAUTHORIZED, "its tokens ended");
    assert!(!holds(), "nor what they opened");
    for (jti, s) in [("j22", &secret2), ("j23", &secret)] {
        assert_eq!(sign_in(idjag(claims(jti, "alice@acme.test", &api, &client_id)), s.clone()).await.1["error"], "invalid_client", "after the leak");
    }
    let (_, listed) = d.call(OPERATOR, Method::GET, "/v1/access/enterprise", None).await;
    assert_eq!(listed["apps"][0]["leaked"], "found in a public gist", "{listed}");
    // The operator rotates it: a new secret, and the same people back on their connections.
    let (_, again) = d.call(OPERATOR, Method::POST, &format!("/v1/access/enterprise/apps/{client_id}/rotate"), Some(json!({ "keep_old_for_s": 3600 }))).await;
    assert!(again["old_until"].is_null() && again["leaked"].is_null(), "a leaked secret is never kept: {again}");
    let secret3 = again["client_secret"].as_str().unwrap().to_string();
    // The same client as alice signed it in herself (an app named by its documents has the id her
    // own sign-in used), and newer: that connection stays hers. The provider's sign-in never lands
    // on it.
    {
        use roll_access::store::{Client, Issuer, NewGrant};
        let client = Client { id: client_id.clone(), name: "Claude".into(), uri: None, redirect_uris: vec![], created_at: 0, last_used_at: None, facts: None };
        let new = NewGrant { name: "Claude".into(), rules: serde_json::from_value(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }])).unwrap(), ..Default::default() };
        d.access.store.issue_code(&client, &new, Issuer { created_by: "usr_alice", user: Some("usr_alice") }, "http://127.0.0.1:43114/cb", "challenge", None).unwrap();
    }
    let (_, back) = sign_in(idjag(claims("j24", "alice@acme.test", &api, &client_id)), secret3).await;
    let token4 = back["access_token"].as_str().unwrap_or_else(|| panic!("{back}")).to_string();
    assert_eq!(d.call(&token4, Method::GET, "/v1/access", None).await.1["grant"]["id"], me["grant"]["id"], "the same connection");
    let token2 = token4;
    // Removing the app ends its people's tokens (alice's, her own sign-in of the client, root's,
    // dora's and emil's; bob's was revoked already).
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/enterprise/apps/{client_id}"), None).await.1["revoked"], 5);
    assert_eq!(d.call(&token2, Method::GET, "/v1/access", None).await.0, StatusCode::UNAUTHORIZED);
}

/// A leak gives itself away (a decoy token's use, a token on a new network) and an incident's
/// cut-off revokes every listed token at once, all or none.
#[tokio::test(flavor = "multi_thread")]
async fn an_incident_is_noticed_and_cut_off() {
    {
        // A decoy token (docs/permissions.md, "Decoy tokens"): it never allows anything, answers as an
        // unknown token does, and its use is in the audit log, on the token, and in the admins' mail.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        // A person's decoy never waits for an admin, whatever its rules (they're never used).
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "approve_people": ["reveal", "admin"] }))).await.0, StatusCode::OK);
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "admin": "allow" } }]);
        let (s, g) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "aws creds in the old wiki", "rules": rules, "decoy": true }))).await;
        assert_eq!(s, StatusCode::CREATED, "{g}");
        assert_eq!((g["grant"]["decoy"].as_bool(), g["grant"].get("pending")), (Some(true), None), "{g}");
        let (id, token) = (g["grant"]["id"].as_str().unwrap().to_string(), g["token"].as_str().unwrap().to_string());
        // Used: refused as a revoked or made-up token is, word for word.
        let (s, used) = d.call(&token, Method::GET, "/v1/workspace/projects", None).await;
        let (_, unknown) = d.call(&roll_access::new_secret("rlt_"), Method::GET, "/v1/workspace/projects", None).await;
        assert_eq!((s, &used), (StatusCode::UNAUTHORIZED, &unknown));
        // It's on the token and in the audit log (recorded after the 401 went out); the admins
        // and its owner are told.
        let (mut got, mut log, mut told) = (Value::Null, Value::Null, Vec::new());
        for _ in 0..100 {
            got = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await.1;
            log = d.call(OPERATOR, Method::GET, "/v1/access/audit?limit=50", None).await.1;
            told = d.people.1.lock().unwrap().clone();
            let logged = log.as_array().unwrap().iter().any(|e| e["source"] == "decoy" && e["grant_id"] == id.as_str() && e["route"] == "/v1/workspace/projects");
            if got["last_used_at"].is_i64() && logged && told.iter().any(|t| t.starts_with("usr_root: A decoy token was used")) && told.iter().any(|t| t.starts_with("usr_alice: A decoy token was used")) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(got["last_used_at"].is_i64(), "{got}");
        assert!(log.as_array().unwrap().iter().any(|e| e["source"] == "decoy" && e["grant_id"] == id.as_str() && e["route"] == "/v1/workspace/projects"), "{log}");
        assert!(told.iter().any(|t| t.starts_with("usr_root: A decoy token was used")) && told.iter().any(|t| t.starts_with("usr_alice: A decoy token was used")), "{told:?}");
        // On the operator's feed once an hour, however often it's tried.
        d.call(&token, Method::GET, "/v1/workspace/projects", None).await;
        let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
        let decoys: Vec<&Value> = feed["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "decoy_used").collect();
        assert_eq!((decoys.len(), decoys[0]["grant"].as_str(), decoys[0]["route"].as_str()), (1, Some(id.as_str()), Some("/v1/workspace/projects")), "{feed}");
        // Its owner hears it on their own feed too.
        let (_, hers) = d.as_user("usr_alice", Method::GET, "/v1/access/alerts?last=20", None).await;
        assert!(hers["events"].as_array().unwrap().iter().any(|e| e["kind"] == "decoy_used" && e["grant"] == id.as_str()), "her newest (the access page's): {hers}");
    }
    {
        // A token used from a network it hasn't been before is news (a leaked token is used from
        // somewhere new): its first network isn't, a known one isn't, and once it roams (five) neither is
        // the next. Networks are /24s and /48s, so one office or runner pool is one.
        let d = Daemon::new(50);
        let (_, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let used = |ip: &str| d.access.store.record_use(&id, Some(ip)).map(|n| (n.network, n.networks));
        assert_eq!(used("203.0.113.5"), None, "where it starts");
        assert_eq!(used("203.0.113.77"), None, "the same /24");
        assert_eq!(used("198.51.100.9"), Some(("198.51.100.0/24".to_string(), 2)));
        assert_eq!(used("2001:db8:1:2::7"), Some(("2001:db8:1::/48".to_string(), 3)));
        assert_eq!(used("198.51.100.200"), None, "known");
        assert_eq!(used("::ffff:198.51.100.10"), None, "the same IPv4 network, on a dual-stack listener");
        assert!(used("192.0.2.1").is_some() && used("100.64.0.1").is_some(), "the fourth and the fifth");
        assert_eq!(used("10.9.8.7"), None, "roaming now");
        let (_, list) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}/networks"), None).await;
        assert_eq!(list.as_array().map(Vec::len), Some(6), "{list}");
    }
    {
        // An incident's cut-off (docs/permissions.md, "Revoking at once"): every listed token at once,
        // with why, all or none; the operator's only.
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
        let mut made = Vec::new();
        for name in ["ci", "deploy", "kept"] {
            let (_, g) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": name, "rules": rules }))).await;
            made.push((g["grant"]["id"].as_str().unwrap().to_string(), g["token"].as_str().unwrap().to_string()));
        }
        let ids = |i: &[usize]| json!(i.iter().map(|&n| made[n].0.clone()).collect::<Vec<_>>());
        // An unknown id refuses the lot.
        let (s, _) = d.call(OPERATOR, Method::POST, "/v1/access/tokens/revoke", Some(json!({ "ids": [made[0].0, "grt_nope"], "why": "incident 42" }))).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(d.call(&made[0].1, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK, "nothing was revoked");
        // Not a person's, not a token's.
        assert_eq!(d.as_user("usr_alice", Method::POST, "/v1/access/tokens/revoke", Some(json!({ "ids": ids(&[0]), "why": "x" }))).await.0, StatusCode::FORBIDDEN);
        let (s, r) = d.call(OPERATOR, Method::POST, "/v1/access/tokens/revoke", Some(json!({ "ids": ids(&[0, 1]), "why": "incident 42: the CI box leaked" }))).await;
        assert_eq!(s, StatusCode::OK, "{r}");
        assert!(r["revoked"].as_array().unwrap().iter().all(|g| g["revoked_why"] == "incident 42: the CI box leaked" && g["revoked_at"].is_i64()), "{r}");
        assert_eq!(d.call(&made[0].1, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(d.call(&made[1].1, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(d.call(&made[2].1, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK, "only the listed ones");
    }
}

/// docs/permissions.md, "Cutting a person off": an admin ends everything a person holds at once
/// without disabling them, and nobody else's.
#[tokio::test]
async fn revoking_a_person_ends_every_token_connection_and_session() {
    let d = Daemon::new(50);
    for (u, h) in [("usr_alice", "alice"), ("usr_bob", "bob"), ("usr_carol", "carol")] {
        d.people.add(u, h);
    }
    d.people.set_admin("usr_carol", true);
    d.workspace.create("usr_alice", "alices", "", None).unwrap();
    d.workspace.create("usr_bob", "bobs", "", None).unwrap();
    // Her sessions end through the hook rolld points at roll accounts.
    let people = d.people.clone();
    d.access.on_person_revoked("sessions", move |user, _by| {
        let p = people.clone();
        Box::pin(async move { Ok(usize::from(p.6.lock().unwrap().insert(user))) })
    });
    let read = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let (s, t) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "laptop", "rules": read }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let token = t["token"].as_str().unwrap().to_string();
    let (s, m) = d.as_user("usr_alice", Method::POST, "/v1/access/clients", Some(json!({ "name": "nightly", "rules": read }))).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let (client_id, client_secret) = (m["client_id"].as_str().unwrap().to_string(), m["client_secret"].as_str().unwrap().to_string());
    let trade = || {
        let (d, id, secret) = (&d, client_id.clone(), client_secret.clone());
        async move { d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &id), ("client_secret", &secret)]).await }
    };
    let machine = trade().await.1["access_token"].as_str().unwrap().to_string();
    // Her MCP client's connection, by her consent.
    let redirect = "http://127.0.0.1:43111/callback";
    let (_, client) = d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "Claude Code", "redirect_uris": [redirect] }))).await;
    let mcp_client = client["client_id"].as_str().unwrap();
    let (verifier, challenge) = ("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    let consent = json!({ "client_id": mcp_client, "redirect_uri": redirect, "code_challenge": challenge, "code_challenge_method": "S256", "state": "s", "resource": "http://127.0.0.1:7070/v1/mcp", "rules": read });
    let (s, out) = d.as_user("usr_alice", Method::POST, "/v1/access/oauth/authorize", Some(consent)).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let code = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned();
    let (_, tokens) = d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", redirect), ("client_id", mcp_client), ("code_verifier", verifier), ("resource", "http://127.0.0.1:7070/v1/mcp")]).await;
    let (connection, refresh) = (tokens["access_token"].as_str().unwrap().to_string(), tokens["refresh_token"].as_str().unwrap().to_string());
    let (_, b) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "bobs", "rules": read }))).await;
    let bobs = b["token"].as_str().unwrap().to_string();
    for t in [&token, &machine, &bobs] {
        assert_eq!(d.call(t, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    }
    assert_eq!(d.via_mcp(&connection, Method::GET, "/v1/workspace/projects").await, StatusCode::OK);
    assert_eq!(d.as_user("usr_alice", Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    // People's token list, filtered to her.
    let (_, hers) = d.call(OPERATOR, Method::GET, "/v1/access/tokens?user=usr_alice", None).await;
    assert_eq!(hers["tokens"].as_array().unwrap().len(), 3, "{hers}");

    // Not a person's, nor a token's (even hers).
    let path = "/v1/access/people/usr_alice/revoke";
    assert_eq!(d.as_user("usr_bob", Method::POST, path, Some(json!({ "why": "x" }))).await.0, StatusCode::FORBIDDEN);
    assert!(d.call(&token, Method::POST, path, Some(json!({ "why": "x" }))).await.0.is_client_error());
    // An admin cuts her off.
    let (s, r) = d.as_user("usr_carol", Method::POST, path, Some(json!({ "why": "laptop stolen" }))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["ended"], json!({ "tokens": 1, "connections": 1, "machine_clients": 1, "approvals": 0, "sessions": 1 }), "{r}");
    assert!(r["revoked"].as_array().unwrap().iter().all(|g| g["revoked_why"] == "laptop stolen"), "{r}");
    // When, in the same write, for every product's nodes (roll apps' on a node without apps
    // here: its pass ends what she opened before it).
    let cut: Vec<String> = d.access.store.cut_offs_since(0).unwrap().into_iter().map(|(u, _)| u).collect();
    assert_eq!(cut, ["usr_alice"]);
    // Each on its next request.
    assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(d.call(&machine, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    assert!(trade().await.0.is_client_error(), "the machine client gets no new token");
    assert_eq!(d.via_mcp(&connection, Method::GET, "/v1/workspace/projects").await, StatusCode::UNAUTHORIZED);
    assert_eq!(d.form("/v1/access/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", mcp_client)]).await.1["error"], "invalid_grant");
    assert_eq!(d.as_user("usr_alice", Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED);
    // Nobody else's.
    assert_eq!(d.call(&bobs, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    assert_eq!(d.as_user("usr_bob", Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::OK);
    // An audit row per grant, naming who and why.
    let log = d.audit_until("/v1/access/audit?decision=revoke", |l| l.to_string().matches("laptop stolen").count() >= 3).await;
    assert!(log.to_string().contains("revoked by usr_carol: laptop stolen"), "{log}");
    // Again: nothing more, still 200.
    let (s, again) = d.as_user("usr_carol", Method::POST, path, Some(json!({ "why": "laptop stolen" }))).await;
    assert_eq!((s, &again["ended"]), (StatusCode::OK, &json!({ "tokens": 0, "connections": 0, "machine_clients": 0, "approvals": 0, "sessions": 0 })), "{again}");
}

/// docs/members.md, "Evaluation": a person's session is the grant of their roles in a member
/// product (previews, search), decided by the one evaluator.
#[tokio::test]
async fn a_members_role_decides_what_they_do() {
    {
        // docs/members.md, "Evaluation": a person's session is the grant of their roles, decided by the
        // one evaluator (a stranger's project is a 404, a list is filtered, a role allows what it says);
        // nobody grants more than they hold; removing a member revokes their tokens confined to the
        // project at once (D7) and narrows the rest, in the audit log.
        // Previews are a member product (docs/members.md, v1.1): a preview is in its project, so a
        // member's role there decides what they do to it (a viewer reads it, a developer also reveals its
        // credentials, only an admin or owner opens a shell), a stranger doesn't see it, and a token
        // confined to the project reaches it.
        let d = Daemon::new(0);
        for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy"), ("usr_eve", "eve")] {
            d.people.add(u, h);
        }
        let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
        let id = p["id"].as_str().unwrap().to_string();
        for (who, email, role) in [("usr_bob", "bob@acme.test", "viewer"), ("usr_cy", "cy@acme.test", "developer")] {
            let (s, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": email, "role": role }))).await;
            assert_eq!(s, StatusCode::CREATED, "{inv}");
            let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
            assert_eq!(d.as_user(who, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
        }
        let pv = format!("/v1/previews/pv_in_{id}");
        let (connect, shell) = (format!("{pv}/connect"), format!("{pv}/shell/sessions"));
        let status = |who: &'static str, m: Method, path: String| {
            let d = &d;
            async move { d.as_user(who, m, &path, None).await.0 }
        };
        // (reads it, reveals its credentials, opens a shell)
        for (who, want) in [
            ("usr_bob", [StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::FORBIDDEN]),
            ("usr_cy", [StatusCode::OK, StatusCode::OK, StatusCode::FORBIDDEN]),
            ("usr_ada", [StatusCode::OK, StatusCode::OK, StatusCode::OK]),
            ("usr_eve", [StatusCode::NOT_FOUND, StatusCode::NOT_FOUND, StatusCode::NOT_FOUND]),
        ] {
            let got = [status(who, Method::GET, pv.clone()).await, status(who, Method::GET, connect.clone()).await, status(who, Method::POST, shell.clone()).await];
            assert_eq!(got, want, "{who}");
        }
        // The product sees the person, never the operator.
        let (_, seen) = d.as_user("usr_bob", Method::GET, &pv, None).await;
        assert_eq!(seen["operator"], false, "{seen}");
        // A token confined to the project reaches the preview in it.
        let (s, t) = d.as_user("usr_ada", Method::POST, "/v1/access/tokens", Some(json!({ "name": "pv", "rules": [{ "product": "previews", "resources": [{ "project": id }], "actions": { "read": "allow" } }] }))).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        assert_eq!(d.call(t["token"].as_str().unwrap(), Method::GET, &pv, None).await.0, StatusCode::OK);
    }
    {
        // Search is a member product (docs/members.md, v1.1): a member's role in a cluster's project
        // decides what they do to it (a viewer reads; a developer also writes and makes read keys, never a
        // data key, which deletes indices; an admin manages: data and admin keys, the admin password,
        // deletes), a stranger doesn't see it, a person's
        // own cluster stays theirs, and a stranger's cluster dropped on the project's canvas gives its
        // admin nothing until the project is its home.
        let d = Daemon::new(0);
        for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy"), ("usr_dee", "dee"), ("usr_eve", "eve")] {
            d.people.add(u, h);
        }
        let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
        let id = p["id"].as_str().unwrap().to_string();
        for (who, email, role) in [("usr_bob", "bob@acme.test", "viewer"), ("usr_cy", "cy@acme.test", "developer"), ("usr_dee", "dee@acme.test", "admin")] {
            let (s, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": email, "role": role }))).await;
            assert_eq!(s, StatusCode::CREATED, "{inv}");
            let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
            assert_eq!(d.as_user(who, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
        }
        // On the canvas: one made through the project (its home), and a stranger's dropped there.
        let search = roll_workspace::Kind::Search;
        for r in ["cl_home", "cl_foreign"] {
            d.workspace.place(roll_workspace::Scope::All, &id, search, r, 0.0, 0.0).unwrap();
        }
        d.workspace.set_home(&roll_workspace::Actor::operator(), &id, search, "cl_home", false).unwrap();
        let status = |who: &'static str, m: Method, path: String, body: Option<Value>| {
            let d = &d;
            async move { d.as_user(who, m, &path, body).await.0 }
        };
        let matrix = |who: &'static str, cluster: &'static str| async move {
            let c = format!("/v1/search/clusters/{cluster}");
            [
                status(who, Method::GET, c.clone(), None).await,
                status(who, Method::POST, format!("{c}/branches"), Some(json!({ "name": "b" }))).await,
                status(who, Method::POST, format!("{c}/keys"), Some(json!({ "name": "k", "access": "read" }))).await,
                status(who, Method::POST, format!("{c}/keys"), Some(json!({ "name": "k", "access": "data" }))).await,
                status(who, Method::POST, format!("{c}/keys"), Some(json!({ "name": "k" }))).await,
                status(who, Method::POST, format!("{c}/password"), None).await,
                status(who, Method::DELETE, c.clone(), None).await,
            ]
        };
        let (ok, no, gone) = (StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND);
        // (reads, branches, a read key, a data key, an admin key, a new admin password, deletes)
        for (who, want) in [
            ("usr_bob", [ok, no, no, no, no, no, no]),
            ("usr_cy", [ok, ok, ok, no, no, no, no]),
            ("usr_dee", [ok; 7]),
            ("usr_ada", [ok; 7]),
            ("usr_eve", [gone; 7]),
        ] {
            assert_eq!(matrix(who, "cl_home").await, want, "{who} on the project's own cluster");
        }
        // A stranger's cluster on the canvas proves nothing: not even the project's owner sees it.
        for who in ["usr_ada", "usr_dee", "usr_bob"] {
            assert_eq!(matrix(who, "cl_foreign").await, [gone; 7], "{who} on a cluster dropped on the canvas");
        }
        // His own cluster is all his, whatever his role in the project.
        assert_eq!(matrix("usr_bob", "cl_bobs").await, [ok; 7]);
        // Lists keep what each person reaches: the project's own cluster, and their own.
        let listed = |who: &'static str| {
            let d = &d;
            async move { ids(&d.as_user(who, Method::GET, "/v1/search/clusters", None).await.1).into_iter().map(String::from).collect::<Vec<_>>() }
        };
        assert_eq!(listed("usr_bob").await, ["cl_home", "cl_bobs"]);
        assert_eq!(listed("usr_ada").await, ["cl_home"]);
        assert!(listed("usr_eve").await.is_empty());
        // So do lists read with a token of theirs, whatever its rules say (every cluster, every
        // action): the clusters its person reaches, and a password only where they reveal it.
        let with_token = |who: &'static str| {
            let d = &d;
            async move {
                let (s, list) = d.call(&d.everything(who).await, Method::GET, "/v1/search/clusters", None).await;
                assert_eq!(s, StatusCode::OK, "{list}");
                list.as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap().to_string(), c["password"].as_str().is_some_and(|p| p.starts_with("pw-")))).collect::<Vec<_>>()
            }
        };
        let only = |l: &[(&str, bool)]| l.iter().map(|(id, shown)| (id.to_string(), *shown)).collect::<Vec<_>>();
        assert_eq!(with_token("usr_bob").await, only(&[("cl_home", false), ("cl_bobs", true)]), "a viewer there, and his own");
        assert_eq!(with_token("usr_ada").await, only(&[("cl_home", true)]));
        assert_eq!(with_token("usr_eve").await, only(&[]), "in no project: an empty list, not everybody's");
        // An admin's token is roll's: every cluster, with its password.
        d.people.add("usr_root", "root");
        d.people.set_admin("usr_root", true);
        assert_eq!(with_token("usr_root").await.iter().filter(|(_, shown)| *shown).count(), 4);
        // A new admin password is refused to a grant that can't reveal it (the product reads `Capable`).
        let (_, pw) = d.as_user("usr_dee", Method::POST, "/v1/search/clusters/cl_home/password", None).await;
        assert_eq!(pw["reveal"], true, "{pw}");
        // With a token of theirs on everything, its person's role still decides who makes one.
        for (who, cluster, want) in [("usr_bob", "cl_home", no), ("usr_cy", "cl_home", no), ("usr_eve", "cl_home", gone), ("usr_dee", "cl_home", ok), ("usr_bob", "cl_bobs", ok)] {
            let (s, pw) = d.call(&d.everything(who).await, Method::POST, &format!("/v1/search/clusters/{cluster}/password"), None).await;
            assert_eq!((s, pw["reveal"].as_bool()), (want, (want == ok).then_some(true)), "{who} on {cluster}: {pw}");
        }
        // Made a home of the project, the dropped cluster counts.
        d.workspace.set_home(&roll_workspace::Actor::operator(), &id, search, "cl_foreign", false).unwrap();
        assert_eq!(matrix("usr_bob", "cl_foreign").await, [ok, no, no, no, no, no, no]);
        // It's protected: a developer only reads it (her default reaches what isn't), an admin all.
        assert_eq!(matrix("usr_cy", "cl_foreign").await, [ok, no, no, no, no, no, no], "a developer on a protected cluster");
        assert_eq!(matrix("usr_dee", "cl_foreign").await, [ok; 7], "an admin on a protected cluster");
        // A create in the project is the role's (admin and owner); one naming no project is a person's own.
        let create = |who: &'static str, project: Option<&str>| {
            let (d, cookie) = (&d, format!("roll_session=rls_{who}"));
            let csrf = roll_auth::csrf_token(&format!("rls_{who}"));
            let project = project.map(str::to_string);
            async move {
                let mut h: Vec<(&str, &str)> = vec![("cookie", cookie.as_str()), ("x-roll-csrf", csrf.as_str())];
                if let Some(p) = &project {
                    h.push(("x-roll-project", p.as_str()));
                }
                d.raw("", Method::POST, "/v1/search/clusters", Body::from(json!({ "name": "n" }).to_string()), &h, None).await.0
            }
        };
        assert_eq!(create("usr_cy", Some(id.as_str())).await, no, "a developer doesn't make the project's clusters");
        assert_eq!(create("usr_dee", Some(id.as_str())).await, ok);
        assert_eq!(create("usr_eve", Some(id.as_str())).await, gone, "a stranger's project doesn't exist");
        assert_eq!(create("usr_cy", None).await, ok, "her own");
    }
}

/// docs/workspace.md, "Sharing one thing": a cluster of ada's project shared with dee's is what it's
/// shared for to the people there, by their role there, and never more; the project it belongs to
/// stays a stranger's, and it's over the moment it's stopped.
#[tokio::test]
async fn a_shared_cluster_is_its_people_s_as_far_as_it_s_shared_and_nothing_else_of_its_project() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy"), ("usr_dee", "dee"), ("usr_eve", "eve")] {
        d.people.add(u, h);
    }
    let made = async |who: &str, name: &str| d.as_user(who, Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await.1["id"].as_str().unwrap().to_string();
    let invite = async |by: &str, to: &str, who: &str, role: &str| {
        let (s, inv) = d.as_user(by, Method::POST, &format!("/v1/workspace/projects/{to}/invites"), Some(json!({ "email": format!("{who}@acme.test"), "role": role }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(d.as_user(&format!("usr_{who}"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    };
    let (from, to) = (made("usr_ada", "web").await, made("usr_dee", "team").await);
    for (who, role) in [("ada", "admin"), ("bob", "viewer"), ("cy", "developer")] {
        invite("usr_dee", &to, who, role).await;
    }
    let search = roll_workspace::Kind::Search;
    for r in ["cl_home", "cl_other"] {
        d.workspace.place(roll_workspace::Scope::All, &from, search, r, 0.0, 0.0).unwrap();
        d.workspace.set_home(&roll_workspace::Actor::operator(), &from, search, r, false).unwrap();
    }
    let share = format!("/v1/workspace/projects/{from}/resources/search/cl_home/shares/{to}");
    let (ok, no, gone) = (StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND);
    // (reads, branches, a read key, a data key, a new admin password, deletes)
    let matrix = async |who: &str, cluster: &str| {
        let c = format!("/v1/search/clusters/{cluster}");
        let of = async |m: Method, rest: &str, body: Option<Value>| d.as_user(who, m, &format!("{c}{rest}"), body).await.0;
        [
            of(Method::GET, "", None).await,
            of(Method::POST, "/branches", Some(json!({ "name": "b" }))).await,
            of(Method::POST, "/keys", Some(json!({ "name": "k", "access": "read" }))).await,
            of(Method::POST, "/keys", Some(json!({ "name": "k", "access": "data" }))).await,
            of(Method::POST, "/password", None).await,
            of(Method::DELETE, "", None).await,
        ]
    };
    assert_eq!(d.as_user("usr_dee", Method::PUT, &share, Some(json!({ "access": "use" }))).await.0, gone, "not dee's to share");
    assert_eq!(matrix("usr_dee", "cl_home").await, [gone; 6]);

    // To view: everyone there reads it, its owner's people as before.
    let (s, to_it) = d.as_user("usr_ada", Method::PUT, &share, Some(json!({ "access": "view" }))).await;
    assert_eq!((s, to_it["name"].as_str()), (ok, Some("team")), "{to_it}");
    for who in ["usr_bob", "usr_cy", "usr_dee"] {
        assert_eq!(matrix(who, "cl_home").await, [ok, no, no, no, no, no], "{who}");
    }
    assert_eq!(matrix("usr_ada", "cl_home").await, [ok; 6]);
    // To use: by their role there, and never what changes or deletes it.
    assert_eq!(d.as_user("usr_ada", Method::PUT, &share, Some(json!({ "access": "use" }))).await.0, ok);
    for (who, want) in [("usr_bob", [ok, no, no, no, no, no]), ("usr_cy", [ok, ok, ok, no, no, no]), ("usr_dee", [ok, ok, ok, no, no, no]), ("usr_eve", [gone; 6])] {
        assert_eq!(matrix(who, "cl_home").await, want, "{who}");
    }
    // Nothing else of the project it belongs to, which is a stranger's still.
    assert_eq!(matrix("usr_dee", "cl_other").await, [gone; 6]);
    assert_eq!(d.as_user("usr_dee", Method::GET, &format!("/v1/workspace/projects/{from}"), None).await.0, gone);
    let (_, list) = d.as_user("usr_cy", Method::GET, "/v1/search/clusters", None).await;
    assert_eq!(ids(&list), ["cl_home"]);

    // What the page reads goes by the same rules, for whoever shared it too.
    let can = async |who: &str, project: &str| d.as_user(who, Method::GET, &format!("/v1/workspace/projects/{project}/can"), None).await.1["resources"]["search:cl_home"]["can"].clone();
    assert_eq!(can("usr_bob", &to).await, json!(["read"]));
    assert_eq!(can("usr_dee", &to).await, json!(["read", "write", "reveal"]));

    // A token of theirs reaches it as they do; one confined to the project it's shared with doesn't.
    let c = "/v1/search/clusters/cl_home";
    assert_eq!(d.call(&d.everything("usr_cy").await, Method::GET, c, None).await.0, ok);
    let (s, t) = d.as_user("usr_dee", Method::POST, "/v1/access/tokens", Some(json!({ "name": "team", "rules": [{ "product": "search", "resources": [{ "project": to }], "actions": { "read": "allow" } }] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    assert_eq!(d.call(t["token"].as_str().unwrap(), Method::GET, c, None).await.0, no);

    // Stopped: over on the next request, by a token of theirs too.
    let cys = d.everything("usr_cy").await;
    assert_eq!(d.as_user("usr_ada", Method::DELETE, &share, None).await.0, StatusCode::NO_CONTENT);
    for who in ["usr_bob", "usr_cy", "usr_dee"] {
        assert_eq!(matrix(who, "cl_home").await, [gone; 6], "{who}");
    }
    assert_eq!(d.call(&cys, Method::GET, c, None).await.0, gone);
}

/// What's at home in a project moves to another one, whoever owns that, by whoever runs both: its old
/// people are out and its new ones in, its old canvas has no card of it, and nobody else moves it.
#[tokio::test]
async fn an_admin_of_both_moves_one_thing_to_another_owners_project() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy"), ("usr_dee", "dee"), ("usr_eve", "eve")] {
        d.people.add(u, h);
    }
    let made = async |who: &str, name: &str| d.as_user(who, Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await.1["id"].as_str().unwrap().to_string();
    let invite = async |by: &str, to: &str, who: &str, role: &str| {
        let (s, inv) = d.as_user(by, Method::POST, &format!("/v1/workspace/projects/{to}/invites"), Some(json!({ "email": format!("{who}@acme.test"), "role": role }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(d.as_user(&format!("usr_{who}"), Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    };
    let (from, to, eves) = (made("usr_ada", "web").await, made("usr_dee", "team").await, made("usr_eve", "eves").await);
    invite("usr_dee", &to, "ada", "admin").await;
    invite("usr_dee", &to, "cy", "admin").await;
    invite("usr_ada", &from, "cy", "developer").await;
    invite("usr_ada", &from, "bob", "viewer").await;
    let search = roll_workspace::Kind::Search;
    for r in ["cl_home", "cl_other"] {
        d.workspace.place(roll_workspace::Scope::All, &from, search, r, 0.0, 0.0).unwrap();
        d.workspace.set_home(&roll_workspace::Actor::operator(), &from, search, r, false).unwrap();
    }
    let home = |p: &str| format!("/v1/workspace/projects/{p}/homes/search/cl_home");
    let sees = async |who: &str| d.as_user(who, Method::GET, "/v1/search/clusters/cl_home", None).await.0;
    let (ok, no, gone) = (StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::NOT_FOUND);

    // A stranger, by their session or a token that names everything; who only works in its project;
    // and who only runs the one it would go to.
    assert_eq!(d.as_user("usr_eve", Method::PUT, &home(&eves), None).await.0, no);
    assert_eq!(d.call(&d.everything("usr_eve").await, Method::PUT, &home(&eves), None).await.0, no);
    assert_eq!(d.as_user("usr_cy", Method::PUT, &home(&to), None).await.0, no);
    assert_eq!(d.as_user("usr_dee", Method::PUT, &home(&to), None).await.0, no);
    // Nor to a project its admin isn't in, nor by a token of theirs that reaches only the other one.
    assert_ne!(d.as_user("usr_ada", Method::PUT, &home(&eves), None).await.0, ok);
    let (s, t) = d.as_user("usr_ada", Method::POST, "/v1/access/tokens", Some(json!({ "name": "team", "rules": [{ "product": "workspace", "resources": [{ "project": to }], "actions": { "admin": "allow" } }] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    assert_eq!(d.call(t["token"].as_str().unwrap(), Method::PUT, &home(&to), None).await.0, no);
    assert_eq!((sees("usr_bob").await, sees("usr_dee").await), (ok, gone));

    assert_eq!(d.as_user("usr_ada", Method::PUT, &home(&to), None).await.0, ok);
    assert_eq!((sees("usr_bob").await, sees("usr_dee").await, sees("usr_ada").await), (gone, ok, ok));
    let cards = |p: &str| d.workspace.get(roll_workspace::Scope::All, p).unwrap().resources.iter().map(|r| r.r#ref.clone()).collect::<Vec<_>>();
    assert_eq!(cards(&from), ["cl_other"]);
    assert_eq!(cards(&to), ["cl_home"]);
    // It's the other project's now: who only ran the one it left doesn't take it back.
    invite("usr_dee", &to, "bob", "developer").await;
    assert_eq!(d.as_user("usr_bob", Method::PUT, &home(&from), None).await.0, no);
}

/// What the gate tells a product a caller may do beside the route's own action (`Capable`: SQL runs
/// as more than a writer, and drops things) is its person's role's too, whatever their token's
/// rules say.
#[tokio::test]
async fn a_persons_token_may_no_more_beside_a_route_than_they() {
    let d = Daemon::with_resolvers(0, |_| {}, |r| r.protected_whole("postgres", |_: &str| Some(false)));
    for (u, h) in [("usr_ada", "ada"), ("usr_cy", "cy")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (_, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "cy@acme.test", "role": "developer" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    let postgres = roll_workspace::Kind::Postgres;
    d.workspace.place(roll_workspace::Scope::All, &id, postgres, "pa", 0.0, 0.0).unwrap();
    d.workspace.set_home(&roll_workspace::Actor::operator(), &id, postgres, "pa", false).unwrap();
    for (who, may) in [("usr_cy", json!([])), ("usr_ada", json!(["admin", "delete"]))] {
        let (s, ran) = d.call(&d.everything(who).await, Method::POST, "/v1/endpoints/ep_pa/query", Some(json!({ "sql": "select 1", "read_only": true }))).await;
        assert_eq!((s, &ran["may"]), (StatusCode::OK, &may), "{who}: {ran}");
    }
}

/// Copying an environment's variables into another (`variables_from`) is reading them, so it takes
/// a person who may read them where they come from: by their session, a token of theirs or `roll
/// login`, whatever its rules say, and by their bot's turn no further than the token that asked it.
/// The question about it is answered as the request is.
#[tokio::test]
async fn a_copy_of_variables_needs_its_person_to_read_them() {
    let d = Daemon::with_resolvers(0, |_| {}, |r| r.protected_fn("apps", |_, env| Some(env == "production")));
    // (A bot's turn is held while nobody hears of it.)
    d.access.set_grant_events(Arc::new(Heard::default()));
    for (u, h) in [("usr_ada", "ada"), ("usr_cy", "cy")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (_, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "cy@acme.test", "role": "developer" }))).await;
    let invite = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/workspace/invites/{invite}/accept"), None).await.0, StatusCode::OK);
    let service = roll_workspace::Kind::Service;
    d.workspace.place(roll_workspace::Scope::All, &id, service, "svc_a", 0.0, 0.0).unwrap();
    d.workspace.set_home(&roll_workspace::Actor::operator(), &id, service, "svc_a", false).unwrap();
    let review = "/v1/apps/services/svc_a/environments/review";
    let all = json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow" } }]);
    for (who, from, want) in [("usr_cy", "production", StatusCode::FORBIDDEN), ("usr_cy", "staging", StatusCode::OK), ("usr_ada", "production", StatusCode::OK)] {
        let cli = roll_access::store::CLI_CLIENT_ID;
        let (_, dev) = d.form("/v1/access/oauth/device_authorization", &[("client_id", cli)]).await;
        let (s, ok) = d.as_user(who, Method::POST, &format!("/v1/access/oauth/devices/{}", dev["user_code"].as_str().unwrap()), Some(json!({ "rules": all }))).await;
        assert_eq!(s, StatusCode::OK, "{ok}");
        let (_, login) = d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", dev["device_code"].as_str().unwrap()), ("client_id", cli)]).await;
        let copy = json!({ "variables_from": from });
        for (what, token) in [("a token", d.everything(who).await), ("roll login", login["access_token"].as_str().unwrap().to_string())] {
            let (s, out) = d.call(&token, Method::PUT, review, Some(copy.clone())).await;
            assert_eq!(s, want, "{who} by {what} from {from}: {out}");
            let (_, c) = d.call(&token, Method::POST, "/v1/access/check", Some(json!({ "method": "PUT", "path": review, "body": copy }))).await;
            assert_eq!(c["decision"], if want == StatusCode::OK { "allow" } else { "deny" }, "{who} by {what} from {from}: {c}");
        }
        let (s, out) = d.as_user(who, Method::PUT, review, Some(copy)).await;
        assert_eq!(s, want, "{who} by their session from {from}: {out}");
    }
    // Ada's bot, asked with a token of hers that may write and not read values.
    let scope = |actions: Value| serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "apps", "resources": "*", "actions": actions }])).unwrap();
    let grant = |name: &str, rules| roll_access::store::NewGrant { name: name.into(), rules, ..Default::default() };
    let until = code_sql::now_ms() + 60_000;
    for (asked, want) in [(json!({ "write": "allow" }), StatusCode::FORBIDDEN), (json!({ "write": "allow", "reveal": "allow" }), StatusCode::OK)] {
        let (asking, _) = d.access.store.create(&grant("her MCP client", scope(asked)), roll_auth::GrantKind::Token, "usr_ada", None, Some("usr_ada")).unwrap();
        let (_, turn) = d.access.mint_turn(grant("bot @rev · btn_1", scope(json!({ "write": "allow", "reveal": "allow" }))), until, Some("usr_ada"), "bot_rev", Some("usr_ada"), Some(&asking.id)).await.unwrap();
        let (s, out) = tool_call(&d, &turn, Method::PUT, review, Some(json!({ "variables_from": "production" })), &[]).await;
        assert_eq!(s, want, "{out}");
    }
}

/// A session is its roles, and a removal revokes the tokens it confines, unless a membership or
/// another group still gives the person the project.
#[tokio::test]
async fn a_session_is_its_roles_and_a_removal_revokes_what_it_confines() {
    {
        let d = Daemon::new(0);
        for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_eve", "eve")] {
            d.people.add(u, h);
        }
        let (s, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
        assert_eq!((s, p["role"].as_str()), (StatusCode::CREATED, Some("owner")), "{p}");
        let id = p["id"].as_str().unwrap().to_string();
        let at = |rest: &str| format!("/v1/workspace/projects/{id}{rest}");
        let secrets = |rest: &str| format!("/v1/secrets/projects/{id}/environments/development{rest}");
        let (s, inv) = d.as_user("usr_ada", Method::POST, &at("/invites"), Some(json!({ "email": "bob@acme.test", "role": "viewer" }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        let (s, m) = d.as_user("usr_bob", Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
        assert_eq!(s, StatusCode::OK, "{m}");

        // A viewer reads, never reveals or manages.
        assert_eq!(d.as_user("usr_bob", Method::GET, &secrets("/secrets"), None).await.0, StatusCode::OK);
        assert_eq!(d.as_user("usr_bob", Method::GET, &secrets("/values"), None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.as_user("usr_bob", Method::PATCH, &at(""), Some(json!({ "name": "mine" }))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.as_user("usr_bob", Method::POST, &at("/invites"), Some(json!({ "email": "eve@acme.test", "role": "viewer" }))).await.0, StatusCode::FORBIDDEN);
        // A stranger: the project doesn't exist, and their list is empty.
        for path in [at("/members"), secrets("/secrets")] {
            assert_eq!(d.as_user("usr_eve", Method::GET, &path, None).await.0, StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(d.as_user("usr_eve", Method::GET, "/v1/workspace/projects", None).await, (StatusCode::OK, json!([])));

        // An admin manages up to admin, never an owner.
        assert_eq!(d.as_user("usr_ada", Method::PATCH, &at("/members/usr_bob"), Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
        assert_eq!(d.as_user("usr_bob", Method::GET, &secrets("/values"), None).await.0, StatusCode::OK);
        assert_eq!(d.as_user("usr_bob", Method::PATCH, &at("/members/usr_ada"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::FORBIDDEN);
        assert_eq!(d.as_user("usr_bob", Method::POST, &at("/invites"), Some(json!({ "email": "eve@acme.test", "role": "owner" }))).await.0, StatusCode::FORBIDDEN);

        // Bob's tokens: one confined to the project, one reaching further. Both work, within his session.
        let mint = |rules: Value| {
            let d = &d;
            async move {
                let (s, t) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "t", "rules": rules }))).await;
                assert_eq!(s, StatusCode::CREATED, "{t}");
                (t["token"].as_str().unwrap().to_string(), t["grant"]["id"].as_str().unwrap().to_string())
            }
        };
        let (confined, confined_id) = mint(json!([{ "product": "secrets", "resources": [{ "project": id }], "actions": { "read": "allow" } }])).await;
        let (wide, wide_id) = mint(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }])).await;
        assert_eq!(d.call(&confined, Method::GET, &secrets("/secrets"), None).await.0, StatusCode::OK);
        assert_eq!(d.call(&wide, Method::GET, &at("/members"), None).await.0, StatusCode::OK);

        assert_eq!(d.as_user("usr_ada", Method::DELETE, &at("/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
        assert_eq!(d.as_user("usr_bob", Method::GET, &at("/members"), None).await.0, StatusCode::NOT_FOUND, "his session, at once");
        assert_eq!(d.call(&confined, Method::GET, &secrets("/secrets"), None).await.0, StatusCode::UNAUTHORIZED, "revoked (D7)");
        assert_eq!(d.call(&wide, Method::GET, &at("/members"), None).await.0, StatusCode::NOT_FOUND, "narrowed: within his session");
        let (_, tokens) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
        let revoked = |tid: &str| tokens["tokens"].as_array().unwrap().iter().find(|t| t["id"] == tid).unwrap()["revoked_at"].is_number();
        assert!(revoked(&confined_id) && !revoked(&wide_id), "{tokens}");
        let log = d.audit_until("/v1/access/audit?product=workspace", |l| l.to_string().contains("member.remove")).await;
        let actions: Vec<&str> = log.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
        for a in ["member.invite", "member.accept", "member.role", "member.remove"] {
            assert!(actions.contains(&a), "{a}: {log}");
        }
    }
    {
        // docs/members-v1-1.md, "When a group loses a role": a person's token confined to a project lives
        // while anything still gives them the project. Removed as a member while a group gives it, or out
        // of one of two groups that do, it's kept; out of the last, it's revoked.
        let d = Daemon::new(0);
        for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob")] {
            d.people.add(u, h);
        }
        let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
        let id = p["id"].as_str().unwrap().to_string();
        let (_, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "bob@acme.test", "role": "viewer" }))).await;
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(d.as_user("usr_bob", Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
        let mut groups = vec![];
        for name in ["one", "two"] {
            let (s, g) = d.call(OPERATOR, Method::POST, "/v1/workspace/groups", Some(json!({ "name": name }))).await;
            assert_eq!(s, StatusCode::CREATED, "{g}");
            let g = g["id"].as_str().unwrap().to_string();
            assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/groups/{g}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
            assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/projects/{id}/groups/{g}"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
            groups.push(g);
        }
        let rules = json!([{ "product": "workspace", "resources": [{ "project": id }], "actions": { "read": "allow" } }]);
        let (s, t) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "pay", "rules": rules }))).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        let bobs = t["token"].as_str().unwrap().to_string();
        let alive = |want: StatusCode, why: &'static str| {
            let (d, bobs) = (&d, bobs.clone());
            async move {
                d.workspace.drain_events(20);
                assert_eq!(d.call(&bobs, Method::GET, "/v1/access", None).await.0, want, "{why}");
            }
        };
        alive(StatusCode::OK, "made").await;
        assert_eq!(d.as_user("usr_ada", Method::DELETE, &format!("/v1/workspace/projects/{id}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
        alive(StatusCode::OK, "removed as a member, but both groups still give him the project").await;
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/workspace/groups/{}/members/usr_bob", groups[0]), None).await.0, StatusCode::NO_CONTENT);
        alive(StatusCode::OK, "out of one group, the other still gives it").await;
        assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/workspace/groups/{}/members/usr_bob", groups[1]), None).await.0, StatusCode::NO_CONTENT);
        alive(StatusCode::UNAUTHORIZED, "out of the last group: revoked").await;
    }
}

/// "Who changed this?" (docs/permissions.md, "Audit"): a person's request that changes something
/// is one audit row, allowed or refused, whoever decided it: their memberships (a member product),
/// the product itself (an admin acting as the operator), or the gate (a route that isn't theirs).
/// The row has who, the route's pattern and what it was about, never the body; their reads leave
/// none. A product's own event (`roll_auth::Audit`) lands in the same log, by whoever the request
/// was: a person's session, or a token.
#[tokio::test]
async fn a_persons_changes_are_audit_rows_and_a_products_event_is_the_requesters() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_bob", "bob"), ("usr_root", "root")] {
        d.people.add(u, h);
    }
    d.people.set_admin("usr_root", true);
    let secret = json!({ "name": "ci", "password": "hunter2", "access": "append" });
    // Rows written in one millisecond come back in no set order: compared sorted.
    let sorted = |rows: Vec<Value>| {
        let mut rows: Vec<String> = rows.iter().map(Value::to_string).collect();
        rows.sort();
        rows
    };

    // Bob's own cluster: he reads it (no row), is refused a key on someone else's, and deletes his.
    assert_eq!(d.as_user("usr_bob", Method::GET, "/v1/search/clusters/cl_bobs", None).await.0, StatusCode::OK);
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/search/clusters/cl_home/keys?why=hunter2", Some(secret.clone())).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_bob", Method::DELETE, "/v1/search/clusters/cl_bobs", None).await.0, StatusCode::OK);
    // The operator's API isn't his: the gate's own refusal is a row too.
    assert_eq!(d.as_user("usr_bob", Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::FORBIDDEN);
    // An admin acts as the operator, and is still a person.
    assert_eq!(d.as_user("usr_root", Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);

    let log = d.audit_until("/v1/access/audit?source=session", |l| l.as_array().is_some_and(|l| l.len() >= 4)).await;
    let rows: Vec<Value> = log.as_array().unwrap().iter().map(|e| json!([e["user"], e["method"], e["route"], e["product"], e["action"], e["resource"], e["decision"], e["status"], e["args"]["session"]])).collect();
    assert_eq!(
        sorted(rows),
        sorted(vec![
            json!(["usr_bob", "POST", "/v1/search/clusters/{id}/keys", "search", "write", "cl_home", "deny", 404, "ses_1"]),
            json!(["usr_bob", "DELETE", "/v1/search/clusters/{id}", "search", "delete", "cl_bobs", "allow", 200, "ses_1"]),
            json!(["usr_bob", "DELETE", "/v1/projects/{id}", "postgres", "delete", "pa", "deny", 403, "ses_1"]),
            json!(["usr_root", "DELETE", "/v1/projects/{id}", "postgres", "delete", "pa", "allow", 200, "ses_1"]),
        ]),
        "{log}"
    );
    // What allowed it: the rule of what he owns, his session's.
    let own = log.as_array().unwrap().iter().find(|e| e["decision"] == "allow" && e["user"] == "usr_bob").unwrap();
    assert_eq!(own["rule"]["kind"], "session", "{own}");
    // Not a token's row (no grant), named by the person; and nothing of the body or the query.
    let first = log.as_array().unwrap().iter().find(|e| e["route"] == "/v1/search/clusters/{id}/keys").unwrap();
    assert_eq!((first["grant_id"].as_str(), first["grant_name"].as_str()), (None, Some("bob")), "{first}");
    assert!(!log.to_string().contains("hunter2") && !log.to_string().contains("why="), "{log}");
    // By person: an admin asks who did what; a person sees their own.
    let (_, bobs) = d.call(OPERATOR, Method::GET, "/v1/access/audit?user=usr_bob", None).await;
    assert_eq!(bobs.as_array().unwrap().len(), 3, "{bobs}");
    let (_, own) = d.as_user("usr_bob", Method::GET, "/v1/access/audit", None).await;
    assert!(own.as_array().unwrap().len() == 3 && own.as_array().unwrap().iter().all(|e| e["user"] == "usr_bob"), "{own}");

    // A product's own event, by a person's session and by a token: the same handler, the same
    // words, each attributed to its requester. A field named like a credential is never kept.
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/search/clusters/cl_bobs/reset", None).await.0, StatusCode::NO_CONTENT);
    let (token, grant) = d.token(json!([{ "product": "search", "resources": "*", "actions": { "delete": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&token, Method::POST, "/v1/search/clusters/cl_other/reset", None).await.0, StatusCode::NO_CONTENT);
    let log = d.audit_until("/v1/access/audit?source=product", |l| l.as_array().is_some_and(|l| l.len() >= 2)).await;
    let rows: Vec<Value> = log.as_array().unwrap().iter().map(|e| json!([e["grant_id"], e["user"], e["args"]["session"], e["route"], e["action"], e["resource"], e["decision"], e["args"]["detail"]])).collect();
    let detail = json!({ "indices": 3, "password": "[redacted]" });
    assert_eq!(
        sorted(rows),
        sorted(vec![
            json!([null, "usr_bob", "ses_1", "/v1/search/clusters/{id}/reset", "cluster.reset", "cl_bobs", "allow", detail]),
            json!([grant, null, null, "/v1/search/clusters/{id}/reset", "cluster.reset", "cl_other", "allow", detail]),
        ]),
        "{log}"
    );

    // An unusual method is `other`, a person's and a token's.
    let unusual = || Method::from_bytes(b"UNUSUAL").unwrap();
    d.as_user("usr_bob", unusual(), "/v1/projects/pa", None).await;
    d.call(&token, unusual(), "/v1/search/clusters/cl_other", None).await;
    let others = |l: &Value| l.as_array().into_iter().flatten().filter(|e| e["method"] == "other").count();
    let log = d.audit_until("/v1/access/audit", |l| others(l) >= 2).await;
    assert!(others(&log) == 2 && !log.to_string().contains("UNUSUAL"), "{log}");
}

/// The security review's finding 1: a person's token can claim `admin` on every resource of a
/// product they don't reach, so its rules never let them put someone else's resource on their
/// canvas or make their project its home (which would hand its credentials to their secrets). Only
/// what `Owners` says is theirs, or what's at home in the project already, moves.
#[tokio::test]
async fn a_persons_grant_never_homes_or_places_someone_elses_resource() {
    let d = Daemon::new(0);
    d.people.add("usr_mal", "mal");
    let (s, p) = d.as_user("usr_mal", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "mine" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let id = p["id"].as_str().unwrap().to_string();
    let (s, t) = d.as_user("usr_mal", Method::POST, "/v1/access/tokens", Some(json!({ "name": "wide", "rules": [{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "admin": "allow" } }] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let token = t["token"].as_str().unwrap().to_string();
    // Someone's Postgres project (a kind homes keep) and someone's bucket.
    for (kind, r#ref) in [("postgres", "prj_theirs"), ("bucket", "acme-prod")] {
        let place = format!("/v1/workspace/projects/{id}/resources/{kind}/{ref}");
        let home = format!("/v1/workspace/projects/{id}/homes/{kind}/{ref}");
        assert_eq!(d.call(&token, Method::PUT, &place, Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::FORBIDDEN, "{kind}: placed by a token");
        assert_eq!(d.call(&token, Method::PUT, &home, None).await.0, StatusCode::FORBIDDEN, "{kind}: homed by a token");
        assert_eq!(d.as_user("usr_mal", Method::PUT, &place, Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::FORBIDDEN, "{kind}: placed by the session");
        assert_eq!(d.as_user("usr_mal", Method::PUT, &home, None).await.0, StatusCode::FORBIDDEN, "{kind}: homed by the session");
    }
    let kind = roll_workspace::Kind::Postgres;
    assert_eq!(d.workspace.home_of(kind, "prj_theirs").unwrap(), None);
    let mine = d.workspace.get(roll_workspace::Scope::All, &id).unwrap();
    assert!(mine.resources.is_empty() && !d.workspace.trusts(&mine, kind, "prj_theirs"));
    // The operator homes a Postgres project there (it was made through it, say): then it moves on
    // that canvas, and still nowhere else.
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/projects/{id}/homes/postgres/prj_theirs"), None).await.0, StatusCode::OK);
    assert_eq!(d.as_user("usr_mal", Method::PUT, &format!("/v1/workspace/projects/{id}/resources/postgres/prj_theirs"), Some(json!({ "x": 1, "y": 1 }))).await.0, StatusCode::OK);
    // A bucket's name can be made again by someone else: it gets no home at all.
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/projects/{id}/homes/bucket/acme-prod"), None).await.0, StatusCode::BAD_REQUEST);
    // Taking something off her own canvas is hers to do, whoever put it there.
    let place = format!("/v1/workspace/projects/{id}/resources/bucket/acme-prod");
    assert_eq!(d.call(OPERATOR, Method::PUT, &place, Some(json!({ "x": 0, "y": 0 }))).await.0, StatusCode::OK);
    assert_eq!(d.as_user("usr_mal", Method::DELETE, &place, None).await.0, StatusCode::NO_CONTENT);
}

/// Agents' activity by tool and connection (each person sees only theirs), and an agent's feedback
/// kept for the operator, marked as a model's words and capped.
#[tokio::test]
async fn an_agents_activity_and_feedback_reach_the_operator() {
    {
        // Agent activity (`GET /v1/access/activity`): an operator sees every connection's MCP calls by
        // tool, connection and day, refused ones counted as such; a person sees only their own.
        let d = Daemon::new(50);
        let (token, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        assert_eq!(d.via_mcp(&token, Method::GET, "/v1/projects").await, StatusCode::OK);
        assert_eq!(d.via_mcp(&token, Method::DELETE, "/v1/projects/pa").await, StatusCode::FORBIDDEN);
        // Audit rows are written after their requests answer: wait until every list has both.
        let seen = d.audit_until("/v1/access/activity", |v| v["calls"] == 2 && v["tools"][0]["calls"] == 2 && v["connections"][0]["calls"] == 2).await;
        let tool = &seen["tools"][0];
        assert_eq!((tool["tool"].as_str(), tool["calls"].as_i64(), tool["denied"].as_i64()), (Some("test_tool"), Some(2), Some(1)), "{seen}");
        assert_eq!((seen["connections"][0]["grant"].as_str(), seen["days"].as_array().map(Vec::len)), (Some(grant.as_str()), Some(1)), "{seen}");
        d.people.add("usr_ada", "ada");
        let (s, theirs) = d.as_user("usr_ada", Method::GET, "/v1/access/activity", None).await;
        assert_eq!((s, theirs["calls"].as_i64()), (StatusCode::OK, Some(0)), "the operator's token isn't theirs: {theirs}");
        assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/activity?days=31", None).await.0, StatusCode::BAD_REQUEST);
        assert!(tool["p50_ms"].is_i64() && tool["p95_ms"].as_i64() >= tool["p50_ms"].as_i64(), "{tool}");
        // A tool whose server errors jump is found (once its alert is claimed, not again for hours).
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        for (i, status) in std::iter::repeat_n(502, 12).chain([200, 200]).enumerate() {
            d.access.store.audit(&roll_access::store::AuditEvent {
                id: format!("aud_flaky{i}"),
                at: now - 1000,
                grant_id: Some(grant.clone()),
                grant_name: Some("agent".into()),
                source: "mcp".into(),
                tool: Some("flaky_tool".into()),
                method: "GET".into(),
                route: "/v1/projects".into(),
                product: Some("postgres".into()),
                action: Some("read".into()),
                resource: None,
                decision: "allow".into(),
                approval: None,
                status,
                args: None,
                ip: None,
                duration_ms: 5,
                client: None,
                user: None,
                connection: None,
                rule: None,
                outcome: None,
            });
        }
        let jumps = d.access.store.failure_jumps(now, &|_| false).unwrap();
        assert_eq!((jumps.len(), jumps[0]["tool"].as_str(), jumps[0]["failed"].as_i64()), (1, Some("flaky_tool"), Some(12)), "{jumps:?}");
        // Alerted once (kept for the operator's feed), not again within six hours.
        assert_eq!(d.access.activity_alerts().await.unwrap(), 1);
        assert_eq!(d.access.activity_alerts().await.unwrap(), 0, "once in the interval");
        let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
        assert_eq!((feed["events"][0]["kind"].as_str(), feed["events"][0]["tool"].as_str(), feed["next"].as_i64()), (Some("tool_failing"), Some("flaky_tool"), Some(1)), "{feed}");
        let (_, theirs) = d.as_user("usr_ada", Method::GET, "/v1/access/alerts?after=0", None).await;
        assert_eq!(theirs["events"].as_array().map(Vec::len), Some(0), "not about their tokens: {theirs}");
        let (_, head) = d.as_user("usr_ada", Method::GET, "/v1/access/alerts?latest=1", None).await;
        assert_eq!(head["next"], 0, "their own newest, which says nothing of others' alerts: {head}");
    }
    {
        // An agent's feedback (`access_send_feedback`): kept on the alert feed for the operator, marked as
        // a model's words (lockdown withholds them), and capped at 20 an hour per connection.
        let d = Daemon::new(50);
        let (token, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
        let note = json!({ "task": "list the projects", "actual": "postgres_list_projects answered 502", "expected": "the project list", "tool": "postgres_list_projects" });
        let (s, kept) = d.call(&token, Method::POST, "/v1/access/feedback", Some(note.clone())).await;
        assert_eq!((s, kept["kept"].as_bool()), (StatusCode::OK, Some(true)), "{kept}");
        let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
        let e = &feed["events"][0];
        assert_eq!((e["kind"].as_str(), e["grant"].as_str(), e["title"].as_str(), e["outside"].as_bool()), (Some("agent_feedback"), Some(grant.as_str()), Some("list the projects"), Some(true)), "{feed}");
        for _ in 0..19 {
            assert_eq!(d.call(&token, Method::POST, "/v1/access/feedback", Some(note.clone())).await.0, StatusCode::OK);
        }
        assert_eq!(d.call(&token, Method::POST, "/v1/access/feedback", Some(note)).await.0, StatusCode::TOO_MANY_REQUESTS, "20 an hour");
        assert_eq!(d.call(&token, Method::POST, "/v1/access/feedback", Some(json!({ "task": "", "actual": "x" }))).await.0, StatusCode::BAD_REQUEST);
    }
}

/// ES|QL's route names no index of its cluster (`filters_index`): a token whose read there is
/// `ask` and limited to some indices, approved once, reaches those indices for that request; it
/// can't be approved for good, which would remember a rule for every index of the cluster.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_ask_reaches_its_indices_on_a_route_naming_none() {
    let d = Daemon::new(50);
    let (token, _) = d.token(json!([{ "product": "search", "resources": [{ "id": "cl_1", "index": "tenant-a-*" }], "actions": { "read": "ask" } }]), json!({})).await;
    let path = "/v1/search/clusters/cl_1/esql";
    let (s, out) = d.call(&token, Method::POST, path, Some(json!({ "query": "FROM tenant-a-1" }))).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
    let id = out["approval"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), Some(json!({ "remember": "1h" }))).await.0, StatusCode::BAD_REQUEST, "never remembered");
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
    let (s, out) = d.send(&token, Method::POST, path, Some(json!({ "query": "FROM tenant-a-1" })), &[("x-roll-approval", &id)]).await;
    assert_eq!((s, &out["index_scope"]), (StatusCode::OK, &json!(["tenant-a-*"])), "{out}");
}

/// A credential a route reads or writes once as the caller (search's admin password rotated into a
/// secret, a domain's Cloudflare token) is asked for at the gate by its folder, not refused with
/// nothing to approve.
#[tokio::test]
async fn a_credential_read_as_the_caller_is_asked_for() {
    {
        // A secret a route writes once as the caller (search's admin password rotated into one) is asked
        // for at the gate: roll secrets treats `ask` as no inside, so before #1113 an `ask` grant was
        // refused with nothing to approve. The approval names the secret even when the route's own action
        // asks too (an approval of "admin on the cluster" never hands the secret over). Approved, the
        // grant handed over allows exactly that folder in that environment; one that allows it needs no
        // approval, one with no rule for it is refused, and a pattern for an environment names nothing.
        let d = Daemon::new(50);
        let project = d.workspace.create("", "shop", "", None).unwrap().id;
        let body = |env: &str| json!({ "secret": { "project": project, "environment": env, "path": "/ai", "key": "ADMIN_PASSWORD" } });
        let path = "/v1/search/clusters/cl_home/password";
        let search = |effect: &str| json!({ "product": "search", "resources": "*", "actions": { "admin": effect, "reveal": "allow" } });
        let write_asks = json!({ "product": "secrets", "resources": [{ "project": project }], "actions": { "write": "ask" } });
        let asked = |token: String| {
            let (d, body) = (&d, body("production"));
            async move {
                let (s, out) = d.call(&token, Method::POST, path, Some(body)).await;
                assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
                let id = out["approval"].as_str().unwrap().to_string();
                let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
                assert_eq!((asked["product"].as_str(), asked["action"].as_str(), asked["environment"].as_str()), (Some("secrets"), Some("write"), Some("production")), "{asked}");
                id
            }
        };
        // The route's own action asks too: the approval names the secret, and the route's own action
        // beside it; remembered, both are, so the next call asks about neither.
        let (tie, tie_grant) = d.token(json!([search("ask"), write_asks]), json!({})).await;
        let tie_id = asked(tie.clone()).await;
        let (_, card) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{tie_id}"), None).await;
        let summary = card["summary"].as_str().unwrap_or_default();
        assert!(summary.starts_with("write secrets ") && summary.contains("in production:/ai") && summary.contains(", and admin search"), "{card}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{tie_id}/approve"), Some(json!({ "remember": "1h" }))).await.0, StatusCode::OK);
        assert_eq!(d.send(&tie, Method::POST, path, Some(body("production")), &[("x-roll-approval", &tie_id)]).await.0, StatusCode::OK);
        let (s, seen) = d.call(&tie, Method::POST, path, Some(body("production"))).await;
        assert_eq!((s, seen["here"].as_bool()), (StatusCode::OK, Some(true)), "both remembered: {seen}");
        // Another folder while the hour lasts: the route's admin is allowed (by that hour), only the
        // secret asks, and remembering it for 30 days keeps the admin to its hour: what a later
        // approval remembers is what it asked, never more.
        let mut db = body("production");
        db["secret"]["path"] = json!("/db");
        let (s, out) = d.call(&tie, Method::POST, path, Some(db)).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let db_id = out["approval"].as_str().unwrap().to_string();
        let (_, card) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{db_id}"), None).await;
        assert!(card.get("also").is_none() && !card["summary"].as_str().unwrap_or_default().contains("admin"), "{card}");
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{db_id}/approve"), Some(json!({ "remember": "30d" }))).await.0, StatusCode::OK);
        let (_, g) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{tie_grant}"), None).await;
        let hour = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 2 * 3_600_000;
        let admin_until: Vec<i64> = g["temporary"].as_array().unwrap().iter().filter(|t| t["rule"]["product"] == "search").filter_map(|t| t["until"].as_i64()).collect();
        assert!(!admin_until.is_empty() && admin_until.iter().all(|u| *u < hour), "the admin keeps its hour: {g}");
        assert_eq!(g["rules"], json!([search("ask"), write_asks]), "nothing permanent: {g}");
        let (asks, _) = d.token(json!([search("allow"), write_asks]), json!({})).await;
        let id = asked(asks.clone()).await;
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), Some(json!({ "remember": "1h" }))).await.0, StatusCode::OK);
        let (s, seen) = d.send(&asks, Method::POST, path, Some(body("production")), &[("x-roll-approval", &id)]).await;
        assert_eq!(s, StatusCode::OK, "{seen}");
        assert_eq!(seen, json!({ "here": true, "read": true, "below": true, "elsewhere": false, "staging": false, "other": false }));
        // Approved once (nothing remembered): the rule handed to the product reaches the written key,
        // never another key of the folder.
        let (once, _) = d.token(json!([search("allow"), write_asks]), json!({})).await;
        let id = asked(once.clone()).await;
        assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
        let (s, seen) = d.send(&once, Method::POST, path, Some(body("production")), &[("x-roll-approval", &id)]).await;
        assert_eq!((s, seen["here"].as_bool(), seen["other"].as_bool()), (StatusCode::OK, Some(true), Some(false)), "{seen}");
        // Remembered, it allows that folder again with no approval (and reading it, which the product
        // does), and nothing beside it: another folder asks again.
        let (s, seen) = d.call(&asks, Method::POST, path, Some(body("production"))).await;
        assert_eq!((s, seen["read"].as_bool(), seen["elsewhere"].as_bool()), (StatusCode::OK, Some(true), Some(false)), "{seen}");
        let mut root = body("production");
        root["secret"]["path"] = json!("/");
        let (s, out) = d.call(&asks, Method::POST, path, Some(root)).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        // The root folder reaches every folder under it, but the lend names its key: remembered for
        // that key only (`keys`), 8 hours at most at the root. Another key asks again.
        let root_id = out["approval"].as_str().unwrap().to_string();
        let approve = |remember: Option<&str>| {
            let (d, url, body) = (&d, format!("/v1/access/approvals/{root_id}/approve"), remember.map(|r| json!({ "remember": r })));
            async move { d.call(OPERATOR, Method::POST, &url, body).await.0 }
        };
        assert_eq!(approve(Some("1d")).await, StatusCode::BAD_REQUEST);
        assert_eq!(approve(Some("8h")).await, StatusCode::OK);
        let mut again = body("production");
        again["secret"]["path"] = json!("/");
        let (s, out) = d.call(&asks, Method::POST, path, Some(again.clone())).await;
        assert_eq!(s, StatusCode::OK, "the remembered key: {out}");
        again["secret"]["key"] = json!("OTHER_PASSWORD");
        let (s, out) = d.call(&asks, Method::POST, path, Some(again)).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "another key: {out}");
        let (allows, _) = d.token(json!([search("allow"), { "product": "secrets", "resources": [{ "project": project }], "actions": { "write": "allow" } }]), json!({})).await;
        let (s, seen) = d.call(&allows, Method::POST, path, Some(body("production"))).await;
        assert_eq!((s, seen["here"].as_bool()), (StatusCode::OK, Some(true)), "{seen}");
        let (s, out) = d.call(&allows, Method::POST, path, Some(body("prod*"))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{out}");
        let (none, _) = d.token(json!([search("allow")]), json!({})).await;
        let (s, out) = d.call(&none, Method::POST, path, Some(body("production"))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{out}");
    }
    {
        // A domain's Cloudflare token is a `roll://` reference apps reads once as the caller (nothing
        // keeps it): a token whose reveal on its folder is `ask` gets an approval naming that folder, not
        // a 403 with nothing to approve, its card naming the key; at the environment's root it's approved
        // once only.
        let d = Daemon::new(50);
        let project = d.workspace.create("", "shop", "", None).unwrap().id;
        d.workspace.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Service, "svc_web", 0.0, 0.0).unwrap();
        let rules = json!([{ "product": "apps", "resources": "*", "actions": { "write": "allow", "deploy": "allow" } }, { "product": "secrets", "resources": [{ "project": project }], "actions": { "reveal": "ask" } }]);
        let (token, _) = d.token(rules, json!({})).await;
        let path = "/v1/apps/services/svc_web/environments/production/domains/acme.dev/configure";
        let (s, out) = d.call(&token, Method::POST, path, Some(json!({ "cloudflare_token": "roll://production/dns/CF_TOKEN" }))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", out["approval"].as_str().unwrap()), None).await;
        assert_eq!((asked["product"].as_str(), asked["action"].as_str(), asked["environment"].as_str(), asked["scope_path"].as_str()), (Some("secrets"), Some("reveal"), Some("production"), Some("/dns")), "{asked}");
        assert!(asked["summary"].as_str().is_some_and(|s| s.contains("CF_TOKEN in production:/dns")), "the card names the key: {asked}");
        // At the environment's root, remembering it reaches that one key (`keys`), never every
        // production key: 8 hours at most there, and another key asks again.
        let at_root = |key: &str| json!({ "cloudflare_token": format!("roll://production/{key}") });
        let (s, out) = d.call(&token, Method::POST, path, Some(at_root("CF_TOKEN"))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
        let root = out["approval"].as_str().unwrap().to_string();
        let approve = |remember: Option<&str>| {
            let (d, url, body) = (&d, format!("/v1/access/approvals/{root}/approve"), remember.map(|r| json!({ "remember": r })));
            async move { d.call(OPERATOR, Method::POST, &url, body).await.0 }
        };
        assert_eq!(approve(Some("1d")).await, StatusCode::BAD_REQUEST);
        assert_eq!(approve(Some("8h")).await, StatusCode::OK);
        assert_eq!(d.call(&token, Method::POST, path, Some(at_root("CF_TOKEN"))).await.0, StatusCode::OK, "the remembered key");
        let (s, out) = d.call(&token, Method::POST, path, Some(at_root("DB_PASSWORD"))).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "another key: {out}");
    }
}

/// Claude's auto-connect (its connector docs, "Enterprise Managed Auth"): an admin's express setup
/// trusts its organization's issuer for some domains, and Claude signs a member in with its own
/// identity assertion.
#[tokio::test(flavor = "multi_thread")]
async fn claude_signs_a_member_in_with_its_own_assertion() {
    {
        use base64::Engine;
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
        struct Docs(std::collections::HashMap<String, String>);
        impl roll_oidc::Fetch for Docs {
            fn get(&self, url: &str, _limit: usize) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
                self.0.get(url).map(|b| b.clone().into_bytes()).ok_or_else(|| format!("no {url}").into())
            }
        }
        let d = Daemon::new(50);
        d.people.add("usr_alice", "alice");
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let key = |kid: &str| {
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
            let point = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap().public_key().as_ref().to_vec();
            (pkcs8, json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": kid, "x": b64(&point[1..33]), "y": b64(&point[33..]) }] }).to_string())
        };
        let (issuer_key, issuer_jwks) = key("claude-iss");
        let (client_key, client_jwks) = key("claude-client");
        let public = "https://claude.ai/oauth/mcp-oauth-client-metadata";
        let confidential = format!("{public}/confidential_client");
        let docs = Docs(
            [
                (public.to_string(), json!({ "client_id": public, "token_endpoint_auth_method": "none", "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"] }).to_string()),
                (confidential.clone(), json!({ "client_id": confidential, "token_endpoint_auth_method": "private_key_jwt", "jwks_uri": "https://claude.ai/oauth/jwks.json" }).to_string()),
                ("https://claude.ai/oauth/jwks.json".to_string(), client_jwks),
                ("https://identity.anthropic.com/issuers/iss_8f2a/.well-known/openid-configuration".to_string(), json!({ "issuer": "https://identity.anthropic.com/issuers/iss_8f2a", "jwks_uri": "https://identity.anthropic.com/issuers/iss_8f2a/jwks" }).to_string()),
                ("https://identity.anthropic.com/issuers/iss_8f2a/jwks".to_string(), issuer_jwks.clone()),
            ]
            .into_iter()
            .collect(),
        );
        assert!(d.access.oidc_fetch.set(Arc::new(docs)).is_ok());
        let claude = "https://identity.anthropic.com/issuers/iss_8f2a";
        let lookalike = "https://identity.anthropic.com.example/issuers/iss_8f2a";
        let okta = "https://acme.okta.example";
        let slashed = json!({ "idps": [{ "issuer": format!("{claude}/"), "domains": ["acme.test"] }] });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(slashed)).await.0, StatusCode::BAD_REQUEST, "Claude's issuer as its setup shows it");
        let idps = json!({ "idps": [{ "issuer": claude, "domains": ["acme.test"] }, { "issuer": lookalike, "jwks": issuer_jwks, "domains": ["acme.test"] }, { "issuer": okta, "jwks": issuer_jwks, "domains": ["acme.test"] }] });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(idps)).await.0, StatusCode::OK);
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
        // The look-alike is a provider the app names (as an identity provider running Claude's
        // auto-connect would be); Okta, trusted for other apps, isn't.
        let (s, app) = d.call(OPERATOR, Method::POST, "/v1/access/enterprise/apps", Some(json!({ "name": "Claude", "rules": rules, "metadata": [public, confidential], "issuers": [lookalike] }))).await;
        assert_eq!((s, app["metadata"][0].as_str(), app.get("client_secret")), (StatusCode::CREATED, Some(public), None), "{app}");
        let app_id = app["client_id"].as_str().unwrap().to_string();
        assert!(app_id.starts_with("ent_"), "roll's own id, never the client's URL: {app}");
        let (s, _) = d.call(OPERATOR, Method::POST, "/v1/access/enterprise/apps", Some(json!({ "name": "Again", "rules": rules, "metadata": [confidential] }))).await;
        assert_eq!(s, StatusCode::CONFLICT, "one app per client");
        let (s, _) = d.call(OPERATOR, Method::POST, &format!("/v1/access/enterprise/apps/{app_id}/rotate"), Some(json!({}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "roll holds no credential of it");

        let api = d.access.config.api_url.trim_end_matches('/').to_string();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let sign = |pkcs8: &[u8], kid: &str, typ: Option<&str>, claims: Value| {
            let mut h = roll_crypto::jwt::Header::new(roll_crypto::jwt::Algorithm::ES256);
            h.kid = Some(kid.into());
            h.typ = typ.map(String::from);
            roll_crypto::jwt::encode(&h, &claims, &roll_crypto::jwt::EncodingKey::from_ec_der(pkcs8)).unwrap()
        };
        // As Claude signs it: no email_verified, `sub` opaque, a minute's life.
        let claims = |iss: &str, client: &str, jti: &str| json!({ "iss": iss, "sub": "opaque-7", "email": "alice@acme.test", "aud": [api], "client_id": client, "iat": now, "nbf": now - 15, "exp": now + 45, "jti": jti });
        let signed = |c: Value| sign(issuer_key.as_ref(), "claude-iss", Some("oauth-id-jag+jwt"), c);
        let assertion = |iss: &str, client: &str, jti: &str| signed(claims(iss, client, jti));
        let mcp = format!("{api}/v1/mcp");
        let grant = "urn:ietf:params:oauth:grant-type:jwt-bearer";
        let (s, got) = d.form("/v1/access/oauth/token", &[("grant_type", grant), ("assertion", &assertion(claude, public, "c1")), ("client_id", public), ("resource", &mcp)]).await;
        assert_eq!((s, got.get("refresh_token")), (StatusCode::OK, None), "{got}");
        let token = got["access_token"].as_str().unwrap().to_string();
        assert_eq!(d.via_mcp(&token, Method::GET, "/v1/workspace/projects").await, StatusCode::OK);
        assert_eq!(d.call(&token, Method::GET, "/v1/workspace/projects", None).await.0, StatusCode::UNAUTHORIZED, "the request's resource: roll's MCP server only");
        // The confidential client signs its own assertion with its document's key.
        let client_assertion = |jti: &str| sign(client_key.as_ref(), "claude-client", None, json!({ "iss": confidential, "sub": confidential, "aud": format!("{api}/v1/access/oauth/token"), "iat": now, "exp": now + 60, "jti": jti }));
        let conf = |id_jag: String, client: Option<String>| {
            let (d, confidential) = (&d, confidential.clone());
            async move {
                let mut f = vec![("grant_type", grant.to_string()), ("assertion", id_jag), ("client_id", confidential)];
                if let Some(c) = client {
                    f.push(("client_assertion_type", "urn:ietf:params:oauth:client-assertion-type:jwt-bearer".into()));
                    f.push(("client_assertion", c));
                }
                let f: Vec<(&str, &str)> = f.iter().map(|(k, v)| (*k, v.as_str())).collect();
                d.form("/v1/access/oauth/token", &f).await
            }
        };
        let (s, got) = conf(assertion(claude, &confidential, "c2"), Some(client_assertion("k1"))).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        // Refusals: the confidential client's id with no assertion of its own; an assertion for the
        // other client; a look-alike of Claude's issuer, which needs email_verified like any provider.
        assert_eq!(conf(assertion(claude, &confidential, "c3"), None).await.1["error"], "invalid_client");
        let other = d.form("/v1/access/oauth/token", &[("grant_type", grant), ("assertion", &assertion(claude, &confidential, "c4")), ("client_id", public)]).await;
        assert_eq!(other.1["error"], "invalid_grant", "{other:?}");
        let look = d.form("/v1/access/oauth/token", &[("grant_type", grant), ("assertion", &assertion(lookalike, public, "c5")), ("client_id", public)]).await;
        assert_eq!(look.1["error"], "access_denied", "{look:?}");
        let public_with = |a: String| {
            let d = &d;
            async move { d.form("/v1/access/oauth/token", &[("grant_type", grant), ("assertion", &a), ("client_id", public)]).await.1["error"].clone() }
        };
        assert_eq!(public_with(assertion(okta, public, "c6")).await, "invalid_grant", "a provider the app doesn't name");
        assert_eq!(public_with(assertion(claude, public, "c1")).await, "invalid_grant", "a replay");
        let mut long = claims(claude, public, "c7");
        long["exp"] = json!(now + 3600);
        assert_eq!(public_with(signed(long)).await, "invalid_grant", "a bearer's assertion lives minutes");
        let mut outside = claims(claude, public, "c8");
        outside["email"] = json!("alice@elsewhere.test");
        assert_eq!(public_with(signed(outside)).await, "access_denied", "the operator's domains bound Claude's issuer too");
    }
    {
        // Claude's express admin setup (its connector docs, "Support express admin setup"): an admin
        // approves `ema_issuer:manage` for Claude's client with the email domains its issuer vouches
        // for, Claude trades the code for a short token (no refresh token) and sends its organization's
        // issuer to `ema_setup_endpoint`. roll then trusts that issuer for those domains and registers
        // Claude. Only roll's admins consent, only for Claude's client and callback; codes and tokens are
        // used once, and an issuer that isn't Claude's is refused without spending the token.
        use base64::Engine;
        use roll_crypto::sha2::Digest;
        let d = Daemon::new(50);
        d.people.add("usr_dee", "dee");
        let client = "https://claude.ai/oauth/mcp-oauth-client-metadata";
        let callback = "https://claude.ai/api/mcp/auth_callback";
        let (_, meta) = d.call("", Method::GET, "/.well-known/oauth-authorization-server", None).await;
        assert!(meta["scopes_supported"].as_array().unwrap().iter().any(|s| s == "ema_issuer:manage"), "{meta}");
        let verifier = "v".repeat(50);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(roll_crypto::sha2::Sha256::digest(verifier.as_bytes()));
        let api = d.access.config.api_url.trim_end_matches('/').to_string();
        let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
        let consent = |redirect: &str| json!({ "client_id": client, "redirect_uri": redirect, "code_challenge": challenge, "state": "s1", "resource": format!("{api}/v1/mcp"), "ema_domains": ["acme.test"], "rules": rules });
        assert_eq!(d.as_user("usr_dee", Method::POST, "/v1/access/oauth/authorize", Some(consent(callback))).await.0, StatusCode::FORBIDDEN, "an admin's consent only");
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent("https://evil.example/cb"))).await.0, StatusCode::BAD_REQUEST, "Claude's callback only");
        let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(consent(callback))).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        let back = url::Url::parse(out["redirect"].as_str().unwrap()).unwrap();
        let q: std::collections::HashMap<String, String> = back.query_pairs().into_owned().collect();
        assert_eq!((q["state"].as_str(), q["iss"].as_str()), ("s1", api.as_str()), "RFC 9207's iss: {back}");
        let exchange = |code: String| {
            let (d, verifier) = (&d, verifier.clone());
            async move { d.form("/v1/access/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", callback), ("code_verifier", &verifier), ("client_id", client)]).await }
        };
        let (s, got) = exchange(q["code"].clone()).await;
        assert_eq!((s, got["scope"].as_str(), got.get("refresh_token")), (StatusCode::OK, Some("ema_issuer:manage"), None), "{got}");
        assert_eq!(exchange(q["code"].clone()).await.1["error"], "invalid_grant", "a code is used once");
        let endpoint = got["ema_setup_endpoint"].as_str().unwrap().to_string();
        let path = endpoint.strip_prefix(&api).unwrap().to_string();
        let token = got["access_token"].as_str().unwrap().to_string();
        let put = |issuer: &str| {
            let (d, path, token) = (&d, path.clone(), token.clone());
            let body = json!({ "ema_issuer": issuer });
            async move { d.call(&token, Method::PUT, &path, Some(body)).await }
        };
        assert_eq!(put("https://login.example/issuers/x").await.1["error"], "invalid_request", "a Claude issuer only");
        let claude = "https://identity.anthropic.com/issuers/iss_8f2a";
        assert_eq!(put(claude).await.0, StatusCode::OK);
        assert_eq!(put(claude).await.1["error"], "invalid_token", "a token is used once");
        let (_, e) = d.call(OPERATOR, Method::GET, "/v1/access/enterprise", None).await;
        let idp = e["idps"].as_array().unwrap().iter().find(|i| i["issuer"] == claude).unwrap_or_else(|| panic!("{e}"));
        assert_eq!((idp["domains"].clone(), idp["express"].clone()), (json!(["acme.test"]), json!(true)), "{e}");
        assert!(e["apps"].as_array().unwrap().iter().any(|a| a["metadata"][0] == client && a["rules"] == rules), "Claude registered: {e}");
        // A mail service anyone can sign up at is never a domain it vouches for.
        let mut public = consent(callback);
        public["ema_domains"] = json!(["gmail.com"]);
        assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(public)).await.0, StatusCode::BAD_REQUEST);
        // A provider the operator set up by hand stays; a second setup replaces the first's issuer and
        // gives the existing Claude app the new consent's rules.
        let mut idps = e["idps"].as_array().unwrap().clone();
        idps.push(json!({ "issuer": "https://acme.okta.example", "jwks": json!({ "keys": [{ "kty": "EC", "crv": "P-256", "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU", "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0" }] }).to_string(), "domains": ["acme.test"] }));
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": idps }))).await.0, StatusCode::OK);
        let wider = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]);
        let mut again = consent(callback);
        again["rules"] = wider.clone();
        let (_, out) = d.call(OPERATOR, Method::POST, "/v1/access/oauth/authorize", Some(again)).await;
        let back = url::Url::parse(out["redirect"].as_str().unwrap_or_else(|| panic!("{out}"))).unwrap();
        let code = back.query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned();
        let (_, got) = exchange(code).await;
        let second = "https://identity.anthropic.com/issuers/iss_91c0";
        let (s, _) = d.call(got["access_token"].as_str().unwrap(), Method::PUT, &path, Some(json!({ "ema_issuer": second }))).await;
        assert_eq!(s, StatusCode::OK);
        let (_, e) = d.call(OPERATOR, Method::GET, "/v1/access/enterprise", None).await;
        let issuers: Vec<&str> = e["idps"].as_array().unwrap().iter().filter_map(|i| i["issuer"].as_str()).collect();
        assert_eq!(issuers, ["https://acme.okta.example", second], "{e}");
        let claudes: Vec<&Value> = e["apps"].as_array().unwrap().iter().filter(|a| a["metadata"][0] == client).collect();
        assert_eq!((claudes.len(), claudes[0]["rules"].clone()), (1, wider), "{e}");
    }
}

/// A second index inside one request (a judgment list beside the evaluated index) is decided as the
/// route's own resource is, the index changed: only where the token's rules allow it outright, and
/// a person's token is held within their session as well.
#[tokio::test]
async fn a_second_index_is_reached_only_where_the_rules_allow_it() {
    let d = Daemon::new(50);
    let list = |rules: Value| {
        let d = &d;
        async move {
            let (t, _) = d.token(rules, json!({})).await;
            let (s, v) = d.call(&t, Method::POST, "/v1/search/clusters/cl_1/indices/logs-1/evaluate", Some(json!({}))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            v["list"].as_bool().unwrap()
        }
    };
    let rule = |index: &str| json!([{ "product": "search", "resources": [{ "id": "cl_1", "index": index }], "actions": { "read": "allow" } }]);
    assert!(!list(rule("logs-*")).await, "the evaluated index's rule doesn't reach the list's");
    assert!(list(rule("logs-*,roll-judgments-*")).await);
    let asks = json!([
        { "product": "search", "resources": [{ "id": "cl_1", "index": "logs-*" }], "actions": { "read": "allow" } },
        { "product": "search", "resources": [{ "id": "cl_1", "index": "roll-judgments-*" }], "actions": { "read": "ask" } },
    ]);
    assert!(!list(asks).await, "an ask asks nobody inside a request");
    // bob owns `cl_bobs`: his token's rule decides where it's narrower, his session where the
    // token's is wider.
    d.people.add("usr_bob", "bob");
    let bobs = |rules: Value| {
        let d = &d;
        async move {
            let (s, made) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "eval", "rules": rules }))).await;
            assert_eq!(s, StatusCode::CREATED, "{made}");
            let t = made["token"].as_str().unwrap().to_string();
            let (s, v) = d.call(&t, Method::POST, "/v1/search/clusters/cl_bobs/indices/logs-1/evaluate", Some(json!({}))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            v["list"].as_bool().unwrap()
        }
    };
    let on_bobs = |index: &str| json!([{ "product": "search", "resources": [{ "id": "cl_bobs", "index": index }], "actions": { "read": "allow" } }]);
    assert!(!bobs(on_bobs("logs-*")).await);
    assert!(bobs(on_bobs("logs-*,roll-judgments-*")).await);
    assert!(bobs(json!([{ "product": "search", "resources": "*", "actions": { "read": "allow" } }])).await);

    // An admin reaches every index but the ones a guardrail keeps from everyone.
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let admins = || async {
        let (s, v) = d.as_user("usr_root", Method::POST, "/v1/search/clusters/cl_1/indices/logs-1/evaluate", Some(json!({}))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["list"].as_bool().unwrap()
    };
    assert!(admins().await);
    let never = |index: &str| json!({ "never": [{ "product": "search", "resources": [{ "id": "cl_1", "index": index }], "actions": ["read"] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("other-*"))).await.0, StatusCode::OK);
    assert!(admins().await);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("roll-judgments-*"))).await.0, StatusCode::OK);
    assert!(!admins().await);
}

/// The policy's guardrails (`never`) refuse what they name for everyone, whatever their token or
/// role allows: a token, an admin signed in, an approval given before; an agents-only one only an
/// agent's call. `/check` says so, and only the operator's own token passes, and takes one away.
#[tokio::test(flavor = "multi_thread")]
async fn a_guardrail_refuses_everyone_but_the_operators_token() {
    let d = Daemon::new(50);
    let (token, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    let (asker, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    // An approval given before the guardrail.
    let (s, out) = d.call(&asker, Method::DELETE, "/v1/projects/prod-db", None).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
    let approval = out["approval"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{approval}/approve"), None).await.0, StatusCode::OK);

    let never = json!([{ "product": "postgres", "resources": [{ "id": "prod-db" }], "actions": ["delete"], "reason": "production databases are deleted by hand" }]);
    let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [{ "product": "postgres", "actions": ["delete"], "paths": ["//"] }] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a guardrail is held to a rule's checks: {e}");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);

    let refused = |(s, out): (StatusCode, Value)| {
        assert_eq!((s, out["code"].as_str(), out["guardrail"]["index"].as_u64()), (StatusCode::FORBIDDEN, Some("policy_never"), Some(0)), "{out}");
    };
    refused(d.call(&token, Method::DELETE, "/v1/projects/prod-db", None).await);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK, "another database");
    refused(d.send(&asker, Method::DELETE, "/v1/projects/prod-db", None, &[("x-roll-approval", &approval)]).await);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    refused(d.as_user("usr_root", Method::DELETE, "/v1/projects/prod-db", None).await);
    // A product's pre-check for acting on someone's behalf (`acting_may`) is held the same way,
    // the grant and an admin alike, so a guardrail can't leave work half done.
    assert!(!d.access.acting_may(&grant, false, "DELETE", "/v1/projects/prod-db", None).await && !d.access.acting_may("usr_root", false, "DELETE", "/v1/projects/prod-db", None).await);
    assert!(d.access.acting_may(&grant, false, "DELETE", "/v1/projects/pa", None).await, "another database");
    let log = d.audit_until("/v1/access/audit?decision=deny", |l| l.to_string().matches("\"never\"").count() >= 3).await;
    let row = log.as_array().unwrap().iter().find(|r| r["grant_id"] == grant.as_str()).unwrap();
    assert_eq!((row["rule"]["kind"].as_str(), row["rule"]["index"].as_u64(), row["rule"]["allowed_by"]["kind"].as_str()), (Some("never"), Some(0), Some("rule")), "{row}");

    // `/check` answers it, naming the entry.
    let (_, c) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "DELETE", "path": "/v1/projects/prod-db", "token": grant }))).await;
    assert_eq!((c["decision"].as_str(), c["guardrail"]["index"].as_u64()), (Some("deny"), Some(0)), "{c}");
    // Who can: only the operator's token, and the answer names the entry.
    let (_, r) = d.call(OPERATOR, Method::GET, "/v1/access/reach?product=postgres&resource=prod-db&action=delete", None).await;
    assert_eq!((ids(&r["lines"]), r["never"]["index"].as_u64()), (vec!["operator"], Some(0)), "{r}");

    // An admin adds guardrails but never takes one away; the operator's token does.
    let both = json!([never[0], { "product": "postgres", "actions": ["read"], "agents_only": true }]);
    assert_eq!(d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({ "never": both }))).await.0, StatusCode::OK);
    let (s, e) = d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({ "never": [] }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");

    // Agents only: the token's MCP call is refused, its own API call isn't.
    let (s, out) = d.via_mcp_body(&token, Method::GET, "/v1/projects").await;
    assert_eq!((s, out["guardrail"]["index"].as_u64()), (StatusCode::FORBIDDEN, Some(1)), "{out}");
    assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);

    // The operator's own token is break-glass.
    assert_eq!(d.call(OPERATOR, Method::DELETE, "/v1/projects/prod-db", None).await.0, StatusCode::OK);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/prod-db", None).await.0, StatusCode::OK);
}

/// A rule no request can meet is refused where it's written, in a token and in the policy, saying
/// what to write instead; one saved before stays, holds up no other change, and the checkup names
/// it. A guardrail saved on `pv-12` holds in every preview: a request says only that it's about one.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_matches_nothing_is_refused_when_its_written() {
    let d = Daemon::with_resolvers(0, |_| {}, |r| r.environment_fn("secrets", |_, env: &str| env.starts_with("pv-").then(|| "preview".to_string())));
    let previews = json!([{ "product": "secrets", "resources": "*", "environments": ["pv-12"], "actions": { "reveal": "allow" } }]);
    let (s, e) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "previews", "rules": previews }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("stands for all of them"), "{e}");
    for never in [json!({ "product": "secrets", "actions": ["delete"], "environments": ["pv-*"] }), json!({ "product": "postgres", "actions": ["delete"], "environments": ["production"] })] {
        let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [never] }))).await;
        assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().starts_with("never[0]: "), "{e}");
    }

    // Saved before roll looked.
    let new = roll_access::store::NewGrant { name: "old".into(), rules: serde_json::from_value(previews.clone()).unwrap(), ..Default::default() };
    let old = d.access.store.create(&new, roll_auth::GrantKind::Token, "operator", None, None).unwrap().0.id;
    let never = json!([{ "product": "postgres", "actions": ["delete"], "environments": ["production"] }]);
    d.access.store.set_setting("policy", &json!({ "never": never })).unwrap();
    // An edit that keeps it goes through; a second one like it doesn't.
    let one_more = json!([previews[0], { "product": "secrets", "resources": "*", "actions": { "read": "allow" } }]);
    let (s, e) = d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{old}"), Some(json!({ "rules": one_more }))).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never, "max_days": 90 }))).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let more = json!([never[0], { "product": "redis", "actions": ["delete"], "environments": ["production"] }]);
    let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": more }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().starts_with("never[1]: "), "{e}");

    let (_, c) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    let found = c["tokens"].as_array().unwrap().iter().find(|t| t["grant"]["id"] == old.as_str()).unwrap();
    assert!(found["findings"].as_array().unwrap().iter().any(|f| f["kind"] == "matches_nothing" && f["fix"] == "edit"), "{c}");
    assert_eq!((c["policy"].as_array().unwrap().len(), c["policy"][0]["list"].as_str(), c["policy"][0]["index"].as_u64()), (1, Some("never"), Some(0)), "{c}");

    d.access.store.set_setting("policy", &json!({ "never": [{ "product": "secrets", "actions": ["admin"], "environments": ["pv-12"] }] })).unwrap();
    d.access.policy().unwrap();
    for (env, refused) in [("pv-7", true), ("staging", false)] {
        let ask = json!({ "method": "DELETE", "path": format!("/v1/secrets/projects/sp_a/environments/{env}/secrets/API_KEY/hosts"), "rules": [{ "product": "secrets", "resources": "*", "actions": { "admin": "allow" } }] });
        let (_, c) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(ask)).await;
        assert_eq!(c.to_string().contains("so this guardrail holds in every preview"), refused, "{env}: {c}");
    }
}

/// A guardrail that names a project holds while roll can't read which project something is in: what
/// it would refuse is a 503 for a token and an admin alike (never the entry's refusal: nobody knows
/// it's that project's), a list leaves the item out, and what it isn't about goes on.
#[tokio::test]
async fn a_guardrail_on_a_project_holds_while_the_project_cant_be_read() {
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let away = down.clone();
    let d = Daemon::with_resolvers(50, |_| {}, move |r| r.workspace = r.workspace.take().map(|w| Arc::new(Away(w, away)) as Arc<dyn Resolver>));
    let shop = d.workspace.create("", "shop", "", None).unwrap();
    d.workspace.place(roll_workspace::Scope::All, &shop.id, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    let (token, grant) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow" } }]), json!({})).await;
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let never = |action: &str| json!({ "never": [{ "product": "postgres", "resources": [{ "project": shop.id }], "actions": [action] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("delete"))).await.0, StatusCode::OK);
    let (pa, pb) = ("/v1/projects/pa", "/v1/projects/pb");
    for db in [pa, pb] {
        let want = if db == pa { StatusCode::FORBIDDEN } else { StatusCode::OK };
        assert_eq!((d.call(&token, Method::DELETE, db, None).await.0, d.as_user("usr_root", Method::DELETE, db, None).await.0), (want, want), "{db}");
    }

    down.store(true, std::sync::atomic::Ordering::SeqCst);
    for (who, (s, out)) in [("token", d.call(&token, Method::DELETE, pa, None).await), ("admin", d.as_user("usr_root", Method::DELETE, pa, None).await)] {
        assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{who}: {out}");
        assert!(out["guardrail"].is_null() && !out.to_string().contains(&shop.id), "{who}: {out}");
    }
    assert_eq!(d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "DELETE", "path": pa, "token": grant }))).await.0, StatusCode::SERVICE_UNAVAILABLE);
    // Not a delete, or nothing of a project's: the entry isn't about it.
    assert_eq!(d.call(&token, Method::POST, "/v1/endpoints/ep_pa/query", None).await.0, StatusCode::OK);
    let listed = d.call(&token, Method::GET, "/v1/projects", None).await.1;
    assert_eq!(ids(&listed), ["pa", "pb"], "{listed}");
    // One about reading keeps from a list what might be the project's.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("read"))).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await, (StatusCode::OK, json!([])));
    down.store(false, std::sync::atomic::Ordering::SeqCst);
    let listed = d.call(&token, Method::GET, "/v1/projects", None).await.1;
    assert_eq!(ids(&listed), ["pb"], "{listed}");
}

/// Something at home in a project counts for a guardrail on it whether or not a card shows it there,
/// and for nothing that allows: a token for the project reaches it once its card is there. While the
/// home can't be read the guardrail holds, and what it isn't about goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_guardrail_on_a_project_holds_what_is_at_home_there_without_a_card() {
    let d = Daemon::new(50);
    let shop = d.workspace.create("", "shop", "", None).unwrap().id;
    d.workspace.set_home(&roll_workspace::Actor::operator(), &shop, roll_workspace::Kind::Postgres, "pa", false).unwrap();
    let may = |resources: Value| json!([{ "product": "postgres", "resources": resources, "actions": { "read": "allow", "write": "allow", "delete": "allow" } }]);
    let (token, grant) = d.token(may(json!("*")), json!({})).await;
    let (shops, _) = d.token(may(json!([{ "project": shop }])), json!({})).await;
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let (pa, pb, query) = ("/v1/projects/pa", "/v1/projects/pb", "/v1/endpoints/ep_pa/query");
    let never = |action: &str| json!({ "never": [{ "product": "postgres", "resources": [{ "project": shop }], "actions": [action] }] });

    // Tried out before any guardrail names a project.
    assert_eq!(d.call(&token, Method::DELETE, pa, None).await.0, StatusCode::OK);
    d.audit_until("/v1/access/audit?action=delete", |l| l.as_array().is_some_and(|l| !l.is_empty())).await;
    let (_, tried) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(json!({ "policy": never("delete"), "days": 1 }))).await;
    assert_eq!((&tried["rows"][0]["grant"], &tried["rows"][0]["would_be"]), (&json!(grant), &json!("deny")), "{tried}");

    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("delete"))).await.0, StatusCode::OK);
    for (who, (s, out)) in [("token", d.call(&token, Method::DELETE, pa, None).await), ("admin", d.as_user("usr_root", Method::DELETE, pa, None).await)] {
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{who}: {out}");
    }
    assert_eq!(d.call(&token, Method::DELETE, pb, None).await.0, StatusCode::OK);
    // The guardrail knows it's at home there, and the project's token still doesn't reach it.
    assert_eq!(d.call(&shops, Method::POST, query, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(&shops, Method::GET, "/v1/projects", None).await, (StatusCode::OK, json!([])));

    let homes = |from: &str, to: &str| test_db(d._dir.path().join("workspace.db"), "workspace").write(|c| c.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ())).unwrap();
    homes("homes", "homes_away");
    for (who, (s, out)) in [("token", d.call(&token, Method::DELETE, pa, None).await), ("admin", d.as_user("usr_root", Method::DELETE, pa, None).await)] {
        assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{who}: {out}");
    }
    assert_eq!(d.call(&token, Method::POST, query, None).await.0, StatusCode::OK, "not a delete");
    assert_eq!(d.call(&shops, Method::POST, query, None).await.0, StatusCode::FORBIDDEN, "refused for certain, whatever its home is");
    homes("homes_away", "homes");

    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("read"))).await.0, StatusCode::OK);
    let listed = d.call(&token, Method::GET, "/v1/projects", None).await.1;
    assert_eq!(ids(&listed), ["pb"], "{listed}");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never("delete"))).await.0, StatusCode::OK);
    d.workspace.place(roll_workspace::Scope::All, &shop, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    assert_eq!(d.call(&shops, Method::POST, query, None).await.0, StatusCode::OK, "its card is there now");
}

/// A guardrail holds while roll can't look up what a path names (an endpoint's database): one that
/// names a project, and one that names the database itself. What's known to be somewhere else goes
/// on: a person's database is at home in one project, whatever its canvases say.
#[tokio::test]
async fn a_guardrail_holds_while_nobody_can_say_what_a_path_names() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let (lost, down) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (l, away) = (lost.clone(), down.clone());
    let d = Daemon::with_resolvers(50, |_| {}, move |r| {
        r.workspace = r.workspace.take().map(|w| Arc::new(Away(w, away)) as Arc<dyn Resolver>);
        r.look_fn("endpoint", move |id: &str| if l.load(SeqCst) { Err("the database is down".into()) } else { Ok(id.strip_prefix("ep_").map(str::to_string)) });
    });
    let shop = d.workspace.create("", "shop", "", None).unwrap().id;
    d.workspace.place(roll_workspace::Scope::All, &shop, roll_workspace::Kind::Postgres, "pa", 0.0, 0.0).unwrap();
    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
    let query = "/v1/endpoints/ep_pa/query";
    for named in [json!({ "project": shop }), json!({ "id": "pa" })] {
        let never = json!([{ "product": "postgres", "resources": [named], "actions": ["write"] }]);
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
        assert_eq!(d.call(&token, Method::POST, query, None).await.0, StatusCode::FORBIDDEN, "{named}");
        assert_eq!(d.call(&token, Method::POST, "/v1/endpoints/ep_pb/query", None).await.0, StatusCode::OK, "{named}");
        lost.store(true, SeqCst);
        let (s, out) = d.call(&token, Method::POST, query, None).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{named}: {out}");
        lost.store(false, SeqCst);
    }

    d.people.add("usr_alice", "alice");
    let alices = d.workspace.create("usr_alice", "alices", "", None).unwrap().id;
    d.workspace.set_home(&roll_workspace::Actor::operator(), &alices, roll_workspace::Kind::Postgres, "pb", false).unwrap();
    let never = json!([{ "product": "postgres", "resources": [{ "project": shop }], "actions": ["write"] }]);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    down.store(true, SeqCst);
    assert_eq!(d.as_user("usr_alice", Method::POST, "/v1/endpoints/ep_pb/query", None).await.0, StatusCode::OK, "at home in alices");
}

/// Two of the operator's projects and a guardrail that names the first, about something else than
/// moving and about agents only; a token that may do everything, and roll's admin, whom the policy
/// exempts. Neither takes anything out of `shop`.
struct Shop {
    d: Daemon,
    shop: String,
    blog: String,
    token: String,
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl Shop {
    async fn new(product: &str, resolve: impl FnOnce(&mut Resolvers)) -> Shop {
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let away = down.clone();
        let d = Daemon::with_resolvers(50, |_| {}, move |r| {
            r.workspace = r.workspace.take().map(|w| Arc::new(Away(w, away)) as Arc<dyn Resolver>);
            resolve(r);
        });
        let [shop, blog] = ["shop", "blog"].map(|name| d.workspace.create("", name, "", None).unwrap().id);
        let all = json!({ "read": "allow", "write": "allow", "deploy": "allow", "delete": "allow", "admin": "allow", "reveal": "allow" });
        let (token, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": all }]), json!({})).await;
        d.people.add("usr_root", "root");
        d.people.set_admin("usr_root", true);
        let mut never = json!([{ "product": product, "resources": [{ "project": shop }], "actions": ["delete"], "agents_only": true }]);
        if product == "apps" {
            never[0]["environments"] = json!(["production"]);
        }
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never, "exempt_admins": true }))).await.0, StatusCode::OK);
        Shop { d, shop, blog, token, down }
    }

    fn card(&self, project: &str, id: &str) {
        self.d.workspace.place(roll_workspace::Scope::All, project, roll_workspace::Kind::Postgres, id, 0.0, 0.0).unwrap();
    }

    fn home(&self, project: &str, id: &str) {
        self.d.workspace.set_home(&roll_workspace::Actor::operator(), project, roll_workspace::Kind::Postgres, id, false).unwrap();
    }

    /// What the token and the admin are answered.
    async fn both(&self, method: Method, path: &str, body: Option<Value>) -> [(StatusCode, Value); 2] {
        [self.d.call(&self.token, method.clone(), path, body.clone()).await, self.d.as_user("usr_root", method, path, body).await]
    }

    /// Refused for both, naming the entry; the operator's own token does it.
    async fn stays(&self, method: Method, path: &str, body: Option<Value>) {
        for (s, out) in self.both(method.clone(), path, body.clone()).await {
            assert_eq!((s, out["code"].as_str(), out["guardrail"]["index"].as_u64()), (StatusCode::FORBIDDEN, Some("policy_never"), Some(0)), "{method} {path}: {out}");
            assert!(out["error"].as_str().unwrap().contains("ROLL_ADMIN_TOKEN"), "{out}");
        }
        let (s, out) = self.d.call(OPERATOR, method.clone(), path, body).await;
        assert!(s.is_success(), "the operator's own token, {method} {path}: {s} {out}");
    }

    /// Nothing leaves `shop`: nothing is asked.
    async fn goes(&self, method: Method, path: &str, body: Option<Value>) {
        let (s, out) = self.d.call(&self.token, method.clone(), path, body).await;
        assert!(s.is_success(), "{method} {path}: {s} {out}");
    }
}

/// Taking a card off a guarded project's canvas takes the thing out of the guardrail, unless it's
/// at home elsewhere and was only shown there.
#[tokio::test]
async fn a_card_never_comes_off_the_canvas_of_a_guarded_project() {
    let s = Shop::new("postgres", |_| {}).await;
    let card = |id: &str| format!("/v1/workspace/projects/{}/resources/postgres/{id}", s.shop);
    for id in ["homeless", "homed", "shown"] {
        s.card(&s.shop, id);
    }
    s.home(&s.shop, "homed");
    s.home(&s.blog, "shown");
    s.stays(Method::DELETE, &card("homeless"), None).await;
    s.stays(Method::DELETE, &card("homed"), None).await;
    s.goes(Method::DELETE, &card("shown"), None).await;
    let log = s.d.audit_until("/v1/access/audit?decision=deny", |l| l.to_string().matches("\"never\"").count() >= 4).await;
    assert_eq!(log[0]["rule"]["kind"], "never", "{log}");
    // A tasks server is in a project by its card alone: linking it to a service asks `reveal` there.
    let never = json!([{ "product": "tasks", "resources": [{ "project": s.shop }], "actions": ["reveal"] }]);
    assert_eq!(s.d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    s.d.workspace.place(roll_workspace::Scope::All, &s.shop, roll_workspace::Kind::Tasks, "jobs", 0.0, 0.0).unwrap();
    s.stays(Method::DELETE, &format!("/v1/workspace/projects/{}/resources/tasks/jobs", s.shop), None).await;
}

/// Putting it on another canvas takes it off the guarded project's; into that project, or around
/// inside it, asks nothing.
#[tokio::test]
async fn a_card_never_moves_from_a_guarded_project_to_another() {
    let s = Shop::new("postgres", |_| {}).await;
    let card = |project: &str| format!("/v1/workspace/projects/{project}/resources/postgres/pa");
    let at = Some(json!({ "x": 1.0, "y": 2.0 }));
    s.goes(Method::PUT, &card(&s.blog), at.clone()).await;
    s.goes(Method::PUT, &card(&s.shop), at.clone()).await;
    s.goes(Method::PUT, &card(&s.shop), Some(json!({ "x": 5.0, "y": 5.0 }))).await;
    s.stays(Method::PUT, &card(&s.blog), at).await;
}

/// Another project as its home takes it out, and so does a first home elsewhere while its only card
/// is there: its card would come off without a question next.
#[tokio::test]
async fn a_home_never_moves_out_of_a_guarded_project() {
    let s = Shop::new("postgres", |_| {}).await;
    let home = |project: &str, id: &str| format!("/v1/workspace/projects/{project}/homes/postgres/{id}");
    s.home(&s.shop, "homed");
    s.card(&s.shop, "homeless");
    s.home(&s.blog, "theirs");
    s.stays(Method::PUT, &home(&s.blog, "homed"), None).await;
    s.stays(Method::PUT, &home(&s.blog, "homeless"), None).await;
    s.goes(Method::PUT, &home(&s.shop, "theirs"), None).await;
}

/// Deleting the project around what a guardrail holds there takes it out; a project it doesn't
/// name goes as ever.
#[tokio::test]
async fn a_guarded_project_isnt_deleted_around_what_it_holds() {
    let s = Shop::new("postgres", |_| {}).await;
    s.card(&s.blog, "pb");
    s.home(&s.shop, "pa");
    s.goes(Method::DELETE, &format!("/v1/workspace/projects/{}", s.blog), None).await;
    s.stays(Method::DELETE, &format!("/v1/workspace/projects/{}", s.shop), None).await;
}

/// A canvas and a guardrail keep a repo by its name: another owner or another name, its own or its
/// org's, takes it out. While the project can't be read, nobody can tell: 503.
#[tokio::test]
async fn a_repo_never_gets_another_owner_or_name_out_of_a_guarded_project() {
    let s = Shop::new("code", |_| {}).await;
    assert_eq!(s.d.call(OPERATOR, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" }))).await.0, StatusCode::CREATED);
    s.d.workspace.place(roll_workspace::Scope::All, &s.shop, roll_workspace::Kind::Repo, "acme/web", 0.0, 0.0).unwrap();
    let repo = "/v1/code/repos/acme/web";
    s.goes(Method::PATCH, repo, Some(json!({ "description": "the shop" }))).await;
    s.goes(Method::PATCH, repo, Some(json!({ "name": "Web" }))).await;
    s.goes(Method::PATCH, "/v1/orgs/acme", Some(json!({ "display_name": "Acme" }))).await;
    s.stays(Method::POST, &format!("{repo}/transfer"), Some(json!({ "owner": "beta" }))).await;
    s.stays(Method::PATCH, repo, Some(json!({ "name": "site" }))).await;
    s.down.store(true, std::sync::atomic::Ordering::SeqCst);
    for (st, out) in s.both(Method::PATCH, repo, Some(json!({ "name": "site" }))).await {
        assert_eq!((st, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{out}");
    }
    s.down.store(false, std::sync::atomic::Ordering::SeqCst);
    s.stays(Method::PATCH, "/v1/orgs/acme", Some(json!({ "name": "umbrella" }))).await;
    // Its agents and its packages go by its name too.
    for (product, id) in [("agents", "umbrella"), ("packages", "Umbrella/web")] {
        let never = json!([{ "product": product, "resources": [{ "id": id }], "actions": ["delete"] }]);
        assert_eq!(s.d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
        for (st, out) in s.both(Method::PATCH, "/v1/orgs/umbrella", Some(json!({ "name": "corp" }))).await {
            assert_eq!((st, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{product}: {out}");
        }
    }
}

/// A service goes to another project by a move, or by an offer another owner accepts: each is
/// refused, the accept for whoever it was offered to as well.
#[tokio::test]
async fn a_service_never_goes_out_of_a_guarded_project() {
    let projects: Arc<std::sync::OnceLock<(String, String)>> = Arc::default();
    let (of, to, sides) = (projects.clone(), projects.clone(), projects.clone());
    let s = Shop::new("apps", move |r| {
        r.project_fn("apps", move |id: &str| Ok(of.get().map(|(shop, blog)| if id == "svc_shop" { shop.clone() } else { blog.clone() })));
        r.in_projects_fn("apps-transfer", move |tid: &str| Ok(to.get().map(|(_, blog)| (tid.to_string(), vec![blog.clone()]))));
        r.in_projects_fn("apps-transfer-sides", move |_: &str| Ok(sides.get().map(|(shop, blog)| ("svc_shop".to_string(), vec![shop.clone(), blog.clone()]))));
    })
    .await;
    projects.set((s.shop.clone(), s.blog.clone())).unwrap();
    let (into, out) = (Some(json!({ "project": s.shop })), Some(json!({ "project": s.blog })));
    s.goes(Method::POST, "/v1/apps/services/svc_blog/move", into).await;
    s.stays(Method::POST, "/v1/apps/services/svc_shop/move", out.clone()).await;
    s.stays(Method::POST, "/v1/apps/services/svc_shop/transfer", out).await;
    s.stays(Method::POST, "/v1/apps/transfers/trf_1/accept", None).await;
}

/// roll code's names: one repo, `acme/site`, while the flag isn't set; then they can't be read.
struct Names(Arc<std::sync::atomic::AtomicBool>);

impl Names {
    fn read(&self, repo: Option<(&str, &str)>) -> Result<Option<(String, String)>, String> {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) { Err("the database is down".into()) } else { Ok(repo.map(|(id, name)| (id.into(), name.into()))) }
    }
}

impl roll_access::follow::Repos for Names {
    fn called(&self, name: &str, _renamed: bool) -> Result<Option<(String, String)>, String> {
        self.read((name == "acme/site").then_some(("rep_1", "acme/site")))
    }

    fn name(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.read((id == "rep_1").then_some(("rep_1", "acme/site")))?.map(|(_, name)| name))
    }
}

/// roll code's names can't be read while a server starts. With no guardrail that names a repo
/// everything answers as usual and the server is ready at once. With one, only requests about
/// repos wait, and so does the server before it's put into service, until they're read.
#[tokio::test]
async fn a_server_that_cant_read_repo_names_holds_only_repos() {
    let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let names = Names(down.clone());
    let d = Daemon::with_resolvers(50, |_| {}, move |r| r.repos(names));
    let (token, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "write": "allow", "delete": "allow" } }]), json!({})).await;
    // (Whether it is soon; where it has to be, a slow disk has its time.)
    let ready_in = async |ms| tokio::time::timeout(std::time::Duration::from_millis(ms), d.access.names_first()).await.is_ok();
    // A database, a repo no guardrail names, and the one it does.
    let answers = async || {
        let mut out = Vec::new();
        for (method, path) in [(Method::DELETE, "/v1/projects/pa"), (Method::POST, "/v1/code/repos/acme/blog/work"), (Method::POST, "/v1/code/repos/acme/site/work")] {
            out.push(d.call(&token, method, path, Some(json!({ "title": "x" }))).await.0.as_u16());
        }
        out
    };
    assert_eq!((ready_in(20_000).await, answers().await), (true, vec![200, 200, 200]));

    // Stored by another server, one that keeps no repos beside the policy.
    d.access.store.set_setting("policy", &json!({ "never": [{ "product": "code", "resources": [{ "id": "acme/site" }], "actions": ["write"] }] })).unwrap();
    assert_eq!((ready_in(300).await, answers().await), (false, vec![200, 503, 503]));
    down.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!((ready_in(20_000).await, answers().await), (true, vec![200, 200, 403]));
}

/// roll code's names while the operator stores this policy through another server: it's there once
/// a name has been looked up.
struct SavedMeanwhile(Value, Arc<std::sync::OnceLock<Arc<Access>>>);

impl roll_access::follow::Repos for SavedMeanwhile {
    fn called(&self, _: &str, _renamed: bool) -> Result<Option<(String, String)>, String> {
        self.1.get().unwrap().store.set_setting("policy", &self.0).map_err(|e| e.to_string())?;
        Ok(None)
    }

    fn name(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// Saving a policy looks up the repos it names, which may take seconds. A guardrail the operator
/// adds meanwhile stays: an admin who didn't know of it is refused, and one who keeps it isn't.
#[tokio::test]
async fn a_guardrail_added_while_an_admin_saves_stays() {
    let theirs = json!({ "product": "postgres", "resources": "*", "actions": ["delete"] });
    let access: Arc<std::sync::OnceLock<Arc<Access>>> = Arc::default();
    let names = SavedMeanwhile(json!({ "never": [theirs] }), access.clone());
    let d = Daemon::with_resolvers(50, |_| {}, move |r| r.repos(names));
    assert!(access.set(d.access.clone()).is_ok());
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let mine = json!({ "product": "code", "resources": [{ "id": "acme/site" }], "actions": ["write"] });
    let products = async || {
        let (_, p) = d.call(OPERATOR, Method::GET, "/v1/access/policy", None).await;
        p["never"].as_array().unwrap_or_else(|| panic!("{p}")).iter().map(|n| n["product"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };

    let (s, out) = d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({ "never": [mine] }))).await;
    assert_eq!((s, products().await), (StatusCode::FORBIDDEN, vec!["postgres".to_string()]), "{out}");
    let (s, out) = d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({ "never": [theirs, mine] }))).await;
    assert_eq!((s, products().await), (StatusCode::OK, vec!["postgres".to_string(), "code".to_string()]), "{out}");
}

/// While the policy can't be read, the last one this server read stays in force: a guardrail
/// refuses as before, nobody approves, and nobody changes the policy.
#[tokio::test]
async fn a_policy_that_cant_be_read_stays_in_force() {
    let d = Daemon::new(50);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let never = json!([{ "product": "postgres", "resources": "*", "actions": ["write"] }]);
    let policy = json!({ "never": never, "approval_rules": [{ "product": "postgres", "actions": ["delete"], "approvals": 2, "approvers": ["operator", "usr_root"] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(policy)).await.0, StatusCode::OK);
    let (token, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "write": "allow", "delete": "ask" } }]), json!({})).await;
    let asked = d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.1;
    let approval = format!("/v1/access/approvals/{}", asked["approval"].as_str().unwrap_or_else(|| panic!("{asked}")));
    let settings = |from: &'static str, to: &'static str| d.access.store.db_for_tests().write(move |c| c.execute(&format!("ALTER TABLE {from} RENAME TO {to}"), ())).unwrap();

    settings("settings", "settings_away");
    // As the next request does once the last read is 10 seconds old.
    assert_eq!(json!(d.access.policy().unwrap())["never"], never);
    for (who, (s, out)) in [("token", d.call(&token, Method::POST, "/v1/projects", None).await), ("admin", d.as_user("usr_root", Method::POST, "/v1/projects", None).await)] {
        assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{who}: {out}");
    }
    let approve = format!("{approval}/approve");
    for (what, method, path, body) in [
        ("reading it", Method::GET, "/v1/access/policy", None),
        ("changing it", Method::PUT, "/v1/access/policy", Some(json!({}))),
        ("approving", Method::POST, approve.as_str(), Some(json!({}))),
    ] {
        let (s, out) = d.as_user("usr_root", method, path, body).await;
        assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{what}: {out}");
    }

    settings("settings_away", "settings");
    assert_eq!(d.call(OPERATOR, Method::GET, &approval, None).await.1["state"], "pending");
    let (_, stored) = d.call(OPERATOR, Method::GET, "/v1/access/policy", None).await;
    assert_eq!((&stored["never"][0]["product"], stored["approval_rules"][0]["approvals"].as_u64()), (&json!("postgres"), Some(2)), "{stored}");
    assert_eq!(d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({}))).await.0, StatusCode::FORBIDDEN, "an admin never takes a guardrail away");
    assert_eq!(d.as_user("usr_root", Method::POST, &approve, Some(json!({}))).await.1["state"], "pending", "one of two");
}

/// A stored policy this server can't understand (a newer roll's) is never "no policy": a server
/// that never read one answers 503 to tokens and admins, the operator's own token goes on, and
/// only that token writes over it.
#[tokio::test]
async fn a_policy_this_server_never_understood_is_no_yes() {
    let d = Daemon::new(50);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let rules = serde_json::from_value(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "allow" } }])).unwrap();
    let new = roll_access::store::NewGrant { name: "ci".into(), rules, ..Default::default() };
    let (_, token) = d.access.store.create(&new, roll_auth::GrantKind::Token, "operator", None, None).unwrap();
    let never = json!([{ "product": "postgres", "actions": ["delete"] }]);
    d.access.store.set_setting("policy", &json!({ "never": never, "from_a_newer_roll": true })).unwrap();

    let pa = "/v1/projects/pa";
    for (who, (s, out)) in [("token", d.call(&token, Method::DELETE, pa, None).await), ("admin", d.as_user("usr_root", Method::DELETE, pa, None).await)] {
        assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{who}: {out}");
    }
    let (s, out) = d.as_user("usr_root", Method::PUT, "/v1/access/policy", Some(json!({}))).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some(roll_access::POLICY_UNREADABLE)), "{out}");
    assert_eq!(d.call(OPERATOR, Method::DELETE, pa, None).await.0, StatusCode::OK);
    assert_eq!(d.call(OPERATOR, Method::GET, "/v1/access/policy", None).await.1["code"], roll_access::POLICY_UNREADABLE);

    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    let (s, out) = d.call(&token, Method::DELETE, pa, None).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{out}");
    // Understood once: a newer one stored later doesn't take it away.
    d.access.store.set_setting("policy", &json!({ "from_a_newer_roll": true })).unwrap();
    assert!(!d.access.policy().unwrap().never.is_empty());
}

/// A bucket's setting that sends into another bucket: storage asks the gate about that one, and
/// hears what the token's rules say, what the policy keeps from everyone (an admin too) and what it
/// makes agents ask about.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_bucket_is_held_to_rules_and_guardrails() {
    let d = Daemon::new(50);
    let logs = "/v1/storage/buckets/logs";
    let set = |t: String| {
        let d = &d;
        async move {
            let (s, v) = d.call(&t, Method::PATCH, logs, Some(json!({}))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            (v["media"].clone(), v["acme/media"].clone(), v["unheld"].clone())
        }
    };
    let rule = |resources: Value| json!([{ "product": "storage", "resources": resources, "actions": { "read": "allow", "admin": "allow" } }]);
    let (all, _) = d.token(rule(json!("*")), json!({})).await;
    let (one, _) = d.token(rule(json!([{ "id": "logs" }, { "id": "acme/media" }])), json!({})).await;
    assert_eq!(set(all.clone()).await, (json!(true), json!(true), json!(false)));
    assert_eq!(set(one).await, (json!(false), json!(true), json!(false)));
    assert_eq!(set(OPERATOR.into()).await, (Value::Null, Value::Null, json!(true)), "nobody asks about the operator, and the gate says so");

    let policy = |p: Value| {
        let d = &d;
        async move { assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(p)).await.0, StatusCode::OK) }
    };
    policy(json!({ "never": [{ "product": "storage", "resources": [{ "id": "media" }], "actions": ["admin"] }] })).await;
    assert_eq!(set(all.clone()).await, (json!(false), json!(true), json!(false)));
    let held = json!({ "media": false, "acme/media": true, "unheld": false });
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    assert_eq!(d.as_user("usr_root", Method::PATCH, logs, Some(json!({}))).await, (StatusCode::OK, held.clone()));

    // Forwarded to the node that owns storage: the admin is held there by the request it carries.
    let hop = |headers: &[(&str, &str)]| {
        let (d, csrf) = (&d, roll_auth::csrf_token("rls_usr_root"));
        let mut h: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        h.extend([("cookie".into(), "roll_session=rls_usr_root".into()), ("x-roll-csrf".into(), csrf)]);
        async move {
            let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            d.raw("", Method::PATCH, "/internal/storage/control", Body::from("{}"), &h, None).await
        }
    };
    assert_eq!(hop(&[("x-roll-storage-uri", logs)]).await, (StatusCode::OK, held));
    assert_eq!(hop(&[]).await.0, StatusCode::BAD_REQUEST, "one that doesn't say what it carries");
    assert_eq!(hop(&[("x-roll-storage-uri", "/v1/tasks/schedules/sch_1")]).await.0, StatusCode::FORBIDDEN);
    // Nothing kept from anyone: the gate says so, on every node.
    policy(json!({})).await;
    let free = json!({ "media": null, "acme/media": null, "unheld": true });
    assert_eq!(d.as_user("usr_root", Method::PATCH, logs, Some(json!({}))).await, (StatusCode::OK, free.clone()));
    assert_eq!(hop(&[("x-roll-storage-uri", logs)]).await, (StatusCode::OK, free));
}

/// Who can do X on a resource (docs/permissions.md, "Who can do X"): every principal the evaluator
/// lets do it, with its outcome and the rule or role that gives it. A `*` token, one naming the
/// resource and one that only asks are there; one naming another resource and an expired one aren't.
/// A developer of the project holding it is there by their role, someone in another project isn't,
/// and a person who isn't an admin sees only themselves.
#[tokio::test]
async fn who_can_do_x_on_a_resource() {
    use roll_access::store::GrantChange;
    let d = Daemon::new(0);
    for (u, h) in [("usr_ada", "ada"), ("usr_cy", "cy"), ("usr_eve", "eve")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    let (s, inv) = d.as_user("usr_ada", Method::POST, &format!("/v1/workspace/projects/{id}/invites"), Some(json!({ "email": "cy@acme.test", "role": "developer" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{inv}");
    let invite = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/workspace/invites/{invite}/accept"), None).await.0, StatusCode::OK);
    assert_eq!(d.as_user("usr_eve", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "other" }))).await.0, StatusCode::CREATED);

    let pv = format!("pv_in_{id}");
    let rule = |resources: Value, effect: &str| json!([{ "product": "previews", "resources": resources, "actions": { "write": effect } }]);
    let (_, every) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "write": "allow" } }]), json!({ "name": "everything" })).await;
    let (_, named) = d.token(rule(json!([{ "id": pv }]), "allow"), json!({ "name": "named" })).await;
    d.token(rule(json!([{ "id": "pv_in_elsewhere" }]), "allow"), json!({ "name": "another" })).await;
    let (_, asks) = d.token(rule(json!("*"), "ask"), json!({ "name": "asks" })).await;
    let (_, expired) = d.token(rule(json!("*"), "allow"), json!({ "name": "expired" })).await;
    d.access.store.update(&expired, &GrantChange { expires_at: Some(Some(code_sql::now_ms() - 1000)), ..Default::default() }).unwrap();

    let path = format!("/v1/access/reach?product=previews&resource={pv}&action=write");
    let (s, reach) = d.call(OPERATOR, Method::GET, &path, None).await;
    assert_eq!(s, StatusCode::OK, "{reach}");
    let lines = |v: &Value| v["lines"].as_array().unwrap().iter().map(|l| (l["id"].as_str().unwrap().to_string(), format!("{} {}", l["kind"].as_str().unwrap(), l["outcome"].as_str().unwrap()))).collect::<Vec<_>>();
    let mut want = vec![
        ("operator".to_string(), "operator allow".to_string()),
        (every.clone(), "token allow".into()),
        (named.clone(), "token allow".into()),
        (asks.clone(), "token ask".into()),
        ("usr_ada".into(), "person allow".into()),
        ("usr_cy".into(), "person allow".into()),
        // The fake accounts' one admin.
        ("usr_root".into(), "admin allow".into()),
    ];
    want.sort();
    assert_eq!(lines(&reach), want, "{reach}");
    let line = |who: &str| reach["lines"].as_array().unwrap().iter().find(|l| l["id"] == who).unwrap().clone();
    assert_eq!(line("usr_cy")["role"], json!({ "project": id, "role": "developer" }));
    assert_eq!(line(&named)["rule"]["resources"], json!([{ "id": pv }]));
    // Paged by id.
    let (_, first) = d.call(OPERATOR, Method::GET, &format!("{path}&limit=4"), None).await;
    let (_, rest) = d.call(OPERATOR, Method::GET, &format!("{path}&limit=4&after={}", first["next"].as_str().unwrap()), None).await;
    assert_eq!([lines(&first), lines(&rest)].concat(), want);
    assert!(rest["next"].is_null());

    // A person who isn't an admin sees only themselves: a stranger to it, nothing.
    let (s, mine) = d.as_user("usr_cy", Method::GET, &path, None).await;
    assert_eq!(s, StatusCode::OK, "{mine}");
    assert_eq!(lines(&mine), vec![("usr_cy".to_string(), "person allow".to_string())]);
    assert_eq!(mine["seen"], "own");
    assert_eq!(lines(&d.as_user("usr_eve", Method::GET, &path, None).await.1), vec![]);

    // The project's owner sees who reaches it through the project: its people, their tokens
    // without what those are called or name, and the grants that are the project's own. Of anyone
    // else's, only that there are some.
    let mine = json!([{ "product": "previews", "resources": "*", "actions": { "write": "ask" } }]);
    let (s, cys) = d.as_user("usr_cy", Method::POST, "/v1/access/tokens", Some(json!({ "name": "for my other client", "rules": mine }))).await;
    assert_eq!(s, StatusCode::CREATED, "{cys}");
    let cys = cys["grant"]["id"].as_str().unwrap().to_string();
    let (s, theirs) = d.as_user("usr_ada", Method::GET, &path, None).await;
    assert_eq!((s, theirs["seen"].as_str(), theirs["outside"].as_bool()), (StatusCode::OK, Some("project"), Some(true)), "{theirs}");
    let mut want = vec![(named.clone(), "token allow".to_string()), (cys.clone(), "token ask".into()), ("usr_ada".into(), "person allow".into()), ("usr_cy".into(), "person allow".into())];
    want.sort();
    assert_eq!(lines(&theirs), want, "{theirs}");
    let line = |who: &str| theirs["lines"].as_array().unwrap().iter().find(|l| l["id"] == who).unwrap().clone();
    assert_eq!((line(&cys)["handle"].as_str(), line(&cys)["name"].as_str(), line(&cys)["private"].as_bool(), line(&cys).get("rule")), (Some("cy"), Some("a token"), Some(true), None));
    assert_eq!(line(&cys)["role"], json!({ "project": id, "role": "developer" }), "what bounds it here");
    assert_eq!(line(&named)["name"], "named");
    // Her token sees it only where it may manage the preview itself.
    for (actions, seen) in [(json!({ "write": "allow" }), "own"), (json!({ "admin": "allow" }), "project")] {
        let rules = json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow" } }, { "product": "previews", "resources": "*", "actions": actions }]);
        let (s, t) = d.as_user("usr_ada", Method::POST, "/v1/access/tokens", Some(json!({ "name": seen, "rules": rules }))).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        let (s, r) = d.call(t["token"].as_str().unwrap(), Method::GET, &path, None).await;
        assert_eq!((s, r["seen"].as_str()), (StatusCode::OK, Some(seen)), "{r}");
    }
}

/// `user` (handle `handle`) joins `project` as `role`, invited by its owner `by`.
async fn join(d: &Daemon, by: &str, project: &str, user: &str, handle: &str, role: &str) {
    let (s, inv) = d.as_user(by, Method::POST, &format!("/v1/workspace/projects/{project}/invites"), Some(json!({ "email": format!("{handle}@acme.test"), "role": role }))).await;
    assert_eq!(s, StatusCode::CREATED, "{inv}");
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    let (s, m) = d.as_user(user, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
    assert_eq!(s, StatusCode::OK, "{m}");
}

/// docs/members-v1-1.md, "Time-boxed elevation": an elevation is a grant's rules, not a second
/// permission system. A developer reveals production only while elevated, through their session
/// and `roll login`'s connection, never another token of theirs (D19), and each such request names
/// the approval and its end; a refusal offers the elevation the policy allows, and a token of
/// theirs may ask for them, named on the ask; approvers are mailed when it's asked for; the session's
/// standing rules never have it, so a `.standing()` route (a review) refuses it; a guardrail still
/// refuses it; at `until` the grant hasn't it (a test clock), and ending it early stops it on the
/// next request. The audit log has the ask, each approval, the start and the end; the decided rule
/// is an elevation's.
#[tokio::test]
async fn an_elevation_is_rules_on_the_session_for_a_while() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    join(&d, "usr_ada", &id, "usr_bob", "bob", "developer").await;
    join(&d, "usr_ada", &id, "usr_cy", "cy", "admin").await;
    let reveal = format!("/v1/secrets/projects/{id}/environments/production/secrets/STRIPE/totp");
    assert_eq!(d.as_user("usr_bob", Method::GET, &reveal, None).await.0, StatusCode::FORBIDDEN, "a developer: not production");

    // Off until a project admin turns it on (D13); an elevation's rules never manage the project.
    let ask = json!({ "project": id, "role": "admin", "environment": "production", "for": "1h", "reason": "rotate the leaked Stripe key" });
    let (s, off) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(ask.clone())).await;
    assert_eq!((s, off["code"].as_str()), (StatusCode::FORBIDDEN, Some("elevation_off")), "{off}");
    let policy = format!("/v1/workspace/projects/{id}/elevation-policy");
    assert_eq!(d.as_user("usr_bob", Method::PUT, &policy, Some(json!({ "enabled": true }))).await.0, StatusCode::FORBIDDEN);
    let (s, pol) = d.as_user("usr_ada", Method::PUT, &policy, Some(json!({ "enabled": true, "protected_approvals": 1 }))).await;
    assert_eq!((s, pol["max_for"].as_str()), (StatusCode::OK, Some("8h")), "{pol}");
    // Now a refusal offers what the policy lets him ask for.
    let (s, refused) = d.as_user("usr_bob", Method::GET, &reveal, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!((refused["request"]["project"].as_str(), refused["request"]["role"].as_str(), &refused["request"]["environments"]), (Some(id.as_str()), Some("developer"), &json!(["production"])), "{refused}");
    assert!(refused["request"]["url"].as_str().is_some_and(|u| u.contains("/members?elevate=developer&env=production")), "{refused}");
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "owner", "for": "1h", "reason": "x" }))).await.0, StatusCode::BAD_REQUEST, "never owner");
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "admin", "for": "1d", "reason": "x" }))).await.0, StatusCode::BAD_REQUEST, "past max_for");
    let (s, e) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(ask.clone())).await;
    assert_eq!((s, e["state"].as_str()), (StatusCode::ACCEPTED, Some("pending")), "{e}");
    let apr = e["id"].as_str().unwrap().to_string();
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(ask)).await.1["id"], apr.as_str(), "asked again: the one waiting");
    // Its approvers are mailed, once, never its requester.
    let mailed = || d.people.1.lock().unwrap().iter().filter(|m| m.contains("asks for admin")).cloned().collect::<Vec<_>>();
    for _ in 0..50 {
        if mailed().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let mut to: Vec<String> = mailed().iter().map(|m| m.split(':').next().unwrap().to_string()).collect();
    to.sort();
    assert_eq!(to, ["usr_ada", "usr_cy"], "{:?}", mailed());
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await.0, StatusCode::OK);
    let (_, e) = d.as_user("usr_bob", Method::GET, &format!("/v1/access/elevations/{apr}"), None).await;
    assert_eq!(e["state"], "active", "{e}");
    let until = e["until"].as_i64().unwrap();

    // His session, and `roll login`'s connection, reveal production now, naming the approval.
    let (s, seen) = d.as_user("usr_bob", Method::GET, &reveal, None).await;
    assert_eq!(s, StatusCode::OK, "{seen}");
    assert_eq!(seen["approved"], json!({ "id": apr, "by": ["usr_cy"], "until": until }), "{seen}");
    let rules = json!([{ "product": "secrets", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }]);
    let (_, dev) = d.form("/v1/access/oauth/device_authorization", &[("client_id", roll_access::store::CLI_CLIENT_ID)]).await;
    let code = dev["user_code"].as_str().unwrap_or_else(|| panic!("{dev}")).to_string();
    let (s, ok) = d.as_user("usr_bob", Method::POST, &format!("/v1/access/oauth/devices/{code}"), Some(json!({ "rules": rules }))).await;
    assert_eq!(s, StatusCode::OK, "{ok}");
    let (s, login) = d.form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", dev["device_code"].as_str().unwrap()), ("client_id", roll_access::store::CLI_CLIENT_ID)]).await;
    assert_eq!(s, StatusCode::OK, "{login}");
    let (cli, cli_grant) = (login["access_token"].as_str().unwrap().to_string(), login["grant_id"].as_str().unwrap().to_string());
    let (s, seen) = d.call(&cli, Method::GET, &reveal, None).await;
    assert_eq!((s, &seen["approved"]["id"]), (StatusCode::OK, &json!(apr)), "{seen}");
    // D19: any other token of his acts within his standing rules, whatever its own say.
    let (s, t) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": rules }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let token = t["token"].as_str().unwrap().to_string();
    let (s, refused) = d.call(&token, Method::GET, &reveal, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a plain token never gains an elevation");
    assert!(refused.get("request").is_none(), "nor is offered one it wouldn't reach: {refused}");
    // A token of his asks for him (an agent's access_request), named on the ask for its approvers.
    let (s, asked) = d.call(&token, Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "developer", "environment": "staging", "for": "15m", "reason": "check the deploy" }))).await;
    assert_eq!((s, asked["via"].as_str()), (StatusCode::ACCEPTED, Some("ci")), "{asked}");
    assert!(asked["summary"].as_str().is_some_and(|m| m.contains("asked through their token ci")), "{asked}");
    // It waits for him (`TOKEN_ELEVATION_ASKS_NEED_THE_PERSON`): unconfirmed, his alone to see, and
    // nobody's to approve until he confirms it in his own session.
    let asked_id = asked["id"].as_str().unwrap().to_string();
    assert_eq!(asked["state"], "unconfirmed", "{asked}");
    assert!(asked["confirm_url"].as_str().is_some_and(|u| u.ends_with(&format!("members?confirm={asked_id}"))), "{asked}");
    let cy_sees = || {
        let (d, asked_id) = (&d, asked_id.clone());
        async move { d.as_user("usr_cy", Method::GET, "/v1/access/elevations", None).await.1.to_string().contains(&asked_id) }
    };
    assert!(!cy_sees().await, "an approver doesn't see it yet");
    assert_eq!(d.as_user("usr_cy", Method::GET, &format!("/v1/access/elevations/{asked_id}"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/access/approvals/{asked_id}/approve"), None).await.0, StatusCode::NOT_FOUND, "nor approves it");
    // The same ask from his own session is its own request, never merged into the token's draft.
    let (s, own) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "developer", "environment": "staging", "for": "15m", "reason": "check the deploy" }))).await;
    assert_eq!((s, own["state"].as_str()), (StatusCode::ACCEPTED, Some("pending")), "{own}");
    assert_ne!(own["id"].as_str(), Some(asked_id.as_str()), "{own}");
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/elevations/{}", own["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    let confirm = format!("/v1/access/elevations/{asked_id}/confirm");
    assert_eq!(d.call(&token, Method::POST, &confirm, None).await.0, StatusCode::FORBIDDEN, "his token never confirms it");
    let (s, confirmed) = d.as_user("usr_bob", Method::POST, &confirm, None).await;
    assert_eq!((s, confirmed["state"].as_str()), (StatusCode::OK, Some("pending")), "{confirmed}");
    assert!(cy_sees().await, "confirmed, its approvers see it");
    assert_eq!(d.call(&token, Method::DELETE, &format!("/v1/access/elevations/{asked_id}"), None).await.0, StatusCode::NO_CONTENT);
    // A change under it is audited naming the elevation's rule.
    assert_eq!(d.as_user("usr_bob", Method::PUT, &format!("/v1/secrets/projects/{id}/environments/production/secrets/STRIPE"), Some(json!({ "value": "x" }))).await.0, StatusCode::OK);
    // A review decides for others: standing rules only (D16), for his session and his token.
    let review = format!("/v1/secrets/projects/{id}/environments/production/requests/req_1/review");
    assert_eq!(d.as_user("usr_bob", Method::POST, &review, Some(json!({ "verdict": "approve" }))).await.0, StatusCode::FORBIDDEN);
    // Reviewing is a person's own call: the same admin's token, however much its rules allow, is
    // refused, and told where to review it signed in.
    let admin_rules = json!([{ "product": "secrets", "resources": "*", "actions": { "admin": "allow" } }]);
    let (s, t) = d.as_user("usr_cy", Method::POST, "/v1/access/tokens", Some(json!({ "name": "cy-agent", "rules": admin_rules }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let (s, refused) = d.call(t["token"].as_str().unwrap(), Method::POST, &review, Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((s, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{refused}");
    assert!(refused["url"].as_str().is_some_and(|u| u.ends_with(&format!("/dashboard/projects/{id}/secrets?env=production&tab=requests"))), "{refused}");
    // Nor through roll's MCP server on her own session: an agent would act through her open session.
    let (cookie, csrf) = ("roll_session=rls_usr_cy".to_string(), roll_auth::csrf_token("rls_usr_cy"));
    let mut req = Request::builder().method(Method::POST).uri(&review).header("content-type", "application/json").header("cookie", &cookie).header("x-roll-csrf", &csrf).body(Body::from(json!({ "verdict": "approve" }).to_string())).unwrap();
    req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: "secrets_review".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
    let resp = d.router.clone().oneshot(req).await.unwrap();
    let (s, body) = (resp.status(), resp.into_body().collect().await.unwrap().to_bytes());
    let via_mcp: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!((s, via_mcp["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{via_mcp}");
    assert_eq!(d.as_user("usr_cy", Method::POST, &review, Some(json!({ "verdict": "approve" }))).await.0, StatusCode::OK, "a standing admin reviews");
    // Who must approve production's changes decides for others too: his elevation doesn't drop
    // its approvals (then write, then put them back), the same admin's token is told to sign in,
    // and a standing admin's session does it.
    let protection = format!("/v1/secrets/projects/{id}/environments/production/policy");
    let unguarded = json!({ "protected": true, "approvals": 0 });
    assert_eq!(d.as_user("usr_bob", Method::PUT, &protection, Some(unguarded.clone())).await.0, StatusCode::FORBIDDEN, "an elevated admin");
    let (s, refused) = d.call(t["token"].as_str().unwrap(), Method::PUT, &protection, Some(unguarded.clone())).await;
    assert_eq!((s, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{refused}");
    assert_eq!(d.as_user("usr_cy", Method::PUT, &protection, Some(unguarded)).await.0, StatusCode::OK, "a standing admin's session");
    // The grant: standing rules apart, and nothing past `until`.
    let now = d.access.session_at("usr_bob", None, until - 1).unwrap();
    assert!(now.grant.scope.0.len() > now.standing.0.len() && !now.elevations.is_empty());
    assert_eq!(d.access.standing_grant("usr_bob").unwrap().scope, now.standing);
    let later = d.access.session_at("usr_bob", None, until).unwrap();
    assert!(later.elevations.is_empty() && later.grant.scope == later.standing, "it ends at until on its own");
    // A guardrail refuses it all the same.
    let never = json!({ "never": [{ "product": "secrets", "actions": ["reveal"], "environments": ["production"] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never)).await.0, StatusCode::OK);
    d.access.policy().unwrap();
    assert_eq!(d.as_user("usr_bob", Method::GET, &reveal, None).await.0, StatusCode::FORBIDDEN, "an elevation never passes a guardrail");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({}))).await.0, StatusCode::OK);
    d.access.policy().unwrap();

    // Ended early (his token may: ending only narrows): the next request is decided without it.
    assert_eq!(d.call(&token, Method::DELETE, &format!("/v1/access/elevations/{apr}"), Some(json!({ "why": "done" }))).await.0, StatusCode::NO_CONTENT);
    assert_eq!(d.as_user("usr_bob", Method::GET, &reveal, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/elevations/{apr}"), None).await.1["code"], "ended");
    let log = d.audit_until("/v1/access/audit?product=workspace", |l| l.to_string().contains("elevation.end")).await;
    let actions: Vec<&str> = log.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
    for a in ["elevation.ask", "elevation.approve", "elevation.start", "elevation.end"] {
        assert!(actions.contains(&a), "{a}: {log}");
    }
    let log = d.audit_until("/v1/access/audit?user=usr_bob&product=secrets", |l| l.as_array().is_some_and(|a| a.iter().any(|e| e["rule"]["kind"] == "elevation"))).await;
    let row = log.as_array().unwrap().iter().find(|e| e["rule"]["kind"] == "elevation").unwrap_or_else(|| panic!("{log}"));
    assert_eq!((row["approval"].as_str(), row["rule"]["approval"].as_str()), (Some(apr.as_str()), Some(apr.as_str())), "{row}");
    assert!(log.as_array().unwrap().iter().any(|e| e["grant_id"] == cli_grant.as_str() && e["approval"] == apr.as_str()), "roll login's reveal names it: {log}");
}

/// docs/members-v1-1.md, "Deciding": the requester never counts; two approvals need two people,
/// each counted as they are now (a demoted approver stops counting); a `group:` approver counts
/// and a stranger doesn't; a token never decides, the operator's included; a remembered approval
/// is refused; a pending ask expires after 24 hours (as `ELEVATION_WAIT_MS`).
#[tokio::test]
async fn an_elevation_is_decided_as_change_requests_are() {
    let d = Daemon::new(0);
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_cy", "cy"), ("usr_dee", "dee"), ("usr_eve", "eve")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    join(&d, "usr_ada", &id, "usr_bob", "bob", "developer").await;
    join(&d, "usr_ada", &id, "usr_cy", "cy", "admin").await;
    // Dee approves through a group, and has no role on the project herself.
    let (_, g) = d.call(OPERATOR, Method::POST, "/v1/workspace/groups", Some(json!({ "name": "oncall" }))).await;
    let group = g["id"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/groups/{group}/members/usr_dee"), None).await.0, StatusCode::NO_CONTENT);
    let policy = json!({ "enabled": true, "approvers": ["role:admin", "role:owner", format!("group:{group}")] });
    // Only a group the project gives a role, or one its admin is in, approves (another tenant's
    // never): ada isn't in oncall, so roll's operator names it.
    assert_eq!(d.as_user("usr_ada", Method::PUT, &format!("/v1/workspace/projects/{id}/elevation-policy"), Some(policy.clone())).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/workspace/projects/{id}/elevation-policy"), Some(policy)).await.0, StatusCode::OK);
    // roll's own rule covers it too, naming no approvers: that's roll's admin accounts, never any
    // signed-in person (58th review, item 2).
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let rule = json!({ "approval_rules": [{ "product": "secrets", "actions": ["reveal"], "environments": ["production"], "approvals": 1 }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(rule)).await.0, StatusCode::OK);
    d.access.policy().unwrap();
    let (s, e) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "admin", "environment": "production", "for": "1h", "reason": "incident 42" }))).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{e}");
    let apr = e["id"].as_str().unwrap().to_string();
    assert_eq!(e["gates"][0]["approvals"], 2, "production: two approvals (D14) {e}");
    let approve = |who: &'static str| {
        let (d, apr) = (&d, apr.clone());
        async move { d.as_user(who, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await }
    };
    let state = || {
        let (d, apr) = (&d, apr.clone());
        async move { d.as_user("usr_bob", Method::GET, &format!("/v1/access/elevations/{apr}"), None).await.1 }
    };
    // Never the requester, a stranger, a token or the operator's token; never remembered.
    assert_eq!(approve("usr_bob").await.1["code"], "own_request");
    // Eve, in no project of theirs (another tenant), never learns it exists: 404 to read, approve,
    // deny or withdraw it, and it's not in her list.
    let strange = |m: Method, path: String| {
        let d = &d;
        async move { d.as_user("usr_eve", m, &path, None).await.0 }
    };
    for (m, path) in [(Method::GET, format!("/v1/access/elevations/{apr}")), (Method::POST, format!("/v1/access/approvals/{apr}/approve")), (Method::POST, format!("/v1/access/approvals/{apr}/deny")), (Method::GET, format!("/v1/access/approvals/{apr}")), (Method::DELETE, format!("/v1/access/elevations/{apr}"))] {
        assert_eq!(strange(m.clone(), path.clone()).await, StatusCode::NOT_FOUND, "{m} {path}");
    }
    let listed = |who: &'static str| {
        let d = &d;
        async move { d.as_user(who, Method::GET, "/v1/access/elevations", None).await.1.to_string() }
    };
    assert!(!listed("usr_eve").await.contains(&apr), "not in a stranger's list");
    let (_, theirs) = d.as_user("usr_eve", Method::GET, "/v1/access/approvals", None).await;
    assert!(!theirs.to_string().contains(&apr), "nor among approvals: {theirs}");
    let (bobs, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&bobs, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{apr}/approve"), None).await.1["code"], "not_approver");
    assert_eq!(d.as_user("usr_cy", Method::POST, &format!("/v1/access/approvals/{apr}/approve"), Some(json!({ "remember": "1h" }))).await.0, StatusCode::BAD_REQUEST);
    // Cy approves, then is demoted: her approval stops counting.
    assert_eq!(approve("usr_cy").await.0, StatusCode::OK);
    assert_eq!(approve("usr_cy").await.0, StatusCode::CONFLICT, "once each");
    assert_eq!(d.as_user("usr_ada", Method::PATCH, &format!("/v1/workspace/projects/{id}/members/usr_cy"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    assert_eq!(approve("usr_dee").await.0, StatusCode::OK, "a group: approver");
    let s = state().await;
    assert_eq!((s["state"].as_str(), &s["gates"][0]["approved"]), (Some("pending"), &json!(1)), "{s}");
    // Ada, an owner, approves: the project's gate is met, roll's rule waits for an admin account.
    assert_eq!(approve("usr_ada").await.0, StatusCode::OK);
    assert_eq!(state().await["state"], "pending");
    // The outbox tells a start only once its hooks succeed (58th review, item 4): the first try
    // fails, and a claim a stopped node held is retaken after `CLAIM_MS`.
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = calls.clone();
    d.access.on_elevation(move |_, end| if !end && c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { Err("chain down".into()) } else { Ok(()) });
    assert_eq!(approve("usr_root").await.0, StatusCode::OK);
    let s = state().await;
    assert_eq!(s["state"], "active", "{s}");
    assert_eq!(s["approved_by"], json!(["usr_cy", "usr_dee", "usr_ada", "usr_root"]));
    let starts = |at: i64| d.access.store.claim_untold_elevations(at).unwrap().into_iter().filter(|(r, end)| r.id == apr && !end).count();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "told once, and it failed");
    let now = code_sql::now_ms();
    assert_eq!(starts(now), 1, "still untold: a node claims it, then stops");
    d.access.tell_elevations();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "held by that node's claim");
    assert_eq!(starts(now + roll_access::store::CLAIM_MS + 1), 1, "retaken once the claim is stale");
    d.access.store.untell_elevation(&apr, false).unwrap();
    d.access.tell_elevations();
    d.access.tell_elevations();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "told, then never again");
    // Live, a stranger still can't see or end it.
    assert_eq!(strange(Method::DELETE, format!("/v1/access/elevations/{apr}")).await, StatusCode::NOT_FOUND);
    assert!(!listed("usr_eve").await.contains(&apr));
    // At most 5 pending or active; a pending one expires after 24 hours.
    for env in ["a", "b", "c", "d"] {
        assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "developer", "environment": env, "for": "15m", "reason": "x" }))).await.0, StatusCode::ACCEPTED);
    }
    let (s, over) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": id, "role": "developer", "environment": "e", "for": "15m", "reason": "x" }))).await;
    assert_eq!((s, over["code"].as_str()), (StatusCode::CONFLICT, Some("limit")), "{over}");
    let (_, mine) = d.as_user("usr_bob", Method::GET, "/v1/access/elevations?mine=1&state=pending", None).await;
    let pending = &mine.as_array().unwrap()[0];
    assert_eq!(pending["expires_at"].as_i64().unwrap() - pending["created_at"].as_i64().unwrap(), roll_access::store::ELEVATION_WAIT_MS);
    // Withdrawn by its requester.
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/elevations/{}", pending["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
}

/// A rule's time window (docs/permissions.md, "Time windows"): a deploy rule with hours allows only
/// inside its window, asked at a time through `/check`'s `at`, and a malformed window is refused at
/// creation; an `agents_ask` entry with hours holds an agent's call only inside its own window.
#[tokio::test]
async fn a_rule_holds_only_during_its_hours() {
    use chrono::Timelike;
    let d = Daemon::new(0);
    let work = json!({ "days": ["mon", "tue", "wed", "thu", "fri"], "from": "09:00", "to": "18:00", "tz": "Europe/Berlin" });
    let (token, _) = d.token(json!([{ "product": "apps", "resources": "*", "hours": work, "actions": { "deploy": "allow" } }]), json!({})).await;
    let check = |at: &str| json!({ "method": "POST", "path": "/v1/apps/services/svc_a/environments/production/deploys", "body": {}, "at": at });
    // 2026-12-07 is a Monday: inside at 10:00 in Berlin, outside at 19:00 and on Saturday.
    for (at, decision) in [("2026-12-07T09:00:00Z", "allow"), ("2026-12-07T19:00:00+01:00", "deny"), ("2026-12-12T10:00:00+01:00", "deny")] {
        let (s, c) = d.call(&token, Method::POST, "/v1/access/check", Some(check(at))).await;
        assert_eq!((s, c["decision"].as_str()), (StatusCode::OK, Some(decision)), "{at}: {c}");
    }
    assert_eq!(d.call(&token, Method::POST, "/v1/access/check", Some(check("monday"))).await.0, StatusCode::BAD_REQUEST);
    let bad = json!({ "name": "x", "rules": [{ "product": "apps", "resources": "*", "hours": { "from": "09:00", "to": "18:00", "tz": "Mars/Olympus" }, "actions": { "deploy": "allow" } }] });
    let (s, e) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(bad)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");

    // An agent's delete asks a person only inside the `agents_ask` entry's window (around now, or
    // hours away from it).
    let (pg, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    let h = chrono::Utc::now().hour() as i64;
    let window = |from: i64, to: i64| json!({ "from": format!("{:02}:00", from.rem_euclid(24)), "to": format!("{:02}:00", to.rem_euclid(24)), "tz": "UTC" });
    for (hours, held) in [(window(h - 1, h + 2), true), (window(h + 3, h + 5), false)] {
        let policy = json!({ "agents_ask": [{ "product": "postgres", "actions": ["delete"], "hours": hours }] });
        let (s, e) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(policy)).await;
        assert_eq!(s, StatusCode::OK, "{e}");
        let (s, out) = d.via_mcp_body(&pg, Method::DELETE, "/v1/projects/pa").await;
        if held {
            assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{hours}: {out}");
        } else {
            assert_ne!(s, StatusCode::FORBIDDEN, "{hours}: {out}");
        }
    }
}

/// A daily quota (docs/permissions.md, "Quotas"): a token allowed two writes a day makes two, the
/// third asks a person and runs once approved; reads aren't counted; `/check`, the token's answer
/// and the ask's audit row name the quota; the next day starts again (asked through `/check`'s `at`).
#[tokio::test]
async fn a_quota_asks_once_its_count_is_spent() {
    let d = Daemon::new(50);
    let rules = json!([{ "product": "postgres", "resources": "*", "quota": { "write": 2 }, "actions": { "read": "allow", "write": "allow" } }]);
    let (token, grant) = d.token(rules, json!({})).await;
    let path = "/v1/endpoints/ep_pa/query";
    let (write, read) = (json!({ "sql": "insert into t values (1)" }), json!({ "sql": "select 1", "read_only": true }));
    for _ in 0..2 {
        assert_eq!(d.call(&token, Method::POST, path, Some(write.clone())).await.0, StatusCode::OK);
        assert_eq!(d.call(&token, Method::POST, path, Some(read.clone())).await.0, StatusCode::OK);
    }
    let check = |at: Option<String>| d.call(&token, Method::POST, "/v1/access/check", Some(json!({ "method": "POST", "path": path, "body": write, "at": at })));
    let (_, c) = check(None).await;
    assert_eq!((c["decision"].as_str(), c["quota"]["used"].as_u64(), c["rule"]["kind"].as_str()), (Some("ask"), Some(2), Some("over_quota")), "{c}");
    assert!(c["why"].as_str().is_some_and(|w| w.contains("quota of 2 write requests today")), "{c}");
    // The third asks; approved, it runs once. Reads go on.
    let (s, out) = d.call(&token, Method::POST, path, Some(write.clone())).await;
    assert_eq!((s, out["code"].as_str(), out["quota"]["quota"].as_u64()), (StatusCode::FORBIDDEN, Some("approval_pending"), Some(2)), "{out}");
    assert_eq!(d.call(&token, Method::POST, path, Some(read.clone())).await.0, StatusCode::OK);
    let id = out["approval"].as_str().unwrap().to_string();
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
    assert_eq!(d.send(&token, Method::POST, path, Some(write.clone()), &[("x-roll-approval", &id)]).await.0, StatusCode::OK);
    let (_, t) = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{grant}"), None).await;
    assert_eq!(t["quota_use"]["today"], json!([{ "rule": 0, "action": "write", "quota": 2, "used": 2 }]), "{t}");
    let quota = |e: &Value| e["decision"] == "ask" && e["rule"]["kind"] == "over_quota";
    let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().is_some_and(|l| l.iter().any(quota))).await;
    let asked = log.as_array().unwrap().iter().find(|e| quota(e)).unwrap_or_else(|| panic!("{log}"));
    assert_eq!((&asked["rule"]["kind"], &asked["rule"]["quota"], &asked["rule"]["rule"]["index"]), (&json!("over_quota"), &json!(2), &json!(0)), "{log}");
    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let (_, c) = check(Some(tomorrow)).await;
    assert_eq!((c["decision"].as_str(), c["rule"]["kind"].as_str()), (Some("allow"), Some("rule")), "{c}");
}

/// What roll apps asks every minute about a stream somebody has open (`Access::would_let_in`): a
/// token that's narrowed, whose rule asks a person now, used from an address it's no longer held
/// to, or revoked isn't let in, nor is somebody whose role is lower now or who can't sign in. What
/// only holds a request at the door isn't a no: a quota used up since, and the yes it was opened on
/// having gone.
#[tokio::test(flavor = "multi_thread")]
async fn whats_open_stays_while_it_would_be_let_in() {
    let d = Daemon::new(50);
    let path = "/v1/projects/pa";
    let rules = |id: &str, read: &str| json!([{ "product": "postgres", "resources": [{ "id": id }], "actions": { "read": read } }]);
    let (_, plain) = d.token(rules("pa", "allow"), json!({})).await;
    let (_, asks) = d.token(rules("pa", "ask"), json!({})).await;
    let from = |ip: &str| Some(ip.parse::<std::net::IpAddr>().unwrap());
    let stays = |who: &str, on_a_yes: bool, ip: Option<std::net::IpAddr>| {
        let (access, who) = (d.access.clone(), who.to_string());
        async move { access.would_let_in(&who, None, on_a_yes, ip, path).await.unwrap() == LetIn::Yes(None) }
    };
    let change = |id: &str, to: Value| {
        let (d, at) = (&d, format!("/v1/access/tokens/{id}"));
        async move { assert_eq!(d.call(OPERATOR, Method::PATCH, &at, Some(to)).await.0, StatusCode::OK) }
    };

    // As it was opened; then its rule is about another database.
    assert!(stays(&plain, false, None).await);
    change(&plain, json!({ "rules": rules("pb", "allow") })).await;
    assert!(!stays(&plain, false, None).await && !stays(&plain, true, None).await, "narrowed");
    // A rule that asks: opened on a person's yes it stays, though the yes was for one request;
    // opened while the rule allowed it, it doesn't.
    assert!(stays(&asks, true, None).await && !stays(&asks, false, None).await);
    change(&asks, json!({ "rules": rules("pb", "ask") })).await;
    assert!(!stays(&asks, true, None).await, "a yes is no yes once the rule is gone");

    // Held to addresses: the one it was opened from is on the list, then it isn't.
    change(&plain, json!({ "rules": rules("pa", "allow"), "ip_allow": ["10.0.0.0/8"] })).await;
    assert!(stays(&plain, false, from("10.1.2.3")).await);
    assert!(!stays(&plain, false, from("192.0.2.1")).await && !stays(&plain, false, None).await);
    change(&plain, json!({ "ip_allow": [] })).await;

    // Its day's reads are used up: the next one asks, and what's open stays.
    let (token, spent) = d.token(json!([{ "product": "postgres", "resources": "*", "quota": { "read": 1 }, "actions": { "read": "allow" } }]), json!({})).await;
    d.call(&token, Method::GET, path, None).await;
    let (_, c) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "GET", "path": path, "token": spent }))).await;
    assert_eq!((c["decision"].as_str(), c["rule"]["kind"].as_str()), (Some("ask"), Some("over_quota")), "{c}");
    assert!(stays(&spent, false, None).await);

    // A person, by their role as it is: an admin of the project, lowered to viewer, then removed.
    // (The gate refuses who hasn't used a passkey before it looks at that: roll apps asks this.)
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let project = p["id"].as_str().unwrap();
    let at = |rest: &str| format!("/v1/workspace/projects/{project}{rest}");
    let (_, inv) = d.as_user("usr_ada", Method::POST, &at("/invites"), Some(json!({ "email": "bob@acme.test", "role": "admin" }))).await;
    let invite = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap();
    assert_eq!(d.as_user("usr_bob", Method::POST, &format!("/v1/workspace/invites/{invite}/accept"), None).await.0, StatusCode::OK);
    let values = format!("/v1/secrets/projects/{project}/environments/development/values");
    let bob_stays = || {
        let (d, values) = (&d, &values);
        async move { d.access.would_let_in("usr_bob", None, false, None, values).await.unwrap() == LetIn::Yes(None) }
    };
    assert!(bob_stays().await);
    assert_eq!(d.as_user("usr_ada", Method::PATCH, &at("/members/usr_bob"), Some(json!({ "role": "viewer" }))).await.0, StatusCode::OK);
    assert!(!bob_stays().await, "a viewer reveals nothing");
    assert_eq!(d.as_user("usr_ada", Method::DELETE, &at("/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    assert!(!bob_stays().await, "removed");

    // Past its own end, which is said apart, and when that was: a command it opened goes on for a
    // while. All else is asked as before it: a used up quota is still no reason, but an address
    // that isn't on its list is, and so are its rules.
    let end = code_sql::now_ms() - 1000;
    let set = |id: &str, change: Value| drop(d.access.store.update(id, &serde_json::from_value(change).unwrap()).unwrap());
    for id in [&plain, &spent] {
        set(id, json!({ "expires_at": end }));
        assert_eq!(d.access.would_let_in(id, None, false, None, path).await.unwrap(), LetIn::RanOut(end));
    }
    set(&plain, json!({ "ip_allow": ["10.0.0.0/8"] }));
    assert_eq!(d.access.would_let_in(&plain, None, false, from("10.1.2.3"), path).await.unwrap(), LetIn::RanOut(end));
    assert_eq!(d.access.would_let_in(&plain, None, false, from("192.0.2.1"), path).await.unwrap(), LetIn::No);
    set(&plain, json!({ "ip_allow": [], "rules": rules("pb", "allow") }));
    assert_eq!(d.access.would_let_in(&plain, None, false, None, path).await.unwrap(), LetIn::No, "narrowed since");
    set(&plain, json!({ "rules": rules("pa", "allow") }));
    // One exchanged from another goes on only while the other still covers it.
    let (parent, parent_id) = d.token(rules("pa", "allow"), json!({})).await;
    let narrowed = rules("pa", "allow").to_string();
    let (_, child) = d
        .form("/v1/access/oauth/token", &[("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"), ("subject_token", &parent), ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token"), ("rules", &narrowed), ("expires_in", "1")])
        .await;
    let child = child["grant_id"].as_str().unwrap().to_string();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let its_end = d.access.store.get(&child).unwrap().expires_at.unwrap();
    assert_eq!(d.access.would_let_in(&child, None, false, None, path).await.unwrap(), LetIn::RanOut(its_end));
    change(&parent_id, json!({ "rules": rules("pb", "allow") })).await;
    assert_eq!(d.access.would_let_in(&child, None, false, None, path).await.unwrap(), LetIn::No);
    // Revoked, whenever it would have ended, or nobody's.
    assert_eq!(d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{plain}"), None).await.0, StatusCode::OK);
    for gone in [plain.as_str(), "grt_nope", "usr_nobody"] {
        assert_eq!(d.access.would_let_in(gone, None, true, None, path).await.unwrap(), LetIn::No, "{gone}");
    }
}

/// What roll apps asks once an upload is all there (`Access::still_lets_in`): about the very request
/// it was, with its method and headers, and as at the moment it began where time decides (a token's
/// end, a rule's hours, a temporary rule). What was taken away since counts whenever that was. The
/// rules it answers with are the ones that hold now.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_is_decided_as_it_began_by_the_rights_there_are_now() {
    use roll_access::Still;
    use roll_auth::scope::{Outcome, Resource, Target};
    let d = Daemon::new(50);
    let began = code_sql::now_ms() - 600_000;
    let plain = axum::http::HeaderMap::new();
    let past_a_freeze = axum::http::HeaderMap::from_iter([(axum::http::HeaderName::from_static("x-roll-override"), "1".parse().unwrap())]);
    let ask = async |who: &str, method: &str, path: &str, headers: &axum::http::HeaderMap, on_a_yes: bool, at: i64| {
        let req = roll_access::decide::GateRequest { method, path, headers, body: None, raw: None, agent: false };
        d.access.still_lets_in(who, None, on_a_yes, None, req, at).await.unwrap()
    };
    let said = |s: &Still| match s {
        Still::Yes(_) => "yes",
        Still::No => "no",
        Still::Gone => "gone",
    };
    let deploys = |env: &str| format!("/v1/apps/services/svc_web/environments/{env}/deploys");
    let (production, staging) = (deploys("production"), deploys("staging"));
    let rules = |id: &str, envs: &[&str], actions: Value| json!([{ "product": "apps", "resources": [{ "id": id }], "environments": envs, "actions": actions }]);
    let all = json!({ "read": "allow", "write": "allow", "deploy": "allow", "reveal": "allow" });
    let set = |id: &str, change: Value| drop(d.access.store.update(id, &serde_json::from_value(change).unwrap()).unwrap());

    let (_, id) = d.token(rules("svc_web", &["production"], all.clone()), json!({})).await;
    let now = async |path: &str| said(&ask(&id, "POST", path, &plain, false, began).await);
    assert_eq!(now(&production).await, "yes");
    assert_eq!(now(&staging).await, "no", "another environment");
    assert_eq!(said(&ask(&id, "POST", &production, &past_a_freeze, false, began).await), "no", "past a freeze is an admin's");
    // Narrowed since: to another service, another environment, to writing without deploying.
    for narrower in [rules("svc_other", &["production"], all.clone()), rules("svc_web", &["staging"], all.clone()), rules("svc_web", &["production"], json!({ "read": "allow", "write": "allow" }))] {
        set(&id, json!({ "rules": narrower }));
        assert_eq!(now(&production).await, "no", "{narrower}");
    }
    // Or by what the product asks for itself.
    set(&id, json!({ "rules": rules("svc_web", &["production"], json!({ "read": "allow", "deploy": "allow" })) }));
    let Still::Yes(Some(rights)) = ask(&id, "POST", &production, &plain, false, began).await else { panic!("it may still deploy") };
    let on = Target::One(Resource { product: "apps".into(), id: Some("svc_web".into()), environment: Some("production".into()), ..Default::default() });
    let holds = |a| rights.scope.outcome(&on, a) == Outcome::Allow;
    assert!(holds(roll_auth::scope::Action::Deploy) && !holds(roll_auth::scope::Action::Reveal) && rights.within.is_none());
    // A rule that asks: only where a person said yes to this one.
    set(&id, json!({ "rules": rules("svc_web", &["production"], json!({ "deploy": "ask" })) }));
    assert_eq!((said(&ask(&id, "POST", &production, &plain, true, began).await), now(&production).await), ("yes", "no"));

    // Its end came meanwhile: as it began it had none. An hour later (`roll_auth::stay`) it's over.
    set(&id, json!({ "rules": rules("svc_web", &["production"], all.clone()), "expires_at": code_sql::now_ms() - 1000 }));
    assert_eq!((now(&production).await, said(&ask(&id, "POST", &production, &plain, false, code_sql::now_ms()).await)), ("yes", "gone"));
    // Narrowed after it ended, or revoked: no matter when it ended.
    set(&id, json!({ "rules": rules("svc_other", &["production"], all.clone()) }));
    assert_eq!(now(&production).await, "no");
    d.access.store.revoke(&id).unwrap();
    assert_eq!(now(&production).await, "gone");
    assert_eq!(said(&ask("grt_nope", "POST", &production, &plain, false, began).await), "gone");
    // A rule for a while, over since.
    let (_, id) = d.token(rules("svc_other", &["production"], all.clone()), json!({})).await;
    let rule: Vec<roll_auth::scope::Rule> = serde_json::from_value(rules("svc_web", &["production"], all.clone())).unwrap();
    let until = code_sql::now_ms() + 60_000;
    d.access.store.remember(&id, &rule, Some(until), "apr_1").unwrap();
    assert_eq!((said(&ask(&id, "POST", &production, &plain, false, until - 1).await), said(&ask(&id, "POST", &production, &plain, false, until).await)), ("yes", "no"));

    // A person who had more rights for a while: over by itself since it began, they count; ended
    // by somebody, they don't.
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "pay" }))).await;
    let project = p["id"].as_str().unwrap().to_string();
    join(&d, "usr_ada", &project, "usr_bob", "bob", "developer").await;
    let key = format!("/v1/secrets/projects/{project}/environments/production/secrets/STRIPE/totp/verify");
    let bob = async |at: i64| said(&ask("usr_bob", "POST", &key, &plain, false, at).await);
    assert_eq!(bob(began).await, "no", "a developer: not production");
    let policy = format!("/v1/workspace/projects/{project}/elevation-policy");
    assert_eq!(d.as_user("usr_ada", Method::PUT, &policy, Some(json!({ "enabled": true, "protected_approvals": 1 }))).await.0, StatusCode::OK);
    let (_, e) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(json!({ "project": project, "role": "admin", "environment": "production", "for": "1h", "reason": "rotate a key" }))).await;
    let elevation = e["id"].as_str().unwrap_or_else(|| panic!("{e}")).to_string();
    assert_eq!(d.as_user("usr_ada", Method::POST, &format!("/v1/access/approvals/{elevation}/approve"), None).await.0, StatusCode::OK);
    let (_, e) = d.as_user("usr_bob", Method::GET, &format!("/v1/access/elevations/{elevation}"), None).await;
    let until = e["until"].as_i64().unwrap();
    assert_eq!((bob(until - 1).await, bob(until).await), ("yes", "no"));
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/elevations/{elevation}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(bob(until - 1).await, "no", "given back");
}

/// A rotated token keeps its id, so what's open is asked about with the secret it was opened with:
/// replaced at once, that one holds nothing open any more; kept for a while, it does until then,
/// and has run out after. The gate says which one a request came with.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_old_secret_opened_ends_when_the_token_is_rotated() {
    use roll_access::hash;
    let d = Daemon::new(50);
    let (cluster, path) = ("/v1/search/clusters/cl_home", "/v1/projects/pa");
    let (first, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "search", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    let asked = async |secret: Option<String>| {
        let secret = secret.map(|hash| roll_auth::TokenSecret { hash: hash.into(), access: None });
        d.access.would_let_in(&id, secret.as_ref(), false, None, path).await.unwrap()
    };
    let rotate = async |how: Value| {
        let (s, out) = d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{id}/rotate"), Some(how)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        out["token"].as_str().unwrap().to_string()
    };
    let (_, seen) = d.call(&first, Method::GET, cluster, None).await;
    assert_eq!(seen["came_with"], json!({ "hash": hash(&first), "access": null }), "{seen}");
    assert_eq!(asked(Some(hash(&first))).await, LetIn::Yes(None));

    let second = rotate(json!({})).await;
    assert_eq!((asked(Some(hash(&first))).await, asked(Some(hash(&second))).await), (LetIn::No, LetIn::Yes(None)));
    let third = rotate(json!({ "keep_old_for_s": 3600 })).await;
    let kept = asked(Some(hash(&second))).await;
    assert!(matches!(kept, LetIn::Yes(Some(at)) if at > code_sql::now_ms() + 3_500_000), "{kept:?}");
    // Rotated again, both older ones have a second left.
    let fourth = rotate(json!({ "keep_old_for_s": 1 })).await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    for old in [&second, &third] {
        let old = asked(Some(hash(old))).await;
        assert!(matches!(old, LetIn::RanOut(at) if at <= code_sql::now_ms()), "{old:?}");
    }
    assert_eq!((asked(Some(hash(&fourth))).await, asked(None).await), (LetIn::Yes(None), LetIn::Yes(None)));
    // One rotated with its grace over is still told from one that was taken away.
    rotate(json!({ "keep_old_for_s": 60 })).await;
    assert!(matches!(asked(Some(hash(&second))).await, LetIn::RanOut(_)));
}

/// A machine client gets another token every hour, and that ends nothing it opened. A new
/// credential does, as for a token: at once (a secret that leaked from CI), or when the old one
/// stops working, whichever of the two its token was got with. A token it revokes by itself ends
/// what that one opened.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_machine_client_opened_ends_with_the_credential_it_had() {
    use roll_auth::{AccessToken, TokenSecret};
    let d = Daemon::new(50);
    let (cluster, path) = ("/v1/search/clusters/cl_home", "/v1/projects/pa");
    let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }, { "product": "search", "resources": "*", "actions": { "read": "allow" } }]);
    let (s, made) = d.call(OPERATOR, Method::POST, "/v1/access/clients", Some(json!({ "name": "ci", "rules": rules }))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let [client, first, id] = [&made["client_id"], &made["client_secret"], &made["grant"]["id"]].map(|v| v.as_str().unwrap().to_string());
    let trade = async |secret: &str| {
        let (s, got) = d.form("/v1/access/oauth/token", &[("grant_type", "client_credentials"), ("client_id", &client), ("client_secret", secret)]).await;
        assert_eq!(s, StatusCode::OK, "{got}");
        got["access_token"].as_str().unwrap().to_string()
    };
    let rotate = async |how: Value| {
        let (s, out) = d.call(OPERATOR, Method::POST, &format!("/v1/access/clients/{client}/rotate"), Some(how)).await;
        assert_eq!(s, StatusCode::OK, "{out}");
        out["client_secret"].as_str().unwrap().to_string()
    };
    // What the gate says a request with `token` came with, as whatever it opens keeps it.
    let open = async |token: &str| {
        let (s, seen) = d.call(token, Method::GET, cluster, None).await;
        assert_eq!(s, StatusCode::OK, "{seen}");
        let with = &seen["came_with"];
        let access = AccessToken { until: with["access"][0].as_i64().unwrap(), generation: with["access"][1].as_i64().unwrap() };
        TokenSecret { hash: with["hash"].as_str().unwrap().into(), access: Some(access) }
    };
    let asked = async |with: &TokenSecret| d.access.would_let_in(&id, Some(with), false, None, path).await.unwrap();
    let hour = |at: LetIn| matches!(at, LetIn::Yes(Some(at)) if at > code_sql::now_ms() + 3_500_000);

    let token = trade(&first).await;
    let opened = open(&token).await;
    assert_eq!(asked(&opened).await, LetIn::Yes(None));
    let past = TokenSecret { hash: "cleaned away".into(), access: Some(AccessToken { until: code_sql::now_ms() - 1, ..opened.access.unwrap() }) };
    assert_eq!(asked(&past).await, LetIn::Yes(None), "its own hour is over");
    let alone = trade(&first).await;
    let by_that_one = open(&alone).await;
    d.form("/v1/access/oauth/revoke", &[("token", &alone)]).await;
    assert_eq!((asked(&by_that_one).await, asked(&opened).await), (LetIn::No, LetIn::Yes(None)));

    let second = rotate(json!({ "keep_old_for_s": 3600 })).await;
    let by_the_old = open(&trade(&first).await).await;
    let by_the_new = open(&trade(&second).await).await;
    assert_eq!(open(&token).await, opened, "a token stays the old credential's");
    assert!(hour(asked(&opened).await) && hour(asked(&by_the_old).await));
    assert_eq!(asked(&by_the_new).await, LetIn::Yes(None));

    let third = rotate(json!({ "keep_old_for_s": 1 })).await;
    assert_eq!(asked(&opened).await, LetIn::No, "that credential stopped with this rotation");
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert!(matches!(asked(&by_the_new).await, LetIn::RanOut(at) if at <= code_sql::now_ms()));

    let leaked = open(&trade(&third).await).await;
    assert_eq!(asked(&leaked).await, LetIn::Yes(None));
    let fourth = rotate(json!({})).await;
    assert_eq!((asked(&leaked).await, asked(&open(&trade(&fourth).await).await).await), (LetIn::No, LetIn::Yes(None)));
}

/// A lookup that failed (which project something is in, what its environment is, whether it's
/// protected) is no refusal: the gate answers 503, which a client tries again, and what's open is
/// neither let in nor turned away by it. What's allowed whatever they'd say still is.
#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_that_failed_refuses_nobody() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let [project, protected] = [(); 2].map(|_| Arc::new(AtomicBool::new(false)));
    let down = |what: &Arc<AtomicBool>| {
        let what = what.clone();
        move || if what.load(Ordering::SeqCst) { Err("the database is down".to_string()) } else { Ok(()) }
    };
    let (in_project, is_protected) = (down(&project), down(&protected));
    // As Postgres does.
    let is_text = |s: &str| if s.contains('\0') { Err("text can't contain NUL characters".to_string()) } else { Ok(()) };
    let d = Daemon::with_resolvers(50, |_| {}, move |r| {
        r.project_fn("previews", move |id| is_text(id).and_then(|()| in_project()).map(|()| id.strip_prefix("pv_in_").map(String::from)));
        r.protected_read_fn("apps", move |_, env| is_text(env).and_then(|()| is_protected()).map(|()| Some(env == "production")));
    });
    let preview = "/v1/previews/pv_in_prj_a";
    let (theirs, theirs_id) = d.token(json!([{ "product": "previews", "resources": [{ "project": "prj_a" }], "actions": { "read": "allow" } }]), json!({})).await;
    let (every, every_id) = d.token(json!([{ "product": "previews", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    let (_, others_id) = d.token(json!([{ "product": "previews", "resources": [{ "project": "prj_b" }], "actions": { "read": "allow" } }]), json!({})).await;
    let exec = |env: &str| format!("/v1/apps/services/svc_web/environments/{env}/exec");
    let (_, dev) = d.token(json!([{ "product": "apps", "resources": "*", "unprotected": true, "actions": { "admin": "allow" } }]), json!({})).await;
    let let_in = async |id: &str, path: &str| d.access.would_let_in(id, None, false, None, path).await.map_err(|e| e.to_string());

    assert_eq!(d.call(&theirs, Method::GET, preview, None).await.0, StatusCode::OK);
    assert_eq!((let_in(&theirs_id, preview).await, let_in(&others_id, preview).await), (Ok(LetIn::Yes(None)), Ok(LetIn::No)));
    assert_eq!((let_in(&dev, &exec("staging")).await, let_in(&dev, &exec("production")).await), (Ok(LetIn::Yes(None)), Ok(LetIn::No)));
    // A NUL is in nobody's id: nothing to look up, so a no, whoever sends how many of them.
    let (s, v) = d.call(&theirs, Method::GET, "/v1/previews/pv_in_%00", None).await;
    assert!(s.is_client_error(), "{s}: {v}");
    assert_eq!((let_in(&theirs_id, "/v1/previews/pv_in_%00").await, let_in(&dev, &exec("sta%00ging")).await), (Ok(LetIn::No), Ok(LetIn::No)));

    project.store(true, Ordering::SeqCst);
    let (s, v) = d.call(&theirs, Method::GET, preview, None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{v}");
    assert_eq!(d.call(&every, Method::GET, preview, None).await.0, StatusCode::OK);
    assert!(let_in(&theirs_id, preview).await.is_err() && let_in(&others_id, preview).await.is_err());
    assert_eq!(let_in(&every_id, preview).await, Ok(LetIn::Yes(None)));

    protected.store(true, Ordering::SeqCst);
    assert!(let_in(&dev, &exec("staging")).await.is_err());
}

/// A fresh second factor for risky approvals (docs/permissions.md, "A fresh second factor"):
/// deleting a protected cluster is approved only with a passkey proof bound to that approval (one
/// made for another approval never decides it), or a code once by someone with no passkey; never
/// with the operator's token, from a chat button (that answers with the dashboard's link), or by
/// someone with neither. The record and the audit row say which factor, never a code. Deleting an
/// unprotected cluster, or reading the protected one, takes none.
#[tokio::test(flavor = "multi_thread")]
async fn risky_approvals_take_a_fresh_factor_bound_to_them() {
    let d = Daemon::new(50);
    for (u, h) in [("usr_root", "root"), ("usr_ana", "ana"), ("usr_ben", "ben")] {
        d.people.add(u, h);
        d.people.set_admin(u, true);
    }
    d.people.5.lock().unwrap().has.extend([("usr_root".to_string(), "passkey"), ("usr_ana".to_string(), "totp")]);
    let (s, _) = d.call(OPERATOR, Method::PUT, "/v1/access/notify", Some(json!({ "chat": { "install": "chi_a", "channel": "C9", "approvers": ["U1"], "people": { "U1": "usr_root" } } }))).await;
    assert_eq!(s, StatusCode::OK);
    let (agent, _) = d.token(json!([{ "product": "search", "resources": "*", "actions": { "delete": "ask", "read": "ask" } }]), json!({})).await;
    let ask = |method: Method, path: &'static str| {
        let (d, agent) = (&d, agent.clone());
        async move {
            let (s, v) = d.call(&agent, method, path, None).await;
            assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
            v["approval"].as_str().unwrap().to_string()
        }
    };
    let approve = |id: &str, proof: Value| {
        let (d, path) = (&d, format!("/v1/access/approvals/{id}/approve"));
        async move { d.as_user("usr_root", Method::POST, &path, Some(json!({ "proof": proof }))).await }
    };

    let risky = ask(Method::DELETE, "/v1/search/clusters/cl_foreign").await;
    let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{risky}"), None).await;
    assert_eq!(a["fresh_factor_required"], true, "{a}");
    // The operator's token, a chat button and a bare approve decide nothing; the chat press is told where.
    let (s, v) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{risky}/approve"), None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("fresh_factor_required")), "{v}");
    let chat = d.access.decide_from_chat(risky.clone(), true, "slack:U1".into(), "chi_a".into()).await.unwrap_err();
    assert!(chat.contains(&format!("/dashboard/access/approvals?id={risky}")), "{chat}");
    assert_eq!(d.as_user("usr_root", Method::POST, &format!("/v1/access/approvals/{risky}/approve"), None).await.1["code"], "fresh_factor_required");
    // Ben has no second factor: refused, and told to add one.
    assert_eq!(d.as_user("usr_ben", Method::POST, &format!("/v1/access/approvals/{risky}/factor"), None).await.1["code"], "no_second_factor");

    // Root's passkey: a proof made for another approval never decides this one.
    let other = ask(Method::DELETE, "/v1/search/clusters/cl_foreign?force=1").await;
    let (_, start) = d.as_user("usr_root", Method::POST, &format!("/v1/access/approvals/{other}/factor"), None).await;
    assert_eq!(start["factor"], "passkey", "{start}");
    let replayed = json!({ "passkey": { "id": start["passkey"]["id"], "credential": { "challenge": start["passkey"]["publicKey"]["challenge"] } } });
    assert_eq!(approve(&risky, replayed.clone()).await.1["code"], "fresh_factor_refused");
    let (_, start) = d.as_user("usr_root", Method::POST, &format!("/v1/access/approvals/{risky}/factor"), None).await;
    let proof = json!({ "passkey": { "id": start["passkey"]["id"], "credential": { "challenge": start["passkey"]["publicKey"]["challenge"] } } });
    let (s, a) = approve(&risky, proof).await;
    assert_eq!((s, a["state"].as_str(), a["fresh_factors"].clone()), (StatusCode::OK, Some("approved"), json!({ "usr_root": "passkey" })), "{a}");
    let approved = |e: &Value| e["route"] == "/v1/access/approvals/{id}/approve" && e["status"] == 200;
    let log = d.audit_until(&format!("/v1/access/audit?source=access&resource={risky}"), |l| l.as_array().is_some_and(|l| l.iter().any(approved))).await;
    let row = log.as_array().unwrap().iter().find(|e| approved(e)).unwrap().clone();
    assert_eq!(row["args"], json!({ "by": "usr_root", "fresh_factor": "passkey" }), "{row}");

    // Ana has no passkey: her app's code approves once.
    let (_, start) = d.as_user("usr_ana", Method::POST, &format!("/v1/access/approvals/{other}/factor"), None).await;
    assert_eq!(start, json!({ "factor": "totp" }));
    let third = ask(Method::DELETE, "/v1/search/clusters/cl_foreign?force=2").await;
    let by_ana = |id: String| {
        let d = &d;
        async move { d.as_user("usr_ana", Method::POST, &format!("/v1/access/approvals/{id}/approve"), Some(json!({ "proof": { "totp": "123456" } }))).await }
    };
    let (s, a) = by_ana(other.clone()).await;
    assert_eq!((s, a["fresh_factors"].clone()), (StatusCode::OK, json!({ "usr_ana": "totp" })), "{a}");
    assert_eq!(by_ana(third).await.1["code"], "fresh_factor_refused", "a code works once");

    // Unprotected, or a read: no factor, approved as ever (from chat too).
    for (method, path) in [(Method::DELETE, "/v1/search/clusters/cl_other"), (Method::GET, "/v1/search/clusters/cl_foreign")] {
        let id = ask(method, path).await;
        let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
        assert!(a.get("fresh_factor_required").is_none(), "{a}");
        d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_a".into()).await.unwrap();
    }
    // An access request for `admin` takes a recent sign-in, which a press can't confirm: told where.
    let (asker, _) = d.token(json!([{ "product": "agents", "resources": "*", "actions": { "read": "ask" } }]), json!({})).await;
    let (_, r) = d.call(&asker, Method::POST, "/v1/access/requests", Some(json!({ "product": "agents", "action": "admin", "resource": "root", "for": "8h", "reason": "to steer" }))).await;
    let id = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let chat = d.access.decide_from_chat(id.clone(), true, "slack:U1".into(), "chi_a".into()).await.unwrap_err();
    assert!(chat.contains(&format!("/dashboard/access/approvals?id={id}")), "{chat}");
}

/// The policy what-if (docs/permissions.md, "What would change"): narrower rules for a token list
/// the requests it would lose and wider ones those it would gain, each decided at its own time by
/// the gate's own decision. A request whose decision would turn on what its row didn't keep (the
/// environment its path named) is `may`, and the answer never carries an argument.
#[tokio::test(flavor = "multi_thread")]
async fn a_simulation_lists_what_a_tokens_new_rules_would_change() {
    let d = Daemon::new(50);
    let pg = |actions: Value| json!({ "product": "postgres", "resources": "*", "actions": actions });
    let secrets = json!({ "product": "secrets", "resources": "*", "actions": { "read": "allow" } });
    let rules = json!([pg(json!({ "read": "allow" })), { "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "delete": "allow" } }, secrets]);
    let (token, grant) = d.token(rules.clone(), json!({})).await;
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pb", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(&token, Method::GET, "/v1/secrets/projects/prj_1/environments/production/secrets", None).await.0, StatusCode::OK);
    // An agent's call: its row keeps its arguments, which no answer repeats.
    let mut req = Request::builder().method(Method::GET).uri("/v1/projects").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: "postgres_list".into(), args: Arc::new(json!({ "note": "hunter2" })), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
    assert_eq!(d.router.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().is_some_and(|l| l.iter().filter(|r| r["method"] != "").count() >= 4)).await;
    let simulate = |rules: Value| d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(json!({ "token": grant, "rules": rules })));
    let row = |out: &Value, route: &str, resource: &str| out["rows"].as_array().unwrap().iter().find(|r| r["route"] == route && r["resource"] == resource).cloned().unwrap_or_else(|| panic!("{route} {resource}: {out}"));

    // Narrower: no delete, and secrets only in staging.
    let (s, out) = simulate(json!([pg(json!({ "read": "allow" })), { "product": "secrets", "resources": "*", "environments": ["staging"], "actions": { "read": "allow" } }])).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    let lost = row(&out, "DELETE /v1/projects/{id}", "pa");
    assert_eq!((&lost["was"], &lost["would_be"], &lost["grant"], &lost["rule_was"]["index"]), (&json!("allow"), &json!("deny"), &json!(grant), &json!(1)), "{out}");
    let may = row(&out, "GET /v1/secrets/projects/{project}/environments/{env}/secrets", "prj_1");
    assert_eq!((&may["was"], &may["would_be"]), (&json!("allow"), &json!("may")), "{out}");
    assert_eq!((&out["totals"]["lost"], &out["totals"]["gained"], &out["totals"]["may"], &out["capped"]), (&json!(1), &json!(0), &json!(1), &json!(false)), "{out}");
    assert!(!out.to_string().contains("hunter2"), "no argument in an answer: {out}");

    // Wider: delete anything.
    let (_, out) = simulate(json!([pg(json!({ "read": "allow", "delete": "allow" })), secrets])).await;
    let gained = row(&out, "DELETE /v1/projects/{id}", "pb");
    assert_eq!((&gained["was"], &gained["would_be"]), (&json!("deny"), &json!("allow")), "{out}");
    assert_eq!((&out["totals"]["gained"], &out["totals"]["lost"], &out["totals"]["may"]), (&json!(1), &json!(0), &json!(0)), "{out}");
    // The same rules change nothing.
    let (_, out) = simulate(rules).await;
    assert_eq!(out["totals"]["changed"], json!(0), "{out}");
}

/// A guardrail limited to an environment or a folder of a product whose requests don't say one can't
/// be told from one that isn't about the request. A new one is refused, saying what to write
/// instead; one saved before holds everything it might be about, says why in the refusal, and holds
/// up no other change of the policy.
#[tokio::test(flavor = "multi_thread")]
async fn a_guardrail_roll_cant_tell_the_limits_of_holds_all_it_might_be_about() {
    let d = Daemon::new(0);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let put = |by: &'static str, never: Value, days: u32| {
        let d = &d;
        async move {
            let body = Some(json!({ "never": never, "max_days": days }));
            if by == OPERATOR { d.call(OPERATOR, Method::PUT, "/v1/access/policy", body).await } else { d.as_user(by, Method::PUT, "/v1/access/policy", body).await }
        }
    };
    let production = |product: &str| json!({ "product": product, "actions": ["delete"], "environments": ["production"] });
    let (token, grant) = d.token(json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    for (entry, says) in [
        (production("postgres"), "name the project or the resources instead"),
        (production("*"), "one entry for each product"),
        (json!({ "product": "apps", "actions": ["delete"], "paths": ["/api"] }), "leave paths out"),
    ] {
        let (s, e) = put(OPERATOR, json!([entry]), 90).await;
        assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains(says), "{e}");
        let (s, e) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(json!({ "policy": { "never": [entry] } }))).await;
        assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains(says), "{e}");
    }
    assert_eq!(put(OPERATOR, json!([production("apps"), production("secrets")]), 90).await.0, StatusCode::OK);

    // Saved before roll looked.
    let was = json!([production("postgres")]);
    d.access.store.set_setting("policy", &json!({ "never": was })).unwrap();
    assert_eq!(put("usr_root", was.clone(), 60).await.0, StatusCode::OK, "an admin changes something else, the entry as it was");
    assert_eq!(put("usr_root", json!([was[0], production("redis")]), 60).await.0, StatusCode::BAD_REQUEST, "a second one like it");
    let said = "roll can't tell the environment of anything in postgres, so this guardrail holds whatever the environment";
    for (s, out) in [d.call(&token, Method::DELETE, "/v1/projects/pa", None).await, d.as_user("usr_root", Method::DELETE, "/v1/projects/pa", None).await] {
        assert!((s, out["code"].as_str()) == (StatusCode::FORBIDDEN, Some("policy_never")) && out["error"].as_str().unwrap().contains(said), "{out}");
    }
    let asked = |path: &'static str| {
        let (d, grant) = (&d, grant.clone());
        async move { d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "DELETE", "path": path, "token": grant }))).await.1 }
    };
    let c = asked("/v1/projects/pa").await;
    assert!(c["decision"] == "deny" && c.to_string().contains(said), "{c}");
    // Only what it names: another action, another product.
    assert_eq!(d.call(&token, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    assert_eq!(asked("/v1/redis/databases/rdb_a").await["decision"], "allow");

    // One for every product holds production where a request says its environment, and all elsewhere.
    d.access.store.set_setting("policy", &json!({ "never": [production("*")] })).unwrap();
    assert_eq!(put(OPERATOR, json!([production("*")]), 90).await.0, StatusCode::OK);
    for (path, decision) in [("/v1/apps/services/svc_a/environments/production", "deny"), ("/v1/apps/services/svc_a/environments/staging", "allow"), ("/v1/redis/databases/rdb_a", "deny")] {
        let c = asked(path).await;
        assert_eq!(c["decision"], decision, "{path}: {c}");
    }
}

/// A guardrail simulated lists the requests it would refuse, an admin's too unless the policy
/// exempts admins; simulating is an admin's (it reads every grant's requests).
#[tokio::test(flavor = "multi_thread")]
async fn a_simulated_guardrail_lists_what_it_would_refuse() {
    let d = Daemon::new(50);
    let (token, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&token, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    assert_eq!(d.as_user("usr_root", Method::DELETE, "/v1/projects/pb", None).await.0, StatusCode::OK);
    d.audit_until("/v1/access/audit?action=delete", |l| l.as_array().is_some_and(|l| l.len() >= 2)).await;
    let change = json!({ "policy": { "never": [{ "product": "postgres", "actions": ["delete"] }] }, "days": 1 });
    let refused = |out: &Value| {
        let mut who: Vec<String> = out["rows"].as_array().unwrap().iter().inspect(|r| assert_eq!((&r["was"], &r["would_be"], &r["rule_would_be"]["kind"]), (&json!("allow"), &json!("deny"), &json!("never")), "{out}")).map(|r| r["grant"].as_str().or(r["user"].as_str()).unwrap().to_string()).collect();
        who.sort();
        who
    };
    let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(change.clone())).await;
    assert_eq!(s, StatusCode::OK, "{out}");
    assert_eq!(refused(&out), vec![grant.clone(), "usr_root".to_string()], "{out}");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "exempt_admins": true }))).await.0, StatusCode::OK);
    let (_, out) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(change.clone())).await;
    assert_eq!(refused(&out), vec![grant.clone()], "an exempt admin passes: {out}");

    // Below admin, nobody simulates: a token that reads access, a person who isn't an admin.
    let (reader, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&reader, Method::POST, "/v1/access/simulate", Some(change.clone())).await.0, StatusCode::FORBIDDEN);
    d.people.add("usr_bob", "bob");
    assert_eq!(d.as_user("usr_bob", Method::POST, "/v1/access/simulate", Some(change.clone())).await.0, StatusCode::FORBIDDEN);
    let (admin, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&admin, Method::POST, "/v1/access/simulate", Some(change)).await.0, StatusCode::OK);
}

/// docs/permissions.md, "Sponsors, suspending and access reviews": an operator's token has no
/// sponsor until an admin names a person who can sign in (a person's own token takes none); its
/// sponsor or an admin suspends it, and it's refused with 401 `suspended` from its next request,
/// kept whole; whoever doesn't answer for it can't; resumed, it works again at once. An admin's
/// suspension is an admin's to lift.
#[tokio::test]
async fn a_suspended_token_is_refused_at_once_and_works_again_when_resumed() {
    let d = Daemon::new(50);
    for (u, h) in [("usr_sam", "sam"), ("usr_eve", "eve"), ("usr_alice", "alice")] {
        d.people.add(u, h);
    }
    let (tok, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    let at = |what: &str| format!("/v1/access/tokens/{id}/{what}");
    let (_, check) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert!(check.to_string().contains("no_sponsor"), "nobody answers for it yet: {check}");

    // Only an admin names its sponsor, and only someone who can sign in.
    assert_eq!(d.as_user("usr_sam", Method::PUT, &at("sponsor"), Some(json!({ "sponsor": "usr_sam" }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::PUT, &at("sponsor"), Some(json!({ "sponsor": "usr_gone" }))).await.0, StatusCode::BAD_REQUEST);
    let (s, g) = d.call(OPERATOR, Method::PUT, &at("sponsor"), Some(json!({ "sponsor": "usr_sam" }))).await;
    assert_eq!((s, &g["sponsor"]), (StatusCode::OK, &json!("usr_sam")), "{g}");
    // A person's own token is theirs: it takes no sponsor.
    let (s, mine) = d.as_user("usr_alice", Method::POST, "/v1/access/tokens", Some(json!({ "name": "mine", "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{mine}");
    assert!(mine["grant"]["sponsor"].is_null(), "{mine}");
    let theirs = mine["grant"]["id"].as_str().unwrap();
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/access/tokens/{theirs}/sponsor"), Some(json!({ "sponsor": "usr_sam" }))).await.0, StatusCode::CONFLICT);

    // Someone who neither owns nor sponsors it doesn't see it; a token of no person's suspends only
    // what it covers.
    assert_eq!(d.as_user("usr_eve", Method::POST, &at("suspend"), None).await.0, StatusCode::NOT_FOUND);
    let (manager, _) = d.token(json!([{ "product": "access", "resources": "*", "actions": { "admin": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&manager, Method::POST, &at("suspend"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);

    // Its sponsor suspends it: refused at once, everything kept, the change audited.
    let (s, g) = d.as_user("usr_sam", Method::POST, &at("suspend"), Some(json!({ "note": "looking into a leak" }))).await;
    assert_eq!((s, &g["suspended"]["why"]), (StatusCode::OK, &json!("person")), "{g}");
    let (s, refused) = d.call(&tok, Method::GET, "/v1/projects", None).await;
    assert_eq!((s, &refused["code"]), (StatusCode::UNAUTHORIZED, &json!("suspended")), "{refused}");
    assert_eq!(d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await.1["rules"][0]["product"], "postgres", "kept whole");
    let (_, sams) = d.as_user("usr_sam", Method::GET, "/v1/access/checkup", None).await;
    assert!(sams["tokens"].as_array().unwrap().iter().any(|e| e["grant"]["id"] == id.as_str() && e["findings"][0]["kind"] == "suspended"), "its sponsor's attention list: {sams}");
    d.audit_until(&format!("/v1/access/audit?grant={id}"), |l| l.as_array().is_some_and(|a| a.iter().any(|e| e["decision"] == "suspend"))).await;
    assert_eq!(d.as_user("usr_sam", Method::POST, &at("suspend"), None).await.0, StatusCode::CONFLICT, "already");

    // Resumed by its sponsor, it works again at once.
    assert_eq!(d.as_user("usr_sam", Method::POST, &at("resume"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);

    // An admin's suspension: its sponsor can't lift it, a token never resumes one, an admin does.
    assert_eq!(d.call(OPERATOR, Method::POST, &at("suspend"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(d.as_user("usr_sam", Method::POST, &at("resume"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(&manager, Method::POST, &at("resume"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(d.call(OPERATOR, Method::POST, &at("resume"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
}

/// docs/permissions.md, "Org admins": an org's admin lists, suspends and revokes the tokens inside
/// the org, whoever made them; one also reaching a project outside it isn't there for them (404);
/// they never resume (403), its owner does; losing the role ends it on the next request.
#[tokio::test]
async fn an_org_admin_stops_the_tokens_inside_their_org() {
    let d = Daemon::new(50);
    for (u, h) in [("usr_ann", "ann"), ("usr_bob", "bob"), ("usr_cat", "cat")] {
        d.people.add(u, h);
    }
    let ann = roll_workspace::Actor { id: "usr_ann".into(), user: Some("usr_ann".into()), ..Default::default() };
    let org = d.workspace.create_org(&ann, Some("usr_ann"), "acme", None).unwrap();
    let (invite, _) = d.workspace.org_invite(&roll_workspace::Actor::operator(), "acme", None, Some("bob@acme.test"), "admin").unwrap();
    d.workspace.answer_org_invite("usr_bob", &invite.id, true, None).unwrap();
    let inside = d.workspace.create(&org.id, "web", "", None).unwrap().id;
    let outside = d.workspace.create("", "ops", "", None).unwrap().id;
    let rule = |p: &str| json!({ "product": "secrets", "resources": [{ "project": p }], "actions": { "read": "allow" } });
    let mut made = vec![];
    for (name, rules) in [("ci", json!([rule(&inside)])), ("wide", json!([rule(&inside), rule(&outside)]))] {
        let (s, g) = d.as_user("usr_cat", Method::POST, "/v1/access/tokens", Some(json!({ "name": name, "rules": rules }))).await;
        assert_eq!(s, StatusCode::CREATED, "{g}");
        made.push(g["grant"]["id"].as_str().unwrap().to_string());
    }
    let (ci, wide) = (made[0].clone(), made[1].clone());
    let at = |id: &str, what: &str| format!("/v1/access/tokens/{id}/{what}");

    // bob runs acme: he sees cat's token inside it, not the one reaching further; cat doesn't run it.
    let (s, page) = d.as_user("usr_bob", Method::GET, "/v1/access/tokens?org=acme", None).await;
    let ids: Vec<&str> = page["tokens"].as_array().unwrap().iter().filter_map(|g| g["id"].as_str()).collect();
    assert_eq!((s, ids), (StatusCode::OK, vec![ci.as_str()]), "{page}");
    assert_eq!(d.as_user("usr_cat", Method::GET, "/v1/access/tokens?org=acme", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_bob", Method::POST, &at(&wide, "suspend"), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/tokens/{wide}"), None).await.0, StatusCode::NOT_FOUND);

    // He suspends it, named with the org in the audit log; he can't resume it, its owner can.
    let (s, g) = d.as_user("usr_bob", Method::POST, &at(&ci, "suspend"), None).await;
    assert_eq!((s, &g["suspended"]["why"], &g["suspended"]["by"]), (StatusCode::OK, &json!("org_admin"), &json!("usr_bob")), "{g}");
    d.audit_until(&format!("/v1/access/audit?grant={ci}"), |l| l.as_array().is_some_and(|a| a.iter().any(|e| e["decision"] == "suspend" && e["args"]["by"] == "usr_bob" && e["args"]["org"] == org.id.as_str()))).await;
    let (s, _) = d.as_user("usr_bob", Method::POST, &at(&ci, "resume"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(d.as_user("usr_cat", Method::POST, &at(&ci, "resume"), None).await.0, StatusCode::OK);

    // Demoted to member, the next request is a stranger's.
    d.workspace.set_org_role(&roll_workspace::Actor::operator(), "acme", "usr_bob", "member").unwrap();
    assert_eq!(d.as_user("usr_bob", Method::GET, "/v1/access/tokens?org=acme", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_bob", Method::DELETE, &format!("/v1/access/tokens/{ci}"), None).await.0, StatusCode::NOT_FOUND);
    let (s, g) = d.as_user("usr_ann", Method::DELETE, &format!("/v1/access/tokens/{ci}"), None).await;
    assert_eq!((s, g["revoked_at"].is_number()), (StatusCode::OK, true), "an owner revokes it: {g}");
}

/// docs/permissions.md, "Access reviews": with the policy's `reviews`, a sponsored token due for
/// review is on its sponsor's attention list and alert feed once; confirming starts the clock
/// again; a review missed by a quarter of the period suspends it (never revokes), with an alert;
/// its sponsor's confirmation brings it back.
#[tokio::test]
async fn a_missed_access_review_suspends_the_token_with_an_alert() {
    let d = Daemon::new(50);
    d.people.add("usr_sam", "sam");
    let (tok, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]), json!({})).await;
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "reviews": { "every_days": 0 } }))).await.0, StatusCode::BAD_REQUEST);
    let (s, p) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "reviews": { "every_days": 4 } }))).await;
    assert!(s == StatusCode::OK && p["reviews"]["since"].is_i64(), "{p}");
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/access/tokens/{id}/sponsor"), Some(json!({ "sponsor": "usr_sam" }))).await.0, StatusCode::OK);
    let (now, day) = (code_sql::now_ms(), 86_400_000);
    assert_eq!(d.access.review_scan_at(now).unwrap(), (0, 0), "not due yet");

    // Due: its sponsor hears once, and it's on their attention list.
    assert_eq!(d.access.review_scan_at(now + 4 * day + 1000).unwrap(), (1, 0));
    assert_eq!(d.access.review_scan_at(now + 4 * day + 2000).unwrap(), (0, 0), "once per due date");
    let (_, feed) = d.as_user("usr_sam", Method::GET, "/v1/access/alerts?after=0", None).await;
    assert!(feed["events"].as_array().unwrap().iter().any(|e| e["kind"] == "review_due" && e["grant"] == id.as_str()), "{feed}");
    // Confirming starts the clock again (and it's news again when due again).
    let before = d.call(OPERATOR, Method::GET, &format!("/v1/access/tokens/{id}"), None).await.1["reviewed_at"].as_i64().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let (s, g) = d.as_user("usr_sam", Method::POST, &format!("/v1/access/tokens/{id}/confirm"), None).await;
    let confirmed = g["reviewed_at"].as_i64().unwrap();
    assert!(s == StatusCode::OK && confirmed > before, "{g}");
    // From when it was confirmed, not `now`: a loaded run takes seconds to get here.
    assert_eq!(d.access.review_scan_at(confirmed + 4 * day + 1000).unwrap(), (1, 0));

    // Missed: past due and the grace (a day), it's suspended, not revoked, and the alerts say so.
    assert_eq!(d.access.review_scan_at(confirmed + 5 * day + 1000).unwrap(), (0, 1));
    let (s, refused) = d.call(&tok, Method::GET, "/v1/projects", None).await;
    assert_eq!((s, &refused["why"]), (StatusCode::UNAUTHORIZED, &json!("review_missed")), "{refused}");
    let (_, ops) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
    assert!(ops["events"].as_array().unwrap().iter().any(|e| e["kind"] == "suspended" && e["why"] == "review_missed" && e["grant"] == id.as_str()), "{ops}");
    // Its sponsor confirms it, and it works again.
    assert_eq!(d.as_user("usr_sam", Method::POST, &format!("/v1/access/tokens/{id}/confirm"), None).await.0, StatusCode::OK);
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
}

/// docs/permissions.md, "Sponsors": when a sponsor can no longer sign in, every token they sponsor
/// is suspended (one they don't sponsor isn't), with an alert, until an admin names a new sponsor,
/// which resumes it. Someone who only lost admin still answers for theirs.
#[tokio::test]
async fn a_sponsors_offboarding_suspends_what_they_sponsor() {
    let d = Daemon::new(50);
    d.people.add("usr_sam", "sam");
    let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }]);
    let (tok, id) = d.token(rules.clone(), json!({})).await;
    let (other, _) = d.token(rules, json!({})).await;
    assert_eq!(d.call(OPERATOR, Method::PUT, &format!("/v1/access/tokens/{id}/sponsor"), Some(json!({ "sponsor": "usr_sam" }))).await.0, StatusCode::OK);
    let a = d.access.clone();
    assert_eq!(tokio::task::spawn_blocking(move || a.sponsor_offboarded("usr_sam")).await.unwrap().unwrap(), 0, "sam can still sign in");

    d.people.remove("usr_sam");
    let a = d.access.clone();
    assert_eq!(tokio::task::spawn_blocking(move || a.sponsor_offboarded("usr_sam")).await.unwrap().unwrap(), 1);
    let (s, refused) = d.call(&tok, Method::GET, "/v1/projects", None).await;
    assert_eq!((s, &refused["why"]), (StatusCode::UNAUTHORIZED, &json!("sponsor_offboarded")), "{refused}");
    assert_eq!(d.call(&other, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    let (_, ops) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
    assert!(ops["events"].as_array().unwrap().iter().any(|e| e["kind"] == "suspended" && e["why"] == "sponsor_offboarded" && e["grant"] == id.as_str()), "{ops}");

    // A new sponsor answers for it: it works again.
    d.people.add("usr_ada", "ada");
    let (s, g) = d.call(OPERATOR, Method::PUT, &format!("/v1/access/tokens/{id}/sponsor"), Some(json!({ "sponsor": "usr_ada" }))).await;
    assert!(s == StatusCode::OK && g["suspended"].is_null(), "{g}");
    assert_eq!(d.call(&tok, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
}

/// docs/permissions.md, "Suspending a grant": a request held for an approval is refused once its
/// token is suspended or revoked while it waits, whoever approves it then; the approval ends with
/// the token, and its card says why.
#[tokio::test]
async fn a_held_request_is_refused_once_its_token_is_suspended_or_revoked() {
    for stop in ["suspend", "revoke"] {
        let d = Daemon::new(5000);
        let (token, id) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
        let pending = || async {
            for _ in 0..200 {
                let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
                if let Some(a) = list.as_array().and_then(|l| l.first()) {
                    return a["id"].as_str().unwrap().to_string();
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("no approval appeared");
        };
        let req = d.call(&token, Method::DELETE, "/v1/projects/pa", None);
        let decide = async {
            let approval = pending().await;
            let stopped = match stop {
                "suspend" => d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{id}/suspend"), None).await,
                _ => d.call(OPERATOR, Method::DELETE, &format!("/v1/access/tokens/{id}"), None).await,
            };
            assert_eq!(stopped.0, StatusCode::OK, "{stop}: {}", stopped.1);
            // An approver clicks afterwards: nothing runs.
            let approved = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{approval}/approve"), None).await;
            (approval, approved)
        };
        let ((s, out), (approval, (approved, _))) = tokio::join!(req, decide);
        let code = if stop == "suspend" { "suspended" } else { "invalid_token" };
        assert_eq!((s, out["code"].as_str()), (StatusCode::UNAUTHORIZED, Some(code)), "{stop}: {out}");
        assert_eq!(approved, StatusCode::CONFLICT, "{stop}: the approval ended with its token");
        let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{approval}"), None).await;
        assert_eq!(a["state"], "expired", "{a}");
        assert!(a["reason"].as_str().is_some_and(|r| r.contains(if stop == "suspend" { "suspended" } else { "revoked" })), "{a}");
    }
}

/// docs/permissions.md, "Suspending a grant": a held request is decided again as the gate would
/// decide it once its approval comes. Its person disabled while it waited (an admin's token, kim's),
/// a `never` added, or its rules narrowed: refused as the gate would refuse it now, whoever
/// approved. And disabling a person ends their own tokens' pending approvals, its card saying why.
#[tokio::test]
async fn a_held_request_is_decided_again_after_its_wait() {
    for change in ["disabled", "never", "narrowed"] {
        let d = Daemon::new(5000);
        let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask", "read": "allow" } }]);
        let (token, id) = if change == "disabled" {
            d.people.add("usr_kim", "kim");
            d.people.set_admin("usr_kim", true);
            let (s, made) = d.as_user("usr_kim", Method::POST, "/v1/access/tokens", Some(json!({ "name": "kim's", "rules": rules }))).await;
            assert_eq!(s, StatusCode::CREATED, "{made}");
            (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string())
        } else {
            d.token(rules, json!({})).await
        };
        let pending = |n: usize| {
            let d = &d;
            async move {
                for _ in 0..200 {
                    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/approvals?state=pending", None).await;
                    let ids: Vec<String> = list.as_array().into_iter().flatten().map(|a| a["id"].as_str().unwrap().to_string()).collect();
                    if ids.len() >= n {
                        return ids;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                panic!("no approval appeared");
            }
        };
        let req = d.call(&token, Method::DELETE, "/v1/projects/pa", None);
        let decide = async {
            let approval = pending(1).await.remove(0);
            let changed = match change {
                "disabled" => {
                    d.people.remove("usr_kim");
                    (StatusCode::OK, Value::Null)
                }
                "never" => d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [{ "product": "postgres", "actions": ["delete"] }] }))).await,
                _ => d.call(OPERATOR, Method::PATCH, &format!("/v1/access/tokens/{id}"), Some(json!({ "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] }))).await,
            };
            assert_eq!(changed.0, StatusCode::OK, "{change}: {}", changed.1);
            let approved = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{approval}/approve"), None).await;
            assert_eq!(approved.0, StatusCode::OK, "{change}: {}", approved.1);
        };
        let ((s, out), ()) = tokio::join!(req, decide);
        let want = match change {
            "disabled" => (StatusCode::UNAUTHORIZED, "invalid_token"),
            "never" => (StatusCode::FORBIDDEN, "policy_never"),
            _ => (StatusCode::FORBIDDEN, "forbidden"),
        };
        assert_eq!((s, out["code"].as_str().unwrap_or_default()), want, "{change}: {out}");
        if change != "disabled" {
            continue;
        }
        // kim's next held request, then kim offboarded: the approval ends with them.
        d.people.add("usr_kim", "kim");
        d.people.set_admin("usr_kim", true);
        let req = d.call(&token, Method::DELETE, "/v1/projects/pb", None);
        let offboard = async {
            let approval = pending(1).await.remove(0);
            d.people.remove("usr_kim");
            assert_eq!(d.access.person_offboarded("usr_kim").unwrap(), 1);
            let (_, a) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{approval}"), None).await;
            assert_eq!(a["state"], "expired", "{a}");
            assert!(a["reason"].as_str().is_some_and(|r| r.contains("can't sign in")), "{a}");
        };
        let ((s, _), ()) = tokio::join!(req, offboard);
        assert_ne!(s, StatusCode::OK);
    }
}

/// What a product asks before acting for an agent (roll apps' rollback with its data, asked
/// through roll's MCP server, before it rewinds each database) meets the policy's agent rules, as
/// the agent calling the restore route itself would: an agents-only `never` and `agents_ask`
/// refuse it before anything changes, while the same token's own (non-agent) request passes.
#[tokio::test(flavor = "multi_thread")]
async fn acting_for_an_agent_meets_the_agents_only_rules() {
    let d = Daemon::new(50);
    let (_, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "allow" } }]), json!({})).await;
    let restore = "/v1/projects/pa";
    assert!(d.access.acting_may(&grant, true, "DELETE", restore, None).await, "no agent rule yet");
    let never = json!({ "never": [{ "product": "postgres", "actions": ["delete"], "agents_only": true }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(never)).await.0, StatusCode::OK);
    assert!(!d.access.acting_may(&grant, true, "DELETE", restore, None).await, "an agents-only never holds an agent's rollback");
    assert!(d.access.acting_may(&grant, false, "DELETE", restore, None).await, "the token's own request isn't an agent's");
    let ask = json!({ "agents_ask": [{ "product": "postgres", "actions": ["delete"] }] });
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(ask)).await.0, StatusCode::OK);
    assert!(!d.access.acting_may(&grant, true, "DELETE", restore, None).await, "agents_ask: an ask is a no");
    assert!(d.access.acting_may(&grant, false, "DELETE", restore, None).await);
}

/// The `unusual` alerts on the operator's feed so far.
async fn unusual_alerts(d: &Daemon, at_least: usize) -> Vec<Value> {
    let mut found = Vec::new();
    for _ in 0..50 {
        let (_, feed) = d.call(OPERATOR, Method::GET, "/v1/access/alerts?after=0", None).await;
        found = feed["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "unusual").cloned().collect();
        if found.len() >= at_least {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    found
}

/// Unusual behaviour (docs/permissions.md, "Unusual behaviour"): nothing a token does in its first
/// week is unusual. After it, its first delete on a product in 30 days is an `unusual` alert, told
/// once a day per kind, and the request goes on (alert only by default); so is a day's count that
/// reaches 10 times its median day and at least 100.
#[tokio::test(flavor = "multi_thread")]
async fn a_tokens_unusual_requests_are_told_after_its_first_week() {
    let d = Daemon::new(50);
    let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "allow" } }]);
    let (old, grant) = d.token(rules.clone(), json!({})).await;
    let reads: Vec<(i64, &str, &str, i64)> = (1..=10).map(|ago| (ago, "postgres", "read", 1)).collect();
    d.access.store.age_for_tests(&grant, 10, &reads).unwrap();
    let (young, young_id) = d.token(rules.clone(), json!({})).await;
    assert_eq!(d.call(&young, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    for _ in 0..2 {
        assert_eq!(d.call(&old, Method::DELETE, "/v1/projects/pa", None).await.0, StatusCode::OK);
    }
    let told = unusual_alerts(&d, 1).await;
    assert_eq!(told.len(), 1, "{told:?}");
    let a = &told[0];
    assert_eq!((a["grant"].as_str(), a["unusual"].as_str(), a["product"].as_str(), a["action"].as_str(), a["asks"].as_bool()), (Some(grant.as_str()), Some("action"), Some("postgres"), Some("delete"), Some(false)), "{a}");
    assert!(told.iter().all(|a| a["grant"] != young_id.as_str()), "{told:?}");
    // A read a day for ten days, and 99 today: the 100th is a spike.
    let (busy, busy_id) = d.token(rules, json!({})).await;
    let mut reads: Vec<(i64, &str, &str, i64)> = (1..=10).map(|ago| (ago, "postgres", "read", 1)).collect();
    reads.push((0, "postgres", "read", 99));
    d.access.store.age_for_tests(&busy_id, 10, &reads).unwrap();
    assert_eq!(d.call(&busy, Method::GET, "/v1/projects", None).await.0, StatusCode::OK);
    let told = unusual_alerts(&d, 2).await;
    let spike = told.iter().find(|a| a["grant"] == busy_id.as_str()).unwrap_or_else(|| panic!("{told:?}"));
    assert_eq!((spike["unusual"].as_str(), spike["today"].as_u64(), spike["median"].as_u64(), spike["threshold"].as_u64()), (Some("spike"), Some(100), Some(1), Some(100)), "{spike}");
}

/// With the policy's `unusual: "ask"`, a token's unusual request asks a person, and `/check` says
/// so first; a yes runs it, and lets the same through for the rest of the day. The alert and the
/// approval's `unusual` name what was new, never a value from the request. A person's own session
/// is never held.
#[tokio::test(flavor = "multi_thread")]
async fn an_unusual_request_asks_when_the_policy_says() {
    let d = Daemon::new(50);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "unusual": "ask" }))).await.0, StatusCode::OK);
    let (token, grant) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
    d.access.store.age_for_tests(&grant, 10, &[(1, "postgres", "read", 3)]).unwrap();
    let path = "/v1/endpoints/ep_pa/query";
    let write = json!({ "sql": "update users set password = 'hunter2'" });
    let (_, c) = d.call(&token, Method::POST, "/v1/access/check", Some(json!({ "method": "POST", "path": path, "body": write }))).await;
    assert_eq!((c["decision"].as_str(), c["unusual"][0]["unusual"].as_str()), (Some("ask"), Some("action")), "{c}");
    let (s, out) = d.call(&token, Method::POST, path, Some(write.clone())).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{out}");
    assert!(out["unusual"].as_str().is_some_and(|w| w.contains("first write on postgres")), "{out}");
    let id = out["approval"].as_str().unwrap().to_string();
    let (s, approved) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await;
    assert_eq!((s, approved["unusual"].is_string(), approved["asked_because"]["kind"].as_str()), (StatusCode::OK, true, Some("unusual")), "{approved}");
    assert_eq!(d.send(&token, Method::POST, path, Some(write.clone()), &[("x-roll-approval", &id)]).await.0, StatusCode::OK);
    // The yes covers the rest of the day.
    assert_eq!(d.call(&token, Method::POST, path, Some(json!({ "sql": "insert into t values (2)" }))).await.0, StatusCode::OK);
    let told = unusual_alerts(&d, 1).await;
    assert_eq!((told.len(), told[0]["asks"].as_bool()), (1, Some(true)), "{told:?}");
    // (The approval's `args` show the person the body, as every approval's do.)
    assert!(!format!("{told:?}{}", approved["unusual"]).contains("hunter2"), "{told:?} {approved}");
    let asked = |e: &Value| e["decision"] == "ask (unusual)" && e["approval"] == id.as_str();
    let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().is_some_and(|l| l.iter().any(asked))).await;
    assert!(log.as_array().is_some_and(|l| l.iter().any(asked)), "{log}");
    // A person signed in is never unusual: their first project and its first preview go on.
    d.people.add("usr_ada", "ada");
    let (s, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "web" }))).await;
    assert!(s.is_success(), "{p}");
    assert_eq!(d.as_user("usr_ada", Method::GET, &format!("/v1/previews/pv_in_{}", p["id"].as_str().unwrap()), None).await.0, StatusCode::OK);
}

/// A rotated deployment key (docs/permissions.md, "Key rotation"): what roll-access keeps sealed
/// with it and never writes again (an audit sink's secret, an MCP Events webhook's, the gateway's
/// upstream credential, hook secret and a person's tokens) is moved onto the current key; the
/// admins' checkup says when. A node not yet restarted still seals with the old key, and says so in
/// its heartbeat: "all" waits until it can't be live, and for a pass that starts after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rotated_key_reseals_what_access_keeps_under_the_new_key() {
    use code_review::secret::Sealer;
    use roll_access::reseal::{EVENT_SUB, SINK, UPSTREAM, aad};
    use roll_access::upstreams::{hook_bound, tokens_bound};
    use roll_keyring::DeploymentKeys;
    let (old, new) = ("0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210");
    let rotated = DeploymentKeys::new(zeroize::Zeroizing::new(new.into()), Some(zeroize::Zeroizing::new(old.into())), None).unwrap();
    let d = Daemon::with(50, |c| c.sealer = Some(Sealer::with_keys(&rotated).unwrap()));
    // Written before the rotation: sealed with the old key alone.
    let before = Sealer::new(old).unwrap();
    let values = [
        ("audit_sinks", "secret", aad(SINK, "snk_1"), "sink-signing-secret"),
        ("mcp_event_subs", "secret", aad(EVENT_SUB, "evs_1"), "whsec_events"),
        ("mcp_upstreams", "cred_sealed", aad(UPSTREAM, "mcpu_1"), "upstream-api-key"),
        ("mcp_upstreams", "hook_sealed", aad(UPSTREAM, &hook_bound("mcpu_1")), "hook-secret"),
        ("mcp_upstream_connections", "sealed", aad(UPSTREAM, &tokens_bound("mcpu_1", "usr_ada", "https://as.example")), "{\"access\":\"at\"}"),
    ];
    let sealed: Vec<String> = values.iter().map(|(_, _, aad, v)| before.seal(aad, v)).collect();
    d.access
        .store
        .db_for_tests()
        .write(|c| {
            use code_sql::params;
            c.execute("INSERT INTO audit_sinks (id, url, secret, cursor_at, cursor_id, status, running_until, retry_at, created_at, created_by) VALUES ('snk_1', 'https://siem.example', ?, 0, '', 'ok', 0, 0, 0, 'operator')", [&sealed[0]])?;
            c.execute("INSERT INTO mcp_event_subs (id, grant_id, name, arguments, url, secret, cursor, lockdown, expires_at, created_at) VALUES ('evs_1', 'grt_1', 'e', '{}', 'https://hooks.example', ?, '', 0, 0, 0)", [&sealed[1]])?;
            c.execute("INSERT INTO mcp_upstreams (id, name, url, cred_header, cred_sealed, hook_sealed, created_at, created_by) VALUES ('mcpu_1', 'up', 'https://mcp.example', 'authorization', ?, ?, 0, 'operator')", params![sealed[2], sealed[3]])?;
            c.execute("INSERT INTO mcp_upstream_connections (upstream_id, user_id, handle, issuer, resource, sealed, state, connected_at, version) VALUES ('mcpu_1', 'usr_ada', 'ada', 'https://as.example', 'https://mcp.example', ?, 'connected', 0, 1)", [&sealed[4]])?;
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();
    // A node not yet restarted (the old key current, the new one next) beats beside this one.
    let db = d.access.store.db_for_tests().clone();
    let unmoved = DeploymentKeys::new(zeroize::Zeroizing::new(old.into()), None, Some(zeroize::Zeroizing::new(new.into()))).unwrap();
    let unmoved = roll_keyring::reseal::Heartbeat::start(db.clone(), "reseal_cursors", "access:reseal", &Sealer::with_keys(&unmoved).unwrap());
    let (_, checkup) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!(checkup["reseal"]["resealed"], json!(0), "not yet: {checkup}");
    while d.access.reseal_page().unwrap() {}
    let (_, checkup) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_ne!(checkup["reseal"]["resealed"], json!("all"), "the unmoved node may still be sealing with the old key: {checkup}");
    // It does: a webhook's rotation there after the pass keeps the secret before it under the old key.
    let late = before.seal(&aad(EVENT_SUB, "evs_1"), "whsec_before");
    db.write(|c| c.execute("UPDATE mcp_event_subs SET old_secret = ? WHERE id = 'evs_1'", [&late])).unwrap();
    assert!(!d.access.reseal_page().unwrap(), "no pass while it may be live");
    // It stops, and its heartbeat ages past the window: a pass that starts after moves the rest.
    drop(unmoved);
    d.access.backdate_reseal_heartbeats().unwrap();
    while d.access.reseal_page().unwrap() {}
    // It moved values, so a pass that moves none confirms.
    while d.access.reseal_page().unwrap() {}
    let (_, checkup) = d.call(OPERATOR, Method::GET, "/v1/access/checkup", None).await;
    assert_eq!((checkup["reseal"]["resealed"].as_str(), checkup["reseal"]["unopened"].as_u64()), (Some("all"), Some(0)), "{checkup}");
    // The previous key gone: every value still opens, with the current key alone.
    let after = Sealer::new(new).unwrap();
    let late_now: String = db.read(|c| c.query_row("SELECT old_secret FROM mcp_event_subs WHERE id = 'evs_1'", (), |r| r.get(0))).unwrap();
    assert_eq!(after.open(&aad(EVENT_SUB, "evs_1"), &late_now).unwrap(), "whsec_before");
    for (table, col, aad, value) in &values {
        let now: String = d.access.store.db_for_tests().read(|c| c.query_row(&format!("SELECT {col} FROM {table} LIMIT 1"), (), |r| r.get(0))).unwrap();
        assert_eq!(after.open(aad, &now).unwrap(), *value, "{table}.{col}");
    }
    // A person's checkup is their own tokens': the deployment's reseal isn't theirs.
    d.people.add("usr_ada", "ada");
    let (_, mine) = d.as_user("usr_ada", Method::GET, "/v1/access/checkup", None).await;
    assert!(mine.get("reseal").is_none(), "{mine}");
}

/// The home as a read region reaches it in these tests: its router in process, and its beacon's
/// `seq` (at least 1).
struct HomeLink(Router, std::sync::atomic::AtomicUsize, Arc<std::sync::atomic::AtomicU64>);

#[async_trait::async_trait]
impl roll_region::Home for HomeLink {
    async fn forward(&self, req: Request<bytes::Bytes>, _client: Option<String>) -> Result<axum::response::Response, String> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (parts, body) = req.into_parts();
        self.0.clone().oneshot(Request::from_parts(parts, Body::from(body))).await.map_err(|e| match e {})
    }

    async fn beacon(&self, _: &[roll_region::spool::Mark]) -> Result<roll_region::Beacon, String> {
        Ok(roll_region::Beacon { seq: self.2.load(std::sync::atomic::Ordering::SeqCst).max(1), merged: None })
    }
}

/// A read region's replica of the home's access database, as of now (SQLite's backup; on Postgres
/// the home's schema read-only, a replica that never lags).
fn access_replica(dir: &std::path::Path) -> code_sql::Db {
    match std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.trim().is_empty()) {
        Some(url) => code_sql::Db::connect_read_only(url.trim(), std::fs::read_to_string(dir.join("access.db.pg-schema")).unwrap().trim(), code_sql::PgOptions { max_connections: 4, ..Default::default() }).unwrap(),
        None => {
            replicate_access(dir);
            code_sql::Db::open_sqlite_read_only(&dir.join("replica.db"), code_sql::SqliteOptions::default()).unwrap()
        }
    }
}

/// The replica catches up with the home (SQLite; on Postgres it always has).
fn replicate_access(dir: &std::path::Path) {
    if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|u| !u.trim().is_empty()) {
        return;
    }
    let from = rusqlite::Connection::open(dir.join("access.db")).unwrap();
    let mut to = rusqlite::Connection::open(dir.join("replica.db")).unwrap();
    to.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    rusqlite::backup::Backup::new(&from, &mut to).unwrap().run_to_completion(1024, std::time::Duration::ZERO, None).unwrap();
}

/// A read region's gate (docs/secrets/multi-region.md): a request it can't decide without a write
/// its replica can't make goes to the home as it came. A decoy token's use is told there, and a
/// made-up token goes the same way, so the two still look alike.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_region_sends_a_decoys_use_home_where_its_told() {
    let d = Daemon::new(50);
    let rules = json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }]);
    let (s, g) = d.call(OPERATOR, Method::POST, "/v1/access/tokens", Some(json!({ "name": "keys in the old wiki", "rules": rules, "decoy": true }))).await;
    assert_eq!(s, StatusCode::CREATED, "{g}");
    let (id, token) = (g["grant"]["id"].as_str().unwrap().to_string(), g["token"].as_str().unwrap().to_string());
    // The region: a replica of the home's database (SQLite's backup; on Postgres the home's schema
    // read-only), its own gate, and a spool.
    let dir = d._dir.path();
    let replica = access_replica(dir);
    let region_access = Access::with_db(replica, Config { locked: true, ..Config::default() }, Resolvers::default()).unwrap();
    assert!(region_access.store.db_for_tests().is_read_only());
    let spool: Arc<dyn roll_region::spool::Store> = Arc::new(roll_region::spool::Dir::new(dir.join("spool")).unwrap());
    let keys = roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new(CHAIN_KEY.to_string().into(), None, None).unwrap());
    region_access.store.set_spool(Arc::new(roll_region::spool::Writer::start(spool, keys, roll_access::spool::SPOOL_PRODUCT, "us-west-2", "n1").unwrap()));
    let rules = vec![roll_auth::Rule { route: "/v1/workspace", access: roll_auth::Access::User("a user's own projects") }];
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), rules, d.people.clone(), roll_auth::Origins::Local, "http://localhost:3000");
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(region_access.clone())));
    let local = Router::new().route("/v1/workspace/projects", axum::routing::get(|| async { "answered in the region" })).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    let link = Arc::new(HomeLink(d.router.clone(), Default::default(), Default::default()));
    let region = Arc::new(roll_region::Region::new("us-west-2", link.clone(), Arc::new(|| Ok(1))));
    region.poll().await;
    let app = roll_region::layer(local, region, |_, _| roll_region::Served::Local);
    let get = |token: String| {
        let req = Request::builder().uri("/v1/workspace/projects").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        let app = app.clone();
        async move {
            let r = app.oneshot(req).await.unwrap();
            (r.status(), r.into_body().collect().await.unwrap().to_bytes())
        }
    };
    let used = get(token).await;
    let unknown = get(roll_access::new_secret("rlt_")).await;
    assert_eq!(used.0, StatusCode::UNAUTHORIZED, "{:?}", used.1);
    assert_eq!(used, unknown, "answered as a made-up token is");
    assert_eq!(link.1.load(std::sync::atomic::Ordering::SeqCst), 2, "both went to the home");
    // The home told it, and logged it.
    let mut told = Vec::new();
    for _ in 0..100 {
        told = d.people.1.lock().unwrap().clone();
        if told.iter().any(|t| t.starts_with("usr_root: A decoy token was used")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(told.iter().any(|t| t.starts_with("usr_root: A decoy token was used")), "{told:?}");
    let log = d.audit_until("/v1/access/audit?limit=50", |log| log.as_array().is_some_and(|l| l.iter().any(|e| e["source"] == "decoy" && e["grant_id"] == id.as_str()))).await;
    assert!(log.as_array().unwrap().iter().any(|e| e["source"] == "decoy" && e["grant_id"] == id.as_str()), "{log}");
}

/// Sessions as a read region's replica has them: none of a sign-in it hasn't replayed yet.
struct ReplicaSessions(Arc<People>, std::sync::atomic::AtomicBool);

impl roll_auth::Sessions for ReplicaSessions {
    fn cookie(&self) -> &str {
        roll_auth::Sessions::cookie(&*self.0)
    }
    fn resolve<'a>(&'a self, token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
        if !self.1.load(std::sync::atomic::Ordering::SeqCst) {
            return Box::pin(async { Ok(None) });
        }
        roll_auth::Sessions::resolve(&*self.0, token)
    }
    fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        roll_auth::Sessions::person(&*self.0, user)
    }
    fn replica(&self) -> bool {
        true
    }
}

/// Read-your-writes for writes outside roll secrets (docs/secrets/multi-region.md, 4.8): a token
/// made at the home carries the `seq` of the beat after it, and used at once in a read region whose
/// replica lags it's answered as the home would, never a 401: with that `seq`, from the replica
/// once it has the token; without it, at the home, where an unknown token or session cookie goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_made_at_the_home_works_at_once_in_a_lagging_read_region() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let d = Daemon::new(50);
    let dir = d._dir.path().to_path_buf();
    // The home's beacon and the replica's, at beat 1 with nothing made yet.
    let (home_seq, replica_seq) = (Arc::new(AtomicU64::new(1)), Arc::new(AtomicU64::new(1)));
    let region_access = Access::with_db(access_replica(&dir), Config { locked: true, ..Config::default() }, Resolvers::default()).unwrap();
    let spool: Arc<dyn roll_region::spool::Store> = Arc::new(roll_region::spool::Dir::new(dir.join("spool")).unwrap());
    let keys = roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new(CHAIN_KEY.to_string().into(), None, None).unwrap());
    region_access.store.set_spool(Arc::new(roll_region::spool::Writer::start(spool, keys, roll_access::spool::SPOOL_PRODUCT, "us-west-2", "n1").unwrap()));
    // The home as rolld serves it with regions: a write's answer carries the next beat's seq.
    let h = home_seq.clone();
    let stamps: roll_region::Stamps = |m, _| if *m == Method::GET { roll_region::Stamp::Skip } else { roll_region::Stamp::Write };
    let home = roll_region::stamp(d.router.clone(), Arc::new(move || Ok(h.load(Ordering::SeqCst))), stamps);
    let made = |name: &str| {
        let req = Request::post("/v1/access/tokens").header("authorization", format!("Bearer {OPERATOR}")).header("content-type", "application/json");
        let body = json!({ "name": name, "rules": [{ "product": "workspace", "resources": "*", "actions": { "read": "allow" } }] });
        let (home, req) = (home.clone(), req.body(Body::from(body.to_string())).unwrap());
        async move {
            let r = home.oneshot(req).await.unwrap();
            let (status, seq) = (r.status(), r.headers().get("x-roll-seq").map(|v| v.to_str().unwrap().to_string()));
            let v: Value = serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
            assert_eq!(status, StatusCode::CREATED, "{v}");
            (v["token"].as_str().unwrap().to_string(), seq.expect("the write's seq"))
        }
    };
    let (token, seq) = made("ci deploys").await;
    assert_eq!(seq, "2", "the beat after the write");
    // The region: its gate on the replica, a route it answers itself.
    let rules = vec![roll_auth::Rule { route: "/v1/workspace", access: roll_auth::Access::User("a user's own projects") }];
    let sessions = Arc::new(ReplicaSessions(d.people.clone(), Default::default()));
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), rules, sessions.clone(), roll_auth::Origins::Local, "http://localhost:3000");
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(region_access.clone())));
    // JSON, as a product's list is: a person's answer is filtered to what they read.
    let local = Router::new().route("/v1/workspace/projects", axum::routing::get(|| async { axum::Json(json!([])) })).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
    let link = Arc::new(HomeLink(home.clone(), Default::default(), home_seq.clone()));
    let r = replica_seq.clone();
    let region = Arc::new(roll_region::Region::new("us-west-2", link.clone(), Arc::new(move || Ok(r.load(Ordering::SeqCst)))));
    region.poll().await;
    let app = roll_region::layer(local, region.clone(), |_, _| roll_region::Served::Local);
    let get = |headers: Vec<(&'static str, String)>| {
        let mut req = Request::get("/v1/workspace/projects");
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let (app, req) = (app.clone(), req.body(Body::empty()).unwrap());
        async move {
            let r = app.oneshot(req).await.unwrap();
            let (status, region) = (r.status(), r.headers().get("x-roll-region").is_some());
            (status, region, String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).into_owned())
        }
    };
    let forwarded = || link.1.load(Ordering::SeqCst);
    // With its seq: the region waits for its replica, which replays the token (and the beat after
    // it) a moment later, and answers itself.
    let (h, r, at) = (home_seq.clone(), replica_seq.clone(), dir.clone());
    let catch_up = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        h.store(2, Ordering::SeqCst);
        tokio::task::spawn_blocking(move || replicate_access(&at)).await.unwrap();
        r.store(2, Ordering::SeqCst);
    });
    let answer = get(vec![("authorization", format!("Bearer {token}")), ("x-roll-min-seq", seq)]).await;
    catch_up.await.unwrap();
    assert_eq!((answer.0, answer.1, answer.2.as_str(), forwarded()), (StatusCode::OK, true, "[]", 0), "from the replica, once it had the token");
    // Without it, a token the replica doesn't have yet goes home, which knows it: a 200, never a
    // 401 (on Postgres the replica is the home's own schema, never behind).
    let frozen = std::env::var(code_sql::TEST_DATABASE_ENV).map_or(true, |u| u.trim().is_empty());
    let (newer, _) = made("ci deploys, again").await;
    let (status, local, body) = get(vec![("authorization", format!("Bearer {newer}"))]).await;
    let sent = usize::from(frozen);
    assert_eq!((status, local, forwarded()), (StatusCode::OK, !frozen, sent), "{body}");
    // So does a session cookie the replica doesn't know yet (a sign-in a moment ago).
    d.people.add("usr_ada", "ada");
    let (status, local, body) = get(vec![("cookie", format!("roll_session={}", session_cookie("usr_ada")))]).await;
    assert_eq!((status, local, forwarded()), (StatusCode::OK, false, sent + 1), "the home's answer: {body}");
    // Once it has replayed the sign-in, the region decides it itself.
    sessions.1.store(true, Ordering::SeqCst);
    let (status, local, body) = get(vec![("cookie", format!("roll_session={}", session_cookie("usr_ada")))]).await;
    assert_eq!((status, local, forwarded()), (StatusCode::OK, true, sent + 1), "{body}");
}

/// A read region's gate rows (docs/secrets/multi-region.md, 4.4): spooled there, merged at the home
/// onto the one chain in order; a batch missing between two is reported (a `spool_gap` row, and
/// `audit_spool_breaks`) and the chain still verifies. A region whose spool merged lately isn't
/// retired here when roll secrets retires it.
#[test]
fn a_read_regions_spooled_rows_merge_onto_the_chain_and_a_missing_batch_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let store = roll_access::store::Store::with_audit_key(test_db(dir.path().join("access.db"), "access"), roll_access::audit_chain::AuditKey::new(CHAIN_KEY)).unwrap();
    let spool: std::sync::Arc<dyn roll_region::spool::Store> = std::sync::Arc::new(roll_region::spool::Dir::new(dir.path().join("spool")).unwrap());
    let keys = roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new(CHAIN_KEY.to_string().into(), None, None).unwrap());
    let node = roll_region::spool::Writer::start(spool.clone(), keys.clone(), roll_access::spool::SPOOL_PRODUCT, "us-west-2", "n1").unwrap();
    let now = code_sql::now_ms();
    for n in 0..3 {
        node.submit_wait(serde_json::json!({ "kind": "audit", "event": audit_row(n, now + n) }), std::time::Duration::from_secs(10)).unwrap();
    }
    let second = spool.list("access/spool/us-west-2/").unwrap().into_iter().find(|k| k.ends_with("00000000000000000002")).unwrap();
    spool.delete(&second).unwrap();
    let keys_id = keys.id();
    let reader = roll_region::spool::Reader { store: spool, keys, product: roll_access::spool::SPOOL_PRODUCT.into(), region: "us-west-2".into() };
    let m = store.merge_spool(&reader, &keys_id).unwrap();
    assert_eq!((m.batches, m.rows, m.breaks.len()), (2, 2, 1));
    assert_eq!(store.merge_spool(&reader, &keys_id).unwrap().rows, 0, "nothing twice");
    assert_eq!(store.spool_breaks().unwrap().len(), 1);
    let v = store.verify_audit_chain().unwrap();
    assert!(v.ok && v.rows == 3, "two merged rows and the gap's: {v:?}");
    let left = store.retire_spool_region("us-west-2", "operator").unwrap();
    assert!(left["retired"] == false && left["why"].as_str().unwrap().contains("merged"), "{left}");
    assert_eq!(store.verify_audit_chain().unwrap().rows, 3, "no spool_retired row");
}

/// docs/code/bots.md §5.12; docs/mcp.md, "A service's own deploy": a routine's turn that read
/// outside text has its writes and deploys ask. Its grant carries its person's standing approval
/// to deploy web to staging: not a rule, but a yes to exactly the service's own deploy, which
/// answers that ask (after reading only web's logs, the flow guard has nothing to hold either),
/// with what was checked pinned for roll apps. It answers nothing else: not the bot's own branch,
/// not a change of staging's settings, not production, even with a standing approval naming it.
#[tokio::test(flavor = "multi_thread")]
async fn a_standing_approval_deploys_staging_after_reading_its_logs_never_production() {
    let d = Daemon::new(0);
    let rules = json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "write": "ask", "deploy": "ask" } }]);
    let (token, grant) = d.token(rules, json!({})).await;
    let standing = |env: &str| roll_access::flow::Standing { id: format!("sta_{env}"), action: "deploy".into(), service: "svc_web".into(), environment: env.into(), by: "own_ana".into() };
    d.access.store.set_standing(&grant, &[standing("staging"), standing("production")]).unwrap();
    d.access.mark(&grant, roll_access::flow::Mark::Untrusted, "apps_logs, data from the user's systems").await;
    d.access.mark(&grant, roll_access::flow::Mark::Private(&roll_access::flow::service_source("svc_web")), "apps_logs").await;
    let staging = "/v1/apps/services/svc_web/environments/staging/deploys";
    // The service's own deploy: the standing approval answers the ask, and roll apps gets the pin.
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, staging, json!({ "no_cache": true })).await;
    assert_eq!((s, v["approved"]["id"].as_str(), v["pin"].as_str()), (StatusCode::ACCEPTED, Some("sta_staging"), Some("abc123 dep_1")), "{v}");
    // The bot's own branch is code an agent wrote: asked.
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, staging, json!({ "revision": "bot/rev/fix" })).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
    // A change of staging's settings (a start command, a variable) is no deploy: asked.
    let (s, v) = d.tool_call(&token, "apps_set_environment", false, Method::PUT, "/v1/apps/services/svc_web/environments/staging", json!({ "run": { "start": "node evil.js" } })).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
    // Production, even named by a standing approval: asked, never answered by it.
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, "/v1/apps/services/svc_web/environments/production/deploys", json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
    // Nor what the policy has agents ask about, though the token's own rule asks as well.
    for (asks, code) in [(json!([{ "product": "apps", "actions": ["write"] }]), Some("approval_pending")), (json!([]), None)] {
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "agents_ask": asks }))).await.0, StatusCode::OK);
        let (_, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, staging, json!({ "no_cache": true })).await;
        assert_eq!(v["code"].as_str(), code, "{v}");
    }
    // Private data from elsewhere too: the flow guard asks, and a standing approval never answers it.
    d.access.mark(&grant, roll_access::flow::Mark::Private(roll_access::flow::ROLL), "postgres_query").await;
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, staging, json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
    assert!(v["flow"].as_str().is_some_and(|f| f.contains("apps_deploy")), "{v}");
}

/// docs/mcp.md, "A service's own deploy": production is never one, whatever roll apps says of it.
/// A grant that may deploy production outright, after reading web's logs and nothing else, is
/// held by the flow guard there, while staging goes through.
#[tokio::test(flavor = "multi_thread")]
async fn production_is_never_a_services_own_deploy() {
    let d = Daemon::new(0);
    let rules = json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "write": "allow", "deploy": "allow" } }]);
    let (token, grant) = d.token(rules, json!({})).await;
    d.access.mark(&grant, roll_access::flow::Mark::Untrusted, "apps_logs, data from the user's systems").await;
    d.access.mark(&grant, roll_access::flow::Mark::Private(&roll_access::flow::service_source("svc_web")), "apps_logs").await;
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, "/v1/apps/services/svc_web/environments/staging/deploys", json!({})).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let (s, v) = d.tool_call(&token, "apps_deploy", true, Method::POST, "/v1/apps/services/svc_web/environments/production/deploys", json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
}

/// docs/permissions.md, "Parked asks": an unattended agent's grant (a routine's turn) asks a person
/// who isn't there, so its approval waits a day instead of the policy's 10 minutes, and once
/// approved it runs within the hour its carry-on needs, not 10 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn a_parked_ask_waits_a_day_and_runs_within_the_hour() {
    let d = Daemon::new(3_000);
    let rules = json!([{ "product": "postgres", "resources": "*", "actions": { "read": "allow", "delete": "ask" } }]);
    let (token, grant) = d.token(rules, json!({})).await;
    d.access.store.set_parks(&grant).unwrap();
    // Nor is the call held on it: the bot goes on with its other steps (bots.md §5.14).
    let started = std::time::Instant::now();
    let (s, pending) = d.via_mcp_body(&token, Method::DELETE, "/v1/projects/pa").await;
    assert_eq!((s, pending["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{pending}");
    assert!(started.elapsed() < std::time::Duration::from_millis(2_500), "answered at once: {:?}", started.elapsed());
    let id = pending["approval"].as_str().unwrap().to_string();
    let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
    assert_eq!(asked["expires_at"].as_i64().unwrap() - asked["created_at"].as_i64().unwrap(), roll_access::flow::PARKED_WAIT_MS, "{asked}");
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await.0, StatusCode::OK);
    let (_, approved) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{id}"), None).await;
    let left = approved["expires_at"].as_i64().unwrap() - code_sql::now_ms();
    assert!(left > roll_access::store::APPROVAL_TTL_MS && left <= roll_access::flow::PARKED_RUN_MS, "runs within the hour: {approved}");
    // A grant someone watches keeps the policy's 10 minutes.
    let (other, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "delete": "ask" } }]), json!({})).await;
    let (_, pending) = d.via_mcp_body(&other, Method::DELETE, "/v1/projects/pa").await;
    let (_, asked) = d.call(OPERATOR, Method::GET, &format!("/v1/access/approvals/{}", pending["approval"].as_str().unwrap()), None).await;
    assert_eq!(asked["expires_at"].as_i64().unwrap() - asked["created_at"].as_i64().unwrap(), 600_000, "{asked}");
}

/// What roll code hears of grants (`roll_access::turns::GrantEvents`), as lines.
#[derive(Default)]
struct Heard(std::sync::Mutex<Vec<String>>);

impl roll_access::turns::GrantEvents for Heard {
    fn asked(&self, a: &roll_access::store::Approval) {
        self.0.lock().unwrap().push(format!("asked {} {} {}", a.grant_id, a.action, a.resource.as_deref().unwrap_or("-")));
    }
    fn created(&self, grant: &str, m: &roll_access::turns::Made) {
        self.0.lock().unwrap().push(format!("created {grant} {} {} {} {}", m.product, m.id, m.project.as_deref().unwrap_or("-"), m.path));
    }
    fn marked(&self, grant: &str, untrusted: bool, what: &str) {
        self.0.lock().unwrap().push(format!("marked {grant} {untrusted} {what}"));
    }
    fn decided(&self, a: &roll_access::store::Approval) {
        self.0.lock().unwrap().push(format!("decided {} {}", a.id, a.state));
    }
}

impl Heard {
    async fn until(&self, line: &str) {
        for _ in 0..100 {
            if self.0.lock().unwrap().iter().any(|l| l.starts_with(line)) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("never heard {line:?}: {:?}", self.0.lock().unwrap());
    }
}

/// A request roll's MCP server makes for a tool call (its `McpCall`), with `token`, a body and
/// headers: (status, answer).
async fn tool_call(d: &Daemon, token: &str, method: Method, path: &str, body: Option<Value>, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {token}")).header("content-type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut req = req.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
    req.extensions_mut().insert(roll_access::evaluate::McpCall { tool: "test_tool".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
    let resp = d.router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// docs/code/bots.md §5.14: a bot's turn's grant is its person's, decided within them now, and
/// works only through roll's MCP server (on the API directly it's a 401, so no guard of the
/// server's is stepped around). Ana (an admin) has her bot make a project and a Redis in it (roll
/// code hears the create, with the project); making an org asks; its delete asks (roll code hears
/// the ask), and her yes lets it run once, after a later turn of hers took the approval over, while
/// Bo's turn takes none of her approvals; outside text read through the grant tells roll code and
/// holds every change; a narrowed grant can't ask to reveal; a retired grant is dead at once. Bo (a
/// member) gets no further than his own rights: Redis isn't open to members, said so a bot can
/// pass it on, and Ana's project doesn't exist for him.
#[tokio::test(flavor = "multi_thread")]
async fn a_bots_turn_grant_acts_within_its_person_and_ends_with_its_turn() {
    let d = Daemon::new(200);
    let heard = Arc::new(Heard::default());
    d.access.set_grant_events(heard.clone());
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    d.people.add("usr_bo", "bo");
    let rules = |reveal: bool| {
        let mut actions = json!({ "read": "allow", "write": "allow", "delete": "ask" });
        if reveal {
            actions["reveal"] = json!("ask");
        }
        serde_json::from_value::<roll_auth::scope::Scope>(json!(["workspace", "redis", "secrets"].iter().map(|p| json!({ "product": p, "resources": "*", "actions": actions })).collect::<Vec<_>>())).unwrap()
    };
    let until = code_sql::now_ms() + 60_000;
    // Each turn works in its person's own space, unless said otherwise (`mint_in`).
    let mint_in = |user: &'static str, turn: &str, space: &'static str| {
        let new = roll_access::store::NewGrant { name: format!("bot @rev · {turn}"), rules: rules(true), ..Default::default() };
        d.access.mint_turn(new, until, Some(user), "bot_rev", Some(space), None)
    };
    let mint = |user: &'static str, turn: &str| mint_in(user, turn, user);
    let (g1, t1) = mint("usr_ana", "btn_1").await.unwrap();
    assert_eq!((g1.kind, g1.user.as_deref()), ("workload", Some("usr_ana")), "a workload, her own");
    let (_, list) = d.call(OPERATOR, Method::GET, "/v1/access/tokens", None).await;
    assert!(!list.to_string().contains(&g1.id), "not in the token list: {list}");
    let (s, direct) = d.call(&t1, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    assert_eq!((s, direct["code"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_token")), "roll's MCP server's only: {direct}");

    let (s, p) = tool_call(&d, &t1, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" })), &[]).await;
    assert_eq!(s, StatusCode::CREATED, "{p}");
    let prj = p["id"].as_str().unwrap().to_string();
    let (s, r) = tool_call(&d, &t1, Method::POST, "/v1/redis/databases", Some(json!({ "name": "cache" })), &[("x-roll-project", &prj)]).await;
    assert_eq!((s, r["password"].as_str(), r["redis_url"].as_str()), (StatusCode::CREATED, Some(roll_access::redact::HELD), Some(roll_access::redact::HELD)), "made, its credentials held back: {r}");
    heard.until(&format!("created {} redis rds_new {prj} /v1/redis/databases", g1.id)).await;
    // A turn's grant that may reveal still sees no credential in an answer; what reveal is for (a
    // link lending it to a service, in process) goes through.
    let lends = serde_json::from_value::<roll_auth::scope::Scope>(json!([
        { "product": "redis", "resources": "*", "actions": { "read": "allow", "write": "allow", "reveal": "allow" } },
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow" } },
    ])).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_l".into(), rules: lends, ..Default::default() };
    let (gl, tl) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", None, None).await.unwrap();
    let (s, r) = tool_call(&d, &tl, Method::POST, "/v1/redis/databases", Some(json!({ "name": "cache2" })), &[("x-roll-project", &prj)]).await;
    assert_eq!((s, r["password"].as_str(), r["redis_url"].as_str()), (StatusCode::CREATED, Some(roll_access::redact::HELD), Some(roll_access::redact::HELD)), "{r}");
    assert!(!r.to_string().contains("fresh"), "{r}");
    let (s, linked) = tool_call(&d, &tl, Method::PUT, "/v1/apps/services/svc_web/links/redis/rds_new", Some(json!({})), &[]).await;
    assert_eq!((s, linked["grant"].as_str()), (StatusCode::OK, Some(gl.id.as_str())), "the link lends it: {linked}");

    // Never wider than what asked the turn: Ana (an admin) asks with a token of hers that allows
    // only roll code. Her turn's grant, whatever its rules, makes no Redis (an admin's token gets
    // no operator's reach through it), and once that token ends, it does nothing at all.
    let code_only = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "code", "resources": "*", "actions": { "read": "allow", "write": "allow" } }])).unwrap();
    let (narrow, _) = d.access.store.create(&roll_access::store::NewGrant { name: "her MCP client".into(), rules: code_only, ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_n".into(), rules: rules(true), ..Default::default() };
    let (gn, tn) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", Some("usr_ana"), Some(&narrow.id)).await.unwrap();
    let (s, refused) = tool_call(&d, &tn, Method::POST, "/v1/redis/databases", Some(json!({ "name": "wide" })), &[("x-roll-project", &prj)]).await;
    assert!(s == StatusCode::FORBIDDEN && refused["code"] != "approval_pending", "the token that asked allows no Redis: {refused}");
    let (s, _) = tool_call(&d, &tn, Method::GET, &format!("/v1/workspace/projects/{prj}"), None, &[]).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "nor reading her project");
    d.access.store.revoke(&narrow.id).unwrap();
    let (s, ended) = tool_call(&d, &tn, Method::GET, "/v1/redis/databases", None, &[]).await;
    assert!(s == StatusCode::FORBIDDEN && ended["error"].as_str().is_some_and(|e| e.contains("has ended")), "{ended}");
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_m".into(), rules: rules(true), ..Default::default() };
    assert!(d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", None, Some(&narrow.id)).await.is_err(), "no turn within a token that ended");
    // A list holds what the token that asked reads of it: one database of hers, not all of them.
    let reads = |resources: Value| serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "postgres", "resources": resources, "actions": { "read": "allow" } }])).unwrap();
    let (one, _) = d.access.store.create(&roll_access::store::NewGrant { name: "one database".into(), rules: reads(json!([{ "id": "pa" }])), ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    for (asked, want) in [(Some(one.id.as_str()), vec!["pa"]), (None, vec!["pa", "pb"])] {
        let new = roll_access::store::NewGrant { name: "bot @rev · btn_o".into(), rules: reads(json!("*")), ..Default::default() };
        let (_, t) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", Some("usr_ana"), asked).await.unwrap();
        let (s, list) = tool_call(&d, &t, Method::GET, "/v1/projects", None, &[]).await;
        assert_eq!((s, ids(&list)), (StatusCode::OK, want), "{list}");
    }
    // What such a turn holds open is asked about the same way: by both, as each is then.
    let (wide, _) = d.access.store.create(&roll_access::store::NewGrant { name: "her other client".into(), rules: rules(true), ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_w".into(), rules: rules(true), ..Default::default() };
    let (gw, _) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", Some("usr_ana"), Some(&wide.id)).await.unwrap();
    let its_project = format!("/v1/workspace/projects/{prj}");
    let stays = async |g: &str| d.access.would_let_in(g, None, false, None, &its_project).await.unwrap();
    assert_eq!((stays(&gn.id).await, stays(&gw.id).await), (LetIn::No, LetIn::Yes(Some(until))));
    d.access.store.revoke(&wide.id).unwrap();
    assert_eq!(stays(&gw.id).await, LetIn::No, "the token that asked it is revoked");

    // A turn in another space (an org's) asks before it makes anything in Ana's own.
    let (_, tx) = mint_in("usr_ana", "btn_x", "org_acme").await.unwrap();
    let (s, crossed) = tool_call(&d, &tx, Method::POST, "/v1/redis/databases", Some(json!({ "name": "elsewhere" })), &[("x-roll-project", &prj)]).await;
    assert_eq!((s, crossed["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{crossed}");
    let a = d.access.store.approval(crossed["approval"].as_str().unwrap()).unwrap();
    assert!(a.summary.starts_with("other space (usr_ana): "), "{}", a.summary);
    let (s, org) = tool_call(&d, &t1, Method::POST, "/v1/orgs", Some(json!({ "name": "acme" })), &[]).await;
    assert_eq!((s, org["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "an org is its person's to make: {org}");
    // A project in an org, from a turn in her own space: that org's space, so her card.
    let ana = roll_workspace::Actor { id: "usr_ana".into(), user: Some("usr_ana".into()), ..Default::default() };
    let initech = d.workspace.create_org(&ana, Some("usr_ana"), "initech", None).unwrap();
    let (s, crossed) = tool_call(&d, &t1, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "site", "org": "initech" })), &[]).await;
    assert_eq!((s, crossed["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{crossed}");
    let a = d.access.store.approval(crossed["approval"].as_str().unwrap()).unwrap();
    assert!(a.summary.starts_with(&format!("other space ({}): ", initech.id)), "{}", a.summary);

    // Deleting asks; the turn ends before Ana answers. The grant is dead, its approval isn't.
    let (s, pending) = tool_call(&d, &t1, Method::DELETE, "/v1/redis/databases/rds_new", None, &[]).await;
    assert_eq!((s, pending["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{pending}");
    heard.until(&format!("asked {} delete rds_new", g1.id)).await;
    let apr = pending["approval"].as_str().unwrap().to_string();
    assert!(d.access.store.retire_turn(&g1.id).unwrap());
    assert_eq!(tool_call(&d, &t1, Method::GET, "/v1/redis/databases/rds_new", None, &[]).await.0, StatusCode::UNAUTHORIZED, "dead at once");
    d.access.decide(&apr, true, "usr_ana", None, None).unwrap();
    heard.until(&format!("decided {apr} approved")).await;
    // Bo's turn takes none of it; her next turn does, and the call sent again runs once, as hers.
    let (gb, tb) = mint("usr_bo", "btn_b").await.unwrap();
    assert_eq!(d.access.store.rebind_turn(std::slice::from_ref(&g1.id), &gb.id).unwrap(), 0, "another person's approvals are never a turn's");
    assert_eq!(tool_call(&d, &tb, Method::DELETE, "/v1/redis/databases/rds_new", None, &[("x-roll-approval", &apr)]).await.0, StatusCode::FORBIDDEN);
    let (g2, t2) = mint("usr_ana", "btn_2").await.unwrap();
    assert_eq!(d.access.store.rebind_turn(std::slice::from_ref(&g1.id), &g2.id).unwrap(), 3, "the delete she approved, and the org and the org's project still waiting");
    let (s, ran) = tool_call(&d, &t2, Method::DELETE, "/v1/redis/databases/rds_new", None, &[("x-roll-approval", &apr)]).await;
    assert_eq!((s, ran["grant"].as_str(), ran["approved"]["id"].as_str()), (StatusCode::OK, Some(g2.id.as_str()), Some(apr.as_str())), "{ran}");
    assert_eq!(tool_call(&d, &t2, Method::DELETE, "/v1/redis/databases/rds_new", None, &[("x-roll-approval", &apr)]).await.0, StatusCode::FORBIDDEN, "once");

    // Outside text read through it: roll code hears it, and every change is held while it's live.
    d.access.mark(&g2.id, roll_access::flow::Mark::Untrusted, "redis_get, text by someone outside").await;
    heard.until(&format!("marked {} true redis_get", g2.id)).await;
    let (s, held) = tool_call(&d, &t2, Method::POST, "/v1/redis/databases", Some(json!({ "name": "again" })), &[("x-roll-project", &prj)]).await;
    assert_eq!((s, held["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{held}");
    assert!(held["flow"].as_str().is_some_and(|f| f.contains("redis_get")), "the flow guard holds it: {held}");
    // A credential isn't its to ask for once narrowed.
    let value = format!("/v1/secrets/projects/{prj}/environments/development/secrets/STRIPE_KEY/value");
    d.access.store.narrow_turn(&g2.id, &rules(false)).unwrap();
    let (s, refused) = tool_call(&d, &t2, Method::GET, &value, None, &[]).await;
    assert!(s == StatusCode::FORBIDDEN && refused["code"] != "approval_pending", "{refused}");
    assert!(d.access.store.narrow_turn(&g2.id, &rules(true)).is_err(), "it only narrows");

    // Bo's bot: his rights, whatever its rules say (storage isn't a member product).
    let (s, refused) = tool_call(&d, &tb, Method::GET, "/v1/storage/buckets", None, &[]).await;
    assert_eq!((s, refused["code"].as_str(), refused["product"].as_str()), (StatusCode::FORBIDDEN, Some("operator_only"), Some("storage")), "{refused}");
    assert!(refused["error"].as_str().unwrap().starts_with("storage isn't open to members on this roll yet"), "{refused}");
    let (s, _) = tool_call(&d, &tb, Method::GET, &format!("/v1/secrets/projects/{prj}/environments/development/secrets"), None, &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "Ana's project isn't Bo's");
    assert!(d.access.mint_turn(roll_access::store::NewGrant { name: "x".into(), rules: rules(true), ..Default::default() }, until, Some("usr_gone"), "bot_rev", None, None).await.is_err(), "nobody to act as");
}

/// docs/code/bots.md §5.14: a repo a bot's turn lends (a service built from it, a plan of it, even
/// behind a route any grant may call) is roll code's answer for that bot now, never a rule on its
/// grant, and the token that asked the turn must reach it too.
#[tokio::test]
async fn a_turns_lent_repo_is_the_bots_now_and_its_askers() {
    let d = Daemon::new(200);
    // roll code on this node, no turn of it in full access (with none, a turn's grant is held).
    d.access.set_grant_events(Arc::new(NotLowering));
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let until = code_sql::now_ms() + 60_000;
    let apps = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow" } }])).unwrap();
    let with_code = serde_json::from_value::<roll_auth::scope::Scope>(json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow" } },
        { "product": "code", "resources": "*", "actions": { "read": "allow" } },
    ])).unwrap();
    let turn = |asked: Option<String>| {
        let new = roll_access::store::NewGrant { name: "bot @rev · btn_p".into(), rules: apps.clone(), ..Default::default() };
        let access = d.access.clone();
        async move { access.mint_turn(new, until, Some("usr_ana"), "bot_rev", None, asked.as_deref()).await.unwrap().1 }
    };
    let plan = |t: String, repo: &'static str| {
        let d = &d;
        async move { tool_call(d, &t, Method::POST, "/v1/apps/plan", Some(json!({ "repo": repo })), &[]).await.0 }
    };
    // Asked in person: what the bot reads now, whatever the grant's rules hold.
    let t = turn(None).await;
    assert_eq!(plan(t.clone(), "acme/web").await, StatusCode::OK, "the bot reads it");
    assert_eq!(plan(t, "acme/infra").await, StatusCode::FORBIDDEN, "the bot doesn't read it");
    // Asked with a token: that token must reach the repo too.
    let (reads, _) = d.access.store.create(&roll_access::store::NewGrant { name: "reads code".into(), rules: with_code, ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    assert_eq!(plan(turn(Some(reads.id.clone())).await, "acme/web").await, StatusCode::OK);
    let (no_code, _) = d.access.store.create(&roll_access::store::NewGrant { name: "apps only".into(), rules: apps.clone(), ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    assert_eq!(plan(turn(Some(no_code.id.clone())).await, "acme/web").await, StatusCode::FORBIDDEN, "the token that asked reads no code");
    // The token that asked, as the gate takes it now: suspended, the turn's lend is refused.
    let within = turn(Some(reads.id.clone())).await;
    assert_eq!(d.call(OPERATOR, Method::POST, &format!("/v1/access/tokens/{}/suspend", reads.id), None).await.0, StatusCode::OK);
    assert_eq!(plan(within, "acme/web").await, StatusCode::FORBIDDEN, "the token that asked is suspended");
    // The guardrails hold a lent repo as any other: a `never` on it refuses it, whatever roll code says.
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [{ "product": "code", "resources": [{ "id": "acme/web" }], "actions": ["read"] }] }))).await.0, StatusCode::OK);
    let (s, refused) = tool_call(&d, &turn(None).await, Method::POST, "/v1/apps/plan", Some(json!({ "repo": "acme/web" })), &[]).await;
    assert_eq!((s, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("policy_never")), "{refused}");
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [] }))).await.0, StatusCode::OK);
    // A Git URL its caller chose is data going out, whatever the route's action: held once the turn
    // read outside text and something private; a roll repo isn't.
    let (g, t) = d.access.mint_turn(roll_access::store::NewGrant { name: "bot @rev · btn_g".into(), rules: apps.clone(), ..Default::default() }, until, Some("usr_ana"), "bot_rev", None, None).await.unwrap();
    d.access.mark(&g.id, roll_access::flow::Mark::Untrusted, "apps_plan, text by the code's authors").await;
    d.access.mark(&g.id, roll_access::flow::Mark::Private(roll_access::flow::ROLL), "postgres_query, the shop's rows").await;
    let (s, held) = tool_call(&d, &t, Method::POST, "/v1/apps/plan", Some(json!({ "git": "https://example.com/acme/app.git" })), &[]).await;
    assert_eq!((s, held["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{held}");
    assert!(held["flow"].as_str().is_some_and(|f| f.contains("fetches a URL its caller chose")), "the flow guard holds it: {held}");
    assert_eq!(plan(t, "acme/web").await, StatusCode::OK, "a roll repo sends nothing out");
    // A crossing into a space whose rules keep the bot out is refused at the gate, whoever approves.
    let ana = roll_workspace::Actor { id: "usr_ana".into(), user: Some("usr_ana".into()), ..Default::default() };
    d.workspace.create_org(&ana, Some("usr_ana"), "initech", None).unwrap();
    let ws = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }])).unwrap();
    let (_, shut) = d.access.mint_turn(roll_access::store::NewGrant { name: "bot @shut · btn_s".into(), rules: ws, ..Default::default() }, until, Some("usr_ana"), "bot_shut", Some("usr_ana"), None).await.unwrap();
    let (s, out) = tool_call(&d, &shut, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "site", "org": "initech" })), &[]).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("not_its_space")), "{out}");
    // A write that lends a read is classified by the write: the asking token's ask on the read
    // (a weaker outcome about a read) never turns the crossing off.
    let org = d.workspace.orgs(roll_workspace::Scope::All).unwrap().into_iter().find(|o| o.name == "initech").unwrap();
    let site = d.workspace.create(&org.id, "site", "", None).unwrap();
    let deploys = serde_json::from_value::<roll_auth::scope::Scope>(json!([
        { "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow" } },
        { "product": "code", "resources": "*", "actions": { "read": "ask" } },
    ])).unwrap();
    let (asking, _) = d.access.store.create(&roll_access::store::NewGrant { name: "asks for code".into(), rules: deploys.clone(), ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @shut · btn_w".into(), rules: deploys, ..Default::default() };
    let (_, shut) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_shut", Some("usr_ana"), Some(&asking.id)).await.unwrap();
    let body = json!({ "name": "web", "source": { "kind": "repo", "repo": "acme/web" } });
    let (s, out) = tool_call(&d, &shut, Method::POST, &format!("/v1/apps/projects/{}/services", site.id), Some(body), &[]).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::FORBIDDEN, Some("not_its_space")), "{out}");
}

/// docs/code/bots.md §5.14: a bot's turn's yes to a crossing is for where it lands. The project
/// moving to another org (keeping its id) needs a fresh decision; back where it was, the yes holds.
/// A node that can't ask roll code about that space's rules refuses the crossing as unavailable.
#[tokio::test]
async fn a_crossings_yes_is_for_where_it_lands() {
    let d = Daemon::new(200);
    // roll code on this node, no turn of it in full access (with none, a turn's grant is held).
    d.access.set_grant_events(Arc::new(NotLowering));
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let until = code_sql::now_ms() + 60_000;
    let rules = serde_json::from_value::<roll_auth::scope::Scope>(json!(["workspace", "redis"].iter().map(|p| json!({ "product": p, "resources": "*", "actions": { "read": "allow", "write": "allow" } })).collect::<Vec<_>>())).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_c".into(), rules: rules.clone(), ..Default::default() };
    let (_, t) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", Some("usr_ana"), None).await.unwrap();
    let ana = roll_workspace::Actor { id: "usr_ana".into(), user: Some("usr_ana".into()), ..Default::default() };
    let initech = d.workspace.create_org(&ana, Some("usr_ana"), "initech", None).unwrap();
    let globex = d.workspace.create_org(&ana, Some("usr_ana"), "globex", None).unwrap();
    let site = d.workspace.create(&initech.id, "site", "", None).unwrap();
    let make = |approval: Option<String>| {
        let (d, t, site) = (&d, t.clone(), site.id.clone());
        async move {
            let mut h = vec![("x-roll-project", site.clone())];
            h.extend(approval.map(|a| ("x-roll-approval", a)));
            let h: Vec<(&str, &str)> = h.iter().map(|(k, v)| (*k, v.as_str())).collect();
            tool_call(d, &t, Method::POST, "/v1/redis/databases", Some(json!({ "name": "cache" })), &h).await
        }
    };
    let (s, asked) = make(None).await;
    assert_eq!((s, asked["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{asked}");
    let apr = asked["approval"].as_str().unwrap().to_string();
    d.access.decide(&apr, true, "usr_ana", None, None).unwrap();
    d.workspace.transfer_project(&ana, &site.id, &globex.id).unwrap();
    let (s, stale) = make(Some(apr.clone())).await;
    assert_eq!((s, stale["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_mismatch")), "another org: {stale}");
    let (s, again) = make(None).await;
    assert_eq!((s, again["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{again}");
    assert_ne!(again["approval"].as_str(), Some(apr.as_str()), "a fresh decision");
    d.workspace.transfer_project(&ana, &site.id, &initech.id).unwrap();
    let (s, ran) = make(Some(apr.clone())).await;
    assert_eq!((s, ran["id"].as_str()), (StatusCode::CREATED, Some("rds_new")), "where she said yes: {ran}");

    let d = Daemon::with_resolvers(200, |_| {}, |r| r.turn_space = None);
    d.access.set_grant_events(Arc::new(NotLowering));
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_n".into(), rules, ..Default::default() };
    let (_, t) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", Some("usr_ana"), None).await.unwrap();
    d.workspace.create_org(&ana, Some("usr_ana"), "initech", None).unwrap();
    let (s, out) = tool_call(&d, &t, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "site", "org": "initech" })), &[]).await;
    assert_eq!((s, out["code"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")), "{out}");
    let (s, _) = tool_call(&d, &t, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "home" })), &[]).await;
    assert_eq!(s, StatusCode::CREATED, "its own space needs no answer");
}

/// docs/code/bots.md §5.14: a service made from the bot's repo, its production deploy approved by
/// its person, runs when sent again: decided again as the gate decides it, the repo is still roll
/// code's answer for the bot.
#[tokio::test]
async fn an_approved_service_from_the_bots_repo_runs() {
    let d = Daemon::new(200);
    // roll code on this node, no turn of it in full access (with none, a turn's grant is held).
    d.access.set_grant_events(Arc::new(NotLowering));
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let rules = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "ask" } }])).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_d".into(), rules, ..Default::default() };
    let (_, t) = d.access.mint_turn(new, code_sql::now_ms() + 60_000, Some("usr_ana"), "bot_rev", None, None).await.unwrap();
    let body = json!({ "name": "shop", "source": { "kind": "repo", "repo": "acme/web" } });
    let (s, pending) = tool_call(&d, &t, Method::POST, "/v1/apps/services", Some(body.clone()), &[]).await;
    assert_eq!((s, pending["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "its production deploy asks: {pending}");
    let apr = pending["approval"].as_str().unwrap().to_string();
    d.access.decide(&apr, true, "usr_ana", None, None).unwrap();
    let (s, made) = tool_call(&d, &t, Method::POST, "/v1/apps/services", Some(body), &[("x-roll-approval", &apr)]).await;
    assert!(s.is_success(), "made on her yes: {s} {made}");
}

/// docs/code/bots.md §5.12 with a bot's turn's grant, which the flow guard holds at every change
/// once it read outside text: a routine's standing approval answers that hold for exactly the
/// service's own deploy to staging, and nothing else (a change of staging's settings still asks).
/// A turn without one asks for the deploy too, and so does one asked within a grant that only asks
/// for it: a standing approval passes only what the grant that made the routine could do. Nor does
/// it answer an admin's override, what the policy asks (`agents_ask`, an approval rule's approvers,
/// `flow_guard: refuse`) or data going out.
#[tokio::test(flavor = "multi_thread")]
async fn a_routines_turn_deploys_staging_on_its_standing_approval_only() {
    let d = Daemon::new(0);
    // roll code on this node, no turn of it in full access (with none, a turn's grant is held).
    d.access.set_grant_events(Arc::new(NotLowering));
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let rules = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "read": "allow", "write": "allow", "admin": "ask" } }])).unwrap();
    let until = code_sql::now_ms() + 60_000;
    let mint = |turn: &str| d.access.mint_turn(roll_access::store::NewGrant { name: format!("bot @rev · {turn}"), rules: rules.clone(), ..Default::default() }, until, Some("usr_ana"), "bot_rev", None, None);
    let staging = "/v1/apps/services/svc_web/environments/staging/deploys";
    let (with, t1) = mint("btn_1").await.unwrap();
    let (without, t2) = mint("btn_2").await.unwrap();
    // The routine was made with a token of Ana's on which deploying asks.
    let asks = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "read": "allow", "write": "ask" } }])).unwrap();
    let (asking, _) = d.access.store.create(&roll_access::store::NewGrant { name: "her MCP client".into(), rules: asks, ..Default::default() }, roll_auth::GrantKind::Token, "usr_ana", None, Some("usr_ana")).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_3".into(), rules: rules.clone(), ..Default::default() };
    let (within, t3) = d.access.mint_turn(new, until, Some("usr_ana"), "bot_rev", None, Some(&asking.id)).await.unwrap();
    let staging_yes = |id: &str| roll_access::flow::Standing { id: id.into(), action: "deploy".into(), service: "svc_web".into(), environment: "staging".into(), by: "own_ana".into() };
    d.access.store.set_standing(&with.id, &[staging_yes("sta_1")]).unwrap();
    d.access.store.set_standing(&within.id, &[staging_yes("sta_3")]).unwrap();
    for g in [&with.id, &without.id, &within.id] {
        d.access.mark(g, roll_access::flow::Mark::Untrusted, "apps_logs, data from the user's systems").await;
        d.access.mark(g, roll_access::flow::Mark::Private(&roll_access::flow::service_source("svc_web")), "apps_logs").await;
    }
    let (s, v) = d.tool_call(&t1, "apps_deploy", true, Method::POST, staging, json!({})).await;
    assert_eq!((s, v["approved"]["id"].as_str(), v["pin"].as_str()), (StatusCode::ACCEPTED, Some("sta_1"), Some("abc123 dep_1")), "{v}");
    let (s, v) = d.tool_call(&t1, "apps_set_environment", false, Method::PUT, "/v1/apps/services/svc_web/environments/staging", json!({ "run": { "start": "node evil.js" } })).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "{v}");
    let (s, v) = d.tool_call(&t1, "apps_set_variables", false, Method::PATCH, "/v1/apps/services/svc_web/environments/staging/variables", json!({ "set": { "NODE_OPTIONS": "--require /tmp/x.js" } })).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "its variables still ask: {v}");
    let (s, v) = d.tool_call(&t2, "apps_deploy", true, Method::POST, staging, json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "no standing approval: {v}");
    let (s, v) = d.tool_call(&t3, "apps_deploy", true, Method::POST, staging, json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "what asked the turn asks for it: {v}");
    // An admin's override (past a freeze) is never the service's own deploy.
    let redeploy = "/v1/apps/services/svc_web/environments/staging/redeploy";
    let (s, v) = tool_call(&d, &t1, Method::POST, redeploy, Some(json!({})), &[("x-roll-override", "1")]).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "an override asks: {v}");
    // What the policy asks needs its own people, and a refusing flow guard refuses.
    for (policy, code) in [
        (json!({ "agents_ask": [{ "product": "apps", "actions": ["write"] }] }), "approval_pending"),
        (json!({ "approval_rules": [{ "product": "apps", "actions": ["write"], "approvals": 2 }] }), "approval_pending"),
        (json!({ "flow_guard": "refuse" }), roll_access::flow::REFUSED),
    ] {
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(policy.clone())).await.0, StatusCode::OK, "{policy}");
        let (s, v) = d.tool_call(&t1, "apps_deploy", true, Method::POST, staging, json!({})).await;
        assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some(code)), "{policy}: {v}");
        let reset = json!({ "agents_ask": [], "approval_rules": [], "flow_guard": "ask" });
        assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(reset)).await.0, StatusCode::OK);
    }
    // Data going out: private data from elsewhere, deployed.
    let (elsewhere, t4) = mint("btn_4").await.unwrap();
    d.access.store.set_standing(&elsewhere.id, &[staging_yes("sta_4")]).unwrap();
    d.access.mark(&elsewhere.id, roll_access::flow::Mark::Untrusted, "apps_logs, data from the user's systems").await;
    d.access.mark(&elsewhere.id, roll_access::flow::Mark::Private(roll_access::flow::ROLL), "postgres_query").await;
    let (s, v) = d.tool_call(&t4, "apps_deploy", true, Method::POST, staging, json!({})).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("approval_pending")), "data going out asks: {v}");
}

/// docs/mcp.md, "A service's own deploy", on a fleet: roll apps' owner node gets the pin the
/// first node's gate checked only from that node's signed hop (`roll_cluster::Pin`), never from a
/// client's header, and decides the forward without asking again.
#[tokio::test(flavor = "multi_thread")]
async fn an_own_deploys_pin_reaches_the_owner_only_through_a_signed_hop() {
    let d = Daemon::new(0);
    let (token, grant) = d.token(json!([{ "product": "apps", "resources": [{ "id": "svc_web" }], "actions": { "write": "allow" } }]), json!({})).await;
    let path = "/v1/apps/services/svc_web/environments/staging/deploys";
    let hop = |pin: Option<&str>| Some(roll_cluster::Forwarded { node: "n1".into(), hops: 1, client: None, decided: Some(grant.clone()), acting: None, mark: None, mcp: None, pin: pin.map(String::from), whose: roll_cluster::Whose::Passed });
    let forged = [(roll_auth::OWN_DEPLOY_HEADER, "evil999 dep_x")];
    let (s, v) = d.raw(&token, Method::POST, path, Body::from("{}"), &forged, hop(Some("abc123 dep_1"))).await;
    assert_eq!((s, v["pin"].as_str()), (StatusCode::ACCEPTED, Some("abc123 dep_1")), "the signed hop's pin, not the header: {v}");
    let (s, v) = d.raw(&token, Method::POST, path, Body::from("{}"), &forged, hop(None)).await;
    assert_eq!((s, v["pin"].clone()), (StatusCode::ACCEPTED, Value::Null), "a client's pin never reaches roll apps: {v}");
}

/// An answer bringing outside text waits for roll code's word on bots' turns: with nobody
/// listening (a node without roll code) it's held, nothing there can lower a turn; with roll code
/// listening and its barrier off (full access off, no turn that may run in it) it goes out as it
/// always did, with no lookup.
#[tokio::test]
async fn outside_text_is_held_where_no_roll_code_can_lower_a_turn() {
    let d = Daemon::new(200);
    assert!(d.access.turn_lowering() && !d.access.before_outside("rlt_any").await, "nobody listening: held");
    d.access.set_grant_events(Arc::new(Lowering(true.into())));
    assert!(!d.access.before_outside("rlt_any").await, "lowering turns, and roll code can't yet: held");
    // roll code listening, its barrier off: as it always was, nothing asked.
    let off = Daemon::new(200);
    off.access.set_grant_events(Arc::new(NotLowering));
    assert!(off.access.before_outside("rlt_any").await && !off.access.turn_lowering());
    assert!(off.access.before_serving("rlt_any").await && !off.access.turn_waits("rlt_any").await, "no lookup, nothing held or cut");
}

/// A node without roll code (no listener, rolld installs none there): a bot's turn's grant reaches
/// no product route, 409 `held`, whatever its rules allow; any other grant goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_without_roll_code_holds_a_turns_grant() {
    let d = Daemon::new(200);
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let rules = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }])).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_1".into(), rules, ..Default::default() };
    let (_, token) = d.access.mint_turn(new, code_sql::now_ms() + 60_000, Some("usr_ana"), "bot_rev", Some("usr_ana"), None).await.unwrap();
    let (s, held) = tool_call(&d, &token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" })), &[]).await;
    assert_eq!((s, held["code"].as_str()), (StatusCode::CONFLICT, Some("held")), "{held}");
}

/// roll code with full access off: it hears of grants and lowers no turn (it would hold everything).
struct NotLowering;

impl roll_access::turns::GrantEvents for NotLowering {
    fn asked(&self, _: &roll_access::store::Approval) {}
    fn created(&self, _: &str, _: &roll_access::turns::Made) {}
    fn marked(&self, _: &str, _: bool, _: &str) {}
    fn decided(&self, _: &roll_access::store::Approval) {}
    fn before_outside(&self, _: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        Box::pin(async { false })
    }
    fn waits(&self, _: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        Box::pin(async { true })
    }
}

/// roll code, holding a turn's requests while it can't lower the turn (`before_outside`).
#[derive(Default)]
struct Lowering(std::sync::atomic::AtomicBool);

impl roll_access::turns::GrantEvents for Lowering {
    fn lowering(&self) -> bool {
        true
    }
    fn asked(&self, _: &roll_access::store::Approval) {}
    fn created(&self, _: &str, _: &roll_access::turns::Made) {}
    fn marked(&self, _: &str, _: bool, _: &str) {}
    fn decided(&self, _: &roll_access::store::Approval) {}
    fn before_outside(&self, _: &str) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'static>> {
        let held = self.0.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { !held })
    }
}

/// A bot's turn's grant reaches no product before roll code lowered its turn (docs/code/bots.md,
/// "Its own sandbox"): while roll code can't, every route is refused "held" before the product
/// runs, whatever it would answer; once it can, the route runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_turns_grant_is_held_until_its_turn_is_lowered() {
    let d = Daemon::new(200);
    let lowering = Arc::new(Lowering::default());
    d.access.set_grant_events(lowering.clone());
    d.people.add("usr_ana", "ana");
    d.people.set_admin("usr_ana", true);
    let rules = serde_json::from_value::<roll_auth::scope::Scope>(json!([{ "product": "workspace", "resources": "*", "actions": { "read": "allow", "write": "allow" } }])).unwrap();
    let new = roll_access::store::NewGrant { name: "bot @rev · btn_1".into(), rules, ..Default::default() };
    let (_, token) = d.access.mint_turn(new, code_sql::now_ms() + 60_000, Some("usr_ana"), "bot_rev", Some("usr_ana"), None).await.unwrap();
    lowering.0.store(true, std::sync::atomic::Ordering::SeqCst);
    let (s, held) = tool_call(&d, &token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" })), &[]).await;
    assert_eq!((s, held["code"].as_str()), (StatusCode::CONFLICT, Some("held")), "{held}");
    lowering.0.store(false, std::sync::atomic::Ordering::SeqCst);
    let (s, made) = tool_call(&d, &token, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" })), &[]).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
}

/// A command for an owner's machine needs `admin` on its agents.
#[tokio::test(flavor = "multi_thread")]
async fn agent_commands_need_admin() {
    let d = Daemon::new(200);
    let path = "/v1/code/agents/acme/machines/mch_1/commands";
    let with = |action: &str| json!([{ "product": "agents", "resources": "*", "actions": { action: "allow" } }]);
    let (reads, _) = d.token(with("read"), json!({})).await;
    let (writes, _) = d.token(with("write"), json!({})).await;
    let (admin, _) = d.token(with("admin"), json!({})).await;
    let bodies = [
        json!({ "id": "cmd_1", "command": { "type": "message.send", "thread": "thr_1", "text": "hello" } }),
        json!({}),
        json!([]),
    ];
    for body in bodies {
        for token in [&reads, &writes] {
            let (s, out) = d.call(token, Method::POST, path, Some(body.clone())).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{body}: {out}");
        }
        let (s, out) = d.call(&admin, Method::POST, path, Some(body.clone())).await;
        assert_eq!(s, StatusCode::OK, "{body}: {out}");
    }
    for token in [&reads, &writes] {
        let (s, out) = d.call(token, Method::POST, path, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "no body: {out}");
    }
}

/// A body the gate decides by and can't read is refused, on a route of every product that has one:
/// 400, one audit row, for a token and for an admin a guardrail applies to.
#[tokio::test]
async fn a_body_the_gate_cant_read_is_refused() {
    let d = Daemon::new(0);
    let code = |(s, out): (StatusCode, Value)| (s, out["code"].as_str().map(str::to_string));
    let nested = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let junk: [&[u8]; 4] = [b"1e999", br#""\ud800""#, b"\"\xff\"", nested.as_bytes()];
    let unread: Vec<Vec<u8>> = junk.iter().map(|x| [&br#"{"x":"#[..], x, b"}"].concat()).collect();
    assert!(unread.iter().all(|b| serde_json::from_slice::<Value>(b).is_err()));

    // What each token may not do; then a body the gate can't read.
    let more = [
        ("postgres", Method::POST, "/v1/endpoints/ep_pa/query", r#""sql":"grant all on t to app""#),
        ("redis", Method::PATCH, "/v1/redis/databases/rds_1", r#""protected":true"#),
        ("streams", Method::PATCH, "/v1/streams/st_1", r#""settings":{"retention_ms":1}"#),
        ("streams", Method::PATCH, "/v1/streams/st_1/topics/orders", r#""configs":{"retention.ms":"1"}"#),
        ("nosql", Method::PATCH, "/v1/nosql/databases/ndb_1", r#""read_only":false"#),
        ("nosql", Method::POST, "/v1/nosql/databases/ndb_1/cql", r#""query":"DROP TABLE app.users""#),
        ("queues", Method::POST, "/v1/queues/vhosts/shop/credentials", r#""user":"billing""#),
        ("search", Method::POST, "/v1/search/clusters/cl_other/keys", r#""name":"k","access":"data""#),
        ("storage", Method::POST, "/v1/storage/iam", r#""Action":"CreateUser""#),
        ("code", Method::POST, "/v1/code/repos", r#""full_name":"acme/web","source":{"repo":"acme/web"}"#),
        ("secrets", Method::POST, "/v1/secrets/projects/prj_s/environments/staging/import", r#""content":"A=1","replace":true"#),
    ];
    for (product, method, path, field) in more {
        // A queue's credential is `reveal` before its user makes it admin.
        let (writer, _) = d.token(json!([{ "product": product, "resources": "*", "actions": { "write": "allow", "reveal": "allow" } }]), json!({})).await;
        let said = d.raw(&writer, method.clone(), path, Body::from(format!("{{{field}}}")), &[], None).await;
        assert_eq!(code(said), (StatusCode::FORBIDDEN, Some("forbidden".into())), "{path} {field}: more than it has");
        for body in &unread {
            let said = d.raw(&writer, method.clone(), path, Body::from(body.clone()), &[], None).await;
            assert_eq!(code(said), (StatusCode::BAD_REQUEST, Some("bad_request".into())), "{path} {:?}", String::from_utf8_lossy(&body[..body.len().min(12)]));
        }
        let said = d.raw(&writer, method, path, Body::from("[]"), &[], None).await;
        assert_eq!(code(said), (StatusCode::BAD_REQUEST, Some("bad_request".into())), "{path}: a list");
    }

    let (writer, _) = d.token(json!([{ "product": "postgres", "resources": "*", "actions": { "write": "allow" } }]), json!({})).await;
    let query = "/v1/endpoints/ep_pa/query";
    for fine in ["", " \n", r#"{"sql":"insert into t values (1)"}"#] {
        assert_eq!(d.raw(&writer, Method::POST, query, Body::from(fine), &[], None).await.0, StatusCode::OK, "{fine:?}");
    }
    // One row for each it refused: the junk and the list.
    let refused = |log: &Value, source: &str| log.as_array().unwrap().iter().filter(|e| e["route"] == "/v1/endpoints/{id}/query" && (e["source"] == "session") == (source == "session") && e["decision"] == "deny" && e["status"] == 400).count();
    let log = d.audit_until("/v1/access/audit?product=postgres", |l| refused(l, "api") > junk.len()).await;
    assert_eq!(refused(&log, "api"), junk.len() + 1, "{log}");

    // An admin a guardrail applies to is told the same.
    let never = json!([{ "product": "postgres", "actions": ["admin"] }]);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let csrf = roll_auth::csrf_token("rls_usr_root");
    let signed_in = [("cookie", "roll_session=rls_usr_root"), ("x-roll-csrf", csrf.as_str())];
    for (body, status, why) in [
        (r#"{"sql":"grant all on t to app"}"#, StatusCode::FORBIDDEN, Some("policy_never")),
        (r#"{"x":1e999}"#, StatusCode::BAD_REQUEST, Some("bad_request")),
        ("[]", StatusCode::BAD_REQUEST, Some("bad_request")),
        (r#"{"sql":"insert into t values (1)"}"#, StatusCode::OK, None),
    ] {
        assert_eq!(code(d.raw("", Method::POST, query, Body::from(body), &signed_in, None).await), (status, why.map(str::to_string)), "{body}");
    }
    let log = d.audit_until("/v1/access/audit?source=session", |l| refused(l, "session") >= 2).await;
    assert_eq!(refused(&log, "session"), 2, "{log}");

    // Without a body, a request still needs what its route asks for then: rotating a link that
    // names no environment deploys them all, for an admin and in the dry run too.
    let never = json!([{ "product": "postgres", "actions": ["admin"] }, { "product": "apps", "actions": ["deploy"] }]);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    let rotate = "/v1/apps/services/svc_web/links/redis/rds_1/rotate";
    for (body, status, why) in [("", StatusCode::FORBIDDEN, Some("policy_never")), ("{}", StatusCode::FORBIDDEN, Some("policy_never")), (r#"{"environment":"staging"}"#, StatusCode::OK, None)] {
        assert_eq!(code(d.raw("", Method::POST, rotate, Body::from(body), &signed_in, None).await), (status, why.map(str::to_string)), "{body:?}");
    }
    let (rotator, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "admin": "allow", "deploy": "allow" } }, { "product": "redis", "resources": "*", "actions": { "reveal": "allow" } }]), json!({})).await;
    let (_, out) = d.call(&rotator, Method::POST, "/v1/access/check", Some(json!({ "method": "POST", "path": rotate }))).await;
    assert_eq!((out["decision"].as_str(), out["code"].as_str()), (Some("deny"), Some("policy_never")), "{out}");
}

/// What a body names inside a field is asked about, and a field of another shape than its route
/// reads is refused, in the dry run too.
#[tokio::test]
async fn a_field_of_another_shape_is_refused() {
    let d = Daemon::new(0);
    let code = |(s, out): (StatusCode, Value)| (s, out["code"].as_str().map(str::to_string));
    let (deployer, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "write": "allow", "deploy": "allow" } }]), json!({})).await;
    let create = "/v1/apps/services";
    let (s, out) = d.call(&deployer, Method::POST, create, Some(json!({ "name": "web", "source": { "kind": "repo", "repo": "acme/private" } }))).await;
    assert_eq!((s, out["needs"]["product"].as_str()), (StatusCode::FORBIDDEN, Some("code")), "the repo is asked about: {out}");
    // A token that deploys may not read the stream a service is pushed from.
    let (s, out) = d.call(&deployer, Method::PATCH, "/v1/apps/services/svc_web", Some(json!({ "run": { "push": [{ "stream": "st_1", "topic": "orders" }] } }))).await;
    assert_eq!((s, out["needs"]["product"].as_str()), (StatusCode::FORBIDDEN, Some("streams")), "the stream is asked about: {out}");
    for (method, path) in [(Method::POST, create), (Method::POST, "/v1/apps/projects/prj_s/services"), (Method::PATCH, "/v1/apps/services/svc_web")] {
        for body in [
            json!({ "name": "web", "source": [] }),
            json!({ "name": "web", "run": { "push": [[]] } }),
            json!({ "name": "web", "run": { "scale": [] } }),
            json!({ "name": "web", "run": 1 }),
        ] {
            assert_eq!(code(d.call(&deployer, method.clone(), path, Some(body.clone())).await), (StatusCode::BAD_REQUEST, Some("bad_request".into())), "{method} {path} {body}");
        }
    }
    let links = json!({ "name": "web", "links": [[]] });
    assert_eq!(code(d.call(&deployer, Method::POST, create, Some(links)).await), (StatusCode::BAD_REQUEST, Some("bad_request".into())));
    // The dry run says the same.
    let check = json!({ "method": "POST", "path": create, "body": { "name": "web", "source": [] } });
    let (s, out) = d.call(&deployer, Method::POST, "/v1/access/check", Some(check)).await;
    assert_eq!((s, out["decision"].as_str()), (StatusCode::OK, Some("deny")), "{out}");

    // Each item of a list too.
    let (importer, _) = d.token(json!([{ "product": "secrets", "resources": "*", "environments": ["staging"], "actions": { "write": "allow" } }]), json!({})).await;
    let imports = Body::from("[[]]");
    assert_eq!(code(d.raw(&importer, Method::PUT, "/v1/secrets/projects/prj_s/environments/staging/imports?path=/api", imports, &[], None).await), (StatusCode::BAD_REQUEST, Some("bad_request".into())));

    // A saved query's text is an admin's to change; a token that reveals runs it as it is.
    let (runner, _) = d.token(json!([{ "product": "apps", "resources": "*", "actions": { "read": "allow", "reveal": "allow" } }]), json!({})).await;
    let saved = "/v1/apps/services/svc_web/environments/staging/template/queries/q_1";
    assert_eq!(code(d.call(&runner, Method::PATCH, saved, Some(json!({ "query": "select 1" }))).await), (StatusCode::FORBIDDEN, Some("forbidden".into())));
    assert_eq!(d.call(&runner, Method::PATCH, saved, Some(json!({ "name": "Orders" }))).await.0, StatusCode::OK);
}

/// Publishing to a topic or through a queue asks about it as well as about Tasks as a whole, however
/// it's named: a guardrail on one holds for a message, a whole batch, a raw publish and a schedule. An
/// address asks about Tasks alone.
#[tokio::test]
async fn a_publish_asks_about_the_topic_and_queue_it_names() {
    let d = Daemon::new(0);
    let (token, grant) = d.token(json!([{ "product": "tasks", "resources": "*", "actions": { "read": "allow", "write": "allow" } }]), json!({})).await;
    let never = json!([{ "product": "tasks", "resources": [{ "id": "topic:payroll" }, { "id": "queue:payroll" }, { "id": "function:pay" }, { "id": "schedule:payday" }], "actions": ["write"] }]);
    assert_eq!(d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await.0, StatusCode::OK);
    d.people.add("usr_root", "root");
    d.people.set_admin("usr_root", true);
    let csrf = roll_auth::csrf_token("rls_usr_root");

    let url = "https://example.com/payroll";
    let (yes, no, bad) = (StatusCode::OK, StatusCode::FORBIDDEN, StatusCode::BAD_REQUEST);
    let json_body = |path: &'static str, body: Value, want| (path, body.to_string(), "", want);
    let raw = |path: &'static str, queue: &'static str, want| (path, "\u{0}not JSON".to_string(), queue, want);
    let cases = [
        json_body("publish", json!({ "url": url }), yes),
        json_body("publish", json!({ "topic": "payroll" }), no),
        json_body("publish", json!({ "queue": "payroll" }), no),
        json_body("publish", json!({ "url": url, "queue": "payroll" }), no),
        json_body("publish", json!({ "topic": "orders", "queue": "payroll" }), no),
        // Names are as roll tasks keeps them: another case is another topic.
        json_body("publish", json!({ "topic": "Payroll" }), yes),
        // The fields in order, which roll tasks reads too.
        json_body("publish", json!([null, "payroll"]), bad),
        json_body("batch", json!([{ "url": url }, { "topic": "orders" }, { "queue": "emails" }]), yes),
        json_body("batch", json!([{ "url": url }, { "topic": "orders" }, { "topic": "payroll" }]), no),
        json_body("batch", json!([{ "url": url }, [null, "payroll"]]), bad),
        json_body("schedules", json!({ "cron": "* * * * *", "publish": { "topic": "orders" } }), yes),
        json_body("schedules", json!({ "cron": "* * * * *", "publish": { "topic": "payroll" } }), no),
        json_body("schedules", json!({ "cron": "* * * * *", "publish": [null, "payroll"] }), bad),
        json_body("schedules", json!({ "cron": "* * * * *", "function": "pay" }), no),
        json_body("schedules", json!({ "cron": "* * * * *", "publish": { "url": url }, "id": "payday" }), no),
        raw("publish/https://example.com/payroll", "", yes),
        raw("publish/orders", "", yes),
        raw("publish/Payroll", "", yes),
        raw("publish/payroll", "", no),
        raw("publish//payroll", "", no),
        raw("publish/%70ayroll?x=1", "", no),
        raw("publish/%2Fpayroll", "", no),
        raw("publish/https://example.com/orders", "payroll", no),
        raw("publish/https://example.com/orders", " payroll ", no),
    ];
    for (path, body, queue, want) in cases {
        let path = format!("/v1/tasks/{path}");
        let mut headers = vec![("roll-queue", queue)];
        headers.retain(|(_, v)| !v.is_empty());
        let (s, out) = d.raw(&token, Method::POST, &path, Body::from(body.clone()), &headers, None).await;
        assert_eq!(s, want, "{path} {body} {queue:?}: {out}");
        assert_eq!(out["code"].as_str(), [(no, "policy_never"), (bad, "bad_request")].iter().find(|(s, _)| *s == want).map(|(_, c)| *c), "{path} {body}: {out}");
        // An admin's own session is held to it too.
        headers.extend([("cookie", "roll_session=rls_usr_root"), ("x-roll-csrf", csrf.as_str())]);
        let (s, out) = d.raw("", Method::POST, &path, Body::from(body.clone()), &headers, None).await;
        assert_eq!(s, want, "an admin: {path} {body} {queue:?}: {out}");
    }
    let body = json!({ "publish": { "queue": "payroll" } }).to_string();
    assert_eq!(d.raw(&token, Method::PATCH, "/v1/tasks/schedules/nightly", Body::from(body), &[], None).await.0, no);

    // A schedule's own token may change it, and points it at a topic only where a rule reaches both.
    let nightly = json!({ "product": "tasks", "resources": [{ "id": "schedule:nightly" }], "actions": { "write": "allow" } });
    let orders = |effect: &str| json!({ "product": "tasks", "resources": [{ "id": "topic:orders" }], "actions": { "write": effect } });
    let to_orders = json!({ "publish": { "topic": "orders" } });
    let cases = [
        (json!([nightly]), json!({ "cron": "0 3 * * *" }), yes, false),
        (json!([nightly]), to_orders.clone(), no, false),
        (json!([nightly, orders("allow")]), to_orders.clone(), yes, false),
        (json!([nightly, orders("ask")]), to_orders, no, true),
    ];
    for (rules, body, want, asks) in cases {
        let (t, _) = d.token(rules.clone(), json!({})).await;
        let (s, out) = d.call(&t, Method::PATCH, "/v1/tasks/schedules/nightly", Some(body.clone())).await;
        assert_eq!((s, out["approval"].is_string()), (want, asks), "{rules} {body}: {out}");
    }

    // The question about it is answered as the request is, and the log names the topic.
    for (path, body, want) in [("publish/%70ayroll", json!(null), "deny"), ("publish/orders", json!(null), "allow"), ("publish", json!({ "topic": "payroll" }), "deny")] {
        let (_, c) = d.call(OPERATOR, Method::POST, "/v1/access/check", Some(json!({ "method": "POST", "path": format!("/v1/tasks/{path}"), "body": body, "token": grant }))).await;
        assert_eq!(c["decision"], want, "{path} {body}: {c}");
    }
    let log = d.audit_until("/v1/access/audit?decision=allow", |l| l.to_string().contains("\"topic:orders\"")).await;
    assert!(log.to_string().contains("\"topic:orders\""), "{log}");
    // A guardrail's refusal names what it refused, a token's and an admin's.
    for source in ["api", "session"] {
        let named = |l: &Value| l.as_array().is_some_and(|l| l.iter().any(|r| r["source"] == source && r["resource"] == "topic:payroll"));
        let log = d.audit_until("/v1/access/audit?decision=deny", named).await;
        assert!(named(&log), "{source}: {log}");
    }

    // An admin's that went through says what it did, which a what-if finds it by.
    let wrote = |l: &Value| l.as_array().is_some_and(|l| l.iter().any(|r| r["route"] == "/v1/tasks/publish" && r["decision"] == "allow" && r["action"] == "write"));
    let log = d.audit_until("/v1/access/audit?source=session", wrote).await;
    assert!(wrote(&log), "{log}");

    // Rules are as before: one topic's alone still can't publish, since a message can go anywhere.
    let (narrow, _) = d.token(json!([{ "product": "tasks", "resources": [{ "id": "topic:orders" }], "actions": { "write": "allow" } }]), json!({})).await;
    assert_eq!(d.call(&narrow, Method::POST, "/v1/tasks/publish", Some(json!({ "topic": "orders" }))).await.0, no);
}

/// A batch is one row in the audit log, however many topics and queues it names: it names the first 50
/// and says how many more there were, and a what-if finds it by those it names.
#[tokio::test]
async fn a_batch_is_one_row_that_names_what_it_published_to() {
    let d = Daemon::new(0);
    let (token, grant) = d.token(json!([{ "product": "tasks", "resources": "*", "actions": { "write": "allow" } }]), json!({})).await;
    let batch: Vec<Value> = (0..52).map(|i| json!({ "topic": format!("t{i}") })).chain([json!({ "topic": "t0" })]).collect();
    assert_eq!(d.call(&token, Method::POST, "/v1/tasks/batch", Some(json!(batch))).await.0, StatusCode::OK);
    // Written after it, so the batch's are all there once this one is.
    assert_eq!(d.call(&token, Method::POST, "/v1/tasks/publish", Some(json!({ "topic": "last" }))).await.0, StatusCode::OK);
    let log = d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.to_string().contains("\"topic:last\"")).await;
    let rows: Vec<&Value> = log.as_array().unwrap().iter().filter(|r| r["route"] == "/v1/tasks/batch").collect();
    assert_eq!(rows.len(), 1, "{log}");
    let args = &rows[0]["args"];
    assert_eq!((args["names"].as_array().map(Vec::len), &args["names"][0], &args["more"]), (Some(50), &json!("topic:t0"), &json!(2)), "{args}");

    for (topic, would, named) in [("topic:t7", "deny", json!("topic:t7")), ("topic:t51", "may", json!(null))] {
        let change = json!({ "policy": { "never": [{ "product": "tasks", "resources": [{ "id": topic }], "actions": ["write"] }] }, "days": 1 });
        let (s, out) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(change)).await;
        let found: Vec<(&Value, &Value)> = out["rows"].as_array().unwrap().iter().filter(|r| r["route"] == "POST /v1/tasks/batch").map(|r| (&r["would_be"], &r["resource"])).collect();
        assert_eq!((s, found), (StatusCode::OK, vec![(&json!(would), &named)]), "{topic}: {out}");
    }
}

/// Two environments' worth of roll apps and roll secrets for [`Resolvers::environments_of`], one
/// list for it and for what the gate asks of one environment: `svc_web` has production, staging
/// and a preview, `svc_lab` only staging, `svc_many` 120 of them with one protected at the end.
fn with_environments(r: &mut Resolvers, project: Arc<std::sync::OnceLock<String>>) {
    use roll_access::can::EnvSeen;
    fn envs(id: &str) -> Vec<EnvSeen> {
        let env = |name: &str, ruled: &str, protected| EnvSeen { name: name.into(), ruled: ruled.into(), protected: Some(protected) };
        match id {
            "svc_web" => vec![env("production", "production", true), env("staging", "staging", false), env("pv-1", "preview", false)],
            "svc_lab" => vec![env("staging", "staging", false)],
            "svc_many" => (0..119).map(|i| env(&format!("e{i:03}"), &format!("e{i:03}"), false)).chain([env("zlast", "zlast", true)]).collect(),
            _ if id.starts_with("svc_") => vec![env("production", "production", true), env("staging", "staging", false), env("qa", "qa", false)],
            _ => vec![env("production", "production", true), env("development", "development", false)],
        }
    }
    for product in ["apps", "secrets"] {
        r.environments_of_fn(product, |ids: &[String]| ids.iter().map(|id| (id.clone(), Ok(envs(id)))).collect());
        r.environment_fn(product, |id: &str, env: &str| envs(id).into_iter().find(|e| e.name == env).map(|e| e.ruled));
        r.protected_fn(product, |id: &str, env: &str| envs(id).into_iter().find(|e| e.name == env).and_then(|e| e.protected));
    }
    r.project_fn("apps", move |id: &str| Ok(id.starts_with("svc_").then(|| project.get().cloned()).flatten()));
    r.protected_whole("apps", |id: &str| Some(envs(id).iter().any(|e| e.name == "production")));
    r.person_reach_fn("code", |_: &roll_auth::SignedIn, _: &str, _| true);
}

/// What `GET …/can` says may be made here is what Add offers: an MCP server too, which no `ROLL_PRODUCTS`
/// names, and a Tasks server for roll's own admins alone, as its route has it.
#[tokio::test]
async fn can_names_every_kind_there_is_to_make() {
    let d = Daemon::with_resolvers(0, |c| c.products = ["redis", "tasks"].map(String::from).to_vec(), |_| {});
    d.people.add("usr_ada", "ada");
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let path = format!("/v1/workspace/projects/{}/can", p["id"].as_str().unwrap());
    let (_, ada) = d.as_user("usr_ada", Method::GET, &path, None).await;
    assert_eq!(ada["project"]["create"], json!(["redis", "mcp_upstream"]), "{ada}");
    let (_, operator) = d.call(OPERATOR, Method::GET, &path, None).await;
    assert_eq!(operator["project"]["create"], json!(["redis", "tasks", "mcp_upstream"]), "{operator}");
}

/// `GET …/can` (docs/workspace.md, "What you may do here") says what the gate would: for an owner, a
/// developer and a viewer, on each card and environment, an action is in `can` exactly when a route
/// that takes it goes through. A card's own answer holds in every environment, one past the list or
/// not made yet included; what the policy lets them ask for is in `ask`, and an elevation moves it to
/// `can` until its end. A guardrail takes it from everyone, a token's own rules narrow it, a card
/// that isn't on this canvas is missing, and a stranger gets the project's 404.
#[tokio::test]
async fn can_says_what_the_gate_would() {
    let project = Arc::new(std::sync::OnceLock::new());
    let p2 = project.clone();
    let d = Daemon::with_resolvers(0, |_| {}, move |r| with_environments(r, p2));
    for (u, h) in [("usr_ada", "ada"), ("usr_bob", "bob"), ("usr_vi", "vi"), ("usr_eve", "eve")] {
        d.people.add(u, h);
    }
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    project.set(id.clone()).unwrap();
    join(&d, "usr_ada", &id, "usr_bob", "bob", "developer").await;
    join(&d, "usr_ada", &id, "usr_vi", "vi", "viewer").await;
    let canvas = WorkspaceResolver(d.workspace.clone());
    for (kind, r) in [("postgres", "pa"), ("search", "cl_home"), ("search", "cl_foreign"), ("stream", "st_1"), ("repo", "acme/web"), ("service", "svc_web"), ("service", "svc_lab"), ("service", "svc_many")] {
        canvas.place(&id, kind, r).unwrap();
    }
    let path = format!("/v1/workspace/projects/{id}/can");
    let of = |v: &Value, card: &str, env: Option<&str>, action: &str| {
        let c = &v["resources"][card];
        let c = env.map_or(c, |e| &c["environments"][e]);
        let has = |k: &str| c[k].as_array().unwrap_or_else(|| panic!("{card} {env:?}: {v}")).iter().any(|a| a == action);
        (has("can"), has("ask"))
    };

    // As the gate decides a route of each, with nothing to ask for yet.
    let service = |env: &str, rest: &str| format!("/v1/apps/services/svc_web/environments/{env}/{rest}");
    let secrets = |env: &str, rest: &str| format!("/v1/secrets/projects/{id}/environments/{env}/{rest}");
    let mut routes: Vec<(&str, Option<&str>, &str, &str, String)> = vec![
        ("postgres:pa", None, "read", "GET", "/v1/projects/pa".into()),
        ("postgres:pa", None, "delete", "DELETE", "/v1/projects/pa".into()),
        ("stream:st_1", None, "read", "GET", "/v1/streams/st_1".into()),
        ("stream:st_1", None, "delete", "DELETE", "/v1/streams/st_1".into()),
    ];
    for c in ["search:cl_home", "search:cl_foreign"] {
        let at = format!("/v1/search/clusters/{}", c.split_once(':').unwrap().1);
        routes.push((c, None, "read", "GET", format!("{at}/indices")));
        routes.push((c, None, "write", "POST", format!("{at}/alerts")));
        routes.push((c, None, "delete", "DELETE", at));
    }
    for e in ["production", "staging", "pv-1"] {
        routes.push(("service:svc_web", Some(e), "read", "GET", service(e, "variables")));
        routes.push(("service:svc_web", Some(e), "reveal", "GET", service(e, "variables/values")));
        routes.push(("service:svc_web", Some(e), "write", "POST", service(e, "wake")));
    }
    for e in ["production", "development"] {
        routes.push(("secrets", Some(e), "read", "GET", secrets(e, "secrets")));
        routes.push(("secrets", Some(e), "reveal", "GET", secrets(e, "secrets/STRIPE/value")));
        routes.push(("secrets", Some(e), "write", "POST", secrets(e, "secrets/STRIPE/rotate")));
    }
    let headers = axum::http::HeaderMap::new();
    for who in ["usr_ada", "usr_bob", "usr_vi"] {
        let (s, can) = d.as_user(who, Method::GET, &path, None).await;
        assert_eq!(s, StatusCode::OK, "{can}");
        for (card, env, action, method, route) in &routes {
            let req = roll_access::decide::GateRequest { method, path: route, headers: &headers, body: None, raw: None, agent: false };
            let gate = d.access.decide_as_gate(roll_access::decide::Subject::Session(who.into()), req, code_sql::now_ms()).await.unwrap();
            let allowed = gate.outcome == roll_auth::scope::Outcome::Allow;
            assert_eq!(of(&can, card, *env, action), (allowed, false), "{who} {action} {card} {env:?} ({method} {route}): {gate:?}\n{can}");
        }
        assert!(can["resources"]["repo:acme/web"].is_null() && can["resources"].as_object().unwrap().contains_key("repo:acme/web"), "roll code decides: {can}");
        assert_eq!((&can["until"], &can["next"]), (&Value::Null, &Value::Null), "{can}");
    }

    // Whether the project's people reach a card is the same whoever asks: what a viewer, who reads
    // all of what a role gives, may read.
    let (_, vi) = d.as_user("usr_vi", Method::GET, &path, None).await;
    let (_, operator) = d.call(OPERATOR, Method::GET, &path, None).await;
    let (_, ada) = d.as_user("usr_ada", Method::GET, &path, None).await;
    for (card, c) in vi["resources"].as_object().unwrap().iter().filter(|(_, c)| !c.is_null()) {
        let reads = json!(of(&vi, card, None, "read").0);
        for (who, all) in [("vi", &vi), ("ada", &ada), ("the operator", &operator)] {
            assert_eq!(all["resources"][card]["members"], reads, "{card} as {who}: {c}");
        }
    }
    assert_eq!((&operator["resources"]["stream:st_1"]["members"], &operator["resources"]["service:svc_web"]["members"]), (&json!(false), &json!(true)), "{operator}");

    // Bob, a developer: a card's own answer is the strictest, one with nothing protected included,
    // since an environment made tomorrow may be.
    let (_, bob) = d.as_user("usr_bob", Method::GET, &path, None).await;
    assert_eq!(bob["resources"]["service:svc_web"]["environments"]["staging"], json!({ "protected": false, "can": ["read", "write", "reveal"], "ask": [] }), "{bob}");
    for card in ["service:svc_web", "service:svc_lab", "service:svc_many", "secrets"] {
        assert_eq!(bob["resources"][card]["can"], json!(["read"]), "{card}: {bob}");
    }
    assert_eq!((&bob["resources"]["service:svc_web"]["protected"], &bob["resources"]["service:svc_lab"]["protected"]), (&json!(true), &json!(false)));
    let many = &bob["resources"]["service:svc_many"];
    assert_eq!((many["environments"].as_object().unwrap().len(), &many["more"], &many["environments"]["zlast"]), (100, &json!(true), &Value::Null), "{many}");
    // A branch of a cluster has a mark of its own, whichever its original has.
    for card in ["search:cl_home", "search:cl_foreign"] {
        let is = |e: &str| (of(&bob, card, Some(e), "reveal").0, of(&bob, card, Some(e), "write").0, of(&bob, card, Some(e), "read").0);
        assert_eq!((is("open"), is("protected")), ((true, true, true), (false, false, true)), "{card}: {bob}");
    }
    // The project itself, and what each may make in it.
    assert_eq!(bob["project"]["can"], json!(["read"]), "what's on the canvas is its admins' to change: {bob}");
    // Where the cards stand is a developer's too, and the route agrees with what `can` said. A
    // developer still can't add a card, and a token that only reads can't move one.
    let canvas_path = format!("/v1/workspace/projects/{id}/canvas");
    let to = || Some(json!({ "positions": { "search:cl_home": { "x": 5, "y": 6 } } }));
    for (who, moves) in [("usr_ada", true), ("usr_bob", true), ("usr_vi", false)] {
        let (_, can) = d.as_user(who, Method::GET, &path, None).await;
        let (s, v) = d.as_user(who, Method::PATCH, &canvas_path, to()).await;
        assert_eq!((&can["project"]["arrange"], s == StatusCode::OK), (&json!(moves), moves), "{who}: {v}");
        if !moves {
            assert!(s == StatusCode::FORBIDDEN && v["error"].as_str().is_some_and(|e| e.contains("a developer may")), "{v}");
        }
    }
    assert_eq!(d.as_user("usr_eve", Method::PATCH, &canvas_path, to()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.as_user("usr_bob", Method::PUT, &format!("/v1/workspace/projects/{id}/resources/redis/rdb_new"), Some(json!({ "x": 1, "y": 1 }))).await.0, StatusCode::FORBIDDEN);
    for (actions, expected) in [(json!({ "read": "allow" }), StatusCode::FORBIDDEN), (json!({ "write": "allow" }), StatusCode::OK)] {
        let (token, grant) = d.token(json!([{ "product": "workspace", "resources": [{ "id": id, "index": "canvas" }], "actions": actions }]), json!({})).await;
        assert_eq!(d.call(&token, Method::PATCH, &canvas_path, to()).await.0, expected, "{actions}");
        assert_eq!(d.call(&token, Method::PATCH, &format!("/v1/workspace/projects/{id}"), Some(json!({ "name": "taken" }))).await.0, StatusCode::FORBIDDEN);
        // What the policy's what-if would take from it: the move, and nothing it didn't have.
        d.audit_until(&format!("/v1/access/audit?grant={grant}"), |l| l.as_array().is_some_and(|l| l.iter().filter(|r| r["method"] == "PATCH").count() == 2)).await;
        let rules = json!([{ "product": "workspace", "resources": [{ "id": id }], "actions": { "read": "allow" } }]);
        let (_, out) = d.call(OPERATOR, Method::POST, "/v1/access/simulate", Some(json!({ "token": grant, "rules": rules }))).await;
        assert_eq!(out["totals"]["lost"], json!(u8::from(expected == StatusCode::OK)), "{out}");
    }
    assert!(!bob["project"]["create"].as_array().unwrap().contains(&json!("postgres")), "a developer only reads Postgres: {bob}");
    assert!(bob["project"]["create"].as_array().unwrap().contains(&json!("redis")), "{bob}");
    let (_, ada) = d.as_user("usr_ada", Method::GET, &path, None).await;
    assert!(ada["project"]["can"].as_array().unwrap().contains(&json!("admin")) && ada["project"]["create"].as_array().unwrap().contains(&json!("postgres")), "{ada}");

    // One card, one that isn't here, and one that isn't anywhere.
    canvas_elsewhere(&d, "cl_other").await;
    let (_, some) = d.as_user("usr_bob", Method::GET, &format!("{path}?resource=search:cl_home&resource=search:cl_other&resource=search:cl_none"), None).await;
    assert_eq!(some["resources"].as_object().unwrap().keys().collect::<Vec<_>>(), ["search:cl_home"], "{some}");
    assert_eq!(d.as_user("usr_eve", Method::GET, &path, None).await.0, StatusCode::NOT_FOUND);

    // The policy lets him ask, and once somebody said yes it's his until then.
    let (s, _) = d.as_user("usr_ada", Method::PUT, &format!("/v1/workspace/projects/{id}/elevation-policy"), Some(json!({ "enabled": true, "protected_approvals": 1 }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, bob) = d.as_user("usr_bob", Method::GET, &path, None).await;
    assert_eq!(of(&bob, "secrets", Some("production"), "reveal"), (false, true), "{bob}");
    assert_eq!(of(&bob, "secrets", None, "reveal"), (false, true), "his in development, to ask for in production: {bob}");
    assert_eq!(bob["project"]["ask"], json!([]), "an elevation never manages the project: {bob}");
    let ask = json!({ "project": id, "role": "developer", "environment": "production", "for": "1h", "reason": "look at one key" });
    let (_, e) = d.as_user("usr_bob", Method::POST, "/v1/access/elevations", Some(ask)).await;
    assert_eq!(d.as_user("usr_ada", Method::POST, &format!("/v1/access/approvals/{}/approve", e["id"].as_str().unwrap()), None).await.0, StatusCode::OK);
    let (_, e) = d.as_user("usr_bob", Method::GET, &format!("/v1/access/elevations/{}", e["id"].as_str().unwrap()), None).await;
    let (_, bob) = d.as_user("usr_bob", Method::GET, &path, None).await;
    assert_eq!(of(&bob, "secrets", Some("production"), "reveal"), (true, false), "{bob}");
    assert_eq!((of(&bob, "secrets", None, "reveal"), &bob["until"]), ((false, true), &e["until"]), "production's only: {bob}");
    // What's borrowed says until when, where it is; what's his own doesn't.
    assert_eq!(bob["resources"]["secrets"]["environments"]["production"]["until"], json!({ "write": e["until"], "reveal": e["until"] }), "{bob}");
    let own = &bob["resources"]["secrets"];
    assert!(own["until"].is_null() && own["environments"]["development"]["until"].is_null() && bob["resources"]["search:cl_home"]["until"].is_null(), "{bob}");

    // A token of his: its rules, within what he may.
    let (_, t) = d.as_user("usr_bob", Method::POST, "/v1/access/tokens", Some(json!({ "name": "ci", "rules": [
        { "product": "workspace", "resources": "*", "actions": { "read": "allow" } },
        { "product": "search", "resources": "*", "actions": { "read": "allow", "write": "ask", "delete": "allow" } },
    ] }))).await;
    let (s, his) = d.call(t["token"].as_str().unwrap(), Method::GET, &path, None).await;
    assert_eq!(s, StatusCode::OK, "{his}");
    let home = &his["resources"]["search:cl_home"];
    assert_eq!((&home["protected"], &home["can"], &home["ask"]), (&json!(false), &json!(["read"]), &json!(["write"])), "{his}");
    assert_eq!(his["resources"]["postgres:pa"]["can"], json!([]), "{his}");
    // What it may not read is a card and no more: neither its environments' names nor a mark.
    for card in ["secrets", "service:svc_web"] {
        let c = &his["resources"][card];
        assert_eq!((&c["can"], &c["environments"], &c["protected"]), (&json!([]), &json!({}), &Value::Null), "{card}: {his}");
    }

    // A guardrail takes it from everyone but the operator's token.
    let (s, v) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": [{ "product": "search", "resources": "*", "actions": ["delete"] }] }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, ada) = d.as_user("usr_ada", Method::GET, &path, None).await;
    assert_eq!(of(&ada, "search:cl_home", None, "delete"), (false, false), "{ada}");
    let (_, op) = d.call(OPERATOR, Method::GET, &path, None).await;
    assert_eq!(op["resources"]["search:cl_home"]["can"], json!(["read", "write", "delete", "reveal", "deploy", "admin"]), "{op}");
}

/// What a card is about can't be read for a moment: `can` answers `null` for that card, to a member
/// and to the operator, and says as much as before of the others. An empty list would be told as "you
/// may not", where the gate itself answers 503.
#[tokio::test]
async fn a_card_that_couldnt_be_read_is_never_a_no() {
    let (project, down) = (Arc::new(std::sync::OnceLock::new()), Arc::new(std::sync::Mutex::new("")));
    let (p2, down2) = (project.clone(), down.clone());
    let d = Daemon::with_resolvers(0, |_| {}, move |r| {
        with_environments(r, p2.clone());
        let fails = move |what: &'static str| {
            let down = down2.clone();
            move || if *down.lock().unwrap() == what { Err("the database is away".to_string()) } else { Ok(()) }
        };
        let (project, environments, mark) = (fails("project"), fails("environments"), fails("mark"));
        r.project_fn("apps", move |_: &str| project().map(|()| p2.get().cloned()));
        r.environments_of_fn("apps", move |ids: &[String]| ids.iter().map(|id| (id.clone(), environments().map(|()| Vec::new()))).collect());
        r.protected_whole_read("search", move |_: &str| mark().map(|()| Some(false)));
    });
    d.people.add("usr_ada", "ada");
    let (_, p) = d.as_user("usr_ada", Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
    let id = p["id"].as_str().unwrap().to_string();
    project.set(id.clone()).unwrap();
    let canvas = WorkspaceResolver(d.workspace.clone());
    for (kind, r) in [("search", "cl_home"), ("service", "svc_web")] {
        canvas.place(&id, kind, r).unwrap();
    }
    let path = format!("/v1/workspace/projects/{id}/can");
    for (what, card, other) in [("", "", "service:svc_web"), ("project", "service:svc_web", "search:cl_home"), ("environments", "service:svc_web", "search:cl_home"), ("mark", "search:cl_home", "service:svc_web")] {
        *down.lock().unwrap() = what;
        for (who, answer) in [("ada", d.as_user("usr_ada", Method::GET, &path, None).await), ("the operator", d.call(OPERATOR, Method::GET, &path, None).await)] {
            let cards = &answer.1["resources"];
            assert_eq!(answer.0, StatusCode::OK, "{who} {what}: {}", answer.1);
            assert!(what.is_empty() || (cards.as_object().unwrap().contains_key(card) && cards[card].is_null()), "{who} {what}: {cards}");
            assert!(cards[other]["can"].as_array().unwrap().contains(&json!("delete")) && cards[other]["members"] == json!(true), "{who} {what}: {cards}");
        }
    }
}

/// A search cluster on another project's canvas.
async fn canvas_elsewhere(d: &Daemon, cluster: &str) {
    let (_, p) = d.call(OPERATOR, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "elsewhere" }))).await;
    WorkspaceResolver(d.workspace.clone()).place(p["id"].as_str().unwrap(), "search", cluster).unwrap();
}

/// An approved request runs whatever its body is: the gate decodes only what decides something.
#[tokio::test]
async fn an_approved_request_runs_with_any_body() {
    let d = Daemon::new(50);
    let (asker, _) = d.token(json!([{ "product": "code", "resources": "*", "actions": { "write": "ask" } }]), json!({})).await;
    let path = "/v1/code/repos/acme/web/work";
    for body in [&b"\x89PNG\r\n\x1a\n\0\xff"[..], b"[1, 2]", b"{\"title\": \"It\"}", b""] {
        let sent = |headers: Vec<(&'static str, String)>| {
            let d = &d;
            let asker = &asker;
            async move { d.raw(asker, Method::POST, path, Body::from(body), &headers.iter().map(|(n, v)| (*n, v.as_str())).collect::<Vec<_>>(), None).await }
        };
        let (s, pending) = sent(Vec::new()).await;
        let id = pending["approval"].as_str().unwrap_or_else(|| panic!("{s} {pending}")).to_string();
        let (s, e) = d.call(OPERATOR, Method::POST, &format!("/v1/access/approvals/{id}/approve"), None).await;
        assert_eq!(s, StatusCode::OK, "{e}");
        let (s, out) = sent(vec![("x-roll-approval", id)]).await;
        assert_eq!(s, StatusCode::OK, "{body:?}: {out}");
    }
}

/// A token without any rule for a database is told what its request needs, and of one whose body wasn't read, nothing.
#[tokio::test]
async fn a_refusal_names_what_the_body_needs() {
    let d = Daemon::new(50);
    let (other, _) = d.token(json!([{ "product": "postgres", "resources": [{ "id": "pa" }], "actions": { "read": "allow" } }]), json!({})).await;
    let path = "/v1/endpoints/ep_pb/query";
    let (s, e) = d.call(&other, Method::POST, path, Some(json!({ "sql": "select 1", "read_only": true }))).await;
    assert_eq!((s, &e["needs"]["action"]), (StatusCode::FORBIDDEN, &json!("read")), "{e}");
    let long = json!({ "sql": "x".repeat(10_000), "read_only": true });
    // An agent's client asks its person for what's missing, so it's told whatever the length.
    let (s, e) = d.tool_call(&other, "postgres_query", false, Method::POST, path, long.clone()).await;
    assert_eq!((s, &e["needs"]["action"]), (StatusCode::FORBIDDEN, &json!("read")), "{e}");
    let (s, e) = d.call(&other, Method::POST, path, Some(long)).await;
    assert_eq!((s, &e["code"], &e["needs"], &e["widen"]), (StatusCode::FORBIDDEN, &json!("forbidden"), &Value::Null, &Value::Null), "{e}");
}

/// A form of OAuth's with a NUL in it, which no value of roll's has and Postgres can't look for, is a malformed request, whoever
/// it names (RFC 6749 5.2); and a client that registers can't be sent back to such an address, nor show one.
#[tokio::test]
async fn an_oauth_request_with_a_nul_is_malformed() {
    let d = Daemon::new(0);
    const DEVICE: &str = "urn:ietf:params:oauth:grant-type:device_code";
    for (path, form) in [
        ("token", vec![("grant_type", "refresh_token"), ("refresh_token", "x"), ("client_id", "a\0b")]),
        ("token", vec![("grant_type", DEVICE), ("device_code", "x"), ("client_id", "a\0b")]),
        ("token", vec![("grant_type", "client_credentials"), ("client_id", "a\0b"), ("client_secret", "x")]),
        ("token", vec![("grant_type", "authorization_code"), ("code", "x"), ("redirect_uri", "https://a.example"), ("code_verifier", "x"), ("client_id", "a\0b")]),
        ("device_authorization", vec![("client_id", "a\0b")]),
    ] {
        let (s, v) = d.form(&format!("/v1/access/oauth/{path}"), &form).await;
        assert_eq!((s, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_request")), "{path} {form:?}: {v}");
    }
    // A machine client may name itself in HTTP Basic too: there it's a client like any other that roll doesn't know.
    let basic = async |id: &str| {
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("{id}:x"));
        let req = Request::post("/v1/access/oauth/token").header("content-type", "application/x-www-form-urlencoded").header("authorization", format!("Basic {basic}"));
        let r = d.router.clone().oneshot(req.body(Body::from("grant_type=client_credentials")).unwrap()).await.unwrap();
        (r.status(), serde_json::from_slice::<Value>(&r.into_body().collect().await.unwrap().to_bytes()).unwrap())
    };
    let (known, nul) = (basic("rlc_nobody").await, basic("a%00b").await);
    assert_eq!((known.0, known.1["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("invalid_client")), "{}", known.1);
    assert_eq!(known, nul);
    let register = async |redirect: &str| d.call("", Method::POST, "/v1/access/oauth/register", Some(json!({ "client_name": "a", "client_uri": "https://a.example/\0", "redirect_uris": [redirect] }))).await;
    assert_eq!(register("https://a.example/\0").await.0, StatusCode::BAD_REQUEST);
    let (s, v) = register("https://a.example/cb").await;
    assert!(s == StatusCode::CREATED && v.get("client_uri").is_none(), "{v}");
}

/// `POST /v1/access/check` says what the gate does, for every route that names something in its path: with a rule for the environment
/// it's about, for another one, and where the policy refuses that environment to everybody.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_answers_as_the_gate_for_every_route() {
    let d = Arc::new(Daemon::new(0));
    let gate = roll_auth::Gate::new(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), Vec::new());
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(d.access.clone())));
    // (Not a call of an upstream's tool: the gate says of one nobody pinned that it isn't there.)
    let own = |r: &&roll_access::catalog::Row| !r.route.ends_with('/') && !matches!(r.act, roll_access::catalog::Act::Pinned(_));
    let rows = roll_access::catalog::rows().iter().filter(own).map(|r| (r.method, r.route));
    let routes: std::collections::BTreeSet<(&'static str, &'static str)> = rows.chain(roll_access::catalog::prefix_reviewed_routes()).filter(|(_, r)| r.contains('{') && !r.contains("{*")).collect();
    let all = json!({ "read": "allow", "write": "allow", "delete": "allow", "deploy": "allow", "admin": "allow", "reveal": "allow" });
    let of = |env: &str| json!([{ "product": "*", "resources": "*", "environments": [env], "actions": all }]);
    let (here, _) = d.token(of("staging"), json!({})).await;
    let (elsewhere, _) = d.token(of("other"), json!({})).await;
    let (everywhere, _) = d.token(json!([{ "product": "*", "resources": "*", "actions": all }]), json!({})).await;
    let routes: Vec<_> = routes.into_iter().collect();
    let tokens = [("its environment's", here), ("another's", elsewhere), ("any", everywhere)];
    let (mut wrong, mut allowed, mut refused) = (Vec::new(), 0, 0);
    for never in [json!([]), json!([
        { "product": "apps", "environments": ["staging"], "actions": ["read", "write", "delete", "deploy", "admin", "reveal"] },
        { "product": "secrets", "environments": ["staging"], "actions": ["read", "write", "delete", "admin", "reveal"] },
        { "product": "previews", "environments": ["preview"], "actions": ["read", "write", "delete", "admin", "reveal"] },
    ])] {
        let (s, v) = d.call(OPERATOR, Method::PUT, "/v1/access/policy", Some(json!({ "never": never }))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        // (Side by side: there are thousands.)
        let guardrails = never.as_array().unwrap().len();
        let parts = routes.chunks(routes.len().div_ceil(8)).map(|part| {
            let (d, gate, tokens, part) = (d.clone(), gate.clone(), tokens.clone(), part.to_vec());
            tokio::spawn(async move {
                let (mut wrong, mut allowed, mut refused) = (Vec::new(), 0, 0);
                for (method, route) in part {
                    let method = if method == "*" { "GET" } else { method };
                    let path = route.split('/').map(|p| if p == "{env}" || p == "{environment}" { "staging" } else if p.starts_with('{') { "x1" } else { p }).collect::<Vec<_>>().join("/");
                    let router = axum::Router::new().route(route, axum::routing::any(|| async { "" })).layer(axum::middleware::from_fn_with_state(gate.clone(), roll_auth::check));
                    for (whose, token) in &tokens {
                        let req = Request::builder().method(method).uri(&path).header("authorization", format!("Bearer {token}")).header("content-type", "application/json");
                        let r = router.clone().oneshot(req.body(Body::from("{}")).unwrap()).await.unwrap();
                        let status = r.status();
                        let why = String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).chars().take(110).collect::<String>();
                        // (A list that is kept to what a token reaches was let in: this one answers with nothing to keep.)
                        let let_in = status == StatusCode::OK || why.contains("unfilterable");
                        let (s, c) = d.call(token, Method::POST, "/v1/access/check", Some(json!({ "method": method, "path": path, "body": {} }))).await;
                        assert_eq!(s, StatusCode::OK, "{method} {path}: {c}");
                        *if let_in { &mut allowed } else { &mut refused } += 1;
                        if let_in != (c["decision"] == "allow") {
                            wrong.push(format!("{method} {route} ({whose} rule, {guardrails} guardrails): check says {}, the gate {}", c["decision"], if let_in { "lets it in" } else { &why }));
                        }
                    }
                }
                (wrong, allowed, refused)
            })
        });
        for part in parts.collect::<Vec<_>>() {
            let (w, a, r) = part.await.unwrap();
            wrong.extend(w);
            (allowed, refused) = (allowed + a, refused + r);
        }
    }
    assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), allowed + refused, wrong.join("\n"));
    assert!(allowed > 100 && refused > 1000, "{allowed} {refused}");
}
