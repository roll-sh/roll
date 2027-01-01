//! Git round-trip against the real `git` CLI: import a repository with merges, an exec bit,
//! a symlink, a submodule, a file that becomes a directory, a non-UTF-8 encoding header, a
//! signature header and an annotated tag; every derived object must match git's byte for byte.
//! Then changesets created through the API must produce objects `git fsck --strict` accepts.

mod common;

use bytes::Bytes;
use code_store::{Edit, Expect, Kind, Mode, NewChangeset, Oid, RepoPath};
use common::*;
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};

const REPO: &str = "repo_git";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Grace Hopper")
        .env("GIT_COMMITTER_EMAIL", "grace@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0130")
        .env("GIT_COMMITTER_DATE", "1700000100 -0700")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn git_stdin(dir: &Path, args: &[&str], input: &[u8]) -> String {
    use std::io::Write;
    let mut child = Command::new("git").args(args).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn all_objects(dir: &Path) -> Vec<(Oid, Kind, Bytes)> {
    let out = Command::new("git").args(["cat-file", "--batch-all-objects", "--batch"]).current_dir(dir).output().unwrap();
    assert!(out.status.success());
    let data = out.stdout;
    let mut pos = 0;
    let mut objects = Vec::new();
    while pos < data.len() {
        let nl = data[pos..].iter().position(|&b| b == b'\n').unwrap() + pos;
        let header = std::str::from_utf8(&data[pos..nl]).unwrap();
        let mut parts = header.split(' ');
        let oid: Oid = parts.next().unwrap().parse().unwrap();
        let kind = Kind::parse(parts.next().unwrap()).unwrap();
        let size: usize = parts.next().unwrap().parse().unwrap();
        objects.push((oid, kind, Bytes::copy_from_slice(&data[nl + 1..nl + 1 + size])));
        pos = nl + 1 + size + 1;
    }
    objects
}

fn rev_list(dir: &Path, args: &[&str]) -> HashSet<Oid> {
    let mut a = vec!["rev-list", "--objects"];
    a.extend_from_slice(args);
    git(dir, &a).lines().filter(|l| !l.is_empty()).map(|l| l.split(' ').next().unwrap().parse().unwrap()).collect()
}

#[tokio::test]
async fn git_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path().join("work");
    std::fs::create_dir_all(w.join("src")).unwrap();
    git(&w, &["init", "-q", "-b", "main"]);
    std::fs::write(w.join("README.md"), "# hello\n").unwrap();
    std::fs::write(w.join("src/a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(w.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(w.join("x"), "x is a file\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(w.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("README.md", w.join("link")).unwrap();
    }
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "initial"]);

    git(&w, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(w.join("src/a.rs"), "fn a() { println!(\"a\"); }\n").unwrap();
    std::fs::create_dir_all(w.join("docs")).unwrap();
    std::fs::write(w.join("docs/guide.md"), "guide\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "feature work\n\nwith a body"]);

    git(&w, &["checkout", "-q", "main"]);
    std::fs::write(w.join("README.md"), "# hello\n\nmore\n").unwrap();
    std::fs::remove_file(w.join("x")).unwrap();
    std::fs::create_dir_all(w.join("x")).unwrap();
    std::fs::write(w.join("x/y"), "x is a directory\n").unwrap();
    git(&w, &["add", "-A"]);
    git(&w, &["commit", "-q", "-m", "x becomes a directory"]);
    git(&w, &["merge", "-q", "--no-ff", "feature", "-m", "merge feature"]);
    git(&w, &["-c", "i18n.commitEncoding=ISO-8859-1", "commit", "-q", "--allow-empty", "-m", "encoded"]);

    // A commit with a signature header (git doesn't check it).
    let head = git(&w, &["cat-file", "commit", "HEAD"]);
    let signed = head.replacen(
        "\n\n",
        "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQEzBAABCAAdFiEE\n -----END PGP SIGNATURE-----\n\n",
        1,
    ) + "\n";
    let signed_oid = git_stdin(&w, &["hash-object", "-t", "commit", "-w", "--stdin"], signed.as_bytes());
    git(&w, &["update-ref", "refs/heads/main", &signed_oid]);
    git(&w, &["reset", "-q", "--hard"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(w.join("run.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let first = git(&w, &["rev-parse", "HEAD~1"]);
    git(&w, &["update-index", "--add", "--cacheinfo", &format!("160000,{first},vendor/sub")]);
    git(&w, &["add", "run.sh"]);
    git(&w, &["commit", "-q", "-m", "exec bit off, add a submodule"]);
    git(&w, &["tag", "-a", "v1", "-m", "release v1"]);

    // Import everything git has.
    let objects = all_objects(&w);
    let store = store(&tmp.path().join("store"));
    store.create_repo(REPO).unwrap();
    let report = store.import_git(REPO, objects.iter().map(|(_, k, d)| (*k, d.clone())).collect()).await.unwrap();
    assert_eq!(report.fallbacks, 0, "every commit round-trips by derivation");
    assert!(report.commits.len() >= 7);
    for (oid, kind, data) in &objects {
        let (k, back) = store.git_object(REPO, oid).await.unwrap().unwrap_or_else(|| panic!("{kind:?} {oid} missing"));
        assert_eq!(k, *kind);
        assert_eq!(&back, data, "{kind:?} {oid}");
    }
    // Importing again is a no-op.
    let again = store.import_git(REPO, objects.iter().map(|(_, k, d)| (*k, d.clone())).collect()).await.unwrap();
    assert!(again.commits.is_empty());

    let main: Oid = git(&w, &["rev-parse", "main"]).parse().unwrap();
    let tag: Oid = git(&w, &["rev-parse", "v1"]).parse().unwrap();
    let main_cs = store.changeset_of_git(REPO, &main).unwrap().unwrap();
    store.update_ref(REPO, "main", Expect::Absent, Some(main_cs)).await.unwrap();
    store.update_tag(REPO, "refs/tags/v1", Expect::Absent, tag).await.unwrap();
    let refs = store.refs(REPO).unwrap();
    assert_eq!(refs[0].commit, main);
    assert_eq!(refs[1].tag, Some(tag));
    assert_eq!(store.resolve(REPO, "v1").unwrap(), Some(main_cs));

    // Reads.
    assert_eq!(read(&store, REPO, "main", "x/y").await.as_deref(), Some("x is a directory\n"));
    let root = store.list_tree(REPO, &main_cs, "").unwrap().unwrap();
    let kinds: Vec<_> = root.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert!(kinds.contains(&("link", code_store::EntryKind::Symlink)));
    assert!(kinds.contains(&("vendor", code_store::EntryKind::Dir)), "{kinds:?}");
    let vendor = store.list_tree(REPO, &main_cs, "vendor").unwrap().unwrap();
    assert_eq!(vendor[0].kind, code_store::EntryKind::Submodule);
    let diff = store.diff(REPO, &main_cs).unwrap();
    assert!(diff.iter().any(|d| d.path.as_str() == "run.sh" && d.new_mode == Some(Mode::Regular) && d.old_mode == Some(Mode::Executable)));

    // A full fetch is exactly what `git rev-list --objects` reaches; an incremental fetch too.
    let full: HashSet<Oid> = store.objects_for_fetch(REPO, &[main, tag], &[], &()).await.unwrap().into_iter().map(|(o, _)| o).collect();
    let mut expected = rev_list(&w, &["main"]);
    expected.insert(tag);
    assert_eq!(full, expected);
    let parent: Oid = git(&w, &["rev-parse", "main~1"]).parse().unwrap();
    let inc: HashSet<Oid> = store.objects_for_fetch(REPO, &[main], &[parent], &()).await.unwrap().into_iter().map(|(o, _)| o).collect();
    assert_eq!(inc, rev_list(&w, &["main", &format!("^{parent}")]));
    let none = store.objects_for_fetch(REPO, &[main], &[main], &()).await.unwrap();
    assert!(none.is_empty());

    // Changesets made through the API produce objects git accepts.
    let edits = vec![
        (RepoPath::new("src/a.rs").unwrap(), Edit::Write { content: Bytes::from_static(b"fn a() { /* api */ }\n"), mode: Mode::Regular }),
        (RepoPath::new("bin/tool").unwrap(), Edit::Write { content: Bytes::from_static(b"#!/bin/sh\n"), mode: Mode::Executable }),
        (RepoPath::new("docs/guide.md").unwrap(), Edit::Delete),
        (RepoPath::new("Zz/aa").unwrap(), Edit::Write { content: Bytes::from_static(b"sorting\n"), mode: Mode::Regular }),
        (RepoPath::new("a-b").unwrap(), Edit::Write { content: Bytes::from_static(b"sorting\n"), mode: Mode::Regular }),
    ];
    let cs = store
        .create_changeset(REPO, NewChangeset { base: Some(main_cs), other_parents: vec![], author: sig(), committer: None, message: "via api\n".into(), edits })
        .await
        .unwrap();
    store.land(REPO, "main", cs).await.unwrap();
    let new_commit = store.refs(REPO).unwrap()[0].commit;
    for (oid, kind) in store.objects_for_fetch(REPO, &[new_commit], &[main], &()).await.unwrap() {
        let (_, data) = store.git_object(REPO, &oid).await.unwrap().unwrap();
        let written = git_stdin(&w, &["hash-object", "-t", kind.as_str(), "-w", "--stdin"], &data);
        assert_eq!(written, oid.hex(), "{kind:?}");
    }
    git(&w, &["update-ref", "refs/heads/api", &new_commit.hex()]);
    git(&w, &["fsck", "--strict", "--no-dangling"]);
    assert_eq!(git(&w, &["cat-file", "-p", "api:src/a.rs"]), "fn a() { /* api */ }");
    assert_eq!(git(&w, &["ls-tree", "api", "bin/tool"]).split(' ').next(), Some("100755"));
    assert_eq!(git(&w, &["rev-parse", "api~1"]), main.hex());
    assert!(git(&w, &["ls-tree", "-r", "--name-only", "api"]).lines().all(|l| l != "docs/guide.md"));

    // Materialize the tree.
    let out = tmp.path().join("checkout");
    store.materialize(REPO, &cs, &out).await.unwrap();
    assert_eq!(std::fs::read_to_string(out.join("x/y")).unwrap(), "x is a directory\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(out.join("bin/tool")).unwrap().permissions().mode() & 0o111, 0o111);
        assert_eq!(std::fs::read_link(out.join("link")).unwrap().to_str(), Some("README.md"));
    }
}

/// A folder changed and put back has one tree in two commits: a fetch from before both still
/// carries every file in it.
#[tokio::test]
async fn a_fetch_across_a_change_and_its_undo_misses_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path().join("work");
    std::fs::create_dir_all(w.join("src")).unwrap();
    git(&w, &["init", "-q", "-b", "main"]);
    for (file, content) in [("src/other.rs", "one"), ("src/main.rs", "new"), ("src/other.rs", "two"), ("src/other.rs", "one")] {
        std::fs::write(w.join(file), content).unwrap();
        git(&w, &["add", "-A"]);
        git(&w, &["commit", "-q", "-m", content]);
    }
    let store = store(&tmp.path().join("store"));
    store.create_repo(REPO).unwrap();
    store.import_git(REPO, all_objects(&w).into_iter().map(|(_, k, d)| (k, d)).collect()).await.unwrap();
    let [tip, old]: [Oid; 2] = ["main", "main~3"].map(|r| git(&w, &["rev-parse", r]).parse().unwrap());
    let sent: HashSet<Oid> = store.objects_for_fetch(REPO, &[tip], &[old], &()).await.unwrap().into_iter().map(|(o, _)| o).collect();
    let missing: Vec<Oid> = rev_list(&w, &["main", &format!("^{old}")]).difference(&sent).copied().collect();
    assert!(missing.is_empty(), "left out: {missing:?}");
}

/// A line of commits is what git's own first-parent log has, byte for byte, however far it goes, past a merge too; and a fetch over it has
/// all of the objects between.
#[tokio::test]
async fn a_line_of_commits_is_read_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path().join("work");
    std::fs::create_dir_all(&w).unwrap();
    git(&w, &["init", "-q", "-b", "main"]);
    let commit = |mark: usize, branch: &str, from: &str, n: usize| {
        format!("commit refs/heads/{branch}\nmark :{mark}\ncommitter A <a@x.dev> {} +0000\ndata 1\nm\n{from}M 644 inline {branch}.txt\ndata <<END\n{n}\nEND\n\n", 1_700_000_000 + mark)
    };
    let mut stream: String = (1..=300).map(|n| commit(n, "main", "", n)).collect();
    stream += &(1..=5).map(|n| commit(300 + n, "side", if n == 1 { "from :250\n" } else { "" }, n)).collect::<String>();
    stream += &commit(306, "main", "from :300\nmerge :305\n", 306);
    git_stdin(&w, &["fast-import", "--quiet"], stream.as_bytes());
    let objects = all_objects(&w);
    let store = store(&tmp.path().join("store"));
    store.create_repo(REPO).unwrap();
    store.import_git(REPO, objects.iter().map(|(_, k, d)| (*k, d.clone())).collect()).await.unwrap();
    let rev = |r: &str| -> Oid { git(&w, &["rev-parse", r]).parse().unwrap() };
    let line = |n: &str, from: &str| -> HashSet<Oid> { git(&w, &["rev-list", "--first-parent", "-n", n, from]).lines().map(|l| l.parse().unwrap()).collect() };

    for (from, most, n) in [("main", 256, "256"), ("main~290", 256, "256"), ("side", 3, "3"), ("main", 1, "1")] {
        let read = store.commit_line(REPO, &rev(from), most).unwrap();
        assert!(read.iter().all(|(id, data)| objects.iter().any(|(o, k, d)| o == id && *k == Kind::Commit && d == data)), "{from}");
        assert_eq!(read.iter().map(|(id, _)| *id).collect::<HashSet<_>>(), line(n, from), "{from}");
    }
    assert!(store.commit_line(REPO, &rev("main^{tree}"), 256).unwrap().is_empty());

    let sent: HashSet<Oid> = store.objects_for_fetch(REPO, &[rev("main")], &[rev("main~280")], &()).await.unwrap().into_iter().map(|(o, _)| o).collect();
    let missing = rev_list(&w, &["main", "^main~280"]).difference(&sent).count();
    assert_eq!(missing, 0);
}

/// Whoever wanted an import may go at any moment that it gives way. What's stored by then is whole, and the next one goes on from it to
/// the same changesets.
#[tokio::test]
async fn an_import_that_ends_early_is_gone_on_with() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("data")).unwrap();
    git(&src, &["init", "-q", "-b", "main"]);
    for i in 0..15 {
        for j in 0..10 {
            std::fs::write(src.join(format!("data/{i}-{j}")), format!("{i} {j}\n")).unwrap();
        }
        git(&src, &["add", "-A"]);
        git(&src, &["commit", "-qm", &format!("commit {i}")]);
    }
    git(&src, &["tag", "-a", "v1", "-m", "one"]);
    let (tag, tagged): (Oid, Oid) = (git(&src, &["rev-parse", "v1"]).parse().unwrap(), git(&src, &["rev-parse", "v1^{commit}"]).parse().unwrap());
    let objects: Vec<(Kind, Bytes)> = all_objects(&src).into_iter().map(|(_, k, d)| (k, d)).collect();
    let whole = store(&dir.path().join("whole"));
    whole.create_repo(REPO).unwrap();
    let mut expected = whole.import_git(REPO, objects.clone()).await.unwrap().commits;
    expected.sort();

    let broken = store(&dir.path().join("broken"));
    broken.create_repo(REPO).unwrap();
    for turns in (0..40).step_by(3) {
        // So many turns, then nobody waits for it any more.
        let mut import = Box::pin(broken.import_git(REPO, objects.clone()));
        let mut had = 0;
        let ended = std::future::poll_fn(|cx| {
            had += 1;
            if had > turns {
                return std::task::Poll::Ready(false);
            }
            import.as_mut().poll(cx).map(|r| r.map(|_| true).unwrap())
        });
        if ended.await {
            break;
        }
        drop(import);
        // Every commit that's there has its tree, and a tag its commit.
        assert!(!broken.has_git_object(REPO, &tag).unwrap() || broken.changeset_of_git(REPO, &tagged).unwrap().is_some(), "after {turns} turns");
        for (oid, cs) in &expected {
            if let Some(there) = broken.changeset_of_git(REPO, oid).unwrap() {
                assert_eq!(there, *cs);
                assert!(broken.list_tree(REPO, cs, "data").unwrap().is_some());
            }
        }
    }
    broken.import_git(REPO, objects.clone()).await.unwrap();
    for (oid, cs) in &expected {
        assert_eq!(broken.changeset_of_git(REPO, oid).unwrap(), Some(*cs));
    }
    assert_eq!(broken.peel_tag(REPO, &tag).unwrap(), broken.changeset_of_git(REPO, &tagged).unwrap().unwrap());

    // All of it once more, as git sends it when it finds nothing in common: none of it goes to the database again.
    if !on_postgres() {
        let refuse = |table: &str| format!("CREATE TRIGGER no_{table} BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'written again'); END;");
        broken.db().ensure_schema(&["trees", "blobs", "git_commits", "changesets"].map(refuse).concat()).unwrap();
        let again = broken.import_git(REPO, objects).await.unwrap();
        assert!(again.commits.is_empty() && again.trees > 0);
    }

    // Who wants to know of them first is told of all, before they're there; when it can't take that in, they aren't stored.
    let told = store(&dir.path().join("told"));
    told.create_repo(REPO).unwrap();
    let objects: Vec<(Kind, Bytes)> = all_objects(&src).into_iter().map(|(_, k, d)| (k, d)).collect();
    told.import_git_telling(REPO, objects.clone(), &|_| anyhow::bail!("not now")).await.unwrap_err();
    assert!(expected.iter().all(|(oid, _)| told.changeset_of_git(REPO, oid).unwrap().is_none()));
    let heard = std::sync::Mutex::new(Vec::new());
    let before = |new: &[code_store::ChangesetId]| {
        assert!(new.iter().all(|cs| told.changeset(REPO, cs).unwrap().is_none()));
        heard.lock().unwrap().extend_from_slice(new);
        Ok(())
    };
    told.import_git_telling(REPO, objects.clone(), &before).await.unwrap();
    told.import_git_telling(REPO, objects, &before).await.unwrap();
    let (mut heard, mut all) = (heard.into_inner().unwrap(), expected.iter().map(|(_, cs)| *cs).collect::<Vec<_>>());
    heard.sort();
    all.sort();
    assert_eq!(heard, all, "each once");
}

/// What a plan asked for: how often, and rows; and whether it's one that takes long.
#[derive(Default)]
struct Counts(std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicUsize, std::sync::atomic::AtomicBool);

impl code_store::Watch for Counts {
    fn step(&self, rows: usize, _: usize) -> futures::future::BoxFuture<'_, anyhow::Result<()>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.1.fetch_add(rows, std::sync::atomic::Ordering::Relaxed);
        Box::pin(async { Ok(()) })
    }

    fn is_long(&self) {
        self.2.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The plan of a clone has what git's own list has, and asks for hundreds of commits at once, however many branches were merged: small ones
/// all along, or long ones side by side; from the tips on, by pages of all of the repo's, or first the one and then the other.
#[tokio::test]
async fn a_whole_clone_is_planned_in_few_questions() {
    let commit = |mark: usize, branch: &str, from: &str| {
        format!("commit refs/heads/{branch}\nmark :{mark}\ncommitter A <a@x.dev> {} +0000\ndata 1\nm\n{from}M 644 inline {branch}.txt\ndata <<END\n{}\nEND\n\n", 1_700_000_000 + mark, "x".repeat(mark % 50))
    };
    // Of three: one on main, one beside it, and their merge; and one branch of forty that began long before it's merged.
    // (And a folder that's too large to be read with others.)
    let mut small = commit(1, "main", "") + &(0..2500).map(|n| format!("M 644 inline d/{n:05}\ndata 1\nx\n")).collect::<String>();
    for n in 0..400 {
        let m = 2 + 3 * n;
        small += &(commit(m, "main", "") + &commit(m + 1, "side", &format!("from :{m}\n")) + &commit(m + 2, "main", &format!("from :{m}\nmerge :{}\n", m + 1)));
    }
    small += &(0..40).map(|n| commit(1300 + n, "long", if n == 0 { "from :301\n" } else { "" })).collect::<String>();
    small += &commit(1400, "main", "from :1201\nmerge :1339\n");
    // Forty branches of sixty commits, one after the other merged into main.
    let mut long = commit(1, "main", "");
    for b in 0..40 {
        long += &(0..60).map(|n| commit(100 + b * 60 + n, &format!("b{b}"), if n == 0 { "from :1\n" } else { "" })).collect::<String>();
    }
    for b in 0..40 {
        long += &commit(3000 + b, "main", &format!("from :{}\nmerge :{}\n", if b == 0 { 1 } else { 2999 + b }, 159 + b * 60));
    }
    for (stream, depths, commits, most) in [(small, vec![None, Some(5), Some(900)], 1242, 40), (long, vec![None], 2441, 60)] {
        let tmp = tempfile::tempdir().unwrap();
        let w = tmp.path().join("work");
        std::fs::create_dir_all(&w).unwrap();
        git(&w, &["init", "-q", "-b", "main"]);
        git_stdin(&w, &["fast-import", "--quiet"], stream.as_bytes());
        let store = store(&tmp.path().join("store"));
        store.create_repo(REPO).unwrap();
        store.import_git(REPO, all_objects(&w).into_iter().map(|(_, k, d)| (k, d)).collect()).await.unwrap();
        let tip: Oid = git(&w, &["rev-parse", "main"]).parse().unwrap();
        // One that's made ahead isn't begun for a repo with more commits.
        for (by_pages, made) in [(commits - 1, false), (commits, true)] {
            let (store, counts) = (self::store(&tmp.path().join("store")), Counts::default());
            let plan = store.clone_plan(REPO, &[tip], code_store::Part { by_pages, ..code_store::Part::whole(1_000_000) }, &counts).await.unwrap();
            assert_eq!((plan.is_some(), counts.0.into_inner() > 0), (made, made));
        }
        for (depth, by_pages) in depths.into_iter().map(|d| (d, 0)).chain([(None, 400), (None, code_store::BY_PAGES)]) {
            // (Another one has no plan yet.)
            let store = self::store(&tmp.path().join("store"));
            let counts = Counts::default();
            let part = code_store::Part { depth, most: None, by_pages, ..code_store::Part::whole(0) };
            let plan = store.clone_plan(REPO, &[tip], part, &counts).await.unwrap().unwrap();
            let has: HashSet<Oid> = plan.objects.iter().copied().collect();
            assert_eq!(has.len(), plan.objects.len());
            let (asked, rows) = (counts.0.into_inner(), counts.1.into_inner());
            assert_eq!(counts.2.into_inner(), depth.is_none() && by_pages < commits, "depth {depth:?} of {commits}, by pages up to {by_pages}");
            match depth {
                None => {
                    assert_eq!(has, rev_list(&w, &["main"]));
                    // (Each commit, its folder, and some that two lines share.)
                    assert!((1..=most).contains(&asked) && rows <= commits * 5 / 2, "{asked} questions for {rows} rows of {commits} commits");
                }
                Some(n) => {
                    let short = tmp.path().join(format!("short{n}"));
                    git(tmp.path(), &["clone", "-q", "--bare", "--single-branch", &format!("--depth={n}"), &format!("file://{}", w.display()), short.to_str().unwrap()]);
                    assert_eq!(has, all_objects(&short).into_iter().map(|(o, _, _)| o).collect(), "depth {n}");
                }
            }
        }
    }
}

/// Where a branch was before, for whoever pushes to it from there: all of the last ones, and further back one for each distance twice as far.
#[tokio::test]
async fn a_branch_says_where_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let w = tmp.path().join("work");
    std::fs::create_dir_all(&w).unwrap();
    git(&w, &["init", "-q", "-b", "main"]);
    let stream: String = (1..=1500).map(|m| format!("commit refs/heads/main\nmark :{m}\ncommitter A <a@x.dev> {} +0000\ndata 1\nm\nM 644 inline a.txt\ndata <<END\n{m}\nEND\n\n", 1_700_000_000 + m)).collect();
    git_stdin(&w, &["fast-import", "--quiet"], stream.as_bytes());
    let store = store(&tmp.path().join("store"));
    store.create_repo(REPO).unwrap();
    store.import_git(REPO, all_objects(&w).into_iter().map(|(_, k, d)| (k, d)).collect()).await.unwrap();
    let line: Vec<Oid> = git(&w, &["rev-list", "main"]).lines().map(|l| l.parse().unwrap()).collect();
    let passed = store.passed(REPO, &store.changeset_of_git(REPO, &line[0]).unwrap().unwrap()).unwrap();
    let far: Vec<usize> = passed.iter().map(|id| line.iter().position(|l| l == id).expect("on the branch")).collect();
    assert!(far.len() < 256 + 12 && (1..256).all(|n| far.contains(&n)), "{far:?}");
    let last = far.iter().copied().max().unwrap();
    assert!(last * 2 + 2 >= line.len() && (256..last).all(|had| far.iter().any(|n| (had..=had * 4).contains(n))), "{far:?}");
}
