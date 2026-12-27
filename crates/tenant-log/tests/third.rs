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

/// The create of a branch gets no answer for five seconds and is given up, and whoever asked for it
/// deletes it, though nothing is there. Then the create lands. It must not be a database nobody knows of.
#[tokio::test(start_paused = true)]
async fn a_branch_whose_create_lands_after_it_was_given_up_is_not_left_behind() {
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let log = Log::start("n", slow.late(), quick()).await.unwrap();
    let other = Log::start("m", b.objects(), quick()).await.unwrap();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    slow.hold(Some("kv/b/manifest"));
    assert!(matches!(log.branch("kv/a", "kv/b", At::Now, LONG).await, Err(Error::Storage(_))));
    // By another node: the one that was given up is still on its way.
    other.delete("kv/b").await.unwrap();
    slow.hold(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(matches!(other.open("kv/b").await, Err(Error::NotFound(_))), "a database nobody knows of");
}

/// Every stored byte is on one bill. `kv/p` was restored to `kv/live` and purged; other branches of both
/// come, write, let go and go. What each made itself and what a pass says is kept for it make up exactly
/// the objects there are.
#[tokio::test]
async fn somebody_pays_for_what_a_restored_database_keeps() {
    let b = Bucket::new(2, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: Duration::ZERO, ..quick() }).await.unwrap();
    let mut kept: std::collections::BTreeMap<String, Vec<(String, u64)>> = Default::default();
    // A state with layers of `sizes`, beside those of `keep`.
    let write = async |id: &str, keep: &[String], sizes: &[usize]| {
        let t = log.open(id).await.unwrap().tenant;
        let lsn = t.append(&[b"x"]).unwrap();
        t.durable(lsn).await.unwrap();
        let mut refs = keep.to_vec();
        for n in sizes {
            let key = t.new_key("layer");
            log.objects().put(&key, bytes(&"x".repeat(*n))).await.unwrap();
            refs.push(key);
        }
        t.advance(state(lsn, &refs.iter().map(String::as_str).collect::<Vec<_>>())).await.unwrap();
        t.close().await.unwrap();
        refs
    };
    log.create("kv/p", state(0, &[]), Duration::ZERO).await.unwrap();
    let made = write("kv/p", &[], &[1000, 2000, 4000]).await;
    let mut live = vec!["kv/p"];
    for step in ["restore", "purge", "branches", "let go", "oldest goes", "last heir lets go"] {
        match step {
            "restore" => {
                log.branch("kv/p", "kv/live", At::Now, Duration::ZERO).await.unwrap();
                live.push("kv/live");
            }
            "purge" => {
                log.delete("kv/p").await.unwrap();
                live.retain(|id| *id != "kv/p");
            }
            "branches" => {
                for id in ["kv/x", "kv/y"] {
                    tokio::time::sleep(Duration::from_millis(3)).await;
                    log.branch("kv/live", id, At::Now, Duration::ZERO).await.unwrap();
                    live.push(id);
                }
                write("kv/y", &made, &[8000]).await;
            }
            // The payer merges two of the three into one of its own; the others need all three.
            "let go" => _ = write("kv/live", &made[..1], &[6000]).await,
            "oldest goes" => {
                log.delete("kv/live").await.unwrap();
                live.retain(|id| *id != "kv/live");
            }
            _ => {
                write("kv/x", &[], &[7000]).await;
                write("kv/y", &made[2..], &[]).await;
            }
        }
        log.flush().await.unwrap();
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(3)).await;
            for k in log.collect_garbage().await.unwrap().kept {
                kept.insert(k.of, k.by);
            }
        }
        let there: u64 = b.objects().list("dblog/t/").await.unwrap().iter().filter(|(k, _)| k.contains("/o/") || k.contains("/h/")).map(|o| o.1).sum();
        let mut bills = Vec::new();
        for id in &live {
            let manifest = b.objects().size(&format!("dblog/t/{id}/manifest.json")).await.unwrap().unwrap();
            let own = log.stored_bytes(id).await.unwrap().0 - manifest;
            let others: u64 = kept.values().flatten().filter(|(by, _)| by == id).map(|k| k.1).sum();
            bills.push((*id, own, others));
        }
        println!("{step}: {there} bytes, {bills:?}");
        assert!(kept.values().flatten().all(|(by, _)| live.contains(&by.as_str())), "{step}: on the bill of one that is gone: {kept:?}");
        assert_eq!(bills.iter().map(|b| b.1 + b.2).sum::<u64>(), there, "{step}: {bills:?}");
    }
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
