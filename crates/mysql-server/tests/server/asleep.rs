//! Idle connections keep no database loaded, wake with the next command, and follow their database
//! to another node.

use crate::common::*;
use budget::Share;
use futures::future::BoxFuture;
use mysql_server::{Config, End, Heard, Io, Link, Node, Owner, Refused, Resume, Tenure};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

async fn asleep(s: &Server) {
    until("every database is unloaded", || s.node.loaded() == 0).await;
}

#[tokio::test]
async fn a_database_unloads_under_its_idle_connections_and_wakes_with_a_query() {
    let s = server(quick(), None).await;
    let (mut a, mut b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    a.query("set kept").await.unwrap();
    a.ask(b"\x02shop").await;
    a.ask(b"\x16begin").await;
    a.command(b"\x16echo ?").await;
    for _ in 0..3 {
        a.recv().await.unwrap();
    }
    a.command(&[&[0x17, 2, 0, 0, 0, 0, 1, 0, 0, 0][..], b"\0\x01\x03\0\x05\0\0\0"].concat()).await;
    a.result().await;
    asleep(&s).await;
    // (On a slow machine it slept in between, too.)
    let opened = s.counts.opened.load(SeqCst);
    assert_eq!((s.counts.closed.load(SeqCst), s.node.connections("my-1")), (opened, 2));

    // What pools ask to see whether a connection lives doesn't wake it, nor does closing a statement.
    assert_eq!(a.ask(b"\x0e").await[0], 0);
    assert_eq!(b.query("SELECT 1").await.unwrap(), ["1"]);
    a.command(b"\x19\x01\0\0\0").await;
    assert_eq!(b.ask(b"\x0e").await[0], 0);
    assert_eq!((s.node.loaded(), s.counts.opened.load(SeqCst)), (0, opened));

    // The session is as it was: its variable, its schema, its statements and their parameters' types.
    a.command(&[&[0x17, 2, 0, 0, 0, 0, 1, 0, 0, 0][..], b"\0\0\x08\0\0\0"].concat()).await;
    assert_eq!(a.result().await[2][2..], *b"\x06Int(8)");
    assert_eq!(a.query("get").await.unwrap(), ["kept", "shop", "app", "false"]);
    assert_eq!(b.query("get").await.unwrap()[..2], ["", ""]);
    assert!(s.counts.opened.load(SeqCst) > opened);
    // Its ids go on where they were.
    assert_eq!(a.ask(b"\x16begin").await[1], 3);

    // It can't be opened for a while: the connections stay, and nothing says that they are gone.
    asleep(&s).await;
    s.counts.broken.store(true, SeqCst);
    assert_eq!(a.query("get").await.unwrap_err(), (1105, "#HY000The database couldn't be opened just now: try again".into()));
    s.counts.broken.store(false, SeqCst);
    assert_eq!(a.query("get").await.unwrap(), ["kept", "shop", "app", "false"]);
}

/// Who waits for a database that is being restored is told so before they give up by themselves, at a login and when a session wakes. The
/// session stays as it was, and goes on with the next statement once the database is there.
#[tokio::test]
async fn who_waits_for_a_restored_database_is_told() {
    let s = server(Config { restoring_after: Duration::from_millis(50), ..quick() }, None).await;
    let mut a = Client::connect(s.addr, "app.my-1").await;
    a.query("set kept").await.unwrap();
    asleep(&s).await;
    s.counts.restoring.store(true, SeqCst);
    assert_eq!(a.query("get").await.unwrap_err(), (1105, "#HY000The database is being restored just now: try again".into()));
    let e = Client::log_in(s.addr, "app.my-1", PASSWORD).await.err().unwrap();
    assert_eq!(error(&e), (1105, "#08S01The database is being restored just now: try again".into()));
    s.counts.restoring.store(false, SeqCst);
    assert_eq!(a.query("get").await.unwrap()[0], "kept");
    Client::connect(s.addr, "app.my-1").await;
}

/// Sleeping costs a database nothing, so what it may leave in memory has an end.
#[tokio::test]
async fn sessions_that_hold_too_much_arent_kept_asleep() {
    let s = server(Config { asleep: bytes(100_000), ..quick() }, None).await;
    let (mut a, mut b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    a.query(&format!("set {}", "x".repeat(60_000))).await.unwrap();
    asleep(&s).await;
    b.query(&format!("set {}", "x".repeat(60_000))).await.unwrap();
    assert_eq!(b.recv().await, None);
    assert_eq!(a.query("get").await.unwrap()[0].len(), 60_000);
}

#[tokio::test]
async fn a_transaction_or_a_cursor_keeps_the_session_awake() {
    let s = server(quick(), None).await;
    let mut a = Client::connect(s.addr, "app.my-1").await;
    a.query("begin").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((s.node.loaded(), s.counts.closed.load(SeqCst)), (1, 0));
    a.query("commit").await.unwrap();
    asleep(&s).await;
    a.command(b"\x16rows 3 1").await;
    for _ in 0..2 {
        a.recv().await.unwrap();
    }
    a.command(b"\x17\x01\0\0\0\x01\x01\0\0\0").await;
    for _ in 0..3 {
        a.recv().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.node.loaded(), 1);
    assert_eq!(a.ask(b"\x1a\x01\0\0\0").await[0], 0);
    asleep(&s).await;
}

#[tokio::test]
async fn wait_timeout_ends_a_sleeping_connection_and_a_deleted_user_doesnt_wake() {
    let s = server(quick(), None).await;
    let (mut a, mut b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "reader.my-1").await);
    a.query("set wait=200").await.unwrap();
    a.seq = 0;
    let (code, message) = error(&a.recv().await.unwrap());
    assert!(code == 4031 && message.starts_with("#HY000The client was disconnected by the server because of inactivity."));
    assert_eq!(a.recv().await, None);
    asleep(&s).await;
    s.users.gone.lock().push("reader".into());
    assert_eq!(b.ask(b"\x0e").await[0], 0);
    let opened = s.counts.opened.load(SeqCst);
    assert_eq!(b.query("get").await.unwrap_err().0, 1045);
    assert_eq!((b.recv().await, s.counts.opened.load(SeqCst)), (None, opened));
    // One user's connections, closed from outside.
    let (mut a, mut p) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-2").await);
    s.node.disconnect("my-1", Some("app"));
    assert_eq!(a.recv().await, None);
    assert_eq!(p.query("select 1").await.unwrap(), ["1"]);
    s.node.evict("my-2").await;
    assert_eq!((p.recv().await, s.node.is_loaded("my-2")), (None, false));
}

/// A year is a year for who sleeps, and a day for who holds something.
#[tokio::test]
async fn a_long_wait_timeout_is_for_those_asleep() {
    let s = server(Config { max_wait: Duration::from_millis(1500), ..quick() }, None).await;
    let (mut a, mut b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-2").await);
    for c in [&mut a, &mut b] {
        c.query("set wait=31536000000").await.unwrap();
    }
    a.query("begin").await.unwrap();
    a.seq = 0;
    assert_eq!(error(&a.recv().await.unwrap()).0, 4031);
    // This one has done nothing for as long.
    assert_eq!(b.query("select 1").await.unwrap(), ["1"]);
}

/// A client that vanished with an answer on its way to it: its transaction ends, and whoever holds nothing isn't
/// looked at.
#[tokio::test]
async fn a_client_that_vanished_holds_nothing_for_long() {
    let s = server(quick(), None).await;
    let connect = async |link: Link| {
        let (client, end) = tokio::io::duplex(1 << 16);
        let node = s.node.clone();
        tokio::spawn(async move {
            let (io, resume) = node.accept(Box::new(end), "127.0.0.1:1".parse().unwrap(), None).await.unwrap();
            node.serve(io, resume, link).await;
        });
        Client::with(client, CAPS, "app.my-1", None).await.unwrap()
    };
    let (gone, looks) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let link = || {
        let (gone, looks) = (gone.clone(), looks.clone());
        Link::new(move || {
            looks.fetch_add(1, SeqCst);
            if gone.load(SeqCst) { Heard::Gone } else { Heard::Waiting }
        }, || false, || false)
    };
    let mut sleeps = connect(link()).await;
    sleeps.query("set kept").await.unwrap();
    asleep(&s).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(looks.load(SeqCst), 0);
    let mut holds = connect(link()).await;
    holds.query("begin").await.unwrap();
    // It reads slowly: that is no reason.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(looks.load(SeqCst) > 0 && s.node.loaded() == 1);
    assert_eq!(holds.ask(b"\x0e").await[0], 0);
    gone.store(true, SeqCst);
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), holds.recv()).await.expect("its transaction stays"), None);
    asleep(&s).await;
    assert_eq!(s.node.connections("my-1"), 1);
}

