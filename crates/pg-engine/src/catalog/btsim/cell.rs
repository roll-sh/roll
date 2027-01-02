//! A leaf page's items, in memory or in a temporary file. Most of what a table's models take are its indexes' leaves, and a statement
//! needs a few of them: where memory is short (`exec::sizing::packed`), those not looked at for a while go into the database's file
//! one by one, and come back one by one as they are looked at (`Deref`), a read of some kilobytes each.
//!
//! - A leaf read back and only looked at keeps its place in the file: to let it go again writes nothing. One that changed is written
//!   whole, in its smallest form.
//! - A place given up is taken again by the next leaf that fits in it, before the file grows. So it holds at most as many places as
//!   there were leaves in it at once, each of a leaf's size: about what the leaves took in memory.
//! - Each is read back with its hash. One that can't be: the table's models are marked (`Damaged`), so that the next use of them lays
//!   them out from the rows, as after a crash, and the statement that needed the leaf fails (a panic, which the session turns into an
//!   error). It never sees another leaf than the one it asked for.
//! - The file is the process's own: made for nobody else to read, unlinked as soon as it is open, so that nothing is left of it
//!   whichever way the process ends.

use super::leaf::Leaf;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// Bytes of leaves read back (as they are in memory), and written (as they are in the file), in this process.
pub(crate) static READ: AtomicU64 = AtomicU64::new(0);
pub(crate) static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// Told which table's models can't be read back.
pub(crate) type Damaged = Box<dyn Fn(u32) + Send + Sync>;

/// Places in the file go by this many bytes.
const UNIT: u64 = 512;

pub(crate) struct LeafFile {
    file: std::fs::File,
    room: parking_lot::Mutex<Room>,
    /// When a write last failed.
    failed: parking_lot::Mutex<Option<std::time::Instant>>,
    damaged: Damaged,
}

/// The file's free places, by their units (none without one).
#[derive(Default)]
struct Room {
    end: u64,
    taken: u64,
    free: std::collections::BTreeMap<u32, Vec<u64>>,
}

impl std::fmt::Debug for LeafFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LeafFile")
    }
}

impl LeafFile {
    pub fn new(dir: &std::path::Path, damaged: Damaged) -> std::io::Result<LeafFile> {
        static NAME: AtomicU64 = AtomicU64::new(0);
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("leaves.{}.{}", std::process::id(), NAME.fetch_add(1, Relaxed)));
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
        std::fs::remove_file(&path)?;
        Ok(LeafFile { file, room: Default::default(), failed: Default::default(), damaged })
    }

    /// The disk has room again, as far as this knows.
    #[cfg(test)]
    pub fn try_again(&self) {
        *self.failed.lock() = None;
    }

    /// Whether a write failed a moment ago, the disk full: another leaf's would too, and there are thousands.
    pub fn no_room(&self) -> bool {
        self.failed.lock().is_some_and(|at| at.elapsed().as_secs() < 10)
    }

    /// What was written since goes to the disk now, not waited for: pages of a file that aren't on it yet are memory nobody else can
    /// have, and leaves are written where memory is short.
    pub fn flush(&self) {
        use std::os::fd::AsRawFd;
        // SAFETY: only starts writing pages of an open file.
        #[cfg(target_os = "linux")]
        unsafe {
            libc::sync_file_range(self.file.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE);
        }
    }

    /// A place of `units` or more, the smallest there is, else a new one: where, and how many.
    fn take(&self, units: u32) -> (u64, u32) {
        let mut r = self.room.lock();
        r.taken += 1;
        let fits = r.free.range_mut(units..).next().map(|(&n, places)| (n, places.pop().expect("a free place"), places.is_empty()));
        if let Some((n, at, last)) = fits {
            if last {
                r.free.remove(&n);
            }
            return (at, n);
        }
        let at = r.end;
        r.end += units as u64 * UNIT;
        (at, units)
    }

    fn give(&self, at: u64, units: u32) {
        let mut r = self.room.lock();
        r.taken -= 1;
        if r.taken == 0 {
            // (Nothing in it: the disk has it back.)
            *r = Room::default();
            let _ = self.file.set_len(0);
            return;
        }
        r.free.entry(units).or_default().push(at);
    }
}

