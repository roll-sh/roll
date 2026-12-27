//! Review rv-log (5c46556882): what the rule "a fence that ends a named run is needed" (`Reader::judge`) is
//! for. It keeps the tenant known, not the object. Time is virtual.

mod common;

use common::*;
use std::time::Duration;
use tenant_log::*;

async fn say(t: &Tenant, what: &str) -> Lsn {
    let lsn = t.append(&[what.as_bytes()]).unwrap();
    t.durable(lsn).await.unwrap();
    lsn
}

/// `kv/a` names the log from number 7 on, and is taken over before the log says so. The fence gets number 8,
/// the last of its block. The log's writer meets it, writes the block's index, and is suspended before 9 is
/// stored, which was to say who names it. The new owner has died without writing the manifest. So only
/// the fence in that index leads to `kv/a`.
#[tokio::test(start_paused = true)]
async fn an_index_whose_last_fence_alone_leads_to_a_tenant_stays() {
    let quarantine = Duration::from_secs(1000);
    let answer = quarantine * 1000;
    Tuning { clock: virtual_ms, block: 8, answer, ..Tuning::DEFAULT }.set();
    // By the others' clocks almost no time goes by.
    let cfg = LogConfig { quarantine: quarantine * 1000, answer, ..quick() };
    let b = Bucket::new(1, Faults::default());
    let first = b.another();
    let one = Log::start("n1", first.objects(), cfg.clone()).await.unwrap();
    let two = Log::start("n2", b.objects(), cfg.clone()).await.unwrap();
    let three = Log::start("n3", b.objects(), LogConfig { quarantine, ..cfg }).await.unwrap();
    for id in ["kv/a", "kv/busy"] {
        one.create(id, state(0, &[]), Duration::ZERO).await.unwrap();
    }
    let there = async |what: &str| b.objects().list(what).await.unwrap().into_iter().map(|o| o.0).filter(|k| k.contains("/n1.")).collect::<Vec<_>>();
    let busy = one.open("kv/busy").await.unwrap().tenant;
    let mut last = 0;
    for i in 0..10 {
        // The first three go into the manifest.
        last = say(&busy, &i.to_string()).await;
    }
    busy.advance(state(last, &[])).await.unwrap();
    assert_eq!(there("dblog/seg/").await.len(), 7);
    let a = one.open("kv/a").await.unwrap().tenant;
    for s in ["a", "b", "c"] {
        say(&a, s).await;
    }
    drop(two.open("kv/a").await.unwrap());
    assert!(there("dblog/seg/").await.last().unwrap().ends_with("/0000000000000008.zst"));
    first.hold(Some("/0000000000000009.zst"));
    let lost = a.append(&[b"lost"]).unwrap();
    assert!(a.durable(lost).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(there("dblog/idx/").await.len(), 1);
    for _ in 0..8 {
        tokio::time::sleep(quarantine * 6 / 10).await;
        three.collect_garbage().await.unwrap();
    }
    println!("after eight passes: {:?} {:?}", there("dblog/seg/").await, there("dblog/idx/").await);
    // The writer goes on, past the next index.
    first.hold(None);
    for i in 0..12 {
        say(&busy, &format!("on {i}")).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("then: {:?}", there("dblog/idx/").await);
    let held = three.collect_garbage().await.unwrap().held;
    let opened = match three.open("kv/a").await {
        Ok(mut o) => Ok(texts(&mut o).await),
        Err(e) => Err(format!("{e:#}")),
    };
    assert_eq!((opened, held), (Ok(["a", "b", "c"].map(String::from).to_vec()), Vec::new()));
}
