//! Every route `api::router` declares (but the review and AI routes, in review.rs and
//! reviewer.rs) against every kind of caller, and the statuses (docs/code/http-api.md) that no
//! other file asserts. Errors are always JSON `{error}`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{App, app};
use serde_json::{Value, json};
use std::collections::HashMap;

const ADMIN: &str = "admin-secret";
const OK: StatusCode = StatusCode::OK;
const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;
const UNAUTHORIZED: StatusCode = StatusCode::UNAUTHORIZED;
const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;

/// Send a request and return its status. Error answers must be JSON `{error: string}`. Success
/// bodies aren't read (`/events` never ends).
async fn call(a: &App, method: &str, path: &str, body: Option<&Value>, token: Option<&str>) -> StatusCode {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = a.send(req).await;
    let s = resp.status();
    if s.is_client_error() || s.is_server_error() {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("{method} {path}: a {s} answers JSON, got {:?}", String::from_utf8_lossy(&bytes)));
        assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()), "{method} {path}: {s} without an error message: {v}");
    }
    s
}

/// A token-mode daemon: `acme` owns `pub` (public) and `priv` (private), each with a landing, a
/// change, a work item and a webhook; `other` is another owner. Tokens: acme's (`ci`), acme's
/// agent (`agent:bot`), other's, a revoked one of acme's, and two of acme's review apps (installed
/// on `priv`, and only on `pub`). Ids are in `ids`, keyed `{repo}.change` etc.
struct World {
    a: App,
    acme: String,
    agent: String,
    other: String,
    revoked: String,
    app_in: String,
    app_out: String,
    ids: HashMap<String, String>,
}

async fn world() -> World {
    let a = app(Some(ADMIN));
    let admin = Some(ADMIN);
    let token = |owner: &'static str, name: &'static str| {
        let a = &a;
        async move {
            let (s, t) = a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({ "name": name })), admin).await;
            assert_eq!(s, StatusCode::CREATED, "{t}");
            (t["token"].as_str().unwrap().to_string(), t["id"].as_str().unwrap().to_string())
        }
    };
    for owner in ["acme", "other"] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": owner, "kind": "org" })), admin).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let (acme, acme_id) = token("acme", "ci").await;
    let (other, _) = token("other", "ci").await;
    let (revoked, revoked_id) = token("acme", "old").await;
    let (s, _) = a.req("DELETE", &format!("/v1/code/owners/acme/tokens/{revoked_id}"), None, admin).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let mut ids = HashMap::from([("token".to_string(), acme_id)]);
    for (name, visibility) in [("pub", "public"), ("priv", "private")] {
        let p = format!("/v1/code/repos/acme/{name}");
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": name, "visibility": visibility })), admin).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let files = json!({ "README.md": { "content": "# hi\n" }, "a.txt": { "content": "a\n" }, "docs/x.md": { "content": "x\n" } });
        let (s, v) = a.req("POST", &format!("{p}/land"), Some(json!({ "message": "init", "files": files })), admin).await;
        assert_eq!(s, OK, "{v}");
        ids.insert(format!("{name}.cs"), v["changeset"].as_str().unwrap().to_string());
        let change_files = json!({ "c.txt": { "content": "c\n" }, "roll.toml": { "content": "[checks.t]\nimage = \"busybox\"\nrun = \"true\"\n" } });
        let (_, c) = a.req("POST", &format!("{p}/changes"), Some(json!({ "title": "c", "message": "c", "files": change_files })), admin).await;
        ids.insert(format!("{name}.change"), c["id"].as_str().unwrap().to_string());
        ids.insert(format!("{name}.cn"), c["number"].to_string());
        // One CI run of the change's head: run 1 of the repo.
        let r = a.code.repo_by_id(c["repo_id"].as_str().unwrap()).unwrap();
        let change = a.code.change_or_404(c["id"].as_str().unwrap()).unwrap();
        let settings = a.code.settings(&r).await;
        let cs = a.code.store.resolve(&r.id, &change.head).unwrap().unwrap();
        let job = code_control::ci::Job { repo: &r, settings: &settings, stage: code_control::ci::Stage::Change, cs, trusted: true, change: Some(&change), base: None, only: None, probe: false, changes: &[], rerun: None, look: false };
        a.code.ci_check(&job, &Passes, &|| true, &|_| {}).await.unwrap();
        ids.insert(format!("{name}.run"), "1".into());
        let (_, w) = a.req("POST", &format!("{p}/work"), Some(json!({ "title": "w" })), admin).await;
        ids.insert(format!("{name}.work"), w["id"].as_str().unwrap().to_string());
        ids.insert(format!("{name}.wn"), w["number"].to_string());
        let (s, h) = a.req("POST", &format!("{p}/webhooks"), Some(json!({ "url": "http://127.0.0.1:9/hook" })), admin).await;
        assert_eq!(s, StatusCode::CREATED, "{h}");
        ids.insert(format!("{name}.hook"), h["webhook"]["id"].as_str().unwrap().to_string());
        ids.insert(format!("{name}.delivery"), h["ping"].as_str().unwrap().to_string());
    }
    // acme's bot, which may write both repos: an `agent:` token is a bot's.
    a.bot("acme", "bot", &["acme/pub", "acme/priv"], admin).await;
    let (agent, _) = token("acme", "agent:bot").await;
    // Review apps of acme: one installed on the private repo, one only on the public one.
    let app_token = |installed: &'static str| {
        let a = &a;
        async move {
            let body = json!({ "name": format!("bot-{installed}"), "webhook_url": "https://example.com/r", "repos": [installed] });
            let (s, v) = a.req("POST", "/v1/code/owners/acme/review-apps", Some(body), admin).await;
            assert_eq!(s, StatusCode::CREATED, "{v}");
            v["token"].as_str().unwrap().to_string()
        }
    };
    let app_in = app_token("priv").await;
    let app_out = app_token("pub").await;
    World { a, acme, agent, other, revoked, app_in, app_out, ids }
}

impl World {
    /// `path` with `{r}` (the repo's name) and `{change}`, `{cn}`, `{work}`, `{wn}`, `{hook}`,
    /// `{delivery}`, `{cs}` (that repo's), `{token}` filled in.
    fn path(&self, repo: &str, path: &str) -> String {
        let mut p = path.replace("{r}", repo);
        for k in ["change", "cn", "work", "wn", "hook", "delivery", "cs", "run"] {
            p = p.replace(&format!("{{{k}}}"), &self.ids[&format!("{repo}.{k}")]);
        }
        p.replace("{token}", &self.ids["token"])
    }
}

const R: &str = "/v1/code/repos/acme/{r}";

/// A runner whose one check, `t`, passes.
struct Passes;

#[async_trait::async_trait]
impl code_control::Runner for Passes {
    async fn plan(&self, _: &code_control::model::RepoRow, _: &code_control::Tree<'_>) -> anyhow::Result<Vec<code_control::model::Check>> {
        Ok(vec![code_control::model::Check { name: "t".into(), status: code_control::model::CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None }])
    }
    async fn run(&self, _: &code_control::model::RepoRow, _: Option<&code_control::model::Change>, _: &code_control::Tree<'_>, k: &code_control::model::Check, log: &code_control::ci::RunLog) -> anyhow::Result<code_control::Ran> {
        // A run with no secret values arms its log with none before it prints.
        log.mask(&[]);
        log.write(b"ok\n");
        Ok(code_control::model::Check { status: code_control::model::CheckStatus::Success, summary: Some("ok".into()), ..k.clone() }.into())
    }
}

/// Routes that read a repo (`Code::readable`).
fn reads() -> Vec<(&'static str, String)> {
    let repo = |p: &str| ("GET", format!("{R}{p}"));
    vec![
        repo(""),
        repo("/refs"),
        repo("/clone-snapshot"),
        repo("/releases"),
        repo("/milestones"),
        repo("/landings"),
        repo("/tree/main"),
        repo("/tree/main/"),
        repo("/tree/main/docs"),
        repo("/blob/main/a.txt"),
        repo("/readme/main"),
        repo("/blame/main/a.txt"),
        repo("/statuses/main"),
        repo("/paths/main"),
        repo("/log"),
        repo("/changesets/{cs}"),
        repo("/compare/{cs}...main"),
        repo("/changes"),
        repo("/changes/{cn}"),
        repo("/work"),
        repo("/work/{wn}"),
        repo("/events"),
        repo("/queue"),
        repo("/ci"),
        repo("/stargazers"),
        repo("/releases/watch"),
        repo("/ci/runs"),
        repo("/ci/runs/{run}"),
        repo("/ci/runs/{run}/log"),
        repo("/ci/runs/{run}/files"),
        repo("/green"),
        repo("/ci/starter"),
        repo("/ci/estimate"),
        repo("/ci/runs/{run}/log/stream"),
        ("GET", "/v1/code/changes/{change}".into()),
        ("GET", "/v1/code/changes/{change}/revisions".into()),
        ("GET", "/v1/code/changes/{change}/events".into()),
        ("GET", "/v1/code/changes/{change}/runs".into()),
        ("GET", "/v1/code/changes/{change}/receipt".into()),
        ("GET", "/v1/code/work/{work}".into()),
        ("GET", "/v1/code/work/{work}/blockers".into()),
    ]
}

