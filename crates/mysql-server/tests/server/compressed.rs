//! Compressed connections: what clients send early, and frames that lie.

use crate::common::*;
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Packets, Writer, cap};
use std::time::Duration;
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

/// A frame that isn't what it says is refused when its turn comes, not lost.
#[tokio::test]
async fn compressed_a_damaged_frame_is_answered() {
    let s = server(quick(), None).await;
    let mut io = compressed(&s).await;
    io.write_all(&framed(b"\x03sleep 200")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    io.write_all(b"\x05\0\0\0\xff\xff\0abcde").await.unwrap();
    assert_eq!(frame(&mut io).await.unwrap()[0][0], 0);
    assert_eq!(error(&frame(&mut io).await.expect("it is told")[0]).0, 1157);
}
