//! Ranges that are dropped, as tables are: again and again, with rows written there since, snapshots from before, branches of branches,
//! crashes and storage that fails.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

type Rows = BTreeMap<Bytes, Bytes>;

/// One of 300 keys of table `t`, of which the first 256 begin alike.
fn row(t: u8, n: u32) -> Bytes {
    vec![1, t, (n >> 8) as u8, n as u8].into()
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % n
    }

    fn row(&mut self) -> Bytes {
        row(self.below(6) as u8, self.below(300) as u32)
    }

    fn value(&mut self) -> Bytes {
        let len = 20 + self.below(500);
        (0..len).map(|_| self.below(256) as u8).collect::<Vec<_>>().into()
    }
}

async fn read(tx: &Tx) -> Result<Rows> {
    Ok(try_rows(tx, index().into(), ScanOptions::default()).await?.into_iter().collect())
}

fn same(got: &Rows, want: &Rows, when: &str) {
    let back: Vec<_> = got.keys().filter(|k| !want.contains_key(*k)).take(5).collect();
    let gone: Vec<_> = want.keys().filter(|k| !got.contains_key(*k)).take(5).collect();
    let other: Vec<_> = want.iter().filter(|(k, v)| got.get(*k).is_some_and(|g| g != *v)).map(|r| r.0).take(5).collect();
    assert!(back.is_empty() && gone.is_empty() && other.is_empty(), "{when}: back {back:?}, gone {gone:?}, other {other:?}");
}

