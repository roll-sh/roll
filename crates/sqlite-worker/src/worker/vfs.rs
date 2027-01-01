//! The worker's only file system: one file, the database, whose pages come from rolld and whose commits go to it. (The idea of
//! snapshot reads through a VFS is mvSQLite's.)
//!
//! SQLite runs in its rollback-journal mode with the journal in memory. A read transaction (SQLite's SHARED lock) is a snapshot:
//! a version, whose pages never change, so readers don't wait for the writer. One connection at a time writes (RESERVED). What it
//! writes stays with its connection until SQLite syncs the file, which is the moment a transaction commits: then the changed
//! pages go to rolld as one commit, and are the database's next version when rolld says so.
//!
//! Only this process commits to the database while it lives, so the worker knows the newest version and which pages changed
//! since an older one without asking.

use super::turns::{Turn, Turns};
use super::memory::Held;
use super::{Running, sys};
use crate::Limits;
use crate::wire::{self, FromWorker, MAX_READ, PAGE, ToWorker, Version};
use libsqlite3_sys as ffi;
use parking_lot::{Condvar, Mutex};
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A page that is kept, and counted. From libc, as SQLite's memory is: others drop it than who made it, and rolld's allocator gives such
/// memory back only once the thread that had it comes by again.
struct Page(NonNull<[u8; PAGE]>, #[allow(dead_code)] Held);
// (Its bytes are its own.)
unsafe impl Send for Page {}

impl Page {
    /// Nothing if there is no memory for it. Who is `patient` can't go on without ([`super::memory`]).
    fn new(bytes: &[u8], patient: bool) -> Option<Self> {
        let (bytes, held): (&[u8; PAGE], _) = (bytes.try_into().ok()?, Held::page(patient)?);
        let at = NonNull::new(unsafe { libc::malloc(PAGE) } as *mut [u8; PAGE])?;
        unsafe { at.write(*bytes) };
        Some(Page(at, held))
    }
}

impl Deref for Page {
    type Target = [u8; PAGE];
    fn deref(&self) -> &[u8; PAGE] {
        unsafe { self.0.as_ref() }
    }
}

impl DerefMut for Page {
    fn deref_mut(&mut self) -> &mut [u8; PAGE] {
        unsafe { self.0.as_mut() }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        unsafe { libc::free(self.0.as_ptr() as *mut c_void) };
    }
}

/// What the connections of a worker share.
pub struct Shared {
    pub limits: Limits,
    state: Mutex<Database>,
    /// The write lock was given back, or somebody who waits for it was interrupted.
    freed: Condvar,
    /// Whose turn it is to compute, of the long statements.
    turns: Arc<Turns>,
}

struct Database {
    /// The newest version, and its size in pages.
    latest: Version,
    pages: u32,
    /// Versions that read transactions are on, and how many.
    readers: BTreeMap<Version, usize>,
    /// When a page last changed, for pages that changed since the oldest reader began.
    changed: HashMap<u32, Version>,
    /// Pages as `latest` has them.
    cache: Cache,
    writer: Option<u64>,
    waiting: VecDeque<u64>,
}

impl Database {
    /// Whether `latest`'s page `n` is also `version`'s.
    fn same(&self, n: u32, version: Version) -> bool {
        self.changed.get(&n).is_none_or(|at| *at <= version)
    }

    fn unread(&mut self, version: Version) {
        if let Some(n) = self.readers.get_mut(&version) {
            *n -= 1;
            if *n == 0 {
                self.readers.remove(&version);
            }
        }
    }
}

/// Second chance: a page that was read since it was last looked at stays.
struct Cache {
    pages: HashMap<u32, (Page, bool)>,
    order: VecDeque<u32>,
    capacity: usize,
}

impl Cache {
    fn get(&mut self, n: u32) -> Option<&[u8]> {
        self.pages.get_mut(&n).map(|(page, used)| {
            *used = true;
            &page[..]
        })
    }

    fn put(&mut self, n: u32, page: Page) {
        if let Some(old) = self.pages.get_mut(&n) {
            old.0 = page;
            return;
        }
        while self.pages.len() >= self.capacity {
            if !self.drop_one() {
                return;
            }
        }
        if self.order.len() >= 2 * self.capacity {
            // (It still names pages that were taken out.)
            self.order = self.pages.keys().copied().collect();
        }
        self.pages.insert(n, (page, false));
        self.order.push_back(n);
    }

    /// The oldest that nobody read lately goes. False: there is none.
    fn drop_one(&mut self) -> bool {
        while let Some(oldest) = self.order.pop_front() {
            match self.pages.get_mut(&oldest) {
                Some((_, used)) if *used => {
                    *used = false;
                    self.order.push_back(oldest);
                }
                Some(_) => {
                    self.pages.remove(&oldest);
                    return true;
                }
                None => {}
            }
        }
        false
    }
}

impl Shared {
    pub fn new(limits: Limits, latest: Version, pages: u32) -> Arc<Self> {
        let cache = Cache { pages: HashMap::new(), order: VecDeque::new(), capacity: (limits.cache_bytes as usize / PAGE).max(MAX_READ) };
        let state = Database { latest, pages, readers: BTreeMap::new(), changed: HashMap::new(), cache, writer: None, waiting: VecDeque::new() };
        Arc::new(Shared { limits, state: Mutex::new(state), freed: Condvar::new(), turns: Arc::default() })
    }

    /// Somebody was interrupted: they stop waiting for the write lock.
    pub fn wake(&self) {
        let state = self.state.lock();
        self.freed.notify_all();
        drop(state);
        self.turns.wake();
    }

    /// Drop the pages that are kept to read them again. False: there are none, or somebody is at them.
    pub fn forget(&self) -> bool {
        let Some(mut s) = self.state.try_lock() else { return false };
        s.cache.order.clear();
        !std::mem::take(&mut s.cache.pages).is_empty()
    }
}

/// One connection's file, and all that SQLite's callbacks need to know about it. They run on the connection's own thread only.
pub struct Connection {
    pub id: u64,
    pub socket: Arc<UnixStream>,
    pub shared: Arc<Shared>,
    pub running: Arc<Running>,
    pub deadline: Instant,
    pub turn: Turn,
    /// The request may not write.
    pub read_only: bool,
    /// The most pages that the database may have now.
    pub most: u32,
    /// A write transaction may begin.
    pub write: bool,
    /// How long a write waits for the write lock.
    pub lock_wait: Duration,
    /// SQLite is running a statement: SQL it prepares now is its own.
    pub stepping: bool,
    /// The connection is set up: what is prepared from now on is a tenant's.
    pub tenant: bool,
    pub session: bool,
    /// Why a callback refused, better than SQLite can say it.
    pub error: Option<String>,
    /// The PRAGMA this file answered in SQLite's place.
    pub pragma: Option<String>,
    /// What the request did so far.
    pub cost: crate::wire::Cost,
    /// The newest version read or written.
    pub version: Version,
    lock: c_int,
    snapshot: Option<(Version, u32)>,
    /// The file's size as the transaction sees it.
    pages: u32,
    dirty: HashMap<u32, Page>,
    /// Changed pages that rolld has already.
    staged: HashSet<u32>,
    writer: bool,
    /// The write lock is ours but the snapshot was too old: begin again.
    again: bool,
    expected: u32,
    window: usize,
}

const OK: c_int = ffi::SQLITE_OK;

impl Connection {
    pub fn new(id: u64, socket: Arc<UnixStream>, shared: Arc<Shared>, running: Arc<Running>) -> Self {
        let (lock_wait, most) = (Duration::from_millis(shared.limits.lock_wait_ms), shared.limits.max_pages);
        Connection {
            turn: Turn::new(shared.turns.clone()), id, socket, shared, running, deadline: Instant::now() + Duration::from_secs(60), read_only: false, most, write: true, lock_wait, stepping: false, tenant: false, session: false, error: None, pragma: None, cost: Default::default(), version: 0,
            lock: ffi::SQLITE_LOCK_NONE, snapshot: None, pages: 0, dirty: HashMap::new(), staged: HashSet::new(), writer: false, again: false, expected: 0, window: 1,
        }
    }

    /// Whether it holds the write lock.
    pub fn writing(&self) -> bool {
        self.writer
    }

    pub fn stop(&self) -> bool {
        self.running.stopped() || Instant::now() >= self.deadline
    }

    /// A statement is over. The write lock isn't kept for a transaction that couldn't use it.
    pub fn after_statement(&mut self) {
        if self.lock < ffi::SQLITE_LOCK_RESERVED {
            self.give_back();
        }
    }

    fn give_back(&mut self) {
        self.again = false;
        if std::mem::take(&mut self.writer) {
            self.shared.state.lock().writer = None;
            self.shared.freed.notify_all();
        }
    }

    /// Begin to read the newest version. It's kept, and every version after it, until `end`.
    fn begin(&mut self) -> (Version, u32) {
        let mut s = self.shared.state.lock();
        let (version, pages) = (s.latest, s.pages);
        *s.readers.entry(version).or_default() += 1;
        self.snapshot = Some((version, pages));
        (self.pages, self.version) = (pages, version);
        (version, pages)
    }

    fn end(&mut self) {
        if let Some((version, _)) = self.snapshot.take() {
            self.shared.state.lock().unread(version);
        }
    }

    fn read(&mut self, offset: usize, out: &mut [u8]) -> c_int {
        let Some(snapshot) = self.snapshot else {
            // SQLite looks at the header before its first transaction.
            let snapshot = self.begin();
            let rc = self.read_at(snapshot, offset, out);
            self.end();
            return rc;
        };
        self.read_at(snapshot, offset, out)
    }

    fn read_at(&mut self, (version, count): (Version, u32), offset: usize, out: &mut [u8]) -> c_int {
        let (n, at) = ((offset / PAGE + 1) as u32, offset % PAGE);
        if at + out.len() > PAGE {
            return ffi::SQLITE_IOERR_READ;
        }
        if let Some(page) = self.dirty.get(&n) {
            out.copy_from_slice(&page[at..at + out.len()]);
            return OK;
        }
        if n > self.pages {
            out.fill(0);
            return ffi::SQLITE_IOERR_SHORT_READ;
        }
        if self.staged.contains(&n) {
            return match self.ask(&FromWorker::Need { version, staged: true, pages: vec![n] }, &[]) {
                Ok(page) if page.len() == PAGE => {
                    out.copy_from_slice(&page[at..at + out.len()]);
                    OK
                }
                other => {
                    self.error.get_or_insert(other.err().unwrap_or_else(|| "a page of the transaction is missing".into()));
                    ffi::SQLITE_IOERR_READ
                }
            };
        }
        if n > count {
            // The transaction made the file longer without writing this page.
            out.fill(0);
            return OK;
        }
        match self.fetch(n, version, count, at, out) {
            Ok(()) => OK,
            Err(e) => {
                self.error.get_or_insert(e);
                ffi::SQLITE_IOERR_READ
            }
        }
    }

    /// Part of a page of a version, from the cache or from rolld.
    fn fetch(&mut self, n: u32, version: Version, count: u32, at: usize, out: &mut [u8]) -> Result<(), String> {
        let mut want = vec![n];
        {
            let mut s = self.shared.state.lock();
            if s.same(n, version) && let Some(page) = s.cache.get(n) {
                out.copy_from_slice(&page[at..at + out.len()]);
                return Ok(());
            }
            // (Pages are what a statement may wait longest for, and some of them look for nothing else.)
            if self.stop() {
                return Err("the statement was stopped".into());
            }
            // One that reads on gets more each time.
            self.window = if n == self.expected { (self.window * 2).min(MAX_READ) } else { (self.window / 2).max(1) };
            want.extend((n + 1..=count).take(self.window - 1).take_while(|n| !s.cache.pages.contains_key(n)));
        }
        self.expected = n + want.len() as u32;
        let bytes = self.ask(&FromWorker::Need { version, staged: false, pages: want.clone() }, &[])?;
        if bytes.len() != want.len() * PAGE {
            return Err("the storage gave another number of pages than it was asked for".into());
        }
        out.copy_from_slice(&bytes[at..at + out.len()]);
        // (Counted before the lock: that can take a moment.)
        let pages: Vec<_> = bytes.as_chunks::<PAGE>().0.iter().map(|page| Page::new(page, false)).collect();
        let mut s = self.shared.state.lock();
        for (n, page) in want.iter().zip(pages) {
            match page {
                Some(page) if s.same(*n, version) => s.cache.put(*n, page),
                Some(_) => {}
                // (The next one has its room.)
                None => _ = s.cache.drop_one(),
            }
        }
        Ok(())
    }

    /// Ask rolld for something, with changed pages of ours; the bytes that came with its answer.
    fn ask(&self, message: &FromWorker, pages: &[u32]) -> Result<Vec<u8>, String> {
        match self.call(message, pages).map_err(|e| e.to_string())? {
            (ToWorker::Pages, bytes) => Ok(bytes),
            (ToWorker::Refused { message }, _) => Err(message),
            _ => Err("an unexpected answer".into()),
        }
    }

    fn call(&self, message: &FromWorker, pages: &[u32]) -> std::io::Result<(ToWorker, Vec<u8>)> {
        // (Also while it writes: rolld may have no room for that yet.)
        self.turn.leave();
        let began = Instant::now();
        let mut to = std::io::BufWriter::with_capacity(if pages.is_empty() { 0 } else { 256 << 10 }, &*self.socket);
        to.write_all(&wire::header(message, pages.len() * PAGE)?)?;
        for n in pages {
            to.write_all(&self.dirty[n][..])?;
        }
        to.flush()?;
        drop(to);
        let answer = wire::receive(&mut &*self.socket);
        self.turn.waited(began);
        answer
    }

    /// Hand what the transaction changed so far over to rolld. (Page 1 stays: it tells a commit from a rollback.)
    fn stage(&mut self) -> Result<(), String> {
        let Some((base, _)) = self.snapshot else { return Ok(()) };
        let pages: Vec<u32> = self.dirty.keys().copied().filter(|n| *n != 1).collect();
        self.ask(&FromWorker::Stage { base, pages: pages.clone() }, &pages)?;
        for n in pages {
            self.dirty.remove(&n);
            self.staged.insert(n);
        }
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> c_int {
        if !offset.is_multiple_of(PAGE) || data.len() != PAGE || !self.writer {
            return ffi::SQLITE_IOERR_WRITE;
        }
        let n = (offset / PAGE + 1) as u32;
        if let Some(page) = self.dirty.get_mut(&n) {
            page.copy_from_slice(data);
            self.pages = self.pages.max(n);
            return OK;
        }
        let (stage, most) = (self.shared.limits.stage_bytes, self.shared.limits.transaction_bytes);
        if ((self.dirty.len() + self.staged.len() + 1) * PAGE) as u64 > most {
            self.error = Some(format!("the transaction changes more than {} MB: do it in smaller ones", most >> 20));
            return ffi::SQLITE_FULL;
        }
        let mut page = if ((self.dirty.len() + 1) * PAGE) as u64 > stage { None } else { Page::new(data, false) };
        if page.is_none() {
            if let Err(e) = self.stage() {
                self.error.get_or_insert(e);
                return ffi::SQLITE_IOERR_WRITE;
            }
            page = Page::new(data, true);
        }
        // (Not `SQLITE_NOMEM`: after that SQLite believes that the file is as it was, and a transaction that couldn't be rolled back either
        // would go on into the next commit.)
        let Some(page) = page else { return ffi::SQLITE_IOERR_NOMEM };
        self.dirty.insert(n, page);
        self.pages = self.pages.max(n);
        OK
    }

    /// The end of a commit, or of a rollback that had to write pages back.
    fn sync(&mut self) -> c_int {
        match self.commit() {
            Ok(()) => OK,
            Err(e) => {
                self.error.get_or_insert(e);
                ffi::SQLITE_IOERR_FSYNC
            }
        }
    }

    fn commit(&mut self) -> Result<(), String> {
        let Some((base, count)) = self.snapshot else { return Ok(()) };
        let Some(first) = self.dirty.get(&1) else { return Ok(()) };
        // Every commit moves page 1's change counter (bytes 24 to 28), and a rollback puts it back.
        let counter: [u8; 4] = first[24..28].try_into().unwrap();
        // (The file is cut after the sync: the size in the header is already the new one.)
        let pages = u32::from_be_bytes(first[28..32].try_into().unwrap());
        if count > 0 {
            let mut before = [0; 4];
            self.fetch(1, base, count, 24, &mut before)?;
            if before == counter {
                return Ok(());
            }
        }
        if pages == 0 || pages > self.pages {
            return Err("the database's header doesn't have its size".into());
        }
        let mut numbers: Vec<u32> = self.dirty.keys().copied().filter(|n| *n <= pages).collect();
        numbers.sort_unstable();
        let in_use = self.shared.state.lock().readers.keys().copied().collect();
        let commit = FromWorker::Commit { base, count: pages, pages: numbers.clone(), in_use };
        let version = match self.call(&commit, &numbers).map_err(|e| e.to_string())?.0 {
            ToWorker::Committed { version } => version,
            ToWorker::Refused { message } => return Err(message),
            _ => return Err("an unexpected answer".into()),
        };
        let mut s = self.shared.state.lock();
        s.unread(base);
        if s.readers.is_empty() {
            s.changed.clear();
        }
        let others = !s.readers.is_empty();
        for n in self.staged.drain() {
            if others {
                s.changed.insert(n, version);
            }
            s.cache.pages.remove(&n);
        }
        for (n, page) in self.dirty.drain().filter(|(n, _)| *n <= pages) {
            if others {
                s.changed.insert(n, version);
            }
            s.cache.put(n, page);
        }
        (s.latest, s.pages) = (version, pages);
        *s.readers.entry(version).or_default() += 1;
        drop(s);
        self.snapshot = Some((version, pages));
        self.pages = pages;
        self.version = version;
        Ok(())
    }

    fn lock(&mut self, level: c_int) -> c_int {
        if level <= self.lock {
            return OK;
        }
        // (SQLite takes some statements for reads that write after all: PRAGMA optimize.)
        if level >= ffi::SQLITE_LOCK_RESERVED && self.read_only {
            return ffi::SQLITE_READONLY;
        }
        if self.snapshot.is_none() {
            self.begin();
        }
        if level >= ffi::SQLITE_LOCK_RESERVED && self.lock < ffi::SQLITE_LOCK_RESERVED {
            if !self.write {
                self.error = Some(crate::wire::NO_WRITES.into());
                return ffi::SQLITE_READONLY;
            }
            if !self.writer && !self.wait_to_write() {
                return ffi::SQLITE_BUSY;
            }
            if self.snapshot.is_some_and(|(version, _)| version != self.shared.state.lock().latest) {
                // Somebody committed since this transaction began to read. One that hasn't read yet begins again (`busy`), and
                // finds the write lock its own.
                self.again = true;
                return ffi::SQLITE_BUSY_SNAPSHOT;
            }
        }
        self.lock = level;
        OK
    }

    /// Wait for the write lock, in turn.
    fn wait_to_write(&mut self) -> bool {
        self.turn.leave();
        let until = self.deadline.min(Instant::now() + self.lock_wait);
        let mut s = self.shared.state.lock();
        s.waiting.push_back(self.id);
        loop {
            if s.writer.is_none() && s.waiting.front() == Some(&self.id) {
                s.waiting.pop_front();
                s.writer = Some(self.id);
                self.writer = true;
                return true;
            }
            if self.running.stopped() || self.shared.freed.wait_until(&mut s, until).timed_out() {
                s.waiting.retain(|id| *id != self.id);
                drop(s);
                self.shared.freed.notify_all();
                return false;
            }
        }
    }

    fn unlock(&mut self, level: c_int) {
        if self.lock >= ffi::SQLITE_LOCK_RESERVED && level < ffi::SQLITE_LOCK_RESERVED {
            self.dirty.clear();
            if !self.staged.is_empty() {
                self.staged.clear();
                let _ = wire::send(&mut &*self.socket, &FromWorker::Abandon);
            }
            self.pages = self.snapshot.map_or(0, |(_, pages)| pages);
            self.give_back();
        }
        if level == ffi::SQLITE_LOCK_NONE {
            self.end();
        }
        self.lock = self.lock.min(level);
    }

    /// SQLite asks whether to try again after `SQLITE_BUSY`.
    pub fn busy(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    /// PRAGMAs about files, which roll decides: they answer what is so, whatever they're set to. `None`: SQLite's to answer.
    fn answer(&mut self, name: &str, arg: Option<&str>) -> Option<Option<String>> {
        let name = name.to_ascii_lowercase();
        let quiet = |value: &str| Some(arg.is_none().then(|| value.to_string()));
        let answer = match name.as_str() {
            // (Readers and the writer don't wait for each other, which is what a client asks for with WAL.)
            "journal_mode" => Some(Some("wal".into())),
            "locking_mode" => Some(Some("normal".into())),
            "mmap_size" => Some(Some("0".into())),
            "wal_autocheckpoint" => Some(Some("1000".into())),
            "journal_size_limit" => Some(Some("-1".into())),
            "max_page_count" => Some(Some(self.most.to_string())),
            "synchronous" => quiet("2"),
            "cache_size" => quiet("-2000"),
            "temp_store" => quiet("2"),
            "page_size" => quiet("4096"),
            "busy_timeout" => {
                if let Some(ms) = arg.and_then(|a| a.parse::<i64>().ok()) {
                    self.lock_wait = Duration::from_millis((ms.max(0) as u64).min(self.shared.limits.lock_wait_ms));
                }
                Some(Some(self.lock_wait.as_millis().to_string()))
            }
            _ => None,
        };
        if answer.is_some() && !self.stepping {
            self.pragma = Some(name);
        }
        answer
    }
}

/// The PRAGMAs that `answer` answers.
pub const ANSWERED: [&str; 11] =
    ["journal_mode", "locking_mode", "mmap_size", "wal_autocheckpoint", "journal_size_limit", "max_page_count", "synchronous", "cache_size", "temp_store", "page_size", "busy_timeout"];

#[repr(C)]
struct File {
    base: ffi::sqlite3_file,
    connection: *mut Connection,
}

thread_local! {
    /// Whose file SQLite opens on this thread.
    static OPENING: Cell<*mut Connection> = const { Cell::new(std::ptr::null_mut()) };
}

/// The connection of the next file that this thread opens.
pub fn opening(c: *mut Connection) {
    OPENING.set(c);
}

/// # Safety
/// `f` is a file that `x_open` made, on its connection's thread; no other reference to the connection is used meanwhile.
unsafe fn of<'a>(f: *mut ffi::sqlite3_file) -> &'a mut Connection {
    unsafe { &mut *(*(f as *mut File)).connection }
}

unsafe extern "C" fn x_open(_: *mut ffi::sqlite3_vfs, _: ffi::sqlite3_filename, f: *mut ffi::sqlite3_file, flags: c_int, out: *mut c_int) -> c_int {
    let connection = OPENING.get();
    unsafe {
        (*f).pMethods = std::ptr::null();
        // Journals and temporary tables stay in memory: nothing else is ever a file.
        if flags & ffi::SQLITE_OPEN_MAIN_DB == 0 || connection.is_null() {
            return ffi::SQLITE_CANTOPEN;
        }
        (*(f as *mut File)).connection = connection;
        (*f).pMethods = &METHODS;
        if !out.is_null() {
            *out = flags;
        }
    }
    OK
}

unsafe extern "C" fn x_close(f: *mut ffi::sqlite3_file) -> c_int {
    unsafe { of(f) }.unlock(ffi::SQLITE_LOCK_NONE);
    OK
}

unsafe extern "C" fn x_read(f: *mut ffi::sqlite3_file, out: *mut c_void, n: c_int, at: i64) -> c_int {
    unsafe { of(f).read(at as usize, std::slice::from_raw_parts_mut(out as *mut u8, n as usize)) }
}

unsafe extern "C" fn x_write(f: *mut ffi::sqlite3_file, data: *const c_void, n: c_int, at: i64) -> c_int {
    unsafe { of(f).write(at as usize, std::slice::from_raw_parts(data as *const u8, n as usize)) }
}

unsafe extern "C" fn x_truncate(f: *mut ffi::sqlite3_file, size: i64) -> c_int {
    let c = unsafe { of(f) };
    c.pages = (size as usize).div_ceil(PAGE) as u32;
    let pages = c.pages;
    c.dirty.retain(|n, _| *n <= pages);
    c.staged.retain(|n| *n <= pages);
    OK
}

unsafe extern "C" fn x_sync(f: *mut ffi::sqlite3_file, _: c_int) -> c_int {
    unsafe { of(f) }.sync()
}

unsafe extern "C" fn x_file_size(f: *mut ffi::sqlite3_file, out: *mut i64) -> c_int {
    let c = unsafe { of(f) };
    let pages = if c.snapshot.is_some() { c.pages } else { c.shared.state.lock().pages };
    unsafe { *out = pages as i64 * PAGE as i64 };
    OK
}

unsafe extern "C" fn x_lock(f: *mut ffi::sqlite3_file, level: c_int) -> c_int {
    unsafe { of(f) }.lock(level)
}

unsafe extern "C" fn x_unlock(f: *mut ffi::sqlite3_file, level: c_int) -> c_int {
    unsafe { of(f) }.unlock(level);
    OK
}

unsafe extern "C" fn x_check_reserved(_: *mut ffi::sqlite3_file, out: *mut c_int) -> c_int {
    unsafe { *out = 0 };
    OK
}

unsafe extern "C" fn x_control(f: *mut ffi::sqlite3_file, op: c_int, arg: *mut c_void) -> c_int {
    let c = unsafe { of(f) };
    if op != ffi::SQLITE_FCNTL_PRAGMA || !c.tenant {
        return ffi::SQLITE_NOTFOUND;
    }
    // [answer, name, argument or NULL]
    let a = arg as *mut *mut c_char;
    let (name, value) = unsafe { (sys::text(*a.add(1)), sys::text(*a.add(2))) };
    let Some(answer) = name.and_then(|n| c.answer(&n, value.as_deref())) else { return ffi::SQLITE_NOTFOUND };
    if let Some(text) = answer {
        // (SQLite frees it.)
        let to = unsafe { sys::malloc64(text.len() as u64 + 1) } as *mut u8;
        if to.is_null() {
            return ffi::SQLITE_NOMEM;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len());
            *to.add(text.len()) = 0;
            *a = to as *mut c_char;
        }
    }
    OK
}

unsafe extern "C" fn x_sector(_: *mut ffi::sqlite3_file) -> c_int {
    PAGE as c_int
}

unsafe extern "C" fn x_characteristics(_: *mut ffi::sqlite3_file) -> c_int {
    ffi::SQLITE_IOCAP_SAFE_APPEND | ffi::SQLITE_IOCAP_SEQUENTIAL | ffi::SQLITE_IOCAP_POWERSAFE_OVERWRITE
}

static METHODS: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(x_close),
    xRead: Some(x_read),
    xWrite: Some(x_write),
    xTruncate: Some(x_truncate),
    xSync: Some(x_sync),
    xFileSize: Some(x_file_size),
    xLock: Some(x_lock),
    xUnlock: Some(x_unlock),
    xCheckReservedLock: Some(x_check_reserved),
    xFileControl: Some(x_control),
    xSectorSize: Some(x_sector),
    xDeviceCharacteristics: Some(x_characteristics),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

unsafe extern "C" fn x_delete(_: *mut ffi::sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    OK
}

unsafe extern "C" fn x_access(_: *mut ffi::sqlite3_vfs, _: *const c_char, _: c_int, out: *mut c_int) -> c_int {
    unsafe { *out = 0 };
    OK
}

unsafe extern "C" fn x_full_path(_: *mut ffi::sqlite3_vfs, name: *const c_char, n: c_int, out: *mut c_char) -> c_int {
    let name = unsafe { CStr::from_ptr(name) }.to_bytes_with_nul();
    if name.len() > n as usize {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr() as *const c_char, out, name.len()) };
    OK
}

unsafe extern "C" fn x_dl_open(_: *mut ffi::sqlite3_vfs, _: *const c_char) -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn x_dl_error(_: *mut ffi::sqlite3_vfs, n: c_int, out: *mut c_char) {
    if n > 0 {
        unsafe { *out = 0 };
    }
}

unsafe extern "C" fn x_dl_sym(_: *mut ffi::sqlite3_vfs, _: *mut c_void, _: *const c_char) -> Option<unsafe extern "C" fn(*mut ffi::sqlite3_vfs, *mut c_void, *const c_char)> {
    None
}

unsafe extern "C" fn x_dl_close(_: *mut ffi::sqlite3_vfs, _: *mut c_void) {}

unsafe extern "C" fn x_randomness(_: *mut ffi::sqlite3_vfs, n: c_int, out: *mut c_char) -> c_int {
    unsafe { libc::getentropy(out as *mut c_void, (n as usize).min(256)) };
    n.min(256)
}

unsafe extern "C" fn x_sleep(_: *mut ffi::sqlite3_vfs, us: c_int) -> c_int {
    std::thread::sleep(Duration::from_micros(us.max(0) as u64));
    us
}

unsafe extern "C" fn x_time(_: *mut ffi::sqlite3_vfs, out: *mut i64) -> c_int {
    // Julian days, in milliseconds.
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
    unsafe { *out = unix + 210_866_760_000_000 };
    OK
}

unsafe extern "C" fn x_time_days(vfs: *mut ffi::sqlite3_vfs, out: *mut f64) -> c_int {
    let mut ms = 0;
    unsafe {
        x_time(vfs, &mut ms);
        *out = ms as f64 / 86_400_000.0;
    }
    OK
}

unsafe extern "C" fn x_last_error(_: *mut ffi::sqlite3_vfs, _: c_int, _: *mut c_char) -> c_int {
    0
}

/// Make it SQLite's only file system. Once, before any connection.
pub fn register() -> bool {
    let vfs = Box::leak(Box::new(ffi::sqlite3_vfs {
        iVersion: 2,
        szOsFile: size_of::<File>() as c_int,
        mxPathname: 64,
        pNext: std::ptr::null_mut(),
        zName: c"roll".as_ptr(),
        pAppData: std::ptr::null_mut(),
        xOpen: Some(x_open),
        xDelete: Some(x_delete),
        xAccess: Some(x_access),
        xFullPathname: Some(x_full_path),
        xDlOpen: Some(x_dl_open),
        xDlError: Some(x_dl_error),
        xDlSym: Some(x_dl_sym),
        xDlClose: Some(x_dl_close),
        xRandomness: Some(x_randomness),
        xSleep: Some(x_sleep),
        xCurrentTime: Some(x_time_days),
        xGetLastError: Some(x_last_error),
        xCurrentTimeInt64: Some(x_time),
        xSetSystemCall: None,
        xGetSystemCall: None,
        xNextSystemCall: None,
    }));
    unsafe { sys::only_vfs(vfs) == OK }
}
