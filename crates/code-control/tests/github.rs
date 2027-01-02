//! GitHub-connected repos against a mock GitHub: its REST API is an axum router, its git side a
//! second roll code (fed real history by the git CLI), so imports, fetches and mirror pushes
//! go over the real smart HTTP protocol.

mod common;
#[path = "common/instances.rs"]
mod instances;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use code_control::github::{self, Options};
use code_forge::MirrorConfig;
use code_github::{AppConfig, ClientOptions};
use common::{App, app, git, write};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

const INSTALLATION: u64 = 7;
const SECRET: &str = "webhook-secret";

#[derive(Default)]
struct Mock {
    base: Mutex<String>,
    /// (method, path, body) of every write.
    calls: Mutex<Vec<(String, String, Value)>>,
    issues: Mutex<Vec<Value>>,
    pulls: Mutex<HashMap<u64, Value>>,
    receive_packs: AtomicUsize,
    check_runs: AtomicU64,
    /// Requests that made or changed check runs through GraphQL, whatever each carried.
    check_requests: AtomicUsize,
    /// GitHub's git endpoint fails pushes while set.
    fail_pushes: std::sync::atomic::AtomicBool,
    /// Review ids handed out, and each review's inline comments (as GitHub made them).
    next_id: AtomicU64,
    review_comments: Mutex<HashMap<u64, Vec<Value>>>,
    /// Refuse APPROVE / REQUEST_CHANGES reviews (as GitHub does for some Apps) while set.
    reject_verdicts: std::sync::atomic::AtomicBool,
    /// Collaborator permissions by login (anyone else: 404, as GitHub answers for strangers), and
    /// per repository (`owner/repo`, login), read first.
    perms: Mutex<HashMap<String, String>>,
    repo_perms: Mutex<HashMap<(String, String), String>>,
    /// Repositories GitHub has besides acme/app (`owner/repo`; their git under `git/owner/repo.git`).
    more_repos: Mutex<Vec<String>>,
    /// Review comments that start a thread (REST ids), for GraphQL's `reviewThreads`.
    thread_roots: Mutex<Vec<u64>>,
    /// Pickers: labels made through roll, the list pages read (`path?page=n`), GitHub's rate
    /// limit while set, and the org's teams refused (no Members permission) while set.
    made_labels: Mutex<Vec<Value>>,
    reads: Mutex<Vec<String>>,
    rate_limited: std::sync::atomic::AtomicBool,
    teams_forbidden: std::sync::atomic::AtomicBool,
    /// GitHub's REST API answers 503 to everything while set (an outage).
    down: std::sync::atomic::AtomicBool,
    /// GitHub's git endpoint fails fetches (upload-pack) while set.
    fail_fetches: std::sync::atomic::AtomicBool,
    /// The list of pull requests, and the next answer of upload-pack, arrive so long (ms) after GitHub made them.
    slow_pulls: AtomicU64,
    slow_refs: AtomicU64,
    /// How often that list was made, and whether it's refused (an App that may not read them).
    pull_lists: AtomicUsize,
    no_pulls: std::sync::atomic::AtomicBool,
    /// A fetch that asks for this commit gets no answer.
    stuck: Mutex<Option<String>>,
    /// Pull requests a page, by number (0: all on one).
    pulls_a_page: AtomicU64,
    /// The App's webhook delivery log (newest first), and the attempts roll asked for.
    hook_log: Mutex<Vec<Value>>,
    redeliveries: Mutex<Vec<u64>>,
    /// People's tokens (user access tokens) GitHub still takes, their refresh tokens, how many
    /// pairs it handed out, and whether it refuses refreshes; the person is read-only on
    /// acme/app while `read_only` is set.
    user_tokens: Mutex<std::collections::HashSet<String>>,
    refresh_tokens: Mutex<std::collections::HashSet<String>>,
    issued: AtomicU64,
    refuse_refresh: std::sync::atomic::AtomicBool,
    read_only: std::sync::atomic::AtomicBool,
    /// The App is installed nowhere the person reaches (`/user/installations` is empty).
    no_installs: std::sync::atomic::AtomicBool,
    /// GitHub says acme/app is private (`GET /repos/{o}/{r}`) while set.
    private: std::sync::atomic::AtomicBool,
    /// Tokens revoked through `DELETE /applications/{client_id}/token` (with the client's Basic).
    revoked: Mutex<Vec<String>>,
    /// The person is a plain member (not an owner) of the acme organisation while set.
    not_org_admin: std::sync::atomic::AtomicBool,
    /// The person's installations also include their own account's (`PERSONAL`) while set.
    personal_install: std::sync::atomic::AtomicBool,
    /// What acme let the App do (`permissions`), when a test says.
    permissions: Mutex<Option<Value>>,
    /// The default branch's workflow files, by path; whether roll's branch is there; whether GitHub
    /// refuses a commit made through GraphQL.
    workflows: Mutex<std::collections::BTreeMap<String, String>>,
    rolls_branch: std::sync::atomic::AtomicBool,
    refuse_commits: std::sync::atomic::AtomicBool,
}

/// An installation of the App on the person's own GitHub account (`ada-gh`, id 42).
const PERSONAL: u64 = 8;

fn installation_json(id: u64) -> Option<Value> {
    match id {
        INSTALLATION => Some(json!({ "id": INSTALLATION, "account": { "login": "acme", "id": 1, "type": "Organization" } })),
        PERSONAL => Some(json!({ "id": PERSONAL, "account": { "login": "ada-gh", "id": 42, "type": "User" } })),
        _ => None,
    }
}

async fn app_installation(State(m): S, Path(id): Path<u64>) -> Response {
    match installation_json(id) {
        Some(mut v) => {
            if let Some(p) = m.permissions.lock().clone() {
                v["permissions"] = p;
            }
            Json(v).into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(json!({ "message": "Not Found" }))).into_response(),
    }
}

async fn me_membership(State(m): S, Path(org): Path<String>, headers: axum::http::HeaderMap) -> Response {
    if !person(&m, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" }))).into_response();
    }
    if org != "acme" {
        return (StatusCode::NOT_FOUND, Json(json!({ "message": "Not Found" }))).into_response();
    }
    let role = if m.not_org_admin.load(Ordering::SeqCst) { "member" } else { "admin" };
    Json(json!({ "role": role, "state": "active", "organization": { "login": "acme" } })).into_response()
}

/// How many check runs named `name` were made.
fn runs_named(m: &Mock, name: &str) -> usize {
    m.calls.lock().iter().filter(|(method, p, b)| method == "POST" && p.ends_with("/check-runs") && b["name"] == name).count()
}

type S = State<Arc<Mock>>;

fn record(m: &Mock, method: &str, path: String, body: Value) {
    m.calls.lock().push((method.into(), path, body));
}

fn repo_json(m: &Mock) -> Value {
    let base = m.base.lock().clone();
    json!({
        "id": 1, "name": "app", "full_name": "acme/app", "private": false, "default_branch": "main",
        "owner": { "login": "acme", "id": 1, "type": "Organization" },
        "clone_url": format!("{base}/git/acme/app.git"), "html_url": format!("{base}/acme/app"),
    })
}

async fn token(Path(_id): Path<u64>) -> Json<Value> {
    let exp = chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp() + 3600, 0).unwrap();
    Json(json!({ "token": "ghs_test", "expires_at": exp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true) }))
}

async fn installations() -> Json<Value> {
    Json(json!([{ "id": INSTALLATION, "account": { "login": "acme", "id": 1, "type": "Organization" } }]))
}

async fn installation_repos(State(m): S) -> Json<Value> {
    Json(json!({ "total_count": 1, "repositories": [repo_json(&m)] }))
}

async fn repo(State(m): S, Path((o, n)): Path<(String, String)>) -> Json<Value> {
    let mut r = repo_json(&m);
    let full = format!("{o}/{n}");
    if m.more_repos.lock().contains(&full) {
        let base = m.base.lock().clone();
        r["id"] = json!(2 + m.more_repos.lock().iter().position(|x| *x == full).unwrap());
        r["name"] = json!(n);
        r["full_name"] = json!(full);
        r["clone_url"] = json!(format!("{base}/git/{full}.git"));
        r["html_url"] = json!(format!("{base}/{full}"));
    }
    r["permissions"] = json!({ "admin": false, "push": !m.read_only.load(Ordering::SeqCst), "pull": true });
    r["private"] = json!(m.private.load(Ordering::SeqCst));
    Json(r)
}

/// A person's token on a request, if GitHub still takes it.
fn person(m: &Mock, headers: &axum::http::HeaderMap) -> bool {
    let t = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    t.is_some_and(|t| m.user_tokens.lock().contains(t))
}

fn issue_pair(m: &Mock) -> Json<Value> {
    let n = m.issued.fetch_add(1, Ordering::SeqCst) + 1;
    let (access, refresh) = (format!("ghu_{n}"), format!("ghr_{n}"));
    m.user_tokens.lock().insert(access.clone());
    m.refresh_tokens.lock().insert(refresh.clone());
    Json(json!({ "access_token": access, "expires_in": 28800, "refresh_token": refresh, "refresh_token_expires_in": 15897600, "token_type": "bearer", "scope": "" }))
}

/// `POST {web}/login/oauth/access_token`: GitHub answers 200 with `error` for a bad grant.
async fn oauth_token(State(m): S, Json(b): Json<Value>) -> Json<Value> {
    assert_eq!((b["client_id"].as_str(), b["client_secret"].as_str()), (Some("Iv1.client"), Some("client-secret")), "{b}");
    if b["grant_type"] == "refresh_token" {
        let r = b["refresh_token"].as_str().unwrap_or_default();
        if m.refuse_refresh.load(Ordering::SeqCst) || !m.refresh_tokens.lock().remove(r) {
            return Json(json!({ "error": "bad_refresh_token", "error_description": "The refresh token passed is incorrect or expired." }));
        }
        return issue_pair(&m);
    }
    assert_eq!(b["redirect_uri"], "https://api.roll.sh/v1/code/github/callback");
    if b["code"] != "good" {
        return Json(json!({ "error": "bad_verification_code" }));
    }
    issue_pair(&m)
}

async fn me_user(State(m): S, headers: axum::http::HeaderMap) -> Response {
    if !person(&m, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" }))).into_response();
    }
    Json(json!({ "login": "ada-gh", "id": 42, "avatar_url": "https://avatars.example/42" })).into_response()
}

async fn me_installations(State(m): S, headers: axum::http::HeaderMap) -> Response {
    if !person(&m, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" }))).into_response();
    }
    if m.no_installs.load(Ordering::SeqCst) {
        return Json(json!({ "total_count": 0, "installations": [] })).into_response();
    }
    let mut list = vec![installation_json(INSTALLATION).unwrap()];
    if m.personal_install.load(Ordering::SeqCst) {
        list.push(installation_json(PERSONAL).unwrap());
    }
    Json(json!({ "total_count": list.len(), "installations": list })).into_response()
}

async fn me_installation_repos(State(m): S, Path(id): Path<u64>, headers: axum::http::HeaderMap) -> Response {
    if !person(&m, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" }))).into_response();
    }
    assert_eq!(id, INSTALLATION);
    let mut app = repo_json(&m);
    app["pushed_at"] = json!("2026-11-30T10:00:00Z");
    app["permissions"] = json!({ "push": !m.read_only.load(Ordering::SeqCst), "pull": true });
    let old = json!({ "id": 2, "name": "old", "full_name": "acme/old", "private": true, "default_branch": "trunk", "pushed_at": "2024-01-01T00:00:00Z", "permissions": { "push": false, "pull": true } });
    Json(json!({ "total_count": 2, "repositories": [old, app] })).into_response()
}

async fn revoke_user_token(State(m): S, headers: axum::http::HeaderMap, Json(b): Json<Value>) -> StatusCode {
    use base64::Engine;
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("Iv1.client:client-secret"));
    assert_eq!(headers.get("authorization").and_then(|v| v.to_str().ok()), Some(basic.as_str()));
    let t = b["access_token"].as_str().unwrap_or_default().to_string();
    m.user_tokens.lock().remove(&t);
    m.revoked.lock().push(t);
    StatusCode::NO_CONTENT
}

async fn branch(Path((_o, _r, b)): Path<(String, String, String)>) -> Json<Value> {
    Json(json!({ "name": b, "commit": { "sha": "0".repeat(40) }, "protected": false }))
}

async fn issues(State(m): S) -> Json<Value> {
    Json(Value::Array(m.issues.lock().clone()))
}

async fn create_issue(State(m): S, Path((o, r)): Path<(String, String)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/issues"), b.clone());
    let n = 100 + m.next_id.fetch_add(1, Ordering::SeqCst);
    // Made by roll's App: its bot, whose association GitHub says is NONE.
    let mut made = issue_json(n, b["title"].as_str().unwrap_or(""), "open", &[]);
    made["user"] = json!({ "login": "roll-test[bot]", "id": 99, "type": "Bot" });
    made["author_association"] = json!("NONE");
    m.issues.lock().push(made.clone());
    Json(made)
}

async fn issue(State(m): S, Path((_o, _r, n)): Path<(String, String, u64)>) -> Response {
    match m.issues.lock().iter().find(|i| i["number"] == n) {
        Some(i) => Json(i.clone()).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "message": "Not Found" }))).into_response(),
    }
}

async fn patch_issue(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "PATCH", format!("/repos/{o}/{r}/issues/{n}"), b.clone());
    let mut issues = m.issues.lock();
    let i = issues.iter_mut().find(|i| i["number"] == n).unwrap();
    if let Some(s) = b.get("state") {
        i["state"] = s.clone();
    }
    Json(i.clone())
}

async fn comment(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/issues/{n}/comments"), b.clone());
    Json(json!({ "id": 1, "body": b["body"] }))
}

async fn list_comments(State(m): S, Path((o, r, n)): Path<(String, String, u64)>) -> Json<Value> {
    let path = format!("/repos/{o}/{r}/issues/{n}/comments");
    let made: Vec<Value> = m.calls.lock().iter().filter(|(meth, p, _)| meth == "POST" && *p == path).map(|(_, _, b)| json!({ "id": 1, "body": b["body"], "user": { "login": "roll[bot]", "type": "Bot" } })).collect();
    Json(json!(made))
}

async fn edit_comment(State(m): S, Path((o, r, id)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "PATCH", format!("/repos/{o}/{r}/issues/comments/{id}"), b.clone());
    Json(json!({ "id": id, "body": b["body"] }))
}

async fn create_deployment(State(m): S, Path((o, r)): Path<(String, String)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/deployments"), b.clone());
    Json(json!({ "id": 900 + m.next_id.fetch_add(1, Ordering::SeqCst) }))
}

async fn deployment_status(State(m): S, Path((o, r, id)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/deployments/{id}/statuses"), b.clone());
    Json(json!({ "id": 1, "state": b["state"] }))
}

async fn pulls(State(m): S, axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>) -> Response {
    if m.no_pulls.load(Ordering::SeqCst) {
        return (StatusCode::FORBIDDEN, Json(json!({ "message": "Resource not accessible by integration" }))).into_response();
    }
    let per = m.pulls_a_page.load(Ordering::SeqCst);
    let answer = if per > 0 && q.contains_key("page") {
        let mut all: Vec<Value> = m.pulls.lock().values().cloned().collect();
        all.sort_by_key(|p| p["number"].as_u64());
        let q = HashMap::from([("page".to_string(), q["page"].clone()), ("per_page".to_string(), per.to_string())]);
        listing(&m, "/repos/acme/app/pulls", &q, all, None)
    } else {
        pulls_now(&m, &q).into_response()
    };
    m.pull_lists.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(m.slow_pulls.load(Ordering::SeqCst))).await;
    answer
}

fn pulls_now(m: &Mock, q: &HashMap<String, String>) -> Json<Value> {
    // `head=owner:branch` narrows it to that branch's pull request, as GitHub does.
    let head = q.get("head").and_then(|h| h.split_once(':')).map(|(_, b)| b.to_string());
    Json(Value::Array(m.pulls.lock().values().filter(|p| p["state"] == "open" && head.as_ref().is_none_or(|h| p["head"]["ref"] == h.as_str())).cloned().collect()))
}

async fn create_pull(State(m): S, Path((o, r)): Path<(String, String)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/pulls"), b.clone());
    let n = 50 + m.pulls.lock().len() as u64;
    let pr = json!({
        "number": n, "title": b["title"], "body": b["body"], "state": "open", "draft": b["draft"], "html_url": format!("https://github.com/{o}/{r}/pull/{n}"),
        "user": { "login": "roll-test[bot]", "id": 1 }, "head": { "ref": b["head"], "sha": "0".repeat(40), "repo": repo_json(&m) }, "base": { "ref": b["base"], "sha": "0".repeat(40), "repo": repo_json(&m) },
    });
    m.pulls.lock().insert(n, pr.clone());
    Json(pr)
}

async fn add_labels(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/issues/{n}/labels"), b.clone());
    Json(Value::Array(b["labels"].as_array().cloned().unwrap_or_default().into_iter().map(|l| json!({ "name": l })).collect()))
}

async fn remove_label(State(m): S, Path((o, r, n, l)): Path<(String, String, u64, String)>) -> Response {
    record(&m, "DELETE", format!("/repos/{o}/{r}/issues/{n}/labels/{l}"), Value::Null);
    // GitHub's answer for a label the issue doesn't have.
    if l == "absent" { (StatusCode::NOT_FOUND, Json(json!({ "message": "Label does not exist" }))).into_response() } else { Json(json!([])).into_response() }
}

async fn create_status(State(m): S, Path((o, r, sha)): Path<(String, String, String)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/statuses/{sha}"), b.clone());
    Json(json!({ "id": 1, "state": b["state"], "context": b["context"] }))
}

async fn pull(State(m): S, Path((_o, _r, n)): Path<(String, String, u64)>) -> Response {
    match m.pulls.lock().get(&n) {
        Some(p) => Json(p.clone()).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "message": "Not Found" }))).into_response(),
    }
}

async fn patch_pull(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "PATCH", format!("/repos/{o}/{r}/pulls/{n}"), b.clone());
    let mut pulls = m.pulls.lock();
    let p = pulls.get_mut(&n).unwrap();
    if let Some(s) = b.get("state") {
        p["state"] = s.clone();
    }
    Json(p.clone())
}

async fn create_check(State(m): S, Path((o, r)): Path<(String, String)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/check-runs"), b.clone());
    let id = m.check_runs.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({ "id": id, "name": b["name"], "head_sha": b["head_sha"], "status": b["status"] }))
}

async fn update_check(State(m): S, Path((o, r, id)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "PATCH", format!("/repos/{o}/{r}/check-runs/{id}"), b.clone());
    Json(json!({ "id": id, "name": "x", "head_sha": "0".repeat(40), "status": b["status"] }))
}

async fn create_review(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Response {
    record(&m, "POST", format!("/repos/{o}/{r}/pulls/{n}/reviews"), b.clone());
    if m.reject_verdicts.load(Ordering::SeqCst) && b["event"] != "COMMENT" {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "message": "Can not approve your own pull request" }))).into_response();
    }
    let id = 9_000 + m.next_id.fetch_add(1, Ordering::SeqCst);
    let comments: Vec<Value> = b["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let cid = 70_000 + m.next_id.fetch_add(1, Ordering::SeqCst);
            json!({ "id": cid, "pull_request_review_id": id, "path": c["path"], "line": c["line"], "side": c["side"], "body": c["body"], "user": { "login": "roll-test[bot]", "type": "Bot" } })
        })
        .collect();
    m.review_comments.lock().insert(id, comments);
    Json(json!({ "id": id, "state": b["event"], "body": b["body"], "html_url": format!("https://github.com/{o}/{r}/pull/{n}#pullrequestreview-{id}"), "user": { "login": "roll-test[bot]", "type": "Bot" } })).into_response()
}

async fn review_comments(State(m): S, Path((_o, _r, _n, id)): Path<(String, String, u64, u64)>) -> Json<Value> {
    Json(Value::Array(m.review_comments.lock().get(&id).cloned().unwrap_or_default()))
}

async fn create_pr_comment(State(m): S, Path((o, r, n)): Path<(String, String, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/pulls/{n}/comments"), b.clone());
    let id = 80_000 + m.next_id.fetch_add(1, Ordering::SeqCst);
    m.thread_roots.lock().push(id);
    Json(json!({ "id": id, "path": b["path"], "line": b["line"], "body": b["body"], "user": { "login": "roll-test[bot]", "type": "Bot" } }))
}

/// GitHub's GraphQL API: review threads (node `PRRT_<root comment id>`) and resolving them, and
/// check runs, recorded as the REST calls they stand for (repository `R_<owner>/<repo>`, run
/// `CR_<owner>/<repo>/<id>`).
async fn graphql(State(m): S, Json(b): Json<Value>) -> Json<Value> {
    let q = b["query"].as_str().unwrap_or("").to_string();
    if q.contains("{ repository(owner: $owner, name: $repo) { id } }") {
        let (o, r) = (b["variables"]["owner"].as_str().unwrap(), b["variables"]["repo"].as_str().unwrap());
        return Json(json!({ "data": { "repository": { "id": format!("R_{o}/{r}") } } }));
    }
    if q.contains("fragment F on Repository") {
        let mut data = serde_json::Map::new();
        for i in 0..b["variables"].as_object().unwrap().len() / 2 {
            assert!(q.contains(&format!("r{i}: repository(owner: $o{i}, name: $n{i})")), "{q}");
            let name = format!("{}/{}", b["variables"][format!("o{i}")].as_str().unwrap(), b["variables"][format!("n{i}")].as_str().unwrap());
            let entries: Vec<Value> = m.workflows.lock().iter().map(|(p, t)| json!({ "path": p, "object": { "text": t, "isTruncated": false } })).collect();
            let pulls: Vec<Value> = m.pulls.lock().values().filter(|p| p["head"]["ref"] == "roll/github-actions").map(|p| json!({ "number": p["number"], "url": p["html_url"], "isCrossRepository": false })).collect();
            data.insert(format!("r{i}"), json!({
                "id": format!("R_{name}"), "nameWithOwner": name, "isPrivate": m.private.load(Ordering::SeqCst),
                "defaultBranchRef": { "name": "main", "target": { "oid": "1".repeat(40) } },
                "ref": m.rolls_branch.load(Ordering::SeqCst).then(|| json!({ "id": "REF_1" })),
                "pullRequests": { "nodes": pulls }, "object": { "entries": entries },
            }));
        }
        return Json(json!({ "data": data }));
    }
    for what in ["createRef", "updateRef", "createCommitOnBranch"] {
        if q.contains(&format!("{what}(input")) {
            record(&m, "GRAPHQL", what.into(), b["variables"].clone());
            m.rolls_branch.store(true, Ordering::SeqCst);
            if what == "createCommitOnBranch" && m.refuse_commits.load(Ordering::SeqCst) {
                return Json(json!({ "data": null, "errors": [{ "message": "refusing to allow a GitHub App to update workflow" }] }));
            }
            return Json(json!({ "data": { what: {} } }));
        }
    }
    if q.contains("CheckRun(") {
        m.check_requests.fetch_add(1, Ordering::SeqCst);
        let rest = |v: &Value| {
            let mut out = serde_json::Map::new();
            for (theirs, ours) in [("name", "name"), ("headSha", "head_sha"), ("detailsUrl", "details_url"), ("externalId", "external_id"), ("startedAt", "started_at"), ("completedAt", "completed_at"), ("output", "output")] {
                if let Some(x) = v.get(theirs) {
                    out.insert(ours.into(), x.clone());
                }
            }
            for k in ["status", "conclusion"] {
                if let Some(x) = v[k].as_str() {
                    assert_eq!(x, x.to_uppercase(), "GraphQL's enums are in capitals");
                    out.insert(k.into(), x.to_lowercase().into());
                }
            }
            Value::Object(out)
        };
        let mut data = serde_json::Map::new();
        for i in 0..b["variables"].as_object().unwrap().len() {
            let (at, v) = (format!("r{i}"), &b["variables"][format!("r{i}")]);
            let repo = v["repositoryId"].as_str().unwrap().strip_prefix("R_").unwrap();
            let id = match v["checkRunId"].as_str() {
                Some(node) => {
                    assert!(q.contains(&format!("{at}: updateCheckRun(input: ${at})")), "{q}");
                    let id: u64 = node.rsplit('/').next().unwrap().parse().unwrap();
                    record(&m, "PATCH", format!("/repos/{repo}/check-runs/{id}"), rest(v));
                    id
                }
                None => {
                    assert!(q.contains(&format!("{at}: createCheckRun(input: ${at})")), "{q}");
                    record(&m, "POST", format!("/repos/{repo}/check-runs"), rest(v));
                    m.check_runs.fetch_add(1, Ordering::SeqCst) + 1
                }
            };
            data.insert(at, json!({ "checkRun": { "id": format!("CR_{repo}/{id}") } }));
        }
        return Json(json!({ "data": data }));
    }
    if q.contains("reviewThreads") {
        let mut roots = m.thread_roots.lock().clone();
        roots.extend(m.review_comments.lock().values().flatten().filter_map(|c| c["id"].as_u64()));
        record(&m, "GRAPHQL", "reviewThreads".into(), b["variables"].clone());
        let nodes: Vec<Value> = roots.iter().map(|r| json!({ "id": format!("PRRT_{r}"), "comments": { "nodes": [{ "databaseId": r }] } })).collect();
        return Json(json!({ "data": { "repository": { "pullRequest": { "reviewThreads": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes } } } } }));
    }
    let resolve = !q.contains("unresolveReviewThread");
    let id = b["variables"]["id"].clone();
    record(&m, "GRAPHQL", if resolve { "resolve".into() } else { "unresolve".into() }, id.clone());
    let field = if resolve { "resolveReviewThread" } else { "unresolveReviewThread" };
    Json(json!({ "data": { field: { "thread": { "id": id, "isResolved": resolve } } } }))
}

async fn reply_pr_comment(State(m): S, Path((o, r, n, cid)): Path<(String, String, u64, u64)>, Json(b): Json<Value>) -> Json<Value> {
    record(&m, "POST", format!("/repos/{o}/{r}/pulls/{n}/comments/{cid}/replies"), b.clone());
    let id = 90_000 + m.next_id.fetch_add(1, Ordering::SeqCst);
    Json(json!({ "id": id, "in_reply_to_id": cid, "body": b["body"], "user": { "login": "roll-test[bot]", "type": "Bot" } }))
}

async fn permission(State(m): S, Path((o, r, user)): Path<(String, String, String)>) -> Response {
    let p = m.repo_perms.lock().get(&(format!("{o}/{r}"), user.clone())).cloned();
    match p.or_else(|| m.perms.lock().get(&user).cloned()) {
        Some(p) => Json(json!({ "permission": p, "user": { "login": user } })).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({ "message": "Not Found" }))).into_response(),
    }
}

async fn hook_log(State(m): S) -> Json<Value> {
    Json(Value::Array(m.hook_log.lock().clone()))
}

async fn redeliver(State(m): S, Path(id): Path<u64>) -> StatusCode {
    m.redeliveries.lock().push(id);
    StatusCode::ACCEPTED
}

// ── what pickers list ──

type ListQuery = axum::extract::Query<HashMap<String, String>>;

/// A list as GitHub pages it (`per_page`, `page`, a `Link` to the next), or its rate limit.
fn listing(m: &Mock, path: &str, q: &HashMap<String, String>, all: Vec<Value>, key: Option<&str>) -> Response {
    let per: usize = q.get("per_page").and_then(|p| p.parse().ok()).unwrap_or(30);
    let page: usize = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    m.reads.lock().push(format!("{path}?page={page}"));
    if m.rate_limited.load(Ordering::SeqCst) {
        let mut res = (StatusCode::FORBIDDEN, Json(json!({ "message": "API rate limit exceeded for installation ID 7." }))).into_response();
        res.headers_mut().insert("x-ratelimit-remaining", "0".parse().unwrap());
        res.headers_mut().insert("x-ratelimit-reset", (chrono::Utc::now().timestamp() + 60).to_string().parse().unwrap());
        return res;
    }
    let chunk: Vec<Value> = all.iter().skip((page - 1) * per).take(per).cloned().collect();
    let body = match key {
        None => Value::Array(chunk),
        Some(k) => json!({ "total_count": all.len(), k: chunk }),
    };
    let mut res = Json(body).into_response();
    if page * per < all.len() {
        let next = format!("<{}/api{path}?per_page={per}&page={}>; rel=\"next\"", m.base.lock(), page + 1);
        res.headers_mut().insert("link", next.parse().unwrap());
    }
    res
}

async fn list_branches(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let b = |name: &str, protected: bool| json!({ "name": name, "commit": { "sha": "0".repeat(40) }, "protected": protected });
    listing(&m, &format!("/repos/{o}/{r}/branches"), &q, vec![b("main", true), b("feature", false), b("release/1.0", true)], None)
}

fn seed_labels(m: &Mock) -> Vec<Value> {
    let mut all = vec![
        json!({ "id": 1, "name": "bug", "color": "d73a4a", "description": "Something isn't working" }),
        json!({ "id": 2, "name": "docs", "color": "0075ca", "description": null }),
        json!({ "id": 3, "name": "P1", "color": "b60205" }),
    ];
    all.extend(m.made_labels.lock().iter().cloned());
    all
}

async fn list_labels(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    listing(&m, &format!("/repos/{o}/{r}/labels"), &q, seed_labels(&m), None)
}

async fn create_label(State(m): S, Path((o, r)): Path<(String, String)>, Json(b): Json<Value>) -> Response {
    record(&m, "POST", format!("/repos/{o}/{r}/labels"), b.clone());
    if seed_labels(&m).iter().any(|l| l["name"] == b["name"]) {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "message": "Validation Failed", "errors": [{ "code": "already_exists" }] }))).into_response();
    }
    let l = json!({ "id": 100, "name": b["name"], "color": b["color"].as_str().unwrap_or("ededed"), "description": null });
    m.made_labels.lock().push(l.clone());
    (StatusCode::CREATED, Json(l)).into_response()
}

async fn list_assignees(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let people = vec![
        json!({ "login": "ada", "id": 1, "type": "User", "avatar_url": "https://avatars.githubusercontent.com/u/1" }),
        json!({ "login": "octo-bot", "id": 2, "type": "Bot", "avatar_url": "http://insecure.example/x.png" }),
    ];
    listing(&m, &format!("/repos/{o}/{r}/assignees"), &q, people, None)
}

async fn list_collaborators(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let people = vec![json!({ "login": "ada", "id": 1, "type": "User" }), json!({ "login": "grace", "id": 3, "type": "User" })];
    listing(&m, &format!("/repos/{o}/{r}/collaborators"), &q, people, None)
}

async fn list_teams(State(m): S, Path(org): Path<String>, axum::extract::Query(q): ListQuery) -> Response {
    if m.teams_forbidden.load(Ordering::SeqCst) {
        return (StatusCode::FORBIDDEN, Json(json!({ "message": "Resource not accessible by integration" }))).into_response();
    }
    let teams = vec![json!({ "id": 1, "slug": "core", "name": "Core" }), json!({ "id": 2, "slug": "web", "name": "Web platform" })];
    listing(&m, &format!("/orgs/{org}/teams"), &q, teams, None)
}

async fn list_milestones(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let all = vec![
        json!({ "number": 1, "title": "v1.0", "state": "open", "due_on": "2026-12-01T08:00:00Z", "open_issues": 3 }),
        json!({ "number": 2, "title": "Later", "state": "open", "due_on": null, "open_issues": 4 }),
    ];
    listing(&m, &format!("/repos/{o}/{r}/milestones"), &q, all, None)
}

async fn list_workflows(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let all = vec![
        json!({ "id": 11, "name": "CI", "path": ".github/workflows/ci.yml", "state": "active" }),
        json!({ "id": 12, "name": "Nightly", "path": ".github/workflows/nightly.yml", "state": "disabled_manually" }),
    ];
    listing(&m, &format!("/repos/{o}/{r}/actions/workflows"), &q, all, Some("workflows"))
}

async fn list_environments(State(m): S, Path((o, r)): Path<(String, String)>, axum::extract::Query(q): ListQuery) -> Response {
    let all = vec![json!({ "id": 1, "name": "production" }), json!({ "id": 2, "name": "staging" })];
    listing(&m, &format!("/repos/{o}/{r}/environments"), &q, all, Some("environments"))
}

async fn count_pushes(State(m): S, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if m.down.load(Ordering::SeqCst) && req.uri().path().starts_with("/api/") {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "message": "unicorn" }))).into_response();
    }
    if m.fail_fetches.load(Ordering::SeqCst) && req.uri().path().ends_with("/git-upload-pack") {
        return (StatusCode::SERVICE_UNAVAILABLE, "unicorn\n").into_response();
    }
    if req.uri().path().ends_with("/git-receive-pack") {
        if m.fail_pushes.load(Ordering::SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE, "unicorn\n").into_response();
        }
        m.receive_packs.fetch_add(1, Ordering::SeqCst);
    }
    let stuck = m.stuck.lock().clone();
    let req = match stuck {
        Some(sha) if req.uri().path().ends_with("/git-upload-pack") => {
            let (parts, body) = req.into_parts();
            let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            if String::from_utf8_lossy(&body).contains(&format!("want {sha}")) {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            axum::extract::Request::from_parts(parts, axum::body::Body::from(body))
        }
        _ => req,
    };
    let late = if req.uri().path().ends_with("/git-upload-pack") { m.slow_refs.swap(0, Ordering::SeqCst) } else { 0 };
    let answer = next.run(req).await;
    tokio::time::sleep(Duration::from_millis(late)).await;
    answer
}

/// The mock GitHub: REST under `/api`, git (a second roll code) under `/git`.
struct GitHub {
    base: String,
    mock: Arc<Mock>,
    gh: App,
}

