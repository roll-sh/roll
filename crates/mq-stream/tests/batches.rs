//! Batches of messages in one entry, packed as the clients do it.

mod wire;

use futures::StreamExt;
use mq_core::log::MemStore;
use rabbitmq_stream_client::Environment;
use rabbitmq_stream_client::types::OffsetSpecification;
use std::io::Write;
use std::time::Duration;
use wire::*;

/// Messages as AMQP 1.0 has them, each behind its length.
fn messages(texts: impl Iterator<Item = String>) -> Vec<u8> {
    texts.flat_map(|t| [&(t.len() as u32 + 5).to_be_bytes()[..], &[0, 0x53, 0x75, 0xa0, t.len() as u8], t.as_bytes()].concat()).collect()
}

#[tokio::test]
async fn batches_are_stored_as_messages_in_their_order() {
    let (mut w, port) = Wire::start(MemStore::new()).await;
    let gzip = |b: &[u8]| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    };
    let snappy = |b: &[u8]| {
        let mut e = snap::write::FrameEncoder::new(Vec::new());
        e.write_all(b).unwrap();
        e.into_inner().unwrap()
    };
    let lz4 = |b: &[u8]| {
        let mut e = lz4_flex::frame::FrameEncoder::new(Vec::new());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    };
    // Some 9 MB in one frame, so more than one part of it.
    let entries: Vec<Vec<u8>> = (0..40)
        .map(|i| {
            let plain = messages((0..1000).map(|n| format!("{:0>200}", i * 1000 + n)));
            let (codec, data) = match i % 4 {
                0 => (1, gzip(&plain)),
                1 => (2, snappy(&plain)),
                2 => (3, lz4(&plain)),
                _ => (4, zstd::encode_all(&plain[..], 1).unwrap()),
            };
            batch(codec, 1000, plain.len(), &data)
        })
        .collect();
    let frame = publish(None, &entries);
    assert!(frame.len() < 1 << 20, "{}", frame.len());
    w.send(PUBLISH, 1, &frame).await;
    assert_eq!(w.outcome(40).await, (1..=40).map(|id| (id, true)).collect::<Vec<_>>());
    let env = Environment::builder().host("127.0.0.1").port(port).build().await.unwrap();
    let mut c = env.consumer().offset(OffsetSpecification::First).build("s").await.unwrap();
    for n in 0..40_000 {
        let d = tokio::time::timeout(Duration::from_secs(10), c.next()).await.expect("no message").unwrap().unwrap();
        assert_eq!(d.message().data().map(|b| String::from_utf8_lossy(b).parse::<u32>().unwrap()), Some(n));
    }
}
