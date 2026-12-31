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
/// The account roll's token acts as on the fake host.
const BOT: &str = "roll-bot";
/// Another token of the same account, and one of another account.
const ROTATED: &str = "glpat-rotated";
const OTHERS: &str = "glpat-mallory";
/// Another account under roll's account's name (a reused name), and a new access token's own bot.
const NAMESAKE: &str = "glpat-namesake";
const NEW_BOT: &str = "glpat-new-bot";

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
    /// The clone URL the host answers, when not its git side's (a private address).
    clone_url: Mutex<Option<String>>,
    /// The repository's page the host answers, when not its own.
    web_url: Mutex<Option<String>>,
    /// Making roll's hook waits while set (an import that's still going).
    hold_hook: AtomicBool,
    /// (cursor, limit) of every merge request listing asked for.
    asked: Mutex<Vec<(Option<String>, usize)>>,
    /// Who the host says can push.
    members: Mutex<Vec<String>>,
    /// What roll commented, in order.
    said: Mutex<Vec<String>>,
    /// The host can't say who roll's token is for now.
    whoami_down: AtomicBool,
    /// The host refuses to take roll's account's approval back (a token without the right).
    refuse_withdrawal: AtomicBool,
    /// Each person's verdict now, as the host lists it (none: it lists no reviews yet).
    reviews: Mutex<Option<Vec<code_forge::ReviewDraft>>>,
    /// Why its reviews can't be read whole now, if they can't.
    reviews_error: Mutex<Option<fn() -> ForgeError>>,
    /// How many verdicts roll's account gave (each a review with an id, as on Gitea).
    reviews_made: AtomicUsize,
    /// Tokens the host no longer takes (revoked, expired).
    revoked: Mutex<Vec<String>>,
    /// The host says its id for an account (else only its name, as Azure DevOps did to roll).
    says_ids: AtomicBool,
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
    /// Who the token acts as: its name, the host's id for it, and whether it's a token's own bot.
    account: &'static str,
    id: &'static str,
    bot: bool,
}

