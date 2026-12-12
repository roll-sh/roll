//! code-forge's Gitea client against a mock instance (axum), and webhook deliveries.
//!
//! Payload fixtures (`tests/fixtures/gitea/`): `push_forgejo_docs.json` is the example on
//! https://forgejo.org/docs/latest/user/webhooks/ (Gitea's page, https://docs.gitea.com/usage/webhooks,
//! documents the same fields and headers without an example). Neither documents the other events'
//! bodies, so the rest were delivered by real Gitea 28.4.0 and Forgejo 17.0.2 instances and trimmed
//! to the fields roll reads; `raw/` holds two untrimmed deliveries with the headers they came
//! with (the hook's secret was `s3cret`).

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use code_forge::forge::{CommitState, CommitStatus, Forge, HookSpec, NewChange, PageRequest, Position, RepoPath, Secret, Side, Thread, Verdict};
use code_forge::gitea::{self, Client};
use code_forge::{ChangeState, DraftState, Event, ForgeError, Headers, MAX_BODY, MAX_PAGE};
use code_forge::event::RepositoryChange;
use roll_crypto::hmac::{Hmac, Mac};
use code_forge::body::Body as B;
use serde_json::{Value, json};
use roll_crypto::sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOKEN: &str = "0123456789abcdef0123456789abcdef01234567";

/// One request the mock saw.
#[derive(Clone, Debug)]
struct Seen {
    method: Method,
    path: String,
    query: HashMap<String, String>,
    auth: Option<String>,
    body: Value,
}

/// A canned answer: status, headers, body.
type Reply = (u16, Vec<(String, String)>, Vec<u8>);

/// A Gitea that answers `METHOD /path` from a script (the last reply for a route repeats) and
/// records everything it's asked.
#[derive(Default)]
struct Mock {
    base: Mutex<String>,
    replies: Mutex<HashMap<String, Vec<Reply>>>,
    seen: Mutex<Vec<Seen>>,
    /// Pull request 4's reviews as the host keeps them, when a test lists them that way.
    reviews: Mutex<Option<Reviews>>,
}

/// A change to the review rows, made by someone else while roll reads.
type Change = Box<dyn Fn(&mut Vec<(u64, Value)>) + Send>;

/// Pull request 4's reviews as Forgejo keeps them: rows by (`created_unix`, `id`), a page of them
/// by offset at `limit`, counted in the same query (`FindReviews`, `CountReviews`). Other people's
/// pending reviews aren't rows until they're submitted. Before the list's `n`-th request (from 0),
/// `script`'s changes for `n` happen.
struct Reviews {
    rows: Vec<(u64, Value)>,
    script: Vec<(usize, Change)>,
    asked: usize,
}

impl Reviews {
    fn answer(&mut self, page: usize, limit: usize) -> Response {
        for (_, change) in self.script.iter().filter(|(n, _)| *n == self.asked) {
            change(&mut self.rows);
        }
        self.asked += 1;
        self.rows.sort_by_key(|(created, r)| (*created, r["id"].as_u64()));
        let items: Vec<&Value> = self.rows.iter().map(|(_, r)| r).skip((page - 1) * limit).take(limit).collect();
        let mut res = axum::Json(items).into_response();
        res.headers_mut().insert("x-total-count", self.rows.len().to_string().parse().unwrap());
        res
    }
}

impl Mock {
    fn on(&self, route: &str, status: u16, body: Value) -> &Self {
        self.on_with(route, status, vec![], serde_json::to_vec(&body).unwrap())
    }

    fn on_with(&self, route: &str, status: u16, headers: Vec<(&str, String)>, body: Vec<u8>) -> &Self {
        let headers = headers.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        self.replies.lock().unwrap().entry(route.to_owned()).or_default().push((status, headers, body));
        self
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn base(&self) -> String {
        self.base.lock().unwrap().clone()
    }
}

async fn answer(axum::extract::State(m): axum::extract::State<Arc<Mock>>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let query = uri.query().map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()).unwrap_or_default();
    m.seen.lock().unwrap().push(Seen {
        method: method.clone(),
        path: uri.path().to_owned(),
        query,
        auth: headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_owned),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let route = format!("{method} {}", uri.path());
    if route == "GET /api/v1/repos/acme/app/pulls/4/reviews"
        && let Some(list) = m.reviews.lock().unwrap().as_mut()
    {
        let q: HashMap<String, String> = uri.query().map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()).unwrap_or_default();
        let n = |k: &str| q.get(k).and_then(|v| v.parse().ok()).unwrap_or(1);
        return list.answer(n("page"), n("limit"));
    }
    let reply = {
        let mut replies = m.replies.lock().unwrap();
        match replies.get_mut(&route) {
            Some(queue) if queue.len() > 1 => Some(queue.remove(0)),
            Some(queue) => queue.first().cloned(),
            None => None,
        }
    };
    let Some((status, headers, body)) = reply else {
        return (StatusCode::NOT_FOUND, axum::Json(json!({"message": "not found"}))).into_response();
    };
    let mut res = (StatusCode::from_u16(status).unwrap(), body).into_response();
    res.headers_mut().insert("content-type", "application/json".parse().unwrap());
    for (k, v) in headers {
        res.headers_mut().insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
    }
    res
}

async fn mock() -> Arc<Mock> {
    let m = Arc::new(Mock::default());
    let app = Router::new().fallback(answer).with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *m.base.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    m
}

/// The caller's kind of client: no redirects.
fn http() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).build().unwrap()
}

fn client(m: &Mock) -> Client {
    Client::new(http(), &m.base(), Secret::new(TOKEN)).unwrap()
}

fn repo() -> RepoPath {
    RepoPath("acme/app".into())
}

fn page(cursor: Option<&str>, limit: usize, search: Option<&str>) -> PageRequest {
    PageRequest { cursor: cursor.map(str::to_owned), limit, search: search.map(str::to_owned) }
}

fn repository(id: i64, full_name: &str, base: &str) -> Value {
    json!({
        "id": id, "full_name": full_name, "name": full_name.rsplit('/').next(), "description": "",
        "default_branch": "main", "private": false, "internal": false, "archived": false, "empty": false,
        "html_url": format!("{base}/{full_name}"), "clone_url": format!("{base}/{full_name}.git"),
        "permissions": {"admin": false, "push": true, "pull": true},
    })
}