/// One that takes nothing of its answer has as long as it asked for, if it is there and nobody ends it. Also of an
/// answer's last part, which TLS has taken already.
#[tokio::test(start_paused = true)]
async fn a_client_that_takes_nothing_isnt_waited_for_without_end() {
    async fn asks<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(mut c: Client<S>, sql: &str) -> Client<S> {
        c.command(&[b"\x03", sql.as_bytes()].concat()).await;
        c
    }
    let s = server(quick(), None).await;
    let (acceptor, connector) = tls_ends();
    for (tls, there, killed) in [false, true].into_iter().flat_map(|tls| [(tls, true, false), (tls, false, false), (tls, true, true)]) {
        let (client, end) = tokio::io::duplex(4096);
        let (node, link) = (s.node.clone(), Link::new(move || if there { Heard::Waiting } else { Heard::Gone }, || false, || false));
        let acceptor = tls.then(|| acceptor.clone());
        let served = tokio::spawn(async move {
            let (io, resume) = node.accept(Box::new(end), "127.0.0.1:1".parse().unwrap(), acceptor.as_ref()).await.unwrap();
            node.serve(io, resume, link).await;
        });
        // (Neither is dropped before the server ends it.)
        let _plain;
        let _over_tls;
        if tls {
            _over_tls = asks(with_tls(client, connector.clone(), "app.my-1", None).await, "rows 20 1000").await;
        } else {
            _plain = asks(Client::with(client, CAPS, "app.my-1", None).await.unwrap(), "rows 1000 1000").await;
        }
        let began = tokio::time::Instant::now();
        if killed {
            tokio::time::sleep(Duration::from_secs(1)).await;
            s.node.disconnect("my-1", None);
        }
        let took = tokio::time::timeout(Duration::from_secs(600), served).await.map(|r| r.unwrap()).map(|()| began.elapsed());
        let within = if killed { 0..5 } else if there { 59..70 } else { 0..20 };
        assert!(took.as_ref().is_ok_and(|t| within.contains(&t.as_secs())), "TLS {tls}, there {there}, killed {killed}: {took:?}");
    }
}