/// Where a leaf is in the file.
#[derive(Debug)]
struct Place {
    file: Arc<LeafFile>,
    table: u32,
    at: u64,
    units: u32,
    /// Its bytes there, and what they are without compression.
    len: u32,
    raw: u32,
    hash: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.file.give(self.at, self.units);
    }
}

fn units(len: usize) -> u32 {
    (len as u64).div_ceil(UNIT) as u32
}

fn hash(b: &[u8]) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = crate::exec::fasthash::FastState::default().build_hasher();
    h.write(b);
    h.finish()
}

thread_local! {
    /// A leaf's bytes, and what they are compressed to.
    static BYTES: std::cell::RefCell<(Vec<u8>, Vec<u8>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

/// The one compressor (about a megabyte): whoever lets leaves go does so alone.
static COMPRESS: parking_lot::Mutex<Option<zstd::bulk::Compressor<'static>>> = parking_lot::Mutex::new(None);
/// Decompressors not in use, no more than sessions read leaves at once.
static DECOMPRESS: parking_lot::Mutex<Vec<zstd::bulk::Decompressor<'static>>> = parking_lot::Mutex::new(Vec::new());

/// `raw` compressed into `to`: how many bytes.
fn compress(raw: &[u8], to: &mut Vec<u8>) -> std::io::Result<usize> {
    let mut c = COMPRESS.lock();
    if c.is_none() {
        *c = Some(zstd::bulk::Compressor::new(1)?);
    }
    to.resize(zstd::zstd_safe::compress_bound(raw.len()), 0);
    c.as_mut().expect("just made").compress_to_buffer(raw, &mut to[..])
}

/// `b` decompressed, `len` bytes, into `raw`. False: it isn't that.
fn decompress(b: &[u8], len: usize, raw: &mut Vec<u8>) -> bool {
    let taken = DECOMPRESS.lock().pop();
    let Some(mut d) = taken.or_else(|| zstd::bulk::Decompressor::new().ok()) else { return false };
    raw.resize(len, 0);
    let n = d.decompress_to_buffer(b, &mut raw[..]);
    let mut free = DECOMPRESS.lock();
    if free.len() < 8 {
        free.push(d);
    }
    n.is_ok_and(|n| n == len)
}

impl Place {
    fn write(file: &Arc<LeafFile>, table: u32, leaf: &Leaf) -> std::io::Result<Place> {
        BYTES.with(|b| {
            let (raw, b) = &mut *b.borrow_mut();
            raw.clear();
            leaf.to_bytes(raw);
            // (Fewer bytes to write, and a check of their own on the way back.)
            let n = compress(raw, b)?;
            let b = &b[..n];
            #[cfg(test)]
            if tests::FULL.get() {
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            let (at, units) = file.take(units(n));
            // (Given back if the write fails.)
            let place = Place { file: file.clone(), table, at, units, len: n as u32, raw: raw.len() as u32, hash: hash(b) };
            file.file.write_all_at(b, at)?;
            WRITTEN.fetch_add(n as u64, Relaxed);
            Ok(place)
        })
    }

    fn read(&self) -> Option<Leaf> {
        BYTES.with(|b| {
            let (raw, b) = &mut *b.borrow_mut();
            b.resize(self.len as usize, 0);
            // (A read that fails is tried again: nothing else has it.)
            for _ in 0..3 {
                #[cfg(test)]
                if tests::UNREADABLE.get() {
                    continue;
                }
                if self.file.file.read_exact_at(b, self.at).is_ok() && hash(b) == self.hash {
                    if decompress(b, self.raw as usize, raw)
                        && let Some(l) = Leaf::from_bytes(raw)
                    {
                        READ.fetch_add(self.raw as u64, Relaxed);
                        return Some(l);
                    }
                }
            }
            tracing::error!(table = self.table, "an index page's layout can't be read back; the table's are laid out from its rows, as after a crash");
            (self.file.damaged)(self.table);
            None
        })
    }
}

pub(super) struct LeafCell {
    here: OnceLock<Leaf>,
    /// Where it is in the file, unchanged since.
    place: Option<Box<Place>>,
    /// Looked at since `cool` last passed.
    used: AtomicBool,
}

impl Default for LeafCell {
    fn default() -> LeafCell {
        Leaf::default().into()
    }
}

impl From<Leaf> for LeafCell {
    fn from(l: Leaf) -> LeafCell {
        LeafCell { here: OnceLock::from(l), place: None, used: AtomicBool::new(true) }
    }
}

impl Clone for LeafCell {
    fn clone(&self) -> LeafCell {
        self.look(&mut None).clone().into()
    }
}

impl std::fmt::Debug for LeafCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.look(&mut None).fmt(f)
    }
}

impl std::ops::Deref for LeafCell {
    type Target = Leaf;
    #[inline]
    fn deref(&self) -> &Leaf {
        if !self.used.load(Relaxed) {
            self.used.store(true, Relaxed);
        }
        match self.here.get() {
            Some(l) => l,
            None => self.fetch(),
        }
    }
}

impl std::ops::DerefMut for LeafCell {
    #[inline]
    fn deref_mut(&mut self) -> &mut Leaf {
        if self.here.get().is_none() {
            self.fetch();
        }
        // (It is about to change: what the file has is no longer it.)
        self.place = None;
        *self.used.get_mut() = true;
        self.here.get_mut().expect("a leaf that is here")
    }
}

impl LeafCell {
    #[cold]
    #[inline(never)]
    fn fetch(&self) -> &Leaf {
        self.here.get_or_init(|| match self.place.as_ref().expect("a leaf is here or in the file").read() {
            Some(l) => l,
            None => panic!("could not read an index page's layout from a temporary file"),
        })
    }

    /// The leaf for a pass over all of them: one that isn't here is read into `tmp`, and not kept. (An empty one if it can't be read:
    /// the table's models are marked then, and whoever keeps what it saw asks.)
    pub fn look<'a>(&'a self, tmp: &'a mut Option<Leaf>) -> &'a Leaf {
        match self.here.get() {
            Some(l) => l,
            None => tmp.insert(self.place.as_ref().and_then(|p| p.read()).unwrap_or_default()),
        }
    }

    /// The memory it takes.
    pub fn bytes_here(&self) -> usize {
        self.here.get().map_or(0, Leaf::bytes)
    }

    /// Whether it is here and nobody has looked at it since this was last asked.
    pub fn cool(&mut self) -> bool {
        self.here.get().is_some() && !std::mem::take(self.used.get_mut())
    }

    /// Into the file, if it isn't there: the memory that frees. (0: it isn't here, or the disk takes no more.)
    pub fn let_go(&mut self, file: &Arc<LeafFile>, table: u32) -> usize {
        let Some(l) = self.here.get_mut() else { return 0 };
        let n = l.bytes();
        if self.place.is_none() {
            if file.no_room() {
                return 0;
            }
            l.tidy();
            match Place::write(file, table, l) {
                Ok(p) => self.place = Some(Box::new(p)),
                Err(e) => {
                    *file.failed.lock() = Some(std::time::Instant::now());
                    tracing::debug!(error = %e, "an index page's layout stays in memory");
                    return 0;
                }
            }
        }
        self.here = OnceLock::new();
        n
    }
}

impl crate::catalog::pack::Pack for LeafCell {
    fn pack(&self, w: &mut crate::catalog::pack::Out) {
        crate::catalog::pack::Pack::pack(self.look(&mut None), w);
    }
    fn unpack(r: &mut crate::catalog::pack::In) -> std::io::Result<LeafCell> {
        Ok(Leaf::unpack(r)?.into())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::{Item, Key};
    use super::*;

    thread_local! {
        /// The disk is full, and what was written can't be read, for this thread's leaves.
        pub(crate) static FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(crate) static UNREADABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn leaf(odd: bool) -> Leaf {
        let item = |k: u32, n: u32| {
            let mut key = vec![3u8];
            key.extend_from_slice(&k.to_be_bytes());
            Item::posting(Key::build_in(&mut Vec::new(), 1, |_, out| (out.extend_from_slice(&key), 16).1), (0..n).map(|i| (k + i, 1)).collect::<Vec<_>>())
        };
        let mut l = Leaf::default();
        for k in 0..200 {
            l.push(&item(k, if odd && k % 7 == 0 { 3 } else { 1 }));
        }
        if odd {
            l.set_dead(5);
            l.insert(30, &item(30, 2));
        } else {
            l.plain();
        }
        l
    }

    #[test]
    fn leaves_go_and_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let hit = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let told = hit.clone();
        let file = Arc::new(LeafFile::new(dir.path(), Box::new(move |t| told.lock().push(t))).unwrap());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "the file has no name");
        let mut cells: Vec<LeafCell> = [true, false, true].map(|o| leaf(o).into()).into();
        // (What it holds, whichever form it is in.)
        let items = |l: &Leaf| format!("{:?} {}", l.iter().map(|it| it.to_item()).collect::<Vec<_>>(), l.live());
        let want: Vec<String> = cells.iter().map(|c| items(c)).collect();
        for c in &mut cells {
            assert!(!c.cool() && c.cool());
            assert!(c.let_go(&file, 9) > 1000 && c.bytes_here() == 0 && c.let_go(&file, 9) == 0);
        }
        let end = file.room.lock().end;
        // (Looked at in passing: not kept. Looked at: kept, and let go without a write.)
        assert_eq!(items(cells[0].look(&mut None)), want[0]);
        assert_eq!(cells[0].bytes_here(), 0);
        assert_eq!(cells[0].len(), 201);
        assert!(cells[0].bytes_here() > 0 && !cells[0].cool());
        let written = WRITTEN.load(Relaxed);
        cells[0].let_go(&file, 9);
        for (c, w) in cells.iter().zip(&want) {
            assert_eq!(&items(c), w);
        }
        // Changed: its place is free, and taken again.
        cells[0].set_dead(8);
        let w0 = items(&cells[0]);
        cells[0].let_go(&file, 9);
        assert!(WRITTEN.load(Relaxed) > written && file.room.lock().end == end, "the place is used again");
        assert_eq!(items(&cells[0]), w0);
        // A full disk: it stays.
        cells[1].set_dead(1);
        FULL.set(true);
        assert_eq!(cells[1].let_go(&file, 9), 0);
        FULL.set(false);
        assert!(cells[1].bytes_here() > 0);
        // (No other is tried for a while; one that is in the file goes all the same.)
        assert_eq!(cells[1].let_go(&file, 9), 0);
        assert!(cells[2].len() > 0 && cells[2].let_go(&file, 9) > 0);
        file.try_again();
        // What can't be read now is there when it can be.
        cells[2].let_go(&file, 9);
        UNREADABLE.set(true);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cells[2].len()));
        UNREADABLE.set(false);
        assert!(r.is_err() && *hit.lock() == [9]);
        assert_eq!(cells[2].len(), 201);
        // A place that is free is taken by what fits in it, before the file grows.
        let end = file.room.lock().end;
        let big = cells[2].place.take().unwrap();
        let (at, size) = (big.at, big.units);
        drop(big);
        let small = Place::write(&file, 9, &Leaf::default()).unwrap();
        assert!(small.units == 1 || (small.at, small.units) == (at, size));
        assert_eq!(file.room.lock().end, end);
        drop(small);
        drop(cells);
        assert_eq!((file.room.lock().taken, file.file.metadata().unwrap().len()), (0, 0), "nothing in it: no room taken");
    }

    /// Damaged in the file, or the file cut short: no leaf is made of it, and it is said whose it is.
    #[test]
    fn a_damaged_leaf_is_no_leaf() {
        for cut in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let hit = Arc::new(parking_lot::Mutex::new(Vec::new()));
            let told = hit.clone();
            let file = Arc::new(LeafFile::new(dir.path(), Box::new(move |t| told.lock().push(t))).unwrap());
            let mut c: LeafCell = leaf(true).into();
            assert!(c.let_go(&file, 7) > 0);
            match cut {
                false => file.file.write_all_at(&[0x55; 9], 200).unwrap(),
                true => file.file.set_len(200).unwrap(),
            }
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.len())).is_err());
            assert_eq!((c.look(&mut None).len(), &hit.lock()[..]), (0, &[7, 7][..]));
        }
    }
}
