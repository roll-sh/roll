//! Memory and disk that statements work in. Both are parts of budgets with bounds for the node, for an
//! owner's databases together and for one database (crate `budget`): the memory is the one everything a
//! client makes the node hold counts in ([`Room`]), the disk is [`Work`]'s. A statement takes its part in
//! steps, so that a row costs no lock, and gives it back when it is over. An operator that can goes to
//! disk before a limit is met; one that can't fails its statement.

use super::place::All;
use super::turns::{self, Turns};
use crate::api::Killer;
use crate::kept::{Room, no_memory};
use budget::{Hold, Share, Who};
use mysql_types::{Error, Host, Result, Row, Value};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::RuntimeFlavor;

#[derive(Clone, Debug)]
pub struct WorkOptions {
    /// Where files go. They have no names there, so that a crash leaves none.
    pub dir: PathBuf,
    /// Bytes of all of them.
    pub disk: Share,
    /// A statement that keeps this much goes to disk with more.
    pub statement_memory: usize,
    /// The most a statement gets for what can't go to disk.
    pub statement_most: usize,
    /// The longest a statement may work at being bound and planned, whatever it is: `max_execution_time` is for SELECT
    /// alone, and is nothing by default.
    pub binding: Duration,
    pub statement_disk: u64,
}

impl WorkOptions {
    pub fn new(dir: impl Into<PathBuf>) -> WorkOptions {
        let disk = Share { node: 64 << 30, owner: 24 << 30, database: 24 << 30 };
        WorkOptions { dir: dir.into(), disk, statement_memory: 32 << 20, statement_most: 256 << 20, binding: Duration::from_secs(300), statement_disk: 16 << 30 }
    }
}

/// One a node.
pub struct Work {
    pub(super) options: WorkOptions,
    disk: Arc<budget::Budget>,
    /// What statements hold of the memory now.
    memory: AtomicUsize,
    turns: Turns,
}

impl Work {
    /// An error if no file can be made in the directory: without one, a statement that has to go to disk
    /// would fail when it does.
    pub fn new(options: WorkOptions) -> io::Result<Arc<Work>> {
        tempfile::tempfile_in(&options.dir).map_err(|e| io::Error::new(e.kind(), format!("roll mysql's statements need a directory for their temporary files: {}: {e}", options.dir.display())))?;
        Ok(Arc::new(Work { disk: budget::Budget::new(options.disk), options, memory: AtomicUsize::new(0), turns: Turns::of_node() }))
    }

    pub fn options(&self) -> &WorkOptions {
        &self.options
    }

    /// The node's, of long calls.
    pub fn turns(&self) -> &Turns {
        &self.turns
    }

    /// What statements hold now: bytes in memory, and on disk.
    pub fn used(&self) -> (usize, u64) {
        (self.memory.load(Relaxed), self.disk.held() as u64)
    }
}

/// Memory is taken in steps of so much, and disk.
const STEP: usize = 256 << 10;
const DISK_STEP: usize = 4 << 20;

/// One statement's share.
pub struct Budget {
    pub(super) work: Arc<Work>,
    room: Option<Arc<dyn Room>>,
    /// What its operators keep.
    memory: AtomicUsize,
    disk: AtomicU64,
    /// What was taken for it, at least as much.
    taken: Mutex<(Option<Hold>, Option<Hold>)>,
    has: AtomicUsize,
    has_disk: AtomicU64,
    /// Little is left for its database: whoever can goes to disk.
    short: AtomicBool,
    /// The statement's, whose place in the memory this is a part of.
    pub(super) killer: Killer,
    /// The database's: what all of its statements hold, and who waits off the worker threads.
    database: Option<(All, Arc<Turns>)>,
}

impl Budget {
    pub fn new(work: Arc<Work>, room: Option<Arc<dyn Room>>) -> Arc<Budget> {
        Budget::with(work, room, Killer::default(), None)
    }

    /// A part of what the killer's statement may take.
    pub fn of(engine: &crate::engine::Engine, killer: &Killer) -> Arc<Budget> {
        Budget::with(engine.work.clone(), killer.room(engine), killer.clone(), Some((engine.held.clone(), engine.turns.clone())))
    }

