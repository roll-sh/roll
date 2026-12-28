//! One database in memory on an address, to try clients on:
//! `cargo run -p mysql-server --example serve -- 127.0.0.1:5180 app:secret reader:secret`, then
//! `mysql -h127.0.0.1 -P5180 -uapp -psecret`. The user `reader` only reads; CREATE USER makes others.

use mysql_server::{Config, LocalUsers, Mysql, Node};
use std::sync::Arc;
use std::time::Duration;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let at = args.next().unwrap_or_else(|| "127.0.0.1:5180".into());
    let mut users: Vec<(String, String)> = args.filter_map(|a| a.split_once(':').map(|(user, password)| (user.to_string(), password.to_string()))).collect();
    if users.is_empty() {
        users.push(("app".into(), "secret".into()));
    }
    let users = LocalUsers::new(users.iter().map(|(user, password)| (&user[..], &password[..], user == "reader")));
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("example", bucket, Default::default()).await?, Default::default())?;
    store.create("mysql/one", Duration::from_secs(3600)).await?;
    let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir()))?;
    let node = Node::new(Config { default_database: Some("one".into()), ..Config::default() }, users.clone(), Mysql { store, work, directory: Box::new(move |db| users.directory(db)) });
    let listener = tokio::net::TcpListener::bind(&at).await?;
    println!("{}", listener.local_addr()?);
    Ok(node.serve_listener(listener, None).await?)
}
