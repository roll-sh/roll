//! roll mysql in this process: an empty database in memory behind mysql-server, on a port of its own.

use mysql_server::{Config, LocalUsers, Mysql, Node};
use std::sync::Arc;
use std::time::Duration;

/// Stops when it is dropped.
pub struct Server {
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    #[allow(dead_code)]
    pub async fn start() -> Server {
        // (`tools` is whose programs the recorded dumps have.)
        Server::with([("root", "root", false), ("tools", "tools", false)]).await
    }

    pub async fn with<const N: usize>(users: [(&str, &str, bool); N]) -> Server {
        Server::on(users, Default::default()).await
    }

    /// With a store of these options: without a directory of its own it takes no transaction of more than 8 MB.
    pub async fn on<const N: usize>(users: [(&str, &str, bool); N], store: kv_store::StoreOptions) -> Server {
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let log = tenant_log::Log::start("compat", bucket, Default::default()).await.expect("a log");
        let store = kv_store::Store::new(log, store).expect("a store");
        store.create("mysql/one", Duration::from_secs(3600)).await.expect("a database");
        let config = Config { default_database: Some("one".into()), ..Config::default() };
        let users = LocalUsers::new(users);
        let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).expect("a directory");
        let node = Node::new(config, users.clone(), Mysql { store, work, directory: Box::new(move |db| users.directory(db)) });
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
