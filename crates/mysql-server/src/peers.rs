//! The connections of each database this node serves: their limits, their end, and their sessions
//! while these sleep.

use crate::engine::{Interrupt, SqlError};
use budget::{Budget, Full, Hold, Who};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::time::Instant as Until;
use tokio_util::sync::CancellationToken;

/// One database's connections on this node.
pub struct Connections {
    db: String,
    all: Weak<ByDatabase>,
    by_id: Mutex<HashMap<u32, Arc<Handle>>>,
    /// Prepared statements they hold.
    pub(crate) statements: AtomicUsize,
    /// The database and who pays for it, as the last login or waking had it.
    who: Mutex<Who>,
    /// When somebody last said who pays.
    heard: Mutex<Option<Instant>>,
    budgets: Arc<Budgets>,
    /// A quarter of the database's memory, for the packets of its large commands: made for the first of them.
    packets: OnceLock<Arc<Budget>>,
    // (No line for a look at the users: whoever wants one is in one question with all the others, `together.rs`.)
    /// Commands they sent.
    pub(crate) questions: AtomicU64,
    pub(crate) since: Instant,
}

/// What the node gives its connections: each has a bound for the node, for one owner's databases
/// together and for one database.
pub(crate) struct Budgets {
    /// Bytes of commands until their statement is over, parameters sent ahead, statements' types, rows
    /// on their way to clients and in cursors' buffers, what awake sessions keep, and what the engine
    /// works with.
    pub memory: Arc<Budget>,
    /// Bytes of sleeping sessions: apart, so that they never take what others work with.
    pub asleep: Arc<Budget>,
    /// Blocks of cursors' rows on the disk.
    pub cursors: Arc<Budget>,
    pub connections: Arc<Budget>,
}

/// Every database with a connection or loaded. An entry goes with the last who holds it.
pub(crate) struct ByDatabase {
    all: Mutex<HashMap<String, Weak<Connections>>>,
    budgets: Arc<Budgets>,
    /// Databases move between nodes, and their connections may be on several.
    pub cluster: AtomicBool,
}

impl ByDatabase {
    pub fn new(budgets: Budgets) -> ByDatabase {
        ByDatabase { all: Mutex::default(), budgets: Arc::new(budgets), cluster: AtomicBool::new(false) }
    }

