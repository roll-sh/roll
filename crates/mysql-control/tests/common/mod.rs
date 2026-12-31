#![allow(dead_code)] // each test binary uses its own part of it
//! Nodes of roll mysql in this process, on a directory as object storage, and clients on real
//! sockets.

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use kv_store::{Store, StoreOptions};
use mysql_async::Conn;
use mysql_control::cluster::Front;
use mysql_control::engine::Engine;
use mysql_control::users::Users;
use mysql_control::{Address, Mysql, PRODUCT};
use mysql_engine::{Work, WorkOptions};
use mysql_server::Config;
use roll_cluster::Cluster;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tenant_control::{Catalog, Usage};
use tenant_log::Log;
use tokio::net::TcpListener;
use tower::ServiceExt;

#[path = "../../../tenant-log/tests/common/outage.rs"]
pub mod outage;

/// What the nodes of a cluster share: the catalog and object storage.
pub struct Shared {
    dir: tempfile::TempDir,
    db: code_sql::Db,
    pub log: tenant_log::LogConfig,
    /// The way to object storage of [`Shared::node`]s.
    pub storage: Arc<outage::Asked>,
    /// How long a node keeps a database open that nobody uses. It looks at one that stays open every three times that.
    pub unload_after: Duration,
}

pub struct Node {
    pub mysql: Arc<Mysql>,
    pub engine: Arc<Engine>,
    pub front: Arc<Front>,
    pub port: u16,
}

impl Shared {
    pub fn new(name: &str) -> Shared {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("mysql.db")), name).unwrap();
        Shared { dir, db, log: Default::default(), storage: Arc::default(), unload_after: Duration::from_millis(300) }
    }

    /// With its catalog in `db`.
    pub fn on(db: code_sql::Db) -> Shared {
        Shared { dir: tempfile::tempdir().unwrap(), db, log: Default::default(), storage: Arc::default(), unload_after: Duration::from_millis(300) }
    }

    /// One whose databases write their memory out soon.
    pub async fn node_that_flushes(&self, name: &str, memtable_bytes: usize) -> Node {
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(self.dir.path().join("objects"))).unwrap();
        self.node_on(name, None, objects, StoreOptions { memtable_bytes, ..Default::default() }, Config::default().grace).await
    }

    pub async fn node(&self, name: &str, cluster: Option<Arc<Cluster>>) -> Node {
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(self.dir.path().join("objects"))).unwrap();
        self.node_on(name, cluster, outage::Outage::over(&objects, &self.storage), StoreOptions::default(), Config::default().grace).await
    }

    /// On object storage of the caller's.
    pub async fn node_on(&self, name: &str, cluster: Option<Arc<Cluster>>, objects: pg_storage::Objects, options: StoreOptions, grace: Duration) -> Node {
        let catalog = Catalog::open(self.db.clone(), PRODUCT).unwrap();
        let log = Log::start(name, objects, self.log.clone()).await.unwrap();
        let store = Store::new(log.clone(), options).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let address = Address::Shared { host: "127.0.0.1".into(), port, tls: false };
        let usage = Usage::new(catalog.clone());
        let soon = Duration::from_millis(300);
        let cfg = Config { sleep_after: soon, unload_after: self.unload_after, look_again: 3 * self.unload_after, grace, scratch: self.dir.path().into(), ..Default::default() };
        let users = Users::open(catalog.clone(), address.clone()).unwrap();
        let engine = Engine::start(log.clone(), store, Work::new(WorkOptions::new(self.dir.path())).unwrap(), cfg, catalog.clone(), usage.clone(), users);
        let front = Front::new(&engine, cluster.clone()).unwrap();
        let mysql = Mysql::new(catalog, usage, log, engine.clone(), "local", address).unwrap();
        let control = Arc::downgrade(&mysql.control);
        engine.rooms(move |account| control.upgrade().map_or_else(Default::default, |c| c.room(account)));
        if let Some(c) = cluster {
            mysql.control.join(c);
        }
        tokio::spawn(front.clone().listen(listener));
        Node { mysql, engine, front, port }
    }
}

impl Node {
    pub async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let req = Request::builder().method(method).uri(path).body(body).unwrap();
        let r = mysql_control::api::router(self.mysql.clone()).oneshot(req).await.unwrap();
        let status = r.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap_or(Value::Null))
    }

    pub async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.call(method, path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {v}");
        v
    }

    /// A new database: its id, and its user's URL.
    pub async fn create(&self, name: &str) -> (String, String) {
        let d = self.ok("POST", "/v1/mysql/databases", json!({ "name": name })).await;
        (d["id"].as_str().unwrap().into(), d["user"]["url"].as_str().unwrap().into())
    }

    /// `query` of one statement: its rows.
    pub async fn console(&self, id: &str, sql: &str) -> Value {
        self.ok("POST", &format!("/v1/mysql/databases/{id}/query"), json!({ "sql": sql })).await["results"][0]["rows"].clone()
    }

    /// A client of `url`'s user and database, on this node's port.
    pub async fn connect(&self, url: &str) -> mysql_async::Result<Conn> {
        let opts = mysql_async::Opts::from_url(url).unwrap();
        Conn::new(mysql_async::OptsBuilder::from_opts(opts).tcp_port(self.port).prefer_socket(false)).await
    }

    pub async fn closed(&self) {
        let done = async {
            while self.engine.node.loaded() > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(30), done).await.expect("every database is let go");
    }
}