async fn github_mock() -> GitHub {
    let mock = Arc::new(Mock::default());
    let gh = app(None);
    gh.repo("acme", "app").await;
    let rest = Router::new()
        .route("/app/installations", get(installations))
        .route("/app/hook/deliveries", get(hook_log))
        .route("/app/hook/deliveries/{id}/attempts", post(redeliver))
        .route("/app/installations/{id}/access_tokens", post(token))
        .route("/app/installations/{id}", get(app_installation))
        .route("/user/memberships/orgs/{org}", get(me_membership))
        .route("/installation/repositories", get(installation_repos))
        .route("/repos/{o}/{r}", get(repo))
        .route("/repos/{o}/{r}/branches/{b}", get(branch))
        .route("/repos/{o}/{r}/branches", get(list_branches))
        .route("/repos/{o}/{r}/labels", get(list_labels).post(create_label))
        .route("/repos/{o}/{r}/assignees", get(list_assignees))
        .route("/repos/{o}/{r}/collaborators", get(list_collaborators))
        .route("/repos/{o}/{r}/milestones", get(list_milestones))
        .route("/repos/{o}/{r}/actions/workflows", get(list_workflows))
        .route("/repos/{o}/{r}/environments", get(list_environments))
        .route("/orgs/{org}/teams", get(list_teams))
        .route("/repos/{o}/{r}/issues", get(issues).post(create_issue))
        .route("/repos/{o}/{r}/issues/{n}", get(issue).patch(patch_issue))
        .route("/repos/{o}/{r}/issues/{n}/comments", get(list_comments).post(comment))
        .route("/repos/{o}/{r}/issues/comments/{id}", axum::routing::patch(edit_comment))
        .route("/repos/{o}/{r}/deployments", post(create_deployment))
        .route("/repos/{o}/{r}/deployments/{id}/statuses", post(deployment_status))
        .route("/repos/{o}/{r}/issues/{n}/labels", post(add_labels))
        .route("/repos/{o}/{r}/issues/{n}/labels/{l}", axum::routing::delete(remove_label))
        .route("/repos/{o}/{r}/statuses/{sha}", post(create_status))
        .route("/repos/{o}/{r}/pulls", get(pulls).post(create_pull))
        .route("/repos/{o}/{r}/pulls/{n}", get(pull).patch(patch_pull))
        .route("/repos/{o}/{r}/pulls/{n}/reviews", post(create_review))
        .route("/repos/{o}/{r}/pulls/{n}/reviews/{id}/comments", get(review_comments))
        .route("/repos/{o}/{r}/pulls/{n}/comments", post(create_pr_comment))
        .route("/repos/{o}/{r}/pulls/{n}/comments/{cid}/replies", post(reply_pr_comment))
        .route("/repos/{o}/{r}/collaborators/{u}/permission", get(permission))
        .route("/repos/{o}/{r}/check-runs", post(create_check))
        .route("/repos/{o}/{r}/check-runs/{id}", axum::routing::patch(update_check))
        .route("/graphql", post(graphql))
        .route("/user", get(me_user))
        .route("/user/installations", get(me_installations))
        .route("/user/installations/{id}/repositories", get(me_installation_repos))
        .route("/applications/{client}/token", axum::routing::delete(revoke_user_token))
        .with_state(mock.clone());
    let oauth = Router::new().route("/git/login/oauth/access_token", post(oauth_token)).with_state(mock.clone());
    let router = Router::new()
        .nest("/api", rest)
        .merge(oauth)
        .merge(gh.router.clone())
        .layer(axum::middleware::from_fn_with_state(mock.clone(), count_pushes));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    *mock.base.lock() = base.clone();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    GitHub { base, mock, gh }
}

/// Time enough for a delivery to be done before it's answered, on a slow machine too: the largest here, a push of 1,100 commits, takes
/// 8 to 20 seconds on four processors, and over 30 beside other tests.
const PATIENT: Duration = Duration::from_secs(120);

/// One App key for every test in the file (generating an RSA-2048 key per test was slow).
fn test_key() -> String {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(|| rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string()).clone()
}

fn enable(a: &App, g: &GitHub, mirror: MirrorConfig) {
    enable_with(a, g, Options { mirror, ..Default::default() });
}

fn enable_with(a: &App, g: &GitHub, opts: Options) {
    let mut config = AppConfig::new(1, test_key(), SECRET, "roll-test");
    config.api_base = format!("{}/api", g.base);
    config.web_base = format!("{}/git", g.base);
    let client = ClientOptions { max_retries: 1, timeout: Duration::from_secs(10), ..Default::default() };
    github::enable(&a.code, config, Options { client, webhook_budget: PATIENT, ..opts }).unwrap();
}

fn fast_mirror() -> MirrorConfig {
    MirrorConfig {
        debounce: Duration::from_millis(100),
        max_delay: Duration::from_millis(400),
        backoff_initial: Duration::from_millis(50),
        backoff_max: Duration::from_secs(1),
    }
}

/// A preview backend that records visual reviews accepted through it.
#[derive(Default)]
struct Accepted(Mutex<Vec<(String, String, String)>>);

#[async_trait::async_trait]
impl code_control::PreviewBackend for Accepted {
    async fn create(&self, _: &code_control::model::RepoRow, _: &code_control::model::Change, _: &std::path::Path) -> anyhow::Result<code_control::model::Preview> {
        anyhow::bail!("not in this test")
    }
    async fn delete(&self, _: &code_control::model::RepoRow, _: &code_control::model::Change) -> anyhow::Result<()> {
        Ok(())
    }
    async fn accept_visual(&self, change: &code_control::model::Change, by: &str, head: &str) -> anyhow::Result<()> {
        self.0.lock().push((change.id.clone(), by.to_string(), head.to_string()));
        Ok(())
    }
    async fn act(&self, change: &code_control::model::Change, action: code_control::ext::PreviewAction, by: &str, asker: &dyn code_control::ext::Commenter) -> anyhow::Result<String> {
        // A command that reaches another repo asks roll code about whoever wrote it there.
        let said = match &action {
            code_control::ext::PreviewAction::With { repo, .. } => format!("with {repo}: can_push={}", asker.can_push(repo).await),
            _ => format!("{action:?}"),
        };
        self.0.lock().push((change.id.clone(), by.to_string(), said));
        Ok(format!("Done: {action:?}."))
    }
}

async fn hook(a: &App, event: &str, delivery: &str, body: &Value, secret: &str) -> StatusCode {
    let body = body.to_string();
    let sig = code_github::webhook::sign(secret.as_bytes(), body.as_bytes());
    let req = axum::http::Request::post("/v1/code/github/webhook")
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", sig)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body))
        .unwrap();
    use tower::ServiceExt;
    a.router.clone().oneshot(req).await.unwrap().status()
}

async fn until<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..300 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The import brought its PRs in: there are changes, and each has its PR number (a PR's change
/// is created first and linked to its PR right after, so the list can show it in between).
async fn imported(a: &App) -> bool {
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let changes = changes.as_array().unwrap();
    !changes.is_empty() && changes.iter().all(|c| !c["github_pr"].is_null())
}

fn issue_json(n: u64, title: &str, state: &str, labels: &[&str]) -> Value {
    json!({
        "number": n, "title": title, "body": format!("body of {n}"), "state": state,
        "labels": labels.iter().map(|l| json!({ "name": l })).collect::<Vec<_>>(),
        "html_url": format!("https://github.com/acme/app/issues/{n}"), "user": { "login": "octo", "id": 9 },
    })
}

fn pr_json(m: &Mock, n: u64, branch: &str, sha: &str, base_sha: &str) -> Value {
    json!({
        "number": n, "title": format!("PR {n}: {branch}"), "body": "please land", "state": "open", "draft": false,
        "html_url": format!("https://github.com/acme/app/pull/{n}"), "user": { "login": "octo", "id": 9 },
        "head": { "ref": branch, "sha": sha, "repo": repo_json(m) },
        "base": { "ref": "main", "sha": base_sha, "repo": repo_json(m) },
    })
}

/// Real history on the mock GitHub: merges, an exec bit, a tag, and a `feature` branch.
fn seed(home: &std::path::Path, url: &str) -> std::path::PathBuf {
    let w = home.join("seed");
    std::fs::create_dir_all(&w).unwrap();
    git(home, &w, &["init", "-q"]);
    write(&w, "README.md", "# app\n");
    write(&w, "src/main.rs", "fn main() {}\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "initial"]);
    git(home, &w, &["checkout", "-qb", "side"]);
    write(&w, "side.txt", "side\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "side work"]);
    git(home, &w, &["checkout", "-q", "main"]);
    write(&w, "run.sh", "#!/bin/sh\necho hi\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["update-index", "--chmod=+x", "run.sh"]);
    git(home, &w, &["commit", "-qm", "script"]);
    git(home, &w, &["merge", "-q", "--no-ff", "side", "-m", "merge side"]);
    git(home, &w, &["tag", "-a", "v1", "-m", "release 1"]);
    git(home, &w, &["checkout", "-qb", "feature"]);
    write(&w, "feature.txt", "feature\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "add feature"]);
    git(home, &w, &["checkout", "-q", "main"]);
    git(home, &w, &["remote", "add", "origin", url]);
    git(home, &w, &["push", "-q", "origin", "main", "feature", "v1"]);
    w
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connect_import_webhooks_and_mirror() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    let feature_sha = git(home, &w, &["rev-parse", "feature"]).trim().to_string();
    g.mock.issues.lock().extend([issue_json(1, "Fix the flux capacitor", "open", &["bug", "P1"]), issue_json(2, "Old news", "closed", &[])]);
    let pr3 = pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha);
    g.mock.pulls.lock().insert(3, pr3);

    let a = app(None);
    enable(&a, &g, fast_mirror());
    let info = a.ok("GET", "/v1/code/github", None).await;
    assert_eq!(info["configured"], true);
    let inst = a.ok("GET", "/v1/code/github/installations", None).await;
    assert_eq!(inst[0]["repos"][0]["full_name"], "acme/app");
    assert!(inst[0]["repos"][0]["connected_repo"].is_null());

    // Connect: the history comes over git, byte-exact.
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let repo = a
        .ok(
            "POST",
            "/v1/code/repos",
            Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } })),
        )
        .await;
    assert_eq!(repo["source"], "github");
    assert_eq!(repo["github"]["owner"], "acme");
    let repo_id = repo["id"].as_str().unwrap().to_string();
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!(repo["head_git"], main_sha);
    for sha in git(home, &w, &["rev-list", "--all"]).lines() {
        let oid = code_store::Oid(code_git::ObjectId::from_hex(sha.as_bytes()).unwrap().0);
        let cs = a.code.store.changeset_of_git(&repo_id, &oid).unwrap().unwrap_or_else(|| panic!("{sha} imported"));
        assert_eq!(a.code.store.derive_git(&repo_id, &cs).unwrap().0.hex(), sha);
    }
    let refs = a.ok("GET", "/v1/code/repos/acme/app/refs", None).await;
    let names: Vec<&str> = refs.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"feature") && names.iter().any(|n| n.contains("v1")), "{names:?}");
    let inst = a.ok("GET", "/v1/code/github/installations", None).await;
    assert_eq!(inst[0]["repos"][0]["connected_repo"], "acme/app");

    // Open issues became work items, open PRs changes.
    until("issue import", || async { !a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().is_empty() }).await;
    until("PR import", || async { imported(&a).await }).await;
    let work = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    assert_eq!(work.as_array().unwrap().len(), 1, "closed issues aren't imported: {work}");
    // A preview note's issue (roll previews' note to work): opened on the mirror by roll's App.
    let row = a.code.find_repo("acme", "app").unwrap();
    let (n, url) = a.code.open_github_issue(&row, "Preview feedback: cut off", "the note", &["preview-feedback".to_string()]).await.unwrap().expect("a connected repo");
    // The repo's work item at once, by roll's own number, the team's words (roll's App opened it).
    let item = a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().iter().find(|w| w["title"] == "Preview feedback: cut off").cloned().expect("made a work item");
    assert_eq!(item["number"].as_u64(), Some(n), "{item}");
    assert_ne!(item["outside"], true, "{item}");
    assert!(url.starts_with("https://github.com/acme/app/issues/"), "{url}");
    assert!(g.mock.calls.lock().iter().any(|(m, p, b)| m == "POST" && p == "/repos/acme/app/issues" && b["labels"] == json!(["preview-feedback"]) && b["body"] == "the note"));
    assert_eq!(work[0]["source"], "github#1");
    assert_eq!(work[0]["priority"], 1);
    // Its author can't push (no association: anyone could have opened it), so MCP's lockdown withholds it.
    assert_eq!(work[0]["outside"], true);
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    assert_eq!(changes[0]["github_pr"], 3);
    assert_eq!(changes[0]["outside"], false, "a pull request from the repo itself");
    assert_eq!(changes[0]["branch"], "feature");
    let pr_change = changes[0]["id"].as_str().unwrap().to_string();

    // Webhooks: signature checked, deliveries idempotent.
    let mut by_owner = issue_json(4, "Add dark mode", "open", &["P0"]);
    by_owner["author_association"] = json!("OWNER");
    let opened = json!({ "action": "opened", "issue": by_owner, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "issues", "d-1", &opened, "wrong").await, StatusCode::UNAUTHORIZED);
    assert_eq!(hook(&a, "issues", "d-1", &opened, SECRET).await, StatusCode::OK);
    assert_eq!(hook(&a, "issues", "d-1", &opened, SECRET).await, StatusCode::OK);
    assert_eq!(hook(&a, "issues", "d-2", &opened, SECRET).await, StatusCode::OK);
    let work = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    let fours: Vec<&Value> = work.as_array().unwrap().iter().filter(|w| w["source"] == "github#4").collect();
    assert_eq!(fours.len(), 1, "{work}");
    assert_eq!((&fours[0]["priority"], &fours[0]["outside"]), (&json!(0), &json!(false)));
    // Closed on GitHub: done in roll, and nothing is said back.
    let mut closed_issue = issue_json(4, "Add dark mode", "closed", &[]);
    closed_issue["state_reason"] = json!("completed");
    let closed = json!({ "action": "closed", "issue": closed_issue, "repository": repo_json(&g.mock) });
    assert_eq!(hook(&a, "issues", "d-3", &closed, SECRET).await, StatusCode::OK);
    let w4 = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    assert_eq!(w4.as_array().unwrap().iter().find(|w| w["source"] == "github#4").unwrap()["state"], "done");

    // A new PR from a branch pushed to GitHub becomes a change.
    write(&w, "topic.txt", "topic\n");
    git(home, &w, &["checkout", "-qb", "topic"]);
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "topic work"]);
    git(home, &w, &["push", "-q", "origin", "topic"]);
    let topic_sha = git(home, &w, &["rev-parse", "topic"]).trim().to_string();
    git(home, &w, &["checkout", "-q", "main"]);
    let pr5 = pr_json(&g.mock, 5, "topic", &topic_sha, &main_sha);
    g.mock.pulls.lock().insert(5, pr5.clone());
    let ev = json!({ "action": "opened", "number": 5, "pull_request": pr5, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "pull_request", "d-4", &ev, SECRET).await, StatusCode::OK);
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["github_pr"] == 5).unwrap().clone();
    let c5_git = a.code.store.derive_git(&repo_id, &a.code.store.resolve(&repo_id, c5["head"].as_str().unwrap()).unwrap().unwrap()).unwrap().0;
    assert_eq!(c5_git.hex(), topic_sha);
    // A label on the pull request is the change's (roll previews reads `no-preview`, `preview`).
    let mut labelled = pr5.clone();
    labelled["labels"] = json!([{ "name": "no-preview" }]);
    let ev = json!({ "action": "labeled", "number": 5, "pull_request": labelled, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "pull_request", "d-4l", &ev, SECRET).await, StatusCode::OK);
    let c5_now = a.ok("GET", &format!("/v1/code/changes/{}", c5["id"].as_str().unwrap()), None).await;
    assert_eq!(c5_now["labels"], json!(["no-preview"]));

    // Checks on a PR's change become check runs.
    let c5_id = c5["id"].as_str().unwrap();
    a.ok("POST", &format!("/v1/code/changes/{c5_id}/checks"), Some(json!({ "name": "test", "status": "running" }))).await;
    until("check run", || async { g.mock.calls.lock().iter().any(|(m, p, _)| m == "POST" && p.ends_with("/check-runs")) }).await;
    a.ok("POST", &format!("/v1/code/changes/{c5_id}/checks"), Some(json!({ "name": "test", "status": "success", "summary": "42 passed" }))).await;
    until("check run update", || async {
        g.mock.calls.lock().iter().any(|(m, p, b)| m == "PATCH" && p.ends_with("/check-runs/1") && b["conclusion"] == "success")
    })
    .await;

    // A preview environment on a PR's change (roll previews): one comment, edited in place as
    // the preview changes; a `roll/preview` status on the head; a deployment that goes inactive
    // when the preview is removed.
    let env = |state: &str| code_control::model::Preview {
        state: code_control::model::PreviewState::Running,
        url: Some("http://web-pr5-shop.preview.test".into()),
        postgres: None,
        redis: None,
        error: None,
        created_at: 1,
        environment: Some(code_control::model::PreviewEnvironment {
            id: "pv_test".into(),
            slug: "pr5-shop".into(),
            state: state.into(),
            services: vec![code_control::model::PreviewServiceLink { name: "web".into(), url: "http://web-pr5-shop.preview.test".into(), state: "sleeping".into() }],
            open: false,
            page: None,
            resources: Vec::new(),
            sleeping_usd_month: 0.01,
            active_usd_hour: 0.002,
            dashboard_url: None,
            github: Default::default(),
            head: None,
            schema_changes: None,
            schema_risks: Vec::new(),
            schema_overlaps: Vec::new(),
            release_ms: None,
            release_locks: Vec::new(),
            release_before_ms: None,
            main_on_change: None,
            release_checks: None,
            rehearsal: None,
            screenshot_url: None,
            expires_at: None,
            with: Vec::new(),
            earlier: Vec::new(),
            browser_checks: Vec::new(),
            browser_checks_rule: None,
            browser_checks_read: false,
            open_notes: None,
            visual_change: None,
            page_speed: None,
            page_health: None,
            page_a11y: None,
            page_links: None,
            slower_routes: None,
            new_errors: None,
            replay: None,
            served_secrets: Vec::new(),
            skipped: None,
            base_change: None,
            diff_url: None,
            pages: Vec::new(),
            speed_budget: None,
            regressions: None,
            regressions_accepted_by: None,
            regressions_compared: false,
            base_branch: None,
            visual_review: None,
            sign_off: None,
            notes: Vec::new(),
            issues: Vec::new(),
        }),
    };
    let preview_calls = |path: &str| g.mock.calls.lock().iter().filter(|(_, p, _)| p.contains(path)).cloned().collect::<Vec<_>>();
    a.code.report_environment(c5_id, Some(&env("creating"))).unwrap();
    until("preview comment, status and deployment", || async {
        !preview_calls("/issues/5/comments").is_empty() && !preview_calls("/deployments/").is_empty()
    })
    .await;
    a.code.report_environment(c5_id, Some(&env("ready"))).unwrap();
    until("the comment edited, the status green", || async {
        !preview_calls("/issues/comments/").is_empty()
            && preview_calls("/statuses/").iter().any(|(_, _, b)| b["context"] == "roll/preview" && b["state"] == "success")
    })
    .await;
    assert_eq!(preview_calls("/issues/5/comments").len(), 1, "one comment, edited in place");
    assert_eq!(preview_calls("/deployments").iter().filter(|(_, p, _)| p.ends_with("/deployments")).count(), 1, "one deployment per head");

    // A failed one says that it failed and where to read why. Neither the reason nor what was printed
    // leaves roll.
    let mut failed = env("failed");
    failed.error = Some("the seed failed with exit code 3\nwhat the seed printed".into());
    a.code.report_environment(c5_id, Some(&failed)).unwrap();
    until("the comment and the status say it failed", || async {
        preview_calls("/issues/comments/").iter().any(|(_, _, b)| b["body"].as_str().is_some_and(|t| t.contains("It couldn't start. [See why in roll](") && t.contains("/acme/app/changes/")))
            && preview_calls("/statuses/").iter().any(|(_, _, b)| b["context"] == "roll/preview" && b["state"] == "failure")
    })
    .await;
    assert!(!g.mock.calls.lock().iter().any(|(_, _, b)| b.to_string().contains("exit code 3") || b.to_string().contains("what the seed printed")));

    // `roll/regressions` follows the comparison with main's preview alone: pending until compared at
    // the head, then failing on a new error, though nothing else about the preview changed.
    let regressions = || preview_calls("/statuses/").iter().filter(|(_, _, b)| b["context"] == "roll/regressions").map(|(_, _, b)| b["state"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
    let mut checked = env("ready");
    checked.environment.as_mut().unwrap().regressions = Some("check".into());
    a.code.report_environment(c5_id, Some(&checked)).unwrap();
    until("roll/regressions pending before a comparison", || async { regressions().last().map(String::as_str) == Some("pending") }).await;
    let e = checked.environment.as_mut().unwrap();
    e.regressions_compared = true;
    e.new_errors = Some(code_control::model::PreviewNewErrors { branch: "main".into(), total: 1, errors: Vec::new() });
    a.code.report_environment(c5_id, Some(&checked)).unwrap();
    until("roll/regressions failing on a new error", || async { regressions().last().map(String::as_str) == Some("failure") }).await;

    // A visual change waiting for a review: `roll/visual`, a check run with Accept. A click is
    // accepted for a writer who isn't the change's author, through the preview backend.
    let accepted = Arc::new(Accepted::default());
    a.code.set_preview_backend(accepted.clone());
    // A flow that failed: at which step, never why (nobody says that its repository is private, and
    // its preview isn't open to everybody).
    let mut failing = env("ready");
    let at = code_control::model::PreviewPageReview { path: "flow:pay.1".into(), percent: 0.0, by: None, unstable: false, failed: Some("step 1: text \"the test account\" isn't on the page".into()) };
    failing.environment.as_mut().unwrap().visual_review =
        Some(code_control::model::PreviewVisualReview { state: "changed".into(), branch: "main".into(), percent: 0.0, by: None, required: false, head: Some("cs_seen".into()), pages: vec![at], untaken: 0, reason: None, flows: Vec::new(), engines_missed: Vec::new() });
    a.code.report_environment(c5_id, Some(&failing)).unwrap();
    until("the comment and roll/visual say where the flow failed", || async {
        let said = |text: &str| g.mock.calls.lock().iter().any(|(_, _, b)| b.to_string().contains(text));
        said("its flow `pay` failed at step 1, where") && said("Flow pay failed at step 1: fix it")
    })
    .await;
    assert!(!g.mock.calls.lock().iter().any(|(_, _, b)| b.to_string().contains("the test account")));

    let mut waiting = env("ready");
    waiting.environment.as_mut().unwrap().visual_review =
        Some(code_control::model::PreviewVisualReview { state: "changed".into(), branch: "main".into(), percent: 8.0, by: None, required: false, head: Some("cs_seen".into()), pages: Vec::new(), untaken: 0, reason: None, flows: Vec::new(), engines_missed: Vec::new() });
    a.code.report_environment(c5_id, Some(&waiting)).unwrap();
    let visual = || g.mock.calls.lock().iter().filter(|(m, p, b)| m == "POST" && p.ends_with("/check-runs") && b["name"] == "roll/visual").map(|(_, _, b)| b.clone()).collect::<Vec<_>>();
    until("the roll/visual check run", || async { !visual().is_empty() }).await;
    let run = visual().remove(0);
    assert_eq!((run["conclusion"].clone(), run["actions"][0]["identifier"].clone(), run["external_id"].clone()), (json!("action_required"), json!("accept"), json!(c5_id)));
    let sha = run["head_sha"].as_str().unwrap().to_string();
    let click = |login: &str, sha: &str| json!({ "action": "requested_action", "check_run": { "id": 1, "name": "roll/visual", "head_sha": sha, "external_id": c5_id },
        "requested_action": { "identifier": "accept" }, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION }, "sender": { "login": login } });
    let author = c5["author"].as_str().unwrap().to_string();
    g.mock.perms.lock().insert(author.clone(), "write".into());
    g.mock.perms.lock().insert("reader".into(), "read".into());
    g.mock.perms.lock().insert("rev".into(), "write".into());
    // Its author, a reader, a writer on an older push's check run, then a writer on this one's.
    let stale = "0".repeat(40);
    for (i, (who, sha)) in [(author.as_str(), sha.as_str()), ("reader", sha.as_str()), ("rev", stale.as_str()), ("rev", sha.as_str())].into_iter().enumerate() {
        assert_eq!(hook(&a, "check_run", &format!("d-visual-{i}"), &click(who, sha), SECRET).await, StatusCode::OK);
    }
    until("the writer's Accept", || async { !accepted.0.lock().is_empty() }).await;
    assert_eq!(*accepted.0.lock(), vec![(c5_id.to_string(), "rev".to_string(), "cs_seen".to_string())], "not its author's, a reader's or an older push's");
    // An engine whose flows didn't replay at this push is said on the comment, and why (Percy's
    // "browser not captured"), holding nothing.
    let mut missed = waiting.clone();
    missed.environment.as_mut().unwrap().visual_review.as_mut().unwrap().engines_missed = vec![code_control::model::PreviewEngineMissed { engine: "webkit".into(), why: "copies".into() }];
    a.code.report_environment(c5_id, Some(&missed)).unwrap();
    until("the comment saying WebKit didn't run", || async {
        preview_calls("/issues/comments/").iter().any(|(_, _, b)| b["body"].as_str().is_some_and(|t| t.contains("**Flows not replayed at this push** in WebKit: copies of the data couldn't be made for its run. Nothing waits on it")))
    })
    .await;
    a.code.report_environment(c5_id, None).unwrap();
    until("the deployment inactive", || async { preview_calls("/deployments/").iter().any(|(_, _, b)| b["state"] == "inactive") }).await;
    // Removed before it was ready, its pending status is settled: nothing waits on that commit.
    let pending = || preview_calls("/statuses/").iter().filter(|(_, _, b)| b["state"] == "pending").count();
    let before = pending();
    a.code.report_environment(c5_id, Some(&env("creating"))).unwrap();
    until("a pending status", || async { pending() > before }).await;
    a.code.report_environment(c5_id, None).unwrap();
    until("the pending status settled", || async {
        preview_calls("/statuses/").iter().any(|(_, _, b)| b["state"] == "success" && b["description"] == "Preview removed before it was ready")
    })
    .await;
    // Gone with its teardown failing: the comment says so and links to the change, which has what
    // the job printed.
    a.code.report_environment(c5_id, Some(&env("ready"))).unwrap();
    a.code.report_environment_gone(c5_id, Some("the teardown command failed with exit code 3\n\n```\nwebhook still registered")).unwrap();
    until("the comment names the failed teardown", || async {
        preview_calls("/issues/comments/").iter().any(|(_, _, b)| {
            let body = b["body"].as_str().unwrap_or("");
            body.starts_with("**roll preview**: deleted. Its teardown failed. [See why in roll](") && !body.contains("exit code 3") && !body.contains("webhook still registered")
        })
    })
    .await;

    // Landing the PR's change: mirrored to GitHub, the PR commented on and closed.
    let landed = a.ok("POST", &format!("/v1/code/changes/{pr_change}/land"), None).await;
    assert_eq!(landed["status"], "landed");
    until("PR closed", || async {
        let calls = g.mock.calls.lock();
        calls.iter().any(|(m, p, _)| m == "POST" && p == "/repos/acme/app/issues/3/comments")
            && calls.iter().any(|(m, p, b)| m == "PATCH" && p == "/repos/acme/app/pulls/3" && b["state"] == "closed")
    })
    .await;
    let gh_head = || async { g.gh.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].clone() };
    let roll_head = || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].clone() };
    until("first mirror push", || async { gh_head().await == roll_head().await }).await;

    // 200 landings → a handful of fast-forward pushes, and GitHub ends at roll's head.
    let pushes_before = g.mock.receive_packs.load(Ordering::SeqCst);
    let base = roll_head().await.as_str().unwrap().to_string();
    let lands = (0..200).map(|i| {
        let router = a.router.clone();
        let base = base.clone();
        tokio::spawn(async move {
            use tower::ServiceExt;
            let body = json!({ "base": base, "message": format!("agent {i}"), "files": { format!("agents/{i}.txt"): { "content": format!("{i}\n") } } });
            let req = axum::http::Request::post("/v1/code/repos/acme/app/land")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            router.oneshot(req).await.unwrap().status()
        })
    });
    for t in lands.collect::<Vec<_>>() {
        assert_eq!(t.await.unwrap(), StatusCode::OK);
    }
    until("mirror catches up", || async { gh_head().await == roll_head().await }).await;
    let pushes = g.mock.receive_packs.load(Ordering::SeqCst) - pushes_before;
    assert!((1..=10).contains(&pushes), "200 landings took {pushes} pushes");
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    until("mirror status ok", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["github"]["mirror"]["state"] == "ok" }).await;
    assert!(repo["github"]["mirror"]["last_push_at"].is_number(), "{}", repo["github"]);
    let file = g.gh.raw("GET", "/v1/code/repos/acme/app/blob/main/agents/199.txt", None, None).await;
    assert_eq!(file.1, b"199\n");

    // Finishing the issue's work item in roll closes the issue on GitHub.
    let w1 = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    let w1 = w1.as_array().unwrap().iter().find(|w| w["source"] == "github#1").unwrap()["id"].as_str().unwrap().to_string();
    a.ok("POST", &format!("/v1/code/work/{w1}/complete"), None).await;
    until("issue closed", || async {
        g.mock.calls.lock().iter().any(|(m, p, b)| m == "PATCH" && p == "/repos/acme/app/issues/1" && b["state_reason"] == "completed")
    })
    .await;
    // Issue #4 was closed on GitHub, so roll never wrote to it.
    assert!(!g.mock.calls.lock().iter().any(|(_, p, _)| p.contains("/issues/4")));

    // GitHub refusing pushes: the mirror reports the error, backs off, and recovers once it can push.
    g.mock.fail_pushes.store(true, Ordering::SeqCst);
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "while github is down", "files": { "down.txt": { "content": "d\n" } } }))).await;
    until("mirror error", || async {
        let m = a.ok("GET", "/v1/code/repos/acme/app", None).await["github"]["mirror"].clone();
        m["state"] == "error" && m["error"].is_string() && m["behind"].as_u64().unwrap_or(0) >= 1
    })
    .await;
    g.mock.fail_pushes.store(false, Ordering::SeqCst);
    until("mirror recovered", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["github"]["mirror"]["state"] == "ok" }).await;
    assert_eq!(g.gh.raw("GET", "/v1/code/repos/acme/app/blob/main/down.txt", None, None).await.1, b"d\n");

    // Deleting the roll repo stops its mirror: later landings elsewhere push nothing for it.
    let pushes = g.mock.receive_packs.load(Ordering::SeqCst);
    a.ok("DELETE", "/v1/code/repos/acme/app", None).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(g.mock.receive_packs.load(Ordering::SeqCst), pushes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_to_github_main_is_ingested_and_merged() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    // The mirror stays quiet, so roll and GitHub can move apart.
    let slow = MirrorConfig { debounce: Duration::from_secs(600), max_delay: Duration::from_secs(600), ..fast_mirror() };
    enable(&a, &g, slow);
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let repo = a
        .ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } })))
        .await;
    let repo_id = repo["id"].as_str().unwrap().to_string();
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;

    let push_event = |before: &str, after: &str| {
        json!({
            "ref": "refs/heads/main", "before": before, "after": after,
            "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
        })
    };

    // A human pushes to GitHub's main; roll has nothing newer: fast-forward.
    let before = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    write(&w, "docs/one.md", "one\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "docs on github"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let after = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    assert_eq!(hook(&a, "push", "p-1", &push_event(&before, &after), SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], after);

    // roll lands something; GitHub moves too. roll merges GitHub's commit in.
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "roll side", "files": { "roll.txt": { "content": "roll\n" } } }))).await;
    let roll_head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    write(&w, "docs/two.md", "two\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "more docs on github"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let after2 = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    assert_eq!(hook(&a, "push", "p-2", &push_event(&after, &after2), SECRET).await, StatusCode::OK);
    let head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    let cs = a.code.store.resolve(&repo_id, &head).unwrap().unwrap();
    let raw = a.code.store.git_object(&repo_id, &code_store::Oid(code_git::ObjectId::from_hex(head.as_bytes()).unwrap().0)).await.unwrap().unwrap().1;
    let parents: Vec<String> = code_git::parse_commit(&raw).unwrap().parents.iter().map(|p| p.to_hex()).collect();
    assert_eq!(parents, [roll_head.clone(), after2.clone()], "first parent stays roll's mainline");
    let files: Vec<String> = a.code.store.list_tree(&repo_id, &cs, "docs").unwrap().unwrap().iter().map(|e| e.name.clone()).collect();
    assert_eq!(files, ["one.md", "two.md"]);
    assert!(a.code.store.read_file(&repo_id, &cs, "roll.txt").await.unwrap().is_some());

    // Both change the same file: the mirror pauses with the paths.
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "roll edits readme", "files": { "README.md": { "content": "# app (roll)\n" } } }))).await;
    // GitHub's main now has roll's merge? No: the mirror is quiet, so GitHub is still at after2.
    write(&w, "README.md", "# app (github)\n");
    git(home, &w, &["commit", "-qam", "github edits readme"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let after3 = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    assert_eq!(hook(&a, "push", "p-3", &push_event(&after2, &after3), SECRET).await, StatusCode::OK);
    until("mirror paused", || async {
        let m = a.ok("GET", "/v1/code/repos/acme/app", None).await["github"]["mirror"].clone();
        m["state"] == "paused" && m["error"].as_str().is_some_and(|e| e.contains("README.md"))
    })
    .await;
}

/// roll with a connected acme/app, and someone who pushes to GitHub.
struct Apart {
    /// What roll runs by itself (the import, the mirror) runs here, so a restart ends it.
    rt: Option<tokio::runtime::Runtime>,
    g: GitHub,
    a: App,
    repo_id: String,
    tmp: tempfile::TempDir,
    w: std::path::PathBuf,
}

impl Apart {
    /// With a quiet `mirror`, both sides can move apart.
    async fn new(mirror: MirrorConfig) -> Self {
        let g = github_mock().await;
        let tmp = tempfile::tempdir().unwrap();
        let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let connected = rt.spawn(async move {
            let a = app(None);
            enable(&a, &g, mirror);
            let repo_id = connect(&a).await;
            (g, a, repo_id)
        });
        let (g, a, repo_id) = connected.await.unwrap();
        Apart { rt: Some(rt), g, a, repo_id, tmp, w }
    }

    fn git(&self, args: &[&str]) -> String {
        git(self.tmp.path(), &self.w, args)
    }

    /// Someone commits `file` to `branch` on GitHub: the branch's commits before and after.
    fn on_github(&self, branch: &str, file: &str, text: &str) -> (String, String) {
        self.git(&["checkout", "-q", branch]);
        let before = rev(self.tmp.path(), &self.w, branch);
        write(&self.w, file, text);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "on github"]);
        self.git(&["push", "-q", "origin", branch]);
        (before, rev(self.tmp.path(), &self.w, branch))
    }

    /// GitHub tells `roll` of a push to its main.
    async fn heard(&self, roll: &App, before: &str, after: &str) -> StatusCode {
        self.heard_on(roll, "main", before, after).await
    }

    async fn heard_on(&self, roll: &App, branch: &str, before: &str, after: &str) -> StatusCode {
        let push = json!({
            "ref": format!("refs/heads/{branch}"), "before": before, "after": after,
            "repository": repo_json(&self.g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
        });
        hook(roll, "push", after, &push, SECRET).await
    }

    /// Where a branch is on GitHub.
    fn github_has(&self, branch: &str) -> String {
        self.git(&["ls-remote", "origin", &format!("refs/heads/{branch}")]).split_whitespace().next().unwrap_or("").to_string()
    }

    fn pushes(&self) -> usize {
        self.g.mock.receive_packs.load(Ordering::SeqCst)
    }

    /// What the repo's link keeps of GitHub's main, as an older rolld kept it: whatever a push
    /// delivery named, brought in or not.
    fn kept_by_an_older_rolld(&self, sha: &str) {
        let sql = self.a.code.db.sql();
        let link: String = sql.query_row("SELECT github FROM repos WHERE id = ?", [&self.repo_id], |r| r.get(0)).unwrap();
        let mut link: Value = serde_json::from_str(&link).unwrap();
        link["remote_head"] = json!(sha);
        sql.execute("UPDATE repos SET github = ? WHERE id = ?", code_sql::params![link.to_string(), self.repo_id]).unwrap();
    }

    /// roll restarts (or the repo's next owner takes it), with a mirror that pushes at once.
    fn restarted(&mut self) -> App {
        self.rt.take().unwrap().shutdown_background();
        let code = common::open_in(self.a.dir.path(), |_| {});
        let b = App { router: code_control::api::router(code.clone()), code, dir: tempfile::tempdir().unwrap() };
        enable(&b, &self.g, fast_mirror());
        b
    }
}

impl Drop for Apart {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

async fn land_file(a: &App, file: &str, text: &str) {
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "roll side", "files": { file: { "content": text } } }))).await;
}

