//! Reproductions of rv-wire's findings: each says what should hold, and fails while it doesn't.

mod common;

use common::*;
use mysql_async::prelude::*;
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Packets, Writer, cap};
use mysql_server::Config;
use std::net::SocketAddr;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const ZLIB: Algorithm = Algorithm::Zlib;

/// One command as a compressed client sends it: both numbers start at 0.
fn framed(command: &[u8]) -> Vec<u8> {
    let (mut w, mut out) = (Writer::default(), Vec::new());
    w.packet(|o| o.extend_from_slice(command));
    compress::encode(ZLIB, &mut 0, &w.out, &mut out);
    out
}

/// The packets of the server's next frame; `None` if it closed or says nothing for three seconds.
async fn frame(io: &mut TcpStream) -> Option<Vec<Vec<u8>>> {
    let read = async {
        let mut h = [0; 7];
        io.read_exact(&mut h).await.ok()?;
        let mut raw = h.to_vec();
        raw.resize(7 + u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize, 0);
        io.read_exact(&mut raw[7..]).await.ok()?;
        let (mut raw, mut plain) = (bytes::BytesMut::from(&raw[..]), bytes::BytesMut::new());
        compress::decode(ZLIB, &mut h[3].clone(), &mut raw, &mut plain).unwrap();
        let mut packets = Packets::at(plain[3]);
        let mut all = Vec::new();
        while let Some(p) = packets.next(&mut plain, 1 << 20).unwrap() {
            all.push(p.to_vec());
        }
        Some(all)
    };
    tokio::time::timeout(Duration::from_secs(3), read).await.ok()?
}

async fn compressed(s: &Server) -> TcpStream {
    Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::COMPRESS, "app.my-1", None).await.unwrap().io
}

/// COM_STMT_CLOSE has no answer, so every client sends its next command right behind it.
#[tokio::test]
async fn compressed_a_command_may_follow_one_without_an_answer() {
    let s = server(quick(), None).await;
    let mut io = compressed(&s).await;
    io.write_all(&framed(b"\x16begin")).await.unwrap();
    assert_eq!(frame(&mut io).await.unwrap()[0][0], 0);
    io.write_all(&[framed(b"\x19\x01\0\0\0"), framed(b"\x03select 5")].concat()).await.unwrap();
    let got = frame(&mut io).await.expect("an answer");
    assert_ne!(got[0][0], 0xff, "{:?}", error(&got[0]));
}

/// The same command early, while another runs: uncompressed it is answered in its turn.
#[tokio::test]
async fn compressed_a_command_may_come_while_another_runs() {
    let s = server(quick(), None).await;
    let mut io = compressed(&s).await;
    io.write_all(&framed(b"\x03sleep 300")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    io.write_all(&framed(b"\x03select 5")).await.unwrap();
    assert_eq!(frame(&mut io).await.expect("the first answer")[0][0], 0);
    assert!(frame(&mut io).await.is_some(), "the second command is never answered");
}

/// The same with a driver people use.
#[tokio::test]
async fn mysql_async_compressed_closes_statements() {
    let s = server(quick(), None).await;
    let o = mysql_async::OptsBuilder::default().ip_or_hostname("127.0.0.1").tcp_port(s.addr.port()).user(Some("app.my-1")).pass(Some(PASSWORD)).prefer_socket(false).compression(Some(mysql_async::Compression::default())).stmt_cache_size(Some(0));
    let mut c = mysql_async::Conn::new(o).await.unwrap();
    for i in 0..300 {
        let r: Result<Option<(String,)>, _> = c.exec_first("echo ?", (i,)).await;
        assert!(r.is_ok(), "execute {i}: {r:?}");
        let r = c.query_drop("select 1").await;
        assert!(r.is_ok(), "query {i}: {r:?}");
    }
}

/// The account is read before the client's answer: who is deleted while it takes its time gets in.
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
    let mut r = c.recv().await.unwrap();
    if r == [1, 3] {
        // The password was right; what counts is what follows.
        r = c.recv().await.unwrap();
    }
    assert_eq!(r[0], 0xff, "the deleted user is logged in: {r:?}");
    assert_eq!(c.recv().await, None);
}

/// The same through COM_CHANGE_USER, where nothing bounds how long it takes.
#[tokio::test]
async fn a_user_deleted_during_com_change_user_stays_out() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let ask = c.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
    s.users.gone.lock().push("reader".into());
    s.node.disconnect("my-1", Some("reader"));
    c.send(&scramble(PASSWORD, &ask[ask.len() - 21..ask.len() - 1])).await;
    let mut r = c.recv().await.unwrap();
    if r == [1, 3] {
        // The password was right; what counts is what follows.
        r = c.recv().await.unwrap();
    }
    assert_eq!(r[0], 0xff, "the deleted user is logged in: {r:?}");
    assert_eq!(c.recv().await, None);
}

/// KILL, a deleted user, an evicted database: a connection in the middle of COM_CHANGE_USER heeds none.
#[tokio::test]
async fn a_connection_changing_its_user_can_be_closed() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.ask(b"\x11reader\0\0\0\xff\0caching_sha2_password\0\0").await;
    s.node.disconnect("my-1", None);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(3) && s.node.connections("my-1") > 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(s.node.connections("my-1"), 0, "3 s after it was closed");
    until("its database is unloaded", || s.node.loaded() == 0).await;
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
        let mut c = open(format!("[2001:db8:1:1::{i}]:1000"));
        c.recv().await.unwrap();
        held.push(c);
    }
    let first = open("198.51.100.7:1000".into()).recv().await.unwrap();
    assert_eq!(first[0], 10, "somebody else is refused: {:?}", error(&first));
}

/// "Nobody learns whether the database or the user exists": not so of a user with a slow hash.
#[tokio::test]
async fn a_user_with_a_slow_hash_cant_be_told_from_none() {
    let s = server(quick(), None).await;
    let mut answers = Vec::new();
    for user in ["person.my-1", "nobody.my-1"] {
        let mut c = Client { io: TcpStream::connect(s.addr).await.unwrap(), seq: 0, id: 0, caps: CAPS };
        let (_, nonce) = greeting(&c.recv().await.unwrap());
        c.send(&login(CAPS, user, &scramble("a guess", &nonce), None, "caching_sha2_password")).await;
        answers.push(c.recv().await.unwrap()[0]);
    }
    assert_eq!(answers[0], answers[1], "the first byte of the answer tells them apart");
}

/// The engine's store rolls back what nobody uses for ten minutes; the connection only tries to sleep
/// once, so its database stays loaded until `wait_timeout` (8 hours).
#[tokio::test]
async fn a_forgotten_transaction_lets_its_database_go_once_it_is_over() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("begin 200").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(s.node.loaded(), 0, "2.3 s after its transaction was over (sleep_after is 60 ms)");
}

/// What pools ask to see whether a connection works doesn't wake a session, but keeps one awake.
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
