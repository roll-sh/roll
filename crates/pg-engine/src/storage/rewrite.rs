//! A table's rows written again by the statement that scans them (a bulk DELETE's scan,
//! `exec::dml::BulkDelete`), in place of the compaction its deletions force at commit: that
//! compaction reads every file the scan has just read (the table's rows, the versions an
//! earlier UPDATE left in L0, the deletions) to write the rows the statement keeps.
//!
//! The scan shows a `Rewrite` each batch of the store's rows it has read, with the places of
//! the rows it keeps (`Rewrite::keep_batch`). No row is copied and nothing is written while
//! the statement runs: a kept row is held as a few bytes (`Held`: the bytes of its key that
//! its batch's rows don't share, and where its value lies in a block of the files', which a
//! reference keeps in memory), up to a share of what the block cache may hold (`Store::hold_limit`: a
//! table that takes more is left to the compaction). The
//! transaction holds the rewrite (`Prepared`) and gives it to the store with its commit
//! (`Store::commit_rewriting`), which returns as any other. The store's background thread
//! then, where it would have compacted, writes the rows as the files a compaction would
//! (`Store::settle`, `Store::rewrite_writer`: L1's blocks and filter, compressed with LZ4;
//! the next compaction that takes the file writes them with zstd again; every row at
//! one version, the statement's snapshot) and puts them in the place of the files the scan
//! read and of the commit's deletions of those rows (`Store::install_rewrites`, where a
//! compaction would merge them: under `bg`, once every snapshot sees the commit). Until then
//! the commit reads as any other: the old files and its deletions. So the statement waits
//! for nothing and no thread works beside it; the compaction's writing was the background
//! thread's after the statement, and so is this, less the table read again.
//!
//! Why the swap reads the same. Let R be the table's row range, S the scan's snapshot, C
//! the commit. When the scan starts, every entry in R is in a file with nothing newer than
//! S (the base; else there is no rewrite), so every other source's entries in R are newer
//! than S, then and later. A base file holds nothing but the table's rows, or (in L0: a
//! commit's file, an UPDATE's rows with the catalog's and the estimates' records) is left
//! with its other entries alone: read without the rows where they are its last entries
//! (`Store::clipped`: a dead-entry set, nothing copied), else as a file of the others
//! (`Store::outside`). The scan returns each key's newest
//! version at S; the files hold those of the rows the statement left, at version S. A
//! reader at or past C (every reader, once the horizon is C) finds a key's newest version:
//! one newer than S in another source, as before; else the file's, the row the base held;
//! and nothing for a row the statement deleted, as its deletion at C said: no other source
//! holds a version of it (its row lock found it unchanged since S and was held to C; a row
//! locked any other way stops the rewrite), so the deletion goes with the base. Any step
//! not as described drops the files, and the store goes on as without them.
use super::batch::RowBatch;
use super::*;
use std::sync::atomic::AtomicU64;

/// Rewrites put in place and given up (at any point), for tests.
pub static INSTALLED: AtomicU64 = AtomicU64::new(0);
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// A store's own `INSTALLED` and `DROPPED` (`Store::rewrite_counts`): a test of one engine
/// reads its own, where the statics count every store of the process, the tests running
/// beside it too.
#[derive(Default)]
pub struct Counts {
    installed: AtomicU64,
    dropped: AtomicU64,
}

impl Counts {
    fn installed(&self) {
        INSTALLED.fetch_add(1, Ordering::Relaxed);
        self.installed.fetch_add(1, Ordering::Relaxed);
    }

    fn dropped(&self) {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// (Put in place, given up.)
    pub fn get(&self) -> (u64, u64) {
        (self.installed.load(Ordering::Relaxed), self.dropped.load(Ordering::Relaxed))
    }
}

/// The rows read before it is decided whether to write (kept in memory until then), and
/// between two looks at whether to go on.
const WINDOW: u64 = 1 << 14;

thread_local! {
    /// `with_limits`' (deletions, window) for rewrites started on this thread.
    static LIMITS: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// Why the last rewrite didn't start, stopped or was dropped (`note`).
static WHY: Mutex<String> = Mutex::new(String::new());

/// A rewrite didn't start, stopped or was dropped, and why: in the log at debug level, and
/// kept for `last_why`.
pub(crate) fn note(why: String) {
    debug!("{why}");
    *WHY.lock() = why;
}

/// Why the last rewrite didn't start, stopped or was dropped (tests' messages).
#[doc(hidden)]
pub fn last_why() -> String {
    WHY.lock().clone()
}

macro_rules! why {
    ($($t:tt)*) => {
        note(format!($($t)*))
    };
}

/// For tests: rewrites `f` starts on this thread take `min` deletions for the number that
/// makes a compaction due (`DELETIONS_MIN`) and look every `window` rows (`WINDOW`), so a
/// table of a few thousand rows is rewritten as a big one is.
#[doc(hidden)]
pub fn with_limits<T>(min: u64, window: u64, f: impl FnOnce() -> T) -> T {
    let _g = crate::scoped::set(&LIMITS, Some((min, window)), "storage::rewrite::LIMITS");
    f()
}

enum State {
    /// The first `window` rows: whether it is worth it isn't known yet.
    Sampling,
    /// The rows are kept for the files.
    Keeping,
    /// Given up: nothing more is taken.
    Off,
}

/// Rows counted, with a sum over their keys: of the same rows the same, in any order.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Marks {
    rows: u64,
    sum: u64,
}

impl Marks {
    #[inline]
    pub fn add(&mut self, key: &[u8]) {
        let mix = |h: u64, w: u64| (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
        let (words, rest) = key.as_chunks::<8>();
        let mut h = words.iter().fold(key.len() as u64, |h, w| mix(h, u64::from_le_bytes(*w)));
        if !rest.is_empty() {
            let mut w = [0; 8];
            w[..rest.len()].copy_from_slice(rest);
            h = mix(h, u64::from_le_bytes(w));
        }
        self.rows += 1;
        self.sum = self.sum.wrapping_add(mix(h, h >> 32));
    }
}

/// The rows of [start, end) a statement keeps, written as it reads them.
pub struct Rewrite {
    counts: Arc<Counts>,
    start: Vec<u8>,
    end: Vec<u8>,
    /// The files holding the range's entries when it started: id and dead-entry set; and
    /// those of them (in L0) that hold other entries too.
    base: Vec<(u64, Option<u64>)>,
    mixed: Vec<u64>,
    /// Their rows (the L1 files' live entries), and whether L0 holds values among them: the
    /// commit's compaction then writes the table again once its deletions are due
    /// (`deletions_due`, an eighth); with deletions alone it only marks them until they are
    /// over half (`Store::mark_dead`).
    rows: u64,
    values: bool,
    /// The deletions a deleted row makes: its own and its index entries' (`deletions_due`
    /// counts them all).
    per_row: u64,
    /// `DELETIONS_MIN` and `WINDOW` (`with_limits`).
    min: u64,
    window: u64,
    state: State,
    /// Rows kept and deleted so far, and as of the last look.
    kept: u64,
    gone: u64,
    seen: (u64, u64),
    /// The rows kept and deleted, and those their scan read (None: it isn't done).
    marks: Marks,
    read: Option<Marks>,
    /// The kept rows, the most memory they may hold (`hold`), and the count of kept rows
    /// at which `look` is due whatever was deleted.
    held: Held,
    hold: usize,
    look_at: u64,
    /// Every row's version in the files: the snapshot its scan reads at.
    version: [u8; 8],
}

/// How long a rewrite about to start waits for the store's background work (`Store::bg`).
const BG_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// A statement holds for its rewrite at most this share of what the block cache may hold
/// (`Store::hold_limit`), and at least `HOLD_MIN`.
const HOLD_SHARE: usize = 4;
const HOLD_MIN: usize = 16 << 20;

#[cfg(test)]
thread_local! {
    /// `with_hold`'s limit for rewrites started on this thread.
    static HOLD_HERE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Rewrites `f` starts on this thread hold `bytes` at most (tests).
#[cfg(test)]
fn with_hold<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    let _g = crate::scoped::set(&HOLD_HERE, Some(bytes), "storage::rewrite::HOLD_HERE");
    f()
}

/// The bytes of a chunk of `Held`'s rows.
const CHUNK: usize = 256 << 10;

/// A batch's rows in `Held` start with: how they are held (`TAILS`, `WHOLE`), the bytes of a
/// key past the ones all of them share, a key's length (2 bytes), the rows (4), the first of
/// the batch's buffers among `Held::bufs` (4) and how many they are (4).
const HEAD: usize = 16;
const TAILS: u8 = 0;
const WHOLE: u8 = 1;

/// A `TAILS` row's place: its buffer among the batch's (a byte), where in it (3 bytes) and
/// the value's length (2).
const PLACE: usize = 6;

/// The rows a statement keeps, as its scan read them, in key order, a batch of the store's
/// at a time (`add_rows`): the batch's buffers (the files' blocks its values lie in, kept by
/// a reference each: nothing is copied), the bytes its rows' keys share, once, and for each
/// row the rest of its key and its value's place (`TAILS`: 8 bytes a row where the batch has
/// 36, its whole key and the place in full). Rows that don't fit that (keys of several
/// lengths, or differing in more than their last 8 bytes; a value past 16 MB of its buffer
/// or of 64 kB; more than 254 buffers) are held with their whole keys (`WHOLE`).
#[derive(Default)]
struct Held {
    /// The batches' rows, in chunks of `CHUNK`: a batch is whole in one.
    chunks: Vec<Vec<u8>>,
    /// The batches' buffers, in the order met.
    bufs: Vec<Bytes>,
    /// The batch before's buffers (where they lie; ascending, `add_rows_cols`'): a block met
    /// again in the next batch is counted once in `bytes`. And the batch being added's (where,
    /// how long; kept: `add_rows_cols`).
    seen: Vec<usize>,
    met: Vec<(usize, usize)>,
    /// The tails and the places of the batch being added, and which of its buffers its kept
    /// rows' values lie in (`add_rows_cols`; kept: no allocation a batch).
    tails: Vec<u8>,
    places: Vec<u8>,
    used: Vec<bool>,
    /// The store writes column blocks: batches go `add_rows_cols`.
    cols: bool,
    /// The last row's key (empty: none yet).
    last: Vec<u8>,
    /// What it holds, about: the chunks and the buffers (blocks the cache may have let go).
    bytes: usize,
}

impl Held {
    /// Whether the rows `left` of `batch` come after the last one held and one after the other,
    /// by their whole keys; noted as held. (`add_rows` keeps of each what the batch's keys don't
    /// share, which takes them in order.)
    fn ascend(&mut self, batch: &RowBatch, left: &[u32]) -> bool {
        let mut last = &self.last[..];
        for &i in left {
            let key = batch.key(i as usize);
            if last >= key {
                return false;
            }
            last = key;
        }
        let Some(&z) = left.last() else { return true };
        self.last.clear();
        self.last.extend_from_slice(batch.key(z as usize));
        true
    }

