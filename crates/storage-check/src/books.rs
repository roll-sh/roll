//! Databases that check themselves: commit `n` writes `n` as the last one and into one of [`SLOTS`]
//! places. So whatever is found later says which commits it has, and whether it has them whole.

use crate::run::Run;
use anyhow::{Result, anyhow, bail, ensure};
use bytes::Bytes;
use futures::TryStreamExt;
use rand::RngCore;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig, State, Tenant};

const SLOTS: u64 = 200;
const DAY: Duration = Duration::from_secs(86_400);
pub const WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Product {
    /// `tenant-log` alone.
    Log,
    Sqlite,
    Kv,
}

impl Product {
    pub const ALL: [Product; 3] = [Product::Log, Product::Sqlite, Product::Kv];

    pub fn id(self, name: impl std::fmt::Display) -> String {
        match self {
            Product::Log => format!("log/{name}"),
            Product::Sqlite => format!("sqlite/{name}"),
            Product::Kv => format!("mysql/{name}"),
        }
    }

    pub fn of(id: &str) -> Product {
        match id.split('/').next() {
            Some("sqlite") => Product::Sqlite,
            Some("mysql") => Product::Kv,
            _ => Product::Log,
        }
    }
}

pub struct Node {
    pub log: Arc<Log>,
    pub lite: Arc<sqlite_store::Store>,
    pub kv: Arc<kv_store::Store>,
}

impl Node {
    /// `small`: tables and layers are written every few commits, not every few megabytes.
    pub async fn start(run: &Run, part: &str, node: &str, cfg: LogConfig, small: bool) -> Result<Node> {
        let log = run.log(part, node, cfg).await?;
        let (mut lite, mut kv) = (sqlite_store::StoreConfig::default(), kv_store::StoreOptions::default());
        if small {
            (lite.flush_commits, lite.flush_bytes) = (40, 200 << 10);
            (kv.memtable_bytes, kv.table_bytes, kv.inline_bytes) = (32 << 10, 64 << 10, 1 << 10);
        }
        Ok(Node { lite: sqlite_store::Store::start(log.clone(), lite)?, kv: kv_store::Store::new(log.clone(), kv)?, log })
    }

    pub async fn create(&self, id: &str) -> Result<()> {
        match Product::of(id) {
            Product::Log => self.log.create(id, State::default(), Duration::ZERO).await?,
            Product::Sqlite => self.lite.create(id, DAY).await?,
            Product::Kv => self.kv.create(id, DAY).await?,
        }
        Ok(())
    }

    /// The database, and its last commit. An error too if what is there isn't every commit up to that
    /// one, whole.
    pub async fn open(&self, id: &str) -> Result<(Book, u64)> {
        Ok(match Product::of(id) {
            Product::Log => {
                let mut o = self.log.open(id).await?;
                let mut last = 0;
                while let Some(f) = o.replay.try_next().await? {
                    ensure!(f.lsn == last + 1 && number(&f.payload) == f.lsn, "{id}: frame {} after {last} holds {}", f.lsn, number(&f.payload));
                    last = f.lsn;
                }
                (Book::Log(o.tenant), last)
            }
            Product::Sqlite => {
                let db = self.lite.open(id).await?;
                let s = db.snapshot()?;
                let mut last = 0;
                if s.pages() > 0 {
                    let all = s.read(&(1..=SLOTS as u32 + 1).collect::<Vec<_>>()).await?;
                    last = number(&all[0]);
                    whole(id, last, all[1..].iter().map(|p| number(p)))?;
                }
                drop(s);
                (Book::Sqlite(db), last)
            }
            Product::Kv => {
                let db = self.kv.open(id).await?;
                let tx = db.begin(kv_store::TxOptions::default())?;
                let last = tx.get(&key(SLOTS)).await?.map_or(0, |v| number(&v));
                let mut c = tx.scan(kv_store::Span::prefix(vec![1]).into(), kv_store::ScanOptions::default())?;
                let mut slots = vec![0; SLOTS as usize + 1];
                loop {
                    let b = c.next_batch().await?;
                    if b.is_empty() {
                        break;
                    }
                    b.iter().for_each(|(k, v)| slots[number(&k[1..]) as usize] = number(v));
                }
                drop(c);
                tx.rollback().await?;
                whole(id, last, slots[..SLOTS as usize].iter().copied())?;
                (Book::Kv(db), last)
            }
        })
    }
}