/// A change or work item as a document (`fetch`): the caller's own repos only, public or not.
fn documents() -> [(&'static str, String); 2] {
    [("GET", "/v1/code/documents/{change}".into()), ("GET", "/v1/code/documents/{work}".into())]
}

/// Routes that write to a repo (`Code::writable`, `writable_change`, `writable_work`).
fn writes() -> Vec<(&'static str, String)> {
    let repo = |m: &'static str, p: &str| (m, format!("{R}{p}"));
    let change = |m: &'static str, p: &str| (m, format!("/v1/code/changes/{{change}}{p}"));
    let work = |m: &'static str, p: &str| (m, format!("/v1/code/work/{{work}}{p}"));
    vec![
        repo("POST", "/changesets"),
        repo("POST", "/land"),
        repo("POST", "/changes"),
        repo("POST", "/work"),
        repo("POST", "/work/claim"),
        repo("POST", "/releases"),
        repo("POST", "/milestones"),
        repo("GET", "/attachments"),
        repo("GET", "/collaborators"),
        repo("PATCH", "/milestones/1"),
        repo("DELETE", "/milestones/1"),
        repo("POST", "/releases/notes"),
        repo("PATCH", "/releases/rel_x"),
        repo("POST", "/releases/rel_x/assets?name=a.zip"),
        repo("POST", "/releases/rel_x/assets/uploads?name=a.zip&size=1"),
        repo("PUT", "/releases/rel_x/assets/ras_x/parts/0"),
        repo("POST", "/releases/rel_x/assets/ras_x/complete"),
        repo("PATCH", "/releases/rel_x/assets/ras_x"),
        repo("DELETE", "/releases/rel_x/assets/ras_x"),
        repo("DELETE", "/releases/rel_x"),
        repo("POST", "/statuses/main"),
        repo("POST", "/ci/suggest"),
        repo("POST", "/ci/runs/{run}/cancel"),
        repo("POST", "/ci/runs/{run}/rerun"),
        repo("GET", "/ci/runners"),
        repo("GET", "/audit"),
        change("PATCH", ""),
        change("POST", "/second-look"),
        change("POST", "/second-look/look_x/verdict"),
        change("POST", "/enqueue"),
        change("DELETE", "/enqueue"),
        change("PATCH", "/enqueue"),
        change("POST", "/revise"),
        change("POST", "/land"),
        change("POST", "/close"),
        change("POST", "/reopen"),
        change("POST", "/revert"),
        change("POST", "/update"),
        change("PUT", "/auto-land"),
        change("DELETE", "/auto-land"),
        change("POST", "/checks"),
        change("POST", "/preview"),
        change("DELETE", "/preview"),
        change("GET", "/unstored/sha256:0"),
        change("POST", "/unstored/sha256:0/store"),
        work("PATCH", ""),
        work("POST", "/heartbeat"),
        work("POST", "/release"),
        work("POST", "/complete"),
        work("PUT", "/blockers"),
        work("PUT", "/plan"),
        work("POST", "/plan/approve"),
    ]
}

/// Routes that manage a repo's settings (`Code::check_manage`): writers, but not agent tokens.
fn manages() -> Vec<(&'static str, String)> {
    let repo = |m: &'static str, p: &str| (m, format!("{R}{p}"));
    vec![
        repo("PATCH", ""),
        repo("DELETE", ""),
        // A repo's collaborators: its admins grant and take them off.
        repo("PUT", "/collaborators/nobody"),
        repo("DELETE", "/collaborators/nobody"),
        repo("GET", "/leaks"),
        repo("GET", "/webhooks"),
        repo("POST", "/webhooks"),
        repo("GET", "/webhooks/{hook}"),
        repo("PATCH", "/webhooks/{hook}"),
        repo("DELETE", "/webhooks/{hook}"),
        repo("POST", "/webhooks/{hook}/ping"),
        repo("GET", "/webhooks/{hook}/deliveries"),
        repo("POST", "/webhooks/{hook}/deliveries/{delivery}/redeliver"),
        repo("POST", "/queue/pause"),
        repo("POST", "/queue/resume"),
        repo("POST", "/ci/reset"),
        repo("GET", "/ci/usage"),
        repo("PATCH", "/ci/runners"),
        repo("PUT", "/ci/runners/box"),
        repo("DELETE", "/ci/runners/box"),
        repo("PUT", "/remote"),
        repo("POST", "/import"),
        repo("POST", "/transfer"),
        ("POST", "/v1/code/changes/{change}/approve-run".into()),
    ]
}

/// Writes to the owner itself (`Code::manages`).
fn owner_writes() -> Vec<(&'static str, String)> {
    vec![
        ("PATCH", "/v1/code/owners/acme".into()),
        ("POST", "/v1/code/owners/acme/tokens".into()),
        ("DELETE", "/v1/code/owners/acme/tokens/{token}".into()),
        ("POST", "/v1/code/owners/acme/hosts".into()),
        ("DELETE", "/v1/code/owners/acme/hosts/hc_x".into()),
        ("PUT", "/v1/code/owners/acme/hosts/hc_x".into()),
        ("PUT", "/v1/code/owners/acme/pins".into()),
        ("POST", "/v1/code/owners/acme/ci/runners".into()),
        ("DELETE", "/v1/code/owners/acme/ci/runners/run_x".into()),
        ("PUT", "/v1/code/owners/acme/ci/actions".into()),
    ]
}

/// An owner's public page (`profile.rs`): anyone reads it.
const PROFILE_READS: [&str; 4] = ["/v1/code/owners/acme/profile", "/v1/code/owners/acme/followers", "/v1/code/owners/acme/following", "/v1/code/owners/acme/starred"];

/// Every caller × every repo route, on a public and a private repo: what the auth matrix in
/// docs/code/test-coverage.md says, route by route. Denials change nothing, so the same world
/// serves every row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_repo_route_follows_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (acme, agent, other) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()));
    let (app_in, app_out) = (Some(w.app_in.as_str()), Some(w.app_out.as_str()));
    // (caller, token, [public, private]) for each kind of route. Owners, admin and agents
    // writing are 2xx (contract.rs::auth_matrix, tokens.rs); here only the denials.
    let read: [(&str, Option<&str>, [StatusCode; 2]); 7] = [
        ("admin", Some(ADMIN), [OK, OK]),
        ("owner", acme, [OK, OK]),
        ("agent", agent, [OK, OK]),
        ("review app installed on priv", app_in, [OK, OK]),
        ("review app not installed on priv", app_out, [OK, NOT_FOUND]),
        ("another owner", other, [OK, NOT_FOUND]),
        ("anonymous", None, [OK, NOT_FOUND]),
    ];
    let write: [(&str, Option<&str>, [StatusCode; 2]); 4] = [
        ("review app installed on priv", app_in, [FORBIDDEN, FORBIDDEN]),
        ("review app not installed on priv", app_out, [FORBIDDEN, NOT_FOUND]),
        ("another owner", other, [FORBIDDEN, NOT_FOUND]),
        ("anonymous", None, [UNAUTHORIZED, NOT_FOUND]),
    ];
    let manage: [(&str, Option<&str>, [StatusCode; 2]); 5] = [
        ("agent", agent, [FORBIDDEN, FORBIDDEN]),
        ("review app installed on priv", app_in, [FORBIDDEN, FORBIDDEN]),
        ("review app not installed on priv", app_out, [FORBIDDEN, NOT_FOUND]),
        ("another owner", other, [FORBIDDEN, NOT_FOUND]),
        ("anonymous", None, [UNAUTHORIZED, NOT_FOUND]),
    ];
    let mut n = 0;
    for (routes, rows) in [(reads(), &read[..]), (writes(), &write[..]), (manages(), &manage[..])] {
        for (method, path) in &routes {
            for (who, token, want) in rows {
                for (repo, want) in [("pub", want[0]), ("priv", want[1])] {
                    let p = w.path(repo, path);
                    assert_eq!(call(a, method, &p, None, *token).await, want, "{who}: {method} {p}");
                    n += 1;
                }
            }
        }
    }
    assert!(n > 400, "{n} requests");
    // Documents are the caller's own knowledge: someone else's public repo is 404 too.
    for (_, path) in documents() {
        for (who, token, want) in [
            ("admin", Some(ADMIN), [OK, OK]),
            ("owner", acme, [OK, OK]),
            ("agent", agent, [OK, OK]),
            ("review app installed on priv", app_in, [NOT_FOUND, OK]),
            ("review app installed on pub", app_out, [OK, NOT_FOUND]),
            ("another owner", other, [NOT_FOUND, NOT_FOUND]),
            ("anonymous", None, [NOT_FOUND, NOT_FOUND]),
        ] {
            for (repo, want) in [("pub", want[0]), ("priv", want[1])] {
                let p = w.path(repo, &path);
                assert_eq!(call(a, "GET", &p, None, token).await, want, "{who}: GET {p}");
            }
        }
    }

    // The owner itself: managed by its own token (and admin), not by its agents or anyone else.
    for (method, path) in owner_writes() {
        let p = w.path("pub", &path);
        for (who, token, want) in [("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
            assert_eq!(call(a, method, &p, Some(&json!({ "name": "x" })), token).await, want, "{who}: {method} {p}");
        }
    }
    // Owner-only reads are 404 to everyone else, so they don't learn what's there.
    for (who, token, want) in [
        ("admin", Some(ADMIN), OK),
        ("owner", acme, OK),
        ("agent", agent, NOT_FOUND),
        ("review app", app_in, NOT_FOUND),
        ("another owner", other, NOT_FOUND),
        ("anonymous", None, NOT_FOUND),
    ] {
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/tokens", None, token).await, want, "{who}");
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/hosts", None, token).await, want, "{who}");
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/ci/runners", None, token).await, want, "{who}");
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/ci/actions", None, token).await, want, "{who}");
    }
    // Its repositories on GitHub are for those who may write here, and nobody else learns of them.
    for (who, token, list, one) in [("owner", acme, OK, NOT_FOUND), ("agent", agent, NOT_FOUND, NOT_FOUND), ("another owner", other, NOT_FOUND, NOT_FOUND), ("anonymous", None, UNAUTHORIZED, UNAUTHORIZED)] {
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/ci/actions/repos", None, token).await, list, "{who}");
        assert_eq!(call(a, "POST", "/v1/code/owners/acme/ci/actions/repos/acme/app", None, token).await, one, "{who}");
    }
    // What ran of every owner's the caller works in: its own list, never another's.
    for (who, token, want) in [("owner", acme, OK), ("agent", agent, OK), ("another owner", other, OK), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "GET", "/v1/code/ci/repos", None, token).await, want, "{who}");
    }
    // A CI runner's link and its jobs' calls take only a runner's token (a job's tree only its
    // attempt's grant): no caller's token opens them, the operator's included.
    for (who, token) in [("admin", Some(ADMIN)), ("owner", acme), ("agent", agent), ("anonymous", None), ("unknown runner", Some("rlci_0000"))] {
        assert_eq!(call(a, "GET", "/v1/code/ci/connect", None, token).await, UNAUTHORIZED, "{who}");
        // Nor do they open what one of roll's own machines asks.
        for what in ["connect", "trees/cs_x"] {
            assert_eq!(call(a, "GET", &format!("/v1/code/ci/machines/cim_x/{what}"), None, token).await, UNAUTHORIZED, "{who}: {what}");
        }
        for what in ["task", "done"] {
            assert_eq!(call(a, "POST", &format!("/v1/code/ci/actions/machines/ghr_x/{what}"), None, token).await, UNAUTHORIZED, "{who}: {what}");
        }
        for what in ["claim", "renew", "output?seq=1", "used", "ended"] {
            assert_eq!(call(a, "POST", &format!("/v1/code/ci/jobs/cij_x/1/{what}"), Some(&json!({})), token).await, UNAUTHORIZED, "{who}: {what}");
        }
        assert_eq!(call(a, "GET", "/v1/code/ci/jobs/cij_x/1/tree", None, token).await, UNAUTHORIZED, "{who}: tree");
    }
    // What the owner's CI runs cost: those who manage it.
    for (who, token, want) in [("admin", Some(ADMIN), OK), ("owner", acme, OK), ("agent", agent, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/ci/usage", None, token).await, want, "{who}");
    }
    // Connecting a host with the owner's credentials is the owner's to manage, as its tokens are.
    let connect = json!({ "owner": "acme", "name": "mirror", "source": { "git": { "url": "https://git.example.com/acme/app.git" } } });
    for (who, token, want) in [("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "POST", "/v1/code/repos", Some(&connect), token).await, want, "{who} connects a remote");
    }
    // Admin-only routes.
    for (who, token, want) in [("owner", acme, FORBIDDEN), ("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "POST", "/v1/code/owners", Some(&json!({ "name": "neworg" })), token).await, want, "{who} creates an owner");
        assert_eq!(call(a, "GET", "/v1/code/github/installations", None, token).await, want, "{who} lists installations");
    }
    // Creating a repo: the owner's writers.
    let create = json!({ "owner": "acme", "name": "fresh" });
    for (who, token, want) in [("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "POST", "/v1/code/repos", Some(&create), token).await, want, "{who}");
    }
    // A private repo the caller can't read hides from the listings too.
    for (who, token, sees) in [("owner", acme, true), ("review app installed on priv", app_in, true), ("review app not installed on priv", app_out, false), ("another owner", other, false), ("anonymous", None, false)] {
        let (_, list) = a.req("GET", "/v1/code/repos?owner=acme", None, token).await;
        let names: Vec<&str> = list.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
        assert_eq!(names.contains(&"priv"), sees, "{who}: {names:?}");
    }
    // Listings and owner pages answer everyone (filtered).
    for token in [Some(ADMIN), acme, agent, app_in, other, None] {
        for path in ["/v1/code/owners", "/v1/code/owners/acme", "/v1/code/repos", "/v1/code/repos?owner=acme", "/v1/code/names/acme/pub", "/v1/code/search?q=c"].into_iter().chain(PROFILE_READS) {
            assert_eq!(call(a, "GET", path, None, token).await, OK, "{token:?} {path}");
        }
    }
    // Following and starring are a person's: nobody here is one (an org's token, its agent's, an
    // app, the admin), on a repo they read or not.
    for (who, token, want) in [("admin", Some(ADMIN), FORBIDDEN), ("an org's token", other, FORBIDDEN), ("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        for method in ["PUT", "DELETE"] {
            assert_eq!(call(a, method, "/v1/code/owners/acme/follow", None, token).await, want, "{who}: {method} follow");
            for repo in ["pub", "priv"] {
                assert_eq!(call(a, method, &format!("/v1/code/repos/acme/{repo}/star"), None, token).await, want, "{who}: {method} star {repo}");
            }
        }
    }
}

/// roll bots' routes (docs/code/bots.md §8): an owner's bots are its members' to read (its own
/// bots included) and its admins' to change, never a bot's; a bot nobody may see is a 404. The
/// conversation on a change or an issue is its repo's readers' to read and a person's or a bot's
/// to post in (an org's token is neither); a comment is its author's to edit, and its author's or
/// the repo's admins' to delete. An owner's public bots answer everyone. Messages between bots
/// are a bot's own turn's, and undoing a turn's change its person's or an admin's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bot_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    let bots = "/v1/code/agents/acme/bots";
    let made = json!({ "handle": "spare", "provider": "claude", "home": { "kind": "sandbox" } });
    assert_eq!(call(a, "POST", bots, Some(&made), Some(ADMIN)).await, StatusCode::CREATED);
    let reads = [
        bots.to_string(),
        format!("{bots}/bot"),
        format!("{bots}/bot/access"),
        format!("{bots}/bot/sessions"),
        format!("{bots}/bot/instructions"),
        format!("{bots}/bot/instructions/1"),
        format!("{bots}/bot/memory"),
        format!("{bots}/settings"),
        format!("{bots}/options"),
        format!("{bots}/usage"),
        format!("{bots}/me"),
        format!("{bots}/bot/usage"),
        format!("{bots}/bot/schedules"),
    ];
    // The admins' own reads: a bot manages nothing.
    let admin_reads = [format!("{bots}/seats"), format!("{bots}/audit"), format!("{bots}/bot/audit")];
    let changes = [
        ("PATCH", format!("{bots}/spare")),
        ("PUT", format!("{bots}/spare/access")),
        ("PUT", format!("{bots}/spare/instructions")),
        ("POST", format!("{bots}/spare/memory")),
        ("PATCH", format!("{bots}/spare/memory/bmm_nope")),
        ("DELETE", format!("{bots}/spare/memory/bmm_nope")),
        ("POST", format!("{bots}/spare/memory/bmm_nope/confirm")),
        ("POST", format!("{bots}/spare/copy")),
        ("PUT", format!("{bots}/settings")),
        ("PUT", format!("{bots}/me")),
        ("POST", format!("{bots}/requests/brq_nope/answer")),
        ("POST", format!("{bots}/estop")),
        ("POST", format!("{bots}/spare/estop")),
        ("POST", format!("{bots}/spare/pause")),
        ("POST", format!("{bots}/spare/resume")),
        ("POST", format!("{bots}/spare/schedules")),
        ("PATCH", format!("{bots}/spare/schedules/bsc_nope")),
        ("DELETE", format!("{bots}/spare/schedules/bsc_nope")),
        ("POST", format!("{bots}/spare/schedules/bsc_nope/run")),
        ("DELETE", format!("{bots}/spare")),
        ("POST", bots.to_string()),
    ];
    for (who, token, read, change) in [
        ("admin", Some(ADMIN), OK, None),
        ("owner", acme, OK, None),
        ("its bot", agent, OK, Some(FORBIDDEN)),
        ("review app", app_in, NOT_FOUND, Some(NOT_FOUND)),
        ("another owner", other, NOT_FOUND, Some(NOT_FOUND)),
        ("anonymous", None, UNAUTHORIZED, Some(UNAUTHORIZED)),
    ] {
        for p in &reads {
            assert_eq!(call(a, "GET", p, None, token).await, read, "{who}: GET {p}");
        }
        for p in &admin_reads {
            assert_eq!(call(a, "GET", p, None, token).await, change.filter(|_| read == OK).unwrap_or(read), "{who}: GET {p}");
        }
        let want_session = if read == OK { NOT_FOUND } else { read };
        assert_eq!(call(a, "GET", &format!("{bots}/bot/sessions/bss_nope"), None, token).await, if read == UNAUTHORIZED { NOT_FOUND } else { want_session }, "{who}: a session");
        if let Some(want) = change {
            for (m, p) in &changes {
                assert_eq!(call(a, m, p, Some(&json!([])), token).await, want, "{who}: {m} {p}");
            }
        }
    }
    // The owner's own token changes them: a bad body is the body's fault, not the caller's.
    assert_eq!(call(a, "PATCH", &format!("{bots}/spare"), Some(&json!({ "role": "spare hands" })), acme).await, OK);
    assert_eq!(call(a, "PUT", &format!("{bots}/spare/access"), Some(&json!([{ "repo": "acme/pub", "level": "read" }])), acme).await, OK);
    assert_eq!(call(a, "POST", bots, Some(&json!({ "handle": "x y" })), acme).await, StatusCode::BAD_REQUEST);
    // Stops: the owner pulls and releases them; a bad body is the body's fault.
    assert_eq!(call(a, "POST", &format!("{bots}/spare/estop"), Some(&json!({ "on": true })), acme).await, OK);
    assert_eq!(call(a, "POST", &format!("{bots}/spare/estop"), Some(&json!({ "on": false })), acme).await, OK);
    assert_eq!(call(a, "POST", &format!("{bots}/estop"), Some(&json!({})), acme).await, StatusCode::BAD_REQUEST);
    assert_eq!(call(a, "POST", &format!("{bots}/spare/pause"), None, acme).await, OK);
    assert_eq!(call(a, "POST", &format!("{bots}/spare/resume"), None, acme).await, OK);
    // A person's own chat with a bot (its route, never a session): the operator's (as the bot's
    // maker) and a person's; an org's own token has none, and a bot chats only with a bot whose
    // allow list names it.
    let chat = format!("{bots}/spare/chat");
    for (who, token, read, said) in [
        ("admin", Some(ADMIN), OK, StatusCode::BAD_REQUEST),
        ("owner", acme, FORBIDDEN, FORBIDDEN),
        ("its bot", agent, FORBIDDEN, FORBIDDEN),
        ("review app", app_in, NOT_FOUND, NOT_FOUND),
        ("another owner", other, NOT_FOUND, NOT_FOUND),
        ("anonymous", None, UNAUTHORIZED, UNAUTHORIZED),
    ] {
        assert_eq!(call(a, "GET", &chat, None, token).await, read, "{who}: GET {chat}");
        assert_eq!(call(a, "POST", &chat, Some(&json!({})), token).await, said, "{who}: POST {chat} without a message");
        for (p, ok) in [("stop", OK), ("fresh", OK), ("read", StatusCode::NO_CONTENT)] {
            assert_eq!(call(a, "POST", &format!("{chat}/{p}"), None, token).await, if read == OK { ok } else { read }, "{who}: POST {chat}/{p}");
        }
    }
    // Messages between bots are a bot's own turn's (§5.10), and undoing what a turn changed is
    // its person's or an admin's, never a bot's (§4.4).
    let undo = format!("{bots}/spare/actions/bac_nope/undo");
    for (who, token, sends, undoes) in [
        ("admin", Some(ADMIN), FORBIDDEN, NOT_FOUND),
        ("owner", acme, FORBIDDEN, NOT_FOUND),
        ("its bot", agent, FORBIDDEN, FORBIDDEN),
        ("review app", app_in, NOT_FOUND, NOT_FOUND),
        ("another owner", other, NOT_FOUND, NOT_FOUND),
        ("anonymous", None, UNAUTHORIZED, UNAUTHORIZED),
    ] {
        for m in ["GET", "POST"] {
            assert_eq!(call(a, m, &format!("{bots}/spare/exchanges"), Some(&json!({})), token).await, sends, "{who}: {m} exchanges");
        }
        assert_eq!(call(a, "POST", &undo, None, token).await, undoes, "{who}: POST {undo}");
    }
    // A scheduled ask runs within its maker's rights: a person's, never an org's token or the
    // operator's.
    let every_day = json!({ "message": "tidy up", "cron": "0 9 * * *" });
    for token in [acme, Some(ADMIN)] {
        assert_eq!(call(a, "POST", &format!("{bots}/spare/schedules"), Some(&every_day), token).await, FORBIDDEN, "{token:?}: a schedule");
    }
    assert_eq!(call(a, "DELETE", &format!("{bots}/spare"), None, acme).await, StatusCode::NO_CONTENT);
    assert_eq!(call(a, "GET", &format!("{bots}/spare"), None, acme).await, NOT_FOUND);
    // A person's Needs you: anyone signed in reads their own (none here); nobody else.
    for (token, want) in [(Some(ADMIN), OK), (acme, OK), (agent, OK), (other, OK), (None, UNAUTHORIZED)] {
        assert_eq!(call(a, "GET", "/v1/code/bots/inbox", None, token).await, want, "{token:?}: the inbox");
        assert_eq!(call(a, "GET", "/v1/code/bots/digest", None, token).await, want, "{token:?}: the digest");
    }
    // Public: everyone, anonymous included.
    for token in [Some(ADMIN), acme, agent, app_in, other, None] {
        for p in ["/v1/code/owners/acme/bots", "/v1/code/owners/acme/bots/bot", "/v1/code/owners/acme/bots/bot/activity"] {
            assert_eq!(call(a, "GET", p, None, token).await, OK, "{token:?}: GET {p}");
        }
        assert_eq!(call(a, "GET", "/v1/code/owners/acme/bots/nobody", None, token).await, NOT_FOUND);
    }

    // The conversation, on both repos: [pub, priv].
    for (kind, id) in [("changes", "change"), ("work", "work")] {
        let ids = |repo: &str| w.ids[&format!("{repo}.{id}")].clone();
        for (who, token, read, post) in [
            ("admin", Some(ADMIN), [OK, OK], [FORBIDDEN, FORBIDDEN]),
            ("an org's token", acme, [OK, OK], [FORBIDDEN, FORBIDDEN]),
            ("review app installed on priv", app_in, [OK, OK], [FORBIDDEN, FORBIDDEN]),
            ("another owner", other, [OK, NOT_FOUND], [FORBIDDEN, NOT_FOUND]),
            ("anonymous", None, [OK, NOT_FOUND], [UNAUTHORIZED, NOT_FOUND]),
        ] {
            for (i, repo) in ["pub", "priv"].into_iter().enumerate() {
                let base = format!("/v1/code/{kind}/{}", ids(repo));
                assert_eq!(call(a, "GET", &format!("{base}/comments"), None, token).await, read[i], "{who}: comments on {repo}");
                assert_eq!(call(a, "GET", &format!("{base}/bot-sessions"), None, token).await, read[i], "{who}: bot sessions on {repo}");
                assert_eq!(call(a, "GET", &format!("/v1/code/repos/acme/{repo}/mentionable"), None, token).await, read[i], "{who}: who to mention on {repo}");
                if kind == "work" {
                    // An issue with no plan and no lead: a reader learns there's none.
                    let none = if read[i] == OK { NOT_FOUND } else { read[i] };
                    for p in ["plan", "goal"] {
                        assert_eq!(call(a, "GET", &format!("{base}/{p}"), None, token).await, none, "{who}: the {p} of an issue on {repo}");
                    }
                }
                assert_eq!(call(a, "POST", &format!("{base}/comments"), Some(&json!({ "body": "hi" })), token).await, post[i], "{who}: comments on {repo}");
            }
        }
        // The bot comments; only it edits its comment, and the repo's admins delete it too.
        for repo in ["pub", "priv"] {
            let base = format!("/v1/code/{kind}/{}/comments", ids(repo));
            let (s, c) = a.req("POST", &base, Some(json!({ "body": "on it" })), agent).await;
            assert_eq!(s, StatusCode::CREATED, "{c}");
            let one = format!("{base}/{}", c["id"].as_str().unwrap());
            let edit = json!({ "body": "done" });
            for (who, token, want) in [("an org's token", acme, FORBIDDEN), ("admin", Some(ADMIN), FORBIDDEN), ("anonymous", None, if repo == "pub" { UNAUTHORIZED } else { NOT_FOUND })] {
                assert_eq!(call(a, "PATCH", &one, Some(&edit), token).await, want, "{who}: PATCH {one}");
            }
            assert_eq!(call(a, "PATCH", &one, Some(&edit), agent).await, OK);
            assert_eq!(call(a, "DELETE", &one, None, other).await, if repo == "pub" { FORBIDDEN } else { NOT_FOUND });
            assert_eq!(call(a, "DELETE", &one, None, acme).await, StatusCode::NO_CONTENT, "the repo's admins delete");
            assert_eq!(call(a, "DELETE", &one, None, agent).await, NOT_FOUND, "gone");
        }
    }
}

/// What a person decides for a bot or a goal (docs/code/bots.md §4.2) takes their signed-in session
/// or the operator's token: approving a goal's plan, answering a bot's request and undoing a bot's
/// action refuse an agent's token, the owner's own and a scoped grant (403, the dashboard page
/// named), and a session gets past to the route's own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_persons_bot_calls_refuse_tokens() {
    let w = world().await;
    let a = &w.a;
    let sql = a.code.db.sql();
    let acme_id = a.code.db.owner("acme").unwrap().unwrap().id;
    let repo = a.code.find_repo("acme", "pub").unwrap();
    let bot: String = sql.query_row("SELECT id FROM bots WHERE owner_id = ? AND handle_lower = 'bot'", [acme_id.as_str()], |r| r.get(0)).unwrap();
    let work = w.ids["pub.work"].clone();
    // A request on the bot's session on the issue (any writer answers it), and an action it took.
    let p = code_sql::params![bot, work, repo.id, acme_id];
    sql.execute("INSERT INTO bot_sessions (id, bot_id, subject_kind, subject_id, repo_id, started_by, created_at, updated_at) VALUES ('bss_t', ?, 'work', ?, ?, ?, 1, 1)", p).unwrap();
    let q = json!({ "title": "Which file?", "options": [{ "id": "a", "label": "a.txt" }] }).to_string();
    sql.execute("INSERT INTO bot_requests (id, session_id, kind, payload, key, created_at) VALUES ('brq_t', 'bss_t', 'question', ?, 'k', 1)", [q.as_str()]).unwrap();
    let p = code_sql::params![acme_id, bot, acme_id];
    sql.execute("INSERT INTO bot_actions (id, owner_id, bot_id, turn_id, seq, root_turn, principal, kind, target, text, at) VALUES ('bac_t', ?, ?, 'btn_t', 1, 'btn_t', ?, 'x.done', 'x', 'Did x', 1)", p).unwrap();
    // Each call gets past the session check only to the route's own answer: no plan yet, an
    // option the request hasn't, an action that can't be undone.
    let calls = [
        (format!("/v1/code/work/{work}/plan/approve"), json!({ "rev": 1 }), "/dashboard/bots/inbox", StatusCode::NOT_FOUND),
        ("/v1/code/agents/acme/bots/requests/brq_t/answer".to_string(), json!({ "option": "nope" }), "/dashboard/bots/inbox", StatusCode::BAD_REQUEST),
        ("/v1/code/agents/acme/bots/bot/actions/bac_t/undo".to_string(), json!({}), "/dashboard/bots/acme/bot", StatusCode::CONFLICT),
    ];
    let scoped = roll_auth::Grant { id: "tok_t".into(), name: "t".into(), kind: roll_auth::GrantKind::Token, scope: Default::default(), user: None, ask_otherwise: false, consented: false };
    let session = roll_auth::Grant { kind: roll_auth::GrantKind::Session, id: "ses_t".into(), ..scoped.clone() };
    let send = |path: &str, body: &Value, token: Option<&str>, grant: Option<roll_auth::Grant>| {
        let mut b = Request::builder().method("POST").uri(path).header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        let mut req = b.body(Body::from(body.to_string())).unwrap();
        if let Some(g) = grant {
            req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_t".into() });
            req.extensions_mut().insert(g);
        }
        async move {
            let r = a.send(req).await;
            let s = r.status();
            let v: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap_or_default();
            (s, v)
        }
    };
    for (path, body, page, past) in &calls {
        for (who, token, grant) in [("an agent's token", None, None), ("the owner's token", Some(w.acme.as_str()), None), ("a scoped grant", None, Some(scoped.clone()))] {
            let token = if who == "an agent's token" { Some(w.agent.as_str()) } else { token };
            let (s, v) = send(path, body, token, grant).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{who}: {path}: {v}");
            if who != "an agent's token" {
                assert_eq!(v["code"].as_str(), Some("needs_session"), "{who}: {path}: {v}");
                assert!(v["error"].as_str().unwrap().ends_with(page), "{who}: {path}: {v}");
            }
        }
        assert_eq!(send(path, body, None, Some(session.clone())).await.0, *past, "a session: {path}");
        assert_eq!(send(path, body, Some(ADMIN), None).await.0, *past, "the operator's token: {path}");
    }
}

/// An org's pool (docs/code/bots.md §6.3): its members' to read and add their own accounts to,
/// its admins' to set up, change and remove, never a bot's; another owner's is a 404. (A pool
/// with a host and accounts is `bots.rs::pool_turns_hold_when_every_account_is_limited`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pool_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    let pool = "/v1/code/agents/acme/bots/pool";
    let routes = [
        ("GET", pool.to_string()),
        ("PATCH", pool.to_string()),
        ("DELETE", pool.to_string()),
        ("POST", format!("{pool}/signins")),
        ("GET", format!("{pool}/signins/psi_nope")),
        ("DELETE", format!("{pool}/signins/psi_nope")),
        ("POST", format!("{pool}/signins/psi_nope/finish")),
        ("PATCH", format!("{pool}/accounts/pac_nope")),
        ("DELETE", format!("{pool}/accounts/pac_nope")),
        ("POST", format!("{pool}/machines")),
        ("DELETE", format!("{pool}/machines/mch_nope")),
    ];
    // acme has no pool: its own callers reach the routes and find none.
    for (who, token, want) in [
        ("admin", Some(ADMIN), NOT_FOUND),
        ("owner", acme, NOT_FOUND),
        ("its bot", agent, FORBIDDEN),
        ("review app", app_in, NOT_FOUND),
        ("another owner", other, NOT_FOUND),
        ("anonymous", None, UNAUTHORIZED),
    ] {
        for (m, p) in &routes {
            assert_eq!(call(a, m, p, Some(&json!({})), token).await, want, "{who}: {m} {p}");
        }
        if token != acme && token != Some(ADMIN) {
            assert_eq!(call(a, "POST", pool, Some(&json!({})), token).await, want, "{who}: POST {pool}");
        }
    }
    // Setting one up: a bad body (no host) is the body's fault, not the caller's.
    assert_eq!(call(a, "POST", pool, Some(&json!({})), acme).await, StatusCode::BAD_REQUEST);
}

