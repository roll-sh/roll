//! What lies in several levels of tables.

mod common;
use common::*;
use kv_store::*;

/// A deletion lies above the row it deletes, in a table that reaches further than the rows below. Merged with others that are written only
/// there, where nothing lies below, it has to stay all the same: or the row is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_stays_until_it_has_met_its_row() {
    let (_b, _s, db) = database(StoreOptions { table_bytes: 16 << 10, block_bytes: 2 << 10, inline_bytes: 0, ..Default::default() }).await;
    // (Four flushes are merged into the first deep level, and what is too much there goes on to the second, the lowest keys first.)
    let write = async |rows: &[(u32, bool)]| {
        for part in 0..4 {
            let tx = db.begin(TxOptions::default()).unwrap();
            for (n, there) in rows.iter().enumerate().filter(|(i, _)| i % 4 == part || rows.len() < 4).map(|(_, r)| r) {
                tx.load(key(*n), there.then(|| bytes::Bytes::from((0..600u32).map(|i| (i.wrapping_mul(n + 7) >> 3) as u8).collect::<Vec<_>>()))).await.unwrap();
            }
            tx.commit().await.unwrap();
            db.flush().await.unwrap();
        }
        merged(&db).await.expect("the merges come to an end")
    };
    let shape = write(&(0..400).map(|n| (n, true)).collect::<Vec<_>>()).await;
    assert!(shape.len() == 3 && shape[0] == 0, "{shape:?}");
    let lowest = shape[2] as u32 * 26;
    // Of the rows in the second some go, together with one of the first: they lie in one table with its rows then.
    let gone: Vec<u32> = (0..lowest / 2).step_by(5).collect();
    write(&gone.iter().map(|n| (*n, false)).chain([(lowest + 30, true)]).collect::<Vec<_>>()).await;
    for n in lowest.saturating_sub(10)..lowest + 40 {
        let shape = write(&[(n, true)]).await;
        let tx = db.begin(TxOptions::default()).unwrap();
        for g in &gone {
            assert_eq!(tx.get(&key(*g)).await.unwrap(), None, "row {g} is back after {n} was written; {shape:?}");
        }
        assert_eq!(all(&tx).await.len(), 400 - gone.len());
        tx.rollback().await.unwrap();
    }
}

/// Rows that come in order are written out and go down a level once, and the tables they lie in stay: also when every commit writes a key far
/// before them too, and the counter that gives them their numbers. What lies between isn't written anew with those.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tables_that_nothing_falls_into_stay() {
    const ROWS: u32 = 8_000;
    let value = |n: u32| bytes::Bytes::from((0..500u32).map(|i| (i.wrapping_mul(n.wrapping_mul(2_654_435_761) | 1) >> 11) as u8).collect::<Vec<_>>());
    for (far, most) in [(true, 35), (false, 27)] {
        let (bucket, _s, db) = database(StoreOptions { memtable_bytes: 64 << 10, table_bytes: 64 << 10, block_bytes: 4 << 10, inline_bytes: 0, ..Default::default() }).await;
        let counter = db.counter(7).await.unwrap();
        for from in (0..ROWS).step_by(100) {
            let tx = db.begin(TxOptions::default()).unwrap();
            if far {
                tx.load(key(0), Some(value(from))).await.unwrap();
            }
            assert_eq!(counter.take(100, 1, 1, u64::MAX), Some(u64::from(from) + 1));
            for n in from + 1..from + 101 {
                tx.load(key(n), Some(value(n))).await.unwrap();
            }
            tx.commit().await.unwrap();
            db.flush().await.unwrap();
            merged(&db).await.expect("the merges come to an end");
        }
        let tx = db.begin(TxOptions::default()).unwrap();
        let rows = all(&tx).await;
        assert_eq!(rows.len(), ROWS as usize + usize::from(far));
        assert!(rows.iter().skip(usize::from(far)).zip(1..).all(|(r, n)| *r == (key(n), value(n))));
        assert!(!far || rows[0].1 == value(ROWS - 100));
        // (Every table there ever was.)
        let written: usize = bucket.all().await.iter().filter(|(k, _)| k.contains("/o/table-")).map(|(_, b)| b.len()).sum();
        let shape = merged(&db).await.unwrap();
        println!("a key far before them {far}: {} KB were written for {} KB, {shape:?}", written >> 10, db.size_now() >> 10);
        assert!(written as u64 * 10 <= db.size_now() * most, "{} KB were written for {} KB, {shape:?}", written >> 10, db.size_now() >> 10);
        // Nor are there many small ones in place of the large.
        assert!(shape.iter().sum::<usize>() as u64 <= 2 * db.size_now() / (64 << 10) + 8, "{shape:?}");
    }
}
