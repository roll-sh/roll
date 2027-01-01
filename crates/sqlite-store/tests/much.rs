//! An open with much to replay, as of a branch of an earlier moment: it writes layers as it goes, and the manifest once at the end.

mod common;

use bytes::Bytes;
use common::{S3, node};
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use sqlite_store::{Db, PAGE, StoreConfig};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tenant_log::At;

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
/// Commits in memory before a layer is due.
const FLUSH: usize = 16 << 10;
/// As many times that much is kept in memory by an open.
const LEFT: usize = 6;
const BUCKET: &str = "much";
/// Pages of a transaction too large for memory.
const LARGE: u32 = 40;

fn cfg() -> StoreConfig {
    StoreConfig { flush_bytes: FLUSH, spill_bytes: LARGE as usize * PAGE, ..Default::default() }
}

/// The pages a database has after a commit, and its version.
#[derive(Clone, Default)]
struct Moment {
    version: u64,
    count: u32,
    pages: BTreeMap<u32, Bytes>,
}

fn noise(rng: &mut StdRng) -> Bytes {
    let mut b = vec![0; PAGE];
    rng.fill(&mut b[..]);
    b[0] = 13;
    b.into()
}

async fn commit(db: &Db, now: &mut Moment, pages: Vec<(u32, Bytes)>, count: u32) {
    let mut w = db.write(None, SOON).await.unwrap();
    w.put(pages.clone()).await.unwrap();
    now.version = w.commit(vec![], count).await.unwrap().version;
    db.durable(now.version).await.unwrap();
    now.pages.extend(pages);
    now.pages.retain(|p, _| *p <= count);
    now.count = count;
}

/// What `sqlite/a` goes through: new pages, a few bytes changed in old ones, pages cut off and grown over again; and every now and then,
/// over the same pages, a transaction too large for memory, which brings a layer of its own. `long`: what small ones wrote stays in the
/// log, as far back as it goes, and the node dies with it. Otherwise it's in layers soon, and states in the history name them.
async fn history(s3: &Arc<S3>, seed: u64, long: bool) -> Vec<Moment> {
    let store = node(s3, BUCKET, if long { StoreConfig { flush_bytes: 1 << 30, ..cfg() } } else { cfg() }).await;
    if long {
        // (A large one's layer is larger than this.)
        s3.stuck.lock().push(("sqlite/a/o/", 150 << 10));
    }
    store.create("sqlite/a", DAY).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    let mut rng = StdRng::seed_from_u64(seed);
    let (mut now, mut all) = (Moment::default(), Vec::new());
    for n in 0..160u32 {
        let mut count = now.count.max(8);
        let mut pages = BTreeMap::new();
        match n % 20 {
            // Two after one another, and the small ones between them.
            7 | 9 | 10 => {
                count = count.max(90);
                let from = rng.gen_range(1..20);
                pages.extend((from..from + LARGE).map(|p| (p, noise(&mut rng))));
            }
            15 => count = rng.gen_range(count / 2..count),
            _ => {
                count += rng.gen_range(0..6);
                for _ in 0..rng.gen_range(1..6) {
                    pages.insert(rng.gen_range(1..=count), noise(&mut rng));
                }
                for _ in 0..rng.gen_range(0..12) {
                    let p = rng.gen_range(1..=count);
                    if let Some(old) = now.pages.get(&p) {
                        let mut b = old.to_vec();
                        b[rng.gen_range(1..PAGE)] ^= 1;
                        pages.entry(p).or_insert(b.into());
                    }
                }
            }
        }
        commit(&db, &mut now, pages.into_iter().collect(), count).await;
        all.push(now.clone());
    }
    if long {
        drop((db, store));
        s3.stuck.lock().clear();
    } else {
        db.settled().await;
        db.close().await.unwrap();
    }
    all
}

async fn same(db: &Db, then: &Moment, at: &str) {
    let snap = db.snapshot().unwrap();
    assert_eq!((snap.version(), snap.pages()), (then.version, then.count), "{at}");
    let pages: Vec<u32> = (1..=then.count).collect();
    let zero = Bytes::from(vec![0; PAGE]);
    for (p, got) in pages.iter().zip(snap.read(&pages).await.unwrap()) {
        assert!(got == *then.pages.get(p).unwrap_or(&zero), "{at}: page {p}");
    }
}

/// The objects of a database's own.
async fn own(s3: &Arc<S3>, id: &str) -> Vec<String> {
    let mut keys: Vec<String> = Objects::over(s3.clone(), BUCKET).list(&format!("dblog/t/{id}/o/")).await.unwrap().into_iter().map(|o| o.0).collect();
    keys.sort();
    keys
}