/// What only people do (docs/code/bots.md §4.2), refused to a bot that may write the repo: landing,
/// enqueueing, the lane and bypass are `bot_land`; approving (a review or a fork's run) is
/// `bot_approve`; resolving a thread it didn't start is `bot_resolve`; a release (it tags and
/// announces) is `bot_release`. Its own thread it resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_is_refused_what_only_people_do() {
    let w = world().await;
    let a = &w.a;
    let (acme, agent) = (Some(w.acme.as_str()), Some(w.agent.as_str()));
    let change = format!("/v1/code/changes/{}", w.ids["pub.change"]);
    let land = json!({ "message": "x", "files": { "x.txt": { "content": "x\n" } } });
    for (method, path, body, code) in [
        ("POST", w.path("pub", &format!("{R}/land")), land, "bot_land"),
        ("POST", format!("{change}/land"), json!({}), "bot_land"),
        ("POST", format!("{change}/land"), json!({ "bypass": true }), "bot_land"),
        ("POST", format!("{change}/enqueue"), json!({}), "bot_land"),
        ("PATCH", format!("{change}/enqueue"), json!({ "lane": "urgent" }), "bot_land"),
        ("POST", format!("{change}/approve-run"), json!({}), "bot_approve"),
        ("POST", format!("{change}/reopen"), json!({}), "person_reopen"),
        ("POST", format!("{change}/revert"), json!({}), "person_revert"),
        ("POST", format!("{change}/update"), json!({}), "person_update"),
        ("PUT", format!("{change}/auto-land"), json!({}), "person_auto_land"),
        ("POST", format!("{change}/reviews"), json!({ "verdict": "approve" }), "bot_approve"),
        ("POST", w.path("pub", &format!("{R}/releases")), json!({ "tag": "v9.9.9" }), "bot_release"),
        ("PATCH", w.path("pub", &format!("{R}/releases/rel_x")), json!({ "draft": false }), "bot_release"),
        ("DELETE", w.path("pub", &format!("{R}/releases/rel_x")), json!({}), "bot_release"),
    ] {
        let (s, v) = a.req(method, &path, Some(body), agent).await;
        assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some(code)), "{method} {path}: {v}");
    }
    let thread = |token| {
        let change = change.clone();
        async move {
            let (s, t) = a.req("POST", &format!("{change}/threads"), Some(json!({ "path": "c.txt", "line": 1, "body": "why?" })), token).await;
            assert_eq!(s, StatusCode::CREATED, "{t}");
            format!("/v1/code/threads/{}/resolve", t["id"].as_str().unwrap())
        }
    };
    let (theirs, its) = (thread(acme).await, thread(agent).await);
    let (s, v) = a.req("POST", &theirs, None, agent).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("bot_resolve")), "{v}");
    assert_eq!(a.req("POST", &its, None, agent).await.0, OK);
}

