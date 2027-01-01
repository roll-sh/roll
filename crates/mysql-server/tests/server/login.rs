//! Who gets in, and that nobody else costs a database anything.

use crate::common::*;
use futures::future::BoxFuture;
use mysql_engine::{LoginRecord, Verifier};
use mysql_proto::{Writer, auth, cap};
use mysql_server::{Config, Owner, Refused, Tenure};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

#[tokio::test]
async fn a_wrong_password_is_refused_without_the_database() {
    let s = server(quick(), None).await;
    let denied = |user: &str, using| (1045, format!("#28000Access denied for user '{user}'@'127.0.0.1' (using password: {using})"));
    // A wrong password, a user and a database that don't exist: nobody can tell them apart.
    for (full, user) in [("app.my-1", "app"), ("nobody.my-1", "nobody"), ("app.my-other", "app")] {
        let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
        let (_, nonce) = greeting(&c.recv().await.unwrap());
        c.send(&login(CAPS, full, &scramble("rlmy_wrong", &nonce), None, auth::CACHING_SHA2)).await;
        assert_eq!(error(&c.recv().await.unwrap()), denied(user, "YES"));
        assert_eq!(c.recv().await, None);
    }
    let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
    c.recv().await.unwrap();
    c.send(&login(CAPS, "app.my-1", b"", None, auth::CACHING_SHA2)).await;
    assert_eq!(error(&c.recv().await.unwrap()), denied("app", "NO"));
    // Which database, a client without TLS has to say in its user.
    let (code, message) = error(&Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, "app", None).await.err().unwrap());
    assert!(code == 1045 && message.ends_with("or give the user as <user>.<database id>"), "{message}");
    assert_eq!((s.counts.opened.load(SeqCst), s.node.loaded()), (0, 0));

    let mut c = Client::connect(s.addr, "app.my-1").await;
    assert_eq!(c.query("get").await.unwrap()[2..], ["app", "false"]);
    let mut c = Client::connect(s.addr, "reader.my-1").await;
    assert_eq!(c.query("get").await.unwrap()[2..], ["reader", "true"]);
    assert_eq!(s.counts.opened.load(SeqCst), 1);
}

#[tokio::test]
async fn a_client_starting_with_another_plugin_is_asked_again() {
    let s = server(quick(), None).await;
    let raw = async |plugin: &str, answer: Vec<u8>| {
        let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
        let (_, nonce) = greeting(&c.recv().await.unwrap());
        c.send(&login(CAPS, "app.my-1", &answer, None, plugin)).await;
        (c, nonce)
    };
    let (mut c, _) = raw("dialog", b"x".to_vec()).await;
    let ask = c.recv().await.unwrap();
    assert!(ask.starts_with(b"\xfecaching_sha2_password\0") && ask.ends_with(b"\0"));
    let nonce = &ask[ask.len() - 21..ask.len() - 1];
    c.send(&scramble(PASSWORD, nonce)).await;
    assert_eq!((c.recv().await.unwrap(), c.recv().await.unwrap()[0]), (vec![1, 3], 0));
    assert_eq!(c.query("select 5").await.unwrap(), ["5"]);

    // mysql_native_password too: nothing here keeps a SHA-1 of a password.
    let (mut c, _) = raw("mysql_native_password", vec![7; 20]).await;
    assert!(c.recv().await.unwrap().starts_with(b"\xfecaching_sha2_password\0"));
}

#[tokio::test]
async fn a_schema_that_isnt_there_and_a_broken_database_end_the_login() {
    let s = server(quick(), None).await;
    let connect = async || TcpStream::connect(s.addr).await.unwrap();
    let e = Client::with(connect().await, CAPS, "app.my-1", Some("nosuch")).await.err().unwrap();
    assert_eq!(error(&e), (1049, "#42000Unknown database 'nosuch'".into()));
    let mut c = Client::with(connect().await, CAPS, "app.my-1", Some("shop")).await.unwrap();
    assert_eq!(c.query("get").await.unwrap()[1], "shop");
    let e = Client::with(connect().await, CAPS, "app.my-broken", None).await.err().unwrap();
    assert_eq!(error(&e), (1105, "#08S01The database couldn't be opened just now: try again".into()));
    until("nothing is left of the broken one", || !s.node.is_loaded("my-broken")).await;
}