/// A mirror paused over a file both sides changed stays paused through a restart, saying why, and
/// roll never pushes over GitHub's commit, however much lands. GitHub would take such a push (the
/// mirror names the commit it replaces), so what counts is that none is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_mirror_never_pushes_over_githubs_commit_after_a_restart() {
    let mut t = Apart::new(quiet_mirror()).await;
    land_file(&t.a, "README.md", "# app (roll)\n").await;
    let (before, theirs) = t.on_github("main", "README.md", "# app (github)\n");
    assert!(t.heard(&t.a, &before, &theirs).await.is_success());
    let paused = |v: Value| {
        let m = &v["github"]["mirror"];
        m["state"] == "paused" && m["error"].as_str().is_some_and(|e| e.contains("README.md"))
    };
    until("mirror paused", || async { paused(t.a.ok("GET", "/v1/code/repos/acme/app", None).await) }).await;
    t.kept_by_an_older_rolld(&theirs);

    let sent = t.pushes();
    let b = t.restarted();
    for i in 0..3 {
        land_file(&b, &format!("more/{i}.txt"), "more\n").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!((t.pushes(), t.github_has("main")), (sent, theirs.clone()));
        assert!(paused(b.ok("GET", "/v1/code/repos/acme/app", None).await));
    }
    // Nor would whoever starts next, an older rolld too: the link no longer says to replace it.
    let kept = t.a.code.repo_by_id(&t.repo_id).unwrap().github.unwrap();
    assert_ne!(kept["remote_head"], theirs.as_str());

    // The way out: someone merges roll's main into GitHub's, and both go on from there.
    t.git(&["fetch", "-q", &format!("{}/git/acme/app.git", b.serve().await), "main"]);
    t.git(&["merge", "-q", "-X", "ours", "FETCH_HEAD", "-m", "both readmes"]);
    t.git(&["push", "-q", "origin", "main"]);
    let both = rev(t.tmp.path(), &t.w, "main");
    assert!(t.heard(&b, &theirs, &both).await.is_success());
    until("both go on", || async { b.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"] == both.as_str() }).await;
    until("mirror ok", || async { mirror_state(&b.ok("GET", "/v1/code/repos/acme/app", None).await) == "ok" }).await;
    assert_eq!(t.github_has("main"), both);
}

/// GitHub's push was heard and couldn't be brought in before roll restarted: nothing is pushed
/// while roll doesn't have the commit. Once it's merged in, the mirror goes on with both sides.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_heard_but_not_brought_in_is_kept_through_a_restart() {
    let mut t = Apart::new(quiet_mirror()).await;
    t.g.mock.fail_fetches.store(true, Ordering::SeqCst);
    let (before, theirs) = t.on_github("main", "docs/theirs.md", "theirs\n");
    assert_ne!(t.heard(&t.a, &before, &theirs).await, StatusCode::OK);
    land_file(&t.a, "roll.txt", "roll\n").await;
    t.kept_by_an_older_rolld(&theirs);

    let sent = t.pushes();
    let b = t.restarted();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(t.pushes(), sent, "nothing is pushed while roll doesn't have GitHub's commit");

    t.g.mock.fail_fetches.store(false, Ordering::SeqCst);
    assert_eq!(t.github_has("main"), theirs);
    b.code.github_reconcile_now(&t.repo_id).await.unwrap();
    let head = b.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    until("GitHub has both sides", || async { t.github_has("main") == head }).await;
    t.git(&["pull", "-q", "origin", "main"]);
    for (file, text) in [("docs/theirs.md", "theirs\n"), ("roll.txt", "roll\n")] {
        assert_eq!(std::fs::read_to_string(t.w.join(file)).unwrap(), text);
    }
    until("mirror ok", || async { mirror_state(&b.ok("GET", "/v1/code/repos/acme/app", None).await) == "ok" }).await;
}

/// Another default branch is mirrored from where GitHub has *it*: not from where GitHub had the old
/// one, and not over a commit roll never heard of. The old one stays as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_default_branch_is_mirrored_from_where_github_has_it() {
    let t = Apart::new(fast_mirror()).await;
    // Where GitHub has it is no word about the old one: nothing stops.
    t.a.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "default_branch": "feature" }))).await;
    t.a.code.github_reconcile_now(&t.repo_id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mirror_state(&t.a.ok("GET", "/v1/code/repos/acme/app", None).await), "ok");
    t.a.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "default_branch": "main" }))).await;
    land_file(&t.a, "back.txt", "back\n").await;
    let main = t.a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    until("main is mirrored again", || async { t.github_has("main") == main }).await;

    let (_, theirs) = t.on_github("feature", "docs/theirs.md", "theirs\n");
    let sent = t.pushes();
    t.a.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "default_branch": "feature" }))).await;
    land_file(&t.a, "roll.txt", "roll\n").await;
    until("the mirror stops", || async { mirror_state(&t.a.ok("GET", "/v1/code/repos/acme/app", None).await) == "paused" }).await;
    assert_eq!((t.pushes(), t.github_has("feature")), (sent, theirs));

    t.a.code.github_reconcile_now(&t.repo_id).await.unwrap();
    let head = t.a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    until("GitHub has both sides", || async { t.github_has("feature") == head }).await;
    assert_eq!(t.github_has("main"), main);
}

/// Reviews both ways: GitHub reviews and inline comments (CodeRabbit, Greptile, people) become the
/// change's reviews and threads; reviews and comments made in roll go to the pull request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviews_both_ways() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    let feature_sha = git(home, &w, &["rev-parse", "feature"]).trim().to_string();
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = app(None);
    enable(&a, &g, fast_mirror());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } }))).await;
    until("PR import", || async { imported(&a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == 3).unwrap().clone();
    let id = c3["id"].as_str().unwrap().to_string();
    let repo = repo_json(&g.mock);
    let inst = json!({ "id": INSTALLATION });
    let pr = pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha);
    let bot = |login: &str| json!({ "login": login, "id": 42, "type": "Bot" });
    let reviews = |a: &App| {
        let a = a.router.clone();
        let id = id.clone();
        async move {
            use tower::ServiceExt;
            let r = a.oneshot(axum::http::Request::get(format!("/v1/code/changes/{id}/reviews")).body(axum::body::Body::empty()).unwrap()).await.unwrap();
            serde_json::from_slice::<Value>(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap()
        }
    };

    // CodeRabbit requests changes on GitHub: a review in roll from the app, blocking the change.
    let review = |action: &str, rid: u64, user: Value, state: &str| {
        json!({ "action": action, "review": { "id": rid, "user": user, "body": "Walkthrough: adds feature.txt", "state": state, "commit_id": feature_sha, "html_url": format!("https://github.com/acme/app/pull/3#pullrequestreview-{rid}") }, "pull_request": pr, "repository": repo, "installation": inst, "sender": user })
    };
    assert_eq!(hook(&a, "pull_request_review", "r-1", &review("submitted", 501, bot("coderabbitai[bot]"), "changes_requested"), SECRET).await, StatusCode::OK);
    let rs = reviews(&a).await;
    assert_eq!(rs.as_array().unwrap().len(), 1, "{rs}");
    assert_eq!(rs[0]["reviewer"], json!({ "kind": "app", "name": "coderabbitai[bot]", "app": null }));
    assert_eq!((rs[0]["verdict"].as_str(), rs[0]["source"].as_str(), rs[0]["stale"].as_bool()), (Some("request_changes"), Some("github"), Some(false)));
    assert_eq!(rs[0]["url"], "https://github.com/acme/app/pull/3#pullrequestreview-501");
    let c = a.ok("GET", &format!("/v1/code/changes/{id}"), None).await;
    assert_eq!(c["blockers"][0]["kind"], "changes_requested");
    // Redelivered under a new delivery id: still one review. Edited: the body changes.
    assert_eq!(hook(&a, "pull_request_review", "r-2", &review("submitted", 501, bot("coderabbitai[bot]"), "changes_requested"), SECRET).await, StatusCode::OK);
    assert_eq!(reviews(&a).await.as_array().unwrap().len(), 1);
    let mut edited = review("edited", 501, bot("coderabbitai[bot]"), "changes_requested");
    edited["review"]["body"] = json!("Walkthrough v2");
    hook(&a, "pull_request_review", "r-3", &edited, SECRET).await;
    assert_eq!(reviews(&a).await[0]["body"], "Walkthrough v2");
    // A pending review isn't one yet; roll's own echoes are ignored.
    hook(&a, "pull_request_review", "r-4", &review("submitted", 502, json!({ "login": "octo", "id": 9, "type": "User" }), "pending"), SECRET).await;
    hook(&a, "pull_request_review", "r-5", &review("submitted", 503, bot("roll-test[bot]"), "approved"), SECRET).await;
    assert_eq!(reviews(&a).await.as_array().unwrap().len(), 1);

    // Greptile comments inline (with a suggestion); someone replies, edits, deletes.
    let comment = |action: &str, cid: u64, reply_to: Option<u64>, user: Value, body: &str| {
        json!({ "action": action, "comment": { "id": cid, "pull_request_review_id": 600, "in_reply_to_id": reply_to, "path": "feature.txt", "line": 1, "side": "RIGHT", "commit_id": feature_sha, "body": body, "user": user }, "pull_request": pr, "repository": repo, "installation": inst, "sender": user })
    };
    hook(&a, "pull_request_review_comment", "c-1", &comment("created", 700, None, bot("greptile-apps[bot]"), "Name it better\n```suggestion\nfeature!\n```"), SECRET).await;
    let threads = a.ok("GET", &format!("/v1/code/changes/{id}/threads"), None).await;
    assert_eq!(threads.as_array().unwrap().len(), 1, "{threads}");
    let th = threads[0].clone();
    assert_eq!((th["path"].as_str(), th["line"].as_u64(), th["source"].as_str()), (Some("feature.txt"), Some(1), Some("github")));
    assert_eq!(th["review"], "github:600", "its review hasn't arrived yet");
    assert_eq!(th["comments"][0]["author"]["name"], "greptile-apps[bot]");
    assert_eq!(th["comments"][0]["suggestion"], "feature!");
    // The review it belongs to arrives: the thread is linked to it.
    hook(&a, "pull_request_review", "r-6", &review("submitted", 600, bot("greptile-apps[bot]"), "commented"), SECRET).await;
    let th = a.ok("GET", &format!("/v1/code/threads/{}", th["id"].as_str().unwrap()), None).await;
    assert!(th["review"].as_str().unwrap().starts_with("rv_"), "{th}");
    let human = json!({ "login": "octo", "id": 9, "type": "User" });
    hook(&a, "pull_request_review_comment", "c-2", &comment("created", 701, Some(700), human.clone(), "agreed"), SECRET).await;
    hook(&a, "pull_request_review_comment", "c-2b", &comment("created", 701, Some(700), human.clone(), "agreed"), SECRET).await;
    let th = a.ok("GET", &format!("/v1/code/threads/{}", th["id"].as_str().unwrap()), None).await;
    assert_eq!(th["comments"].as_array().unwrap().len(), 2, "a reply goes in its thread, once");
    assert_eq!(th["comments"][1]["author"], json!({ "kind": "user", "name": "octo", "app": null }));
    hook(&a, "pull_request_review_comment", "c-3", &comment("edited", 701, Some(700), human.clone(), "agreed!"), SECRET).await;
    hook(&a, "pull_request_review_comment", "c-4", &comment("deleted", 700, None, bot("greptile-apps[bot]"), ""), SECRET).await;
    let th = a.ok("GET", &format!("/v1/code/threads/{}", th["id"].as_str().unwrap()), None).await;
    assert_eq!(th["comments"].as_array().unwrap().len(), 1);
    assert_eq!(th["comments"][0]["body"], "agreed!");
    // Resolved on GitHub: resolved here.
    let resolved = json!({ "action": "resolved", "thread": { "node_id": "PRRT_1", "comments": [{ "id": 700, "path": "feature.txt", "body": "x" }] }, "pull_request": pr, "repository": repo, "installation": inst, "sender": human });
    hook(&a, "pull_request_review_thread", "t-1", &resolved, SECRET).await;
    let th = a.ok("GET", &format!("/v1/code/threads/{}", th["id"].as_str().unwrap()), None).await;
    assert_eq!((th["resolved"].as_bool(), th["resolved_by"].as_str()), (Some(true), Some("@octo")));
    // Dismissed on GitHub: the change isn't blocked anymore.
    hook(&a, "pull_request_review", "r-7", &review("dismissed", 501, bot("coderabbitai[bot]"), "dismissed"), SECRET).await;
    let c = a.ok("GET", &format!("/v1/code/changes/{id}"), None).await;
    assert!(c["blockers"].as_array().unwrap().iter().all(|b| b["kind"] != "changes_requested"), "{c}");

    // A review in roll, with an inline comment, goes to the pull request as one review.
    // One on the whole file goes after it on its own (a review's comments are on lines).
    let mine = a.ok("POST", &format!("/v1/code/changes/{id}/reviews"), Some(json!({ "verdict": "approve", "body": "Ship it", "comments": [{ "path": "feature.txt", "line": 1, "body": "nice" }, { "path": "feature.txt", "subject": "file", "body": "whole file" }] }))).await;
    until("review posted", || async { g.mock.calls.lock().iter().any(|(_, p, _)| p.ends_with("/pulls/3/reviews")) }).await;
    let posted = g.mock.calls.lock().iter().find(|(_, p, _)| p.ends_with("/pulls/3/reviews")).unwrap().2.clone();
    assert_eq!(posted["event"], "APPROVE");
    assert_eq!(posted["commit_id"], feature_sha.as_str());
    // roll's mark first, then the review's words (mentions broken, as every body roll posts).
    let body = posted["body"].as_str().unwrap();
    assert!(code_forge::body::said_by_roll(body) && body.contains("Ship it"), "{posted}");
    assert_eq!(posted["comments"][0]["path"], "feature.txt");
    assert_eq!(posted["comments"][0]["side"], "RIGHT");
    assert_eq!(posted["comments"].as_array().unwrap().len(), 1, "{posted}");
    until("file comment posted", || async { g.mock.calls.lock().iter().any(|(_, p, b)| p.ends_with("/pulls/3/comments") && b["subject_type"] == "file" && b.get("line").is_none()) }).await;
    until("review keyed", || async { reviews(&a).await.as_array().unwrap().iter().any(|r| r["id"] == mine["id"] && r["url"].is_string()) }).await;
    // A reply on GitHub to the comment roll posted lands in roll's thread.
    let my_thread = mine["threads"][0]["id"].as_str().unwrap().to_string();
    let gh_comment = loop {
        let c = g.mock.review_comments.lock().values().flatten().next().cloned();
        if let Some(c) = c {
            break c["id"].as_u64().unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    until("thread keyed", || async {
        hook(&a, "pull_request_review_comment", &format!("c-k-{}", rand::random::<u32>()), &comment("created", 7000 + rand::random::<u16>() as u64, Some(gh_comment), human.clone(), "thanks"), SECRET).await;
        a.ok("GET", &format!("/v1/code/threads/{my_thread}"), None).await["comments"].as_array().unwrap().iter().any(|c| c["body"] == "thanks")
    })
    .await;
    // Nothing echoed: the review webhook for roll's own review is ignored.
    let n = reviews(&a).await.as_array().unwrap().len();
    hook(&a, "pull_request_review", "r-8", &review("submitted", 9_000, bot("roll-test[bot]"), "approved"), SECRET).await;
    assert_eq!(reviews(&a).await.as_array().unwrap().len(), n);

    // A thread opened in roll on its own becomes a PR comment; a reply in roll, a reply there.
    let t = a.ok("POST", &format!("/v1/code/changes/{id}/threads"), Some(json!({ "path": "feature.txt", "line": 1, "body": "one more thing" }))).await;
    until("thread posted", || async { g.mock.calls.lock().iter().any(|(_, p, b)| p.ends_with("/pulls/3/comments") && b["body"].as_str().unwrap_or("").contains("one more thing")) }).await;
    a.ok("POST", &format!("/v1/code/threads/{}/comments", t["id"].as_str().unwrap()), Some(json!({ "body": "and another" }))).await;
    until("reply posted", || async { g.mock.calls.lock().iter().any(|(_, p, b)| p.contains("/replies") && b["body"].as_str().unwrap_or("").contains("and another")) }).await;
    let posted_once = g.mock.calls.lock().iter().filter(|(_, p, b)| p.ends_with("/pulls/3/comments") && b["body"].as_str().unwrap_or("").contains("one more thing")).count();
    assert_eq!(posted_once, 1, "each comment is posted once");

    // Resolving a thread in roll resolves it on GitHub (GraphQL; the node id looked up by the
    // thread's first comment), once. Unresolving unresolves it.
    let gql = |what: &str| g.mock.calls.lock().iter().filter(|(m, p, _)| m == "GRAPHQL" && p == what).map(|(_, _, b)| b.clone()).collect::<Vec<Value>>();
    let tid = t["id"].as_str().unwrap().to_string();
    a.ok("POST", &format!("/v1/code/threads/{tid}/resolve"), Some(json!({}))).await;
    until("thread resolved on GitHub", || async { !gql("resolve").is_empty() }).await;
    let root = g.mock.calls.lock().iter().find(|(_, p, b)| p.ends_with("/pulls/3/comments") && b["body"].as_str().unwrap_or("").contains("one more thing")).map(|_| ()).is_some();
    assert!(root);
    let resolved_node = gql("resolve")[0].as_str().unwrap().to_string();
    assert!(resolved_node.starts_with("PRRT_8"), "the thread roll started: {resolved_node}");
    assert_eq!(gql("reviewThreads")[0]["number"], 3);
    // Another thread event for it (a reply in roll): nothing sent again.
    a.ok("POST", &format!("/v1/code/threads/{tid}/comments"), Some(json!({ "body": "done" }))).await;
    until("reply posted", || async { g.mock.calls.lock().iter().any(|(_, p, b)| p.contains("/replies") && b["body"].as_str().unwrap_or("").contains("done")) }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(gql("resolve").len(), 1, "resolved once");
    a.ok("POST", &format!("/v1/code/threads/{tid}/unresolve"), Some(json!({}))).await;
    until("thread unresolved on GitHub", || async { gql("unresolve").len() == 1 }).await;
    assert_eq!(gql("unresolve")[0], json!(resolved_node));
    assert_eq!(gql("reviewThreads").len(), 1, "the node id is remembered");
    // The thread GitHub resolved (its node id came with the webhook) isn't echoed back; when
    // roll unresolves it, the webhook's node id is used without a lookup.
    let gh_thread = a.ok("GET", &format!("/v1/code/changes/{id}/threads"), None).await.as_array().unwrap().iter().find(|t| t["source"] == "github").unwrap().clone();
    assert_eq!(gh_thread["resolved"], true);
    assert!(gql("resolve").iter().all(|n| n != "PRRT_1"), "GitHub's own resolution isn't sent back");
    a.ok("POST", &format!("/v1/code/threads/{}/unresolve", gh_thread["id"].as_str().unwrap()), Some(json!({}))).await;
    until("GitHub's thread unresolved", || async { gql("unresolve").iter().any(|n| n == "PRRT_1") }).await;
    assert_eq!(gql("reviewThreads").len(), 1, "no lookup for a thread whose node id came by webhook");

    // GitHub refusing an App's approval: posted as a comment review instead.
    g.mock.reject_verdicts.store(true, Ordering::SeqCst);
    a.ok("POST", &format!("/v1/code/changes/{id}/reviews"), Some(json!({ "verdict": "request_changes", "body": "wait" }))).await;
    until("fallback review", || async { g.mock.calls.lock().iter().any(|(_, p, b)| p.ends_with("/pulls/3/reviews") && b["event"] == "COMMENT" && b["body"].as_str().unwrap_or("").contains("Changes requested")) }).await;

    // Anyone can approve a public PR on GitHub; only people who can push decide in roll. An
    // outsider's approval (or a missing association) is kept as a comment; a collaborator's counts.
    let with_assoc = |rid: u64, login: &str, assoc: Option<&str>, state: &str| {
        let mut v = review("submitted", rid, json!({ "login": login, "id": rid, "type": "User" }), state);
        if let Some(x) = assoc {
            v["review"]["author_association"] = json!(x);
        }
        v
    };
    for (i, (rid, login, assoc, state)) in [
        (9_101, "drive-by", Some("NONE"), "approved"),
        (9_102, "contrib", Some("CONTRIBUTOR"), "changes_requested"),
        (9_103, "unknown", None, "approved"),
        (9_104, "maintainer", Some("COLLABORATOR"), "approved"),
        (9_105, "org-member", Some("MEMBER"), "changes_requested"),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(hook(&a, "pull_request_review", &format!("assoc-{i}"), &with_assoc(rid, login, assoc, state), SECRET).await, StatusCode::OK);
    }
    let rs = reviews(&a).await;
    let verdict_of = |login: &str| rs.as_array().unwrap().iter().find(|r| r["reviewer"]["name"] == login).map(|r| r["verdict"].as_str().unwrap().to_string());
    assert_eq!(verdict_of("drive-by").as_deref(), Some("comment"));
    assert_eq!(verdict_of("contrib").as_deref(), Some("comment"));
    assert_eq!(verdict_of("unknown").as_deref(), Some("comment"));
    assert_eq!(verdict_of("maintainer").as_deref(), Some("approve"));
    // And MCP's lockdown withholds what the outsiders wrote: their reviews are `outside`.
    let outside_of = |login: &str| rs.as_array().unwrap().iter().find(|r| r["reviewer"]["name"] == login).map(|r| r["outside"].clone());
    assert_eq!([outside_of("drive-by"), outside_of("unknown"), outside_of("maintainer")], [Some(json!(true)), Some(json!(true)), Some(json!(false))]);
    assert_eq!(verdict_of("org-member").as_deref(), Some("request_changes"));
}

/// A mock Anthropic API: every review finds one bug on feature.txt's first line.
async fn anthropic_mock() -> String {
    let app = Router::new().fallback(|uri: axum::http::Uri, body: axum::body::Bytes| async move {
        if uri.path().ends_with("/count_tokens") {
            return Json(json!({ "input_tokens": 100 })).into_response();
        }
        let _ = body;
        let review = json!({
            "walkthrough": "Adds feature.txt.", "files": [{ "path": "feature.txt", "summary": "new file" }], "diagram": null, "notes": [],
            "findings": [{ "path": "feature.txt", "side": "new", "start_line": 1, "line": 1, "severity": "bug", "title": "Typo",
                           "body": "Should this say features?", "suggestion": "features", "confidence": 0.9 }]
        });
        Json(json!({ "model": "claude-opus-5-5", "stop_reason": "end_turn", "content": [{ "type": "text", "text": review.to_string() }], "usage": { "input_tokens": 10, "output_tokens": 5 } }))
            .into_response()
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_reviewer_posts_to_the_pull_request() {
    let g = github_mock().await;
    let ai = anthropic_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    let feature_sha = git(home, &w, &["rev-parse", "feature"]).trim().to_string();
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = common::app_with(|c| {
        c.review.hosted = Some(code_control::ai::Hosted { provider: "anthropic".into(), api_key: "sk-test".into(), base_url: Some(ai.clone()), model: None, secondary_model: None });
    });
    a.code.start_reviewer();
    enable(&a, &g, fast_mirror());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } }))).await;
    until("PR import", || async { imported(&a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == 3).unwrap().clone();
    let id = c3["id"].as_str().unwrap().to_string();
    a.ok("PATCH", "/v1/code/repos/acme/app/reviewer", Some(json!({ "enabled": true, "mode": "standard" }))).await;
    a.ok("POST", &format!("/v1/code/changes/{id}/ai-review"), Some(json!({}))).await;
    let posted = |g: &GitHub| g.mock.calls.lock().iter().filter(|(_, p, b)| p.ends_with("/pulls/3/reviews") && b["body"].as_str().unwrap_or("").contains("roll review")).map(|x| x.2.clone()).collect::<Vec<_>>();
    until("roll's review posted to the PR", || async { !posted(&g).is_empty() }).await;
    let p = posted(&g)[0].clone();
    assert_eq!(p["event"], "REQUEST_CHANGES");
    assert_eq!(p["commit_id"], feature_sha.as_str());
    assert_eq!(p["comments"][0]["path"], "feature.txt");
    assert!(p["comments"][0]["body"].as_str().unwrap().contains("```suggestion\nfeatures\n```"));
    // The second `review` event (its `ai` record) doesn't post it again.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(posted(&g).len(), 1);
}

/// `@roll` on GitHub: in a pull request's conversation and in inline review comments, for people
/// GitHub says can write; answers go back to the pull request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_commands_from_github_comments() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    let feature_sha = git(home, &w, &["rev-parse", "feature"]).trim().to_string();
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    g.mock.perms.lock().insert("octo".into(), "write".into());
    g.mock.perms.lock().insert("viewer".into(), "read".into());
    let a = app(None);
    enable(&a, &g, fast_mirror());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } }))).await;
    until("PR import", || async { imported(&a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == 3).unwrap().clone();
    let id = c3["id"].as_str().unwrap().to_string();
    let repo = repo_json(&g.mock);
    let inst = json!({ "id": INSTALLATION });
    let pr = pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha);
    let user = |login: &str| json!({ "login": login, "id": 9, "type": if login.ends_with("[bot]") { "Bot" } else { "User" } });
    let mut issue = issue_json(3, "PR 3", "open", &[]);
    issue["pull_request"] = json!({ "url": "https://api.github.com/repos/acme/app/pulls/3" });
    let convo = |action: &str, cid: u64, login: &str, body: &str, issue: &Value| {
        json!({ "action": action, "issue": issue, "comment": { "id": cid, "body": body, "user": user(login), "html_url": "x" }, "repository": repo, "installation": inst, "sender": user(login) })
    };
    let pr_comments = |m: &Mock| m.calls.lock().iter().filter(|(_, p, _)| p == "/repos/acme/app/issues/3/comments").map(|(_, _, b)| b["body"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>();

    // A writer pauses roll's reviews from the conversation: done, and answered there.
    assert_eq!(hook(&a, "issue_comment", "ic-1", &convo("created", 900, "octo", "@roll pause", &issue), SECRET).await, StatusCode::OK);
    until("the pause answer", || async { pr_comments(&g.mock).iter().any(|b| b.contains("Paused")) }).await;
    // Readers, strangers, edits, roll's own comments and plain issues: nothing happens.
    let before = pr_comments(&g.mock).len();
    hook(&a, "issue_comment", "ic-2", &convo("created", 901, "viewer", "@roll resume", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-3", &convo("created", 902, "stranger", "@roll resume", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-4", &convo("edited", 903, "octo", "@roll resume", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-5", &convo("created", 904, "roll-test[bot]", "@roll resume", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-6", &convo("created", 905, "octo", "@roll resume", &issue_json(5, "an issue", "open", &[])), SECRET).await;
    hook(&a, "issue_comment", "ic-7", &convo("created", 906, "octo", "no command here", &issue), SECRET).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(pr_comments(&g.mock).len(), before, "{:?}", pr_comments(&g.mock));
    // Line-level commands need a line: the answer says so.
    hook(&a, "issue_comment", "ic-8", &convo("created", 907, "octo", "@roll explain", &issue), SECRET).await;
    until("the explain answer", || async { pr_comments(&g.mock).iter().any(|b| b.contains("inline comment")) }).await;
    // A writer acts on the change's preview from the conversation (`@roll preview …`): done by the
    // preview backend, as them, answered there; one it doesn't know lists them.
    let backend = Arc::new(Accepted::default());
    a.code.set_preview_backend(backend.clone());
    hook(&a, "issue_comment", "ic-p1", &convo("created", 920, "octo", "@roll preview keep 48", &issue), SECRET).await;
    until("the preview answer", || async { pr_comments(&g.mock).iter().any(|b| b.contains("Done: Keep(48).") && code_forge::body::said_by_roll(b)) }).await;
    assert_eq!(backend.0.lock().clone(), vec![(id.clone(), "@octo".to_string(), "Keep(48)".to_string())]);
    hook(&a, "issue_comment", "ic-p2", &convo("created", 921, "viewer", "@roll preview reset", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-p3", &convo("created", 922, "octo", "@roll preview dance", &issue), SECRET).await;
    // (Its mentions are broken, as in every answer roll posts: `@roll` can be someone's login.)
    until("the list of preview commands", || async { pr_comments(&g.mock).iter().any(|b| b.contains("roll preview redeploy")) }).await;
    assert_eq!(backend.0.lock().len(), 1, "a reader can't act on it");
    // The page the change is about reaches the backend as the writer wrote it (its case kept),
    // and only a writer's.
    hook(&a, "issue_comment", "ic-p4", &convo("created", 923, "viewer", "@roll preview open /Admin", &issue), SECRET).await;
    hook(&a, "issue_comment", "ic-p5", &convo("created", 924, "octo", "@roll preview open /Checkout?step=2", &issue), SECRET).await;
    until("the page's answer", || async { pr_comments(&g.mock).iter().any(|b| b.contains("Done: Open(\"/Checkout?step=2\").")) }).await;
    assert_eq!(backend.0.lock().len(), 2, "a reader's page isn't heard");
    // A command that reaches another repo (`@roll preview with owner/repo#n`) hands the backend
    // whether its writer can push there too: GitHub's word on that repo's GitHub repository,
    // only for a comment GitHub's association says is from inside; a repo that isn't on GitHub
    // (the login is nobody there) and one that doesn't exist are never vouched for.
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "native" }))).await;
    let from = |cid: u64, assoc: &str, body: &str| {
        let mut c = convo("created", cid, "octo", body, &issue);
        c["comment"]["author_association"] = json!(assoc);
        c
    };
    for (n, (assoc, repo)) in [("MEMBER", "acme/app"), ("NONE", "acme/app"), ("MEMBER", "acme/native"), ("MEMBER", "acme/nowhere")].into_iter().enumerate() {
        hook(&a, "issue_comment", &format!("ic-w{n}"), &from(930 + n as u64, assoc, &format!("@roll preview with {repo}#3")), SECRET).await;
        until("the pairing reaching the backend", || async { backend.0.lock().len() == 3 + n }).await;
    }
    let vouched: Vec<String> = backend.0.lock()[2..].iter().map(|x| x.2.clone()).collect();
    assert_eq!(vouched, ["with acme/app: can_push=true", "with acme/app: can_push=false", "with acme/native: can_push=false", "with acme/nowhere: can_push=false"]);
    // GitHub is asked about the other repo, never the one the comment is on: a writer of acme/app
    // who only reads acme/lib can't push there, and can once GitHub says they write there too.
    g.gh.repo("acme", "lib").await;
    git(home, &w, &["push", "-q", &format!("{}/git/acme/lib.git", g.base), "main", "feature"]);
    g.mock.more_repos.lock().push("acme/lib".into());
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "lib", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "lib" } } }))).await;
    for (n, perm) in ["read", "write"].into_iter().enumerate() {
        g.mock.repo_perms.lock().insert(("acme/lib".into(), "octo".into()), perm.into());
        hook(&a, "issue_comment", &format!("ic-l{n}"), &from(940 + n as u64, "MEMBER", "@roll preview with acme/lib#3"), SECRET).await;
        until("the pairing reaching the backend", || async { backend.0.lock().len() == 7 + n }).await;
    }
    let vouched: Vec<String> = backend.0.lock()[6..].iter().map(|x| x.2.clone()).collect();
    assert_eq!(vouched, ["with acme/lib: can_push=false", "with acme/lib: can_push=true"]);
    // Learnings from the conversation.
    hook(&a, "issue_comment", "ic-9", &convo("created", 908, "octo", "@roll don't flag TODO comments", &issue), SECRET).await;
    until("the learning", || async { a.ok("GET", "/v1/code/repos/acme/app/learnings", None).await.as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap_or("").contains("TODO")) }).await;

    // In an inline review comment: answered in the thread (and so on GitHub, as a reply).
    let inline = |cid: u64, login: &str, body: &str| {
        json!({ "action": "created", "comment": { "id": cid, "pull_request_review_id": 610, "in_reply_to_id": null, "path": "feature.txt", "line": 1, "side": "RIGHT", "commit_id": feature_sha, "body": body, "user": user(login) }, "pull_request": pr, "repository": repo, "installation": inst, "sender": user(login) })
    };
    hook(&a, "pull_request_review_comment", "rc-1", &inline(910, "octo", "@roll resolve"), SECRET).await;
    let roll_reply = || async {
        let ts = a.ok("GET", &format!("/v1/code/changes/{id}/threads"), None).await;
        ts.as_array().unwrap().iter().find(|t| t["comments"][0]["body"] == "@roll resolve").map(|t| t["comments"].as_array().unwrap().iter().any(|c| c["author"]["kind"] == "roll"))
    };
    until("roll's reply in the thread", || async { roll_reply().await == Some(true) }).await;
    until("the reply on GitHub", || async { g.mock.calls.lock().iter().any(|(_, p, _)| p == "/repos/acme/app/pulls/3/comments/910/replies") }).await;
    // A reader's inline command: the comment is kept, roll stays quiet.
    hook(&a, "pull_request_review_comment", "rc-2", &inline(911, "viewer", "@roll review"), SECRET).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ts = a.ok("GET", &format!("/v1/code/changes/{id}/threads"), None).await;
    let th = ts.as_array().unwrap().iter().find(|t| t["comments"][0]["body"] == "@roll review").unwrap();
    assert_eq!(th["comments"].as_array().unwrap().len(), 1);
}