    /// The chunk with room for `need` bytes more.
    fn chunk(&mut self, need: usize) -> &mut Vec<u8> {
        if self.chunks.last().is_none_or(|c| c.capacity() - c.len() < need) {
            let size = CHUNK.max(need);
            self.chunks.push(Vec::with_capacity(size));
            self.bytes += size;
        }
        self.chunks.last_mut().expect("a chunk")
    }

    fn head(c: &mut Vec<u8>, form: u8, tail: usize, klen: usize, rows: usize, base: usize, bufs: usize) {
        c.extend_from_slice(&[form, tail as u8]);
        c.extend_from_slice(&(klen as u16).to_le_bytes());
        c.extend_from_slice(&(rows as u32).to_le_bytes());
        c.extend_from_slice(&(base as u32).to_le_bytes());
        c.extend_from_slice(&(bufs as u32).to_le_bytes());
    }

    /// The rows `left` of `batch` (their indexes, ascending), a batch of the store's scan:
    /// its rows are in key order (`Scan::fill_batch`), so every key between two that share
    /// their first bytes shares them too.
    fn add_rows(&mut self, batch: &RowBatch, left: &[u32]) -> bool {
        let (Some(&first), Some(&last)) = (left.first(), left.last()) else { return true };
        let theirs = batch.bufs();
        let (base, nb) = (self.bufs.len(), theirs.len());
        for b in theirs {
            if !self.seen.contains(&(b.as_ptr() as usize)) {
                self.bytes += b.len();
            }
        }
        self.seen.clear();
        self.seen.extend(theirs.iter().map(|b| b.as_ptr() as usize));
        self.bufs.extend(theirs.iter().cloned());
        let (a, z) = (batch.key(first as usize), batch.key(last as usize));
        let klen = a.len();
        let share = sst::common_prefix(a, z);
        let tail = klen - share;
        let (mut tails, mut places) = (std::mem::take(&mut self.tails), std::mem::take(&mut self.places));
        let mut fits = klen >= 8 && tail <= 8 && klen <= u16::MAX as usize && nb < 255 && left.len() <= u32::MAX as usize;
        // (A value of the batch's own bytes, `OWN_BUF`: they are one more buffer, a copy.)
        let mut own = false;
        if fits {
            tails.clear();
            places.clear();
            tails.reserve(left.len() * tail + 8);
            places.reserve(left.len() * PLACE + 8);
            // (A key's last 8 bytes with its tail first: 8 bytes stored, `tail` of them kept.)
            let shift = ((8 - tail) * 8) as u32;
            for &i in left {
                let key = batch.key(i as usize);
                if key.len() != klen {
                    fits = false;
                    break;
                }
                // (`ascend` has asked for more.)
                if key[..share] != a[..share] {
                    return false;
                }
                let end = u64::from_be_bytes(key[klen - 8..].try_into().expect("8 bytes"));
                let n = tails.len();
                tails.extend_from_slice(&end.wrapping_shl(shift).to_be_bytes());
                tails.truncate(n + tail);
                let (buf, off, len) = batch.place(i as usize);
                fits &= off < (1 << 24) && len < (1 << 16);
                own |= buf == batch::OWN_BUF;
                let place = buf.min(nb as u32) as u64 | (off as u64) << 8 | (len as u64) << 32;
                let n = places.len();
                places.extend_from_slice(&place.to_le_bytes());
                places.truncate(n + PLACE);
            }
        }
        if !fits {
            own = left.iter().any(|&i| batch.place(i as usize).0 == batch::OWN_BUF);
        }
        if own {
            self.bufs.push(Bytes::copy_from_slice(batch.own()));
            self.bytes += batch.own().len();
        }
        let bufs = nb + own as usize;
        if fits {
            let c = self.chunk(HEAD + share + tails.len() + places.len());
            Self::head(c, TAILS, tail, klen, left.len(), base, bufs);
            c.extend_from_slice(&a[..share]);
            c.extend_from_slice(&tails);
            c.extend_from_slice(&places);
        } else {
            let need = HEAD + left.iter().map(|&i| 16 + batch.key(i as usize).len()).sum::<usize>();
            let c = self.chunk(need);
            Self::head(c, WHOLE, 0, 0, left.len(), base, bufs);
            for &i in left {
                let (buf, off, len) = batch.place(i as usize);
                Self::whole(c, batch.key(i as usize), buf.min(nb as u32), off, len);
            }
        }
        (self.tails, self.places) = (tails, places);
        true
    }

    /// `add_rows` where the store writes column blocks (format 5's own: format 4's as it was).
    /// A batch of column blocks' rows names an L0 file's block again after each of theirs, and
    /// carries the column blocks its rows were made from, which hold no value of the kept rows':
    /// only the buffers the kept rows' values lie in are held and counted, each once.
    #[inline(never)]
    fn add_rows_cols(&mut self, batch: &RowBatch, left: &[u32]) -> bool {
        let (Some(&first), Some(&last)) = (left.first(), left.last()) else { return true };
        let theirs = batch.bufs();
        let (base, nb) = (self.bufs.len(), theirs.len());
        let mut used = std::mem::take(&mut self.used);
        used.clear();
        used.resize(nb, false);
        let (a, z) = (batch.key(first as usize), batch.key(last as usize));
        let klen = a.len();
        let share = sst::common_prefix(a, z);
        let tail = klen - share;
        let (mut tails, mut places) = (std::mem::take(&mut self.tails), std::mem::take(&mut self.places));
        let mut fits = klen >= 8 && tail <= 8 && klen <= u16::MAX as usize && nb < 255 && left.len() <= u32::MAX as usize;
        // (A value of the batch's own bytes, `OWN_BUF`: they are one more buffer, a copy.)
        let mut own = false;
        if fits {
            tails.clear();
            places.clear();
            tails.reserve(left.len() * tail + 8);
            places.reserve(left.len() * PLACE + 8);
            // (A key's last 8 bytes with its tail first: 8 bytes stored, `tail` of them kept.)
            let shift = ((8 - tail) * 8) as u32;
            for &i in left {
                let key = batch.key(i as usize);
                if key.len() != klen {
                    fits = false;
                    break;
                }
                // (`ascend` has asked for more.)
                if key[..share] != a[..share] {
                    return false;
                }
                let end = u64::from_be_bytes(key[klen - 8..].try_into().expect("8 bytes"));
                let n = tails.len();
                tails.extend_from_slice(&end.wrapping_shl(shift).to_be_bytes());
                tails.truncate(n + tail);
                let (buf, off, len) = batch.place(i as usize);
                fits &= off < (1 << 24) && len < (1 << 16);
                own |= buf == batch::OWN_BUF;
                if let Some(u) = used.get_mut(buf as usize) {
                    *u = true;
                }
                let place = buf.min(nb as u32) as u64 | (off as u64) << 8 | (len as u64) << 32;
                let n = places.len();
                places.extend_from_slice(&place.to_le_bytes());
                places.truncate(n + PLACE);
            }
        }
        if !fits {
            used.fill(false);
            own = false;
            for &i in left {
                let buf = batch.place(i as usize).0;
                own |= buf == batch::OWN_BUF;
                if let Some(u) = used.get_mut(buf as usize) {
                    *u = true;
                }
            }
        }
        // (The buffers the kept rows' values lie in, each kept by a reference: a block counted
        // once, met again in the batch (a batch of column blocks' rows and an L0 file's names
        // the file's block again after each of theirs) or in the batch before. Not the others:
        // a column block a batch made its rows from holds no value of theirs. Their places
        // stay, empty.)
        let mut met = std::mem::take(&mut self.met);
        met.clear();
        met.extend(theirs.iter().zip(&used).filter(|x| *x.1).map(|(b, _)| (b.as_ptr() as usize, b.len())));
        met.sort_unstable();
        met.dedup_by_key(|m| m.0);
        for &(p, len) in &met {
            if self.seen.binary_search(&p).is_err() {
                self.bytes += len;
            }
        }
        self.seen.clear();
        self.seen.extend(met.iter().map(|m| m.0));
        self.met = met;
        self.bufs.extend(theirs.iter().zip(&used).map(|(b, &u)| if u { b.clone() } else { Bytes::new() }));
        if own {
            self.bufs.push(Bytes::copy_from_slice(batch.own()));
            self.bytes += batch.own().len();
        }
        let bufs = nb + own as usize;
        if fits {
            let c = self.chunk(HEAD + share + tails.len() + places.len());
            Self::head(c, TAILS, tail, klen, left.len(), base, bufs);
            c.extend_from_slice(&a[..share]);
            c.extend_from_slice(&tails);
            c.extend_from_slice(&places);
        } else {
            let need = HEAD + left.iter().map(|&i| 16 + batch.key(i as usize).len()).sum::<usize>();
            let c = self.chunk(need);
            Self::head(c, WHOLE, 0, 0, left.len(), base, bufs);
            for &i in left {
                let (buf, off, len) = batch.place(i as usize);
                Self::whole(c, batch.key(i as usize), buf.min(nb as u32), off, len);
            }
        }
        (self.tails, self.places, self.used) = (tails, places, used);
        true
    }

