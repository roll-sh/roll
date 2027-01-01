//! More of git against roll code: force pushes can't rewrite main, tags, branch lifecycles
//! (delete closes, a new push after landing opens a new change), merge commits, atomic pushes,
//! shallow and partial clones served from changesets, incremental fetches, and git auth for
//! other owners and anonymous pushers.

mod common;

use common::{App, app, git, git_raw, write};
use serde_json::json;
use std::path::{Path, PathBuf};

struct Repo {
    a: App,
    url: String,
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

/// acme/web with one pushed commit, and a clone of it at `home/w`.
async fn setup() -> Repo {
    let a = app(None);
    a.repo("acme", "web").await;
    let base = a.serve().await;
    let url = format!("{base}/git/acme/web.git");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_path_buf();
    git(&home, &home, &["clone", "-q", &url, "w"]);
    let w = home.join("w");
    write(&w, "README.md", "# web\n");
    write(&w, "notes.txt", &(0..20).map(|i| format!("line {i}\n")).collect::<String>());
    git(&home, &w, &["add", "-A"]);
    git(&home, &w, &["commit", "-qm", "initial"]);
    git(&home, &w, &["push", "-q", "origin", "main"]);
    Repo { a, url, _tmp: tmp, home }
}

impl Repo {
    fn w(&self) -> PathBuf {
        self.home.join("w")
    }
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        git(&self.home, dir, args)
    }
    fn commit(&self, dir: &Path, path: &str, content: &str, msg: &str) -> String {
        write(dir, path, content);
        self.git(dir, &["add", "-A"]);
        self.git(dir, &["commit", "-qm", msg]);
        self.git(dir, &["rev-parse", "HEAD"]).trim().to_string()
    }
    async fn blob(&self, path: &str) -> String {
        String::from_utf8(self.a.raw("GET", &format!("/v1/code/repos/acme/web/blob/main/{path}"), None, None).await.1).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn force_push_to_main_lands_instead_of_rewriting() {
    let r = setup().await;
    let w = r.w();
    r.git(&r.home, &["clone", "-q", &r.url, "stale"]);
    let stale = r.home.join("stale");
    r.commit(&w, "a.txt", "a\n", "a");
    r.git(&w, &["push", "-q", "origin", "main"]);
    // The stale clone force-pushes a disjoint commit: main keeps a.txt and gains b.txt.
    r.commit(&stale, "b.txt", "b\n", "b");
    let out = git_raw(&r.home, &stale, &["push", "--force", "origin", "main"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(r.blob("a.txt").await, "a\n", "a force push never drops landed work");
    assert_eq!(r.blob("b.txt").await, "b\n");
    let log = r.a.ok("GET", "/v1/code/repos/acme/web/log", None).await;
    let msgs: Vec<&str> = log["items"].as_array().unwrap().iter().map(|i| i["message"].as_str().unwrap().trim()).collect();
    assert_eq!(msgs, ["b", "a", "initial"]);
}

/// A push sends what's new, also if the default branch has gone on since its clone was made and nothing names what that has any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_from_an_older_main_sends_only_its_own() {
    let r = setup().await;
    let w = r.w();
    let old = r.home.join("old");
    (0..5).for_each(|i| drop(r.commit(&w, &format!("{i}.txt"), "x\n", "before")));
    r.git(&w, &["push", "-q", "origin", "main"]);
    r.git(&r.home, &["clone", "-q", &r.url, "old"]);
    (5..8).for_each(|i| drop(r.commit(&w, &format!("{i}.txt"), "x\n", "after")));
    r.git(&w, &["push", "-q", "origin", "main"]);
    r.commit(&old, "own.txt", "own\n", "own");
    let out = git_raw(&r.home, &old, &["push", "--progress", "origin", "main:refs/heads/own"]);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success() && said.contains("Total 3 "), "a commit, its folder and its file: {said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tags_branches_and_merge_commits() {
    let r = setup().await;
    let w = r.w();

    // Tags: lightweight and annotated, listed by the API and cloned by git, then deleted.
    r.git(&w, &["tag", "v1"]);
    r.git(&w, &["tag", "-a", "v1.1", "-m", "release 1.1"]);
    r.git(&w, &["push", "-q", "origin", "v1", "v1.1"]);
    let refs = r.a.ok("GET", "/v1/code/repos/acme/web/refs", None).await;
    let names: Vec<&str> = refs.as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"main"), "{names:?}");
    assert!(names.iter().any(|n| n.ends_with("v1")) && names.iter().any(|n| n.ends_with("v1.1")), "{names:?}");
    let tree = r.a.ok("GET", "/v1/code/repos/acme/web/tree/v1.1", None).await;
    assert!(tree["entries"].as_array().unwrap().iter().any(|e| e["name"] == "README.md"), "a tag is a revision");
    r.git(&r.home, &["clone", "-q", &r.url, "tagged"]);
    let tags = r.git(&r.home.join("tagged"), &["tag", "-l"]);
    assert_eq!(tags.lines().collect::<Vec<_>>(), ["v1", "v1.1"]);
    assert_eq!(r.git(&r.home.join("tagged"), &["cat-file", "-t", "v1.1"]).trim(), "tag", "annotated tags keep their tag object");
    r.git(&w, &["push", "-q", "origin", ":refs/tags/v1"]);
    let refs = r.a.ok("GET", "/v1/code/repos/acme/web/refs", None).await;
    assert!(!refs.as_array().unwrap().iter().any(|x| x["name"].as_str().unwrap().ends_with("/v1") || x["name"] == "v1"), "{refs}");

    // A branch: push opens a change, deleting the branch closes it.
    r.git(&w, &["checkout", "-qb", "topic"]);
    r.commit(&w, "topic.txt", "t\n", "Topic work");
    r.git(&w, &["push", "-q", "origin", "topic"]);
    let c = r.a.ok("GET", "/v1/code/repos/acme/web/changes?state=open", None).await[0].clone();
    assert_eq!(c["branch"], "topic");
    r.git(&w, &["push", "-q", "origin", ":topic"]);
    let c = r.a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["state"], "closed");
    // Its branch gone, it isn't reopened (it'd have no branch to follow).
    let reopen = format!("/v1/code/changes/{}/reopen", c["id"].as_str().unwrap());
    let (s, v) = r.a.req("POST", &reopen, None, None).await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("is gone"), "{v}");

    // Push the branch again: a new change. Land it, push more: another new change.
    r.git(&w, &["push", "-q", "origin", "topic"]);
    let open = r.a.ok("GET", "/v1/code/repos/acme/web/changes?state=open", None).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    let second = open[0]["id"].as_str().unwrap().to_string();
    assert_ne!(second, c["id"].as_str().unwrap());
    // Nor while another change has the branch's pushes.
    let (s, v) = r.a.req("POST", &reopen, None, None).await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("is open for topic"), "{v}");
    r.a.ok("POST", &format!("/v1/code/changes/{second}/land"), None).await;
    r.commit(&w, "topic.txt", "t2\n", "More topic work");
    r.git(&w, &["push", "-q", "origin", "topic"]);
    let open = r.a.ok("GET", "/v1/code/repos/acme/web/changes?state=open", None).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    assert_ne!(open[0]["id"], second, "a landed change isn't revised; the branch gets a new one");
    assert_eq!(open[0]["title"], "More topic work");

    // A merge commit pushed to main fast-forwards, parents intact.
    r.git(&w, &["checkout", "-q", "main"]);
    r.git(&w, &["pull", "-q", "--no-rebase", "origin", "main"]);
    r.git(&w, &["checkout", "-qb", "side"]);
    r.commit(&w, "side.txt", "s\n", "side");
    r.git(&w, &["checkout", "-q", "main"]);
    r.commit(&w, "main.txt", "m\n", "main work");
    r.git(&w, &["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
    let merge = r.git(&w, &["rev-parse", "HEAD"]).trim().to_string();
    r.git(&w, &["push", "-q", "origin", "main"]);
    let repo = r.a.ok("GET", "/v1/code/repos/acme/web", None).await;
    assert_eq!(repo["head_git"], merge);
    let head = r.a.ok("GET", &format!("/v1/code/repos/acme/web/changesets/{merge}"), None).await;
    assert_eq!(head["parents"].as_array().unwrap().len(), 2);
    assert_eq!(r.blob("side.txt").await, "s\n");

    // Pushing something that isn't a branch, tag or refs/land is refused.
    let out = git_raw(&r.home, &w, &["push", "origin", "HEAD:refs/notes/x"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("only branches, tags"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn atomic_push_with_a_conflict_applies_nothing_else() {
    let r = setup().await;
    let w = r.w();
    r.git(&r.home, &["clone", "-q", &r.url, "stale"]);
    let stale = r.home.join("stale");
    // Main moves on through the API, changing line 1.
    let notes = r.blob("notes.txt").await;
    r.a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "api", "files": { "notes.txt": { "content": notes.replace("line 1\n", "line one\n") } } }))).await;
    // The stale clone changes line 1 too and pushes it with a new branch, atomically.
    r.commit(&stale, "notes.txt", &notes.replace("line 1\n", "line uno\n"), "conflicting");
    let out = git_raw(&r.home, &stale, &["push", "--atomic", "origin", "HEAD:refs/land/main", "HEAD:refs/heads/extra"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("notes.txt"), "{err}");
    let _ = w;
    // refs/land can't be prechecked for conflicts (that's the land itself), so the branch may or
    // may not exist; main must not have the conflicting edit.
    assert!(r.blob("notes.txt").await.contains("line one\n"));
    assert!(!r.blob("notes.txt").await.contains("line uno\n"));
    // An atomic push with an invalid ref fails as a whole before anything applies.
    let out = git_raw(&r.home, &stale, &["push", "--atomic", "origin", "HEAD:refs/heads/ok-branch", "HEAD:refs/weird/x"]);
    assert!(!out.status.success());
    let refs = r.a.ok("GET", "/v1/code/repos/acme/web/refs", None).await;
    assert!(!refs.as_array().unwrap().iter().any(|x| x["name"] == "ok-branch"), "{refs}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shallow_partial_and_incremental_fetches() {
    let r = setup().await;
    let w = r.w();
    for i in 0..5 {
        r.commit(&w, &format!("f{i}.txt"), &format!("{i}\n"), &format!("c{i}"));
    }
    r.git(&w, &["push", "-q", "origin", "main"]);
    let head = r.git(&w, &["rev-parse", "HEAD"]).trim().to_string();

    // Shallow: one commit, then deepen.
    r.git(&r.home, &["clone", "-q", "--depth", "1", &r.url, "shallow"]);
    let s = r.home.join("shallow");
    assert_eq!(r.git(&s, &["rev-list", "--count", "HEAD"]).trim(), "1");
    assert_eq!(std::fs::read_to_string(s.join("f4.txt")).unwrap(), "4\n");
    r.git(&s, &["fetch", "-q", "--deepen", "3"]);
    assert_eq!(r.git(&s, &["rev-list", "--count", "HEAD"]).trim(), "4");
    r.git(&s, &["fetch", "-q", "--unshallow"]);
    assert_eq!(r.git(&s, &["rev-list", "--count", "HEAD"]).trim(), "6");

    // Partial: no blobs up front; checkout fetches them lazily.
    r.git(&r.home, &["clone", "-q", "--filter=blob:none", &r.url, "partial"]);
    let p = r.home.join("partial");
    assert_eq!(std::fs::read_to_string(p.join("f2.txt")).unwrap(), "2\n");
    r.git(&p, &["checkout", "-q", "HEAD~3"]);
    assert!(!p.join("f3.txt").exists());
    r.git(&p, &["checkout", "-q", "main"]);
    assert_eq!(r.git(&p, &["rev-parse", "HEAD"]).trim(), head);

    // Incremental: an API landing, then `git pull` brings exactly that.
    r.a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "from api", "files": { "api.txt": { "content": "api\n" } } }))).await;
    r.git(&w, &["pull", "-q", "--rebase", "origin", "main"]);
    assert_eq!(std::fs::read_to_string(w.join("api.txt")).unwrap(), "api\n");
    assert_eq!(r.git(&w, &["log", "-1", "--format=%s"]).trim(), "from api");
    r.git(&w, &["fsck", "--strict"]);
}

