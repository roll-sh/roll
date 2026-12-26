//! Not for main: how long an update of 661 files takes, and what waits meanwhile.

mod common;

use axum::Router;
use code_control::{Code, Config};
use serde_json::{Map, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn measure() {
    let (dir, from) = (tempfile::tempdir().unwrap(), std::env::var("MEASURE").unwrap());
    let bucket = Arc::new(object_store::memory::InMemory::new());
    let mut all = Vec::new();
    files(Path::new(&from), Path::new(&from), &mut all);
    let n = node(dir.path(), pg_storage::Objects::over(bucket.clone(), "memory"));
    n.app.repo("acme", "big").await;
    let land = async |files: Map<String, serde_json::Value>| {
        let (s, v) = n.app.req("POST", &format!("{REPO}/land"), Some(json!({ "message": "files", "files": files })), None).await;
        assert!(s.is_success(), "{s} {v}");
    };
    let (mut some, mut bytes) = (Map::new(), 0);
    for (i, (path, text)) in all.iter().enumerate() {
        bytes += text.len();
        some.insert(path.clone(), json!({ "content": text }));
        if some.len() == 400 || bytes > 4 << 20 || i + 1 == all.len() {
            bytes = 0;
            land(std::mem::take(&mut some)).await;
        }
    }
    let r = n.code.find_repo("acme", "big").unwrap();
    let t = Instant::now();
    n.code.index_repo(&r).await.unwrap();
    println!("first build {:.1?}", t.elapsed());
    let size = |ext: &str| std::fs::metadata(dir.path().join(format!("code/index/{}.db{ext}", r.id))).map_or(0, |m| m.len() >> 20);
    for round in 0..4 {
        for step in [15, 400] {
            land(all.iter().skip(round).step_by(step).map(|(p, t)| (p.clone(), json!({ "content": format!("{t}\nround {round} {step}\n") }))).collect()).await;
            let (code, repo) = (n.code.clone(), r.clone());
            let t = Instant::now();
            let update = tokio::spawn(async move { code.index_repo(&repo).await.unwrap() });
            let (mut longest, mut found, mut asked) = (Duration::ZERO, Duration::ZERO, 0);
            while !update.is_finished() {
                let t = Instant::now();
                n.app.ok("GET", REPO, None).await;
                longest = longest.max(t.elapsed());
                // The index's readers.
                let (code, repo, t) = (n.code.clone(), r.id.clone(), Instant::now());
                tokio::task::spawn_blocking(move || code.ai.index.as_ref().unwrap().repo(&repo).unwrap().lookup("Router", 50, 100).unwrap()).await.unwrap();
                found = found.max(t.elapsed());
                asked += 1;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            update.await.unwrap();
            println!("every {step}th file: {:.2?}; longest of {asked} other requests {longest:.1?}, of the index's readers {found:.1?}; {} MB, and beside it {} MB", t.elapsed(), size(""), size("-wal"));
        }
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    println!("{}", status.lines().filter(|l| l.starts_with("VmHWM")).collect::<String>());
}
