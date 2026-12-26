//! The first codebase-index build of a big repo: streamed in batches, bounded memory, and the
//! index answers afterwards. `CODE_INDEX_SCALE_N` files (default 600, 24 batches; the measured run in
//! docs/code/test-coverage.md used 50,000 under a 2 GB memory limit).

mod common;

use common::{App, app, app_with, open_in};
use serde_json::{Map, Value, json};
use std::time::Instant;

fn rss_kb(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with(field)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

fn source(n: usize) -> String {
    let mut s = format!("//! Module {n}.\n\nuse crate::shared::Shared{};\n\n", n % 97);
    for f in 0..8 {
        s.push_str(&format!(
            "/// Handles case {f} of module {n}.\npub fn handle_{n}_{f}(input: &str) -> usize {{\n    let parsed = parse_shared(input);\n    if parsed > {f} {{\n        return helper_{n}(parsed);\n    }}\n    parsed + {f}\n}}\n\n"
        ));
    }
    s.push_str(&format!("pub struct Thing{n} {{\n    pub id: u64,\n    pub name: String,\n}}\n\nfn helper_{n}(x: usize) -> usize {{\n    x * 2\n}}\n"));
    s
}

#[tokio::test]
async fn a_big_first_build_is_streamed_and_bounded() {
    let n: usize = std::env::var("CODE_INDEX_SCALE_N").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
    let a = app(None);
    a.repo("acme", "big").await;
    // Land the files in chunks of 5,000 (one changeset each).
    let mut landed = 0;
    while landed < n {
        let mut files = Map::new();
        for i in landed..(landed + 5_000).min(n) {
            files.insert(format!("src/m{}/file_{i}.rs", i % 50), json!({ "content": source(i) }));
        }
        landed += files.len();
        let (s, v) = a.req("POST", "/v1/code/repos/acme/big/land", Some(json!({ "message": format!("files to {landed}"), "files": Value::Object(files) })), None).await;
        assert!(s.is_success(), "{s} {v}");
    }
    // Reset the peak (VmHWM) so it measures the build, not the landings before it.
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    let before = rss_kb("VmRSS:");
    let (_, repo) = a.req("GET", "/v1/code/repos/acme/big", None, None).await;
    let r = a.code.repo_by_id(repo["id"].as_str().unwrap()).unwrap();
    let t = Instant::now();
    a.code.index_repo(&r).await.unwrap();
    let took = t.elapsed();
    let peak = rss_kb("VmHWM:");
    let stats = a.code.ai.index.as_ref().unwrap().repo(&r.id).unwrap().stats().unwrap();
    eprintln!(
        "index build: {n} files in {:.1}s ({:.0} files/s); RSS before {} MB, peak {} MB; {} symbols, {} trigram postings",
        took.as_secs_f64(),
        n as f64 / took.as_secs_f64(),
        before / 1024,
        peak / 1024,
        stats.symbols,
        stats.trigrams
    );
    assert_eq!(stats.files, n as u64);
    // The index answers: a definition, references, and a search.
    let defs = a.code.ai.index.as_ref().unwrap().repo(&r.id).unwrap().definitions(&format!("helper_{}", n - 1), 5).unwrap();
    assert_eq!(defs.len(), 1);
    let (s, v) = a.req("GET", &format!("/v1/code/repos/acme/big/search?q=handle_{}_7&limit=5", n / 2), None, None).await;
    assert!(s.is_success(), "{v}");
    assert_eq!(v["matches"].as_array().unwrap().len(), 1, "{v}");
    // Bounded: the build's growth stays well under the repo's source size times a small factor
    // (it never holds every file at once).
    let source_mb = (n * source(0).len()) as u64 / (1 << 20);
    let grew_mb = peak.saturating_sub(before) / 1024;
    assert!(grew_mb < 256 + source_mb / 4, "build grew RSS by {grew_mb} MB for {source_mb} MB of source");
}

/// Holds a repo's index file for writing, so that writing to it takes as long as we like.
fn hold(a: &App, repo: &str) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let file = code_sql::Db::open_sqlite(&a.code.config.home.join("code/index").join(format!("{repo}.db")), Default::default()).unwrap();
    let ((held, is_held), (release, released)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
    let holder = std::thread::spawn(move || {
        file.write(|c| {
            held.send(()).unwrap();
            released.recv().unwrap();
            c.execute("DELETE FROM meta WHERE key = 'nothing'", [] as [i64; 0])
        })
        .unwrap();
    });
    is_held.recv().unwrap();
    (release, holder)
}

#[tokio::test]
async fn requests_are_answered_while_the_index_is_written() {
    let a = app_with(|c| c.search_index_wait_ms = 1_000);
    a.repo("acme", "small").await;
    let (s, _) = a.req("POST", "/v1/code/repos/acme/small/land", Some(json!({ "message": "one", "files": { "src/one.rs": { "content": source(1) } } })), None).await;
    assert!(s.is_success());
    let (_, repo) = a.req("GET", "/v1/code/repos/acme/small", None, None).await;
    let r = a.code.repo_by_id(repo["id"].as_str().unwrap()).unwrap();
    let idx = a.code.ai.index.as_ref().unwrap().repo(&r.id).unwrap();
    let (release, holder) = hold(&a, &r.id);
    let code = a.code.clone();
    let build = tokio::spawn(async move { code.index_repo(&r).await });
    // This test has one thread, as a busy node would: it goes on answering, and so does the index.
    for _ in 0..20 {
        let (s, _) = a.req("GET", "/v1/code/repos/acme/small", None, None).await;
        assert!(s.is_success());
        assert_eq!(idx.head().unwrap(), None);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!build.is_finished(), "the build waits for the file");
    // A search says so instead of waiting for it.
    let t = Instant::now();
    let (s, v) = a.req("GET", "/v1/code/repos/acme/small/search?q=helper_1", None, None).await;
    assert_eq!((s, &v["indexing"]), (axum::http::StatusCode::SERVICE_UNAVAILABLE, &json!(true)), "{v}");
    assert!(t.elapsed() < std::time::Duration::from_secs(4), "{:?}", t.elapsed());
    release.send(()).unwrap();
    holder.join().unwrap();
    build.await.unwrap().unwrap();
    assert!(idx.head().unwrap().is_some());
}

#[tokio::test]
async fn a_search_finds_what_landed_before_it() {
    let a = app(None);
    a.repo("acme", "small").await;
    let land = async |name: &str| {
        let files = json!({ format!("src/{name}.rs"): { "content": format!("pub fn {name}_here() {{}}\n") } });
        let (s, v) = a.req("POST", "/v1/code/repos/acme/small/land", Some(json!({ "message": name, "files": files })), None).await;
        assert!(s.is_success(), "{v}");
    };
    let search = async |name: &str| a.req("GET", &format!("/v1/code/repos/acme/small/search?q={name}_here"), None, None).await;
    land("one").await;
    assert!(search("one").await.0.is_success());
    let (_, repo) = a.req("GET", "/v1/code/repos/acme/small", None, None).await;
    let (release, holder) = hold(&a, repo["id"].as_str().unwrap());
    // A first search has the index brought to the second landing, which takes a while. The third
    // lands meanwhile, and a second search asks for it.
    land("two").await;
    let (first, second) = tokio::join!(search("two"), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        land("three").await;
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            release.send(()).unwrap();
        };
        tokio::join!(search("three"), release).0
    });
    holder.join().unwrap();
    for (s, v) in [first, second] {
        assert_eq!((s.as_u16(), v["matches"].as_array().map(Vec::len)), (200, Some(1)), "{v}");
    }
}

