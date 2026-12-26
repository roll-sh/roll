//! The connections of each database this node serves: their limits, their end, and their sessions
//! while these sleep.

use crate::engine::{Interrupt, SqlError};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// One database's connections on this node.
pub struct Connections {
    db: String,
    all: Weak<ByDatabase>,
    by_id: Mutex<HashMap<u32, Arc<Handle>>>,
    /// Prepared statements they hold.
    pub(crate) statements: AtomicUsize,
    /// Rows their cursors keep.
    pub(crate) cursor_bytes: AtomicU64,
    /// Blocks of the node's disk those take.
    pub(crate) cursor_blocks: Arc<AtomicU32>,
    /// What their sleeping sessions hold.
    asleep_bytes: AtomicU64,
    /// Everything they hold in memory: see [`Share`].
    memory: AtomicU64,
    /// Commands they sent.
    pub(crate) questions: AtomicU64,
    pub(crate) since: Instant,
    limits: Limits,
}

/// What the connections of one database may hold together, in bytes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Commands until their statement is over, parameters sent ahead, statements' types, cursors'
    /// buffers, and what sessions keep, awake or asleep.
    pub memory: u64,
    /// Sleeping sessions alone.
    pub asleep: u64,
    /// Cursors' rows, on disk.
    pub cursors: u64,
}

/// Every database with a connection or loaded. An entry goes with the last who holds it.
pub(crate) struct ByDatabase {
    all: Mutex<HashMap<String, Weak<Connections>>>,
    limits: Limits,
    /// Databases move between nodes, and their connections may be on several.
    pub cluster: AtomicBool,
}

impl ByDatabase {
    pub fn new(limits: Limits) -> ByDatabase {
        ByDatabase { all: Mutex::default(), limits, cluster: AtomicBool::new(false) }
    }

    pub fn of(self: &Arc<Self>, db: &str) -> Arc<Connections> {
        let mut map = self.all.lock();
        if let Some(c) = map.get(db).and_then(Weak::upgrade) {
            return c;
        }
        let c = Arc::new(Connections { db: db.to_string(), all: Arc::downgrade(self), by_id: Mutex::default(), statements: AtomicUsize::new(0), cursor_bytes: AtomicU64::new(0), cursor_blocks: Arc::default(), asleep_bytes: AtomicU64::new(0), memory: AtomicU64::new(0), questions: AtomicU64::new(0), since: Instant::now(), limits: self.limits });
        map.insert(db.to_string(), Arc::downgrade(&c));
        c
    }

    pub fn get(&self, db: &str) -> Option<Arc<Connections>> {
        self.all.lock().get(db)?.upgrade()
    }

    pub fn all(&self) -> Vec<Arc<Connections>> {
        self.all.lock().values().filter_map(Weak::upgrade).collect()
    }

    /// Connections to every database.
    pub fn connections(&self) -> usize {
        self.all().iter().map(|c| c.count()).sum()
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        if let Some(all) = self.all.upgrade() {
            let mut map = all.all.lock();
            // Somebody may have made a new one meanwhile.
            if map.get(&self.db).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&self.db);
            }
        }
    }
}

/// Bytes counted in a database's memory, until this is dropped.
pub(crate) struct Share {
    of: Arc<Connections>,
    n: u64,
}

impl Share {
    pub fn new(of: &Arc<Connections>) -> Share {
        Share { of: of.clone(), n: 0 }
    }

    /// It is `n` bytes now. `false`: there is no room for them, and nothing changed.
    #[must_use]
    pub fn set(&mut self, n: usize) -> bool {
        let (n, memory) = (n as u64, &self.of.memory);
        if n > self.n {
            if !self.of.take(n - self.n, false) {
                return false;
            }
        } else {
            memory.fetch_sub(self.n - n, Ordering::Relaxed);
        }
        self.n = n;
        true
    }

    pub fn full(&self) -> SqlError {
        SqlError::new(1041, "HY000", format!("Out of memory: the connections of this database hold over {} MB of commands, parameters, variables, prepared statements and cursors", self.of.limits.memory >> 20))
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.of.memory.fetch_sub(self.n, Ordering::Relaxed);
    }
}

/// Why a connection is being closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Killed,
    Shutdown,
}

pub(crate) struct Handle {
    pub id: u32,
    /// COM_CHANGE_USER changes it.
    pub user: Mutex<String>,
    pub close: CancellationToken,
    /// Its session holds the database open.
    pub awake: AtomicBool,
    /// Its session, asleep since then.
    pub asleep: Mutex<Option<(Instant, Arc<Asleep>)>>,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    /// Ends the statement that runs.
    interrupt: Option<Interrupt>,
    why: Option<Why>,
}

impl Handle {
    /// What a statement about to run is interrupted by; `None` when it is over.
    pub fn runs(&self, interrupt: Option<Interrupt>) {
        self.now.lock().interrupt = interrupt;
    }

