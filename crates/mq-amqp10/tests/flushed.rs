//! An answer is flushed when its last byte is written; and whoever waits for it hears that a client has signed in.

#[path = "../../../tests/support/held.rs"]
mod held;

use fe2o3_amqp::types::messaging::{Body, Message};
use fe2o3_amqp::types::primitives::Value;
use fe2o3_amqp::{Connection, Receiver, Sender, Session};
use held::Held;
use lapin::options::QueueDeclareOptions;
use lapin::types::FieldTable;
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[tokio::test]
async fn an_answer_is_flushed() {
    let broker = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let known = Arc::new(AtomicUsize::new(0));
    let count = known.clone();
    let amqp10 = mq_amqp10::handoff(mq_amqp10::Config::default());
    tokio::spawn(async move {
        while let Ok((sock, peer)) = listener.accept().await {
            let count = count.clone();
            let signed_in = move || _ = count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(mq_amqp::serve_client(broker.clone(), Held::new(sock), peer, addr, true, Some(amqp10.clone()), Box::new(signed_in)));
        }
    });
    let all = async {
        let old = lapin::Connection::connect(&format!("amqp://guest:guest@{addr}/%2F"), Default::default()).await.unwrap();
        old.create_channel().await.unwrap().queue_declare("q".into(), QueueDeclareOptions { durable: true, ..Default::default() }, FieldTable::default()).await.unwrap();
        let mut c = Connection::open("held", format!("amqp://guest:guest@{addr}").as_str()).await.unwrap();
        let mut s = Session::begin(&mut c).await.unwrap();
        let mut tx = Sender::attach(&mut s, "tx", "/queues/q").await.unwrap();
        assert!(tx.send(Message::builder().value("one").build()).await.unwrap().is_accepted());
        let mut rx = Receiver::attach(&mut s, "rx", "/queues/q").await.unwrap();
        let got = rx.recv::<Body<Value>>().await.unwrap();
        rx.accept(&got).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), all).await.expect("an answer isn't flushed");
    assert_eq!(known.load(Ordering::SeqCst), 2, "each has signed in");
}
