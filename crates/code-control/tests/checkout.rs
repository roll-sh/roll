//! Work trees for the runner and the merge queue: leased per job, moved between changesets by
//! applying diffs, a throwaway checkout when every tree is busy, a fresh one after tampering,
//! and gone with their repo.

mod common;

use common::app;
use serde_json::json;

const P: &str = "/v1/code/repos/acme/api";

async fn land(a: &common::App, files: serde_json::Value) -> code_store::ChangesetId {
    let v = a.ok("POST", &format!("{P}/land"), Some(json!({ "message": "m", "files": files }))).await;
    let r = a.code.find_repo("acme", "api").unwrap();
    a.code.store.resolve(&r.id, v["changeset"].as_str().unwrap()).unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trees_are_leased_moved_and_replaced() {
    let a = app(None);
    a.repo("acme", "api").await;
    let repo = a.code.find_repo("acme", "api").unwrap().id;
    let one = land(&a, json!({ "a.txt": { "content": "1\n" }, "dir/b.txt": { "content": "b\n" } })).await;
    let two = land(&a, json!({ "a.txt": { "content": "2\n" }, "dir/b.txt": { "delete": true }, "c.txt": { "content": "c\n" } })).await;

    // First use: a full checkout.
    let t = a.code.checkout(&repo, &one).await.unwrap();
    let dir = t.path().to_path_buf();
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");
    assert_eq!(a.code.checkout_counts(), (0, 1, 0));
    // Leased: a second job at the same time gets another tree.
    let t2 = a.code.checkout(&repo, &one).await.unwrap();
    assert_ne!(t2.path(), dir.as_path());
    drop(t2);
    drop(t);
    // Moving the first tree to `two` applies the diff.
    let t = a.code.checkout(&repo, &two).await.unwrap();
    assert_eq!(t.path(), dir.as_path(), "a free tree is reused");
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "2\n");
    assert!(!dir.join("dir").exists(), "an emptied directory goes too");
    assert_eq!(std::fs::read_to_string(dir.join("c.txt")).unwrap(), "c\n");
    let (delta, full, _) = a.code.checkout_counts();
    assert_eq!((delta, full), (1, 2));
    drop(t);
    // The same changeset again: nothing to do.
    let t = a.code.checkout(&repo, &two).await.unwrap();
    assert_eq!(a.code.checkout_counts().0, 1);
    // Someone changed the tree on disk: moving fails, so it's checked out fresh.
    std::fs::remove_file(t.path().join("c.txt")).unwrap();
    let p = t.path().to_path_buf();
    drop(t);
    let t = a.code.checkout(&repo, &one).await.unwrap();
    assert_eq!(t.path(), p.as_path());
    assert_eq!(std::fs::read_to_string(p.join("dir/b.txt")).unwrap(), "b\n");
    assert!(!p.join("c.txt").exists());
    assert_eq!(a.code.checkout_counts().1, 3, "a fresh checkout after the failed move");
    drop(t);

    // Every tree busy: a throwaway checkout, removed when done.
    let mut held = Vec::new();
    for _ in 0..code_control::checkout::TREES_PER_REPO {
        held.push(a.code.checkout(&repo, &two).await.unwrap());
    }
    let extra = a.code.checkout(&repo, &two).await.unwrap();
    let extra_dir = extra.path().to_path_buf();
    assert!(extra_dir.join("c.txt").exists());
    assert_eq!(a.code.checkout_counts().2, 1);
    drop(extra);
    for _ in 0..200 {
        if !extra_dir.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!extra_dir.exists(), "a throwaway checkout is removed");
    drop(held);

    // Deleting the repo removes its trees.
    let trees = dir.parent().unwrap().to_path_buf();
    assert!(trees.exists());
    a.req("DELETE", P, None, None).await;
    for _ in 0..200 {
        if !trees.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!trees.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_clears_what_the_last_process_left() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, one, tree_dir) = {
        let code = common::open_in(dir.path(), |_| {});
        let a = common::App { router: code_control::api::router(code.clone()), code: code.clone(), dir: tempfile::tempdir().unwrap() };
        a.repo("acme", "api").await;
        let repo = code.find_repo("acme", "api").unwrap().id;
        let one = land(&a, json!({ "a.txt": { "content": "1\n" } })).await;
        let t = code.checkout(&repo, &one).await.unwrap();
        let tree_dir = t.path().to_path_buf();
        // A crash: the lease is never returned and the tree stays on disk, along with a
        // throwaway checkout and a per-change preview tree from an older version.
        std::mem::forget(t);
        std::fs::create_dir_all(dir.path().join("code/worktrees").join(format!("{repo}-tmp-abc"))).unwrap();
        std::fs::create_dir_all(dir.path().join("code/previews/chg_old")).unwrap();
        std::fs::write(dir.path().join("code/previews/chg_old/x"), "x").unwrap();
        // And a half-finished cleanup from before that.
        std::fs::create_dir_all(dir.path().join("code/worktrees.old-zzz/r/0")).unwrap();
        (repo, one, tree_dir)
    };
    assert!(tree_dir.exists());
    let code = common::open_in(dir.path(), |_| {});
    // Set aside at once…
    assert!(!dir.path().join("code/worktrees").exists());
    assert!(!dir.path().join("code/previews").exists());
    // …and gone shortly after.
    for _ in 0..200 {
        let left: Vec<String> = std::fs::read_dir(dir.path().join("code"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".old-"))
            .collect();
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let left: Vec<String> =
        std::fs::read_dir(dir.path().join("code")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.contains(".old-")).collect();
    assert!(left.is_empty(), "stale trees removed: {left:?}");
    // No stale lease: the new process checks out from scratch into the first tree.
    let t = code.checkout(&repo, &one).await.unwrap();
    assert_eq!(t.path(), tree_dir.as_path());
    assert_eq!(std::fs::read_to_string(t.path().join("a.txt")).unwrap(), "1\n");
    assert_eq!(code.checkout_counts(), (0, 1, 0));
}

async fn prepared<'a>(a: &'a common::App, repo: &str) -> code_control::prepared::Reader<'a> {
    use tokio::time::{Duration, sleep, timeout};
    timeout(Duration::from_secs(30), async {
        loop {
            if let Some(reader) = a.code.prepared_checkout(None, repo).await.unwrap() {
                return reader;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("owner did not publish checkout")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_checkout_is_incremental_and_rewinds_without_unreachable_history() {
    use code_store::{Edit, Expect, Mode, NewChangeset, RepoPath, Signature};
    use common::{git, git_raw};
    use rand::{RngCore, SeedableRng};
    let a = common::app_with(|c| c.checkout_roots = Some(|m| eprintln!("{m:?}")));
    a.repo("acme", "api").await;
    let repo = a.code.find_repo("acme", "api").unwrap().id;
    let store = &a.code.store;
    let home = a.dir.path();
    let mut bulk = vec![0; (2 << 20) + 32];
    rand::rngs::StdRng::seed_from_u64(42).fill_bytes(&mut bulk);
    let write = |path: &str, content: Vec<u8>, mode| {
        (
            RepoPath::new(path).unwrap(),
            Edit::Write {
                content: content.into(),
                mode,
            },
        )
    };
    let mut edits = vec![
        (
            RepoPath::new("module").unwrap(),
            Edit::Blob {
                oid: code_store::Oid::hash_object("blob", b"same id"),
                mode: Mode::Gitlink,
            },
        ),
        write("bulk", bulk.clone(), Mode::Regular),
        write("src/run", b"run".to_vec(), Mode::Executable),
        write("link", b"../outside".to_vec(), Mode::Symlink),
    ];
    for n in 0..180 {
        edits.push(write(&format!("src/file{n}"), format!("hello {n}").into_bytes(), Mode::Regular));
    }
    let one = store
        .create_changeset(
            &repo,
            NewChangeset {
                base: None,
                other_parents: vec![],
                author: Signature::now("A", "a@example.org"),
                committer: None,
                message: "base".into(),
                edits,
            },
        )
        .await
        .unwrap();
    store.land(&repo, "main", one).await.unwrap();
    let first = prepared(&a, &repo).await;
    assert_eq!(first.head().0, one);
    assert!(a.code.prepared_checkout(Some("rlg_expired"), &repo).await.is_err());
    assert_eq!(first.resolve("module").await.unwrap().unwrap().mode, Some(Mode::Gitlink));
    assert_eq!(
        first.read("bulk", (1 << 20) - 2, 5).await.unwrap(),
        bulk[(1 << 20) - 2..(1 << 20) + 3]
    );
    assert_eq!(first.list("src").await.unwrap().len(), 181);
    assert!(first.resolve("link/more").await.unwrap().is_none());
    assert!(first.read("../outside", 0, 10).await.is_err());
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(home.join("objects"))).unwrap();
    let prefix = format!("code/{repo}/checkout");
    let bytes = || async { objects.list(&prefix).await.unwrap().iter().map(|(_, n)| *n).sum::<u64>() };
    // A corrupt second block must fail without affecting ranges in
    // the first block. The test only knows the bytes, never a reader URL.
    use roll_crypto::sha2::{Digest, Sha256};
    let encoded = zstd::bulk::compress(&bulk[1 << 20..2 << 20], 1).unwrap();
    let hash = hex::encode(Sha256::digest(&encoded));
    let chunk = objects
        .list(&prefix)
        .await
        .unwrap()
        .into_iter()
        .find(|(k, _)| k.ends_with(&hash))
        .unwrap()
        .0;
    objects.put(&chunk, bytes::Bytes::from_static(b"bad chunk")).await.unwrap();
    assert_eq!(first.read("bulk", 0, 3).await.unwrap(), bulk[..3]);
    assert!(first.read("bulk", 1 << 20, 3).await.is_err());
    objects.put(&chunk, encoded.into()).await.unwrap();
    let before = bytes().await;
    let two = land(
        &a,
        json!({"module":{"content":"same id"},"src/file7":{"content":"change"},"src/file8":{"delete":true},"hidden":{"content":"private"}}),
    )
    .await;
    assert!(first.read("bulk", 0, 1).await.is_err());
    let second = prepared(&a, &repo).await;
    assert_eq!(second.head().0, two);
    assert!(bytes().await - before < 64 << 10, "small edit copied bulk data");
    let dir = home.join("materialized");
    second.materialize(&dir).await.unwrap();
    assert!(second.materialize(&dir).await.is_err());
    let reference = home.join("reference");
    store.materialize(&repo, &two, &reference).await.unwrap();
    assert!(
        git_raw(home, home, &["diff", "--no-index", "reference", "materialized"])
            .status
            .success()
    );
    assert_eq!(std::fs::read_link(dir.join("link")).unwrap().to_str(), Some("../outside"));
    let db = home.join("second.git");
    second.git_dir(&db).await.unwrap();
    git(home, &db, &["fsck", "--full"]);
    assert_eq!(git(home, &db, &["rev-parse", "HEAD"]).trim(), second.head().1.hex());
    let files = second.packs().unwrap();
    assert_eq!(files.len(), 4);
    for (name, len) in files {
        let bytes = std::fs::read(db.join("objects/pack").join(&name)).unwrap();
        assert_eq!(len, bytes.len() as u64);
        assert_eq!(second.read_git(&name, len - 20, 32).await.unwrap(), bytes[bytes.len() - 20..]);
    }
    assert!(second.read_git("../HEAD", 0, 10).await.is_err());
    store.update_ref(&repo, "refs/roll/queue", Expect::Absent, Some(two)).await.unwrap();
    store.update_ref(&repo, "main", Expect::Is(two), Some(one)).await.unwrap();
    assert!(second.read("hidden", 0, 7).await.is_err());
    let back = prepared(&a, &repo).await;
    assert_eq!(back.head().0, one);
    assert!(back.resolve("hidden").await.unwrap().is_none());
    assert!(back.read("module", 0, 7).await.is_err());
    let db = home.join("back.git");
    back.git_dir(&db).await.unwrap();
    git(home, &db, &["fsck", "--full"]);
    assert!(!git_raw(home, &db, &["cat-file", "-e", &second.head().1.hex()]).status.success());
    assert!(
        !git_raw(
            home,
            &db,
            &["cat-file", "-e", &code_store::Oid::hash_object("blob", b"private").hex()]
        )
        .status
        .success()
    );
    assert!(
        !git_raw(
            home,
            &db,
            &["cat-file", "-e", &code_store::Oid::hash_object("blob", b"same id").hex()]
        )
        .status
        .success()
    );
    assert_eq!(git(home, &db, &["for-each-ref", "--format=%(refname)"]).trim(), "refs/heads/main");
    store.update_ref(&repo, "topic", Expect::Absent, Some(two)).await.unwrap();
    a.ok("PATCH", P, Some(json!({"default_branch":"topic"}))).await;
    assert_eq!(prepared(&a, &repo).await.head().0, two);
    assert!(back.read("bulk", 0, 1).await.is_err());
    let signed: serde_json::Value = serde_json::from_str(&store.checkout_root(&repo).unwrap().unwrap()).unwrap();
    let digest = signed["digest"].as_str().unwrap();
    let key = objects
        .list(&prefix)
        .await
        .unwrap()
        .into_iter()
        .find(|(k, _)| k.ends_with(digest))
        .unwrap()
        .0;
    objects.put(&key, bytes::Bytes::from_static(b"bad page")).await.unwrap();
    assert!(a.code.prepared_checkout(None, &repo).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hostile_git_trees_cannot_publish_checkout_roots() {
    use code_store::{Expect, Kind, Mode, Oid, TreeEntry};
    use tokio::time::{Duration, timeout};
    static REPORT: tokio::sync::Notify = tokio::sync::Notify::const_new();
    let a = common::app_with(|c| {
        c.checkout_roots = Some(|m| {
            assert!(!m.covered);
            REPORT.notify_one();
        })
    });
    a.repo("acme", "api").await;
    let repo = a.code.find_repo("acme", "api").unwrap().id;
    let store = &a.code.store;
    let blob = bytes::Bytes::from_static(b"../outside");
    let id = Oid::hash_object("blob", &blob);
    for name in ["..", ".git", ".Git.", "GIT~1", ".g\u{200c}it", "a\\b", "same"] {
        let tree = code_store::git::encode_tree(&[TreeEntry::file(name, Mode::Symlink, id), TreeEntry::file("same", Mode::Regular, id)]);
        let oid = Oid::hash_object("tree", &tree);
        let commit = format!("tree {oid}\nauthor A <a@x.org> 1760000000 +0000\ncommitter A <a@x.org> 1760000000 +0000\n\nunsafe\n");
        let imported = store
            .import_git(
                &repo,
                vec![(Kind::Blob, blob.clone()), (Kind::Tree, tree.into()), (Kind::Commit, commit.into())],
            )
            .await;
        if matches!(name, ".." | ".git") {
            assert!(imported.is_err());
            continue;
        }
        let cs = imported.unwrap().commits[0].1;
        store.update_ref(&repo, "main", Expect::Any, Some(cs)).await.unwrap();
        timeout(Duration::from_secs(30), REPORT.notified()).await.unwrap();
        assert!(store.checkout_root(&repo).unwrap().is_none());
    }
}
