//! A made-up engine over the socket, with real files: what it was told is safe must be there for
//! the next owner, whatever happened to this one.

use futures::StreamExt;
use object_store::memory::InMemory;
use object_store::path::Path as ObjPath;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult,
};
use pg_remote::{Loaded, Options, Remote, fork, gc, history};
use pg_storage::Objects;
use rand::rngs::StdRng;
use rand::{Rng, RngCore, SeedableRng};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

const PREFIX: &str = "pg/ep_1";

/// Object storage that can be told to misbehave.
#[derive(Debug, Default)]
struct Flaky {
    inner: InMemory,
    /// Every nth write is stored and its answer lost (0: none).
    lose: AtomicUsize,
    writes: AtomicUsize,
    /// Records take a moment to write, as anywhere but in memory.
    slow_log: AtomicBool,
    /// Writes of checkpoints wait while this is set.
    hold_checkpoints: AtomicBool,
    down: AtomicBool,
    /// Listings leave out the record before the last, as one taken while they were written may.
    torn_lists: AtomicBool,
}

impl std::fmt::Display for Flaky {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "flaky")
    }
}

fn broken() -> object_store::Error {
    object_store::Error::Generic { store: "flaky", source: "no answer".into() }
}

#[async_trait::async_trait]
impl ObjectStore for Flaky {
    async fn put_opts(&self, at: &ObjPath, data: PutPayload, opts: PutOptions) -> object_store::Result<PutResult> {
        while at.as_ref().contains("/ckpt/") && self.hold_checkpoints.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if at.as_ref().contains("/log/") && self.slow_log.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if self.down.load(Ordering::Relaxed) {
            return Err(broken());
        }
        assert!(!at.as_ref().contains("/log/") || matches!(opts.mode, PutMode::Create), "a record is only ever created");
        let r = self.inner.put_opts(at, data, opts).await?;
        let (n, lose) = (self.writes.fetch_add(1, Ordering::Relaxed), self.lose.load(Ordering::Relaxed));
        if lose > 0 && n % lose == lose - 1 { Err(broken()) } else { Ok(r) }
    }
    async fn put_multipart_opts(&self, at: &ObjPath, opts: PutMultipartOptions) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(at, opts).await
    }
    async fn get_opts(&self, at: &ObjPath, opts: GetOptions) -> object_store::Result<GetResult> {
        self.inner.get_opts(at, opts).await
    }
    fn delete_stream(&self, at: futures::stream::BoxStream<'static, object_store::Result<ObjPath>>) -> futures::stream::BoxStream<'static, object_store::Result<ObjPath>> {
        self.inner.delete_stream(at)
    }
    fn list(&self, prefix: Option<&ObjPath>) -> futures::stream::BoxStream<'static, object_store::Result<ObjectMeta>> {
        let all = self.inner.list(prefix);
        if !self.torn_lists.load(Ordering::Relaxed) || prefix.is_none_or(|p| !p.as_ref().ends_with("log")) {
            return all;
        }
        futures::stream::once(async move {
            let mut all: Vec<_> = all.collect().await;
            all.sort_by_key(|o| o.as_ref().map(|o| o.location.to_string()).ok());
            drop(all.remove(all.len().saturating_sub(2)));
            futures::stream::iter(all)
        })
        .flatten()
        .boxed()
    }
    async fn list_with_delimiter(&self, prefix: Option<&ObjPath>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &ObjPath, to: &ObjPath, opts: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

struct Bucket(Arc<Flaky>);

impl Bucket {
    fn new() -> Bucket {
        Bucket(Arc::default())
    }
    fn objects(&self) -> Objects {
        Objects::over(self.0.clone(), "test")
    }
}

fn options() -> Options {
    Options { checkpoint_records: 20, give_up: Duration::from_secs(5), ..Options::default() }
}

/// What a file has: as synced last, as written now, and what it had in between (a checkpoint may
/// have read that).
#[derive(Clone, Debug, Default)]
struct Content {
    id: u64,
    synced: Vec<u8>,
    now: Vec<u8>,
    between: Vec<Vec<u8>>,
    dirty: Vec<(u64, u64)>,
}

struct Engine {
    dir: tempfile::TempDir,
    root: PathBuf,
    remote: Arc<Remote>,
    conn: BufReader<UnixStream>,
    files: BTreeMap<String, Content>,
}

impl Engine {
    async fn start(bucket: &Bucket, opts: Options) -> Engine {
        let dir = tempfile::tempdir().unwrap();
        let remote = Remote::open(bucket.objects(), PREFIX, &dir.path().join("data"), opts).await.unwrap();
        let socket = dir.path().join("s");
        tokio::spawn(remote.clone().serve(tokio::net::UnixListener::bind(&socket).unwrap()));
        let conn = BufReader::new(UnixStream::connect(&socket).unwrap());
        let root = remote.root().to_path_buf();
        Engine { dir, root, remote, conn, files: BTreeMap::new() }
    }

    fn connect(&self) -> BufReader<UnixStream> {
        BufReader::new(UnixStream::connect(self.dir.path().join("s")).unwrap())
    }

    fn try_call(&mut self, call: Value) -> Result<Value, String> {
        exchange(&mut self.conn, call)
    }

    fn call(&mut self, call: Value) -> Value {
        self.try_call(call).unwrap()
    }

    fn create(&mut self, name: &str) {
        std::fs::write(self.root.join(name), b"").unwrap();
        let id = self.call(json!({ "open": { "path": self.root.join(name), "truncate": true } }))["id"].as_u64().unwrap();
        self.files.insert(name.into(), Content { id, ..Content::default() });
    }

    fn write(&mut self, name: &str, off: u64, data: &[u8]) {
        std::fs::File::options().write(true).open(self.root.join(name)).unwrap().write_all_at(data, off).unwrap();
        let f = self.files.get_mut(name).unwrap();
        let end = off as usize + data.len();
        f.between.push(f.now.clone());
        f.now.resize(f.now.len().max(end), 0);
        f.now[off as usize..end].copy_from_slice(data);
        f.dirty.push((off, end as u64));
    }

    fn try_sync(&mut self, name: &str) -> Result<(), String> {
        let f = self.files.get_mut(name).unwrap();
        let (id, ranges) = (f.id, std::mem::take(&mut f.dirty));
        self.try_call(json!({ "sync": { "id": id, "ranges": ranges } }))?;
        let f = self.files.get_mut(name).unwrap();
        f.synced = f.now.clone();
        f.between.clear();
        Ok(())
    }

    fn sync(&mut self, name: &str) {
        self.try_sync(name).unwrap();
    }

    fn sync_dir(&mut self) {
        let root = self.root.clone();
        self.call(json!({ "sync_dir": { "path": root } }));
    }

    fn rename(&mut self, from: &str, to: &str) {
        std::fs::rename(self.root.join(from), self.root.join(to)).unwrap();
        self.call(json!({ "rename": { "from": self.root.join(from), "to": self.root.join(to) } }));
        let f = self.files.remove(from).unwrap();
        self.files.insert(to.into(), f);
    }

    fn remove(&mut self, name: &str) {
        std::fs::remove_file(self.root.join(name)).unwrap();
        self.call(json!({ "remove": { "path": self.root.join(name) } }));
        self.files.remove(name);
    }

    /// The files under `root` are the ones this engine had, each byte as synced last or as
    /// written after that.
    fn check(&self, root: &Path) {
        let mut found = BTreeMap::new();
        list(root, root, &mut found);
        assert_eq!(found.keys().collect::<Vec<_>>(), self.files.keys().collect::<Vec<_>>());
        for (name, data) in &found {
            let f = &self.files[name];
            assert!(data.len() >= f.synced.len() && data.len() <= f.now.len(), "{name}: {} bytes, synced {}, written {}", data.len(), f.synced.len(), f.now.len());
            for (i, b) in data.iter().enumerate() {
                let had = |v: &Vec<u8>| v.get(i).copied().unwrap_or(0) == *b;
                assert!(had(&f.synced) || had(&f.now) || f.between.iter().any(had), "{name}: byte {i}");
            }
        }
    }
}

fn exchange(conn: &mut BufReader<UnixStream>, call: Value) -> Result<Value, String> {
    let mut line = call.to_string();
    line.push('\n');
    conn.get_mut().write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    conn.read_line(&mut answer).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&answer).map_err(|e| e.to_string())?;
    v["error"].as_str().map_or(Ok(v.clone()), |e| Err(e.to_string()))
}