/// Every review event and action GitHub sends, against the rules: what counts, what's stale,
/// what's ignored (docs/code/reviews.md, "External reviewers").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_events_every_action_against_the_rules() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(home, &w, &["rev-parse", "main"]).trim().to_string();
    let feature_sha = git(home, &w, &["rev-parse", "feature"]).trim().to_string();
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = app(None);
    enable(&a, &g, fast_mirror());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } }))).await;
    until("PR import", || async { imported(&a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == 3).unwrap().clone();
    let id = c3["id"].as_str().unwrap().to_string();
    let (repo, inst, pr) = (repo_json(&g.mock), json!({ "id": INSTALLATION }), pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let user = |login: &str| json!({ "login": login, "id": 11, "type": "User" });
    let bot = |login: &str| json!({ "login": login, "id": 42, "type": "Bot" });
    let review = |action: &str, rid: u64, who: Value, state: &str, assoc: Option<&str>, commit: &str| {
        let mut v = json!({ "action": action, "review": { "id": rid, "user": who, "body": format!("review {rid}"), "state": state, "commit_id": commit }, "pull_request": pr, "repository": repo, "installation": inst, "sender": who });
        if let Some(x) = assoc {
            v["review"]["author_association"] = json!(x);
        }
        v
    };
    let comment = |action: &str, cid: u64, extra: Value| {
        let mut c = json!({ "id": cid, "path": "feature.txt", "line": 1, "side": "RIGHT", "commit_id": feature_sha, "body": format!("comment {cid}"), "user": user("octo") });
        for (k, v) in extra.as_object().unwrap() {
            c[k] = v.clone();
        }
        json!({ "action": action, "comment": c, "pull_request": pr, "repository": repo, "installation": inst, "sender": user("octo") })
    };
    let thread = |action: &str, root: u64, sender: Value| {
        json!({ "action": action, "thread": { "node_id": format!("PRRT_{root}"), "comments": [{ "id": root, "path": "feature.txt", "body": "x" }] }, "pull_request": pr, "repository": repo, "installation": inst, "sender": sender })
    };
    let kinds = || {
        let (a, id) = (&a, id.clone());
        async move {
            let c = a.ok("GET", &format!("/v1/code/changes/{id}"), None).await;
            c["blockers"].as_array().unwrap().iter().map(|b| b["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        }
    };
    let reviews = || {
        let (a, id) = (&a, id.clone());
        async move { a.ok("GET", &format!("/v1/code/changes/{id}/reviews"), None).await.as_array().unwrap().clone() }
    };
    let by_ext = |rs: &[Value], rid: u64| rs.iter().find(|r| r["url"].is_null() && r["body"] == format!("review {rid}")).cloned();
    let mut n = 0;
    let mut send = |event: &'static str, body: Value| {
        n += 1;
        let (a, delivery) = (&a, format!("e-{n}"));
        async move { assert_eq!(hook(a, event, &delivery, &body, SECRET).await, StatusCode::OK, "{event}: {body}") }
    };
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "required_approvals": 1 }))).await;
    a.ok("POST", &format!("/v1/code/changes/{id}/review-requests"), Some(json!({ "reviewer": "@lead", "required": true }))).await;
    assert_eq!(kinds().await, vec!["needs_approval", "review_pending"]);

    // The pull request's author (octo) approving it doesn't count, owner or not.
    send("pull_request_review", review("submitted", 800, user("octo"), "approved", Some("OWNER"), &feature_sha)).await;
    assert_eq!(by_ext(&reviews().await, 800).unwrap()["verdict"], "approve");
    assert_eq!(kinds().await, vec!["needs_approval", "review_pending"]);
    // pull_request_review.submitted from the repo's owner (any case) on the head: counts, and
    // settles the review requested from them.
    send("pull_request_review", review("submitted", 801, user("lead"), "approved", Some("owner"), &feature_sha)).await;
    let rs = reviews().await;
    let v = by_ext(&rs, 801).unwrap();
    assert_eq!((v["verdict"].as_str(), v["reviewer"]["kind"].as_str(), v["stale"].as_bool()), (Some("approve"), Some("user"), Some(false)));
    assert_eq!(kinds().await, Vec::<String>::new());
    // .dismissed: no longer counts, dismissed by the sender; a redelivery changes nothing.
    send("pull_request_review", review("dismissed", 801, user("lead"), "dismissed", Some("OWNER"), &feature_sha)).await;
    send("pull_request_review", review("dismissed", 801, user("lead"), "dismissed", Some("OWNER"), &feature_sha)).await;
    let v = by_ext(&reviews().await, 801).unwrap();
    assert_eq!((v["dismissed"].as_bool(), v["dismissed_by"].as_str(), v["dismiss_reason"].as_str()), (Some(true), Some("@lead"), Some("dismissed on GitHub")));
    assert_eq!(kinds().await, vec!["needs_approval"]);
    // .dismissed for a review roll never saw: nothing.
    send("pull_request_review", review("dismissed", 802, user("octo"), "dismissed", Some("OWNER"), &feature_sha)).await;
    assert!(by_ext(&reviews().await, 802).is_none());
    // .edited for a review roll never saw (submitted while it wasn't listening): recorded.
    send("pull_request_review", review("edited", 803, user("late"), "approved", Some("MEMBER"), &feature_sha)).await;
    assert_eq!(by_ext(&reviews().await, 803).unwrap()["verdict"], "approve");
    assert!(kinds().await.is_empty());
    send("pull_request_review", review("dismissed", 803, user("late"), "dismissed", Some("MEMBER"), &feature_sha)).await;

    // A bot's approval is kept as one whatever its association, and counts only with
    // count_ai_approval; a bot's change request blocks.
    send("pull_request_review", review("submitted", 804, bot("greptile-apps[bot]"), "approved", Some("NONE"), &feature_sha)).await;
    assert_eq!(by_ext(&reviews().await, 804).unwrap()["verdict"], "approve");
    assert_eq!(kinds().await, vec!["needs_approval"]);
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "count_ai_approval": true }))).await;
    assert!(kinds().await.is_empty());
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "count_ai_approval": false }))).await;
    send("pull_request_review", review("submitted", 805, bot("coderabbitai[bot]"), "changes_requested", None, &feature_sha)).await;
    assert_eq!(kinds().await, vec!["needs_approval", "changes_requested"]);
    send("pull_request_review", review("dismissed", 805, bot("coderabbitai[bot]"), "dismissed", None, &feature_sha)).await;

    // Reviews of a commit that isn't the change's head are stale; dismiss_stale decides.
    let unknown = "ab".repeat(20);
    send("pull_request_review", review("submitted", 806, user("maint"), "approved", Some("COLLABORATOR"), &main_sha)).await;
    send("pull_request_review", review("submitted", 807, user("maint2"), "approved", Some("COLLABORATOR"), &unknown)).await;
    let rs = reviews().await;
    for rid in [806, 807] {
        let v = by_ext(&rs, rid).unwrap();
        assert_eq!((v["revision"].as_u64(), v["stale"].as_bool()), (Some(0), Some(true)), "{v}");
    }
    assert_eq!(kinds().await, vec!["needs_approval"]);
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "dismiss_stale": false }))).await;
    assert!(kinds().await.is_empty());
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "dismiss_stale": true, "required_approvals": 0 }))).await;

    // A review on a pull request roll has no change for: ignored.
    let before = reviews().await.len();
    let mut other = review("submitted", 808, user("lead"), "approved", Some("OWNER"), &feature_sha);
    other["pull_request"] = pr_json(&g.mock, 99, "nope", &feature_sha, &main_sha);
    send("pull_request_review", other).await;
    assert_eq!(reviews().await.len(), before);

    // pull_request_review_comment.created: on the base side (LEFT) → old; without a line (already
    // outdated on GitHub) → outdated; .edited and .deleted of comments roll never saw do nothing.
    send("pull_request_review_comment", comment("created", 900, json!({ "side": "LEFT", "path": "README.md" }))).await;
    send("pull_request_review_comment", comment("created", 901, json!({ "line": null, "original_line": 1 }))).await;
    send("pull_request_review_comment", comment("edited", 999, json!({}))).await;
    send("pull_request_review_comment", comment("deleted", 998, json!({}))).await;
    let ts = a.ok("GET", &format!("/v1/code/changes/{id}/threads"), None).await;
    let ts = ts.as_array().unwrap();
    assert_eq!(ts.len(), 2, "{ts:?}");
    let t900 = ts.iter().find(|t| t["comments"][0]["body"] == "comment 900").unwrap();
    let t901 = ts.iter().find(|t| t["comments"][0]["body"] == "comment 901").unwrap();
    assert_eq!((t900["side"].as_str(), t900["path"].as_str(), t900["outdated"].as_bool()), (Some("old"), Some("README.md"), Some(false)));
    assert_eq!((t901["outdated"].as_bool(), t901["line"].as_u64(), t901["review"].clone()), (Some(true), Some(1), Value::Null));
    let thread_of = |tid: Value| {
        let a = &a;
        async move { a.ok("GET", &format!("/v1/code/threads/{}", tid.as_str().unwrap()), None).await }
    };

    // pull_request_review_thread: resolved and unresolved on GitHub follow in roll, and decide
    // require_resolved_threads; roll's own events and unknown threads are ignored.
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "require_resolved_threads": true }))).await;
    assert_eq!(kinds().await, vec!["unresolved_threads"]);
    send("pull_request_review_thread", thread("resolved", 900, user("octo"))).await;
    send("pull_request_review_thread", thread("resolved", 901, bot("roll-test[bot]"))).await;
    send("pull_request_review_thread", thread("resolved", 12_345, user("octo"))).await;
    assert_eq!(thread_of(t900["id"].clone()).await["resolved"], true);
    assert_eq!(thread_of(t901["id"].clone()).await["resolved"], false, "roll's own resolution events are ignored");
    assert_eq!(kinds().await, vec!["unresolved_threads"]);
    send("pull_request_review_thread", thread("resolved", 901, user("octo"))).await;
    assert!(kinds().await.is_empty());
    send("pull_request_review_thread", thread("unresolved", 900, user("octo"))).await;
    let t = thread_of(t900["id"].clone()).await;
    assert_eq!((t["resolved"].as_bool(), t["resolved_by"].clone()), (Some(false), Value::Null));
    assert_eq!(kinds().await, vec!["unresolved_threads"]);
    send("pull_request_review_thread", thread("unresolved", 12_345, user("octo"))).await;
    // Resolution GitHub reported isn't sent back to it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!g.mock.calls.lock().iter().any(|(m, p, _)| m == "GRAPHQL" && p != "reviewThreads"), "nothing echoed to GitHub");
}

const ZERO: &str = "0000000000000000000000000000000000000000";

/// Connect acme/app (installation 7) and wait for the import.
async fn connect(a: &App) -> String {
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let repo = a
        .ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } })))
        .await;
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
    repo["id"].as_str().unwrap().to_string()
}

fn quiet_mirror() -> MirrorConfig {
    MirrorConfig { debounce: Duration::from_secs(600), max_delay: Duration::from_secs(600), ..fast_mirror() }
}

fn rev(home: &std::path::Path, w: &std::path::Path, r: &str) -> String {
    git(home, w, &["rev-parse", r]).trim().to_string()
}

/// A change's head as a git commit id.
fn head_git(a: &App, repo_id: &str, c: &Value) -> String {
    let cs = a.code.store.resolve(repo_id, c["head"].as_str().unwrap()).unwrap().unwrap();
    a.code.store.derive_git(repo_id, &cs).unwrap().0.hex()
}

fn mark(a: &App, key: &str) -> Option<String> {
    a.code.db.sql().query_row("SELECT value FROM github_marks WHERE key = ?", [key], |r| r.get(0)).ok()
}

/// A pull request into another branch than the default one (a stack's upper pull request, one
/// into a release branch) is a change with its base branch kept: its base is where it left that
/// branch, roll never lands it (no queue, no bypass: GitHub merges it), a fork's is as untrusted
/// as any, the reconcile brings in one no delivery told of, and retargeted on GitHub the same
/// change follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_request_into_another_branch_is_a_change_its_host_lands() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    // A stack on `feature`: `upper`, and beside it `upper2` and a fork's `upper3`.
    for b in ["upper", "upper2", "upper3"] {
        git(home, &w, &["checkout", "-qb", b, "feature"]);
        write(&w, &format!("{b}.txt"), "stacked\n");
        git(home, &w, &["add", "-A"]);
        git(home, &w, &["commit", "-qm", &format!("{b} work")]);
    }
    git(home, &w, &["checkout", "-q", "main"]);
    git(home, &w, &["push", "-q", "origin", "upper", "upper2", "upper3"]);
    let (main_sha, feature_sha) = (rev(home, &w, "main"), rev(home, &w, "feature"));
    let a = app(None);
    enable(&a, &g, quiet_mirror());
    let a = &a;
    let repo_id = connect(a).await;
    let into_feature = |n: u64, branch: &str| {
        let mut pr = pr_json(&g.mock, n, branch, &rev(home, &w, branch), &feature_sha);
        pr["base"]["ref"] = json!("feature");
        pr
    };
    let pr_ev = |action: &str, pr: &Value| json!({ "action": action, "number": pr["number"], "pull_request": pr, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    let of = |n: u64| async move { a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().filter(|c| c["github_pr"] == n).cloned().collect::<Vec<_>>() };
    let git_of = |cs: &Value| a.code.store.derive_git(&repo_id, &a.code.store.resolve(&repo_id, cs.as_str().unwrap()).unwrap().unwrap()).unwrap().0.hex();
    let blocked = |c: &Value, kind: &str| c["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == kind);

    // Opened into `feature`: a change, its base where it left `feature` (its own commit only).
    let mut pr4 = into_feature(4, "upper");
    g.mock.pulls.lock().insert(4, pr4.clone());
    assert_eq!(hook(a, "pull_request", "s-1", &pr_ev("opened", &pr4), SECRET).await, StatusCode::OK);
    let c4 = of(4).await.pop().expect("a change for the pull request into feature");
    assert_eq!((c4["base_branch"].as_str(), c4["trusted"].as_bool(), c4["state"].as_str()), (Some("feature"), Some(true), Some("open")), "{c4}");
    assert_eq!(git_of(&c4["base"]), feature_sha, "it left feature, not main");
    let said = c4["blockers"].as_array().unwrap().iter().find(|b| b["kind"] == "base_branch").unwrap_or_else(|| panic!("{c4}"))["message"].as_str().unwrap().to_string();
    assert!(said.contains("into feature, not main") && said.contains("GitHub"), "{said}");

    // roll doesn't land it: not by hand, not through the queue, not with an admin's bypass of
    // a queue repo's queue (which lands on the default branch).
    let id = c4["id"].as_str().unwrap().to_string();
    let land = |body: Option<Value>| {
        let path = format!("/v1/code/changes/{id}/land");
        async move { a.req("POST", &path, body, None).await }
    };
    let (s, b) = land(None).await;
    assert_eq!((s, b["blockers"][0]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("base_branch")), "{b}");
    a.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "land_policy": "queue" }))).await;
    for body in [None, Some(json!({ "bypass": true }))] {
        let (s, b) = land(body.clone()).await;
        assert_eq!((s, b["blockers"][0]["kind"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("base_branch")), "{body:?}: {b}");
    }
    assert_eq!(a.req("POST", &format!("/v1/code/changes/{id}/enqueue"), None, None).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    // Landing its head on main by hand is another change, into main: never this one, queued.
    a.ok("POST", "/v1/code/repos/acme/app/queue/pause", None).await;
    let (s, queued) = a.req("POST", "/v1/code/repos/acme/app/land", Some(json!({ "changeset": c4["head"] })), None).await;
    assert_eq!((s, queued["change"]["id"] != id.as_str(), queued["change"]["base_branch"].is_null()), (StatusCode::ACCEPTED, true, true), "{queued}");
    a.ok("POST", &format!("/v1/code/changes/{}/close", queued["change"]["id"].as_str().unwrap()), None).await;
    assert_eq!(of(4).await.pop().unwrap()["state"], "open", "the pull request's change is where it was");
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], main_sha.as_str(), "nothing landed on main");
    a.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "land_policy": "post_merge" }))).await;

    // One no delivery told of: the reconcile brings it in, once.
    g.mock.pulls.lock().insert(6, into_feature(6, "upper2"));
    assert_eq!(a.code.github_reconcile_now(&repo_id).await.unwrap().pulls, 1);
    assert_eq!(of(6).await.pop().expect("the reconcile's change")["base_branch"], "feature");
    assert_eq!(a.code.github_reconcile_now(&repo_id).await.unwrap().pulls, 0, "a second look finds nothing new");

    // A fork's into another branch: untrusted until a writer approves its head, like any fork's.
    let mut pr8 = into_feature(8, "upper3");
    pr8["head"]["repo"] = json!({ "id": 99, "name": "app", "full_name": "eve/app", "private": false, "default_branch": "main", "fork": true,
        "owner": { "login": "eve", "id": 99, "type": "User" }, "clone_url": format!("{}/git/acme/app.git", g.base), "html_url": "https://github.com/eve/app" });
    g.mock.pulls.lock().insert(8, pr8.clone());
    assert_eq!(hook(a, "pull_request", "s-2", &pr_ev("opened", &pr8), SECRET).await, StatusCode::OK);
    let c8 = of(8).await.pop().expect("the fork's change");
    assert_eq!((c8["base_branch"].as_str(), c8["trusted"].as_bool(), c8["run_approved"].as_bool()), (Some("feature"), Some(false), Some(false)), "{c8}");
    assert!(blocked(&c8, "untrusted") && blocked(&c8, "base_branch"), "{c8}");

    // Retargeted to main on GitHub (as when the branch under it merges): the same change, into
    // the default branch now, its base where it left main, and landable like any other.
    pr4["base"] = json!({ "ref": "main", "sha": main_sha, "repo": repo_json(&g.mock) });
    g.mock.pulls.lock().insert(4, pr4.clone());
    assert_eq!(hook(a, "pull_request", "s-3", &pr_ev("edited", &pr4), SECRET).await, StatusCode::OK);
    let all = of(4).await;
    assert_eq!((all.len(), all[0]["id"].as_str(), all[0]["base_branch"].is_null(), all[0]["revision"].as_u64()), (1, Some(id.as_str()), true, Some(1)), "{all:?}");
    assert!(!blocked(&all[0], "base_branch"), "{all:?}");
    assert_eq!(git_of(&all[0]["base"]), main_sha, "it left main now");
    let events = a.ok("GET", &format!("/v1/code/changes/{id}/events"), None).await;
    let moved: Vec<&Value> = events.as_array().unwrap().iter().filter(|e| e["kind"] == "retargeted").collect();
    assert_eq!((moved.len(), moved[0]["data"]["from"].as_str(), moved[0]["data"]["to"].as_str()), (1, Some("feature"), Some("main")), "{events}");
    // And back into `feature`: it follows again, and is its host's to land again.
    pr4["base"] = json!({ "ref": "feature", "sha": feature_sha, "repo": repo_json(&g.mock) });
    g.mock.pulls.lock().insert(4, pr4.clone());
    assert_eq!(hook(a, "pull_request", "s-4", &pr_ev("edited", &pr4), SECRET).await, StatusCode::OK);
    let c4 = of(4).await.pop().unwrap();
    assert_eq!((c4["base_branch"].as_str(), git_of(&c4["base"])), (Some("feature"), feature_sha.clone()), "{c4}");

    // Merged on GitHub into `feature`: landed where it was for, its base branch kept, main as it was.
    pr4["state"] = json!("closed");
    pr4["merged"] = json!(true);
    pr4["merged_at"] = json!("2026-12-17T10:00:00Z");
    assert_eq!(hook(a, "pull_request", "s-5", &pr_ev("closed", &pr4), SECRET).await, StatusCode::OK);
    let c4 = of(4).await.pop().unwrap();
    assert_eq!((c4["state"].as_str(), c4["base_branch"].as_str()), (Some("landed"), Some("feature")), "{c4}");
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], main_sha.as_str());
}

