//! The service on a real port over a fresh index (SQLite, or Postgres when
//! `ROLL_CODE_TEST_DATABASE` is set), and in front of it a machine for each job, as the job sees
//! them. A machine's token names its job, as whoever mounts the service would do.
#![allow(dead_code)]

use axum::extract::Request;
use axum::middleware::Next;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use ci_cache::{CacheService, MemoryBlobs, Scope, SqlIndex};
use serde_json::{Value, json};
use std::sync::Arc;

pub const KEY: [u8; 32] = [7; 32];
pub const VERSION: &str = "1b2c";
/// The block size and the single-shot limit of the toolkit (`cache.ts`, `uploadUtils.ts`), a
/// thousandth of them.
pub const BLOCK: usize = 64 << 10;
pub const SINGLE_SHOT: usize = 128 << 10;

pub struct Cache {
    /// The service's own address.
    pub url: String,
    machines: std::collections::HashMap<&'static str, String>,
    pub db: code_sql::Db,
    pub index: Arc<SqlIndex>,
    pub blobs: Arc<MemoryBlobs>,
    pub service: CacheService,
    pub http: reqwest::Client,
    _dir: tempfile::TempDir,
}

pub fn db() -> (code_sql::Db, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("cache.db")), "ci_cache").unwrap();
    (db, dir)
}

/// The jobs of the tests, by token.
pub fn job(token: &str) -> Option<Scope> {
    let scope = |write: &str, read: &[&str], trusted| {
        Some(Scope { owner: "acme".into(), repo: "acme/app".into(), write: write.into(), read: read.iter().map(|r| r.to_string()).collect(), trusted })
    };
    match token {
        "main" => scope("refs/heads/main", &[], true),
        "feature" => scope("refs/heads/feature", &["refs/heads/main"], true),
        "fork" => scope("refs/pull/7/merge", &["refs/heads/main"], false),
        // The same ref and more, but trusted.
        "nosy" => scope("refs/pull/7/merge", &["refs/heads/main", "refs/pull/7/merge"], true),
        _ => None,
    }
}

async fn identify(mut request: Request, next: Next) -> axum::response::Response {
    let token = request.headers().get("authorization").and_then(|v| v.to_str().ok()?.strip_prefix("Bearer ").map(str::to_string));
    if let Some(scope) = token.and_then(|t| job(&t)) {
        request.extensions_mut().insert(scope);
    }
    next.run(request).await
}