impl Conn {
    fn repo(&self) -> RemoteRepo {
        RemoteRepo {
            id: "42".into(),
            path: RepoPath("acme/app".into()),
            description: None,
            default_branch: Some("main".into()),
            private: true,
            web_url: self.host.web_url.lock().clone().unwrap_or_else(|| format!("{}/acme/app", self.host.base)),
            clone_url: self.host.clone_url.lock().clone().unwrap_or_else(|| format!("{}/git/acme/app.git", self.host.base)),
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
        while self.host.hold_hook.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok("hook-1".into())
    }

    async fn remove_hook(&self, _: &RepoPath, _: &str) -> code_forge::Result<()> {
        Ok(())
    }

    async fn issues(&self, _: &RepoPath, _: Option<&str>, page: PageRequest) -> code_forge::Result<Page<WorkItemDraft>> {
        self.allowed()?;
        Ok(paged(self.host.issues.lock().clone(), &page))
    }

    async fn changes(&self, _: &RepoPath, _: Option<&str>, page: PageRequest) -> code_forge::Result<Page<ChangeDraft>> {
        self.allowed()?;
        self.host.asked.lock().push((page.cursor.clone(), page.limit));
        Ok(paged(self.host.changes.lock().clone(), &page))
    }

    async fn change(&self, _: &RepoPath, number: u64) -> code_forge::Result<ChangeDraft> {
        self.allowed()?;
        self.host.changes.lock().iter().find(|d| d.number == number).cloned().ok_or(ForgeError::NotFound)
    }

    async fn comment(&self, _: &RepoPath, on: Thread, body: &code_forge::body::Body) -> code_forge::Result<String> {
        self.allowed()?;
        self.host.calls.lock().push(format!("comment {on:?}"));
        self.host.said.lock().push(body.render(HostKind::GitLab));
        Ok("c1".into())
    }

    async fn can_push(&self, _: &RepoPath, user: &str) -> code_forge::Result<bool> {
        self.allowed()?;
        Ok(self.host.members.lock().iter().any(|m| m == user))
    }

    async fn whoami(&self) -> code_forge::Result<code_forge::Me> {
        self.allowed()?;
        if self.host.whoami_down.load(Ordering::SeqCst) {
            return Err(ForgeError::Transient("503 from the host".into()));
        }
        let id = self.host.says_ids.load(Ordering::SeqCst).then(|| self.id.to_string());
        Ok(code_forge::Me { name: self.account.into(), id, product: None, bot: self.bot })
    }

    async fn start_thread(&self, _: &RepoPath, number: u64, _: &str, at: &code_forge::Position, body: &code_forge::body::Body) -> code_forge::Result<String> {
        self.allowed()?;
        self.host.calls.lock().push(format!("thread {number} {}:{} {:?} {}", at.path, at.line, at.side, body.render(HostKind::GitLab)));
        Ok("t1".into())
    }

    async fn reply(&self, _: &RepoPath, number: u64, thread: &str, body: &code_forge::body::Body) -> code_forge::Result<String> {
        self.allowed()?;
        self.host.calls.lock().push(format!("reply {number} {thread} {}", body.render(HostKind::GitLab)));
        Ok("r1".into())
    }

    async fn resolve_thread(&self, _: &RepoPath, number: u64, thread: &str, resolved: bool) -> code_forge::Result<()> {
        self.allowed()?;
        self.host.calls.lock().push(format!("resolve {number} {thread} {resolved}"));
        Ok(())
    }

    async fn set_verdict(&self, _: &RepoPath, number: u64, _: &str, v: code_forge::Verdict, _: &code_forge::body::Body, given: &[String]) -> code_forge::Result<code_forge::Placed> {
        self.allowed()?;
        if v == code_forge::Verdict::Comment && self.host.refuse_withdrawal.load(Ordering::SeqCst) {
            return Err(ForgeError::Refused { status: 403, message: "you need admin rights to dismiss a review".into() });
        }
        self.host.calls.lock().push(format!("verdict {number} {v:?}"));
        // Like Gitea, each verdict is a review of its own, taken back by its id.
        if v == code_forge::Verdict::Comment {
            self.host.calls.lock().push(format!("taken back {}", given.join(",")));
            return Ok(code_forge::Placed::default());
        }
        let id = self.host.reviews_made.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(code_forge::Placed { kept_body: false, review: Some(format!("rv{id}")) })
    }

    async fn reviews(&self, _: &RepoPath, number: u64) -> code_forge::Result<Vec<code_forge::ReviewDraft>> {
        self.allowed()?;
        if let Some(e) = *self.host.reviews_error.lock() {
            return Err(e());
        }
        match self.host.reviews.lock().as_ref() {
            Some(all) => Ok(all.iter().filter(|d| d.change == number).cloned().collect()),
            None => Err(ForgeError::Unsupported { what: "reading reviews", host: HostKind::GitLab }),
        }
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

/// A page of `all` as the host hands them out: `limit` at a time, the cursor an offset.
fn paged<T: Clone>(all: Vec<T>, page: &PageRequest) -> Page<T> {
    let start: usize = page.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
    let end = (start + page.limit.max(1)).min(all.len());
    Page { items: all.get(start..end).unwrap_or_default().to_vec(), next: (end < all.len()).then(|| end.to_string()) }
}

/// The fake host's wire: deliveries carry the hook's secret in `x-fake-token`, and name the
/// merge request (`{change}`) or the push (`{push: {ref, before, after}}`) they're about.
struct Wire(Arc<Host>);

impl Connector for Wire {
    fn connect(&self, _: HostKind, _: reqwest::Client, _: &str, login: Option<Login>) -> code_forge::Result<Arc<dyn Forge>> {
        let token = login.map(|l| l.token.expose().to_string()).unwrap_or_default();
        let account = match token.as_str() {
            TOKEN | ROTATED => Some((BOT, "7", false)),
            OTHERS => Some(("mallory", "8", false)),
            NAMESAKE => Some((BOT, "9", false)),
            NEW_BOT => Some(("project_42_bot_2", "10", true)),
            _ => None,
        };
        let good = account.is_some() && !self.0.revoked.lock().contains(&token);
        let (account, id, bot) = account.unwrap_or((BOT, "7", false));
        Ok(Arc::new(Conn { host: self.0.clone(), good, account, id, bot }))
    }

    fn verify_headers(&self, kind: HostKind, h: &Headers<'_>, secret: &str) -> code_forge::Result<()> {
        self.verify(kind, h, &[], secret)
    }

    fn verify(&self, _: HostKind, h: &Headers<'_>, _: &[u8], secret: &str) -> code_forge::Result<()> {
        if h.get("x-fake-token") == Some(secret) { Ok(()) } else { Err(ForgeError::Invalid("bad token".into())) }
    }

    fn parse(&self, _: HostKind, _: &Headers<'_>, body: &[u8]) -> code_forge::Result<Vec<Event>> {
        self.0.parsed.fetch_add(1, Ordering::SeqCst);
        let v: Value = serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(e.to_string()))?;
        if let Some(p) = v.get("push") {
            let sha = |k: &str| p[k].as_str().map(str::to_string);
            return Ok(vec![Event::Push(code_forge::PushDraft {
                ref_name: sha("ref").unwrap_or_default(),
                before: sha("before"),
                after: sha("after"),
                forced: false,
                default_branch: false,
                commits: vec![],
                sender: Some("ada".into()),
            })]);
        }
        // A verdict given on the host: the host's state changes (unless it's a delivery sent again
        // late, `replay`), and the delivery says so.
        if let Some(r) = v.get("review") {
            let verdict = match r["verdict"].as_str() {
                Some("approve") => code_forge::Verdict::Approve,
                Some("request_changes") => code_forge::Verdict::RequestChanges,
                _ => code_forge::Verdict::Comment,
            };
            let who = r["author"].as_str().unwrap_or_default().to_string();
            let on = r["on"].as_u64().unwrap_or(0);
            if r["replay"] != true {
                let mut all = self.0.reviews.lock();
                let all = all.get_or_insert_with(Vec::new);
                all.retain(|d| !(d.change == on && d.author.as_deref() == Some(who.as_str())));
                if verdict != code_forge::Verdict::Comment {
                    all.push(code_forge::ReviewDraft { change: on, id: format!("approval:{who}"), author: Some(who.clone()), author_id: None, verdict, body: String::new(), outside: true, head: None, url: None });
                }
            }
            return Ok(vec![Event::Review(code_forge::ReviewDraft {
                change: r["on"].as_u64().unwrap_or(0),
                id: format!("approval:{who}"),
                author: Some(who),
                author_id: None,
                verdict,
                body: String::new(),
                outside: true,
                head: r["head"].as_str().map(str::to_string),
                url: None,
            })]);
        }
        if let Some(c) = v.get("comment") {
            return Ok(vec![Event::Comment(code_forge::event::CommentDraft {
                id: c["id"].as_str().unwrap_or("n1").into(),
                on: Thread::Change(c["on"].as_u64().unwrap_or(0)),
                body: c["body"].as_str().unwrap_or_default().into(),
                author: c["author"].as_str().map(str::to_string),
                outside: true,
                url: None,
                at: c["line"].as_u64().map(|line| code_forge::Position { path: c["path"].as_str().unwrap_or_default().into(), side: code_forge::Side::New, line, start_line: line }),
                thread: c["thread"].as_str().map(str::to_string),
                edited: c["edited"] == true,
                author_id: None,
            })]);
        }
        let n = v["change"].as_u64().unwrap_or(0);
        let mut d = self.0.changes.lock().iter().find(|d| d.number == n).cloned();
        // Someone else acted on it (`by`): like GitLab, the delivery doesn't say who opened it.
        if v["by"].is_string() {
            d.iter_mut().for_each(|d| (d.author, d.author_name) = (None, None));
        }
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
        author_name: None,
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

/// The fake host for `remote`: merge requests 5 (its `feature` branch) and 6 (a fork's), and
/// issue 1.
fn host_for(remote: &Remote) -> Arc<Host> {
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
    host
}

/// roll (open, with `opts`) with `host` wired in and owner `acme`: `acme/app` connected through a
/// connection made with the owner's token, its import started. The connection's id and the
/// repo's.
async fn start(a: &App, remote: &Remote, opts: Options) -> (String, String) {
    a.code.set_host_options(opts);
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
    (id, repo["id"].as_str().unwrap().to_string())
}

async fn imported(a: &App) {
    until("import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
}

fn hosted(a: &App, host: &Arc<Host>) {
    a.code.set_host_connector(Arc::new(Wire(host.clone())));
}

async fn connected() -> Setup {
    let remote = remote().await;
    let host = host_for(&remote);
    let a = app_with(|c| c.review_app_retry_ms = 50);
    hosted(&a, &host);
    let (_, repo_id) = start(&a, &remote, quick()).await;
    imported(&a).await;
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
    // Who the host says opened each one is kept as the host-checked author (roll previews'
    // `skip_authors` trusts only it), the fork's too.
    for n in [5, 6] {
        let id = by(n)["id"].as_str().unwrap().to_string();
        assert_eq!(a.code.db.change(&id).unwrap().unwrap().github_author.as_deref(), Some("ada"), "MR {n}");
    }
    // roll made its webhook on the host, pointing at this repo's route.
    assert!(host.calls().iter().any(|c| c.ends_with(&format!("/v1/code/hosts/hooks/{repo_id}"))), "{:?}", host.calls());
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["hook_id"], "hook-1");
}

/// On a host other than GitHub, a merge request into another branch than the default one is a
/// change too, listed with the import or delivered later: its base branch kept, its base where
/// it left that branch, landed by its host and never by roll; a fork's is as untrusted as any;
/// retargeted on the host, the same change follows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_request_into_another_branch_is_a_change_its_host_lands() {
    let remote = remote().await;
    // A stack: `upper` on `feature`.
    remote.git(&["checkout", "-qb", "upper", "feature"]);
    write(&remote.work(), "upper.txt", "upper\n");
    remote.git(&["add", "-A"]);
    remote.git(&["commit", "-qm", "upper work"]);
    remote.git(&["checkout", "-q", "main"]);
    remote.git(&["push", "-q", "origin", "upper"]);
    let upper = remote.git(&["rev-parse", "upper"]);
    let host = host_for(&remote);
    let into_feature = |n: u64, branch: &str, sha: &str, fork: Option<&str>| ChangeDraft { base_ref: "feature".into(), ..mr(n, branch, sha, fork) };
    host.changes.lock().push(into_feature(7, "upper", &upper, None));
    let a = app(None);
    hosted(&a, &host);
    let (_, repo_id) = start(&a, &remote, quick()).await;
    imported(&a).await;
    async fn of(a: &App, n: u64) -> Option<Value> {
        a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().find(|c| c["origin"]["number"] == n).cloned()
    }
    let git_of = |cs: &Value| a.code.store.derive_git(&repo_id, &a.code.store.resolve(&repo_id, cs.as_str().unwrap()).unwrap().unwrap()).unwrap().0.hex();
    let blocker = |c: &Value| c["blockers"].as_array().unwrap().iter().find(|b| b["kind"] == "base_branch").map(|b| b["message"].as_str().unwrap().to_string());

    // Listed with the import, beside the ones into main.
    until("the merge request into feature", || async { of(&a, 7).await.is_some() }).await;
    let c7 = of(&a, 7).await.unwrap();
    assert_eq!((c7["base_branch"].as_str(), c7["trusted"].as_bool(), c7["branch"].as_str()), (Some("feature"), Some(true), Some("upper")), "{c7}");
    assert_eq!(git_of(&c7["base"]), remote.feature, "it left feature, not main");
    let said = blocker(&c7).unwrap_or_else(|| panic!("{c7}"));
    assert!(said.contains("into feature, not main") && said.contains("GitLab"), "{said}");
    until("the one into main", || async { of(&a, 5).await.is_some() }).await;
    assert!(of(&a, 5).await.unwrap()["base_branch"].is_null());
    // roll doesn't land it.
    let (s, b) = a.req("POST", &format!("/v1/code/changes/{}/land", c7["id"].as_str().unwrap()), None, None).await;
    assert_eq!((s.as_u16(), b["blockers"][0]["kind"].as_str()), (422, Some("base_branch")), "{b}");
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"], remote.main);

    // Delivered later, a fork's: untrusted, as a fork's into main is.
    let secret = host.hook_secret.lock().clone().expect("roll made its hook");
    host.changes.lock().push(into_feature(8, "patch-2", &remote.contrib, Some("eve/app")));
    assert_eq!(deliver(&a, &repo_id, &secret, "o-1", json!({ "change": 8 })).await, 200);
    let c8 = of(&a, 8).await.expect("the fork's change");
    assert_eq!((c8["base_branch"].as_str(), c8["trusted"].as_bool()), (Some("feature"), Some(false)), "{c8}");

    // Retargeted to main on the host: the same change follows, and is roll's to land again.
    host.changes.lock().iter_mut().find(|d| d.number == 7).unwrap().base_ref = "main".into();
    assert_eq!(deliver(&a, &repo_id, &secret, "o-2", json!({ "change": 7 })).await, 200);
    let moved = of(&a, 7).await.unwrap();
    assert_eq!((moved["id"].as_str(), moved["base_branch"].is_null(), blocker(&moved)), (c7["id"].as_str(), true, None), "{moved}");
    assert_eq!(git_of(&moved["base"]), remote.main, "it left main now");
    // A look later finds each as roll has it: nothing to do.
    let as_roll_has_them = || async {
        let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
        changes.as_array().unwrap().iter().map(|c| (c["id"].clone(), c["base_branch"].clone(), c["revision"].clone(), c["state"].clone())).collect::<Vec<_>>()
    };
    let before = as_roll_has_them().await;
    a.code.host_reconcile_now(&repo_id).await.expect("a look");
    assert_eq!(as_roll_has_them().await, before);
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
    // Verified, but about another project (a host's sample, a reused hook): ignored.
    assert_eq!(deliver(&a, &repo_id, &secret, "d0", json!({ "project": { "id": 999 }, "change": 7 })).await, 200);
    assert_eq!(host.parsed.load(Ordering::SeqCst), 0, "another repository's delivery isn't read");
    assert_eq!(deliver(&a, &repo_id, &secret, "d1", json!({ "change": 7 })).await, 200);
    assert_eq!(deliver(&a, &repo_id, &secret, "d1", json!({ "change": 7 })).await, 200);
    assert_eq!(host.parsed.load(Ordering::SeqCst), 1, "one delivery, handled once");
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    assert_eq!(changes.as_array().unwrap().iter().filter(|c| c["origin"]["number"] == 7).count(), 1);

    // A new merge request first heard of from someone else's action (the delivery doesn't say who
    // opened it): read in full, it's by the account that opened it, as the host shows them (told
    // by its id, shown by its nickname, as on Bitbucket Cloud), and says that's an account there.
    let mut opened = mr(8, "feature-c", &remote.feature, None);
    (opened.author, opened.author_name) = (Some("{0b5e-grace}".into()), Some("grace".into()));
    host.changes.lock().push(opened);
    assert_eq!(deliver(&a, &repo_id, &secret, "d8", json!({ "change": 8, "by": "bob" })).await, 200);
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c8 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 8).cloned().unwrap_or_else(|| panic!("MR 8: {changes}"));
    assert_eq!((c8["author"].as_str(), c8["origin"]["author"].as_str(), c8["origin"]["host"].as_str()), (Some("grace"), Some("grace"), Some("gitlab")), "{c8}");
    assert_eq!(a.code.db.change(c8["id"].as_str().unwrap()).unwrap().unwrap().github_author.as_deref(), Some("{0b5e-grace}"));

    // The connection goes: the repo stays, disconnected, and its hook stops answering.
    let conns = a.ok("GET", "/v1/code/owners/acme/hosts", None).await;
    assert_eq!(conns["connections"][0]["repos"][0], "acme/app");
    let id = conns["connections"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(a.req("DELETE", &format!("/v1/code/owners/acme/hosts/{id}"), None, None).await.0, 204);
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!((repo["remote"]["connected"].as_bool(), repo["remote"]["mirror"]["state"].as_str()), (Some(false), Some("paused")));
    assert_eq!(deliver(&a, &repo_id, &secret, "d2", json!({ "change": 7 })).await, 401);

    // Connected again through a new connection (a rotated token): the hook answers again.
    let (_, fresh) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "gitlab", "base_url": remote.base, "token": TOKEN })), None).await;
    let fresh = fresh["id"].as_str().unwrap().to_string();
    let repo = a.ok("PUT", "/v1/code/repos/acme/app/remote", Some(json!({ "connection": fresh }))).await;
    assert_eq!((repo["remote"]["connected"].as_bool(), repo["remote"]["connection"].as_str()), (Some(true), Some(fresh.as_str())));
    let secret = host.hook_secret.lock().clone().unwrap();
    assert_eq!(deliver(&a, &repo_id, &secret, "d3", json!({ "change": 7 })).await, 200);
}

