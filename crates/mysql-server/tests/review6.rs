//! rv-wire: writes and reads that are dropped halfway, on the ways that only reading stood for. Whatever a client gets
//! is whole packets, each once, or the beginning of that.

mod common;

use common::*;
use mysql_proto::Cursor;
use mysql_server::{Config, Mysql, Node};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

async fn real(cfg: Config) -> Arc<Node<Mysql>> {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    Node::new(cfg, users.clone(), mysql(store, &users))
}

/// A client's end of a connection that has room for `pipe` bytes each way.
fn connect(node: &Arc<Node<Mysql>>, pipe: usize) -> DuplexStream {
    let (client, server) = tokio::io::duplex(pipe);
    let node = node.clone();
    tokio::spawn(async move {
        if let Some((io, resume)) = node.accept(Box::new(server), "10.1.2.3:1000".parse().unwrap(), None).await {
            node.serve(io, resume, Default::default()).await;
        }
    });
    client
}

/// The whole packets in `all`, and how many bytes of another came.
fn packets(all: &[u8]) -> (Vec<(u8, &[u8])>, usize) {
    let (mut got, mut rest) = (vec![], all);
    while let Some(h) = rest.get(..4) {
        let len = u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize;
        let Some(p) = rest.get(4..4 + len) else { break };
        got.push((h[3], p));
        rest = &rest[4 + len..];
    }
    (got, rest.len())
}

/// A row of [`ROWS`]: its number, whose text is as it should be.
fn row(p: &[u8]) -> usize {
    let mut c = Cursor(p);
    let mut text = || String::from_utf8(c.lenenc_bytes().unwrap().to_vec()).unwrap();
    let (i, s): (usize, _) = (text().parse().unwrap(), text());
    assert_eq!(s, char::from(b'a' + (i % 26) as u8).to_string().repeat(600 + i % 7), "row {i}");
    assert!(c.is_empty());
    i
}

const ROWS: &str = "WITH RECURSIVE s AS (SELECT 0 n UNION ALL SELECT n + 1 FROM s WHERE n < 99) \
    SELECT CAST(a.n * 10000 + b.n * 100 + c.n AS CHAR), REPEAT(CHAR(97 + (a.n * 10000 + b.n * 100 + c.n) MOD 26 USING utf8mb4), 600 + (a.n * 10000 + b.n * 100 + c.n) MOD 7) FROM s a JOIN s b JOIN s c";

#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_times_out_in_the_greeting_says_nothing_after_half_of_it() {
    let node = real(Config { handshake_timeout: Duration::from_millis(200), ..quick() }).await;
    let mut client = connect(&node, 10);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut got = vec![];
    tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut got)).await.unwrap().unwrap();
    assert_eq!(got.len(), 10, "{got:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_user_that_times_out_ends_with_an_error_after_a_whole_packet() {
    let node = real(Config { handshake_timeout: Duration::from_millis(400), ..quick() }).await;
    let mut c = Client::with(connect(&node, 10), CAPS, "app.my-1", None).await.unwrap();
    c.command(b"\x11app.my-1\0\0\0\xff\0caching_sha2_password\0").await;
    // The question for the password is on its way, and nobody takes it.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let mut got = vec![];
    tokio::time::timeout(Duration::from_secs(5), c.io.read_to_end(&mut got)).await.unwrap().unwrap();
    let (all, rest) = packets(&got);
    println!("{:?}, and {rest} bytes", all.iter().map(|p| (p.0, p.1[0], p.1.len())).collect::<Vec<_>>());
    assert_eq!((all.len(), rest), (2, 0), "{got:?}");
    assert!(all[0].1.starts_with(b"\xfecaching_sha2_password\0") && all[0].1.len() == 44, "{:?}", all[0]);
    assert_eq!((all[0].0, all[1].0, error(all[1].1).0), (1, 2, 1159));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_killed_in_an_answer_gets_the_beginning_of_that() {
    let node = real(quick()).await;
    let mut admin = Client::with(connect(&node, 1 << 16), CAPS, "app.my-1", None).await.unwrap();
    for pipe in [1, 700, 5000, 40_000, 100_000] {
        let mut c = Client::with(connect(&node, pipe), CAPS, "app.my-1", None).await.unwrap();
        c.command(&[b"\x03", ROWS.as_bytes()].concat()).await;
        for _ in 0..3 + 5 {
            c.recv().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        admin.query(&format!("KILL {}", c.id)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut got = vec![];
        tokio::time::timeout(Duration::from_secs(5), c.io.read_to_end(&mut got)).await.unwrap().unwrap();
        let (all, rest) = packets(&got);
        let rows: Vec<usize> = all.iter().map(|p| row(p.1)).collect();
        let first = rows.first().copied().unwrap_or(5);
        println!("pipe of {pipe}: {} rows more and {rest} bytes", rows.len());
        assert!(rows.iter().enumerate().all(|(n, i)| *i == first + n) || rows.iter().collect::<std::collections::HashSet<_>>().len() == rows.len());
        assert!(all.iter().enumerate().all(|(n, p)| p.0 == c.seq.wrapping_add(n as u8)));
    }
}

/// Three commands at once, of which the first is stopped while nobody reads: each has its own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_sent_ahead_of_a_stopped_one_are_answered_in_turn() {
    let node = real(quick()).await;
    let mut admin = Client::with(connect(&node, 1 << 16), CAPS, "app.my-1", None).await.unwrap();
    for pipe in [300, 5000, 100_000] {
        let mut c = Client::with(connect(&node, pipe), CAPS, "app.my-1", None).await.unwrap();
        for sql in [ROWS, "SELECT 'one'", "SELECT 'two'"] {
            c.command(&[b"\x03", sql.as_bytes()].concat()).await;
        }
        c.seq = 1;
        for _ in 0..3 {
            c.recv().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        admin.query(&format!("KILL QUERY {}", c.id)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut seen = std::collections::HashSet::new();
        loop {
            let p = c.recv().await.unwrap();
            if p[0] == 0xff {
                assert_eq!(error(&p).0, 1317);
                break;
            }
            assert!(seen.insert(row(&p)));
        }
        for want in ["one", "two"] {
            c.seq = 1;
            let all = c.result().await;
            assert!(all.iter().any(|p| p[1..] == *want.as_bytes()), "{want}: {all:?}");
        }
        c.io.shutdown().await.unwrap();
        println!("pipe of {pipe}: {} rows, then the error, and both answers", seen.len());
    }
}
