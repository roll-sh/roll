//! The real git client against roll code: clone, push to land, branches become changes,
//! conflicts come back with paths, and the API agrees with git.

mod common;

use common::{app, app_with, git, git_raw, write};
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_clone_push_land_and_conflict() {
    let a = app(None);
    a.repo("acme", "web").await;
    let base = a.serve().await;
    let url = format!("{base}/git/acme/web.git");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();

    // Clone the empty repo, push the first commit: it lands.
    let out = git_raw(home, home, &["clone", &url, "a"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let wa = home.join("a");
    let notes = (0..20).map(|i| format!("line {i}\n")).collect::<String>();
    write(&wa, "README.md", "# web\n");
    write(&wa, "notes.txt", &notes);
    write(&wa, "src/app.ts", "export const app = 1;\n");
    git(home, &wa, &["add", "-A"]);
    git(home, &wa, &["commit", "-qm", "initial"]);
    git(home, &wa, &["push", "-q", "origin", "main"]);
    let head_git = git(home, &wa, &["rev-parse", "HEAD"]).trim().to_string();

    let repo = a.ok("GET", "/v1/code/repos/acme/web", None).await;
    assert_eq!(repo["head_git"], head_git, "push to main fast-forwards: same commit id");

    // The API agrees with git.
    let tree = a.ok("GET", "/v1/code/repos/acme/web/tree/main", None).await;
    let names: Vec<&str> = tree["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["src", "README.md", "notes.txt"]);
    let blob = a.raw("GET", "/v1/code/repos/acme/web/blob/main/src/app.ts", None, None).await;
    assert_eq!(blob.1, b"export const app = 1;\n");
    let ls = git(home, &wa, &["ls-tree", "-r", "--name-only", "HEAD"]);
    let paths = a.ok("GET", "/v1/code/repos/acme/web/paths/main", None).await;
    let api_paths: Vec<&str> = paths["paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    assert_eq!(ls.lines().collect::<Vec<_>>(), api_paths);

    // A second clone, then an API land moves main on.
    git(home, home, &["clone", "-q", &url, "b"]);
    let wb = home.join("b");
    a.ok("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "api edit", "files": { "notes.txt": { "content": notes.replace("line 1\n", "line one\n") } } }))).await;

    // b edits another line without fetching: plain `git push` is refused by git itself, but
    // refs/land/main lands it, rebased and merged server-side.
    write(&wb, "notes.txt", &notes.replace("line 18\n", "line eighteen\n"));
    git(home, &wb, &["commit", "-qam", "b edit"]);
    let out = git_raw(home, &wb, &["push", "origin", "HEAD:refs/land/main"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("rebased"), "{err}");
    let main = a.raw("GET", "/v1/code/repos/acme/web/blob/main/notes.txt", None, None).await.1;
    let main = String::from_utf8(main).unwrap();
    assert!(main.contains("line one\n") && main.contains("line eighteen\n"), "{main}");

    // The same push once more, as git's HTTP library sends it when no answer came: it's told the same, and lands once.
    let landed = |err: &str| err.lines().find(|l| l.contains("landed 1 commit as")).map(|l| l.split("landed").nth(1).unwrap().trim().to_string());
    let first = landed(&err).expect("what it landed as");
    let out = git_raw(home, &wb, &["push", "origin", "HEAD:refs/land/main"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(landed(&err), Some(first), "{err}");
    let log = a.ok("GET", "/v1/code/repos/acme/web/log", None).await;
    assert_eq!(log.to_string().matches("\"b edit").count(), 1, "{log}");

    // Same line again, from b's stale base: rejected with the path in git's output.
    write(&wb, "notes.txt", &notes.replace("line 1\n", "line uno\n"));
    git(home, &wb, &["commit", "-qam", "b conflicting"]);
    let out = git_raw(home, &wb, &["push", "origin", "HEAD:refs/land/main"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("conflict"), "{err}");
    assert!(err.contains("notes.txt"), "{err}");

    // A branch push opens a change; pushing again revises it.
    git(home, &wa, &["pull", "-q", "--rebase", "origin", "main"]);
    git(home, &wa, &["checkout", "-qb", "feature/login"]);
    write(&wa, "src/login.ts", "export const login = () => {};\n");
    git(home, &wa, &["add", "-A"]);
    git(home, &wa, &["commit", "-qm", "Add login\n\nWith a body."]);
    let out = git_raw(home, &wa, &["push", "origin", "feature/login"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("change #"), "{err}");
    let changes = a.ok("GET", "/v1/code/repos/acme/web/changes", None).await;
    let c = &changes[0];
    assert_eq!(c["title"], "Add login");
    assert_eq!(c["body"], "With a body.");
    assert_eq!(c["branch"], "feature/login");
    assert_eq!(c["revision"], 1);
    let base = c["base"].clone();
    // By whoever wrote the head commit, not the token that pushed it.
    assert_eq!(c["author"], "Agent");
    write(&wa, "src/login.ts", "export const login = () => true;\n");
    git(home, &wa, &["commit", "-qam", "tweak"]);
    git(home, &wa, &["push", "-q", "origin", "feature/login"]);
    let c = a.ok("GET", &format!("/v1/code/changes/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(c["revision"], 2);
    // The second commit stacks on the first; the change still diffs against where it left main.
    assert_eq!(c["base"], base);
    let v = a.ok("POST", &format!("/v1/code/changes/{}/land", c["id"].as_str().unwrap()), None).await;
    assert_eq!(v["status"], "landed");

    // A fresh clone has everything, and git's view matches the API's.
    git(home, home, &["clone", "-q", &url, "c"]);
    let wc = home.join("c");
    assert_eq!(std::fs::read_to_string(wc.join("src/login.ts")).unwrap(), "export const login = () => true;\n");
    assert!(std::fs::read_to_string(wc.join("notes.txt")).unwrap().contains("line eighteen"));
    let repo = a.ok("GET", "/v1/code/repos/acme/web", None).await;
    assert_eq!(repo["head_git"].as_str().unwrap(), git(home, &wc, &["rev-parse", "HEAD"]).trim());
    git(home, &wc, &["fsck", "--strict"]);
    let branches = git(home, &wc, &["branch", "-r"]);
    assert!(branches.contains("origin/feature/login"), "{branches}");

    // Deleting the default branch is refused; deleting a branch is fine.
    let out = git_raw(home, &wc, &["push", "origin", ":main"]);
    assert!(!out.status.success());
    git(home, &wc, &["push", "-q", "origin", ":feature/login"]);
}

/// docs/code/bots.md §4.2: a bot's token pushes only to `bot/<handle>/…` (or the branch of the
/// change its turn is on); the default branch, other branches and deletes are refused, the whole
/// push at once, with `bot_ref` in git's output.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bot_pushes_only_its_own_branches() {
    let a = app(Some("root"));
    let root = Some("root");
    a.req("POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" })), root).await;
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": "web" })), root).await;
    a.req("POST", "/v1/code/repos/acme/web/land", Some(json!({ "message": "init", "files": { "a.txt": { "content": "a\n" } } })), root).await;
    a.bot("acme", "rev", &["acme/web"], root).await;
    let (_, t) = a.req("POST", "/v1/code/owners/acme/tokens", Some(json!({ "name": "agent:rev" })), root).await;
    let base = a.serve().await;
    let url = format!("{}/git/acme/web.git", base.replace("http://", &format!("http://x:{}@", t["token"].as_str().unwrap())));
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    git(home, home, &["clone", "-q", &url, "w"]);
    let w = home.join("w");
    write(&w, "a.txt", "b\n");
    git(home, &w, &["commit", "-qam", "fix"]);
    let refused = |args: &[&str]| {
        let out = git_raw(home, &w, args);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(!out.status.success() && err.contains("bot_ref"), "{args:?}: {err}");
    };
    refused(&["push", "origin", "HEAD:main"]);
    refused(&["push", "origin", "HEAD:feature"]);
    refused(&["push", "origin", "HEAD:bot/other/fix"]);
    // One refused ref refuses the whole push.
    refused(&["push", "--atomic", "origin", "HEAD:bot/rev/fix", "HEAD:feature"]);
    git(home, &w, &["push", "-q", "origin", "HEAD:bot/rev/fix"]);
    refused(&["push", "origin", ":bot/rev/fix"]);
    let main = git(home, &w, &["ls-remote", "origin", "refs/heads/main"]);
    assert!(main.starts_with(git(home, &w, &["rev-parse", "HEAD~1"]).trim()), "main didn't move: {main}");
}

/// docs/code/bots.md §4.3: every commit a bot brought, and every change it had a part in, waits for a person. What a person made doesn't,
/// whoever else names it or has it on a branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_that_a_bot_brings_waits_for_a_person() {
    let a = app(Some("root"));
    let root = Some("root");
    a.code.create_user_owner("ana", "Ana").unwrap().unwrap();
    a.req("POST", "/v1/code/repos", Some(json!({ "owner": "ana", "name": "web" })), root).await;
    a.req("POST", "/v1/code/repos/ana/web/land", Some(json!({ "message": "init", "files": { "a.txt": { "content": "a\n" } } })), root).await;
    a.bot("ana", "rev", &["ana/web"], root).await;
    let token = |name: &'static str| {
        let a = &a;
        async move { a.req("POST", "/v1/code/owners/ana/tokens", Some(json!({ "name": name })), root).await.1["token"].as_str().unwrap().to_string() }
    };
    let (ana, bot) = (token("laptop").await, token("agent:rev").await);
    let base = a.serve().await;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let clone = |token: &str, dir: &str| {
        git(home, home, &["clone", "-q", &format!("{}/git/ana/web.git", base.replace("http://", &format!("http://x:{token}@"))), dir]);
        home.join(dir)
    };
    let (hers, its) = (clone(&ana, "hers"), clone(&bot, "its"));
    let commit = |dir: &std::path::Path, file: &str| {
        write(dir, file, "x\n");
        git(home, dir, &["add", "-A"]);
        git(home, dir, &["commit", "-qm", file]);
        git(home, dir, &["rev-parse", "HEAD"]).trim().to_string()
    };
    let open = |of: String, by: String| {
        let a = &a;
        async move {
            let (s, c) = a.req("POST", "/v1/code/repos/ana/web/changes", Some(json!({ "title": "a change", "changeset": of })), Some(&by)).await;
            assert_eq!(s, 201, "{c}");
            c["id"].as_str().unwrap().to_string()
        }
    };
    let on = |branch: &'static str| {
        let a = &a;
        async move {
            let r = a.code.find_repo("ana", "web").unwrap();
            a.code.db.change_by_branch(&r.id, branch).unwrap().unwrap().id
        }
    };
    let waits = |id: String| {
        let (a, ana) = (&a, &ana);
        async move {
            let one = a.req("GET", &format!("/v1/code/changes/{id}"), None, Some(ana)).await.1;
            let all = a.req("GET", "/v1/code/repos/ana/web/changes?limit=100", None, Some(ana)).await.1;
            let listed = all.as_array().unwrap_or_else(|| panic!("{all}")).iter().find(|c| c["id"] == one["id"]).cloned().unwrap_or_else(|| panic!("not listed: {all}"));
            let held = |c: &serde_json::Value| c["blockers"].as_array().unwrap().iter().any(|b| b["kind"] == "bot_authored");
            assert_eq!(held(&one), held(&listed), "{one} {listed}");
            held(&one)
        }
    };
    let mut wrong = Vec::new();
    let mut check = |what: &str, is: bool, should: bool| {
        if is != should {
            wrong.push(format!("{what}: {}", if is { "waits" } else { "doesn't wait" }));
        }
    };

    // Not only the newest commit of its push.
    let (lower, _) = (commit(&its, "one"), commit(&its, "two"));
    git(home, &its, &["push", "-q", "origin", "HEAD:bot/rev/two"]);
    check("a change of hers from a commit below its newest", waits(open(lower, ana.clone()).await).await, true);
    // Nor only what's on a branch: one ref of its push is refused, and its commits are there.
    git(home, &its, &["checkout", "-q", "-b", "side", "origin/main"]);
    let side = commit(&its, "side");
    assert!(!git_raw(home, &its, &["push", "origin", "HEAD~1:refs/heads/bot/rev/old", "side:side"]).status.success());
    check("a change of hers from a commit whose ref was refused", waits(open(side, ana.clone()).await).await, true);

    // Merged into a branch of hers, by whichever parent.
    git(home, &hers, &["fetch", "-q", "origin"]);
    git(home, &hers, &["checkout", "-q", "-b", "with-its"]);
    commit(&hers, "mine");
    git(home, &hers, &["merge", "-q", "--no-ff", "-m", "with its", "origin/bot/rev/two"]);
    git(home, &hers, &["push", "-q", "origin", "with-its"]);
    check("a branch of hers with its merged in", waits(on("with-its").await).await, true);

    // On top of its own, in a history that has nothing in common with main's.
    git(home, &its, &["checkout", "-q", "--orphan", "apart"]);
    commit(&its, "apart");
    git(home, &its, &["push", "-q", "origin", "HEAD:bot/rev/apart"]);
    git(home, &hers, &["fetch", "-q", "origin"]);
    git(home, &hers, &["checkout", "-q", "-b", "on-apart", "origin/bot/rev/apart"]);
    commit(&hers, "first");
    commit(&hers, "second");
    git(home, &hers, &["push", "-q", "origin", "HEAD:on-apart"]);
    check("a branch of hers on its own history", waits(on("on-apart").await).await, true);

    // What she made is hers, also where the bot has it on a branch of its own or names it: then that change is the bot's.
    git(home, &hers, &["checkout", "-q", "-b", "own", "origin/main"]);
    let own = commit(&hers, "own");
    git(home, &hers, &["push", "-q", "origin", "own"]);
    git(home, &its, &["fetch", "-q", "origin"]);
    git(home, &its, &["push", "-q", "origin", "origin/own:refs/heads/bot/rev/copy"]);
    check("a change of hers whose commit the bot pushed again", waits(on("own").await).await, false);
    check("the bot's branch at her commit", waits(on("bot/rev/copy").await).await, true);
    check("a change the bot made from her commit", waits(open(own.clone(), bot.clone()).await).await, true);
    check("another of hers from it", waits(open(own, ana.clone()).await).await, false);
    // Nor do those of hers that come with a push of its, sent again because her branch went on.
    git(home, &hers, &["checkout", "-q", "-b", "goes-on", "origin/main"]);
    commit(&hers, "own 1");
    commit(&hers, "own 2");
    git(home, &hers, &["push", "-q", "origin", "goes-on"]);
    git(home, &its, &["fetch", "-q", "origin"]);
    git(home, &its, &["checkout", "-q", "-b", "from-hers", "origin/goes-on"]);
    commit(&hers, "own 3");
    git(home, &hers, &["push", "-q", "origin", "goes-on"]);
    commit(&its, "on hers");
    git(home, &its, &["push", "-q", "origin", "HEAD:bot/rev/from-hers"]);
    check("hers, sent again under a commit of its", waits(on("goes-on").await).await, false);
    check("its commit on hers", waits(on("bot/rev/from-hers").await).await, true);

    // Updated to a newer main, it's still the bot's; approved and landed, its commits hold nobody's later work.
    a.req("POST", "/v1/code/repos/ana/web/land", Some(json!({ "message": "more", "files": { "b.txt": { "content": "b\n" } } })), root).await;
    let two = on("bot/rev/two").await;
    let path = format!("/v1/code/changes/{two}");
    let reviews = format!("{path}/reviews");
    let approve = || a.req("POST", &reviews, Some(json!({ "verdict": "approve" })), Some(&ana));
    let (s, v) = approve().await;
    assert_eq!(s, 201, "{v}");
    check("approved", waits(two.clone()).await, false);
    let (s, v) = a.req("POST", &format!("{path}/update"), None, Some(&ana)).await;
    assert_eq!(s, 200, "{v}");
    check("its change, updated by her", waits(two.clone()).await, true);
    let mine = on("own").await;
    let (s, v) = a.req("POST", &format!("/v1/code/changes/{mine}/update"), None, Some(&ana)).await;
    assert_eq!(s, 200, "{v}");
    check("her own, updated", waits(mine).await, false);
    approve().await;
    let (s, v) = a.req("POST", &format!("{path}/land"), Some(json!({})), Some(&ana)).await;
    assert_eq!(s, 200, "{v}");
    git(home, &hers, &["fetch", "-q", "origin"]);
    git(home, &hers, &["checkout", "-q", "-b", "after", "origin/main"]);
    commit(&hers, "after");
    git(home, &hers, &["push", "-q", "origin", "after"]);
    check("hers after its landed", waits(on("after").await).await, false);
    // Nor do those main has by a merge alone.
    git(home, &its, &["fetch", "-q", "origin"]);
    git(home, &its, &["checkout", "-q", "-b", "last", "origin/main"]);
    commit(&its, "last");
    commit(&its, "very last");
    git(home, &its, &["push", "-q", "origin", "HEAD:bot/rev/last"]);
    git(home, &hers, &["fetch", "-q", "origin"]);
    git(home, &hers, &["checkout", "-q", "-b", "on-last", "origin/bot/rev/last"]);
    commit(&hers, "on last");
    git(home, &hers, &["push", "-q", "origin", "HEAD:on-last"]);
    check("hers on its last", waits(on("on-last").await).await, true);
    git(home, &hers, &["checkout", "-q", "--detach", "origin/main"]);
    git(home, &hers, &["merge", "-q", "--no-ff", "-m", "last", "origin/bot/rev/last"]);
    git(home, &hers, &["push", "-q", "origin", "HEAD:main"]);
    check("hers on its last, once main has it", waits(on("on-last").await).await, false);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn wait_for_pack(a: &common::App, seconds: u64) -> std::path::PathBuf {
    use tokio::time::{Duration, sleep, timeout};
    let repo = a.code.find_repo("acme", "web").unwrap();
    let pointer = a.dir.path().join(format!("objects/code/{}/clone/v1/current", repo.id));
    timeout(Duration::from_secs(seconds), async {
        while !pointer.exists() { sleep(Duration::from_millis(50)).await; }
    }).await.expect("owner did not publish the clone pack");
    let generation: serde_json::Value = serde_json::from_slice(&std::fs::read(&pointer).unwrap()).unwrap();
    pointer.parent().unwrap().join(generation["id"].as_str().unwrap())
}

fn blob_deltas(home: &std::path::Path, dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir.join(".git/objects/pack")).unwrap().flatten()
        .map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "idx"))
        .map(|p| git(home, dir, &["verify-pack", "-v", p.to_str().unwrap()])
            .lines().filter(|l| l.split_whitespace().nth(1) == Some("blob") && l.split_whitespace().count() == 7).count()).sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clones_reuse_only_wanted_deltas_after_refs_move() {
    use std::{io::Write, process::{Command, Stdio}};
    let a = app(None);
    a.repo("acme", "web").await;
    let url = format!("{}/git/acme/web.git", a.serve().await);
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    git(home, home, &["init", "-q", "source"]);
    let source = home.join("source");
    let mut child = Command::new("git").args(["fast-import", "--quiet"]).current_dir(&source)
        .stdin(Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    for n in 0..80 {
        writeln!(input, "commit refs/heads/main\ncommitter A <a@example.org> {} +0000\ndata 4\nedit", 1700000000 + n).unwrap();
        // Changes at both ends defeat the live writer's prefix/suffix shortcut.
        let data = format!("{n}\n{}{n}\n", "a long line of shared content\n".repeat(512));
        writeln!(input, "M 100644 inline file\ndata {}\n{data}", data.len()).unwrap();
        if n == 0 {
            // Cross a storage window even after compression.
            let mut large = vec![0; 9 << 20];
            roll_crypto::random(&mut large);
            writeln!(input, "M 100644 inline large\ndata {}", large.len()).unwrap();
            input.write_all(&large).unwrap();
            writeln!(input).unwrap();
            for i in 0..150 { writeln!(input, "M 100644 inline f{i}\ndata {}\n{i}", i.to_string().len()).unwrap(); }
        }
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    git(home, &source, &["reset", "--keep", "main"]);
    git(home, &source, &["checkout", "-qb", "side"]);
    write(&source, "excluded", "only on side\n");
    git(home, &source, &["add", "excluded"]);
    git(home, &source, &["commit", "-qm", "side"]);
    let excluded = git(home, &source, &["rev-parse", "HEAD:excluded"]);
    git(home, &source, &["push", "-q", &url, "main", "side"]);
    // A cold request still finds internal runs in versions changed at both ends.
    git(home, home, &["clone", "-q", "--single-branch", &url, "cold"]);
    assert!(blob_deltas(home, &home.join("cold")) > 50);
    let generation = wait_for_pack(&a, 45).await;
    git(home, home, &["clone", "-q", "--single-branch", &url, "main-only"]);
    let received = std::fs::read_dir(home.join("main-only/.git/objects/pack")).unwrap().flatten()
        .map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "pack")).unwrap();
    assert!(std::fs::read(received).unwrap() == std::fs::read(generation.join("default.pack")).unwrap());
    git(home, home, &["verify-pack", generation.join("default.idx").to_str().unwrap()]);

    git(home, home, &["clone", "-q", &url, "full"]);
    let received = std::fs::read_dir(home.join("full/.git/objects/pack")).unwrap().flatten()
        .map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "pack")).unwrap();
    assert!(std::fs::read(received).unwrap() == std::fs::read(generation.join("full.pack")).unwrap());
    assert!(blob_deltas(home, &home.join("full")) > 50);
    git(home, &source, &["checkout", "-q", "main"]);
    write(&source, "file", "a new tip\n");
    git(home, &source, &["commit", "-qam", "move past the pack"]);
    git(home, &source, &["push", "-q", &url, "main", ":side"]);
    for (name, flags) in [("later", vec![]), ("partial", vec!["--filter=blob:none", "--no-checkout"]), ("short", vec!["--depth=1"])] {
        let mut args = vec!["clone", "-q"];
        args.extend(flags);
        args.extend([&url, name]);
        git(home, home, &args);
        let dir = home.join(name);
        assert_eq!(git(home, &dir, &["rev-parse", "HEAD"]), git(home, &source, &["rev-parse", "HEAD"]));
        if name == "partial" {
            let ids = git(home, &dir, &["rev-list", "--objects", "--missing=print", "HEAD"]);
            assert!(ids.lines().any(|l| l.starts_with('?')));
            git(home, &dir, &["checkout", "-q", "main"]);
        } else {
            assert!(!git_raw(home, &dir, &["cat-file", "-e", excluded.trim()]).status.success());
        }
        if name == "short" { assert_eq!(git(home, &dir, &["rev-list", "--count", "HEAD"]).trim(), "1"); }
        if name == "later" { assert!(blob_deltas(home, &dir) > 50); }
        assert_eq!(std::fs::read_to_string(dir.join("file")).unwrap(), "a new tip\n");
        git(home, &dir, &["fsck", "--strict"]);
    }

    // Enable preparation on restart with a stale, multi-branch clone
    // generation. The base must be exactly the default .pack/.idx, with
    // the new commit in a second pair and no objects from the former side.
    let repo = a.code.find_repo("acme", "web").unwrap();
    assert!(a.code.store.checkout_root(&repo.id).unwrap().is_none());
    let mut config = a.code.config.clone();
    config.home = home.join("restarted");
    config.checkout_roots = Some(|_| {});
    let code = code_control::Code::open_on(config,
        pg_storage::Objects::new(&pg_storage::StorageConfig::Local(a.dir.path().join("objects"))).unwrap(),
        code_control::Databases { store: a.code.store.db().clone(), control: a.code.db.sql().clone(), cluster: None }
    ).unwrap();
    let reader = tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            if let Some(reader) = code.prepared_checkout(None, &repo.id).await.unwrap() { return reader; }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    let db = home.join("prepared.git");
    reader.git_dir(&db).await.unwrap();
    assert_eq!(git(home, &db, &["rev-parse","HEAD"]), git(home, &source, &["rev-parse","HEAD"]));
    assert!(!git_raw(home, &db, &["cat-file","-e",excluded.trim()]).status.success());
    git(home, &db, &["fsck","--strict"]);
    for ext in ["idx","pack"] {
        let expected = std::fs::read(generation.join(format!("default.{ext}"))).unwrap();
        assert!(std::fs::read_dir(db.join("objects/pack")).unwrap().flatten().any(|e| std::fs::read(e.path()).unwrap()==expected));
    }

}

/// Repeatable real-client benchmark. Run with cargo test -p code-control --test git
/// clone_benchmark -- --ignored --nocapture. Set ROLL_CLONE_SOURCE to import HEAD and origin's branches from a local clone.
/// ROLL_CLONE_NO_CHECKOUT measures transfer and indexing without checkout or lazy blobs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "clone throughput benchmark"]
async fn clone_benchmark() {
    use std::{io::Write, process::{Command, Stdio}, time::Instant};
    let checkout = std::env::var_os("ROLL_CHECKOUT_BENCH").is_some();
    let a = common::app_with(|c| {
        if checkout {
            c.checkout_roots = Some(|m| eprintln!("checkout {m:?}"));
        }
    });
    a.repo("acme", "web").await;
    let base = a.serve().await;
    let url = format!("{base}/git/acme/web.git");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let source = if let Some(dir) = std::env::var_os("ROLL_CLONE_SOURCE") {
        std::path::PathBuf::from(dir)
    } else {
        git(home, home, &["init", "-q", "source"]);
        let dir = home.join("source");
        let mut child = Command::new("git").args(["fast-import", "--quiet"]).current_dir(&dir)
            .stdin(Stdio::piped()).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        for n in 0..1200 {
            writeln!(input, "commit refs/heads/main\ncommitter A <a@example.org> {} +0000\ndata 4\nedit", 1700000000 + n).unwrap();
            let file = n % 120;
            let data = (0..1000).map(|i| format!("line {i} in file {file} has value {}\n", if i == 500 {n} else {i})).collect::<String>();
            writeln!(input, "M 100644 inline src/dir{}/file{file}\ndata {}\n{data}", file % 12, data.len()).unwrap();
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        dir
    };
    let head = git(home, &source, &["rev-parse","HEAD"]);
    let start = Instant::now();
    if std::env::var_os("ROLL_CLONE_SOURCE").is_some() {
        // A real history can exceed receive-pack's inflated push limit. Feed the
        // store bounded batches, then import the commits once all trees exist.
        use code_store::{Expect, Kind};
        use std::io::{BufRead, BufReader, Read};
        let repo = a.code.find_repo("acme", "web").unwrap().id;
        let ids = home.join("ids");
        assert!(Command::new("git").current_dir(&source)
            .args(["rev-list", "--objects", "--no-object-names", "HEAD", "--remotes=origin"])
            .stdout(std::fs::File::create(&ids).unwrap()).status().unwrap().success());
        let mut child = Command::new("git").current_dir(&source).args(["cat-file", "--batch"])
            .stdin(std::fs::File::open(ids).unwrap()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = BufReader::new(child.stdout.take().unwrap());
        let (mut batch, mut commits, mut size) = (Vec::new(), Vec::new(), 0);
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).unwrap() == 0 { break; }
            let mut fields = line.split_whitespace().skip(1);
            let kind = match fields.next().unwrap() {
                "commit" => Kind::Commit, "tree" => Kind::Tree, "blob" => Kind::Blob, _ => unreachable!(),
            };
            let n = fields.next().unwrap().parse::<u64>().unwrap();
            let mut data = Vec::new();
            (&mut input).take(n + 1).read_to_end(&mut data).unwrap();
            assert_eq!(data.pop(), Some(b'\n'));
            if kind == Kind::Commit {
                commits.push((kind, data.into()));
            } else {
                size += n;
                batch.push((kind, data.into()));
                if size >= 32 << 20 {
                    a.code.store.import_git(&repo, std::mem::take(&mut batch)).await.unwrap();
                    size = 0;
                }
            }
        }
        assert!(child.wait().unwrap().success());
        batch.extend(commits);
        a.code.store.import_git(&repo, batch).await.unwrap();
        let cs = a.code.store.changeset_of_git(&repo, &head.trim().parse().unwrap()).unwrap().unwrap();
        a.code.store.update_ref(&repo, "refs/heads/main", Expect::Absent, Some(cs)).await.unwrap();
        for line in git(home, &source, &["for-each-ref", "--format=%(objectname) %(refname:strip=3)", "refs/remotes/origin"]).lines() {
            let (id, name) = line.split_once(' ').unwrap();
            if name == "HEAD" || name == "main" { continue; }
            let cs = a.code.store.changeset_of_git(&repo, &id.parse().unwrap()).unwrap().unwrap();
            a.code.store.update_ref(&repo, &format!("refs/heads/{name}"), Expect::Absent, Some(cs)).await.unwrap();
        }
    } else {
        git(home, &source, &["push", "-q", &url, "HEAD:refs/heads/main"]);
    }
    eprintln!("import {:?}", start.elapsed());
    if checkout {
        checkout_benchmark(&a).await;
        return;
    }
    let no_checkout = std::env::var_os("ROLL_CLONE_NO_CHECKOUT").is_some();
    for (name, flags) in [
        ("cold-single", vec!["--single-branch"]),
        ("full", vec![]),
        ("repeat", vec![]),
        ("single", vec!["--single-branch"]),
        ("blobless", vec!["--filter=blob:none"]),
        ("shallow", vec!["--depth=1"]),
    ] {
        if name == "full" {
            let start = Instant::now();
            wait_for_pack(&a, 1800).await;
            eprintln!("background pack {:?}", start.elapsed());
            let fetch = format!("0012command=fetch\n00010032want {}\n0009done\n0000", head.trim());
            let start = Instant::now();
            let mut response = reqwest::Client::new().post(format!("{url}/git-upload-pack")).header("git-protocol", "version=2").body(fetch).send().await.unwrap();
            let chunk = response.chunk().await.unwrap().unwrap();
            eprintln!("first body bytes {:?}", start.elapsed());
            assert!(String::from_utf8_lossy(&chunk).contains("packfile"));
            drop(response);
        }
        let health = format!("{base}/v1/code/health");
        let (stop, mut end) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let client = reqwest::Client::new();
            let mut max = std::time::Duration::ZERO;
            let mut count = 0;
            loop {
                let t = Instant::now();
                assert_eq!(client.get(&health).send().await.unwrap().status(), 200);
                count += 1;
                max = max.max(t.elapsed());
                tokio::select! {
                    _ = &mut end => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                }
            }
            (count, max)
        });
        let start = Instant::now();
        let mut args = vec!["clone", "-q"];
        if no_checkout { args.push("--no-checkout"); }
        args.extend(flags);
        args.extend([&url, name]);
        git(home, home, &args);
        let elapsed = start.elapsed();
        stop.send(()).unwrap();
        let (probes, slowest) = task.await.unwrap();
        eprintln!("{name} health checks {probes}, slowest {slowest:?}");
        let dir = home.join(name);
        assert_eq!(git(home, &dir, &["rev-parse","HEAD"]), head);
        let bytes: u64 = std::fs::read_dir(dir.join(".git/objects/pack")).unwrap().flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "pack"))
            .map(|f| f.metadata().unwrap().len()).sum();
        let deltas = blob_deltas(home, &dir);
        let mode = if no_checkout { "no-checkout" } else { "checkout" };
        eprintln!("{name} {mode} {elapsed:?}, {bytes} pack bytes, {deltas} blob deltas");
    }
}