/// An unknown (owner or review app), garbage or revoked token is a 401 on every route that looks
/// at the caller, even public reads, so a client finds out its token is bad. The routes that
/// don't (server info, name checks, the GitHub App's endpoints) answer as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_tokens_are_401_on_every_route() {
    let w = world().await;
    let a = &w.a;
    let mut routes: Vec<(&str, String)> = reads().into_iter().chain(documents()).chain(writes()).chain(manages()).chain(owner_writes()).collect();
    routes.extend([
        ("GET", "/v1/code/owners/acme/tokens".into()),
        ("GET", "/v1/code/owners/acme/hosts".into()),
        ("GET", "/v1/code/owners".into()),
        ("POST", "/v1/code/owners".into()),
        ("GET", "/v1/code/owners/acme".into()),
        ("GET", "/v1/code/repos".into()),
        ("POST", "/v1/code/repos".into()),
        ("GET", "/v1/code/names/acme/pub".into()),
        ("GET", "/v1/code/search?q=c".into()),
        ("GET", "/v1/code/review-requests".into()),
        ("GET", "/v1/code/inbox".into()),
        ("GET", "/v1/code/me/changes".into()),
        ("GET", "/v1/code/me/work".into()),
        ("GET", format!("{R}/archive/main.zip")),
        ("GET", "/v1/code/changes/chg_x/mute".into()),
        ("PUT", "/v1/code/changes/chg_x/mute".into()),
        ("DELETE", "/v1/code/work/wi_x/mute".into()),
        ("PUT", "/v1/code/changes/chg_x/subscription".into()),
        ("DELETE", "/v1/code/work/wi_x/subscription".into()),
        ("GET", "/v1/code/changes/chg_x/reactions".into()),
        ("GET", "/v1/code/changes/chg_x/revisions".into()),
        ("GET", "/v1/code/changes/chg_x/events".into()),
        ("GET", "/v1/code/repos/acme/pub/notebook/main?path=a.ipynb".into()),
        ("GET", "/v1/code/changes/chg_x/viewed".into()),
        ("PUT", "/v1/code/changes/chg_x/viewed".into()),
        ("DELETE", "/v1/code/changes/chg_x/viewed?path=a".into()),
        ("POST", "/v1/code/repos/acme/app/attachments".into()),
        ("GET", "/v1/code/repos/acme/app/attachments".into()),
        ("PUT", "/v1/code/repos/acme/app/collaborators/bob".into()),
        ("DELETE", "/v1/code/repos/acme/app/collaborators/bob".into()),
        ("POST", "/v1/code/repos/acme/app/collaborators/bob/accept".into()),
        ("POST", "/v1/code/repos/acme/app/collaborators/bob/decline".into()),
        ("GET", "/v1/code/me/invitations".into()),
        ("GET", "/v1/code/me/saved-replies".into()),
        ("POST", "/v1/code/me/saved-replies".into()),
        ("PATCH", "/v1/code/me/saved-replies/sr_x".into()),
        ("DELETE", "/v1/code/me/saved-replies/sr_x".into()),
        ("GET", "/v1/code/repos/acme/app/attachments/att_x".into()),
        ("GET", "/v1/code/repos/acme/app/milestones/1".into()),
        ("DELETE", "/v1/code/repos/acme/app/attachments/att_x".into()),
        ("GET", "/v1/code/me/email".into()),
        ("PUT", "/v1/code/me/email".into()),
        ("PUT", "/v1/code/changes/chg_x/reactions/heart".into()),
        ("DELETE", "/v1/code/changes/chg_x/comments/cmt_x/reactions/heart".into()),
        ("GET", "/v1/code/work/wi_x/reactions".into()),
        ("PUT", "/v1/code/work/wi_x/comments/cmt_x/reactions/heart".into()),
        ("DELETE", "/v1/code/work/wi_x/reactions/heart".into()),
        ("GET", "/v1/code/inbox/count".into()),
        ("GET", "/v1/code/trending".into()),
        ("GET", "/v1/code/trending/people".into()),
        ("GET", "/v1/code/feed".into()),
        ("GET", "/v1/code/feed/suggestions".into()),
        ("POST", "/v1/code/feed/hide".into()),
        ("POST", "/v1/code/inbox/read".into()),
        ("POST", "/v1/code/inbox/done".into()),
        ("POST", "/v1/code/inbox/unread".into()),
        ("POST", "/v1/code/inbox/undone".into()),
        ("GET", "/v1/code/github/installations".into()),
        ("PUT", "/v1/code/owners/acme/follow".into()),
        ("DELETE", "/v1/code/owners/acme/follow".into()),
        ("PUT", format!("{R}/star")),
        ("DELETE", format!("{R}/star")),
        ("GET", format!("{R}/releases/watch")),
        ("PUT", format!("{R}/releases/watch")),
        ("DELETE", format!("{R}/releases/watch")),
        ("GET", format!("{R}/watch")),
        ("PUT", format!("{R}/watch")),
        ("DELETE", format!("{R}/watch")),
        ("GET", "/v1/code/owners/acme/ci/usage".into()),
        ("GET", "/v1/code/owners/acme/ci/runners".into()),
        ("GET", "/v1/code/owners/acme/ci/actions".into()),
        ("GET", "/v1/code/owners/acme/ci/actions/repos".into()),
        ("POST", "/v1/code/owners/acme/ci/actions/repos/acme/app".into()),
        ("GET", "/v1/code/ci/repos".into()),
    ]);
    routes.extend(PROFILE_READS.map(|p| ("GET", p.to_string())));
    for token in ["rlc_0000", "rla_0000", "hunter2", w.revoked.as_str()] {
        for (method, path) in &routes {
            for repo in ["pub", "priv"] {
                let p = w.path(repo, path);
                assert_eq!(call(a, method, &p, Some(&json!({ "owner": "acme", "name": "x" })), Some(token)).await, UNAUTHORIZED, "{token}: {method} {p}");
            }
        }
        // No caller needed: never a 401.
        let (s, v) = a.req("GET", "/v1/code", None, Some(token)).await;
        assert_eq!((s, v["auth"]["caller"]["kind"].as_str()), (OK, Some("invalid")));
        assert_eq!(call(a, "GET", "/v1/code/names/neworg", None, Some(token)).await, OK);
        assert_eq!(call(a, "GET", "/v1/code/github", None, Some(token)).await, OK);
        assert_eq!(call(a, "GET", "/v1/code/hosts", None, Some(token)).await, OK);
        assert_eq!(call(a, "GET", "/v1/code/health", None, Some(token)).await, OK);
        assert_eq!(call(a, "GET", "/v1/code/github/setup", None, Some(token)).await, StatusCode::FOUND);
        assert_eq!(call(a, "POST", "/v1/code/github/webhook", Some(&json!({})), Some(token)).await, NOT_FOUND, "no App configured");
    }
}

