//! Who has closed the connection, asked from a long call: nobody else is taken for gone, whatever goes on around them,
//! and who has gone is noticed wherever the call waits and whatever became of the session before. (Which statements
//! end with their client: `gone.rs`.)

use crate::common::*;
use crate::gone::ALONE;
use budget::cores::Cores;
use mysql_server::{Config, Node};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Such a statement goes on for half a minute and more if nobody notices. (Alone on a machine it's a fraction of a second.)
const SOON: Duration = Duration::from_secs(8);

/// An answer to a client that stays may take so long on a machine that has far too much to do.
const LATE: Duration = Duration::from_secs(120);

/// What a connection takes that nobody reads, at the least: a client's end waits behind what is more. (Kernels differ in
/// what they take by themselves.)
const TAKEN: usize = 100 << 10;

async fn start(sleep_after: Duration, tls: Option<tokio_rustls::TlsAcceptor>) -> SocketAddr {
    start_on(quick().cores, sleep_after, tls).await
}

async fn start_on(cores: Arc<Cores>, sleep_after: Duration, tls: Option<tokio_rustls::TlsAcceptor>) -> SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    let node = Node::new(Config { memory: budget::Budget::new(bytes(1 << 30)), sleep_after, cores, ..quick() }, users.clone(), mysql(store, &users));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // (Its connections have the same.)
    socket2::SockRef::from(&listener).set_recv_buffer_size(2 * TAKEN).unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, tls));
    let mut c = Client::connect(addr, "app.my-1").await;
    let numbers = |n: usize| (1..=n).map(|n| format!("({n})")).collect::<Vec<_>>().join(", ");
    let rows = (1..=64).map(|n| format!("({n}, 0)")).collect::<Vec<_>>().join(", ");
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v BIGINT)", &format!("INSERT INTO d.t VALUES {rows}"), "CREATE TABLE d.s (n INT PRIMARY KEY)", &format!("INSERT INTO d.s VALUES {}", numbers(300))] {
        c.query(sql).await.unwrap();
    }
    addr
}

/// Each row is some long calls; so many rows.
fn long_calls(rows: usize) -> String {
    format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM d.s WHERE n <= {rows}", "QUOTE(".repeat(20), ")".repeat(20))
}

/// Clients in long calls, silent all the while, beside hundreds that connect, ask and go in every way: sockets' numbers
/// are used again and again. All of the first get their answers, and their sessions go on. How long an answer takes says how
/// busy the machine is; what mustn't be is that somebody waits for a place and nobody is let in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_is_there_is_never_taken_for_gone_beside_many_that_go() {
    let _alone = ALONE.lock().await;
    let (acceptor, connector) = tls_ends();
    let cores = Cores::of_machine();
    let addr = start_on(cores.clone(), Duration::from_secs(60), Some(acceptor)).await;
    let want = Client::connect(addr, "app.my-1").await.query(&long_calls(3)).await.unwrap();
    async fn stays<S: AsyncRead + AsyncWrite + Unpin>(mut c: Client<S>, n: usize, want: Vec<String>) -> usize {
        c.query("SET @mine = 7").await.unwrap();
        c.query("BEGIN").await.unwrap();
        c.query(&format!("UPDATE d.t SET v = v + 1 WHERE id = {n}")).await.unwrap();
        let (began, mut times) = (Instant::now(), 0);
        while began.elapsed() < Duration::from_secs(8) {
            assert_eq!(c.query(&long_calls(3)).await.unwrap(), want);
            assert_eq!(c.query("SELECT @mine, CONNECTION_ID()").await.unwrap(), ["7", &c.id.to_string()]);
            times += 1;
        }
        c.query("COMMIT").await.unwrap();
        times
    }
    let over = Arc::new(AtomicBool::new(false));
    // (A thread of its own: the runtime's are what is looked at.)
    let looks = std::thread::spawn({
        let over = over.clone();
        move || {
            let mut longest = Duration::ZERO;
            while !over.load(SeqCst) {
                longest = longest.max(cores.stands_still());
                std::thread::sleep(Duration::from_millis(20));
            }
            longest
        }
    });
    let gone = Arc::new(AtomicUsize::new(0));
    let churn: Vec<_> = (0..6).map(|k| {
        let (over, gone) = (over.clone(), gone.clone());
        tokio::spawn(async move {
            while !over.load(SeqCst) {
                let mut c = Client::connect(addr, "app.my-1").await;
                match k % 3 {
                    0 => drop(c.query("SELECT 1 + 1").await.unwrap()),
                    1 => c.command(&[b"\x03", long_calls(50).as_bytes()].concat()).await,
                    _ => socket2::SockRef::from(&c.io).set_linger(Some(Duration::ZERO)).unwrap(),
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
                drop(c);
                gone.fetch_add(1, SeqCst);
            }
        })
    }).collect();
    let mut all = vec![];
    for n in 1..=4 {
        all.push(tokio::spawn(PATIENCE.scope(LATE, stays(Client::connect(addr, "app.my-1").await, n, want.clone()))));
        let tls = with_tls(TcpStream::connect(addr).await.unwrap(), connector.clone(), "app.my-1", None).await;
        all.push(tokio::spawn(PATIENCE.scope(LATE, stays(tls, n + 10, want.clone()))));
    }
    let mut times = vec![];
    for t in all {
        times.push(t.await.unwrap());
    }
    over.store(true, SeqCst);
    for t in churn {
        t.await.unwrap();
    }
    let longest = looks.join().unwrap();
    println!("8 clients had {times:?} answers of long calls each, while {} others came and went; nobody was let in for {longest:?} at most", gone.load(SeqCst));
    // (Three of these at once on four processors, in debug builds: 3 s. Then all places are in long calls.)
    assert!(longest < SOON, "somebody waited for a place, and nobody was let in for {longest:?}");
    assert!(gone.load(SeqCst) > 30);
    assert_eq!(Client::connect(addr, "app.my-1").await.query("SELECT SUM(v) FROM d.t").await.unwrap(), ["8"]);
}