/// A pull request as `/pulls` answers it; `head_repo` is the head's repository.
fn pull(number: u64, head_repo: Value, head_ref: &str, base: &str) -> Value {
    let base_repo = repository(1, "acme/app", base);
    json!({
        "number": number, "title": format!("change {number}"), "body": null, "state": "open", "merged": false,
        "draft": false, "html_url": format!("{base}/acme/app/pulls/{number}"), "user": {"id": 2, "login": "alice"},
        "labels": [{"id": 1, "name": "bug"}],
        "head": {"label": head_ref, "ref": head_ref, "sha": "a".repeat(40), "repo_id": head_repo["id"], "repo": head_repo},
        "base": {"label": "main", "ref": "main", "sha": "b".repeat(40), "repo_id": 1, "repo": base_repo},
        "updated_at": "2026-12-01T10:00:00Z",
    })
}

#[tokio::test]
async fn repositories_are_read_with_the_token_and_followed_through_a_rename() {
    let m = mock().await;
    let base = m.base();
    m.on("GET /api/v1/repos/acme/app", 200, repository(42, "acme/app", &base));
    m.on("GET /api/v1/repositories/42", 200, repository(42, "acme/app", &base));
    m.on_with("GET /api/v1/repos/acme/old", 301, vec![("location", "/api/v1/repos/acme/app".into())], vec![]);
    // The instance's API address works as a base too.
    let c = Client::new(http(), &format!("{base}/api/v1/"), Secret::new(TOKEN)).unwrap();

    let r = c.repository(&repo()).await.unwrap();
    assert_eq!((r.id.as_str(), r.path.as_str(), r.default_branch.as_deref()), ("42", "acme/app", Some("main")));
    assert_eq!((r.private, r.archived, r.can_push, r.description), (false, false, Some(true), None));
    assert_eq!(r.clone_url, format!("{base}/acme/app.git"));
    // By the host's id, as reconcile and reconnecting ask (a move to another owner keeps it).
    assert_eq!(c.repository(&RepoPath("42".into())).await.unwrap().path.as_str(), "acme/app");
    // A renamed repository's old path answers 301 to its new one, followed once.
    assert_eq!(c.repository(&RepoPath("acme/old".into())).await.unwrap().path.as_str(), "acme/app");

    let seen = m.seen();
    assert!(seen.iter().all(|s| s.auth.as_deref() == Some(&*format!("token {TOKEN}"))), "{seen:?}");
    assert_eq!(seen.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), [
        "/api/v1/repos/acme/app",
        "/api/v1/repositories/42",
        "/api/v1/repos/acme/old",
        "/api/v1/repos/acme/app"
    ]);
    // The connection never prints its token.
    assert!(!format!("{c:?}").contains(TOKEN));
    let creds = c.git_credentials(&repo()).await.unwrap().unwrap();
    assert_eq!(creds.password.expose(), TOKEN);
    assert!(!format!("{creds:?}").contains(TOKEN));
    assert!(matches!(c.repository(&RepoPath("just-a-name".into())).await, Err(ForgeError::Invalid(_))));
}