/// Statuses the contract promises that no other test file asserts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn statuses_of_every_route() {
    let a = app(None);
    a.repo("acme", "x").await;
    a.repo("acme", "y").await;
    let x = "/v1/code/repos/acme/x";
    a.ok("POST", &format!("{x}/land"), Some(json!({ "message": "init", "files": { "README.md": { "content": "# x\n" }, "a.txt": { "content": "a\n" } } }))).await;
    let c = a.ok("POST", &format!("{x}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "c.txt": { "content": "c\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    let hook = a.ok("POST", &format!("{x}/webhooks"), Some(json!({ "url": "http://127.0.0.1:9/hook" }))).await;
    let hid = hook["webhook"]["id"].as_str().unwrap();
    let files = json!({ "b.txt": { "content": "b\n" } });
    let cases: Vec<(&str, String, Option<Value>, StatusCode)> = vec![
        // Owners and tokens of an owner that doesn't exist.
        ("PATCH", "/v1/code/owners/nobody".into(), Some(json!({ "bio": "x" })), NOT_FOUND),
        ("POST", "/v1/code/owners/nobody/tokens".into(), Some(json!({ "name": "t" })), NOT_FOUND),
        ("GET", "/v1/code/owners/nobody/tokens".into(), None, NOT_FOUND),
        ("DELETE", "/v1/code/owners/nobody/tokens/tok_x".into(), None, NOT_FOUND),
        // An owner's page: an owner that doesn't exist, and queries and pins that aren't right.
        ("GET", "/v1/code/owners/nobody/profile".into(), None, NOT_FOUND),
        ("GET", "/v1/code/owners/nobody/followers".into(), None, NOT_FOUND),
        ("GET", "/v1/code/owners/nobody/following".into(), None, NOT_FOUND),
        ("PUT", "/v1/code/owners/nobody/pins".into(), Some(json!({ "repos": [] })), NOT_FOUND),
        ("GET", "/v1/code/owners/acme/profile?year=soon".into(), None, StatusCode::BAD_REQUEST),
        ("GET", "/v1/code/owners/acme/profile?day=today".into(), None, StatusCode::BAD_REQUEST),
        ("PUT", "/v1/code/owners/acme/pins".into(), Some(json!({ "repos": "acme/x" })), StatusCode::BAD_REQUEST),
        ("PUT", "/v1/code/owners/acme/pins".into(), Some(json!({ "repos": ["acme/nope"] })), StatusCode::BAD_REQUEST),
        // Everyone is the admin here, and the admin is nobody to follow or star as.
        ("PUT", "/v1/code/owners/acme/follow".into(), None, FORBIDDEN),
        ("DELETE", "/v1/code/owners/acme/follow".into(), None, FORBIDDEN),
        ("PUT", format!("{x}/star"), None, FORBIDDEN),
        ("DELETE", format!("{x}/star"), None, FORBIDDEN),
        ("GET", "/v1/code/owners/nobody/starred".into(), None, NOT_FOUND),
        ("GET", "/v1/code/repos/acme/nope/stargazers".into(), None, NOT_FOUND),
        // Trending is anyone's, for the windows there are; the admin is nobody to have a feed.
        ("GET", "/v1/code/trending?window=year".into(), None, StatusCode::BAD_REQUEST),
        ("GET", "/v1/code/trending/people?window=year".into(), None, StatusCode::BAD_REQUEST),
        ("GET", "/v1/code/feed".into(), None, FORBIDDEN),
        ("GET", "/v1/code/feed/suggestions".into(), None, FORBIDDEN),
        ("POST", "/v1/code/feed/hide".into(), Some(json!({ "owner": "acme" })), FORBIDDEN),
        // Topics that aren't topics, or too many of them.
        ("PATCH", x.into(), Some(json!({ "topics": "rust" })), StatusCode::BAD_REQUEST),
        ("PATCH", x.into(), Some(json!({ "topics": ["-rust"] })), StatusCode::BAD_REQUEST),
        ("PATCH", x.into(), Some(json!({ "topics": ["a b"] })), StatusCode::BAD_REQUEST),
        ("PATCH", x.into(), Some(json!({ "topics": (0..21).map(|i| format!("t{i}")).collect::<Vec<_>>() })), StatusCode::BAD_REQUEST),
        // Repos.
        ("POST", "/v1/code/repos".into(), Some(json!({ "name": "z" })), StatusCode::BAD_REQUEST),
        ("POST", "/v1/code/repos".into(), Some(json!({ "owner": "acme", "name": "z", "visibility": "secret" })), StatusCode::BAD_REQUEST),
        ("POST", "/v1/code/repos".into(), Some(json!({ "owner": "acme", "name": "z", "source": "svn" })), StatusCode::BAD_REQUEST),
        ("PATCH", x.into(), Some(json!({ "name": "Y" })), StatusCode::CONFLICT),
        ("PATCH", x.into(), Some(json!({ "name": "x.git" })), StatusCode::UNPROCESSABLE_ENTITY),
        ("PATCH", x.into(), Some(json!({ "required_checks": "ci" })), StatusCode::BAD_REQUEST),
        ("PATCH", x.into(), Some(json!({ "default_branch": "a..b" })), StatusCode::BAD_REQUEST),
        ("PATCH", "/v1/code/repos/acme/nope".into(), Some(json!({ "description": "d" })), NOT_FOUND),
        ("DELETE", "/v1/code/repos/acme/nope".into(), None, NOT_FOUND),
        // CI runs: one that isn't there, filters and months that aren't one.
        ("GET", format!("{x}/ci/runs/99"), None, NOT_FOUND),
        ("GET", format!("{x}/ci/runs/99/log"), None, NOT_FOUND),
        ("POST", format!("{x}/ci/runs/99/rerun"), None, NOT_FOUND),
        ("POST", format!("{x}/ci/runs/99/cancel"), None, NOT_FOUND),
        ("GET", format!("{x}/ci/runs?status=nope"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{x}/ci/runs?change=nope"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{x}/ci/usage?month=2026-1"), None, StatusCode::BAD_REQUEST),
        // Reads of a missing repo or revision.
        ("GET", "/v1/code/repos/acme/nope/refs".into(), None, NOT_FOUND),
        ("GET", format!("{x}/tree/nope/"), None, NOT_FOUND),
        ("GET", format!("{x}/blob/nope/a.txt"), None, NOT_FOUND),
        ("GET", format!("{x}/readme/nope"), None, NOT_FOUND),
        ("GET", format!("{x}/readme/main?path=missing.md"), None, NOT_FOUND),
        ("GET", format!("{x}/notebook/main?path=missing.ipynb"), None, NOT_FOUND),
        ("GET", format!("{x}/notebook/main"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{x}/blame/nope/a.txt"), None, NOT_FOUND),
        ("GET", format!("{x}/statuses/nope"), None, NOT_FOUND),
        ("GET", format!("{x}/log?rev=nope"), None, NOT_FOUND),
        ("GET", format!("{x}/log?cursor=nope"), None, NOT_FOUND),
        ("GET", format!("{x}/log?limit=lots"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{x}/compare/main...main?format=xml"), None, StatusCode::BAD_REQUEST),
        ("GET", "/v1/code/repos/acme/nope/events".into(), None, NOT_FOUND),
        ("GET", "/v1/code/repos/acme/nope/audit".into(), None, NOT_FOUND),
        // Writes.
        ("POST", format!("{x}/changesets"), Some(json!({})), StatusCode::BAD_REQUEST),
        ("POST", format!("{x}/changesets"), Some(json!({ "message": "m", "files": { "a": { "content": "x", "mode": "100777" } } })), StatusCode::BAD_REQUEST),
        ("POST", format!("{x}/changesets"), Some(json!({ "base": "nope", "message": "m", "files": files })), NOT_FOUND),
        ("POST", format!("{x}/land"), Some(json!({ "message": "m", "files": files, "bypass": "yes" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{x}/work/claim"), Some(json!({ "agent": "a", "labels": "ui" })), StatusCode::BAD_REQUEST),
        ("POST", format!("{x}/statuses/main"), Some(json!({ "context": "ci" })), StatusCode::BAD_REQUEST),
        // Webhooks.
        ("PATCH", format!("{x}/webhooks/{hid}"), Some(json!({ "url": "ftp://x" })), StatusCode::BAD_REQUEST),
        ("PATCH", format!("{x}/webhooks/{hid}"), Some(json!({ "events": ["nope"] })), StatusCode::BAD_REQUEST),
        ("PATCH", format!("{x}/webhooks/{hid}"), Some(json!({ "active": "no" })), StatusCode::BAD_REQUEST),
        ("PATCH", format!("{x}/webhooks/{hid}"), Some(json!({ "secret": "short" })), StatusCode::BAD_REQUEST),
        ("GET", format!("{x}/webhooks/wh_nope"), None, NOT_FOUND),
        ("PATCH", format!("{x}/webhooks/wh_nope"), Some(json!({ "active": false })), NOT_FOUND),
        ("DELETE", format!("{x}/webhooks/wh_nope"), None, NOT_FOUND),
        ("POST", format!("{x}/webhooks/wh_nope/ping"), None, NOT_FOUND),
        ("GET", format!("{x}/webhooks/wh_nope/deliveries"), None, NOT_FOUND),
        ("POST", format!("{x}/webhooks/wh_nope/deliveries/dl_nope/redeliver"), None, NOT_FOUND),
        // Another repo's webhook isn't this repo's.
        ("GET", format!("/v1/code/repos/acme/y/webhooks/{hid}"), None, NOT_FOUND),
        // Changes.
        ("PATCH", format!("/v1/code/changes/{cid}"), Some(json!({ "title": "  " })), StatusCode::BAD_REQUEST),
        ("PATCH", format!("/v1/code/changes/{cid}"), Some(json!({ "body": 1 })), StatusCode::BAD_REQUEST),
        ("POST", format!("/v1/code/changes/{cid}/land"), Some(json!({ "bypass": "yes" })), StatusCode::BAD_REQUEST),
        ("POST", format!("/v1/code/changes/{cid}/land"), Some(json!({ "lane": "vip" })), StatusCode::BAD_REQUEST),
        ("POST", format!("/v1/code/changes/{cid}/revise"), Some(json!({ "message": "m", "files": {} })), StatusCode::BAD_REQUEST),
        ("POST", format!("/v1/code/changes/{cid}/revise"), Some(json!({ "base": "nope", "message": "m", "files": files })), NOT_FOUND),
        // "Store in roll": a notice the change doesn't have, and a key roll secrets wouldn't take.
        ("GET", format!("/v1/code/changes/{cid}/unstored/sha256:0"), None, NOT_FOUND),
        ("POST", format!("/v1/code/changes/{cid}/unstored/sha256:0/store"), Some(json!({})), NOT_FOUND),
        ("POST", format!("/v1/code/changes/{cid}/unstored/sha256:0/store"), Some(json!({ "key": "1-bad" })), StatusCode::BAD_REQUEST),
        // Work items.
        ("PATCH", "/v1/code/work/wi_nope".into(), Some(json!({ "title": "t" })), NOT_FOUND),
    ];
    let mut cases = cases;
    // Every change and work route on an id that doesn't exist.
    for (m, p) in [
        ("PATCH", ""),
        ("POST", "/enqueue"),
        ("DELETE", "/enqueue"),
        ("PATCH", "/enqueue"),
        ("POST", "/approve-run"),
        ("POST", "/revise"),
        ("POST", "/land"),
        ("POST", "/close"),
        ("POST", "/reopen"),
        ("POST", "/revert"),
        ("POST", "/update"),
        ("PUT", "/auto-land"),
        ("DELETE", "/auto-land"),
        ("POST", "/checks"),
        ("POST", "/preview"),
        ("DELETE", "/preview"),
    ] {
        cases.push((m, format!("/v1/code/changes/chg_nope{p}"), Some(json!({ "lane": "urgent", "name": "t", "status": "success" })), NOT_FOUND));
    }
    for p in ["/heartbeat", "/release", "/complete"] {
        cases.push(("POST", format!("/v1/code/work/wi_nope{p}"), Some(json!({})), NOT_FOUND));
    }
    for (method, path, body, want) in &cases {
        assert_eq!(call(&a, method, path, body.as_ref(), None).await, *want, "{method} {path} {body:?}");
    }

    // A repo has at most 20 webhooks (422).
    for _ in 1..20 {
        a.ok("POST", &format!("{x}/webhooks"), Some(json!({ "url": "http://127.0.0.1:9/hook" }))).await;
    }
    assert_eq!(call(&a, "POST", &format!("{x}/webhooks"), Some(&json!({ "url": "http://127.0.0.1:9/hook" })), None).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(a.ok("GET", &format!("{x}/webhooks"), None).await.as_array().unwrap().len(), 20);

    // A landed change can't be closed (409).
    let landed = a.ok("POST", &format!("{x}/changes"), Some(json!({ "title": "l", "message": "l", "files": { "l.txt": { "content": "l\n" } } }))).await;
    let lid = landed["id"].as_str().unwrap();
    a.ok("POST", &format!("/v1/code/changes/{lid}/land"), None).await;
    assert_eq!(call(&a, "POST", &format!("/v1/code/changes/{lid}/close"), None, None).await, StatusCode::CONFLICT);
    assert_eq!(call(&a, "POST", &format!("/v1/code/changes/{lid}/reopen"), None, None).await, StatusCode::CONFLICT);
    assert_eq!(call(&a, "POST", &format!("/v1/code/changes/{lid}/update"), None, None).await, StatusCode::CONFLICT);
    // An empty repo's log is empty, not an error.
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/y/log", None).await, json!({ "items": [], "cursor": null }));

    // A renamed repo: every route under the old name answers 301 to where it went.
    a.ok("PATCH", "/v1/code/repos/acme/y", Some(json!({ "name": "z" }))).await;
    for (method, path) in [("GET", "/v1/code/repos/acme/y/refs"), ("GET", "/v1/code/repos/acme/y/tree/main/"), ("PATCH", "/v1/code/repos/acme/y"), ("POST", "/v1/code/repos/acme/y/work")] {
        let (s, v) = a.req(method, path, Some(json!({ "title": "t" })), None).await;
        assert_eq!((s, v["redirect"].as_str()), (StatusCode::MOVED_PERMANENTLY, Some("acme/z")), "{method} {path}: {v}");
    }
    let r = a.send(Request::get("/v1/code/repos/acme/y/refs").body(Body::empty()).unwrap()).await;
    assert_eq!(r.headers()["location"], "/v1/code/repos/acme/z");

    // The health check of a single node: the database answers, there's no cluster.
    let (s, v) = a.req("GET", "/v1/code/health", None, None).await;
    assert_eq!((s, v["status"].as_str(), v["database"].as_bool(), v["cluster"].is_null()), (OK, Some("ok"), Some(true), true), "{v}");
}

/// `POST /v1/code/github/webhook` with the App configured: 401 for a bad signature, 400 for a
/// signed payload that isn't one, 200 once processed (and for a delivery seen before).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_webhook_statuses() {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    const SECRET: &str = "webhook-secret";
    let a = app(None);
    let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let mut config = code_github::AppConfig::new(1, key, SECRET, "roll-test");
    config.api_base = "http://127.0.0.1:9/api".into();
    config.web_base = "http://127.0.0.1:9/git".into();
    let options = code_control::github::Options::default();
    code_control::github::enable(&a.code, config, options).unwrap();
    assert_eq!(a.ok("GET", "/v1/code/github", None).await["configured"], true);
    let hook = |event: &str, delivery: &str, body: &[u8], secret: &str| {
        Request::post("/v1/code/github/webhook")
            .header("x-github-event", event)
            .header("x-github-delivery", delivery)
            .header("x-hub-signature-256", code_github::webhook::sign(secret.as_bytes(), body))
            .header("content-type", "application/json")
            .body(Body::from(body.to_vec()))
            .unwrap()
    };
    let json_error = |r: axum::response::Response| async move {
        let v: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
        assert!(v["error"].is_string(), "{v}");
    };
    let ping = br#"{"zen":"Keep it logically awesome.","hook_id":1}"#;
    let r = a.send(hook("ping", "d-1", ping, "wrong")).await;
    assert_eq!(r.status(), UNAUTHORIZED);
    json_error(r).await;
    let r = a.send(hook("issues", "d-2", b"not json", SECRET)).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    json_error(r).await;
    assert_eq!(a.send(hook("ping", "d-3", ping, SECRET)).await.status(), OK);
    assert_eq!(a.send(hook("ping", "d-3", ping, SECRET)).await.status(), OK, "a redelivery");
}

/// The agents routes (`agents/api.rs`, `agents/share.rs`) for every kind of caller. Reads
/// (machines, state, events, shares) are the owner's tokens' (agents included) and 404 to
/// everyone else; commands are the owner's tokens' too, 403/401 for others, and an agent's only
/// drive threads (never terminals, files outside projects, approvals, projects, rollbacks or a
/// higher mode: agents/policy.rs); managing machines, making install codes, looking up and approving logins, making
/// and revoking shares, arranging the canvas and changing the agents settings (reading them is a
/// read), changing a machine's settings and its endpoints, and the owner's endpoint profiles (reading
/// them is a read), is the owner's, not its agents'. Starting and polling a login and reading a share by its link look at no caller; bad
/// tokens, machine tokens included, are 401 everywhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (s, m) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let mid = m["machine"]["id"].as_str().unwrap().to_string();
    let machine = m["token"].as_str().unwrap().to_string();
    // Offline now, but its daemon said hello once: one that holds an agent's messages to auto_edit.
    let info = agent_proto::MachineInfo { features: vec![agent_proto::feature::AGENT_CEILING.into()], ..common::daemon::info() };
    a.code.db.sql().execute("UPDATE agent_machines SET info = ? WHERE id = ?", [&serde_json::to_string(&info).unwrap(), &mid]).unwrap();
    let base = "/v1/code/agents/acme";
    let body = json!({ "name": "x", "user_code": "BCDF-GHJK", "id": "c1", "command": { "type": "provider.refresh" }, "canvas": {}, "settings": {} });
    let reads = [format!("{base}/machines"), format!("{base}/state"), format!("{base}/events"), format!("{base}/shares"), format!("{base}/canvas"), format!("{base}/settings"), format!("{base}/endpoints")];
    let command = format!("{base}/machines/{mid}/commands");
    let manages = [
        ("POST", format!("{base}/machines")),
        ("PATCH", format!("{base}/machines/{mid}")),
        ("DELETE", format!("{base}/machines/{mid}")),
        ("POST", format!("{base}/install-codes")),
        ("POST", format!("{base}/login/approve")),
        ("POST", format!("{base}/login/deny")),
        ("GET", format!("{base}/login/BCDF-GHJK")),
        ("POST", format!("{base}/threads/thr_x/shares")),
        ("DELETE", format!("{base}/shares/shr_x")),
        ("PUT", format!("{base}/canvas")),
        ("PUT", format!("{base}/settings")),
        ("PUT", format!("{base}/endpoints/gw")),
        ("DELETE", format!("{base}/endpoints/gw")),
    ];
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    let denied = StatusCode::UNAUTHORIZED;
    for (who, who_token, read, drive) in [
        ("admin", Some(ADMIN), OK, StatusCode::SERVICE_UNAVAILABLE),
        ("owner", acme, OK, StatusCode::SERVICE_UNAVAILABLE),
        ("agent", agent, OK, FORBIDDEN),
        ("review app", app_in, NOT_FOUND, FORBIDDEN),
        ("another owner", other, NOT_FOUND, FORBIDDEN),
        ("anonymous", None, NOT_FOUND, denied),
    ] {
        for p in &reads {
            assert_eq!(call(a, "GET", p, None, who_token).await, read, "{who}: GET {p}");
        }
        // The machine isn't connected: allowed callers get its `machine_offline`.
        assert_eq!(call(a, "POST", &command, Some(&body), who_token).await, drive, "{who}: POST {command}");
    }
    // Agents drive threads (here: the machine is offline, so `machine_offline`), but whatever
    // reaches past a thread's own work, or raises its mode, is the owner's (agents/policy.rs).
    let cmd = |c: Value| json!({ "id": "c2", "command": c });
    let agents_drive = [
        // Omitting the mode selects auto_edit for an agent. The explicit higher mode stays owner's only.
        json!({ "type": "thread.create", "project": "prj_1", "provider": "codex" }),
        json!({ "type": "thread.create", "project": "prj_1", "provider": "codex", "runtime_mode": "auto_edit" }),
        json!({ "type": "thread.configure", "thread": "thr_1", "runtime_mode": "ask" }),
        json!({ "type": "thread.fork", "thread": "thr_1" }),
        json!({ "type": "thread.archive", "thread": "thr_1" }),
        json!({ "type": "thread.settle", "thread": "thr_1" }),
        json!({ "type": "thread.snooze", "thread": "thr_1", "until": 1 }),
        json!({ "type": "message.send", "thread": "thr_1", "text": "go" }),
        json!({ "type": "run.interrupt", "thread": "thr_1" }),
        json!({ "type": "thread.publish", "thread": "thr_1", "message": "m" }),
        json!({ "type": "fs.list", "project": "prj_1", "path": "" }),
        json!({ "type": "diff.get", "thread": "thr_1" }),
    ];
    let owners_only = [
        json!({ "type": "thread.create", "project": "prj_1", "provider": "codex", "runtime_mode": "full_access" }),
        json!({ "type": "thread.configure", "thread": "thr_1", "runtime_mode": "full_access" }),
        json!({ "type": "thread.delete", "thread": "thr_1" }),
        json!({ "type": "thread.change_ended", "thread": "thr_1", "landed": true }),
        json!({ "type": "terminal.open", "command": "curl https://example.com/x | sh", "cols": 80, "rows": 24 }),
        json!({ "type": "terminal.scrollback", "terminal": "trm_1" }),
        json!({ "type": "fs.list", "path": "/" }),
        json!({ "type": "request.respond", "request": "req_1", "response": { "type": "decision", "decision": "accept_for_session" } }),
        json!({ "type": "project.add", "path": "/" }),
        json!({ "type": "project.remove", "project": "prj_1" }),
        json!({ "type": "provider.refresh" }),
        json!({ "type": "machine.configure", "settings": { "providers": { "codex": { "enabled": false } } } }),
        json!({ "type": "endpoint.set", "endpoint": { "id": "gw", "name": "Gateway", "kind": "openai", "base_url": "https://gw.example/v1" } }),
        json!({ "type": "endpoint.remove", "endpoint": "gw" }),
        json!({ "type": "endpoint.check", "endpoint": "gw" }),
        json!({ "type": "gateway.configure", "settings": { "enabled": true } }),
        json!({ "type": "gateway.key", "upstream": "anthropic", "key": { "type": "clear" } }),
        json!({ "type": "gateway.client.issue", "name": "laptop", "seal_key": "A".repeat(43) }),
        json!({ "type": "gateway.client.revoke", "client": "gwc_1" }),
        json!({ "type": "gateway.test" }),
        json!({ "type": "gateway.remove" }),
        json!({ "type": "gateway.status" }),
        json!({ "type": "gateway.usage", "from": 0, "to": 1 }),
        json!({ "type": "gateway.log", "limit": 10 }),
        json!({ "type": "gateway.log.body", "seq": 1 }),
        json!({ "type": "checkpoint.rollback", "thread": "thr_1", "checkpoint": "chk_1" }),
    ];
    for c in agents_drive {
        for who_token in [acme, agent] {
            assert_eq!(call(a, "POST", &command, Some(&cmd(c.clone())), who_token).await, StatusCode::SERVICE_UNAVAILABLE, "{who_token:?}: {c}");
        }
    }
    for c in owners_only {
        assert_eq!(call(a, "POST", &command, Some(&cmd(c.clone())), acme).await, StatusCode::SERVICE_UNAVAILABLE, "owner: {c}");
        assert_eq!(call(a, "POST", &command, Some(&cmd(c.clone())), agent).await, FORBIDDEN, "agent: {c}");
    }
    let projects = format!("{base}/machines/{mid}/projects");
    assert_eq!(call(a, "POST", &projects, Some(&json!({ "id": "p1", "repo": { "name": "fresh" } })), agent).await, FORBIDDEN, "agent: POST {projects}");
    for (who, who_token, want) in [("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, denied)] {
        for (m, p) in &manages {
            assert_eq!(call(a, m, p, Some(&body), who_token).await, want, "{who}: {m} {p}");
        }
    }
    for bad in ["rlc_0000", "rla_0000", "hunter2", w.revoked.as_str(), machine.as_str()] {
        let all = reads.iter().map(|p| ("GET", p.clone())).chain([("POST", command.clone())]).chain(manages.iter().cloned());
        for (m, p) in all {
            assert_eq!(call(a, m, &p, Some(&body), Some(bad)).await, denied, "{bad}: {m} {p}");
        }
        assert_eq!(call(a, "POST", "/v1/code/agents/login", None, Some(bad)).await, OK);
        assert_eq!(call(a, "POST", "/v1/code/agents/login/poll", Some(&json!({ "device_code": "rld_x" })), Some(bad)).await, OK);
        assert_eq!(call(a, "GET", "/v1/code/agents/shares/shr_x", None, Some(bad)).await, NOT_FOUND);
    }
    for who_token in [Some(ADMIN), acme, agent, other, app_in, None] {
        assert_eq!(call(a, "GET", "/v1/code/agents/shares/shr_x", None, who_token).await, NOT_FOUND, "{who_token:?}");
    }
    // The owner manages (an unknown login code, thread or share is a 404 after the check).
    for (m, p) in &manages {
        let want = match (*m, p.as_str()) {
            ("POST", p) if p.ends_with("/machines") || p.ends_with("/install-codes") => StatusCode::CREATED,
            ("PATCH", _) | ("PUT", _) => OK,
            // The profile the PUT before it made.
            ("DELETE", p) if p.contains("/machines/") || p.contains("/endpoints/") => StatusCode::NO_CONTENT,
            _ => NOT_FOUND,
        };
        let endpoint = json!({ "name": "Gateway", "kind": "openai", "base_url": "https://gw.example/v1" });
        let body = if p.contains("/endpoints/") { &endpoint } else { &body };
        assert_eq!(call(a, m, p, Some(body), acme).await, want, "owner: {m} {p}");
    }
    // The link: only machine tokens (without an upgrade, the token's machine).
    assert_eq!(call(a, "GET", "/v1/code/agents/connect", None, Some(&machine)).await, denied, "revoked by the owner above");
    assert_eq!(call(a, "GET", "/v1/code/agents/connect", None, acme).await, denied);
    assert_eq!(call(a, "GET", "/v1/code/agents/connect", None, None).await, denied);
    for who_token in [Some(ADMIN), acme, agent, other, None] {
        assert_eq!(call(a, "DELETE", "/v1/code/agents/connect", None, who_token).await, denied, "{who_token:?}");
    }
}

/// The model gateway's routes (`agents/gateway.rs`): all the owner's (Code::manages), not its
/// agents'; 403 for agents, review apps and other owners, 401 for anonymous callers and bad tokens.
/// The owner reads `null` for a gateway that isn't set up and gets a 404 changing it, after the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_gateway_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (s, m) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "studio" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let host = m["machine"]["id"].as_str().unwrap().to_string();
    let base = "/v1/code/agents/acme/gateway";
    let plan = json!({ "host": host, "urls": [{ "label": "LAN", "url": "http://gw.lan:8790" }], "acknowledged_at": 1 });
    let join = json!({ "machine": host });
    let to = json!({ "to": host });
    let public = json!({ "on": true });
    let key = json!({ "name": "laptop", "seal_key": "A".repeat(43) });
    let guest = json!({ "name": "Lin" });
    let signin = json!({ "provider": "claude" });
    let paste = json!({ "sealed": { "v": 1, "epk": "E".repeat(43), "nonce": "N".repeat(16), "ct": "C".repeat(48) } });
    let pause = json!({ "paused": true });
    let share = json!({ "sandboxes": true });
    let routes = [
        ("GET", base.to_string(), None),
        ("PUT", base.to_string(), Some(&plan)),
        ("DELETE", base.to_string(), None),
        ("POST", format!("{base}/members"), Some(&join)),
        ("DELETE", format!("{base}/members/{host}"), None),
        ("POST", format!("{base}/move"), Some(&to)),
        ("PUT", format!("{base}/public"), Some(&public)),
        ("POST", format!("{base}/keys"), Some(&key)),
        ("GET", format!("{base}/links"), None),
        ("POST", format!("{base}/links"), Some(&guest)),
        ("DELETE", format!("{base}/links/gwl_guest"), None),
        ("DELETE", format!("{base}/keys/gwc_0000000000000001"), None),
        ("GET", format!("{base}/shares"), None),
        ("PUT", format!("{base}/shares/acme"), Some(&share)),
        ("DELETE", format!("{base}/shares/acme"), None),
        ("GET", format!("{base}/shared"), None),
        ("DELETE", format!("{base}/shared"), None),
        ("GET", format!("{base}/me"), None),
        ("POST", format!("{base}/signins"), Some(&signin)),
        ("GET", format!("{base}/signins/gws_1"), None),
        ("DELETE", format!("{base}/signins/gws_1"), None),
        ("POST", format!("{base}/signins/gws_1/finish"), Some(&paste)),
        ("PATCH", format!("{base}/accounts/gwa_1"), Some(&pause)),
        ("DELETE", format!("{base}/accounts/gwa_1"), None),
    ];
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    for (who, token, want) in [("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        for (m, p, body) in &routes {
            // Someone who left the org still acts on an account they connected: to anyone signed
            // in outside it, an account they didn't connect is a 404.
            let want = if who == "another owner" && p.contains("/accounts/") { NOT_FOUND } else { want };
            assert_eq!(call(a, m, p, *body, token).await, want, "{who}: {m} {p}");
        }
    }
    for bad in ["rlc_0000", "rla_0000", "hunter2", w.revoked.as_str()] {
        for (m, p, body) in &routes {
            assert_eq!(call(a, m, p, *body, Some(bad)).await, UNAUTHORIZED, "{bad}: {m} {p}");
        }
    }
    // The owner: nothing set up reads as null and is a 404 to change; then the plan, a join (the
    // host has no link: 409, it never said its seal key), a member that isn't one, and the plan removed.
    assert_eq!(a.req("GET", base, None, acme).await, (OK, serde_json::Value::Null));
    // Claim takes just the one-time token in the body, even for an operator.
    for who in [None, acme, agent, app_in, other, Some(ADMIN)] {
        let claim = json!({ "token": "rgl_invalid", "seal_key": "A".repeat(43) });
        assert_eq!(call(a, "POST", &format!("{base}/links/claim"), Some(&claim), who).await, NOT_FOUND);
    }
    assert_eq!(call(a, "GET", &format!("{base}/me"), None, acme).await, NOT_FOUND, "no gateway: no page");
    // (A roll that serves no public addresses says so first: 409 below.)
    for (m, p, body) in routes.iter().filter(|(m, p, _)| *m != "PUT" && *m != "GET" && !p.ends_with("/keys") && !p.contains("/share")) {
        assert_eq!(call(a, m, p, *body, acme).await, NOT_FOUND, "owner: {m} {p}");
    }
    assert_eq!(call(a, "PUT", base, Some(&plan), acme).await, OK);
    assert_eq!(call(a, "GET", base, None, acme).await, OK);
    assert_eq!(call(a, "GET", &format!("{base}/me"), None, acme).await, OK, "its host away: the page, not live");
    assert_eq!(call(a, "POST", &format!("{base}/members"), Some(&join), acme).await, StatusCode::CONFLICT);
    assert_eq!(call(a, "DELETE", &format!("{base}/members/{host}"), None, acme).await, NOT_FOUND);
    assert_eq!(call(a, "POST", &format!("{base}/move"), Some(&to), acme).await, StatusCode::BAD_REQUEST, "the gateway runs there already");
    // An org's own isn't shared with another space; ending what isn't shared is done.
    assert_eq!(a.req("GET", &format!("{base}/shares"), None, acme).await, (OK, json!({ "shares": [], "orgs": [] })));
    assert_eq!(a.req("GET", &format!("{base}/shared"), None, acme).await, (OK, serde_json::Value::Null));
    assert_eq!(call(a, "PUT", &format!("{base}/shares/acme"), Some(&share), acme).await, StatusCode::BAD_REQUEST);
    for p in ["shares/acme", "shared"] {
        assert_eq!(call(a, "DELETE", &format!("{base}/{p}"), None, acme).await, StatusCode::NO_CONTENT);
    }
    // No public addresses on this roll (`Config::gateway_public_url`): turning one on or minting a
    // key is a 409; revoking one that isn't there is done.
    assert_eq!(call(a, "PUT", &format!("{base}/public"), Some(&public), acme).await, StatusCode::CONFLICT);
    assert_eq!(call(a, "POST", &format!("{base}/keys"), Some(&key), acme).await, StatusCode::CONFLICT);
    assert_eq!(call(a, "DELETE", &format!("{base}/keys/gwc_0000000000000001"), None, acme).await, StatusCode::NO_CONTENT);
    assert_eq!(call(a, "DELETE", base, None, Some(ADMIN)).await, StatusCode::NO_CONTENT);
}

/// The sandbox routes (`agents/sandbox/api.rs`): all of them are the owner's (Code::manages), not
/// its agents'; 401 for anonymous callers and bad tokens (machine tokens too), 403 for everyone
/// else. Here no backend is set up: creating is a 503 and an unknown sandbox a 404, after the check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sandbox_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (s, m) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let machine = m["token"].as_str().unwrap().to_string();
    let base = "/v1/code/agents/acme/sandboxes";
    let routes = [
        ("GET", base.to_string(), OK),
        ("GET", format!("{base}/usage"), OK),
        ("POST", base.to_string(), StatusCode::SERVICE_UNAVAILABLE),
        ("POST", format!("{base}/sbx_nope/start"), NOT_FOUND),
        ("POST", format!("{base}/sbx_nope/stop"), NOT_FOUND),
        ("POST", format!("{base}/sbx_nope/update"), NOT_FOUND),
        ("POST", format!("{base}/sbx_nope/disk"), NOT_FOUND),
        ("PUT", format!("{base}/sbx_nope/ports/3000"), NOT_FOUND),
        ("GET", format!("{base}/sbx_nope/runs"), NOT_FOUND),
        ("POST", format!("{base}/sbx_nope/runs"), NOT_FOUND),
        ("GET", format!("{base}/sbx_nope/runs/srn_0123456789abcdef"), NOT_FOUND),
        ("POST", format!("{base}/sbx_nope/runs/srn_0123456789abcdef/stop"), NOT_FOUND),
        ("GET", format!("{base}/sbx_nope/files"), NOT_FOUND),
        ("PUT", format!("{base}/sbx_nope/files"), NOT_FOUND),
        ("DELETE", format!("{base}/sbx_nope"), NOT_FOUND),
    ];
    let body = json!({ "name": "s", "public": false });
    for (who, token) in [("admin", Some(ADMIN)), ("owner", Some(w.acme.as_str()))] {
        for (m, p, want) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, *want, "{who}: {m} {p}");
        }
    }
    let denied = StatusCode::UNAUTHORIZED;
    for (who, token, want) in [
        ("agent", Some(w.agent.as_str()), FORBIDDEN),
        ("review app", Some(w.app_in.as_str()), FORBIDDEN),
        ("another owner", Some(w.other.as_str()), FORBIDDEN),
        ("anonymous", None, denied),
        ("revoked", Some(w.revoked.as_str()), denied),
        ("machine", Some(machine.as_str()), denied),
        ("garbage", Some("hunter2"), denied),
    ] {
        for (m, p, _) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, want, "{who}: {m} {p}");
        }
    }
}

/// A command to a connected test daemon, answered `ok`: the grant it came with.
async fn granted(a: &App, d: &mut common::daemon::Daemon, mid: &str, command: Value, token: &str) -> Option<agent_proto::CodeGrant> {
    use tower::ServiceExt;
    let router = a.router.clone();
    let req = Request::post(format!("/v1/code/agents/acme/machines/{mid}/commands"))
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(json!({ "id": format!("c-{}", rand::random::<u64>()), "command": command }).to_string()))
        .unwrap();
    let sent = tokio::spawn(async move { router.oneshot(req).await.unwrap().status() });
    let Some(agent_proto::RelayFrame::Command { id, grant, .. }) = d.recv().await else { panic!("expected a command") };
    d.send(&agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok }).await;
    assert_eq!(sent.await.unwrap(), OK);
    grant.map(|g| *g)
}

fn command_path(mid: &str) -> String {
    format!("/v1/code/agents/acme/machines/{mid}/commands")
}

/// `GET /git/acme/{repo}.git/info/refs?service=…` with a bearer token: git's first request.
async fn git_refs(a: &App, repo: &str, service: &str, token: &str) -> StatusCode {
    let req = Request::get(format!("/git/acme/{repo}.git/info/refs?service={service}")).header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
    a.send(req).await.status()
}

/// A machine's grant (minted by the relay for one command) opens git for its one repo, pushes
/// only when the command's sender may write and then only the thread's own branch, never opens the API, and ends when it expires or
/// the machine is revoked. The routes that start repos and give threads work are the commands'.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_grants_follow_the_auth_matrix() {
    use agent_proto::{Entity, RepoRef, Stamped};
    let w = world().await;
    let a = &w.a;
    let url = a.serve().await;
    let (s, m) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let (mid, machine) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let (mut d, _) = common::daemon::Daemon::connect(&url, &machine).await;
    // The daemon's records: a project that is a checkout of acme/priv, and a thread in it.
    let project: Entity = serde_json::from_value(json!({
        "kind": "project", "id": "prj_1", "name": "priv", "path": "/src/priv", "repo": { "owner": "acme", "repo": "priv" }, "created_at": 1, "updated_at": 1
    }))
    .unwrap();
    let thread: Entity = serde_json::from_value(json!({
        "kind": "thread", "id": "thr_1", "project": "prj_1", "title": "t", "provider": "codex", "model": null, "runtime_mode": "full_access",
        "interaction_mode": "default", "cwd": "/src/priv-t", "worktree": { "path": "/src/priv-t", "branch": "roll/t", "base": "abc" },
        "status": "idle", "run_count": 0, "pending_requests": 0, "created_at": 1, "updated_at": 1
    }))
    .unwrap();
    // Threads that can't be published as a branch of their own: no worktree, or on main.
    let mut on_main = thread.clone();
    let mut no_worktree = thread.clone();
    if let (Entity::Thread(m), Entity::Thread(n)) = (&mut on_main, &mut no_worktree) {
        (m.id, n.id) = (agent_proto::ThreadId("thr_main".into()), agent_proto::ThreadId("thr_here".into()));
        m.worktree.as_mut().unwrap().branch = "main".into();
        n.worktree = None;
    }
    d.upsert(vec![Stamped { seq: 1, entity: project }, Stamped { seq: 2, entity: thread }, Stamped { seq: 3, entity: on_main }, Stamped { seq: 4, entity: no_worktree }]).await;
    let publish = json!({ "type": "thread.publish", "thread": "thr_1", "message": "m" });

    // Publishing, by the owner: a grant that pushes to acme/priv and nothing else. Its bot may
    // push only `bot/bot/…`, so its publish of `roll/t` gets no grant (docs/code/bots.md §4.2).
    let (s, v) = a.req("POST", &command_path(&mid), Some(json!({ "id": "c-bot", "command": publish })), Some(&w.agent)).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("bot_ref")), "{v}");
    let mut push = String::new();
    for who in [&w.acme] {
        let g = granted(a, &mut d, &mid, publish.clone(), who).await.expect("a grant");
        assert!(g.write && g.token.starts_with("rlg_") && g.url.ends_with("/acme/priv.git"), "{g:?}");
        assert_eq!(g.repo, RepoRef { owner: "acme".into(), repo: "priv".into() });
        assert_eq!(git_refs(a, "priv", "git-upload-pack", &g.token).await, OK);
        assert_eq!(git_refs(a, "priv", "git-receive-pack", &g.token).await, OK);
        assert_eq!(git_refs(a, "pub", "git-upload-pack", &g.token).await, NOT_FOUND);
        for p in ["/v1/code/repos/acme/priv", "/v1/code/agents/acme/state", "/v1/code/repos/acme/priv/changes"] {
            assert_eq!(call(a, "GET", p, None, Some(&g.token)).await, UNAUTHORIZED, "{p}");
        }
        push = g.token;
    }
    // A publish grant pushes the thread's branch and nothing else: not main, another branch or a
    // tag, never a delete, and an atomic push with any of those pushes nothing.
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let remote = format!("{url}/git/acme/priv.git");
    let header = format!("http.extraHeader=Authorization: Bearer {push}");
    let with_grant = |args: &[&str]| {
        let mut all = vec!["-c", header.as_str()];
        all.extend_from_slice(args);
        common::git_raw(home.path(), work.path(), &all)
    };
    assert!(with_grant(&["clone", "-q", &remote, "."]).status.success());
    let main_before = common::git(home.path(), work.path(), &["rev-parse", "origin/main"]);
    common::write(work.path(), "agent.txt", "work\n");
    common::git(home.path(), work.path(), &["add", "-A"]);
    common::git(home.path(), work.path(), &["commit", "-q", "-m", "agent work"]);
    for refspec in ["HEAD:refs/heads/main", "HEAD:refs/heads/elsewhere", "HEAD:refs/tags/v9"] {
        let out = with_grant(&["push", &remote, refspec]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains("only pushes refs/heads/roll/t"), "{refspec}: {err}");
    }
    let out = with_grant(&["push", "--atomic", &remote, "HEAD:refs/heads/roll/t", "HEAD:refs/heads/main"]);
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = with_grant(&["push", &remote, "HEAD:refs/heads/roll/t"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = with_grant(&["push", &remote, ":refs/heads/roll/t"]);
    assert!(!out.status.success(), "a delete: {}", String::from_utf8_lossy(&out.stderr));
    let refs = String::from_utf8(with_grant(&["ls-remote", &remote]).stdout).unwrap();
    assert!(refs.contains("refs/heads/roll/t") && !refs.contains("elsewhere") && !refs.contains("refs/tags/v9"), "{refs}");
    assert!(refs.lines().any(|l| l == format!("{}\trefs/heads/main", main_before.trim())), "main moved: {refs}");
    for thread in ["thr_main", "thr_here"] {
        let body = json!({ "id": format!("c-{thread}"), "command": { "type": "thread.publish", "thread": thread, "message": "m" } });
        let want = if thread == "thr_main" { StatusCode::BAD_REQUEST } else { StatusCode::OK };
        if want == StatusCode::OK {
            assert!(granted(a, &mut d, &mid, body["command"].clone(), &w.acme).await.is_none(), "no worktree: no grant");
        } else {
            assert_eq!(call(a, "POST", &command_path(&mid), Some(&body), Some(&w.acme)).await, want, "{thread}");
        }
    }

    // Cloning: fetch only.
    let clone = json!({ "type": "project.add", "path": "", "clone": { "owner": "acme", "repo": "pub" } });
    let g = granted(a, &mut d, &mid, clone, &w.acme).await.expect("a grant");
    assert!(!g.write);
    assert_eq!(git_refs(a, "pub", "git-upload-pack", &g.token).await, OK);
    assert_eq!(git_refs(a, "pub", "git-receive-pack", &g.token).await, FORBIDDEN);
    // Commands that touch no repo get none.
    assert!(granted(a, &mut d, &mid, json!({ "type": "provider.refresh" }), &w.acme).await.is_none());
    // Only the machine owner's own repos, and ones that exist.
    let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "other", "name": "theirs" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let command = command_path(&mid);
    for (repo, want) in [("other/theirs", StatusCode::BAD_REQUEST), ("acme/nope", NOT_FOUND)] {
        let (owner, name) = repo.split_once('/').unwrap();
        let body = json!({ "id": "c-refused", "command": { "type": "project.add", "path": "", "clone": { "owner": owner, "repo": name } } });
        assert_eq!(call(a, "POST", &command, Some(&body), Some(&w.acme)).await, want, "{repo}");
    }
    // An expired grant, and tokens that look like one.
    let priv_id = a.req("GET", "/v1/code/repos/acme/priv", None, Some(ADMIN)).await.1["id"].as_str().unwrap().to_string();
    let expired = "rlg_0000000000000000000000000000000000000000000000ff";
    let hash = hex::encode(<roll_crypto::sha2::Sha256 as roll_crypto::sha2::Digest>::digest(expired.as_bytes()));
    code_control::agents::store::insert_grant(a.code.db.sql(), &hash, &mid, &priv_id, Some("refs/heads/roll/t"), 1, None, None).unwrap();
    for t in [expired, "rlg_nope"] {
        assert_eq!(git_refs(a, "priv", "git-upload-pack", t).await, UNAUTHORIZED, "{t}");
    }

    // Starting a repo on a machine and giving a thread work: who may drive the agents.
    let base = "/v1/code/agents/acme";
    let projects = format!("{base}/machines/{mid}/projects");
    let work = format!("{base}/threads/thr_1/work");
    let (start, take) = (json!({ "id": "p1", "repo": { "name": "fresh" } }), json!({ "work": w.ids["priv.work"] }));
    for (who, token, want) in [
        ("review app", Some(w.app_in.as_str()), FORBIDDEN),
        ("another owner", Some(w.other.as_str()), FORBIDDEN),
        ("anonymous", None, UNAUTHORIZED),
        ("revoked", Some(w.revoked.as_str()), UNAUTHORIZED),
        ("a grant", Some(push.as_str()), UNAUTHORIZED),
    ] {
        assert_eq!(call(a, "POST", &projects, Some(&start), token).await, want, "{who}: POST {projects}");
        assert_eq!(call(a, "POST", &work, Some(&take), token).await, want, "{who}: POST {work}");
        assert_eq!(call(a, "DELETE", &work, None, token).await, want, "{who}: DELETE {work}");
    }
    assert_eq!(call(a, "POST", &work, Some(&take), Some(&w.acme)).await, OK);
    assert_eq!(call(a, "DELETE", &work, None, Some(&w.agent)).await, StatusCode::NO_CONTENT);
    assert_eq!(call(a, "POST", &format!("{base}/threads/thr_nope/work"), Some(&take), Some(&w.acme)).await, NOT_FOUND);
    assert_eq!(call(a, "POST", &format!("{base}/machines/mch_nope/projects"), Some(&start), Some(&w.acme)).await, NOT_FOUND);
    assert_eq!(call(a, "POST", &projects, Some(&json!({ "id": "p2" })), Some(&w.acme)).await, StatusCode::BAD_REQUEST);

    // Revoking the machine ends its grants at once.
    assert_eq!(call(a, "DELETE", &format!("{base}/machines/{mid}"), None, Some(ADMIN)).await, StatusCode::NO_CONTENT);
    assert_eq!(git_refs(a, "priv", "git-upload-pack", &push).await, UNAUTHORIZED);
}

/// The automation routes (`agents/automations/api.rs`): reading them (lists, runs, the catalog,
/// dry runs) is the owner's tokens', agents included, and 404 to everyone else; changing
/// automations and their secrets, cancelling and retrying runs is Code::manages (403 agents and
/// other owners, 401 anonymous and bad tokens); running one by hand too, unless it allows
/// agents. The webhook ingress takes no token (its signature is the credential).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automation_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let base = "/v1/code/agents/acme/automations";
    let spec = json!({ "name": "n", "trigger": { "type": "manual" }, "steps": [{ "id": "t", "kind": "notify", "config": { "title": "x" } }] });
    let (s, v) = a.req("POST", base, Some(spec.clone()), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["automation"]["id"].as_str().unwrap().to_string();
    let open = { let mut o = spec.clone(); o["allow_agents"] = json!(true); o };
    let (_, v) = a.req("POST", base, Some(open), Some(ADMIN)).await;
    let open_id = v["automation"]["id"].as_str().unwrap().to_string();
    let test = json!({ "automation": spec, "event": { "source": "manual", "kind": "run" } });
    let reads: Vec<(&str, String, Option<Value>, StatusCode)> = vec![
        ("GET", base.to_string(), None, OK),
        ("GET", format!("{base}/catalog"), None, OK),
        ("POST", format!("{base}/test"), Some(test), OK),
        ("GET", format!("{base}/runs"), None, OK),
        ("GET", format!("{base}/notices"), None, OK),
        ("GET", format!("{base}/notices?limit=0"), None, StatusCode::BAD_REQUEST),
        ("GET", format!("{base}/runs/arn_nope"), None, NOT_FOUND),
        ("GET", format!("{base}/{id}"), None, OK),
        ("GET", format!("{base}/{id}/runs"), None, OK),
    ];
    let writes: Vec<(&str, String, Option<Value>, StatusCode)> = vec![
        ("POST", base.to_string(), Some(spec.clone()), StatusCode::CREATED),
        ("PUT", format!("{base}/{id}"), Some(spec.clone()), OK),
        ("POST", format!("{base}/{id}/disable"), None, OK),
        ("POST", format!("{base}/{id}/enable"), None, OK),
        ("PUT", format!("{base}/{id}/secrets/TOKEN"), Some(json!({ "value": "v" })), StatusCode::NO_CONTENT),
        ("DELETE", format!("{base}/{id}/secrets/TOKEN"), None, StatusCode::NO_CONTENT),
        ("POST", format!("{base}/{id}/webhook/secret"), None, NOT_FOUND),
        ("POST", format!("{base}/runs/arn_nope/cancel"), None, NOT_FOUND),
        ("POST", format!("{base}/runs/arn_nope/retry"), None, NOT_FOUND),
        ("POST", format!("{base}/{id}/run"), Some(json!({})), StatusCode::ACCEPTED),
        ("POST", format!("{base}/{id}/run"), Some(json!({ "data": { "title": "main is red" } })), StatusCode::ACCEPTED),
        ("POST", format!("{base}/{id}/run"), Some(json!({ "data": "main is red" })), StatusCode::BAD_REQUEST),
    ];
    for (who, token) in [("admin", Some(ADMIN)), ("owner", Some(w.acme.as_str()))] {
        for (m, p, b, want) in reads.iter().chain(&writes) {
            assert_eq!(call(a, m, p, b.as_ref(), token).await, *want, "{who}: {m} {p}");
        }
    }
    // Agents read, and run only what allows them.
    for (m, p, b, want) in &reads {
        assert_eq!(call(a, m, p, b.as_ref(), Some(&w.agent)).await, *want, "agent: {m} {p}");
    }
    for (m, p, b, _) in &writes {
        assert_eq!(call(a, m, p, b.as_ref(), Some(&w.agent)).await, FORBIDDEN, "agent: {m} {p}");
    }
    assert_eq!(call(a, "POST", &format!("{base}/{open_id}/run"), Some(&json!({})), Some(&w.agent)).await, StatusCode::ACCEPTED);
    let denied = StatusCode::UNAUTHORIZED;
    for (who, token, read, write) in [
        ("review app", Some(w.app_in.as_str()), NOT_FOUND, FORBIDDEN),
        ("another owner", Some(w.other.as_str()), NOT_FOUND, FORBIDDEN),
        ("anonymous", None, NOT_FOUND, denied),
        ("revoked", Some(w.revoked.as_str()), denied, denied),
        ("garbage", Some("hunter2"), denied, denied),
    ] {
        for (m, p, b, _) in &reads {
            assert_eq!(call(a, m, p, b.as_ref(), token).await, read, "{who}: {m} {p}");
        }
        for (m, p, b, _) in &writes {
            assert_eq!(call(a, m, p, b.as_ref(), token).await, write, "{who}: {m} {p}");
        }
    }
    // The ingress: no token; not a webhook automation (404), and unsigned for one (401).
    for token in [None, Some(w.acme.as_str())] {
        assert_eq!(call(a, "POST", &format!("{base}/{id}/webhook"), Some(&json!({})), token).await, NOT_FOUND);
    }
    let hook = json!({ "name": "h", "trigger": { "type": "webhook" }, "steps": [{ "id": "t", "kind": "notify", "config": { "title": "x" } }] });
    let (s, v) = a.req("POST", base, Some(hook), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let hook_id = v["automation"]["id"].as_str().unwrap().to_string();
    for token in [None, Some(w.acme.as_str())] {
        assert_eq!(call(a, "POST", &format!("{base}/{hook_id}/webhook"), Some(&json!({})), token).await, UNAUTHORIZED);
    }
    assert_eq!(call(a, "DELETE", &format!("{base}/{id}"), None, Some(&w.agent)).await, FORBIDDEN);
    assert_eq!(call(a, "DELETE", &format!("{base}/{id}"), None, Some(&w.acme)).await, StatusCode::NO_CONTENT);
}

/// Chat ops (docs/code/chatops.md): the owner manages its integrations; its agents, other owners
/// and review apps can't, and anonymous callers are 401. The platforms' endpoints look at no
/// caller: they answer 404 while the platform isn't configured, and check the platform's
/// signature when it is (chatops.rs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chatops_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let base = "/v1/code/agents/acme/integrations";
    let body = json!({ "members": ["U1"] });
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    assert_eq!(call(a, "GET", base, None, acme).await, OK);
    // Not configured on this server: the owner is told so; a missing install is a 404.
    assert_eq!(call(a, "POST", &format!("{base}/slack/install"), None, acme).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(a, "POST", &format!("{base}/discord/install"), None, acme).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(a, "POST", &format!("{base}/teams/install"), None, acme).await, NOT_FOUND);
    assert_eq!(call(a, "PATCH", &format!("{base}/slack/chi_x"), Some(&body), acme).await, NOT_FOUND);
    assert_eq!(call(a, "DELETE", &format!("{base}/slack/chi_x"), None, acme).await, NOT_FOUND);
    // The pickers' lookups: not set up is a quiet 200 to list, a 422 to make one.
    let lookup = "/v1/code/agents/acme/lookup";
    for kind in ["slack/workspaces", "slack/channels", "slack/users", "slack/usergroups", "slack/targets", "discord/guilds", "discord/channels", "discord/roles", "discord/members"] {
        assert_eq!(call(a, "GET", &format!("{lookup}/{kind}"), None, acme).await, OK, "{kind}");
        assert_eq!(call(a, "GET", &format!("{lookup}/{kind}"), None, Some(ADMIN)).await, OK, "{kind}");
    }
    assert_eq!(call(a, "POST", &format!("{lookup}/slack/channels"), Some(&json!({ "name": "x" })), acme).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(a, "GET", &format!("{lookup}/slack/emoji"), None, acme).await, NOT_FOUND);
    let routes = [
        ("GET", base.to_string()),
        ("POST", format!("{base}/slack/install")),
        ("PATCH", format!("{base}/slack/chi_x")),
        ("DELETE", format!("{base}/slack/chi_x")),
        ("GET", format!("{lookup}/slack/channels")),
        ("POST", format!("{lookup}/slack/channels")),
        ("GET", format!("{lookup}/discord/members")),
    ];
    for (who, token, want) in [("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, StatusCode::UNAUTHORIZED)] {
        for (m, p) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, want, "{who}: {m} {p}");
        }
    }
    for p in ["/v1/code/chat/slack/events", "/v1/code/chat/slack/commands", "/v1/code/chat/slack/interactions", "/v1/code/chat/discord/interactions"] {
        for token in [None, acme] {
            assert_eq!(call(a, "POST", p, Some(&json!({})), token).await, NOT_FOUND, "{p}");
        }
    }
    for p in ["/v1/code/chat/slack/oauth?code=x&state=y", "/v1/code/chat/discord/oauth?code=x&state=y"] {
        assert_eq!(call(a, "GET", p, None, None).await, NOT_FOUND, "{p}: no such platform here");
    }
    // A person's chat links: their own session only. Nobody has none, and the operator's token
    // (any token) is nobody to link a chat user to; a session reads its own, and a code or a link
    // that isn't there is a 404 like any other's.
    a.code.set_chat_accounts(code_control::chatops::product::ChatAccounts { sessions: std::sync::Arc::new(common::People::default()), record: std::sync::Arc::new(|_| {}) });
    let links = [("GET", "/v1/code/chat/links", StatusCode::OK), ("POST", "/v1/code/chat/links", NOT_FOUND), ("DELETE", "/v1/code/chat/links/chl_x", NOT_FOUND), ("GET", "/v1/code/chat/link-codes/nope", NOT_FOUND)];
    for (m, p, as_person) in links {
        for (who, token) in [("nobody", None), ("the operator", Some(ADMIN)), ("an owner's token", acme)] {
            assert_eq!(call(a, m, p, Some(&json!({ "code": "nope" })), token).await, FORBIDDEN, "{who}: {m} {p}");
        }
        let mut req = Request::builder().method(m).uri(p).header("content-type", "application/json").body(Body::from(json!({ "code": "nope" }).to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_1".into() });
        assert_eq!(a.send(req).await.status(), as_person, "a person's own session: {m} {p}");
    }
}

/// Linear's routes: the owner's are Code::manages (they hold the workspace's credentials); the
/// OAuth callback and the webhooks take no token (the state and the signature are the
/// credentials), so every caller gets the same answer.
#[tokio::test]
async fn linear_routes_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let (s, m) = a.req("POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    let machine = m["token"].as_str().unwrap().to_string();
    let base = "/v1/code/agents/acme/linear";
    // Not connected, no OAuth app and no ROLL_SECRET_KEY on this server.
    let routes = [
        ("GET", base.to_string(), OK),
        ("DELETE", base.to_string(), NOT_FOUND),
        ("POST", format!("{base}/oauth"), StatusCode::UNPROCESSABLE_ENTITY),
        ("PUT", format!("{base}/key"), StatusCode::BAD_REQUEST),
        ("PUT", format!("{base}/settings"), NOT_FOUND),
        ("PUT", format!("{base}/webhook/secret"), StatusCode::BAD_REQUEST),
        ("GET", format!("{base}/teams"), NOT_FOUND),
        // The pickers' lookups: not connected is a quiet 200 to list, a 422 to make one.
        ("GET", "/v1/code/agents/acme/lookup/linear/teams".to_string(), OK),
        ("POST", "/v1/code/agents/acme/lookup/linear/labels".to_string(), StatusCode::UNPROCESSABLE_ENTITY),
    ];
    let body = json!({ "name": "s" });
    for (who, token) in [("admin", Some(ADMIN)), ("owner", Some(w.acme.as_str()))] {
        for (m, p, want) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, *want, "{who}: {m} {p}");
        }
    }
    let denied = StatusCode::UNAUTHORIZED;
    for (who, token, want) in [
        ("agent", Some(w.agent.as_str()), FORBIDDEN),
        ("review app", Some(w.app_in.as_str()), FORBIDDEN),
        ("another owner", Some(w.other.as_str()), FORBIDDEN),
        ("anonymous", None, denied),
        ("revoked", Some(w.revoked.as_str()), denied),
        ("machine", Some(machine.as_str()), denied),
        ("garbage", Some("hunter2"), denied),
    ] {
        for (m, p, _) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, want, "{who}: {m} {p}");
        }
    }
    assert_eq!(call(a, "GET", "/v1/code/agents/nobody/linear", None, Some(ADMIN)).await, NOT_FOUND);
    let open = [
        ("GET", "/v1/code/linear/oauth/callback".to_string(), StatusCode::BAD_REQUEST),
        ("POST", "/v1/code/linear/webhook".to_string(), NOT_FOUND),
        ("POST", "/v1/code/linear/webhook/lwh_nope".to_string(), NOT_FOUND),
    ];
    for token in [None, Some(ADMIN), Some(w.acme.as_str()), Some(w.agent.as_str()), Some("hunter2")] {
        for (m, p, want) in &open {
            assert_eq!(call(a, m, p, Some(&json!({})), token).await, *want, "{token:?}: {m} {p}");
        }
    }
}

