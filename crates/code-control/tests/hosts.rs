//! Repos connected to hosts other than GitHub's App (docs/code/hosts.md): a fake host (a
//! `code_forge::Forge` and its webhooks) whose git side is a second roll code fed real history by
//! the git CLI, so imports, fetches and mirror pushes go over the real smart HTTP protocol; and a
//! plain git remote, through `code_forge`'s own git client.

mod common;

use code_control::hosts::{Connector, Options};
use code_forge::{
    ChangeDraft, ChangeState, CommitStatus, DraftState, Event, Features, Forge, ForgeError, GitCredentials, Headers, HookSpec, HostKind, Login, Page,
    PageRequest, RemoteRepo, RepoPath, Thread, WorkItemDraft,
};
use common::{App, app, app_with, git, write};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const TOKEN: &str = "glpat-good";

/// The host: its merge requests and issues, what roll asked of it, and whether it's down.
#[derive(Default)]
struct Host {
    base: String,
    changes: Mutex<Vec<ChangeDraft>>,
    issues: Mutex<Vec<WorkItemDraft>>,
    calls: Mutex<Vec<String>>,
    hook_secret: Mutex<Option<String>>,
    down: AtomicBool,
    parsed: AtomicUsize,
}

impl Host {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }

    fn up(&self) -> code_forge::Result<()> {
        if self.down.load(Ordering::SeqCst) { Err(ForgeError::Transient("503 from the host".into())) } else { Ok(()) }
    }
}

/// One connection to the host: the token it was given decides whether the host takes it.
struct Conn {
    host: Arc<Host>,
    good: bool,
}

impl Conn {
    fn repo(&self) -> RemoteRepo {
        RemoteRepo {
            id: "42".into(),
            path: RepoPath("acme/app".into()),
            description: None,
            default_branch: Some("main".into()),
            private: true,
            web_url: format!("{}/acme/app", self.host.base),
            clone_url: format!("{}/git/acme/app.git", self.host.base),
            can_push: Some(true),
            archived: false,
        }
    }

    fn allowed(&self) -> code_forge::Result<()> {
        if !self.good {
            return Err(ForgeError::Unauthorized);
        }
        self.host.up()
    }
}

#[async_trait::async_trait]
impl Forge for Conn {
    fn kind(&self) -> HostKind {
        HostKind::GitLab
    }

    fn features(&self) -> Features {
        Features { issues: true, changes: true, hooks: true, statuses: true, listing: true }
    }

    async fn repository(&self, repo: &RepoPath) -> code_forge::Result<RemoteRepo> {
        self.allowed()?;
        match repo.as_str() {
            "acme/app" | "42" => Ok(self.repo()),
            _ => Err(ForgeError::NotFound),
        }
    }

    async fn repositories(&self, _: PageRequest) -> code_forge::Result<Page<RemoteRepo>> {
        self.allowed()?;
        Ok(Page { items: vec![self.repo()], next: None })
    }

    async fn git_credentials(&self, _: &RepoPath) -> code_forge::Result<Option<GitCredentials>> {
        // The remote is an open roll code.
        Ok(None)
    }

    async fn ensure_hook(&self, _: &RepoPath, hook: &HookSpec) -> code_forge::Result<String> {
        *self.host.hook_secret.lock() = Some(hook.secret.expose().to_string());
        self.host.calls.lock().push(format!("hook {}", hook.url));
        Ok("hook-1".into())
    }

    async fn remove_hook(&self, _: &RepoPath, _: &str) -> code_forge::Result<()> {
        Ok(())
    }

    async fn issues(&self, _: &RepoPath, _: Option<&str>, _: PageRequest) -> code_forge::Result<Page<WorkItemDraft>> {
        self.allowed()?;
        Ok(Page { items: self.host.issues.lock().clone(), next: None })
    }

    async fn changes(&self, _: &RepoPath, _: Option<&str>, _: PageRequest) -> code_forge::Result<Page<ChangeDraft>> {
        self.allowed()?;
        Ok(Page { items: self.host.changes.lock().clone(), next: None })
    }

    async fn change(&self, _: &RepoPath, number: u64) -> code_forge::Result<ChangeDraft> {
        self.allowed()?;
        self.host.changes.lock().iter().find(|d| d.number == number).cloned().ok_or(ForgeError::NotFound)
    }

    async fn comment(&self, _: &RepoPath, on: Thread, _: &str) -> code_forge::Result<String> {
        self.allowed()?;
        self.host.calls.lock().push(format!("comment {on:?}"));
        Ok("c1".into())
    }

    async fn set_issue_state(&self, _: &RepoPath, number: u64, state: DraftState) -> code_forge::Result<()> {
        self.allowed()?;
        self.host.calls.lock().push(format!("issue {number} {state:?}"));
        Ok(())
    }

