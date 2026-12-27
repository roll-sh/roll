//! A statement that is stopped while its client is slow to take the answer: the client gets whole packets, each once,
//! and then the error.

use crate::common::*;
use crate::real::node;
use bytes::{Buf, BytesMut};
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Cursor, Writer, cap};
use mysql_server::{Io, Mysql, Node};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How a client is connected.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Plain,
    /// It wants an EOF after the columns.
    Eof,
    Tls,
    Compressed(Algorithm),
}

const WAYS: [Way; 5] = [Way::Plain, Way::Eof, Way::Tls, Way::Compressed(Algorithm::Zlib), Way::Compressed(Algorithm::Zstd { level: 3 })];

/// One that reads when it's told to, and looks at every number.
struct Slow {
    io: Io,
    id: u32,
    way: Way,
    raw: BytesMut,
    plain: BytesMut,
    seq: u8,
    frames: u8,
}

impl Slow {
    /// Between it and the server there is room for `pipe` bytes.
    async fn connect(node: &Arc<Node<Mysql>>, way: Way, pipe: usize) -> Slow {
        let (client, server) = tokio::io::duplex(pipe);
        let (acceptor, connector) = tls_ends();
        let its = node.clone();
        tokio::spawn(async move {
            if let Some((io, resume)) = its.accept(Box::new(server), "10.1.2.3:1000".parse().unwrap(), Some(&acceptor)).await {
                its.serve(io, resume, Default::default()).await;
            }
        });
        let caps = match way {
            Way::Eof => CAPS & !cap::DEPRECATE_EOF,
            Way::Compressed(Algorithm::Zlib) => CAPS | cap::COMPRESS,
            Way::Compressed(_) => CAPS | cap::ZSTD,
            _ => CAPS,
        };
        let (io, id): (Io, u32) = if way == Way::Tls {
            let c = with_tls(client, connector, "app.my-1", None).await;
            (Box::new(c.io), c.id)
        } else {
            let c = Client::with(client, caps, "app.my-1", None).await.unwrap();
            (Box::new(c.io), c.id)
        };
        Slow { io, id, way, raw: BytesMut::new(), plain: BytesMut::new(), seq: 0, frames: 0 }
    }

    async fn send(&mut self, payload: &[u8]) {
        let mut w = Writer { out: Vec::new(), seq: self.seq };
        w.packet(|o| o.extend_from_slice(payload));
        self.seq = w.seq;
        if let Way::Compressed(algorithm) = self.way {
            let plain = std::mem::take(&mut w.out);
            compress::encode(algorithm, &mut self.frames, &plain, &mut w.out);
        }
        self.io.write_all(&w.out).await.unwrap();
        self.io.flush().await.unwrap();
    }

    async fn command(&mut self, payload: &[u8]) {
        (self.seq, self.frames) = (0, 0);
        self.send(payload).await;
    }

    async fn packet(&mut self) -> Vec<u8> {
        loop {
            if let Some(h) = self.plain.get(..4) {
                assert_eq!(h[3], self.seq, "a packet's number");
                let len = u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize;
                if self.plain.len() >= 4 + len {
                    self.seq = self.seq.wrapping_add(1);
                    self.plain.advance(4);
                    return self.plain.split_to(len).to_vec();
                }
            }
            let Way::Compressed(algorithm) = self.way else {
                self.more(false).await;
                continue;
            };
            if !compress::decode(algorithm, &mut self.frames, &mut self.raw, &mut self.plain).expect("a frame's number, and what is in it") {
                self.more(true).await;
            }
        }
    }

    async fn more(&mut self, raw: bool) {
        let read = self.io.read_buf(if raw { &mut self.raw } else { &mut self.plain });
        let n = tokio::time::timeout(Duration::from_secs(20), read).await.expect("an answer in time").unwrap();
        assert!(n > 0, "the server closed the connection");
    }

    /// The columns of a result, of which there are two, or the error in its place.
    async fn columns(&mut self) -> Result<(), u16> {
        let first = self.packet().await;
        if first[0] == 0xff {
            return Err(error(&first).0);
        }
        assert_eq!(first, [2]);
        for _ in 0..2 + (self.way == Way::Eof) as usize {
            self.packet().await;
        }
        Ok(())
    }

    /// An answer of one packet, or one row's first value.
    async fn ask(&mut self, sql: &str) -> Vec<u8> {
        self.command(&[b"\x03", sql.as_bytes()].concat()).await;
        let first = self.packet().await;
        if first != [1] {
            return first;
        }
        for _ in 0..1 + (self.way == Way::Eof) as usize {
            self.packet().await;
        }
        let row = self.packet().await;
        assert_eq!(self.packet().await[0], 0xfe);
        row[1..].to_vec()
    }
}

fn text(i: usize, length: usize) -> String {
    char::from(b'a' + (i % 26) as u8).to_string().repeat(length + i % 7)
}

/// The two texts of a row.
fn row(p: &[u8]) -> (usize, String) {
    let mut c = Cursor(p);
    let mut text = || String::from_utf8(c.lenenc_bytes().expect("a whole value").to_vec()).unwrap();
    let (i, s) = (text().parse().unwrap(), text());
    assert!(c.is_empty(), "more than a row");
    (i, s)
}

/// What is run: the second statement of several, one that was prepared, or that with a cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Second,
    Prepared,
    Cursor,
}