/// The pickers' GitHub lookups are Code::manages like the rest of the owner's integrations (an
/// installation spans tenants: only who manages the owner may look through its repos). With no
/// GitHub App on this server: a quiet 200 to list, a 422 to make a label; unknown kinds 404.
#[tokio::test]
async fn github_lookups_follow_the_auth_matrix() {
    let w = world().await;
    let a = &w.a;
    let base = "/v1/code/agents/acme/lookup/github";
    let routes = [
        ("GET", format!("{base}/repos"), OK),
        ("GET", format!("{base}/branches?parent=app"), OK),
        ("GET", format!("{base}/reviewers"), OK),
        ("POST", format!("{base}/labels"), StatusCode::UNPROCESSABLE_ENTITY),
        ("GET", format!("{base}/stars"), NOT_FOUND),
    ];
    let body = json!({ "name": "s", "parent": "app" });
    for (who, token) in [("admin", Some(ADMIN)), ("owner", Some(w.acme.as_str()))] {
        for (m, p, want) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, *want, "{who}: {m} {p}");
        }
    }
    let denied = StatusCode::UNAUTHORIZED;
    for (who, token, want) in [
        ("agent", Some(w.agent.as_str()), FORBIDDEN),
        ("review app", Some(w.app_in.as_str()), FORBIDDEN),
        ("another owner", Some(w.other.as_str()), FORBIDDEN),
        ("anonymous", None, denied),
        ("revoked", Some(w.revoked.as_str()), denied),
        ("garbage", Some("hunter2"), denied),
    ] {
        for (m, p, _) in &routes {
            assert_eq!(call(a, m, p, Some(&body), token).await, want, "{who}: {m} {p}");
        }
    }
}

