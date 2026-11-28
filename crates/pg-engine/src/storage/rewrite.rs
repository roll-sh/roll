//! A table's rows written again by the statement that scans them (a bulk DELETE's scan,
//! `exec::dml::BulkDelete`), in place of the compaction its deletions force at commit: that
//! compaction reads every file the scan has just read (the table's rows, the versions an
//! earlier UPDATE left in L0, the deletions) to write the rows the statement keeps.
//!
//! The scan hands each row it keeps, as stored, to a `Rewrite`, which writes them as the
//! files a compaction would (`Store::sst_writer`: L1's blocks, dictionary and filter), every
//! row at one version, the statement's snapshot. The transaction holds the files
//! (`Prepared`) and gives them to the store with its commit (`Store::commit_sorted`), which
//! puts them in the place of the files the scan read and of the commit's deletions of those
//! rows (`Store::install_rewrites`, where a compaction would merge them: under `bg`, once
//! every snapshot sees the commit).
//!
//! Why the swap reads the same. Let R be the table's row range, S the scan's snapshot, C
//! the commit. When the scan starts, every entry in R is in a file with nothing newer than
//! S (the base; else there is no rewrite), so every other source's entries in R are newer
//! than S, then and later. A base file holds nothing but the table's rows, or (in L0: a
//! commit's file, an UPDATE's rows with the catalog's and the estimates' records) is left
//! as a file of its other entries (`Store::outside`). The scan returns each key's newest
//! version at S; the files hold those of the rows the statement left, at version S. A
//! reader at or past C (every reader, once the horizon is C) finds a key's newest version:
//! one newer than S in another source, as before; else the file's, the row the base held;
//! and nothing for a row the statement deleted, as its deletion at C said: no other source
//! holds a version of it (its row lock found it unchanged since S and was held to C; a row
//! locked any other way stops the rewrite), so the deletion goes with the base. Any step
//! not as described drops the files, and the store goes on as without them.
use super::*;
use std::sync::atomic::AtomicU64;

/// Rewrites put in place and given up (at any point), for tests.
pub static INSTALLED: AtomicU64 = AtomicU64::new(0);
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The rows read before it is decided whether to write (kept in memory until then), and
/// between two looks at whether to go on.
const WINDOW: u64 = 1 << 14;

thread_local! {
    /// `with_limits`' (deletions, window) for rewrites started on this thread.
    static LIMITS: std::cell::Cell<Option<(u64, u64)>> = const { std::cell::Cell::new(None) };
}

/// Why a rewrite didn't start, stopped or was dropped (debug logging; TEMP: stderr).
macro_rules! why {
    ($($t:tt)*) => {{
        if std::env::var_os("ROLL_REWRITE_WHY").is_some() { eprintln!($($t)*); }
        debug!($($t)*);
    }};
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
    /// The first `window` rows: kept ones held in `held`.
    Sampling,
    Writing,
    /// Given up: nothing more is taken.
    Off,
}

/// The rows of [start, end) a statement keeps, written as it reads them.
pub struct Rewrite {
    store: Arc<Store>,
    start: Vec<u8>,
    end: Vec<u8>,
    /// The snapshot its scan reads at: every row's version in the files.
    snap: u64,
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
    held: Vec<u8>,
    held_ends: Vec<(u32, u32)>,
    writer: Option<SstWriter>,
    outputs: Vec<SstMeta>,
    key: Vec<u8>,
    last: Vec<u8>,
}

