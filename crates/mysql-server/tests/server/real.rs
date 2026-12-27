//! The whole way: a client, the server, `mysql-engine`, its store and the log. (What the engine
//! answers is its own tests' business.)

use crate::common::*;
use mysql_server::{Mysql, Node};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;
use tokio::net::{TcpListener, TcpStream};

/// A node with two databases, `my-1` and `my-2`.
pub async fn node() -> (Arc<Node<Mysql>>, Arc<Log>, std::net::SocketAddr) {
    node_with(Default::default()).await
}

async fn node_with(options: kv_store::StoreOptions) -> (Arc<Node<Mysql>>, Arc<Log>, std::net::SocketAddr) {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log.clone(), options).unwrap();
    for db in ["mysql/my-1", "mysql/my-2"] {
        store.create(db, Duration::from_secs(3600)).await.unwrap();
    }
    let users = Arc::new(Users::default());
    let node = Node::new(quick(), users.clone(), mysql(store, &users));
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
    let e = Client::with(TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-3", None).await.err().unwrap();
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
    for way in ["received", "sent"] {
        let bytes = a.query(&format!("SHOW STATUS LIKE 'Bytes_{way}'")).await.unwrap();
        assert!(bytes[1].parse::<u64>().unwrap() > 100, "{bytes:?}");
    }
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

/// What a connection locked goes with it, however it ends; and no other database sees any of it.
#[tokio::test]
async fn locks_end_with_their_connection_and_stay_in_their_database() {
    let (node, _log, addr) = node().await;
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

/// Who is killed or has left waits for nothing any more: not for the next of a statement's waits either.
#[tokio::test]
async fn a_connection_that_is_over_ends_all_of_its_statement() {
    let (node, _log, addr) = node().await;
    let mut a = Client::connect(addr, "app.my-1").await;
    for leaves in [true, false] {
        let mut c = Client::connect(addr, "reader.my-1").await;
        c.command(b"\x03SELECT SLEEP(100), SLEEP(100), SLEEP(100)").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(a.query("SELECT COUNT(*) FROM performance_schema.processlist WHERE STATE = 'User sleep'").await.unwrap(), ["1"]);
        if leaves {
            drop(c);
        } else {
            // From outside, as it is for one that wakes: the engine isn't told whom it is about.
            node.disconnect("my-1", Some("reader"));
            assert_eq!(c.recv().await, None);
        }
        until("it is over", || node.connections("my-1") == 1).await;
    }
}

/// KILL ends a connection at any moment: as it falls asleep, as it wakes, while it sends to a client
/// that doesn't read.
#[tokio::test]
async fn a_kill_is_never_lost() {
    let (node, _log, addr) = node().await;
    let mut a = Client::connect(addr, "app.my-1").await;
    let mut all = Vec::new();
    for i in 0..40u64 {
        let mut c = Client::connect(addr, "app.my-1").await;
        let id = c.id;
        c.query("SELECT 1 + 1").await.unwrap();
        // It sleeps after 60 ms.
        tokio::time::sleep(Duration::from_millis(50 + i / 2)).await;
        if i % 4 == 3 {
            c.command(b"\x03SELECT 1 + 2").await;
        }
        a.query(&format!("KILL {id}")).await.unwrap();
        all.push(c);
    }
    until("all are closed", || node.connections("my-1") == 1).await;

    // A cursor's fetch, and the last of a result.
    for cursor in [true, false] {
        let mut c = Client::connect(addr, "app.my-1").await;
        if cursor {
            c.command(b"\x16SELECT REPEAT('x', 30000000)").await;
            for _ in 0..2 {
                c.recv().await.unwrap();
            }
            c.command(&[0x17, 1, 0, 0, 0, 1, 1, 0, 0, 0]).await;
            for _ in 0..3 {
                let p = c.recv().await.unwrap();
                assert_ne!(p[0], 0xff, "{:?}", error(&p));
            }
            c.command(&[0x1c, 1, 0, 0, 0, 2, 0, 0, 0]).await;
        } else {
            c.command(b"\x03SELECT REPEAT('x', 30000000)").await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(node.connections("my-1"), 2);
        a.query(&format!("KILL {}", c.id)).await.unwrap();
        until("it is closed", || node.connections("my-1") == 1).await;
    }
}

/// "A transaction nobody uses for ten minutes is rolled back: it would keep the database awake."
#[tokio::test]
async fn a_forgotten_transaction_of_the_real_engine_lets_its_database_go() {
    let (node, _log, addr) = node_with(kv_store::StoreOptions { tx_idle: Duration::from_millis(300), ..Default::default() }).await;
    let mut c = Client::connect(addr, "app.my-1").await;
    c.query("CREATE DATABASE d").await.unwrap();
    c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    c.query("SET autocommit = 0").await.unwrap();
    c.query("SELECT * FROM d.t").await.ok();
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(node.loaded(), 0, "4 s later; the store ends it after 300 ms");
}

/// A user who may only read can't keep the others from writing.
#[tokio::test]
async fn a_reader_cant_stop_every_write() {
    let (_node, _log, addr) = node().await;
    let (mut a, mut r) = (Client::connect(addr, "app.my-1").await, Client::connect(addr, "reader.my-1").await);
    a.query("CREATE DATABASE d").await.unwrap();
    a.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    let got = r.query("FLUSH TABLES WITH READ LOCK").await;
    a.query("SET lock_wait_timeout = 1").await.unwrap();
    let w = a.query("INSERT INTO d.t VALUES (1)").await;
    assert!(w.is_ok(), "the reader's lock: {got:?}; the writer: {w:?}");
}

/// Users made in SQL log in as the account whose host fits them best, within its limits, and what ends
/// the account ends its connections, asleep or not.
#[tokio::test]
async fn users_made_in_sql_log_in_as_their_account() {
    let (node, _log, addr) = node().await;
    let made = "Tr1cky-enough-words";
    let as_user = async |user: &str| Client::log_in(addr, &format!("{user}.my-1"), made).await.map_err(|p| error(&p));
    let mut a = Client::connect(addr, "app.my-1").await;
    a.query("CREATE DATABASE d").await.unwrap();
    a.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    for sql in [
        &format!("CREATE USER 'first.last' IDENTIFIED BY '{made}' WITH MAX_USER_CONNECTIONS 2"),
        "CREATE USER 'first.last'@'10.%' IDENTIFIED BY 'An0ther-long-password'",
        "GRANT SELECT ON d.* TO 'first.last'",
        &format!("CREATE USER safe IDENTIFIED BY '{made}' REQUIRE SSL"),
        "CREATE USER nobody",
    ] {
        a.query(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    // A client at 127.0.0.1 is the one at `%`.
    let mut one = as_user("first.last").await.unwrap();
    assert_eq!(one.query("SELECT CURRENT_USER()").await.unwrap(), ["first.last@%"]);
    assert_eq!(one.query("SELECT COUNT(*) FROM d.t").await.unwrap(), ["0"]);
    assert_eq!(one.query("INSERT INTO d.t VALUES (1)").await.unwrap_err().0, 1142);
    let two = as_user("first.last").await.unwrap();
    assert_eq!(as_user("first.last").await.err().unwrap().0, 1226);
    // Without TLS, without a password, and not there at all look the same.
    for user in ["safe", "nobody", "stranger"] {
        assert_eq!(as_user(user).await.err().unwrap().0, 1045, "{user}");
    }
    // The database is another's: so are its users.
    assert_eq!(Client::log_in(addr, "first.last.my-2", made).await.map_err(|p| error(&p)).err().unwrap().0, 1045);

    // Asleep, its password changes: it doesn't wake with the old one.
    drop(two);
    until("all sleep", || node.loaded() == 0).await;
    a.query("ALTER USER 'first.last' IDENTIFIED BY 'A-new-0ne-for-everybody'").await.unwrap();
    assert_eq!(one.query("SELECT COUNT(*) FROM d.t").await.unwrap_err().0, 1045);
    assert_eq!(as_user("first.last").await.err().unwrap().0, 1045);
    a.query(&format!("ALTER USER 'first.last' IDENTIFIED BY '{made}'")).await.unwrap();
    drop(one);
    until("only `app` is there", || node.connections("my-1") == 1).await;
    // Who changes their own password stays, and wakes with the new one; their other connection doesn't.
    let (mut one, mut two) = (as_user("first.last").await.unwrap(), as_user("first.last").await.unwrap());
    until("all sleep", || node.loaded() == 0).await;
    one.query("ALTER USER USER() IDENTIFIED BY 'My-0wn-new-password'").await.unwrap();
    until("all sleep", || node.loaded() == 0).await;
    assert_eq!(one.query("SELECT CURRENT_USER()").await.unwrap(), ["first.last@%"]);
    assert_eq!(two.query("SELECT 1 + 1").await.unwrap_err().0, 1045);
    one.query(&format!("SET PASSWORD = '{made}'")).await.unwrap();
    // An account's connections are closed by its name and its id. (`app` was made at 1.)
    node.disconnect_account("my-1", "app", 2);
    a.query("SELECT 1 + 1").await.unwrap();
    let mut third = Client::connect(addr, "app.my-1").await;
    node.disconnect_account("my-1", "app", 1);
    assert_eq!((third.recv().await, a.recv().await), (None, None));
    let mut a = Client::connect(addr, "app.my-1").await;

    // The same name again is another account.
    until("all sleep", || node.loaded() == 0).await;
    a.query("DROP USER 'first.last'").await.unwrap();
    a.query(&format!("CREATE USER 'first.last' IDENTIFIED BY '{made}'")).await.unwrap();
    assert_eq!(one.query("SELECT CURRENT_USER()").await.unwrap_err().0, 1045);

    // An IPv4 client on a socket for both is written as one.
    let (client, server) = tokio::io::duplex(1 << 16);
    let its = node.clone();
    tokio::spawn(async move {
        if let Some((io, resume)) = its.accept(Box::new(server), "[::ffff:10.1.2.3]:1000".parse().unwrap(), None).await {
            its.serve(io, resume, Default::default()).await;
        }
    });
    let mut c = Client::with(client, CAPS, "app.my-1", None).await.unwrap();
    assert_eq!(c.query("SELECT USER()").await.unwrap(), ["app@10.1.2.3"]);
}

/// How many warnings an answer says there are: a driver asks for them until there are none.
#[tokio::test]
async fn what_shows_the_warnings_has_none_itself() {
    let (_node, _log, addr) = node().await;
    let mut c = Client::connect(addr, "app.my-1").await;
    let mut count = async |sql: &str| {
        c.command(&[b"\x03", sql.as_bytes()].concat()).await;
        let end = c.result().await.pop().unwrap();
        // An OK in an EOF's place: nothing affected, no id, the status, the count. Or an EOF: the count, the status.
        assert_eq!(end[0], 0xfe);
        if end.len() == 5 { end[1] } else { end[5] }
    };
    assert_eq!(count("SELECT 1 / 0").await, 1);
    for sql in ["SHOW WARNINGS", "SHOW ERRORS", "SHOW COUNT(*) WARNINGS", "SHOW WARNINGS"] {
        assert_eq!(count(sql).await, 0, "{sql}");
    }
}

/// A client whose network is gone with an answer on its way to it, on a real kernel: its row is free after two and a half
/// minutes (and TCP goes on for a quarter of an hour). Run the test's binary in a network of its own:
/// `unshare -Urn <binary> --ignored a_client_whose_network_is_gone`. gVisor doesn't tell what this needs.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn a_client_whose_network_is_gone_leaves_no_locks() {
    fn ip(args: &str) {
        assert!(std::process::Command::new("ip").args(args.split(' ')).status().unwrap().success(), "ip {args}");
    }
    let (node, _log, addr) = node().await;
    ip("link set lo up");
    ip("link add va type veth peer name vb address 02:00:00:00:00:02");
    let ((connected, its), (cut, cuts)) = (tokio::sync::oneshot::channel(), std::sync::mpsc::channel::<()>());
    let (here, there) = std::sync::mpsc::channel();
    // The client's side: a thread in another network.
    std::thread::spawn(move || {
        // SAFETY: it changes this thread's network, and nothing in memory.
        let tid = unsafe {
            assert_eq!(libc::unshare(libc::CLONE_NEWNET), 0);
            libc::syscall(libc::SYS_gettid)
        };
        let (ready, listens) = std::sync::mpsc::channel();
        here.send((tid, ready)).unwrap();
        let port: u16 = listens.recv().unwrap();
        ip("addr add 10.9.0.2/24 dev vb");
        ip("link set vb up");
        connected.send(std::net::TcpStream::connect(("10.9.0.1", port)).unwrap()).unwrap();
        cuts.recv().unwrap();
        ip("addr del 10.9.0.2/24 dev vb");
        // (The network goes with its last thread, and the socket's end with it.)
        std::thread::sleep(Duration::from_secs(1000));
    });
    let (tid, ready) = tokio::task::spawn_blocking(move || there.recv().unwrap()).await.unwrap();
    ip(&format!("link set vb netns {tid}"));
    ip("addr add 10.9.0.1/24 dev va");
    ip("link set va up");
    // Or it is the router that finds it gone, after a while.
    ip("neigh replace 10.9.0.2 dev va lladdr 02:00:00:00:00:02 nud permanent");
    let listener = TcpListener::bind("10.9.0.1:0").await.unwrap();
    ready.send(listener.local_addr().unwrap().port()).unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    let far = its.await.unwrap();
    far.set_nonblocking(true).unwrap();
    let mut far = Client::with(TcpStream::from_std(far).unwrap(), CAPS, "app.my-1", None).await.unwrap();
    let mut near = Client::connect(addr, "app.my-1").await;
    near.query("CREATE DATABASE d").await.unwrap();
    near.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
    near.query("SET innodb_lock_wait_timeout = 1").await.unwrap();
    far.query("BEGIN").await.unwrap();
    far.query("INSERT INTO d.t VALUES (1)").await.unwrap();
    far.command(b"\x03SELECT SLEEP(1)").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    cut.send(()).unwrap();
    let began = std::time::Instant::now();
    while let Err((code, _)) = near.query("INSERT INTO d.t VALUES (1)").await {
        assert!(code == 1205 && began.elapsed() < Duration::from_secs(200), "{code} after {:?}", began.elapsed());
    }
    eprintln!("the row was free after {:?}", began.elapsed());
    assert!(began.elapsed() > Duration::from_secs(100), "something else ended it");
}

/// A client that is there, reads nothing for some minutes, and whose system has no room for what is on its way to it:
/// it drops that, and says so each time it comes again, in the end every 120 seconds and a little more. Six
/// minutes, on a real kernel (gVisor doesn't tell). Together with the one before:
/// `unshare -Urn sh -c 'ip link set lo up; <binary> --ignored --nocapture'`.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore]
async fn a_client_without_room_is_still_there() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (mut socket, link) = mysql_server::Socket::new(listener.accept().await.unwrap().0);
    socket.write_all(&[7; 1000]).await.unwrap();
    client.read_exact(&mut [0; 1000]).await.unwrap();
    socket2::SockRef::from(&client).set_recv_buffer_size(2048).unwrap();
    while tokio::time::timeout(Duration::from_millis(300), socket.write_all(&[7; 1400])).await.is_ok() {}
    let (began, mut gone) = (std::time::Instant::now(), Vec::new());
    while began.elapsed() < Duration::from_secs(365) {
        if link.heard() == mysql_server::Heard::Gone {
            gone.push(began.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut all = 0;
    while let Ok(Ok(n @ 1..)) = tokio::time::timeout(Duration::from_secs(130), client.read(&mut [0; 4096])).await {
        all += n;
        if all > 100 {
            break;
        }
    }
    assert!(all > 0, "it isn't there");
    assert!(gone.is_empty(), "a client that reads again later is said to be gone {} times, from {:?} to {:?}", gone.len(), gone[0], gone.last().unwrap());
}