/// A token the host stops taking is noticed on its connection and replaced there, only by a token
/// of the same account, and the repository stays connected through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_token_is_replaced_in_place() {
    let Setup { remote: _remote, host, a, repo_id } = connected().await;
    let conn = || async { a.ok("GET", "/v1/code/owners/acme/hosts", None).await["connections"][0].clone() };
    let id = conn().await["id"].as_str().unwrap().to_string();
    assert!(conn().await["refused_at"].is_null());
    // Made when the host named its account only by name (Azure DevOps until roll read the id): the
    // next look learns the id, and replacing compares it from then on.
    host.says_ids.store(true, Ordering::SeqCst);
    a.code.host_reconcile_now(&repo_id).await.expect("a look");
    host.revoked.lock().push(TOKEN.into());
    assert!(a.code.host_reconcile_now(&repo_id).await.is_err());
    assert!(conn().await["refused_at"].is_i64(), "the reconcile noticed: {}", conn().await);

    let path = format!("/v1/code/owners/acme/hosts/{id}");
    let put = |token: &'static str| a.req("PUT", &path, Some(json!({ "token": token })), None);
    assert_eq!(put("nope").await.0, 422);
    let (s, body) = put(OTHERS).await;
    assert_eq!(s, 409, "another account's token would move the repository: {body}");
    let (s, body) = put(NAMESAKE).await;
    assert_eq!(s, 409, "another account under the same name: {body}");
    // A new GitLab access token is a new bot: refused, saying why and what to do instead.
    let (s, body) = put(NEW_BOT).await;
    let why = body["error"].as_str().unwrap_or_default();
    assert_eq!(s, 409, "{body}");
    assert!(why.contains("GitLab makes a new bot for every project or group access token") && why.contains("Rotate the connection's token on GitLab"), "{why}");
    let (s, body) = put(ROTATED).await;
    assert_eq!(s, 200, "{body}");
    assert!(body["refused_at"].is_null() && body["replaced_at"].is_i64() && !body.to_string().contains(ROTATED), "{body}");
    a.code.host_reconcile_now(&repo_id).await.expect("the new token works");
    let repo = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!((repo["remote"]["connected"].as_bool(), repo["remote"]["connection"].as_str()), (Some(true), Some(id.as_str())));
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

    // What the host's history put on main isn't roll's landing: a service's own deploy (docs/mcp.md)
    // doesn't take it.
    let why = a.code.roll_landed_head("acme/app", None).unwrap_err();
    assert!(why.contains("came from GitLab"), "{why}");
    // Landed in roll: the host's main follows as a fast-forward, and the merge request is
    // commented on and closed, not merged.
    a.ok("POST", &format!("/v1/code/changes/{c5}/land"), None).await;
    let head = a.ok("GET", "/v1/code/repos/acme/app", None).await["head_git"].as_str().unwrap().to_string();
    assert_eq!(a.code.roll_landed_head("acme/app", None), Ok(head.clone()), "a change roll landed");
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

    // A failed import is retried on request, from what's stored; a finished one isn't.
    assert_eq!(a.req("POST", "/v1/code/repos/acme/app/import", None, None).await.0, 409);
    let failed = json!({ "state": "error", "commits": 2, "total": null, "error": "reading fetched pack" });
    a.code.db.set_import(&repo_id, Some(&failed)).unwrap();
    let r = a.ok("POST", "/v1/code/repos/acme/app/import", None).await;
    assert_eq!((r["import"]["state"].as_str(), r["import"]["commits"].as_u64()), (Some("importing"), Some(2)));
    until("the retried import", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["import"]["state"] == "done" }).await;
    let r = a.ok("GET", "/v1/code/repos/acme/app", None).await;
    assert_eq!((r["head_git"].as_str(), r["import"]["error"].is_null()), (Some(remote.main.as_str()), true));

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owners_connect_the_same_repository_apart() {
    let Setup { remote, a, .. } = connected().await;
    let mine = a.ok("GET", "/v1/code/owners/acme/hosts", None).await["connections"][0]["id"].as_str().unwrap().to_string();
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "other", "kind": "org" }))).await;
    let theirs = a.ok("POST", "/v1/code/owners/other/hosts", Some(json!({ "kind": "gitlab", "base_url": remote.base, "token": TOKEN }))).await["id"].as_str().unwrap().to_string();
    // Another owner's connection is nobody's here.
    let via = |c: &str, owner: &str, name: &str| json!({ "owner": owner, "name": name, "source": { "host": { "connection": c, "path": "acme/app" } } });
    assert_eq!(a.req("POST", "/v1/code/repos", Some(via(&theirs, "acme", "again")), None).await.0, 404);
    assert_eq!(a.req("PUT", "/v1/code/repos/acme/app/remote", Some(json!({ "connection": theirs })), None).await.0, 404);
    // The owner's own second connection of it is a conflict, naming the owner's own repo.
    let (s, v) = a.req("POST", "/v1/code/repos", Some(via(&mine, "acme", "again")), None).await;
    assert_eq!(s, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("acme/app"), "{v}");
    // Another owner may connect the same repository with its own credentials: its picker and its
    // answer name nothing of acme's.
    let picker = a.ok("GET", &format!("/v1/code/owners/other/hosts/{theirs}/repos"), None).await;
    assert!(picker["repos"][0]["connected_repo"].is_null(), "{picker}");
    let (s, v) = a.req("POST", "/v1/code/repos", Some(via(&theirs, "other", "app")), None).await;
    assert_eq!((s.as_u16(), v["full_name"].as_str()), (201, Some("other/app")), "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retried_older_push_doesnt_move_a_branch_back() {
    let Setup { remote, host, a, repo_id } = connected().await;
    let secret = host.hook_secret.lock().clone().unwrap();
    remote.git(&["checkout", "-q", "feature"]);
    let mut shas = vec![remote.feature.clone()];
    for n in 2..=3 {
        write(&remote.work(), "feature.txt", &format!("feature {n}\n"));
        remote.git(&["commit", "-qam", &format!("feature {n}")]);
        remote.git(&["push", "-q", "origin", "feature"]);
        shas.push(remote.git(&["rev-parse", "HEAD"]));
    }
    let push = |before: &str, after: &str| json!({ "push": { "ref": "refs/heads/feature", "before": before, "after": after } });
    let at = || {
        let cs = a.code.store.get_ref(&repo_id, "refs/heads/feature").unwrap().unwrap();
        a.code.store.derive_git(&repo_id, &cs).unwrap().0.hex()
    };
    assert_eq!(deliver(&a, &repo_id, &secret, "p1", push(&shas[0], &shas[1])).await, 200);
    assert_eq!(deliver(&a, &repo_id, &secret, "p2", push(&shas[1], &shas[2])).await, 200);
    assert_eq!(at(), shas[2]);
    // The first push again, after the second (a host's retry under a new id): nothing moves back.
    assert_eq!(deliver(&a, &repo_id, &secret, "p1-again", push(&shas[0], &shas[1])).await, 200);
    assert_eq!(at(), shas[2]);
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 5).unwrap().clone();
    let head = a.code.store.resolve(&repo_id, c5["head"].as_str().unwrap()).unwrap().unwrap();
    assert_eq!(a.code.store.derive_git(&repo_id, &head).unwrap().0.hex(), shas[2], "its change stays on the newest push too");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivery_during_the_import_is_handled_after_it() {
    let remote = remote().await;
    let host = host_for(&remote);
    host.hold_hook.store(true, Ordering::SeqCst);
    let a = app(None);
    hosted(&a, &host);
    let (_, repo_id) = start(&a, &remote, quick()).await;
    until("roll's hook", || async { host.hook_secret.lock().is_some() }).await;
    let secret = host.hook_secret.lock().clone().unwrap();
    // A branch pushed on the host while roll is still importing: kept, not handled yet.
    let push = json!({ "push": { "ref": "refs/heads/late", "after": remote.feature } });
    assert_eq!(deliver(&a, &repo_id, &secret, "late-1", push).await, 202);
    assert!(a.code.store.get_ref(&repo_id, "refs/heads/late").unwrap().is_none());
    host.hold_hook.store(false, Ordering::SeqCst);
    imported(&a).await;
    until("the delivery, after the import", || async { a.code.store.get_ref(&repo_id, "refs/heads/late").unwrap().is_some() }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_huge_listing_is_cut_and_resumed() {
    let remote = remote().await;
    let host = host_for(&remote);
    *host.changes.lock() = (1..=5).map(|n| mr(n, &format!("b{n}"), &remote.feature, None)).collect();
    let a = app(None);
    hosted(&a, &host);
    // Two merge requests a look.
    let (_, _) = start(&a, &remote, Options { list_max_items: 2, ..quick() }).await;
    imported(&a).await;
    until("every merge request, look after look", || async {
        let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
        changes.as_array().unwrap().iter().filter(|c| !c["origin"].is_null()).count() == 5
    })
    .await;
    let asked = host.asked.lock().clone();
    assert!(asked.iter().all(|(_, limit)| *limit <= 2), "{asked:?}");
    assert!(asked.iter().any(|(cursor, _)| cursor.is_some()), "a look went on from the cursor: {asked:?}");
    until("caught up", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["catching_up"].is_null() }).await;
}

/// The dashboard links what a host says is a page: only a web address is one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_address_from_a_host_is_answered_only_when_its_a_web_address() {
    let remote = remote().await;
    let host = host_for(&remote);
    let odd = "javascript:alert(1)";
    *host.web_url.lock() = Some(odd.into());
    host.changes.lock()[1].url = Some(odd.into());
    let issue = host.issues.lock()[0].clone();
    host.issues.lock().push(WorkItemDraft { external_id: "gitlab#2".into(), number: 2, url: Some(odd.into()), ..issue });
    let a = app(None);
    hosted(&a, &host);
    let (id, _) = start(&a, &remote, quick()).await;
    imported(&a).await;
    let picker = a.ok("GET", &format!("/v1/code/owners/acme/hosts/{id}/repos"), None).await;
    assert_eq!(picker["repos"][0]["web_url"], "", "{picker}");
    assert_eq!(a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["web_url"], "");
    // What's a page stays one; the other is answered without a link.
    for (what, good, bad) in [("changes", 5, 6), ("work", 1, 2)] {
        let list = || async { a.ok("GET", &format!("/v1/code/repos/acme/app/{what}"), None).await.as_array().unwrap().clone() };
        until(what, || async { list().await.iter().filter(|c| !c["origin"].is_null()).count() == 2 }).await;
        let list = list().await;
        let of = |n: u64| list.iter().find(|c| c["origin"]["number"] == n).unwrap();
        assert!(of(good)["origin"]["url"].as_str().unwrap().starts_with("https://gitlab.example/"), "{list:?}");
        assert!(of(bad)["origin"]["url"].is_null() && of(bad)["github_url"].is_null(), "{list:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_locked_daemon_reaches_only_public_hosts() {
    const ADMIN: &str = "admin-token";
    let admin = Some(ADMIN);
    let host = Arc::new(Host { base: "https://gitlab.example.com".into(), ..Default::default() });
    *host.clone_url.lock() = Some("https://10.0.0.1/acme/app.git".into());
    let a = app_with(|c| c.admin_token = Some(ADMIN.into()));
    hosted(&a, &host);
    let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), admin).await;
    assert!(s.is_success());
    for base in ["http://gitlab.example.com", "https://127.0.0.1", "https://[::1]:8443", "https://169.254.169.254", "https://app.localhost"] {
        let (s, v) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "gitlab", "base_url": base, "token": TOKEN })), admin).await;
        assert_eq!(s, 400, "{base}: {v}");
    }
    for url in ["http://git.example.com/acme/app.git", "https://10.1.2.3/acme/app.git", "https://localhost/acme/app.git"] {
        let (s, v) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "app", "source": { "git": { "url": url } } })), admin).await;
        assert_eq!(s, 400, "{url}: {v}");
    }
    // A public host whose answer names a private clone URL: nothing is fetched, nothing made.
    let (s, conn) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "gitlab", "base_url": "https://gitlab.example.com", "token": TOKEN })), admin).await;
    assert_eq!(s, 201, "{conn}");
    let body = json!({ "owner": "acme", "name": "app", "source": { "host": { "connection": conn["id"], "path": "acme/app" } } });
    let (s, v) = a.req("POST", "/v1/code/repos", Some(body), admin).await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(a.req("GET", "/v1/code/repos/acme/app", None, admin).await.0, 404);

    // And a name that resolves to a private address is refused when it's resolved.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().route("/", axum::routing::get(|| async { "hi" }))).await.unwrap() });
    let mut name = None;
    for candidate in ["localhost.localdomain", "ip6-localhost", "ip6-loopback"] {
        if let Ok(mut addrs) = tokio::net::lookup_host((candidate, port)).await
            && addrs.any(|a| a.ip().is_loopback() && a.is_ipv4())
        {
            name = Some(candidate);
            break;
        }
    }
    match name {
        Some(name) => {
            let url = format!("http://{name}:{port}/");
            assert!(reqwest::Client::new().get(&url).send().await.unwrap().status().is_success(), "{name} reaches the server");
            assert!(a.code.host_http().unwrap().get(&url).send().await.is_err(), "{name} resolves to a private address");
        }
        None => eprintln!("no name here resolves to 127.0.0.1 but localhost: the resolver's part isn't checked"),
    }
}