    async fn close_change(&self, _: &RepoPath, number: u64) -> code_forge::Result<()> {
        self.allowed()?;
        self.host.calls.lock().push(format!("close {number}"));
        for d in self.host.changes.lock().iter_mut().filter(|d| d.number == number) {
            d.state = ChangeState::Closed;
        }
        Ok(())
    }

    async fn set_status(&self, _: &RepoPath, sha: &str, s: &CommitStatus) -> code_forge::Result<()> {
        self.allowed()?;
        self.host.calls.lock().push(format!("status {sha} {} {:?}", s.context, s.state));
        Ok(())
    }
}

/// The fake host's wire: deliveries carry the hook's secret in `x-fake-token`, and name the
/// merge request they're about.
struct Wire(Arc<Host>);

impl Connector for Wire {
    fn connect(&self, _: HostKind, _: reqwest::Client, _: &str, login: Option<Login>) -> code_forge::Result<Arc<dyn Forge>> {
        Ok(Arc::new(Conn { host: self.0.clone(), good: login.is_some_and(|l| l.token.expose() == TOKEN) }))
    }

    fn verify(&self, _: HostKind, h: &Headers<'_>, _: &[u8], secret: &str) -> code_forge::Result<()> {
        if h.get("x-fake-token") == Some(secret) { Ok(()) } else { Err(ForgeError::Invalid("bad token".into())) }
    }

    fn parse(&self, _: HostKind, _: &Headers<'_>, body: &[u8]) -> code_forge::Result<Vec<Event>> {
        self.0.parsed.fetch_add(1, Ordering::SeqCst);
        let v: Value = serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(e.to_string()))?;
        let n = v["change"].as_u64().unwrap_or(0);
        let d = self.0.changes.lock().iter().find(|d| d.number == n).cloned();
        Ok(d.map(Event::Change).into_iter().collect())
    }
}

