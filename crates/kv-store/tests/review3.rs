//! Reproductions of a review's third look: each says what should hold.

mod common;
use common::*;
use kv_store::*;
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

const MS: Duration = Duration::from_millis(1);

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

fn noise(seed: u32, n: usize) -> bytes::Bytes {
    let mut x = u64::from(seed) + 1;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 56) as u8
        })
        .collect::<Vec<_>>()
        .into()
}

async fn load(db: &Db, from: u32) -> Result<Version> {
    let tx = begin(db);
    for n in from..from + 100 {
        tx.load(key(n), Some(noise(n, 100))).await?;
    }
    tx.commit().await
}

/// "One whose uploads hang holds up nobody else": three databases' tables aren't taken by storage,
/// the log and the fourth's are.
#[tokio::test(start_paused = true)]
async fn hung_uploads_hold_up_only_their_own_databases() {
    let bucket = Bucket::new(1, Faults::default());
    let options = StoreOptions { memtable_bytes: 1 << 20, memtables_bytes: 1200 << 10, ..Default::default() };
    let (_, store) = node(&bucket, options).await;
    let mut dbs = Vec::new();
    for id in ["mysql/stuck0", "mysql/stuck1", "mysql/stuck2", "mysql/well"] {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        // Past the first commits, which go into the manifest.
        for n in 0..5 {
            let tx = begin(&db);
            tx.load(key(n), Some("first".into())).await.unwrap();
            tx.commit().await.unwrap();
        }
        dbs.push(db);
    }
    let well = dbs.pop().unwrap();
    bucket.hold(Some("mysql/stuck"));
    for db in dbs {
        tokio::spawn(async move {
            // (Until it is refused, and then again.)
            for n in 0..u32::MAX {
                _ = load(&db, n * 100).await;
            }
        });
    }
    sleep(MS * 15_000).await;
    // Of three owners, each three quarters of their part: from there on a transaction waits before it begins.
    assert!(store.stats().unflushed_bytes > 1400 << 10, "{:?}", store.stats());
    for n in 0..20 {
        let r = timeout(MS * 60_000, load(&well, n * 100)).await;
        assert!(r.is_ok(), "commit {n} of the database whose uploads go through waits for a minute: {:?}", store.stats());
        r.unwrap().unwrap();
    }
}

/// Holds, and is what `/query`'s answers have to go by: whoever drops a commit half way (a time
/// limit, a lease that moves) doesn't undo it.
#[tokio::test]
async fn a_commit_that_is_given_up_is_stored_all_the_same() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    bucket.hold(Some("dblog/"));
    let tx = begin(&db);
    insert(&tx, 1, "there").await.unwrap();
    assert!(timeout(MS * 50, tx.commit()).await.is_err());
    bucket.hold(None);
    sleep(MS * 100).await;
    assert_eq!(begin(&db).get(&key(1)).await.unwrap(), Some("there".into()));
}

/// How long the real client waits for an S3 that takes the connection and never answers. Three
/// minutes: `--ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_hung_upload_ends() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            open.push(s);
        }
    });
    // SAFETY: nothing else in this process reads or writes the environment now.
    unsafe {
        std::env::set_var("AWS_ACCESS_KEY_ID", "test");
        std::env::set_var("AWS_SECRET_ACCESS_KEY", "test");
    }
    let config = pg_storage::StorageConfig::S3 { bucket: "b".into(), region: Some("us-east-1".into()), endpoint: Some(endpoint), prefix: None };
    let objects = pg_storage::Objects::new(&config).unwrap();
    let began = Instant::now();
    let (new, table) = tokio::join!(
        async { (objects.put_new("segment", "x".into()).await.is_err(), began.elapsed()) },
        async { (objects.put("table", "x".into()).await.is_err(), began.elapsed()) },
    );
    eprintln!("HUNG: put_new (the log, manifests) gave up: {new:?}; put (tables): {table:?}");
    assert!(new.0 && table.0);
}

/// SELECT … FOR SHARE SKIP LOCKED, backwards: it skips an insert that isn't committed, and that
/// commits while the scan reads. Who waited for the row has it alone, and the scan's lock lies over it.
#[tokio::test(start_paused = true)]
async fn a_skipped_row_isnt_locked_behind_its_owners_back() {
    let options = StoreOptions { cache_bytes: 0, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    for n in [10, 200] {
        let tx = begin(&db);
        insert(&tx, n, "there").await.unwrap();
        // So large that its table isn't in the manifest: reads take a request.
        tx.load([&[2u8][..], &n.to_be_bytes()].concat().into(), Some(noise(n, 30_000))).await.unwrap();
        tx.commit().await.unwrap();
        db.flush().await.unwrap();
    }
    db.close().await.unwrap();
    let mut both = Vec::new();
    // The writer commits so long after the scan began.
    for after in (30..1200).step_by(40) {
        let id = format!("mysql/at{after}");
        store_branch(&bucket, &id).await;
        let db = store.open(&id).await.unwrap();
        let (writer, alone, scans) = (begin(&db), begin(&db), begin(&db));
        insert(&writer, 95, "new").await.unwrap();
        let alone = tokio::spawn(async move {
            let row = alone.get_locked(&index(), &key(95), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
            (alone, row)
        });
        sleep(MS * 10).await;
        bucket.faults.lock().latency = MS * 100;
        let commits = tokio::spawn(async move {
            sleep(MS * after).await;
            writer.commit().await.unwrap();
        });
        let scan = LockScan { index: index(), range: KeyRange::new(key(0), key(150)), direction: Direction::Backward, mode: LockMode::Shared, on_locked: OnLocked::SkipLocked, semi_consistent: false };
        let mut c = scans.scan_locked(scan).unwrap();
        while c.next().await.unwrap().is_some() {}
        commits.await.unwrap();
        let (alone, row) = alone.await.unwrap();
        assert_eq!(row, Some("new".into()));
        // In a task: a debug build asserts.
        let r = tokio::spawn(async move { scans.get_locked(&index(), &key(95), LockMode::Shared, OnLocked::NoWait).await }).await;
        if !matches!(r, Ok(Err(Error::NoWait))) {
            both.push((after, format!("{:?}", r.map_err(|e| e.is_panic()))));
        }
        drop(alone);
        bucket.faults.lock().latency = Duration::ZERO;
    }
    assert!(both.is_empty(), "two have the row, one of them alone: {both:?}");
}

async fn store_branch(bucket: &std::sync::Arc<Bucket>, to: &str) {
    let (log, _) = node(bucket, StoreOptions::default()).await;
    log.branch("mysql/a", to, tenant_log::At::Now, DAY).await.unwrap();
}
