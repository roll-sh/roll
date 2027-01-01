#![allow(dead_code)] // each test binary uses its own part of it
//! Nodes of roll sqlite in this process, on a directory as object storage. Their SQL runs in
//! sqlite-worker's processes, which are this test binary again: a test file has
//! `sqlite_worker::test_worker!()`.

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Value, json};
use sqlite_control::{Address, PRODUCT, Sqlite};
use sqlite_store::{Store, StoreConfig};
use sqlite_worker::Program;
use std::sync::Arc;
use tenant_control::Catalog;
use tenant_log::{Log, LogConfig};
use tower::ServiceExt;

#[path = "../../../tenant-log/tests/common/outage.rs"]
pub mod outage;

pub fn now_ms() -> i64 {
    code_sql::now_ms()
}

pub struct Node {
    pub sqlite: Arc<Sqlite>,
}

/// What the nodes of a cluster share: the catalog and object storage.
pub struct Shared {
    dir: tempfile::TempDir,
    db: code_sql::Db,
    pub log: LogConfig,
    /// Every node's way to object storage.
    pub storage: Arc<outage::Asked>,
}

impl Shared {
    pub fn new(name: &str) -> Shared {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("sqlite.db")), name).unwrap();
        Shared { dir, db, log: LogConfig::default(), storage: Arc::default() }
    }

    pub async fn node(&self, name: &str) -> Node {
        self.node_with(name, sqlite_control::engine::IDLE).await
    }

    pub async fn node_with(&self, name: &str, idle: std::time::Duration) -> Node {
        self.node_of(name, idle, sqlite_worker::Config::new(Program::test())).await
    }

    pub async fn node_of(&self, name: &str, idle: std::time::Duration, worker: sqlite_worker::Config) -> Node {
        self.node_at(name, idle, worker, Address::Shared("http://127.0.0.1:1".into())).await
    }

    pub async fn node_at(&self, name: &str, idle: std::time::Duration, worker: sqlite_worker::Config, address: Address) -> Node {
        let catalog = Catalog::open(self.db.clone(), PRODUCT).unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(self.dir.path().join("objects"))).unwrap();
        let objects = outage::Outage::over(&objects, &self.storage);
        let store = Store::start(Log::start(name, objects, self.log.clone()).await.unwrap(), StoreConfig::default()).unwrap();
        Node { sqlite: Sqlite::new(catalog, store, worker, idle, "local", address, sqlite_worker::Share { node: 1000, owner: 1000, database: 1000 }).unwrap() }
    }
}

/// A node of its own, and what it stands on.
pub struct Alone {
    _shared: Shared,
    node: Node,
}

impl std::ops::Deref for Alone {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.node
    }
}

async fn read(r: Response) -> (StatusCode, Value) {
    let status = r.status();
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

impl Node {
    pub async fn start() -> Alone {
        let shared = Shared::new("sqlite_control");
        let node = shared.node("test").await;
        Alone { _shared: shared, node }
    }

    /// The control API's answer to a request that isn't JSON either way.
    pub async fn send(&self, req: Request) -> Response {
        sqlite_control::api::router(self.sqlite.clone()).oneshot(req).await.unwrap()
    }

    async fn json(&self, method: &str, path: &str, body: Value) -> Response {
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        self.send(Request::builder().method(method).uri(path).body(body).unwrap()).await
    }

    pub async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        read(self.json(method, path, body).await).await
    }

    pub async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.call(method, path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {v}");
        v
    }

    /// A page of a list and the next one's cursor.
    pub async fn page(&self, path: &str) -> (Value, Option<String>) {
        let r = self.json("GET", path, Value::Null).await;
        let next = r.headers().get("x-roll-next-after").map(|v| v.to_str().unwrap().to_string());
        (read(r).await.1, next)
    }

    /// One statement in a stream of Hrana over HTTP: a new one, or the one `baton` names. Its answer.
    pub async fn stream(&self, token: &str, baton: &Value, sql: &str) -> Value {
        let body = json!({ "baton": baton, "requests": [{ "type": "execute", "stmt": { "sql": sql } }] });
        let req = Request::post("/v3/pipeline").header("authorization", format!("Bearer {token}")).body(Body::from(body.to_string())).unwrap();
        read(sqlite_control::data::router(self.sqlite.clone()).oneshot(req).await.unwrap()).await.1
    }

    /// SQL through the data API, as a client with `token` sends it.
    pub async fn data(&self, token: &str, sql: &str) -> (StatusCode, Value) {
        let req = Request::post("/query").header("authorization", format!("Bearer {token}")).body(Body::from(json!({ "sql": sql }).to_string())).unwrap();
        read(sqlite_control::data::router(self.sqlite.clone()).oneshot(req).await.unwrap()).await
    }
}