/// What its manifest says the database is made of.
async fn state(s3: &Arc<S3>, id: &str) -> serde_json::Value {
    let raw = Objects::over(s3.clone(), BUCKET).get(&format!("dblog/t/{id}/manifest.json")).await.unwrap().unwrap();
    serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["state"].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_earlier_moment_has_its_pages_and_the_next_open_writes_nothing() {
    for seed in 0..3u64 {
        let s3 = S3::new(Duration::ZERO);
        let long = seed < 2;
        let all = history(&s3, seed, long).await;
        let store = node(&s3, BUCKET, cfg()).await;
        let mut most = 0;
        for i in (4..all.len()).step_by(if seed == 0 { 1 } else { 9 }) {
            let (id, at) = (format!("sqlite/b{i}"), format!("seed {seed}, commit {i}"));
            store.branch("sqlite/a", &id, At::Lsn(all[i].version), DAY).await.unwrap();
            let before = state(&s3, &id).await;
            let db = store.open(&id).await.unwrap();
            same(&db, &all[i], &at).await;
            let wrote = own(&s3, &id).await;
            most = most.max(wrote.len());
            let stored = state(&s3, &id).await;
            assert_eq!(stored == before, wrote.is_empty(), "{at}: the state is stored if anything was written");
            // The node is gone, and another one opens it.
            drop(db);
            let other = node(&s3, BUCKET, cfg()).await;
            let db = other.open(&id).await.unwrap();
            assert_eq!(own(&s3, &id).await, wrote, "{at}: nothing is left to write");
            same(&db, &all[i], &at).await;
            // And it goes on from there.
            let mut now = all[i].clone();
            let mut rng = StdRng::seed_from_u64(i as u64);
            for _ in 0..3 {
                let p = rng.gen_range(1..=now.count);
                let (pages, count) = (vec![(p, noise(&mut rng))], now.count);
                commit(&db, &mut now, pages, count).await;
            }
            db.settled().await;
            same(&db, &now, &at).await;
            db.close().await.unwrap();
        }
        assert!(!long || most >= 10, "seed {seed}: {most} layers at most");
    }
}

/// So much is in memory at once: a layer for every so many bytes of log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_log_is_never_all_in_memory() {
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, BUCKET, cfg()).await;
    store.create("sqlite/a", DAY).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    let (mut now, mut rng) = (Moment::default(), StdRng::seed_from_u64(1));
    for n in 0..200u32 {
        let pages = (1..=4).map(|i| (n * 4 + i, noise(&mut rng))).collect();
        commit(&db, &mut now, pages, n * 4 + 4).await;
    }
    db.close().await.unwrap();
    store.branch("sqlite/a", "sqlite/b", At::Lsn(now.version), DAY).await.unwrap();
    // From the first state on: every state since is in the way of that.
    store.branch("sqlite/a", "sqlite/c", At::Lsn(190), DAY).await.unwrap();
    let c = store.open("sqlite/c").await.unwrap();
    let (layers, log) = (own(&s3, "sqlite/c").await.len(), 190 * 4 * PAGE);
    assert!(layers >= log / ((LEFT + 1) * FLUSH) - 1 && layers <= log / (LEFT * FLUSH), "{layers} layers of {log} bytes");
    assert_eq!(c.snapshot().unwrap().version(), 190);
}

/// An open that ends anywhere on the way leaves the stored state as it was, and the next one has every page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_broken_off_changes_nothing() {
    let s3 = S3::new(Duration::ZERO);
    let all = history(&s3, 7, true).await;
    let then = &all[all.len() - 6];
    for fails in [false, true] {
        for after in 0..6 {
            let (id, at) = (format!("sqlite/b{after}{fails}"), format!("after {after} layers, refused {fails}"));
            let store = node(&s3, BUCKET, cfg()).await;
            store.branch("sqlite/a", &id, At::Lsn(then.version), DAY).await.unwrap();
            let before = state(&s3, &id).await;
            let own_key: &'static str = Box::leak(format!("{id}/o/").into_boxed_str());
            // What it writes next is refused, or not answered for as long as it's asked.
            s3.stuck.lock().push((own_key, u64::MAX));
            let open = tokio::spawn({
                let (store, id) = (store.clone(), id.clone());
                async move { store.open(&id).await }
            });
            for n in 0..after {
                // One more layer is let through.
                s3.stuck.lock().clear();
                while own(&s3, &id).await.len() <= n {
                    tokio::task::yield_now().await;
                }
                s3.stuck.lock().push((own_key, u64::MAX));
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!open.is_finished(), "{at}");
            if fails {
                *s3.away.lock() = Some(own_key);
                s3.stuck.lock().clear();
                assert!(tokio::time::timeout(SOON, open).await.unwrap().unwrap().is_err(), "{at}");
            } else {
                open.abort();
                assert!(open.await.is_err());
                s3.stuck.lock().clear();
            }
            assert_eq!(state(&s3, &id).await, before, "{at}: nothing is said of it");
            *s3.away.lock() = None;
            // The same node, and another one.
            let db = store.open(&id).await.unwrap();
            same(&db, then, &at).await;
            drop(db);
            let db = node(&s3, BUCKET, cfg()).await.open(&id).await.unwrap();
            same(&db, then, &at).await;
        }
    }
}

/// Whoever takes over from a node that died waits for no upload, though that one left as much as an open keeps in memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_writes_no_layer() {
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, BUCKET, cfg()).await;
    store.create("sqlite/a", DAY).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    s3.stuck.lock().push(("sqlite/a/o/", u64::MAX));
    let (mut now, mut rng) = (Moment::default(), StdRng::seed_from_u64(1));
    while (now.pages.len() + 3) * (PAGE + 80) < LEFT * FLUSH {
        let count = now.count + 3;
        let pages = (now.count + 1..=count).map(|p| (p, noise(&mut rng))).collect();
        commit(&db, &mut now, pages, count).await;
    }
    assert!(now.pages.len() * PAGE > (LEFT - 1) * FLUSH, "{} pages", now.pages.len());
    drop((db, store));
    // (Still stuck: an open that wrote would wait for it.)
    let open = async { node(&s3, BUCKET, cfg()).await.open("sqlite/a").await.unwrap() };
    let db = tokio::time::timeout(SOON, open).await.expect("it waits for no layer");
    same(&db, &now, "taken over").await;
    assert_eq!(own(&s3, "sqlite/a").await.len(), 0);
    s3.stuck.lock().clear();
    assert!(s3.puts.load(Relaxed) > 0);
}
