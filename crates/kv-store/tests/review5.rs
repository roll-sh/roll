//! Reproductions of a review's fifth look: each says what should hold.

mod common;
use common::*;
use kv_store::*;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

const MS: Duration = Duration::from_millis(1);

async fn load(db: &Db, rows: std::ops::Range<u32>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in rows {
        // (What packs well stays in the manifest: nothing would be uploaded.)
        let mut x = u64::from(n) + 1;
        let v: Vec<u8> = (0..1000)
            .map(|_| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                (x >> 56) as u8
            })
            .collect();
        tx.load([&[1u8][..], &n.to_be_bytes()].concat().into(), Some(v.into())).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// How long a database takes to go to another node, whose own flush waits for memory already (it began by itself
/// a moment before), behind so many neighbours whose uploads hang.
async fn close_behind(hung: usize) -> Option<Duration> {
    let bucket = Bucket::new(1, Faults::default());
    // (Any flush takes all of its part.)
    let (_, store) = node(&bucket, StoreOptions { work_bytes: 256 << 10, table_bytes: 64 << 10, ..Default::default() }).await;
    let mut dbs = Vec::new();
    for id in (0..hung).map(|n| format!("mysql/stuck{n}")).chain(["mysql/well".into()]) {
        store.create(&id, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        for n in 0..5 {
            load(&db, n * 100..n * 100 + 100).await;
        }
        dbs.push(db);
    }
    let well = dbs.pop().unwrap();
    bucket.hold(Some("mysql/stuck"));
    for db in dbs {
        tokio::spawn(async move { db.flush().await });
        sleep(MS * 100).await;
    }
    let its = well.clone();
    let flush = tokio::spawn(async move { its.flush().await });
    sleep(MS * 100).await;
    eprintln!("{hung} hung: its own flush is {}", if flush.is_finished() { "over" } else { "waiting" });
    let began = Instant::now();
    let r = timeout(MS * 170_000, well.close()).await;
    r.ok().map(|r| {
        r.unwrap();
        began.elapsed()
    })
}

#[tokio::test(start_paused = true)]
async fn a_close_doesnt_wait_behind_its_own_flush() {
    let mut took = Vec::new();
    for hung in [0, 1, 2, 3, 4] {
        took.push((hung, close_behind(hung).await));
    }
    eprintln!("{took:?}");
    assert!(took.iter().all(|t| t.1.is_some_and(|d| d < MS * 6000)), "closes beside hung neighbours (None: not in 170 s): {took:?}");
}
