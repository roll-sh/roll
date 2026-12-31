//! An answer is flushed when its last byte is written; and whoever waits for it hears that a client has signed in.

#[path = "../../../tests/support/held.rs"]
mod held;

use futures::StreamExt;
use held::Held;
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::{Broker, BrokerConfig};
use rabbitmq_stream_client::Environment;
use rabbitmq_stream_client::types::{Message, OffsetSpecification};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_flushed() {
    let broker = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let known = Arc::new(AtomicUsize::new(0));
    let count = known.clone();
    let server = mq_stream::start(broker, mq_stream::Config::new(addr)).await;
    tokio::spawn(async move {
        while let Ok((sock, peer)) = listener.accept().await {
            let server = server.clone();
            let count = count.clone();
            let signed_in = move || _ = count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move { server.serve_client(Held::new(sock), peer, addr, true, Some(("127.0.0.1".into(), addr.port())), signed_in).await });
        }
    });
    let all = async {
        let env = Environment::builder().host("127.0.0.1").port(addr.port()).build().await.unwrap();
        env.stream_creator().create("s").await.unwrap();
        let producer = env.producer().build("s").await.unwrap();
        assert!(producer.send_with_confirm(Message::builder().body(&b"one"[..]).build()).await.unwrap().confirmed());
        let mut consumer = env.consumer().offset(OffsetSpecification::First).build("s").await.unwrap();
        assert_eq!(consumer.next().await.unwrap().unwrap().message().data(), Some(&b"one"[..]));
    };
    tokio::time::timeout(Duration::from_secs(10), all).await.expect("an answer isn't flushed");
    assert!(known.load(Ordering::SeqCst) >= 3, "each has signed in");
}
