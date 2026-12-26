//! Review rv-log, third look (5f66bfa1b9): one test for each finding. They fail until it's fixed.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// The create of a branch gets no answer for five seconds and is given up. What tenant-control does then
/// (`Control::purge_now`): delete it, "not found" is fine, forget its row. Then the create lands. Nobody
/// knows of the branch any more, and what it shares with its parent stays for good.
#[tokio::test(start_paused = true)]
async fn a_branch_whose_create_lands_after_it_was_given_up_is_not_left_behind() {
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let log = Log::start("n", slow.late(), quick()).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    slow.hold(Some("kv/b/manifest"));
    assert!(matches!(log.branch("kv/a", "kv/b", At::Now, LONG).await, Err(Error::Storage(_))));
    assert!(matches!(log.delete("kv/b").await, Err(Error::NotFound(_))));
    slow.hold(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!b.objects().exists("dblog/t/kv/b/manifest.json").await.unwrap(), "a database nobody knows of");
}

/// As a restore leaves it: the live database is a branch of what it was, and that is purged from the
/// trash. Its data is then in nobody's bill.
#[tokio::test]
async fn somebody_pays_for_what_a_restored_database_keeps() {
    let b = Bucket::new(2, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    let t = log.open("kv/a").await.unwrap().tenant;
    say(&t, "1").await;
    let key = t.new_key("layer");
    log.objects().put(&key, bytes(&"x".repeat(1 << 20))).await.unwrap();
    t.advance(state(1, &[&key])).await.unwrap();
    t.close().await.unwrap();
    log.branch("kv/a", "kv/restored", At::Now, LONG).await.unwrap();
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    for _ in 0..4 {
        log.collect_garbage().await.unwrap();
    }
    assert!(log.objects().exists(&key).await.unwrap());
    let (own, all) = log.stored_bytes("kv/restored").await.unwrap();
    assert!(own >= 1 << 20, "a megabyte is stored for the only one left ({all} bytes in all), and {own} are counted");
}

/// A pass wrote the book and died before it deleted. The segments it meant are of a block whose index
/// stays, for another tenant's frame. They are found again, and are never gone: the index was read before,
/// so nobody takes them for read. And every pass asks for the next one a millisecond later.
#[tokio::test]
async fn what_a_dead_pass_left_of_a_block_that_stays_goes_with_a_later_one() {
    let b = Bucket::new(3, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    for id in ["kv/a", "kv/busy"] {
        log.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy) = (log.open("kv/a").await.unwrap().tenant, log.open("kv/busy").await.unwrap().tenant);
    for s in ["a", "b", "c", "d"] {
        say(&a, s).await;
    }
    for i in 0..300 {
        say(&busy, &i.to_string()).await;
    }
    // `a` stays in the log with "d" in the first block. `busy` needs nothing of that block any more.
    let last = a.append(&[b"e"]).unwrap();
    a.advance(state(1, &[])).await.unwrap();
    a.durable(last).await.unwrap();
    busy.advance(state(300, &[])).await.unwrap();
    log.flush().await.unwrap();
    while b.objects().list("dblog/idx/").await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut before = Vec::new();
    for (k, _) in b.objects().list("dblog/seg/").await.unwrap() {
        before.push((k.clone(), b.objects().get(&k).await.unwrap().unwrap()));
    }
    let after = loop {
        let c = log.collect_garbage().await.unwrap();
        if c.gone > 0 {
            break b.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
        }
    };
    let left: Vec<_> = before.into_iter().filter(|(k, _)| !after.contains(k)).collect();
    assert!(left.len() > 100 && b.objects().list("dblog/idx/").await.unwrap().len() == 1, "{} went", left.len());
    // As if that pass had died just before it deleted them.
    for (k, raw) in &left {
        b.objects().put(k, raw.clone()).await.unwrap();
    }
    let mut last = None;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        last = Some(log.collect_garbage().await.unwrap());
    }
    let there = b.objects().list("dblog/seg/").await.unwrap().into_iter().filter(|(k, _)| left.iter().any(|l| l.0 == *k)).count();
    assert_eq!(there, 0, "of {} still there after ten passes; the last said {last:?}", left.len());
}
