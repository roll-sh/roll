//! The rest of code-store: the remaining conflict kinds (mode, binary; a repeated deletion is clean), merge commits
//! that would need a rebase, signatures dropped by a rebase, imports that are idempotent,
//! blobs, diffs and compares, first-parent ancestry, where two histories meet, stats (rates, daily counts, queue depth),
//! the global landing feed, and concurrent landings on different refs.

mod common;

use bytes::Bytes;
use code_store::{ChangesetId, ConflictKind, Edit, Expect, Kind, LandError, Mode, NewChangeset, Oid, RepoPath};
use common::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const REPO: &str = "repo_more";

async fn setup() -> (tempfile::TempDir, std::sync::Arc<code_store::Store>, code_store::ChangesetId) {
    let dir = tempfile::tempdir().unwrap();
    let store = store(dir.path());
    store.create_repo(REPO).unwrap();
    let root = commit(&store, REPO, None, "initial", vec![write("run.sh", "#!/bin/sh\n"), write("cfg", "a\n"), write("logo.bin", "\0\x01\x02")]).await;
    store.update_ref(REPO, "main", Expect::Absent, Some(root)).await.unwrap();
    (dir, store, root)
}

fn chmod(path: &str, content: &str, mode: Mode) -> (RepoPath, Edit) {
    (RepoPath::new(path).unwrap(), Edit::Write { content: Bytes::from(content.to_string()), mode })
}