/// A KILL that comes in the middle of falling asleep or waking counts, also for a statement that waits
/// for its session.
#[tokio::test]
async fn a_kill_between_awake_and_asleep_is_heard() {
    let s = server(quick(), None).await;
    for wakes in [false, true] {
        *s.counts.slow.lock() = Duration::ZERO;
        let mut c = Client::connect(s.addr, "app.my-1").await;
        if wakes {
            asleep(&s).await;
        }
        *s.counts.slow.lock() = Duration::from_millis(300);
        if wakes {
            c.command(b"\x03sleep 15000").await;
        }
        until("it is in the middle of it", || s.counts.between.load(SeqCst) == 1).await;
        s.node.disconnect("my-1", Some("app"));
        let over = tokio::time::timeout(Duration::from_secs(3), c.recv()).await;
        assert_eq!(over.expect("it is closed"), None);
        until("nothing is left of it", || s.node.connections("my-1") == 0 && s.counts.running.lock().is_empty()).await;
    }
}

/// A database whose closing went wrong opens again.
#[tokio::test]
async fn a_database_opens_after_its_closing_panicked() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    s.counts.breaks.store(true, SeqCst);
    until("it broke", || s.counts.closed.load(SeqCst) == 1).await;
    let again = tokio::time::timeout(Duration::from_secs(3), c.query("select 1, 2")).await;
    assert_eq!(again.expect("it is opened").unwrap(), ["1", "2"]);
}

#[tokio::test]
async fn a_node_that_stops_ends_what_must_end() {
    let s = server(quick(), None).await;
    let mut idle = Client::connect(s.addr, "app.my-1").await;
    asleep(&s).await;
    let (mut running, mut open, mut soon) = (Client::connect(s.addr, "app.my-2").await, Client::connect(s.addr, "app.my-2").await, Client::connect(s.addr, "app.my-2").await);
    running.command(b"\x03sleep 15000").await;
    open.query("begin").await.unwrap();
    soon.command(b"\x03sleep 200").await;
    while open.query("list").await.unwrap()[0].matches("sleep").count() < 2 {}
    let node = s.node.clone();
    let stop = tokio::spawn(async move { node.shutdown().await });
    assert_eq!(idle.recv().await, None);
    // Within the grace a statement ends well, and a transaction may.
    assert_eq!(soon.recv().await.unwrap()[0], 0);
    assert_eq!(open.query("select 1").await.unwrap(), ["1"]);
    assert_eq!(error(&running.recv().await.unwrap()), (1053, "#08S01Server shutdown in progress".into()));
    assert_eq!((running.recv().await, open.recv().await, soon.recv().await), (None, None, None));
    tokio::time::timeout(Duration::from_secs(5), stop).await.unwrap().unwrap();
    assert_eq!((s.node.loaded(), s.counts.closed.load(SeqCst)), (0, s.counts.opened.load(SeqCst)));
    assert!(TcpStream::connect(s.addr).await.is_err());
}

/// A cluster in one process: who owns which database, and the nodes by name.
#[derive(Clone)]
struct Cluster {
    places: Places,
    ending: Arc<parking_lot::Mutex<HashMap<String, CancellationToken>>>,
}

struct Member(String, Cluster);
struct Stay(CancellationToken);

impl Tenure for Stay {
    fn ending(&self) -> BoxFuture<'static, ()> {
        let ending = self.0.clone();
        Box::pin(async move { ending.cancelled().await })
    }
    fn holds(&self) -> bool {
        true
    }
}

impl Owner for Member {
    fn claim<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async move {
            let owner = self.1.places.lock()[db].clone();
            if owner != self.0 {
                return Err(Refused::Elsewhere(owner));
            }
            let ending = CancellationToken::new();
            self.1.ending.lock().insert(db.into(), ending.clone());
            Ok(Box::new(Stay(ending)) as Box<dyn Tenure>)
        })
    }

    fn is_elsewhere(&self, db: &str) -> bool {
        self.1.places.lock().get(db).is_some_and(|owner| *owner != self.0)
    }
}

/// What the control plane does between accepting and serving: hand the connection on to its owner
/// over a stream between the nodes.
fn go_on(nodes: Arc<HashMap<String, Arc<Node<Fake>>>>, at: String, io: Io, resume: Resume) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        if let End::Elsewhere { node, mut io, resume, place: _place } = nodes[&at].serve(io, resume, Link::default()).await {
            let (mut here, mut there) = tokio::io::duplex(1 << 16);
            let nodes = nodes.clone();
            tokio::spawn(async move {
                let resume = Resume::receive(&mut there).await.unwrap();
                go_on(nodes, node, Box::new(there), resume).await
            });
            resume.send(&mut here).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut io, &mut here).await;
        }
    })
}

