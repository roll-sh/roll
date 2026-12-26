//! Not for main: how long searches of a large repository take when each read of a file takes 25 ms.

mod common;

use axum::Router;
use code_control::{Code, Config};
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const READ: Duration = Duration::from_millis(25);

fn files(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let (path, kind) = (e.path(), e.file_type().unwrap());
        if kind.is_dir() {
            files(&path, root, out);
        } else if kind.is_file() && e.metadata().unwrap().len() <= 1 << 20 {
            if let Ok(text) = std::fs::read_to_string(&path) {
                out.push((path.strip_prefix(root).unwrap().to_str().unwrap().to_string(), text));
            }
        }
    }
}

struct Node {
    code: Arc<Code>,
    app: common::App,
}

fn node(home: &Path, objects: pg_storage::Objects) -> Node {
    let mut config = Config::local(home.to_path_buf());
    config.review.secret_key = Some(common::HARNESS_SECRET_KEY.into());
    config.search_index_wait_ms = 1_000;
    let code = Code::open(config, objects).unwrap();
    let router: Router = code_control::api::router(code.clone());
    Node { code: code.clone(), app: common::App { code, router, dir: tempfile::tempdir().unwrap() } }
}

const REPO: &str = "/v1/code/repos/acme/big";

async fn search(n: &Node, q: &str, more: &str) -> (Duration, bool, Value) {
    let t = Instant::now();
    let (s, v) = n.app.req("GET", &format!("{REPO}/search?q={}&context=2{more}", q.replace(' ', "+")), None, None).await;
    (t.elapsed(), s.is_success(), v)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn measure() {
    let (dir, from) = (tempfile::tempdir().unwrap(), std::env::var("MEASURE").unwrap());
    let bucket = Arc::new(object_store::memory::InMemory::new());
    let fast = || pg_storage::Objects::over(bucket.clone(), "memory");
    let slow = || pg_storage::Objects::over(Arc::new(ThrottledStore::new(bucket.clone(), ThrottleConfig { wait_get_per_call: READ, ..Default::default() })), "slow");
    let mut all = Vec::new();
    files(Path::new(&from), Path::new(&from), &mut all);
    println!("{} files, {} MB, {READ:?} a read", all.len(), all.iter().map(|f| f.1.len()).sum::<usize>() >> 20);
    let head = {
        let n = node(dir.path(), fast());
        n.app.repo("acme", "big").await;
        let (mut some, mut bytes) = (Map::new(), 0);
        for (i, (path, text)) in all.iter().enumerate() {
            bytes += text.len();
            some.insert(path.clone(), json!({ "content": text }));
            if some.len() == 400 || bytes > 4 << 20 || i + 1 == all.len() {
                let files = std::mem::take(&mut some);
                bytes = 0;
                let (s, v) = n.app.req("POST", &format!("{REPO}/land"), Some(json!({ "message": "files", "files": files })), None).await;
                assert!(s.is_success(), "{s} {v}");
            }
        }
        // A change that touches every 15th file.
        let files: Map<String, Value> = all.iter().step_by(15).map(|(p, t)| (p.clone(), json!({ "content": format!("{t}\n") }))).collect();
        println!("a change of {} files", files.len());
        let c = n.app.ok("POST", &format!("{REPO}/changes"), Some(json!({ "title": "t", "message": "t", "base": "main", "files": files }))).await;
        c["head"].as_str().unwrap().to_string()
    };

    let n = node(dir.path(), slow());
    let t = Instant::now();
    let mut longest = Duration::ZERO;
    while !search(&n, "fn", "&limit=1").await.1 {
        for _ in 0..20 {
            let t = Instant::now();
            n.app.ok("GET", REPO, None).await;
            longest = longest.max(t.elapsed());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let stats = {
        let r = n.code.find_repo("acme", "big").unwrap();
        n.code.ai.index.as_ref().unwrap().repo(&r.id).unwrap().stats().unwrap()
    };
    let size: u64 = std::fs::read_dir(dir.path().join("code/index")).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum();
    println!("first build: {:.0?}; longest answer of another request {longest:.1?}; index {} MB on disk; {stats:?}", t.elapsed(), size >> 20);
    drop(n);

    for (what, more) in [("main", String::new()), ("change", format!("&rev={head}"))] {
        for q in ["fn advance", "BuildKit", "retry after", "materialize", "pointer", "folder", "return Ok(())", "zqxjkv", "the"] {
            // A server that has read nothing yet.
            let n = node(dir.path(), slow());
            let (first, ok, v) = search(&n, q, &more).await;
            assert!(ok, "{v}");
            let (again, _, _) = search(&n, q, &more).await;
            let (mut found, mut calls, mut next) = (v["matches"].as_array().unwrap().len(), 1, v["next"].clone());
            while found < 100 && next.is_string() {
                let part = search(&n, q, &format!("{more}&after={}", next.as_str().unwrap())).await.2;
                (found, calls, next) = (found + part["matches"].as_array().unwrap().len(), calls + 1, part["next"].clone());
            }
            println!("{what:6} {q:14} first {:6.0} ms  again {:6.0} ms  files {:5}  matches {:3}  truncated {}  in {calls} calls {found}", first.as_secs_f64() * 1e3, again.as_secs_f64() * 1e3, v["files_scanned"], v["matches"].as_array().unwrap().len(), v["truncated"]);
        }
    }
    // Four that take a while, and somebody else's a moment later.
    let n = Arc::new(node(dir.path(), slow()));
    let four: Vec<_> = (0..4).map(|_| { let n = n.clone(); tokio::spawn(async move { search(&n, "retry after", "").await.0 }) }).collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (other, ..) = search(&n, "BuildKit", "").await;
    for f in four {
        println!("one of four at once: {:.0?}", f.await.unwrap());
    }
    println!("somebody else's beside them: {other:.0?}");
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    println!("{}", status.lines().filter(|l| l.starts_with("VmHWM")).collect::<String>());
}