    /// `who`, if it is known here: whoever pays for the database.
    pub fn of(self: &Arc<Self>, db: &str, who: Option<Who>) -> Arc<Connections> {
        let mut map = self.all.lock();
        if let Some(c) = map.get(db).and_then(Weak::upgrade) {
            c.belongs_to(who);
            return c;
        }
        let heard = who.is_some().then(Instant::now);
        let c = Arc::new(Connections { db: db.to_string(), all: Arc::downgrade(self), by_id: Mutex::default(), statements: AtomicUsize::new(0), who: Mutex::new(who.unwrap_or_else(|| Who::new(db, db))), heard: Mutex::new(heard), budgets: self.budgets.clone(), packets: OnceLock::new(), questions: AtomicU64::new(0), since: Instant::now() });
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

/// Many at a time leave no room behind that nobody needs.
pub(crate) fn shrink<V>(map: &mut HashMap<String, V>) {
    if map.capacity() > 64 && map.len() < map.capacity() / 8 {
        map.shrink_to(map.len() * 2);
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        if let Some(all) = self.all.upgrade() {
            let mut map = all.all.lock();
            // Somebody may have made a new one meanwhile.
            if map.get(&self.db).is_some_and(|w| w.strong_count() == 0) {
                map.remove(&self.db);
                shrink(&mut map);
            }
        }
    }
}

/// Bytes counted in the node's memory for a database, until this is dropped. While there are none it is two
/// words: every sleeping connection has some of these.
pub(crate) struct Counted {
    of: Arc<Connections>,
    hold: Option<Box<Hold>>,
}

/// Only so many wait in a budget's queue, and one more is refused at once: it asks again after this long.
const AGAIN: Duration = Duration::from_millis(250);

impl Counted {
    /// `n` bytes at least, as soon as there is room for them.
    pub async fn wait(&mut self, n: usize, until: Until) -> Result<(), Full> {
        let hold = self.hold.get_or_insert_with(|| Box::new(self.of.hold()));
        // There never will be.
        if n > hold.of_database().0 {
            return Err(Full::Database);
        }
        if let Some(more) = n.checked_sub(hold.size()).filter(|more| *more > 0) {
            loop {
                match hold.wait_more(more, until).await {
                    Ok(more) => {
                        hold.join(more);
                        break;
                    }
                    Err(_) if Until::now() < until => tokio::time::sleep(AGAIN).await,
                    Err(full) => return Err(full),
                }
            }
        }
        Ok(())
    }

    /// A place among the packets of the database's large commands: of no size if it didn't come free.
    pub async fn turn(&self, n: usize, until: Until) -> Hold {
        let all = self.of.packets.get_or_init(|| {
            let quarter = (self.of.hold().of_database().0 / 4).max(1);
            // (Each of its connections may wait.)
            Budget::of_one(quarter, self.of.budgets.connections.share().database)
        });
        let who = Who::new(&self.of.db, &self.of.db);
        all.wait(&who, n.min(all.share().database), until).await.unwrap_or_else(|_| all.nothing(&who))
    }

    /// It is `n` bytes now, or stays what it was if there is no room for so many.
    pub fn set(&mut self, n: usize) -> Result<(), Full> {
        if n == 0 {
            self.hold = None;
            return Ok(());
        }
        let hold = self.hold.get_or_insert_with(|| Box::new(self.of.hold()));
        match n.checked_sub(hold.size()) {
            Some(more) => hold.grow(more),
            None => {
                hold.shrink_to(n);
                Ok(())
            }
        }
    }
}

pub(crate) fn no_memory(full: Full) -> SqlError {
    SqlError::new(1041, "HY000", format!("Out of memory: {full}"))
}

/// Why a connection is being closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Killed,
    Shutdown,
}

pub(crate) struct Handle {
    pub id: u32,
    /// The name, and the account's id. COM_CHANGE_USER changes them.
    pub user: Mutex<(String, u64)>,
    pub close: CancellationToken,
    /// Its session holds the database open, since the round of this number ([`crate::Lease::round`]). 0: it doesn't.
    pub awake: AtomicU32,
    /// Its session, asleep since then.
    pub asleep: Mutex<Option<(Instant, Arc<Asleep>)>>,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    /// Ends the statement that runs.
    interrupt: Option<Interrupt>,
    /// Between two commands: since the last one that asked for something.
    idle: Option<tokio::time::Instant>,
    /// And its session was to sleep, but has something open.
    holds: bool,
    why: Option<Why>,
}

impl Handle {
    /// What a statement about to run is interrupted by; `None` when it is over.
    pub fn runs(&self, interrupt: Option<Interrupt>) {
        self.now.lock().interrupt = interrupt;
    }

    pub fn idle(&self, since: Option<tokio::time::Instant>) {
        let mut now = self.now.lock();
        (now.idle, now.holds) = (since, false);
    }

    /// It can't sleep, between two commands.
    pub fn holds(&self) {
        self.now.lock().holds = true;
    }

