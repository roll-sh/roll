//! The whole way: a client, the server, `mysql-engine`, its store and the log. (What the engine
//! answers is its own tests' business.)

use crate::common::*;
use mysql_server::{Mysql, Node};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;
use tokio::net::{TcpListener, TcpStream};

/// A node with one database, `my-1`.
async fn node() -> (Arc<Node<Mysql>>, Arc<Log>, std::net::SocketAddr) {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log.clone(), Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let node = Node::new(quick(), Arc::new(Users::default()), Mysql { store, work: mysql_engine::Work::new(Default::default()) });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    (node, log, addr)
}

#[tokio::test]
async fn a_database_opens_sleeps_and_wakes_under_its_connection() {
    let (node, log, addr) = node().await;
    let mut c = Client::connect(addr, "app.my-1").await;
    assert_eq!(node.loaded(), 1);
    assert_eq!(c.ask(b"\x1f").await[0], 0);
    until("it is unloaded", || node.loaded() == 0).await;
    let requests = log.stats();
    assert_eq!(c.ask(b"\x0e").await[0], 0);
    assert_eq!(c.query("SELECT 1").await.unwrap(), ["1"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((node.loaded(), log.stats()), (0, requests));
    // This one the engine must answer.
    assert_eq!(c.query("SELECT 1 + 1").await.unwrap(), ["2"]);
    assert_eq!(node.loaded(), 1);

    // One that the catalog knows and storage doesn't.
    let e = Client::with(TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-2", None).await.err().unwrap();
    assert_eq!(error(&e).0, 1105);
    node.shutdown().await;
    assert_eq!((c.recv().await, node.loaded()), (None, 0));
}

/// The process list has every connection of the database, asleep or not, and KILL reaches them.
#[tokio::test]
async fn sleeping_connections_are_listed_and_killed() {
    let (node, _log, addr) = node().await;
    let mut a = Client::connect(addr, "app.my-1").await;
    let mut b = Client::connect(addr, "reader.my-1").await;
    a.query("SET @kept = 5").await.unwrap();
    until("both sleep", || node.loaded() == 0).await;
    let one = |id: u32| format!("SELECT USER, HOST LIKE '127.0.0.1:%', COMMAND, INFO IS NULL FROM performance_schema.processlist WHERE ID = {id}");
    assert_eq!(a.query(&one(b.id)).await.unwrap(), ["reader", "1", "Sleep", "1"]);
    assert_eq!(a.query(&one(a.id)).await.unwrap(), ["app", "1", "Query", "0"]);
    assert_eq!(a.query("SHOW STATUS LIKE 'Threads_connected'").await.unwrap(), ["Threads_connected", "2"]);
    // A user without the privilege sees and ends their own only.
    assert_eq!(b.query("SELECT COUNT(*), MAX(ID) FROM performance_schema.processlist").await.unwrap(), ["1", &b.id.to_string()]);
    assert_eq!(b.query(&format!("KILL {}", a.id)).await.unwrap_err(), (1095, format!("#HY000You are not owner of thread {}", a.id)));
    until("both sleep again", || node.loaded() == 0).await;
    a.query(&format!("KILL {}", b.id)).await.unwrap();
    assert_eq!(b.recv().await, None);
    assert_eq!(a.query(&format!("KILL {}", b.id)).await.unwrap_err().0, 1094);
    // A lock keeps its session awake, and goes with it.
    a.query("SELECT GET_LOCK('deploy', 0)").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(node.loaded(), 1);
    let mut b = Client::connect(addr, "app.my-1").await;
    b.command(b"\x03SELECT GET_LOCK('deploy', 10)").await;
    drop(a);
    assert_eq!(b.result().await[2], b"\x011");
}