/// Two nodes, `a` and `b`, of a cluster in which `my-1` is `b`'s. Clients come by `a`.
struct Two {
    cluster: Cluster,
    nodes: Arc<HashMap<String, Arc<Node<Fake>>>>,
    counts: HashMap<&'static str, Arc<Counts>>,
    users: HashMap<&'static str, Arc<Users>>,
    addr: SocketAddr,
}

async fn two(cfg: impl Fn() -> Config) -> Two {
    let cluster = Cluster { places: Places::default(), ending: Arc::default() };
    cluster.places.lock().insert("my-1".into(), "b".into());
    let (mut nodes, mut counts, mut users) = (HashMap::new(), HashMap::new(), HashMap::new());
    for name in ["a", "b"] {
        let engine = Fake::default();
        counts.insert(name, engine.0.clone());
        let of = Arc::new(Users::default());
        *of.owner.lock() = Some("payer".into());
        users.insert(name, of.clone());
        let node = Node::new(cfg(), of, engine);
        node.set_owner(Arc::new(Member(name.into(), cluster.clone())));
        nodes.insert(name.to_string(), node);
    }
    let nodes = Arc::new(nodes);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let front = nodes.clone();
    tokio::spawn(async move {
        loop {
            let (socket, peer) = listener.accept().await.unwrap();
            let front = front.clone();
            tokio::spawn(async move {
                if let Some((io, resume)) = front["a"].accept(Box::new(socket), peer, None).await {
                    go_on(front, "a".into(), io, resume).await;
                }
            });
        }
    });
    Two { cluster, nodes, counts, users, addr }
}