async fn serve(app: impl FnOnce(&str) -> axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = app(&url);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

pub async fn start() -> Cache {
    let (db, dir) = db();
    let index = Arc::new(SqlIndex::open(db.clone()).unwrap());
    let blobs = Arc::new(MemoryBlobs::default());
    let mut service = None;
    let url = serve(|url| {
        let s = CacheService::new(index.clone(), blobs.clone(), KEY, &format!("{url}/v1/code/ci/actions"));
        let calls = s.rpc().layer(axum::middleware::from_fn(identify));
        let app = axum::Router::new().nest("/v1/code/ci/actions/cache", calls).nest("/v1/code/ci/actions", s.objects());
        service = Some(s);
        app
    })
    .await;
    let mut machines = std::collections::HashMap::new();
    for job in ["main", "feature", "fork", "nosy", "nobody"] {
        // GitHub's own results service isn't asked for anything here.
        let machine = serve(|at| ci_runner::actions::results(reqwest::Client::new(), &url, job, at, "http://127.0.0.1:9")).await;
        machines.insert(job, machine);
    }
    Cache { url, machines, db, index, blobs, service: service.unwrap(), http: reqwest::Client::new(), _dir: dir }
}

impl Cache {
    /// `ACTIONS_RESULTS_URL` of `job`.
    pub fn at(&self, job: &str) -> &str {
        &self.machines[job]
    }

    /// A Twirp call as the toolkit's client makes it (`cacheTwirpClient.ts`), with GitHub's token.
    pub async fn call(&self, job: &str, method: &str, body: Value) -> (u16, Value) {
        let url = format!("{}/twirp/github.actions.results.api.v1.CacheService/{method}", self.at(job));
        let r = self.http.post(url).header("authorization", "Bearer github's").header("content-type", "application/json").body(body.to_string()).send().await.unwrap();
        (r.status().as_u16(), serde_json::from_str(&r.text().await.unwrap()).unwrap())
    }

    pub async fn reserve(&self, job: &str, key: &str) -> Option<String> {
        let (status, r) = self.call(job, "CreateCacheEntry", json!({ "key": key, "version": VERSION })).await;
        match status {
            200 => {
                assert_eq!(r["ok"], true, "{r}");
                Some(r["signed_upload_url"].as_str().unwrap().to_string())
            }
            409 => {
                assert_eq!(r["code"], "already_exists", "{r}");
                None
            }
            _ => panic!("{status} {r}"),
        }
    }

    /// `BlockBlobClient.uploadFile`: Put Blob, or blocks and their list.
    pub async fn upload(&self, url: &str, data: &[u8]) {
        if data.len() <= SINGLE_SHOT {
            assert_eq!(self.put(url, data.to_vec(), true).await, 201);
            return;
        }
        let blocks: Vec<(String, &[u8])> = data.chunks(BLOCK).enumerate().map(|(i, b)| (block_id(i), b)).collect();
        // Out of order, as eight at a time arrive.
        for (id, block) in blocks.iter().rev() {
            assert_eq!(self.put(&format!("{url}&comp=block&blockid={}", encode(id)), block.to_vec(), false).await, 201);
        }
        assert_eq!(self.put(&format!("{url}&comp=blocklist"), block_list(blocks.iter().map(|(id, _)| id)), false).await, 201);
    }

    pub async fn put(&self, url: &str, body: Vec<u8>, blob: bool) -> u16 {
        let mut r = self.http.put(url).header("x-ms-version", "2026-02-06");
        if blob {
            r = r.header("x-ms-blob-type", "BlockBlob");
        }
        let r = r.body(body).send().await.unwrap();
        assert!(r.headers().contains_key("x-ms-request-id"), "BuildKit dereferences it");
        r.status().as_u16()
    }

    pub async fn finalize(&self, job: &str, key: &str, size: usize) -> Value {
        let (status, r) = self.call(job, "FinalizeCacheEntryUpload", json!({ "key": key, "version": VERSION, "size_bytes": size.to_string() })).await;
        assert_eq!(status, 200, "{r}");
        r
    }

    pub async fn save(&self, job: &str, key: &str, data: &[u8]) {
        let url = self.reserve(job, key).await.expect("reserved");
        self.upload(&url, data).await;
        let r = self.finalize(job, key, data.len()).await;
        assert_eq!(r["ok"], true, "{r}");
        assert!(r["entry_id"].as_str().unwrap().parse::<i64>().unwrap() > 0);
    }

    /// The matched key and the download URL.
    pub async fn find(&self, job: &str, key: &str, restore: &[&str]) -> Option<(String, String)> {
        let mut body = json!({ "key": key, "version": VERSION });
        if !restore.is_empty() {
            body["restore_keys"] = json!(restore);
        }
        let (status, r) = self.call(job, "GetCacheEntryDownloadURL", body).await;
        assert_eq!(status, 200, "{r}");
        r["ok"].as_bool().unwrap().then(|| (r["matched_key"].as_str().unwrap().into(), r["signed_download_url"].as_str().unwrap().into()))
    }

    pub async fn matched(&self, job: &str, key: &str, restore: &[&str]) -> Option<String> {
        self.find(job, key, restore).await.map(|f| f.0)
    }

    pub async fn get(&self, url: &str, header: Option<(&str, &str)>) -> (u16, Vec<u8>) {
        let mut r = self.http.get(url);
        if let Some((name, value)) = header {
            r = r.header(name, value);
        }
        let r = r.send().await.unwrap();
        (r.status().as_u16(), r.bytes().await.unwrap().to_vec())
    }
}

/// `generateBlockID` (`@azure/storage-blob` `utils.common`).
pub fn block_id(i: usize) -> String {
    BASE64_STANDARD.encode(format!("0b9e55a0-3f1c-4a7e-9d53-f0a1b2c3d4e5{i:012}"))
}

pub fn block_list<'a>(ids: impl Iterator<Item = &'a String>) -> Vec<u8> {
    let ids: String = ids.map(|id| format!("<Latest>{id}</Latest>")).collect();
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><BlockList>{ids}</BlockList>").into_bytes()
}

pub fn encode(id: &str) -> String {
    id.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D")
}

pub fn bytes(n: usize) -> Vec<u8> {
    (0..n as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
}
