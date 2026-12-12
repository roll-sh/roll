//! code-forge's GitLab client against a mock GitLab (axum), and webhook payloads from GitLab's
//! documentation.

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use code_forge::draft::{ChangeState, DraftState};
use code_forge::event::{Event, Headers};
use code_forge::gitlab::{self, Client, Token};
use code_forge::{CommitState, CommitStatus, Forge, ForgeError, HookSpec, NewChange, PageRequest, Position, RepoPath, Secret, Side, Thread, Verdict};
use roll_crypto::hmac::{Hmac, Mac};
use code_forge::body::Body as B;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOKEN: &str = "glpat-test-0123456789";

#[derive(Clone)]
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn answer(status: u16, body: Value) -> Answer {
    Answer { status, headers: vec![], body: body.to_string().into_bytes() }
}

fn with_header(mut a: Answer, name: &str, value: &str) -> Answer {
    a.headers.push((name.into(), value.into()));
    a
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    query: String,
    private_token: Option<String>,
    authorization: Option<String>,
    body: Value,
}

/// A GitLab that answers what each test scripts, by `METHOD /path` (the query aside): answers
/// in order, the last one repeating. Anything else is GitLab's 404.
#[derive(Default)]
struct Mock {
    base: String,
    routes: Mutex<HashMap<String, Vec<Answer>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Mock {
    fn on(&self, method: &str, path: &str, answers: Vec<Answer>) {
        self.routes.lock().unwrap().insert(format!("{method} {path}"), answers);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

async fn serve(State(m): State<Arc<Mock>>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
    m.seen.lock().unwrap().push(Seen {
        method: method.to_string(),
        path: uri.path().to_owned(),
        query: uri.query().unwrap_or("").to_owned(),
        private_token: header("private-token"),
        authorization: header("authorization"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let key = format!("{method} {}", uri.path());
    let next = {
        let mut routes = m.routes.lock().unwrap();
        routes.get_mut(&key).map(|q| if q.len() > 1 { q.remove(0) } else { q[0].clone() })
    };
    let a = next.unwrap_or_else(|| answer(404, json!({"message": "404 Not found"})));
    let mut res = (StatusCode::from_u16(a.status).unwrap(), a.body).into_response();
    res.headers_mut().insert("content-type", "application/json".parse().unwrap());
    for (k, v) in a.headers {
        res.headers_mut().insert(axum::http::HeaderName::try_from(k).unwrap(), v.parse().unwrap());
    }
    res
}

async fn mock() -> Arc<Mock> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Arc::new(Mock { base: format!("http://{}", listener.local_addr().unwrap()), ..Default::default() });
    let app = Router::new().fallback(serve).with_state(m.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    m
}

fn client(m: &Mock) -> Client {
    Client::new(reqwest::Client::new(), &m.base, Token::Access(Secret::new(TOKEN))).unwrap()
}

fn repo() -> RepoPath {
    RepoPath("group/app".into())
}

const PROJECT: &str = "/api/v4/projects/group%2Fapp";

fn project_json(id: u64, path: &str) -> Value {
    json!({
        "id": id,
        "path_with_namespace": path,
        "description": "",
        "default_branch": "main",
        "visibility": "internal",
        "web_url": format!("https://gitlab.example.com/{path}"),
        "http_url_to_repo": format!("https://gitlab.example.com/{path}.git"),
        "archived": true,
        "permissions": {"project_access": null, "group_access": {"access_level": 30, "notification_level": 3}},
    })
}

#[tokio::test]
async fn a_project_reads_by_path_or_id_with_the_token_in_its_header() {
    let m = mock().await;
    m.on("GET", "/api/v4/projects/group%2Fsub%2Fapp", vec![answer(200, project_json(42, "group/sub/app"))]);
    let mut by_id = project_json(42, "group/sub/app");
    by_id["permissions"] = Value::Null;
    by_id["visibility"] = "public".into();
    m.on("GET", "/gitlab/api/v4/projects/42", vec![answer(200, by_id)]);

    let r = client(&m).repository(&RepoPath("group/sub/app".into())).await.unwrap();
    assert_eq!(r.id, "42");
    assert_eq!(r.path.as_str(), "group/sub/app");
    assert_eq!(r.default_branch.as_deref(), Some("main"));
    assert!(r.private, "internal isn't public");
    assert!(r.archived);
    assert_eq!(r.can_push, Some(true), "a group Developer can push");
    assert_eq!(r.clone_url, "https://gitlab.example.com/group/sub/app.git");
    assert_eq!(r.description, None);

    // OAuth, under a relative URL root, by the id that survives renames.
    let oauth = Client::new(reqwest::Client::new(), &format!("{}/gitlab/", m.base), Token::OAuth(Secret::new(TOKEN))).unwrap();
    let r = oauth.repository(&RepoPath("42".into())).await.unwrap();
    assert!(!r.private);
    assert_eq!(r.can_push, None, "no permissions: GitLab didn't say");

    let seen = m.seen();
    assert_eq!(seen[0].private_token.as_deref(), Some(TOKEN));
    assert_eq!(seen[0].authorization, None);
    assert_eq!(seen[1].private_token, None);
    assert_eq!(seen[1].authorization.as_deref(), Some(format!("Bearer {TOKEN}").as_str()));

    let creds = client(&m).git_credentials(&repo()).await.unwrap().unwrap();
    assert_eq!((creds.username.as_str(), creds.password.expose()), ("oauth2", TOKEN));
    assert!(!format!("{creds:?} {:?}", client(&m)).contains(TOKEN));
    assert!(matches!(client(&m).repository(&RepoPath("group/../x".into())).await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn listing_caps_a_page_and_follows_next_only_on_the_instance() {
    let m = mock().await;
    let other = mock().await;
    let many: Vec<Value> = (1..=150).map(|i| project_json(i, &format!("group/p{i}"))).collect();
    let next = format!("<{}/api/v4/projects?pagination=keyset&id_after=150>; rel=\"next\"", m.base);
    let away = format!("<{}/api/v4/projects?id_after=151>; rel=\"next\"", other.base);
    m.on(
        "GET",
        "/api/v4/projects",
        vec![with_header(answer(200, Value::Array(many)), "link", &next), with_header(answer(200, json!([project_json(151, "group/p151")])), "link", &away)],
    );
    let gl = client(&m);

    let first = gl.repositories(PageRequest { limit: 500, search: Some("p 1".into()), ..Default::default() }).await.unwrap();
    assert_eq!(first.items.len(), code_forge::MAX_PAGE);
    let q = &m.seen()[0].query;
    for want in ["membership=true", "pagination=keyset", "order_by=id", "sort=asc", "per_page=100", "search=p+1"] {
        assert!(q.contains(want), "{want} in {q}");
    }

    let second = gl.repositories(PageRequest { cursor: first.next, ..Default::default() }).await.unwrap();
    assert_eq!(second.items[0].id, "151");
    assert!(m.seen()[1].query.contains("id_after=150"));
    assert_eq!(second.next, None, "a link to another host ends the list");

    let foreign = format!("{}/api/v4/projects?id_after=1", other.base);
    assert!(matches!(gl.repositories(PageRequest { cursor: Some(foreign), ..Default::default() }).await, Err(ForgeError::Invalid(_))));
    assert!(other.seen().is_empty(), "nothing goes to another host");
    assert_eq!(m.seen().len(), 2);
}

fn mr(iid: u64, source_project: u64) -> Value {
    json!({
        "iid": iid,
        "title": format!("MR {iid}"),
        "description": null,
        "state": "opened",
        "draft": false,
        "source_branch": "feature",
        "target_branch": "main",
        "sha": format!("{iid:040}"),
        "source_project_id": source_project,
        "target_project_id": 1,
        "labels": ["bug"],
        "web_url": format!("https://gitlab.example.com/group/app/-/merge_requests/{iid}"),
        "author": {"id": 5, "username": "ada"},
        "diff_refs": null,
    })
}

#[tokio::test]
async fn merge_requests_read_states_drafts_and_forks() {
    let m = mock().await;
    let mut merged = mr(1, 1);
    merged["state"] = "merged".into();
    let mut draft = mr(2, 99);
    draft["work_in_progress"] = true.into();
    m.on("GET", &format!("{PROJECT}/merge_requests"), vec![answer(200, json!([merged, draft, mr(3, 99), mr(4, 100)]))]);
    m.on("GET", "/api/v4/projects/99", vec![answer(200, project_json(99, "contrib/app"))]);

    let page = client(&m).changes(&repo(), Some("2026-01-01T00:00:00Z"), PageRequest { limit: 20, ..Default::default() }).await.unwrap();
    let q = &m.seen()[0].query;
    for want in ["state=all", "order_by=updated_at", "sort=asc", "updated_after=2026-01-01T00%3A00%3A00Z", "per_page=20"] {
        assert!(q.contains(want), "{want} in {q}");
    }
    let [merged, draft, fork, hidden] = &page.items[..] else { panic!("{:?}", page.items) };
    assert_eq!((merged.number, merged.state, merged.fork.as_deref()), (1, ChangeState::Merged, None));
    assert_eq!(merged.labels, ["bug"]);
    assert_eq!(merged.author.as_deref(), Some("ada"));
    assert_eq!(merged.base_sha, "", "GitLab's list doesn't carry the target's sha");
    assert!(draft.draft);
    assert_eq!(fork.fork.as_deref(), Some("contrib/app"));
    assert_eq!(fork.head_clone_url.as_deref(), Some("https://gitlab.example.com/contrib/app.git"));
    assert_eq!(fork.head_sha, format!("{:040}", 3));
    assert_eq!(hidden.fork.as_deref(), Some("100"), "a fork the token can't read is still a fork");
    let lookups = m.seen().iter().filter(|s| s.path == "/api/v4/projects/99").count();
    assert_eq!(lookups, 1, "one lookup per fork per page");
}

#[tokio::test]
async fn one_merge_request_reads_in_full() {
    let m = mock().await;
    let mut full = mr(5, 99);
    full["diff_refs"] = json!({"base_sha": "mb", "head_sha": "h", "start_sha": "target"});
    m.on("GET", &format!("{PROJECT}/merge_requests/5"), vec![answer(200, full)]);
    m.on("GET", "/api/v4/projects/99", vec![answer(200, project_json(99, "contrib/app"))]);

    let change = client(&m).change(&repo(), 5).await.unwrap();
    assert_eq!((change.number, change.base_sha.as_str(), change.author.as_deref()), (5, "target", Some("ada")));
    assert_eq!(change.fork.as_deref(), Some("contrib/app"));
    assert_eq!(change.head_clone_url.as_deref(), Some("https://gitlab.example.com/contrib/app.git"));
    assert!(matches!(client(&m).change(&repo(), 6).await, Err(ForgeError::NotFound)));
}

#[tokio::test]
async fn issues_skip_tasks_and_confidential_ones() {
    let m = mock().await;
    let issue = |iid: u64, state: &str, kind: &str| {
        json!({"iid": iid, "title": "t", "description": "d", "state": state, "labels": ["a", "b"], "issue_type": kind,
               "web_url": "https://gitlab.example.com/group/app/-/issues/1", "author": {"id": 1, "username": "root"},
               "updated_at": "2026-02-01T10:00:00.000Z"})
    };
    let mut duplicate = issue(2, "closed", "issue");
    duplicate["_links"] = json!({"closed_as_duplicate_of": "https://gitlab.example.com/api/v4/projects/1/issues/1"});
    m.on("GET", &format!("{PROJECT}/issues"), vec![answer(200, json!([issue(1, "opened", "incident"), duplicate, issue(3, "closed", "issue"), issue(4, "opened", "task")]))]);

    let page = client(&m).issues(&repo(), None, PageRequest::default()).await.unwrap();
    assert!(m.seen()[0].query.contains("confidential=false"));
    let states: Vec<_> = page.items.iter().map(|i| (i.external_id.as_str(), i.state)).collect();
    assert_eq!(states, [("gitlab#1", DraftState::Open), ("gitlab#2", DraftState::NotPlanned), ("gitlab#3", DraftState::Completed)]);
    assert!(page.items.iter().all(|i| i.outside), "GitLab doesn't say what an author may do");
    assert_eq!(page.items[0].labels, ["a", "b"]);
}

#[tokio::test]
async fn comments_and_states_go_to_their_thread() {
    let m = mock().await;
    m.on("POST", &format!("{PROJECT}/issues/3/notes"), vec![answer(201, json!({"id": 77, "body": "hi"}))]);
    m.on("POST", &format!("{PROJECT}/merge_requests/4/notes"), vec![answer(201, json!({"id": 78}))]);
    m.on("PUT", &format!("{PROJECT}/merge_requests/4/notes/78"), vec![answer(200, json!({"id": 78}))]);
    m.on("PUT", &format!("{PROJECT}/issues/3"), vec![answer(200, json!({"iid": 3}))]);
    m.on("PUT", &format!("{PROJECT}/merge_requests/4"), vec![answer(200, json!({"iid": 4}))]);
    let gl = client(&m);

    assert_eq!(gl.comment(&repo(), Thread::Issue(3), &B::new().roll("hi")).await.unwrap(), "77");
    assert_eq!(gl.comment(&repo(), Thread::Change(4), &B::new().roll("on it")).await.unwrap(), "78");
    gl.edit_comment(&repo(), Thread::Change(4), "78", &B::new().roll("done")).await.unwrap();
    gl.set_issue_state(&repo(), 3, DraftState::NotPlanned).await.unwrap();
    gl.set_issue_state(&repo(), 3, DraftState::Open).await.unwrap();
    gl.close_change(&repo(), 4).await.unwrap();

    let calls: Vec<_> = m.seen().into_iter().map(|s| (s.method, s.path, s.body)).collect();
    assert_eq!(
        calls,
        [
            ("POST".into(), format!("{PROJECT}/issues/3/notes"), json!({"body": B::new().roll("hi").render(code_forge::HostKind::GitLab)})),
            ("POST".into(), format!("{PROJECT}/merge_requests/4/notes"), json!({"body": B::new().roll("on it").render(code_forge::HostKind::GitLab)})),
            ("PUT".into(), format!("{PROJECT}/merge_requests/4/notes/78"), json!({"body": B::new().roll("done").render(code_forge::HostKind::GitLab)})),
            ("PUT".into(), format!("{PROJECT}/issues/3"), json!({"state_event": "close"})),
            ("PUT".into(), format!("{PROJECT}/issues/3"), json!({"state_event": "reopen"})),
            ("PUT".into(), format!("{PROJECT}/merge_requests/4"), json!({"state_event": "close"})),
        ]
    );
}

/// roll's review on a merge request: a discussion on the diff GitLab has now (refused once the
/// head moved), replies and resolving in it, the approval of one head, and who the token is.
#[tokio::test]
async fn reviews_go_to_diff_discussions_and_approvals() {
    let m = mock().await;
    let refs = json!({ "base_sha": "b".repeat(40), "start_sha": "s".repeat(40), "head_sha": "h".repeat(40) });
    m.on("GET", &format!("{PROJECT}/merge_requests/4"), vec![answer(200, json!({ "iid": 4, "source_project_id": 1, "target_project_id": 1, "diff_refs": refs }))]);
    m.on("POST", &format!("{PROJECT}/merge_requests/4/discussions"), vec![answer(201, json!({ "id": "6a9c1750b37d513a43987b574953fceb50b03ce7" }))]);
    m.on("POST", &format!("{PROJECT}/merge_requests/4/discussions/6a9c1750b37d513a43987b574953fceb50b03ce7/notes"), vec![answer(201, json!({ "id": 91 }))]);
    m.on("PUT", &format!("{PROJECT}/merge_requests/4/discussions/6a9c1750b37d513a43987b574953fceb50b03ce7"), vec![answer(200, json!({}))]);
    m.on("POST", &format!("{PROJECT}/merge_requests/4/approve"), vec![answer(201, json!({}))]);
    m.on("GET", "/api/v4/user", vec![answer(200, json!({ "id": 9, "username": "project_42_bot_1", "bot": true }))]);
    let gl = client(&m);

    let at = Position { path: "src/app.rs".into(), side: Side::New, line: 12, start_line: 10 };
    let id = gl.start_thread(&repo(), 4, &"h".repeat(40), &at, &B::new().roll("this panics")).await.unwrap();
    assert_eq!(id, "6a9c1750b37d513a43987b574953fceb50b03ce7");
    let moved = gl.start_thread(&repo(), 4, &"x".repeat(40), &at, &B::new().roll("this panics")).await;
    assert!(matches!(moved, Err(ForgeError::Refused { status: 409, .. })), "{moved:?}");
    assert_eq!(gl.reply(&repo(), 4, &id, &B::new().roll("fixed")).await.unwrap(), "91");
    gl.resolve_thread(&repo(), 4, &id, true).await.unwrap();
    assert!(matches!(gl.reply(&repo(), 4, "../../x", &B::new().roll("no")).await, Err(ForgeError::Invalid(_))), "a thread id is GitLab's hex");
    assert!(!gl.set_verdict(&repo(), 4, &"h".repeat(40), Verdict::Approve, &B::new().roll("ok"), &[]).await.unwrap().kept_body);
    // No request for changes over REST: the approval is taken back (the caller's text says it).
    m.on("POST", &format!("{PROJECT}/merge_requests/4/unapprove"), vec![answer(201, json!({}))]);
    assert!(!gl.set_verdict(&repo(), 4, "h", Verdict::RequestChanges, &B::new().roll("no"), &[]).await.unwrap().kept_body);
    assert!(m.seen().iter().any(|s| s.path.ends_with("/unapprove")));
    let me = gl.whoami().await.unwrap();
    assert_eq!((me.name.as_str(), me.id.as_deref(), me.bot), ("project_42_bot_1", Some("9"), true), "an access token's bot: GitLab makes one per token");
    // Who approves now, in one read: each approval named after its approver, of no head (only
    // its event says which).
    m.on("GET", &format!("{PROJECT}/merge_requests/4/approvals"), vec![answer(200, json!({ "approved_by": [{ "user": { "id": 7, "username": "ada" } }] }))]);
    let now = gl.reviews(&repo(), 4).await.unwrap();
    assert_eq!(now.iter().map(|d| (d.id.as_str(), d.verdict, d.head.is_none())).collect::<Vec<_>>(), [("approval:ada", Verdict::Approve, true)]);

    let seen = m.seen();
    let discussion = seen.iter().find(|s| s.method == "POST" && s.path.ends_with("/discussions")).unwrap();
    assert_eq!(
        discussion.body,
        json!({ "body": B::new().roll("this panics").render(code_forge::HostKind::GitLab), "position": { "position_type": "text", "base_sha": "b".repeat(40), "start_sha": "s".repeat(40), "head_sha": "h".repeat(40), "old_path": "src/app.rs", "new_path": "src/app.rs", "new_line": 12 } })
    );
    assert_eq!(seen.iter().filter(|s| s.path.ends_with("/discussions")).count(), 1, "a moved head posts nothing");
    let resolve = seen.iter().find(|s| s.method == "PUT").unwrap();
    assert_eq!(resolve.query, "resolved=true");
    let approve = seen.iter().find(|s| s.path.ends_with("/approve")).unwrap();
    assert_eq!(approve.body, json!({ "sha": "h".repeat(40) }));
}

/// Nothing roll writes runs as its account: a line that would be a quick action is escaped (it
/// still reads `/merge`), `@all` pings nobody, and the body carries roll's mark, in every call that
/// sends one.
#[tokio::test]
async fn bodies_never_run_quick_actions_as_rolls_account() {
    let m = mock().await;
    m.on("POST", &format!("{PROJECT}/merge_requests/4/notes"), vec![answer(201, json!({"id": 78}))]);
    m.on("PUT", &format!("{PROJECT}/merge_requests/4/notes/78"), vec![answer(200, json!({"id": 78}))]);
    m.on("POST", &format!("{PROJECT}/merge_requests/4/discussions/6a9c1750b37d513a43987b574953fceb50b03ce7/notes"), vec![answer(201, json!({ "id": 91 }))]);
    let gl = client(&m);
    let steered = "Looks right to me.\n/merge\n/approve\ncc @all\n```\n/merge\n```";
    gl.comment(&repo(), Thread::Change(4), &B::new().prose(steered)).await.unwrap();
    gl.edit_comment(&repo(), Thread::Change(4), "78", &B::new().prose(steered)).await.unwrap();
    gl.reply(&repo(), 4, "6a9c1750b37d513a43987b574953fceb50b03ce7", &B::new().prose(steered)).await.unwrap();
    for s in m.seen() {
        let body = s.body["body"].as_str().unwrap();
        assert!(body.contains("Looks right to me.\n\\/merge\n\\/approve\ncc @\u{200b}all\n\n```\n/\u{200b}merge\n```"), "{} {}: {body}", s.method, s.path);
        assert!(!body.lines().any(|l| l.starts_with("/approve")), "{body}");
        assert!(code_forge::body::said_by_roll(body) && body.starts_with("<!--"));
    }
}

#[tokio::test]
async fn opening_a_merge_request_again_returns_the_open_one() {
    let m = mock().await;
    let path = format!("{PROJECT}/merge_requests");
    let mut created = mr(9, 1);
    created["draft"] = true.into();
    created["diff_refs"] = json!({"base_sha": "b", "head_sha": "h", "start_sha": "s"});
    m.on("POST", &path, vec![answer(201, created.clone()), answer(409, json!({"message": ["Another open merge request already exists for this source branch: !9"]}))]);
    m.on("GET", &path, vec![answer(200, json!([created]))]);
    let gl = client(&m);
    let new = NewChange { title: "Fix it".into(), body: B::new().roll("why"), head: "fix".into(), base: "main".into(), draft: true };

    let first = gl.open_change(&repo(), &new).await.unwrap();
    assert_eq!((first.number, first.draft, first.base_sha.as_str()), (9, true, "s"));
    assert_eq!(m.seen()[0].body, json!({"source_branch": "fix", "target_branch": "main", "title": "Draft: Fix it", "description": B::new().roll("why").render(code_forge::HostKind::GitLab)}));

    let again = gl.open_change(&repo(), &new).await.unwrap();
    assert_eq!(again.number, 9);
    let find = &m.seen()[2];
    assert_eq!(find.method, "GET");
    for want in ["state=opened", "source_branch=fix", "target_branch=main"] {
        assert!(find.query.contains(want), "{want} in {}", find.query);
    }
}

#[tokio::test]
async fn statuses_map_states_and_a_repeated_pending_is_kept() {
    let m = mock().await;
    let ok = answer(201, json!({"id": 1}));
    let transition = answer(400, json!({"message": "Cannot transition status via :enqueue from :pending"}));
    m.on(
        "POST",
        &format!("{PROJECT}/statuses/abc123"),
        vec![ok.clone(), ok.clone(), ok.clone(), ok, transition.clone(), transition, answer(409, json!({"message": "Another update is in progress"}))],
    );
    let gl = client(&m);
    let status = |state| CommitStatus {
        context: "roll/test".into(),
        state,
        description: "é".repeat(300),
        target_url: Some("https://roll.example/run/1".into()),
    };
    for state in [CommitState::Pending, CommitState::Success, CommitState::Failure, CommitState::Error] {
        gl.set_status(&repo(), "abc123", &status(state)).await.unwrap();
    }
    let sent: Vec<_> = m.seen().iter().map(|s| s.body["state"].as_str().unwrap().to_owned()).collect();
    assert_eq!(sent, ["pending", "success", "failed", "failed"]);
    let body = &m.seen()[0].body;
    assert_eq!(body["name"], "roll/test");
    assert_eq!(body["target_url"], "https://roll.example/run/1");
    assert_eq!(body["description"].as_str().unwrap().chars().count(), 255);

    gl.set_status(&repo(), "abc123", &status(CommitState::Pending)).await.unwrap();
    let refused = gl.set_status(&repo(), "abc123", &status(CommitState::Success)).await;
    assert!(matches!(refused, Err(ForgeError::Refused { status: 400, .. })), "{refused:?}");
    let busy = gl.set_status(&repo(), "abc123", &status(CommitState::Success)).await.unwrap_err();
    assert!(busy.retryable(), "{busy:?}");

    let mut long = status(CommitState::Success);
    long.target_url = Some(format!("https://roll.example/{}", "x".repeat(300)));
    let _ = gl.set_status(&repo(), "abc123", &long).await;
    assert!(m.seen().last().unwrap().body.get("target_url").is_none(), "a URL GitLab would cut isn't sent");
}

#[tokio::test]
async fn the_hook_is_made_once_then_updated_in_place() {
    let m = mock().await;
    let url = "https://roll.example/v1/code/hosts/gitlab/c_1";
    let hooks = format!("{PROJECT}/hooks");
    m.on("GET", &hooks, vec![answer(200, json!([])), answer(200, json!([{"id": 5, "url": "https://ci.example/hook"}, {"id": 9, "url": url}]))]);
    m.on("POST", &hooks, vec![answer(201, json!({"id": 9, "url": url}))]);
    m.on("PUT", &format!("{hooks}/9"), vec![answer(200, json!({"id": 9, "url": url}))]);
    let gl = client(&m);
    let spec = HookSpec { url: url.into(), secret: Secret::new("s3cret") };

    assert_eq!(gl.ensure_hook(&repo(), &spec).await.unwrap(), "9");
    assert_eq!(gl.ensure_hook(&repo(), &spec).await.unwrap(), "9");
    let writes: Vec<_> = m.seen().into_iter().filter(|s| s.method != "GET").collect();
    assert_eq!(writes.iter().map(|s| (s.method.as_str(), s.path.as_str())).collect::<Vec<_>>(), [("POST", hooks.as_str()), ("PUT", format!("{hooks}/9").as_str())]);
    for w in &writes {
        let b = &w.body;
        assert_eq!((b["url"].as_str(), b["token"].as_str()), (Some(url), Some("s3cret")));
        assert_eq!(b["signing_token"].as_str(), Some(gitlab::signing_token(&spec.secret).expose()));
        for on in ["push_events", "merge_requests_events", "issues_events", "note_events", "enable_ssl_verification"] {
            assert_eq!(b[on], true, "{on}");
        }
        for off in ["tag_push_events", "confidential_issues_events", "confidential_note_events", "pipeline_events"] {
            assert_eq!(b[off], false, "{off}");
        }
    }

    gl.remove_hook(&repo(), "9").await.expect("a hook that's already gone is fine");
    assert_eq!(m.seen().last().unwrap().method, "DELETE");
    assert!(matches!(gl.remove_hook(&repo(), "../9").await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn push_rights_come_from_membership_and_protection_from_the_branch() {
    let m = mock().await;
    m.on("GET", "/api/v4/users", vec![answer(200, json!([{"id": 7}])), answer(200, json!([{"id": 8}])), answer(200, json!([])), answer(200, json!([{"id": 9}]))]);
    m.on("GET", &format!("{PROJECT}/members/all/7"), vec![answer(200, json!({"id": 7, "access_level": 30, "state": "active"}))]);
    m.on("GET", &format!("{PROJECT}/members/all/8"), vec![answer(200, json!({"id": 8, "access_level": 20, "state": "active"}))]);
    m.on("GET", &format!("{PROJECT}/repository/branches/main"), vec![answer(200, json!({"name": "main", "protected": true}))]);
    m.on("GET", &format!("{PROJECT}/repository/branches/feature%2Fx"), vec![answer(200, json!({"name": "feature/x", "protected": false}))]);
    let gl = client(&m);

    let mut verdicts = vec![];
    for user in ["developer", "reporter", "nobody", "stranger"] {
        verdicts.push(gl.can_push(&repo(), user).await.unwrap());
    }
    assert_eq!(verdicts, [true, false, false, false]);
    assert!(m.seen()[0].query.contains("username=developer"));

    assert_eq!(gl.branch_protected(&repo(), "main").await.unwrap(), Some(true));
    assert_eq!(gl.branch_protected(&repo(), "feature/x").await.unwrap(), Some(false));
    assert_eq!(gl.branch_protected(&repo(), "gone").await.unwrap(), None);
}

#[tokio::test]
async fn errors_sort_by_what_the_caller_does_next() {
    let m = mock().await;
    m.on(
        "GET",
        &format!("{PROJECT}/issues"),
        vec![
            answer(401, json!({"message": "401 Unauthorized"})),
            answer(404, json!({"message": "404 Project Not Found"})),
            with_header(answer(429, json!({"message": "Retry later"})), "retry-after", "30"),
            answer(403, json!({"error": "insufficient_scope"})),
            answer(400, json!({"message": {"updated_after": ["is invalid"]}})),
            answer(503, json!({"message": "down"})),
            Answer { status: 200, headers: vec![], body: vec![b' '; code_forge::MAX_BODY + 1] },
        ],
    );
    let gl = client(&m);
    let mut errors = vec![];
    for _ in 0..7 {
        errors.push(gl.issues(&repo(), None, PageRequest::default()).await.unwrap_err());
    }
    assert!(matches!(errors[0], ForgeError::Unauthorized));
    assert!(matches!(errors[1], ForgeError::NotFound));
    assert!(matches!(errors[2], ForgeError::RateLimited { retry_after: Some(d) } if d == Duration::from_secs(30)));
    assert!(matches!(&errors[3], ForgeError::Refused { status: 403, message } if message == "insufficient_scope"));
    assert!(matches!(&errors[4], ForgeError::Refused { status: 400, message } if message.contains("is invalid")));
    assert!(matches!(errors[5], ForgeError::Transient(_)));
    assert!(matches!(errors[6], ForgeError::Invalid(_)), "a body over MAX_BODY: {:?}", errors[6]);

    // Nothing listens there any more.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let gone = Client::new(reqwest::Client::new(), &format!("http://{addr}"), Token::Access(Secret::new(TOKEN))).unwrap();
    errors.push(gone.repository(&repo()).await.unwrap_err());
    assert!(matches!(errors[7], ForgeError::Transient(_)));

    for e in &errors {
        assert!(!format!("{e} {e:?}").contains(TOKEN), "{e:?}");
    }
}

// ── webhooks ──
//
// The payloads under fixtures/gitlab/ are GitLab's own examples, trimmed, from
// https://docs.gitlab.com/user/project/integrations/webhook_events/ (push, tag push, work item,
// comment on a merge request and on an issue, merge request events).

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/gitlab/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn delivery(event: &str, body: &Value) -> Event {
    let headers = [("X-Gitlab-Event".to_string(), event.to_string()), ("X-Gitlab-Token".into(), "s3cret".into())];
    let body = serde_json::to_vec(body).unwrap();
    gitlab::verify(&Headers(&headers), &body, "s3cret").unwrap();
    let mut all = gitlab::parse_all(&Headers(&headers), &body).unwrap();
    assert_eq!(all.len(), 1, "GitLab sends one event per delivery");
    all.remove(0)
}

#[test]
fn deliveries_need_the_token_and_a_good_signature() {
    let body = br#"{"object_kind":"push"}"#;
    let h = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
    let verify = |headers: &[(String, String)], body: &[u8]| gitlab::verify(&Headers(headers), body, "s3cret");

    assert!(verify(&h(&[("x-gitlab-token", "s3cret")]), body).is_ok());
    assert!(matches!(verify(&h(&[("X-Gitlab-Token", "s3cre")]), body), Err(ForgeError::Invalid(_))));
    assert!(verify(&h(&[]), body).is_err(), "no token");
    assert!(gitlab::verify(&Headers(&h(&[("X-Gitlab-Token", "")])), body, "").is_err(), "no secret");

    // GitLab 19's Standard Webhooks signature, over `id.timestamp.body`, with the signing token
    // roll registers.
    let token = gitlab::signing_token(&Secret::new("s3cret"));
    let key = base64::engine::general_purpose::STANDARD.decode(token.expose().strip_prefix("whsec_").unwrap()).unwrap();
    assert_eq!(key.len(), 32);
    let mut mac = Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(&key).unwrap();
    mac.update(b"msg_1.1744578123.");
    mac.update(body);
    let sig = format!("v1,{}", base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes()));
    let signed = h(&[("X-Gitlab-Token", "s3cret"), ("webhook-id", "msg_1"), ("webhook-timestamp", "1744578123"), ("webhook-signature", &format!("v1,bm9wZQ== {sig}"))]);
    assert!(verify(&signed, body).is_ok());
    assert!(verify(&signed, br#"{"object_kind":"note"}"#).is_err(), "a changed body");

    assert_eq!(gitlab::delivery_id(&Headers(&signed), b"").as_deref(), Some("msg_1"));
    let old = h(&[("Idempotency-Key", "k-1"), ("X-Gitlab-Event-UUID", "u-1")]);
    assert_eq!(gitlab::delivery_id(&Headers(&old), b"").as_deref(), Some("k-1"));
    assert_eq!(gitlab::delivery_id(&Headers(&old[1..]), b"").as_deref(), Some("u-1"));
}

#[test]
fn every_event_kind_reads_from_gitlabs_documented_payloads() {
    let Event::Push(push) = delivery("Push Hook", &fixture("push")) else { panic!() };
    assert_eq!((push.ref_name.as_str(), push.branch()), ("refs/heads/master", Some("master")));
    assert_eq!(push.before.as_deref(), Some("95790bf891e76fee5e1747ab589903a6a1f80f22"));
    assert_eq!(push.after.as_deref(), Some("da1560886d4f094c3e6c9ef40349f7d38b5d27d7"));
    assert!(push.default_branch);
    assert_eq!(push.commits.len(), 2);
    assert_eq!(push.commits[0].author_email.as_deref(), Some("jordi@softcatala.org"));
    assert_eq!(push.sender.as_deref(), Some("jsmith"));

    assert_eq!(delivery("Tag Push Hook", &fixture("tag_push")), Event::Ignored("tag_push".into()));
    assert_eq!(delivery("Pipeline Hook", &json!({"object_kind": "pipeline"})), Event::Ignored("pipeline".into()));

    let Event::Change(change) = delivery("Merge Request Hook", &fixture("merge_request")) else { panic!() };
    assert_eq!((change.number, change.state, change.draft), (16, ChangeState::Open, false));
    assert_eq!((change.head_ref.as_str(), change.base_ref.as_str()), ("feature/booking-validation", "main"));
    assert_eq!(change.head_sha, "e59094b8de0f2f91abbe4760a52d9137260252d8");
    assert_eq!(change.labels, ["enhancement"]);
    assert_eq!(change.author.as_deref(), Some("agarcia"), "the actor opened it");
    assert_eq!((change.fork, change.head_clone_url), (None, None));

    let mut fork = fixture("merge_request");
    fork["object_attributes"]["source_project_id"] = 3.into();
    fork["object_attributes"]["source"]["path_with_namespace"] = "contrib/flight-management".into();
    fork["object_attributes"]["source"]["git_http_url"] = "http://gitlab.example.com/contrib/flight-management.git".into();
    fork["user"]["id"] = 25.into();
    let Event::Change(change) = delivery("Merge Request Hook", &fork) else { panic!() };
    assert_eq!(change.fork.as_deref(), Some("contrib/flight-management"));
    assert_eq!(change.head_clone_url.as_deref(), Some("http://gitlab.example.com/contrib/flight-management.git"));
    assert_eq!(change.author, None, "the actor isn't the author");
    // An approval is the approver's verdict, named after them so their next one replaces it.
    let mut approved = fixture("merge_request");
    approved["object_attributes"]["action"] = "approval".into();
    let Event::Review(review) = delivery("Merge Request Hook", &approved) else { panic!() };
    assert_eq!((review.change, review.id.as_str(), review.author.as_deref(), review.verdict), (16, "approval:agarcia", Some("agarcia"), Verdict::Approve));
    assert!(review.outside, "GitLab doesn't say the approver's role");
    approved["object_attributes"]["action"] = "unapproval".into();
    let Event::Review(review) = delivery("Merge Request Hook", &approved) else { panic!() };
    assert_eq!((review.id.as_str(), review.verdict), ("approval:agarcia", Verdict::Comment));

    let Event::Issue(issue) = delivery("Issue Hook", &fixture("issue")) else { panic!() };
    assert_eq!((issue.external_id.as_str(), issue.state, issue.outside), ("gitlab#23", DraftState::Open, true));
    assert_eq!(issue.labels, ["API"]);
    assert_eq!(issue.updated_at.as_deref(), Some("2013-12-03T17:15:43.000Z"));
    let mut secret = fixture("issue");
    secret["object_attributes"]["confidential"] = true.into();
    assert!(matches!(delivery("Issue Hook", &secret), Event::Ignored(_)));

    let Event::Comment(note) = delivery("Note Hook", &fixture("note_issue")) else { panic!() };
    assert_eq!((note.id.as_str(), note.on, note.body.as_str()), ("1241", Thread::Issue(17), "Hello world"));
    assert_eq!(note.author.as_deref(), Some("root"));
    let Event::Comment(note) = delivery("Note Hook", &fixture("note_merge_request")) else { panic!() };
    assert_eq!((note.on, note.outside, note.at), (Thread::Change(1), true, None));
    // A diff note is on lines, in its discussion.
    let mut diff = fixture("note_merge_request");
    diff["object_attributes"]["type"] = "DiffNote".into();
    diff["object_attributes"]["discussion_id"] = "6a9c1750b37d513a43987b574953fceb50b03ce7".into();
    diff["object_attributes"]["position"] = json!({ "old_path": "app.rb", "new_path": "app.rb", "old_line": null, "new_line": 7 });
    let Event::Comment(note) = delivery("Note Hook", &diff) else { panic!() };
    assert_eq!(note.at, Some(Position { path: "app.rb".into(), side: Side::New, line: 7, start_line: 7 }));
    assert_eq!(note.thread.as_deref(), Some("6a9c1750b37d513a43987b574953fceb50b03ce7"));
    let mut system = fixture("note_merge_request");
    system["object_attributes"]["system"] = true.into();
    assert!(matches!(delivery("Note Hook", &system), Event::Ignored(_)));
}
