//! What lies in several levels of tables.

mod common;
use common::*;
use kv_store::*;
use std::time::Duration;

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
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    write(&(0..400).map(|n| (n, true)).collect::<Vec<_>>()).await;
    let shape = db.shape();
    assert!(shape.len() == 3 && shape[0] == 0, "{shape:?}");
    let lowest = shape[2] as u32 * 26;
    // Of the rows in the second some go, together with one of the first: they lie in one table with its rows then.
    let gone: Vec<u32> = (0..lowest / 2).step_by(5).collect();
    write(&gone.iter().map(|n| (*n, false)).chain([(lowest + 30, true)]).collect::<Vec<_>>()).await;
    for n in lowest.saturating_sub(10)..lowest + 40 {
        write(&[(n, true)]).await;
        let tx = db.begin(TxOptions::default()).unwrap();
        for g in &gone {
            assert_eq!(tx.get(&key(*g)).await.unwrap(), None, "row {g} is back after {n} was written; {:?}", db.shape());
        }
        assert_eq!(all(&tx).await.len(), 400 - gone.len());
        tx.rollback().await.unwrap();
    }
}
