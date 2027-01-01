//! What a branch makes its own: what it writes, and of what it shares with its parent only what it has written as much as.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::collections::BTreeMap;

const KB: usize = 1 << 10;
type Rows = BTreeMap<Bytes, Bytes>;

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

/// One commit, in tables when this returns, and merged as far as it's due.
async fn write(db: &Db, rows: &mut Rows, change: impl IntoIterator<Item = (u32, Option<Bytes>)>) -> Vec<usize> {
    let tx = db.begin(TxOptions::default()).unwrap();
    for (n, value) in change {
        tx.load(key(n), value.clone()).await.unwrap();
        match value {
            Some(v) => drop(rows.insert(key(n), v)),
            None => drop(rows.remove(&key(n))),
        }
    }
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    merged(db).await.expect("the merges come to an end")
}

/// The 256 rows from `first * 256` on, as a table is dropped.
async fn drop_range(db: &Db, rows: &mut Rows, first: u32) {
    let prefix = key(first << 8).slice(..4);
    let tx = db.begin(TxOptions::default()).unwrap();
    tx.drop_range(&Span::prefix(prefix.to_vec())).unwrap();
    tx.commit().await.unwrap();
    rows.retain(|k, _| !k.starts_with(&prefix));
    db.flush().await.unwrap();
    merged(db).await.expect("the merges come to an end");
}

async fn is(db: &Db, rows: &Rows, when: &str) {
    let tx = db.begin(TxOptions::default()).unwrap();
    assert!(all(&tx).await.into_iter().eq(rows.iter().map(|(k, v)| (k.clone(), v.clone()))), "{when}");
    tx.rollback().await.unwrap();
}

/// Rows changed in many short sessions, each of which is written out, and a dropped table: a branch stays as small as what it wrote, however
/// its parent's rows lie. They become its own once it has written about as many.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_is_as_large_as_what_it_writes() {
    for runs in [1, 3, 7] {
        let bucket = Bucket::new(1, Faults::default());
        let (log, store) = node(&bucket, StoreOptions::default()).await;
        store.create("mysql/a", DAY).await.unwrap();
        let (parent, mut rows) = (store.open("mysql/a").await.unwrap(), Rows::new());
        for run in 0..runs {
            write(&parent, &mut rows, (run * 2_000..(run + 1) * 2_000).map(|n| (n, Some(noise(n, KB))))).await;
        }
        parent.close().await.unwrap();
        let parents = rows.clone();
        log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
        let mut db = store.open("mysql/b").await.unwrap();
        let own = async |db: &Db| {
            db.close().await.unwrap();
            db.stored_bytes().unwrap().0 as usize / KB
        };
        // (Every fourth is more than goes in the manifest.)
        let mut written = 0;
        for session in 0..24u32 {
            let some = if session % 4 == 0 { 60 } else { 3 };
            written += some as usize;
            let change = (0..some).map(|i| ((session * 977 + i * 61) % (runs * 2_000), (i % 3 > 0).then(|| noise(session * 100 + i, KB))));
            let shape = write(&db, &mut rows, change).await;
            assert!(shape[0] <= 3 + 6, "{runs} runs, session {session}: {shape:?}");
        }
        is(&db, &rows, "after the sessions").await;
        let size = own(&db).await;
        assert!(size < 2 * written + 100, "{runs} runs: {size} KB are its own, and it wrote {written}");
        db = store.open("mysql/b").await.unwrap();
        drop_range(&db, &mut rows, 3).await;
        is(&db, &rows, "after the drop").await;
        let after = own(&db).await;
        assert!(after < 2 * written + 200, "{runs} runs: {after} KB are its own after a drop, and {size} were");
        // It's remembered for as long as its parent's rows are there.
        db = store.open("mysql/b").await.unwrap();
        write(&db, &mut rows, [(3 << 8, Some(noise(1, KB)))]).await;
        is(&db, &rows, "opened again").await;
        // As much as there is. Then it's a database like any other.
        for part in 0..6 * runs {
            let from = 1_000_000 + part * 400;
            write(&db, &mut rows, (from..from + 400).map(|n| (n, Some(noise(n, KB)))).chain([(0, Some(noise(part, KB)))])).await;
        }
        let shape = merged(&db).await.unwrap();
        assert!(shape[0] < 4 && shape[1] > 0, "{runs} runs: {shape:?}");
        is(&db, &rows, "once it wrote as much").await;
        db.close().await.unwrap();
        is(&store.open("mysql/a").await.unwrap(), &parents, "its parent").await;
    }
}

/// So many drops aren't remembered that reading would have to ask each of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_drops_in_a_branch_are_carried_out() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions { table_bytes: 64 << 10, block_bytes: 4 << 10, ..Default::default() }).await;
    store.create("mysql/a", DAY).await.unwrap();
    let (parent, mut rows) = (store.open("mysql/a").await.unwrap(), Rows::new());
    for run in 0..4 {
        write(&parent, &mut rows, (0..15_000).filter(|n| n % 4 == run).map(|n| (n, Some(noise(n, 100))))).await;
    }
    parent.close().await.unwrap();
    log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
    let mut db = store.open("mysql/b").await.unwrap();
    for n in 0..50 {
        drop_range(&db, &mut rows, n).await;
        write(&db, &mut rows, [(n << 8, Some(noise(n, 100)))]).await;
    }
    is(&db, &rows, "after the drops").await;
    db.close().await.unwrap();
    db = store.open("mysql/b").await.unwrap();
    is(&db, &rows, "opened again").await;
}