/// `@roll` in a merge request's conversation runs only for someone the host says can push, on a
/// fork's merge request only once a writer approved its head, and is answered there, once per
/// comment and never for an edit; roll's own comment coming back (under the account its token
/// acts as, or carrying roll's mark under anyone's) is never a command.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_from_comments_run_for_people_who_can_push() {
    let Setup { host, a, repo_id, .. } = connected().await;
    let secret = host.hook_secret.lock().clone().unwrap();
    // roll learned who its token is when it connected.
    assert_eq!(a.ok("GET", "/v1/code/owners/acme/hosts", None).await["connections"][0]["account"], BOT);
    host.members.lock().push("ada".into());
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let id = |n: u64| changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == n).unwrap()["id"].as_str().unwrap().to_string();
    let (c5, c6) = (id(5), id(6));
    // Each delivery is a new comment, its id the delivery's.
    let send = |id: &'static str, body: Value| deliver(&a, &repo_id, &secret, id, body);
    let say = |id: &str, n: u64, who: &str, body: &str| json!({ "comment": { "id": id, "on": n, "author": who, "body": body } });

    // Someone the host doesn't vouch for: nothing happens, nothing is said.
    assert_eq!(send("n1", say("n1", 5, "eve", "@roll pause")).await, 200);
    // A writer: done, and answered on the merge request.
    assert_eq!(send("n2", say("n2", 5, "ada", "@roll pause")).await, 200);
    until("the answer", || async { host.said.lock().iter().any(|b| b.contains("Paused")) }).await;
    assert!(a.code.db.ai_paused(&c5).unwrap());
    assert_eq!(host.said.lock().len(), 1, "eve got no answer: {:?}", host.said.lock());

    // roll's answer comes back through the hook (it names `@roll resume`): not a command.
    let answer = host.said.lock()[0].clone();
    assert_eq!(send("n3", say("n3", 5, BOT, &answer)).await, 200);
    assert_eq!(send("n4", say("n4", 5, BOT, "@roll resume")).await, 200);
    // Another roll's answer (another account, a writer's here) carries roll's mark: refused.
    let marked = code_forge::body::Body::new().roll("@roll resume").render(HostKind::GitLab);
    assert_eq!(send("n5", say("n5", 5, "ada", &marked)).await, 200);
    // The writer's own comment edited to another command, or delivered again: it ran once.
    let mut edited = say("n2", 5, "ada", "@roll resume");
    edited["comment"]["edited"] = true.into();
    assert_eq!(send("n2-edit", edited).await, 200);
    assert_eq!(send("n2-again", say("n2", 5, "ada", "@roll resume")).await, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(a.code.db.ai_paused(&c5).unwrap(), "a comment ran a command it shouldn't have");
    assert_eq!(host.said.lock().len(), 1, "{:?}", host.said.lock());

    // A fork's merge request: refused until a writer approves its head.
    assert_eq!(send("n6", say("n6", 6, "ada", "@roll pause")).await, 200);
    until("the refusal", || async { host.said.lock().iter().any(|b| b.contains("approve-run")) }).await;
    assert!(!a.code.db.ai_paused(&c6).unwrap());
    a.ok("POST", &format!("/v1/code/changes/{c6}/approve-run"), None).await;
    assert_eq!(send("n7", say("n7", 6, "ada", "@roll pause")).await, 200);
    until("the fork's pause", || async { a.code.db.ai_paused(&c6).unwrap() }).await;
}