#[tokio::test]
async fn old_clients_plain_ones_and_silent_ones_are_told() {
    let s = server(Config { handshake_timeout: Duration::from_millis(100), ..quick() }, None).await;
    let old = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS & !cap::PLUGIN_AUTH, "app.my-1", None).await.err().unwrap();
    assert_eq!(error(&old).0, 1251);
    let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
    c.recv().await.unwrap();
    let began = Instant::now();
    assert_eq!(error(&c.recv().await.unwrap()), (1159, "#08S01Got timeout reading communication packets".into()));
    assert!(began.elapsed() < Duration::from_secs(5));
    assert_eq!(c.recv().await, None);

    let s = server(Config { require_tls: true, ..quick() }, None).await;
    let e = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, "app.my-1", None).await.err().unwrap();
    assert_eq!(error(&e).0, 3159);
}

#[tokio::test]
async fn a_databases_connections_are_limited() {
    let s = server(quick(), None).await;
    *s.users.max_connections.lock() = Some(2);
    let (_a, b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    let e = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, "app.my-1", None).await.err().unwrap();
    assert_eq!(error(&e), (1040, "#08004Too many connections".into()));
    // Another database has its own.
    let _other = Client::connect(s.addr, "app.my-2").await;
    drop(b);
    until("the place is free", || s.node.connections("my-1") == 1).await;
    Client::connect(s.addr, "app.my-1").await;
}

/// Somebody whose user was made in SQL takes all the places they can get. The last ones are the API's users'.
#[tokio::test]
async fn an_owner_finds_a_place_when_others_have_taken_theirs() {
    let s = server(quick(), None).await;
    *s.users.max_connections.lock() = Some(100);
    let ann = LoginRecord { id: 9, user: "ann".into(), host: "%".into(), verifier: Verifier::Is(auth::verifier(PASSWORD)), locked: false, require_tls: false, max_connections: 0, owners: false };
    s.users.local.directory("my-1").put(ann).await.unwrap();
    let mut hers = Vec::new();
    for _ in 0..99 {
        hers.push(Client::connect(s.addr, "ann.my-1").await);
    }
    let refused = async |user: &str| error(&Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, user, None).await.err().unwrap()).0;
    assert_eq!(refused("ann.my-1").await, 1040);
    let _owner = Client::connect(s.addr, "app.my-1").await;
    assert_eq!(refused("app.my-1").await, 1040);
}

/// One lookup at a time, and the catalog doesn't answer the first: whoever waits behind it hears that in time, and can be closed.
#[tokio::test]
async fn who_wakes_behind_a_lookup_that_hangs_isnt_kept() {
    let s = server(Config { handshake_timeout: Duration::from_millis(700), ..quick() }, None).await;
    let (mut a, mut b, mut c) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-2").await, Client::connect(s.addr, "app.my-3").await);
    until("all are asleep", || s.node.loaded() == 0).await;
    let had = s.users.lookups.load(SeqCst);
    *s.users.silent.lock() = Some("my-1".into());
    a.command(b"\x03get").await;
    until("the first is asked for", || s.users.lookups.load(SeqCst) == had + 1).await;
    c.command(b"\x03get").await;
    let began = Instant::now();
    let (behind, deleted) = tokio::join!(b.ask(b"\x03get"), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        s.node.disconnect("my-3", Some("app"));
        while c.recv().await.is_some() {}
        began.elapsed()
    });
    assert_eq!(error(&behind).0, 1105);
    assert!(deleted < Duration::from_millis(600) && began.elapsed() < Duration::from_secs(5), "{deleted:?}");
}

/// A login from another address of this machine.
async fn log_in_from(from: &str, to: SocketAddr, password: &str) -> Result<Client, Vec<u8>> {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(SocketAddr::new(from.parse().unwrap(), 0)).unwrap();
    Client::with_password(socket.connect(to).await.unwrap(), CAPS, "app.my-1", None, password).await
}

