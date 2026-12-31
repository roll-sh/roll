//! How large a frame may be, before and after the sign-in.

use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SASL: u8 = 1;
const AMQP: u8 = 0;

fn string(s: &str) -> Vec<u8> {
    [&[0xb1], &(s.len() as u32).to_be_bytes()[..], s.as_bytes()].concat()
}

/// A frame whose body is the described list `code` of `fields`.
fn frame(kind: u8, code: u8, fields: &[Vec<u8>]) -> Vec<u8> {
    let items = fields.concat();
    let mut body = vec![0x00, 0x53, code, 0xd0];
    body.extend((items.len() as u32 + 4).to_be_bytes());
    body.extend((fields.len() as u32).to_be_bytes());
    body.extend(items);
    [&(body.len() as u32 + 8).to_be_bytes()[..], &[2, kind, 0, 0], &body].concat()
}

/// guest's sign-in, naming `host`.
fn sign_in(host: &str) -> Vec<u8> {
    let secret = b"\0guest\0guest";
    frame(SASL, 0x41, &[[&[0xa3, 5], &b"PLAIN"[..]].concat(), [&[0xa0, secret.len() as u8], &secret[..]].concat(), string(host)])
}

/// The code of the next frame's list, or `None` when the connection has ended.
async fn next(c: &mut TcpStream) -> Option<u8> {
    let size = c.read_u32().await.ok()?;
    let mut rest = vec![0; size as usize - 4];
    c.read_exact(&mut rest).await.ok()?;
    Some(rest[6])
}

async fn header(c: &mut TcpStream) -> [u8; 8] {
    let mut h = [0; 8];
    c.read_exact(&mut h).await.unwrap();
    h
}

#[tokio::test]
async fn a_frame_may_be_larger_after_the_sign_in() {
    let broker = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg = mq_amqp::ServerConfig { listen: addr, amqp10: Some(mq_amqp10::handoff(mq_amqp10::Config::default())) };
    tokio::spawn(mq_amqp::serve_listener(broker, listener, cfg));
    let start = async || {
        let mut c = TcpStream::connect(addr).await.unwrap();
        c.write_all(b"AMQP\x03\x01\x00\x00").await.unwrap();
        assert_eq!(&header(&mut c).await, b"AMQP\x03\x01\x00\x00");
        assert_eq!(next(&mut c).await, Some(0x40), "the mechanisms");
        c
    };
    let long = "h".repeat(9000);
    let all = async {
        let mut c = start().await;
        c.write_all(&sign_in(&long)).await.unwrap();
        assert_eq!(next(&mut c).await, None, "a sign-in of 9,000 bytes got an answer");

        let mut c = start().await;
        c.write_all(&sign_in("h")).await.unwrap();
        assert_eq!(next(&mut c).await, Some(0x44), "the outcome");
        c.write_all(b"AMQP\x00\x01\x00\x00").await.unwrap();
        assert_eq!(&header(&mut c).await, b"AMQP\x00\x01\x00\x00");
        c.write_all(&frame(AMQP, 0x10, &[string(&long)])).await.unwrap();
        assert_eq!(next(&mut c).await, Some(0x10), "an open of 9,000 bytes");
    };
    tokio::time::timeout(Duration::from_secs(20), all).await.expect("no answer");
}
