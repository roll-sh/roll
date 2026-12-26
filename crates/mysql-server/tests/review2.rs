//! rv-wire's second look: each says what should hold. (The real engine where it is about the engine.)

mod common;

use common::*;
use futures::future::BoxFuture;
use mysql_proto::Writer;
use mysql_server::{Mysql, Node, Owner, Refused, Tenure};
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

struct Slow;
struct Stay;

impl Tenure for Stay {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }
}

impl Owner for Slow {
    fn claim<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(Box::new(Stay) as Box<dyn Tenure>)
        })
    }
}

/// Deleted while its database loads, a user's connection is closed; what it sent early isn't run.
#[tokio::test]
async fn a_connection_closed_while_its_database_loads_runs_nothing() {
    let s = server(quick(), None).await;
    s.node.set_owner(Arc::new(Slow));
    let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
    let (_, nonce) = greeting(&c.recv().await.unwrap());
    c.send(&login(CAPS, "app.my-1", &scramble(PASSWORD, &nonce), None, "caching_sha2_password")).await;
    let mut early = Writer::default();
    early.packet(|o| o.extend_from_slice(b"\x03rows 1 1"));
    c.io.write_all(&early.out).await.unwrap();
    until("it is listed", || s.node.connections("my-1") == 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    s.users.gone.lock().push("app".into());
    s.node.disconnect("my-1", Some("app"));
    until("it is closed", || s.node.connections("my-1") == 0).await;
    assert_eq!(s.counts.rows.load(SeqCst), 0, "the deleted user's statement ran");
}

/// A node of the real engine with two databases, whose store ends a transaction after 300 ms unused.
async fn real() -> (Arc<Node<Mysql>>, std::net::SocketAddr) {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, kv_store::StoreOptions { tx_idle: Duration::from_millis(300), ..Default::default() }).unwrap();
    for db in ["mysql/my-1", "mysql/my-2"] {
        store.create(db, Duration::from_secs(3600)).await.unwrap();
    }
    let node = Node::new(quick(), Arc::new(Users::default()), Mysql { store });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    (node, addr)
}

/// "A transaction nobody uses for ten minutes is rolled back: it would keep the database awake."
#[tokio::test]
async fn a_forgotten_transaction_of_the_real_engine_lets_its_database_go() {
    let (node, addr) = real().await;
    let mut c = Client::connect(addr, "app.my-1").await;
    c.query("CREATE DATABASE d").await.unwrap();
    c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    c.query("SET autocommit = 0").await.unwrap();
    c.query("SELECT * FROM d.t").await.ok();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(node.loaded(), 0, "4 s later; the store ends it after 300 ms");
}

/// What a connection locked goes with it, however it ends; and no other database sees any of it.
#[tokio::test]
async fn locks_end_with_their_connection_and_stay_in_their_database() {
    let (node, addr) = real().await;
    let mut a = Client::connect(addr, "app.my-1").await;
    let mut other = Client::connect(addr, "app.my-2").await;
    a.query("CREATE DATABASE d").await.unwrap();
    a.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    other.query("CREATE DATABASE d").await.unwrap();
    other.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    for how in ["drop", "kill", "disconnect", "reset", "change"] {
        let mut l = Client::connect(addr, "app.my-1").await;
        assert_eq!(l.query("SELECT GET_LOCK('l', 0)").await.unwrap(), ["1"], "{how}");
        l.query("LOCK TABLES d.t WRITE").await.unwrap();
        assert_eq!(a.query("SELECT GET_LOCK('l', 0)").await.unwrap(), ["0"], "{how}");
        // The other database has locks of the same names of its own.
        assert_eq!(other.query("SELECT GET_LOCK('l', 0)").await.unwrap(), ["1"], "{how}");
        other.query("INSERT INTO d.t VALUES (1)").await.unwrap();
        other.query("DELETE FROM d.t").await.unwrap();
        assert_eq!(other.query("SELECT COUNT(*) FROM performance_schema.processlist").await.unwrap(), ["1"]);
        assert_eq!(other.query(&format!("KILL {}", l.id)).await.unwrap_err().0, 1094);
        other.query("SELECT RELEASE_ALL_LOCKS()").await.unwrap();
        let mut keep = None;
        match how {
            "drop" => drop(l),
            "kill" => {
                a.query(&format!("KILL {}", l.id)).await.unwrap();
                keep = Some(l);
            }
            "disconnect" => {
                l.command(b"\x01").await;
                keep = Some(l);
            }
            "reset" => {
                assert_eq!(l.ask(b"\x1f").await[0], 0);
                keep = Some(l);
            }
            _ => {
                let ask = l.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
                l.send(&scramble(PASSWORD, &ask[ask.len() - 21..ask.len() - 1])).await;
                assert_eq!((l.recv().await.unwrap()[0], l.recv().await.unwrap()[0]), (1, 0));
                keep = Some(l);
            }
        }
        assert_eq!(a.query("SELECT GET_LOCK('l', 5)").await.unwrap(), ["1"], "{how}");
        a.query("SET lock_wait_timeout = 5").await.unwrap();
        a.query("INSERT INTO d.t VALUES (1)").await.unwrap_or_else(|e| panic!("{how}: {e:?}"));
        a.query("DELETE FROM d.t").await.unwrap();
        a.query("SELECT RELEASE_ALL_LOCKS()").await.unwrap();
        drop(keep);
    }
    // With nothing held, both sleep.
    until("all is unloaded", || node.loaded() == 0).await;
}

/// A user who may only read can't keep the others from writing.
#[tokio::test]
async fn a_reader_cant_stop_every_write() {
    let (_node, addr) = real().await;
    let (mut a, mut r) = (Client::connect(addr, "app.my-1").await, Client::connect(addr, "reader.my-1").await);
    a.query("CREATE DATABASE d").await.unwrap();
    a.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    let got = r.query("FLUSH TABLES WITH READ LOCK").await;
    a.query("SET lock_wait_timeout = 1").await.unwrap();
    let w = a.query("INSERT INTO d.t VALUES (1)").await;
    assert!(w.is_ok(), "the reader's lock: {got:?}; the writer: {w:?}");
}