fn list(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            list(root, &p, out);
        } else {
            out.insert(p.strip_prefix(root).unwrap().to_str().unwrap().into(), std::fs::read(&p).unwrap());
        }
    }
}

fn some(rng: &mut StdRng, max: usize) -> Vec<u8> {
    let n = rng.gen_range(1..max);
    let mut data = vec![0u8; n];
    // (Zeroes too: space taken ahead.)
    if rng.gen_bool(0.8) {
        rng.fill_bytes(&mut data);
    }
    data
}

/// Random work of an engine that is cut off at random, over and over: the next owner has all it
/// was promised. Answers of object storage get lost on the way.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_synced_is_there_for_the_next_owner() {
    let seeds = std::env::var("SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(12);
    for seed in 0..seeds {
        let mut rng = StdRng::seed_from_u64(seed);
        let bucket = Bucket::new();
        bucket.0.lose.store(if seed % 3 == 0 { 7 } else { 0 }, Ordering::Relaxed);
        let mut e = Engine::start(&bucket, options()).await;
        let mut made = 0;
        for _ in 0..6 {
            for _ in 0..rng.gen_range(5..120) {
                let names: Vec<String> = e.files.keys().cloned().collect();
                let any = (!names.is_empty()).then(|| names[rng.gen_range(0..names.len())].clone());
                match (rng.gen_range(0..12), any) {
                    (0..=1, _) | (_, None) => {
                        made += 1;
                        e.create(&format!("f{made}"));
                    }
                    (2..=5, Some(n)) => {
                        let off = rng.gen_range(0..=e.files[&n].now.len() as u64);
                        let big = if rng.gen_bool(0.05) { 3 << 20 } else { 30_000 };
                        e.write(&n, off, &some(&mut rng, big));
                    }
                    (6..=9, Some(n)) => e.sync(&n),
                    (10, Some(n)) => {
                        made += 1;
                        // Onto another file, or a new name.
                        let to = if rng.gen_bool(0.5) { names[rng.gen_range(0..names.len())].clone() } else { format!("f{made}") };
                        if to != n {
                            e.rename(&n, &to);
                        }
                    }
                    (_, Some(n)) => e.remove(&n),
                }
            }
            if rng.gen_bool(0.3) {
                e.remote.close().await.unwrap();
            } else {
                e.sync_dir();
            }
            // The old one is still there, and is refused.
            let next = Engine::start(&bucket, options()).await;
            e.check(&next.root);
            let mut after = BTreeMap::new();
            list(&next.root, &next.root, &mut after);
            let mut old = std::mem::replace(&mut e, next);
            std::fs::write(old.root.join("late"), b"x").unwrap();
            let path = old.root.join("late");
            old.try_call(json!({ "sync_path": { "path": path } })).unwrap_err();
            for (name, data) in after {
                let id = e.call(json!({ "open": { "path": e.root.join(&name), "truncate": false } }))["id"].as_u64().unwrap();
                e.files.insert(name, Content { id, synced: data.clone(), now: data, ..Content::default() });
            }
        }
    }
}

