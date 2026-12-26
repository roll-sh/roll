//! Commands and their answers.

use crate::common::*;
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Packets, Writer, cap, status};
use mysql_server::Config;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test]
async fn statements_answer_in_both_forms_of_the_protocol() {
    let s = server(quick(), None).await;
    for caps in [CAPS, CAPS & !(cap::DEPRECATE_EOF | cap::SESSION_TRACK)] {
        let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), caps, "app.my-1", None).await.unwrap();
        assert_eq!(c.query("select a, b").await.unwrap(), ["a", "b"]);
        assert_eq!(c.query("fail").await.unwrap_err(), (1146, "#42S02Table 'app.nothing' doesn't exist".into()));
        assert_eq!(c.query("").await.unwrap_err().0, 1065);
        // Several at once, up to the one that fails; every result but the last says so.
        c.command(b"\x03select 1; begin; rows 3 0; fail; select 2").await;
        let (one, ok, three, e) = (c.result().await, c.result().await, c.result().await, c.result().await);
        if caps & cap::DEPRECATE_EOF != 0 {
            assert_eq!(status_of(one.last().unwrap()), status::AUTOCOMMIT | status::MORE_RESULTS);
        } else {
            assert_eq!(one.last().unwrap()[..], [0xfe, 0, 0, 10, 0]);
        }
        assert_eq!((status_of(&ok[0]), three.len()), (status::AUTOCOMMIT | status::IN_TRANS | status::MORE_RESULTS, 6 + (caps & cap::DEPRECATE_EOF == 0) as usize));
        assert_eq!(error(&e[0]).0, 1146);
        assert_eq!(status_of(&c.ask(b"\x0e").await), status::AUTOCOMMIT | status::IN_TRANS);
    }
}

#[tokio::test]
async fn the_small_commands_work() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    assert_eq!(c.ask(b"\x02shop").await, b"\0\0\0\x02\x40\0\0\0\x07\x01\x05\x04shop");
    assert_eq!(error(&c.ask(b"\x02nosuch").await).0, 1049);
    assert_eq!(c.query("get").await.unwrap()[1], "shop");
    c.command(b"\x04t\0").await;
    let fields = [c.recv().await.unwrap(), c.recv().await.unwrap(), c.recv().await.unwrap()];
    assert!(fields[0].ends_with(b"\x010") && fields[1].ends_with(b"\xfb") && fields[2][0] == 0xfe);
    assert!(c.ask(b"\x09").await.starts_with(b"Uptime: "));
    for unknown in [&b"\x05xx"[..], b"\x1e", b"\xff", b""] {
        assert_eq!(error(&c.ask(unknown).await), (1047, "#08S01Unknown command".into()));
    }
    assert_eq!(error(&c.ask(b"\x17\x01\0").await).0, 1835);
    // Several statements in one query, on and off.
    assert_eq!(c.ask(b"\x1b\x01\0").await[0], 0xfe);
    assert_eq!(c.query("select 1; select 2").await.unwrap(), ["1; select 2"]);
    c.query("set 5").await.unwrap();
    assert_eq!(c.ask(b"\x1f").await[0], 0);
    assert_eq!(c.query("get").await.unwrap()[..2], ["", "shop"]);
    c.command(b"\x01").await;
    assert_eq!(c.recv().await, None);
}

fn execute(id: u8, flags: u8, rest: &[u8]) -> Vec<u8> {
    [&[0x17, id, 0, 0, 0, flags, 1, 0, 0, 0], rest].concat()
}