/// In either version of git's protocol: a fetch into a clone with 3,000 commits of its own, which takes many rounds to find what both have,
/// a shallow clone, and partial ones, without files or without large ones, with all of them checked out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetches_in_both_versions_of_the_protocol() {
    let r = setup().await;
    let own: String = (1..=3000)
        .map(|i| {
            let from = if i == 1 { "from refs/heads/main^0\n" } else { "" };
            format!("commit refs/heads/own\ncommitter A <a@x.dev> {} +0000\ndata <<END\nown {i}\nEND\n{from}M 644 inline own.txt\ndata <<END\n{i}\nEND\n\n", 2_000_000_000 + i)
        })
        .collect();
    std::fs::write(r.home.join("own"), own).unwrap();
    for version in ["0", "2"] {
        let v = format!("protocol.version={version}");
        let dir = |name: &str| r.home.join(format!("{name}{version}"));
        r.git(&r.home, &["-c", &v, "clone", "-q", &r.url, &format!("far{version}")]);
        let far = dir("far");
        let load = std::process::Command::new("git").args(["fast-import", "--quiet"]).current_dir(&far).stdin(std::fs::File::open(r.home.join("own")).unwrap()).status().unwrap();
        assert!(load.success());
        let name = format!("api{version}.txt");
        r.a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": name, "files": { &name: { "content": "api\n" } } }))).await;
        r.git(&far, &["-c", &v, "fetch", "-q", "origin"]);
        assert_eq!(r.git(&far, &["log", "-1", "--format=%s", "origin/main"]).trim(), name);
        assert_eq!(r.git(&far, &["rev-list", "--count", "own"]).trim().parse::<usize>().unwrap() - 3000, if version == "0" { 1 } else { 2 });
        r.git(&far, &["fsck", "--strict"]);

        let all = if version == "0" { 2 } else { 3 };
        for (kind, flag, commits) in [("short", "--depth=1", 1), ("partial", "--filter=blob:none", all), ("limited", "--filter=blob:limit=100", all)] {
            r.git(&r.home, &["-c", &v, "clone", "-q", flag, &r.url, &format!("{kind}{version}")]);
            assert_eq!(std::fs::read_to_string(dir(kind).join(&name)).unwrap(), "api\n");
            assert_eq!(std::fs::read_to_string(dir(kind).join("README.md")).unwrap(), "# web\n");
            assert_eq!(r.git(&dir(kind), &["rev-list", "--count", "HEAD"]).trim(), commits.to_string());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_auth_for_other_owners_and_anonymous() {
    let a = app(Some("admin"));
    for owner in ["acme", "other"] {
        let (s, _) = a.req("POST", "/v1/code/owners", Some(json!({ "name": owner })), Some("admin")).await;
        assert!(s.is_success());
    }
    let token = |owner: &str| {
        let a = &a;
        let owner = owner.to_string();
        async move { a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({})), Some("admin")).await.1["token"].as_str().unwrap().to_string() }
    };
    let (acme, other) = (token("acme").await, token("other").await);
    let (s, _) = a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "open" })), Some(&acme)).await;
    assert!(s.is_success());
    let base = a.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let with = |t: &str| base.replace("http://", &format!("http://x:{t}@"));

    // Anyone can clone a public repo.
    let out = git_raw(home, home, &["clone", &format!("{base}/git/acme/open.git"), "anon"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let anon = home.join("anon");
    write(&anon, "a.txt", "a\n");
    git(home, &anon, &["add", "-A"]);
    git(home, &anon, &["commit", "-qm", "a"]);
    // Anonymous push: asked for credentials, and there are none.
    let out = git_raw(home, &anon, &["push", "origin", "main"]);
    assert!(!out.status.success());
    // Another owner's token: forbidden.
    let out = git_raw(home, &anon, &["push", &format!("{}/git/acme/open.git", with(&other)), "main"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("403") || err.to_lowercase().contains("forbidden") || err.contains("denied"), "{err}");
    // A wrong token is refused (git only sends it once asked, so ask with a push).
    let out = git_raw(home, &anon, &["push", &format!("{}/git/acme/open.git", with("rlc_bad")), "main"]);
    assert!(!out.status.success());
    // The owner's token pushes.
    let out = git_raw(home, &anon, &["push", &format!("{}/git/acme/open.git", with(&acme)), "main"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // An unknown repo is a 404, not an auth prompt.
    let out = git_raw(home, home, &["ls-remote", &format!("{base}/git/acme/nope.git")]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not found") || err.contains("404"), "{err}");
}

/// A git request with `x:{token}` as Basic credentials; its status and `WWW-Authenticate`.
async fn git_status(a: &App, method: &str, path: &str, token: Option<&str>) -> (axum::http::StatusCode, Option<String>) {
    use base64::Engine;
    let mut b = axum::http::Request::builder().method(method).uri(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("x:{t}"))));
    }
    let r = a.send(b.body(axum::body::Body::empty()).unwrap()).await;
    (r.status(), r.headers().get("www-authenticate").map(|v| v.to_str().unwrap().to_string()))
}

/// The auth matrix over git's smart HTTP, status by status: reads are `git-upload-pack`, writes
/// `git-receive-pack`. Unlike the API, an anonymous read of a private repo is a 401 with a Basic
/// challenge, because git only sends credentials once it's asked for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn git_auth_matrix_over_smart_http() {
    use axum::http::StatusCode;
    let a = app(Some("admin"));
    let mut tokens = Vec::new();
    for owner in ["acme", "other"] {
        assert!(a.req("POST", "/v1/code/owners", Some(json!({ "name": owner })), Some("admin")).await.0.is_success());
        tokens.push(a.req("POST", &format!("/v1/code/owners/{owner}/tokens"), Some(json!({})), Some("admin")).await.1["token"].as_str().unwrap().to_string());
    }
    let (_, old) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "old" })), Some("admin")).await;
    a.req("DELETE", &format!("/v1/code/owners/acme/tokens/{}", old["id"].as_str().unwrap()), None, Some("admin")).await;
    for (name, vis) in [("pub", "public"), ("priv", "private")] {
        assert!(a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": name, "visibility": vis })), Some("admin")).await.0.is_success());
    }
    let refs = |repo: &str, service: &str| format!("/git/acme/{repo}.git/info/refs?service=git-{service}-pack");
    let (ok, nf, un, fb) = (StatusCode::OK, StatusCode::NOT_FOUND, StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN);
    // [read public, read private, write public, write private]
    let rows: [(&str, Option<&str>, [StatusCode; 4]); 8] = [
        ("admin", Some("admin"), [ok; 4]),
        ("owner", Some(tokens[0].as_str()), [ok; 4]),
        ("another owner", Some(tokens[1].as_str()), [ok, nf, fb, nf]),
        ("anonymous", None, [ok, un, un, un]),
        ("unknown token", Some("rlc_0000"), [un; 4]),
        ("garbage token", Some("hunter2"), [un; 4]),
        ("revoked token", old["token"].as_str(), [un; 4]),
        ("an empty password", Some(""),[ok, un, un, un]),
    ];
    for (who, token, want) in rows {
        let got = [
            git_status(&a, "GET", &refs("pub", "upload"), token).await,
            git_status(&a, "GET", &refs("priv", "upload"), token).await,
            git_status(&a, "GET", &refs("pub", "receive"), token).await,
            git_status(&a, "GET", &refs("priv", "receive"), token).await,
        ];
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), want, "{who}");
        for (status, challenge) in &got {
            if *status == un {
                assert_eq!(challenge.as_deref(), Some("Basic realm=\"roll code\""), "{who}: a 401 asks for credentials");
            }
        }
    }
    // The pack endpoints check the same way as the advertisement.
    assert_eq!(git_status(&a, "POST", "/git/acme/priv.git/git-upload-pack", None).await.0, un);
    assert_eq!(git_status(&a, "POST", "/git/acme/priv.git/git-upload-pack", Some(&tokens[1])).await.0, nf);
    assert_eq!(git_status(&a, "POST", "/git/acme/pub.git/git-receive-pack", Some(&tokens[1])).await.0, fb);
    assert_eq!(git_status(&a, "POST", "/git/acme/pub.git/git-receive-pack", None).await.0, un);
    // Not git endpoints, or the dumb protocol.
    assert_eq!(git_status(&a, "POST", "/git/acme/pub.git/info/refs", None).await.0, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(git_status(&a, "GET", "/git/acme/pub.git/HEAD", None).await.0, nf);
    assert_eq!(git_status(&a, "GET", "/git/acme/pub.git/info/refs", None).await.0, fb);
    assert_eq!(git_status(&a, "GET", &refs("nope", "upload"), None).await.0, nf);
    // A renamed repo is still served under its old name.
    a.req("PATCH", "/v1/code/repos/acme/pub", Some(json!({ "name": "moved" })), Some("admin")).await;
    assert_eq!(git_status(&a, "GET", &refs("pub", "upload"), None).await.0, ok);

    // Open mode: every caller is the admin, with any token or none.
    let open = app(None);
    open.repo("acme", "priv").await;
    open.ok("PATCH", "/v1/code/repos/acme/priv", Some(json!({ "visibility": "private" }))).await;
    for token in [None, Some("hunter2")] {
        for service in ["upload", "receive"] {
            assert_eq!(git_status(&open, "GET", &refs("priv", service), token).await.0, ok, "{token:?} {service}");
        }
    }
}