/// Commits go on while checkpoints are written, from many threads at once, and share records.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_commit_at_once_while_checkpoints_are_written() {
    let bucket = Bucket::new();
    bucket.0.slow_log.store(true, Ordering::Relaxed);
    let e = Engine::start(&bucket, options()).await;
    let acked: Vec<_> = (0..8)
        .map(|t| {
            let (mut conn, path) = (e.connect(), e.root.join(format!("wal{t}")));
            std::thread::spawn(move || {
                let f = std::fs::File::create(&path).unwrap();
                let id = exchange(&mut conn, json!({ "open": { "path": path, "truncate": true } })).unwrap()["id"].as_u64().unwrap();
                for i in 0..300u64 {
                    f.write_all_at(&(i + 1).to_le_bytes(), i * 8).unwrap();
                    exchange(&mut conn, json!({ "sync": { "id": id, "ranges": [[i * 8, i * 8 + 8]] } })).unwrap();
                }
            })
        })
        .collect();
    for t in acked {
        tokio::task::spawn_blocking(move || t.join().unwrap()).await.unwrap();
    }
    let records = bucket.objects().list(&format!("{PREFIX}/log")).await.unwrap().len();
    assert!(records < 2000, "{records} records for 2,400 commits");
    let l = Loaded::read(&bucket.objects(), PREFIX, None).await.unwrap();
    assert!(l.checkpoint > 0);
    let to = tempfile::tempdir().unwrap();
    l.write_to(&bucket.objects(), to.path()).await.unwrap();
    let whole: Vec<u8> = (1..=300u64).flat_map(u64::to_le_bytes).collect();
    for t in 0..8 {
        assert_eq!(std::fs::read(to.path().join(format!("wal{t}"))).unwrap(), whole);
    }
}