    /// Close it if it waits for its client's next command, and has for so long, with something open. (A command
    /// that comes just then isn't begun.)
    fn shut_idle(&self, long: Duration, why: Why) {
        let mut now = self.now.lock();
        if now.holds && now.idle.is_some_and(|since| since.elapsed() >= long) {
            now.why.get_or_insert(why);
            self.close.cancel();
        }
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
    pub(crate) fn who(&self) -> Who {
        self.who.lock().clone()
    }

    /// What is held already stays counted for whom it was.
    pub(crate) fn belongs_to(&self, who: Option<Who>) {
        if let Some(who) = who {
            *self.who.lock() = who;
            *self.heard.lock() = Some(Instant::now());
        }
    }

    /// Who pays, if a login, a waking connection or one from another node said so no longer than `ago`.
    pub fn payer(&self, ago: Duration) -> Option<Who> {
        self.heard.lock().filter(|h| h.elapsed() <= ago).map(|_| self.who())
    }

    /// Nothing yet, of the node's memory.
    pub(crate) fn memory(self: &Arc<Self>) -> Counted {
        Counted { of: self.clone(), hold: None }
    }

    pub(crate) fn hold(&self) -> Hold {
        self.budgets.memory.nothing(&self.who.lock())
    }

    pub(crate) fn hold_of(&self, who: &Who) -> Hold {
        self.budgets.memory.nothing(who)
    }

    pub(crate) fn cursor_block(&self) -> Result<Hold, Full> {
        self.budgets.cursors.take(&self.who.lock(), 1)
    }

    /// Whether others of the database's connections may be on another node.
    pub(crate) fn elsewhere(&self) -> bool {
        self.all.upgrade().is_some_and(|a| a.cluster.load(Ordering::Relaxed))
    }

    /// Whose connection this is.
    pub(crate) fn user(&self, id: u32) -> Option<String> {
        Some(self.by_id.lock().get(&id)?.user.lock().0.clone())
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

    /// Close the connections of everybody or one user.
    pub(crate) fn shut(&self, user: Option<&str>, why: Why) {
        self.shut_if(why, |h| user.is_none_or(|u| h.user.lock().0 == u));
    }

    /// Close those whose session is awake, since this round or an earlier one.
    pub(crate) fn shut_awake(&self, round: u32, why: Why) {
        self.shut_if(why, |h| (1..=round).contains(&h.awake.load(Ordering::SeqCst)));
    }

    pub(crate) fn shut_if(&self, why: Why, which: impl Fn(&Handle) -> bool) {
        let some: Vec<_> = self.by_id.lock().values().filter(|h| which(h)).cloned().collect();
        some.iter().for_each(|h| h.shut(why));
    }

    /// Close those whose session is awake, holding something, and whose client says nothing for so long.
    pub(crate) fn shut_idle(&self, long: Duration, why: Why) {
        self.by_id.lock().values().filter(|h| h.awake.load(Ordering::SeqCst) > 0).for_each(|h| h.shut_idle(long, why));
    }

    pub fn count(&self) -> usize {
        self.by_id.lock().len()
    }

    /// An error if the database has `max` connections already, the account `most` (0: no limit of its
    /// own), or the node no place for one more of its owner's.
    pub(crate) fn add(self: &Arc<Self>, id: u32, (user, account): (&str, u64), close: CancellationToken, max: usize, most: usize) -> Result<Entry, SqlError> {
        let too_many = || SqlError::new(1040, "08004", "Too many connections");
        let mut map = self.by_id.lock();
        if map.len() >= max || map.contains_key(&id) {
            return Err(too_many());
        }
        few(&map, id, user, account, most)?;
        let handle = Arc::new(Handle { id, user: Mutex::new((user.to_string(), account)), close, awake: AtomicU32::new(0), asleep: Mutex::default(), now: Mutex::default() });
        let place = self.budgets.connections.take(&self.who.lock(), 1).map_err(|_| too_many())?;
        map.insert(id, handle.clone());
        drop(map);
        Ok(Entry { handle, of: self.clone(), place })
    }
}

/// Whether an account has room for the connection `id` beside its others.
fn few(all: &HashMap<u32, Arc<Handle>>, id: u32, user: &str, account: u64, most: usize) -> Result<(), SqlError> {
    if most > 0 && all.values().filter(|h| h.id != id && h.user.lock().1 == account).count() >= most {
        return Err(SqlError::new(1226, "42000", format!("User '{user}' has exceeded the 'max_user_connections' resource (current value: {most})")));
    }
    Ok(())
}

/// A session asleep: a small value.
pub struct Asleep {
    state: Box<[u8]>,
    /// `None`: there was no room for it, and its connection is to close.
    place: Option<Hold>,
}

impl Asleep {
    /// What [`crate::Session::sleep`] made.
    pub fn state(&self) -> &[u8] {
        &self.state
    }

    /// `more`: bytes the connection keeps for it beside its state.
    pub(crate) fn new(state: Vec<u8>, more: usize, of: &Arc<Connections>) -> Asleep {
        let place = of.budgets.asleep.take(&of.who.lock(), state.len() + more).ok();
        Asleep { state: state.into(), place }
    }

    /// The database's sleeping sessions, its owner's or the node's hold as much as they may.
    pub(crate) fn too_much(&self) -> bool {
        self.place.is_none()
    }
}

/// A connection's place among them, for as long as it lives.
pub(crate) struct Entry {
    pub handle: Arc<Handle>,
    pub of: Arc<Connections>,
    place: Hold,
}

impl Entry {
    /// Its place among the node's connections, which whoever carries it on from here keeps.
    pub fn take_place(&mut self) -> Hold {
        self.place.split(1)
    }

    /// The connection is somebody else's from here on, if that account may have one more.
    pub fn becomes(&self, user: &str, account: u64, most: usize) -> Result<(), SqlError> {
        let all = self.of.by_id.lock();
        *self.handle.user.lock() = (user.to_string(), account);
        few(&all, self.handle.id, user, account, most)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.of.by_id.lock().remove(&self.handle.id);
    }
}
