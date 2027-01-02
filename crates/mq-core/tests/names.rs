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

/// What one message goes through has a limit, over all its names: it's refused then, and reaches nobody. Whom it
/// reaches doesn't count.
#[tokio::test]
async fn a_message_with_too_much_to_go_through_is_refused_whole() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), Arc::new(MemStore::default())).await.unwrap();
    let vh = b.vhost("/").unwrap();
    for q in ["all", "other"] {
        vh.declare_queue(DeclareQueue { name: q.into(), durable: true, exclusive_owner: None, auto_delete: false, args: FieldTable::new(), passive: false }).await.unwrap();
    }
    vh.declare_exchange("t", "topic", true, false, false, FieldTable::new(), false).await.unwrap();
    vh.bind("t", Dest::queue("all"), "#", FieldTable::new(), None).await.unwrap();
    vh.bind("t", Dest::queue("other"), &format!("{}.b", ["#.a"; 60].join(".")), FieldTable::new(), None).await.unwrap();
    let words = ["a"; 120].join(".");
    let message = |names: usize| {
        let names = (0..names).map(|i| FieldValue::str(format!("{words}.{i}"))).collect();
        let headers: FieldTable = [("CC", FieldValue::Array(names))].into_iter().collect();
        Message::new("t", "a", Properties { headers: Some(headers), ..Default::default() }, Bytes::new())
    };
    let ready = |q: &str| vh.queue(q).unwrap().shared.ready.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(vh.publish("t", message(20), None).await.unwrap().routed, 1);
    let began = std::time::Instant::now();
    let refused = vh.publish("t", message(5000), None).await.err().unwrap();
    println!("refused after {:?}", began.elapsed());
    assert!(refused.code == mq_core::error::PRECONDITION_FAILED && refused.text.contains("too many bindings"), "{refused}");
    // One long word, which every node looks up.
    let long = Message::new("t", format!("{words}.{}", "x".repeat(8 << 20)), Properties::default(), Bytes::new());
    assert!(vh.publish("t", long, None).await.is_err());
    assert_eq!(vh.publish("t", message(0), None).await.unwrap().routed, 1);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!((ready("all"), ready("other")), (2, 0));

    // A dead letter goes where one goes that no queue is bound for, and a later one still arrives.
    let args: FieldTable = [("x-dead-letter-exchange", FieldValue::str("t")), ("x-message-ttl", 1i64.into())].into_iter().collect();
    vh.declare_queue(DeclareQueue { name: "dies".into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false }).await.unwrap();
    for n in [5000, 0] {
        vh.publish_to_queue("dies", Arc::new(message(n)), None).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!((ready("dies"), ready("all")), (0, 3));

    // A delayed one that's due has nobody to tell either, and those after it go on.
    let args: FieldTable = [("x-delayed-type", FieldValue::str("topic"))].into_iter().collect();
    vh.declare_exchange("later", "x-delayed-message", true, false, false, args, false).await.unwrap();
    vh.bind("later", Dest::queue("all"), "#", FieldTable::new(), None).await.unwrap();
    vh.bind("later", Dest::queue("other"), &format!("{}.b", ["#.a"; 60].join(".")), FieldTable::new(), None).await.unwrap();
    for n in [5000, 5000, 0] {
        let mut m = message(n);
        m.exchange = "later".into();
        m.props.headers.get_or_insert_default().insert("x-delay", FieldValue::I64(100));
        vh.publish("later", m, None).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(ready("all"), 4);
}

/// Every part of finding a message's queues counts, so none of these takes long.
#[tokio::test]
async fn nothing_on_the_way_goes_uncounted() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), Arc::new(MemStore::default())).await.unwrap();
    let vh = b.vhost("/").unwrap();
    for q in ["q", "last"] {
        vh.declare_queue(DeclareQueue { name: q.into(), durable: true, exclusive_owner: None, auto_delete: false, args: FieldTable::new(), passive: false }).await.unwrap();
    }
    // Many arguments in many bindings, looked for among many headers.
    vh.declare_exchange("h", "headers", true, false, false, FieldTable::new(), false).await.unwrap();
    for i in 0..600 {
        let args: FieldTable = [("x-match".to_string(), FieldValue::str("any"))].into_iter().chain((0..500).map(|k| (format!("no{k}"), FieldValue::I64(i)))).collect();
        vh.bind("h", Dest::queue("q"), "", args, None).await.unwrap();
    }
    let headers: FieldTable = (0..5000).map(|k| (format!("h{k}"), FieldValue::I64(1))).collect();
    // Many `#` behind a key's last word, and many names of one word.
    vh.declare_exchange("t", "topic", true, false, false, FieldTable::new(), false).await.unwrap();
    vh.bind("t", Dest::queue("q"), &format!("*.{}.no", ["#"; 120].join(".")), FieldTable::new(), None).await.unwrap();
    let names: FieldTable = [("CC", FieldValue::Array((0..100_000).map(|i| FieldValue::str(format!("w{i}"))).collect()))].into_iter().collect();
    // Exchanges that pass a message on, each with every policy to ask.
    for i in 0..600 {
        let args = [("alternate-exchange", FieldValue::str(if i == 599 { "last".into() } else { format!("a{}", i + 1) }))].into_iter().collect();
        vh.declare_exchange(&format!("a{i}"), "direct", true, false, false, args, false).await.unwrap();
    }
    vh.declare_exchange("last", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
    vh.bind("last", Dest::queue("last"), "", FieldTable::new(), None).await.unwrap();
    let chain = |vh: &mq_core::vhost::VHost| vh.route(&vh.exchange("a0").unwrap(), &Message::new("a0", "k", Properties::default(), Bytes::new()));
    assert_eq!(chain(&vh).unwrap(), ["last"]);
    let policy = b.policies.read().first().cloned().unwrap_or_else(|| serde_json::from_value(serde_json::json!({
        "vhost": "/", "name": "p", "pattern": "^no", "apply-to": "all", "definition": { "max-length": 1 }, "priority": 0 })).unwrap());
    b.policies.write().extend(std::iter::repeat_n(policy, 600));
    assert!(chain(&vh).is_err());
    for (exchange, headers) in [("h", headers), ("t", names)] {
        let msg = Message::new(exchange, "w", Properties { headers: Some(headers), ..Default::default() }, Bytes::new());
        let began = std::time::Instant::now();
        assert!(vh.route(&vh.exchange(exchange).unwrap(), &msg).is_err(), "{exchange}");
        println!("{exchange}: refused after {:?}", began.elapsed());
        assert!(began.elapsed() < std::time::Duration::from_secs(2), "{exchange}: {:?}", began.elapsed());
    }
}