/// A connection whose database is another node's has a place at the one it came to as well, for as long as it's there.
#[tokio::test]
async fn who_passes_through_a_node_has_one_of_its_places() {
    let Two { cluster, addr, .. } = two(|| Config { connections: Share { node: 2, owner: 2, database: 2 }, ..quick() }).await;
    cluster.places.lock().insert("my-2".into(), "a".into());
    let mut passes = Client::connect(addr, "app.my-1").await;
    passes.query("get").await.unwrap();
    let _stays = Client::connect(addr, "app.my-2").await;
    let one_more = async || Client::with(TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-2", None).await;
    assert_eq!(error(&one_more().await.err().unwrap()).0, 1040);
    drop(passes);
    let began = std::time::Instant::now();
    while let Err(e) = one_more().await {
        assert!(error(&e).0 == 1040 && began.elapsed() < Duration::from_secs(5), "its place never came free");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_connection_follows_its_database_from_node_to_node() {
    let Two { cluster, nodes, counts, users, addr } = two(|| Config { grace: Duration::from_secs(5), ..quick() }).await;
    let opened = |n: &str| counts[n].opened.load(SeqCst);
    let mut c = Client::connect(addr, "app.my-1").await;
    c.query("set kept").await.unwrap();
    assert_eq!((opened("a"), opened("b")), (0, 1));
    // Who it is was looked up at the login and where the database is, and who pays only at the login: it came along.
    let asked = |n: &str| (users[n].lookups.load(SeqCst), users[n].payers.load(SeqCst));
    assert_eq!((asked("a"), asked("b")), ((1, 1), (1, 0)));
    // The connection's id is the one it was greeted with, wherever it is.
    assert_eq!(nodes["b"].connections("my-1"), 1);

    // The database moves while the connection sleeps: the next query finds it.
    until("it sleeps", || nodes["b"].loaded() == 0).await;
    cluster.places.lock().insert("my-1".into(), "a".into());
    assert_eq!(c.query("get").await.unwrap()[0], "kept");
    assert_eq!((opened("a"), opened("b")), (1, 1));
    // Where it slept nobody asks for anything any more: the database has left.
    assert_eq!((asked("a"), asked("b")), ((2, 1), (1, 0)));

    // It moves while in use: what is open may end first, then the session sleeps and follows.
    c.query("begin").await.unwrap();
    cluster.places.lock().insert("my-1".into(), "b".into());
    cluster.ending.lock()["my-1"].cancel();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(c.query("get").await.unwrap()[0], "kept");
    assert_eq!((counts["a"].closed.load(SeqCst), opened("b")), (0, 1));
    c.query("commit").await.unwrap();
    until("the old owner lets go", || nodes["a"].loaded() == 0).await;
    assert_eq!(counts["a"].closed.load(SeqCst), 1);
    assert_eq!(c.query("get").await.unwrap()[0], "kept");
    assert_eq!(opened("b"), 2);

    // It wakes, and while it waits for a slow catalog the database leaves: it goes after it, and doesn't wait for the answer.
    until("it sleeps", || nodes["b"].loaded() == 0).await;
    let had = asked("b").0;
    users["b"].takes.store(5000, SeqCst);
    c.command(b"\x03get").await;
    until("its user is looked up", || asked("b").0 == had + 1).await;
    cluster.places.lock().insert("my-1".into(), "a".into());
    let left = std::time::Instant::now();
    assert!(c.result().await.iter().all(|p| p[0] != 0xff) && left.elapsed() < Duration::from_secs(2), "{:?}", left.elapsed());
    users["b"].takes.store(0, SeqCst);
    until("it sleeps again", || nodes["a"].loaded() == 0).await;
    cluster.places.lock().insert("my-1".into(), "b".into());

    // Storage says somebody else has it: nothing is written any more, and who used it is closed. (The
    // transaction keeps it loaded until then.)
    c.query("begin").await.unwrap();
    let closed = counts["b"].closed.load(SeqCst);
    counts["b"].lost.cancel();
    assert_eq!(c.recv().await, None);
    until("it is dropped", || nodes["b"].loaded() == 0).await;
    assert_eq!(counts["b"].closed.load(SeqCst), closed);
}

/// The same for one who is told late whether the database that is open is still the current one.
#[tokio::test]
async fn a_slow_look_at_an_open_database_doesnt_keep_it_from_leaving() {
    let cluster = Cluster { places: Places::default(), ending: Arc::default() };
    cluster.places.lock().insert("my-1".into(), "a".into());
    let s = server(Config { grace: Duration::from_secs(5), ..quick() }, None).await;
    s.node.set_owner(Arc::new(Member("a".into(), cluster.clone())));
    let (mut holds, mut waits) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    waits.query("get").await.unwrap();
    holds.query("begin").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.counts.current_takes.store(5000, SeqCst);
    waits.command(b"\x03get").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    cluster.places.lock().insert("my-1".into(), "b".into());
    cluster.ending.lock()["my-1"].cancel();
    let began = std::time::Instant::now();
    holds.query("commit").await.unwrap();
    until("it has left", || s.node.loaded() == 0).await;
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
}

/// A session that slept for long doesn't bring along who paid for its database then: the next owner asks, as it may be another by now.
#[tokio::test]
async fn an_old_payer_isnt_taken_along() {
    let two = two(|| Config { look_again: Duration::from_millis(100), ..quick() }).await;
    let mut c = Client::connect(two.addr, "app.my-1").await;
    c.query("set kept").await.unwrap();
    until("it sleeps", || two.nodes["b"].loaded() == 0).await;
    let asked = |n: &str| two.users[n].payers.load(SeqCst);
    // (At the login.)
    assert_eq!(asked("a"), 1);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let there = asked("b");
    two.cluster.places.lock().insert("my-1".into(), "a".into());
    assert_eq!(c.query("get").await.unwrap()[0], "kept");
    assert!(asked("a") >= 2 && asked("b") == there, "{} {} {there}", asked("a"), asked("b"));
}

/// The engine's store rolls back what nobody uses for ten minutes: the session sleeps then.
#[tokio::test]
async fn a_forgotten_transaction_lets_its_database_go_once_it_is_over() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("begin 200").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(s.node.loaded(), 0, "2.3 s after its transaction was over (sleep_after is 60 ms)");
}

/// What pools ask to see whether a connection works neither wakes a session nor keeps one awake.
#[tokio::test]
async fn pings_dont_keep_a_database_loaded() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("set 1").await.unwrap();
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert_eq!(c.ask(b"\x0e").await[0], 0);
    }
    assert_eq!((s.node.loaded(), s.counts.closed.load(SeqCst)), (0, 1), "after 1.5 s of nothing but pings (sleep_after is 60 ms)");
}

/// A new password ends what the old one opened, also where nobody closed it.
#[tokio::test]
async fn a_session_that_slept_through_a_new_password_doesnt_wake() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    asleep(&s).await;
    *s.users.password.lock() = Some("another".into());
    assert_eq!(c.query("get").await.unwrap_err().0, 1045);
    assert_eq!(c.recv().await, None);
}

/// The database is here until `lost`; whoever holds it isn't told before `ending`.
#[derive(Clone, Default)]
struct Until {
    lost: Arc<AtomicBool>,
    ending: CancellationToken,
}

impl Tenure for Until {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(self.ending.clone().cancelled_owned())
    }
    fn holds(&self) -> bool {
        !self.lost.load(SeqCst)
    }
}

impl Owner for Until {
    fn claim<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Tenure>) })
    }
}

/// Who has it now may have opened it: a write of the old owner's would throw them out.
#[tokio::test]
async fn a_database_that_is_lost_is_let_go_at_once_and_nothing_written() {
    for lost in [false, true] {
        let s = server(Config { grace: Duration::from_millis(700), ..quick() }, None).await;
        let until_lost = Until::default();
        s.node.set_owner(Arc::new(until_lost.clone()));
        let mut c = Client::connect(s.addr, "app.my-1").await;
        c.query("begin").await.unwrap();
        until_lost.lost.store(lost, SeqCst);
        until_lost.ending.cancel();
        let began = std::time::Instant::now();
        until("it is unloaded", || s.node.loaded() == 0).await;
        assert_eq!(s.counts.closed.load(SeqCst), !lost as usize);
        // The transaction had its time only where the database was being handed over.
        assert_eq!(began.elapsed() < Duration::from_millis(600), lost, "{:?}", began.elapsed());
    }
}