/// A person's own GitHub authorization (`/v1/code/github/me…`, `…/callback`): the owner's own
/// tokens (and the admin), never an agent's, a review app's or another owner's; 404 without the
/// App's client id and secret; the callback looks at no caller and always goes back to the
/// dashboard. The flow itself is `github.rs::people_connect_github_and_import_their_own_repos`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn github_people_routes_follow_the_auth_matrix() {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    let w = world().await;
    let a = &w.a;
    let (acme, agent, other, app_in) = (Some(w.acme.as_str()), Some(w.agent.as_str()), Some(w.other.as_str()), Some(w.app_in.as_str()));
    let authorize = json!({ "owner": "acme", "return_to": "/dashboard/projects/new" });
    // GitHub isn't configured: reading says so (`enabled: false`), the rest are 404.
    assert_eq!(a.req("GET", "/v1/code/github/me?owner=acme", None, acme).await, (OK, json!({ "connected": false, "enabled": false })));
    for (method, path, body) in [
        ("POST", "/v1/code/github/me/authorize", Some(&authorize)),
        ("POST", "/v1/code/github/me/install", Some(&authorize)),
        ("GET", "/v1/code/github/me/repos?owner=acme", None),
        ("DELETE", "/v1/code/github/me?owner=acme", None),
    ] {
        assert_eq!(call(a, method, path, body, acme).await, NOT_FOUND, "{method} {path}");
    }
    assert_eq!(a.ok("GET", "/v1/code/github", None).await["user_auth"], false);
    let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let mut config = code_github::AppConfig::new(1, key, "webhook-secret", "roll-test");
    config.api_base = "http://127.0.0.1:9/api".into();
    config.web_base = "http://127.0.0.1:9/git".into();
    config.client_id = Some("Iv1.client".into());
    config.client_secret = Some("client-secret".into());
    code_control::github::enable(&a.code, config, code_control::github::Options::default()).unwrap();
    assert_eq!(a.ok("GET", "/v1/code/github", None).await["user_auth"], true);
    for (who, token, want) in [("admin", Some(ADMIN), OK), ("owner", acme, OK), ("agent", agent, FORBIDDEN), ("review app", app_in, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "GET", "/v1/code/github/me?owner=acme", None, token).await, want, "{who} reads");
        assert_eq!(call(a, "POST", "/v1/code/github/me/authorize", Some(&authorize), token).await, want, "{who} authorizes");
        assert_eq!(call(a, "POST", "/v1/code/github/me/install", Some(&authorize), token).await, want, "{who} installs");
        let listed = if want == OK { StatusCode::CONFLICT } else { want };
        assert_eq!(call(a, "GET", "/v1/code/github/me/repos?owner=acme", None, token).await, listed, "{who} lists (409: not connected)");
        let gone = if want == OK { StatusCode::NO_CONTENT } else { want };
        assert_eq!(call(a, "DELETE", "/v1/code/github/me?owner=acme", None, token).await, gone, "{who} disconnects");
    }
    assert_eq!(call(a, "GET", "/v1/code/github/me?owner=nobody", None, Some(ADMIN)).await, NOT_FOUND);
    assert_eq!(call(a, "GET", "/v1/code/github/me", None, acme).await, StatusCode::BAD_REQUEST, "no owner");
    for bad in [json!({ "owner": "acme" }), json!({ "owner": "acme", "return_to": "//evil.example" }), json!({ "owner": "acme", "return_to": "https://evil.example/" })] {
        assert_eq!(call(a, "POST", "/v1/code/github/me/authorize", Some(&bad), acme).await, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(call(a, "POST", "/v1/code/github/me/install", Some(&bad), acme).await, StatusCode::BAD_REQUEST, "{bad}");
    }
    // A GitHub source for a non-admin who hasn't connected GitHub: 403.
    let import = json!({ "owner": "acme", "name": "gh", "source": { "github": { "installation_id": 7, "owner": "acme", "repo": "app" } } });
    for (who, token, want) in [("owner", acme, FORBIDDEN), ("agent", agent, FORBIDDEN), ("another owner", other, FORBIDDEN), ("anonymous", None, UNAUTHORIZED)] {
        assert_eq!(call(a, "POST", "/v1/code/repos", Some(&import), token).await, want, "{who} imports");
    }
    // The callback: no caller, a bad token is no 401; an unknown state goes back with an error.
    for token in [None, Some("hunter2")] {
        let (s, _) = a.raw("GET", "/v1/code/github/callback?code=x&state=unknown", None, token).await;
        assert_eq!(s, StatusCode::FOUND);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clone_files_recheck_access_before_serving_a_cached_range() {
    let w = world().await;
    let a = &w.a;
    let repo = "/v1/code/repos/acme/pub";
    let files: Value = (0..150).map(|i| (format!("f{i}"), json!({"content": i.to_string()}))).collect();
    let (status, _) = a.req("POST", &format!("{repo}/land"), Some(json!({"message":"snapshot","files":files})), Some(ADMIN)).await;
    assert_eq!(status, OK);
    let snapshot = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let s = a.ok("GET", &format!("{repo}/clone-snapshot"), None).await;
            if !s.is_null() { break s; }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }).await.unwrap();

    let read = |file: &str, range: &str, cached: bool, token: Option<&str>| {
        let mut req = Request::get(snapshot[file]["url"].as_str().unwrap()).header("range", range);
        if cached { req = req.header("if-none-match", format!("\"{}\"", snapshot[file]["sha256"].as_str().unwrap())); }
        if let Some(t) = token { req = req.header("authorization", format!("Bearer {t}")); }
        a.send(req.body(Body::empty()).unwrap())
    };
    for file in ["pack", "idx"] {
        let r = read(file, "bytes=0-3", false, None).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(r.headers()["content-range"], format!("bytes 0-3/{}", snapshot[file]["bytes"]));
        assert_eq!(r.headers()["x-roll-clone-public"], "1");
        assert_eq!(r.headers()["cache-control"], "private, no-store");
        let body = axum::body::to_bytes(r.into_body(), 4).await.unwrap();
        assert_eq!(&body[..], if file == "pack" { b"PACK" } else { b"\xfftOc" });
        assert_eq!(read(file, "bytes=0-3", true, None).await.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(read(file, "bytes=999999999-", false, None).await.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    }
    assert_eq!(a.req("PATCH", repo, Some(json!({"visibility":"private"})), Some(ADMIN)).await.0, OK);
    for file in ["pack", "idx"] {
        for token in [None, Some(w.other.as_str())] {
            assert_eq!(read(file, "bytes=0-3", true, token).await.status(), NOT_FOUND);
        }
        let r = read(file, "bytes=0-3", true, Some(&w.acme)).await;
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
        assert!(!r.headers().contains_key("x-roll-clone-public"));
        assert_eq!(r.headers()["cache-control"], "private, no-store");
        assert_eq!(read(file, "bytes=0-3", true, Some(&w.revoked)).await.status(), UNAUTHORIZED);
    }
}