/// GitHub's Update branch (with rebase): a pull request's commits replayed onto the default
/// branch as its next revision, its branch moved there (linear, its commits' messages kept, files
/// both changed merged 3-way), and it lands after main moves on again; up to date and a conflict
/// are 409s that change nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn update_branch_rebases_on_the_default_branch() {
    let r = setup().await;
    let w = r.w();
    let lines = |edit: &[(usize, &str)]| (0..20).map(|i| edit.iter().find(|e| e.0 == i).map_or(format!("line {i}\n"), |e| format!("{}\n", e.1))).collect::<String>();
    r.git(&w, &["checkout", "-qb", "topic"]);
    r.commit(&w, "notes.txt", &lines(&[(2, "topic 2")]), "Topic edits line 2");
    r.git(&w, &["push", "-q", "origin", "topic"]);
    let c = r.a.ok("GET", "/v1/code/repos/acme/web/changes?state=open", None).await[0].clone();
    let id = c["id"].as_str().unwrap().to_string();
    let update = format!("/v1/code/changes/{id}/update");
    // Nothing new on main: up to date.
    assert_eq!(r.a.req("POST", &update, None, None).await.0, axum::http::StatusCode::CONFLICT);
    // main moves on: another line of the same file, and a file of its own.
    r.git(&w, &["checkout", "-q", "main"]);
    r.commit(&w, "notes.txt", &lines(&[(17, "main 17")]), "Main edits line 17");
    r.commit(&w, "main.txt", "m\n", "Main adds a file");
    r.git(&w, &["push", "-q", "origin", "main"]);
    let main_sha = r.git(&w, &["rev-parse", "HEAD"]).trim().to_string();
    let c2 = r.a.ok("POST", &update, None).await;
    assert_eq!(c2["revision"], 2, "{c2}");
    // Its branch is its commit on top of main: one parent, main's, its message kept, both edits.
    r.git(&w, &["fetch", "-q", "origin", "+topic:refs/remotes/origin/topic"]);
    assert_eq!(r.git(&w, &["log", "-1", "--format=%P", "origin/topic"]).trim(), main_sha);
    assert_eq!(r.git(&w, &["log", "-1", "--format=%s", "origin/topic"]).trim(), "Topic edits line 2");
    let notes = r.git(&w, &["show", "origin/topic:notes.txt"]);
    assert!(notes.contains("topic 2") && notes.contains("main 17"), "{notes}");
    assert_eq!(r.git(&w, &["show", "origin/topic:main.txt"]), "m\n");
    assert_eq!(r.a.req("POST", &update, None, None).await.0, axum::http::StatusCode::CONFLICT, "up to date now");
    // main moves on again: it still lands (a linear change rebases as any does).
    r.commit(&w, "other.txt", "o\n", "Main adds another");
    r.git(&w, &["push", "-q", "origin", "main"]);
    let (s, v) = r.a.req("POST", &format!("/v1/code/changes/{id}/land"), None, None).await;
    assert!(s.is_success(), "{s} {v}");
    // Both change one line: a conflict naming the file, nothing changed.
    r.git(&w, &["fetch", "-q", "origin"]);
    r.git(&w, &["checkout", "-q", "-B", "main", "origin/main"]);
    r.git(&w, &["checkout", "-qb", "topic2"]);
    r.commit(&w, "notes.txt", &notes.replace("line 5\n", "topic 5\n"), "Topic edits line 5");
    r.git(&w, &["push", "-q", "origin", "topic2"]);
    let c = r.a.ok("GET", "/v1/code/repos/acme/web/changes?state=open", None).await[0].clone();
    r.git(&w, &["checkout", "-q", "main"]);
    r.commit(&w, "notes.txt", &r.git(&w, &["show", "origin/main:notes.txt"]).replace("line 5\n", "main 5\n"), "Main edits line 5");
    r.git(&w, &["push", "-q", "origin", "main"]);
    let (s, v) = r.a.req("POST", &format!("/v1/code/changes/{}/update", c["id"].as_str().unwrap()), None, None).await;
    assert_eq!(s, axum::http::StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("notes.txt"), "{v}");
    assert_eq!(r.a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await["revision"], 1, "a conflict changes nothing");
}