    /// The store asks the running statement for the room of large values before it reads them.
    pub fn reads(engine: &crate::engine::Engine, killer: &Killer) -> kv_store::Reads {
        // (Not the engine itself: its database has the transaction.)
        let (work, room, killer) = (engine.work.clone(), killer.room(engine), killer.clone());
        let database = (engine.held.clone(), engine.turns.clone());
        kv_store::Reads(Arc::new(move |bytes| {
            let mut c = Charge::new(&Budget::with(work.clone(), room.clone(), killer.clone(), Some(database.clone())));
            c.add(bytes)?;
            Ok(Box::new(c))
        }))
    }

    fn with(work: Arc<Work>, room: Option<Arc<dyn Room>>, killer: Killer, database: Option<(All, Arc<Turns>)>) -> Arc<Budget> {
        Arc::new(Budget { work, room, memory: AtomicUsize::new(0), disk: AtomicU64::new(0), taken: Mutex::default(), has: AtomicUsize::new(0), has_disk: AtomicU64::new(0), short: AtomicBool::new(false), killer, database })
    }

    /// So much more, or nothing and an error.
    pub(crate) fn take(&self, bytes: usize) -> Result<()> {
        let mine = self.memory.fetch_add(bytes, Relaxed) + bytes;
        let most = self.work.options.statement_most;
        let full = if mine > most {
            Err(Error::new(1041, format!("Out of memory; the statement needs more than the {} MB one may have", most >> 20)))
        } else if mine > self.has.load(Relaxed) {
            self.grow(mine)
        } else {
            Ok(())
        };
        if full.is_err() {
            self.memory.fetch_sub(bytes, Relaxed);
        }
        full
    }

    pub(crate) fn give(&self, bytes: usize) {
        let left = self.memory.fetch_sub(bytes, Relaxed) - bytes;
        if self.has.load(Relaxed) > left + 16 * STEP {
            self.shrink();
        }
    }

    /// Have room for `bytes` in all.
    fn grow(&self, bytes: usize) -> Result<()> {
        let mut taken = self.taken.lock().unwrap();
        let has = self.has.load(Relaxed);
        if bytes <= has {
            return Ok(());
        }
        let mut now = bytes.next_multiple_of(STEP);
        if let Some(room) = &self.room {
            let hold = taken.0.get_or_insert_with(|| room.hold());
            let place = self.killer.place();
            let all = self.database.as_ref().map(|(all, _)| all);
            if place.grow(hold, now - has, all).is_err() {
                now = bytes;
                if let Err(full) = place.grow(hold, now - has, all) {
                    let waited = !place.can_begin_again() && match &self.database {
                        Some((statements, turns)) => {
                            // What is kept for it beside what it has is for others, or two could wait for just that of each other.
                            place.keeps_no_more();
                            let (mut waits, mut alone) = (turns.line.middle(), false);
                            let got = || place.grow(hold, now - has, all).is_ok() || {
                                alone = !waits.may(place.holds(), now - has, hold, statements.load(Relaxed));
                                alone
                            };
                            let began = Instant::now();
                            let got = turns::until(turns, &self.work.turns, &self.killer, place.patience_midway(), got);
                            place.has_waited_midway(began.elapsed());
                            got? && !alone
                        }
                        None => false,
                    };
                    if !waited {
                        return Err(no_memory(full));
                    }
                }
            }
            self.short.store(hold.is_short(), Relaxed);
        }
        self.has.store(now, Relaxed);
        self.work.memory.fetch_add(now - has, Relaxed);
        Ok(())
    }

    /// Much was given up: went to disk, say.
    #[cold]
    fn shrink(&self) {
        let mut taken = self.taken.lock().unwrap();
        let (now, has) = (self.memory.load(Relaxed).next_multiple_of(STEP), self.has.load(Relaxed));
        if now < has {
            if let Some(hold) = &mut taken.0 {
                self.killer.place().give(hold, has - now, self.database.as_ref().map(|(all, _)| all));
                self.short.store(hold.is_short(), Relaxed);
            }
            self.has.store(now, Relaxed);
            self.work.memory.fetch_sub(has - now, Relaxed);
        }
    }