#[tokio::test]
async fn prepared_statements_take_parameters() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.command(b"\x16echo ?, ?").await;
    assert_eq!(c.recv().await.unwrap(), [0, 1, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0]);
    for _ in 0..4 {
        c.recv().await.unwrap();
    }
    // An INT and a string; then the same types again; then NULL.
    for (rest, want) in [(&b"\0\x01\x03\0\xfd\0\x05\0\0\0\x02zz"[..], "Int(5)|zz"), (b"\0\0\x06\0\0\0\x01y", "Int(6)|y"), (b"\x02\0\x07\0\0\0", "Int(7)|Null")] {
        c.command(&execute(1, 0, rest)).await;
        let r = c.result().await;
        let mut cells = mysql_proto::Cursor(&r[3][2..]);
        let got: Vec<_> = (0..2).map(|_| String::from_utf8_lossy(cells.lenenc_bytes().unwrap()).into_owned()).collect();
        assert_eq!(got.join("|"), want);
    }
    // Long data stands for the first, once.
    c.command(b"\x18\x01\0\0\0\0\0abc").await;
    c.command(b"\x18\x01\0\0\0\0\0def").await;
    c.command(&execute(1, 0, b"\0\x01\xfc\0\xfd\0\x02zz")).await;
    assert_eq!(c.result().await[3][2..], *b"\x06abcdef\x02zz");
    c.command(b"\x18\x01\0\0\0\x09\0abc").await;
    assert_eq!(error(&c.ask(&execute(1, 0, b"\0\0\x01x\x01y")).await).0, 1210);
    c.command(b"\x18\x01\0\0\0\0\0abc").await;
    assert_eq!(c.ask(b"\x1a\x01\0\0\0").await[0], 0);
    // Bodies that aren't what they should be.
    assert_eq!(error(&c.ask(&execute(1, 0, b"")).await).0, 1835);
    assert_eq!(error(&c.ask(&execute(1, 0, b"\0\x01\x63\0\x63\0")).await).0, 1210);
    // Closed, it is unknown; closing isn't answered.
    c.command(b"\x19\x01\0\0\0").await;
    assert_eq!(error(&c.ask(&execute(1, 0, b"")).await), (1243, "#HY000Unknown prepared statement handler (1) given to mysql_stmt_precheck".into()));
    assert_eq!(error(&c.ask(b"\x16fail").await).0, 1064);
    assert_eq!(c.ask(b"\x16begin").await, [0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(status_of(&c.ask(&execute(2, 0, b"")).await), 3);
}

/// Rows of a cursor come as they are fetched, from memory or, when they are many, from a file.
#[tokio::test]
async fn cursors_are_fetched_from() {
    let s = server(Config { cursor_bytes: 3 << 20, ..quick() }, None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    for (id, rows, length) in [(1u8, 5usize, 10usize), (2, 2000, 1000)] {
        c.command(format!("\x16rows {rows} {length}").as_bytes()).await;
        for _ in 0..2 {
            c.recv().await.unwrap();
        }
        c.command(&execute(id, 1, b"")).await;
        let head = [c.recv().await.unwrap(), c.recv().await.unwrap(), c.recv().await.unwrap()];
        assert_eq!((head[0].as_slice(), status_of(&head[2])), (&[1][..], status::AUTOCOMMIT | status::CURSOR_EXISTS));
        // Other statements go on meanwhile.
        assert_eq!(c.query("select 9").await.unwrap(), ["9"]);
        let mut seen = 0;
        loop {
            c.command(&[0x1c, id, 0, 0, 0, 0x90, 0x01, 0, 0]).await;
            let end = loop {
                let p = c.recv().await.unwrap();
                if p[0] == 0xfe {
                    break status_of(&p);
                }
                let text = mysql_proto::Cursor(&p[2..]).lenenc_bytes().unwrap();
                assert!(text.starts_with(seen.to_string().as_bytes()) && text.len() == seen.to_string().len() + length);
                seen += 1;
            };
            if end & status::LAST_ROW_SENT != 0 {
                break;
            }
        }
        assert_eq!(seen, rows);
        assert_eq!(error(&c.ask(&[0x1c, id, 0, 0, 0, 1, 0, 0, 0]).await), (1421, format!("#HY000The statement ({id}) has no open cursor.")));
    }
    // More than the database may keep: an error, and nothing else.
    c.command(b"\x16rows 4000 1000").await;
    for _ in 0..2 {
        c.recv().await.unwrap();
    }
    let (code, message) = error(&c.ask(&execute(3, 1, b"")).await);
    assert!(code == 1114 && message.contains("over 3 MB"), "{message}");
    // A statement without rows opens none.
    c.ask(b"\x16begin").await;
    assert_eq!(c.ask(&execute(4, 1, b"")).await[0], 0);
}

#[tokio::test]
async fn a_statement_can_be_killed_and_so_can_a_connection() {
    let s = server(quick(), None).await;
    let (mut a, mut b) = (Client::connect(s.addr, "app.my-1").await, Client::connect(s.addr, "app.my-1").await);
    let began = Instant::now();
    a.command(b"\x03sleep 15000").await;
    until("it runs", || s.node.connections("my-1") == 2).await;
    while !b.query("list").await.unwrap()[0].contains("app:Query:sleep 15000") {}
    assert_eq!(b.query(&format!("kill query {}", a.id)).await, Ok(vec![]));
    assert_eq!(error(&a.recv().await.unwrap()), (1317, "#70100Query execution was interrupted".into()));
    // One that comes between statements ends none.
    b.query(&format!("kill query {}", a.id)).await.unwrap();
    assert_eq!(a.query("select 1").await.unwrap(), ["1"]);
    a.command(b"\x03sleep 15000").await;
    while !b.query("list").await.unwrap()[0].contains("sleep") {}
    b.query(&format!("kill {}", a.id)).await.unwrap();
    assert_eq!(error(&a.recv().await.unwrap()).0, 1317);
    assert_eq!(a.recv().await, None);
    // Idle, it just closes; and nobody is known by a number that isn't there. Its own is.
    let mut a = Client::connect(s.addr, "app.my-1").await;
    b.query(&format!("kill {}", a.id)).await.unwrap();
    assert_eq!(a.recv().await, None);
    until("it is gone", || s.node.connections("my-1") == 1).await;
    assert_eq!(b.query(&format!("kill {}", a.id)).await.unwrap_err(), (1094, format!("#HY000Unknown thread id: {}", a.id)));
    assert_eq!(b.query(&format!("kill {}", b.id)).await.unwrap_err().0, 1317);
    assert_eq!(b.recv().await, None);
    // The client that leaves takes its statement with it.
    let mut a = Client::connect(s.addr, "app.my-1").await;
    let before = s.counts.interrupted.load(SeqCst);
    a.command(b"\x03sleep 15000").await;
    drop(a);
    until("it is interrupted", || s.counts.interrupted.load(SeqCst) > before).await;
    assert!(began.elapsed() < Duration::from_secs(10));
}

/// A client that doesn't read holds its statement up, not the node's memory.
#[tokio::test]
async fn a_slow_reader_is_waited_for() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let rows = 5000;
    c.command(format!("\x03rows {rows} 10000").as_bytes()).await;
    let made = || s.counts.rows.load(SeqCst);
    let mut before = usize::MAX;
    while before != made() {
        before = made();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(before < rows / 2, "{before} rows of 10 kB were made for nobody");
    assert_eq!(c.result().await.len(), rows + 3);
}

#[tokio::test]
async fn a_local_file_is_read_to_its_end_whatever_happens() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    for (sql, code) in [("load", 0), ("load 5", 1062)] {
        assert_eq!(c.ask(&[b"\x03", sql.as_bytes()].concat()).await, b"\xfb/some/file");
        for chunk in [&b"one\n"[..], b"two\n", b"three\n", b""] {
            c.send(chunk).await;
        }
        let r = c.recv().await.unwrap();
        if code == 0 {
            assert_eq!(r, b"\0\x0e\0\x02\0\0\0\x0aRecords: 1");
        } else {
            assert_eq!(error(&r).0, code);
        }
        assert_eq!(c.query("select 1").await.unwrap(), ["1"]);
    }
}

#[tokio::test]
async fn large_packets_go_through_up_to_the_limit() {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let long = "y".repeat(17 << 20);
    assert!(c.query(&format!("set {long}")).await.unwrap().is_empty());
    c.command(b"\x03get").await;
    let mut raw = vec![0; 4];
    for want in [&[1u8, 0, 0, 1][..], &[], &[], &[], &[], &[0xff, 0xff, 0xff, 6]] {
        c.io.read_exact(&mut raw).await.unwrap();
        let len = u32::from_le_bytes([raw[0], raw[1], raw[2], 0]) as u64;
        assert!(want.is_empty() || raw == want);
        tokio::io::copy(&mut (&mut c.io).take(len), &mut tokio::io::sink()).await.unwrap();
    }
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("set packet=100000").await.unwrap();
    // More is still being sent when it is refused, and the client gets to read why.
    let e = c.ask(&[b"\x03select ".as_slice(), &[b'x'; 1 << 20]].concat()).await;
    assert_eq!(error(&e), (1153, "#08S01Got a packet bigger than 'max_allowed_packet' bytes".into()));
    assert_eq!(c.recv().await, None);
}

#[tokio::test]
async fn compressed_connections_work_with_zlib_and_zstd() {
    let s = server(quick(), None).await;
    for (caps, algorithm) in [(cap::COMPRESS, Algorithm::Zlib), (cap::ZSTD, Algorithm::Zstd { level: 3 })] {
        let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | caps, "app.my-1", None).await.unwrap();
        let question = format!("select {}", "z".repeat(100_000));
        for _ in 0..2 {
            let (mut w, mut framed, mut seq) = (Writer::default(), Vec::new(), 0);
            w.packet(|o| o.extend_from_slice(&[b"\x03", question.as_bytes()].concat()));
            compress::encode(algorithm, &mut seq, &w.out, &mut framed);
            c.io.write_all(&framed).await.unwrap();
            let (mut raw, mut plain) = (bytes::BytesMut::new(), bytes::BytesMut::new());
            let mut packets = Packets::at(1);
            let (mut got, mut read) = (Vec::new(), 0);
            while got.len() < 4 {
                read += c.io.read_buf(&mut raw).await.unwrap();
                compress::decode(algorithm, &mut seq, &mut raw, &mut plain).unwrap();
                while let Some(p) = packets.next(&mut plain, 1 << 20).unwrap() {
                    got.push(p);
                }
            }
            assert!(got[2].ends_with(&[b'z'; 100_000]) && read < 5000, "{read} bytes");
        }
    }
}
