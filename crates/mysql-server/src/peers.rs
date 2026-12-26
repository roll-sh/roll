//! The connections of each database this node serves: their limits, their end, and their sessions
//! while these sleep.

use crate::engine::Interrupt;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
    /// What their sleeping sessions hold.
    asleep_bytes: AtomicU64,
}

/// Every database with a connection or loaded. An entry goes with the last who holds it.
#[derive(Default)]
pub(crate) struct ByDatabase(Mutex<HashMap<String, Weak<Connections>>>);

impl ByDatabase {
    pub fn of(self: &Arc<Self>, db: &str) -> Arc<Connections> {
        let mut map = self.0.lock();
        if let Some(c) = map.get(db).and_then(Weak::upgrade) {
            return c;
        }
        let c = Arc::new(Connections { db: db.to_string(), all: Arc::downgrade(self), by_id: Mutex::default(), statements: AtomicUsize::new(0), cursor_bytes: AtomicU64::new(0), asleep_bytes: AtomicU64::new(0) });
        map.insert(db.to_string(), Arc::downgrade(&c));
        c
    }

    pub fn get(&self, db: &str) -> Option<Arc<Connections>> {
        self.0.lock().get(db)?.upgrade()
    }

    pub fn all(&self) -> Vec<Arc<Connections>> {
        self.0.lock().values().filter_map(Weak::upgrade).collect()
    }

    /// Connections to every database.
    pub fn connections(&self) -> usize {
        self.all().iter().map(|c| c.count()).sum()
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        if let Some(all) = self.all.upgrade() {
            let mut map = all.0.lock();
            // Somebody may have made a new one meanwhile.
            if map.get(&self.db).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&self.db);
            }
        }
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
    of: Arc<Connections>,
}

impl Asleep {
    /// What [`crate::Session::sleep`] made.
    pub fn state(&self) -> &[u8] {
        &self.state
    }

    pub(crate) fn new(state: Vec<u8>, of: &Arc<Connections>) -> Asleep {
        of.asleep_bytes.fetch_add(state.len() as u64, Ordering::Relaxed);
        Asleep { state: state.into(), of: of.clone() }
    }

    /// Whether all of the database's together hold more than `max`.
    pub(crate) fn too_much(&self, max: u64) -> bool {
        self.of.asleep_bytes.load(Ordering::Relaxed) > max
    }
}

impl Drop for Asleep {
    fn drop(&mut self) {
        self.of.asleep_bytes.fetch_sub(self.state.len() as u64, Ordering::Relaxed);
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
