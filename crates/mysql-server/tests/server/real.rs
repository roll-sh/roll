//! The whole way: a client, the server, `mysql-engine`, its store and the log. (What the engine
//! answers is its own tests' business.)

use crate::common::*;
use mysql_server::{Mysql, Node};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn a_database_opens_sleeps_and_wakes_under_its_connection() {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log.clone(), Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let node = Node::new(quick(), Arc::new(Users::default()), Mysql { store, work: mysql_engine::Work::new(Default::default()) });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));

    let mut c = Client::connect(addr, "app.my-1").await;
    assert_eq!(node.loaded(), 1);
    assert_eq!(c.ask(b"\x1f").await[0], 0);
    until("it is unloaded", || node.loaded() == 0).await;
    let requests = log.stats();
    assert_eq!(c.ask(b"\x0e").await[0], 0);
    assert_eq!(c.query("SELECT 1").await.unwrap(), ["1"]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((node.loaded(), log.stats()), (0, requests));
    // This one the engine must answer; until it runs statements, by saying so.
    match c.query("SELECT 1 + 1").await {
        Ok(row) => assert_eq!(row, ["2"]),
        Err((code, message)) => assert_eq!(code, 1235, "{message}"),
    }
    assert_eq!(node.loaded(), 1);

    // One that the catalog knows and storage doesn't.
    let e = Client::with(TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-2", None).await.err().unwrap();
    assert_eq!(error(&e).0, 1105);
    node.shutdown().await;
    assert_eq!((c.recv().await, node.loaded()), (None, 0));
}
