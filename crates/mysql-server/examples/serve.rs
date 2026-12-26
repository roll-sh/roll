//! One database in memory on an address, to try clients on:
//! `cargo run -p mysql-server --example serve -- 127.0.0.1:5180 app:secret reader:secret`, then
//! `mysql -h127.0.0.1 -P5180 -uapp -psecret`. The user `reader` only reads.

use futures::future::BoxFuture;
use mysql_proto::auth::Secret;
use mysql_server::{Account, Catalog, Config, Mysql, Node};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

struct Users(HashMap<String, Secret>);

impl Catalog for Users {
    fn lookup<'a>(&'a self, _: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Option<Account>>> {
        let account = self.0.get(user).map(|s| Account { secret: s.clone(), read_only: user == "reader", who: None, max_connections: 500 });
        Box::pin(async move { Ok(account) })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let at = args.next().unwrap_or_else(|| "127.0.0.1:5180".into());
    let mut users: HashMap<_, _> = args.filter_map(|a| a.split_once(':').map(|(user, password)| (user.to_string(), Secret::digests(password)))).collect();
    if users.is_empty() {
        users.insert("app".into(), Secret::digests("secret"));
    }
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("example", bucket, Default::default()).await?, Default::default())?;
    store.create("mysql/one", Duration::from_secs(3600)).await?;
    let node = Node::new(Config { default_database: Some("one".into()), ..Config::default() }, Arc::new(Users(users)), Mysql { store, work: mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap() });
    let listener = tokio::net::TcpListener::bind(&at).await?;
    println!("{}", listener.local_addr()?);
    Ok(node.serve_listener(listener, None).await?)
}
