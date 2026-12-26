//! One database in memory on an address, to try a client on: `cargo run -p sqlite-server --example serve -- 127.0.0.1:5180`,
//! then `DATABASE_URL=http://127.0.0.1:5180 DATABASE_AUTH_TOKEN=full`. The token `reader` only reads.

use sqlite_server::*;
use sqlite_worker::store::{Store, StoreConfig};
use sqlite_worker::{Db, Pool, Program};
use std::sync::Arc;
use std::time::Duration;

struct One(Arc<Db>);

#[async_trait::async_trait]
impl Database for One {
    fn id(&self) -> &str {
        "one"
    }

    async fn open(&self) -> Result<Arc<Db>, Refused> {
        Ok(self.0.clone())
    }

    fn used(&self, _: Usage) {}
}

struct Node(Arc<One>);

#[async_trait::async_trait]
impl Databases for Node {
    async fn find(&self, _: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        match token {
            Some("full" | "reader") => Ok(Caller { database: self.0.clone(), read_only: token == Some("reader") }),
            _ => Err(Refused::unauthorized()),
        }
    }
}

fn main() {
    if sqlite_worker::is_worker() {
        sqlite_worker::worker_main();
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let at = std::env::args().nth(1).unwrap_or_else(|| "127.0.0.1:5180".into());
        let pool = Pool::new(sqlite_worker::Config::new(Program::this().unwrap()));
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let store = Store::start(tenant_log::Log::start("example", bucket, Default::default()).await.unwrap(), StoreConfig::default()).unwrap();
        store.create("sqlite/one", Duration::from_secs(3600)).await.unwrap();
        let db = Db::open(&pool, store.open("sqlite/one").await.unwrap()).unwrap();
        let router = Server::new(Arc::new(Node(Arc::new(One(db)))), Config::default()).router();
        let listener = tokio::net::TcpListener::bind(&at).await.unwrap();
        println!("http://{}", listener.local_addr().unwrap());
        axum::serve(listener, router).await.unwrap();
    });
}