#[tokio::test]
async fn searches_answer_503_while_a_first_build_runs_in_the_background() {
    // No waiting: the first search kicks off the build and answers 503 at once.
    let a = app_with(|c| c.search_index_wait_ms = 0);
    a.repo("acme", "big").await;
    let mut files = Map::new();
    for i in 0..400 {
        files.insert(format!("src/file_{i}.rs"), json!({ "content": source(i) }));
    }
    let (s, _) = a.req("POST", "/v1/code/repos/acme/big/land", Some(json!({ "message": "files", "files": Value::Object(files) })), None).await;
    assert!(s.is_success());
    let (status, bytes) = a.raw("GET", "/v1/code/repos/acme/big/search?q=helper_7", None, None).await;
    assert_eq!(status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["indexing"], true);
    assert!(v["error"].as_str().unwrap().contains("still being built"));
    // The build goes on in the background; once it's done, searches answer.
    let mut last = Value::Null;
    for _ in 0..600 {
        let (s, v) = a.req("GET", "/v1/code/repos/acme/big/search?q=helper_7(", None, None).await;
        if s.is_success() {
            last = v;
            break;
        }
        assert_eq!(s, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!last["matches"].as_array().unwrap().is_empty(), "{last}");
    // Later landings update it in place (no 503: it was built before).
    let (s, _) = a.req("POST", "/v1/code/repos/acme/big/land", Some(json!({ "message": "one more", "files": { "src/new.rs": { "content": "pub fn brand_new_symbol() {}\n" } } })), None).await;
    assert!(s.is_success());
    let (s, v) = a.req("GET", "/v1/code/repos/acme/big/search?q=brand_new_symbol", None, None).await;
    assert!(s.is_success(), "{v}");
    assert_eq!(v["matches"].as_array().unwrap().len(), 1);
}

/// A search of the default branch reads its lines from the index, at the index's head: nothing from
/// object storage, and nothing of a file that isn't at that head any more.
#[tokio::test]
async fn a_search_reads_the_index_at_its_head() {
    let a = app(None);
    a.repo("acme", "small").await;
    let land = async |files: Value| a.ok("POST", "/v1/code/repos/acme/small/land", Some(json!({ "message": "m", "files": files }))).await;
    let id = a.ok("GET", "/v1/code/repos/acme/small", None).await["id"].as_str().unwrap().to_string();
    let texts = || a.code.ai.index.as_ref().unwrap().repo(&id).unwrap().stats().unwrap().texts;
    let search = async |router: &axum::Router, q: &str| {
        let at = common::App { code: a.code.clone(), router: router.clone(), dir: tempfile::tempdir().unwrap() };
        let v = at.ok("GET", &format!("/v1/code/repos/acme/small/search?q={q}"), None).await;
        assert_eq!((v["truncated"].as_bool(), &v["next"]), (Some(false), &Value::Null), "{v}");
        v["matches"].as_array().unwrap().iter().map(|m| format!("{}:{}", m["path"].as_str().unwrap(), m["line"])).collect::<Vec<_>>()
    };
    land(json!({ "src/one.rs": { "content": "\nfn needle_one() {}\n" }, "src/two.rs": { "content": "fn needle_two() {}\n" } })).await;
    assert_eq!(search(&a.router, "needle").await, ["src/one.rs:2", "src/two.rs:1"]);
    let r = a.code.repo_by_id(&id).unwrap();
    let before = a.code.head(&r).unwrap().unwrap();
    // A file is removed: its text goes with the next catch-up.
    land(json!({ "src/one.rs": { "delete": true }, "src/three.rs": { "content": "fn needle_three() {}\n" } })).await;
    assert_eq!(search(&a.router, "needle").await, ["src/three.rs:1", "src/two.rs:1"]);
    assert_eq!(texts(), 2);
    // The branch is put back to where it was: so is what a search finds.
    a.code.store.update_ref(&id, "refs/heads/main", code_store::Expect::Any, Some(before)).await.unwrap();
    assert_eq!(search(&a.router, "needle").await, ["src/one.rs:2", "src/two.rs:1"]);
    assert_eq!(texts(), 2);
    // A server that has read nothing yet, with the files gone from storage.
    let again = open_in(a.dir.path(), |_| {});
    std::fs::remove_dir_all(a.dir.path().join("objects")).unwrap();
    assert_eq!(search(&code_control::api::router(again), "needle").await, ["src/one.rs:2", "src/two.rs:1"]);
}

/// An update of the index that fails on its way changes nothing: with the branch put back, a search
/// finds what's there, and nothing of what the update had read.
#[tokio::test]
async fn an_update_that_fails_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let app = |code: std::sync::Arc<code_control::Code>| App { router: code_control::api::router(code.clone()), code, dir: tempfile::tempdir().unwrap() };
    let files = |word: &str| (0..60).map(|i| (format!("src/file_{i:02}.rs"), json!({ "content": format!("fn {word}_{i}() {{}}\n") }))).collect::<Map<String, Value>>();
    // It has no index: only the next server does.
    let a = app(open_in(home.path(), |c| c.review.index = false));
    a.repo("acme", "small").await;
    let r = a.code.find_repo("acme", "small").unwrap();
    let mut heads = Vec::new();
    for word in ["calm", "needle"] {
        a.ok("POST", "/v1/code/repos/acme/small/land", Some(json!({ "message": word, "files": files(word) }))).await;
        heads.push(a.code.head(&r).unwrap().unwrap());
    }
    // The last file's new content can't be read.
    let last = a.code.store.compare(&r.id, &heads[0], &heads[1]).unwrap().pop().unwrap().new_oid.unwrap().hex();
    std::fs::remove_file(home.path().join(format!("objects/code/{}/b/{}/{last}", r.id, &last[..2]))).unwrap();

    let b = app(open_in(home.path(), |_| {}));
    let put = async |at| b.code.store.update_ref(&r.id, "refs/heads/main", code_store::Expect::Any, Some(at)).await.unwrap();
    let found = async |q: &str| b.ok("GET", &format!("/v1/code/repos/acme/small/search?q={q}"), None).await["matches"].as_array().unwrap().len();
    put(heads[0]).await;
    assert_eq!((found("calm").await, found("needle").await), (60, 0));
    put(heads[1]).await;
    assert!(b.code.index_repo(&r).await.is_err());
    put(heads[0]).await;
    assert_eq!((found("calm").await, found("needle").await), (60, 0));
}

