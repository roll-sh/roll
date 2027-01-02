//! Messages that a link doesn't take: it says which one, and why.

mod common;

use common::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn frame(kind: u8, ch: u16, p: &[u8]) -> Vec<u8> {
    [&[kind][..], &ch.to_be_bytes(), &(p.len() as u32).to_be_bytes(), p, &[0xce]].concat()
}

fn method(ch: u16, class: u16, id: u16, args: &[u8]) -> Vec<u8> {
    frame(1, ch, &[&class.to_be_bytes()[..], &id.to_be_bytes(), args].concat())
}

fn deliver(ch: u16, tag: u64) -> Vec<u8> {
    method(ch, 60, 60, &[b"\x01c", &tag.to_be_bytes()[..], b"\0\0\x01q"].concat())
}

fn header(ch: u16, size: u64, table: Option<&[u8]>) -> Vec<u8> {
    let flags = if table.is_some() { 1u16 << 13 } else { 0 };
    frame(2, ch, &[&[0, 60, 0, 0][..], &size.to_be_bytes(), &flags.to_be_bytes(), table.unwrap_or_default()].concat())
}

/// Answers everything a link says until it consumes, then sends `then` on that channel.
async fn serve(mut s: TcpStream, then: fn(u16) -> Vec<u8>) -> std::io::Result<()> {
    let mut h = [0u8; 8];
    s.read_exact(&mut h).await?;
    s.write_all(&method(0, 10, 10, b"\0\x09\0\0\0\0\0\0\0\x05PLAIN\0\0\0\x05en_US")).await?;
    loop {
        let mut h = [0u8; 7];
        s.read_exact(&mut h).await?;
        let ch = u16::from_be_bytes([h[1], h[2]]);
        let mut p = vec![0u8; u32::from_be_bytes(h[3..7].try_into().unwrap()) as usize + 1];
        s.read_exact(&mut p).await?;
        if h[0] != 1 {
            continue;
        }
        let (class, id) = (u16::from_be_bytes([p[0], p[1]]), u16::from_be_bytes([p[2], p[3]]));
        let answer = match (class, id) {
            (10, 11) => method(0, 10, 30, &[0, 0, 0, 2, 0, 0, 0, 60]),
            (10, 40) => method(0, 10, 41, &[0]),
            (10, 50) => method(0, 10, 51, &[]),
            (20, 10) => method(ch, 20, 11, &[0; 4]),
            (20, 40) => method(ch, 20, 41, &[]),
            (50, 10) => method(ch, 50, 11, b"\x01q\0\0\0\0\0\0\0\0"),
            (60, 10) => method(ch, 60, 11, &[]),
            (60, 20) => [method(ch, 60, 21, b"\x01c"), then(ch)].concat(),
            _ => vec![],
        };
        s.write_all(&answer).await?;
    }
}

/// Why a link ended whose source sends `then`.
async fn reason(name: &str, prefetch: u32, then: fn(u16) -> Vec<u8>) -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("amqp://guest:guest@{}/%2f", l.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            tokio::spawn(serve(s, then));
        }
    });
    let a = Node::start(name).await;
    let def = json!({ "src-uri": uri, "src-queue": "orders", "dest-uri": "amqp://", "dest-queue": "dst", "src-prefetch-count": prefetch });
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "link", def).await.unwrap();
    let mut why = String::new();
    until(30, "the link says why", async || {
        let s = a.shovels.status().into_iter().find(|s| s["name"] == "link").unwrap_or_default();
        why = s["reason"].as_str().unwrap_or_default().to_string();
        s["state"] == "terminated" && !why.is_empty()
    })
    .await;
    why
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_messages_than_asked_for() {
    let why = reason("more", 10, |ch| (1..=20_000).flat_map(|t| [deliver(ch, t), header(ch, 0, None)].concat()).collect()).await;
    assert!(why.contains("many more messages than the link asked for"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_is_too_large() {
    let why = reason("large", 10, |ch| [deliver(ch, 1), header(ch, 17 << 20, None)].concat()).await;
    assert!(why.contains("queue 'orders'") && why.contains("17825792") && why.contains("16777216"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_table_that_is_deep() {
    let why = reason("deep", 10, |ch| {
        // (5 bytes for each: as deep as one frame has room for.)
        let n = 26_000;
        let mut v = Vec::with_capacity(5 * n + 1);
        for i in 0..n {
            v.push(b'A');
            v.extend((5 * (n - i - 1) as u32 + 1).to_be_bytes());
        }
        v.push(b'V');
        let table = [&(v.len() as u32 + 2).to_be_bytes()[..], b"\x01k", &v].concat();
        [deliver(ch, 1), header(ch, 0, Some(&table))].concat()
    })
    .await;
    assert!(why.contains("nested too deeply"), "{why}");
}