    fn grow_disk(&self, bytes: u64) -> bool {
        let mut taken = self.taken.lock().unwrap();
        let has = self.has_disk.load(Relaxed);
        if bytes <= has {
            return true;
        }
        let now = bytes.next_multiple_of(DISK_STEP as u64);
        let hold = taken.1.get_or_insert_with(|| self.work.disk.nothing(&self.room.as_ref().map_or_else(|| Who::new("", ""), |r| r.who())));
        let Some(got) = [now, bytes].into_iter().find(|n| hold.grow((n - has) as usize).is_ok()) else { return false };
        self.has_disk.store(got, Relaxed);
        true
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        let has = self.has.load(Relaxed);
        self.work.memory.fetch_sub(has, Relaxed);
        if let Some(hold) = &mut self.taken.lock().unwrap().0 {
            self.killer.place().give(hold, has, self.database.as_ref().map(|(all, _)| all));
        }
    }
}

/// An operator keeps too little to be worth a file, also when others have most of the memory: when there is none left
/// at all, the statement waits.
const LEAST: usize = 2 << 20;

/// What one operator keeps in memory, for as long as it does: dropped, it is given back.
pub struct Charge {
    pub(super) budget: Arc<Budget>,
    bytes: usize,
}

impl Charge {
    pub fn new(budget: &Arc<Budget>) -> Charge {
        Charge { budget: budget.clone(), bytes: 0 }
    }

    pub fn add(&mut self, bytes: usize) -> Result<()> {
        self.budget.take(bytes)?;
        self.bytes += bytes;
        Ok(())
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// A row whose texts are its own: it was made here, or taken in by [`Charge::keep`] before.
    pub fn row(&mut self, row: &[Value]) -> Result<()> {
        self.add(row_size(row))
    }

    /// The same of a row that stays when its batch is gone. **Whoever keeps rows takes them in by this**: a text that was read
    /// is a part of the block it was read from, and would keep all of that (`tests/kept.rs`). A sort does it by [`super::near`].
    pub fn keep(&mut self, row: &mut [Value]) -> Result<()> {
        row.iter_mut().for_each(own_short);
        self.row(row)
    }

    /// It is time to go to disk with what this operator keeps.
    pub fn is_full(&self) -> bool {
        let (o, b) = (&self.budget.work.options, &self.budget);
        self.bytes >= LEAST.min(o.statement_memory) && (b.memory.load(Relaxed) >= o.statement_memory || b.short.load(Relaxed))
    }

    pub fn give(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        self.budget.give(bytes);
    }

    pub fn clear(&mut self) {
        self.give(self.bytes);
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.clear();
    }
}

/// What evaluation takes of its statement: crate `mysql_types`, "work". It lives as long as the last value
/// that was made in it.
pub(crate) struct Evaluation {
    budget: Arc<Budget>,
    killer: Killer,
    /// The database's; the node's are [`Work`]'s.
    turns: Arc<Turns>,
    /// When others last had the thread.
    given: Mutex<Instant>,
    /// What has been done since the last call began that isn't worth an error.
    short: Mutex<Option<Duration>>,
}

/// With so much done such a call isn't a short one any more. What it waited doesn't count: beside many others that's more than it works.
/// (16 MB take a function up to a second.)
pub(super) const SHORT_CALL: Duration = Duration::from_secs(1);

impl Evaluation {
    pub fn new(budget: Arc<Budget>, killer: Killer, turns: Arc<Turns>) -> Evaluation {
        Evaluation { budget, killer, turns, given: Mutex::new(Instant::now()), short: Mutex::new(None) }
    }

    /// Whatever else this worker thread has to do goes on on another one, and this one keeps the call.
    fn give_way(&self) -> Result<()> {
        self.killer.listen()?;
        if tokio::runtime::Handle::try_current().is_ok_and(|h| h.runtime_flavor() == RuntimeFlavor::MultiThread) {
            self.killer.place().long();
            tokio::task::block_in_place(|| {
                // For the other thread to begin: without it this one would take the work back.
                std::thread::sleep(Duration::from_micros(50));
                turns::next(&self.turns, &self.budget.work.turns, &self.killer)
            })?;
        }
        self.rested();
        Ok(())
    }

    /// The same of a call that isn't worth an error: with too many waiting, a statement begins again if it can wait then. If not it's one
    /// more, and with far too many it goes on without a turn.
    fn give_way_if_there_is_room(&self) -> Result<()> {
        let (turn, place) = (self.give_way(), self.killer.place());
        if !matches!(&turn, Err(e) if e.code == 1041) {
            return turn;
        }
        // (Who hears that may take it for a value that isn't known beforehand, and go on. Then the next call says it again.)
        place.is_short(true);
        if place.can_wait() {
            return turn;
        }
        if !place.is_without() {
            place.goes_without();
            return self.give_way_if_there_is_room();
        }
        self.rested();
        Ok(())
    }
}

impl Host for Evaluation {
    fn take(&self, bytes: usize) -> Result<()> {
        self.budget.take(bytes)
    }

