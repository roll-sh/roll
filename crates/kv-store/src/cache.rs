//! What the node keeps of tables, for all its databases together: unpacked pieces in memory,
//! and pieces of objects on local disk.
//!
//! - **Memory**: a CLOCK a shard, bounded in bytes. A table's pieces go when the table does, so
//!   a closed database leaves nothing.
//! - **Disk**: files of 128 KiB of an object, named by the object, so that nothing about them is in
//!   memory: whether one is there is asked of the file system. Objects never change, so the
//!   files stay good over a restart. Over the budget the files unused longest go.

use crate::codec::{Large, Unpack};
use crate::table::{Block, Filter, Index, Place};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use hashbrown::HashMap;
use parking_lot::Mutex;
use pg_storage::Objects;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, SystemTime};
use tokio::sync::OnceCell;
use xxhash_rust::xxh3::xxh3_128;

#[derive(Clone)]
pub enum Piece {
    Index(Arc<Index>),
    Block(Arc<Block>),
    Filter(Arc<Filter>),
}

impl Piece {
    fn size(&self) -> usize {
        96 + match self {
            Piece::Index(i) => i.size(),
            Piece::Block(b) => b.size(),
            Piece::Filter(f) => f.size(),
        }
    }
}

/// (table, offset)
type Key = (u64, u64);

struct Slot {
    key: Key,
    piece: Piece,
    used: AtomicBool,
}

#[derive(Default)]
struct Shard {
    /// table → offset → slot
    at: HashMap<u64, HashMap<u64, usize>>,
    slots: Vec<Slot>,
    hand: usize,
    bytes: usize,
}

impl Shard {
    fn find(&self, (table, at): Key) -> Option<usize> {
        self.at.get(&table)?.get(&at).copied()
    }

    fn place(&mut self, (table, at): Key, i: usize) {
        self.at.entry(table).or_default().insert(at, i);
    }

    fn remove(&mut self, i: usize) {
        let gone = self.slots.swap_remove(i);
        self.bytes -= gone.piece.size();
        if let Some(t) = self.at.get_mut(&gone.key.0) {
            t.remove(&gone.key.1);
            if t.is_empty() {
                self.at.remove(&gone.key.0);
            }
        }
        if let Some(moved) = self.slots.get(i).map(|s| s.key) {
            self.place(moved, i);
        }
    }

    fn shrink_to(&mut self, bytes: usize) {
        while self.bytes > bytes && !self.slots.is_empty() {
            if self.hand >= self.slots.len() {
                self.hand = 0;
            }
            if self.slots[self.hand].used.swap(false, Relaxed) {
                self.hand += 1;
            } else {
                self.remove(self.hand);
            }
        }
    }
}

const SHARDS: usize = 16;
const CHUNK: u64 = 128 << 10;
type Flight = Arc<OnceCell<Piece>>;

/// Requests to object storage, and what the caches spared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub memory_bytes: usize,
    pub disk_bytes: u64,
    pub gets: u64,
    pub get_bytes: u64,
    pub disk_reads: u64,
}

pub struct Cache {
    objects: Objects,
    shards: Vec<parking_lot::RwLock<Shard>>,
    shard_bytes: usize,
    flights: Mutex<HashMap<Key, Flight>>,
    disk: Option<Arc<Disk>>,
    gets: AtomicU64,
    get_bytes: AtomicU64,
    disk_reads: AtomicU64,
    /// Bytes of files of transactions under way.
    pub spilled: AtomicU64,
    /// Where they are.
    spill_dir: Option<PathBuf>,
    /// How many deletions are in tables that were written or read here, by their objects, which never change.
    deletions: Mutex<HashMap<Box<str>, u64>>,
}

/// Of so many tables it's known: a few megabytes.
const COUNTED: usize = 16 << 10;

/// What the objects are called that are files of a transaction under way. (A key in object storage begins with `dblog/`.)
const LOCAL: &str = "local:";

impl Cache {
    pub fn deletions_of(&self, object: &str) -> Option<u64> {
        self.deletions.lock().get(object).copied()
    }

    pub fn has_deletions(&self, object: &str, n: u64) {
        let mut all = self.deletions.lock();
        if all.len() >= COUNTED {
            all.clear();
        }
        all.insert(object.into(), n);
    }

