//! roll mysql in this process: an empty database in memory behind mysql-server, on a port of its own.

use futures::future::BoxFuture;
use mysql_proto::auth::Secret;
use mysql_server::{Account, Catalog, Config, Mysql, Node};
use std::sync::Arc;
use std::time::Duration;

struct Root(Secret);

impl Catalog for Root {
    fn lookup<'a>(&'a self, _: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Option<Account>>> {
        let account = (user == "root").then(|| Account { secret: self.0.clone(), read_only: false, who: None, max_connections: 500 });
        Box::pin(async move { Ok(account) })
    }
}

/// Stops when it is dropped.
pub struct Server {
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    pub async fn start() -> Server {
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let log = tenant_log::Log::start("compat", bucket, Default::default()).await.expect("a log");
        let store = kv_store::Store::new(log, Default::default()).expect("a store");
        store.create("mysql/one", Duration::from_secs(3600)).await.expect("a database");
        let config = Config { default_database: Some("one".into()), ..Config::default() };
        let node = Node::new(config, Arc::new(Root(Secret::digests("root"))), Mysql { store, work: mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let url = format!("mysql://root:root@{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = node.serve_listener(listener, None).await;
        });
        // (A new real server has it too, once `reset` made it.)
        let made = crate::target::execute(&url, "CREATE DATABASE test").await;
        if let Err(e) = made {
            eprintln!("no database `test`: {e}");
        }
        Server { url, task }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
