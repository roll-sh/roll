//! Bytes nobody's driver sends, and packets that come in pieces.

use crate::common::*;
use mysql_proto::Writer;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::task::JoinHandle;

/// A connection in memory, and the task that serves it: a panic is its error.
fn pipe(s: &Server) -> (DuplexStream, JoinHandle<()>) {
    let (client, server) = tokio::io::duplex(1 << 16);
    let node = s.node.clone();
    let task = tokio::spawn(async move {
        if let Some((io, resume)) = node.accept(Box::new(server), "127.0.0.1:1".parse().unwrap(), None).await {
            node.serve(io, resume, Default::default()).await;
        }
    });
    (client, task)
}

async fn over(task: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(20), task).await.expect("the connection ends").expect("no panic");
}

/// Everything a session sends, cut in two at every byte, is understood; ended there, it ends the
/// connection.
#[tokio::test]
async fn packets_may_be_cut_anywhere() {
    let s = server(quick(), None).await;
    let session = |nonce: &[u8]| {
        let mut all = Writer { out: Vec::new(), seq: 1 };
        all.packet(|o| o.extend_from_slice(&login(CAPS, "app.my-1", &scramble(PASSWORD, nonce), Some("shop"), "caching_sha2_password")));
        for command in [&b"\x03set 5"[..], b"\x16echo ?", b"\x17\x01\0\0\0\0\x01\0\0\0\0\x01\x03\0\x07\0\0\0", b"\x03get"] {
            all.seq = 0;
            all.packet(|o| o.extend_from_slice(command));
        }
        all.out
    };
    let length = session(&[1; 20]).len();
    for cut in 0..length {
        for whole in [true, false] {
            let (io, task) = pipe(&s);
            let mut c = Client { io, seq: 0, id: 0, caps: CAPS };
            let (_, nonce) = greeting(&c.recv().await.unwrap());
            let bytes = session(&nonce);
            c.io.write_all(&bytes[..cut]).await.unwrap();
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            if whole {
                c.io.write_all(&bytes[cut..]).await.unwrap();
                // OK of the login and of SET, the statement, its row, the last row.
                let mut answers = Vec::new();
                let mut buf = [0; 4096];
                while !answers.ends_with(b"\xfe\0\0\x02\0\0\0") || !answers.windows(6).any(|w| w == b"\x015\x04sho") {
                    let n = c.io.read(&mut buf).await.unwrap();
                    assert!(n > 0, "cut at {cut}: {answers:?}");
                    answers.extend_from_slice(&buf[..n]);
                }
                assert!(answers.windows(7).any(|w| w == b"\x06Int(7)"), "cut at {cut}");
            }
            drop(c);
            over(task).await;
        }
    }
}

/// xorshift64: the same bytes at every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, most: u64) -> Vec<u8> {
        let n = self.next() % most;
        // Small numbers are more often lengths and counts that nearly fit.
        (0..n).map(|_| if self.next().is_multiple_of(3) { (self.next() % 5) as u8 } else { self.next() as u8 }).collect()
    }
}

#[tokio::test]
async fn random_bytes_never_break_it() {
    let s = Arc::new(server(quick(), None).await);
    let runs = (0..16u64).map(|seed| {
        let s = s.clone();
        tokio::spawn(async move {
            let mut r = Random(seed * 7919 + 1);
            for round in 0..40 {
                let (mut io, task) = pipe(&s);
                let logged_in = round % 4 != 0;
                if logged_in {
                    io = Client::with(io, CAPS, "app.my-1", None).await.ok().unwrap().io;
                }
                let (mut from, mut to) = tokio::io::split(io);
                let answers = tokio::spawn(async move { tokio::io::copy(&mut from, &mut tokio::io::sink()).await });
                for _ in 0..60 {
                    let mut w = Writer { out: Vec::new(), seq: if logged_in { 0 } else { 1 } };
                    let mut payload = r.bytes(60);
                    if logged_in {
                        // Every command but COM_QUIT, on statements that are there.
                        payload.insert(0, 2 + (r.next() % 0x1e) as u8);
                        if r.next().is_multiple_of(2) {
                            payload.splice(1..payload.len().min(5), [(r.next() % 4) as u8, 0, 0, 0]);
                        }
                        if r.next().is_multiple_of(8) {
                            payload = b"\x16echo ?, ?".to_vec();
                        }
                    }
                    w.packet(|o| o.extend_from_slice(&payload));
                    if r.next().is_multiple_of(50) {
                        w.out = r.bytes(100);
                    }
                    if to.write_all(&w.out).await.is_err() {
                        break;
                    }
                }
                let _ = to.shutdown().await;
                over(task).await;
                let _ = answers.await;
            }
        })
    });
    for run in futures::future::join_all(runs).await {
        run.unwrap();
    }
}

/// `net_read_timeout`: how long nothing may come in the middle of a packet. Between commands it doesn't count.
#[tokio::test(start_paused = true)]
async fn who_falls_silent_in_a_packet_is_let_go() {
    let s = server(quick(), None).await;
    for (set, sends, more, expected) in [(None, 5000, 3, 30), (Some(5), 5000, 3, 5), (Some(300), 5000, 0, 300), (None, 1, 3, 30)] {
        let (client, task) = pipe(&s);
        let mut c = Client::with(client, CAPS, "app.my-1", None).await.unwrap();
        if let Some(seconds) = set {
            c.query(&format!("set read={seconds}")).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
        c.query("ok").await.unwrap();
        c.io.write_all(&[&[0xf0, 0xff, 0xff, 0, 3][..], &vec![b'x'; sends]].concat()).await.unwrap();
        // Who still sends, however little, has longer: two minutes for all of it.
        for _ in 0..more {
            tokio::time::sleep(Duration::from_secs(expected * 9 / 10)).await;
            c.io.write_all(b"x").await.unwrap();
        }
        let silent = tokio::time::Instant::now();
        task.await.unwrap();
        let kept = silent.elapsed().as_secs_f64();
        assert!((kept - expected as f64).abs() < 0.5, "{set:?}: kept for {kept} s");
    }
}