    pub fn why(&self) -> Option<Why> {
        self.now.lock().why
    }

    pub fn shut(&self, why: Why) {
        let mut now = self.now.lock();
        now.why.get_or_insert(why);
        if let Some(i) = &now.interrupt {
            i();
        }
        drop(now);
        self.close.cancel();
    }
}

impl Connections {
    /// Count `n` bytes of cursors' rows; whether they are still few enough.
    pub(crate) fn cursor_grows(&self, n: u64) -> bool {
        self.cursor_bytes.fetch_add(n, Ordering::Relaxed) + n <= self.limits.cursors
    }

    pub(crate) fn most_cursor_bytes(&self) -> u64 {
        self.limits.cursors
    }

    /// Count `n` bytes more. `false`: that is over the limit, and they are counted only if they `must` be.
    pub(crate) fn take(&self, n: u64, must: bool) -> bool {
        let fits = self.memory.fetch_add(n, Ordering::Relaxed) + n <= self.limits.memory;
        if !fits && !must {
            self.memory.fetch_sub(n, Ordering::Relaxed);
        }
        fits
    }

    pub(crate) fn give(&self, n: u64) {
        self.memory.fetch_sub(n, Ordering::Relaxed);
    }

    /// Whether others of the database's connections may be on another node.
    pub(crate) fn elsewhere(&self) -> bool {
        self.all.upgrade().is_some_and(|a| a.cluster.load(Ordering::Relaxed))
    }

    /// Whose connection this is.
    pub(crate) fn user(&self, id: u32) -> Option<String> {
        Some(self.by_id.lock().get(&id)?.user.lock().clone())
    }

    pub(crate) fn sleeping(&self) -> usize {
        self.by_id.lock().values().filter(|h| h.asleep.lock().is_some()).count()
    }

    /// Every session that sleeps, and for how long.
    pub fn asleep(&self) -> Vec<(Duration, Arc<Asleep>)> {
        let all = self.by_id.lock();
        all.values().filter_map(|h| h.asleep.lock().as_ref().map(|(since, a)| (since.elapsed(), a.clone()))).collect()
    }

    /// Close a connection. `false`: there is none of this id.
    pub fn kill(&self, id: u32) -> bool {
        let Some(h) = self.by_id.lock().get(&id).cloned() else { return false };
        h.shut(Why::Killed);
        true
    }

    /// Close the connections of everybody or one user, all or just those whose session is awake.
    pub(crate) fn shut(&self, user: Option<&str>, awake: bool, why: Why) {
        let some: Vec<_> = self.by_id.lock().values().filter(|h| user.is_none_or(|u| *h.user.lock() == u) && (!awake || h.awake.load(Ordering::SeqCst))).cloned().collect();
        some.iter().for_each(|h| h.shut(why));
    }

    pub fn count(&self) -> usize {
        self.by_id.lock().len()
    }

    /// `None`: the database has `max` connections already, or one with this id.
    pub(crate) fn add(self: &Arc<Self>, id: u32, user: &str, close: CancellationToken, max: usize) -> Option<Entry> {
        let mut map = self.by_id.lock();
        if map.len() >= max || map.contains_key(&id) {
            return None;
        }
        let handle = Arc::new(Handle { id, user: Mutex::new(user.to_string()), close, awake: AtomicBool::new(false), asleep: Mutex::default(), now: Mutex::default() });
        map.insert(id, handle.clone());
        drop(map);
        Some(Entry { handle, of: self.clone() })
    }
}

/// A session asleep: a small value, counted among its database's.
pub struct Asleep {
    state: Box<[u8]>,
    bytes: u64,
    of: Arc<Connections>,
}

impl Asleep {
    /// What [`crate::Session::sleep`] made.
    pub fn state(&self) -> &[u8] {
        &self.state
    }

    /// `more`: bytes the connection keeps for it beside its state.
    pub(crate) fn new(state: Vec<u8>, more: usize, of: &Arc<Connections>) -> Asleep {
        let bytes = (state.len() + more) as u64;
        of.asleep_bytes.fetch_add(bytes, Ordering::Relaxed);
        of.take(bytes, true);
        Asleep { state: state.into(), bytes, of: of.clone() }
    }

    /// Whether all of the database's together hold more than they may.
    pub(crate) fn too_much(&self) -> bool {
        self.of.asleep_bytes.load(Ordering::Relaxed) > self.of.limits.asleep
    }
}

impl Drop for Asleep {
    fn drop(&mut self) {
        self.of.asleep_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
        self.of.memory.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// A connection's place among them, for as long as it lives.
pub(crate) struct Entry {
    pub handle: Arc<Handle>,
    pub of: Arc<Connections>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.of.by_id.lock().remove(&self.handle.id);
    }
}