/// After too many wrong passwords everybody at that address waits, and nobody else. Neither the database nor the catalog hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn who_guesses_is_slowed_and_nobody_elsewhere() {
    let s = server(quick(), None).await;
    let logs_in = async |password: &str| {
        let began = Instant::now();
        let code = Client::log_in(s.addr, "app.my-1", password).await.map_or_else(|e| error(&e).0, |_| 0);
        (code, began.elapsed())
    };
    // (All at once: more are never compared than there are.)
    let all = futures::future::join_all((0..40).map(|_| logs_in("wrong"))).await;
    let codes = |code| all.iter().filter(|a| a.0 == code).count();
    assert!((20..=32).contains(&codes(1045)) && codes(1045) + codes(1040) == 40, "{all:?}");
    assert_eq!((s.counts.opened.load(SeqCst), s.node.guessed_from()), (0, 1));
    let (looked, began) = (s.users.lookups.load(SeqCst), Instant::now());
    let (right, elsewhere) = tokio::join!(logs_in(PASSWORD), log_in_from("127.0.0.2", s.addr, PASSWORD));
    assert!(elsewhere.is_ok() && right.0 == 0 && right.1 > Duration::from_millis(300), "{right:?}");
    let opened = s.counts.opened.load(SeqCst);
    // Who is refused is so at once, and nobody is asked about the user.
    let many = futures::future::join_all((0..30).map(|_| logs_in("wrong"))).await;
    let refused: Vec<_> = many.iter().filter(|a| a.0 == 1040).collect();
    assert!(refused.len() >= 20 && refused.iter().all(|a| a.1 < Duration::from_secs(1)), "{many:?}");
    assert!(s.users.lookups.load(SeqCst) - looked <= 20, "in {:?}", began.elapsed());
    assert_eq!(s.counts.opened.load(SeqCst), opened, "no wrong password wakes it");
}

/// A password is changed, and one old worker goes on with the one before, beside good ones at the same address.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_worker_doesnt_slow_those_with_the_new_password() {
    let s = server(quick(), None).await;
    drop(Client::connect(s.addr, "app.my-1").await);
    let before = mysql_server::told_so_far();
    for new in ["rlmy_second", "rlmy_third"] {
        *s.users.password.lock() = Some(new.into());
        let old = if new == "rlmy_second" { PASSWORD } else { "rlmy_second" };
        let began = Instant::now();
        // (Also before the first with the new one.)
        for _ in 0..40 {
            assert_eq!(error(&Client::log_in(s.addr, "app.my-1", old).await.err().unwrap()).0, 1045);
        }
        drop(Client::log_in(s.addr, "app.my-1", new).await.unwrap());
        for _ in 0..40 {
            assert_eq!(error(&Client::log_in(s.addr, "app.my-1", old).await.err().unwrap()).0, 1045);
        }
        drop(Client::log_in(s.addr, "app.my-1", new).await.unwrap());
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
    }
    assert!(mysql_server::told_so_far().old - before.old >= 160);
    // The first is as wrong as any other by now.
    for _ in 0..20 {
        assert_eq!(error(&Client::log_in(s.addr, "app.my-1", PASSWORD).await.err().unwrap()).0, 1045);
    }
    let began = Instant::now();
    drop(Client::log_in(s.addr, "app.my-1", "rlmy_third").await.unwrap());
    assert!(began.elapsed() > Duration::from_millis(300));
}

#[tokio::test]
async fn com_change_user_logs_in_again() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("set 5").await.unwrap();
    let change = async |c: &mut Client, user: &str, password: &str| {
        let ask = c.ask(&[b"\x11", user.as_bytes(), b"\0\0shop\0\xff\0caching_sha2_password\0\0"].concat()).await;
        let nonce = ask[ask.len() - 21..ask.len() - 1].to_vec();
        c.send(&scramble(password, &nonce)).await;
        c.recv().await.unwrap()
    };
    assert_eq!(change(&mut c, "reader", PASSWORD).await, [1, 3]);
    let ok = c.recv().await.unwrap();
    assert!(ok.ends_with(b"\x01\x05\x04shop"), "{ok:?}");
    assert_eq!(c.query("get").await.unwrap(), ["", "shop", "reader", "true"]);
    assert_eq!(c.query("list").await.unwrap(), ["list"]);
    assert_eq!(s.counts.ended.load(SeqCst), 1);
    assert_eq!(error(&change(&mut c, "app", "wrong").await).0, 1045);
    assert_eq!(c.recv().await, None);
}

