//! How far a database gets past what it may grow by.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::time::Duration;

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;

/// Doesn't pack.
fn noise(n: u32, size: usize) -> Bytes {
    let mut x = (u64::from(n) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut v = vec![0; size];
    v.chunks_mut(8).for_each(|c| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
    });
    v.into()
}

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

/// Values that each have a file of their own count for what they are.
#[tokio::test(flavor = "multi_thread")]
async fn large_values_take_from_what_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, _s, db) = database(StoreOptions { tx_memory: 256 * KB, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    db.may_grow(Some(10 * MB as u64));
    let tx = begin(&db);
    tx.grows(true);
    let mut wrote = 0;
    for n in 0..50 {
        match tx.load(key(n), Some(noise(n, MB))).await {
            Ok(()) => wrote += 1,
            Err(Error::Full) => break,
            Err(e) => panic!("{e}"),
        }
    }
    println!("large: {wrote} MB written with 10 MB left");
    assert!(wrote <= 10, "{wrote} MB with 10 left");
}

/// What transactions write that aren't held to it is gone from what is left for the others.
#[tokio::test(flavor = "multi_thread")]
async fn what_others_write_unasked_counts() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    db.may_grow(Some(10 * MB as u64));
    let held = begin(&db);
    held.grows(true);
    held.load(key(0), Some(noise(0, KB))).await.unwrap();
    for t in 0..10 {
        let free = begin(&db);
        for n in 0..1000 {
            free.load(key(100_000 + t * 1000 + n), Some(noise(n, KB))).await.unwrap();
        }
        free.commit().await.unwrap();
    }
    let mut wrote = 0;
    for n in 1..20_000 {
        match held.load(key(n), Some(noise(n, KB))).await {
            Ok(()) => wrote += 1,
            Err(Error::Full) => break,
            Err(e) => panic!("{e}"),
        }
        if wrote == 6000 {
            break;
        }
    }
    println!("unasked: {wrote} KB more after 10 MB of others, with 10 MB left at first");
    assert!(wrote < 1000, "{wrote} KB");
}

/// While one commits its rows aren't counted twice: another that has room isn't refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_counts_once() {
    let mut refused = 0;
    let mut tried = 0;
    for round in 0..20 {
        let (_b, _s, db) = database(StoreOptions::default()).await;
        // 6 MB, and 3 MB are free beside it all the time.
        db.may_grow(Some(9 * MB as u64));
        let big = begin(&db);
        big.grows(true);
        for n in 0..6000 {
            big.load(key(n), Some(noise(n, KB))).await.unwrap();
        }
        let (done, no, all) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let other = {
            let (db, done, no, all) = (db.clone(), done.clone(), no.clone(), all.clone());
            tokio::spawn(async move {
                let value = noise(round, 512 * KB);
                while !done.load(Acquire) {
                    let tx = begin(&db);
                    tx.grows(true);
                    let r = tx.load(key(1_000_000), Some(value.clone())).await;
                    all.fetch_add(1, Relaxed);
                    no.fetch_add(u64::from(matches!(r, Err(Error::Full))), Relaxed);
                    tx.rollback().await.unwrap();
                }
            })
        };
        tokio::time::sleep(Duration::from_millis(5)).await;
        let before = no.load(Relaxed);
        assert_eq!(before, 0, "refused before the commit");
        big.commit().await.unwrap();
        done.store(true, Release);
        other.await.unwrap();
        refused += u64::from(no.load(Relaxed) > 0);
        tried += all.load(Relaxed);
    }
    println!("commit: another was refused in {refused} of 20 commits ({tried} tries), with 2.5 MB free");
    assert_eq!(refused, 0);
}

/// One transaction that commits while somebody counts is counted, before or after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_is_never_missed() {
    let mut most = 0;
    for round in 0..15 {
        let (_b, _s, db) = database(StoreOptions::default()).await;
        db.may_grow(Some(9 * MB as u64));
        let big = begin(&db);
        big.grows(true);
        for n in 0..6000 {
            big.load(key(n), Some(noise(n, KB))).await.unwrap();
        }
        let done = Arc::new(AtomicBool::new(false));
        let others: Vec<_> = (0..3).map(|i| {
            let (db, done) = (db.clone(), done.clone());
            tokio::spawn(async move {
                let value = noise(round + i, 512 * KB);
                while !done.load(Acquire) {
                    let tx = begin(&db);
                    tx.grows(true);
                    let _ = tx.load(key(1_000_000 + i), Some(value.clone())).await;
                    tx.rollback().await.unwrap();
                }
            })
        }).collect();
        tokio::time::sleep(Duration::from_millis(5)).await;
        big.commit().await.unwrap();
        done.store(true, Release);
        for o in others {
            o.await.unwrap();
        }
        let tx = begin(&db);
        tx.grows(true);
        let mut wrote = 0;
        while wrote < 20_000 && tx.load(key(2_000_000 + wrote), Some(noise(wrote, KB))).await.is_ok() {
            wrote += 1;
        }
        most = most.max(wrote);
    }
    println!("missed: at most {most} KB more were let in, of 3171 that are free");
    assert!(most <= 3172);
}

/// What is said while somebody counts holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_said_last_holds() {
    let mut most = 0;
    for round in 0..200 {
        let (_b, _s, db) = database(StoreOptions::default()).await;
        db.may_grow(Some(20 * MB as u64));
        let go = Arc::new(tokio::sync::Barrier::new(2));
        let looks = {
            let (db, go) = (db.clone(), go.clone());
            tokio::spawn(async move {
                let tx = begin(&db);
                tx.grows(true);
                go.wait().await;
                let _ = tx.load(key(round), Some(noise(1, KB))).await;
                tx.rollback().await.unwrap();
            })
        };
        go.wait().await;
        db.may_grow(Some(0));
        looks.await.unwrap();
        let tx = begin(&db);
        tx.grows(true);
        let mut wrote = 0;
        while wrote < 3000 && tx.load(key(2_000_000 + wrote), Some(noise(wrote, KB))).await.is_ok() {
            wrote += 1;
        }
        most = most.max(wrote);
    }
    println!("said last: at most {most} KB were let in, of none that are left");
    assert_eq!(most, 0);
}