    fn give(&self, bytes: usize) {
        self.budget.give(bytes);
    }

    fn taken(&self) -> usize {
        self.budget.memory.load(Relaxed)
    }

    fn tick(&self) -> Result<()> {
        self.killer.check()?;
        let held = self.given.lock().unwrap().elapsed();
        if held < turns::HOLD {
            return Ok(());
        }
        let is_short = self.short.lock().unwrap().as_mut().is_some_and(|done| {
            *done += held;
            *done < SHORT_CALL
        });
        if is_short || self.killer.place().is_without() {
            self.give_way_if_there_is_room()
        } else {
            self.give_way()
        }
    }

    fn aside_if_there_is_room(&self) -> Result<()> {
        *self.short.lock().unwrap() = Some(Duration::ZERO);
        self.give_way_if_there_is_room()
    }

    fn aside(&self) -> Result<()> {
        *self.short.lock().unwrap() = None;
        self.killer.place().is_short(false);
        self.give_way()
    }

    fn rested(&self) {
        *self.given.lock().unwrap() = Instant::now();
    }
}

/// The same of a file.
pub struct DiskCharge {
    pub(super) budget: Arc<Budget>,
    bytes: u64,
}

impl DiskCharge {
    pub fn new(budget: &Arc<Budget>) -> DiskCharge {
        DiskCharge { budget: budget.clone(), bytes: 0 }
    }

    pub fn add(&mut self, bytes: u64) -> Result<()> {
        let o = &self.budget.work.options;
        self.bytes += bytes;
        let mine = self.budget.disk.fetch_add(bytes, Relaxed) + bytes;
        if mine > o.statement_disk || mine > self.budget.has_disk.load(Relaxed) && !self.budget.grow_disk(mine) {
            return Err(Error::new(1114, "The table '#sql' is full: the statement's temporary rows need more disk than there is for them"));
        }
        Ok(())
    }
}

impl Drop for DiskCharge {
    fn drop(&mut self) {
        self.budget.disk.fetch_sub(self.bytes, Relaxed);
    }
}

/// A text shorter than this keeps more than four times itself, if it's a part of a block (32 KB). A longer one stays as it is.
const SHORT: usize = 8 << 10;

/// A short text in memory of its own, for as long as it is kept.
pub fn own_short(v: &mut Value) {
    if let Value::Bytes(b) = v
        && (1..SHORT).contains(&b.len())
    {
        *b = bytes::Bytes::copy_from_slice(b);
    }
}

pub fn row_size(row: &[Value]) -> usize {
    size_of::<Row>() + std::mem::size_of_val(row) + row.iter().map(Value::heap_size).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Of(Arc<budget::Budget>, Who);

    impl Room for Of {
        fn hold(&self) -> Hold {
            self.0.nothing(&self.1)
        }
        fn who(&self) -> Who {
            self.1.clone()
        }
    }

    /// Two of one database, which may have 300 MB: each has 100, 50 more are kept for it, and it asks for 60 at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_who_wait_dont_keep_from_each_other_what_was_kept_for_them() {
        const MB: usize = 1 << 20;
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        let room: Arc<dyn Room> = Arc::new(Of(budget::Budget::new(Share { node: 2048 * MB, owner: 512 * MB, database: 300 * MB }), Who::new("a", "a")));
        let (all, turns) = (All::default(), Arc::new(Turns::default()));
        let both = [(); 2].map(|()| {
            let killer = Killer::default();
            let budget = Budget::with(work.clone(), Some(room.clone()), killer.clone(), Some((all.clone(), turns.clone())));
            killer.place().begin(false, &all);
            let mut has = Charge::new(&budget);
            has.add(100 * MB).unwrap();
            let mut kept = room.hold();
            kept.grow(50 * MB).unwrap();
            killer.place().keep(kept, &all);
            killer.place().no_way_back();
            (has, killer)
        });
        let began = Instant::now();
        let both = both.map(|(mut has, killer)| {
            tokio::spawn(async move {
                let got = has.add(60 * MB);
                drop(has);
                killer.place().over();
                got
            })
        });
        for one in both {
            one.await.unwrap().unwrap_or_else(|e| panic!("{} after {:?}", e.message, began.elapsed()));
        }
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        assert_eq!((all.load(Relaxed), room.hold().of_database().1), (0, 0));
    }