/// Delayed messages leave in the order in which they fall due, also where finding their queues takes so long
/// that only some go at a time and others fall due meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn delayed_messages_keep_their_order_when_it_takes_long() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), Arc::new(MemStore::default())).await.unwrap();
    let vh = b.vhost("/").unwrap();
    vh.declare_queue(DeclareQueue { name: "q".into(), durable: true, exclusive_owner: None, auto_delete: false, args: FieldTable::new(), passive: false }).await.unwrap();
    let args: FieldTable = [("x-delayed-type", FieldValue::str("topic"))].into_iter().collect();
    vh.declare_exchange("later", "x-delayed-message", true, false, false, args, false).await.unwrap();
    for key in ["#".to_string(), format!("{}.b", ["#.a"; 30].join("."))] {
        vh.bind("later", Dest::queue("q"), &key, FieldTable::new(), None).await.unwrap();
    }
    let words = ["a"; 60].join(".");
    // When each falls due, at the earliest and at the latest: its delay begins while it's published.
    let (began, mut due) = (std::time::Instant::now(), Vec::new());
    for i in 0..60u64 {
        // (Every third is a short one, and they're sent in another order than they fall due in.)
        let (n, delay) = (if i % 3 == 0 { 0 } else { 50 }, 500 + i * 37 % 60 * 10);
        let names = (0..n).map(|k| FieldValue::str(format!("{words}.{k}"))).collect();
        let headers: FieldTable = [("CC", FieldValue::Array(names)), ("x-delay", FieldValue::I64(delay as i64))].into_iter().collect();
        let before = began.elapsed().as_millis() as u64;
        vh.publish("later", Message::new("later", "a", Properties { headers: Some(headers), ..Default::default() }, i.to_string().into()), None).await.unwrap();
        due.push((before + delay, began.elapsed().as_millis() as u64 + 1 + delay));
    }
    let q = vh.queue("q").unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(40);
    while q.shared.ready.load(std::sync::atomic::Ordering::Relaxed) < 60 {
        assert!(std::time::Instant::now() < until, "only {} arrived", q.shared.ready.load(std::sync::atomic::Ordering::Relaxed));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let got: Vec<usize> = q.peek(0, 100).await.unwrap().iter().map(|p| std::str::from_utf8(&p.msg.body).unwrap().parse().unwrap()).collect();
    for (at, n) in got.iter().enumerate() {
        let later = got[at..].iter().find(|m| due[**m].1 < due[*n].0);
        assert!(later.is_none(), "{n} {:?} came before {later:?} {:?}", due[*n], later.map(|m| due[*m]));
    }
    println!("all of them {:?} after the last was due", began.elapsed().saturating_sub(std::time::Duration::from_millis(due.iter().map(|d| d.1).max().unwrap())));
}
