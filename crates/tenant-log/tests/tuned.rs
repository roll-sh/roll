//! With other sizes than the usual ones, for the whole process.

mod common;

use common::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tenant_log::*;

/// A segment is sent again after 187 ms: while the first is stored, whatever the exact time. The book of
/// garbage collection is full with a few keys.
fn tune() {
    Tuning { patience: Duration::from_millis(187), book: 300, ..Tuning::DEFAULT }.set();
}

/// A 409 says that somebody is first, not who: it may be this node's own first request.
#[tokio::test(start_paused = true)]
async fn a_segment_that_meets_itself_is_the_nodes_own() {
    // The second request goes out while the first is stored, whatever the exact time.
    tune();
    let b = Bucket::new(1, Faults { latency: Duration::from_millis(25), ..Default::default() });
    let log = Log::start("n", b.objects(), quick()).await.unwrap();
    let mut open = Vec::new();
    for id in ["kv/a", "kv/b"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
        let t = log.open(id).await.unwrap().tenant;
        for _ in 0..4 {
            t.durable(t.append(&[b"x"]).unwrap()).await.unwrap();
        }
        open.push(t);
    }
    b.conflicts.store(true, Relaxed);
    b.faults.lock().slow = 1.0;
    let told = open[0].durable(open[0].append(&[b"y"]).unwrap()).await;
    let other = open[1].append(&[b"z"]);
    assert!(told.is_ok() && other.is_ok(), "{told:?}, and a tenant that did nothing: {other:?}");
}

/// Segments whose notes found no room in the book are read once there is some, though nobody has
/// needed them for long.
#[tokio::test]
async fn garbage_goes_even_if_the_book_was_full() {
    tune();
    let b = Bucket::new(2, Faults::default());
    let cfg = LogConfig { quarantine: Duration::ZERO, ..quick() };
    let log = Log::start("n", b.objects(), cfg.clone()).await.unwrap();
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    for i in 1..=30u64 {
        t.durable(t.append(&[b"x"]).unwrap()).await.unwrap();
        let key = t.new_key("layer");
        log.objects().put(&key, bytes("x")).await.unwrap();
        t.advance(state(i, &[&key])).await.unwrap();
    }
    t.close().await.unwrap();
    log.flush().await.unwrap();
    drop(log);
    let next = Log::start("m", b.objects(), cfg).await.unwrap();
    for _ in 0..40 {
        next.collect_garbage().await.unwrap();
    }
    assert_eq!(next.objects().list("dblog/seg/").await.unwrap(), []);
    assert_eq!(next.objects().list("dblog/t/kv/a/o/").await.unwrap().len(), 1);
}