/// The error that ends a login. The password itself was right, which the client is told first.
async fn refusal(c: &mut Client) -> u16 {
    let r = c.recv().await.unwrap();
    let r = if r == [1, 3] { c.recv().await.unwrap() } else { r };
    let code = error(&r).0;
    assert_eq!(c.recv().await, None);
    code
}

/// Who is deleted while the client takes its time to answer doesn't get in.
#[tokio::test]
async fn a_user_deleted_during_its_login_stays_out() {
    let s = server(quick(), None).await;
    let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
    c.recv().await.unwrap();
    c.send(&login(CAPS, "reader.my-1", b"x", None, "dialog")).await;
    let ask = c.recv().await.unwrap();
    // What the control plane does when a user is deleted.
    s.users.gone.lock().push("reader".into());
    s.node.disconnect("my-1", Some("reader"));
    c.send(&scramble(PASSWORD, &ask[ask.len() - 21..ask.len() - 1])).await;
    assert_eq!(refusal(&mut c).await, 1045);
}

/// The same through COM_CHANGE_USER.
#[tokio::test]
async fn a_user_deleted_during_com_change_user_stays_out() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let ask = c.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
    s.users.gone.lock().push("reader".into());
    s.node.disconnect("my-1", Some("reader"));
    c.send(&scramble(PASSWORD, &ask[ask.len() - 21..ask.len() - 1])).await;
    assert_eq!(refusal(&mut c).await, 1045);
}

/// Whose password is another by the time the session starts has to give the new one.
#[tokio::test]
async fn a_password_changed_during_a_login_isnt_enough() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let ask = c.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
    *s.users.password.lock() = Some("another".into());
    c.send(&scramble(PASSWORD, &ask[ask.len() - 21..ask.len() - 1])).await;
    assert_eq!(refusal(&mut c).await, 1045);
}

/// KILL, a deleted user, an evicted database end a connection in the middle of COM_CHANGE_USER too.
#[tokio::test]
async fn a_connection_changing_its_user_can_be_closed() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
    s.node.disconnect("my-1", None);
    until("it is closed, and the database unloaded", || s.node.connections("my-1") == 0 && s.node.loaded() == 0).await;
}

/// Whoever has one IPv6 address has 2^64 of them.
#[tokio::test]
async fn one_ipv6_network_cant_keep_everybody_else_out() {
    let s = server(Config { max_handshakes: 8, max_handshakes_each: 2, ..quick() }, None).await;
    let open = |from: String| {
        let (client, server) = tokio::io::duplex(1 << 16);
        let (node, peer) = (s.node.clone(), from.parse::<SocketAddr>().unwrap());
        tokio::spawn(async move { node.accept(Box::new(server), peer, None).await.is_some() });
        Client { io: client, seq: 0, id: 0, caps: CAPS }
    };
    let mut held = Vec::new();
    for i in 1..=8 {
        held.push(open(format!("[2001:db8:1:1::{i}]:1000")));
    }
    // Two have their turn, and the others wait for one.
    for c in &mut held[..2] {
        c.recv().await.unwrap();
    }
    let first = open("198.51.100.7:1000".into()).recv().await.unwrap();
    assert_eq!(first[0], 10, "somebody else is refused: {:?}", error(&first));
}

/// An owner that takes its time to say that a database is here.
struct Slow;
struct Stay;