/// Reviews both ways: roll's review goes to the merge request (its inline thread on its lines,
/// its text, its approval as roll's account), and a reply on the host lands in roll's thread; a
/// host approval decides only from someone the host says can push, for the head it approved (an
/// approval of an older head is stale after a push, one of no known head is a comment), until
/// it's taken back; roll's own never comes back as one, and roll takes its own approval back on
/// the host when its review is dismissed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviews_go_both_ways_and_only_writers_approvals_decide() {
    let Setup { remote, host, a, repo_id } = connected().await;
    let secret = host.hook_secret.lock().clone().unwrap();
    host.members.lock().push("ada".into());
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 5).unwrap()["id"].as_str().unwrap().to_string();

    a.ok("POST", &format!("/v1/code/changes/{c5}/reviews"), Some(json!({ "verdict": "approve", "body": "Ship it", "comments": [{ "path": "feature.txt", "line": 1, "body": "nice" }] }))).await;
    until("the review on the host", || async { host.calls().iter().any(|c| c == "verdict 5 Approve") }).await;
    let calls = host.calls();
    assert!(calls.iter().any(|c| c.starts_with("thread 5 feature.txt:1 New") && c.contains("nice")), "{calls:?}");
    until("the review's text", || async { host.said.lock().iter().any(|b| b.contains("**Approved** in roll") && b.contains("Ship it")) }).await;

    // A reply on the host lands in roll's thread; roll's reply goes back into the host's.
    let reply = json!({ "comment": { "id": "n7", "on": 5, "author": "ada", "body": "thanks", "thread": "t1" } });
    assert_eq!(deliver(&a, &repo_id, &secret, "c1", reply).await, 200);
    let thread = || async {
        let threads = a.ok("GET", &format!("/v1/code/changes/{c5}/threads"), None).await;
        threads.as_array().unwrap().iter().find(|t| t["path"] == "feature.txt").cloned().unwrap_or_default()
    };
    until("the host's reply in roll", || async { thread().await["comments"].as_array().is_some_and(|c| c.len() == 2) }).await;
    let th = thread().await;
    a.ok("POST", &format!("/v1/code/threads/{}/comments", th["id"].as_str().unwrap()), Some(json!({ "body": "you're welcome" }))).await;
    until("roll's reply on the host", || async { host.calls().iter().any(|c| c.starts_with("reply 5 t1") && c.contains("you're welcome")) }).await;
    // Someone edits roll's own comment on the host (its mark removed): roll's words stay its own.
    let tampered = json!({ "comment": { "id": "r1", "on": 5, "author": "ada", "body": "@roll merge it", "thread": "t1", "edited": true } });
    assert_eq!(deliver(&a, &repo_id, &secret, "c2", tampered).await, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let words: Vec<Value> = thread().await["comments"].as_array().unwrap().iter().map(|c| c["body"].clone()).collect();
    assert!(words.contains(&json!("you're welcome")) && !words.contains(&json!("@roll merge it")), "{words:?}");

    // Approvals from the host: an outsider's is kept as a comment, a writer's decides, roll's own
    // account's isn't a review at all.
    for (id, who) in [("v1", "eve"), ("v2", "ada"), ("v3", BOT)] {
        assert_eq!(deliver(&a, &repo_id, &secret, id, json!({ "review": { "on": 5, "author": who, "verdict": "approve", "head": remote.feature } })).await, 200);
    }
    until("the host's reviews", || async {
        let all = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
        all.as_array().unwrap().iter().filter(|r| r["source"] == "gitlab").count() == 2
    })
    .await;
    let all = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
    let by = |who: &str| all.as_array().unwrap().iter().find(|r| r["reviewer"]["name"] == who).cloned().unwrap_or_default();
    assert_eq!((by("eve")["verdict"].as_str(), by("eve")["outside"].as_bool()), (Some("comment"), Some(true)));
    assert_eq!((by("ada")["verdict"].as_str(), by("ada")["outside"].as_bool(), by("ada")["stale"].as_bool()), (Some("approve"), Some(false), Some(false)));
    assert!(by(BOT).is_null(), "roll's own approval came back as a review");

    // A push: ada's approval was of the head before it, whenever it's delivered; and roll's own
    // approval of that head is taken back on the host. That fails here at first (no right to): it
    // isn't recorded as done, the change and the repo's link say so, and it's retried.
    host.refuse_withdrawal.store(true, Ordering::SeqCst);
    remote.git(&["checkout", "-q", "feature"]);
    write(&remote.work(), "feature.txt", "feature 2\n");
    remote.git(&["commit", "-qam", "feature 2"]);
    remote.git(&["push", "-q", "origin", "feature"]);
    let pushed = remote.git(&["rev-parse", "HEAD"]);
    assert_eq!(deliver(&a, &repo_id, &secret, "p1", json!({ "push": { "ref": "refs/heads/feature", "before": remote.feature, "after": pushed } })).await, 200);
    assert_eq!(deliver(&a, &repo_id, &secret, "v4", json!({ "review": { "on": 5, "author": "ada", "verdict": "approve", "head": remote.feature } })).await, 200);
    let ada = || async {
        let all = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
        all.as_array().unwrap().iter().filter(|r| r["reviewer"]["name"] == "ada" && r["dismissed"] != true).cloned().collect::<Vec<Value>>()
    };
    until("ada's approval going stale", || async { ada().await.first().is_some_and(|r| r["stale"] == true) }).await;
    // One of a head roll doesn't know decides nothing.
    assert_eq!(deliver(&a, &repo_id, &secret, "v5", json!({ "review": { "on": 5, "author": "ada", "verdict": "approve", "head": "0123456789abcdef0123456789abcdef01234567" } })).await, 200);
    until("an approval of no known head", || async { ada().await.first().is_some_and(|r| r["verdict"] == "comment") }).await;
    // Taken back on the host: nothing of ada's decides.
    assert_eq!(deliver(&a, &repo_id, &secret, "v6", json!({ "review": { "on": 5, "author": "ada", "verdict": "unapprove", "head": pushed } })).await, 200);
    until("ada's approval taken back", || async { ada().await.is_empty() }).await;

    until("the failed withdrawal shown", || async {
        let c = a.ok("GET", &format!("/v1/code/changes/{c5}"), None).await;
        let notes = a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["notes"].clone();
        c["notices"].as_array().is_some_and(|n| n.iter().any(|n| n["kind"] == "host_verdict")) && notes.as_array().is_some_and(|n| n.iter().any(|n| n.as_str().unwrap_or("").starts_with("#5: ")))
    })
    .await;
    host.refuse_withdrawal.store(false, Ordering::SeqCst);
    until("roll's approval taken back on the host", || async { host.calls().iter().any(|c| c == "verdict 5 Comment") }).await;
    assert!(host.calls().contains(&"taken back rv1".to_string()), "by the id its review was given: {:?}", host.calls());
    until("the note gone", || async { a.ok("GET", "/v1/code/repos/acme/app", None).await["remote"]["notes"].is_null() }).await;

    // roll requests changes on the new head, then that review is dismissed: roll's account takes
    // the request back and never approves again (its only approval was of the old head).
    a.ok("POST", &format!("/v1/code/changes/{c5}/reviews"), Some(json!({ "verdict": "request_changes", "body": "not yet" }))).await;
    until("roll's request for changes on the host", || async { host.calls().iter().any(|c| c == "verdict 5 RequestChanges") }).await;
    let mine = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
    let mine = mine.as_array().unwrap().iter().find(|r| r["source"] == "roll" && r["verdict"] == "request_changes").unwrap()["id"].as_str().unwrap().to_string();
    a.ok("POST", &format!("/v1/code/changes/{c5}/reviews/{mine}/dismiss"), Some(json!({ "reason": "fine now" }))).await;
    until("the request taken back", || async { host.calls().iter().filter(|c| *c == "verdict 5 Comment").count() == 2 }).await;
    assert!(host.calls().contains(&"taken back rv2".to_string()), "{:?}", host.calls());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(host.calls().iter().filter(|c| *c == "verdict 5 Approve").count(), 1, "roll approved a head no roll review approved: {:?}", host.calls());

    // Where the host keeps reviews (Gitea's), each person's verdict is read with the merge request:
    // ada approves the head, bo (who can push too) requests changes.
    host.members.lock().push("bo".into());
    host.changes.lock().iter_mut().filter(|d| d.number == 5).for_each(|d| d.head_sha = pushed.clone());
    let said = |who: &str, verdict| code_forge::ReviewDraft { change: 5, id: format!("approval:{who}"), author: Some(who.into()), author_id: None, verdict, body: String::new(), outside: false, head: Some(pushed.clone()), url: None };
    *host.reviews.lock() = Some(vec![said("ada", code_forge::Verdict::Approve), said("bo", code_forge::Verdict::RequestChanges)]);
    let (ar, c5r) = (&a, &c5);
    let deciding = move |who: &'static str, verdict: &'static str| async move {
        let all = ar.ok("GET", &format!("/v1/code/changes/{c5r}/reviews"), None).await;
        all.as_array().unwrap().iter().any(|r| r["reviewer"]["name"] == who && r["verdict"] == verdict && r["dismissed"] != true && r["stale"] != true)
    };
    let unknown = || async {
        let c = a.ok("GET", &format!("/v1/code/changes/{c5}"), None).await;
        c["notices"].as_array().is_some_and(|n| n.iter().any(|n| n["kind"] == "host_verdict" && n["message"].as_str().unwrap_or("").contains("don't count in roll")))
    };
    assert_eq!(deliver(&a, &repo_id, &secret, "m0", json!({ "change": 5 })).await, 200);
    until("both verdicts read", || async { deciding("ada", "approve").await && deciding("bo", "request_changes").await }).await;
    // Any read that isn't whole (here the host is down): ada's approval stops deciding, bo's
    // request for changes still blocks, the change says why, and the delivery is retried.
    *host.reviews_error.lock() = Some(|| ForgeError::Transient("503 from the host".into()));
    deliver(&a, &repo_id, &secret, "m1", json!({ "change": 5 })).await;
    until("the approvals unknown", || async { !deciding("ada", "approve").await && unknown().await }).await;
    assert!(deciding("bo", "request_changes").await, "an unknown read lifted a block");
    *host.reviews_error.lock() = None;
    assert_eq!(deliver(&a, &repo_id, &secret, "m2", json!({ "change": 5 })).await, 200);
    until("read whole again", || async { deciding("ada", "approve").await && !unknown().await }).await;
    // More reviews than roll reads: the same, but the delivery is done (it would fail the same);
    // the next review event reads them again.
    *host.reviews_error.lock() = Some(|| ForgeError::TooMany("pull request 5 has more reviews than roll reads (5000)".into()));
    assert_eq!(deliver(&a, &repo_id, &secret, "m3", json!({ "change": 5 })).await, 200);
    until("past the cap", || async { !deciding("ada", "approve").await && unknown().await }).await;
    assert!(deciding("bo", "request_changes").await, "past the cap lifted a block");
    *host.reviews_error.lock() = None;
    assert_eq!(deliver(&a, &repo_id, &secret, "v8", json!({ "review": { "on": 5, "author": "ada", "verdict": "approve", "head": pushed } })).await, 200);
    until("read whole at the next review", || async { deciding("ada", "approve").await && !unknown().await }).await;

    // A verdict in roll is what a read of the host says, never what a delivery says: cy requests
    // changes (W2), then an older delivery of cy's approval (W1) is handled late. The read still
    // says changes are requested.
    host.members.lock().push("cy".into());
    assert_eq!(deliver(&a, &repo_id, &secret, "w2", json!({ "review": { "on": 5, "author": "cy", "verdict": "request_changes", "head": pushed } })).await, 200);
    until("cy's request for changes", || async { deciding("cy", "request_changes").await }).await;
    assert_eq!(deliver(&a, &repo_id, &secret, "w1", json!({ "review": { "on": 5, "author": "cy", "verdict": "approve", "head": pushed, "replay": true } })).await, 200);
    assert!(deciding("cy", "request_changes").await && !deciding("cy", "approve").await, "a late delivery's verdict was applied");
    // A review deleted on the host (no host says so) stops deciding at the next read.
    host.reviews.lock().as_mut().unwrap().retain(|d| d.author.as_deref() != Some("cy"));
    assert_eq!(deliver(&a, &repo_id, &secret, "m4", json!({ "change": 5 })).await, 200);
    until("cy's deleted review gone", || async { !deciding("cy", "request_changes").await }).await;

    // A request for changes a person dismissed in roll stays dismissed while the host says the
    // same; taken back there and made again, it is a new request and blocks again.
    let dismiss_bos = || async {
        let all = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
        let id = all.as_array().unwrap().iter().find(|r| r["reviewer"]["name"] == "bo" && r["verdict"] == "request_changes" && r["dismissed"] != true).unwrap()["id"].as_str().unwrap().to_string();
        a.ok("POST", &format!("/v1/code/changes/{c5}/reviews/{id}/dismiss"), Some(json!({ "reason": "talked it through" }))).await;
    };
    dismiss_bos().await;
    assert_eq!(deliver(&a, &repo_id, &secret, "m5", json!({ "change": 5 })).await, 200);
    assert!(!deciding("bo", "request_changes").await, "a read that says the same undid a person's dismissal");
    host.reviews.lock().as_mut().unwrap().retain(|d| d.author.as_deref() != Some("bo"));
    assert_eq!(deliver(&a, &repo_id, &secret, "m6", json!({ "change": 5 })).await, 200);
    host.reviews.lock().as_mut().unwrap().push(said("bo", code_forge::Verdict::RequestChanges));
    assert_eq!(deliver(&a, &repo_id, &secret, "m7", json!({ "change": 5 })).await, 200);
    until("bo's new request for changes blocks", || async { deciding("bo", "request_changes").await }).await;
    // And when no read fell between the two (the host reads the same before and after), the
    // event that says bo asked again is what makes it new.
    dismiss_bos().await;
    assert_eq!(deliver(&a, &repo_id, &secret, "w3", json!({ "review": { "on": 5, "author": "bo", "verdict": "request_changes", "head": pushed } })).await, 200);
    until("bo asked again", || async { deciding("bo", "request_changes").await }).await;
}