/// A first build reads several files at once: with 25 ms a read, 400 files take far less than one
/// after the other would.
#[tokio::test]
async fn a_first_build_reads_files_together() {
    use object_store::throttle::{ThrottleConfig, ThrottledStore};
    const READ: std::time::Duration = std::time::Duration::from_millis(25);
    let (dir, bucket) = (tempfile::tempdir().unwrap(), std::sync::Arc::new(object_store::memory::InMemory::new()));
    let open = |objects| {
        let code = code_control::Code::open(code_control::Config::local(dir.path().to_path_buf()), objects).unwrap();
        App { router: code_control::api::router(code.clone()), code, dir: tempfile::tempdir().unwrap() }
    };
    {
        let a = open(pg_storage::Objects::over(bucket.clone(), "memory"));
        a.repo("acme", "many").await;
        let files: Map<String, Value> = (0..400).map(|i| (format!("src/file_{i}.txt"), json!({ "content": format!("file {i}\n") }))).collect();
        a.ok("POST", "/v1/code/repos/acme/many/land", Some(json!({ "message": "files", "files": files }))).await;
    }
    // Another server, which has read nothing yet.
    let slow = ThrottledStore::new(bucket.clone(), ThrottleConfig { wait_get_per_call: READ, ..Default::default() });
    let a = open(pg_storage::Objects::over(std::sync::Arc::new(slow), "slow"));
    let r = a.code.find_repo("acme", "many").unwrap();
    let t = Instant::now();
    a.code.index_repo(&r).await.unwrap();
    println!("400 files at {READ:?} a read: {:?}", t.elapsed());
    assert!(t.elapsed() < READ * 200, "{:?}", t.elapsed());
    assert_eq!(a.code.ai.index.as_ref().unwrap().repo(&r.id).unwrap().stats().unwrap().files, 400);
}