    pub fn new(objects: Objects, bytes: usize, disk: Option<(PathBuf, u64)>, spill_dir: Option<PathBuf>) -> Result<Arc<Self>> {
        let disk = match disk {
            Some((dir, budget)) => {
                std::fs::create_dir_all(&dir).with_context(|| format!("the disk cache at {}", dir.display()))?;
                let d = Arc::new(Disk { dir, budget, used: AtomicU64::new(0), tidying: AtomicBool::new(false), behind: AtomicUsize::new(0) });
                // What the last process left counts.
                d.tidy();
                Some(d)
            }
            None => None,
        };
        Ok(Arc::new(Self {
            objects,
            shards: (0..SHARDS).map(|_| Default::default()).collect(),
            shard_bytes: bytes / SHARDS,
            flights: Mutex::default(),
            disk,
            gets: AtomicU64::new(0),
            get_bytes: AtomicU64::new(0),
            disk_reads: AtomicU64::new(0),
            spilled: AtomicU64::new(0),
            spill_dir,
            deletions: Mutex::default(),
        }))
    }

    pub fn objects(&self) -> &Objects {
        &self.objects
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            memory_bytes: self.shards.iter().map(|s| s.read().bytes).sum(),
            disk_bytes: self.disk.as_ref().map_or(0, |d| d.used.load(Relaxed)),
            gets: self.gets.load(Relaxed),
            get_bytes: self.get_bytes.load(Relaxed),
            disk_reads: self.disk_reads.load(Relaxed),
        }
    }

    fn shard(&self, k: Key) -> &parking_lot::RwLock<Shard> {
        &self.shards[((k.0 ^ (k.1 >> 9)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 60) as usize % SHARDS]
    }

    pub fn get(&self, table: u64, at: u64) -> Option<Piece> {
        let s = self.shard((table, at)).read();
        let slot = &s.slots[s.find((table, at))?];
        slot.used.store(true, Relaxed);
        Some(slot.piece.clone())
    }

    pub fn put(&self, table: u64, at: u64, piece: Piece) {
        let size = piece.size();
        if size > self.shard_bytes {
            return;
        }
        let key = (table, at);
        let mut s = self.shard(key).write();
        if s.find(key).is_some() {
            return;
        }
        s.shrink_to(self.shard_bytes - size);
        let i = s.slots.len();
        s.slots.push(Slot { key, piece, used: AtomicBool::new(false) });
        s.place(key, i);
        s.bytes += size;
    }

    /// Drop what is kept of a table.
    pub fn forget(&self, table: u64) {
        for s in &self.shards {
            if !s.read().at.contains_key(&table) {
                continue;
            }
            let mut s = s.write();
            while let Some(i) = s.at.get(&table).and_then(|t| t.values().next().copied()) {
                s.remove(i);
            }
            if s.slots.is_empty() {
                *s = Shard::default();
            }
        }
    }

    /// Make a piece once, however many ask for it at the same time.
    pub async fn load(&self, table: u64, at: u64, keep: bool, make: impl Future<Output = Result<Piece>>) -> Result<Piece> {
        struct Leave<'a>(&'a Cache, Key, Flight);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                let mut f = self.0.flights.lock();
                // The map's, and this one: nobody else waits.
                if Arc::strong_count(&self.2) <= 2 {
                    f.remove(&self.1);
                }
            }
        }
        let key = (table, at);
        let cell = self.flights.lock().entry(key).or_default().clone();
        let flight = Leave(self, key, cell);
        let piece = flight.2.get_or_try_init(|| make).await?.clone();
        if keep {
            self.put(table, at, piece.clone());
        }
        Ok(piece)
    }

    /// Bytes of a table, from wherever they are nearest.
    pub async fn read(&self, place: &Place, range: Range<u64>) -> Result<Bytes> {
        match place {
            Place::Inline(b) => {
                if range.end > b.len() as u64 {
                    bail!("corrupt table: it is shorter than it says");
                }
                Ok(b.slice(range.start as usize..range.end as usize))
            }
            Place::File(p) => {
                let p = p.clone();
                tokio::task::spawn_blocking(move || read_file(&p, range)).await?
            }
            Place::Object(key, size) => self.read_object(key, *size, range).await,
        }
    }

    /// `range` of an object of `size` bytes.
    pub async fn read_object(&self, key: &str, size: u64, range: Range<u64>) -> Result<Bytes> {
        if range.is_empty() {
            return Ok(Bytes::new());
        }
        if range.end > size {
            bail!("corrupt table: {key} is shorter than it says");
        }
        let Some(disk) = &self.disk else { return self.fetch(key, range).await };
        let chunks = range.start / CHUNK..range.end.div_ceil(CHUNK);
        let (d, name, r) = (disk.clone(), Disk::name(key), range.clone());
        let found = tokio::task::spawn_blocking(move || chunks.map(|c| (c, d.read(&name, c, &part(c, &r)))).collect::<Vec<_>>()).await?;
        self.disk_reads.fetch_add(found.iter().filter(|f| f.1.is_some()).count() as u64, Relaxed);
        if let [(_, Some(b))] = &found[..] {
            return Ok(b.clone());
        }
        // One request for each run of chunks that aren't here.
        let mut runs: Vec<Range<u64>> = Vec::new();
        for (c, b) in &found {
            match runs.last_mut() {
                _ if b.is_some() => {}
                Some(r) if r.end == *c => r.end += 1,
                _ => runs.push(*c..c + 1),
            }
        }
        let got = futures::future::try_join_all(runs.iter().map(|r| self.fetch(key, r.start * CHUNK..(r.end * CHUNK).min(size)))).await?;
        for (r, bytes) in runs.iter().zip(&got) {
            let (name, first, all) = (Disk::name(key), r.start, bytes.clone());
            disk.write_behind(bytes.len(), move |d| {
                for (n, chunk) in all.chunks(CHUNK as usize).enumerate() {
                    d.write(&name, first + n as u64, chunk);
                }
            });
        }
        let mut out = Vec::with_capacity(if found.len() > 1 { (range.end - range.start) as usize } else { 0 });
        for (c, b) in found.iter() {
            let want = part(*c, &range);
            let piece = match b {
                Some(b) => b.clone(),
                None => {
                    let i = runs.iter().position(|r| r.contains(c)).expect("every chunk was read or fetched");
                    let at = (c - runs[i].start) * CHUNK;
                    got[i].slice((at + want.start) as usize..(at + want.end) as usize)
                }
            };
            if found.len() == 1 {
                return Ok(piece);
            }
            out.extend_from_slice(&piece);
        }
        Ok(out.into())
    }

    pub fn local_name(n: u64) -> String {
        format!("{LOCAL}{n}")
    }

    pub fn is_local(object: &str) -> bool {
        object.starts_with(LOCAL)
    }

    /// The `n`th file of a transaction.
    pub fn spill_file(&self, n: u64) -> Option<PathBuf> {
        Some(self.spill_dir.as_ref()?.join(format!("{n}.kvspill")))
    }

    /// A large value: kept on disk whole, unless it is very large.
    pub async fn read_large(&self, object: &str, range: Range<u64>) -> Result<Bytes> {
        if let Some(n) = object.strip_prefix(LOCAL) {
            let path = self.spill_file(n.parse()?).context("a transaction's file, and there is no directory for them")?;
            return tokio::task::spawn_blocking(move || read_file(&path, range).context("a transaction's large value")).await?;
        }
        let n = range.end - range.start;
        let Some(disk) = self.disk.as_ref().filter(|_| n <= 64 * CHUNK) else { return self.fetch(object, range).await };
        let name = Disk::name(&format!("{object}@{}", range.start));
        let (d, its) = (disk.clone(), name.clone());
        if let Some(b) = tokio::task::spawn_blocking(move || d.read(&its, 0, &(0..n))).await?
            && b.len() > 4
            && crc32c::crc32c(&b[..b.len() - 4]).to_le_bytes() == b[b.len() - 4..]
        {
            self.disk_reads.fetch_add(1, Relaxed);
            return Ok(b);
        }
        let b = self.fetch(object, range).await?;
        let copy = b.clone();
        disk.write_behind(b.len(), move |d| d.write(&name, 0, &copy));
        Ok(b)
    }

    /// A large value unpacked piece by piece: what is stored of it is never here as a whole.
    pub async fn unpack_large(&self, object: &str, range: Range<u64>, raw: usize) -> Result<Bytes> {
        let mut to = Unpack::new((range.end - range.start) as usize, raw)?;
        if let Some(n) = object.strip_prefix(LOCAL) {
            let path = self.spill_file(n.parse()?).context("a transaction's file, and there is no directory for them")?;
            let read = move || {
                use std::os::unix::fs::FileExt;
                let (f, mut b, mut at) = (std::fs::File::open(path)?, vec![0; CHUNK as usize], range.start);
                while at < range.end {
                    let n = CHUNK.min(range.end - at) as usize;
                    f.read_exact_at(&mut b[..n], at)?;
                    to.add(&b[..n])?;
                    at += n as u64;
                }
                to.finish()
            };
            return tokio::task::spawn_blocking(move || read().context("a transaction's large value")).await?;
        }
        let mut at = range.start;
        while at < range.end {
            let to_here = range.end.min(at + u64::from(Large::WHOLE));
            to.add(&self.fetch(object, at..to_here).await?)?;
            at = to_here;
        }
        to.finish()
    }

    async fn fetch(&self, key: &str, range: Range<u64>) -> Result<Bytes> {
        self.gets.fetch_add(1, Relaxed);
        let n = range.end - range.start;
        let b = self.objects.get_range(key, range).await?.with_context(|| format!("the object {key} is gone"))?;
        self.get_bytes.fetch_add(b.len() as u64, Relaxed);
        if b.len() as u64 != n {
            bail!("{key} answered {} bytes, not {n}", b.len());
        }
        Ok(b)
    }

    /// Local copies of an object may be damaged: read it from storage next time.
    pub async fn distrust(&self, key: &str, range: Range<u64>) {
        if let Some(d) = self.disk.clone() {
            let name = Disk::name(key);
            let _ = tokio::task::spawn_blocking(move || {
                for c in range.start / CHUNK..range.end.div_ceil(CHUNK) {
                    let _ = std::fs::remove_file(d.path(&name, c));
                }
            })
            .await;
        }
    }
}