/// Push webhooks beyond the default branch's fast-forward and merge: a pushed branch opens its
/// change and later pushes revise it (a repeat doesn't), deleting the branch closes it (unless a
/// PR owns it), tags (annotated and lightweight) come and go, roll's own bot echo is ignored, a
/// rewritten default branch pauses the mirror, and pushes to repos roll doesn't know do nothing.
/// The mirror reports `pending` while roll is ahead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_webhooks_for_branches_tags_and_echoes() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &rev(home, &w, "feature"), &rev(home, &w, "main")));
    let a = app(None);
    enable(&a, &g, quiet_mirror());
    let repo_id = connect(&a).await;
    until("PR import", || async { imported(&a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await[0]["id"].as_str().unwrap().to_string();
    let push = |r: &str, before: &str, after: &str, sender: &str| {
        json!({
            "ref": r, "before": before, "after": after, "created": before == ZERO, "deleted": after == ZERO,
            "repository": repo_json(&g.mock), "sender": { "login": sender, "id": 5 }, "installation": { "id": INSTALLATION },
        })
    };
    let mirror = || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["github"]["mirror"].clone() };

    // roll lands; the quiet mirror hasn't pushed it: pending, one behind.
    until("mirror ok after the import", || async { mirror().await["state"] == "ok" }).await;
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "roll ahead", "files": { "ahead.txt": { "content": "a\n" } } }))).await;
    until("mirror pending", || async {
        let m = mirror().await;
        m["state"] == "pending" && m["behind"].as_u64().unwrap_or(0) >= 1 && m["error"].is_null()
    })
    .await;

    // A branch pushed to GitHub opens a change from its commit.
    git(home, &w, &["checkout", "-qb", "agent/x"]);
    write(&w, "agent.txt", "one\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "agent work", "-m", "the body"]);
    git(home, &w, &["push", "-q", "origin", "agent/x"]);
    let x1 = rev(home, &w, "agent/x");
    assert_eq!(hook(&a, "push", "b-1", &push("refs/heads/agent/x", ZERO, &x1, "human"), SECRET).await, StatusCode::OK);
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let cx = changes.as_array().unwrap().iter().find(|c| c["branch"] == "agent/x").cloned().expect("a change for the pushed branch");
    assert_eq!((cx["title"].as_str(), cx["body"].as_str(), cx["author"].as_str()), (Some("agent work"), Some("the body"), Some("human")));
    assert_eq!(head_git(&a, &repo_id, &cx), x1);
    let cx_id = cx["id"].as_str().unwrap().to_string();
    // Another push revises it; the same head again doesn't.
    write(&w, "agent.txt", "two\n");
    git(home, &w, &["commit", "-qam", "agent work v2"]);
    git(home, &w, &["push", "-q", "origin", "agent/x"]);
    let x2 = rev(home, &w, "agent/x");
    assert_eq!(hook(&a, "push", "b-2", &push("refs/heads/agent/x", &x1, &x2, "human"), SECRET).await, StatusCode::OK);
    let cx = a.ok("GET", &format!("/v1/code/changes/{cx_id}"), None).await;
    assert_eq!((cx["revision"].as_u64(), head_git(&a, &repo_id, &cx)), (Some(2), x2.clone()));
    assert_eq!(hook(&a, "push", "b-3", &push("refs/heads/agent/x", &x1, &x2, "human"), SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{cx_id}"), None).await["revision"], 2);
    // Deleting the branch closes its change and drops the ref.
    git(home, &w, &["checkout", "-q", "main"]);
    git(home, &w, &["push", "-q", "origin", ":agent/x"]);
    assert_eq!(hook(&a, "push", "b-4", &push("refs/heads/agent/x", &x2, ZERO, "human"), SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{cx_id}"), None).await["state"], "closed");
    let ref_names = || async {
        a.ok("GET", "/v1/code/repos/acme/app/refs", None).await.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert!(!ref_names().await.iter().any(|n| n.ends_with("agent/x")));
    // A branch that a PR owns: the ref goes, the change stays (the PR decides).
    assert_eq!(hook(&a, "push", "b-5", &push("refs/heads/feature", &rev(home, &w, "feature"), ZERO, "human"), SECRET).await, StatusCode::OK);
    assert!(!ref_names().await.iter().any(|n| n == "feature"));
    assert_eq!(a.ok("GET", &format!("/v1/code/changes/{c3}"), None).await["state"], "open");

    // Tags: annotated and lightweight, created and deleted.
    git(home, &w, &["tag", "-a", "v2", "-m", "release 2"]);
    git(home, &w, &["tag", "v3"]);
    git(home, &w, &["push", "-q", "origin", "v2", "v3"]);
    let (v2, v3) = (rev(home, &w, "v2"), rev(home, &w, "v3"));
    assert_ne!(v2, v3, "v2 is a tag object");
    assert_eq!(hook(&a, "push", "t-1", &push("refs/tags/v2", ZERO, &v2, "human"), SECRET).await, StatusCode::OK);
    assert_eq!(hook(&a, "push", "t-2", &push("refs/tags/v3", ZERO, &v3, "human"), SECRET).await, StatusCode::OK);
    let names = ref_names().await;
    assert!(names.iter().any(|n| n.ends_with("v2")) && names.iter().any(|n| n.ends_with("v3")), "{names:?}");
    assert_eq!(hook(&a, "push", "t-3", &push("refs/tags/v2", &v2, ZERO, "human"), SECRET).await, StatusCode::OK);
    let names = ref_names().await;
    assert!(!names.iter().any(|n| n.ends_with("v2")) && names.iter().any(|n| n.ends_with("v3")), "{names:?}");

    // roll's own push coming back isn't ingested (here GitHub's main even has a commit roll lacks).
    let roll_head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].clone();
    let main_before = rev(home, &w, "main");
    write(&w, "bot.txt", "bot\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "as the bot"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let bot = rev(home, &w, "main");
    assert_eq!(hook(&a, "push", "e-1", &push("refs/heads/main", &main_before, &bot, "roll-test[bot]"), SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], roll_head);
    assert_eq!(a.raw("GET", "/v1/code/repos/acme/app/blob/main/bot.txt", None, None).await.0, StatusCode::NOT_FOUND);

    // A push to a repository roll doesn't have connected: nothing.
    let mut other = push("refs/heads/main", &main_before, &bot, "human");
    other["repository"]["full_name"] = json!("acme/other");
    other["repository"]["name"] = json!("other");
    assert_eq!(hook(&a, "push", "o-1", &other, SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], roll_head);

    // GitHub's main rewritten (no common history): the mirror pauses and says why.
    git(home, &w, &["checkout", "-q", "--orphan", "fresh"]);
    git(home, &w, &["rm", "-rqf", "."]);
    write(&w, "fresh.txt", "fresh\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "start over"]);
    // (The mock refuses unrelated history on an existing ref; GitHub only needs to serve it.)
    git(home, &w, &["push", "-q", "origin", "fresh"]);
    let fresh = rev(home, &w, "fresh");
    let mut forced = push("refs/heads/main", &bot, &fresh, "human");
    forced["forced"] = json!(true);
    assert_eq!(hook(&a, "push", "r-1", &forced, SECRET).await, StatusCode::OK);
    until("mirror paused on rewritten history", || async {
        let m = mirror().await;
        m["state"] == "paused" && m["error"].as_str().is_some_and(|e| e.contains("rewritten"))
    })
    .await;
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], roll_head, "nothing was landed");
}

/// roll secrets for acme/app (until the flag says it's on no project): STRIPE_KEY in production
/// holds [`PUSHED`]. Records each push it was asked about and what it found (as roll secrets
/// reports a leak). It doesn't answer for the ref in the last.
#[derive(Default)]
struct PushSecrets(Mutex<Vec<Asked>>, std::sync::atomic::AtomicBool, Mutex<Option<String>>);

/// (repo, installation, pusher, ref, keys found).
type Asked = (String, String, Option<String>, String, Vec<String>);

const PUSHED: &str = "sk_live_51Hx9Q2pushedROLL";

#[async_trait::async_trait]
impl code_control::SecretEnv for PushSecrets {
    async fn for_repo(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("not in this test")
    }
    async fn for_owner(&self, _: &str, _: &str, _: &str, _: &str, _: code_control::Asker<'_>) -> anyhow::Result<code_control::Revealed> {
        anyhow::bail!("not in this test")
    }
    async fn leaks(&self, _: &str, _: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        Ok(Vec::new())
    }
    async fn scans_pushes(&self, repo: &str) -> anyhow::Result<bool> {
        Ok(repo == "acme/app" && !self.1.load(std::sync::atomic::Ordering::SeqCst))
    }
    async fn scan_push(&self, repo: &str, push: &code_control::PushScan, candidates: Vec<String>) -> anyhow::Result<Vec<code_control::FoundLeak>> {
        anyhow::ensure!(self.2.lock().as_deref() != Some(push.r#ref.as_str()), "roll secrets doesn't answer");
        let found: Vec<code_control::FoundLeak> = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| *c == PUSHED)
            .map(|(index, _)| code_control::FoundLeak { index, key: "STRIPE_KEY".into(), environment: "production".into(), folder: "/".into(), rotatable: false })
            .collect();
        self.0.lock().push((repo.to_string(), push.principal.clone(), push.pusher.clone(), push.r#ref.clone(), found.iter().map(|l| l.key.clone()).collect()));
        Ok(found)
    }
}

/// One commit pushed to a branch and to the default branch: each push is read by itself (the branch's adds nothing that the default
/// branch hasn't by then), and the commit's one check fails if either does, whichever is read last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_on_two_branches_has_the_check_of_both() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let a = common::app_with(|c| c.review_app_retry_ms = 50);
    let secrets = Arc::new(PushSecrets::default());
    a.code.set_secret_env(secrets.clone());
    enable(&a, &g, quiet_mirror());
    connect(&a).await;
    write(&w, "vendor.js", &format!("const stripe = \"{PUSHED}\";\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "vendor"]);
    git(home, &w, &["push", "-q", "origin", "main", "main:both", "main:later"]);
    let (before, at) = (rev(home, &w, "main~1"), rev(home, &w, "main"));
    let push = |to: &str, before: &str| {
        json!({
            "ref": format!("refs/heads/{to}"), "before": before, "after": at, "created": before == ZERO,
            "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
        })
    };
    // What the commit's check was said to be, each time.
    let said = || -> Vec<String> { g.mock.calls.lock().iter().filter(|(_, p, b)| p.contains("/check-runs") && b["output"]["title"].as_str().is_some_and(|t| t.starts_with("Adds "))).map(|(_, _, b)| b["conclusion"].as_str().unwrap().to_string()).collect() };
    *secrets.2.lock() = Some("refs/heads/main".into());
    assert_eq!(hook(&a, "push", "b-main", &push("main", &before), SECRET).await, StatusCode::OK);
    until("roll's main moved", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"] == at.as_str() }).await;
    assert_eq!(hook(&a, "push", "b-both", &push("both", ZERO), SECRET).await, StatusCode::OK);
    until("the branch's check", || async { !said().is_empty() }).await;
    assert_eq!(said(), ["success"]);
    *secrets.2.lock() = None;
    until("the default branch's check", || async { said().len() == 2 }).await;
    assert_eq!(said(), ["success", "failure"]);
    assert_eq!(hook(&a, "push", "b-later", &push("later", ZERO), SECRET).await, StatusCode::OK);
    until("another branch's check", || async { said().len() == 3 }).await;
    assert_eq!(said(), ["success", "failure", "failure"]);
}

/// GitHub.com runs no pre-receive hook: a push that adds a production value is scanned after it
/// by the App's installation (a scanner of the repo's project), reported to roll secrets as a
/// leak, and its commit gets a failing `roll secrets` check run naming the file, line, key and
/// environment, never the value; a push that takes it out of the branch passes. Once the repo is
/// on no project, a push of a roll token still goes to roll's access service (revoked), with no
/// check run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_to_github_that_adds_a_value_fails_its_check_and_reports_the_leak() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    let secrets = Arc::new(PushSecrets::default());
    a.code.set_secret_env(secrets.clone());
    enable(&a, &g, quiet_mirror());
    connect(&a).await;
    let push = |before: &str, after: &str| {
        json!({
            "ref": "refs/heads/pay", "before": before, "after": after, "created": before == ZERO,
            "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
        })
    };
    let check = |sha: String| {
        let m = g.mock.clone();
        async move {
            let runs: Vec<(String, Value)> = m.calls.lock().iter().filter(|(_, p, _)| p.contains("/check-runs")).map(|(_, p, b)| (p.clone(), b.clone())).collect();
            let id = runs.iter().find(|(_, b)| b["name"] == "roll secrets" && b["head_sha"] == sha.as_str()).map(|(_, b)| b.clone());
            id.filter(|b| b["status"] == "completed")
        }
    };

    git(home, &w, &["checkout", "-qb", "pay"]);
    write(&w, "config.js", &format!("export const port = 8080;\nconst stripe = \"{PUSHED}\";\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "pay"]);
    git(home, &w, &["push", "-q", "origin", "pay"]);
    let leaked = rev(home, &w, "pay");
    assert_eq!(hook(&a, "push", "s-1", &push(ZERO, &leaked), SECRET).await, StatusCode::OK);
    until("the leak's check run", || async { check(leaked.clone()).await.is_some() }).await;
    let run = check(leaked.clone()).await.unwrap();
    assert_eq!(run["conclusion"], "failure", "{run}");
    assert_eq!(run["output"]["title"], "Adds the value of STRIPE_KEY");
    let summary = run["output"]["summary"].as_str().unwrap();
    assert!(summary.contains(&format!("- `config.js:2` STRIPE_KEY (production) in {}", &leaked[..7])), "{summary}");
    assert!(!run.to_string().contains(PUSHED), "never the value: {run}");
    assert_eq!(secrets.0.lock()[0], ("acme/app".to_string(), format!("github:{INSTALLATION}"), Some("human".to_string()), "refs/heads/pay".to_string(), vec!["STRIPE_KEY".to_string()]));

    // Taken out of the branch: the next push's check passes (the branch since its merge base adds
    // nothing any more, and neither does the new commit).
    write(&w, "config.js", "export const port = 8080;\nconst stripe = process.env.STRIPE_KEY;\n");
    git(home, &w, &["commit", "-qam", "read it from the environment"]);
    git(home, &w, &["push", "-q", "origin", "pay"]);
    let fixed = rev(home, &w, "pay");
    assert_eq!(hook(&a, "push", "s-2", &push(&leaked, &fixed), SECRET).await, StatusCode::OK);
    until("the fix's check run", || async { check(fixed.clone()).await.is_some() }).await;
    let run = check(fixed.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("success"), Some("Adds no value of roll secrets")), "{run}");
    assert_eq!(secrets.0.lock().last().unwrap().4, Vec::<String>::new());

    // The default branch moves on (with a value of its own), and the branch merges it: the branch
    // left the default branch at what it merged, so the default branch's lines aren't the
    // branch's (a first-parent walk went back to where it was first cut and read them).
    git(home, &w, &["checkout", "-q", "main"]);
    write(&w, "vendor.js", &format!("const stripe = \"{PUSHED}\";\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "vendor"]);
    let (main_before, main_after) = (rev(home, &w, "main~1"), rev(home, &w, "main"));
    git(home, &w, &["push", "-q", "origin", "main"]);
    let main_push = json!({
        "ref": "refs/heads/main", "before": main_before, "after": main_after, "created": false,
        "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
    });
    assert_eq!(hook(&a, "push", "s-main", &main_push, SECRET).await, StatusCode::OK);
    until("roll's main moved", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"] == main_after.as_str() }).await;
    git(home, &w, &["checkout", "-q", "pay"]);
    git(home, &w, &["merge", "-q", "--no-edit", "main"]);
    git(home, &w, &["push", "-q", "origin", "pay"]);
    let merged = rev(home, &w, "pay");
    assert_eq!(hook(&a, "push", "s-merge", &push(&fixed, &merged), SECRET).await, StatusCode::OK);
    until("the merge's check run", || async { check(merged.clone()).await.is_some() }).await;
    let run = check(merged.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("success"), Some("Adds no value of roll secrets")), "{run}");

    // A branch whose work came to the default branch squashed keeps its own commits: what those have as the default branch has it
    // isn't this push's. And one file may hold more than roll secrets is asked about at a time.
    let old_push = |before: &str, after: &str| {
        let mut p = push(before, after);
        p["ref"] = json!("refs/heads/old");
        p
    };
    git(home, &w, &["checkout", "-qb", "old", &main_before]);
    write(&w, "vendor.js", &format!("// work in progress\nconst stripe = \"{PUSHED}\";\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "vendor, first"]);
    write(&w, "vendor.js", &format!("const stripe = \"{PUSHED}\";\n"));
    git(home, &w, &["commit", "-qam", "vendor, as it was squashed"]);
    git(home, &w, &["merge", "-q", "--no-edit", "main"]);
    git(home, &w, &["push", "-q", "origin", "old"]);
    let old = rev(home, &w, "old");
    assert_eq!(hook(&a, "push", "s-old", &old_push(ZERO, &old), SECRET).await, StatusCode::OK);
    until("the squashed branch's check run", || async { check(old.clone()).await.is_some() }).await;
    let run = check(old.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("success"), Some("Adds no value of roll secrets")), "{run}");
    assert!(run["output"]["summary"].as_str().unwrap().contains("3 new commits"), "{run}");
    let many: String = (1..=25_000u128).map(|n| format!("{:032x}\n", n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))).collect();
    write(&w, "many.txt", &format!("{many}{PUSHED}\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "many"]);
    git(home, &w, &["push", "-q", "origin", "old"]);
    let filled = rev(home, &w, "old");
    assert_eq!(hook(&a, "push", "s-many", &old_push(&old, &filled), SECRET).await, StatusCode::OK);
    until("the long file's check run", || async { check(filled.clone()).await.is_some() }).await;
    let run = check(filled.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("failure"), Some("Adds the value of STRIPE_KEY")), "{run}");
    assert!(run["output"]["summary"].as_str().unwrap().contains("- `many.txt:25001` STRIPE_KEY (production)"), "{run}");
    // Past what a push's check reads, its title says that it isn't whole.
    let more: String = (1..=120_000u128).map(|n| format!("{:032x}\n", n.wrapping_mul(0xd1b5_4a32_d192_ed03_9e37_79b9_7f4a_7c15))).collect();
    write(&w, "many.txt", &more);
    git(home, &w, &["commit", "-qam", "more"]);
    git(home, &w, &["push", "-q", "origin", "old"]);
    let more = rev(home, &w, "old");
    assert_eq!(hook(&a, "push", "s-more", &old_push(&filled, &more), SECRET).await, StatusCode::OK);
    until("the longest file's check run", || async { check(more.clone()).await.is_some() }).await;
    let run = check(more.clone()).await.unwrap();
    assert!(run["conclusion"] == "failure" && run["output"]["title"].as_str().unwrap().starts_with("Incomplete: "), "{run}");
    assert!(run["output"]["summary"].as_str().unwrap().contains("past 100000 candidates"), "{run}");

    // One of more commits than a delivery reads by itself is read apart, all of it, and its check comes when that's over: the
    // value is in the oldest of them only.
    let mut stream = String::new();
    for n in 0..1100 {
        let text = if n == 0 { format!("const stripe = \"{PUSHED}\";\n") } else { format!("// {n}\n") };
        let from = if n == 0 { format!("from {main_after}\n") } else { String::new() };
        stream.push_str(&format!("commit refs/heads/long\ncommitter ada <ada@example.com> {} +0000\ndata 1\nx\n{from}M 100644 inline long.js\ndata {}\n{text}\n", 1_790_000_000 + n, text.len()));
    }
    let mut import = std::process::Command::new("git").current_dir(&w).args(["fast-import", "--quiet"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(import.stdin.as_mut().unwrap(), stream.as_bytes()).unwrap();
    assert!(import.wait().unwrap().success());
    git(home, &w, &["push", "-q", "origin", "long"]);
    let long = rev(home, &w, "long");
    let mut long_push = push(ZERO, &long);
    long_push["ref"] = json!("refs/heads/long");
    assert_eq!(hook(&a, "push", "s-long", &long_push, SECRET).await, StatusCode::OK);
    until("the large push's check run", || async { check(long.clone()).await.is_some() }).await;
    let run = check(long.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("failure"), Some("Adds the value of STRIPE_KEY")), "{run}");
    assert!(run["output"]["summary"].as_str().unwrap().contains("- `long.js:1` STRIPE_KEY (production) in "), "{run}");

    // An orphan branch shares no history with the default branch: there's no "since", so all its
    // tree holds is its own. A clean one passes, saying so; once it holds a value, a later clean
    // push still fails.
    let pages_push = |before: &str, after: &str| {
        json!({
            "ref": "refs/heads/pages", "before": before, "after": after, "created": before == ZERO,
            "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
        })
    };
    git(home, &w, &["checkout", "-q", "--orphan", "pages"]);
    git(home, &w, &["rm", "-rqf", "."]);
    write(&w, "index.html", "<h1>docs</h1>\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "pages"]);
    git(home, &w, &["push", "-q", "origin", "pages"]);
    let pages = rev(home, &w, "pages");
    assert_eq!(hook(&a, "push", "s-orphan", &pages_push(ZERO, &pages), SECRET).await, StatusCode::OK);
    until("the orphan's check run", || async { check(pages.clone()).await.is_some() }).await;
    let run = check(pages.clone()).await.unwrap();
    assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("success"), Some("Adds no value of roll secrets")), "{run}");
    assert!(run["output"]["summary"].as_str().unwrap().contains("shares no history with the default branch"), "{run}");
    let mut before = pages;
    for (i, (file, text)) in [("pay.js", format!("const stripe = \"{PUSHED}\";\n")), ("about.html", "<h1>about</h1>\n".to_string())].into_iter().enumerate() {
        write(&w, file, &text);
        git(home, &w, &["add", "-A"]);
        git(home, &w, &["commit", "-qm", file]);
        git(home, &w, &["push", "-q", "origin", "pages"]);
        let after = rev(home, &w, "pages");
        assert_eq!(hook(&a, "push", &format!("s-orphan-{i}"), &pages_push(&before, &after), SECRET).await, StatusCode::OK);
        until("the orphan's next check run", || async { check(after.clone()).await.is_some() }).await;
        let run = check(after.clone()).await.unwrap();
        assert_eq!((run["conclusion"].as_str(), run["output"]["title"].as_str()), (Some("failure"), Some("Adds the value of STRIPE_KEY")), "push {i}: {run}");
        assert!(run["output"]["summary"].as_str().unwrap().contains("- `pay.js:1` STRIPE_KEY (production)"), "push {i}: {run}");
        before = after;
    }
    git(home, &w, &["checkout", "-q", "pay"]);

    // On no project now: a roll token pushed there is still read, and goes to be revoked.
    secrets.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let s2 = seen.clone();
    a.code.on_leaked_secrets(Arc::new(move |text: String, at: String| {
        s2.lock().push((text, at));
        1
    }));
    let token = "rlt_k7q2m9x4zt3wv8hb6nc5jd2ry7pe4la9suf3gqfake".to_string();
    write(&w, "deploy.sh", &format!("export ROLL_TOKEN={token}\n"));
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "deploy"]);
    git(home, &w, &["push", "-q", "origin", "pay"]);
    let tokened = rev(home, &w, "pay");
    assert_eq!(hook(&a, "push", "s-3", &push(&fixed, &tokened), SECRET).await, StatusCode::OK);
    until("the token handed over", || async { !seen.lock().is_empty() }).await;
    let seen = seen.lock().clone();
    assert!(seen.iter().any(|(text, at)| text.contains(&token) && (at.starts_with("acme/app at ") || at.starts_with("a private repository"))), "{seen:?}");
    assert!(check(tokened.clone()).await.is_none(), "no check run: no project's value to fail it on");
}

/// Pull request and issue actions end to end, the queue included: edits, draft and ready, a
/// close or a draft dequeues a queued change, reopen, merged on GitHub (landed, dequeued, not
/// echoed), PRs into other branches ignored, draft PRs; issues unlabeled, issue events about
/// PRs ignored, closed without a reason; installations suspended, unsuspended, repos removed and
/// added, events for other installations and repos; a repo made private or public with no push;
/// deliveries that fail aren't recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pull_request_issue_and_installation_actions() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let (main_sha, feature_sha) = (rev(home, &w, "main"), rev(home, &w, "feature"));
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = app(None);
    enable(&a, &g, quiet_mirror());
    let a = &a;
    connect(a).await;
    until("PR import", || async { imported(a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await[0]["id"].as_str().unwrap().to_string();
    // Who GitHub says opened it is kept apart from its author: the one roll previews'
    // `skip_authors` trusts to free it from a project's rules.
    assert_eq!(a.code.db.change(&c3).unwrap().unwrap().github_author.as_deref(), Some("octo"));
    let repo = repo_json(&g.mock);
    let inst = json!({ "id": INSTALLATION });
    let pr_ev = |action: &str, pr: &Value| json!({ "action": action, "number": pr["number"], "pull_request": pr, "repository": repo, "installation": inst });
    let change = |id: &str| {
        let path = format!("/v1/code/changes/{id}");
        async move { a.ok("GET", &path, None).await }
    };
    let depth = || async { a.ok("GET", "/v1/code/repos/acme/app/queue", None).await["stats"]["depth"].as_u64().unwrap() };
    let enqueue = |id: &str| {
        let id = id.to_string();
        async move { a.req("POST", &format!("/v1/code/changes/{id}/enqueue"), None, None).await }
    };
    // The queue holds what's enqueued (nothing lands while paused).
    a.ok("POST", "/v1/code/repos/acme/app/queue/pause", None).await;

    // edited: title and body follow; no new revision.
    let mut pr3 = pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha);
    pr3["title"] = json!("Renamed on GitHub");
    pr3["body"] = json!("new body");
    assert_eq!(hook(a, "pull_request", "p-1", &pr_ev("edited", &pr3), SECRET).await, StatusCode::OK);
    let c = change(&c3).await;
    assert_eq!((c["title"].as_str(), c["body"].as_str(), c["revision"].as_u64()), (Some("Renamed on GitHub"), Some("new body"), Some(1)));
    // converted_to_draft / ready_for_review.
    pr3["draft"] = json!(true);
    assert_eq!(hook(a, "pull_request", "p-2", &pr_ev("converted_to_draft", &pr3), SECRET).await, StatusCode::OK);
    assert_eq!(change(&c3).await["draft"], true);
    pr3["draft"] = json!(false);
    assert_eq!(hook(a, "pull_request", "p-3", &pr_ev("ready_for_review", &pr3), SECRET).await, StatusCode::OK);
    assert_eq!(change(&c3).await["draft"], false);
    // Back to draft while queued: it leaves the queue.
    assert_eq!(enqueue(&c3).await.0, StatusCode::ACCEPTED);
    assert_eq!(depth().await, 1);
    pr3["draft"] = json!(true);
    assert_eq!(hook(a, "pull_request", "p-4", &pr_ev("converted_to_draft", &pr3), SECRET).await, StatusCode::OK);
    let c = change(&c3).await;
    assert_eq!((c["state"].as_str(), c["draft"].as_bool(), depth().await), (Some("open"), Some(true), 0));
    // Closed on GitHub while queued: closed, and out of the queue.
    pr3["draft"] = json!(false);
    hook(a, "pull_request", "p-5", &pr_ev("ready_for_review", &pr3), SECRET).await;
    assert_eq!(enqueue(&c3).await.0, StatusCode::ACCEPTED);
    pr3["state"] = json!("closed");
    assert_eq!(hook(a, "pull_request", "p-6", &pr_ev("closed", &pr3), SECRET).await, StatusCode::OK);
    let c = change(&c3).await;
    assert_eq!((c["state"].as_str(), depth().await), (Some("closed"), 0), "{c}");
    assert!(c["queue"].is_null(), "{c}");
    // Reopened: open again.
    pr3["state"] = json!("open");
    assert_eq!(hook(a, "pull_request", "p-7", &pr_ev("reopened", &pr3), SECRET).await, StatusCode::OK);
    assert_eq!(change(&c3).await["state"], "open");
    // synchronize: the PR's new head revises its change.
    git(home, &w, &["checkout", "-q", "feature"]);
    write(&w, "feature.txt", "feature v2\n");
    git(home, &w, &["commit", "-qam", "feature v2"]);
    git(home, &w, &["push", "-q", "origin", "feature"]);
    git(home, &w, &["checkout", "-q", "main"]);
    pr3["head"]["sha"] = json!(rev(home, &w, "feature"));
    assert_eq!(hook(a, "pull_request", "p-12", &pr_ev("synchronize", &pr3), SECRET).await, StatusCode::OK);
    until("revision 2", || async { change(&c3).await["revision"] == 2 }).await;

    // Merged on GitHub while queued: landed, dequeued, and nothing said back to GitHub.
    git(home, &w, &["checkout", "-qb", "topic"]);
    write(&w, "topic.txt", "topic\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "topic work"]);
    git(home, &w, &["push", "-q", "origin", "topic", "side"]);
    git(home, &w, &["checkout", "-q", "main"]);
    let mut pr5 = pr_json(&g.mock, 5, "topic", &rev(home, &w, "topic"), &main_sha);
    g.mock.pulls.lock().insert(5, pr5.clone());
    assert_eq!(hook(a, "pull_request", "p-8", &pr_ev("opened", &pr5), SECRET).await, StatusCode::OK);
    let find = |n: u64| async move { a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == n).cloned() };
    let c5 = find(5).await.expect("PR 5's change")["id"].as_str().unwrap().to_string();
    assert_eq!(enqueue(&c5).await.0, StatusCode::ACCEPTED);
    pr5["state"] = json!("closed");
    pr5["merged"] = json!(true);
    pr5["merged_at"] = json!("2026-10-22T10:00:00Z");
    assert_eq!(hook(a, "pull_request", "p-9", &pr_ev("closed", &pr5), SECRET).await, StatusCode::OK);
    assert_eq!((change(&c5).await["state"].as_str(), depth().await), (Some("landed"), 0));
    // Its head's changeset names it, as one roll landed does (a host's merge leaves no `landed_as`).
    let landed = change(&c5).await;
    let cs = a.ok("GET", &format!("/v1/code/repos/acme/app/changesets/{}", landed["head"].as_str().unwrap()), None).await;
    assert_eq!(cs["change"]["number"], landed["number"], "{cs}");

    // Into another branch: a change of its own beside PR 3's (the same head branch, another
    // base), its base branch kept (`a_pull_request_into_another_branch_is_a_change_its_host_lands`).
    // A draft PR: a draft change.
    let mut pr6 = pr_json(&g.mock, 6, "feature", &feature_sha, &main_sha);
    pr6["base"]["ref"] = json!("release");
    assert_eq!(hook(a, "pull_request", "p-10", &pr_ev("opened", &pr6), SECRET).await, StatusCode::OK);
    let c6 = find(6).await.expect("PR 6's change");
    assert_eq!((c6["base_branch"].as_str(), c6["id"] != c3.as_str(), find(3).await.unwrap()["base_branch"].is_null()), (Some("release"), true, true), "{c6}");
    let mut pr7 = pr_json(&g.mock, 7, "side", &rev(home, &w, "side"), &main_sha);
    pr7["draft"] = json!(true);
    assert_eq!(hook(a, "pull_request", "p-11", &pr_ev("opened", &pr7), SECRET).await, StatusCode::OK);
    let c7 = find(7).await.expect("PR 7's change");
    assert_eq!(c7["draft"], true);
    assert!(c7["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "draft"), "{c7}");
    // Nothing went back to GitHub for any of it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(g.mock.calls.lock().iter().all(|(_, p, _)| !p.contains("/pulls/") && !p.contains("/issues/")), "{:?}", g.mock.calls.lock());

    // Issues: labels set the priority, edited, unlabeled, an issue event about a PR, closed as
    // not planned, reopened, closed with no reason, deleted; comments and unknown events are fine.
    let issue_ev = |action: &str, issue: Value| json!({ "action": action, "issue": issue, "repository": repo, "installation": inst });
    hook(a, "issues", "i-1", &issue_ev("opened", issue_json(9, "Perf", "open", &["P1", "perf"])), SECRET).await;
    let item = || async { a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().iter().find(|w| w["source"] == "github#9").cloned().unwrap() };
    let w9 = item().await;
    assert_eq!((w9["priority"].as_i64(), w9["github_url"].as_str()), (Some(1), Some("https://github.com/acme/app/issues/9")));
    assert_eq!(hook(a, "issues", "i-6", &issue_ev("edited", issue_json(9, "Perf on Safari", "open", &["P1", "perf"])), SECRET).await, StatusCode::OK);
    assert_eq!(item().await["title"], "Perf on Safari");
    assert_eq!(hook(a, "issues", "i-2", &issue_ev("unlabeled", issue_json(9, "Perf", "open", &["perf"])), SECRET).await, StatusCode::OK);
    let w9 = item().await;
    assert_eq!((w9["priority"].as_i64(), w9["labels"].clone()), (Some(2), json!(["perf"])));
    let mut not_planned = issue_json(9, "Perf", "closed", &["perf"]);
    not_planned["state_reason"] = json!("not_planned");
    assert_eq!(hook(a, "issues", "i-7", &issue_ev("closed", not_planned), SECRET).await, StatusCode::OK);
    assert_eq!(item().await["state"], "closed", "not planned closes, it isn't done");
    assert_eq!(hook(a, "issues", "i-8", &issue_ev("reopened", issue_json(9, "Perf", "open", &["perf"])), SECRET).await, StatusCode::OK);
    assert_eq!(item().await["state"], "open", "reopened goes back in the queue");
    let comment = json!({ "action": "created", "issue": issue_json(9, "Perf", "open", &[]), "comment": { "id": 1, "body": "+1", "user": { "login": "octo", "id": 9 }, "html_url": "https://github.com/c/1" }, "repository": repo, "installation": inst });
    assert!(hook(a, "issue_comment", "i-9", &comment, SECRET).await.is_success());
    assert!(hook(a, "star", "i-10", &json!({ "action": "created", "repository": repo }), SECRET).await.is_success());
    let mut about_pr = issue_json(3, "PR 3", "open", &[]);
    about_pr["pull_request"] = json!({ "url": "https://api.github.com/repos/acme/app/pulls/3" });
    assert_eq!(hook(a, "issues", "i-3", &issue_ev("opened", about_pr), SECRET).await, StatusCode::OK);
    assert!(!a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().iter().any(|w| w["source"] == "github#3"));
    assert_eq!(hook(a, "issues", "i-4", &issue_ev("closed", issue_json(9, "Perf", "closed", &["perf"])), SECRET).await, StatusCode::OK);
    assert_eq!(item().await["state"], "done", "closed without a reason is completed");
    assert_eq!(hook(a, "issues", "i-5", &issue_ev("deleted", issue_json(9, "Perf", "closed", &["perf"])), SECRET).await, StatusCode::OK);
    assert_eq!(item().await["state"], "done", "deleted is ignored");

    // Installations: other installations and repos don't matter; suspend / unsuspend; the repo
    // removed from the installation and added back.
    let gh = || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["github"].clone() };
    let account = json!({ "login": "acme", "id": 1, "type": "Organization" });
    let installation = |action: &str, id: u64| json!({ "action": action, "installation": { "id": id, "account": account } });
    let repos = |action: &str, full_name: &str| {
        let mut r = repo_json(&g.mock);
        r["full_name"] = json!(full_name);
        let (added, removed) = if action == "added" { (vec![r], vec![]) } else { (vec![], vec![r]) };
        json!({ "action": action, "installation": { "id": INSTALLATION, "account": account }, "repositories_added": added, "repositories_removed": removed })
    };
    assert_eq!(hook(a, "installation_repositories", "x-1", &repos("removed", "acme/infra"), SECRET).await, StatusCode::OK);
    assert_eq!(hook(a, "installation", "x-2", &installation("deleted", 8), SECRET).await, StatusCode::OK);
    assert_eq!(gh().await["connected"], true);
    assert_eq!(hook(a, "installation", "x-3", &installation("suspend", INSTALLATION), SECRET).await, StatusCode::OK);
    let l = gh().await;
    assert_eq!((l["connected"].as_bool(), l["mirror"]["state"].as_str()), (Some(false), Some("paused")), "{l}");
    assert!(l["mirror"]["error"].as_str().unwrap().contains("suspended"), "{l}");
    assert_eq!(hook(a, "installation", "x-4", &installation("new_permissions_accepted", INSTALLATION), SECRET).await, StatusCode::OK);
    assert_eq!(gh().await["connected"], false, "new permissions don't reconnect");
    assert_eq!(hook(a, "installation", "x-5", &installation("unsuspend", INSTALLATION), SECRET).await, StatusCode::OK);
    until("reconnected and unpaused", || async {
        let l = gh().await;
        l["connected"] == true && l["mirror"]["state"] != "paused" && l["mirror"]["error"].is_null()
    })
    .await;
    // Uninstalling the App disconnects the repo and pauses its mirror; reinstalling reconnects.
    assert_eq!(hook(a, "installation", "x-9", &installation("deleted", INSTALLATION), SECRET).await, StatusCode::OK);
    let l = gh().await;
    assert_eq!((l["connected"].as_bool(), l["mirror"]["state"].as_str()), (Some(false), Some("paused")), "{l}");
    assert!(l["mirror"]["error"].as_str().unwrap().contains("uninstalled"), "{l}");
    let mut reinstall = installation("created", INSTALLATION);
    reinstall["repositories"] = json!([]);
    assert_eq!(hook(a, "installation", "x-10", &reinstall, SECRET).await, StatusCode::OK);
    until("reinstalled and unpaused", || async {
        let l = gh().await;
        l["connected"] == true && l["mirror"]["state"] != "paused" && l["mirror"]["error"].is_null()
    })
    .await;
    assert_eq!(hook(a, "installation_repositories", "x-6", &repos("removed", "acme/app"), SECRET).await, StatusCode::OK);
    let l = gh().await;
    assert_eq!((l["connected"].as_bool(), l["mirror"]["state"].as_str()), (Some(false), Some("paused")), "{l}");
    assert!(l["mirror"]["error"].as_str().unwrap().contains("lost access"), "{l}");
    // Disconnected: webhooks for it are ignored.
    hook(a, "issues", "x-7", &issue_ev("opened", issue_json(10, "While away", "open", &[])), SECRET).await;
    assert!(!a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().iter().any(|w| w["source"] == "github#10"));
    assert_eq!(hook(a, "installation_repositories", "x-8", &repos("added", "acme/app"), SECRET).await, StatusCode::OK);
    assert_eq!(gh().await["connected"], true);
    // Made private or public on GitHub with no push: the link says so at once (roll secrets'
    // Health reads it).
    assert_eq!(gh().await["private"], false);
    // GitHub's ids for it, kept when it was connected (previews' CI tokens are pinned to them).
    assert_eq!((gh().await["repository_id"].as_u64(), gh().await["repository_owner_id"].as_u64()), (Some(1), Some(1)));
    let mut private_repo = repo.clone();
    private_repo["private"] = json!(true);
    let visibility = |action: Option<&str>, r: &Value| json!({ "action": action, "repository": r, "sender": { "login": "human", "id": 5 }, "installation": inst });
    assert_eq!(hook(a, "repository", "v-1", &visibility(Some("privatized"), &private_repo), SECRET).await, StatusCode::OK);
    assert_eq!(gh().await["private"], true);
    // `public` has no action, and its payload's `private` isn't what decides.
    assert_eq!(hook(a, "public", "v-2", &visibility(None, &private_repo), SECRET).await, StatusCode::OK);
    assert_eq!(gh().await["private"], false);

    // Deliveries: unsigned 401, unparseable 400, and a failed one isn't recorded, so GitHub's
    // redelivery is processed again.
    use tower::ServiceExt;
    let unsigned = axum::http::Request::post("/v1/code/github/webhook").header("x-github-event", "ping").body(axum::body::Body::from("{}")).unwrap();
    assert_eq!(a.router.clone().oneshot(unsigned).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let bad = "{not json";
    let req = axum::http::Request::post("/v1/code/github/webhook")
        .header("x-github-event", "push")
        .header("x-hub-signature-256", code_github::webhook::sign(SECRET.as_bytes(), bad.as_bytes()))
        .body(axum::body::Body::from(bad))
        .unwrap();
    assert_eq!(a.router.clone().oneshot(req).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let missing = json!({ "ref": "refs/heads/ghost", "before": ZERO, "after": "1234567890123456789012345678901234567890", "created": true, "repository": repo, "sender": { "login": "human", "id": 5 }, "installation": inst });
    let first = hook(a, "push", "f-1", &missing, SECRET).await;
    assert!(first.is_server_error() || first.is_client_error(), "{first}");
    assert_eq!(hook(a, "push", "f-1", &missing, SECRET).await, first, "the redelivery is processed, not deduplicated");
}

/// roll → GitHub: every check status becomes the matching check run; GitHub's own checks and
/// changes without a PR aren't sent; landing a PR whose PR GitHub already closed writes nothing;
/// a landed PR is commented on once however often its change is updated; an item closed in
/// roll closes its issue as not planned; an issue GitHub already closed isn't written to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outbound_notifications_once_each() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let (main_sha, feature_sha) = (rev(home, &w, "main"), rev(home, &w, "feature"));
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = app(None);
    enable(&a, &g, fast_mirror());
    let a = &a;
    connect(a).await;
    until("PR import", || async { imported(a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await[0]["id"].as_str().unwrap().to_string();
    let check = |change: &str, body: Value| {
        let change = change.to_string();
        async move { a.ok("POST", &format!("/v1/code/changes/{change}/checks"), Some(body)).await }
    };
    let runs = || g.mock.calls.lock().iter().filter(|(m, p, _)| m == "POST" && p.ends_with("/check-runs")).map(|(_, _, b)| b.clone()).collect::<Vec<_>>();

    // Not sent: a check GitHub reported, and a check on a change that isn't a PR.
    check(&c3, json!({ "name": "from-github", "status": "success", "source": "github" })).await;
    let native = a.ok("POST", "/v1/code/repos/acme/app/changes", Some(json!({ "title": "native", "message": "native", "files": { "n.txt": { "content": "n\n" } } }))).await;
    check(native["id"].as_str().unwrap(), json!({ "name": "native-check", "status": "success" })).await;
    // Every status, mapped.
    let want = [
        ("q", "queued", "queued", Value::Null),
        ("r", "running", "in_progress", Value::Null),
        ("s", "success", "completed", json!("success")),
        ("f", "failure", "completed", json!("failure")),
        ("c", "cancelled", "completed", json!("cancelled")),
        ("k", "skipped", "completed", json!("skipped")),
    ];
    for (name, status, _, _) in &want {
        check(&c3, json!({ "name": name, "status": status })).await;
    }
    until("six check runs", || async { runs().len() >= 6 }).await;
    let runs = runs();
    assert_eq!(runs.len(), 6, "{runs:?}");
    for (name, _, status, conclusion) in &want {
        let run = runs.iter().find(|r| r["name"] == *name).unwrap_or_else(|| panic!("check run {name}"));
        assert_eq!((&run["status"], run.get("conclusion").unwrap_or(&Value::Null)), (&json!(status), conclusion), "{name}: {run}");
        assert_eq!(run["head_sha"], feature_sha);
        assert_eq!(run["external_id"], c3.as_str());
    }

    // roll's own checks: each its check run, and `roll`, the one a branch protection rule requires.
    let c = a.code.change_or_404(&c3).unwrap();
    let own = |name: &str, status: &str| serde_json::from_value::<code_control::model::Check>(json!({ "name": name, "status": status, "source": "runner", "url": null, "summary": null, "started_at": null, "finished_at": null })).unwrap();
    let all = |want: Value| {
        let calls = g.mock.calls.lock();
        calls.iter().rev().find(|(_, p, b)| p.contains("/check-runs") && b["details_url"].as_str().is_some_and(|u| u.contains("/changes/")) && ["Checking", "Passed", "Failed", "Not finished"].iter().any(|t| b["output"]["title"] == *t)).is_some_and(|(_, _, b)| b.get("conclusion").unwrap_or(&Value::Null) == &want)
    };
    a.code.put_check(&c, Some(&c.head), &own("unit", "running")).unwrap();
    until("roll's check run", || async { all(Value::Null) && runs_named(&g.mock, "roll") == 1 }).await;
    a.code.put_check(&c, Some(&c.head), &own("unit", "success")).unwrap();
    until("roll passed", || async { all(json!("success")) }).await;
    a.code.put_check(&c, Some(&c.head), &own("lint", "failure")).unwrap();
    until("roll failed", || async { all(json!("failure")) }).await;
    assert_eq!(runs_named(&g.mock, "roll"), 1, "one check run, brought up to date");

    // A big change's checks, told together: `roll` and what failed have a line, in a request or two
    // however many checks there are.
    let before = g.mock.check_requests.load(Ordering::SeqCst);
    let many: Vec<_> = (0..200).map(|i| own(&format!("t{i}"), if i == 7 { "failure" } else { "success" })).collect();
    a.code.put_checks(&c3, Some(&c.head), &many).unwrap();
    until("the failed one's check run", || async { runs_named(&g.mock, "t7") == 1 }).await;
    assert_eq!((0..200).map(|i| runs_named(&g.mock, &format!("t{i}"))).sum::<usize>(), 1);
    assert!(g.mock.check_requests.load(Ordering::SeqCst) - before <= 2);

    // GitHub already closed PR 3 (a webhook roll missed): landing writes nothing to it.
    g.mock.pulls.lock().get_mut(&3).unwrap()["state"] = json!("closed");
    a.ok("POST", &format!("/v1/code/changes/{c3}/land"), None).await;
    until("PR 3's notification handled", || async { mark(a, &format!("pr-landed:{c3}")).as_deref() == Some("done") }).await;
    assert!(!g.mock.calls.lock().iter().any(|(_, p, _)| p == "/repos/acme/app/issues/3/comments" || p == "/repos/acme/app/pulls/3"));

    // An open PR's change lands: one comment and one close, however often the change is updated.
    git(home, &w, &["checkout", "-qb", "topic"]);
    write(&w, "topic.txt", "topic\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "topic work"]);
    git(home, &w, &["push", "-q", "origin", "topic"]);
    git(home, &w, &["checkout", "-q", "main"]);
    let pr5 = pr_json(&g.mock, 5, "topic", &rev(home, &w, "topic"), &main_sha);
    g.mock.pulls.lock().insert(5, pr5.clone());
    let ev = json!({ "action": "opened", "number": 5, "pull_request": pr5, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    assert_eq!(hook(a, "pull_request", "o-1", &ev, SECRET).await, StatusCode::OK);
    let c5 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["github_pr"] == 5).unwrap()["id"].as_str().unwrap().to_string();
    a.ok("POST", &format!("/v1/code/changes/{c5}/land"), None).await;
    until("PR 5 closed", || async { g.mock.calls.lock().iter().any(|(m, p, _)| m == "PATCH" && p == "/repos/acme/app/pulls/5") }).await;
    a.ok("PATCH", &format!("/v1/code/changes/{c5}"), Some(json!({ "title": "renamed after landing" }))).await;
    // A later notification (a check run) shows the update's event was handled.
    let n = g.mock.check_runs.load(Ordering::SeqCst);
    let c7 = a.ok("POST", "/v1/code/repos/acme/app/changes", Some(json!({ "title": "x", "message": "x", "files": { "x.txt": { "content": "x\n" } } }))).await;
    a.code.db.sql().execute("UPDATE changes SET github_pr = 77 WHERE id = ?", [c7["id"].as_str().unwrap()]).unwrap();
    check(c7["id"].as_str().unwrap(), json!({ "name": "later", "status": "running" })).await;
    until("the later check run", || async { g.mock.check_runs.load(Ordering::SeqCst) > n }).await;
    let c7 = c7["id"].as_str().unwrap().to_string();
    let calls = g.mock.calls.lock().clone();
    assert_eq!(calls.iter().filter(|(_, p, _)| p == "/repos/acme/app/issues/5/comments").count(), 1, "{calls:?}");
    assert_eq!(calls.iter().filter(|(_, p, _)| p == "/repos/acme/app/pulls/5").count(), 1, "{calls:?}");

    // Issues: closed in roll → closed as not planned; already closed on GitHub → untouched.
    g.mock.issues.lock().extend([issue_json(11, "Won't do", "open", &[]), issue_json(12, "Done elsewhere", "open", &[])]);
    let repo = repo_json(&g.mock);
    for (d, n) in [("w-1", 11), ("w-2", 12)] {
        let ev = json!({ "action": "opened", "issue": issue_json(n, "t", "open", &[]), "repository": repo, "installation": { "id": INSTALLATION } });
        assert_eq!(hook(a, "issues", d, &ev, SECRET).await, StatusCode::OK);
    }
    let work = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    let wid = |n: u64| work.as_array().unwrap().iter().find(|w| w["source"] == format!("github#{n}")).unwrap()["id"].as_str().unwrap().to_string();
    let (w11, w12) = (wid(11), wid(12));
    a.ok("PATCH", &format!("/v1/code/work/{w11}"), Some(json!({ "state": "closed" }))).await;
    until("issue 11 closed as not planned", || async {
        g.mock.calls.lock().iter().any(|(m, p, b)| m == "PATCH" && p == "/repos/acme/app/issues/11" && b["state"] == "closed" && b["state_reason"] == "not_planned")
    })
    .await;
    assert!(g.mock.calls.lock().iter().any(|(_, p, b)| p == "/repos/acme/app/issues/11/comments" && b["body"] == "Closed in roll."));
    g.mock.issues.lock().iter_mut().find(|i| i["number"] == 12).unwrap()["state"] = json!("closed");
    a.ok("POST", &format!("/v1/code/work/{w12}/complete"), None).await;
    until("issue 12's notification handled", || async { mark(a, &format!("issue-closed:{w12}")).as_deref() == Some("done") }).await;
    assert!(!g.mock.calls.lock().iter().any(|(_, p, _)| p.starts_with("/repos/acme/app/issues/12")));

    // Requests its preview answers differently than main's: `roll` says how many, and which only
    // where the repository is private on GitHub.
    let c7 = a.code.change_or_404(&c7).unwrap();
    let up = json!({ "state": "running", "url": null, "postgres": null, "redis": null, "error": null, "created_at": 1, "environment": {
        "id": "pv_7", "slug": "pr77", "state": "ready", "services": [], "resources": [], "sleeping_usd_month": 0.0, "active_usd_hour": 0.0, "dashboard_url": null, "head": c7.head, "regressions_compared": true,
        "replay": { "asked": 3, "differs": 1, "differ": [{ "service": "web", "method": "GET", "path": "/u/ada", "status": 500, "main_status": 200 }] } } });
    a.code.report_environment(&c7.id, Some(&serde_json::from_value(up).unwrap())).unwrap();
    let said = |text: &str| g.mock.calls.lock().iter().any(|(_, _, b)| b.to_string().contains(text));
    a.code.put_check(&c7, Some(&c7.head), &own("unit", "failure")).unwrap();
    until("roll says how many answer differently", || async { said("the same 3 requests, and 1 answer differently.") }).await;
    assert!(!said("/u/ada"));
    g.mock.private.store(true, Ordering::SeqCst);
    let ev = json!({ "action": "privatized", "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION } });
    assert_eq!(hook(a, "repository", "v-1", &ev, SECRET).await, StatusCode::OK);
    a.code.put_check(&c7, Some(&c7.head), &own("lint", "failure")).unwrap();
    until("roll says which", || async { said("- GET `/u/ada`: 500 here, 200 there") }).await;
}

// ── automations (chatops::github) ──

/// A connected acme/app (imported), with an automation listening to GitHub: what an owner who
/// set one up has. (App, the mock, its scratch dir, the history checkout, main's sha.)
async fn connected_with_automation() -> (App, GitHub, tempfile::TempDir, std::path::PathBuf, String) {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let main_sha = git(tmp.path(), &w, &["rev-parse", "main"]).trim().to_string();
    let a = app(Some("admin-secret"));
    enable(&a, &g, fast_mirror());
    let admin = Some("admin-secret");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), admin).await;
    let connect = json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } });
    let (s, body) = a.req("POST", "/v1/code/repos", Some(connect), admin).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    until("import", || async { a.req("GET", "/v1/code/repos/acme/app", None, admin).await.1["import"]["state"] == "done" }).await;
    let spec = json!({
        "name": "hear GitHub",
        "trigger": { "type": "integration", "source": "github" },
        "steps": [{ "id": "say", "kind": "notify", "config": { "title": "heard {{event.kind}}" } }],
    });
    let (s, v) = a.req("POST", "/v1/code/agents/acme/automations", Some(spec), admin).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    (a, g, tmp, w, main_sha)
}

fn automation_events(a: &App) -> Vec<(String, String, Value)> {
    a.code
        .db
        .sql()
        .query("SELECT key, kind, data FROM automation_events WHERE source = 'github' ORDER BY at, id", code_sql::params![], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .unwrap()
        .into_iter()
        .map(|(k, kind, d)| (k, kind, serde_json::from_str(&d).unwrap()))
        .collect()
}

/// GitHub events become the owner's automation events: issues, `@roll` comments only from people
/// who can push, review requests, failing checks on main; a fork's pull request only once a
/// writer approved its head; a redelivery records nothing twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automations_hear_github_with_comment_authority_and_forks() {
    let (a, g, tmp, w, main_sha) = connected_with_automation().await;
    let repo = repo_json(&g.mock);
    let inst = json!({ "id": INSTALLATION });
    let kinds = |a: &App| automation_events(a).into_iter().map(|e| e.1).collect::<Vec<_>>();

    // The App's installations span every tenant, so only the admin lists or connects them.
    let (_, t) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "agent" })), Some("admin-secret")).await;
    let owner = t["token"].as_str().map(str::to_string);
    let (s, _) = a.req("GET", "/v1/code/github/installations", None, owner.as_deref()).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an owner token can't list every tenant's installations");
    let (s, _) = a.req("GET", "/v1/code/github/installations", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let connect = json!({ "owner": "acme", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } });
    let (s, body) = a.req("POST", "/v1/code/repos", Some(connect), owner.as_deref()).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");

    let mut issue = issue_json(11, "Login 500s", "open", &["bug"]);
    issue["author_association"] = json!("MEMBER");
    let opened = json!({ "action": "opened", "issue": issue, "repository": repo, "installation": inst });
    assert_eq!(hook(&a, "issues", "a-1", &opened, SECRET).await, StatusCode::OK);
    // GitHub redelivering it (the same delivery id) records nothing new.
    assert_eq!(hook(&a, "issues", "a-1", &opened, SECRET).await, StatusCode::OK);
    let ev = automation_events(&a);
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!((ev[0].1.as_str(), ev[0].2["number"].as_u64(), ev[0].2["trusted_author"].as_bool(), ev[0].2["repo"].as_str()), ("issue.opened", Some(11), Some(true), Some("acme/app")));
    assert!(ev[0].0.starts_with("github:a-1:"), "{}", ev[0].0);

    // A stranger's issue is recorded as untrusted: the trigger takes it only with `anyone`.
    let mut stranger = issue_json(12, "Please add X", "open", &[]);
    stranger["author_association"] = json!("NONE");
    hook(&a, "issues", "a-2", &json!({ "action": "opened", "issue": stranger, "repository": repo, "installation": inst }), SECRET).await;
    let ev = automation_events(&a);
    let trig = a.code.automations.registry.trigger("github").expect("registered");
    let as_event = |e: &(String, String, Value)| -> agent_proto::automation::AutomationEvent {
        serde_json::from_value(json!({ "id": "aev_1", "source": "github", "kind": e.1, "key": e.0, "at": 1, "data": e.2 })).unwrap()
    };
    assert!(!trig.matches(&json!({}), &as_event(&ev[1])), "a stranger's issue starts nothing by default");
    assert!(trig.matches(&json!({ "anyone": true }), &as_event(&ev[1])));
    assert!(trig.matches(&json!({ "labels": ["bug"] }), &as_event(&ev[0])));
    assert!(!trig.matches(&json!({ "labels": ["docs"] }), &as_event(&ev[0])));
    assert!(!trig.matches(&json!({ "repos": ["other"] }), &as_event(&ev[0])));

    // @roll comments: only people who can push speak for roll.
    let comment = |n: u64, body: &str, assoc: &str, pr: bool| {
        let mut issue = issue_json(n, "t", "open", &[]);
        if pr {
            issue["pull_request"] = json!({ "url": "x" });
        }
        json!({ "action": "created", "issue": issue, "repository": repo, "installation": inst,
            "comment": { "id": n * 100, "body": body, "user": { "login": "octo", "id": 9 }, "author_association": assoc, "html_url": "https://github.com/acme/app/issues/1#c" } })
    };
    hook(&a, "issue_comment", "a-3", &comment(11, "@roll fix this please", "CONTRIBUTOR", false), SECRET).await;
    hook(&a, "issue_comment", "a-4", &comment(11, "@rollbar is down", "MEMBER", false), SECRET).await;
    hook(&a, "issue_comment", "a-5", &comment(11, "thanks!", "MEMBER", false), SECRET).await;
    assert_eq!(kinds(&a), ["issue.opened", "issue.opened"]);
    hook(&a, "issue_comment", "a-6", &comment(11, "Looks real. @roll fix this please", "MEMBER", false), SECRET).await;
    let ev = automation_events(&a);
    assert_eq!((ev[2].1.as_str(), ev[2].2["prompt"].as_str(), ev[2].2["is_pr"].as_bool()), ("comment.mention", Some("fix this please"), Some(false)));

    // A fork's pull request: nothing until a writer approves its head.
    let feature_sha = git(tmp.path(), &w, &["rev-parse", "feature"]).trim().to_string();
    let mut pr = pr_json(&g.mock, 8, "feature", &feature_sha, &main_sha);
    pr["head"]["repo"] = json!({ "id": 99, "name": "app", "full_name": "eve/app", "private": false, "default_branch": "main", "fork": true,
        "owner": { "login": "eve", "id": 99, "type": "User" }, "clone_url": format!("{}/git/acme/app.git", g.base), "html_url": "https://github.com/eve/app" });
    g.mock.pulls.lock().insert(8, pr.clone());
    hook(&a, "pull_request", "a-7", &json!({ "action": "opened", "number": 8, "pull_request": pr, "repository": repo, "installation": inst }), SECRET).await;
    hook(&a, "issue_comment", "a-8", &comment(8, "@roll review the migration", "MEMBER", true), SECRET).await;
    let review = json!({ "action": "review_requested", "number": 8, "pull_request": pr, "requested_reviewer": { "login": "ada" }, "repository": repo, "installation": inst });
    hook(&a, "pull_request", "a-9", &review, SECRET).await;
    assert_eq!(automation_events(&a).len(), 3, "a fork's pull request starts nothing on its own");
    let changes = a.req("GET", "/v1/code/repos/acme/app/changes", None, Some("admin-secret")).await.1;
    let fork_change = changes.as_array().unwrap().iter().find(|c| c["github_pr"] == 8).cloned().expect("a change for the fork's PR");
    assert_eq!(fork_change["trusted"], false, "no automatic checks or previews: {fork_change}");
    assert!(fork_change["branch"].is_null(), "a fork's branch isn't one of ours: {fork_change}");
    let fork = fork_change["id"].as_str().unwrap().to_string();
    let (s, _) = a.req("POST", &format!("/v1/code/changes/{fork}/approve-run"), None, Some("admin-secret")).await;
    assert_eq!(s, StatusCode::OK);
    hook(&a, "issue_comment", "a-10", &comment(8, "@roll review the migration", "MEMBER", true), SECRET).await;
    hook(&a, "pull_request", "a-11", &review, SECRET).await;
    let ev = automation_events(&a);
    assert_eq!(kinds(&a)[3..], ["comment.mention", "review.requested"]);
    assert_eq!((ev[3].2["is_pr"].as_bool(), ev[3].2["change"]["id"].as_str()), (Some(true), Some(fork.as_str())));
    assert_eq!(ev[4].2["reviewer"], "ada");

    // Failing checks: on main (a check run, a commit status); a fork's branch with no pull request
    // listed starts nothing; a passing one neither.
    let check = |branch: &str, conclusion: &str| {
        json!({ "action": "completed", "repository": repo, "installation": inst, "check_run": {
            "id": 1, "name": "ci / test", "head_sha": main_sha, "status": "completed", "conclusion": conclusion, "details_url": "https://ci.example.com/1",
            "check_suite": { "head_branch": branch }, "pull_requests": [] } })
    };
    hook(&a, "check_run", "a-12", &check("main", "failure"), SECRET).await;
    hook(&a, "check_run", "a-13", &check("eve-branch", "failure"), SECRET).await;
    hook(&a, "check_run", "a-14", &check("main", "success"), SECRET).await;
    let status = json!({ "sha": main_sha, "state": "error", "context": "ci/build", "branches": [{ "name": "main" }], "repository": repo, "installation": inst, "target_url": "https://ci.example.com/b" });
    hook(&a, "status", "a-15", &status, SECRET).await;
    let ev = automation_events(&a);
    assert_eq!(kinds(&a)[5..], ["check.failed", "check.failed"], "{ev:?}");
    assert_eq!((ev[5].2["on_default"].as_bool(), ev[5].2["check"].as_str(), ev[5].2["via"].as_str()), (Some(true), Some("ci / test"), Some("check_run")));
    assert_eq!((ev[6].2["check"].as_str(), ev[6].2["via"].as_str()), (Some("ci/build"), Some("status")));
    assert!(trig.matches(&json!({ "branches": ["main"] }), &as_event(&ev[5])));
    assert!(!trig.matches(&json!({ "branches": ["release"] }), &as_event(&ev[5])));

    // Big payloads (GitHub allows 25 MB) aren't cut off at axum's 2 MB default.
    let big = json!({ "zen": "x".repeat(3 << 20), "hook_id": 1, "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "ping", "big-1", &big, SECRET).await, StatusCode::OK);
}

/// A fork's pull request (number 8, from `eve/app`) whose head (`feature`) waits for approval:
/// its preview reports `awaiting_approval`, and `roll/approve` is posted with its button. Returns
/// the change's id, the head's sha and the check run's id.
async fn fork_waiting(a: &App, g: &GitHub, tmp: &std::path::Path, w: &std::path::Path, main_sha: &str) -> (String, String, u64) {
    let feature_sha = git(tmp, w, &["rev-parse", "feature"]).trim().to_string();
    let mut pr = pr_json(&g.mock, 8, "feature", &feature_sha, main_sha);
    pr["head"]["repo"] = json!({ "id": 99, "name": "app", "full_name": "eve/app", "private": false, "default_branch": "main", "fork": true,
        "owner": { "login": "eve", "id": 99, "type": "User" }, "clone_url": format!("{}/git/acme/app.git", g.base), "html_url": "https://github.com/eve/app" });
    g.mock.pulls.lock().insert(8, pr.clone());
    hook(a, "pull_request", "f-1", &json!({ "action": "opened", "number": 8, "pull_request": pr, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } }), SECRET).await;
    let changes = a.req("GET", "/v1/code/repos/acme/app/changes", None, Some("admin-secret")).await.1;
    let fork = changes.as_array().unwrap().iter().find(|c| c["github_pr"] == 8).expect("the fork's change")["id"].as_str().unwrap().to_string();
    let waiting: code_control::model::Preview = serde_json::from_value(json!({ "state": "creating", "url": null, "postgres": null, "redis": null, "error": null, "created_at": 1,
        "environment": { "id": "pv_fork", "slug": "pr8-app", "state": "awaiting_approval", "services": [], "resources": [], "sleeping_usd_month": 0.0, "active_usd_hour": 0.0 } }))
    .unwrap();
    a.code.report_environment(&fork, Some(&waiting)).unwrap();
    let run = || g.mock.calls.lock().iter().find(|(m, p, b)| m == "POST" && p.ends_with("/check-runs") && b["name"] == "roll/approve").map(|(_, _, b)| b.clone());
    until("roll/approve on the fork's head", || async { run().is_some() }).await;
    let run = run().unwrap();
    assert_eq!((run["conclusion"].clone(), run["actions"][0]["identifier"].clone(), run["head_sha"].clone()), (json!("action_required"), json!("approve-run"), json!(feature_sha)));
    let id = g.mock.check_runs.load(Ordering::SeqCst);
    for (who, p) in [("maint", "write"), ("reader", "read")] {
        g.mock.perms.lock().insert(who.into(), p.into());
    }
    (fork, feature_sha, id)
}

fn approve_click(g: &GitHub, run: u64, change: &str, sha: &str, login: &str) -> Value {
    json!({ "action": "requested_action", "check_run": { "id": run, "name": "roll/approve", "head_sha": sha, "external_id": change },
        "requested_action": { "identifier": "approve-run" }, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION }, "sender": { "login": login } })
}

/// `approve_run` lines in the repo's audit log: (actor, head).
async fn approvals(a: &App) -> Vec<(String, String)> {
    let log = a.req("GET", "/v1/code/repos/acme/app/audit", None, Some("admin-secret")).await.1;
    log.as_array().unwrap().iter().filter(|l| l["action"] == "approve_run").map(|l| (l["actor"].as_str().unwrap_or("").to_string(), l["detail"]["head"].as_str().unwrap_or("").to_string())).collect()
}

/// A writer's Approve and run on a fork's waiting head (GitHub Actions' button): that head runs
/// (roll's approve-run, so its preview starts), audited as them, and the check run says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writers_approve_and_run_on_github_runs_that_forks_head() {
    let (a, g, tmp, w, main_sha) = connected_with_automation().await;
    let (fork, sha, run) = fork_waiting(&a, &g, tmp.path(), &w, &main_sha).await;
    assert_eq!(hook(&a, "check_run", "f-click", &approve_click(&g, run, &fork, &sha, "maint"), SECRET).await, StatusCode::OK);
    until("the head approved", || async { a.req("GET", &format!("/v1/code/changes/{fork}"), None, Some("admin-secret")).await.1["run_approved"] == true }).await;
    let head = a.req("GET", &format!("/v1/code/changes/{fork}"), None, Some("admin-secret")).await.1["head"].as_str().unwrap().to_string();
    assert_eq!(approvals(&a).await, vec![("github:maint".to_string(), head)]);
    until("the check run approved", || async {
        g.mock.calls.lock().iter().any(|(m, p, b)| m == "PATCH" && p.ends_with(&format!("/check-runs/{run}")) && b["conclusion"] == "success" && b["output"]["title"] == "Approved by @maint")
    })
    .await;
}

/// Approve and run approves nothing from someone GitHub says can't push (the check run says
/// why), nor on an older push's check run once the pull request moved on: approval is per head.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn approve_and_run_from_a_reader_or_on_an_older_head_approves_nothing() {
    let (a, g, tmp, w, main_sha) = connected_with_automation().await;
    let (fork, old, run) = fork_waiting(&a, &g, tmp.path(), &w, &main_sha).await;
    let patched = |why: &'static str| {
        let g = &g;
        move || async move { g.mock.calls.lock().iter().any(|(m, p, b)| m == "PATCH" && p.ends_with(&format!("/check-runs/{run}")) && b["output"]["summary"].as_str().is_some_and(|s| s.contains(why))) }
    };
    hook(&a, "check_run", "f-reader", &approve_click(&g, run, &fork, &old, "reader"), SECRET).await;
    until("the check run saying the reader can't", patched("@reader clicked Approve and run, but GitHub says they can't push")).await;
    // The fork pushes again: the first push's button is a stale head's.
    git(tmp.path(), &w, &["checkout", "-q", "feature"]);
    write(&w, "more.txt", "more\n");
    git(tmp.path(), &w, &["add", "-A"]);
    git(tmp.path(), &w, &["commit", "-qm", "more"]);
    git(tmp.path(), &w, &["push", "-q", "origin", "feature"]);
    let new = git(tmp.path(), &w, &["rev-parse", "feature"]).trim().to_string();
    let mut pr = g.mock.pulls.lock().get(&8).unwrap().clone();
    pr["head"]["sha"] = json!(new);
    g.mock.pulls.lock().insert(8, pr.clone());
    let head = || async { a.req("GET", &format!("/v1/code/changes/{fork}"), None, Some("admin-secret")).await.1["head"].clone() };
    let before = head().await;
    hook(&a, "pull_request", "f-sync", &json!({ "action": "synchronize", "number": 8, "pull_request": pr, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } }), SECRET).await;
    until("the change at the new head", || async { head().await != before }).await;
    hook(&a, "check_run", "f-stale", &approve_click(&g, run, &fork, &old, "maint"), SECRET).await;
    until("the check run saying it's not the head", patched("isn't this change's head any more")).await;
    assert_eq!(approvals(&a).await, Vec::<(String, String)>::new());
    assert_eq!(a.req("GET", &format!("/v1/code/changes/{fork}"), None, Some("admin-secret")).await.1["run_approved"], false);
}

/// `@roll preview approve` in a fork's pull request: from someone outside (no answer, nothing
/// approved), then from a collaborator who can push, whose comment approves the head and is
/// answered in the conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roll_preview_approve_from_a_collaborator_approves_the_forks_head() {
    let (a, g, tmp, w, main_sha) = connected_with_automation().await;
    let (fork, _, _) = fork_waiting(&a, &g, tmp.path(), &w, &main_sha).await;
    let comment = |id: u64, login: &str, assoc: &str| {
        let mut issue = issue_json(8, "t", "open", &[]);
        issue["pull_request"] = json!({ "url": "x" });
        json!({ "action": "created", "issue": issue, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION },
            "comment": { "id": id, "body": "@roll preview approve", "user": { "login": login, "id": id }, "author_association": assoc, "html_url": "https://github.com/acme/app/pull/8#c" } })
    };
    hook(&a, "issue_comment", "f-c1", &comment(801, "reader", "CONTRIBUTOR"), SECRET).await;
    hook(&a, "issue_comment", "f-c2", &comment(802, "maint", "COLLABORATOR"), SECRET).await;
    let answers = || g.mock.calls.lock().iter().filter(|(m, p, _)| m == "POST" && p == "/repos/acme/app/issues/8/comments").filter_map(|(_, _, b)| b["body"].as_str().map(str::to_string)).collect::<Vec<_>>();
    let said = || answers().into_iter().filter(|b| b.contains("Approved by") || b.contains("already approved")).collect::<Vec<_>>();
    until("the answer", || async { !said().is_empty() }).await;
    let head = a.req("GET", &format!("/v1/code/changes/{fork}"), None, Some("admin-secret")).await.1["head"].as_str().unwrap().to_string();
    assert_eq!(approvals(&a).await, vec![("github:maint".to_string(), head)], "only the collaborator's");
    assert_eq!(said().len(), 1, "nothing said to the outsider: {:?}", said());
    assert!(said()[0].contains("maint: this head runs now"), "{:?}", said());
}

/// The GitHub steps against the mock: a comment (made once however often the step runs), labels,
/// a commit status, and a pull request opened from a roll change (its head pushed as a branch),
/// which the change is linked to; only the owner's own connected repos.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn automation_steps_comment_label_status_and_open_a_pull_request() {
    use agent_proto::automation::{AutomationId, AutomationRunId, Step};
    use code_control::agents::automations::{OwnerRef, StepContext, StepOutcome};
    let (a, g, _tmp, _w, main_sha) = connected_with_automation().await;
    let owner = OwnerRef { id: a.code.db.owner("acme").unwrap().unwrap().id, name: "acme".into() };
    let event = json!({ "source": "github", "kind": "comment.mention", "data": { "repo": "acme/app", "number": 11, "sha": main_sha } });
    let run = |kind: &str, config: Value, step: &str| {
        let s: Step = serde_json::from_value(json!({ "id": step, "kind": kind, "config": config })).unwrap();
        let mut ctx = StepContext::new(a.code.clone(), owner.clone(), AutomationId("aut_gh".into()), "gh".into(), None, AutomationRunId("arn_gh".into()), s, 1, json!({ "event": event, "steps": {} }), Value::Null, 0);
        let k = a.code.automations.registry.step(kind).expect("registered");
        async move { k.run(&mut ctx).await }
    };
    let calls = |m: &str, p: &str| g.mock.calls.lock().iter().filter(|c| c.0 == m && c.1 == p).count();

    let out = run("github.comment", json!({ "body": "On it: {{event.data.number}}" }), "c").await;
    assert!(matches!(&out, StepOutcome::Done(v) if v["number"] == 11), "{out:?}");
    assert_eq!(g.mock.calls.lock().iter().rev().find(|c| c.1 == "/repos/acme/app/issues/11/comments").unwrap().2["body"], "On it: 11");
    // The same step of the same run again (a retried attempt): no second comment.
    run("github.comment", json!({ "body": "On it" }), "c").await;
    assert_eq!(calls("POST", "/repos/acme/app/issues/11/comments"), 1);

    let out = run("github.label", json!({ "add": ["roll"], "remove": ["triage", "absent"] }), "l").await;
    assert_eq!(out, StepOutcome::Done(json!({ "labels": ["roll"], "number": 11 })));
    assert_eq!(calls("DELETE", "/repos/acme/app/issues/11/labels/absent"), 1, "a label it doesn't have is fine");

    let out = run("github.status", json!({ "state": "failure", "context": "roll/agent", "description": "the agent found the bug" }), "s").await;
    assert!(matches!(out, StepOutcome::Done(_)), "{out:?}");
    let st = g.mock.calls.lock().iter().find(|c| c.1 == format!("/repos/acme/app/statuses/{main_sha}")).unwrap().2.clone();
    assert_eq!((st["state"].as_str(), st["context"].as_str()), (Some("failure"), Some("roll/agent")));
    assert!(matches!(run("github.status", json!({ "state": "great" }), "s2").await, StepOutcome::Fail(_)));

    // Another owner's repo is out of reach.
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "evil", "kind": "org" })), Some("admin-secret")).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "evil", "name": "app" })), Some("admin-secret")).await;
    let out = run("github.comment", json!({ "repo": "evil/app", "number": 1, "body": "x" }), "e").await;
    assert!(matches!(&out, StepOutcome::Fail(m) if m.contains("isn't one of this owner's")), "{out:?}");

    // A roll change opened as a pull request: its head pushed to GitHub, the PR opened, the
    // change linked to it (so its webhook finds the change), and a second run finds that PR.
    let body = json!({ "title": "Fix login", "message": "Fix login", "base": "main", "author": "agent", "files": { "fix.txt": { "content": "fixed\n" } } });
    let (s, c) = a.req("POST", "/v1/code/repos/acme/app/changes", Some(body), Some("admin-secret")).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    let n = c["number"].as_u64().unwrap();
    let out = run("github.pr", json!({ "change": n.to_string() }), "p").await;
    let StepOutcome::Done(pr) = out else { panic!("{out:?}") };
    let created = g.mock.calls.lock().iter().find(|c| c.1 == "/repos/acme/app/pulls").unwrap().2.clone();
    assert_eq!((created["base"].as_str(), created["title"].as_str()), (Some("main"), Some("Fix login")));
    let branch = created["head"].as_str().unwrap().to_string();
    let refs = g.gh.ok("GET", "/v1/code/repos/acme/app/refs", None).await;
    assert!(refs.to_string().contains(&branch), "the branch is on GitHub: {refs}");
    let linked = a.req("GET", &format!("/v1/code/repos/acme/app/changes/{n}"), None, Some("admin-secret")).await.1;
    assert_eq!(linked["github_pr"], pr["number"]);
    run("github.pr", json!({ "change": n }), "p2").await;
    assert_eq!(calls("POST", "/repos/acme/app/pulls"), 1, "one pull request per change");

    // A change whose branch is the default one on GitHub, not in roll: nothing is pushed over it.
    let body = json!({ "title": "Over it", "message": "Over it", "base": "main", "author": "agent", "files": { "over.txt": { "content": "over\n" } } });
    let (s, c) = a.req("POST", "/v1/code/repos/acme/app/changes", Some(body), Some("admin-secret")).await;
    assert_eq!(s, StatusCode::CREATED, "{c}");
    a.code.db.sql().execute("UPDATE changes SET branch = 'feature' WHERE id = ?", [c["id"].as_str().unwrap()]).unwrap();
    let feature = || async { g.gh.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].clone() };
    g.gh.ok("PATCH", "/v1/code/repos/acme/app", Some(json!({ "default_branch": "feature" }))).await;
    let before = feature().await;
    let out = run("github.pr", json!({ "change": c["number"] }), "p3").await;
    assert!(matches!(&out, StepOutcome::Fail(m) if m.contains("the default branch on GitHub")), "{out:?}");
    assert_eq!(feature().await, before);
}

