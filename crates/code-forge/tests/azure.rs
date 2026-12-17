//! The Azure DevOps client against a mock Azure DevOps (axum), and service hook payloads from
//! Microsoft's "Service hooks events" page
//! (https://learn.microsoft.com/en-us/azure/devops/service-hooks/events), under
//! `fixtures/azure/`.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Router;
use base64::Engine as _;
use code_forge::azure::{self, Client, Credential};
use code_forge::event::RepositoryChange;
use code_forge::{
    ChangeState, CommitState, CommitStatus, Event, Forge, ForgeError, Headers, HookSpec, NewChange, PageRequest, Position, RepoPath, Secret, Side, Thread,
    Verdict, MAX_BODY,
};
use code_forge::body::Body as B;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PAT: &str = "pat-7f3e2b";
const REPO_ID: &str = "3411ebc1-d5aa-464f-9615-0b527bc66719";
const PROJECT_ID: &str = "a7573007-bbb3-4341-b726-0c4148a07853";

/// A request as the mock saw it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: HashMap<String, String>,
    auth: String,
    body: Value,
}

/// A canned answer: status, headers, raw body.
type Reply = (u16, Vec<(&'static str, String)>, Vec<u8>);

#[derive(Default)]
struct Mock {
    seen: Mutex<Vec<Seen>>,
    /// `"GET /acme/…"` → answers served in order; an unscripted request is a 404.
    replies: Mutex<HashMap<String, VecDeque<Reply>>>,
}

impl Mock {
    fn json(&self, route: &str, status: u16, body: Value) {
        self.raw(route, status, vec![("content-type", "application/json".into())], body.to_string().into_bytes());
    }

    fn raw(&self, route: &str, status: u16, headers: Vec<(&'static str, String)>, body: Vec<u8>) {
        self.replies.lock().unwrap().entry(route.to_owned()).or_default().push_back((status, headers, body));
    }

    fn seen(&self, method: &str, path: &str) -> Vec<Seen> {
        self.seen.lock().unwrap().iter().filter(|s| s.method == method && s.path == path).cloned().collect()
    }
}

async fn answer(State(m): State<Arc<Mock>>, req: Request) -> Response {
    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let query = url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes()).into_owned().collect();
    let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let bytes = axum::body::to_bytes(req.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    m.seen.lock().unwrap().push(Seen { method: method.clone(), path: path.clone(), query, auth, body });
    let reply = m.replies.lock().unwrap().get_mut(&format!("{method} {path}")).and_then(VecDeque::pop_front);
    let (status, headers, body) = reply.unwrap_or((404, vec![], br#"{"message":"TF401019: not found"}"#.to_vec()));
    let mut res = Response::builder().status(StatusCode::from_u16(status).unwrap());
    for (k, v) in headers {
        res = res.header(k, v);
    }
    res.body(Body::from(body)).unwrap()
}

/// A mock Azure DevOps and a client for its organization `acme`.
async fn mock(credential: Credential) -> (Arc<Mock>, Client) {
    let m = Arc::new(Mock::default());
    let app = Router::new().fallback(answer).with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // As the caller's client is: no redirects.
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let client = Client::new(http, &format!("http://{addr}/acme/"), credential).unwrap();
    (m, client)
}

async fn pat() -> (Arc<Mock>, Client) {
    mock(Credential::Pat(Secret::new(PAT))).await
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}")))
}

fn path() -> RepoPath {
    RepoPath("acme/My Shop/web".into())
}

/// Azure's repository record, as `GET …/repositories/{name}` answers.
fn repo_json(project: &str, name: &str, visibility: &str) -> Value {
    json!({
        "id": REPO_ID,
        "name": name,
        "url": format!("https://dev.azure.com/acme/_apis/git/repositories/{REPO_ID}"),
        "project": { "id": PROJECT_ID, "name": project, "state": "wellFormed", "visibility": visibility },
        "defaultBranch": "refs/heads/main",
        "remoteUrl": format!("https://acme@dev.azure.com/acme/{project}/_git/{name}"),
        "isDisabled": false,
    })
}

fn pr_json(id: u64, status: &str, head: &str) -> Value {
    json!({
        "repository": { "id": REPO_ID, "name": "web", "project": { "id": PROJECT_ID, "name": "My Shop", "state": "unchanged" } },
        "pullRequestId": id,
        "status": status,
        "createdBy": { "displayName": "Normal Paulk", "uniqueName": "npaulk@contoso.com" },
        "title": format!("change {id}"),
        "description": "short",
        "sourceRefName": "refs/heads/feature",
        "targetRefName": "refs/heads/main",
        "lastMergeSourceCommit": { "commitId": head },
        "lastMergeTargetCommit": { "commitId": "f47bbc106853afe3c1b07a81754bce5f4b8dbf62" },
        "isDraft": false,
        "labels": [{ "name": "infra", "active": true }, { "name": "gone", "active": false }],
    })
}

const REPO_ROUTE: &str = "GET /acme/My%20Shop/_apis/git/repositories/web";
const PRS: &str = "/acme/My%20Shop/_apis/git/repositories/web/pullrequests";

#[tokio::test]
async fn a_repository_reads_with_its_projects_visibility_and_a_pat() {
    let (m, c) = pat().await;
    let mut r = repo_json("My Shop", "web", "public");
    r["isDisabled"] = json!(true);
    m.json(REPO_ROUTE, 200, r);
    let repo = c.repository(&path()).await.unwrap();
    assert_eq!(repo.id, REPO_ID);
    assert_eq!(repo.path.as_str(), "acme/My Shop/web");
    assert_eq!(repo.default_branch.as_deref(), Some("main"));
    assert!(!repo.private, "a public project's repository is public");
    assert!(repo.archived, "a disabled repository is archived");
    assert_eq!(repo.can_push, None);
    // Built from the connection's base, never the answer's `remoteUrl` (which carries `acme@`).
    assert!(repo.clone_url.starts_with("http://127.0.0.1:") && repo.clone_url.ends_with("/acme/My%20Shop/_git/web"), "{}", repo.clone_url);
    assert_eq!(repo.web_url, repo.clone_url);

    let s = &m.seen("GET", "/acme/My%20Shop/_apis/git/repositories/web")[0];
    assert_eq!(s.query.get("api-version").map(String::as_str), Some("7.1"));
    assert_eq!(s.auth, basic("", PAT), "a PAT is Basic with an empty username");

    // Another organization's repository is another connection's: nothing is asked.
    assert!(matches!(c.repository(&RepoPath("other/My Shop/web".into())).await, Err(ForgeError::NotFound)));
    assert!(matches!(c.repository(&RepoPath("acme/web".into())).await, Err(ForgeError::Invalid(_))));
    assert_eq!(m.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_entra_token_is_a_bearer_and_never_prints() {
    let token = "eyJ0eXAiOiJKV1QiLCJhbGciOi.entra";
    let (m, c) = mock(Credential::Entra(Secret::new(token))).await;
    m.json(REPO_ROUTE, 200, repo_json("My Shop", "web", "private"));
    let repo = c.repository(&path()).await.unwrap();
    assert!(repo.private);
    assert_eq!(m.seen("GET", "/acme/My%20Shop/_apis/git/repositories/web")[0].auth, format!("Bearer {token}"));
    let git = c.git_credentials(&path()).await.unwrap().unwrap();
    assert_eq!(git.password.expose(), token);
    assert!(!format!("{c:?} {git:?}").contains(token));
}

#[tokio::test]
async fn the_picker_lists_the_organization_sorted_searched_and_paged() {
    let (m, c) = pat().await;
    let list = json!({ "count": 3, "value": [repo_json("Zeta", "api", "private"), repo_json("Alpha", "web", "private"), repo_json("Alpha", "docs", "public")] });
    for _ in 0..3 {
        m.json("GET /acme/_apis/git/repositories", 200, list.clone());
    }
    let first = c.repositories(PageRequest { cursor: None, limit: 2, search: None }).await.unwrap();
    let names: Vec<_> = first.items.iter().map(|r| r.path.as_str().to_owned()).collect();
    assert_eq!(names, ["acme/Alpha/docs", "acme/Alpha/web"]);
    let second = c.repositories(PageRequest { cursor: first.next, limit: 2, search: None }).await.unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.next, None);
    let found = c.repositories(PageRequest { cursor: None, limit: 0, search: Some("ZETA".into()) }).await.unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].path.as_str(), "acme/Zeta/api");
}

#[tokio::test]
async fn pull_requests_page_by_offset_and_stop_at_the_bounds() {
    let (m, c) = pat().await;
    // The host answers 150 for a page of 100: 100 are taken, and the next page starts after them.
    let many: Vec<Value> = (1..=150).rev().map(|i| pr_json(i, "active", "aa11")).collect();
    m.json(&format!("GET {PRS}"), 200, json!({ "count": 150, "value": many }));
    let page = c.changes(&path(), None, PageRequest::default()).await.unwrap();
    assert_eq!(page.items.len(), code_forge::MAX_PAGE);
    assert_eq!(page.next.as_deref(), Some("all:100"));
    let q = &m.seen("GET", PRS)[0].query;
    assert_eq!(q.get("searchCriteria.status").map(String::as_str), Some("all"));
    assert_eq!(q.get("$top").map(String::as_str), Some("100"));
    assert_eq!(q.get("$skip").map(String::as_str), Some("0"));

    let d = &page.items[0];
    assert_eq!((d.number, d.state, d.head_ref.as_str(), d.base_ref.as_str()), (150, ChangeState::Open, "feature", "main"));
    assert_eq!(d.head_sha, "aa11");
    assert_eq!(d.base_sha, "f47bbc106853afe3c1b07a81754bce5f4b8dbf62");
    assert_eq!(d.labels, ["infra"]);
    assert_eq!(d.author.as_deref(), Some("npaulk@contoso.com"));
    assert_eq!(d.fork, None);

    // A short page is the last.
    m.json(&format!("GET {PRS}"), 200, json!({ "value": [pr_json(1, "abandoned", "bb22")] }));
    let last = c.changes(&path(), None, PageRequest { cursor: page.next, ..Default::default() }).await.unwrap();
    assert_eq!(last.items[0].state, ChangeState::Closed);
    assert_eq!(last.next, None);
    assert_eq!(m.seen("GET", PRS)[1].query.get("$skip").map(String::as_str), Some("100"));
    // A cursor that isn't ours goes nowhere.
    let forged = c.changes(&path(), None, PageRequest { cursor: Some("https://evil.example/x".into()), ..Default::default() }).await;
    assert!(matches!(forged, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn since_reads_every_active_then_those_closed_since_and_recognises_forks() {
    let (m, c) = pat().await;
    let mut fork = pr_json(7, "active", "cc33");
    fork["forkSource"] = json!({ "name": "refs/heads/feature", "repository": { "id": "f0", "name": "web-fork", "project": { "name": "Outside" } } });
    // The list cuts descriptions to 400 characters: a long one is read whole.
    let mut long = pr_json(8, "active", "dd44");
    long["description"] = json!("x".repeat(400));
    m.json(&format!("GET {PRS}"), 200, json!({ "value": [fork, long] }));
    let mut whole = pr_json(8, "active", "dd44");
    whole["description"] = json!("x".repeat(1200));
    m.json(&format!("GET {PRS}/8"), 200, whole);

    let active = c.changes(&path(), Some("2026-11-01T10:00:00+01:00"), PageRequest::default()).await.unwrap();
    assert_eq!(m.seen("GET", PRS)[0].query.get("searchCriteria.status").map(String::as_str), Some("active"));
    let f = &active.items[0];
    assert_eq!(f.fork.as_deref(), Some("acme/Outside/web-fork"), "a fork's code is outside");
    assert!(f.head_clone_url.as_deref().unwrap().ends_with("/acme/Outside/_git/web-fork"));
    assert_eq!(active.items[1].body.len(), 1200);
    assert_eq!(active.next.as_deref(), Some("closed:0"));

    m.json(&format!("GET {PRS}"), 200, json!({ "value": [pr_json(3, "completed", "ee55")] }));
    let closed = c.changes(&path(), Some("2026-11-01T10:00:00+01:00"), PageRequest { cursor: active.next, ..Default::default() }).await.unwrap();
    assert_eq!(closed.items[0].state, ChangeState::Merged);
    assert_eq!(closed.next, None);
    let q = &m.seen("GET", PRS)[1].query;
    assert_eq!(q.get("searchCriteria.status").map(String::as_str), Some("all"));
    assert_eq!(q.get("searchCriteria.queryTimeRangeType").map(String::as_str), Some("closed"));
    assert_eq!(q.get("searchCriteria.minTime").map(String::as_str), Some("2026-11-01T09:00:00Z"));
}

#[tokio::test]
async fn one_pull_request_reads_in_full() {
    let (m, c) = pat().await;
    let mut pr = pr_json(42, "active", "ae875f124fe5c625664fae12af26cc294ed1575f");
    pr["description"] = json!("z".repeat(2500));
    pr["isDraft"] = json!(true);
    pr["forkSource"] = json!({ "name": "refs/heads/feature", "repository": { "id": "f1", "name": "web", "project": { "name": "Forks" } } });
    m.json(&format!("GET {PRS}/42"), 200, pr);
    let d = c.change(&path(), 42).await.unwrap();
    assert_eq!((d.number, d.draft, d.body.len()), (42, true, 2500));
    assert_eq!(d.head_sha, "ae875f124fe5c625664fae12af26cc294ed1575f");
    assert_eq!(d.base_sha, "f47bbc106853afe3c1b07a81754bce5f4b8dbf62");
    assert_eq!(d.fork.as_deref(), Some("acme/Forks/web"));
    assert!(d.url.unwrap().ends_with("/acme/My%20Shop/_git/web/pullrequest/42"));
    assert_eq!(m.seen("GET", &format!("{PRS}/42"))[0].query.get("api-version").map(String::as_str), Some("7.1"));
    assert!(matches!(c.change(&path(), 43).await, Err(ForgeError::NotFound)));
}

/// Every reviewer's vote now, read from the pull request itself (a group votes for nobody).
#[tokio::test]
async fn reviewers_votes_are_read_from_the_pull_request() {
    let (m, c) = pat().await;
    let mut pr = pr_json(31, "active", "aa11");
    pr["reviewers"] = json!([{ "uniqueName": "Ada@contoso.com", "vote": 10 }, { "uniqueName": "[web]\\Team", "vote": 10, "isContainer": true }, { "uniqueName": "bo@contoso.com", "vote": -10 }]);
    m.json(&format!("GET {PRS}/31"), 200, pr);
    let now = c.reviews(&path(), 31).await.unwrap();
    assert_eq!(now.iter().map(|d| (d.id.as_str(), d.verdict)).collect::<Vec<_>>(), [("vote:ada@contoso.com", Verdict::Approve), ("vote:bo@contoso.com", Verdict::RequestChanges)]);
}

#[tokio::test]
async fn pull_requests_open_close_and_take_comments() {
    let (m, c) = pat().await;
    m.json(&format!("POST {PRS}"), 201, pr_json(31, "active", "aa11"));
    let new = NewChange { title: "Add search".into(), body: B::new().roll("y".repeat(5000)), head: "agent/search".into(), base: "main".into(), draft: true };
    let made = c.open_change(&path(), &new).await.unwrap();
    assert_eq!(made.number, 31);
    let b = &m.seen("POST", PRS)[0].body;
    assert_eq!(b["sourceRefName"], "refs/heads/agent/search");
    assert_eq!(b["targetRefName"], "refs/heads/main");
    assert_eq!(b["isDraft"], true);
    assert_eq!(b["description"].as_str().unwrap().chars().count(), 4000, "Azure's limit");

    m.json(&format!("GET {PRS}/31"), 200, pr_json(31, "active", "aa11"));
    m.json(&format!("PATCH {PRS}/31"), 200, pr_json(31, "abandoned", "aa11"));
    c.close_change(&path(), 31).await.unwrap();
    assert_eq!(m.seen("PATCH", &format!("{PRS}/31"))[0].body, json!({ "status": "abandoned" }));
    // Already closed: nothing to do.
    m.json(&format!("GET {PRS}/31"), 200, pr_json(31, "abandoned", "aa11"));
    c.close_change(&path(), 31).await.unwrap();
    assert_eq!(m.seen("PATCH", &format!("{PRS}/31")).len(), 1);

    let threads = "/acme/My%20Shop/_apis/git/repositories/web/pullRequests/31/threads";
    m.json(&format!("POST {threads}"), 200, json!({ "id": 12, "comments": [{ "id": 1, "content": "hi" }] }));
    let id = c.comment(&path(), Thread::Change(31), &B::new().roll("roll: checks passed")).await.unwrap();
    assert_eq!(id, "12.1");
    let b = &m.seen("POST", threads)[0].body;
    assert_eq!(b["comments"][0]["content"], B::new().roll("roll: checks passed").render(code_forge::HostKind::Azure).as_str());
    assert_eq!(b["comments"][0]["parentCommentId"], 0);
    m.json(&format!("PATCH {threads}/12/comments/1"), 200, json!({ "id": 1 }));
    c.edit_comment(&path(), Thread::Change(31), &id, &B::new().roll("roll: checks failed")).await.unwrap();
    assert_eq!(m.seen("PATCH", &format!("{threads}/12/comments/1"))[0].body, json!({ "content": B::new().roll("roll: checks failed").render(code_forge::HostKind::Azure) }));
    assert!(matches!(c.comment(&path(), Thread::Issue(4), &B::new().roll("x")).await, Err(ForgeError::Unsupported { .. })));

    // roll's review: an active thread on the file's lines, a reply in it, resolved as fixed, and
    // the vote of the identity the credentials are.
    m.json(&format!("POST {threads}"), 200, json!({ "id": 13, "comments": [{ "id": 1 }] }));
    let at = Position { path: "src/app.rs".into(), side: Side::New, line: 12, start_line: 10 };
    assert_eq!(c.start_thread(&path(), 31, "aa11", &at, &B::new().roll("why?")).await.unwrap(), "13");
    let b = &m.seen("POST", threads)[1].body;
    assert_eq!((b["status"].clone(), b["threadContext"].clone()), (json!("active"), json!({ "filePath": "/src/app.rs", "rightFileStart": { "line": 10, "offset": 1 }, "rightFileEnd": { "line": 12, "offset": 1 } })));
    m.json(&format!("POST {threads}/13/comments"), 200, json!({ "id": 2 }));
    assert_eq!(c.reply(&path(), 31, "13", &B::new().roll("because")).await.unwrap(), "13.2");
    m.json(&format!("PATCH {threads}/13"), 200, json!({ "id": 13 }));
    c.resolve_thread(&path(), 31, "13", true).await.unwrap();
    assert_eq!(m.seen("PATCH", &format!("{threads}/13"))[0].body, json!({ "status": "fixed" }));
    m.json("GET /acme/_apis/connectionData", 200, json!({ "authenticatedUser": { "id": "6f9a2b1c-0000-4000-8000-000000000001", "providerDisplayName": "roll", "properties": { "Account": { "$type": "System.String", "$value": "roll@acme.example" } } } }));
    m.json("GET /acme/_apis/connectionData", 200, json!({ "authenticatedUser": { "id": "6f9a2b1c-0000-4000-8000-000000000001", "properties": { "Account": { "$value": "roll@acme.example" } } } }));
    let reviewer = "/acme/My%20Shop/_apis/git/repositories/web/pullRequests/31/reviewers/6f9a2b1c-0000-4000-8000-000000000001";
    m.json(&format!("PUT {reviewer}"), 200, json!({ "vote": -5 }));
    assert!(!c.set_verdict(&path(), 31, "aa11", Verdict::RequestChanges, &B::new().roll("fix it"), &[]).await.unwrap().kept_body);
    assert_eq!(m.seen("PUT", reviewer)[0].body, json!({ "vote": -5 }));
    // Comments name roll by its unique name; replacing a token compares the identity's id, which
    // a tenant's admin can't give another account.
    let me = c.whoami().await.unwrap();
    assert_eq!((me.name.as_str(), me.id.as_deref()), ("roll@acme.example", Some("6f9a2b1c-0000-4000-8000-000000000001")));
}

#[tokio::test]
async fn a_status_goes_on_the_commit_and_the_pull_request_iteration_that_pushed_it() {
    let (m, c) = pat().await;
    let sha = "ae875f124fe5c625664fae12af26cc294ed1575f";
    let commit = format!("/acme/My%20Shop/_apis/git/repositories/web/commits/{sha}/statuses");
    m.json(&format!("POST {commit}"), 201, json!({ "id": 1 }));
    m.json(&format!("GET {PRS}"), 200, json!({ "value": [pr_json(5, "active", sha), pr_json(6, "active", "0123")] }));
    let iterations = "/acme/My%20Shop/_apis/git/repositories/web/pullRequests/5/iterations";
    m.json(&format!("GET {iterations}"), 200, json!({ "value": [
        { "id": 1, "sourceRefCommit": { "commitId": "0000" } },
        { "id": 2, "sourceRefCommit": { "commitId": sha } },
    ] }));
    let pr_statuses = "/acme/My%20Shop/_apis/git/repositories/web/pullRequests/5/statuses";
    m.json(&format!("POST {pr_statuses}"), 200, json!({ "id": 9 }));
    let status = CommitStatus { context: "roll/test".into(), state: CommitState::Failure, description: "2 failed".into(), target_url: Some("https://roll.sh/r/1".into()) };
    c.set_status(&path(), sha, &status).await.unwrap();
    let b = &m.seen("POST", &commit)[0].body;
    assert_eq!(b["state"], "failed");
    assert_eq!(b["context"], json!({ "name": "test", "genre": "roll" }));
    assert_eq!(b["targetUrl"], "https://roll.sh/r/1");
    let p = &m.seen("POST", pr_statuses)[0].body;
    assert_eq!((p["state"].clone(), p["iterationId"].clone()), (json!("failed"), json!(2)));
    assert!(m.seen("GET", "/acme/My%20Shop/_apis/git/repositories/web/pullRequests/6/iterations").is_empty());
}

#[tokio::test]
async fn only_a_required_branch_policy_protects_a_branch_and_continuations_are_followed() {
    let (m, c) = pat().await;
    let policies = "/acme/My%20Shop/_apis/git/policy/configurations";
    // A file size push policy names no branch; the reviewers policy on the next page does.
    let push_policy = json!({ "id": 1, "isEnabled": true, "isBlocking": true, "settings": { "scope": [{ "repositoryId": REPO_ID }] } });
    let reviewers = json!({ "id": 2, "isEnabled": true, "isBlocking": true, "settings": { "scope": [{ "repositoryId": REPO_ID, "refName": "refs/heads/main", "matchKind": "exact" }] } });
    for _ in 0..2 {
        m.json(REPO_ROUTE, 200, repo_json("My Shop", "web", "private"));
    }
    m.raw(&format!("GET {policies}"), 200, vec![("x-ms-continuationtoken", "2".into())], json!({ "value": [push_policy] }).to_string().into_bytes());
    m.json(&format!("GET {policies}"), 200, json!({ "value": [reviewers] }));
    assert_eq!(c.branch_protected(&path(), "main").await.unwrap(), Some(true));
    let seen = m.seen("GET", policies);
    assert_eq!(seen[0].query.get("refName").map(String::as_str), Some("refs/heads/main"));
    assert_eq!(seen[0].query.get("repositoryId").map(String::as_str), Some(REPO_ID));
    assert_eq!(seen[1].query.get("continuationToken").map(String::as_str), Some("2"));

    m.json(&format!("GET {policies}"), 200, json!({ "value": [push_policy] }));
    assert_eq!(c.branch_protected(&path(), "main").await.unwrap(), Some(false));
}

#[tokio::test]
async fn a_hook_is_one_subscription_per_event_made_once_and_updated_after() {
    let (m, c) = pat().await;
    let subs = "/acme/_apis/hooks/subscriptions";
    let hook = HookSpec { url: "https://roll.sh/hooks/azure/c1".into(), secret: Secret::new("s3cret") };
    m.json(REPO_ROUTE, 200, repo_json("My Shop", "web", "private"));
    for i in 0..7 {
        m.json(&format!("GET {subs}"), 200, json!({ "count": 0, "value": [] }));
        m.json(&format!("POST {subs}"), 200, json!({ "id": format!("0000000{i}-aaaa-bbbb-cccc-dddddddddddd") }));
    }
    let id = c.ensure_hook(&path(), &hook).await.unwrap();
    let ids: Vec<&str> = id.split(',').collect();
    assert_eq!(ids.len(), 7);
    let made = m.seen("POST", subs);
    let events: Vec<&str> = made.iter().map(|s| s.body["eventType"].as_str().unwrap()).collect();
    assert_eq!(events, [
        "git.push",
        "git.pullrequest.created",
        "git.pullrequest.updated",
        "git.pullrequest.merged",
        "ms.vss-code.git-pullrequest-comment-event",
        "git.repo.renamed",
        "git.repo.deleted",
    ]);
    let push = &made[0].body;
    assert_eq!(push["resourceVersion"], "2.0");
    assert_eq!(push["consumerId"], "webHooks");
    assert_eq!(push["consumerActionId"], "httpRequest");
    assert_eq!(push["publisherInputs"]["repository"], REPO_ID);
    assert_eq!(push["publisherInputs"]["projectId"], PROJECT_ID);
    assert_eq!(push["consumerInputs"]["url"], hook.url);
    assert_eq!(push["consumerInputs"]["basicAuthUsername"], "roll");
    assert_eq!(push["consumerInputs"]["basicAuthPassword"], "s3cret");
    assert_eq!(made[3].body["resourceVersion"], "1.0-preview.1");

    // Again: Azure lists them back (the password hidden), they're updated in place, and a stray
    // duplicate goes.
    m.json(REPO_ROUTE, 200, repo_json("My Shop", "web", "private"));
    for (i, existing) in ids.iter().enumerate() {
        let mut value = vec![json!({ "id": existing, "publisherInputs": { "repository": REPO_ID.to_uppercase() }, "consumerInputs": { "url": hook.url, "basicAuthPassword": "********" } })];
        // Someone else's subscription on the same event isn't touched.
        value.push(json!({ "id": "99999999-0000-0000-0000-000000000000", "publisherInputs": { "repository": REPO_ID }, "consumerInputs": { "url": "https://elsewhere.example/" } }));
        if i == 0 {
            value.push(json!({ "id": "dddddddd-0000-0000-0000-000000000000", "publisherInputs": { "repository": REPO_ID }, "consumerInputs": { "url": hook.url } }));
        }
        m.json(&format!("GET {subs}"), 200, json!({ "value": value }));
        m.json(&format!("PUT {subs}/{existing}"), 200, json!({ "id": existing }));
    }
    m.raw(&format!("DELETE {subs}/dddddddd-0000-0000-0000-000000000000"), 204, vec![], vec![]);
    let again = c.ensure_hook(&path(), &HookSpec { secret: Secret::new("rotated"), ..hook.clone() }).await.unwrap();
    assert_eq!(again, id);
    assert_eq!(m.seen("POST", subs).len(), 7, "nothing new was made");
    assert_eq!(m.seen("PUT", &format!("{subs}/{}", ids[0]))[0].body["consumerInputs"]["basicAuthPassword"], "rotated");
    assert_eq!(m.seen("DELETE", &format!("{subs}/dddddddd-0000-0000-0000-000000000000")).len(), 1);
    assert!(m.seen("DELETE", &format!("{subs}/99999999-0000-0000-0000-000000000000")).is_empty());
    assert_eq!(m.seen("GET", subs)[0].query.get("eventType").map(String::as_str), Some("git.push"));

    // Removing: each goes; one already gone is fine.
    for (i, existing) in ids.iter().enumerate() {
        m.raw(&format!("DELETE {subs}/{existing}"), if i == 0 { 404 } else { 204 }, vec![], vec![]);
    }
    c.remove_hook(&path(), &id).await.unwrap();
    assert!(matches!(c.remove_hook(&path(), "../projects").await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn answers_map_to_what_the_caller_does_next() {
    let (m, c) = pat().await;
    let route = REPO_ROUTE;
    m.json(route, 401, json!({ "message": "TF400813" }));
    m.raw(route, 203, vec![("content-type", "text/html".into())], b"<html>Sign in</html>".to_vec());
    m.raw(route, 302, vec![("location", "https://spsprodweu5.vssps.visualstudio.com/_signin".into())], vec![]);
    m.raw(route, 200, vec![("content-type", "text/html; charset=utf-8".into())], b"<!DOCTYPE html><html>Azure DevOps Services | Sign In</html>".to_vec());
    m.raw(route, 200, vec![], b"\n <html>sign in</html>".to_vec());
    m.json(route, 404, json!({ "message": "TF401019" }));
    m.raw(route, 429, vec![("retry-after", "7".into())], vec![]);
    m.json(route, 400, json!({ "message": "TF401398: The pull request cannot be activated" }));
    m.json(route, 403, json!({ "message": "TF401027: You need the Git 'GenericContribute' permission" }));
    m.json(route, 503, json!({}));
    m.raw(route, 200, vec![], vec![b' '; MAX_BODY + 1]);
    let mut got = Vec::new();
    for _ in 0..11 {
        got.push(c.repository(&path()).await.unwrap_err());
    }
    assert!(matches!(got[0], ForgeError::Unauthorized));
    assert!(matches!(got[1], ForgeError::Unauthorized), "a 203 sign-in page");
    assert!(matches!(got[2], ForgeError::Unauthorized), "a redirect to sign in");
    assert!(matches!(got[3], ForgeError::Unauthorized), "an HTML sign-in page with a 200");
    assert!(matches!(got[4], ForgeError::Unauthorized), "a sign-in page without a content type");
    assert!(matches!(got[5], ForgeError::NotFound));
    assert!(matches!(got[6], ForgeError::RateLimited { retry_after: Some(d) } if d == Duration::from_secs(7)));
    assert!(matches!(&got[7], ForgeError::Refused { status: 400, message } if message.starts_with("TF401398")));
    assert!(matches!(got[8], ForgeError::Refused { status: 403, .. }));
    assert!(matches!(got[9], ForgeError::Transient(_)));
    assert!(matches!(got[10], ForgeError::Invalid(_)), "a body over MAX_BODY");
    for e in &got {
        assert!(!format!("{e} {e:?}").contains(PAT));
    }
}

// ── service hooks ──

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/azure/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn auth(value: &str) -> Vec<(String, String)> {
    vec![("Authorization".into(), value.into())]
}

#[test]
fn a_delivery_verifies_only_with_the_hooks_credentials() {
    let body = fixture("push.json");
    let good = auth(&basic("roll", "s3cret"));
    azure::verify(&Headers(&good), &body, "s3cret").unwrap();
    for wrong in [auth(&basic("roll", "s3cret!")), auth(&basic("roll", "s3cre")), auth(&basic("other", "s3cret")), auth("Bearer s3cret"), auth("Basic %%%"), vec![]] {
        assert!(matches!(azure::verify(&Headers(&wrong), &body, "s3cret"), Err(ForgeError::Invalid(_))), "{wrong:?}");
    }
    assert!(azure::verify(&Headers(&auth(&basic("roll", ""))), &body, "").is_err(), "an empty secret never verifies");
    let lower = vec![("authorization".to_string(), basic("roll", "s3cret").replace("Basic", "basic"))];
    azure::verify(&Headers(&lower), &body, "s3cret").unwrap();
}

fn parse(name: &str) -> Event {
    azure::parse(&Headers(&[]), &fixture(name)).unwrap()
}

#[test]
fn a_push_reads_its_ref_commits_and_pusher() {
    let Event::Push(p) = parse("push.json") else { panic!() };
    assert_eq!(p.ref_name, "refs/heads/main");
    assert_eq!(p.branch(), Some("main"));
    assert!(p.default_branch);
    assert_eq!(p.before.as_deref(), Some("d3d3d3d3-eeee-ffff-aaaa-b4b4b4b4b4b4"));
    assert_eq!(p.after.as_deref(), Some("e4e4e4e4-ffff-aaaa-bbbb-c5c5c5c5c5c5"));
    assert_eq!(p.commits[0].id, "4444eeee455ff5aaaaabb66ccccccccc7777cccc");
    assert_eq!(p.commits[0].message, "Fixed bug in web.config file");
    assert_eq!(p.commits[0].author_email.as_deref(), Some("fabrikamfiber4@hotmail.com"));
    assert_eq!(p.sender.as_deref(), Some("Windows Live ID\\fabrikamfiber4@hotmail.com"));

    let d = azure::delivery(&fixture("push.json")).unwrap();
    assert_eq!(d.id, "a0a0a0a0-bbbb-cccc-dddd-e1e1e1e1e1e1");
    assert_eq!(d.event_type, "git.push");
    assert_eq!(d.repository_id.as_deref(), Some("f5f5f5f5-aaaa-bbbb-cccc-d6d6d6d6d6d6"));

    // A new branch, and a push that moved two refs: the default branch is the one reported.
    let mut v: Value = serde_json::from_slice(&fixture("push.json")).unwrap();
    v["resource"]["refUpdates"] = json!([
        { "name": "refs/heads/topic", "oldObjectId": "0000000000000000000000000000000000000000", "newObjectId": "aa" },
        { "name": "refs/heads/main", "oldObjectId": "bb", "newObjectId": "cc" },
    ]);
    let Event::Push(p) = azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap() else { panic!() };
    assert_eq!((p.ref_name.as_str(), p.after.as_deref()), ("refs/heads/main", Some("cc")));
    assert_eq!(azure::delivery_id(&Headers(&[]), &fixture("push.json")).as_deref(), Some("a0a0a0a0-bbbb-cccc-dddd-e1e1e1e1e1e1"));
    v["resource"]["refUpdates"] = json!([{ "name": "refs/heads/topic", "oldObjectId": "0000000000000000000000000000000000000000", "newObjectId": "aa" }]);
    let Event::Push(p) = azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap() else { panic!() };
    assert_eq!((p.before, p.default_branch), (None, false));
}

#[test]
fn a_push_of_several_refs_is_one_event_per_ref_in_azures_order() {
    let mut v: Value = serde_json::from_slice(&fixture("push.json")).unwrap();
    v["resource"]["commits"][0]["commitId"] = json!("cc");
    v["resource"]["refUpdates"] = json!([
        { "name": "refs/heads/topic", "oldObjectId": "0000000000000000000000000000000000000000", "newObjectId": "aa" },
        { "name": "refs/heads/main", "oldObjectId": "bb", "newObjectId": "cc" },
        { "name": "refs/tags/v1", "oldObjectId": "0000000000000000000000000000000000000000", "newObjectId": "cc" },
    ]);
    let all = azure::parse_all(&Headers(&[]), v.to_string().as_bytes()).unwrap();
    let pushes: Vec<_> = all.iter().map(|e| match e { Event::Push(p) => p, other => panic!("{other:?}") }).collect();
    let refs: Vec<_> = pushes.iter().map(|p| (p.ref_name.as_str(), p.before.as_deref(), p.after.as_deref(), p.default_branch)).collect();
    assert_eq!(refs, [("refs/heads/topic", None, Some("aa"), false), ("refs/heads/main", Some("bb"), Some("cc"), true), ("refs/tags/v1", None, Some("cc"), false)]);
    // Azure doesn't say which ref a listed commit went to: each gets only its own tip.
    assert!(pushes[0].commits.is_empty());
    assert_eq!(pushes[1].commits[0].id, "cc");
    assert!(pushes.iter().all(|p| p.sender.as_deref() == Some("Windows Live ID\\fabrikamfiber4@hotmail.com")));
    // Anything else is one event; a push that moved nothing is ignored.
    assert_eq!(azure::parse_all(&Headers(&[]), &fixture("repo-deleted.json")).unwrap(), [Event::Repository(RepositoryChange::Deleted)]);
    v["resource"]["refUpdates"] = json!([]);
    assert!(matches!(azure::parse_all(&Headers(&[]), v.to_string().as_bytes()).unwrap()[..], [Event::Ignored(_)]));
}

#[test]
fn pull_request_events_read_as_their_state_now() {
    let Event::Change(c) = parse("pullrequest-created.json") else { panic!() };
    assert_eq!((c.number, c.state, c.draft), (1, ChangeState::Open, false));
    assert_eq!((c.head_ref.as_str(), c.base_ref.as_str()), ("mytopic", "main"));
    assert_eq!(c.head_sha, "4444eeee455ff5aaaaabb66ccccccccc7777cccc");
    assert_eq!(c.base_sha, "5555ffff566aa6bbbbbcc77ddddddd888888dddd");
    assert_eq!(c.author.as_deref(), Some("fabrikamfiber4@hotmail.com"));
    assert_eq!(c.url.as_deref(), Some("https://dev.azure.com/fabrikam/DefaultCollection/_git/Fabrikam/pullrequest/1"));
    assert_eq!(c.fork, None);

    let Event::Change(u) = parse("pullrequest-updated.json") else { panic!() };
    assert_eq!((u.state, u.head_sha.as_str()), (ChangeState::Merged, "5555ffff566aa6bbbbbcc77ddddddd888888dddd"));
    let Event::Change(m) = parse("pullrequest-merged.json") else { panic!() };
    assert_eq!(m.state, ChangeState::Merged);
    assert_eq!(m.url.as_deref(), Some("https://fabrikam.visualstudio.com/DefaultCollection/_git/Fabrikam/pullrequest/1"));

    // A fork's pull request: outside code, its clone URL only on the same host.
    let mut v: Value = serde_json::from_slice(&fixture("pullrequest-created.json")).unwrap();
    v["resource"]["forkSource"] = json!({ "name": "refs/heads/mytopic", "repository": {
        "id": "d3d3d3d3-eeee-ffff-aaaa-b4b4b4b4b4b4", "name": "Fabrikam-Fork",
        "project": { "name": "Another-Great-Project" },
        "remoteUrl": "https://dev.azure.com/fabrikam/Another-Great-Project/_git/Fabrikam-Fork",
    } });
    let Event::Change(f) = azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap() else { panic!() };
    assert_eq!(f.fork.as_deref(), Some("fabrikam/Another-Great-Project/Fabrikam-Fork"));
    assert_eq!(f.head_clone_url.as_deref(), Some("https://dev.azure.com/fabrikam/Another-Great-Project/_git/Fabrikam-Fork"));
    v["resource"]["forkSource"]["repository"]["remoteUrl"] = json!("https://attacker.example/_git/x");
    let Event::Change(f) = azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap() else { panic!() };
    assert!(f.fork.is_some());
    assert_eq!(f.head_clone_url, None, "never another host");
    // Without a `remoteUrl` there's no page to link: the API `url` isn't one.
    v["resource"]["repository"].as_object_mut().unwrap().remove("remoteUrl");
    let Event::Change(f) = azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap() else { panic!() };
    assert_eq!(f.url, None);
}

#[test]
fn a_pull_request_comment_reads_with_its_thread() {
    let Event::Comment(c) = parse("pullrequest-comment.json") else { panic!() };
    assert_eq!(c.id, "5.2", "thread 5, comment 2: what edit_comment takes");
    assert_eq!(c.on, Thread::Change(1));
    assert_eq!(c.body, "This is my comment.");
    assert_eq!(c.author.as_deref(), Some("fabrikamfiber4@hotmail.com"));
    assert!(c.outside, "Azure can't say who can push");
    assert_eq!(azure::delivery(&fixture("pullrequest-comment.json")).unwrap().repository_id.as_deref(), Some("c2c2c2c2-dddd-eeee-ffff-a3a3a3a3a3a3"));

    assert_eq!((c.thread.clone(), c.at.clone()), (Some(c.id.split('.').next().unwrap().to_string()), None), "a reply finds its thread by id");

    // Votes come with an update, each named after its reviewer; a group votes for nobody.
    let mut u: Value = serde_json::from_slice(&fixture("pullrequest-updated.json")).unwrap();
    u["resource"]["reviewers"] = json!([{ "uniqueName": "ada@fabrikam.example", "vote": 10 }, { "uniqueName": "[Fabrikam]\\Reviewers", "vote": 10, "isContainer": true }]);
    let all = azure::parse_all(&Headers(&[]), u.to_string().as_bytes()).unwrap();
    let votes: Vec<_> = all.iter().filter_map(|e| match e { Event::Review(r) => Some((r.id.clone(), r.verdict, r.outside)), _ => None }).collect();
    assert_eq!(votes, [("vote:ada@fabrikam.example".to_string(), Verdict::Approve, true)]);

    let mut v: Value = serde_json::from_slice(&fixture("pullrequest-comment.json")).unwrap();
    v["resource"]["comment"]["commentType"] = json!("system");
    assert!(matches!(azure::parse(&Headers(&[]), v.to_string().as_bytes()).unwrap(), Event::Ignored(_)));
}

#[test]
fn repository_events_and_others() {
    assert_eq!(parse("repo-renamed.json"), Event::Repository(RepositoryChange::Renamed { path: "fabrikam-fiber-inc/Contoso/Fabrikam-Fiber-Git".into() }));
    assert_eq!(parse("repo-deleted.json"), Event::Repository(RepositoryChange::Deleted));
    assert_eq!(azure::delivery(&fixture("repo-deleted.json")).unwrap().repository_id.as_deref(), Some("c2c2c2c2-dddd-eeee-ffff-a3a3a3a3a3a3"));
    let other = json!({ "id": "x", "eventType": "build.complete", "resource": {} });
    assert!(matches!(azure::parse(&Headers(&[]), other.to_string().as_bytes()).unwrap(), Event::Ignored(_)));
    assert!(matches!(azure::parse(&Headers(&[]), b"<html>"), Err(ForgeError::Invalid(_))));
}

/// A comment on a whole file (roll's line 0) isn't a thread on lines: refused, so it's said in the
/// conversation, never a panic.
#[tokio::test]
async fn a_whole_file_comment_is_no_thread_on_lines() {
    let (_m, c) = pat().await;
    let at = Position { path: "a.txt".into(), side: Side::New, line: 0, start_line: 0 };
    let e = c.start_thread(&path(), 1, "abc", &at, &B::new()).await.unwrap_err();
    assert!(matches!(e, ForgeError::Unsupported { .. }), "{e:?}");
}