/// Every slot has the newest commit that wrote it.
fn whole(id: &str, last: u64, slots: impl Iterator<Item = u64>) -> Result<()> {
    for (i, n) in slots.enumerate() {
        let i = i as u64;
        let should = if last < i { 0 } else { last - (last - i) % SLOTS };
        ensure!(n == should, "{id}: its last commit is {last}, but place {i} has commit {n}, not {should}");
    }
    Ok(())
}

pub fn key(n: u64) -> Bytes {
    [&[1u8][..], &n.to_be_bytes()].concat().into()
}

fn number(b: &[u8]) -> u64 {
    b.get(..8).map_or(0, |b| u64::from_be_bytes(b.try_into().expect("eight")))
}

/// `n`, and noise up to `size` bytes.
pub fn value(n: u64, size: usize) -> Bytes {
    let mut b = vec![0; size];
    rand::thread_rng().fill_bytes(&mut b);
    b[..8].copy_from_slice(&n.to_be_bytes());
    b.into()
}

pub enum Book {
    Log(Tenant),
    Sqlite(sqlite_store::Db),
    Kv(kv_store::Db),
}

impl Book {
    /// Commit `n`, which follows the last one. Returns when it is stored.
    pub async fn write(&self, n: u64) -> Result<()> {
        match self {
            Book::Log(t) => {
                let lsn = t.append(&[&value(n, 200)])?;
                ensure!(lsn == n, "commit {n} got number {lsn}");
                t.durable(lsn).await?;
            }
            Book::Sqlite(db) => {
                let mut w = db.write(None, WAIT).await?;
                if n == 1 {
                    w.put((2..SLOTS as u32 + 2).map(|p| (p, value(0, sqlite_store::PAGE))).collect()).await?;
                }
                let mut page = w.read(&[(n % SLOTS) as u32 + 2]).await?.remove(0).to_vec();
                page[..8].copy_from_slice(&n.to_be_bytes());
                let v = w.commit(vec![(1, value(n, sqlite_store::PAGE)), ((n % SLOTS) as u32 + 2, page.into())], SLOTS as u32 + 1).await?.version;
                db.durable(v).await?;
            }
            Book::Kv(db) => {
                let tx = db.begin(kv_store::TxOptions::default())?;
                tx.load(key(n % SLOTS), Some(value(n, 300))).await?;
                tx.load(key(SLOTS), Some(value(n, 8))).await?;
                tx.commit().await?;
            }
        }
        Ok(())
    }

    pub async fn close(self) -> Result<()> {
        match self {
            Book::Log(t) => _ = t.close().await?,
            Book::Sqlite(db) => {
                db.settled().await;
                db.close().await?;
            }
            Book::Kv(db) => db.close().await?,
        }
        Ok(())
    }
}

/// Commit to `id` one after the other until `done` says so, telling `told` each that is stored. After an
/// error the database is opened again, and has to have what was told, and at most one commit more.
/// Returns the last one told, and how many errors there were.
pub async fn keep(node: &Node, id: &str, done: impl Fn(u64) -> bool, told: impl Fn(u64)) -> Result<(u64, u64)> {
    let (mut last, mut errors) = (None, 0);
    loop {
        let (book, there) = match node.open(id).await {
            Ok(o) => o,
            // Storage trouble; what is wrong with the data says so itself.
            Err(e) if errors < 200 && !e.to_string().contains(id) => {
                errors += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            Err(e) => return Err(e),
        };
        if let Some(last) = last && !(last..=last + 1).contains(&there) {
            bail!("{id}: commit {last} was the last one told, and {there} is there");
        }
        let mut n = there;
        loop {
            if done(n) {
                book.close().await?;
                return Ok((n, errors));
            }
            if let Err(e) = book.write(n + 1).await {
                errors += 1;
                if errors > 200 {
                    return Err(anyhow!("{id}: {errors} errors, the last: {e:#}"));
                }
                break;
            }
            n += 1;
            told(n);
        }
        last = Some(n);
    }
}

/// Commit until told otherwise, for so long.
pub fn for_long(d: Duration) -> impl Fn(u64) -> bool {
    let end = Instant::now() + d;
    move |_| Instant::now() >= end
}

pub fn counter() -> Arc<AtomicU64> {
    Arc::default()
}

pub fn count(c: &AtomicU64) -> u64 {
    c.load(SeqCst)
}