impl Store {
    /// A rewrite of the rows in [start, end) (one table's) by a scan of all of them at
    /// snapshot `snap`, when a compaction could put its files in the place of the ones the
    /// scan reads: every entry in the range is in a file holding nothing else and nothing
    /// newer than `snap`, none in a memtable, no range deletion meets it, no snapshot older
    /// than `snap` is held, and no compaction runs or is due. Only tables
    /// with enough rows that deleting them makes a compaction due (`per_row`: the deletions
    /// a deleted row makes, its own and its index entries').
    pub fn rewrite_rows(self: &Arc<Self>, start: &[u8], end: &[u8], snap: u64, per_row: u64) -> Result<Option<Rewrite>> {
        if !self.opts.scan_rewrite || self.opts.format < 2 || self.opts.colblocks || self.closed.load(Ordering::Acquire) {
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
        match self.bg.try_lock() {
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
                    .range::<[u8], _>((Bound::Included(start), Bound::Unbounded))
                    .next()
                    .is_some_and(|e| user_key(e.key()) < end)
            })
        {
            return no("a memtable's key or a range deletion in the range");
        }
        Ok(Some(Rewrite {
            store: self.clone(),
            start: start.to_vec(),
            end: end.to_vec(),
            snap,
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
            held: Vec::new(),
            held_ends: Vec::new(),
            writer: None,
            outputs: Vec::new(),
            key: Vec::new(),
            last: Vec::new(),
        }))
    }
}

impl Rewrite {
    /// Whether it still takes rows.
    pub fn on(&self) -> bool {
        !matches!(self.state, State::Off)
    }

    /// Given up (`why`): its files go.
    pub fn stop(&mut self, why: &str) {
        if self.on() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            why!("rewrite stopped after {} rows kept, {} deleted: {why}", self.kept, self.gone);
        }
        self.state = State::Off;
        self.held = Vec::new();
        self.held_ends = Vec::new();
        self.remove();
    }

    /// `n` more rows the statement deleted (each locked unchanged since the snapshot).
    pub fn deleted(&mut self, n: u64) {
        self.gone += n;
    }

    /// The fraction of rows deleted from which the commit's compaction writes the table
    /// again: (numerator, denominator).
    fn due(&self) -> (u64, u64) {
        if self.values { (1, 8) } else { (1, 2) }
    }

    /// Whether the rows deleted so far make that compaction due whatever follows.
    fn sure(&self) -> bool {
        let (n, d) = self.due();
        self.gone * self.per_row >= self.min && self.gone * d >= self.rows * n + !self.values as u64
    }

    /// A row the statement keeps: its key and stored bytes, the scan's rows in key order.
    /// (None: one the scan can't give as stored; the rewrite stops.)
    pub fn keep(&mut self, key: &[u8], value: Option<&[u8]>) -> Result<()> {
        if !self.on() {
            return Ok(());
        }
        let Some(value) = value else {
            self.stop("a row not as stored, or a scan of a part");
            return Ok(());
        };
        if key <= self.last.as_slice() || key < self.start.as_slice() || key >= self.end.as_slice() {
            self.stop("a row out of order");
            return Ok(());
        }
        self.last.clear();
        self.last.extend_from_slice(key);
        self.kept += 1;
        match self.state {
            State::Sampling => {
                self.held.extend_from_slice(key);
                let k = self.held.len() as u32;
                self.held.extend_from_slice(value);
                self.held_ends.push((k, self.held.len() as u32));
            }
            _ => self.write(key, value)?,
        }
        if self.kept + self.gone - self.seen.0 - self.seen.1 >= self.window {
            self.look()?;
        }
        Ok(())
    }

    /// Once every `window` rows: the first time, whether to write at all (the rows deleted so
    /// far at the rate that makes the compaction due, and as many in all as it takes); after
    /// that, whether to go on (the last rows deleted at half that rate, unless it is due
    /// already).
    fn look(&mut self) -> Result<()> {
        let (kept, gone) = (self.kept - self.seen.0, self.gone - self.seen.1);
        self.seen = (self.kept, self.gone);
        let (n, d) = self.due();
        match self.state {
            State::Sampling => {
                let all = kept + gone;
                if gone * d < all * n || ((gone * self.per_row) as u128 * self.rows as u128) < (self.min as u128 * all as u128) {
                    self.stop("too few rows deleted for the compaction");
                    return Ok(());
                }
                self.start_writing()
            }
            State::Writing => {
                if !self.sure() && gone * d * 2 < (kept + gone) * n {
                    self.stop("the deletions ended before the compaction was due");
                }
                Ok(())
            }
            State::Off => Ok(()),
        }
    }

    fn start_writing(&mut self) -> Result<()> {
        self.state = State::Writing;
        let (held, ends) = (std::mem::take(&mut self.held), std::mem::take(&mut self.held_ends));
        let mut at = 0;
        for (k, e) in ends {
            self.write(&held[at..k as usize], &held[k as usize..e as usize])?;
            at = e as usize;
        }
        Ok(())
    }

    fn write(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if self.writer.is_none() {
            // (Its id is taken as a compaction's output takes one; the file is no part of the
            // store until the manifest names it, and goes at the next open if it never does.)
            let id = self.store.next_id.fetch_add(1, Ordering::Relaxed);
            self.writer = Some(self.store.sst_writer(id, true)?);
        }
        self.key.clear();
        self.key.extend_from_slice(key);
        self.key.extend_from_slice(&(!self.snap).to_be_bytes());
        let w = self.writer.as_mut().expect("a writer");
        w.add(&self.key, Some(value))?;
        // (Each key once: a file may end after any of them.)
        if w.approx_size() >= self.store.opts.target_file_bytes {
            let w = self.writer.take().expect("a writer");
            self.outputs.push(w.finish()?);
        }
        Ok(())
    }

    /// The scan is done: the files, when it wrote to the end (the rows still held written
    /// first when the table is that small it never looked: not one it starts for).
    pub fn finish(mut self) -> Result<Option<Prepared>> {
        if !matches!(self.state, State::Writing) {
            self.stop("the scan ended before it wrote");
            return Ok(None);
        }
        if let Some(w) = self.writer.take() {
            if w.entries() > 0 {
                self.outputs.push(w.finish()?);
            } else {
                w.abandon();
            }
        }
        Ok(Some(Prepared {
            store: self.store.clone(),
            start: std::mem::take(&mut self.start),
            end: std::mem::take(&mut self.end),
            base: std::mem::take(&mut self.base),
            mixed: std::mem::take(&mut self.mixed),
            outputs: std::mem::take(&mut self.outputs),
            deleted: self.gone,
        }))
    }

    fn remove(&mut self) {
        if let Some(w) = self.writer.take() {
            w.abandon();
        }
        remove_outputs(&self.store, &mut self.outputs);
    }
}