    /// One has a turn for its long calls and waits for memory in the middle of its work. Another has that memory, and waits for
    /// a turn. (The database's fifteen other turns are taken by who computes for long.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn who_waits_for_memory_keeps_no_turn_from_who_has_it() {
        const MB: usize = 1 << 20;
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        let room: Arc<dyn Room> = Arc::new(Of(budget::Budget::new(Share { node: 2048 * MB, owner: 512 * MB, database: 300 * MB }), Who::new("a", "a")));
        let (all, turns, node) = (All::default(), Arc::new(Turns::default()), Turns::of_node());
        let cores = budget::cores::Cores::new(4);
        let mut others = vec![];
        for _ in 0..15 {
            others.push(crate::exec::turns::place(&turns, &node, &Who::new("a", "a"), Duration::from_secs(1)).await.unwrap());
        }
        let statement = |mb: usize| {
            let killer = Killer::default();
            killer.computes(cores.runs(&Who::new("a", "a")));
            let budget = Budget::with(work.clone(), Some(room.clone()), killer.clone(), Some((all.clone(), turns.clone())));
            killer.place().begin(false, &all);
            killer.place().long();
            let mut has = Charge::new(&budget);
            has.add(mb * MB).unwrap();
            killer.place().no_way_back();
            (has, killer)
        };
        let ((mut a, of_a), (b, of_b)) = (statement(100), statement(150));
        assert!(of_a.place().take_turn(&turns, &node, &of_a).await.unwrap());
        let began = Instant::now();
        let waits = tokio::spawn(async move {
            let got = a.add(100 * MB);
            let took = began.elapsed();
            drop(a);
            of_a.place().over();
            (got.map_err(|e| e.message), took)
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        // It goes on with its work when it has a turn, and is over soon.
        let turn = of_b.place().take_turn(&turns, &node, &of_b).await.unwrap();
        let had = began.elapsed();
        drop(b);
        of_b.place().over();
        let (got, took) = waits.await.unwrap();
        assert!(got.is_ok() && took < Duration::from_secs(3), "the one who has the memory had a turn ({turn}) after {had:?}, and the one who waited for it: {got:?} after {took:?}");
    }

    #[test]
    fn statements_take_steps_of_what_their_database_may_have() {
        const MB: usize = 1 << 20;
        let dir = tempfile::tempdir().unwrap();
        let work = Work::new(WorkOptions { statement_disk: 9 * MB as u64, ..WorkOptions::new(dir.path()) }).unwrap();
        let all = budget::Budget::new(Share { node: 64 * MB, owner: 12 * MB, database: 8 * MB });
        let statement = |owner: &str, db: &str| Budget::new(work.clone(), Some(Arc::new(Of(all.clone(), Who::new(owner, db)))));
        let (one, two, three) = (statement("a", "1"), statement("a", "1"), statement("a", "2"));
        let (mut x, mut y, mut z) = (Charge::new(&one), Charge::new(&two), Charge::new(&three));
        x.add(100).unwrap();
        assert_eq!((all.held(), work.used()), (STEP, (STEP, 0)));
        x.add(4 * MB).unwrap();
        assert!(!x.is_full());
        y.add(2 * MB).unwrap();
        // A quarter of the database's is left: time to go to disk, and what does gives its part back.
        assert!(y.is_full());
        assert_eq!(y.add(2 * MB).unwrap_err().code, 1041);
        x.clear();
        assert!(y.add(0).is_ok() && y.add(MB).is_ok());
        // Their owner has as much as both databases may have.
        z.add(8 * MB - STEP).unwrap();
        assert_eq!(Charge::new(&statement("a", "3")).add(3 * MB).unwrap_err().code, 1041);
        assert!(Charge::new(&statement("b", "4")).add(3 * MB).is_ok());
        let mut file = DiskCharge::new(&one);
        file.add(5 * MB as u64).unwrap();
        assert_eq!(work.used().1, 8 * MB as u64);
        assert_eq!(file.add(5 * MB as u64).unwrap_err().code, 1114);
        drop((x, y, z, file, one, two, three));
        assert_eq!((all.held(), work.used()), (0, (0, 0)));
        assert!(Work::new(WorkOptions::new(dir.path().join("not there"))).is_err());
    }
}