/// ROLL_CHECKOUT_BENCH=1 uses the same real-history import as clone_benchmark.
/// Read from the signed root, then install the last head and verify it with Git.
async fn checkout_benchmark(a: &common::App) {
    use std::time::{Duration, Instant};
    let repo = a.code.find_repo("acme", "web").unwrap();
    let home = a.dir.path();
    for n in 0..=5 {
        if n > 0 {
            use rand::{Rng, SeedableRng};
            let mut rng = rand::rngs::StdRng::seed_from_u64(n);
            let mut files = json!({});
            for i in 0..10 {
                let content = (0..8192).map(|_| rng.gen_range(b'a'..=b'z') as char).collect::<String>();
                files[format!("bench/d{i}/src/file")] = json!({"content": content});
            }
            a.ok(
                "POST",
                "/v1/code/repos/acme/web/land",
                Some(json!({"message":"benchmark","files":files})),
            )
            .await;
        }
        let cs = a.code.head(&repo).unwrap().unwrap();
        let git = a.code.store.derive_git(&repo.id, &cs).unwrap();
        tokio::time::timeout(Duration::from_secs(1800), async {
            while a.code.prepared_checkout(None, &repo.id).await.unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let start = Instant::now();
        let reader = a.code.prepared_checkout(None, &repo.id).await.unwrap().unwrap();
        assert_eq!(reader.head(), (cs, git.0, git.1));
        let open = start.elapsed();
        let root = reader.list("").await.unwrap();
        eprintln!(
            "head {n} {} open {open:?} through list {:?} entries {}",
            git.0,
            start.elapsed(),
            root.len()
        );
        if n == 5 {
            assert!(reader.resolve("bench/d0/src/file").await.unwrap().is_some());
            assert_eq!(reader.read("bench/d0/src/file", 1024, 256).await.unwrap().len(), 256);
            let path = home.join("checkout.git");
            reader.git_dir(&path).await.unwrap();
            common::git(home, &path, &["fsck", "--full"]);
        }
    }
}

/// A push may take as long as its line needs. Only what a read asks for has to arrive in time: it has a place to start meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_over_a_slow_line_has_the_time_it_needs() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let a = app_with(|c| c.git_asks_within = std::time::Duration::from_secs(1));
    a.repo("acme", "web").await;
    let server = a.serve().await.trim_start_matches("http://").to_string();
    // Between git and the server: the pack, and what a fetch wants, come three seconds after what's before them.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/git/acme/web.git", listener.local_addr().unwrap());
    let direct = format!("http://{server}/git/acme/web.git");
    tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            let ((mut from, mut back), (mut answers, mut to)) = (client.into_split(), tokio::net::TcpStream::connect(&server).await.unwrap().into_split());
            tokio::spawn(async move { tokio::io::copy(&mut answers, &mut back).await });
            tokio::spawn(async move {
                let mut some = vec![0; 64 << 10];
                while let Ok(n @ 1..) = from.read(&mut some).await {
                    let slow = [&b"PACK"[..], b"0032want "].iter().find_map(|w| some[..n].windows(w.len()).position(|x| x == *w));
                    let (first, rest) = some[..n].split_at(slow.unwrap_or(0));
                    if slow.is_some() {
                        to.write_all(first).await.unwrap();
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    }
                    if to.write_all(rest).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let (home, w) = (tmp.path(), tmp.path().join("w"));
    git(home, home, &["init", "-q", "w"]);
    write(&w, "README.md", "# web\n");
    git(home, &w, &["add", "-A"]);
    git(home, &w, &["commit", "-qm", "initial"]);
    let began = std::time::Instant::now();
    git(home, &w, &["push", "-q", &url, "main"]);
    assert!(began.elapsed() >= std::time::Duration::from_secs(3));
    assert!(!git_raw(home, home, &["clone", "-q", &url, "slow"]).status.success());
    git(home, home, &["clone", "-q", &direct, "b"]);
    assert!(home.join("b/README.md").exists());
}
