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
