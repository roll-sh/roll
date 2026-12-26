//! Not for main: what other requests wait while an index is copied and taken over, and how long that takes.

mod common;

use code_control::ai::index_copy::IndexCopies;
use code_control::{Code, Config, Databases};
use futures::StreamExt;
use object_store::{ObjectStore, ObjectStoreExt};
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn files(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let (path, kind) = (e.path(), e.file_type().unwrap());
        if kind.is_dir() {
            files(&path, root, out);
        } else if kind.is_file()
            && e.metadata().unwrap().len() <= 1 << 20
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            out.push((path.strip_prefix(root).unwrap().to_str().unwrap().to_string(), text));
        }
    }
}

struct Node {
    code: Arc<Code>,
    app: common::App,
    home: tempfile::TempDir,
}

const REPO: &str = "/v1/code/repos/acme/big";
const SMALL: &str = "/v1/code/repos/acme/small";

fn status(name: &str) -> String {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find(|l| l.starts_with(name)).unwrap_or_default().split_whitespace().skip(1).collect::<Vec<_>>().join(" ")
}

impl Node {
    async fn land(&self, repo: &str, files: Map<String, Value>) {
        let (s, v) = self.app.req("POST", &format!("{repo}/land"), Some(json!({ "message": "files", "files": files })), None).await;
        assert!(s.is_success(), "{s} {v}");
    }