// ── pickers (agents::lookup::github) ──

/// The pickers' GitHub lookups go through the owner's connected repos with the installation's
/// token (never in an answer): repos, branches (GitHub's pages), labels (made here, which drops
/// the cached ones), assignees, reviewers (people and teams), teams, milestones, workflows,
/// environments, issues and pull requests (by number too), stored values resolved. Another
/// owner's repo is a 404; a missing permission says which; a rate limit is said and GitHub left
/// alone until then; a repo GitHub lost access to asks to connect it again at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pickers_look_up_github_through_the_owners_repos() {
    let (a, g, _tmp, _w, _main) = connected_with_automation().await;
    let admin = Some("admin-secret");
    let base = "/v1/code/agents/acme/lookup/github";
    let answers = Arc::new(Mutex::new(Vec::<String>::new()));
    let get = |path: String| {
        let (a, answers) = (&a, answers.clone());
        async move {
            let (s, v) = a.req("GET", &path, None, admin).await;
            answers.lock().push(v.to_string());
            (s, v)
        }
    };
    let ids = |v: &Value| v["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let reads = |m: &Mock, path: &str| m.reads.lock().iter().filter(|r| r.starts_with(path)).count();

    // The owner's connected repos: roll's names, GitHub's in the hint (roll alone answers).
    let (s, v) = get(format!("{base}/repos")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["items"], json!([{ "id": "acme/app", "label": "acme/app", "key": "app", "hint": "acme/app", "icon": "repo" }]));

    // Branches: GitHub's pages (the cursor is its page number); the default one says so.
    let (_, v) = get(format!("{base}/branches?parent=app&limit=2")).await;
    assert_eq!((ids(&v), v["next"].as_str()), (vec!["main".to_string(), "feature".into()], Some("2")), "{v}");
    assert_eq!(v["items"][0]["hint"], "default");
    let (_, v) = get(format!("{base}/branches?parent=acme/app&limit=2&cursor=2")).await;
    assert_eq!((ids(&v), v.get("next")), (vec!["release/1.0".to_string()], None));
    assert!(g.mock.reads.lock().contains(&"/repos/acme/app/branches?page=2".to_string()));
    // A search reads GitHub's pages of 100 and keeps what matches.
    let (_, v) = get(format!("{base}/branches?parent=app&q=REL")).await;
    assert_eq!(ids(&v), ["release/1.0"]);
    let (s, _) = get(format!("{base}/branches?parent=app&cursor=https://evil.example/")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a cursor is a page number, never a URL");

    // Labels with their colour; the second look is the cache's; making one shows it at once.
    let (_, v) = get(format!("{base}/labels?parent=app")).await;
    assert_eq!(v["items"][0], json!({ "id": "bug", "label": "bug", "hint": "Something isn't working", "color": "#d73a4a" }));
    assert_eq!(reads(&g.mock, "/repos/acme/app/labels"), 1);
    get(format!("{base}/labels?parent=app")).await;
    assert_eq!(reads(&g.mock, "/repos/acme/app/labels"), 1, "served from the cache");
    let (s, v) = a.req("POST", &format!("{base}/labels"), Some(json!({ "name": "needs qa", "parent": "app", "color": "#4c8dff" })), admin).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({ "id": "needs qa", "label": "needs qa", "color": "#4c8dff" }));
    assert_eq!(g.mock.calls.lock().iter().find(|c| c.1 == "/repos/acme/app/labels").unwrap().2, json!({ "name": "needs qa", "color": "4c8dff" }));
    let (_, v) = get(format!("{base}/labels?parent=app")).await;
    assert!(ids(&v).contains(&"needs qa".to_string()) && reads(&g.mock, "/repos/acme/app/labels") == 2, "{v}");
    let (s, _) = a.req("POST", &format!("{base}/labels"), Some(json!({ "name": "bug", "parent": "app" })), admin).await;
    assert_eq!(s, StatusCode::CONFLICT, "GitHub has it already");
    let (s, _) = a.req("POST", &format!("{base}/branches"), Some(json!({ "name": "x", "parent": "app" })), admin).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "roll only makes labels");
    // A field's stored values resolve (a trigger's labels without a repo: every connected repo's).
    let (_, v) = get(format!("{base}/labels?ids=bug,P1")).await;
    assert_eq!(ids(&v), ["bug", "P1"]);
    assert!(v["items"][0].get("group").is_none(), "one connected repo: its rows as they are");

    // People: only https pictures, bots say so; reviewers are people, then the org's teams.
    let (_, v) = get(format!("{base}/users?parent=app")).await;
    assert_eq!(v["items"][0], json!({ "id": "ada", "label": "ada", "avatar": "https://avatars.githubusercontent.com/u/1", "icon": "user" }));
    assert_eq!(v["items"][1], json!({ "id": "octo-bot", "label": "octo-bot", "hint": "bot", "icon": "user" }));
    let (_, v) = get(format!("{base}/reviewers?parent=app")).await;
    assert_eq!(ids(&v), ["ada", "grace", "acme/core", "acme/web"]);
    assert_eq!((v["items"][0]["group"].as_str(), v["items"][2]["group"].as_str()), (Some("People"), Some("Teams")));
    let (_, v) = get(format!("{base}/teams?parent=app&q=platform")).await;
    assert_eq!(v["items"], json!([{ "id": "acme/web", "label": "Web platform", "key": "web", "hint": "@acme/web", "icon": "team" }]));

    // Milestones, workflows (by file), environments.
    let (_, v) = get(format!("{base}/milestones?parent=app")).await;
    assert_eq!(v["items"][0], json!({ "id": "1", "label": "v1.0", "key": "v1.0", "hint": "due 2026-12-01", "icon": "milestone" }));
    assert_eq!(v["items"][1]["hint"], "4 open");
    let (_, v) = get(format!("{base}/workflows?parent=app")).await;
    assert_eq!(v["items"][0], json!({ "id": "ci.yml", "label": "CI", "key": "11", "hint": ".github/workflows/ci.yml", "icon": "workflow" }));
    assert_eq!(v["items"][1]["hint"], "disabled · .github/workflows/nightly.yml");
    let (_, v) = get(format!("{base}/environments?parent=app")).await;
    assert_eq!(ids(&v), ["production", "staging"]);

    // Open issues and pull requests; a number is looked up as it is.
    {
        let mut issues = g.mock.issues.lock();
        issues.push(issue_json(21, "Login 500s on Safari", "open", &["bug"]));
        let mut pr = issue_json(22, "Cache sessions", "open", &[]);
        pr["pull_request"] = json!({ "url": "x" });
        issues.push(pr);
    }
    let (_, v) = get(format!("{base}/issues?parent=app&q=safari")).await;
    // Issues and pull requests each say which they are (the picker lines their titles up).
    assert_eq!(v["items"], json!([{ "id": "21", "label": "Login 500s on Safari", "key": "#21", "hint": "#21", "icon": "issue" }]));
    let (_, v) = get(format!("{base}/issues?parent=app&q=%2322")).await;
    assert_eq!((v["items"][0]["label"].as_str(), v["items"][0]["icon"].as_str()), (Some("Cache sessions"), Some("pull")));
    let (_, v) = get(format!("{base}/issues?parent=app&ids=21,%23999")).await;
    assert_eq!(ids(&v), ["21"], "a number GitHub doesn't know is left out");

    // Another owner's repo is out of reach, whoever asks and however it's named.
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "evil", "kind": "org" })), admin).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "evil", "name": "app" })), admin).await;
    for path in [format!("{base}/branches?parent=evil/app"), "/v1/code/agents/evil/lookup/github/branches?parent=acme/app".into(), "/v1/code/agents/evil/lookup/github/labels?parent=app".into()] {
        let (s, v) = get(path.clone()).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}: {v}");
    }
    let (_, v) = get("/v1/code/agents/evil/lookup/github/repos".into()).await;
    assert_eq!(v["problem"]["code"], "not_connected", "{v}");
    let (s, _) = get(format!("{base}/stars?parent=app")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // A permission the App lacks: said, naming it; reviewers still list the people.
    g.mock.teams_forbidden.store(true, Ordering::SeqCst);
    let (_, v) = get(format!("{base}/teams?parent=app&q=co")).await;
    assert_eq!(v["problem"]["code"], "reconnect", "{v}");
    assert!(v["problem"]["message"].as_str().unwrap().contains("Members"), "{v}");
    let (_, v) = get(format!("{base}/reviewers?parent=app&q=a")).await;
    assert_eq!(ids(&v), ["ada", "grace"], "{v}");

    // GitHub's rate limit: said quietly, and nothing goes to GitHub until it resets.
    g.mock.rate_limited.store(true, Ordering::SeqCst);
    let before = g.mock.reads.lock().len();
    let (s, v) = get(format!("{base}/labels?parent=app&q=zz")).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["problem"]["code"], "rate_limited", "{v}");
    assert!((1..=60).contains(&v["problem"]["retry_after"].as_u64().unwrap()), "{v}");
    assert_eq!(g.mock.reads.lock().len(), before + 1);
    let (_, v) = get(format!("{base}/branches?parent=app&q=yy")).await;
    assert_eq!(v["problem"]["code"], "rate_limited");
    let (_, v) = get(format!("{base}/milestones?parent=app&q=v")).await;
    assert_eq!(v["problem"]["code"], "rate_limited");
    assert_eq!(g.mock.reads.lock().len(), before + 1, "GitHub is left alone while it said to wait");

    // GitHub loses access to the repo: the cached rows go, and the picker asks to connect again.
    let account = json!({ "login": "acme", "id": 1, "type": "Organization" });
    let removed = json!({ "action": "removed", "installation": { "id": INSTALLATION, "account": account }, "repositories_added": [], "repositories_removed": [repo_json(&g.mock)] });
    assert_eq!(hook(&a, "installation_repositories", "pk-1", &removed, SECRET).await, StatusCode::OK);
    let (_, v) = get(format!("{base}/labels?parent=app")).await;
    assert_eq!((v["problem"]["code"].as_str(), v["items"].as_array().map(Vec::len)), (Some("reconnect"), Some(0)), "{v}");

    assert!(answers.lock().iter().all(|v| !v.contains("ghs_test")), "the installation token never leaves the server");
}

// ── either side down ──

fn mirror_state(v: &Value) -> String {
    v["github"]["mirror"]["state"].as_str().unwrap_or("").to_string()
}

/// GitHub is down when a PR's change lands: the close and the comment wait in the delivery queue
/// (retried with backoff, nothing given up) and reach GitHub once, after it's back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landed_prs_close_reaches_github_after_an_outage() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let (main_sha, feature_sha) = (rev(tmp.path(), &w, "main"), rev(tmp.path(), &w, "feature"));
    g.mock.pulls.lock().insert(3, pr_json(&g.mock, 3, "feature", &feature_sha, &main_sha));
    let a = common::app_with(|c| c.review_app_retry_ms = 50);
    enable(&a, &g, quiet_mirror());
    let a = &a;
    let repo_id = connect(a).await;
    until("PR import", || async { imported(a).await }).await;
    let c3 = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await[0]["id"].as_str().unwrap().to_string();

    g.mock.down.store(true, Ordering::SeqCst);
    a.ok("POST", &format!("/v1/code/changes/{c3}/land"), None).await;
    let pending = || {
        a.code
            .db
            .sql()
            .query_row("SELECT state, attempts FROM review_deliveries WHERE app_id = ? AND event = 'github.pr_landed' ORDER BY rowid LIMIT 1", [format!("gh_{repo_id}")], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .unwrap()
    };
    until("a few failed attempts", || async { pending().1 >= 3 }).await;
    assert_eq!(pending().0, "pending", "an outage never gives up");
    let closes = || g.mock.calls.lock().iter().filter(|(m, p, _)| m == "PATCH" && p == "/repos/acme/app/pulls/3").count();
    assert_eq!(closes(), 0);

    g.mock.down.store(false, Ordering::SeqCst);
    until("PR 3 closed", || async { closes() == 1 }).await;
    until("delivered", || async { pending().0 == "delivered" }).await;
    let calls = g.mock.calls.lock().clone();
    assert_eq!(calls.iter().filter(|(_, p, _)| p == "/repos/acme/app/issues/3/comments").count(), 1, "{calls:?}");
    assert_eq!(closes(), 1);
}