    /// A `WHOLE` row: its key's length and its key, its buffer among the batch's, the place
    /// in it and the value's length (4 bytes each).
    fn whole(c: &mut Vec<u8>, key: &[u8], buf: u32, off: u32, len: u32) {
        c.extend_from_slice(&(key.len() as u32).to_le_bytes());
        c.extend_from_slice(key);
        for v in [buf, off, len] {
            c.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// A row by itself: its key and a copy of its value.
    fn add_row(&mut self, key: &[u8], value: &[u8]) {
        let base = self.bufs.len();
        self.bufs.push(Bytes::copy_from_slice(value));
        self.bytes += value.len();
        let c = self.chunk(HEAD + 16 + key.len());
        Self::head(c, WHOLE, 0, 0, 1, base, 1);
        Self::whole(c, key, 0, 0, value.len() as u32);
    }
}

/// The files `write_rows` writes, and the key written last.
struct Out<'a> {
    store: &'a Store,
    start: &'a [u8],
    version: &'a [u8; 8],
    /// The last row's key as stored, at `version`; of it the key: `klen` bytes (none yet:
    /// `any`).
    stored: Vec<u8>,
    klen: usize,
    any: bool,
    w: Option<SstWriter>,
    outputs: Vec<SstMeta>,
}

impl Out<'_> {
    /// The next row: one of the range after the row before it (a file's keys ascend).
    fn row(&mut self, prefix: &[u8], tail: &[u8], value: &[u8]) -> Result<()> {
        let klen = prefix.len() + tail.len();
        let after = match self.any {
            // (Nothing sorts before `start`.)
            false => {
                let key = [prefix, tail].concat();
                sst::short_cmp(self.start, &key).is_le()
            }
            true => {
                let last = &self.stored[..self.klen];
                // (Most rows: the batch's shared bytes as the last one's, then a greater tail.)
                if last.len() == klen && last[..prefix.len()] == *prefix {
                    last[prefix.len()..] < *tail
                } else {
                    let key = [prefix, tail].concat();
                    sst::short_cmp(last, &key).is_lt()
                }
            }
        };
        if !after {
            return Err(internal("a rewrite's rows out of order"));
        }
        self.any = true;
        self.stored.clear();
        self.stored.extend_from_slice(prefix);
        self.stored.extend_from_slice(tail);
        self.stored.extend_from_slice(self.version);
        self.klen = klen;
        if self.w.is_none() {
            // (Its id is taken as a compaction's output takes one; the file is no part of the
            // store until the manifest names it, and goes at the next open if it never does.)
            self.w = Some(self.store.rewrite_writer(self.store.next_id.fetch_add(1, Ordering::Relaxed))?);
        }
        let f = self.w.as_mut().expect("a writer");
        f.add_row(&self.stored[..klen], self.version, value)?;
        if f.approx_size() >= self.store.opts.target_file_bytes {
            self.outputs.push(self.w.take().expect("a writer").finish()?);
        }
        Ok(())
    }

    /// Every row of `held`, its batches' buffers let go as they are written.
    fn rows(&mut self, held: &mut Held, end: &[u8]) -> Result<()> {
        let wrong = || internal("a rewrite's rows are not as they were held");
        let u32_at = |c: &[u8], at: usize| c.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        for c in std::mem::take(&mut held.chunks) {
            if self.store.closing.load(Ordering::Acquire) {
                return Err(internal("a rewrite stopped: the store is closing"));
            }
            let mut at = 0;
            while at < c.len() {
                let head = c.get(at..at + HEAD).ok_or_else(wrong)?;
                let (form, tail, klen) = (head[0], head[1] as usize, u16::from_le_bytes([head[2], head[3]]) as usize);
                let (rows, base, n) = (u32_at(head, 4).ok_or_else(wrong)?, u32_at(head, 8).ok_or_else(wrong)?, u32_at(head, 12).ok_or_else(wrong)?);
                at += HEAD;
                let bufs = held.bufs.get(base..base + n).ok_or_else(wrong)?;
                match form {
                    TAILS => {
                        let share = klen.checked_sub(tail).ok_or_else(wrong)?;
                        let prefix = c.get(at..at + share).ok_or_else(wrong)?;
                        at += share;
                        let tails = c.get(at..at + rows * tail).ok_or_else(wrong)?;
                        at += rows * tail;
                        let places = c.get(at..at + rows * PLACE).ok_or_else(wrong)?;
                        at += rows * PLACE;
                        for (j, p) in places.as_chunks::<PLACE>().0.iter().enumerate() {
                            let (off, len) = (u32::from_le_bytes([p[1], p[2], p[3], 0]) as usize, u16::from_le_bytes([p[4], p[5]]) as usize);
                            let value = bufs.get(p[0] as usize).and_then(|b| b.get(off..off + len)).ok_or_else(wrong)?;
                            self.row(prefix, &tails[j * tail..(j + 1) * tail], value)?;
                        }
                    }
                    WHOLE => {
                        for _ in 0..rows {
                            let klen = u32_at(&c, at).ok_or_else(wrong)?;
                            let key = c.get(at + 4..at + 4 + klen).ok_or_else(wrong)?;
                            at += 4 + klen;
                            let (buf, off, len) = (u32_at(&c, at).ok_or_else(wrong)?, u32_at(&c, at + 4).ok_or_else(wrong)?, u32_at(&c, at + 8).ok_or_else(wrong)?);
                            at += 12;
                            let value = bufs.get(buf).and_then(|b| b.get(off..off + len)).ok_or_else(wrong)?;
                            self.row(key, &[], value)?;
                        }
                    }
                    _ => return Err(wrong()),
                }
                held.bufs[base..base + n].fill(Bytes::new());
            }
            // (The chunk's last row, so every one before it, is the range's.)
            if self.any && !sst::short_cmp(&self.stored[..self.klen], end).is_lt() {
                return Err(internal("a rewrite's rows past its range"));
            }
        }
        match self.w.take() {
            Some(f) if f.entries() > 0 => self.outputs.push(f.finish()?),
            Some(f) => f.abandon(),
            None => {}
        }
        Ok(())
    }
}

/// A rewrite's rows into files of the store's (as a compaction's outputs: a new one past the
/// target size, each key once, so a file may end after any of them), each at `version`.
/// Each row is checked to be one of [start, end) after the row before it (a file's keys
/// ascend: the scan gives them so). The rows and the blocks they kept are let go as they
/// are written. An error (a full disk), or the store closing: nothing is left of the files.
fn write_rows(store: &Store, start: &[u8], end: &[u8], version: &[u8; 8], mut held: Held) -> Result<Vec<SstMeta>> {
    let mut out = Out { store, start, version, stored: Vec::new(), klen: 0, any: false, w: None, outputs: Vec::new() };
    match out.rows(&mut held, end) {
        Ok(()) => Ok(out.outputs),
        Err(e) => {
            if let Some(f) = out.w.take() {
                f.abandon();
            }
            remove_outputs(store, &mut out.outputs);
            Err(e)
        }
    }
}

impl Store {
    /// A rewrite of the rows in [start, end) (one table's) by a scan of all of them at
    /// snapshot `snap`, when a compaction could put its files in the place of the ones the
    /// scan reads: every entry in the range is in a file holding nothing else and nothing
    /// newer than `snap`, none in a memtable, no range deletion meets it, no snapshot older
    /// than `snap` is held, and no compaction runs or is due. Only tables
    /// with enough rows that deleting them makes a compaction due (`per_row`: the deletions
    /// a deleted row makes, its own and its index entries').
    pub fn rewrite_rows(&self, start: &[u8], end: &[u8], snap: u64, per_row: u64) -> Result<Option<Rewrite>> {
        if !self.opts.scan_rewrite || self.opts.format < 2 || self.closed.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut view = self.view();
        // (The L1 files first: a small table's statement asks no more.)
        let first = view.l1.partition_point(|s| user_key(&s.meta.last_key) < start);
        let last = view.l1.partition_point(|s| user_key(&s.meta.first_key) < end).max(first);
        let rows: u64 = view.l1[first..last].iter().map(|s| s.live_entries()).sum();
        let (min, window) = LIMITS.get().unwrap_or((DELETIONS_MIN, WINDOW));
        if rows * per_row < min {
            return Ok(None);
        }
        let no = |why: &str| -> Result<Option<Rewrite>> {
            why!("no rewrite of {} rows: {why}", rows);
            Ok(None)
        };
        // (A snapshot older than the scan's is held: most likely still when the commit's
        // compaction looks, and the files would be written for nothing, `rewrite_state`. So
        // they would when a compaction merges the base first: one running now, or due as
        // the files are, `maybe_compact`.)
        if self.gc_horizon() < snap {
            return no("an older snapshot is held");
        }
        // (A flush of the commit before, the background thread's, is over in a moment: waited
        // for, so a DELETE right after an UPDATE finds its file in place.)
        match self.bg.try_lock_for(BG_WAIT) {
            Some(_) => view = self.view(),
            None => return no("a compaction is running"),
        }
        if self.compaction_due(&view) {
            return no("a compaction is due");
        }
        let first = view.l1.partition_point(|s| user_key(&s.meta.last_key) < start);
        let last = view.l1.partition_point(|s| user_key(&s.meta.first_key) < end).max(first);
        let rows: u64 = view.l1[first..last].iter().map(|s| s.live_entries()).sum();
        let inside = |s: &SstReader| user_key(&s.meta.first_key) >= start && user_key(&s.meta.last_key) < end;
        let mut base = Vec::new();
        let mut mixed = Vec::new();
        let mut values = false;
        for s in &view.l1[first..last] {
            if !inside(s) || s.meta.max_ts > snap {
                return no("an L1 file holds other keys, or newer ones");
            }
            base.push((s.meta.id, s.meta.dv));
        }
        let frozen = view.imm.iter().filter_map(|x| match x {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        });
        for s in frozen.chain(&view.l0) {
            if !s.has_user_key_in(start, end)? {
                continue;
            }
            if s.meta.max_ts > snap {
                return no("a newer file in the range");
            }
            // (A commit's file with other entries: written again without the range's when
            // the rewrite goes in, `outside`. Not one mostly of something else.)
            if !inside(s) {
                if s.meta.dv.is_some() || s.meta.entries > 2 * rows {
                    return no("a file mostly of other keys");
                }
                mixed.push(s.meta.id);
            }
            values |= s.meta.deletes < s.meta.entries;
            base.push((s.meta.id, s.meta.dv));
        }
        if view.rdels.iter().any(|r| r.overlaps(start, end))
            || self.discard.ranges().iter().any(|(s, e)| s.as_slice() < end && (e.is_empty() || start < e.as_slice()))
            || view.memtables().any(|m| {
                m.map
                    .range::<super::Version, _>((Bound::Included(super::Version::of(&super::order::first(start))), Bound::Unbounded))
                    .next()
                    .is_some_and(|e| user_key(e.key()) < end)
            })
        {
            return no("a memtable's key or a range deletion in the range");
        }
        Ok(Some(Rewrite {
            counts: self.rewrite_counts.clone(),
            start: start.to_vec(),
            end: end.to_vec(),
            base,
            mixed,
            rows,
            values,
            per_row,
            min,
            window,
            state: State::Sampling,
            kept: 0,
            gone: 0,
            seen: (0, 0),
            marks: Marks::default(),
            read: None,
            held: Held { cols: self.opts.colblocks, ..Held::default() },
            hold: self.hold_limit(),
            look_at: window,
            version: (!snap).to_be_bytes(),
        }))
    }
}

impl Rewrite {
    /// Whether it still takes rows.
    pub fn on(&self) -> bool {
        !matches!(self.state, State::Off)
    }