fn conflict_kind(r: Result<code_store::Landed, LandError>) -> ConflictKind {
    match r {
        Err(LandError::Conflict(c)) => c.paths[0].kind,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn a_folder_of_fifty_files_is_listed_as_one_of_five() {
    let (_d, store, root) = setup().await;
    let files = |dir: &str, n: usize| (0..n).map(|i| write(&format!("{dir}/{i}.txt"), &"x".repeat(i + 1))).collect::<Vec<_>>();
    let cs = commit(&store, REPO, Some(root), "files", [files("few", 5), files("many", 50)].concat()).await;
    let mut asked = Vec::new();
    for (dir, n) in [("few", 5), ("many", 50)] {
        let before = store.db().reads();
        let listed = store.list_tree(REPO, &cs, dir).unwrap().unwrap();
        asked.push(store.db().reads() - before);
        assert_eq!(listed.len(), n);
        for e in listed {
            let i: u64 = e.name.trim_end_matches(".txt").parse().unwrap();
            assert_eq!(e.size, Some(i + 1), "{}", e.path);
        }
    }
    assert_eq!(asked[0], asked[1], "reads for 5 files and for 50");
}

#[tokio::test]
async fn mode_and_binary_conflicts_and_repeated_deletes() {
    let (_d, store, root) = setup().await;
    // Both sides change the mode differently.
    let exec = commit(&store, REPO, Some(root), "exec", vec![chmod("run.sh", "#!/bin/sh\n", Mode::Executable)]).await;
    let link = commit(&store, REPO, Some(root), "link", vec![chmod("run.sh", "#!/bin/sh\n", Mode::Symlink)]).await;
    store.land(REPO, "main", exec).await.unwrap();
    assert_eq!(conflict_kind(store.land(REPO, "main", link).await), ConflictKind::Mode);
    // The same mode change on both sides is fine.
    let exec2 = commit(&store, REPO, Some(root), "exec too", vec![chmod("run.sh", "#!/bin/sh\n", Mode::Executable)]).await;
    store.land(REPO, "main", exec2).await.unwrap();

    // Deleting a file someone else already deleted.
    let rm1 = commit(&store, REPO, Some(root), "rm1", vec![delete("cfg")]).await;
    let rm2 = commit(&store, REPO, Some(root), "rm2", vec![delete("cfg")]).await;
    store.land(REPO, "main", rm1).await.unwrap();
    // Both sides made the same deletion: nothing to conflict about.
    store.land(REPO, "main", rm2).await.unwrap();
    assert_eq!(read(&store, REPO, "main", "cfg").await, None);

    // Binary files can't be merged line by line.
    let b1 = commit(&store, REPO, Some(root), "b1", vec![write("logo.bin", "\0\x01\x03")]).await;
    let b2 = commit(&store, REPO, Some(root), "b2", vec![write("logo.bin", "\0\x01\x04")]).await;
    store.land(REPO, "main", b1).await.unwrap();
    assert_eq!(conflict_kind(store.land(REPO, "main", b2).await), ConflictKind::Content);
    // The conflict leaves main where it was.
    assert_eq!(read(&store, REPO, "main", "logo.bin").await.as_deref(), Some("\0\x01\x03"));
}

#[tokio::test]
async fn merge_commits_only_fast_forward() {
    let (_d, store, root) = setup().await;
    let side = commit(&store, REPO, Some(root), "side", vec![write("s", "s\n")]).await;
    let merge = store
        .create_changeset(REPO, NewChangeset { base: Some(root), other_parents: vec![side], author: sig(), committer: None, message: "merge".into(), edits: vec![write("s", "s\n")] })
        .await
        .unwrap();
    // Main moves first: the merge would need a rebase, which isn't done for merges.
    let other = commit(&store, REPO, Some(root), "other", vec![write("o", "o\n")]).await;
    store.land(REPO, "main", other).await.unwrap();
    match store.land(REPO, "main", merge).await {
        Err(LandError::Other(e)) => assert!(format!("{e:#}").contains("merge"), "{e:#}"),
        Err(LandError::Conflict(_)) => {}
        Ok(l) => panic!("a merge commit landed by rebase: {l:?}"),
    }
    assert_eq!(store.get_ref(REPO, "main").unwrap(), Some(other));
}

/// A git commit with a signature, imported, then landed on a moved main: the rebased commit is
/// new, so the signature (which signed the old bytes) is dropped rather than left invalid.
#[tokio::test]
async fn rebased_commits_drop_signatures_and_imports_are_idempotent() {
    let (_d, store, root) = setup().await;
    let (root_commit, _) = store.derive_git(REPO, &root).unwrap();
    // A blob and a tree with one more file on top of root's tree.
    let blob = b"signed\n".to_vec();
    let blob_id = Oid::hash_object("blob", &blob);
    let (_, root_tree) = store.derive_git(REPO, &root).unwrap();
    let (_, tree_bytes) = store.git_object(REPO, &root_tree).await.unwrap().unwrap();
    let mut entries = code_store::git::parse_tree(&tree_bytes).unwrap();
    entries.push(code_store::git::TreeEntry::file("signed.txt", Mode::Regular, blob_id));
    code_store::git::sort_entries(&mut entries);
    let tree = code_store::git::encode_tree(&entries);
    let tree_id = Oid::hash_object("tree", &tree);
    let commit_text = format!(
        "tree {}\nparent {}\nauthor Ada <ada@x.dev> 1760000000 +0000\ncommitter Ada <ada@x.dev> 1760000000 +0000\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n iQEz\n -----END PGP SIGNATURE-----\n\nsigned work\n",
        tree_id.hex(),
        root_commit.hex()
    );
    let commit_id = Oid::hash_object("commit", commit_text.as_bytes());
    let objects = vec![(Kind::Blob, Bytes::from(blob.clone())), (Kind::Tree, Bytes::from(tree.clone())), (Kind::Commit, Bytes::from(commit_text.clone()))];
    let report = store.import_git(REPO, objects.clone()).await.unwrap();
    assert_eq!(report.commits.len(), 1);
    assert_eq!(report.fallbacks, 0, "a signed commit round-trips by derivation");
    let cs = report.commits[0].1;
    assert_eq!(store.derive_git(REPO, &cs).unwrap().0, commit_id, "byte-exact");
    let (_, raw) = store.git_object(REPO, &commit_id).await.unwrap().unwrap();
    assert_eq!(raw, commit_text.as_bytes());
    // Importing the same objects again changes nothing.
    let again = store.import_git(REPO, objects).await.unwrap();
    assert!(again.commits.is_empty() || again.commits == report.commits, "{:?}", again.commits);
    assert_eq!(store.changeset_of_git(REPO, &commit_id).unwrap(), Some(cs));

    // Main moves; the signed commit lands rebased and unsigned.
    let other = commit(&store, REPO, Some(root), "other", vec![write("o", "o\n")]).await;
    store.land(REPO, "main", other).await.unwrap();
    let l = store.land(REPO, "main", cs).await.unwrap();
    assert!(!l.fast_forward);
    let (_, rebased) = store.git_object(REPO, &l.git_commit).await.unwrap().unwrap();
    let text = String::from_utf8_lossy(&rebased);
    assert!(!text.contains("gpgsig"), "{text}");
    assert!(text.contains("signed work") && text.contains("author Ada <ada@x.dev> 1760000000 +0000"), "{text}");
    // A corrupt object is refused, not half-imported.
    let err = store.import_git(REPO, vec![(Kind::Commit, Bytes::from_static(b"tree nothex\n\nbroken\n"))]).await;
    assert!(err.is_err());
}

#[tokio::test]
async fn blobs_diffs_compare_and_ancestry() {
    let (_d, store, root) = setup().await;
    let id = store.put_blob(REPO, Bytes::from_static(b"hello\n")).await.unwrap();
    assert_eq!(id, Oid::hash_object("blob", b"hello\n"), "blob ids are git blob ids");
    assert!(store.has_blob(REPO, &id).unwrap());
    assert_eq!(store.blob_size(REPO, &id).unwrap(), Some(6));
    assert_eq!(store.get_blob(REPO, &id).await.unwrap().as_deref(), Some(&b"hello\n"[..]));
    let missing = Oid::hash_object("blob", b"nope");
    assert!(!store.has_blob(REPO, &missing).unwrap());
    assert_eq!(store.get_blob(REPO, &missing).await.unwrap(), None);
    // A changeset can reference an uploaded blob directly.
    let with_blob = store
        .create_changeset(REPO, NewChangeset {
            base: Some(root),
            other_parents: vec![],
            author: sig(),
            committer: None,
            message: "by blob".into(),
            edits: vec![(RepoPath::new("hello.txt").unwrap(), Edit::Blob { oid: id, mode: Mode::Regular })],
        })
        .await
        .unwrap();
    let unknown_blob = store
        .create_changeset(REPO, NewChangeset {
            base: Some(root),
            other_parents: vec![],
            author: sig(),
            committer: None,
            message: "missing".into(),
            edits: vec![(RepoPath::new("x").unwrap(), Edit::Blob { oid: missing, mode: Mode::Regular })],
        })
        .await;
    assert!(unknown_blob.is_err(), "a changeset can't point at a blob the repo doesn't have");

    let edited = commit(&store, REPO, Some(with_blob), "edit", vec![write("hello.txt", "hello\nworld\n"), delete("cfg")]).await;
    let diff = store.diff(REPO, &edited).unwrap();
    assert_eq!(diff.len(), 2);
    let hello = diff.iter().find(|d| d.path.as_str() == "hello.txt").unwrap();
    let patch = store.unified_diff(REPO, hello).await.unwrap();
    assert!(patch.contains("+world") && patch.contains(" hello"), "{patch}");
    let cmp = store.compare(REPO, &root, &edited).unwrap();
    let paths: Vec<&str> = cmp.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, ["cfg", "hello.txt"], "compare is the net change");

    assert!(store.is_fp_ancestor(REPO, &root, &edited).unwrap());
    assert!(!store.is_fp_ancestor(REPO, &edited, &root).unwrap());
    let side = commit(&store, REPO, Some(root), "side", vec![write("s", "s\n")]).await;
    let merge = store
        .create_changeset(REPO, NewChangeset { base: Some(edited), other_parents: vec![side], author: sig(), committer: None, message: "m".into(), edits: vec![write("s", "s\n")] })
        .await
        .unwrap();
    assert!(store.is_ancestor(REPO, &side, &merge).unwrap(), "reachable through the second parent");
    assert!(!store.is_fp_ancestor(REPO, &side, &merge).unwrap(), "but not on the first-parent chain");
    assert_eq!(store.resolve(REPO, "cs_ffffffffff").unwrap(), None);
    assert_eq!(store.resolve(REPO, "no-such-branch").unwrap(), None);
    assert!(store.resolve_or_404(REPO, "no-such-branch").unwrap_err().downcast_ref::<code_store::NotFound>().is_some());
}

/// Where two histories meet (`git merge-base`): a branch that merged main meets it at what it
/// merged, not where it was cut; no shared history meets nowhere; past either limit, it's unknown.
#[tokio::test]
async fn where_histories_meet() {
    let (_d, store, root) = setup().await;
    let m1 = commit(&store, REPO, Some(root), "m1", vec![write("m", "1\n")]).await;
    let m2 = commit(&store, REPO, Some(m1), "m2", vec![write("m", "2\n")]).await;
    let m3 = commit(&store, REPO, Some(m2), "m3", vec![write("m", "3\n")]).await;
    let b1 = commit(&store, REPO, Some(m1), "b1", vec![write("b", "1\n")]).await;
    let b2 = store
        .create_changeset(REPO, NewChangeset { base: Some(b1), other_parents: vec![m2], author: sig(), committer: None, message: "merge main".into(), edits: vec![write("m", "2\n")] })
        .await
        .unwrap();
    let b3 = commit(&store, REPO, Some(b2), "b3", vec![write("b", "3\n")]).await;

    let m = store.meet(REPO, &m3, &b3, 100, 1000).unwrap();
    assert_eq!((m.base, m.too_far, m.own, m.theirs), (Some(m2), false, 3, 1), "main has m3 the branch lacks");
    assert_eq!([b3, b2, b1].map(|id| m.a_has(&id)), [Some(false); 3], "the branch's own");
    assert_eq!(m.a_has(&m2), Some(true));
    assert_eq!(store.meet(REPO, &b3, &m3, 100, 1000).unwrap().base, Some(m2), "either way round");
    assert_eq!(store.meet(REPO, &m1, &b3, 100, 1000).unwrap().base, Some(m1), "an ancestor is where they meet");

    // A criss-cross (each side merged the other): the newer of the two common ancestors.
    let merge = |base, other, message: &'static str| {
        let store = store.clone();
        async move { store.create_changeset(REPO, NewChangeset { base: Some(base), other_parents: vec![other], author: sig(), committer: None, message: message.into(), edits: vec![write("x", message)] }).await.unwrap() }
    };
    let (x, y) = (merge(m3, b3, "x").await, merge(b3, m3, "y").await);
    assert_eq!(store.meet(REPO, &x, &y, 100, 1000).unwrap().base, Some(b3));

    let alone = commit(&store, REPO, None, "orphan", vec![write("o", "o\n")]).await;
    let m = store.meet(REPO, &m3, &alone, 100, 1000).unwrap();
    assert_eq!((m.base, m.too_far), (None, false));

    let m = store.meet(REPO, &m3, &b3, 2, 1000).unwrap();
    assert_eq!((m.base, m.too_far), (None, true), "more of the branch's own than the walk takes");
    assert!(store.meet(REPO, &m3, &b3, 100, 3).unwrap().too_far, "more commits in all than the walk reads");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stats_feeds_and_concurrent_refs() {
    let (_d, store, root) = setup().await;
    let mut all = store.subscribe_all();
    store.create_repo("repo_two").unwrap();
    let r2 = commit(&store, "repo_two", None, "two", vec![write("x", "x\n")]).await;
    store.land("repo_two", "main", r2).await.unwrap();
    assert_eq!(all.recv().await.unwrap().repo, "repo_two", "the global feed carries every repo");

    // Landings on different refs of one repo run side by side and all arrive.
    let mut tasks = Vec::new();
    for b in 0..4 {
        let store = store.clone();
        tasks.push(tokio::spawn(async move {
            for i in 0..10 {
                let base = store.get_ref(REPO, &format!("b{b}")).unwrap().unwrap_or(root);
                let c = commit(&store, REPO, Some(base), &format!("b{b}-{i}"), vec![write(&format!("b{b}/{i}"), "x\n")]).await;
                store.land(REPO, &format!("b{b}"), c).await.unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    for b in 0..4 {
        let head = store.get_ref(REPO, &format!("b{b}")).unwrap().unwrap();
        assert_eq!(store.log(REPO, &head, &Default::default()).unwrap().len(), 11);
    }
    let stats = store.stats(REPO).unwrap();
    assert_eq!(stats.landed_total, 40);
    assert_eq!(stats.landed_last_hour, 40);
    assert!(stats.refs >= 5 && stats.blobs >= 3 && stats.changesets >= 41, "{stats:?}");
    let daily = store.land_daily(REPO, 30).unwrap();
    assert_eq!(daily.len(), 30);
    assert_eq!(daily.last().unwrap().1, 40);
    assert!(daily[..29].iter().all(|(_, n)| *n == 0));
    assert!(daily.windows(2).all(|w| w[0].0 < w[1].0), "oldest first");
    let rate = store.land_rate(REPO, 5).unwrap();
    assert_eq!(rate.iter().map(|(_, n)| n).sum::<u64>(), 40);
    assert_eq!(store.queue_depth(REPO), 0, "nothing waiting once landings return");
    assert_eq!(store.stats("repo_two").unwrap().landed_total, 1);
}

/// Squash (GitHub's "Squash and merge"): a branch's commits, a merge of main among them, become one
/// changeset on its base holding what its head has at every path they touched (a file added and
/// removed again leaves nothing), and it lands on a moved main like any change. A branch that
/// changes nothing squashes to its base.
#[tokio::test]
async fn a_branch_squashes_to_one_changeset_with_its_heads_files() {
    let (_d, store, root) = setup().await;
    let c1 = commit(&store, REPO, Some(root), "one", vec![write("a", "1\n"), write("cfg", "b\n")]).await;
    let m1 = commit(&store, REPO, Some(root), "main moves", vec![write("m", "m\n")]).await;
    store.land(REPO, "main", m1).await.unwrap();
    let merged = store
        .create_changeset(REPO, NewChangeset { base: Some(c1), other_parents: vec![m1], author: sig(), committer: None, message: "merge main".into(), edits: vec![write("m", "m\n")] })
        .await
        .unwrap();
    let c2 = commit(&store, REPO, Some(merged), "two", vec![write("a", "2\n"), delete("logo.bin"), write("t", "t\n")]).await;
    let head = commit(&store, REPO, Some(c2), "three", vec![delete("t")]).await;

    let squashed = store.squash(REPO, &head, &root, sig(), &sig(), "Squashed (#1)\n".into()).await.unwrap().unwrap();
    let cs = store.changeset(REPO, &squashed).unwrap().unwrap();
    assert_eq!(cs.parents, vec![root]);
    assert_eq!(String::from_utf8_lossy(&cs.message), "Squashed (#1)\n");
    let files: Vec<String> = cs.files.keys().map(|p| p.to_string()).collect();
    assert_eq!(files, ["a", "cfg", "logo.bin", "m"], "t came and went");
    let at = |rev: &ChangesetId| rev.to_string();
    for path in ["a", "cfg", "m", "logo.bin", "t", "run.sh"] {
        assert_eq!(read(&store, REPO, &at(&squashed), path).await, read(&store, REPO, &at(&head), path).await, "{path}");
    }
    // Main already has `m`: landing takes the rest.
    let landed = store.land(REPO, "main", squashed).await.unwrap();
    let tip = store.get_ref(REPO, "main").unwrap().unwrap();
    assert_eq!(store.changeset(REPO, &tip).unwrap().unwrap().parents, vec![m1], "{landed:?}");
    assert_eq!(read(&store, REPO, "main", "a").await.as_deref(), Some("2\n"));
    // Nothing to squash: the base itself.
    assert_eq!(store.squash(REPO, &root, &root, sig(), &sig(), "x".into()).await.unwrap(), Ok(root));
}

/// Object storage that knows how many reads of it were under way at once, at most.
#[derive(Debug)]
struct Together {
    of: std::sync::Arc<object_store::memory::InMemory>,
    now: AtomicUsize,
    most: std::sync::Arc<AtomicUsize>,
}

impl std::fmt::Display for Together {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "in memory")
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for Together {
    async fn put_opts(&self, at: &object_store::path::Path, p: object_store::PutPayload, o: object_store::PutOptions) -> object_store::Result<object_store::PutResult> {
        self.of.put_opts(at, p, o).await
    }
    async fn put_multipart_opts(&self, at: &object_store::path::Path, o: object_store::PutMultipartOptions) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.of.put_multipart_opts(at, o).await
    }
    async fn get_opts(&self, at: &object_store::path::Path, o: object_store::GetOptions) -> object_store::Result<object_store::GetResult> {
        self.most.fetch_max(self.now.fetch_add(1, SeqCst) + 1, SeqCst);
        // (Long enough for those that are asked for with it.)
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let read = self.of.get_opts(at, o).await;
        self.now.fetch_sub(1, SeqCst);
        read
    }
    fn delete_stream(&self, those: futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>> {
        self.of.delete_stream(those)
    }
    fn list(&self, prefix: Option<&object_store::path::Path>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
        self.of.list(prefix)
    }
    async fn list_with_delimiter(&self, prefix: Option<&object_store::path::Path>) -> object_store::Result<object_store::ListResult> {
        self.of.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &object_store::path::Path, to: &object_store::path::Path, o: object_store::CopyOptions) -> object_store::Result<()> {
        self.of.copy_opts(from, to, o).await
    }
}

/// A diff's files are read together, not one after another: on object storage, where every read
/// takes a while, 100 files took 200 reads' time (a compare of 300 answered in 40 s, 2026-12-25).
/// The patches come in the files' order, and one over the limit has none.
#[tokio::test]
async fn a_diff_of_many_files_reads_them_together() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = std::sync::Arc::new(object_store::memory::InMemory::new());
    let store = code_store::Store::open(dir.path(), pg_storage::Objects::over(bucket.clone(), "in memory")).unwrap();
    store.create_repo(REPO).unwrap();
    let body = |i: usize, last: &str| lines(40, |l| format!("file {i} line {l}")) + last;
    let mut edits: Vec<_> = (0..100).map(|i| write(&format!("src/f{i:03}.txt"), &body(i, "old\n"))).collect();
    edits.push(write("src/large.txt", &"x".repeat(2 << 20)));
    edits.push(write("src/other.txt", "old\n"));
    edits.push(write("src/generated.txt", &lines(6_300, |l| format!("line {l}"))));
    let was = commit(&store, REPO, None, "was", edits).await;
    let mut edits: Vec<_> = (0..100).map(|i| write(&format!("src/f{i:03}.txt"), &body(i, "new\n"))).collect();
    edits.push(write("src/large.txt", &"y".repeat(2 << 20)));
    edits.push(write("src/other.txt", &lines(30_000, |l| format!("now {l}"))));
    edits.push(write("src/generated.txt", &lines(6_300, |l| if l % 3 == 0 { format!("line {l}, again") } else { format!("line {l}") })));
    let now = commit(&store, REPO, Some(was), "now", edits).await;
    // 15 files moved with an edit: what pairs them reads both sides of each.
    let moves = (0..15).flat_map(|i| [delete(&format!("src/f{i:03}.txt")), write(&format!("moved/f{i:03}.txt"), &body(i, "moved\n"))]).collect();
    let moved = commit(&store, REPO, Some(now), "moved", moves).await;

    // Another node, with nothing in its cache.
    let other = || {
        let most = std::sync::Arc::new(AtomicUsize::new(0));
        let objects = pg_storage::Objects::over(std::sync::Arc::new(Together { of: bucket.clone(), now: AtomicUsize::new(0), most: most.clone() }), "counted");
        (code_store::Store::open_db(store.db().clone(), objects).unwrap(), most)
    };
    let (node, most) = other();
    let files = node.compare(REPO, &was, &now).unwrap();
    let patches = node.unified_diffs(REPO, &files, 1 << 20, ()).await.unwrap();
    assert!(most.load(SeqCst) >= 16, "both sides of many files at once, not {} reads", most.load(SeqCst));
    assert_eq!(patches.len(), files.len());
    for (d, p) in files.iter().zip(&patches) {
        match d.path.as_str() {
            "src/large.txt" => assert!(p.is_none(), "over the limit"),
            "src/other.txt" => {
                assert!(p.is_none(), "too different to compare");
                let whole = store.unified_diff(REPO, d).await.unwrap();
                assert!(whole.contains("\n@@ -1,1 +1,30000 @@\n-old\n+now 0\n") && whole.ends_with("+now 29999\n"), "asked for alone, whole");
            }
            "src/generated.txt" => {
                let p = p.as_deref().expect("a large generated file has its diff");
                assert!(p.starts_with("--- a/src/generated.txt\n+++ b/src/generated.txt\n@@ -1,6300 +1,6300 @@\n-line 0\n+line 0, again\n line 1\n line 2\n-line 3\n"));
                assert_eq!(p.lines().skip(3).filter(|l| l.starts_with(['+', '-'])).count(), 4_200, "2,100 edited lines");
            }
            path => {
                let p = p.as_deref().unwrap();
                assert!(p.contains(&format!("+++ b/{path}\n")) && p.contains("-old") && p.contains("+new"), "{path}: {p}");
            }
        }
    }

    let (node, most) = other();
    let files = node.diff(REPO, &moved).unwrap();
    let of = |s| files.iter().filter(|d| d.status == s).filter_map(|d| d.new_oid.or(d.old_oid)).collect::<Vec<_>>();
    let (adds, dels) = (of(code_store::FileStatus::Added), of(code_store::FileStatus::Deleted));
    let pairs = node.similar_pairs(REPO, &adds, &dels, ()).await.unwrap();
    assert_eq!(pairs.len(), 15);
    assert!(most.load(SeqCst) >= 16, "both sides of many moves at once, not {} reads", most.load(SeqCst));
}

/// A node that has read nothing yet asks once for a page of history, however long it is.
#[tokio::test]
async fn a_page_of_history_is_read_at_once() {
    let (d, store, root) = setup().await;
    let mut head = root;
    for n in 0..60 {
        // One in the middle merges a side branch, which isn't on the line.
        let other_parents = if n == 30 { vec![commit(&store, REPO, Some(root), "side", vec![write("s", "s\n")]).await] } else { vec![] };
        let (name, edits) = (if n % 9 == 0 { "Ada" } else { "Bo" }, vec![write(&format!("f{n}"), "x\n")]);
        let author = code_store::Signature::new(name, "a@roll.sh", 1_760_000_000 + n, 0);
        head = store.create_changeset(REPO, NewChangeset { base: Some(head), other_parents, author, committer: None, message: format!("c{n}"), edits }).await.unwrap();
    }
    let page = |s: &code_store::Store, q: &code_store::LogQuery| {
        let p = s.log_page(REPO, &head, q).unwrap();
        (p.items.iter().map(|i| (i.summary.clone(), i.git_commit)).collect::<Vec<_>>(), p.next)
    };
    let of = |limit: usize| code_store::LogQuery { limit, ..Default::default() };
    let hers = code_store::LogQuery { author: Some("ada".into()), ..of(100) };
    let warm: Vec<_> = [of(5), of(50), of(100), hers.clone()].iter().map(|q| page(&store, q)).collect();
    assert_eq!((warm[1].0.len(), warm[2].0.len(), warm[3].0.len()), (50, 61, 7));
    assert!(warm[2].0.iter().all(|(m, git)| m != "side" && git.is_some()) && warm[2].1.is_none());

    let mut store = store;
    let mut asked = Vec::new();
    for (q, warm) in [of(5), of(50), of(100), hers].iter().zip(&warm) {
        store = reopen(d.path(), store);
        let before = store.db().reads();
        assert_eq!(page(&store, q), *warm);
        asked.push(store.db().reads() - before);
    }
    assert!(asked.iter().all(|n| *n == asked[0]), "reads for 5, 50, all and hers: {asked:?}");
}

/// What one walk finds `b` to have alone is what asking for each of its commits finds, on histories with merges either way.
#[tokio::test]
async fn what_one_has_alone_is_found_at_once() {
    for start in 0..6u64 {
        let (_d, store, root) = setup().await;
        let mut dice = start.wrapping_mul(0x9e37_79b9) + 1;
        let mut up_to = |n: usize| {
            dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (dice >> 33) as usize % n
        };
        let (mut a, mut b) = (root, root);
        for n in 0..40 {
            let (tip, other) = if up_to(2) == 0 { (&mut a, b) } else { (&mut b, a) };
            let merges = if up_to(6) == 0 && *tip != other { vec![other] } else { vec![] };
            let new = NewChangeset { base: Some(*tip), other_parents: merges, author: sig(), committer: None, message: format!("{n}"), edits: vec![write(&format!("f{}", n % 5), &format!("{n}\n"))] };
            *tip = store.create_changeset(REPO, new).await.unwrap();
            let met = store.meet(REPO, &a, &b, 1000, 10_000).unwrap();
            let mut alone: Vec<ChangesetId> = met.of_b_alone().copied().collect();
            alone.sort();
            // All of b's history, asked one by one.
            let (mut seen, mut next) = (std::collections::BTreeSet::new(), vec![b]);
            while let Some(id) = next.pop() {
                if seen.insert(id) {
                    next.extend(store.meta(REPO, &id).unwrap().unwrap().cs.parents.iter().copied());
                }
            }
            let lacks: Vec<ChangesetId> = seen.into_iter().filter(|id| !store.is_ancestor(REPO, id, &a).unwrap()).collect();
            assert_eq!(alone, lacks, "history {start}, step {n}");
        }
    }
}
