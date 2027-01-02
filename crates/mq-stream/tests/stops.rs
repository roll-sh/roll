//! What a stream's clients left is stored by the time a node that drains goes on to stop.

use mq_core::log::FileStore;
use mq_core::meta::{Change, MemMeta, MetaStore, Of, Wrote, kind};
use mq_core::{Broker, BrokerConfig};
use rabbitmq_stream_client::types::{Message, OffsetSpecification};
use rabbitmq_stream_client::{Client, ClientOptions, Environment};
use futures::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Takes a while to store what streams keep.
struct Slow(Arc<MemMeta>);

#[async_trait::async_trait]
impl MetaStore for Slow {
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        self.0.get(kind, key).await
    }
    async fn put(&self, k: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        if [kind::STREAM_OFFSET, kind::STREAM_PUBLISHER].contains(&k) {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        self.0.put(k, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.0.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        self.0.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        self.0.cas(kind, key, expected, value).await
    }
    async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        self.0.write_of(of, kind, key, value, expected).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        self.0.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        self.0.changes_since(version).await
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

async fn start(meta: &Arc<MemMeta>, logs: &std::path::Path) -> (Arc<Broker>, Environment, Client) {
    let broker = Broker::start(BrokerConfig::default(), Arc::new(Slow(meta.clone())), FileStore::new(logs)).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = mq_stream::Config { advertised_host: "127.0.0.1".into(), ..mq_stream::Config::new(addr) };
    tokio::spawn(mq_stream::serve_listener(broker.clone(), listener, config));
    let env = Environment::builder().host("127.0.0.1").port(addr.port()).build().await.unwrap();
    let client = Client::connect(ClientOptions::builder().host("127.0.0.1").port(addr.port()).build()).await.unwrap();
    (broker, env, client)
}

fn message(id: u64) -> Message {
    Message::builder().body(format!("m{id}")).publishing_id(id).build()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publishers_last_sequence_is_stored_before_a_drain_is_over() {
    let (meta, dir) = (MemMeta::new(), tempfile::tempdir().unwrap());
    let (broker, env, client) = start(&meta, &dir.path().join("before")).await;
    env.stream_creator().create("s").await.unwrap();
    let mut p = env.producer().name("writer").build("s").await.unwrap();
    for id in 1..=4 {
        assert!(p.send_with_confirm(message(id)).await.unwrap().confirmed());
    }
    client.store_offset("app", "s", 3).await.unwrap();
    assert_eq!(client.query_offset("app".into(), "s").await.unwrap(), 3);
    broker.drain(Duration::from_secs(10)).await;
    // The process could end here.
    let rows = |k: &'static str| {
        let meta = meta.clone();
        async move { meta.list(k).await.unwrap().into_iter().map(|(_, v)| v).collect::<Vec<_>>() }
    };
    assert_eq!((rows(kind::STREAM_PUBLISHER).await, rows(kind::STREAM_OFFSET).await), (vec![json!({ "sequence": 4 })], vec![json!({ "offset": 3 })]));

    // The next one has nothing of the stream's log any more, as after its retention: what the publisher sends
    // again is known all the same.
    let (_next, env, _client) = start(&meta, &dir.path().join("after")).await;
    let mut p = env.producer().name("writer").build("s").await.unwrap();
    for id in 3..=5 {
        p.send_with_confirm(message(id)).await.unwrap();
    }
    let mut c = env.consumer().offset(OffsetSpecification::First).build("s").await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(10), c.next()).await.unwrap().unwrap().unwrap();
    assert_eq!(first.message().data(), Some(&b"m5"[..]), "sent again and stored twice");
}