impl Drop for Rewrite {
    fn drop(&mut self) {
        self.remove();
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

/// A finished rewrite's files, held by the transaction until it commits (dropped with it:
/// the files go).
pub struct Prepared {
    store: Arc<Store>,
    start: Vec<u8>,
    end: Vec<u8>,
    base: Vec<(u64, Option<u64>)>,
    mixed: Vec<u64>,
    outputs: Vec<SstMeta>,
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

}

impl Drop for Prepared {
    fn drop(&mut self) {
        if !self.outputs.is_empty() || !self.base.is_empty() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            why!("rewrite dropped: {} files", self.outputs.len());
        }
        remove_outputs(&self.store, &mut self.outputs);
    }
}

/// A committed transaction's rewrite waiting to be put in place (`Store::install_rewrites`):
/// the commit's files of deletions in the range (its linked runs, by their ids in the
/// store) and its timestamp.
pub(super) struct Pending {
    prepared: Prepared,
    deletes: Vec<u64>,
    commit_ts: u64,
}

impl Pending {
    pub(super) fn new(prepared: Prepared, deletes: Vec<u64>, commit_ts: u64) -> Pending {
        Pending { prepared, deletes, commit_ts }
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
        n + 1 >= self.opts.l0_compaction_trigger || deletions_due(&view.l0, &view.l1) || (n > 0 && bytes <= self.small_bytes())
    }