/// However much a push brings, the runtime's thread is there for everybody else: storing it and landing it compute on others.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_push_of_a_long_history_holds_nobody_up() {
    use std::io::Write;
    let r = setup().await;
    let w = r.home.join("w");
    // Every commit has another version of one folder: a small pack, and much to read.
    let (home, dir) = (r.home.clone(), w.clone());
    tokio::task::spawn_blocking(move || {
        let mut c = std::process::Command::new("git").args(["fast-import", "--quiet"]).current_dir(&dir).env("HOME", &home).stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut to = std::io::BufWriter::new(c.stdin.take().unwrap());
        for i in 0..1000 {
            let from = if i == 0 { "from refs/heads/main^0\n" } else { "" };
            write!(to, "commit refs/heads/long\ncommitter Agent <agent@roll.sh> {} +0000\ndata 1\nc\n{from}M 644 inline data/{i:04}\ndata 5\n{i:04}\n\n", 1_760_000_000 + i).unwrap();
        }
        drop(to);
        assert!(c.wait().unwrap().success());
    })
    .await
    .unwrap();

    // Beside the push somebody has a little to do, again and again. What their thread computed between two turns of theirs is what they
    // waited for. (Its own time, so what only waits doesn't count. gVisor counts some of a busy machine's too: half a second was seen there,
    // and it takes many when the thread does the work. A stretch at whose end they're on another thread isn't seen.)
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let over = done.clone();
    let beside = tokio::spawn(async move {
        let (mut last, mut longest, mut turns) = (own_time(), std::time::Duration::ZERO, 0);
        while !over.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::task::yield_now().await;
            let now = own_time();
            if now.0 == last.0 {
                longest = longest.max(now.1 - last.1);
            }
            (last, turns) = (now, turns + 1);
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        (longest, turns)
    });
    let (home, dir) = (r.home.clone(), w.clone());
    let out = tokio::task::spawn_blocking(move || git_raw(&home, &dir, &["push", "-q", "origin", "long:main"])).await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let (longest, turns) = beside.await.unwrap();
    assert!(longest < std::time::Duration::from_secs(2) && turns > 100, "{longest:?} without a break, {turns} turns");
    // And it landed as it was.
    let head = git(&r.home, &w, &["rev-parse", "long"]).trim().to_string();
    assert_eq!(r.a.ok("GET", "/v1/code/repos/acme/web", None).await["head_git"], head);
}

/// The thread this runs on, and how long that has computed.
fn own_time() -> (std::thread::ThreadId, std::time::Duration) {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: it only writes to `t`.
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) }, 0);
    (std::thread::current().id(), std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
}