/// A checkpoint whose directory was taken over meanwhile never counts: it may hold bytes the new
/// owner doesn't have.
#[tokio::test(flavor = "multi_thread")]
async fn a_checkpoint_finished_after_a_takeover_does_not_count() {
    let bucket = Bucket::new();
    let mut old = Engine::start(&bucket, options()).await;
    old.create("wal");
    old.write("wal", 0, b"kept");
    old.sync("wal");
    // Written, never synced: only a checkpoint could have it.
    old.write("wal", 4, b"never acknowledged");
    bucket.0.hold_checkpoints.store(true, Ordering::Relaxed);
    let checkpoint = tokio::spawn({
        let r = old.remote.clone();
        async move { r.checkpoint().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut new = Engine::start(&bucket, options()).await;
    assert_eq!(std::fs::read(new.root.join("wal")).unwrap(), b"kept");
    bucket.0.hold_checkpoints.store(false, Ordering::Relaxed);
    checkpoint.await.unwrap().unwrap_err();
    assert_eq!(bucket.objects().list(&format!("{PREFIX}/ckpt")).await.unwrap().len(), 1);
    new.create("other");
    new.sync_dir();
    let third = Engine::start(&bucket, options()).await;
    assert_eq!(std::fs::read(third.root.join("wal")).unwrap(), b"kept");
    assert!(third.root.join("other").exists());
    assert!(tokio::time::timeout(Duration::from_secs(5), old.remote.failed()).await.unwrap().contains("another server"));
}

/// A database is taken over while its owner still writes: the listing of its log can have a record
/// and not the one before it, which is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_with_a_hole_is_no_hole_in_the_log() {
    let bucket = Bucket::new();
    let mut old = Engine::start(&bucket, options()).await;
    old.create("wal");
    for i in 0..5 {
        old.write("wal", i, b"x");
        old.sync("wal");
    }
    bucket.0.torn_lists.store(true, Ordering::Relaxed);
    let new = Engine::start(&bucket, options()).await;
    assert_eq!(std::fs::read(new.root.join("wal")).unwrap(), b"xxxxx");
}

/// A server cut off while it claimed several numbers of the log left some of them out: the next
/// one starts from what comes before, and goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_cut_off_leaves_nothing_broken() {
    let bucket = Bucket::new();
    let mut old = Engine::start(&bucket, options()).await;
    old.create("wal");
    old.write("wal", 0, b"kept");
    old.sync("wal");
    let log = || async { bucket.objects().list(&format!("{PREFIX}/log")).await.unwrap().len() as u64 };
    let claim = pg_remote::record::Header { format: pg_remote::record::FORMAT, owner: "cut off".into(), claim: true, ..Default::default() };
    let key = format!("{PREFIX}/log/{:016x}", log().await + 3);
    bucket.objects().put_new(&key, pg_remote::record::encode(&claim, &[]).unwrap().into()).await.unwrap().unwrap();
    for i in 0..4 {
        let mut next = Engine::start(&bucket, options()).await;
        let mut wal = std::fs::read(next.root.join("wal")).unwrap();
        assert_eq!(wal.len(), 4 + i);
        wal.push(b'x');
        let open = json!({ "open": { "path": next.root.join("wal"), "truncate": false } });
        let id = next.call(open)["id"].as_u64().unwrap();
        next.files.insert("wal".into(), Content { id, ..Content::default() });
        next.write("wal", 0, &wal);
        next.sync("wal");
    }
}

/// A server that never stops writing is taken over all the same, and has all it was told.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_that_never_pauses_is_taken_over() {
    let bucket = Bucket::new();
    let mut old = Engine::start(&bucket, options()).await;
    old.create("wal");
    old.sync_dir();
    let writing = tokio::task::spawn_blocking(move || {
        let mut n = 0;
        loop {
            old.write("wal", n, b"x");
            match old.try_sync("wal") {
                Ok(()) => n += 1,
                Err(_) => return (old, n),
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let new = Engine::start(&bucket, options()).await;
    let (_old, told) = tokio::time::timeout(Duration::from_secs(30), writing).await.expect("the old one was refused").unwrap();
    let kept = std::fs::read(new.root.join("wal")).unwrap().len() as u64;
    assert!(told > 0 && (told..=told + 1).contains(&kept), "{kept} kept, {told} told");
}

/// Object storage gone for a moment holds a commit up; gone for good, it fails it and everything
/// after.
#[tokio::test(flavor = "multi_thread")]
async fn storage_that_is_away() {
    let bucket = Bucket::new();
    let mut e = Engine::start(&bucket, Options { give_up: Duration::from_secs(2), ..options() }).await;
    e.create("a");
    e.write("a", 0, b"one");
    bucket.0.down.store(true, Ordering::Relaxed);
    let flaky = bucket.0.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        flaky.down.store(false, Ordering::Relaxed);
    });
    e.sync("a");
    bucket.0.down.store(true, Ordering::Relaxed);
    e.write("a", 0, b"two");
    e.try_sync("a").unwrap_err();
    bucket.0.down.store(false, Ordering::Relaxed);
    e.try_sync("a").unwrap_err();
    let next = Engine::start(&bucket, options()).await;
    e.files.get_mut("a").unwrap().synced = b"one".to_vec();
    e.check(&next.root);
}

/// Restores go back to a moment within the history, and what no restore needs goes; the numbers
/// of claims stay taken.
#[tokio::test(flavor = "multi_thread")]
async fn history_is_kept_and_then_cleared() {
    let bucket = Bucket::new();
    let objects = bucket.objects();
    let mut e = Engine::start(&bucket, options()).await;
    e.create("big");
    e.write("big", 0, &vec![7; 2 << 20]);
    e.sync("big");
    e.create("a");
    e.write("a", 0, b"then");
    e.sync("a");
    e.remote.checkpoint().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let then = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    tokio::time::sleep(Duration::from_millis(5)).await;
    e.write("a", 0, b"now!");
    e.sync("a");
    e.remove("big");
    e.sync_dir();
    e.remote.checkpoint().await.unwrap();
    e.write("a", 4, b" and later");
    e.sync("a");

    let at = async |until| {
        let to = tempfile::tempdir().unwrap();
        Loaded::read(&objects, PREFIX, until).await.unwrap().write_to(&objects, to.path()).await.unwrap();
        (std::fs::read_to_string(to.path().join("a")).unwrap(), to.path().join("big").exists())
    };
    assert_eq!(at(Some(then)).await, ("then".into(), true));
    assert_eq!(at(None).await, ("now! and later".into(), false));
    // Nothing is old enough yet.
    let hour = Duration::from_secs(3600);
    assert_eq!(gc::collect(&objects, PREFIX, hour, then).await.unwrap(), gc::Cleared::default());
    let cleared = gc::collect(&objects, PREFIX, hour, then + 7_200_000).await.unwrap();
    assert_eq!((cleared.checkpoints, cleared.objects), (1, 0), "an object may still be on its way into a record for a day");
    assert!(cleared.records > 0);
    assert!(objects.exists(&format!("{PREFIX}/log/{:016x}", 1)).await.unwrap(), "the claim's number stays taken");
    assert_eq!(at(None).await, ("now! and later".into(), false));
    let next = Engine::start(&bucket, options()).await;
    e.check(&next.root);
}

/// A fork has what its source had at that moment, and the two share nothing from then on.
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_is_a_directory_of_its_own() {
    let bucket = Bucket::new();
    let objects = bucket.objects();
    let (branch, earlier) = ("pg/ep_2", "pg/ep_3");
    assert_eq!(history(&objects, PREFIX).await.unwrap(), None);
    let mut e = Engine::start(&bucket, options()).await;
    let started = history(&objects, PREFIX).await.unwrap().unwrap();
    let big: Vec<u8> = (0..9 << 20).map(|i: u32| (i % 251) as u8 + 1).collect();
    e.create("big");
    e.write("big", 0, &big);
    e.sync("big");
    e.create("a");
    e.write("a", 0, b"then");
    e.sync("a");
    e.remote.checkpoint().await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let then = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    tokio::time::sleep(Duration::from_millis(5)).await;
    e.write("a", 0, b"now!");
    e.write("big", 4, b"changed");
    e.sync("a");
    e.sync("big");

    fork(&objects, PREFIX, branch, None).await.unwrap();
    fork(&objects, PREFIX, earlier, Some(then)).await.unwrap();
    assert!(fork(&objects, PREFIX, branch, None).await.is_err(), "never over another directory");
    // The source goes on, and goes.
    e.write("a", 0, b"on..");
    e.sync("a");
    assert_eq!(history(&objects, PREFIX).await.unwrap(), Some(started));
    e.remote.close().await.unwrap();
    objects.delete_prefix(PREFIX).await.unwrap();

    let mut changed = big.clone();
    changed[4..11].copy_from_slice(b"changed");
    for (prefix, a, big) in [(branch, "now!", &changed), (earlier, "then", &big)] {
        for _ in 0..2 {
            let dir = tempfile::tempdir().unwrap();
            let owned = Remote::open(objects.clone(), prefix, &dir.path().join("data"), options()).await.unwrap();
            assert_eq!(std::fs::read_to_string(owned.root().join("a")).unwrap(), a);
            assert!(std::fs::read(owned.root().join("big")).unwrap() == *big);
            owned.close().await.unwrap();
        }
        assert!(history(&objects, prefix).await.unwrap().unwrap() > then);
    }
}