impl Tenure for Stay {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }
    fn holds(&self) -> bool {
        true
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

/// The same of a session that slept: its statement came before it was closed, and doesn't begin after.
#[tokio::test]
async fn a_statement_whose_connection_closes_while_it_wakes_doesnt_run() {
    let s = server(quick(), None).await;
    s.node.set_owner(Arc::new(Slow));
    let mut c = Client::connect(s.addr, "app.my-1").await;
    until("it sleeps", || s.node.loaded() == 0).await;
    c.command(b"\x03rows 1 1").await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    s.node.disconnect("my-1", None);
    assert_eq!(c.recv().await, None);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(s.counts.rows.load(SeqCst), 0);
}

/// Its client left while the database was opened: nobody would hear that the statement was run.
#[tokio::test]
async fn a_statement_whose_client_leaves_while_it_wakes_doesnt_run() {
    let s = server(quick(), None).await;
    s.node.set_owner(Arc::new(Slow));
    let mut c = Client::connect(s.addr, "app.my-1").await;
    until("it sleeps", || s.node.loaded() == 0).await;
    c.command(b"\x03rows 1 1").await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    drop(c);
    until("it is closed", || s.node.connections("my-1") == 0).await;
    assert_eq!(s.counts.rows.load(SeqCst), 0);
}

/// The same while another session's look at the users takes long: it isn't even looked up.
#[tokio::test]
async fn a_statement_whose_client_leaves_while_it_stands_in_line_doesnt_run() {
    let s = server(quick(), None).await;
    let (mut before, mut c) = (Client::connect(s.addr, "app.my-2").await, Client::connect(s.addr, "app.my-1").await);
    until("they sleep", || s.node.loaded() == 0).await;
    *s.users.silent.lock() = Some("my-2".into());
    let looked = s.users.lookups.load(SeqCst);
    before.command(b"\x03get").await;
    until("the first is looked up", || s.users.lookups.load(SeqCst) == looked + 1).await;
    c.command(b"\x03rows 1 1").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(c);
    // (While the first still waits.)
    until("the second is closed", || s.node.connections("my-1") == 0).await;
    *s.users.silent.lock() = None;
    before.recv().await.unwrap();
    assert_eq!((s.counts.rows.load(SeqCst), s.users.lookups.load(SeqCst)), (0, looked + 1));
}

/// Whoever asks once a user is gone isn't told what a question found that began before.
#[tokio::test]
async fn who_asks_after_a_user_is_deleted_hears_so() {
    let s = server(quick(), None).await;
    let (mut before, mut after) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    until("they sleep", || s.node.loaded() == 0).await;
    *s.users.silent.lock() = Some("my-1".into());
    let looked = s.users.lookups.load(SeqCst);
    before.command(b"\x03get").await;
    until("the first is looked up", || s.users.lookups.load(SeqCst) == looked + 1).await;
    s.users.gone.lock().push("app".into());
    after.command(b"\x03rows 1 1").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    *s.users.silent.lock() = None;
    assert_eq!(error(&after.recv().await.unwrap()).0, 1045);
    assert_eq!(s.counts.rows.load(SeqCst), 0);
}

/// Many of one database's clients log in at once, as when a node has stopped: who pays for it is one question for all of them.
#[tokio::test]
async fn who_pays_is_asked_together_for_all_who_log_in() {
    let s = server(quick(), None).await;
    s.users.owner.lock().replace("payer".into());
    s.users.says_nothing.store(true, SeqCst);
    let addr = s.addr;
    let all: Vec<_> = (0..20).map(|_| tokio::spawn(async move { Client::connect(addr, "app.my-1").await })).collect();
    until("the first asks", || s.users.payers.load(SeqCst) > 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.users.says_nothing.store(false, SeqCst);
    let mut kept = Vec::new();
    for c in all {
        kept.push(c.await.unwrap());
    }
    assert!((1..=3).contains(&s.users.payers.load(SeqCst)), "{}", s.users.payers.load(SeqCst));
    kept.last_mut().unwrap().query("get").await.unwrap();
}

/// All clients of one address connect again at once, as those behind a customer's NAT do when a node has stopped, and a look at the
/// users takes long: they are in one question with each other, not one after the other.
#[tokio::test]
async fn many_clients_of_one_address_log_in_together() {
    let s = server(quick(), None).await;
    s.users.takes.store(200, SeqCst);
    let (addr, began) = (s.addr, Instant::now());
    let all = futures::future::join_all((0..60).map(|_| tokio::spawn(async move { Client::connect(addr, "app.my-1").await }))).await;
    // (One by one it would be 12 s.)
    println!("60 clients of one address were in after {:.1?}", began.elapsed());
    assert!(all.into_iter().all(|c| c.is_ok()) && began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
}
