//! Vhosts share a server: what one's messages do by themselves isn't noticed in another.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::MemStore;
use mq_core::meta::MemMeta;
use mq_core::queue::{ConfirmTicket, Outcome, QueueRef};
use mq_core::vhost::{DeclareQueue, VHost, VHostInfo};
use mq_core::{Broker, BrokerConfig, FieldTable, FieldValue, Message, Properties};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// rolld's. With glibc's a burst of dead letters can hold up a thread for a second, and that would be
/// all this test sees.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// How long the busy vhost runs, and how many copies end the test at once.
const RUNS: Duration = Duration::from_secs(3);
const TOO_MANY: u64 = 60_000;

async fn declare(vh: &VHost, name: &str, args: &[(&str, FieldValue)]) -> QueueRef {
    let args: FieldTable = args.iter().cloned().collect();
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
    vh.declare_queue(d).await.unwrap().queue
}

fn word(s: &str) -> FieldValue {
    FieldValue::str(s.to_string())
}

fn message(queue: &str) -> Message {
    Message::new("", queue, Properties { delivery_mode: Some(2), ..Default::default() }, Bytes::from_static(b"job"))
}

/// One message in, confirmed, handed out and acknowledged.
async fn once(vh: &VHost, q: &QueueRef) -> Duration {
    let t = Instant::now();
    let (tx, stored) = tokio::sync::oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    let out = vh.publish("", message("quiet"), Some(ticket)).await.unwrap();
    if let Some(t) = out.confirm {
        t.settle(true);
    }
    assert!(stored.await.unwrap());
    let d = q.get(1, false).await.unwrap().expect("the message");
    q.settle(1, vec![d.seq], Outcome::Ack).await;
    t.elapsed()
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// How often a queue of the vhost took a message.
fn copies(vh: &VHost) -> u64 {
    vh.queues().iter().map(|q| q.shared.published.load(Ordering::Relaxed)).sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_that_go_round_in_one_vhost_leave_the_others_their_time() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let vhost = |name: &str| VHostInfo { name: name.into(), ..Default::default() };
    let (busy, quiet) = (b.create_vhost(vhost("busy")).await.unwrap(), b.create_vhost(vhost("quiet")).await.unwrap());
    let q = declare(&quiet, "quiet", &[]).await;
    let mut alone = Vec::new();
    for _ in 0..200 {
        alone.push(once(&quiet, &q).await);
    }

    let at_once = ("x-message-ttl", FieldValue::I64(0));
    // Two queues that send each other what a consumer once rejected.
    let jobs = declare(&busy, "jobs", &[("x-dead-letter-exchange", word("")), ("x-dead-letter-routing-key", word("there"))]).await;
    for (name, next) in [("there", "back"), ("back", "there")] {
        declare(&busy, name, &[at_once.clone(), ("x-dead-letter-exchange", word("")), ("x-dead-letter-routing-key", word(next))]).await;
    }
    // And some whose messages go to each other. That ends by itself.
    busy.declare_exchange("all", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
    for i in 0..9 {
        let name = format!("each-{i}");
        declare(&busy, &name, &[at_once.clone(), ("x-dead-letter-exchange", word("all"))]).await;
        busy.bind("all", Dest::queue(name), "", FieldTable::new(), None).await.unwrap();
    }
    busy.publish("", message("jobs"), None).await.unwrap();
    let d = jobs.get(1, false).await.unwrap().expect("the message");
    jobs.settle(1, vec![d.seq], Outcome::Reject).await;
    let began = Instant::now();
    busy.publish("", message("each-0"), None).await.unwrap();

    let mut beside = Vec::new();
    while began.elapsed() < RUNS {
        beside.push(once(&quiet, &q).await);
        let n = copies(&busy);
        assert!(n < TOO_MANY, "{n} copies in {:?}", began.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let (n, took) = (copies(&busy), began.elapsed().as_secs_f64());
    // They go on, at their pace: 10,000 at once, then 2,000 a second.
    assert!(n > 5_000 && (n as f64) < 13_000.0 + 2_000.0 * took, "{n} copies in {took} s");
    let (alone, beside) = (median(alone), median(beside));
    println!("one message takes {alone:?} alone, {beside:?} beside {n} copies in {took:.1} s");
    assert!(beside < alone * 3 + Duration::from_millis(20), "{beside:?} instead of {alone:?}");
    b.stop().await;
}