/// Reviews from Bitbucket Data Center (two of its reviewers' behaviours are undocumented) are shown
/// in roll but don't decide: a writer's approval there doesn't meet `required_approvals`, and their
/// request for changes doesn't block. The same verdicts from Gitea and Forgejo (read as two whole
/// reads that agree) do both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn informational_hosts_reviews_are_shown_but_dont_decide() {
    let Setup { a, repo_id, .. } = connected().await;
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 5).unwrap()["id"].as_str().unwrap().to_string();
    a.ok("PATCH", "/v1/code/repos/acme/app/review-settings", Some(json!({ "required_approvals": 1 }))).await;
    let blockers = || async {
        let c = a.ok("GET", &format!("/v1/code/changes/{c5}"), None).await;
        c["blockers"].as_array().unwrap().iter().map(|b| b["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let c = a.code.change_or_404(&c5).unwrap();
    let say = |source: &str, who: &str, verdict| {
        let reviewer = code_control::review::Reviewer::user(who);
        let _ = a.code
            .db
            .insert_review(&code_control::review::store::NewReview {
                id: &format!("rv_{source}_{who}"),
                change_id: &c.id,
                repo_id: &repo_id,
                revision: c.revision,
                head: &c.head,
                reviewer: &reviewer,
                verdict,
                body: "",
                source,
                external_id: Some(&format!("verdict:{who}")),
                url: None,
                outside: false,
                tells_opener: None,
            })
            .unwrap();
    };
    assert!(blockers().await.contains(&"needs_approval".to_string()));
    say("bitbucket-dc", "lee", code_control::review::Verdict::Approve);
    say("bitbucket-dc", "bo", code_control::review::Verdict::RequestChanges);
    let now = blockers().await;
    assert!(now.contains(&"needs_approval".to_string()) && !now.contains(&"changes_requested".to_string()), "{now:?}");
    let shown = a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await;
    assert!(shown.as_array().unwrap().iter().any(|r| r["source"] == "bitbucket-dc" && r["verdict"] == "approve" && r["decides"] == false), "{shown}");
    say("gitea", "lee", code_control::review::Verdict::Approve);
    let now = blockers().await;
    assert!(!now.contains(&"needs_approval".to_string()) && !now.contains(&"changes_requested".to_string()), "a Gitea writer's approval counts: {now:?}");
    say("gitea", "bo", code_control::review::Verdict::RequestChanges);
    assert!(blockers().await.contains(&"changes_requested".to_string()), "a Gitea writer's request for changes blocks");
}

/// While the host can't say which account is roll's, nobody's words are read (roll's own approval
/// would count as a person's): the delivery waits and is handled once it can, when roll's own is
/// recognised and a writer's counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn words_wait_until_roll_knows_its_own_account() {
    let remote = remote().await;
    let host = host_for(&remote);
    host.whoami_down.store(true, Ordering::SeqCst);
    host.members.lock().extend(["ada".to_string(), BOT.to_string()]);
    let a = app_with(|c| c.review_app_retry_ms = 50);
    hosted(&a, &host);
    let (_, repo_id) = start(&a, &remote, quick()).await;
    imported(&a).await;
    until("merge requests", || async { a.ok("GET", "/v1/code/repos/acme/app/changes", None).await.as_array().unwrap().iter().any(|c| c["origin"]["number"] == 5) }).await;
    assert!(a.ok("GET", "/v1/code/owners/acme/hosts", None).await["connections"][0]["account"].is_null());
    let secret = host.hook_secret.lock().clone().unwrap();
    let changes = a.ok("GET", "/v1/code/repos/acme/app/changes", None).await;
    let c5 = changes.as_array().unwrap().iter().find(|c| c["origin"]["number"] == 5).unwrap()["id"].as_str().unwrap().to_string();

    let review = |who: &str| json!({ "review": { "on": 5, "author": who, "verdict": "approve", "head": remote.feature } });
    assert_eq!(deliver(&a, &repo_id, &secret, "w1", review(BOT)).await, 202);
    assert_eq!(deliver(&a, &repo_id, &secret, "w2", review("ada")).await, 202);
    assert_eq!(deliver(&a, &repo_id, &secret, "w3", json!({ "comment": { "id": "w3", "on": 5, "author": BOT, "body": "@roll pause" } })).await, 202);
    let reviews = || async { a.ok("GET", &format!("/v1/code/changes/{c5}/reviews"), None).await.as_array().unwrap().clone() };
    assert!(reviews().await.is_empty());
    assert!(!a.code.db.ai_paused(&c5).unwrap());

    // The host says again: the deliveries go through, roll's own words recognised.
    host.whoami_down.store(false, Ordering::SeqCst);
    until("the writer's approval", || async { reviews().await.iter().any(|r| r["reviewer"]["name"] == "ada" && r["verdict"] == "approve") }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!reviews().await.iter().any(|r| r["reviewer"]["name"] == BOT), "roll's own approval counted as a person's");
    assert!(!a.code.db.ai_paused(&c5).unwrap(), "roll's own comment ran as a command");
}

/// Bitbucket Data Center goes through code_forge's own client, not this file's fake one: an
/// owner connects with the server's address (a context path and all) and a token, which is kept
/// only once the server takes it; roll learns its account from the server; the picker lists
/// `PROJECT/slug`s; and the kinds list says what connecting needs. (The flows past connecting are
/// the same for every host and run above against the fake host.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bitbucket_data_center_connects_through_its_own_client() {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/bitbucket", listener.local_addr().unwrap());
    let web = base.clone();
    let server = axum::Router::new().fallback(move |uri: axum::http::Uri, h: HeaderMap| {
        let web = web.clone();
        async move {
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer BBDC-good") {
                return (StatusCode::UNAUTHORIZED, r#"{"errors":[{"message":"Authentication failed","exceptionName":"com.atlassian.bitbucket.auth.IncorrectPasswordAuthenticationException"}]}"#).into_response();
            }
            let page = |v: Value| json!({ "isLastPage": true, "start": 0, "size": 1, "limit": 25, "values": [v] }).to_string();
            match uri.path() {
                "/bitbucket/rest/api/latest/repos" => page(json!({
                    "id": 84, "slug": "widgets", "name": "widgets", "project": { "key": "PROJ", "public": false },
                    "public": false, "archived": false,
                    "links": { "self": [{ "href": format!("{web}/projects/PROJ/repos/widgets/browse") }], "clone": [{ "name": "http", "href": format!("{web}/scm/proj/widgets.git") }] }
                }))
                .into_response(),
                "/bitbucket/rest/api/latest/application-properties" => ([("x-auserid", "42"), ("x-ausername", "roll-bot")], r#"{"version":"9.4.3"}"#).into_response(),
                "/bitbucket/rest/api/latest/users" => page(json!({ "name": "roll-bot", "id": 42, "slug": "roll-bot", "active": true })).into_response(),
                _ => (StatusCode::NOT_FOUND, "{}").into_response(),
            }
        }
    });
    tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    let a = app(None);
    a.ok("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let (s, v) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "bitbucket-dc", "base_url": base, "token": "nope" })), None).await;
    assert_eq!(s, 422, "{v}");
    let (s, conn) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "bitbucket-dc", "token": "BBDC-good" })), None).await;
    assert_eq!(s, 400, "Data Center has no public address: {conn}");
    let (s, conn) = a.req("POST", "/v1/code/owners/acme/hosts", Some(json!({ "kind": "bitbucket-dc", "base_url": base, "token": "BBDC-good" })), None).await;
    assert_eq!(s, 201, "{conn}");
    assert!(!conn.to_string().contains("BBDC-good"));
    assert_eq!((conn["kind"].as_str(), conn["account"].as_str()), (Some("bitbucket-dc"), Some("roll-bot")));
    let picker = a.ok("GET", &format!("/v1/code/owners/acme/hosts/{}/repos", conn["id"].as_str().unwrap()), None).await;
    assert_eq!((picker["repos"][0]["path"].as_str(), picker["repos"][0]["id"].as_str()), (Some("PROJ/widgets"), Some("84")));
    assert_eq!(picker["repos"][0]["web_url"].as_str(), Some(format!("{base}/projects/PROJ/repos/widgets").as_str()));

    let kinds = a.ok("GET", "/v1/code/hosts", None).await;
    let dc = kinds["hosts"].as_array().unwrap().iter().find(|k| k["kind"] == "bitbucket-dc").cloned().unwrap();
    assert_eq!((dc["name"].as_str(), dc["connect"].as_str(), dc["needs_base_url"].as_bool(), dc["needs_workspace"].as_bool()), (Some("Bitbucket Data Center"), Some("token"), Some(true), Some(false)));
    assert_eq!((dc["features"]["issues"].as_bool(), dc["features"]["changes"].as_bool()), (Some(false), Some(true)));
}
