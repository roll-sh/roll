//! A full branch whose own rows lie in the first deep level beside its parent's: what it deletes of them is merged upwards, as its parent's
//! tables stay where they are. Every row has to be right all the while, for snapshots, after closes and after crashes.
mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::collections::BTreeMap;
use std::time::Duration;

fn val(x: &mut u64) -> Bytes {
    let mut out = Vec::with_capacity(600);
    for _ in 0..75 { *x ^= *x << 13; *x ^= *x >> 7; *x ^= *x << 17; out.extend_from_slice(&x.to_le_bytes()); }
    out.into()
}
async fn put(db: &Db, want: &mut BTreeMap<u32, Bytes>, rows: Vec<(u32, Option<Bytes>)>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    for (n, v) in rows {
        tx.load(key(n), v.clone()).await.unwrap();
        match v { Some(v) => drop(want.insert(n, v)), None => drop(want.remove(&n)) }
    }
    tx.commit().await.unwrap();
}
async fn is(db: &Db, want: &BTreeMap<u32, Bytes>, when: &str) {
    let tx = db.begin(TxOptions::default()).unwrap();
    let there: BTreeMap<Bytes, Bytes> = all(&tx).await.into_iter().collect();
    let want: BTreeMap<Bytes, Bytes> = want.iter().map(|(n, v)| (key(*n), v.clone())).collect();
    let back: Vec<_> = there.keys().filter(|k| !want.contains_key(*k)).collect();
    let gone: Vec<_> = want.keys().filter(|k| !there.contains_key(*k)).collect();
    assert!(back.is_empty() && gone.is_empty() && there == want, "{when}: back {back:?}, gone {gone:?}");
}

async fn one(seed: u64) {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut r = move |n: u64| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 20) % n };
    let mut y = seed + 77;
    let o = || StoreOptions { table_bytes: 16 << 10, block_bytes: 2 << 10, inline_bytes: 0, freeing_after: Duration::from_millis(1), ..Default::default() };
    let mut bucket = Bucket::new(seed, Faults::default());
    let (log, mut store) = node(&bucket, o()).await;
    store.create("mysql/a", DAY).await.unwrap();
    let parent = store.open("mysql/a").await.unwrap();
    let mut want = BTreeMap::new();
    for part in 0..4 {
        put(&parent, &mut want, (0..500).filter(|n| n % 4 == part).map(|n| (n, Some(val(&mut y)))).collect()).await;
        parent.flush().await.unwrap();
    }
    merged(&parent).await.unwrap();
    let parents = want.clone();
    parent.close().await.unwrap();
    log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
    let mut db = store.open("mysql/b").await.unwrap();
    // Rows of its own, far up and among the parent's, in the first deep level.
    for part in 0..4 {
        put(&db, &mut want, (1000..1000 + 40 + seed as u32 % 60).filter(|n| n % 4 == part).map(|n| (n, Some(val(&mut y)))).collect()).await;
        db.flush().await.unwrap();
    }
    merged(&db).await.unwrap();
    for round in 0..14 {
        let open = (r(3) == 0).then(|| db.begin(TxOptions::default()).unwrap());
        if let Some(t) = &open { t.get(&key(0)).await.unwrap(); }
        let before = want.clone();
        db.may_grow(None);
        let at = 1000 + r(80) as u32;
        let mut rows: Vec<_> = (at..at + 5 + r(30) as u32).map(|n| (n, None)).collect();
        // With one of the parent's: then all between is in its way.
        rows.push((300 + r(200) as u32, if r(2) == 0 { None } else { Some(val(&mut y)) }));
        if r(3) == 0 { rows.extend((0..4).map(|i| (1100 + r(40) as u32 * 2 + i, Some(val(&mut y))))); }
        put(&db, &mut want, rows).await;
        db.may_grow(Some(0));
        db.has_refused();
        for _ in 0..1 + r(4) { tokio::time::sleep(Duration::from_millis(5)).await; is(&db, &want, &format!("seed {seed}, round {round}")).await; }
        if let Some(t) = open {
            for n in [300, 450, at, at + 3, 1000, 1101] { assert_eq!(t.get(&key(n)).await.unwrap(), before.get(&n).cloned(), "seed {seed}, round {round}: a snapshot, {n}"); }
            t.rollback().await.unwrap();
        }
        if r(4) == 0 {
            for _ in 0..r(4) { let n = 1000 + r(100) as u32; let v = val(&mut y); put(&db, &mut want, vec![(n, Some(v))]).await; db.flush().await.unwrap(); }
        }
        if r(4) == 0 {
            if r(2) == 0 { db.close().await.unwrap(); } else { bucket.die(); bucket = bucket.another(); store = node(&bucket, o()).await.1; }
            db = store.open("mysql/b").await.unwrap();
            is(&db, &want, &format!("seed {seed}, round {round}, opened again")).await;
        }
    }
    db.close().await.unwrap();
    let db = store.open("mysql/b").await.unwrap();
    is(&db, &want, &format!("seed {seed}, at the end")).await;
    let parent = store.open("mysql/a").await.unwrap();
    is(&parent, &parents, &format!("seed {seed}, the parent")).await;
}

/// `UP_SEEDS=from-to` runs others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_branch_merges_its_own_upwards() {
    let (from, to) = std::env::var("UP_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((0, 16));
    let mut failed = Vec::new();
    for some in (from..to).collect::<Vec<u64>>().chunks(8) {
        let runs: Vec<_> = some.iter().map(|seed| (*seed, tokio::spawn(one(*seed)))).collect();
        for (seed, r) in runs {
            if r.await.is_err() {
                failed.push(seed);
            }
        }
    }
    assert!(failed.is_empty(), "seeds {failed:?}");
}
