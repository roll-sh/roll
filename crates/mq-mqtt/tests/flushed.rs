//! An answer is flushed when its last byte is written; and whoever waits for it hears that a client has signed in.

mod common;
#[path = "../../../tests/support/held.rs"]
mod held;

use common::{Raw, connect_packet};
use held::Held;
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use mq_mqtt::packet::{Packet, Props, Publish, SubOpts};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn an_answer_is_flushed() {
    let broker = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let known = Arc::new(AtomicUsize::new(0));
    let count = known.clone();
    let config = Arc::new(mq_mqtt::Config::default());
    tokio::spawn(async move {
        while let Ok((sock, peer)) = listener.accept().await {
            let count = count.clone();
            let signed_in = move || _ = count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(mq_mqtt::serve_client(broker.clone(), Held::new(sock), peer, addr, true, config.clone(), signed_in));
        }
    });
    let (mut c, ack) = Raw::connect(addr, connect_packet(4, "held", true)).await;
    assert!(matches!(ack, Some(Packet::ConnAck { code: 0, .. })), "{ack:?}");
    c.send(&Packet::Subscribe { id: 1, props: Props::default(), filters: vec![("t".into(), SubOpts::default())] }).await;
    let ack = c.recv().await;
    assert!(matches!(ack, Some(Packet::SubAck { id: 1, .. })), "{ack:?}");
    c.send(&Packet::Publish(Publish { dup: false, qos: 0, retain: false, topic: "t".into(), packet_id: 0, props: Props::default(), payload: "one".into() })).await;
    let got = c.recv().await;
    assert!(matches!(&got, Some(Packet::Publish(p)) if &p.payload[..] == b"one"), "{got:?}");
    assert_eq!(known.load(Ordering::SeqCst), 1, "each has signed in");
}