    /// Given up (`why`): the rows it held are let go.
    pub fn stop(&mut self, why: &str) {
        if self.on() {
            self.counts.dropped();
            why!("rewrite stopped after {} rows kept, {} deleted: {why}", self.kept, self.gone);
        }
        self.state = State::Off;
        self.held = Held::default();
    }

    /// The rows `keys` the statement deleted (each locked unchanged since the snapshot).
    pub fn deleted_rows(&mut self, keys: &[&[u8]]) {
        if self.on() {
            keys.iter().for_each(|k| self.marks.add(k));
        }
        self.deleted(keys.len() as u64);
    }

    /// Its scan is done, and read these rows.
    pub fn read(&mut self, read: Marks) {
        self.read = Some(read);
    }

    /// `finish` of a statement whose scan gave its rows: where those kept and those deleted are
    /// the ones it read, each once.
    pub fn finish_read(mut self) -> Option<Prepared> {
        if self.on() && self.read != Some(self.marks) {
            self.stop("the rows kept and deleted aren't those read");
            return None;
        }
        self.finish()
    }

    /// `n` more rows the statement deleted (each locked unchanged since the snapshot).
    pub fn deleted(&mut self, n: u64) {
        self.gone += n;
        if self.kept + self.gone - self.seen.0 - self.seen.1 >= self.window && self.on() {
            self.full();
        }
    }

    /// The fraction of rows deleted from which the commit's compaction writes the table
    /// again: (numerator, denominator).
    fn due(&self) -> (u64, u64) {
        if self.values { (1, 8) } else { (1, 2) }
    }

    /// Whether the rows deleted so far make that compaction due whatever follows: the
    /// statement's deletions are then merged as soon as it commits, with or without the
    /// rewrite.
    pub fn sure(&self) -> bool {
        let (n, d) = self.due();
        self.gone * self.per_row >= self.min && self.gone * d >= self.rows * n + !self.values as u64
    }

    /// The rows a statement keeps of a batch of the store's its scan has read (`left`:
    /// their indexes in it, ascending; the scan's rows in key order, as stored): held, each
    /// as its key's last bytes and where its value lies (`Held`). No row is copied, nothing
    /// is written and nothing waited for.
    pub fn keep_batch(&mut self, batch: &RowBatch, left: &[u32]) {
        if !self.on() {
            return;
        }
        let held = self.held.ascend(batch, left)
            && match self.held.cols {
                true => self.held.add_rows_cols(batch, left),
                false => self.held.add_rows(batch, left),
            };
        if !held {
            return self.stop("rows out of the order of their keys");
        }
        left.iter().for_each(|&i| self.marks.add(batch.key(i as usize)));
        self.kept += left.len() as u64;
        self.full();
    }

    /// A row the statement keeps, given by itself: its key and stored bytes, in key order
    /// (the store's own callers and tests; a scan gives its batches, `keep_batch`). None: one
    /// that can't be given as stored; the rewrite stops.
    pub fn keep(&mut self, key: &[u8], value: Option<&[u8]>) {
        let (Some(value), true) = (value, self.on()) else {
            return self.keep_none(value.is_some());
        };
        if self.held.last.as_slice() >= key {
            return self.stop("rows out of the order of their keys");
        }
        self.held.last.clear();
        self.held.last.extend_from_slice(key);
        self.held.add_row(key, value);
        self.kept += 1;
        if self.kept >= self.look_at {
            self.full();
        }
    }

    #[cold]
    fn keep_none(&mut self, stored: bool) {
        if !stored {
            self.stop("a row not as stored, or a scan of a part");
        }
    }

    /// A batch came, or a look is due: looked at (`look`); and given up when the rows held
    /// are more than it may hold.
    fn full(&mut self) {
        if self.kept + self.gone - self.seen.0 - self.seen.1 >= self.window {
            self.look();
        }
        self.look_at = self.seen.0 + self.window;
        if self.held.bytes > self.hold && self.on() {
            self.stop("its rows are more than a statement holds");
        }
    }

    /// Once every `window` rows: the first time, whether to keep the rows at all (the rows
    /// deleted so far at the rate that makes the compaction due, and as many in all as it
    /// takes; and the table's rows, at the size of these, no more than it may hold); after
    /// that, whether to go on (the last rows deleted at half that rate, unless it is due
    /// already).
    fn look(&mut self) {
        let (kept, gone) = (self.kept - self.seen.0, self.gone - self.seen.1);
        self.seen = (self.kept, self.gone);
        let (n, d) = self.due();
        match self.state {
            State::Sampling => {
                let all = kept + gone;
                if gone * d < all * n || ((gone * self.per_row) as u128 * self.rows as u128) < (self.min as u128 * all as u128) {
                    return self.stop("too few rows deleted for the compaction");
                }
                if self.held.bytes as u128 * self.rows as u128 > self.hold as u128 * all as u128 {
                    let why = format!("the table's rows are more than a statement holds ({} bytes for {all} of {} rows, {} buffers; it holds {})", self.held.bytes, self.rows, self.held.bufs.len(), self.hold);
                    return self.stop(&why);
                }
                self.state = State::Keeping;
            }
            State::Keeping => {
                if !self.sure() && gone * d * 2 < (kept + gone) * n {
                    self.stop("the deletions ended before the compaction was due");
                }
            }
            State::Off => {}
        }
    }

    /// The scan is done: the rewrite for the transaction to keep, when it took rows to the
    /// end.
    pub fn finish(mut self) -> Option<Prepared> {
        if !matches!(self.state, State::Keeping) {
            self.stop("the scan ended before it kept its rows");
            return None;
        }
        self.full();
        if !self.on() {
            return None;
        }
        Some(Prepared {
            counts: self.counts.clone(),
            start: std::mem::take(&mut self.start),
            end: std::mem::take(&mut self.end),
            version: self.version,
            base: std::mem::take(&mut self.base),
            mixed: std::mem::take(&mut self.mixed),
            rows: Some(std::mem::take(&mut self.held)),
            deleted: self.gone,
        })
    }
}

/// The files made and not put in place are removed, while the store that made them is the
/// directory's (a closed store's ids may be another's by now; what it leaves, the next open
/// removes).
fn remove_outputs(store: &Store, outputs: &mut Vec<SstMeta>) {
    for m in outputs.drain(..) {
        if !store.closed.load(Ordering::Acquire) {
            let _ = durable::remove_file(&sst::sst_path(&store.dir, m.id));
        }
    }
}

/// A statement's rewrite, held by the transaction until it commits (dropped with it): the
/// rows its scan kept (None: taken, `Pending::new`).
pub struct Prepared {
    counts: Arc<Counts>,
    start: Vec<u8>,
    end: Vec<u8>,
    version: [u8; 8],
    base: Vec<(u64, Option<u64>)>,
    mixed: Vec<u64>,
    rows: Option<Held>,
    /// The rows the statement deleted: as many deletions its commit holds in the range.
    deleted: u64,
}

impl Prepared {
    /// The range its rows are in.
    pub fn range(&self) -> (&[u8], &[u8]) {
        (&self.start, &self.end)
    }

    /// The rows the statement deleted.
    pub fn deleted(&self) -> u64 {
        self.deleted
    }