fn mr(number: u64, branch: &str, sha: &str, fork: Option<&str>) -> ChangeDraft {
    ChangeDraft {
        number,
        title: format!("MR {number}: {branch}"),
        body: "please land".into(),
        head_ref: branch.into(),
        head_sha: sha.into(),
        base_ref: "main".into(),
        base_sha: String::new(),
        state: ChangeState::Open,
        draft: false,
        url: Some(format!("https://gitlab.example/acme/app/-/merge_requests/{number}")),
        author: Some("ada".into()),
        fork: fork.map(str::to_string),
        outside: false,
        head_clone_url: None,
        labels: vec![],
    }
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

fn quick() -> Options {
    Options {
        mirror: code_forge::MirrorConfig {
            debounce: Duration::from_millis(100),
            max_delay: Duration::from_millis(400),
            backoff_initial: Duration::from_millis(50),
            backoff_max: Duration::from_secs(1),
        },
        // The tests reconcile when they mean to.
        reconcile_every: Duration::from_secs(3600),
        poll_every: Duration::from_secs(3600),
        ..Default::default()
    }
}

/// History on the remote: `main` (with a merge and a tag), `feature`, and `contrib` (a fork's
/// merge request head, reachable on the host as hosts keep them).
struct Remote {
    app: App,
    base: String,
    tmp: tempfile::TempDir,
    main: String,
    feature: String,
    contrib: String,
}

impl Remote {
    fn work(&self) -> std::path::PathBuf {
        self.tmp.path().join("seed")
    }

    fn git(&self, args: &[&str]) -> String {
        git(self.tmp.path(), &self.work(), args).trim().to_string()
    }
}

async fn remote() -> Remote {
    let app = app(None);
    app.repo("acme", "app").await;
    let base = app.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let (home, w) = (tmp.path().to_path_buf(), tmp.path().join("seed"));
    std::fs::create_dir_all(&w).unwrap();
    let g = |args: &[&str]| git(&home, &w, args).trim().to_string();
    g(&["init", "-q"]);
    write(&w, "README.md", "# app\n");
    g(&["add", "-A"]);
    g(&["commit", "-qm", "initial"]);
    g(&["checkout", "-qb", "side"]);
    write(&w, "side.txt", "side\n");
    g(&["add", "-A"]);
    g(&["commit", "-qm", "side work"]);
    g(&["checkout", "-q", "main"]);
    write(&w, "run.sh", "#!/bin/sh\necho hi\n");
    g(&["add", "-A"]);
    g(&["update-index", "--chmod=+x", "run.sh"]);
    g(&["commit", "-qm", "script"]);
    g(&["merge", "-q", "--no-ff", "side", "-m", "merge side"]);
    g(&["tag", "-a", "v1", "-m", "release 1"]);
    g(&["checkout", "-qb", "feature"]);
    write(&w, "feature.txt", "feature\n");
    g(&["add", "-A"]);
    g(&["commit", "-qm", "add feature"]);
    g(&["checkout", "-qb", "contrib", "main"]);
    write(&w, "contrib.txt", "from a fork\n");
    g(&["add", "-A"]);
    g(&["commit", "-qm", "a fork's change"]);
    g(&["checkout", "-q", "main"]);
    g(&["remote", "add", "origin", &format!("{base}/git/acme/app.git")]);
    g(&["push", "-q", "origin", "main", "feature", "contrib", "v1"]);
    let (main, feature, contrib) = (g(&["rev-parse", "main"]), g(&["rev-parse", "feature"]), g(&["rev-parse", "contrib"]));
    Remote { app, base, tmp, main, feature, contrib }
}

/// roll with the fake host wired in, and `acme/app` connected through a connection made with
/// the owner's token.
struct Setup {
    remote: Remote,
    host: Arc<Host>,
    a: App,
    repo_id: String,
}

async fn connected() -> Setup {
    let remote = remote().await;
    let host = Arc::new(Host { base: remote.base.clone(), ..Default::default() });
    host.changes.lock().extend([mr(5, "feature", &remote.feature, None), mr(6, "patch", &remote.contrib, Some("eve/app"))]);
    host.issues.lock().push(WorkItemDraft {
        external_id: "gitlab#1".into(),
        number: 1,
        title: "Fix the flux capacitor".into(),
        body: "it fluxes".into(),
        labels: vec!["P1".into()],
        state: DraftState::Open,
        url: Some("https://gitlab.example/acme/app/-/issues/1".into()),
        author: Some("ada".into()),
        outside: true,
        updated_at: None,
    });
    let a = app_with(|c| c.review_app_retry_ms = 50);
    a.code.set_host_options(quick());
    a.code.set_host_connector(Arc::new(Wire(host.clone())));
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;

    // A token the host refuses makes nothing; one it takes is kept, never shown.
    let (s, _) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "gitlab", "base_url": remote.base, "token": "nope" })), None).await;
    assert_eq!(s, 422);
    let (s, conn) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "gitlab", "base_url": remote.base, "token": TOKEN, "label": "work" })), None).await;
    assert_eq!(s, 201, "{conn}");
    assert!(!conn.to_string().contains(TOKEN), "{conn}");
    let id = conn["id"].as_str().unwrap().to_string();
    let picker = a.ok("GET", &format!("/v1/code/owners/acme/hosts/{id}/repos"), None).await;
    assert_eq!((picker["repos"][0]["path"].as_str(), picker["repos"][0]["connected_repo"].is_null()), (Some("acme/app"), true));

    let repo = a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "host": { "connection": id, "path": "acme/app" } } }))).await;
    assert_eq!((repo["source"].as_str(), repo["visibility"].as_str()), (Some("gitlab"), Some("private")));
    let repo_id = repo["id"].as_str().unwrap().to_string();
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
    // Open merge requests and issues come in right after the history.
    until("merge requests", || async {
        let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
        changes.as_array().unwrap().iter().filter(|c| !c["origin"].is_null()).count() == 2
    })
    .await;
    until("issues", || async { !a.ok("GET", "/v1/code/repos/acme/app/work", None).await.as_array().unwrap().is_empty() }).await;
    Setup { remote, host, a, repo_id }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connect_imports_byte_exact_and_merge_requests_become_changes() {
    let Setup { remote, host, a, repo_id } = connected().await;
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!(repo["head_git"], remote.main);
    assert_eq!((repo["remote"]["kind"].as_str(), repo["remote"]["path"].as_str(), repo["remote"]["id"].as_str()), (Some("gitlab"), Some("acme/app"), Some("42")));
    // Every commit's id is the host's.
    for sha in remote.git(&["rev-list", "--all"]).lines() {
        let oid = code_store::Oid(code_git::ObjectId::from_hex(sha.as_bytes()).unwrap().0);
        let cs = a.code.store.changeset_of_git(&repo_id, &oid).unwrap().unwrap_or_else(|| panic!("{sha} imported"));
        assert_eq!(a.code.store.derive_git(&repo_id, &cs).unwrap().0.hex(), sha);
    }
    // The open issue is a work item, the merge requests changes; the fork's is untrusted.
    let work = a.ok("GET", "/v1/code/repos/acme/app/work", None).await;
    assert_eq!((work[0]["origin"]["host"].as_str(), work[0]["origin"]["number"].as_u64(), work[0]["priority"].as_i64()), (Some("gitlab"), Some(1), Some(1)));
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let by = |n: u64| changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == n).cloned().unwrap_or_else(|| panic!("MR {n}: {changes}"));
    assert_eq!((by(5)["trusted"].as_bool(), by(5)["branch"].as_str(), by(5)["origin"]["host"].as_str()), (Some(true), Some("feature"), Some("gitlab")));
    assert_eq!((by(6)["trusted"].as_bool(), by(6)["outside"].as_bool()), (Some(false), Some(true)));
    // roll made its webhook on the host, pointing at this repo's route.
    assert!(host.calls().iter().any(|c| c.ends_with(&format!("/v1/code/hosts/hooks/{repo_id}"))), "{:?}", host.calls());
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["hook_id"], "hook-1");
}