/// Opened, and what it has then. (Storage may fail meanwhile, and the database ends: once more.)
async fn open(store: &Arc<Store>, id: &str) -> (Db, Rows) {
    for _ in 0..400 {
        if let Ok(db) = store.open(id).await
            && let Ok(tx) = db.begin(TxOptions::default())
            && let Ok(rows) = read(&tx).await
        {
            drop(tx);
            return (db, rows);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("{id} can't be read")
}

/// Commits `change`, None: that failed, and it may have happened all the same.
async fn commit(db: &Db, drops: &[Vec<u8>], change: &Rows, deleted: &[Bytes]) -> Option<()> {
    let tx = db.begin(TxOptions::default()).ok()?;
    for d in drops {
        tx.drop_range(&Span::prefix(d.clone())).ok()?;
    }
    for (k, v) in change.iter().map(|(k, v)| (k, Some(v))).chain(deleted.iter().map(|k| (k, None))) {
        tx.load(k.clone(), v.cloned()).await.ok()?;
    }
    tx.commit().await.ok().map(drop)
}

async fn run(seed: u64) {
    let mut r = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let inline = if seed.is_multiple_of(3) { 2 << 10 } else { 0 };
    let options = || StoreOptions { table_bytes: 4 << 10, block_bytes: 512, inline_bytes: inline, memtable_bytes: 16 << 10, freeing_after: Duration::from_millis(1), ..Default::default() };
    let faults = if seed % 2 == 1 { Faults { refused: 0.02, unanswered: 0.01, ..Default::default() } } else { Faults::default() };
    let mut bucket = Bucket::new(seed, Faults::default());
    let (mut log, mut store) = node(&bucket, options()).await;
    let mut id = "mysql/a".to_string();
    store.create(&id, DAY).await.unwrap();
    let (mut db, mut want) = open(&store, &id).await;
    for _ in 0..3 + r.below(9) {
        let change: Rows = (0..40 + r.below(80)).map(|_| (r.row(), r.value())).collect();
        commit(&db, &[], &change, &[]).await.unwrap();
        db.flush().await.unwrap();
        want.extend(change);
    }
    merged(&db).await;
    let mut parents: Vec<(String, Rows)> = Vec::new();
    let mut branch = seed % 4 < 3;
    *bucket.faults.lock() = faults;
    let mut snapshots: Vec<(Tx, Rows)> = Vec::new();
    for step in 0..70 {
        let when = format!("seed {seed}, step {step}, {id}");
        if branch {
            snapshots.clear();
            *bucket.faults.lock() = Faults::default();
            // (A write that was on its way when it was opened may end it once more.)
            while open(&store, &id).await.0.close().await.is_err() {}
            let to = format!("mysql/b{}", parents.len());
            log.branch(&id, &to, tenant_log::At::Now, DAY).await.unwrap();
            parents.push((std::mem::replace(&mut id, to), want.clone()));
            *bucket.faults.lock() = faults;
            (db, _) = open(&store, &id).await;
        }
        // Whole tables and parts of them, often what was dropped before, and then rows, there too.
        let drops: Vec<Vec<u8>> = (0..r.below(3)).map(|_| if r.below(2) == 0 { vec![1, r.below(6) as u8] } else { vec![1, r.below(6) as u8, r.below(2) as u8] }).collect();
        let dropped: Rows = want.iter().filter(|(k, _)| !drops.iter().any(|d| k.starts_with(d))).map(|(k, v)| (k.clone(), v.clone())).collect();
        let writes = if r.below(3) == 0 { 1 + r.below(40) } else { 0 };
        let change: Rows = (0..writes).map(|_| (r.row(), r.value())).collect();
        let deleted: Vec<Bytes> = (0..writes / 4).map(|_| r.row()).filter(|k| !change.contains_key(k)).collect();
        let mut after = dropped.clone();
        after.extend(change.clone());
        after.retain(|k, _| !deleted.contains(k));
        let done = commit(&db, &drops, &Rows::new(), &[]).await.is_some() && commit(&db, &[], &change, &deleted).await.is_some();
        if done {
            want = after;
        } else {
            snapshots.clear();
            let got;
            (db, got) = open(&store, &id).await;
            want = [want, dropped, after].into_iter().find(|w| *w == got).unwrap_or_else(|| panic!("{when}: it has neither what it had nor what was written"));
        }
        if r.below(2) == 0 {
            let _ = db.flush().await;
        }
        if r.below(3) == 0 {
            merged(&db).await;
        }
        if let Ok(tx) = db.begin(TxOptions::default())
            && let Ok(got) = read(&tx).await
        {
            same(&got, &want, &when);
            if r.below(4) == 0 && snapshots.len() < 3 {
                snapshots.push((tx, want.clone()));
            }
        }
        for (tx, was) in &snapshots {
            if let Ok(got) = read(tx).await {
                same(&got, was, &format!("{when}, a snapshot"));
            }
        }
        if r.below(4) == 0 && !snapshots.is_empty() {
            let _ = snapshots.swap_remove(r.below(snapshots.len() as u64) as usize).0.rollback().await;
        }
        if r.below(8) == 0 {
            db.may_grow((r.below(2) == 0).then_some(0));
        }
        branch = false;
        if r.below(12) == 0 {
            snapshots.clear();
            if r.below(2) == 0 {
                let _ = db.close().await;
            } else {
                bucket.die();
                bucket = bucket.another();
                (log, store) = node(&bucket, options()).await;
            }
            let got;
            (db, got) = open(&store, &id).await;
            same(&got, &want, &format!("{when}, opened again"));
            branch = r.below(3) == 0 && parents.len() < 4;
        }
    }
    snapshots.clear();
    *bucket.faults.lock() = Faults::default();
    for (id, want) in parents.into_iter().chain([(id, want)]) {
        same(&open(&store, &id).await.1, &want, &format!("seed {seed}: {id} at the end"));
    }
}

/// `DROP_SEEDS=from-to` runs others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_dropped_stays_dropped() {
    let (from, to) = std::env::var("DROP_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((0, 16));
    let mut failed = Vec::new();
    for some in (from..to).collect::<Vec<u64>>().chunks(8) {
        let runs: Vec<_> = some.iter().map(|seed| (*seed, tokio::spawn(run(*seed)))).collect();
        for (seed, r) in runs {
            if r.await.is_err() {
                failed.push(seed);
            }
        }
    }
    assert!(failed.is_empty(), "seeds {failed:?}");
}

/// The merge that carries out a drop fails. Nobody writes anything after that, and what was dropped goes all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drop_whose_merge_failed_is_carried_out_later() {
    let (bucket, _s, db) = database(StoreOptions { table_bytes: 16 << 10, block_bytes: 2 << 10, inline_bytes: 0, ..Default::default() }).await;
    let mut r = Random(99);
    let rows: Rows = (0..300).map(|n| (row((n % 3) as u8, n), r.value())).collect();
    commit(&db, &[], &rows, &[]).await.unwrap();
    db.flush().await.unwrap();
    // It isn't due before whoever reads from before it is through.
    let reader = db.begin(TxOptions::default()).unwrap();
    reader.get(&row(0, 0)).await.unwrap();
    commit(&db, &[vec![1, 1]], &Rows::new(), &[]).await.unwrap();
    db.flush().await.unwrap();
    merged(&db).await.unwrap();
    let before = db.size_now();
    bucket.hold(Some("/o/table"));
    reader.rollback().await.unwrap();
    // Others come and go while it's at work.
    let looks = async || {
        let tx = db.begin(TxOptions::default()).unwrap();
        tx.get(&row(0, 0)).await.unwrap();
        tx.rollback().await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    for _ in 0..5 {
        looks().await;
    }
    assert!(db.shape().is_none(), "it should be at work");
    bucket.faults.lock().refused = 1.0;
    bucket.hold(None);
    merged(&db).await.expect("it gives up");
    assert_eq!(db.size_now(), before);
    bucket.faults.lock().refused = 0.0;
    for _ in 0..400 {
        looks().await;
        // (Tables that hold nothing else don't count any more since the drop: it's what is left of it in others.)
        if db.size_now() * 10 < before * 9 {
            return;
        }
    }
    panic!("what was dropped is still there: {} of {before} bytes", db.size_now());
}