    /// Whether its rows can be written as files (tests: written, and removed again).
    #[cfg(test)]
    fn written(mut self, store: &Store) -> bool {
        let rows = self.rows.take().unwrap_or_default();
        match write_rows(store, &self.start, &self.end, &self.version, rows) {
            Ok(mut files) => {
                remove_outputs(store, &mut files);
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        if self.rows.is_some() {
            self.counts.dropped();
            why!("rewrite dropped with its transaction");
        }
    }
}

/// A committed transaction's rewrite waiting to be put in place (`Store::install_rewrites`):
/// what its `Prepared` held, the commit's files of deletions in the range (its linked runs,
/// by their ids in the store) and its timestamp; its files once the rows are written
/// (`Store::settle`; `lost`: they could not be). The store's own (no reference back to it):
/// its files go when the store gives it up (`Store::give_up`), and with the next open when
/// the store is dropped holding it.
pub(super) struct Pending {
    start: Vec<u8>,
    end: Vec<u8>,
    version: [u8; 8],
    base: Vec<(u64, Option<u64>)>,
    mixed: Vec<u64>,
    rows: Held,
    outputs: Option<Vec<SstMeta>>,
    lost: bool,
    deletes: Vec<u64>,
    commit_ts: u64,
}

impl Pending {
    pub(super) fn new(mut p: Prepared, deletes: Vec<u64>, commit_ts: u64) -> Pending {
        // (Taken out of it: what is left counts no rewrite dropped.)
        Pending {
            start: std::mem::take(&mut p.start),
            end: std::mem::take(&mut p.end),
            version: p.version,
            base: std::mem::take(&mut p.base),
            mixed: std::mem::take(&mut p.mixed),
            rows: p.rows.take().unwrap_or_default(),
            outputs: None,
            lost: false,
            deletes,
            commit_ts,
        }
    }
}

/// What `Store::rewrite_state` finds of a waiting rewrite.
enum Ready {
    /// Its files go in now.
    Now,
    /// Not yet: the commit's deletions aren't in L0 yet.
    Later,
    /// Never: something changed under it.
    Never,
}

impl Store {
    /// Whether `maybe_compact` would compact `view`'s files (or nearly: a frozen source is
    /// an L0 file soon, and one more makes the trigger): a compaction is about to merge them.
    fn compaction_due(&self, view: &View) -> bool {
        let frozen = view.imm.iter().filter_map(|x| match x {
            Frozen::Sst(s) => Some(s.meta.size),
            Frozen::Mem(_) => None,
        });
        let n = view.l0.len() + view.imm.len();
        let bytes: u64 = view.l0.iter().map(|s| s.meta.size).chain(frozen).sum();
        n + 1 >= self.opts.l0_compaction_trigger
            || deletions_due(&view.l0, &view.l1)
            || (n > 0 && bytes <= self.small_bytes() && (!view.imm.is_empty() || self.small_merges(view)))
    }

    /// Whether `maybe_compact`'s merge of a small L0 takes L1 files small enough for it
    /// (`compact_within`'s bound; by the L0 files' range, where it asks each L1 file for a
    /// key of theirs): a small L0 file over a big table's stays where it is, and a rewrite
    /// may take it.
    fn small_merges(&self, view: &View) -> bool {
        let lo = view.l0.iter().map(|s| user_key(&s.meta.first_key)).min().unwrap_or_default();
        let hi = view.l0.iter().map(|s| user_key(&s.meta.last_key)).max().unwrap_or_default();
        let first = view.l1.partition_point(|s| user_key(&s.meta.last_key) < lo);
        let last = view.l1.partition_point(|s| user_key(&s.meta.first_key) <= hi).max(first);
        view.l1[first..last].iter().map(|s| s.meta.size).sum::<u64>() <= self.small_bytes()
    }

    /// Whether a rewrite waits (`maybe_compact` then compacts).
    pub(super) fn rewrites_wait(&self) -> bool {
        self.rewrites_any.load(Ordering::Acquire)
    }

    pub(super) fn add_rewrite(&self, p: Pending) {
        self.rewrites.lock().push(p);
        self.rewrites_any.store(true, Ordering::Release);
    }

    /// The memory a statement may hold for a rewrite: a share of what the block cache may
    /// hold (the batches keep blocks in memory the cache would let go).
    fn hold_limit(&self) -> usize {
        #[cfg(test)]
        if let Some(bytes) = HOLD_HERE.get() {
            return bytes;
        }
        (self.opts.cache.capacity_bytes() / HOLD_SHARE).max(HOLD_MIN)
    }

    /// No thread is writing a rewrite's files (tests: the files are as they will stay).
    #[doc(hidden)]
    pub fn rewrite_writers_gone(&self) {
        drop(self.rewriting.write());
    }

    /// The waiting rewrites dropped (the store closes).
    pub(super) fn drop_rewrites(&self) {
        let all = std::mem::take(&mut *self.rewrites.lock());
        self.rewrites_any.store(false, Ordering::Release);
        for p in all {
            self.give_up(p);
        }
    }

    /// A waiting rewrite that can't go in: its rows let go, its files removed.
    fn give_up(&self, mut p: Pending) {
        self.rewrite_counts.dropped();
        if let Some(mut files) = p.outputs.take() {
            remove_outputs(self, &mut files);
        }
    }

    /// `p`'s rows written as its files: the background thread's work, where it would have
    /// compacted (the compaction's writing was that thread's, after the statement, and so
    /// is this). The rows are let go as they are written. When they can't be written (a full
    /// disk, the store closing) the rewrite is lost (`lost`): the caller gives it up.
    fn settle(&self, p: &mut Pending) {
        if p.outputs.is_some() || p.lost {
            return;
        }
        // (A store closing waits for it: `Store::close`.)
        let _alive = self.rewriting.read();
        match write_rows(self, &p.start, &p.end, &p.version, std::mem::take(&mut p.rows)) {
            // (Written as the store closed: its close has dropped the others already.)
            Ok(mut files) if self.closing.load(Ordering::Acquire) => {
                remove_outputs(self, &mut files);
                p.lost = true;
            }
            Ok(files) => p.outputs = Some(files),
            Err(e) => {
                if !self.closing.load(Ordering::Acquire) {
                    warn!(dir = %self.dir.display(), error = %e, "a table's rewrite could not be written");
                }
                p.lost = true;
            }
        }
    }

    /// `settle` of every waiting rewrite that may still go in, under no lock
    /// (`maybe_compact`, before it takes `bg`: flushes go on meanwhile): a compaction that
    /// finds one unsettled writes it under `bg` (`install_rewrites`).
    pub(super) fn settle_rewrites(&self) {
        let mut waiting = std::mem::take(&mut *self.rewrites.lock());
        let view = self.view();
        for p in &mut waiting {
            if !matches!(self.rewrite_state(&view, p), Ready::Never) {
                self.settle(p);
            }
        }
        let mut w = self.rewrites.lock();
        waiting.append(&mut w);
        *w = waiting;
        // (A compaction that looked meanwhile found none waiting.)
        self.rewrites_any.store(!w.is_empty(), Ordering::Release);
    }

    /// Put each waiting rewrite's files in the place of its base files and its commit's
    /// deletions (under `bg`, before a compaction picks its inputs): once they are written
    /// (`settle`), when all of the old files are still the view's, the horizon
    /// is at its commit, and its files fit between L1's others.
    /// One that can't go in any more is dropped (the compaction then merges the files as
    /// it would have).
    pub(super) fn install_rewrites(&self) -> Result<()> {
        if !self.rewrites_wait() {
            return Ok(());
        }
        let waiting = std::mem::take(&mut *self.rewrites.lock());
        let mut later = Vec::new();
        let mut result = Ok(());
        for mut p in waiting {
            if result.is_err() {
                later.push(p);
                continue;
            }
            // (One that can't go in isn't written; one not written yet is written here,
            // under `bg`, as the compaction would have written the table, and looked at
            // again: its files must fit between L1's others.)
            let mut view = self.view();
            let mut state = self.rewrite_state(&view, &p);
            if matches!(state, Ready::Now) && p.outputs.is_none() {
                self.settle(&mut p);
                view = self.view();
                state = if p.lost { Ready::Never } else { self.rewrite_state(&view, &p) };
            }
            match state {
                Ready::Later => later.push(p),
                Ready::Never => self.give_up(p),
                Ready::Now => match self.install(&view, &mut p) {
                    Ok(()) => {
                        self.rewrite_counts.installed();
                    }
                    // (A full disk: what it made is gone again, `install`, and the compaction
                    // merges the old files when there is space.)
                    Err(e) => {
                        self.rewrite_counts.dropped();
                        result = Err(e);
                    }
                },
            }
        }
        let mut w = self.rewrites.lock();
        later.append(&mut w);
        *w = later;
        self.rewrites_any.store(!w.is_empty(), Ordering::Release);
        result
    }

    fn rewrite_state(&self, view: &View, pr: &Pending) -> Ready {
        let (start, end) = (pr.start.as_slice(), pr.end.as_slice());
        let has = |files: &[Arc<SstReader>], id: u64, dv: Option<u64>| files.iter().any(|s| s.meta.id == id && s.meta.dv == dv);
        if !pr.base.iter().all(|&(id, dv)| has(&view.l0, id, dv) || has(&view.l1, id, dv)) || !pr.mixed.iter().all(|&id| has(&view.l0, id, None)) {
            why!("rewrite not installed: a base file is gone");
            return Ready::Never;
        }
        for &d in &pr.deletes {
            if view.l0.iter().any(|s| s.meta.id == d) {
                continue;
            }
            let frozen = view.imm.iter().any(|x| matches!(x, Frozen::Sst(s) if s.meta.id == d));
            why!("rewrite not installed: a deletions' file is not in L0 (frozen: {frozen})");
            return if frozen { Ready::Later } else { Ready::Never };
        }
        if view.rdels.iter().any(|r| r.overlaps(start, end))
            || self.discard.ranges().iter().any(|(s, e)| s.as_slice() < end && (e.is_empty() || start < e.as_slice()))
        {
            why!("rewrite not installed: a range deletion");
            return Ready::Never;
        }
        // (A snapshot from before the commit reads the rows it deleted and the versions the
        // files leave out. Not waited for past `maybe_compact`'s wait: the compaction then
        // merges the base as it would have.)
        if self.gc_horizon() < pr.commit_ts {
            why!("rewrite not installed: a snapshot from before its commit is held");
            return Ready::Never;
        }
        // (L1's files don't overlap: its others in the range, a load's run past the base's
        // last row, lie apart from the new ones.)
        let gone = |s: &SstReader| pr.base.iter().any(|&(id, _)| id == s.meta.id);
        for m in pr.outputs.iter().flatten() {
            let (a, b) = (user_key(&m.first_key), user_key(&m.last_key));
            if view.l1.iter().any(|s| !gone(s) && user_key(&s.meta.last_key) >= a && user_key(&s.meta.first_key) <= b) {
                why!("rewrite not installed: another L1 file in its range");
                return Ready::Never;
            }
        }
        Ready::Now
    }

    /// File `x`'s entries outside [start, end), every version as it is, written as an L0
    /// file of their own (None: it has none): what is left of a commit's file once a
    /// rewrite's files hold its rows in the range. The range's entries aren't read (a seek
    /// past them).
    fn outside(&self, x: &Arc<SstReader>, start: &[u8], end: &[u8]) -> Result<Option<SstMeta>> {
        let mut merge = Merge::new(vec![Cursor::level_uncached(vec![x.clone()])], Vec::new());
        let mut w: Option<SstWriter> = None;
        let mut copy = |w: &mut Option<SstWriter>| -> Result<()> {
            while let Some(i) = merge.min()? {
                let (k, v) = merge.sources[i].head().expect("a head entry");
                let uk = user_key(k);
                if uk >= start && uk < end {
                    merge.seek(&super::order::first(end));
                    continue;
                }
                if w.is_none() {
                    // (As a commit's file is written: not compressed; a compaction takes it soon.)
                    *w = Some(self.l0_writer(self.next_id.fetch_add(1, Ordering::Relaxed), false)?);
                }
                w.as_mut().expect("a writer").add(k, v)?;
                merge.sources[i].advance();
            }
            Ok(())
        };
        match copy(&mut w) {
            Ok(()) => w.map(SstWriter::finish).transpose(),
            Err(e) => {
                if let Some(w) = w {
                    w.abandon();
                }
                Err(e)
            }
        }
    }

    /// File `x` (a commit's, in L0, without a dead-entry set) read without its entries in
    /// [start, end), when they are its last ones: those entries dead (a set of its own,
    /// written here, named by no manifest yet) and its last key the one before them, so that
    /// no reader of the range takes it for a source and nothing of it is copied. None: they
    /// aren't its last (`outside` copies the others), or its format holds no entry counts.
    fn clipped(&self, x: &Arc<SstReader>, start: &[u8], end: &[u8]) -> Result<Option<Arc<SstReader>>> {
        if x.legacy_order() || x.meta.dv.is_some() || user_key(&x.meta.last_key) >= end || user_key(&x.meta.first_key) >= start {
            return Ok(None);
        }
        let Ok(counts) = x.block_entries() else { return Ok(None) };
        // (`start` sorts before each of its versions: the first entry at or past it.)
        let b = x.user_block(start);
        if b >= x.block_count() || counts.len() != x.block_count() {
            return Ok(None);
        }
        let blk = x.raw_block(b)?;
        let mut pos = sst::BlockPos::default();
        blk.seek_user(start, &mut pos);
        let first = pos.index();
        let last_key = match (first, b) {
            (0, 0) => return Ok(None),
            (0, _) => x.block_last_key(b - 1).to_vec(),
            _ => {
                blk.at(first - 1, &mut pos);
                pos.key().to_vec()
            }
        };
        let mut dead = sst::DeadSet::default();
        for i in first..blk.len() {
            dead.add(b, i);
        }
        for (b, n) in counts.iter().enumerate().skip(b + 1) {
            for i in 0..*n as usize {
                dead.add(b, i);
            }
        }
        let path = sst::dead_path(&self.dir, x.meta.id, 1);
        fileio::sync(|| durable::replace(&path, &dead.encode(), true))?;
        let mut meta = x.meta.clone();
        (meta.dv, meta.dead, meta.last_key) = (Some(1), dead.count(), last_key);
        match SstReader::open(&self.dir, meta, self.opts.cache.clone()) {
            Ok(r) => Ok(Some(Arc::new(r))),
            Err(e) => {
                let _ = durable::remove_file(&path);
                Err(e)
            }
        }
    }

    /// `p`'s files in the place of its old ones, by one write of the manifest, the store's
    /// own changed once the file's has (as a flush's and a compaction's). Failing (a full
    /// disk) it leaves nothing: what it made and the rewrite's files are removed while the
    /// manifest before is the file's still for certain (`Unwritten::old`), and stay for the
    /// next open to decide otherwise. `p` holds no files after it either way.
    fn install(&self, view: &View, p: &mut Pending) -> Result<()> {
        let outputs = p.outputs.take().unwrap_or_default();
        let (start, end) = (p.start.as_slice(), p.end.as_slice());
        let open = |m: &SstMeta| SstReader::open(&self.dir, m.clone(), self.opts.cache.clone()).map(Arc::new);
        // (The base's files with other entries: read without the range's (`clipped`: the file
        // stays, under a reader of its own), else those in files of their own, in L0 as they
        // were. What is made before a failure here is no part of the store: removed.)
        let mut left: Vec<Arc<SstReader>> = Vec::new();
        let mut kept: Vec<Arc<SstReader>> = Vec::new();
        let mut carve = || -> Result<()> {
            for id in &p.mixed {
                let x = view.l0.iter().find(|s| s.meta.id == *id).ok_or_else(|| internal("a rewrite's base file is gone"))?;
                if let Some(r) = self.clipped(x, start, end)? {
                    kept.push(r);
                } else if let Some(m) = self.outside(x, start, end)? {
                    let r = open(&m);
                    if r.is_err() {
                        let _ = durable::remove_file(&sst::sst_path(&self.dir, m.id));
                    }
                    left.push(r?);
                }
            }
            Ok(())
        };
        let readers = carve().and_then(|()| outputs.iter().map(open).collect::<Result<Vec<_>>>());
        // (What it made that the manifest doesn't name, gone again: the files of other
        // entries, the sets of the readers `clipped` made (not the files they read), and the
        // rewrite's own files.)
        let undo = |left: &[Arc<SstReader>], kept: &[Arc<SstReader>]| {
            left.iter().for_each(|f| f.mark_obsolete());
            kept.iter().for_each(|f| f.mark_dead_obsolete());
            remove_outputs(self, &mut outputs.clone());
        };
        let readers = match readers {
            Ok(r) => r,
            Err(e) => {
                undo(&left, &kept);
                return Err(e);
            }
        };
        // (The files that go: the base's but those kept clipped, and the commit's deletions.)
        let stays = |id: u64| kept.iter().any(|f| f.meta.id == id);
        let old: std::collections::HashSet<u64> = p.base.iter().map(|b| b.0).chain(p.deletes.iter().copied()).filter(|&id| !stays(id)).collect();
        let mut l1: Vec<Arc<SstReader>> = view.l1.iter().filter(|s| !old.contains(&s.meta.id)).cloned().collect();
        l1.extend(readers);
        l1.sort_by(|a, b| user_key(&a.meta.first_key).cmp(user_key(&b.meta.first_key)));
        {
            let mut m = self.manifest.lock();
            let mut next = m.clone();
            next.l0.retain(|s| !old.contains(&s.id));
            for f in &kept {
                if let Some(s) = next.l0.iter_mut().find(|s| s.id == f.meta.id) {
                    *s = f.meta.clone();
                }
            }
            for f in &left {
                next.l0.insert(l0_place(&next.l0, &f.meta), f.meta.clone());
            }
            // (Only compaction changes L1, under `bg`: the view's is the manifest's.)
            next.l1 = l1.iter().map(|s| s.meta.clone()).collect();
            next.next_id = self.next_id.load(Ordering::Relaxed);
            if let Err(u) = write_manifest(self, &next) {
                // (In place after all, if not for certain to stay: then its files stay.)
                if u.old {
                    undo(&left, &kept);
                }
                return Err(u.error);
            }
            *m = next;
            let mut v = self.view.write();
            let clip = |s: &Arc<SstReader>| kept.iter().find(|f| f.meta.id == s.meta.id).unwrap_or(s).clone();
            let mut l0: Vec<_> = v.l0.iter().filter(|s| !old.contains(&s.meta.id)).map(clip).collect();
            for f in &left {
                let at = l0.partition_point(|x| x.meta.max_ts > f.meta.max_ts);
                l0.insert(at, f.clone());
            }
            *v = Arc::new(View {
                mem: v.mem.clone(),
                imm: v.imm.clone(),
                l0,
                l1,
                rdels: v.rdels.clone(),
            });
        }
        // (The manifest names the files: they are the store's now.)
        for s in view.l0.iter().chain(view.l1.iter()).filter(|s| old.contains(&s.meta.id)) {
            s.mark_obsolete();
        }
        let left: u64 = left.iter().map(|f| f.meta.size).sum();
        info!(dir = %self.dir.display(), files = outputs.len(), replaced = old.len(), clipped = kept.len(), left, "rewrite installed");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Table `t`'s row `i` (a table's rows share their first 8 bytes), and the table's range.
    fn key(t: u32, i: u32) -> Vec<u8> {
        let mut k = keys::index_prefix(t, 0);
        k.extend_from_slice(format!("{i:06}").as_bytes());
        k
    }

    fn range(t: u32) -> (Vec<u8>, Vec<u8>) {
        let p = keys::index_prefix(t, 0);
        (p.clone(), keys::prefix_end(&p))
    }

    /// (Small files: an L0 file of a few thousand rows isn't one of those `maybe_compact`
    /// merges at once, a 64th of a file's size.)
    fn opts() -> StoreOptions {
        StoreOptions { sync: false, background: false, target_file_bytes: 256 << 10, ..Default::default() }
    }

    /// (The tests read `INSTALLED` and `DROPPED`: one at a time.)
    static ONE: Mutex<()> = Mutex::new(());

    /// A statement's rewrite at the store: a table of 8,000 rows loaded as one L1 file (a
    /// load's run), every other row updated (an L0 file of values, with other tables' rows of
    /// the same commit: left in a file of their own), then a "DELETE" of every
    /// fourth row whose scan hands the rows it leaves to a `Rewrite` and whose commit links a
    /// run of deletions. Once the horizon is at the commit the file takes the place of the
    /// three; reads at the commit and after are the same before and after the swap (every key,
    /// by point read and by scan), a later commit's rows over them too (in the memtable, or
    /// `flushed`: in an L0 file), and after a reopen. A snapshot from before the commit still
    /// `held` when the compaction looks drops the rewrite, and the compaction merges as
    /// before; a file with newer keys in the range than the scan's snapshot (`foreign`)
    /// starts none. In a store writing column blocks (`cols`, storage format 5) the file is
    /// LZ4's blocks of rows too (its column encode left to the next compaction); once it is in
    /// place one compaction takes it with a file of zstd column blocks and a dictionary (table
    /// 11's, whose clean blocks it copies) and plain ones (tables 8 and 10: values that aren't
    /// rows), writes the table's rows as column blocks, and every row reads as before it, with
    /// no LZ4 block in any output.
    #[test]
    fn rewrite_takes_the_place_of_its_base() {
        let _one = ONE.lock();
        with_limits(1024, 2048, takes_the_place_of_its_base)
    }

    fn takes_the_place_of_its_base() {
        let n = 8_000u32;
        let (start, end) = range(9);
        let cases = [(false, false, false, false, false), (false, false, true, false, false), (true, false, false, false, false), (false, true, false, false, false), (false, false, false, true, false), (false, false, false, false, true)];
        for (held, foreign, flushed, last, cols) in cases {
            let what = format!("held {held}, foreign {foreign}, flushed {flushed}, last {last}, cols {cols}");
            let dir = tempfile::tempdir().unwrap();
            let opts = || StoreOptions { colblocks: cols, ..opts() };
            let mut s = Store::open(dir.path(), opts()).unwrap();
            // (A value: a table's row where the store writes column blocks.)
            let val = |v: String| -> Bytes {
                if !cols {
                    return Bytes::from(v);
                }
                let mut b = vec![row::ROW_HEADER];
                sst::put_varint(&mut b, 100);
                b.extend(row::encode_row(&[crate::types::Value::Text(v.into()), crate::types::Value::Int4(7)]));
                Bytes::from(b)
            };
            // (Other tables' rows before and after it, in files of their own; with `cols`,
            // table 11's rows after them: a file of column blocks with a dictionary.)
            let m = if cols { 30_000u32 } else { 0 };
            for t in [8, 10, 11] {
                let w = match t {
                    11 => (0..m).map(|i| (key(11, i), Some(val(format!("t11 {i} {}", "z".repeat(30)))))).collect(),
                    _ => vec![(key(t, 0), Some(Bytes::from_static(b"other")))],
                };
                if w.is_empty() {
                    continue;
                }
                s.commit(w, |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
                s.compact().unwrap();
            }
            if cols {
                let v = s.view();
                let t11 = v.l1.iter().find(|f| user_key(&f.meta.first_key).starts_with(&range(11).0)).expect("table 11's file");
                assert!(t11.meta.cols && t11.meta.dict, "{what}");
            }
            let spill = dir.path().join(SPILL_DIR);
            std::fs::create_dir_all(&spill).unwrap();
            let mut w = SstWriter::create_run(&spill, 1, true).unwrap();
            for i in 0..n {
                w.add(&mvcc_key(&key(9, i), 3), Some(&val(format!("row {i} {}", "x".repeat(20))))).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            let none = || std::iter::empty::<Result<(Vec<u8>, Option<Bytes>)>>();
            s.commit_sorted(0, &mut none(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
            assert!(s.view().l1.iter().any(|f| f.meta.entries == n as u64 && f.meta.commit_ts.is_some()), "{what}");
            // The UPDATE: every other row, in its commit's L0 file with two other tables' rows
            // (`last`: with one before them only, the table's the file's last entries).
            let mut w: Vec<_> = (0..n).step_by(2).map(|i| (key(9, i), Some(val(format!("new {i} {}", "y".repeat(20)))))).collect();
            w.push((key(8, 1), Some(Bytes::from_static(b"with the update"))));
            if !last {
                w.push((key(10, 1), None));
            }
            let snap = s.commit(w, |_| Ok(())).unwrap();
            s.flush_memtables().unwrap();
            assert!(s.view().l0.iter().any(|f| f.has_user_key_in(&start, &end).unwrap()), "{what}");
            if foreign {
                s.commit((0..3000u32).map(|i| (key(9, n + i), Some(Bytes::from_static(b"other")))).collect(), |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
                assert!(s.rewrite_rows(&start, &end, snap, 1).unwrap().is_none(), "{what}");
                continue;
            }
            let pin = s.pin(snap);
            let (dropped, installed) = (DROPPED.load(Ordering::Relaxed), INSTALLED.load(Ordering::Relaxed));
            let mut rw = s.rewrite_rows(&start, &end, snap, 1).unwrap().expect("a rewrite");
            // The scan: every row at the snapshot; every fourth goes, the others are kept.
            let mut deleted = Vec::new();
            for (at, r) in s.scan(&start, &end, snap).enumerate() {
                let (k, v) = r.unwrap();
                match at % 4 == 1 {
                    true => {
                        deleted.push(k);
                        if deleted.len() % 256 == 0 {
                            rw.deleted(256);
                        }
                    }
                    false => rw.keep(&k, Some(&v)),
                }
            }
            rw.deleted(deleted.len() as u64 % 256);
            assert!(rw.on(), "{what}");
            let prepared = rw.finish().expect("its files");
            assert_eq!(prepared.deleted(), n as u64 / 4, "{what}");
            // The commit: the deletions as a linked run.
            let mut w = SstWriter::create_run(&spill, 2, false).unwrap();
            for k in &deleted {
                w.add(&mvcc_key(k, 7), None).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            let ts = s.commit_rewriting(0, &mut none(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run], Some((prepared, vec![0]))).unwrap();
            assert!(s.rewrites_wait(), "{what}");
            // (Another commit after it: a row changed, one deleted, one new.)
            let w = vec![(key(9, 2), Some(val("later".into()))), (key(9, 4), None), (key(9, n + 5), Some(val("added".into())))];
            let later = s.commit(w, |_| Ok(())).unwrap();
            let read = |s: &Store, at: u64| -> Vec<(Vec<u8>, Bytes)> { s.scan(b"", &[0xff], at).map(|r| r.unwrap()).collect() };
            let points = |s: &Store, at: u64| -> Vec<Option<Bytes>> { (0..n + 8).map(|i| s.get(&key(9, i), at).unwrap()).collect() };
            let (old_rows, at_commit, at_later) = (read(&s, snap), read(&s, ts), read(&s, later));
            let (points_commit, points_later) = (points(&s, ts), points(&s, later));
            let others = 2 + m as usize;
            assert_eq!((old_rows.len(), at_commit.len(), at_later.len()), (n as usize + others + 1, n as usize * 3 / 4 + others + 1, n as usize * 3 / 4 + others + 1), "{what}");
            match flushed {
                true => s.flush_memtables().unwrap(),
                false => s.flush_all().unwrap(),
            }
            if held {
                // The old snapshot is still pinned: the rewrite goes, the compaction merges.
                s.maybe_compact().unwrap();
                assert_eq!((DROPPED.load(Ordering::Relaxed), INSTALLED.load(Ordering::Relaxed)), (dropped + 1, installed), "{what}");
                assert!(!s.rewrites_wait(), "{what}");
                assert_eq!(read(&s, snap), old_rows, "{what}");
                assert_eq!(read(&s, ts), at_commit, "{what}");
                assert_eq!(points(&s, ts), points_commit, "{what}");
                drop(pin);
            } else {
                drop(pin);
                let before: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
                {
                    let _g = s.bg.lock();
                    s.install_rewrites().unwrap();
                }
                assert_eq!((DROPPED.load(Ordering::Relaxed), INSTALLED.load(Ordering::Relaxed)), (dropped, installed + 1), "{what}");
                // One file of the rows left, every one at the snapshot's version; the files
                // around it as they were; L0 holds the later commit's file alone.
                let v = s.view();
                let table: Vec<_> = v.l1.iter().filter(|f| user_key(&f.meta.first_key).starts_with(&start)).collect();
                assert_eq!(table.len(), 1, "{what}");
                assert_eq!((table[0].meta.entries, table[0].meta.deletes, table[0].meta.max_ts), (n as u64 * 3 / 4, 0, snap), "{what}");
                assert_eq!(v.l1.iter().filter(|f| before.contains(&f.meta.id)).count(), 2 + cols as usize, "{what}");
                // (Its blocks LZ4's, every one: `Store::rewrite_writer`; with `cols` too, blocks
                // of rows, in a file without a dictionary: the table's first column encode is the
                // next compaction's.)
                let (lz4, blocks) = (table[0].lz4_blocks().unwrap(), table[0].block_count());
                assert!(blocks > 1 && lz4 == blocks, "{what}: {lz4} of {blocks} blocks LZ4's");
                let col_blocks = (0..blocks).filter(|&b| table[0].block(b).unwrap().is_cols()).count();
                assert!(!table[0].meta.cols && !table[0].meta.dict && col_blocks == 0, "{what}: {col_blocks} of {blocks} column blocks");
                assert_eq!(v.l0.iter().filter(|f| f.has_user_key_in(&start, &end).unwrap()).count(), flushed as usize, "{what}");
                // (What the UPDATE's commit wrote beside the rows: a file of its own; or,
                // where the rows were the file's last entries, the file itself read without
                // them, nothing copied.)
                match last {
                    false => assert!(v.l0.iter().any(|f| f.meta.entries == 2 && f.meta.max_ts == snap), "{what}"),
                    true => {
                        let f = v.l0.iter().find(|f| f.meta.max_ts == snap).expect("the update's file");
                        assert_eq!((f.meta.entries, f.live_entries(), f.block_count()), (n as u64 / 2 + 1, 1, 1), "{what}");
                        assert_eq!(user_key(&f.meta.last_key), key(8, 1), "{what}");
                    }
                }
                drop(v);
                assert_eq!(read(&s, ts), at_commit, "{what}");
                assert_eq!(points(&s, ts), points_commit, "{what}");
                if cols {
                    // (New rows in tables 8 and 11 (one between two of table 11's): one compaction
                    // takes the rewrite's file of LZ4 rows, which it writes as column blocks,
                    // table 11's of zstd column blocks with a dictionary,
                    // whose clean blocks it copies, and tables 8's and 10's plain files. Every
                    // row reads as before it, and no LZ4 block is copied into an output.)
                    let mut mid = key(11, m / 2);
                    mid.push(b'a');
                    let w = vec![(key(8, 2), Some(Bytes::from_static(b"other"))), (mid, Some(val("t11 new".into())))];
                    let at = s.commit(w, |_| Ok(())).unwrap();
                    s.flush_memtables().unwrap();
                    let (rows_at, points_at, copied) = (read(&s, at), points(&s, at), s.copied_blocks.load(Ordering::Relaxed));
                    s.compact().unwrap();
                    assert_eq!((read(&s, at), points(&s, at)), (rows_at, points_at), "{what}");
                    let v = s.view();
                    assert!(v.l0.is_empty(), "{what}");
                    assert_eq!(v.l1.iter().map(|f| f.lz4_blocks().unwrap()).sum::<usize>(), 0, "{what}");
                    assert!(s.copied_blocks.load(Ordering::Relaxed) > copied, "{what}");
                    let rows = |f: &&Arc<SstReader>| [9, 11].iter().any(|&t| user_key(&f.meta.first_key).starts_with(&range(t).0));
                    assert!(v.l1.iter().filter(rows).all(|f| f.meta.cols) && v.l1.iter().any(|f| f.meta.cols && f.meta.dict), "{what}");
                }
                // (The compaction of what L0 still holds: the commit's snapshot is no longer
                // read after it.)
                s.maybe_compact().unwrap();
            }
            assert_eq!(read(&s, later), at_later, "{what}");
            assert_eq!(points(&s, later), points_later, "{what}");
            // (No file but the manifest's: a dropped rewrite's is gone, the base's too.)
            let unnamed = |s: &Store| {
                let m = s.manifest.lock();
                let named: std::collections::HashSet<u64> = m.l0.iter().chain(m.l1.iter()).map(|m| m.id).collect();
                std::fs::read_dir(dir.path())
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .filter(|p| p.extension().is_some_and(|x| x == "sst" || x == "tmp"))
                    .filter(|p| !u64::from_str_radix(&p.file_stem().unwrap().to_string_lossy(), 16).is_ok_and(|id| named.contains(&id)))
                    .count()
            };
            assert_eq!(unnamed(&s), 0, "{what}");
            // A crash: the manifest's files and the WAL's commits.
            drop(s);
            s = Store::open(dir.path(), opts()).unwrap();
            assert_eq!(read(&s, later), at_later, "{what}");
            assert_eq!(points(&s, later), points_later, "{what}");
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            assert_eq!(read(&s, later), at_later, "{what}");
            // The compaction that took the rewritten file (the later commit's rows are in its
            // range) wrote its rows with zstd again: no LZ4 block is left in the store.
            let v = s.view();
            assert!(v.l0.is_empty(), "{what}");
            assert_eq!(v.l1.iter().map(|f| f.lz4_blocks().unwrap()).sum::<usize>(), 0, "{what}");
        }
    }

    /// Rows out of key order end a rewrite, in either form, within a batch and from one to the next.
    #[test]
    fn rows_out_of_key_order_end_a_rewrite() {
        let _one = ONE.lock();
        with_limits(4096, 2048, || {
            for cols in [false, true] {
                let (start, end) = range(9);
                let dir = tempfile::tempdir().unwrap();
                let s = Store::open(dir.path(), StoreOptions { colblocks: cols, ..opts() }).unwrap();
                let key = |i: u64| [keys::index_prefix(9, 0), i.to_be_bytes().to_vec()].concat();
                s.commit((0..20_000).map(|i| (key(i), Some(Bytes::from_static(b"row")))).collect(), |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
                s.compact().unwrap();
                for (what, batches, on) in [
                    ("in order", [[1, 2, 5, 9], [10, 11, 600, 70_000]], true),
                    ("another in the middle", [[1, 2, 256 + 5, 9], [10, 11, 12, 13]], false),
                    ("another at the end", [[1, 2, 5, 256 + 9], [10, 11, 12, 13]], false),
                    ("the next batch before this one", [[10, 11, 12, 13], [1, 2, 5, 9]], false),
                    ("a row twice", [[1, 2, 5, 9], [9, 10, 11, 12]], false),
                ] {
                    let mut rw = s.rewrite_rows(&start, &end, s.visible_ts(), 1).unwrap().expect("a rewrite");
                    for b in batches {
                        let mut batch = RowBatch::default();
                        b.iter().for_each(|&i| batch.push(&key(i), Bytes::from_static(b"row")));
                        rw.keep_batch(&batch, &[0, 1, 2, 3]);
                    }
                    assert_eq!(rw.on(), on, "{what}, cols {cols}");
                }
            }
        });
    }

    /// When a rewrite writes: only once the rows deleted so far make the commit's compaction
    /// write the table again (an eighth of a table with values in L0; over half of one
    /// without), and it stops when they no longer do (a DELETE of the first rows alone, too
    /// few for the compaction) or on a row it can't have as stored; a row out of order
    /// can't be written.
    #[test]
    fn rewrite_starts_and_stops() {
        let _one = ONE.lock();
        with_limits(4096, 2048, starts_and_stops)
    }

    fn starts_and_stops() {
        let (start, end) = range(9);
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), opts()).unwrap();
        let n = 20_000u32;
        s.commit((0..n).map(|i| (key(9, i), Some(Bytes::from_static(b"row")))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let files = || std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "sst" || x == "tmp")).count();
        let before = files();
        // (`gone`: the rows deleted; `bad`: a row handed out of order (true), or not as
        // stored. Whether it still takes rows at the end, and whether it made files.)
        let run = |gone: &dyn Fn(u32) -> bool, bad: Option<(u32, bool)>| -> (bool, bool) {
            let mut rw = s.rewrite_rows(&start, &end, s.visible_ts(), 1).unwrap().expect("a rewrite");
            for i in 0..n {
                match (gone(i), bad) {
                    (true, _) => rw.deleted(1),
                    (false, Some((at, true))) if at == i => rw.keep(&key(9, 0), Some(b"row")),
                    (false, Some((at, false))) if at == i => rw.keep(&key(9, i), None),
                    (false, _) => rw.keep(&key(9, i), Some(b"row")),
                }
            }
            let on = rw.on();
            let files = rw.finish().is_some_and(|p| p.written(&s));
            (on, files)
        };
        // No values in L0: only past half the rows.
        assert_eq!(run(&|i| i % 4 == 1, None), (false, false));
        assert_eq!(run(&|i| i % 3 != 1, None), (true, true));
        assert_eq!(files(), before, "a dropped rewrite's files are gone");
        // (More rows than it may hold: given up at the first look.)
        assert_eq!(with_hold(64 << 10, || run(&|i| i % 3 != 1, None)), (false, false));
        // Values in L0 over it: from an eighth.
        s.commit((0..n).step_by(5).map(|i| (key(9, i), Some(Bytes::from(format!("new {:032x}", i as u128 * 0x9E37_79B9_7F4A_7C15_F39C))))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        let before = files();
        assert_eq!(run(&|i| i % 10 == 1, None), (false, false));
        assert_eq!(run(&|i| i % 4 == 1, None), (true, true));
        // (The first rows alone, a tenth: it starts, and stops when they end.)
        assert_eq!(run(&|i| i < 2_000, None), (false, false));
        // (A quarter: the compaction is due whatever follows, and it goes on.)
        assert_eq!(run(&|i| i < 5_000, None), (true, true));
        // (A row out of order: given up there.)
        assert_eq!(run(&|i| i % 4 == 1, Some((16_000, true))), (false, false));
        assert_eq!(run(&|i| i % 4 == 1, Some((16_000, false))), (false, false));
        assert_eq!(files(), before);
        // (None under an older snapshot, of a table whose deletions can't make a compaction
        // due, or with the store's switch off.)
        assert!(s.rewrite_rows(&start, &end, s.visible_ts(), 1).unwrap().is_some());
        let pin = s.pin(s.visible_ts() - 1);
        assert!(s.rewrite_rows(&start, &end, s.visible_ts(), 1).unwrap().is_none());
        drop(pin);
        assert!(with_limits(DELETIONS_MIN, WINDOW, || s.rewrite_rows(&start, &end, s.visible_ts(), 1)).unwrap().is_none());
        drop(s);
        let s = Store::open(dir.path(), StoreOptions { scan_rewrite: false, ..opts() }).unwrap();
        assert!(s.rewrite_rows(&start, &end, s.visible_ts(), 1).unwrap().is_none());
        let (a, b) = range(8);
        assert!(s.rewrite_rows(&a, &b, s.visible_ts(), 1).unwrap().is_none());
    }
}