/// roll was down while GitHub moved. A push whose delivery failed is redelivered when roll asks
/// GitHub's delivery log (not one roll recorded, nor one that got through). With nothing in the
/// log, the reconcile finds the rest: a direct push to main that had stopped the mirror (merged in,
/// and the mirror resumes) and a pull request opened meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_github_did_while_roll_was_down_is_caught_up() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let w = seed(home, &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    enable(&a, &g, fast_mirror());
    let a = &a;
    let repo_id = connect(a).await;
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    // Redelivery: a push GitHub couldn't deliver.
    let before = rev(home, &w, "main");
    write(&w, "docs/missed.md", "missed\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "pushed while roll was down"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let after = rev(home, &w, "main");
    let push = json!({
        "ref": "refs/heads/main", "before": before, "after": after,
        "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
    });
    let ping = json!({ "zen": "hi", "hook_id": 1 });
    assert_eq!(hook(a, "ping", "seen-1", &ping, SECRET).await, StatusCode::OK);
    *g.mock.hook_log.lock() = vec![
        json!({ "id": 13, "guid": "lost-1", "delivered_at": now, "redelivery": false, "status_code": 502, "event": "push" }),
        json!({ "id": 12, "guid": "seen-1", "delivered_at": now, "redelivery": false, "status_code": 0, "event": "ping" }),
        json!({ "id": 11, "guid": "fine-1", "delivered_at": now, "redelivery": false, "status_code": 200, "event": "push" }),
    ];
    assert_eq!(a.code.github_catch_up_now().await.unwrap(), 1);
    assert_eq!(*g.mock.redeliveries.lock(), [13]);
    // Not asked twice while its attempt hasn't shown up.
    assert_eq!(a.code.github_catch_up_now().await.unwrap(), 0);
    // GitHub's redelivery.
    assert_eq!(hook(a, "push", "lost-1", &push, SECRET).await, StatusCode::OK);
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], after);
    g.mock.hook_log.lock().insert(0, json!({ "id": 14, "guid": "lost-1", "delivered_at": now, "redelivery": true, "status_code": 200, "event": "push" }));
    assert_eq!(a.code.github_catch_up_now().await.unwrap(), 0);
    until("mirror ok", || async { mirror_state(&a.ok("GET", "/v1/code/repos/acme/app", None).await) == "ok" }).await;

    // Reconcile. GitHub's main moves, and its push reaches roll while roll can't fetch from
    // GitHub: the mirror stops (GitHub has commits roll never saw) and the delivery fails, and
    // GitHub's log will have nothing roll can use.
    g.mock.fail_fetches.store(true, Ordering::SeqCst);
    write(&w, "docs/direct.md", "direct\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "direct push to main"]);
    git(home, &w, &["push", "-q", "origin", "main"]);
    let github_main = rev(home, &w, "main");
    let push = json!({
        "ref": "refs/heads/main", "before": after, "after": github_main,
        "repository": repo_json(&g.mock), "sender": { "login": "human", "id": 5 }, "installation": { "id": INSTALLATION },
    });
    assert_ne!(hook(a, "push", "failed-1", &push, SECRET).await, StatusCode::OK);
    until("mirror stopped", || async { mirror_state(&a.ok("GET", "/v1/code/repos/acme/app", None).await) == "paused" }).await;
    // roll lands meanwhile, and a pull request opens on GitHub with no delivery at all.
    a.ok("POST", "/v1/code/repos/acme/app/land", Some(json!({ "message": "roll side", "files": { "roll.txt": { "content": "roll\n" } } }))).await;
    let roll_head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    git(home, &w, &["checkout", "-qb", "outage"]);
    write(&w, "outage.txt", "outage\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "work during the outage"]);
    git(home, &w, &["push", "-q", "origin", "outage"]);
    git(home, &w, &["checkout", "-q", "main"]);
    g.mock.pulls.lock().insert(9, pr_json(&g.mock, 9, "outage", &rev(home, &w, "outage"), &github_main));
    g.mock.fail_fetches.store(false, Ordering::SeqCst);

    let done = a.code.github_reconcile_now(&repo_id).await.unwrap();
    assert_eq!((done.branches, done.pulls), (2, 1), "{done:?}");
    let head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    let raw = a.code.store.git_object(&repo_id, &code_store::Oid(code_git::ObjectId::from_hex(head.as_bytes()).unwrap().0)).await.unwrap().unwrap().1;
    let parents: Vec<String> = code_git::parse_commit(&raw).unwrap().parents.iter().map(|p| p.to_hex()).collect();
    assert_eq!(parents, [roll_head, github_main], "GitHub's push merged into roll's mainline");
    until("the mirror caught GitHub up", || async { g.gh.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"] == head.as_str() }).await;
    until("mirror ok again", || async { mirror_state(&a.ok("GET", "/v1/code/repos/acme/app", None).await) == "ok" }).await;
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    assert!(changes.as_array().unwrap().iter().any(|c| c["github_pr"] == 9 && c["state"] == "open"), "{changes}");
    // A second look finds nothing new.
    assert_eq!(a.code.github_reconcile_now(&repo_id).await.unwrap(), Default::default());
}

/// A preview note's work item closed by the team is what resolves the note (roll previews asks
/// `Code::work_closed_by_team`): done in roll, or its GitHub issue (roll's App opened it) closed
/// by someone GitHub says can push. A close GitHub can't vouch for, another issue's close, or a
/// later edit never counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_notes_issue_closed_by_the_team_resolves_it() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    enable(&a, &g, quiet_mirror());
    let repo_id = connect(&a).await;
    let closed = |n: u64| a.code.work_closed_by_team(&repo_id, n).unwrap();
    // A work item in roll (a guest's note), done there.
    let item = a.ok("POST", "/v1/code/repos/acme/app/work", Some(json!({ "title": "Preview feedback: a guest's" }))).await;
    let n0 = item["number"].as_u64().unwrap();
    assert_eq!(closed(n0), None, "open");
    a.ok("PATCH", &format!("/v1/code/work/{}", item["id"].as_str().unwrap()), Some(json!({ "state": "done" }))).await;
    assert_eq!(closed(n0), Some(format!("work item #{n0}")));

    // A team note's GitHub issue, closed by someone who can't push: not the team's word.
    let row = a.code.find_repo("acme", "app").unwrap();
    let (n, url) = a.code.open_github_issue(&row, "Preview feedback: cut off", "the note", &["preview-feedback".to_string()]).await.unwrap().unwrap();
    let gh: u64 = url.rsplit('/').next().unwrap().parse().unwrap();
    g.mock.perms.lock().insert("maintainer".into(), "write".into());
    let issue = g.mock.issues.lock().iter().find(|i| i["number"] == gh).cloned().unwrap();
    let event = |action: &str, state: &str, sender: &str| {
        let mut i = issue.clone();
        i["state"] = json!(state);
        json!({ "action": action, "issue": i, "repository": repo_json(&g.mock), "sender": { "login": sender, "id": 7 }, "installation": { "id": INSTALLATION } })
    };
    let ar = &a;
    let state = |n: u64| async move { ar.ok("GET", &format!("/v1/code/repos/acme/app/work/{n}"), None).await["state"].clone() };
    assert_eq!(hook(&a, "issues", "n-1", &event("closed", "closed", "stranger"), SECRET).await, StatusCode::OK);
    assert_eq!(state(n).await, "done", "closed in roll all the same");
    assert_eq!(closed(n), None, "a close GitHub can't vouch for");
    // Reopened, then closed by a maintainer: theirs counts, and an edit after doesn't undo it.
    assert_eq!(hook(&a, "issues", "n-2", &event("reopened", "open", "stranger"), SECRET).await, StatusCode::OK);
    assert_eq!(state(n).await, "open");
    assert_eq!(hook(&a, "issues", "n-3", &event("closed", "closed", "maintainer"), SECRET).await, StatusCode::OK);
    assert_eq!(closed(n), Some(format!("GitHub issue #{gh}")));
    assert_eq!(hook(&a, "issues", "n-4", &event("edited", "closed", "stranger"), SECRET).await, StatusCode::OK);
    assert_eq!(closed(n), Some(format!("GitHub issue #{gh}")));

    // Someone else's issue closed by the maintainer: not a note's.
    let mut theirs = issue_json(7, "Not a note", "open", &[]);
    theirs["author_association"] = json!("MEMBER");
    let opened = json!({ "action": "opened", "issue": theirs, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "issues", "n-5", &opened, SECRET).await, StatusCode::OK);
    theirs["state"] = json!("closed");
    let shut = json!({ "action": "closed", "issue": theirs, "repository": repo_json(&g.mock), "sender": { "login": "maintainer", "id": 7 }, "installation": { "id": INSTALLATION } });
    assert_eq!(hook(&a, "issues", "n-6", &shut, SECRET).await, StatusCode::OK);
    let w7 = a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().iter().find(|w| w["source"] == "github#7").cloned().unwrap();
    assert_eq!(w7["state"], "done");
    assert_eq!(closed(w7["number"].as_u64().unwrap()), None);
}


/// A person (not the admin) connects their own GitHub through the App's web flow, lists what it
/// reaches, and imports a repository they can push to into an owner they manage; the state is
/// single-use and bound to the browser that asked; a token GitHub stops taking is renewed once,
/// and a dead authorization is forgotten (409); disconnecting revokes it at GitHub.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_connect_github_and_import_their_own_repos() {
    const ADMIN: &str = "admin-secret";
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let a = common::app(Some(ADMIN));
    let mut config = AppConfig::new(1, test_key(), SECRET, "roll-test");
    config.api_base = format!("{}/api", g.base);
    config.web_base = format!("{}/git", g.base);
    config.client_id = Some("Iv1.client".into());
    config.client_secret = Some("client-secret".into());
    let client = ClientOptions { max_retries: 1, timeout: Duration::from_secs(10), ..Default::default() };
    github::enable(&a.code, config, Options { mirror: quiet_mirror(), client, webhook_budget: PATIENT, ..Default::default() }).unwrap();
    assert_eq!(a.ok("GET", "/v1/code/github", None).await["user_auth"], true);
    for (owner, kind) in [("ada", "user"), ("acme", "org")] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": owner, "kind": kind })), Some(ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let token = |name: &'static str| {
        let a = &a;
        async move { a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": name })), Some(ADMIN)).await.1["token"].as_str().unwrap().to_string() }
    };
    a.bot("ada", "bot", &[], Some(ADMIN)).await;
    let (ada_token, agent) = (token("laptop").await, token("agent:bot").await);
    let ada = Some(ada_token.as_str());
    let import = json!({ "owner": "ada", "name": "app", "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } });

    // Not connected yet: nothing to list, and nothing to import but with the admin token.
    assert_eq!(a.req("GET", "/v1/code/github/me?owner=ada", None, ada).await, (StatusCode::OK, json!({ "connected": false, "enabled": true })));
    let (s, v) = a.req("GET", "/v1/code/github/me/repos?owner=ada", None, ada).await;
    assert_eq!((s, &v["connected"]), (StatusCode::CONFLICT, &json!(false)), "{v}");
    let (s, v) = a.req("POST", "/v1/code/repos", Some(import.clone()), ada).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("connect GitHub"), "{v}");

    // Starting the web flow: a dashboard path only; the state is bound to this browser's cookie.
    let bearer = format!("Bearer {ada_token}");
    let authorize = |return_to: &'static str| {
        let (a, bearer) = (&a, bearer.clone());
        async move {
            let req = axum::http::Request::post("/v1/code/github/me/authorize")
                .header("authorization", bearer)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(json!({ "owner": "ada", "return_to": return_to }).to_string()))
                .unwrap();
            let r = a.send(req).await;
            let status = r.status();
            let cookie = r.headers().get("set-cookie").map(|v| v.to_str().unwrap().to_string());
            let body: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
            (status, cookie, body)
        }
    };
    for bad in ["//evil.example/x", "https://evil.example", "/\\evil", "dashboard"] {
        assert_eq!(authorize(bad).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (s, cookie, body) = authorize("/dashboard/projects/new?step=2").await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let cookie = cookie.unwrap();
    assert!(cookie.starts_with("roll_github_oauth=") && cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax") && cookie.contains("Secure"), "{cookie}");
    let browser = cookie.split(';').next().unwrap().to_string();
    let url = url::Url::parse(body["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.path(), "/git/login/oauth/authorize");
    let qp: HashMap<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!((qp["client_id"].as_str(), qp["redirect_uri"].as_str()), ("Iv1.client", "https://api.roll.sh/v1/code/github/callback"));
    let state = qp["state"].clone();
    let callback = |state: String, code: &'static str, cookie: Option<String>| {
        let a = &a;
        async move {
            let mut req = axum::http::Request::get(format!("/v1/code/github/callback?code={code}&state={state}"));
            if let Some(c) = cookie {
                req = req.header("cookie", c);
            }
            let r = a.send(req.body(axum::body::Body::empty()).unwrap()).await;
            assert_eq!(r.status(), StatusCode::FOUND);
            r.headers().get("location").unwrap().to_str().unwrap().to_string()
        }
    };
    // Another browser (no cookie, or someone else's) can't finish it, and the state is spent.
    assert_eq!(callback(state.clone(), "good", Some("roll_github_oauth=someone-elses".into())).await, "https://roll.sh/dashboard/projects/new?step=2&github=error&reason=state");
    assert_eq!(callback(state, "good", Some(browser.clone())).await, "https://roll.sh/dashboard?github=error&reason=state", "single-use");
    // GitHub refusing the code; then the real thing.
    let (_, cookie, body) = authorize("/dashboard/projects/new").await;
    let state = |b: &Value| url::Url::parse(b["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
    let browser = cookie.unwrap().split(';').next().unwrap().to_string();
    assert_eq!(callback(state(&body), "stale", Some(browser)).await, "https://roll.sh/dashboard/projects/new?github=error&reason=github");
    let (_, cookie, body) = authorize("/dashboard/projects/new").await;
    let browser = cookie.unwrap().split(';').next().unwrap().to_string();
    assert_eq!(callback(state(&body), "good", Some(browser)).await, "https://roll.sh/dashboard/projects/new?github=connected");
    let me = a.req("GET", "/v1/code/github/me?owner=ada", None, ada).await.1;
    assert_eq!((&me["connected"], &me["login"], &me["id"], &me["avatar_url"]), (&json!(true), &json!("ada-gh"), &json!(42), &json!("https://avatars.example/42")), "{me}");
    assert!(me["expires_at"].as_i64().unwrap() > chrono::Utc::now().timestamp() + 86_400, "the refresh token's expiry: {me}");
    // The token is kept sealed, never in the clear.
    let kept: String = a.code.db.sql().query_row("SELECT access_token FROM github_people", (), |r| r.get::<_, String>(0)).unwrap();
    assert!(kept.starts_with("v1:") && !kept.contains("ghu_"), "{kept}");

    // What the person's token reaches, newest push first, filtered by q.
    let (s, list) = a.req("GET", "/v1/code/github/me/repos?owner=ada", None, ada).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let names: Vec<&str> = list["repos"].as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap()).collect();
    assert_eq!(names, ["acme/app", "acme/old"]);
    assert_eq!(list["installations"], json!([{ "id": INSTALLATION, "account": "acme", "account_type": "Organization" }]));
    assert_eq!((&list["truncated"], &list["repos"][0]["installation_id"], &list["repos"][0]["can_import"], &list["repos"][1]["can_import"]), (&json!(false), &json!(INSTALLATION), &json!(true), &json!(false)));
    assert_eq!(list["repos"][1]["default_branch"], "trunk");
    let only: Vec<Value> = a.req("GET", "/v1/code/github/me/repos?owner=ada&q=OLD", None, ada).await.1["repos"].as_array().unwrap().clone();
    assert_eq!(only.len(), 1);
    // Someone else, or the owner's agent, sees none of it.
    let agent = Some(agent.as_str());
    assert_eq!(a.req("GET", "/v1/code/github/me/repos?owner=ada", None, agent).await.0, StatusCode::FORBIDDEN);
    assert_eq!(a.req("POST", "/v1/code/repos", Some(import.clone()), agent).await.0, StatusCode::FORBIDDEN, "an agent's token");

    // Importing: only what the person can push to, through an installation they reach.
    g.mock.read_only.store(true, Ordering::SeqCst);
    let (s, v) = a.req("POST", "/v1/code/repos", Some(import.clone()), ada).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    g.mock.read_only.store(false, Ordering::SeqCst);
    let mut elsewhere = import.clone();
    elsewhere["source"]["github"]["installation_id"] = json!(99);
    assert_eq!(a.req("POST", "/v1/code/repos", Some(elsewhere), ada).await.0, StatusCode::FORBIDDEN, "an installation the person doesn't reach");
    // One the person reaches, but on another account than the repository's (their own, here): not
    // how acme/app comes in.
    g.mock.personal_install.store(true, Ordering::SeqCst);
    let mut other_account = import.clone();
    other_account["source"]["github"]["installation_id"] = json!(PERSONAL);
    assert_eq!(a.req("POST", "/v1/code/repos", Some(other_account), ada).await.0, StatusCode::FORBIDDEN, "an installation on another account");
    g.mock.personal_install.store(false, Ordering::SeqCst);
    let (s, v) = a.req("POST", "/v1/code/repos", Some(import.clone()), ada).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!((v["source"].as_str(), v["github"]["owner"].as_str()), (Some("github"), Some("acme")), "{v}");
    until("import", || async { a.req("GET", "/v1/code/repos/ada/app", None, ada).await.1["import"]["state"] == "done" }).await;
    let list = a.req("GET", "/v1/code/github/me/repos?owner=ada", None, ada).await.1;
    assert_eq!(list["repos"][0]["connected_repo"], "ada/app");

    // GitHub stops taking the token: renewed once with the refresh token, quietly.
    g.mock.user_tokens.lock().clear();
    let (s, v) = a.req("GET", "/v1/code/github/me/repos?owner=ada", None, ada).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // …and when the refresh is refused too, the authorization is forgotten: connect again.
    g.mock.user_tokens.lock().clear();
    g.mock.refuse_refresh.store(true, Ordering::SeqCst);
    let (s, v) = a.req("GET", "/v1/code/github/me/repos?owner=ada", None, ada).await;
    assert_eq!((s, &v["connected"], &v["reconnect"]), (StatusCode::CONFLICT, &json!(false), &json!(true)), "{v}");
    assert_eq!(a.req("GET", "/v1/code/github/me?owner=ada", None, ada).await.1, json!({ "connected": false, "enabled": true }));

    // Disconnecting forgets the tokens here and revokes them at GitHub.
    g.mock.refuse_refresh.store(false, Ordering::SeqCst);
    let (_, cookie, body) = authorize("/dashboard").await;
    let browser = cookie.unwrap().split(';').next().unwrap().to_string();
    assert_eq!(callback(state(&body), "good", Some(browser)).await, "https://roll.sh/dashboard?github=connected");
    let live = g.mock.user_tokens.lock().iter().next().cloned().unwrap();
    assert_eq!(a.req("DELETE", "/v1/code/github/me?owner=ada", None, ada).await.0, StatusCode::NO_CONTENT);
    assert_eq!(a.req("GET", "/v1/code/github/me?owner=ada", None, ada).await.1, json!({ "connected": false, "enabled": true }));
    until("revoked at GitHub", || async { g.mock.revoked.lock().contains(&live) }).await;
}

/// The one-button flow: a person who has the App installed nowhere authorizes and is sent straight
/// on to GitHub's install page, then comes back through the setup URL to where they left (the
/// trip's state, or this browser's cookie when GitHub's page drops it, as an installation's own
/// settings page does); an install that didn't start in roll lands on /dashboard/code; and with "Request
/// user authorization during installation" a token is kept only from a callback with roll's state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn people_install_the_app_and_land_back_where_they_left() {
    const ADMIN: &str = "admin-secret";
    let g = github_mock().await;
    let a = common::app(Some(ADMIN));
    let mut config = AppConfig::new(1, test_key(), SECRET, "roll-test");
    config.api_base = format!("{}/api", g.base);
    config.web_base = format!("{}/git", g.base);
    config.client_id = Some("Iv1.client".into());
    config.client_secret = Some("client-secret".into());
    let client = ClientOptions { max_retries: 1, timeout: Duration::from_secs(10), ..Default::default() };
    github::enable(&a.code, config, Options { mirror: quiet_mirror(), client, webhook_budget: PATIENT, ..Default::default() }).unwrap();
    let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "ada", "kind": "user" })), Some(ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let ada = a.req("POST", "/v1/code/owners/ada/tokens", Some(json!({ "name": "laptop" })), Some(ADMIN)).await.1["token"].as_str().unwrap().to_string();
    let picker = "/dashboard/projects/p1?add=repo";

    // A trip to GitHub (`authorize` or `install`): its URL's state, and this browser's cookie.
    let start = |route: &'static str| {
        let (a, bearer) = (&a, format!("Bearer {ada}"));
        async move {
            let req = axum::http::Request::post(format!("/v1/code/github/me/{route}"))
                .header("authorization", bearer)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(json!({ "owner": "ada", "return_to": picker }).to_string()))
                .unwrap();
            let r = a.send(req).await;
            assert_eq!(r.status(), StatusCode::OK, "{route}");
            let cookie = r.headers().get("set-cookie").unwrap().to_str().unwrap().to_string();
            assert!(cookie.contains("Path=/v1/code/github;") && cookie.contains("HttpOnly"), "{cookie}");
            let body: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
            let url = url::Url::parse(body["url"].as_str().unwrap()).unwrap();
            let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
            (url.path().to_string(), state, cookie.split(';').next().unwrap().to_string())
        }
    };
    let back = |path: String, cookie: Option<String>| {
        let a = &a;
        async move {
            let mut req = axum::http::Request::get(path);
            if let Some(c) = cookie {
                req = req.header("cookie", c);
            }
            let r = a.send(req.body(axum::body::Body::empty()).unwrap()).await;
            assert_eq!(r.status(), StatusCode::FOUND);
            r.headers().get("location").unwrap().to_str().unwrap().to_string()
        }
    };
    let me = || async { a.req("GET", "/v1/code/github/me?owner=ada", None, Some(ada.as_str())).await.1["connected"].clone() };

    // Installed nowhere yet: authorizing goes straight on to the install page, same browser.
    g.mock.no_installs.store(true, Ordering::SeqCst);
    let (_, state, browser) = start("authorize").await;
    let to = back(format!("/v1/code/github/callback?code=good&state={state}"), Some(browser.clone())).await;
    let to = url::Url::parse(&to).unwrap();
    assert_eq!(to.path(), "/git/apps/roll-test/installations/new");
    let install_state = to.query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
    assert_eq!(me().await, json!(true), "the authorization is kept before going on");
    // GitHub's setup redirect brings it back to the picker, once.
    g.mock.no_installs.store(false, Ordering::SeqCst);
    let setup = |state: &str, action: &str| format!("/v1/code/github/setup?installation_id={INSTALLATION}&setup_action={action}&state={state}");
    assert_eq!(back(setup(&install_state, "install"), Some(browser.clone())).await, format!("https://roll.sh{picker}&github=installed"));
    assert_eq!(back(setup(&install_state, "install"), Some(browser.clone())).await, "https://roll.sh/dashboard/code?github=installed", "single-use");
    // Installed somewhere: authorizing comes straight back.
    let (_, state, browser) = start("authorize").await;
    assert_eq!(back(format!("/v1/code/github/callback?code=good&state={state}"), Some(browser)).await, format!("https://roll.sh{picker}&github=connected"));

    // "Add repositories on GitHub": its install page with roll's state…
    let (path, state, browser) = start("install").await;
    assert_eq!(path, "/git/apps/roll-test/installations/new");
    assert_eq!(back(setup(&state, "request"), Some(browser)).await, format!("https://roll.sh{picker}&github=requested"), "an organisation's owners approve it");
    // …or an installation's own settings page, which drops the state: the cookie finds the trip.
    let (_, _, browser) = start("install").await;
    let update = format!("/v1/code/github/setup?installation_id={INSTALLATION}&setup_action=update");
    assert_eq!(back(update.clone(), Some(browser)).await, format!("https://roll.sh{picker}&github=installed"));
    assert_eq!(back(update, None).await, "https://roll.sh/dashboard/code?github=installed", "an install that didn't start in roll");

    // OAuth during installation: a code without roll's state is never kept, even for this browser…
    assert_eq!(a.req("DELETE", "/v1/code/github/me?owner=ada", None, Some(ada.as_str())).await.0, StatusCode::NO_CONTENT);
    let (_, _, browser) = start("install").await;
    let stateless = format!("/v1/code/github/callback?code=good&installation_id={INSTALLATION}&setup_action=install");
    assert_eq!(back(stateless, Some(browser)).await, format!("https://roll.sh{picker}&github=installed"));
    assert_eq!(me().await, json!(false), "a code without roll's state could be anyone's");
    // …and with it, the visit connects the person too.
    let (_, state, browser) = start("install").await;
    let with_state = format!("/v1/code/github/callback?code=good&installation_id={INSTALLATION}&setup_action=install&state={state}");
    assert_eq!(back(with_state, Some(browser)).await, format!("https://roll.sh{picker}&github=installed"));
    assert_eq!(me().await, json!(true));
}

/// Who is in which org: Ada manages acme, Bo writes in acme, Cy manages beta.
struct Members {
    acme: String,
    beta: String,
    people: HashMap<String, String>,
}

impl code_control::OrgReach for Members {
    fn orgs(&self, user: &str) -> Result<code_control::Orgs, String> {
        use code_control::{OrgAccess, RepoPermission};
        let orgs = match user {
            "usr_ada" => vec![(self.acme.clone(), OrgAccess { repos: Some(RepoPermission::Admin), manages: true })],
            "usr_bo" => vec![(self.acme.clone(), OrgAccess { repos: Some(RepoPermission::Write), manages: false })],
            "usr_cy" => vec![(self.beta.clone(), OrgAccess { repos: Some(RepoPermission::Admin), manages: true })],
            _ => vec![],
        };
        Ok(code_control::Orgs(Arc::new(orgs.into_iter().collect())))
    }
    fn orgs_of_owner(&self, code_owner: &str) -> Result<code_control::Orgs, String> {
        let user = self.people.iter().find(|(_, id)| *id == code_owner).map(|(u, _)| format!("usr_{u}")).unwrap_or_default();
        self.orgs(&user)
    }
}

/// roll code with roll's GitHub App (and its client id and secret) against the GitHub mock: the
/// people Ada, Bo and Cy, and the orgs acme and beta ([`Members`]).
struct Bench {
    g: GitHub,
    _tmp: tempfile::TempDir,
    a: App,
    ids: HashMap<String, String>,
}

const BENCH_ADMIN: &str = "admin-secret";
const SETTINGS: &str = "/dashboard/settings/github";