/// A database is to leave, and a transaction holds it up, so it goes on here for a while. Whoever wakes meanwhile waits for that, and
/// is looked up then: somebody who was deleted doesn't get in by it.
#[tokio::test]
async fn who_wakes_while_a_database_is_leaving_is_looked_up_if_it_stays() {
    let s = server(Config { grace: Duration::from_secs(5), ..quick() }, None).await;
    let owner = Until::default();
    s.node.set_owner(Arc::new(owner.clone()));
    let (mut holds, mut stays, mut gone) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "reader.my-1").await);
    holds.query("begin").await.unwrap();
    for c in [&mut stays, &mut gone] {
        c.query("get").await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    owner.ending.cancel();
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.users.gone.lock().push("reader".into());
    let began = std::time::Instant::now();
    let (stays, gone) = tokio::join!(stays.query("get"), gone.query("get"));
    assert!(stays.is_ok() && began.elapsed() < Duration::from_secs(3), "{stays:?} {:?}", began.elapsed());
    assert_eq!(gone.unwrap_err().0, 1045);
    holds.query("commit").await.unwrap();
}

/// It stays, and whoever woke meanwhile holds it while they wait for a slow catalog. That doesn't hold up its next move: they let go.
#[tokio::test]
async fn who_waits_to_be_looked_up_doesnt_keep_a_database_from_leaving() {
    let cluster = Cluster { places: Places::default(), ending: Arc::default() };
    cluster.places.lock().insert("my-1".into(), "a".into());
    let s = server(Config { grace: Duration::from_secs(5), ..quick() }, None).await;
    s.node.set_owner(Arc::new(Member("a".into(), cluster.clone())));
    let (mut holds, mut waits) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    waits.query("get").await.unwrap();
    holds.query("begin").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // It is to leave, and can't: from half a second on it goes on here.
    s.users.takes.store(5000, SeqCst);
    let had = s.users.lookups.load(SeqCst);
    cluster.ending.lock()["my-1"].cancel();
    tokio::time::sleep(Duration::from_millis(50)).await;
    waits.command(b"\x03get").await;
    until("it's looked up, with the database open", || s.users.lookups.load(SeqCst) == had + 1).await;
    // What was in the way is over: the second try has an eighth of a second.
    cluster.places.lock().insert("my-1".into(), "b".into());
    let began = std::time::Instant::now();
    holds.query("commit").await.unwrap();
    until("it has left", || s.node.loaded() == 0).await;
    // (If they held on it would be after four fifths of the move's time, 4 seconds.)
    assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
}

/// Its move waits, the others go on, and then it is lost: whoever has held it since before the move hears of that by their lease,
/// as a console's query does, which has no connection that is closed.
#[tokio::test]
async fn whoever_holds_a_database_that_is_lost_while_it_moves_hears_of_it() {
    let ms = Duration::from_millis;
    for by_storage in [false, true] {
        let s = server(Config { grace: ms(10_000), ..quick() }, None).await;
        let owner = Until::default();
        s.node.set_owner(Arc::new(owner.clone()));
        let held = s.node.open("my-1").await.unwrap();
        owner.ending.cancel();
        // The first moment is over once somebody else may have it.
        drop(tokio::time::timeout(ms(5000), async {
            tokio::time::sleep(ms(50)).await;
            s.node.open("my-1").await.unwrap()
        }).await.expect("others go on"));
        if by_storage { s.counts.lost.cancel() } else { owner.lost.store(true, SeqCst) }
        tokio::time::timeout(ms(3000), held.over()).await.unwrap_or_else(|_| panic!("it isn't told; by storage: {by_storage}"));
    }
}

