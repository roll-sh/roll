//! The stream protocol by hand, for what the client crate doesn't send.

#![allow(dead_code)]

use mq_core::log::LogStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub const PUBLISH: u16 = 2;
pub const CONFIRM: u16 = 3;
pub const ERROR: u16 = 4;
pub const QUERY_OFFSET: u16 = 0x0b;

pub fn string(s: &str) -> Vec<u8> {
    [&(s.len() as u16).to_be_bytes()[..], s.as_bytes()].concat()
}

/// A connection with publisher 1 of the stream `s`.
pub struct Wire(pub TcpStream);

impl Wire {
    /// The first one to a new broker, and its port.
    pub async fn start(logs: Arc<dyn LogStore>) -> (Wire, u16) {
        Wire::start_with(logs, 60).await
    }

    /// With a heartbeat of so many seconds.
    pub async fn start_with(logs: Arc<dyn LogStore>, heartbeat: u32) -> (Wire, u16) {
        let broker = Broker::start(BrokerConfig::default(), MemMeta::new(), logs).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = mq_stream::Config { advertised_host: "127.0.0.1".into(), heartbeat, ..mq_stream::Config::new(addr) };
        tokio::spawn(mq_stream::serve_listener(broker, listener, config));
        (Wire::to(addr.port()).await, addr.port())
    }

    pub async fn to(port: u16) -> Wire {
        let mut w = Wire(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
        let one = 1u32.to_be_bytes();
        w.send(0x13, 1, &[&one[..], &string("PLAIN"), &12u32.to_be_bytes(), b"\0guest\0guest"].concat()).await;
        w.answer(0x8013).await;
        let tune = w.answer(0x14).await;
        w.send(0x14, 1, &tune).await;
        w.send(0x15, 1, &[&one[..], &string("/")].concat()).await;
        w.answer(0x8015).await;
        w.send(0x0d, 1, &[&one[..], &string("s"), &0u32.to_be_bytes()].concat()).await;
        // (It may be there already.)
        w.answer(0x800d).await;
        w.send(1, 1, &[&one[..], &[1], &string(""), &string("s")].concat()).await;
        assert_eq!(w.answer(0x8001).await[4..], [0, 1], "declare the publisher");
        w
    }

    pub async fn send(&mut self, key: u16, version: u16, body: &[u8]) {
        let frame = [&(body.len() as u32 + 4).to_be_bytes()[..], &key.to_be_bytes(), &version.to_be_bytes(), body].concat();
        self.0.write_all(&frame).await.unwrap();
    }

    /// The next frame's key and what follows its version.
    pub async fn next(&mut self) -> (u16, Vec<u8>) {
        let size = self.0.read_u32().await.unwrap();
        let mut b = vec![0; size as usize];
        self.0.read_exact(&mut b).await.unwrap();
        (u16::from_be_bytes([b[0], b[1]]), b[4..].to_vec())
    }

    async fn answer(&mut self, key: u16) -> Vec<u8> {
        let (k, b) = self.next().await;
        assert_eq!(k, key, "{b:?}");
        b
    }

    /// What became of `n` publishing ids: `(id, stored)`, by id.
    pub async fn outcome(&mut self, n: usize) -> Vec<(u64, bool)> {
        let mut out = Vec::new();
        while out.len() < n {
            let (key, b) = self.next().await;
            match key {
                CONFIRM => out.extend(b[5..].chunks(8).map(|c| (u64::from_be_bytes(c.try_into().unwrap()), true))),
                ERROR => out.extend(b[5..].chunks(10).map(|c| (u64::from_be_bytes(c[..8].try_into().unwrap()), false))),
                0x17 => {}
                k => panic!("frame {k:#x}"),
            }
        }
        out.sort();
        out
    }
}

/// A batch of `n` messages for a publish: `data` is their bytes packed with `codec`, `size` long before that.
pub fn batch(codec: u8, n: u16, size: usize, data: &[u8]) -> Vec<u8> {
    [&[0x80 | codec << 4][..], &n.to_be_bytes(), &(size as u32).to_be_bytes(), &(data.len() as u32).to_be_bytes(), data].concat()
}

/// A publish of publisher 1 with these entries, numbered from 1.
pub fn publish(filter: Option<&str>, entries: &[Vec<u8>]) -> Vec<u8> {
    let mut b = [&[1][..], &(entries.len() as u32).to_be_bytes()].concat();
    for (i, e) in entries.iter().enumerate() {
        b.extend((i as u64 + 1).to_be_bytes());
        b.extend(filter.map(string).unwrap_or_default());
        b.extend(e);
    }
    b
}