    /// Whether a rewrite waits (`maybe_compact` then compacts).
    pub(super) fn rewrites_wait(&self) -> bool {
        self.rewrites_any.load(Ordering::Acquire)
    }

    pub(super) fn add_rewrite(&self, p: Pending) {
        self.rewrites.lock().push(p);
        self.rewrites_any.store(true, Ordering::Release);
    }

    /// The waiting rewrites dropped (the store closes).
    pub(super) fn drop_rewrites(&self) {
        let all = std::mem::take(&mut *self.rewrites.lock());
        self.rewrites_any.store(false, Ordering::Release);
        drop(all);
    }

    /// Put each waiting rewrite's files in the place of its base files and its commit's
    /// deletions (under `bg`, before a compaction picks its inputs): when all of them are
    /// still the view's, the horizon is at its commit, and its files fit between L1's others.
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
            let view = self.view();
            match self.rewrite_state(&view, &p) {
                Ready::Later => later.push(p),
                Ready::Never => drop(p),
                Ready::Now => match self.install(&view, &mut p) {
                    Ok(()) => {
                        INSTALLED.fetch_add(1, Ordering::Relaxed);
                    }
                    // (Its files stay where they are, as a failed compaction's: a manifest
                    // whose write failed may still name them. The next open removes them
                    // if not.)
                    Err(e) => {
                        p.prepared.outputs.clear();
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

    fn rewrite_state(&self, view: &View, p: &Pending) -> Ready {
        let pr = &p.prepared;
        let (start, end) = (pr.start.as_slice(), pr.end.as_slice());
        let has = |files: &[Arc<SstReader>], id: u64, dv: Option<u64>| files.iter().any(|s| s.meta.id == id && s.meta.dv == dv);
        if !pr.base.iter().all(|&(id, dv)| has(&view.l0, id, dv) || has(&view.l1, id, dv)) || !pr.mixed.iter().all(|&id| has(&view.l0, id, None)) {
            why!("rewrite not installed: a base file is gone");
            return Ready::Never;
        }
        for &d in &p.deletes {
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
        if self.gc_horizon() < p.commit_ts {
            why!("rewrite not installed: a snapshot from before its commit is held");
            return Ready::Never;
        }
        // (L1's files don't overlap: its others in the range, a load's run past the base's
        // last row, lie apart from the new ones.)
        let gone = |s: &SstReader| pr.base.iter().any(|&(id, _)| id == s.meta.id);
        for m in &pr.outputs {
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
                    merge.seek(end);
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

    fn install(&self, view: &View, p: &mut Pending) -> Result<()> {
        let (start, end) = (p.prepared.start.as_slice(), p.prepared.end.as_slice());
        let open = |m: &SstMeta| SstReader::open(&self.dir, m.clone(), self.opts.cache.clone()).map(Arc::new);
        // (The base's files with other entries: those in files of their own, in L0 as they
        // were. Files made before a failure here are no part of the store: removed.)
        let mut left: Vec<Arc<SstReader>> = Vec::new();
        let mut carve = || -> Result<()> {
            for id in &p.prepared.mixed {
                let x = view.l0.iter().find(|s| s.meta.id == *id).ok_or_else(|| internal("a rewrite's base file is gone"))?;
                if let Some(m) = self.outside(x, start, end)? {
                    let r = open(&m);
                    if r.is_err() {
                        let _ = durable::remove_file(&sst::sst_path(&self.dir, m.id));
                    }
                    left.push(r?);
                }
            }
            Ok(())
        };
        let readers = carve().and_then(|()| p.prepared.outputs.iter().map(open).collect::<Result<Vec<_>>>());
        let readers = match readers {
            Ok(r) => r,
            Err(e) => {
                left.iter().for_each(|f| f.mark_obsolete());
                return Err(e);
            }
        };
        let old: std::collections::HashSet<u64> = p.prepared.base.iter().map(|b| b.0).chain(p.deletes.iter().copied()).collect();
        let mut l1: Vec<Arc<SstReader>> = view.l1.iter().filter(|s| !old.contains(&s.meta.id)).cloned().collect();
        l1.extend(readers);
        l1.sort_by(|a, b| a.meta.first_key.cmp(&b.meta.first_key));
        {
            let mut m = self.manifest.lock();
            let mut next = m.clone();
            next.l0.retain(|s| !old.contains(&s.id));
            for f in &left {
                next.l0.insert(l0_place(&next.l0, &f.meta), f.meta.clone());
            }
            // (Only compaction changes L1, under `bg`: the view's is the manifest's.)
            next.l1 = l1.iter().map(|s| s.meta.clone()).collect();
            next.next_id = self.next_id.load(Ordering::Relaxed);
            // (A manifest whose write failed may still name the new files: they stay, as a
            // failed compaction's outputs do.)
            write_manifest(&self.dir, &next)?;
            *m = next;
            let mut v = self.view.write();
            let mut l0: Vec<_> = v.l0.iter().filter(|s| !old.contains(&s.meta.id)).cloned().collect();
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
        let files = p.prepared.outputs.len();
        p.prepared.outputs.clear();
        p.prepared.base.clear();
        p.prepared.mixed.clear();
        for s in view.l0.iter().chain(view.l1.iter()).filter(|s| old.contains(&s.meta.id)) {
            s.mark_obsolete();
        }
        info!(dir = %self.dir.display(), files, replaced = old.len(), "rewrite installed");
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

    /// (Files of a megabyte: an L0 file of a few thousand rows isn't one of the small ones
    /// `maybe_compact` merges at once.)
    fn opts() -> StoreOptions {
        StoreOptions { sync: false, background: false, target_file_bytes: 1 << 20, ..Default::default() }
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
    /// starts none.
    #[test]
    fn rewrite_takes_the_place_of_its_base() {
        let _one = ONE.lock();
        with_limits(1024, 2048, takes_the_place_of_its_base)
    }

    fn takes_the_place_of_its_base() {
        let n = 8_000u32;
        let (start, end) = range(9);
        for (held, foreign, flushed) in [(false, false, false), (false, false, true), (true, false, false), (false, true, false)] {
            let what = format!("held {held}, foreign {foreign}, flushed {flushed}");
            let dir = tempfile::tempdir().unwrap();
            let mut s = Store::open(dir.path(), opts()).unwrap();
            // (Other tables' rows before and after it, in files of their own.)
            for t in [8, 10] {
                s.commit(vec![(key(t, 0), Some(Bytes::from_static(b"other")))], |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
                s.compact().unwrap();
            }
            let spill = dir.path().join(SPILL_DIR);
            std::fs::create_dir_all(&spill).unwrap();
            let mut w = SstWriter::create_run(&spill, 1, true).unwrap();
            for i in 0..n {
                w.add(&mvcc_key(&key(9, i), 3), Some(format!("row {i} {}", "x".repeat(20)).as_bytes())).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            let none = || std::iter::empty::<Result<(Vec<u8>, Option<Bytes>)>>();
            s.commit_sorted(0, &mut none(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run], None).unwrap();
            assert!(s.view().l1.iter().any(|f| f.meta.entries == n as u64 && f.meta.commit_ts.is_some()), "{what}");
            // The UPDATE: every other row, in its commit's L0 file with two other tables' rows.
            let mut w: Vec<_> = (0..n).step_by(2).map(|i| (key(9, i), Some(Bytes::from(format!("new {i} {}", "y".repeat(20)))))).collect();
            w.push((key(8, 1), Some(Bytes::from_static(b"with the update"))));
            w.push((key(10, 1), None));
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
                    false => rw.keep(&k, Some(&v)).unwrap(),
                }
            }
            rw.deleted(deleted.len() as u64 % 256);
            assert!(rw.on(), "{what}");
            let prepared = rw.finish().unwrap().expect("its files");
            assert_eq!(prepared.deleted(), n as u64 / 4, "{what}");
            // The commit: the deletions as a linked run.
            let mut w = SstWriter::create_run(&spill, 2, false).unwrap();
            for k in &deleted {
                w.add(&mvcc_key(k, 7), None).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            let ts = s.commit_sorted(0, &mut none(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run], Some((prepared, vec![0]))).unwrap();
            assert!(s.rewrites_wait(), "{what}");
            // (Another commit after it: a row changed, one deleted, one new.)
            let w = vec![(key(9, 2), Some(Bytes::from_static(b"later"))), (key(9, 4), None), (key(9, n + 5), Some(Bytes::from_static(b"added")))];
            let later = s.commit(w, |_| Ok(())).unwrap();
            let read = |s: &Store, at: u64| -> Vec<(Vec<u8>, Bytes)> { s.scan(b"", &[0xff], at).map(|r| r.unwrap()).collect() };
            let points = |s: &Store, at: u64| -> Vec<Option<Bytes>> { (0..n + 8).map(|i| s.get(&key(9, i), at).unwrap()).collect() };
            let (old_rows, at_commit, at_later) = (read(&s, snap), read(&s, ts), read(&s, later));
            let (points_commit, points_later) = (points(&s, ts), points(&s, later));
            assert_eq!((old_rows.len(), at_commit.len(), at_later.len()), (n as usize + 3, n as usize * 3 / 4 + 3, n as usize * 3 / 4 + 3), "{what}");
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
                assert_eq!(v.l1.iter().filter(|f| before.contains(&f.meta.id)).count(), 2, "{what}");
                assert_eq!(v.l0.iter().filter(|f| f.has_user_key_in(&start, &end).unwrap()).count(), flushed as usize, "{what}");
                // (What the UPDATE's commit wrote beside the rows: a file of its own.)
                assert!(v.l0.iter().any(|f| f.meta.entries == 2 && f.meta.max_ts == snap), "{what}");
                drop(v);
                assert_eq!(read(&s, ts), at_commit, "{what}");
                assert_eq!(points(&s, ts), points_commit, "{what}");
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
        }
    }

    /// When a rewrite writes: only once the rows deleted so far make the commit's compaction
    /// write the table again (an eighth of a table with values in L0; over half of one
    /// without), and it stops when they no longer do (a DELETE of the first rows alone, too
    /// few for the compaction), on a row out of order, or one it can't have as stored.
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
                    (false, Some((at, true))) if at == i => rw.keep(&key(9, 0), Some(b"row")).unwrap(),
                    (false, Some((at, false))) if at == i => rw.keep(&key(9, i), None).unwrap(),
                    (false, _) => rw.keep(&key(9, i), Some(b"row")).unwrap(),
                }
            }
            (rw.on(), rw.finish().unwrap().is_some())
        };
        // No values in L0: only past half the rows.
        assert_eq!(run(&|i| i % 4 == 1, None), (false, false));
        assert_eq!(run(&|i| i % 3 != 1, None), (true, true));
        assert_eq!(files(), before, "a dropped rewrite's files are gone");
        // Values in L0 over it: from an eighth.
        s.commit((0..n).step_by(5).map(|i| (key(9, i), Some(Bytes::from_static(b"new")))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        let before = files();
        assert_eq!(run(&|i| i % 10 == 1, None), (false, false));
        assert_eq!(run(&|i| i % 4 == 1, None), (true, true));
        // (The first rows alone, a tenth: it starts, and stops when they end.)
        assert_eq!(run(&|i| i < 2_000, None), (false, false));
        // (A quarter: the compaction is due whatever follows, and it goes on.)
        assert_eq!(run(&|i| i < 5_000, None), (true, true));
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