/// While a database is being handed over, everybody who wants it waits for those who hold something. A
/// client that says nothing holds them up for less long than one that works.
#[tokio::test]
async fn a_silent_transaction_holds_a_move_up_for_less_long() {
    let s = server(Config { grace: Duration::from_secs(20), idle_grace: Duration::from_millis(600), ..quick() }, None).await;
    let owner = Until::default();
    s.node.set_owner(Arc::new(owner.clone()));
    let (mut silent, mut works, mut runs) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    silent.query("begin").await.unwrap();
    works.query("begin").await.unwrap();
    // It was silent before: that isn't held against it.
    tokio::time::sleep(Duration::from_millis(700)).await;
    runs.command(b"\x03sleep 1800").await;
    let began = std::time::Instant::now();
    owner.ending.cancel();
    let working = async {
        while began.elapsed() < Duration::from_millis(1500) {
            works.query("select 5").await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        drop(works);
    };
    let silent = async {
        assert_eq!(silent.recv().await, None);
        began.elapsed()
    };
    let (silent, (), runs) = tokio::join!(silent, working, runs.recv());
    assert!(silent > Duration::from_millis(500) && silent < Duration::from_millis(1400), "{silent:?}");
    assert_eq!(runs.unwrap()[0], 0, "the statement ends well");
    until("it is unloaded", || s.node.loaded() == 0).await;
}

/// One node, and what ends its databases' stays: a database that left it is opened there anew.
async fn alone(cfg: Config) -> (Server, Cluster) {
    let s = server(cfg, None).await;
    let cluster = Cluster { places: Places::default(), ending: Arc::default() };
    cluster.places.lock().insert("my-1".into(), "a".into());
    s.node.set_owner(Arc::new(Member("a".into(), cluster.clone())));
    (s, cluster)
}

/// Asks until `over`: how long the longest answer took.
async fn asks_on(c: &mut Client, over: impl Fn() -> bool) -> Duration {
    let mut longest = Duration::ZERO;
    while !over() {
        let asked = std::time::Instant::now();
        c.query("get").await.unwrap();
        longest = longest.max(asked.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    longest
}

/// A database can't move while a transaction is open. The others wait for a moment at the beginning and at the end, and
/// between those it's a day like any other, also for who logs in, or says nothing for a while.
#[tokio::test]
async fn others_go_on_while_a_transaction_holds_a_move_up() {
    let ms = Duration::from_millis;
    let (s, cluster) = alone(Config { grace: ms(5000), idle_grace: ms(500), sleep_after: ms(10_000), ..quick() }).await;
    let (mut long, mut busy, mut quiet) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    long.query("begin").await.unwrap();
    let opened = || s.counts.opened.load(SeqCst);
    let began = std::time::Instant::now();
    cluster.ending.lock()["my-1"].cancel();
    let transaction = async {
        while began.elapsed() < ms(4500) {
            long.query("select 5").await.unwrap();
            tokio::time::sleep(ms(50)).await;
        }
        assert_eq!(opened(), 1);
        long.query("commit").await.unwrap();
    };
    let others = async {
        tokio::time::sleep(ms(1000)).await;
        let asked = std::time::Instant::now();
        quiet.query("get").await.unwrap();
        Client::connect(s.addr, "app.my-1").await.query("get").await.unwrap();
        assert!(asked.elapsed() < ms(1000) && opened() == 1, "they waited {:?}", asked.elapsed());
    };
    let (longest, (), ()) = tokio::join!(asks_on(&mut busy, || opened() > 1), transaction, others);
    assert!(longest < ms(2500), "somebody waited {longest:?} for a transaction of 4.5 s");
    assert!(began.elapsed() < ms(6500), "{:?}", began.elapsed());
    // It said nothing for 3 s, and had nothing open.
    quiet.query("get").await.unwrap();
}

/// `n` databases of this node's, with a client each.
async fn with_clients(s: &Server, cluster: &Cluster, n: usize) -> Vec<Client> {
    let mut clients = Vec::new();
    for id in (1..=n).map(|n| format!("my-{n}")) {
        cluster.places.lock().insert(id.clone(), "a".into());
        let mut c = Client::connect(s.addr, &format!("app.{id}")).await;
        c.query("get").await.unwrap();
        clients.push(c);
    }
    clients
}

/// All databases have to leave at the same moment, and closing them takes a while. Each one's clients wait for its own close and those of a
/// few others, not for all.
#[tokio::test]
async fn databases_that_leave_together_go_a_few_at_a_time() {
    const N: usize = 40;
    let ms = Duration::from_millis;
    // (So much time that on a busy machine too, where a close takes several times as long, everybody gets a turn: who doesn't leaves with
    // all others that didn't.)
    let (s, cluster) = alone(Config { grace: ms(200_000), sleep_after: ms(60_000), unload_after: ms(60_000), ..quick() }).await;
    let mut clients = with_clients(&s, &cluster, N).await;
    s.counts.close_computes.store(30, SeqCst);
    let began = std::time::Instant::now();
    cluster.ending.lock().values().for_each(|e| e.cancel());
    // What others had of the processor meanwhile, and not the time: on a busy machine that says little.
    let (over, done) = (|| s.counts.closed.load(SeqCst) >= N, || s.counts.slices.load(SeqCst));
    let waited = futures::future::join_all(clients.iter_mut().map(|c| async move {
        let mut longest = 0;
        while !over() {
            let before = done();
            c.query("get").await.unwrap();
            longest = longest.max(done() - before);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        longest
    }))
    .await;
    let (all, longest) = (done(), *waited.iter().max().unwrap());
    println!("all had left after {:?}; nobody waited for more than {longest} of {all} steps", began.elapsed());
    assert!(longest < all / 2, "somebody waited for {longest} of {all} steps");
}

/// A database that is at work for its clients stays open while nobody uses it, until it's done. If it has to leave it does, as any other.
#[tokio::test]
async fn a_database_at_work_stays_open_until_it_has_to_leave() {
    let ms = Duration::from_millis;
    for leaves in [false, true] {
        let (s, cluster) = alone(quick()).await;
        s.counts.at_work.store(true, SeqCst);
        let clients = with_clients(&s, &cluster, 3).await;
        drop(clients);
        tokio::time::sleep(ms(1500)).await;
        assert_eq!((s.node.loaded(), s.counts.closed.load(SeqCst)), (3, 0), "nobody uses them");
        match leaves {
            true => cluster.ending.lock().values().for_each(|e| e.cancel()),
            false => s.counts.at_work.store(false, SeqCst),
        }
        let began = std::time::Instant::now();
        until("they are closed", || s.counts.closed.load(SeqCst) == 3).await;
        assert!(began.elapsed() < ms(4000), "{:?}", began.elapsed());
    }
}

/// Databases whose clients don't end their transactions hold nobody else up, and are gone when their time is over, as if each left alone.
#[tokio::test]
async fn transactions_in_the_way_of_some_hold_no_other_database_up() {
    let ms = Duration::from_millis;
    let (s, cluster) = alone(Config { grace: ms(3000), idle_grace: ms(10_000), sleep_after: ms(10_000), unload_after: ms(10_000), ..quick() }).await;
    let mut clients = with_clients(&s, &cluster, 24).await;
    for c in &mut clients[..12] {
        c.query("begin").await.unwrap();
    }
    let began = std::time::Instant::now();
    cluster.ending.lock().values().for_each(|e| e.cancel());
    until("those without one have left", || s.counts.closed.load(SeqCst) >= 12).await;
    let (free, closed) = (began.elapsed(), s.counts.closed.load(SeqCst));
    while s.counts.closed.load(SeqCst) < 24 {
        assert!(began.elapsed() < ms(4500), "{} have left", s.counts.closed.load(SeqCst));
        tokio::time::sleep(ms(5)).await;
    }
    println!("{closed} had left after {free:?}, all after {:?}", began.elapsed());
    assert!(free < ms(1200), "{free:?}");
}

/// Who waits for their turn serves its clients only as long as the database is this node's.
#[tokio::test]
async fn a_database_that_is_lost_while_it_waits_for_its_turn_is_let_go_at_once() {
    let ms = Duration::from_millis;
    let s = server(Config { grace: ms(10_000), sleep_after: ms(10_000), unload_after: ms(10_000), ..quick() }, None).await;
    let owner = Until::default();
    let (lost, ending) = (owner.lost.clone(), owner.ending.clone());
    s.node.set_owner(Arc::new(owner));
    let mut clients = Vec::new();
    for n in 1..=12 {
        clients.push(Client::connect(s.addr, &format!("app.my-{n}")).await);
    }
    // Each of those that go first takes longer than this test.
    s.counts.close_computes.store(60_000, SeqCst);
    ending.cancel();
    tokio::time::sleep(ms(100)).await;
    let mut served = 0;
    for c in &mut clients {
        served += tokio::time::timeout(ms(50), c.query("get")).await.is_ok() as usize;
    }
    assert!(served >= 4, "{served} of those that wait were served");
    lost.store(true, SeqCst);
    let began = std::time::Instant::now();
    until("those that wait are gone", || s.node.loaded() <= 8).await;
    assert!(began.elapsed() < ms(500), "{:?}", began.elapsed());
}

/// What was in the way is over, and nothing else is: the database moves then, however busy it is.
#[tokio::test]
async fn a_move_is_made_as_soon_as_the_transaction_in_its_way_is_over() {
    let ms = Duration::from_millis;
    let (s, cluster) = alone(Config { grace: ms(10_000), sleep_after: ms(10_000), ..quick() }).await;
    let (mut long, mut busy) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    long.query("begin").await.unwrap();
    let opened = || s.counts.opened.load(SeqCst);
    let began = std::time::Instant::now();
    cluster.ending.lock()["my-1"].cancel();
    let transaction = async {
        tokio::time::sleep(ms(2000)).await;
        assert_eq!(opened(), 1);
        long.query("commit").await.unwrap();
    };
    let (longest, ()) = tokio::join!(asks_on(&mut busy, || opened() > 1), transaction);
    assert!(began.elapsed() < ms(5000) && longest < ms(2000), "after {:?}; somebody waited {longest:?}", began.elapsed());
}

/// Another node may have newer commits: nothing more is said of the database, not even the end of what
/// was begun, and the client is sent away.
#[tokio::test]
async fn a_node_that_lost_a_database_answers_nothing_for_it() {
    let s = server(quick(), None).await;
    let owner = Until::default();
    let lost = owner.lost.clone();
    s.node.set_owner(Arc::new(owner));
    let (mut a, mut b, mut c) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    for x in [&mut a, &mut b, &mut c] {
        x.query("begin").await.unwrap();
    }
    // More than the sockets hold.
    b.command(b"\x03rows 20000 1000").await;
    until("it waits for its client", || s.counts.rows.load(SeqCst) > 1000).await;
    lost.store(true, SeqCst);
    let e = a.query("select 5").await.unwrap_err();
    assert!(e.0 == 1053 && a.recv().await.is_none(), "{e:?}");
    // The numbers of the packets are right to the last.
    let all = b.result().await;
    assert_eq!(error(all.last().unwrap()).0, 1053);
    assert!(all.len() < 20_000 && b.recv().await.is_none());
    let ok = c.ask(b"\x03commit").await;
    assert_eq!(error(&ok).0, 1053);
}
