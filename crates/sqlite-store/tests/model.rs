//! Random commits, crashes, takeovers, branches, restores and merges, compared page by page with
//! a list of what each version should be.

mod common;

use bytes::Bytes;
use common::{S3, node};
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use sqlite_store::{At, Db, Error, PAGE, Snapshot, Store, StoreConfig, Version};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);

/// What a version is: its pages that were ever written, and its length.
#[derive(Clone, Default)]
struct Model {
    pages: BTreeMap<u32, Bytes>,
    count: u32,
}

impl Model {
    fn page(&self, p: u32) -> Bytes {
        self.pages.get(&p).cloned().unwrap_or_else(|| Bytes::from_static(&[0; PAGE]))
    }
}

async fn same(rng: &mut StdRng, snap: &Snapshot, model: &Model, all: bool) {
    assert_eq!(snap.pages(), model.count, "length of version {}", snap.version());
    let mut pages: Vec<u32> = (1..=model.count).collect();
    pages.shuffle(rng);
    if !all {
        pages.truncate(5);
    }
    while !pages.is_empty() {
        let some = pages.split_off(pages.len() - rng.gen_range(1..=pages.len().min(40)));
        for (p, image) in some.iter().zip(snap.read(&some).await.unwrap()) {
            assert!(image == model.page(*p), "page {p} of version {}", snap.version());
        }
    }
}

fn change(rng: &mut StdRng, old: &Bytes) -> Bytes {
    let mut image = old.to_vec();
    match rng.gen_range(0..10) {
        0 => rng.fill(&mut image[..]),
        1 => image.fill(0),
        _ => {
            for _ in 0..rng.gen_range(1..5) {
                let (at, len) = (rng.gen_range(0..PAGE - 200), rng.gen_range(1..200));
                rng.fill(&mut image[at..at + len]);
            }
        }
    }
    // Some look like the inner pages of a b-tree.
    if rng.gen_bool(0.5) {
        image[0] = [2, 5, 10, 13][rng.gen_range(0..4)];
    }
    image.into()
}

/// One random transaction. `None`: rolled back.
async fn transact(rng: &mut StdRng, db: &Db, model: &Model) -> Option<Model> {
    let mut w = db.write(None, SOON).await.unwrap();
    let mut next = model.clone();
    let size = match rng.gen_range(0..20) {
        0 => rng.gen_range(50..300),
        1..4 => rng.gen_range(5..40),
        _ => rng.gen_range(1..5),
    };
    // Longer, shorter or as long as it is.
    let count = match rng.gen_range(0..10) {
        0 => (model.count * rng.gen_range(3..10) / 10).max(1),
        1..5 => model.count + rng.gen_range(1..=size),
        _ => model.count.max(1),
    };
    let mut early = BTreeMap::new();
    for _ in 0..size {
        // Now and then past the new end: cut off again before the commit.
        let past = u32::from(rng.gen_bool(0.1));
        let p = rng.gen_range(1..=count + past);
        let image = change(rng, &next.page(p));
        next.pages.insert(p, image.clone());
        early.insert(p, image);
        if rng.gen_bool(0.2) {
            w.put(early.iter().map(|(p, i)| (*p, i.clone())).collect()).await.unwrap();
            early.clear();
            let p = *next.pages.keys().nth(rng.gen_range(0..next.pages.len())).unwrap();
            if !early.contains_key(&p) && p <= model.count {
                assert!(w.read(&[p]).await.unwrap()[0] == next.page(p), "its own page {p}");
            }
        }
    }
    if rng.gen_bool(0.1) {
        return None;
    }
    let pages = early.into_iter().filter(|(p, _)| *p <= count).collect();
    w.commit(pages, count).await.unwrap();
    next.pages.retain(|p, _| *p <= count);
    next.count = count;
    Some(next)
}

struct Line {
    db: Db,
    id: String,
    /// Every version from 0.
    versions: Vec<Model>,
    durable: Version,
    /// Where its own history begins.
    from: Version,
}

impl Line {
    fn newest(&self) -> &Model {
        self.versions.last().unwrap()
    }
}

