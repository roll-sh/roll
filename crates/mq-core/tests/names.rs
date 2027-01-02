//! Whom a message with further names in `CC` and `BCC` reaches.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::vhost::DeclareQueue;
use mq_core::{Broker, BrokerConfig, FieldTable, FieldValue, Message, Properties};
use std::sync::Arc;

/// An exchange that goes by names looks up each; one that doesn't is asked once for the message, as in RabbitMQ.
#[tokio::test]
async fn names_are_looked_up_only_where_they_matter() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), Arc::new(MemStore::default())).await.unwrap();
    let vh = b.vhost("/").unwrap();
    let queues = ["a", "b", "c", "d"];
    for q in queues {
        let d = DeclareQueue { name: q.into(), durable: true, exclusive_owner: None, auto_delete: false, args: FieldTable::new(), passive: false };
        vh.declare_queue(d).await.unwrap();
    }
    for kind in ["direct", "topic", "fanout", "headers", "x-random", "x-consistent-hash"] {
        vh.declare_exchange(kind, kind, true, false, false, FieldTable::new(), false).await.unwrap();
        for q in queues {
            vh.bind(kind, Dest::queue(q), if kind == "x-consistent-hash" { "10" } else { q }, FieldTable::new(), None).await.unwrap();
        }
    }
    let names = |n: &[&str]| FieldValue::Array(n.iter().map(|n| FieldValue::str(*n)).collect());
    let headers: FieldTable = [("CC", names(&["b", "a", "b", "nobody"])), ("BCC", names(&["c", "b"]))].into_iter().collect();
    for (exchange, reached) in [("", 3), ("direct", 3), ("topic", 3), ("fanout", 4), ("headers", 4), ("x-random", 1), ("x-consistent-hash", 1)] {
        let msg = Message::new(exchange, "a", Properties { headers: Some(headers.clone()), ..Default::default() }, Bytes::new());
        for _ in 0..20 {
            let mut to = vh.route(&vh.exchange(exchange).unwrap(), &msg).unwrap();
            to.sort();
            assert_eq!(to.len(), reached, "{exchange}: {to:?}");
            assert!(reached != 3 || to == ["a", "b", "c"], "{exchange}: {to:?}");
        }
    }
}