async fn bench() -> Bench {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let a = common::app(Some(BENCH_ADMIN));
    let mut config = AppConfig::new(1, test_key(), SECRET, "roll-test");
    config.api_base = format!("{}/api", g.base);
    config.web_base = format!("{}/git", g.base);
    config.client_id = Some("Iv1.client".into());
    config.client_secret = Some("client-secret".into());
    let client = ClientOptions { max_retries: 1, timeout: Duration::from_secs(10), ..Default::default() };
    github::enable(&a.code, config, Options { mirror: quiet_mirror(), client, webhook_budget: PATIENT, ..Default::default() }).unwrap();
    for (owner, kind) in [("ada", "user"), ("bo", "user"), ("cy", "user"), ("acme", "org"), ("beta", "org")] {
        let (s, v) = a.req("POST", "/v1/code/owners", Some(json!({ "name": owner, "kind": kind })), Some(BENCH_ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
    }
    let ids: HashMap<String, String> = ["ada", "bo", "cy", "acme", "beta"].iter().map(|n| (n.to_string(), a.code.db.owner(n).unwrap().unwrap().id)).collect();
    let people = ["ada", "bo", "cy"].iter().map(|n| (n.to_string(), ids[*n].clone())).collect();
    a.code.set_org_reach(Arc::new(Members { acme: ids["acme"].clone(), beta: ids["beta"].clone(), people }));
    Bench { g, _tmp: tmp, a, ids }
}

impl Bench {
    fn signed_in(&self, who: &str) -> roll_auth::SignedIn {
        roll_auth::SignedIn { user: format!("usr_{who}"), handle: who.into(), admin: false, code_owner: self.ids.get(who).cloned(), fresh_until: 0, session: format!("ses_{who}") }
    }

    /// A request in `who`'s signed-in session.
    async fn session(&self, who: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let mut req = axum::http::Request::builder().method(method).uri(path).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(self.signed_in(who));
        let r = self.a.send(req).await;
        let s = r.status();
        (s, serde_json::from_slice::<Value>(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap_or_default())
    }

    /// `who` connects `owner`'s GitHub from its settings (naming `installation`, or not): GitHub's
    /// web flow in their browser, back through the callback. Where the browser lands.
    async fn connect(&self, who: &str, owner: &str, installation: Option<u64>) -> String {
        let body = json!({ "return_to": SETTINGS, "installation_id": installation });
        let mut req = axum::http::Request::post(format!("/v1/code/owners/{owner}/github/connect")).header("content-type", "application/json").body(axum::body::Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(self.signed_in(who));
        let r = self.a.send(req).await;
        assert_eq!(r.status(), StatusCode::OK);
        let browser = r.headers().get("set-cookie").unwrap().to_str().unwrap().split(';').next().unwrap().to_string();
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
        let url = url::Url::parse(body["url"].as_str().unwrap()).unwrap();
        assert_eq!(url.path(), "/git/login/oauth/authorize");
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.to_string();
        let r = self.a.send(axum::http::Request::get(format!("/v1/code/github/callback?code=good&state={state}")).header("cookie", browser).body(axum::body::Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::FOUND);
        r.headers().get("location").unwrap().to_str().unwrap().to_string()
    }

    /// A turn of `who`'s signed-in chat with `owner/handle`, running as a dispatched one is. Its id
    /// and the bot's token for it.
    async fn chat_turn(&self, who: &str, owner: &str, handle: &str, key: &str) -> (String, String) {
        let (s, t) = self.session(who, "POST", &format!("/v1/code/agents/{owner}/bots/{handle}/chat"), json!({ "message": "bring the app in", "key": key })).await;
        assert!(s.is_success(), "{s} {t}");
        let turn = t["id"].as_str().unwrap().to_string();
        for _ in 0..100 {
            let state: String = self.a.code.db.sql().query_row("SELECT state FROM bot_turns WHERE id = ?", [turn.as_str()], |r| r.get(0)).unwrap();
            if !matches!(state.as_str(), "queued" | "dispatching") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        self.set(&turn, "state = 'running', direct_chat = 1, attended = 1, untrusted = 0, report = NULL, ended_at = NULL");
        (turn.clone(), self.a.code.mint_turn_token(&turn, i64::MAX).unwrap())
    }

    fn set(&self, turn: &str, set: &str) {
        self.a.code.db.sql().execute(&format!("UPDATE bot_turns SET {set} WHERE id = ?"), [turn]).unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.a.code.db.sql().query_row(sql, (), |r| r.get(0)).unwrap()
    }

    async fn answer(&self, who: &str, request: &Value, option: &str) -> (StatusCode, Value) {
        let owner: String = self
            .a
            .code
            .db
            .sql()
            .query_row("SELECT o.name FROM bot_sessions s JOIN bots b ON b.id = s.bot_id JOIN owners o ON o.id = b.owner_id WHERE s.id = ?", [request["session"].as_str().unwrap()], |r| r.get(0))
            .unwrap();
        self.session(who, "POST", &format!("/v1/code/agents/{owner}/bots/requests/{}/answer", request["id"].as_str().unwrap()), json!({ "option": option })).await
    }
}

/// docs/code/http-api.md "GitHub": one connection per roll account. Binding an installation needs
/// someone who manages the owner and administers it on GitHub (their token used once, never kept),
/// and binds it to one owner only; then every member lists and imports through the installation's
/// own token, nobody else sees its repositories, and several installations are the person's pick.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_github_connection_serves_the_whole_account() {
    let b = bench().await;
    let (a, g) = (&b.a, &b.g);
    let import = |owner: &str, name: &str| json!({ "owner": owner, "name": name, "source": { "github": { "installation_id": INSTALLATION, "owner": "acme", "repo": "app" } } });

    // Not connected: members see so; only who manages acme connects it.
    let v = b.session("bo", "GET", "/v1/code/owners/acme/github", Value::Null).await.1;
    assert_eq!((&v["connections"], &v["can_manage"], &v["can_import"], &v["connect"]), (&json!([]), &json!(false), &json!(true), &json!(true)), "{v}");
    assert_eq!(b.session("bo", "POST", "/v1/code/owners/acme/github/connect", json!({ "return_to": SETTINGS })).await.0, StatusCode::FORBIDDEN);

    // A plain member of the GitHub organisation can't bind its installation.
    g.mock.not_org_admin.store(true, Ordering::SeqCst);
    assert_eq!(b.connect("ada", "acme", Some(INSTALLATION)).await, format!("https://roll.sh{SETTINGS}?github=error&reason=not_admin"));
    // Without naming one, they're sent on to install it somewhere they administer.
    assert!(b.connect("ada", "acme", None).await.contains("/git/apps/roll-test/installations/new?state="));
    assert_eq!(b.count("SELECT COUNT(*) FROM github_bindings"), 0);
    g.mock.not_org_admin.store(false, Ordering::SeqCst);

    // An owner of it binds it; the token was used once: never kept, revoked at GitHub.
    assert_eq!(b.connect("ada", "acme", None).await, format!("https://roll.sh{SETTINGS}?github=connected"));
    assert_eq!(b.count("SELECT COUNT(*) FROM github_people"), 0, "no person's token is kept");
    until("the bind's token revoked", || async { !g.mock.revoked.lock().is_empty() }).await;
    let audit = b.count("SELECT COUNT(*) FROM bot_audit WHERE action = 'github.bound' AND bot_id IS NULL");
    assert_eq!(audit, 1);

    // Every member sees the one connection, and lists through it with no token of their own.
    let v = b.session("bo", "GET", "/v1/code/owners/acme/github", Value::Null).await.1;
    let c = &v["connections"][0];
    assert_eq!((&c["installation_id"], &c["account"], &c["account_type"], &c["repositories"], &c["bound_by"]), (&json!(INSTALLATION), &json!("acme"), &json!("Organization"), &json!(1), &json!("ada")), "{v}");
    assert!(c["manage_url"].as_str().unwrap().ends_with("/organizations/acme/settings/installations/7"), "{c}");
    let (s, list) = b.session("bo", "GET", "/v1/code/owners/acme/github/repos", Value::Null).await;
    assert_eq!((s, &list["repos"][0]["full_name"], &list["repos"][0]["can_import"]), (StatusCode::OK, &json!("acme/app"), &json!(true)), "{list}");
    // Nobody outside acme sees it.
    assert_eq!(b.session("cy", "GET", "/v1/code/owners/acme/github", Value::Null).await.0, StatusCode::NOT_FOUND);
    assert_eq!(b.session("cy", "GET", "/v1/code/owners/acme/github/repos", Value::Null).await.0, StatusCode::NOT_FOUND);
    assert_eq!(b.session("cy", "GET", "/v1/code/owners/beta/github/repos", Value::Null).await.1["repos"], json!([]), "beta's own list has none of acme's");

    // Bound to acme: beta can't bind it, nor import through it.
    assert_eq!(b.connect("cy", "beta", Some(INSTALLATION)).await, format!("https://roll.sh{SETTINGS}?github=error&reason=bound_elsewhere"));
    let (s, v) = b.session("cy", "POST", "/v1/code/owners/beta/github/bind", json!({ "installation_id": INSTALLATION })).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("not_verified")), "{v}");
    assert_eq!(b.session("cy", "POST", "/v1/code/repos", import("beta", "app")).await.0, StatusCode::FORBIDDEN);

    // A member imports with write on acme; GitHub's private stays private.
    g.mock.private.store(true, Ordering::SeqCst);
    let (s, v) = b.session("bo", "POST", "/v1/code/repos", import("acme", "app")).await;
    assert_eq!((s, v["visibility"].as_str()), (StatusCode::CREATED, Some("private")), "{v}");
    g.mock.private.store(false, Ordering::SeqCst);
    until("import", || async { a.req("GET", "/v1/code/repos/acme/app", None, Some(BENCH_ADMIN)).await.1["import"]["state"] == "done" }).await;
    assert_eq!(b.session("bo", "GET", "/v1/code/owners/acme/github/repos", Value::Null).await.1["repos"][0]["connected_repo"], "acme/app");
    assert_eq!(b.count("SELECT COUNT(*) FROM github_people"), 0);

    // Several installations the person administers: they pick one; only one their trip verified.
    g.mock.personal_install.store(true, Ordering::SeqCst);
    assert_eq!(b.connect("ada", "ada", None).await, format!("https://roll.sh{SETTINGS}?github=pick"));
    let pending = b.session("ada", "GET", "/v1/code/owners/ada/github", Value::Null).await.1["pending"].clone();
    assert_eq!(pending.as_array().map(Vec::len), Some(2), "{pending}");
    let (s, v) = b.session("ada", "POST", "/v1/code/owners/ada/github/bind", json!({ "installation_id": PERSONAL })).await;
    assert_eq!((s, &v["connections"][0]["account"], &v["connections"][0]["account_type"]), (StatusCode::OK, &json!("ada-gh"), &json!("User")), "{v}");
    assert_eq!(a.code.db.sql().query_row("SELECT owner_id FROM github_bindings WHERE installation_id = ?", [INSTALLATION as i64], |r| r.get::<_, String>(0)).unwrap(), b.ids["acme"], "acme's stays acme's");

    // Uninstalled on GitHub: the binding goes.
    let deleted = json!({ "action": "deleted", "installation": { "id": PERSONAL, "account": { "login": "ada-gh", "id": 42, "type": "User" } } });
    assert!(hook(a, "installation", "d-uninstall", &deleted, SECRET).await.is_success());
    until("unbound", || async { b.count("SELECT COUNT(*) FROM github_bindings WHERE installation_id = 8") == 0 }).await;
}

/// docs/code/bots.md §4.6: a bot uses its owner's one connection. An org bot lists in any turn and
/// asks its person's one yes to import (only they answer, everything read again then); with nothing
/// bound, its owner gets one ask for its admins, and binding an installation wakes the waiting bot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_org_bot_uses_its_orgs_github_connection() {
    let b = bench().await;
    let (a, g) = (&b.a, &b.g);
    let (s, v) = a.req("POST", "/v1/code/agents/acme/bots", Some(json!({ "handle": "rev", "provider": "claude", "home": { "kind": "sandbox" }, "access": [] })), Some(BENCH_ADMIN)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (turn, token) = b.chat_turn("bo", "acme", "rev", "k1").await;
    let rev = Some(token.as_str());
    let list = "/v1/code/agents/acme/bots/rev/github/repos";
    let import = "/v1/code/agents/acme/bots/rev/github/import";

    // Nothing bound: a status, and one ask for acme's admins (not per person, not per bot).
    let (s, v) = a.req("GET", list, None, rev).await;
    assert_eq!((s, v["status"].as_str(), v["owner"].as_str()), (StatusCode::OK, Some("install_app"), Some("acme")), "{v}");
    a.req("GET", list, None, rev).await;
    let waiting = b.session("ada", "GET", "/v1/code/owners/acme/github", Value::Null).await.1["waiting"].clone();
    assert_eq!(waiting, json!([{ "bot": "rev", "bot_owner": "acme", "since": waiting[0]["since"] }]));
    assert_eq!(b.count("SELECT COUNT(*) FROM bot_requests"), 0, "no card in anyone's chat");

    // The operator binds it: the waiting bot is woken in the chat it asked from.
    let (s, v) = a.req("POST", "/v1/code/owners/acme/github/bind", Some(json!({ "installation_id": INSTALLATION })), Some(BENCH_ADMIN)).await;
    assert_eq!((s, v["connections"].as_array().map(Vec::len)), (StatusCode::OK, Some(1)), "{v}");
    assert_eq!(b.count("SELECT COUNT(*) FROM github_install_waits"), 0);
    let woke: String = a.code.db.sql().query_row("SELECT message FROM bot_turns WHERE key LIKE 'github-bound:%'", (), |r| r.get(0)).unwrap();
    assert!(woke.contains("acme's GitHub is connected now"), "{woke}");

    // Any turn lists, attended or not; the token never shows.
    b.set(&turn, "attended = 0, direct_chat = 0");
    let (s, v) = a.req("GET", list, None, rev).await;
    assert_eq!((s, v["status"].as_str(), v["repos"][0]["full_name"].as_str()), (StatusCode::OK, Some("ok"), Some("acme/app")), "{v}");
    assert!(!v.to_string().contains("ghs_"), "{v}");
    // Only into its own org; an installation that isn't acme's reads as one it doesn't reach.
    let (s, v) = a.req("POST", import, Some(json!({ "repo": "acme/app", "into": "beta" })), rev).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("outside_its_org")), "{v}");
    let v = a.req("POST", import, Some(json!({ "repo": "acme/app", "installation_id": PERSONAL })), rev).await.1;
    assert_eq!(v["status"], "not_in_connection", "{v}");
    let v = a.req("POST", import, Some(json!({ "repo": "acme/app", "visibility": "public" })), rev).await;
    assert_eq!(v.1["code"], "bad_visibility");

    // One card for the import and the bot's access; only Bo (whose turn it is) says yes.
    b.set(&turn, "attended = 1, direct_chat = 1");
    let (s, v) = a.req("POST", import, Some(json!({ "repo": "acme/app" })), rev).await;
    assert_eq!((s, v["status"].as_str()), (StatusCode::ACCEPTED, Some("awaiting_approval")), "{v}");
    let card = v["request"].clone();
    assert_eq!((card["github"]["action"].as_str(), card["github"]["into"].as_str(), card["github"]["visibility"].as_str()), (Some("import"), Some("acme"), Some("public")), "{card}");
    let (s, v) = b.answer("ada", &card, "approve").await;
    assert!(matches!(s, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND), "not even an org admin answers for Bo: {s} {v}");
    let open: String = a.code.db.sql().query_row("SELECT state FROM bot_requests WHERE id = ?", [card["id"].as_str().unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(open, "open");
    // Made private on GitHub since: it comes in private, never more open.
    g.mock.private.store(true, Ordering::SeqCst);
    let (s, v) = b.answer("bo", &card, "approve").await;
    assert_eq!((s, &v["answer"]["github"]["repo"], &v["answer"]["github"]["level"]), (StatusCode::OK, &json!("acme/app"), &json!("write")), "{v}");
    assert_eq!(a.req("GET", "/v1/code/repos/acme/app", None, Some(BENCH_ADMIN)).await.1["visibility"], "private");
    g.mock.private.store(false, Ordering::SeqCst);
    until("import", || async { a.req("GET", "/v1/code/repos/acme/app", None, Some(BENCH_ADMIN)).await.1["import"]["state"] == "done" }).await;
    assert_eq!(a.req("GET", "/v1/code/repos/acme/app", None, rev).await.0, StatusCode::OK, "the bot reaches it");
    assert_eq!(b.count("SELECT COUNT(*) FROM github_people"), 0, "nobody's own GitHub");
    let v = a.req("POST", import, Some(json!({ "repo": "acme/app" })), rev).await.1;
    assert_eq!((v["status"].as_str(), v["repo"].as_str()), (Some("already_imported"), Some("acme/app")), "{v}");

    // The switch off: refused, and the bot can't turn it back on.
    assert_eq!(a.req("PATCH", "/v1/code/agents/acme/bots/rev", Some(json!({ "github_signin": false })), Some(BENCH_ADMIN)).await.0, StatusCode::OK);
    assert_eq!(a.req("GET", list, None, rev).await.1["code"], "github_off");
}

/// Connections from before bindings, bound once at start (docs/code/http-api.md "GitHub"): only an
/// installation that is provably a person's own (every connected repo theirs, each owned on GitHub
/// by their GitHub id) binds to their personal owner. One a collaborator imported a repo through,
/// one the operator imported for an org, and one shared by two owners stay unbound; and an unbind
/// after the migration survives the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migration_binds_only_a_persons_own_installation_once() {
    let b = bench().await;
    let a = &b.a;
    let link = |inst: u64, repo: &str, owner_id: u64| {
        let l = github::Link {
            installation_id: inst, owner: if owner_id == 42 { "ada-gh".into() } else { "victim".into() }, repo: repo.into(), url: format!("https://github.com/x/{repo}"),
            default_branch_protected: None, mirror: Default::default(), remote_head: None, connected: true, private: None, repository_id: Some(1000 + inst), repository_owner_id: Some(owner_id),
        };
        serde_json::to_string(&l).unwrap()
    };
    // Ada's GitHub is 42 (her own sign-in, kept before bindings); Cy's is 77.
    for (who, gh) in [("ada", 42i64), ("cy", 77)] {
        a.code.db.sql().execute(
            "INSERT INTO github_people (owner_id, github_id, login, access_token, created_at, updated_at) VALUES (?, ?, ?, 'sealed', 0, 0)",
            code_sql::params![b.ids[who], gh, format!("{who}-gh")],
        ).unwrap();
    }
    // 10: Ada's own account's repos (owned by 42) in Ada's owner. 9: Cy, a collaborator, imported
    // the victim org's repo (owned by 1) through its installation. 12: the operator imported the
    // org's repos for acme. 11: two owners' repos.
    for (owner, name, inst, gh_owner) in [("ada", "one", 10u64, 42u64), ("ada", "two", 10, 42), ("cy", "x", 9, 1), ("acme", "y", 12, 1), ("ada", "z", 11, 42), ("bo", "w", 11, 42)] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": owner, "name": name })), Some(BENCH_ADMIN)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        a.code.db.sql().execute("UPDATE repos SET source = 'github', github = ? WHERE id = ?", [link(inst, name, gh_owner), v["id"].as_str().unwrap().to_string()]).unwrap();
    }
    // `enable` ran it already, before these repos: the mark is the test's to clear, as a fresh start.
    a.code.db.sql().execute("DELETE FROM github_marks WHERE key = 'github-bindings-migrated'", ()).unwrap();
    assert_eq!(github::bindings::migrate(&a.code).unwrap(), 1);
    let bound: Vec<(i64, String, String)> = a.code.db.sql().query("SELECT installation_id, owner_id, account_type FROM github_bindings ORDER BY installation_id", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(bound, vec![(10, b.ids["ada"].clone(), "User".to_string())], "only Ada's own: never the victim's (9), the org's (12) or a shared one (11)");
    assert_eq!(b.count("SELECT COUNT(*) FROM bot_audit WHERE action = 'github.bound'"), 1);
    // Ada unbinds it; the next start (the migration again) leaves it unbound.
    assert_eq!(b.session("ada", "DELETE", "/v1/code/owners/ada/github/10", Value::Null).await.0, StatusCode::NO_CONTENT);
    assert_eq!(github::bindings::migrate(&a.code).unwrap(), 0);
    assert_eq!(b.count("SELECT COUNT(*) FROM github_bindings"), 0, "an unbind sticks");
}

/// GitHub Actions on roll for a repository, from one button (docs/code/ci-actions.md, "Turning it on"): what
/// keeps it from working is said first, with nothing changed; then it's turned on for the organisation and a
/// pull request is open on GitHub that changes `runs-on` lines and nothing else. Pressed again, it's that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn github_actions_move_to_roll_in_one_pull_request() {
    use base64::Engine as _;
    use code_control::ci_runners::{actions::ActionsConfig, hosted::Backend};
    const LIST: &str = "/v1/code/owners/acme/ci/actions/repos";
    const APP: &str = "/v1/code/owners/acme/ci/actions/repos/acme/app";
    let g = github_mock().await;
    let ci = "on: pull_request\njobs:\n  test:\n    runs-on: ubuntu-latest # small\n    steps: [{ run: make test }]\n  mac:\n    runs-on: macos-15\n    steps: [{ run: make }]\n";
    g.mock.workflows.lock().insert(".github/workflows/ci.yml".into(), ci.into());
    g.mock.private.store(true, Ordering::SeqCst);

    let mut cfg = ActionsConfig::new(Backend::External(Arc::new(instances::Instances::default())), "https://api.roll.sh".into());
    // What roll then sets up at GitHub is ci_actions.rs's.
    cfg.tick = Duration::from_secs(3600);
    let a = common::app_with(|c| c.ci_actions = Some(cfg));
    enable(&a, &g, quiet_mirror());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    // Nothing connected: there's nothing to list, and no way in by name.
    assert_eq!(a.ok("GET", LIST, None).await["repos"], json!([]));
    assert_eq!(a.req("POST", APP, None, None).await.0, StatusCode::NOT_FOUND);
    let owner = a.code.owner_or_404("acme").unwrap().id;
    let bind = "INSERT INTO github_bindings (installation_id, owner_id, account, account_type, bound_by, bound_at) VALUES (?, ?, 'acme', 'Organization', 'admin', 1)";
    a.code.db.sql().execute(bind, code_sql::params![INSTALLATION as i64, owner]).unwrap();
    let wrote = |what: &str| g.mock.calls.lock().iter().filter(|(_, p, _)| p == what).map(|(.., b)| b.clone()).collect::<Vec<_>>();
    let on = |v: Value| v["organisations"][0]["on"] == true;

    // The App may push code there, and nothing of what this takes.
    *g.mock.permissions.lock() = Some(json!({ "contents": "write", "workflows": "read" }));
    let v = a.ok("GET", LIST, None).await["repos"][0].clone();
    assert_eq!((&v["repo"], &v["needs"], &v["on"]), (&json!("acme/app"), &json!("permission"), &json!(false)), "{v}");
    assert!(v["needs_because"].as_str().unwrap().contains("Self-hosted runners and Workflows"), "{v}");
    assert!(v["approve_url"].as_str().unwrap().ends_with("/organizations/acme/settings/installations/7"), "{v}");
    assert_eq!(a.req("POST", APP, None, None).await.0, StatusCode::CONFLICT);
    assert!(wrote("createRef").is_empty());
    assert!(!on(a.ok("GET", "/v1/code/owners/acme/ci/actions", None).await));

    // An owner of the organisation approved it.
    *g.mock.permissions.lock() = Some(json!({ "organization_self_hosted_runners": "write", "workflows": "write" }));
    let v = a.ok("GET", LIST, None).await["repos"][0].clone();
    assert_eq!(v["needs"], Value::Null, "{v}");
    assert_eq!(v["moves"].as_array().unwrap().len(), 1);
    let m = &v["moves"][0];
    assert_eq!((&m["job"], &m["line"], &m["from"], &m["to"], &m["nanos_per_minute"], &m["tried"]), (&json!("test"), &json!(4), &json!("ubuntu-latest"), &json!("roll"), &json!(1_200_000), &json!(true)));
    assert_eq!(v["stays"][0]["job"], "mac");
    assert_eq!(a.ok("GET", &format!("{LIST}?q=other"), None).await["repos"], json!([]));

    // GitHub refuses the commit at first: pressed again, it starts its branch over.
    g.mock.refuse_commits.store(true, Ordering::SeqCst);
    let (s, v) = a.req("POST", APP, None, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("GitHub refused"), "{v}");
    g.mock.refuse_commits.store(false, Ordering::SeqCst);
    let v = a.ok("POST", APP, None).await;
    assert_eq!((&v["on"], &v["pull"]), (&json!(true), &json!({ "number": 50, "url": "https://github.com/acme/app/pull/50" })), "{v}");
    assert!(on(a.ok("GET", "/v1/code/owners/acme/ci/actions", None).await));
    assert_eq!(wrote("createRef")[0]["name"], "refs/heads/roll/github-actions");
    assert_eq!(wrote("updateRef").len(), 1);
    let commit = wrote("createCommitOnBranch").pop().unwrap()["input"].clone();
    assert_eq!((&commit["branch"]["repositoryNameWithOwner"], &commit["branch"]["branchName"]), (&json!("acme/app"), &json!("roll/github-actions")));
    let files = commit["fileChanges"]["additions"].as_array().unwrap();
    assert_eq!((files.len(), &files[0]["path"]), (1, &json!(".github/workflows/ci.yml")));
    let text = base64::engine::general_purpose::STANDARD.decode(files[0]["contents"].as_str().unwrap()).unwrap();
    assert_eq!(String::from_utf8(text).unwrap(), ci.replace("ubuntu-latest", "roll"));
    let again = a.ok("POST", APP, None).await;
    assert_eq!((&again["pull"], wrote("/repos/acme/app/pulls").len()), (&v["pull"], 1));
    // The repository was never brought to roll for it.
    assert_eq!(a.ok("GET", "/v1/code/repos", None).await, json!([]));

    // GitHub runs a public repository's jobs for free.
    g.mock.pulls.lock().clear();
    g.mock.private.store(false, Ordering::SeqCst);
    assert_eq!(a.ok("GET", LIST, None).await["repos"][0]["needs"], "public");
}

/// Every look begins with the branches, also while GitHub refuses the list of pull requests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_are_caught_up_with_while_pull_requests_cant_be_read() {
    let t = Apart::new(quiet_mirror()).await;
    t.g.mock.no_pulls.store(true, Ordering::SeqCst);
    for text in ["one\n", "two\n"] {
        let (_, unheard) = t.on_github("feature", "unheard.txt", text);
        assert!(t.a.code.github_reconcile_now(&t.repo_id).await.is_err(), "the list is refused");
        let branches = t.a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
        assert!(branches.as_array().unwrap().iter().any(|c| head_git(&t.a, &t.repo_id, c) == unheard), "{text}: {branches}");
    }
}

/// A branch that never comes through keeps nothing else waiting, not even what a look ended in the middle of before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_never_comes_through_goes_behind_the_rest() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    enable_with(&a, &g, Options { mirror: quiet_mirror(), reconcile_limit: Duration::from_millis(1_500), ..Default::default() });
    let id = connect(&a).await;
    let (main, feature) = (rev(tmp.path(), &w, "main"), rev(tmp.path(), &w, "feature"));
    git(tmp.path(), &w, &["checkout", "-qb", "stuck"]);
    write(&w, "stuck.txt", "stuck\n");
    git(tmp.path(), &w, &["add", "-A"]);
    git(tmp.path(), &w, &["commit", "-qm", "stuck"]);
    git(tmp.path(), &w, &["push", "-q", "origin", "stuck"]);
    *g.mock.stuck.lock() = Some(rev(tmp.path(), &w, "stuck"));
    for n in [21, 22] {
        g.mock.pulls.lock().insert(n, pr_json(&g.mock, n, &format!("branch-{n}"), &feature, &main));
    }
    // A look before this one ended in both of these, in the branch first.
    let before = json!({ "started": chrono::Utc::now().timestamp(), "page": 1, "failed": false, "late": ["refs/heads/stuck", "pull/22"] });
    a.code.db.sql().execute("INSERT INTO github_marks (key, value, at) VALUES (?, ?, 0)", [format!("reconciling:{id}"), before.to_string()]).unwrap();
    let changes = || a.code.db.sql().query("SELECT github_pr FROM changes WHERE github_pr IS NOT NULL ORDER BY github_pr", (), |r| r.get::<_, i64>(0)).unwrap();
    a.code.github_reconcile_now(&id).await.unwrap();
    assert_eq!(changes(), [21], "the branch took the rest of the time");
    a.code.github_reconcile_now(&id).await.unwrap();
    assert_eq!(changes(), [21, 22]);
    // Once it can be fetched, it comes in, and nothing is left.
    *g.mock.stuck.lock() = None;
    a.code.github_reconcile_now(&id).await.unwrap();
    let left: Vec<String> = a.code.db.sql().query("SELECT value FROM github_marks WHERE key = ?", [format!("reconciling:{id}")], |r| r.get(0)).unwrap();
    assert!(left.is_empty(), "{left:?}");
    let all = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    assert!(all.as_array().unwrap().iter().any(|c| head_git(&a, &id, c) == rev(tmp.path(), &w, "stuck")), "{all}");
}

/// An `issues` delivery of a new issue.
fn new_issue(m: &Mock, n: u64) -> Value {
    json!({ "action": "opened", "repository": repo_json(m), "installation": { "id": INSTALLATION }, "issue": issue_json(n, "New", "open", &[]) })
}

/// The change of pull request `n`, with its head's commit.
async fn change_of(a: &App, n: u64) -> Value {
    let ids: Vec<String> = a.code.db.sql().query("SELECT id FROM changes WHERE github_pr = ?", [n as i64], |r| r.get(0)).unwrap();
    assert_eq!(ids.len(), 1, "pull request {n} is one change");
    let mut c = a.ok("GET", &format!("/v1/code/changes/{}", ids[0]), None).await;
    c["head_git"] = json!(head_git(a, c["repo_id"].as_str().unwrap(), &c));
    c
}

/// Catching up asks GitHub beside the deliveries: one that comes meanwhile is handled at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivery_doesnt_wait_for_a_slow_catch_up() {
    let t = Apart::new(quiet_mirror()).await;
    t.g.mock.slow_pulls.store(6_000, Ordering::SeqCst);
    let (code, id) = (t.a.code.clone(), t.repo_id.clone());
    let look = tokio::spawn(async move { code.github_reconcile_now(&id).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = std::time::Instant::now();
    assert_eq!(hook(&t.a, "issues", "beside", &new_issue(&t.g.mock, 901), SECRET).await, StatusCode::OK);
    let took = began.elapsed();
    println!("a delivery beside a catch-up of 6 s: {took:?}");
    assert!(!look.is_finished(), "the catch-up still waits for GitHub");
    assert!(took < Duration::from_secs(3), "{took:?}");
    let work = t.a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    assert!(work.as_array().unwrap().iter().any(|w| w["source"] == "github#901"), "{work}");
    look.await.unwrap().unwrap();
}

/// What GitHub answered before a newer delivery never takes back what the delivery brought: a pull request closed meanwhile, one
/// whose branch was pushed to, and a branch that was pushed over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_answer_of_github_changes_nothing_a_newer_delivery_brought() {
    let t = Apart::new(quiet_mirror()).await;
    t.git(&["checkout", "-qb", "side2", "main"]);
    let (_, on_side) = t.on_github("side2", "side2.txt", "one\n");
    let feature = t.github_has("feature");
    let main = t.github_has("main");
    t.g.mock.pulls.lock().extend([(3, pr_json(&t.g.mock, 3, "feature", &feature, &main)), (4, pr_json(&t.g.mock, 4, "side2", &on_side, &main))]);
    t.a.code.github_reconcile_now(&t.repo_id).await.unwrap();
    assert_eq!((change_of(&t.a, 3).await["state"].clone(), change_of(&t.a, 4).await["head_git"].clone()), (json!("open"), json!(on_side)));

    // Both have a new title that no delivery told of: the list has it, as they were then.
    for n in [3, 4] {
        t.g.mock.pulls.lock().get_mut(&n).unwrap()["title"] = json!("Renamed");
    }
    t.g.mock.slow_pulls.store(4_000, Ordering::SeqCst);
    let asked = t.g.mock.pull_lists.load(Ordering::SeqCst);
    let (code, id) = (t.a.code.clone(), t.repo_id.clone());
    let look = tokio::spawn(async move { code.github_reconcile_now(&id).await });
    until("the list is asked for", || async { t.g.mock.pull_lists.load(Ordering::SeqCst) > asked }).await;
    let closed = {
        let mut pulls = t.g.mock.pulls.lock();
        pulls.get_mut(&3).unwrap()["state"] = json!("closed");
        json!({ "action": "closed", "number": 3, "repository": repo_json(&t.g.mock), "installation": { "id": INSTALLATION }, "pull_request": pulls[&3] })
    };
    assert_eq!(hook(&t.a, "pull_request", "closed-3", &closed, SECRET).await, StatusCode::OK);
    let (before, pushed) = t.on_github("side2", "side2.txt", "two\n");
    t.g.mock.pulls.lock().get_mut(&4).unwrap()["head"]["sha"] = json!(pushed);
    assert!(t.heard_on(&t.a, "side2", &before, &pushed).await.is_success());
    assert!(!look.is_finished(), "the list comes after the deliveries");
    look.await.unwrap().unwrap();
    let (three, four) = (change_of(&t.a, 3).await, change_of(&t.a, 4).await);
    assert_eq!((&three["state"], &three["title"]), (&json!("closed"), &json!("Renamed")));
    assert_eq!((&four["head_git"], &four["title"]), (&json!(pushed), &json!("Renamed")));
    t.g.mock.slow_pulls.store(0, Ordering::SeqCst);

    // A push nobody heard of, seen by the look, and pushed over (a sibling commit) while its answer is on the way.
    let (_, unheard) = t.on_github("side2", "side2.txt", "three\n");
    let head_is = |sha: &str| t.g.mock.pulls.lock().get_mut(&4).unwrap()["head"]["sha"] = json!(sha);
    head_is(&unheard);
    t.g.mock.slow_refs.store(4_000, Ordering::SeqCst);
    let (code, id) = (t.a.code.clone(), t.repo_id.clone());
    let look = tokio::spawn(async move { code.github_reconcile_now(&id).await });
    until("the branches are asked for", || async { t.g.mock.slow_refs.load(Ordering::SeqCst) == 0 }).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    t.git(&["reset", "-q", "--hard", &pushed]);
    write(&t.w, "side2.txt", "instead\n");
    t.git(&["commit", "-qam", "instead"]);
    t.git(&["push", "-q", "-f", "origin", "side2"]);
    let instead = t.github_has("side2");
    head_is(&instead);
    assert!(t.heard_on(&t.a, "side2", &unheard, &instead).await.is_success());
    assert!(!look.is_finished(), "the branches come after the delivery");
    look.await.unwrap().unwrap();
    assert_eq!(change_of(&t.a, 4).await["head_git"], instead.as_str());
}

/// A look ends at its limit, and the next one goes on from there: no page is read again that went in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_catch_up_ends_at_its_limit_and_goes_on_from_there() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let a = app(None);
    enable_with(&a, &g, Options { mirror: quiet_mirror(), reconcile_limit: Duration::from_millis(2_500), ..Default::default() });
    let id = connect(&a).await;
    let (main, feature) = (rev(tmp.path(), &w, "main"), rev(tmp.path(), &w, "feature"));
    for n in 11..19 {
        g.mock.pulls.lock().insert(n, pr_json(&g.mock, n, &format!("branch-{n}"), &feature, &main));
    }
    g.mock.pulls_a_page.store(1, Ordering::SeqCst);
    g.mock.slow_pulls.store(600, Ordering::SeqCst);
    let pages = || g.mock.reads.lock().iter().filter_map(|r| r.strip_prefix("/repos/acme/app/pulls?page=")?.parse::<u64>().ok()).collect::<Vec<_>>();
    let mut looks = 0;
    loop {
        let (read, began) = (pages().len(), std::time::Instant::now());
        let done = a.code.github_reconcile_now(&id).await.unwrap();
        looks += 1;
        assert!(began.elapsed() < Duration::from_secs(8), "{:?}", began.elapsed());
        let all = pages();
        // It begins with the page the one before ended in, or the next one if it ended between two.
        assert!(read == 0 || (all[read - 1]..=all[read - 1] + 1).contains(&all[read]), "{all:?} after {read}");
        if !done.cut {
            break;
        }
        assert!(looks < 12, "{all:?}");
    }
    assert!(looks > 1, "the first look had time for everything: {:?}", pages());
    assert_eq!(pages().last(), Some(&8));
    for n in 11..19 {
        assert_eq!(change_of(&a, n).await["head_git"], feature.as_str(), "pull request {n}");
    }
}

/// Attempts that a handoff or a node's death cut off don't count as failures, and have a limit of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attempts_cut_off_are_no_failures_but_not_without_end() {
    let t = Apart::new(quiet_mirror()).await;
    let sql = t.a.code.db.sql();
    let lies = |id: &str, event: &str, body: &Value, attempts: i64| {
        sql.execute_waking(
            "roll_github_inbox",
            "INSERT INTO github_inbox (id, receipt, repo_id, event, payload, state, attempts, next_at, created_at) VALUES (?, ?, ?, ?, ?, 'pending', ?, 0, 0)",
            code_sql::params![id, id, t.repo_id, event, body.to_string(), attempts],
        )
        .unwrap();
    };
    let row = |id: &str| {
        sql.query("SELECT state, attempts, failures, next_at FROM github_inbox WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))).unwrap().pop()
    };
    // Cut off as often as it may be, and once more.
    lies("often", "issues", &new_issue(&t.g.mock, 911), 11);
    lies("too-often", "issues", &new_issue(&t.g.mock, 912), 12);
    until("both are decided", || async { row("often").is_none() && row("too-often").is_some_and(|r| r.0 == "failed") }).await;
    let work = t.a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    let has = |n: u64| work.as_array().unwrap().iter().any(|w| w["source"] == format!("github#{n}"));
    assert_eq!((has(911), has(912)), (true, false));
    // The first failure after nine of them waits as a first failure does.
    t.g.mock.fail_fetches.store(true, Ordering::SeqCst);
    let (before, after) = t.on_github("main", "docs/late.md", "late\n");
    let push = json!({ "ref": "refs/heads/main", "before": before, "after": after, "created": false, "deleted": false, "forced": false, "commits": [], "repository": repo_json(&t.g.mock), "installation": { "id": INSTALLATION }, "sender": { "login": "octo", "id": 9 } });
    lies("fails", "push", &push, 9);
    until("it failed once", || async { row("fails").is_some_and(|r| r.2 == 1) }).await;
    let (state, _, _, next_at) = row("fails").unwrap();
    assert!(state == "pending" && next_at - sql.now_ms().unwrap() <= 2_000, "{next_at}");
}

/// Commits of a fork on the mock GitHub, the newest last, which no branch there names: only its pull request `n` (from `eve/app`) does.
async fn from_a_fork(g: &GitHub, tmp: &std::path::Path, w: &std::path::Path, n: u64, commits: usize) -> Vec<String> {
    let branch = format!("fork-{n}");
    git(tmp, w, &["checkout", "-q", "-b", &branch, "main"]);
    let mut shas = Vec::new();
    for i in 0..commits {
        write(w, &format!("{branch}.txt"), &format!("{i}\n"));
        git(tmp, w, &["add", "-A"]);
        git(tmp, w, &["commit", "-qm", &format!("fork {n}: {i}")]);
        shas.push(rev(tmp, w, &branch));
    }
    git(tmp, w, &["push", "-q", "origin", &branch]);
    git(tmp, w, &["push", "-q", "origin", "--delete", &branch]);
    git(tmp, w, &["checkout", "-q", "main"]);
    let mut pr = pr_json(&g.mock, n, &branch, shas.last().unwrap(), &rev(tmp, w, "main"));
    pr["head"]["repo"] = json!({ "id": 99, "name": "app", "full_name": "eve/app", "private": false, "default_branch": "main", "fork": true, "owner": { "login": "eve", "id": 66, "type": "User" } });
    g.mock.pulls.lock().insert(n, pr);
    shas
}

/// Which of `shas` the repo has, and whether each is known as code from outside.
fn known(a: &App, repo_id: &str, shas: &[String]) -> Vec<Option<bool>> {
    shas.iter()
        .map(|sha| {
            let cs = a.code.store.resolve(repo_id, sha).unwrap()?;
            Some(!a.code.db.outside_of(repo_id, &[code_control::cs_id(&cs)]).unwrap().is_empty())
        })
        .collect()
}

/// Every commit of a fork's pull request is known as code from outside before it's there: with the repo's first import, and from a
/// delivery, also when the first attempt ends in the middle. One that isn't marked is found when the repo is taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_commit_of_a_fork_is_known_as_code_from_outside() {
    let g = github_mock().await;
    let tmp = tempfile::tempdir().unwrap();
    let w = seed(tmp.path(), &format!("{}/git/acme/app.git", g.base));
    let first = from_a_fork(&g, tmp.path(), &w, 31, 3).await;
    let a = app(None);
    enable(&a, &g, quiet_mirror());
    let id = connect(&a).await;
    until("the pull request's change", || async { !a.code.db.sql().query("SELECT id FROM changes WHERE github_pr = 31", (), |r| r.get::<_, String>(0)).unwrap().is_empty() }).await;
    assert_eq!(known(&a, &id, &first), [Some(true); 3], "with the first import");
    assert_eq!(known(&a, &id, &[rev(tmp.path(), &w, "main"), rev(tmp.path(), &w, "feature")]), [Some(false); 2], "the repository's own");

    // The mark can't be written: nothing of it is stored, so the next attempt brings all of it.
    let second = from_a_fork(&g, tmp.path(), &w, 32, 3).await;
    let opened = json!({ "action": "opened", "number": 32, "repository": repo_json(&g.mock), "installation": { "id": INSTALLATION }, "pull_request": g.mock.pulls.lock()[&32] });
    let sql = a.code.db.sql();
    sql.execute("ALTER TABLE outside_changesets RENAME TO outside_changesets_away", ()).unwrap();
    assert!(!hook(&a, "pull_request", "fork-32", &opened, SECRET).await.is_success());
    sql.execute("ALTER TABLE outside_changesets_away RENAME TO outside_changesets", ()).unwrap();
    assert_eq!(known(&a, &id, &second), [None; 3], "stored without its mark");
    assert_eq!(hook(&a, "pull_request", "fork-32", &opened, SECRET).await, StatusCode::OK);
    assert_eq!(known(&a, &id, &second), [Some(true); 3]);

    // Only the heads are marked. One grew from a branch of the team's.
    for sha in [&first[0], &first[1], &second[0], &second[1]] {
        let cs = code_control::cs_id(&a.code.store.resolve(&id, sha).unwrap().unwrap());
        sql.execute("DELETE FROM outside_changesets WHERE repo_id = ? AND changeset = ?", [id.as_str(), cs.as_str()]).unwrap();
    }
    assert_eq!(known(&a, &id, &first), [Some(false), Some(false), Some(true)]);
    let team = a.code.store.resolve(&id, &second[0]).unwrap();
    a.code.store.update_ref(&id, "refs/heads/team", code_store::Expect::Absent, team).await.unwrap();
    sql.execute("DELETE FROM github_marks WHERE key LIKE 'outside-found:%'", ()).unwrap();
    let code = common::open_in(a.dir.path(), |_| {});
    let b = App { router: code_control::api::router(code.clone()), code, dir: tempfile::tempdir().unwrap() };
    enable(&b, &g, quiet_mirror());
    until("they're looked for", || async { !sql.query("SELECT key FROM github_marks WHERE key LIKE 'outside-found:%'", (), |r| r.get::<_, String>(0)).unwrap().is_empty() }).await;
    assert_eq!(known(&a, &id, &first), [Some(true); 3]);
    assert_eq!(known(&a, &id, &second), [Some(false), Some(true), Some(true)], "the team's branch holds the first");
}