async fn stopped(node: Arc<Node<Mysql>>, addr: std::net::SocketAddr, way: Way, kind: Kind, length: usize, killed: bool, n: usize) -> usize {
    let what = format!("{way:?}, {kind:?}, rows of {length}, killed: {killed}");
    let mut c = Slow::connect(&node, way, [700, 5000, 40_000][n % 3]).await;
    let limit = if killed { 0 } else { 500 };
    let set = format!("SET max_execution_time = {limit}");
    let sql = format!("WITH RECURSIVE s AS (SELECT 0 n UNION ALL SELECT n + 1 FROM s WHERE n < 99) \
        SELECT CAST(a.n * 10000 + b.n * 100 + c.n AS CHAR), REPEAT(CHAR(97 + (a.n * 10000 + b.n * 100 + c.n) MOD 26 USING utf8mb4), {length} + (a.n * 10000 + b.n * 100 + c.n) MOD 7) FROM s a JOIN s b JOIN s c");
    if kind == Kind::Second {
        c.command(format!("\x03SELECT '7', REPEAT('h', 30007); {set}; {sql}").as_bytes()).await;
    } else {
        assert_eq!(c.ask(&set).await[0], 0);
        c.command(&[b"\x16", sql.as_bytes()].concat()).await;
        let prepared = c.packet().await;
        assert_eq!(prepared[0], 0, "{what}");
        for _ in 0..2 + (way == Way::Eof) as usize {
            c.packet().await;
        }
        c.command(&[&[0x17][..], &prepared[1..5], &[(kind == Kind::Cursor) as u8, 1, 0, 0, 0]].concat()).await;
    }
    let mut rows = 0;
    if kind == Kind::Second {
        c.columns().await.unwrap();
        assert_eq!(row(&c.packet().await), (7, text(7, 30_007)), "{what}");
        assert_eq!((c.packet().await[0], c.packet().await[0]), (0xfe, 0));
    }
    let mut seen = HashSet::new();
    // (On a busy machine the time may be over before there are any.)
    let columns = if kind == Kind::Cursor { Ok(()) } else { c.columns().await };
    let e = loop {
        if let Err(e) = columns {
            break e;
        }
        // It takes nothing from here on, until the statement is stopped.
        if rows == [0, 3, 40][n / 3 % 3] {
            if killed {
                Client::connect(addr, "app.my-1").await.query(&format!("KILL QUERY {}", c.id)).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(if killed { 50 } else { 700 })).await;
        }
        let p = c.packet().await;
        if p[0] == 0xff {
            break error(&p).0;
        }
        // (A row of the binary form has a zero and its NULLs in front.)
        let (i, s) = row(if kind == Kind::Prepared { &p[2..] } else { &p });
        assert!(s == text(i, length) && seen.insert(i), "{what}: row {rows} is {i} with {} bytes, or came before", s.len());
        rows += 1;
    };
    assert_eq!(e, if killed { 1317 } else { 3024 }, "{what} after {rows} rows");
    assert_eq!(c.ask("SET max_execution_time = 0").await[0], 0);
    assert_eq!(c.ask("SELECT 'fine'").await, b"fine", "{what}");
    rows
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_client_gets_whole_rows_and_then_the_error() {
    let (node, _log, addr) = node().await;
    let mut n = 0;
    let mut round = async |kinds: &[Kind], length, killed| {
        let mut all = Vec::new();
        for way in WAYS {
            for kind in kinds {
                all.push(tokio::spawn(stopped(node.clone(), addr, way, *kind, length, killed, n)));
                n += 1;
            }
        }
        let mut with_rows = 0;
        for t in all {
            with_rows += (t.await.unwrap() > 0) as usize;
        }
        with_rows
    };
    let (mut late, mut killed) = (0, 0);
    for length in [10, 600, 70_000] {
        killed += round(&[Kind::Second, Kind::Prepared], length, true).await;
        late += round(&[Kind::Second, Kind::Prepared], length, false).await;
    }
    println!("of 30 each {killed} were killed and {late} late with rows on their way");
    assert!(killed == 30 && late >= 10, "{killed} {late}");
    // The client sees none of a cursor's rows.
    assert_eq!(round(&[Kind::Cursor], 600, false).await, 0);
}

/// Once the client is asked for a file it sends that, and it is no command.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_is_asked_for_is_read_though_the_statement_is_stopped() {
    let (node, _log, addr) = node().await;
    let mut other = Client::connect(addr, "app.my-1").await;
    other.query("CREATE DATABASE d").await.unwrap();
    other.query("CREATE TABLE d.t (a VARCHAR(100))").await.unwrap();
    for way in WAYS {
        let mut c = Slow::connect(&node, way, 700).await;
        c.command(b"\x03SELECT '7', REPEAT('h', 30007); LOAD DATA LOCAL INFILE 'f' INTO TABLE d.t").await;
        c.columns().await.unwrap();
        // All but the end of this has gone, if anything, and not what asks for the file.
        other.query(&format!("KILL QUERY {}", c.id)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(row(&c.packet().await), (7, text(7, 30_007)), "{way:?}");
        assert_eq!(c.packet().await[0], 0xfe);
        assert_eq!(c.packet().await, b"\xfbf", "{way:?}");
        for part in [&b"\x03DROP TABLE d.t"[..], b"\n", b""] {
            c.send(part).await;
        }
        assert_eq!(error(&c.packet().await).0, 1317, "{way:?}");
        assert_eq!(c.ask("SELECT COUNT(*) FROM d.t").await, b"0", "{way:?}");
    }
}