    /// Reads and small landings in another repository, until `work` is over.
    async fn beside(self: &Arc<Self>, what: &str, work: impl Future<Output = ()>) {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        let (n, over) = (self.clone(), Arc::new(AtomicBool::new(false)));
        let o = over.clone();
        let asking = tokio::spawn(async move {
            let (mut reads, mut lands) = (Vec::new(), Vec::new());
            while !o.load(Ordering::Relaxed) {
                for _ in 0..4 {
                    let t = Instant::now();
                    n.app.ok("GET", REPO, None).await;
                    reads.push(t.elapsed());
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let t = Instant::now();
                n.land(SMALL, Map::from_iter([("a.txt".to_string(), json!({ "content": format!("{t:?}") }))])).await;
                lands.push(t.elapsed());
            }
            (reads, lands)
        });
        let t = Instant::now();
        work.await;
        let took = t.elapsed();
        over.store(true, Ordering::Relaxed);
        let (reads, lands) = asking.await.unwrap();
        let of = |mut v: Vec<Duration>| {
            v.sort();
            format!("{} middle {:.1?} 99% {:.1?} worst {:.1?}", v.len(), v[v.len() / 2], v[v.len() * 99 / 100], v[v.len() - 1])
        };
        println!("{what}: {took:.1?}; reads {}; landings {}; memory now {}, most {}", of(reads), of(lands), status("VmRSS"), status("VmHWM"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn measure() {
    let (dir, from) = (tempfile::tempdir().unwrap(), std::env::var("MEASURE").unwrap());
    let start = Instant::now();
    let bucket = Arc::new(object_store::memory::InMemory::new());
    let open = |f: &str| code_sql::Db::open_sqlite(&dir.path().join(f), code_sql::SqliteOptions::default()).unwrap();
    let (store, control) = (open("code.db"), open("control.db"));
    let node = |id: &str, slow: bool| {
        let home = tempfile::tempdir().unwrap();
        let mut config = Config::local(home.path().to_path_buf());
        config.review.secret_key = Some(common::HARNESS_SECRET_KEY.into());
        let often = Duration::from_millis(100);
        config.review.index_copies = IndexCopies { first: often, look: often, behind: 1_000_000, ..Default::default() };
        let mut cluster = roll_cluster::ClusterConfig::for_tests(id, "http://127.0.0.1:9", b"cluster test secret, 32 bytes!!!");
        // As long as a server's own: a slow disk isn't a server that's gone.
        (cluster.node_ttl, cluster.lease_ttl, cluster.lease_margin) = (Duration::from_secs(20), Duration::from_secs(30), Duration::from_secs(5));
        config.cluster = Some(cluster);
        config.cluster_single_host = true;
        let calls = ThrottleConfig { wait_get_per_call: Duration::from_millis(25), wait_put_per_call: Duration::from_millis(50), ..Default::default() };
        let objects = match slow {
            true => pg_storage::Objects::over(Arc::new(ThrottledStore::new(bucket.clone(), calls)), "slow"),
            false => pg_storage::Objects::over(bucket.clone(), "memory"),
        };
        let code = Code::open_on(config, objects, Databases { store: store.clone(), control: control.clone(), cluster: None }).unwrap();
        let router = code_control::api::router(code.clone());
        Arc::new(Node { code: code.clone(), app: common::App { code, router, dir: tempfile::tempdir().unwrap() }, home })
    };
    let mut all = Vec::new();
    files(Path::new(&from), Path::new(&from), &mut all);
    println!("{} files, {} MB; 25 ms a read, 50 ms a write", all.len(), all.iter().map(|f| f.1.len()).sum::<usize>() >> 20);
    let up = async |n: &Arc<Node>| {
        for _ in 0..600 {
            if n.app.req("GET", REPO, None, None).await.0.is_success() && n.app.req("GET", SMALL, None, None).await.0.is_success() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("it doesn't answer");
    };
    {
        let n = node("n-0", false);
        tokio::time::sleep(Duration::from_secs(3)).await;
        n.app.repo("acme", "big").await;
        n.app.repo("acme", "small").await;
        let (mut some, mut bytes) = (Map::new(), 0);
        for (i, (path, text)) in all.iter().enumerate() {
            bytes += text.len();
            some.insert(path.clone(), json!({ "content": text }));
            if some.len() == 400 || bytes > 4 << 20 || i + 1 == all.len() {
                bytes = 0;
                n.land(REPO, std::mem::take(&mut some)).await;
            }
        }
        n.code.drain(Duration::from_secs(30)).await;
    }
    println!("{:.0?} so far: everything landed", start.elapsed());
    let one = node("n-1", true);
    up(&one).await;
    let r = one.code.find_repo("acme", "big").unwrap();
    let index = |n: &Arc<Node>| {
        let (n, r) = (n.clone(), r.clone());
        async move { n.code.index_repo(&r).await.unwrap() }
    };
    one.beside("nothing going on", tokio::time::sleep(Duration::from_secs(20))).await;
    one.beside("built", index(&one)).await;
    let size: u64 = std::fs::read_dir(one.home.path().join("code/index")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    println!("the index: {} MB on disk", size >> 20);
    assert!(size > 100 << 20, "the build stopped early");
    tokio::time::sleep(Duration::from_secs(5)).await;
    let current = object_store::path::Path::from(format!("code/index/{}/v{}/current", r.id, code_index::FORMAT));
    one.beside("copied", async {
        one.code.start_reviewer();
        while bucket.head(&current).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let kept = bucket.list(Some(&object_store::path::Path::from(format!("code/index/{}", r.id)))).fold((0, 0), |(n, b), o| async move { (n + 1, b + o.unwrap().size) }).await;
    println!("the copy: {} objects, {} MB", kept.0, kept.1 >> 20);
    one.code.drain(Duration::from_secs(30)).await;

    let two = node("n-2", true);
    up(&two).await;
    // Whatever it began by itself is over first.
    index(&two).await;
    let mut before = 0;
    for behind in [0, 100, 1_000, 10_000] {
        let some: Vec<_> = all.iter().take(behind).skip(before).collect();
        for part in some.chunks(400) {
            two.land(REPO, part.iter().map(|(p, t)| (p.clone(), json!({ "content": format!("{t}\n") }))).collect()).await;
        }
        before = behind.max(before);
        println!("{:.0?} so far: {behind} landed again", start.elapsed());
        let (i, id) = (two.code.ai.index.clone().unwrap(), r.id.clone());
        tokio::task::spawn_blocking(move || i.remove(&id)).await.unwrap();
        two.beside(&format!("taken over, {} files behind", behind.min(all.len())), index(&two)).await;
    }
}