/// What chunk `c` has of `range`, from the chunk's start.
fn part(c: u64, range: &Range<u64>) -> Range<u64> {
    let start = c * CHUNK;
    range.start.saturating_sub(start)..(range.end - start).min(CHUNK)
}

fn read_file(p: &Path, range: Range<u64>) -> Result<Bytes> {
    use std::os::unix::fs::FileExt;
    let mut b = vec![0; (range.end - range.start) as usize];
    std::fs::File::open(p)?.read_exact_at(&mut b, range.start)?;
    Ok(b.into())
}

struct Disk {
    dir: PathBuf,
    budget: u64,
    used: AtomicU64,
    tidying: AtomicBool,
    /// Bytes in memory for no other reason than that they aren't written yet.
    behind: AtomicUsize,
}

/// So many of those there may be, for all databases together. (Nothing else counts them.)
const BEHIND: usize = 16 << 20;

impl Disk {
    fn name(key: &str) -> String {
        format!("{:032x}", xxh3_128(key.as_bytes()))
    }

    fn path(&self, name: &str, chunk: u64) -> PathBuf {
        self.dir.join(&name[..2]).join(format!("{name}-{chunk}"))
    }

    fn read(&self, name: &str, chunk: u64, range: &Range<u64>) -> Option<Bytes> {
        let p = self.path(name, chunk);
        let b = read_file(&p, range.clone()).ok()?;
        // "Used" to the minute is enough.
        if let Ok(f) = std::fs::File::open(&p)
            && f.metadata().ok()?.modified().ok()?.elapsed().is_ok_and(|t| t > Duration::from_secs(60))
        {
            let _ = f.set_modified(SystemTime::now());
        }
        Some(b)
    }