async fn run(seed: u64, steps: usize) {
    println!("seed {seed}");
    let mut rng = StdRng::seed_from_u64(seed);
    let s3 = S3::new(Duration::ZERO);
    let bucket = format!("model-{seed}");
    let dir = tempfile::tempdir().unwrap();
    let mut nodes: Vec<Arc<Store>> = Vec::new();
    for n in 0..2 {
        let cfg = StoreConfig {
            // From nearly nothing to all of it.
            memory_bytes: [1 << 18, 4 << 20, 64 << 20][rng.gen_range(0..3)],
            disk: rng.gen_bool(0.7).then(|| (dir.path().join(n.to_string()), 8 << 20)),
            spill_bytes: 20 * PAGE,
            flush_bytes: rng.gen_range(10_000..300_000),
            flush_commits: rng.gen_range(2..40),
            // (Never so little that what is read of databases that were closed or taken over, up to 64 KB each, fills it.)
            unflushed_bytes: if rng.gen_bool(0.3) { 1 << 20 } else { 64 << 20 },
            merges: 1,
        };
        nodes.push(node(&s3, &bucket, cfg).await);
    }
    nodes[0].create("sqlite/0", DAY).await.unwrap();
    let db = nodes[0].open("sqlite/0").await.unwrap();
    let mut lines = vec![Line { db, id: "sqlite/0".into(), versions: vec![Model::default()], durable: 0, from: 0 }];
    let mut held: Vec<(Snapshot, Model)> = Vec::new();
    for step in 0..steps {
        let l = rng.gen_range(0..lines.len());
        let n = lines.len();
        let line = &mut lines[l];
        let last = line.versions.len() as Version - 1;
        match rng.gen_range(0..100) {
            0..60 => {
                if let Some(next) = transact(&mut rng, &line.db, line.newest()).await {
                    line.versions.push(next);
                    if rng.gen_bool(0.7) {
                        line.db.durable(last + 1).await.unwrap();
                        line.durable = last + 1;
                    }
                }
            }
            60..75 => {
                let snap = line.db.snapshot().unwrap();
                assert!(snap.version() >= line.durable);
                let model = line.versions[snap.version() as usize].clone();
                same(&mut rng, &snap, &model, false).await;
                held.push((snap, model));
                if held.len() > 6 {
                    let (snap, model) = held.swap_remove(rng.gen_range(0..6));
                    same(&mut rng, &snap, &model, true).await;
                }
            }
            75..85 => {
                line.db.close().await.unwrap();
                line.db = nodes.choose(&mut rng).unwrap().open(&line.id).await.unwrap();
                line.durable = last;
                assert_eq!(line.db.snapshot().unwrap().version(), last);
                same(&mut rng, &line.db.snapshot().unwrap(), &line.versions[last as usize], step % 3 == 0).await;
            }
            85..93 => {
                // Another node takes over; or this one crashed. What wasn't acknowledged may be gone.
                let taken = nodes.choose(&mut rng).unwrap().open(&line.id).await.unwrap();
                let old = std::mem::replace(&mut line.db, taken);
                // Whoever writes first has it: the old one may still have something on its way.
                loop {
                    let now = line.db.snapshot().unwrap().version();
                    assert!(now >= line.durable && now <= last, "{} <= {now} <= {last}", line.durable);
                    let model = line.versions[now as usize].clone();
                    same(&mut rng, &line.db.snapshot().unwrap(), &model, true).await;
                    let mut next = model;
                    next.pages.insert(1, Bytes::from(vec![step as u8; PAGE]));
                    next.count = next.count.max(1);
                    let first = async {
                        let done = line.db.write(None, SOON).await?.commit(vec![(1, next.page(1))], next.count).await?;
                        line.db.durable(done.version).await
                    };
                    match first.await {
                        Ok(()) => {
                            line.versions.truncate(now as usize + 1);
                            line.versions.push(next);
                            line.durable = now + 1;
                            break;
                        }
                        Err(Error::Fenced) => line.db = nodes.choose(&mut rng).unwrap().open(&line.id).await.unwrap(),
                        Err(e) => panic!("{e}"),
                    }
                }
                if rng.gen_bool(0.5) {
                    let mut w = match old.write(None, SOON).await {
                        Err(Error::Fenced | Error::Unknown) => None,
                        w => Some(w.unwrap()),
                    };
                    if let Some(w) = w.take() {
                        let done = w.commit(vec![(1, Bytes::from(vec![9; PAGE]))], 1).await;
                        let told = async { old.durable(done?.version).await }.await;
                        assert!(matches!(told, Err(Error::Fenced | Error::Unknown)), "{told:?}");
                    }
                    old.lost().await;
                }
                drop(old);
                same(&mut rng, &line.db.snapshot().unwrap(), line.newest(), true).await;
            }
            _ if n < 5 => {
                let (at, version) = if rng.gen_bool(0.5) { (At::Now, None) } else { (At::Lsn(rng.gen_range(line.from..=line.durable)), Some(())) };
                let id = format!("sqlite/{n}");
                let store = nodes.choose(&mut rng).unwrap();
                store.branch(&line.id, &id, at, DAY).await.unwrap();
                let db = store.open(&id).await.unwrap();
                let now = db.snapshot().unwrap();
                match (at, version) {
                    (At::Lsn(v), Some(())) => assert_eq!(now.version(), v),
                    _ => assert!(now.version() >= line.durable),
                }
                let versions = line.versions[..=now.version() as usize].to_vec();
                same(&mut rng, &now, versions.last().unwrap(), true).await;
                lines.push(Line { db, id, versions, durable: now.version(), from: now.version() });
            }
            _ => {}
        }
    }
    for (snap, model) in &held {
        same(&mut rng, snap, model, true).await;
    }
    drop(held);
    for line in &lines {
        line.db.close().await.unwrap();
    }
    // What no manifest names is gone, and any moment can still be gone back to.
    for _ in 0..3 {
        nodes[1].log().collect_garbage().await.unwrap();
    }
    for (l, line) in lines.iter().enumerate() {
        let newest = line.versions.len() as Version - 1;
        for (i, v) in [newest, rng.gen_range(line.from..=newest), rng.gen_range(line.from..=newest)].into_iter().enumerate() {
            let id = format!("sqlite/{l}-{i}");
            nodes[0].branch(&line.id, &id, At::Lsn(v), DAY).await.unwrap();
            let db = nodes[0].open(&id).await.unwrap();
            same(&mut rng, &db.snapshot().unwrap(), &line.versions[v as usize], true).await;
            db.close().await.unwrap();
        }
    }
}

/// `MODEL_SEED` runs one again, `MODEL_RUNS` more of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_version_is_what_was_committed() {
    let of = |name: &str| std::env::var(name).ok().map(|v| v.parse::<u64>().unwrap());
    if let Some(seed) = of("MODEL_SEED") {
        return run(seed, 400).await;
    }
    let first: u64 = rand::thread_rng().gen_range(0..1 << 40);
    let runs = (first..first + of("MODEL_RUNS").unwrap_or(16)).map(|seed| tokio::spawn(run(seed, 400)));
    for (i, r) in futures::future::join_all(runs).await.into_iter().enumerate() {
        if let Err(e) = r {
            panic!("MODEL_SEED={}: {e}", first + i as u64);
        }
    }
}
