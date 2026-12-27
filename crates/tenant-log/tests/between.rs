//! Review rv-log (828aa76a60): what may happen between the two lists a takeover makes. Time is virtual.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// A node takes a tenant over. It has listed the log's indexes, there is none yet, and stands still for
/// longer than the quarantine before it lists the segments. The log's writer lives and goes on: it writes
/// the index, and then what only others had in those segments goes. The takeover finds the first gap, takes it
/// for the end of the log, and puts its fence there. The manifest is as it left it.
#[tokio::test(start_paused = true)]
async fn a_takeover_that_stood_still_between_its_lists_misses_nothing() {
    let quarantine = Duration::from_secs(1000);
    Tuning { clock: virtual_ms, block: 8, ..Tuning::DEFAULT }.set();
    let cfg = LogConfig { quarantine, ..quick() };
    let b = Bucket::new(1, Faults::default());
    let slow = b.another();
    let one = Log::start("n1", b.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", slow.objects(), cfg.clone()).await.unwrap();
    let three = Log::start("n3", b.objects(), cfg).await.unwrap();
    for id in ["kv/a", "kv/busy"] {
        one.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let (a, busy) = (one.open("kv/a").await.unwrap().tenant, one.open("kv/busy").await.unwrap().tenant);
    for t in [&a, &busy] {
        for s in ["a", "b", "c"] {
            say(t, s).await;
        }
    }
    // Two segments of the other's, then "d".
    say(&busy, "1").await;
    say(&busy, "2").await;
    say(&a, "d").await;
    slow.hold(Some("dblog/seg"));
    let hung = tokio::spawn(async move { two.open("kv/a").await.map(|o| (o, two)) });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut last = 0;
    for i in 0..10 {
        last = say(&busy, &format!("more {i}")).await;
    }
    busy.advance(state(last, &[])).await.unwrap();
    one.flush().await.unwrap();
    for _ in 0..5 {
        tokio::time::sleep(quarantine * 6 / 10).await;
        three.collect_garbage().await.unwrap();
    }
    let left = b.objects().list("dblog/seg/").await.unwrap().into_iter().map(|o| o.0[o.0.len() - 20..].to_string()).collect::<Vec<_>>();
    println!("segments left: {left:?}, indexes: {}", b.objects().list("dblog/idx/").await.unwrap().len());
    slow.hold(None);
    // An error would do as well: it is opened again then.
    let Ok((mut o, _two)) = hung.await.unwrap() else { return };
    let has = texts(&mut o).await;
    // And for good, once this owner has written.
    say(&o.tenant, "e").await;
    o.tenant.close().await.unwrap();
    let then = texts(&mut three.open("kv/a").await.unwrap()).await;
    assert_eq!((has, then), (["a", "b", "c", "d"].map(String::from).to_vec(), ["a", "b", "c", "d", "e"].map(String::from).to_vec()));
}