/// More calls than have a turn, each with a row of its own: every other client goes, some that compute and some that
/// wait. Their rows are free soon, and the others get their answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_goes_while_calls_wait_for_their_turns_is_noticed() {
    let _alone = ALONE.lock().await;
    let addr = start(Duration::from_secs(60), None).await;
    let want = Client::connect(addr, "app.my-1").await.query(&long_calls(2)).await.unwrap();
    let mut looks = Client::connect(addr, "app.my-1").await;
    let (mut stay, mut go) = (vec![], vec![]);
    for n in 1..=24 {
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("BEGIN").await.unwrap();
        c.query(&format!("SELECT v FROM d.t WHERE id = {n} FOR UPDATE")).await.unwrap();
        c.command(&[b"\x03", long_calls(if n % 2 == 0 { 2 } else { 300 }).as_bytes()].concat()).await;
        if n % 2 == 0 { stay.push(c) } else { go.push((n, c)) }
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    let began = Instant::now();
    let mut left: Vec<usize> = go.into_iter().map(|(n, _)| n).collect();
    let answers = tokio::spawn(async move {
        let mut all = vec![];
        for mut c in stay {
            let r = c.result().await;
            all.push(r.iter().any(|p| p[0] == 0xff).then(|| error(r.iter().find(|p| p[0] == 0xff).unwrap())).map_or_else(|| Ok(String::from_utf8_lossy(&r[2][1..]).into_owned()), Err));
        }
        all
    });
    let mut free = vec![];
    while !left.is_empty() && began.elapsed() < SOON * 2 {
        for n in std::mem::take(&mut left) {
            match looks.query(&format!("SELECT v FROM d.t WHERE id = {n} FOR UPDATE NOWAIT")).await {
                Ok(_) => free.push(began.elapsed()),
                Err(_) => left.push(n),
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let answers = answers.await.unwrap();
    println!("12 of 24 went: their rows were free after {:?} to {:?}; the others got {answers:?}", free.first(), free.last());
    assert!(left.is_empty() && *free.last().unwrap() < SOON, "{left:?} {free:?}");
    assert!(answers.iter().all(|a| *a == Ok(want[0].clone())), "{answers:?}");
}

/// The question belongs to the connection: also after a reset, a change of user, and a sleep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_client_is_asked_whatever_the_session_went_through() {
    let _alone = ALONE.lock().await;
    let addr = start(Duration::from_millis(200), None).await;
    let mut looks = Client::connect(addr, "app.my-1").await;
    let mut late = vec![];
    let calls = long_calls(300);
    let join = "SELECT COUNT(*) FROM d.s a JOIN d.s b JOIN d.s c JOIN d.s d WHERE a.n + b.n + c.n + d.n = -1";
    for (before, sql) in [("nothing", &calls[..]), ("nothing, and a join", join), ("reset", &calls), ("change of user", &calls), ("sleep", &calls)] {
        for ahead in [0, TAKEN] {
            let mut c = Client::connect(addr, "app.my-1").await;
            match before {
                "reset" => assert_eq!(c.ask(b"\x1f").await[0], 0),
                "change of user" => {
                    c.command(b"\x11app.my-1\0\0\0\xff\0caching_sha2_password\0").await;
                    let asked = c.recv().await.unwrap();
                    assert!(asked.starts_with(b"\xfecaching_sha2_password\0"));
                    let nonce = &asked[23..43];
                    c.send(&scramble(PASSWORD, nonce)).await;
                    assert_eq!(c.recv().await.unwrap(), [1, 3]);
                    assert_eq!(c.recv().await.unwrap()[0], 0);
                }
                "sleep" => tokio::time::sleep(Duration::from_millis(900)).await,
                _ => {}
            }
            c.query("BEGIN").await.unwrap();
            c.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE").await.unwrap();
            c.command(&[b"\x03", sql.as_bytes()].concat()).await;
            if ahead > 0 {
                c.command(&[b"\x03SELECT '", &vec![b'x'; ahead][..], b"'"].concat()).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(looks.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE NOWAIT").await.unwrap_err().0, 3572);
            c.io.shutdown().await.unwrap();
            let began = Instant::now();
            drop(c);
            while looks.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE NOWAIT").await.is_err() && began.elapsed() < SOON * 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            println!("{before}, {ahead} bytes ahead: free after {:?}", began.elapsed());
            if began.elapsed() > SOON {
                late.push((before, ahead));
            }
        }
    }
    assert!(late.is_empty(), "{late:?}");
}