async fn deliver(a: &App, repo_id: &str, token: &str, id: &str, body: Value) -> u16 {
    let req = axum::http::Request::post(format!("/v1/code/hosts/hooks/{repo_id}"))
        .header("x-fake-token", token)
        .header("x-gitlab-event-uuid", id)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    a.send(req).await.status().as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_webhook_must_verify_and_counts_once() {
    let Setup { remote, host, a, repo_id } = connected().await;
    let secret = host.hook_secret.lock().clone().expect("roll made its hook");
    host.changes.lock().push(mr(7, "feature-b", &remote.feature, None));
    assert_eq!(deliver(&a, &repo_id, "forged", "d1", json!({ "change": 7 })).await, 401);
    assert_eq!(host.parsed.load(Ordering::SeqCst), 0, "nothing is read before it verifies");
    assert_eq!(deliver(&a, &repo_id, &secret, "d1", json!({ "change": 7 })).await, 200);
    assert_eq!(deliver(&a, &repo_id, &secret, "d1", json!({ "change": 7 })).await, 200);
    assert_eq!(host.parsed.load(Ordering::SeqCst), 1, "one delivery, handled once");
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    assert_eq!(changes.as_array().unwrap().iter().filter(|c| c["origin"]["number"] == 7).count(), 1);

    // The connection goes: the repo stays, disconnected, and its hook stops answering.
    let conns = a.ok("GET", "/v1/code/owners/acme/hosts", None).await;
    assert_eq!(conns["connections"][0]["repos"][0], "acme/app");
    let id = conns["connections"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(a.req("DELETE", &format!("/v1/code/owners/acme/hosts/{id}"), None, None).await.0, 204);
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!((repo["remote"]["connected"].as_bool(), repo["remote"]["mirror"]["state"].as_str()), (Some(false), Some("paused")));
    assert_eq!(deliver(&a, &repo_id, &secret, "d2", json!({ "change": 7 })).await, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_landing_is_mirrored_and_reported_through_an_outage() {
    let Setup { remote, host, a, repo_id: _ } = connected().await;
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 5).unwrap()["id"].as_str().unwrap().to_string();

    // The host is down: roll's check waits for it, retried until it's back.
    host.down.store(true, Ordering::SeqCst);
    a.ok("POST", &format!("/v1/code/changes/{c5}/checks"), Some(json!({ "name": "test", "status": "success", "summary": "42 passed" }))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!host.calls().iter().any(|c| c.starts_with("status")));
    host.down.store(false, Ordering::SeqCst);
    let status = format!("status {} roll/test Success", remote.feature);
    until("the status", || async { host.calls().contains(&status) }).await;

    // Landed in roll: the host's main follows as a fast-forward, and the merge request is
    // commented on and closed, not merged.
    a.ok("POST", &format!("/v1/code/changes/{c5}/land"), None).await;
    let head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    until("the mirror", || async { remote.app.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"] == head }).await;
    until("the close", || async { host.calls().contains(&"close 5".to_string()) }).await;
    assert!(host.calls().contains(&"comment Change(5)".to_string()), "{:?}", host.calls());
    until("the mirror's state", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["mirror"]["state"] == "ok" }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plain_remote_is_imported_and_polled() {
    let remote = remote().await;
    let a = app(None);
    a.code.set_host_options(quick());
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let url = format!("{}/git/acme/app.git", remote.base);
    let repo = a.ok("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "git": { "url": url } } }))).await;
    assert_eq!((repo["source"].as_str(), repo["default_branch"].as_str()), (Some("git"), Some("main")));
    let repo_id = repo["id"].as_str().unwrap().to_string();
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
    let r = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!((r["head_git"].as_str(), r["remote"]["clone_url"].as_str(), r["remote"]["hook_id"].is_null()), (Some(remote.main.as_str()), Some(url.as_str()), true));

    // Someone pushes to the remote; with no webhooks, roll's next look brings it in.
    write(&remote.work(), "later.txt", "later\n");
    remote.git(&["add", "-A"]);
    remote.git(&["commit", "-qm", "pushed on the remote"]);
    remote.git(&["push", "-q", "origin", "main"]);
    let new = remote.git(&["rev-parse", "main"]);
    let done = a.code.host_reconcile_now(&repo_id).await.unwrap();
    assert_eq!(done.branches, 1);
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], new);
}