    /// `write` what somebody read, `bytes` of it, behind their back. A disk that is slower than object storage doesn't get
    /// all: what finds too much before it isn't cached.
    fn write_behind(self: &Arc<Self>, bytes: usize, write: impl FnOnce(&Arc<Disk>) + Send + 'static) {
        struct Behind(Arc<Disk>, usize);
        impl Drop for Behind {
            fn drop(&mut self) {
                self.0.behind.fetch_sub(self.1, Relaxed);
            }
        }
        // (However small they are, they don't take all of the process's threads for this.)
        let bytes = bytes.max(CHUNK as usize);
        let before = self.behind.fetch_add(bytes, Relaxed);
        let its = Behind(self.clone(), bytes);
        // (One larger than that goes alone.)
        if before == 0 || before + bytes <= BEHIND {
            tokio::task::spawn_blocking(move || write(&its.0));
        }
    }

    fn write(self: &Arc<Self>, name: &str, chunk: u64, bytes: &[u8]) {
        static TMP: AtomicU64 = AtomicU64::new(0);
        let p = self.path(name, chunk);
        let tmp = self.dir.join(format!("tmp-{}-{}", std::process::id(), TMP.fetch_add(1, Relaxed)));
        let done = std::fs::create_dir_all(p.parent().expect("it has a directory"))
            .and_then(|()| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, &p));
        if let Err(e) = done {
            // A full or broken disk costs requests, not answers.
            tracing::debug!(error = %e, "the disk cache didn't take a piece");
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        if self.used.fetch_add(bytes.len() as u64, Relaxed) > self.budget && !self.tidying.swap(true, Relaxed) {
            self.tidy();
            self.tidying.store(false, Relaxed);
        }
    }

    /// Count what is there, and remove the files unused longest until a tenth is free.
    fn tidy(&self) {
        let mut files = Vec::new();
        for d in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if d.file_name().to_string_lossy().starts_with("tmp-") {
                let old = d.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(600)));
                if old {
                    let _ = std::fs::remove_file(d.path());
                }
                continue;
            }
            for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                if let Ok(m) = f.metadata() {
                    files.push((m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), f.path()));
                }
            }
        }
        let mut used: u64 = files.iter().map(|f| f.1).sum();
        if used > self.budget {
            files.sort();
            for (_, n, p) in files {
                if used <= self.budget / 10 * 9 {
                    break;
                }
                if std::fs::remove_file(p).is_ok() {
                    used -= n;
                }
            }
        }
        self.used.store(used, Relaxed);
    }
}
