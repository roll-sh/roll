//! What a link asks for when it connects to a broker that names no limits of its own.

mod common;

use common::*;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn method(s: &mut TcpStream, id: u16, args: &[u8]) {
    let mut f = vec![1u8, 0, 0];
    f.extend((args.len() as u32 + 4).to_be_bytes());
    f.extend(10u16.to_be_bytes());
    f.extend(id.to_be_bytes());
    f.extend(args);
    f.push(0xce);
    s.write_all(&f).await.unwrap();
}

/// The next method of the connection's class: its id and arguments.
async fn read(s: &mut TcpStream) -> (u16, Vec<u8>) {
    let mut h = [0u8; 7];
    s.read_exact(&mut h).await.unwrap();
    let mut p = vec![0u8; u32::from_be_bytes(h[3..7].try_into().unwrap()) as usize + 1];
    s.read_exact(&mut p).await.unwrap();
    assert_eq!((h[0], &p[..2]), (1, &[0, 10][..]));
    (u16::from_be_bytes([p[2], p[3]]), p[4..p.len() - 1].to_vec())
}

/// Channels, frame size and heartbeat, as the link answers them.
async fn asks(l: &TcpListener) -> (u16, u32, u16) {
    let (mut s, _) = l.accept().await.unwrap();
    s.read_exact(&mut [0u8; 8]).await.unwrap();
    // Version 0.9, no properties, PLAIN, en_US.
    method(&mut s, 10, b"\0\x09\0\0\0\0\0\0\0\x05PLAIN\0\0\0\x05en_US").await;
    assert_eq!(read(&mut s).await.0, 11);
    method(&mut s, 30, &[0; 8]).await;
    let (id, a) = read(&mut s).await;
    assert_eq!((id, a.len()), (31, 8));
    (u16::from_be_bytes([a[0], a[1]]), u32::from_be_bytes(a[2..6].try_into().unwrap()), u16::from_be_bytes([a[6], a[7]]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_asks_for_rabbitmqs_defaults() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = Node::start("a").await;
    let uri = format!("amqp://guest:guest@{}/%2f", l.local_addr().unwrap());
    let def = json!({ "src-uri": uri, "src-queue": "src", "dest-uri": "amqp://", "dest-queue": "dst" });
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "asks", def).await.unwrap();
    let asks = tokio::time::timeout(Duration::from_secs(20), asks(&l)).await.unwrap();
    assert_eq!(asks, (2047, 128 << 10, 60));
}
