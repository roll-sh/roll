//! What is kept, for whom, and what goes. The quarantine is zero where nothing else is going on.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

async fn node(name: &str, b: &Arc<Bucket>, quarantine: Duration) -> Arc<Log> {
    Log::start(name, b.objects(), LogConfig { quarantine, ..quick() }).await.unwrap()
}

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

async fn layer(log: &Log, t: &Tenant, covered: Lsn) -> String {
    let key = t.new_key("layer");
    log.objects().put(&key, bytes(&"x".repeat(1000))).await.unwrap();
    t.advance(state(covered, &[&key])).await.unwrap();
    key
}

async fn count(log: &Log, prefix: &str) -> usize {
    log.objects().list(prefix).await.unwrap().len()
}

#[tokio::test]
async fn a_tenant_with_a_long_history_keeps_none_of_the_shared_segments() {
    let b = Bucket::new(1, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    let (mut open, ids) = (Vec::new(), ["kv/long", "kv/none"]);
    for (id, retention) in ids.into_iter().zip([LONG, Duration::ZERO]) {
        log.create(id, state(0, &[]), retention).await.unwrap();
        open.push(log.open(id).await.unwrap().tenant);
    }
    for i in 1..=20u64 {
        say(&open[0], &format!("long {i}")).await;
        say(&open[1], &format!("none {i}")).await;
    }
    assert_eq!(log.collect_garbage().await.unwrap(), 0);
    for t in &open {
        layer(&log, t, 20).await;
    }
    log.collect_garbage().await.unwrap();
    assert_eq!(count(&log, "dblog/seg/").await, 0);
    // The one's history is whole all the same, the other's is gone.
    log.branch("kv/long", "kv/b", At::Lsn(7), LONG).await.unwrap();
    assert_eq!(texts(&mut log.open("kv/b").await.unwrap()).await.last().unwrap(), "long 7");
    assert!(matches!(log.branch("kv/none", "kv/c", At::Lsn(7), LONG).await, Err(Error::OutOfHistory(_))));
}

#[tokio::test]
async fn an_open_tenant_keeps_the_segments_its_frames_are_in_and_no_others() {
    let b = Bucket::new(2, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    for id in ["kv/quiet", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (quiet, busy) = (log.open("kv/quiet").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant);
    say(&quiet, "one").await;
    let mut last = 0;
    for i in 0..600 {
        last = say(&busy, &format!("{i}")).await;
    }
    layer(&log, &busy, last).await;
    log.collect_garbage().await.unwrap();
    // The one of "one", and those no index describes yet.
    assert_eq!(count(&log, "dblog/seg/").await, 1 + 601 - 512);
    drop(quiet);
    let next = node("m", &b, Duration::ZERO).await;
    assert_eq!(texts(&mut next.open("kv/quiet").await.unwrap()).await, ["one"]);
}

#[tokio::test]
async fn a_branch_outlives_its_parent_and_pays_for_what_only_it_needs() {
    let b = Bucket::new(3, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    let shared = layer(&log, &t, 1).await;
    log.branch("kv/a", "kv/b", At::Now, LONG).await.unwrap();
    log.branch("kv/b", "kv/c", At::Now, LONG).await.unwrap();
    for id in ["kv/a", "kv/b", "kv/c"] {
        let (own, all) = log.stored_bytes(id).await.unwrap();
        assert!(own < 1000 && all > 1000, "{id}: {own} of {all}");
    }
    // The parent goes on without it: two still share it.
    say(&t, "two").await;
    let own = layer(&log, &t, 2).await;
    log.collect_garbage().await.unwrap();
    assert!(log.objects().exists(&shared).await.unwrap());
    log.delete("kv/a").await.unwrap();
    t.fenced().await;
    log.delete("kv/b").await.unwrap();
    log.collect_garbage().await.unwrap();
    assert!(!log.objects().exists(&own).await.unwrap());
    assert!(matches!(log.open("kv/a").await, Err(Error::NotFound(_))));
    let (own, all) = log.stored_bytes("kv/c").await.unwrap();
    assert!(own == all && own > 1000);
    assert!(log.objects().exists(&shared).await.unwrap());
    log.delete("kv/c").await.unwrap();
    log.collect_garbage().await.unwrap();
    assert_eq!(log.objects().list("dblog/t/").await.unwrap(), []);
    // Its name is free again.
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
}

#[tokio::test]
async fn what_is_dropped_or_not_named_yet_stays_for_the_quarantine() {
    let b = Bucket::new(4, Faults::default());
    let log = node("n", &b, Duration::from_millis(400)).await;
    log.create("kv/a", state(0, &[]), Duration::ZERO).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    let early = t.new_key("layer");
    log.objects().put(&early, bytes("x")).await.unwrap();
    assert_eq!(log.collect_garbage().await.unwrap(), 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    say(&t, "one").await;
    t.advance(state(1, &[&early])).await.unwrap();
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    // Longer ago than the quarantine a pass saw that nobody needed it. But since then somebody did.
    tokio::time::sleep(Duration::from_millis(200)).await;
    log.collect_garbage().await.unwrap();
    assert!(log.objects().exists(&early).await.unwrap());
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(450)).await;
        log.collect_garbage().await.unwrap();
    }
    assert!(!log.objects().exists(&early).await.unwrap());
}

#[tokio::test]
async fn a_sleeping_tenants_history_goes_when_its_time_is_over() {
    let b = Bucket::new(5, Faults::default());
    let log = node("n", &b, Duration::ZERO).await;
    log.create("kv/a", state(0, &[]), Duration::from_millis(300)).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "one").await;
    let old = layer(&log, &t, 1).await;
    say(&t, "two").await;
    layer(&log, &t, 2).await;
    t.close().await.unwrap();
    log.collect_garbage().await.unwrap();
    let before = log.oldest_ms("kv/a").await.unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    for _ in 0..2 {
        log.collect_garbage().await.unwrap();
    }
    assert!(log.oldest_ms("kv/a").await.unwrap() >= before);
    assert!(matches!(log.branch("kv/a", "kv/b", At::Lsn(1), LONG).await, Err(Error::OutOfHistory(_))));
    assert!(!log.objects().exists(&old).await.unwrap());
}