#[tokio::test]
async fn a_redirect_or_pagination_link_to_another_host_is_not_followed() {
    let elsewhere = mock().await;
    elsewhere.on("GET /api/v1/repos/acme/app", 200, repository(42, "acme/app", &elsewhere.base()));
    elsewhere.on("GET /api/v1/user/repos", 200, json!([]));
    let m = mock().await;
    let base = m.base();
    m.on_with("GET /api/v1/repos/acme/app", 301, vec![("location", format!("{}/api/v1/repos/acme/app", elsewhere.base()))], vec![]);
    let foreign_next = format!(r#"<{}/api/v1/user/repos?limit=2&page=2>; rel="next""#, elsewhere.base());
    let two = serde_json::to_vec(&json!([repository(1, "acme/a", &base), repository(2, "acme/b", &base)])).unwrap();
    let one = serde_json::to_vec(&json!([repository(1, "acme/a", &base)])).unwrap();
    m.on_with("GET /api/v1/user/repos", 200, vec![("link", foreign_next.clone())], one);
    m.on_with("GET /api/v1/user/repos", 200, vec![("link", foreign_next)], two);
    let c = client(&m);

    assert!(matches!(c.repository(&repo()).await, Err(ForgeError::Refused { status: 301, .. })));
    // A short page with a foreign `next`: the last page.
    assert_eq!(c.repositories(page(None, 2, None)).await.unwrap().next, None);
    // A full one: the next page is asked of this instance, by number.
    assert_eq!(c.repositories(page(None, 2, None)).await.unwrap().next.as_deref(), Some("2"));
    assert!(elsewhere.seen().is_empty(), "{:?}", elsewhere.seen());
}

#[tokio::test]
async fn the_picker_pages_and_searches_the_repositories_the_token_reaches() {
    let m = mock().await;
    let base = m.base();
    let many: Vec<Value> = (0..150).map(|i| repository(i, &format!("acme/r{i}"), &base)).collect();
    let next = format!(r#"<{base}/api/v1/user/repos?limit=100&page=3>; rel="next",<{base}/api/v1/user/repos?limit=100&page=9>; rel="last""#);
    m.on_with("GET /api/v1/user/repos", 200, vec![("link", next)], serde_json::to_vec(&many).unwrap());
    m.on("GET /api/v1/user", 200, json!({"id": 7, "login": "roll-bot"}));
    m.on_with("GET /api/v1/repos/search", 200, vec![("x-total-count", "1".into())], serde_json::to_vec(&json!({"ok": true, "data": [repository(5, "acme/app", &base)]})).unwrap());
    let c = client(&m);

    // Whatever the host sends, a page holds at most MAX_PAGE.
    let p = c.repositories(page(Some("2"), 500, None)).await.unwrap();
    assert_eq!((p.items.len(), p.next.as_deref()), (MAX_PAGE, Some("3")));
    let s = c.repositories(page(None, 10, Some("app"))).await.unwrap();
    assert_eq!((s.items.len(), s.next), (1, None));
    c.repositories(page(None, 10, Some("app"))).await.unwrap();

    let seen = m.seen();
    assert_eq!(seen[0].query.get("page").map(String::as_str), Some("2"));
    assert_eq!(seen[0].query.get("limit").map(String::as_str), Some("100"));
    // A search is limited to the token's account (asked once), not the whole instance.
    assert_eq!(seen.iter().filter(|s| s.path == "/api/v1/user").count(), 1);
    let search = seen.iter().find(|s| s.path == "/api/v1/repos/search").unwrap();
    assert_eq!(search.query.get("q").map(String::as_str), Some("app"));
    assert_eq!(search.query.get("uid").map(String::as_str), Some("7"));
}

#[tokio::test]
async fn answers_map_to_what_the_caller_does_next() {
    let m = mock().await;
    m.on("GET /api/v1/repos/acme/a401", 401, json!({"message": format!("access token does not exist [sha: {TOKEN}]")}));
    m.on("GET /api/v1/repos/acme/a404", 404, json!({"message": "not found"}));
    m.on_with("GET /api/v1/repos/acme/a429", 429, vec![("retry-after", "30".into())], b"{}".to_vec());
    m.on("GET /api/v1/repos/acme/a422", 422, json!({"message": format!("token {TOKEN} lacks scope write:issue")}));
    m.on("GET /api/v1/repos/acme/a500", 500, json!({"message": "boom"}));
    m.on_with("GET /api/v1/repos/acme/huge", 200, vec![], vec![b' '; MAX_BODY + 1]);
    let c = client(&m);
    let path = |name: &str| RepoPath(format!("acme/{name}"));

    assert!(matches!(c.repository(&path("a401")).await, Err(ForgeError::Unauthorized)));
    assert!(matches!(c.repository(&path("a404")).await, Err(ForgeError::NotFound)));
    assert!(matches!(c.repository(&path("a429")).await, Err(ForgeError::RateLimited { retry_after: Some(d) }) if d == Duration::from_secs(30)));
    match c.repository(&path("a422")).await {
        Err(e @ ForgeError::Refused { status: 422, .. }) => assert!(!e.to_string().contains(TOKEN) && !format!("{e:?}").contains(TOKEN), "{e:?}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(c.repository(&path("a500")).await, Err(e @ ForgeError::Transient(_)) if e.retryable()));
    assert!(matches!(c.repository(&path("huge")).await, Err(ForgeError::Invalid(_))));

    // Nothing listening: a network error, retried.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let gone = Client::new(http(), &format!("http://{addr}"), Secret::new(TOKEN)).unwrap();
    match gone.repository(&repo()).await {
        Err(e @ ForgeError::Transient(_)) => assert!(!e.to_string().contains(TOKEN)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn changes_are_listed_with_forks_and_agit_marked_and_since_reads_each_one() {
    let m = mock().await;
    let base = m.base();
    let fork = repository(9, "mallory/app", &base);
    let mut wip = pull(3, repository(1, "acme/app", &base), "wip", &base);
    wip["title"] = json!("WIP: not yet");
    wip.as_object_mut().unwrap().remove("draft");
    let mut merged = pull(4, repository(1, "acme/app", &base), "done", &base);
    merged["state"] = json!("closed");
    merged["merged"] = json!(true);
    // AGit flow: pushed to refs/for/main/topic by someone who can't push; the head is in the base repository.
    let agit = pull(5, repository(1, "acme/app", &base), "refs/pull/5/head", &base);
    let list = json!([pull(1, repository(1, "acme/app", &base), "feature", &base), pull(2, fork, "fix", &base), null, wip, merged, agit]);
    m.on("GET /api/v1/repos/acme/app/pulls", 200, list);
    // `since`: the issues list names what changed; each is read on its own.
    m.on("GET /api/v1/repos/acme/app/issues", 200, json!([
        {"number": 2, "title": "change 2", "state": "open", "labels": [], "pull_request": {"merged": false}},
        {"number": 8, "title": "gone", "state": "open", "labels": [], "pull_request": {"merged": false}},
    ]));
    m.on("GET /api/v1/repos/acme/app/pulls/2", 200, pull(2, repository(9, "mallory/app", &base), "fix", &base));
    let c = client(&m);

    let all = c.changes(&repo(), None, page(None, 50, None)).await.unwrap();
    assert_eq!(all.next, None);
    let by: HashMap<u64, _> = all.items.into_iter().map(|d| (d.number, d)).collect();
    assert_eq!(by.len(), 5, "the null entry is skipped");
    let own = &by[&1];
    assert_eq!((own.fork.as_deref(), own.head_clone_url.as_deref(), own.head_ref.as_str(), own.state), (None, None, "feature", ChangeState::Open));
    assert_eq!((own.head_sha.clone(), own.base_sha.clone(), own.labels.clone()), ("a".repeat(40), "b".repeat(40), vec!["bug".to_owned()]));
    assert_eq!((own.author.as_deref(), own.body.as_str()), (Some("alice"), ""));
    assert_eq!(by[&2].fork.as_deref(), Some("mallory/app"));
    assert_eq!(by[&2].head_clone_url, Some(format!("{base}/mallory/app.git")));
    assert!(by[&3].draft, "a WIP title is a draft where the field is missing");
    assert_eq!(by[&4].state, ChangeState::Merged);
    assert_eq!((by[&5].fork.as_deref(), by[&5].outside), (None, true), "AGit is outside code, not a fork");

    let since = c.changes(&repo(), Some("2026-12-01T00:00:00Z"), page(None, 50, None)).await.unwrap();
    assert_eq!(since.items.iter().map(|d| d.number).collect::<Vec<_>>(), [2]);
    assert!(matches!(c.changes(&repo(), Some("yesterday"), page(None, 50, None)).await, Err(ForgeError::Invalid(_))));

    let seen = m.seen();
    let q = |i: usize, k: &str| seen[i].query.get(k).cloned();
    assert_eq!((q(0, "state"), q(0, "sort")), (Some("all".into()), Some("leastupdate".into())));
    assert_eq!(seen[1].path, "/api/v1/repos/acme/app/issues");
    assert_eq!((q(1, "type"), q(1, "since")), (Some("pulls".into()), Some("2026-12-01T00:00:00Z".into())));
    assert_eq!(seen.iter().filter(|s| s.path.starts_with("/api/v1/repos/acme/app/pulls/")).count(), 2);
}

#[tokio::test]
async fn issues_leave_out_pull_requests() {
    let m = mock().await;
    m.on("GET /api/v1/repos/acme/app/issues", 200, json!([
        {"number": 1, "title": "Crash", "body": "trace", "state": "closed", "labels": [{"name": "bug"}],
         "user": {"id": 3, "login": "bob"}, "html_url": "https://x/acme/app/issues/1", "updated_at": "2026-12-01T10:00:00Z", "pull_request": null},
        {"number": 2, "title": "a pull request", "state": "open", "labels": null, "pull_request": {"merged": false}},
    ]));
    let c = client(&m);
    let p = c.issues(&repo(), Some("2026-11-30T00:00:00+01:00"), page(None, 10, None)).await.unwrap();
    assert_eq!(p.items.len(), 1);
    let i = &p.items[0];
    assert_eq!((i.external_id.as_str(), i.state, i.author.as_deref(), i.labels.clone()), ("gitea#1", DraftState::Completed, Some("bob"), vec!["bug".to_owned()]));
    assert!(i.outside, "issues don't say whether their author can push");
    let s = &m.seen()[0];
    assert_eq!((s.query.get("type").map(String::as_str), s.query.get("state").map(String::as_str)), (Some("issues"), Some("all")));
    assert_eq!(s.query.get("since").map(String::as_str), Some("2026-11-30T00:00:00+01:00"));
}

/// roll's review: a line comment is a review holding it (a reply joins it on the same lines), the
/// verdict is a review that keeps its text, and resolving has no API.
#[tokio::test]
async fn reviews_are_the_hosts_reviews() {
    let m = mock().await;
    let base = m.base();
    m.on("POST /api/v1/repos/acme/app/pulls/4/reviews", 200, json!({"id": 31}));
    m.on("GET /api/v1/repos/acme/app/pulls/4", 200, pull(4, repository(1, "acme/app", &base), "feature/x", &base));
    m.on("GET /api/v1/user", 200, json!({"id": 3, "login": "roll-bot"}));
    m.on("GET /api/v1/settings/api", 200, json!({"max_response_items": 50}));
    m.on_with("GET /api/v1/repos/acme/app/pulls/4/reviews", 200, vec![("x-total-count", "4".into())], serde_json::to_vec(&json!([
        {"id": 30, "user": {"id": 9, "login": "ada"}, "state": "APPROVED", "dismissed": false, "commit_id": "abc123", "body": ""},
        {"id": 31, "user": {"id": 3, "login": "roll-bot"}, "state": "APPROVED", "dismissed": false},
        {"id": 32, "user": {"id": 9, "login": "ada"}, "state": "COMMENT", "dismissed": false},
        {"id": 33, "user": {"id": 7, "login": "eve"}, "state": "REQUEST_CHANGES", "dismissed": true},
    ])).unwrap());
    m.on("POST /api/v1/repos/acme/app/pulls/4/reviews/31/dismissals", 200, json!({"id": 31}));
    let c = client(&m);
    let at = Position { path: "src/a b.rs".into(), side: Side::New, line: 9, start_line: 9 };
    let thread = c.start_thread(&repo(), 4, "abc123", &at, &B::new().roll("why?")).await.unwrap();
    assert_eq!(c.reply(&repo(), 4, &thread, &B::new().roll("because")).await.unwrap(), "31");
    let placed = c.set_verdict(&repo(), 4, "abc123", Verdict::RequestChanges, &B::new().roll("fix it"), &[]).await.unwrap();
    assert_eq!((placed.kept_body, placed.review.as_deref()), (true, Some("31")), "the review keeps the text, and its id is answered");
    // Taken back: the reviews roll's account was given are dismissed by id (the host has nothing else).
    assert!(!c.set_verdict(&repo(), 4, "abc123", Verdict::Comment, &B::new().roll(""), &["31".into()]).await.unwrap().kept_body);
    // Verdicts given before roll kept the ids: a request for changes as roll takes them all back
    // (the host dismisses the account's older ones as it makes it), then it's dismissed by its id.
    c.set_verdict(&repo(), 4, "abc123", Verdict::Comment, &B::new(), &[]).await.unwrap();
    // Each person's verdict now: a dismissal is read here (the host sends no webhook for it).
    let now: Vec<(String, Verdict)> = c.reviews(&repo(), 4).await.unwrap().into_iter().map(|d| (d.author.unwrap(), d.verdict)).collect();
    assert_eq!(now, [("ada".to_string(), Verdict::Approve), ("roll-bot".into(), Verdict::Approve), ("eve".into(), Verdict::Comment)]);
    assert!(matches!(c.resolve_thread(&repo(), 4, &thread, true).await, Err(ForgeError::Unsupported { .. })));
    // Which product: Forgejo answers its own version route, Gitea's 404s.
    let me = c.whoami().await.unwrap();
    assert_eq!((me.name.as_str(), me.id.as_deref(), me.product.as_deref()), ("roll-bot", Some("3"), Some("gitea")));
    m.on("GET /api/forgejo/v1/version", 200, json!({"version": "11.0.16+gitea-1.22.0"}));
    assert_eq!(client(&m).whoami().await.unwrap().product.as_deref(), Some("forgejo"));
    let reviews: Vec<Value> = m.seen().into_iter().filter(|s| s.method == Method::POST).map(|s| s.body).collect();
    assert_eq!(reviews[0], json!({"event": "COMMENT", "body": "", "commit_id": "abc123", "comments": [{"path": "src/a b.rs", "body": B::new().roll("why?").render(code_forge::HostKind::Gitea), "new_position": 9}]}));
    assert_eq!(reviews[1]["comments"], json!([{"path": "src/a b.rs", "body": B::new().roll("because").render(code_forge::HostKind::Gitea), "new_position": 9}]));
    assert_eq!(reviews[2], json!({"event": "REQUEST_CHANGES", "body": B::new().roll("fix it").render(code_forge::HostKind::Gitea), "commit_id": "abc123"}));
    assert_eq!(reviews[3], json!({"message": "taken back in roll"}), "roll's own approval dismissed");
    assert_eq!(reviews[4], json!({"event": "REQUEST_CHANGES", "body": B::new().roll("roll took back its earlier verdict here.").render(code_forge::HostKind::Gitea), "commit_id": "abc123"}));
    assert_eq!(reviews[5], reviews[3]);
    assert_eq!(reviews.len(), 6, "the list is never read to take a verdict back");
}

/// A pull request with more reviews than roll reads (anyone who can read the repository can add
/// them) is too many to read, never a partial read: the verdicts read are unknown. roll's own
/// approval is taken back all the same, by the id its review was given. An instance that doesn't
/// say how many there are, or how many it serves a page, or a page that can't be read, is an
/// incomplete read.
#[tokio::test]
async fn a_review_read_past_the_cap_is_an_error() {
    let m = mock().await;
    m.on("GET /api/v1/settings/api", 200, json!({"max_response_items": 50}));
    m.on_with("GET /api/v1/repos/acme/app/pulls/4/reviews", 200, vec![("x-total-count", "5000".into())], b"[]".to_vec());
    m.on("POST /api/v1/repos/acme/app/pulls/4/reviews/31/dismissals", 200, json!({"id": 31}));
    // A review deleted on the host since: nothing left to take back, once the pull request
    // answers for this token.
    m.on("POST /api/v1/repos/acme/app/pulls/4/reviews/29/dismissals", 404, json!({"message": "not found"}));
    m.on("GET /api/v1/repos/acme/app/pulls/4", 200, pull(4, repository(1, "acme/app", &m.base()), "feature/x", &m.base()));
    let c = client(&m);
    assert!(matches!(c.reviews(&repo(), 4).await, Err(ForgeError::TooMany(_))));
    c.set_verdict(&repo(), 4, "abc123", Verdict::Comment, &B::new(), &["29".into(), "31".into()]).await.unwrap();
    assert_eq!(m.seen().iter().filter(|s| s.path.ends_with("/reviews")).count(), 1, "the count said no, and the withdrawal never read the list");
    assert_eq!(m.seen().iter().filter(|s| s.path.ends_with("/dismissals")).count(), 2);
    // A 404 where the pull request is gone for this token too is access lost, not a review gone.
    let m = mock().await;
    m.on("POST /api/v1/repos/acme/app/pulls/4/reviews/31/dismissals", 404, json!({"message": "not found"}));
    let lost = client(&m).set_verdict(&repo(), 4, "abc123", Verdict::Comment, &B::new(), &["31".into()]).await;
    assert!(matches!(lost, Err(ForgeError::NotFound)), "{lost:?}");
    let m = mock().await;
    m.on("GET /api/v1/settings/api", 200, json!({"max_response_items": 50}));
    m.on("GET /api/v1/repos/acme/app/pulls/4/reviews", 200, json!([]));
    assert!(matches!(client(&m).reviews(&repo(), 4).await, Err(ForgeError::Incomplete(_))), "no X-Total-Count");
    let m = mock().await;
    m.on("GET /api/v1/settings/api", 200, json!({}));
    assert!(matches!(client(&m).reviews(&repo(), 4).await, Err(ForgeError::Incomplete(_))), "no page size");
    let m = mock().await;
    m.on("GET /api/v1/settings/api", 200, json!({"max_response_items": 50}));
    m.on_with("GET /api/v1/repos/acme/app/pulls/4/reviews", 200, vec![("x-total-count", "1".into())], b"[{\"id\": ".to_vec());
    assert!(matches!(client(&m).reviews(&repo(), 4).await, Err(ForgeError::Incomplete(_))), "a page that isn't JSON");
}

fn review(id: u64, user: u64, state: &str) -> Value {
    json!({"id": id, "user": {"id": user, "login": if user == 3 { "roll-bot".to_string() } else { format!("u{user}") }}, "state": state, "dismissed": false})
}

/// The host with pull request 4's review `rows` ((`created_unix`, review)), `per` a page, and
/// `script`'s changes made while roll reads (see [`Reviews`]).
async fn listing(per: u32, rows: Vec<(u64, Value)>, script: Vec<(usize, Change)>) -> Arc<Mock> {
    let m = mock().await;
    m.on("GET /api/v1/settings/api", 200, json!({"max_response_items": per}));
    *m.reviews.lock().unwrap() = Some(Reviews { rows, script, asked: 0 });
    m
}

/// Each person's verdict in a read, by login.
fn who(read: &[code_forge::ReviewDraft]) -> Vec<String> {
    let mut all: Vec<String> = read.iter().map(|d| d.author.clone().unwrap_or_default()).collect();
    all.sort();
    all
}

/// The page size is the instance's (`[api] MAX_RESPONSE_ITEMS`, read from its settings): a read is
/// the count, every page last first, the count again, twice.
#[tokio::test]
async fn reviews_are_paged_at_the_instances_page_size() {
    let rows = (1..=40).map(|i| (i, review(i, 100 + i, "APPROVED"))).collect();
    let m = listing(30, rows, vec![]).await;
    assert_eq!(client(&m).reviews(&repo(), 4).await.unwrap().len(), 40);
    let pages: Vec<(Option<String>, Option<String>)> = m.seen().into_iter().filter(|s| s.path.ends_with("/reviews")).map(|s| (s.query.get("page").cloned(), s.query.get("limit").cloned())).collect();
    let q = |p: &str, l: &str| (Some(p.to_string()), Some(l.to_string()));
    let read = [q("1", "1"), q("2", "30"), q("1", "30"), q("1", "1")];
    assert_eq!(pages, [read.clone(), read].concat());
}

/// Five approvals and a request for review (u16's), two a page; u16's own review is pending, so
/// on Forgejo it isn't in the list yet. Changes from `script`; then the list is quiet.
fn six() -> Vec<(u64, Value)> {
    let mut rows: Vec<(u64, Value)> = (1..=5).map(|i| (i * 10, review(i, 10 + i, "APPROVED"))).collect();
    rows.push((60, review(6, 16, "REQUEST_REVIEW")));
    rows
}

/// u16 submits their pending review (created before the request for review, so it keeps its place
/// third) after roll read the last page, and the same transaction deletes their request for
/// review: the count stays six. u14's approval crossed into the page roll had already read, and
/// one read alone would have taken five reviews and a deleted request for all of them; the second
/// read differs, so the pair is refused. The next pair, on a quiet list, has all six.
#[tokio::test]
async fn a_review_submitted_mid_read_is_read_by_the_next_pair() {
    let submit: Change = Box::new(|rows| {
        rows.retain(|(_, r)| r["id"] != 6);
        rows.push((25, review(9, 16, "APPROVED")));
    });
    let m = listing(2, six(), vec![(2, submit)]).await;
    let c = client(&m);
    let during = c.reviews(&repo(), 4).await;
    assert!(matches!(&during, Err(ForgeError::Incomplete(e)) if e.contains("two reads in a row differ")), "{during:?}");
    assert_eq!(who(&c.reviews(&repo(), 4).await.unwrap()), ["u11", "u12", "u13", "u14", "u15", "u16"]);
}

/// u16's pending review is submitted first in the list and deleted again before its page is read,
/// with a new request for review balancing the count: the rows above shifted right and back, so
/// one is read twice, and the read is refused. The next pair, on a quiet list, succeeds.
#[tokio::test]
async fn a_review_submitted_then_deleted_mid_read_is_refused() {
    let submit: Change = Box::new(|rows| {
        rows.retain(|(_, r)| r["id"] != 6);
        rows.push((5, review(9, 16, "APPROVED")));
    });
    let delete: Change = Box::new(|rows| {
        rows.retain(|(_, r)| r["id"] != 9);
        rows.push((70, review(7, 17, "REQUEST_REVIEW")));
    });
    let m = listing(2, six(), vec![(2, submit), (3, delete)]).await;
    let c = client(&m);
    let during = c.reviews(&repo(), 4).await;
    assert!(matches!(&during, Err(ForgeError::Incomplete(e)) if e.contains("read twice")), "{during:?}");
    assert_eq!(who(&c.reviews(&repo(), 4).await.unwrap()), ["u11", "u12", "u13", "u14", "u15"]);
}

/// A person is their account's id. Renamed between the pages of a read (both hosts name each row's
/// author as they're called now), the two reads differ; renamed at rest, they're one person whose
/// newest review decides, under the name the read gives.
#[tokio::test]
async fn a_renamed_reviewer_is_one_person() {
    let rows = || -> Vec<(u64, Value)> {
        let mut rows = six();
        rows.push((70, review(7, 11, "REQUEST_CHANGES")));
        rows
    };
    let rename: Change = Box::new(|rows| {
        for (_, r) in rows.iter_mut().filter(|(_, r)| r["user"]["id"] == 11) {
            r["user"]["login"] = json!("u11-new");
        }
    });
    // The second read's first page (the newest reviews) is fetched, then the rename.
    let m = listing(2, rows(), vec![(8, rename)]).await;
    let c = client(&m);
    let during = c.reviews(&repo(), 4).await;
    assert!(matches!(&during, Err(ForgeError::Incomplete(_))), "{during:?}");
    let after = c.reviews(&repo(), 4).await.unwrap();
    let u11: Vec<_> = after.iter().filter(|d| d.author_id.as_deref() == Some("11")).collect();
    assert_eq!(u11.len(), 1, "{after:?}");
    assert_eq!((u11[0].author.as_deref(), u11[0].verdict, u11[0].id.as_str()), (Some("u11-new"), Verdict::RequestChanges, "verdict:11"));
}

#[tokio::test]
async fn comments_issue_states_and_pull_requests_are_written_through_the_api() {
    let m = mock().await;
    let base = m.base();
    m.on("POST /api/v1/repos/acme/app/issues/7/comments", 201, json!({"id": 55, "body": "hi"}));
    m.on("PATCH /api/v1/repos/acme/app/issues/comments/55", 200, json!({"id": 55}));
    m.on("PATCH /api/v1/repos/acme/app/issues/3", 201, json!({"number": 3}));
    m.on("PATCH /api/v1/repos/acme/app/pulls/4", 201, json!({}));
    m.on("PATCH /api/v1/repos/acme/app/pulls/6", 409, json!({"message": "cannot change state of this pull request, it was already merged"}));
    let mut merged = pull(6, repository(1, "acme/app", &base), "x", &base);
    merged["merged"] = json!(true);
    m.on("GET /api/v1/repos/acme/app/pulls/6", 200, merged);
    m.on("POST /api/v1/repos/acme/app/pulls", 201, pull(10, repository(1, "acme/app", &base), "feature/x", &base));
    m.on("POST /api/v1/repos/acme/app/pulls", 409, json!({"message": "pull request already exists for these targets"}));
    m.on("GET /api/v1/repos/acme/app/pulls/main/feature/x", 200, pull(10, repository(1, "acme/app", &base), "feature/x", &base));
    m.on("POST /api/v1/repos/acme/app/statuses/abc123", 201, json!({}));
    let c = client(&m);

    assert_eq!(c.comment(&repo(), Thread::Change(7), &B::new().roll("hi")).await.unwrap(), "55");
    c.edit_comment(&repo(), Thread::Change(7), "55", &B::new().roll("hi again")).await.unwrap();
    c.set_issue_state(&repo(), 3, DraftState::NotPlanned).await.unwrap();
    c.set_issue_state(&repo(), 3, DraftState::Open).await.unwrap();
    c.close_change(&repo(), 4).await.unwrap();
    c.close_change(&repo(), 6).await.unwrap();
    let new = NewChange { title: "Add x".into(), body: B::new().roll("why"), head: "feature/x".into(), base: "main".into(), draft: true };
    assert_eq!(c.open_change(&repo(), &new).await.unwrap().number, 10);
    // Asked again: the one already open.
    assert_eq!(c.open_change(&repo(), &new).await.unwrap().number, 10);
    for state in [CommitState::Pending, CommitState::Success, CommitState::Failure, CommitState::Error] {
        let status = CommitStatus { context: "roll/test".into(), state, description: "d".into(), target_url: Some("https://roll.example/r/1".into()) };
        c.set_status(&repo(), "abc123", &status).await.unwrap();
    }

    let seen = m.seen();
    let body = |method: &str, path: &str| -> Vec<Value> {
        seen.iter().filter(|s| s.method == method && s.path == format!("/api/v1/repos/acme/app/{path}")).map(|s| s.body.clone()).collect()
    };
    assert_eq!(body("POST", "issues/7/comments"), [json!({"body": B::new().roll("hi").render(code_forge::HostKind::Gitea)})]);
    assert_eq!(body("PATCH", "issues/comments/55"), [json!({"body": B::new().roll("hi again").render(code_forge::HostKind::Gitea)})]);
    assert_eq!(body("PATCH", "issues/3"), [json!({"state": "closed"}), json!({"state": "open"})]);
    assert_eq!(body("PATCH", "pulls/4"), [json!({"state": "closed"})]);
    assert_eq!(body("POST", "pulls")[0], json!({"title": "WIP: Add x", "body": B::new().roll("why").render(code_forge::HostKind::Gitea), "head": "feature/x", "base": "main"}));
    let states: Vec<Value> = body("POST", "statuses/abc123").iter().map(|b| b["state"].clone()).collect();
    assert_eq!(states, [json!("pending"), json!("success"), json!("failure"), json!("error")]);
    assert_eq!(body("POST", "statuses/abc123")[0], json!({"context": "roll/test", "state": "pending", "description": "d", "target_url": "https://roll.example/r/1"}));
}

#[tokio::test]
async fn the_hook_is_made_once_updated_in_full_and_removed() {
    let m = mock().await;
    let url = "https://roll.example/v1/code/hosts/gitea/hook/c_1";
    m.on("GET /api/v1/repos/acme/app/hooks", 200, json!([{"id": 3, "type": "slack", "config": {"url": "https://hooks.slack.example/x"}}]));
    m.on("GET /api/v1/repos/acme/app/hooks", 200, json!([{"id": 3, "config": {"url": "https://hooks.slack.example/x"}}, {"id": 9, "type": "gitea", "config": {"url": url, "content_type": "json"}}]));
    m.on("POST /api/v1/repos/acme/app/hooks", 201, json!({"id": 9, "config": {"url": url}}));
    m.on("PATCH /api/v1/repos/acme/app/hooks/9", 200, json!({"id": 9}));
    m.on("DELETE /api/v1/repos/acme/app/hooks/9", 204, json!(null));
    m.on("DELETE /api/v1/repos/acme/app/hooks/10", 404, json!({"message": "not found"}));
    let c = client(&m);
    let spec = HookSpec { url: url.into(), secret: Secret::new("hook-secret") };

    assert_eq!(c.ensure_hook(&repo(), &spec).await.unwrap(), "9");
    assert_eq!(c.ensure_hook(&repo(), &spec).await.unwrap(), "9");
    c.remove_hook(&repo(), "9").await.unwrap();
    c.remove_hook(&repo(), "10").await.unwrap();

    let seen = m.seen();
    let made: Vec<&Seen> = seen.iter().filter(|s| s.method == "POST").collect();
    assert_eq!(made.len(), 1);
    let events = json!(["push", "delete", "pull_request", "pull_request_sync", "pull_request_label", "pull_request_review_approved",
        "pull_request_review_rejected", "pull_request_review_comment", "pull_request_comment", "issues", "issue_label", "issue_comment", "repository"]);
    assert_eq!(made[0].body, json!({
        "type": "gitea", "active": true, "branch_filter": "*", "events": events,
        "config": {"url": url, "content_type": "json", "secret": "hook-secret"},
    }));
    // A PATCH without `events` would drop the hook to push only: the update carries them all.
    let updated = seen.iter().find(|s| s.method == "PATCH").unwrap();
    assert_eq!(updated.path, "/api/v1/repos/acme/app/hooks/9");
    assert_eq!((updated.body["events"].clone(), updated.body["branch_filter"].clone()), (events, json!("*")));
    assert_eq!(updated.body["config"]["secret"], "hook-secret");
}

#[tokio::test]
async fn pushing_is_what_the_collaborator_permission_says() {
    let m = mock().await;
    m.on("GET /api/v1/repos/acme/app/collaborators/wanda/permission", 200, json!({"permission": "write", "role_name": "write"}));
    m.on("GET /api/v1/repos/acme/app/collaborators/oscar/permission", 200, json!({"permission": "owner"}));
    m.on("GET /api/v1/repos/acme/app/collaborators/rita/permission", 200, json!({"permission": "read"}));
    m.on("GET /api/v1/repos/acme/app/collaborators/ghost/permission", 404, json!({"message": "user does not exist"}));
    m.on("GET /api/v1/repos/acme/app/collaborators/other/permission", 403, json!({"message": "Only admins can query all permissions"}));
    m.on("GET /api/v1/repos/acme/app/branches/release/1.x", 200, json!({"name": "release/1.x", "protected": true}));
    let c = client(&m);
    for (who, can) in [("wanda", true), ("oscar", true), ("rita", false), ("ghost", false)] {
        assert_eq!(c.can_push(&repo(), who).await.unwrap(), can, "{who}");
    }
    // A token that doesn't administer the repository can't ask about others: an error, not "no".
    assert!(matches!(c.can_push(&repo(), "other").await, Err(ForgeError::Refused { status: 403, .. })));
    assert_eq!(c.branch_protected(&repo(), "release/1.x").await.unwrap(), Some(true));
}

// ── webhooks ──

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/gitea/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn hex_hmac(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// The headers Gitea sends (`forgejo: false`) or Forgejo sends (both families).
fn delivery(event: &str, body: &[u8], secret: &str, forgejo: bool) -> Vec<(String, String)> {
    let sig = hex_hmac(secret, body);
    let mut h = vec![
        ("X-Gitea-Event".to_owned(), event.to_owned()),
        ("X-Gitea-Delivery".to_owned(), "6d1c1f2a-0000-4000-8000-000000000001".to_owned()),
        ("X-Gitea-Signature".to_owned(), sig.clone()),
        ("X-Hub-Signature-256".to_owned(), format!("sha256={sig}")),
    ];
    if forgejo {
        h.push(("X-Forgejo-Event".to_owned(), event.to_owned()));
        h.push(("X-Forgejo-Delivery".to_owned(), "6d1c1f2a-0000-4000-8000-000000000001".to_owned()));
        h.push(("X-Forgejo-Signature".to_owned(), sig));
    }
    h
}

/// Verify with `secret`, then parse.
fn receive(event: &str, file: &str, forgejo: bool) -> Event {
    let body = fixture(file);
    let h = delivery(event, &body, "hook-secret", forgejo);
    gitea::verify(&Headers(&h), &body, "hook-secret").unwrap();
    gitea::parse(&Headers(&h), &body).unwrap()
}

#[test]
fn deliveries_verify_in_either_header_form_and_never_unsigned() {
    let body = fixture("push_forgejo_docs.json");
    for forgejo in [false, true] {
        let h = delivery("push", &body, "hook-secret", forgejo);
        gitea::verify(&Headers(&h), &body, "hook-secret").unwrap();
        assert_eq!(gitea::delivery_id(&Headers(&h), &body).as_deref(), Some("6d1c1f2a-0000-4000-8000-000000000001"));
        assert_eq!(gitea::parse_all(&Headers(&h), &body).unwrap().len(), 1);
        assert!(gitea::verify(&Headers(&h), &body, "another-secret").is_err());
        let mut tampered = body.clone();
        tampered[10] ^= 1;
        assert!(gitea::verify(&Headers(&h), &tampered, "hook-secret").is_err());
    }
    // GitHub's header alone is enough; a wrong one beside a right one is not.
    let sig = hex_hmac("hook-secret", &body);
    let hub = [("X-Hub-Signature-256".to_owned(), format!("sha256={sig}"))];
    gitea::verify(&Headers(&hub), &body, "hook-secret").unwrap();
    let mixed = [("X-Gitea-Signature".to_owned(), sig.clone()), ("X-Forgejo-Signature".to_owned(), "00".repeat(32))];
    assert!(gitea::verify(&Headers(&mixed), &body, "hook-secret").is_err());
    // Unsigned, a hook with no secret (its headers are empty), SHA-1 only, or no secret here.
    let none: [(String, String); 0] = [];
    assert!(gitea::verify(&Headers(&none), &body, "hook-secret").is_err());
    let empty = [("X-Gitea-Signature".to_owned(), String::new()), ("X-Hub-Signature-256".to_owned(), String::new())];
    assert!(gitea::verify(&Headers(&empty), &body, "hook-secret").is_err());
    let sha1 = [("X-Hub-Signature".to_owned(), "sha1=00".to_owned())];
    assert!(gitea::verify(&Headers(&sha1), &body, "hook-secret").is_err());
    assert!(gitea::verify(&Headers(&[("X-Gitea-Signature".to_owned(), sig)]), &body, "").is_err());
}

#[test]
fn real_deliveries_verify_and_parse_as_sent() {
    for (name, want) in [
        ("gitea_repository_renamed", Event::Repository(RepositoryChange::Renamed { path: "rolladmin/c2".into() })),
        ("forgejo_issues_reopened", Event::Ignored(String::new())),
    ] {
        let body = fixture(&format!("raw/{name}.json"));
        let headers: HashMap<String, String> = serde_json::from_slice(&fixture(&format!("raw/{name}.headers.json"))).unwrap();
        let h: Vec<(String, String)> = headers.into_iter().collect();
        gitea::verify(&Headers(&h), &body, "s3cret").unwrap();
        assert!(gitea::verify(&Headers(&h), &body, "wrong").is_err());
        let event = gitea::parse(&Headers(&h), &body).unwrap();
        match (&event, &want) {
            (Event::Issue(i), Event::Ignored(_)) => assert_eq!((i.number, i.state, i.title.as_str()), (2, DraftState::Open, "an issue")),
            _ => assert_eq!(event, want),
        }
    }
}

#[test]
fn pushes_and_deleted_refs() {
    let Event::Push(p) = receive("push", "push_forgejo_docs.json", true) else { panic!() };
    assert_eq!((p.ref_name.as_str(), p.branch(), p.default_branch, p.forced), ("refs/heads/develop", Some("develop"), false, false));
    assert_eq!((p.before.as_deref(), p.after.as_deref()), (Some("28e1879d029cb852e4844d9c718537df08844e03"), Some("bffeb74224043ba2feb48d137756c8a9331c449a")));
    assert_eq!((p.commits.len(), p.commits[0].message.as_str(), p.commits[0].author_email.as_deref()), (1, "Webhooks Yay!", Some("someone@forgejo.org")));
    assert_eq!(p.sender.as_deref(), Some("forgejo"));

    let Event::Push(created) = receive("push", "push_branch_created_gitea.json", false) else { panic!() };
    assert_eq!((created.before, created.after.as_deref()), (None, Some("01a22c39cc884b96a70d0fba8bb706effe1f0030")));

    let Event::Push(deleted) = receive("delete", "delete_branch.json", true) else { panic!() };
    assert_eq!((deleted.ref_name.as_str(), deleted.after, deleted.sender.as_deref()), ("refs/heads/tmp", None, Some("rolladmin")));
}

#[test]
fn pull_requests_their_syncs_reviews_and_forks() {
    let Event::Change(fork) = receive("pull_request", "pull_request_opened_fork.json", false) else { panic!() };
    assert_eq!((fork.number, fork.fork.as_deref(), fork.head_ref.as_str()), (4, Some("alice/c"), "fix"));
    assert!(fork.head_clone_url.as_deref().is_some_and(|u| u.ends_with("/alice/c.git")));

    let Event::Change(sync) = receive("pull_request", "pull_request_synchronized.json", true) else { panic!() };
    assert_eq!((sync.fork.as_deref(), sync.draft, sync.labels.clone()), (None, true, vec!["bug".to_owned()]));
    assert!(sync.head_sha.starts_with("f0deff937d85"));

    let Event::Change(merged) = receive("pull_request", "pull_request_merged.json", false) else { panic!() };
    assert_eq!(merged.state, ChangeState::Merged);

    // A review's event is its own name; the pull request comes with it, then the reviewer's
    // verdict.
    let Event::Change(approved) = receive("pull_request_approved", "pull_request_approved.json", true) else { panic!() };
    assert_eq!((approved.number, approved.state), (1, ChangeState::Open));
    let body = fixture("pull_request_approved.json");
    let all = gitea::parse_all(&Headers(&delivery("pull_request_approved", &body, "hook-secret", true)), &body).unwrap();
    let Some(Event::Review(r)) = all.get(1) else { panic!("{all:?}") };
    assert_eq!((r.change, r.verdict, r.outside), (1, Verdict::Approve, true));
    assert_eq!(r.id, format!("verdict:{}", r.author_id.clone().unwrap()), "a person is their account's id");
}

#[test]
fn issues_comments_and_the_repository() {
    let Event::Issue(i) = receive("issues", "issues_opened.json", false) else { panic!() };
    assert_eq!((i.number, i.title.as_str(), i.author.as_deref(), i.outside), (3, "by alice", Some("alice"), true));

    let Event::Comment(on_issue) = receive("issue_comment", "issue_comment_on_issue.json", false) else { panic!() };
    assert_eq!((on_issue.id.as_str(), on_issue.on, on_issue.body.as_str()), ("24", Thread::Issue(2), "on issue"));
    let Event::Comment(on_pull) = receive("issue_comment", "issue_comment_on_pull.json", true) else { panic!() };
    assert_eq!((on_pull.on, on_pull.author.as_deref(), on_pull.outside), (Thread::Change(1), Some("rolladmin"), true));

    let mut deleted: Value = serde_json::from_slice(&fixture("issue_comment_on_pull.json")).unwrap();
    deleted["action"] = json!("deleted");
    let body = serde_json::to_vec(&deleted).unwrap();
    let h = delivery("issue_comment", &body, "k", false);
    assert_eq!(gitea::parse(&Headers(&h), &body).unwrap(), Event::Ignored("issue_comment deleted".into()));

    let body = br#"{"action":"deleted","repository":{"id":8,"full_name":"rolladmin/c"}}"#;
    let h = delivery("repository", body, "k", true);
    assert_eq!(gitea::parse(&Headers(&h), body).unwrap(), Event::Repository(RepositoryChange::Deleted));

    for event in ["create", "release", "pull_request_comment_unknown_kind", "status"] {
        let h = delivery(event, b"{}", "k", false);
        assert_eq!(gitea::parse(&Headers(&h), b"{}").unwrap(), Event::Ignored(event.into()));
    }
    let none: [(String, String); 0] = [];
    assert!(gitea::parse(&Headers(&none), b"{}").is_err());
}
