//! Who computes when many want to. All databases of a node share its cores with each other and with whatever else runs
//! there, and without this the share of each follows how many statements it has at work.
//!
//! **Places.** Work that takes long needs a place while it computes, and there are as many as cores. A statement has one
//! for a slice of a few milliseconds ([`Gate`], [`Timed`]); then the next goes in: of the owner who had the least lately,
//! for their plan, of that owner's database that had the least, and there who has waited longest. Nobody has to share
//! with somebody who wants nothing, so one owner alone has all of them.
//!
//! **Small work needs none.** The first [`FREE`] of a command run at once, unless its owner had more than a quarter of a
//! core lately ([`HEAVY`]): or many short statements would get around it. While nobody else asks for anything ([`ALONE`])
//! they may.
//!
//! **Nobody stops for a place while having one** that it doesn't compute with: as many of those as there are places, and nobody
//! would go on. A command has one place at most. If it wants one for another thread ([`Runs::beside`]) it gives back its own
//! first, and asks for no other until it has taken that one. Whoever has a place gives it back wherever it waits for anything
//! ([`Timed`], [`Runs::waits`]). Who asks for more places than one, as roll sqlite does for a worker, goes on with what it has.
//!
//! **Rounds.** What is ready to run stands in the runtime's own queue, where nobody passes anybody. So those who need a
//! place leave that at once and wait here, and a place that was in use for [`ROUND`] stays empty until its thread has run
//! whatever else was ready and has looked at the sockets ([`Cores::pass`]). A small query waits for a slice, not for a
//! queue.
//!
//! Work that has no pause in it (a long call of a function) keeps its place on a thread beside the runtime's, and asks
//! now and then whether it's somebody else's turn ([`Runs::go_on`]). Nothing is kept here for a database that isn't in
//! use, but what it had lately, for some seconds.
//!
//! **Working time** ([`Runs::tell`]). What a command computed is told to whoever counts it: the processor's time where that
//! may differ from what passed, and without what [`Runs::apart`] does.

use crate::Who;
use parking_lot::{Mutex, MutexGuard};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::{LazyLock, OnceLock};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// So much of a command runs without a place, if its owner hasn't had much lately.
pub const FREE: Duration = Duration::from_millis(5);
/// After so long the runtime's turn comes, before anybody has that place again.
const ROUND: Duration = Duration::from_millis(2);
/// A place that nobody had for so long: the runtime has had its turn meanwhile.
const RESTED: Duration = Duration::from_micros(200);
/// Lately: of what somebody had, half counts after so long.
const HALF: Duration = Duration::from_millis(200);
/// So much lately, in microseconds, is what a quarter of a core comes to.
const HEAVY: f32 = 72_000.0;
/// Who had nobody beside them for so long, in milliseconds, is alone.
const ALONE: u32 = 10_000;
/// Less than this is nothing.
const NOTHING: f32 = 100.0;

/// What a command does in so much is counted by the clock on the wall: the processor's takes longer to read.
const EXACT: Duration = Duration::from_millis(1);
/// Working time is told when it is so much, and what is left of it with the command's end if it is [`EXACT`].
const TOLD: Duration = Duration::from_secs(1);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// What somebody had lately, in microseconds of work. Two that add at once may lose one of the two: it's no bill.
#[derive(Default)]
struct Lately(AtomicU64);

impl Lately {
    fn ms(now: Instant) -> u32 {
        now.saturating_duration_since(*EPOCH).as_millis() as u32
    }

    /// Milliseconds from `at` to `now`. None if another thread, which looked at the clock a moment later, was here first.
    fn since(now: Instant, at: u32) -> u32 {
        let since = Self::ms(now).wrapping_sub(at);
        // (A moment later, and not half of what fits: what is weeks old isn't new.)
        if since > u32::MAX - 60_000 { 0 } else { since }
    }

    fn get(&self, now: Instant) -> f32 {
        let was = self.0.load(Relaxed);
        let (had, at) = (f32::from_bits(was as u32), (was >> 32) as u32);
        // (Wraps after 49 days: what was then is long gone, and is halved to nothing.)
        let since = Self::since(now, at);
        if since == 0 || had == 0.0 { had } else { had * (-(since as f32) / HALF.as_millis() as f32).exp2() }
    }

    fn add(&self, more: Duration, now: Instant) {
        let had = self.get(now) + more.as_secs_f32() * 1e6;
        self.0.store(u64::from(Self::ms(now)) << 32 | u64::from(had.to_bits()), Relaxed);
    }
}

/// One node's.
pub struct Cores {
    state: Mutex<State>,
    /// Who asked for something last (their name as a number), and when that was last somebody else than before.
    last: AtomicUsize,
    changed: AtomicU32,
    places: usize,
}

impl std::fmt::Debug for Cores {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cores({})", self.places)
    }
}

struct State {
    /// Places that nobody has: when the runtime last had its turn before them, and since when they are free. Those where
    /// it has its turn now aren't here. Whenever one is, there are at least as many of those as wait.
    free: Vec<(Instant, Instant)>,
    waiting: usize,
    owners: HashMap<Arc<str>, Owner>,
    /// Those of them who wait: they are few, and who is connected may be many.
    asking: HashSet<Arc<str>>,
    /// Somebody looks after those who aren't there any more.
    sweeping: bool,
}

struct Owner {
    had: Arc<Lately>,
    percent: u8,
    databases: HashMap<Arc<str>, Database>,
    asking: HashSet<Arc<str>>,
}

struct Database {
    had: Arc<Lately>,
    /// Connections and the like.
    users: usize,
    waiting: VecDeque<Arc<Ask>>,
}

/// Somebody waits for a place.
struct Ask(Mutex<Asked>);

enum Asked {
    Waits(Waker),
    /// And when the runtime last had its turn before it.
    Has(Instant),
    /// It isn't wanted any more.
    Gone,
}

impl Cores {
    /// `places` computes at a time.
    pub fn new(places: usize) -> Arc<Cores> {
        let (places, now) = (places.max(1), Instant::now());
        LazyLock::force(&EPOCH);
        Arc::new(Cores { state: Mutex::new(State { free: vec![(now, now); places], waiting: 0, owners: HashMap::new(), asking: HashSet::new(), sweeping: false }), last: AtomicUsize::new(0), changed: AtomicU32::new(Lately::ms(now).wrapping_sub(ALONE)), places })
    }

    fn alone(&self, now: Instant) -> bool {
        Lately::since(now, self.changed.load(Relaxed)) >= ALONE
    }

    /// How many compute at a time.
    pub fn places(&self) -> usize {
        self.places
    }

    /// As many as this machine has cores.
    pub fn of_machine() -> Arc<Cores> {
        Cores::new(std::thread::available_parallelism().map_or(2, |n| n.get()))
    }

    /// For one connection, or whatever else does one thing after the other for `who`.
    pub fn runs(self: &Arc<Self>, who: &Who) -> Arc<Runs> {
        let mut state = self.state.lock();
        let owner = state.owners.entry(who.owner.clone()).or_insert_with(|| Owner { had: Arc::default(), percent: who.percent, databases: HashMap::new(), asking: HashSet::new() });
        owner.percent = who.percent;
        let database = owner.databases.entry(who.database.clone()).or_insert_with(|| Database { had: Arc::default(), users: 0, waiting: VecDeque::new() });
        database.users += 1;
        let had = [owner.had.clone(), database.had.clone()];
        drop(state);
        let mut owner = std::hash::DefaultHasher::new();
        who.owner.hash(&mut owner);
        Arc::new(Runs { cores: self.clone(), who: who.clone(), owner: owner.finish() as usize | 1, lately: had, now: Mutex::default(), tells: OnceLock::new() })
    }

    /// Somebody waits for a place: who has one gives it back after a slice.
    pub fn wanted(&self) -> bool {
        self.state.lock().waiting > 0
    }

    /// Whether nothing is kept here (tests).
    pub fn is_empty(&self) -> bool {
        self.state.lock().owners.is_empty()
    }

    /// A place now, or in turn: then `ask` hears of it.
    /// `rested`: the runtime had its turn after that.
    fn enter(self: &Arc<Self>, who: &Who, rested: Option<Instant>, waker: impl FnOnce() -> Waker) -> Result<Instant, Arc<Ask>> {
        let now = Instant::now();
        let mut state = self.state.lock();
        // (Whoever took nothing for a while has let the runtime do what it wanted.)
        let place = state.free.pop().map(|(turn, since)| if now.saturating_duration_since(since) > RESTED { now } else { rested.map_or(turn, |r| r.max(turn)) });
        if state.waiting == 0
            && let Some(turn) = place
            && now.saturating_duration_since(turn) < ROUND
        {
            return Ok(turn);
        }
        let ask = Arc::new(Ask(Mutex::new(Asked::Waits(waker()))));
        let owner = state.owners.get_mut(&who.owner).expect("it is there as long as its runs are");
        owner.databases.get_mut(&who.database).expect("as its owner").waiting.push_back(ask.clone());
        owner.asking.insert(who.database.clone());
        state.asking.insert(who.owner.clone());
        state.waiting += 1;
        if let Some(turn) = place {
            self.next(state, turn, now);
        }
        Err(ask)
    }

    /// A place is free again.
    fn leave(self: &Arc<Self>, turn: Instant, now: Instant) {
        self.next(self.state.lock(), turn, now);
    }

    /// Whoever's turn it is has the place, unless it's the runtime's.
    fn next(self: &Arc<Self>, mut state: MutexGuard<'_, State>, turn: Instant, now: Instant) {
        if state.waiting == 0 {
            state.free.push((turn, now));
        } else if now.saturating_duration_since(turn) < ROUND {
            state.grant(turn, now);
        } else {
            drop(state);
            self.pass();
        }
    }

    /// Let the runtime have its turn, and then let in whoever's turn it is.
    fn pass(self: &Arc<Self>) {
        let me = self.clone();
        let open = move || {
            let now = Instant::now();
            me.leave(now, now);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => _ = runtime.spawn(async move {
                // (It comes back when its worker has nothing else to run, and has looked at the sockets.)
                tokio::task::yield_now().await;
                open();
            }),
            Err(_) => _ = std::thread::spawn(open),
        }
    }

    /// Nobody asks for a place any more, and maybe has one.
    fn forget(self: &Arc<Self>, who: &Who, ask: &Ask) {
        let mut state = self.state.lock();
        match std::mem::replace(&mut *ask.0.lock(), Asked::Gone) {
            Asked::Waits(_) => {
                if let Some(d) = state.owners.get_mut(&who.owner).and_then(|o| o.databases.get_mut(&who.database)) {
                    d.waiting.retain(|a| !std::ptr::eq(&**a, ask));
                }
                state.one_less(&who.owner, &who.database);
            }
            Asked::Has(turn) => {
                drop(state);
                self.leave(turn, Instant::now());
            }
            Asked::Gone => {}
        }
    }

    /// One less for `who`. What they had lately is kept while it is something, or who connects for each statement would
    /// always be new.
    fn over(self: &Arc<Self>, who: &Who) {
        let (now, mut state) = (Instant::now(), self.state.lock());
        let Some(o) = state.owners.get_mut(&who.owner) else { return };
        let mut stays = false;
        if let Some(d) = o.databases.get_mut(&who.database) {
            d.users -= 1;
            stays = d.users == 0;
            if d.is_nothing(now) {
                o.databases.remove(&who.database);
                stays = false;
            }
        }
        if o.is_nothing(now) {
            state.owners.remove(&who.owner);
        } else if (stays || o.databases.is_empty())
            && !state.sweeping
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            state.sweeping = true;
            let me = self.clone();
            runtime.spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let mut state = me.state.lock();
                    if state.sweep(Instant::now()) {
                        state.sweeping = false;
                        return;
                    }
                }
            });
        }
    }
}

/// Many were there, and few are left.
fn shrink<T>(map: &mut HashMap<Arc<str>, T>) {
    if map.capacity() > 64 && map.len() < map.capacity() / 8 {
        map.shrink_to(map.len() * 2);
    }
}

impl State {
    /// Whose turn it is of those who wait: the owner and the database.
    fn first(&self, now: Instant) -> Option<(Arc<str>, Arc<str>)> {
        let least = |of: &mut dyn Iterator<Item = (&Arc<str>, f32)>| of.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(name, _)| name.clone());
        let name = least(&mut self.asking.iter().filter_map(|n| self.owners.get(n).map(|o| (n, o.lately(now)))))?;
        let owner = self.owners.get(&name)?;
        let database = least(&mut owner.asking.iter().filter_map(|n| owner.databases.get(n).map(|d| (n, d.had.get(now)))))?;
        Some((name, database))
    }

    /// A place for whoever's turn it is of those who wait.
    fn grant(&mut self, turn: Instant, now: Instant) {
        let Some((name, database)) = self.first(now) else { return };
        let Some(ask) = self.owners.get_mut(&name).and_then(|o| o.databases.get_mut(&database)).and_then(|d| d.waiting.pop_front()) else { return };
        self.one_less(&name, &database);
        // (Who goes takes its place in the queue along, under the same lock: this one is there.)
        if let Asked::Waits(waker) = std::mem::replace(&mut *ask.0.lock(), Asked::Has(turn)) {
            waker.wake();
        }
    }

    /// One who waited for a place of `database` isn't in its queue any more.
    fn one_less(&mut self, owner: &str, database: &str) {
        self.waiting -= 1;
        let Some(o) = self.owners.get_mut(owner) else { return };
        if o.databases.get(database).is_none_or(|d| d.waiting.is_empty()) {
            o.asking.remove(database);
        }
        if o.asking.is_empty() {
            self.asking.remove(owner);
        }
    }

    /// Forget who isn't there any more and has had nothing lately. Whether all who are left are there.
    fn sweep(&mut self, now: Instant) -> bool {
        self.owners.retain(|_, o| {
            o.databases.retain(|_, d| !d.is_nothing(now));
            shrink(&mut o.databases);
            !o.is_nothing(now)
        });
        shrink(&mut self.owners);
        self.owners.values().all(|o| !o.databases.is_empty() && o.databases.values().all(|d| d.users > 0))
    }
}

impl Owner {
    /// What it had, for its plan.
    fn lately(&self, now: Instant) -> f32 {
        self.had.get(now) * 100.0 / f32::from(self.percent.max(1))
    }

    fn is_nothing(&self, now: Instant) -> bool {
        self.databases.is_empty() && self.had.get(now) < NOTHING
    }
}

impl Database {
    fn is_nothing(&self, now: Instant) -> bool {
        self.users == 0 && self.had.get(now) < NOTHING
    }
}

/// What one connection computes, one command after the other.
pub struct Runs {
    cores: Arc<Cores>,
    who: Who,
    /// Its owner's name, as a number that isn't zero.
    owner: usize,
    /// What its owner had, and its database.
    lately: [Arc<Lately>; 2],
    now: Mutex<Now>,
    tells: OnceLock<Tells>,
}

/// Told of working time.
pub type Tells = Arc<dyn Fn(Duration) + Send + Sync>;

#[derive(Default)]
struct Now {
    /// It computes since then.
    since: Option<Instant>,
    /// Its thread's clock then, once it has run for a while.
    clock: Option<Duration>,
    /// Of the command that runs.
    used: Duration,
    /// Working time that nobody was told of yet.
    work: Duration,
    /// Since `since`, what isn't.
    apart: Duration,
    /// It has a place: when the runtime had its turn before that.
    place: Option<Instant>,
    ask: Option<Arc<Ask>>,
    /// It asks for so many beside.
    beside: usize,
    /// The runtime had its turn after that: what the command came in was found on a socket.
    rested: Option<Instant>,
    /// It is to end: it needs no place for that.
    ends: bool,
}

impl Drop for Runs {
    fn drop(&mut self) {
        let now = std::mem::take(self.now.get_mut());
        if let Some(ask) = now.ask {
            self.cores.forget(&self.who, &ask);
        }
        if let Some(turn) = now.place {
            self.cores.leave(turn, Instant::now());
        }
        if let Some(tells) = self.tells.get()
            && !now.work.is_zero()
        {
            tells(now.work);
        }
        self.cores.over(&self.who);
    }
}

impl Runs {
    /// Its owner asks for something.
    fn asks(&self) {
        // (By name: what an owner had is forgotten after a while, and is somewhere else when they come back.)
        let (me, cores) = (self.owner, &self.cores);
        if cores.last.load(Relaxed) != me && cores.last.swap(me, Relaxed) != 0 {
            cores.changed.store(Lately::ms(Instant::now()), Relaxed);
        }
    }

    /// The same for so little that nobody has to take turns for it: it counts, but its owner doesn't count as being there, unless they did
    /// much of it.
    pub fn did(&self, worked: Duration) {
        let now = Instant::now();
        self.add(worked, now);
        if self.lately[0].get(now) >= HEAVY {
            self.asks();
        }
    }

    /// Whether its owner takes more than what is taken for granted while others are there.
    pub fn is_heavy(&self) -> bool {
        self.is_heavy_at(Instant::now())
    }

    fn is_heavy_at(&self, now: Instant) -> bool {
        !self.cores.alone(now) && self.lately[0].get(now) >= HEAVY
    }

    /// Whether nobody but its owner asked for anything lately: then there is nobody to take turns with.
    pub fn is_alone(&self) -> bool {
        self.cores.alone(Instant::now())
    }

    /// The next command, which has the thread.
    fn begin(&self, waited: Option<Instant>) {
        self.asks();
        let mut now = self.now.lock();
        (now.used, now.ends, now.rested) = (Duration::ZERO, false, waited);
        Self::start(&mut now);
    }

    /// Of a command that has several, the next one isn't to end because the one before was.
    pub fn goes_on(&self) {
        self.now.lock().ends = false;
    }

    /// The command that runs is to end, whoever's turn it is: KILL, its time, a client that has gone.
    pub fn end(&self) {
        let mut now = self.now.lock();
        now.ends = true;
        if let Some(ask) = &now.ask
            && let Asked::Waits(waker) = &*ask.0.lock()
        {
            waker.wake_by_ref();
        }
    }

    fn count(&self, now: &mut Now, at: Instant) {
        if let Some(since) = now.since.take() {
            let worked = at.saturating_duration_since(since);
            now.used += worked;
            self.add(worked, at);
            now.work += now.clock.map_or(worked, |c| thread_clock().saturating_sub(c)).saturating_sub(now.apart);
        }
    }

    fn start(now: &mut Now) {
        now.clock = (now.used >= EXACT).then(thread_clock);
        now.apart = Duration::ZERO;
        now.since = Some(Instant::now());
    }

    /// From here on `tells` hears how much its commands compute, in a runtime. (What they did before is somebody else's:
    /// opening the database, say.)
    pub fn tell(&self, tells: &Tells) {
        let mut now = self.now.lock();
        if self.tells.set(tells.clone()).is_ok() {
            if now.since.is_some() {
                self.count(&mut now, Instant::now());
                Self::start(&mut now);
            }
            now.work = Duration::ZERO;
        }
    }

    /// Tell what is worth it.
    fn told(&self, least: Duration) {
        let Some(tells) = self.tells.get() else { return };
        let mut now = self.now.lock();
        if now.work >= least {
            let work = std::mem::take(&mut now.work);
            drop(now);
            tells(work);
        }
    }

    /// `f` isn't working time, though it takes a processor: sending an answer.
    pub async fn apart<F: Future>(&self, f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        std::future::poll_fn(|cx| {
            let began = Instant::now();
            let r = f.as_mut().poll(cx);
            self.now.lock().apart += began.elapsed();
            r
        })
        .await
    }

    fn add(&self, worked: Duration, at: Instant) {
        self.lately.iter().for_each(|h| h.add(worked, at));
    }

    /// Its owner and its database had so much more, somewhere this doesn't see (another process, say). It takes no place.
    pub fn had(&self, worked: Duration) {
        self.asks();
        self.add(worked, Instant::now());
    }

    /// It has the thread.
    fn resume(&self) {
        Self::start(&mut self.now.lock());
    }

    /// Others have the thread, and its place.
    fn pause(&self) {
        let (at, mut now) = (Instant::now(), self.now.lock());
        self.count(&mut now, at);
        if let Some(turn) = now.place.take() {
            self.cores.leave(turn, at);
        }
        let much = now.work >= TOLD;
        drop(now);
        if much {
            self.told(TOLD);
        }
    }

    /// The one way to a place.
    fn enter(&self, now: &Now, rested: Option<Instant>, waker: impl FnOnce() -> Waker) -> Result<Instant, Arc<Ask>> {
        debug_assert!(now.place.is_none() && now.ask.is_none(), "who has a place, or waits for one, asks for no other");
        self.cores.enter(&self.who, rested, waker)
    }

    /// Whether it may compute now. If not, it hears when.
    fn may(&self, waker: impl FnOnce() -> Waker) -> bool {
        let mut now = self.now.lock();
        if now.place.is_some() {
            return true;
        }
        if let Some(ask) = &now.ask {
            let mut asked = ask.0.lock();
            match &mut *asked {
                Asked::Has(turn) => {
                    let turn = *turn;
                    *asked = Asked::Gone;
                    drop(asked);
                    (now.place, now.ask) = (Some(turn), None);
                    return true;
                }
                Asked::Waits(w) if !now.ends => {
                    *w = waker();
                    return false;
                }
                _ => {}
            }
        }
        if now.ends {
            if let Some(ask) = now.ask.take() {
                self.cores.forget(&self.who, &ask);
            }
            return true;
        }
        // It does nothing but wait for a place beside, or take the one that it was given.
        if now.beside > 0 {
            return true;
        }
        // (It has just got the thread, if it's a command's: that saves a look at the clock.)
        if now.used < FREE && !self.is_heavy_at(now.since.unwrap_or_else(Instant::now)) {
            return true;
        }
        match self.enter(&now, now.rested, waker) {
            Ok(turn) => now.place = Some(turn),
            Err(ask) => now.ask = Some(ask),
        }
        now.place.is_some()
    }

    /// In the middle of work without a pause, on a thread that nobody else needs: go on if it's still its turn, or wait
    /// for the next one here. `ends`: asked meanwhile, every few milliseconds, whether it is to end.
    pub fn go_on<E>(&self, mut ends: impl FnMut() -> Result<(), E>) -> Result<(), E> {
        {
            let (at, mut now) = (Instant::now(), self.now.lock());
            self.count(&mut now, at);
            if self.cores.wanted()
                && let Some(turn) = now.place.take() {
                self.cores.leave(turn, at);
            }
        }
        self.told(TOLD);
        let _back = Back(self);
        let me = std::thread::current();
        loop {
            // (Its first milliseconds are over, whatever its owner had.)
            self.now.lock().used += FREE;
            if self.may(|| Arc::new(Unpark(me.clone())).into()) {
                // (Let through without a place, because it is to end.)
                let ended = self.now.lock().ends;
                return if ended { ends() } else { Ok(()) };
            }
            if let Err(e) = ends() {
                if let Some(ask) = self.now.lock().ask.take() {
                    self.cores.forget(&self.who, &ask);
                }
                return Err(e);
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }

    /// Wait for something on this thread, without a place, and without counting it.
    pub fn waits<T>(&self, f: impl FnOnce() -> T) -> T {
        self.pause();
        let _back = Back(self);
        f()
    }

    /// Whether somebody waits for a place who had less than this one, by `slice` at least. (Who only looks for [`Cores::wanted`] gives
    /// its place back to whoever asks, and asks again: that shares by turns, and not by what each of them had.)
    pub fn yields(&self, slice: Duration) -> bool {
        let (now, state) = (Instant::now(), self.cores.state.lock());
        let Some((owner, database)) = state.first(now) else { return false };
        let slice = slice.as_secs_f32() * 1e6;
        let of = |owner: &str| state.owners.get(owner).map_or(0.0, |o| o.lately(now));
        if owner != self.who.owner {
            return of(&owner) + slice < of(&self.who.owner);
        }
        let had = state.owners.get(&owner).and_then(|o| o.databases.get(&database)).map_or(0.0, |d| d.had.get(now));
        database != self.who.database && had + slice < self.lately[1].get(now)
    }

    /// A place for work on another thread, which is counted until it's dropped. A command that asks gives back its own.
    pub async fn beside(self: &Arc<Self>) -> Beside {
        struct Asks<'a>(&'a Arc<Runs>, Option<Arc<Ask>>);
        impl Drop for Asks<'_> {
            fn drop(&mut self) {
                if let Some(ask) = self.1.take() {
                    self.0.cores.forget(&self.0.who, &ask);
                }
                // (Not with the place, which may outlive the statement that asked.)
                self.0.now.lock().beside -= 1;
            }
        }
        self.asks();
        let own = {
            let mut now = self.now.lock();
            now.beside += 1;
            now.place.take()
        };
        let mut asks = Asks(self, None);
        if let Some(turn) = own {
            self.cores.leave(turn, Instant::now());
        }
        let turn = std::future::poll_fn(|cx| {
            if let Some(ask) = &asks.1 {
                let mut asked = ask.0.lock();
                return match &mut *asked {
                    Asked::Has(turn) => {
                        let turn = *turn;
                        *asked = Asked::Gone;
                        Poll::Ready(turn)
                    }
                    Asked::Waits(w) => {
                        w.clone_from(cx.waker());
                        Poll::Pending
                    }
                    Asked::Gone => unreachable!("only who asks goes"),
                };
            }
            let entered = self.enter(&self.now.lock(), None, || cx.waker().clone());
            match entered {
                Ok(turn) => Poll::Ready(turn),
                Err(ask) => {
                    asks.1 = Some(ask);
                    Poll::Pending
                }
            }
        })
        .await;
        drop(asks);
        Beside { runs: self.clone(), turn, since: Some(Instant::now()) }
    }
}

fn thread_clock() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// It computes again from here on.
struct Back<'a>(&'a Runs);

impl Drop for Back<'_> {
    fn drop(&mut self) {
        self.0.resume();
    }
}

pub struct Beside {
    runs: Arc<Runs>,
    turn: Instant,
    /// `None`: what was done with it is counted already.
    since: Option<Instant>,
}

impl Beside {
    /// What is done with it is told as it's seen ([`Runs::had`]).
    pub fn uncounted(mut self) -> Self {
        self.since = None;
        self
    }

    /// Do it here, with this place: it's working time.
    pub fn run<T>(self, f: impl FnOnce() -> T) -> T {
        let (runs, began) = (self.runs.clone(), thread_clock());
        let r = f();
        runs.now.lock().work += thread_clock().saturating_sub(began);
        r
    }

    /// It is given back, after so much work: more than has passed if several threads did it, less if they waited.
    pub fn end(mut self, worked: Duration) {
        self.since = None;
        self.runs.had(worked);
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        let now = Instant::now();
        if let Some(since) = self.since {
            self.runs.add(now.saturating_duration_since(since), now);
        }
        self.runs.cores.leave(self.turn, now);
    }
}

/// A whole command: what it computes is counted, and it has no place while it waits for something.
pub struct Timed<'a, F> {
    runs: &'a Runs,
    /// Until it has begun.
    begins: Option<Option<Instant>>,
    f: F,
}

impl<'a, F> Timed<'a, F> {
    /// `waited`: since when it was waited for ([`waited`]).
    pub fn new(runs: &'a Runs, waited: Option<Instant>, f: F) -> Self {
        Timed { runs, begins: Some(waited), f }
    }
}

impl<F> Drop for Timed<'_, F> {
    fn drop(&mut self) {
        self.runs.told(EXACT);
    }
}

impl<F: Future + Unpin> Future for Timed<'_, F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        struct Pause<'a>(&'a Runs);
        impl Drop for Pause<'_> {
            fn drop(&mut self) {
                self.0.pause();
            }
        }
        match self.begins.take() {
            Some(waited) => self.runs.begin(waited),
            None => self.runs.resume(),
        }
        // (Also if it panics.)
        let _pause = Pause(self.runs);
        Pin::new(&mut self.f).poll(cx)
    }
}

/// `f`; `since` is `began` if it had to wait.
pub async fn waited<F: Future>(began: Instant, since: &mut Option<Instant>, f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    std::future::poll_fn(|cx| {
        let r = f.as_mut().poll(cx);
        if r.is_pending() {
            *since = Some(began);
        }
        r
    })
    .await
}

/// The part of it that may take long, in a [`Timed`] one.
pub struct Gate<'a, F> {
    runs: &'a Runs,
    f: F,
}

impl<'a, F> Gate<'a, F> {
    pub fn new(runs: &'a Runs, f: F) -> Self {
        Gate { runs, f }
    }
}

impl<F: Future + Unpin> Future for Gate<'_, F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        if !self.runs.may(|| cx.waker().clone()) {
            return Poll::Pending;
        }
        Pin::new(&mut self.f).poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    fn who(owner: &str, database: &str) -> Who {
        Who::new(owner, database)
    }

    const MS: Duration = Duration::from_millis(1);

    fn compute(ms: u64) {
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(ms) {
            std::hint::spin_loop();
        }
    }

    /// Commands that compute `ms` in steps of one, again and again until `over`; how many milliseconds were computed.
    fn busy(cores: &Arc<Cores>, who: Who, ms: usize, over: &Arc<AtomicBool>) -> Arc<AtomicUsize> {
        let (runs, over, done) = (cores.runs(&who), over.clone(), Arc::new(AtomicUsize::new(0)));
        let mine = done.clone();
        tokio::spawn(async move {
            while !over.load(Relaxed) {
                let work = std::pin::pin!(async {
                    for _ in 0..ms {
                        compute(1);
                        mine.fetch_add(1, Relaxed);
                        tokio::task::yield_now().await;
                    }
                });
                Timed::new(&runs, None, Gate::new(&runs, work)).await;
            }
        });
        done
    }

    fn sum(all: &[Arc<AtomicUsize>]) -> f64 {
        all.iter().map(|d| d.load(Relaxed)).sum::<usize>() as f64
    }

    /// Several count at once, and each looks at the clock first: who looked first may be here last.
    #[test]
    fn a_moment_that_is_over_already_forgets_nothing() {
        LazyLock::force(&EPOCH);
        let (had, now) = (Lately::default(), Instant::now() + Duration::from_secs(1));
        had.add(Duration::from_millis(100), now + Duration::from_millis(3));
        had.add(Duration::from_millis(100), now);
        assert!((195_000.0..=200_000.0).contains(&had.get(now)), "{}", had.get(now));
        let cores = Cores::new(1);
        cores.changed.store(Lately::ms(now + Duration::from_millis(3)), Relaxed);
        assert!(!cores.alone(now) && cores.alone(now + Duration::from_secs(20)) && cores.alone(now + Duration::from_secs(40 * 86_400)));
    }

    /// Little work doesn't make others take turns, but much of it does, in however many databases.
    #[tokio::test]
    async fn who_does_much_in_small_pieces_is_there() {
        let cores = Cores::new(2);
        let (few, many) = (cores.runs(&who("a", "a")), (0..31).map(|n| cores.runs(&who("b", &format!("b{n}")))).collect::<Vec<_>>());
        few.had(Duration::from_millis(3));
        many[0].did(Duration::from_micros(400));
        assert!(few.is_alone());
        for _ in 0..10 {
            many.iter().for_each(|r| r.did(Duration::from_micros(400)));
        }
        assert!(!few.is_alone() && many[0].is_heavy());
    }

    /// First by owner, then by database, however many statements either has, and however short they are.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn owners_have_the_same_and_so_have_the_databases_of_one() {
        for ms in [1000, 2] {
            let (cores, over) = (Cores::new(1), Arc::new(AtomicBool::new(false)));
            let many: Vec<_> = (0..40).map(|_| busy(&cores, who("a", "a1"), ms, &over)).collect();
            let few: Vec<_> = (0..2).map(|_| busy(&cores, who("a", "a2"), ms, &over)).collect();
            let other: Vec<_> = (0..2).map(|_| busy(&cores, who("b", "b1"), ms, &over)).collect();
            tokio::time::sleep(Duration::from_millis(1500)).await;
            over.store(true, Relaxed);
            let (many, few, other) = (sum(&many), sum(&few), sum(&other));
            let all = many + few + other;
            // (By the number of statements it would be a twentieth. A busy machine makes it less than even.)
            assert!((0.25..0.75).contains(&(other / all)), "{ms}: {many} {few} {other}");
            assert!((0.2..0.8).contains(&(few / (many + few))), "{ms}: {many} {few} {other}");
        }
    }

    /// The first milliseconds of a command need no place, but of an owner who had much lately while others are there.
    #[tokio::test]
    async fn a_small_command_waits_for_nobody_unless_its_owner_had_much() {
        let cores = Cores::new(1);
        let (much, other) = (cores.runs(&who("a", "a1")), cores.runs(&who("b", "b1")));
        let mut place = Some(much.beside().await);
        let within = async |runs: &Arc<Runs>, most: Duration| {
            // (It computes nothing: what passes counts, and on a busy machine that is more than what it does.)
            let small = std::pin::pin!(async {});
            tokio::time::timeout(most, Timed::new(runs, None, Gate::new(runs, small))).await.is_ok()
        };
        let small = async |runs| within(runs, Duration::from_secs(10)).await;
        for _ in 0..3 {
            much.had(Duration::from_millis(200));
            assert!(small(&much).await, "nobody else is there");
            other.did(MS);
        }
        assert!(small(&other).await);
        assert!(!within(&much, 50 * MS).await, "somebody else is");
        for _ in 0..10 {
            assert!(small(&other).await);
        }
        place.take().unwrap().end(Duration::from_millis(200));
        assert!(small(&much).await);
    }

    /// Whoever is to end does so at once, and a place that nobody wants any more goes to the next.
    #[tokio::test]
    async fn who_is_to_end_or_leaves_keeps_nobody_waiting() {
        let cores = Cores::new(1);
        let new = |owner: &str| {
            let runs = cores.runs(&who(owner, "d"));
            runs.had(Duration::from_millis(500));
            runs
        };
        let (first, killed, left, last) = (new("a"), new("b"), new("c"), new("d"));
        let place = first.beside().await;
        let mut kill = std::pin::pin!(async { Timed::new(&killed, None, Gate::new(&killed, std::pin::pin!(async {}))).await });
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut kill).await.is_err());
        killed.end();
        tokio::time::timeout(Duration::from_secs(5), kill).await.unwrap();

        // One leaves while it waits, one when its place was already given to it.
        assert!(tokio::time::timeout(Duration::from_millis(20), left.beside()).await.is_err());
        let mut given = Box::pin(left.beside());
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut given).await.is_err());
        drop(place);
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(given);
        drop(tokio::time::timeout(Duration::from_secs(5), last.beside()).await.unwrap());
        assert!(!cores.wanted());
        assert!(cores.state.lock().asking.is_empty());
        assert_eq!(cores.state.lock().free.len(), 1);
    }

    /// Commands that sort, more of them than there are places: whoever has a place for its sort isn't asked to wait for another.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn many_sorts_at_once_all_end() {
        for places in [1, 2] {
            let cores = Cores::new(places);
            let all: Vec<_> = (0..12).map(|n| {
                let runs = cores.runs(&who(&format!("o{}", n % 3), "d"));
                tokio::spawn(async move {
                    let work = std::pin::pin!(async {
                        for _ in 0..3 {
                            // (Its first milliseconds are over.)
                            compute(6);
                            tokio::task::yield_now().await;
                            let place = runs.beside().await;
                            tokio::task::spawn_blocking(move || {
                                let _place = place;
                                compute(2);
                            }).await.unwrap();
                        }
                    });
                    Timed::new(&runs, None, Gate::new(&runs, work)).await
                })
            }).collect();
            for t in all {
                tokio::time::timeout(Duration::from_secs(20), t).await.expect("nobody goes on").unwrap();
            }
            assert!(!cores.wanted());
            assert_eq!(cores.state.lock().free.len(), places);
        }
    }

    /// Two calls without a pause take turns on one place, and one that is to end does so while it waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn calls_without_a_pause_take_turns() {
        let cores = Cores::new(1);
        let call = |owner: &str, lasts: Duration, ends_after: Duration| {
            let runs = cores.runs(&who(owner, "d"));
            tokio::task::spawn_blocking(move || {
                let (began, mut done, mut ended) = (Instant::now(), 0, false);
                runs.resume();
                while began.elapsed() < lasts {
                    compute(5);
                    done += 5;
                    if runs.go_on(|| if began.elapsed() > ends_after { Err(()) } else { Ok(()) }).is_err() {
                        ended = true;
                        break;
                    }
                }
                runs.pause();
                (done, ended)
            })
        };
        let long = Duration::from_secs(60);
        let (a, b) = tokio::join!(call("a", 1000 * MS, long), call("b", 1000 * MS, long));
        let (a, b) = (a.unwrap().0, b.unwrap().0);
        // (Without turns it would be 2000.)
        assert!(a + b < 1600 && a.min(b) * 4 > a.max(b), "{a} {b}");

        let holds = cores.runs(&who("c", "d"));
        let place = holds.beside().await;
        assert!(call("a", long, 100 * MS).await.unwrap().1);
        drop(place);
        holds.go_on(|| Ok::<_, Infallible>(())).unwrap();
    }

    /// Of a command that computes, waits and sends, the first is working time: also if it's given up in the middle, and on
    /// whichever thread it was.
    #[tokio::test]
    async fn working_time_is_what_was_computed() {
        let cores = Cores::new(1);
        let runs = cores.runs(&who("a", "a1"));
        let told = Arc::new(AtomicUsize::new(0));
        let mine = told.clone();
        let work = std::pin::pin!(async {
            compute(40);
            runs.tell(&(Arc::new(move |t: Duration| _ = mine.fetch_add(t.as_micros() as usize, Relaxed)) as Tells));
            compute(20);
            tokio::time::sleep(Duration::from_millis(50)).await;
            runs.apart(async { compute(100) }).await;
            let place = runs.beside().await;
            tokio::task::spawn_blocking(move || place.run(|| compute(20))).await.unwrap();
            compute(20);
            std::future::pending::<()>().await;
        });
        assert!(tokio::time::timeout(Duration::from_millis(1000), Timed::new(&runs, None, work)).await.is_err());
        let told = told.load(Relaxed);
        // (Of what passes while others have the core, the processor's clock counts nothing.)
        assert!((20_000..=75_000).contains(&told), "{told} µs of about 60,000");
    }

    /// What its thread did between two commands is neither's.
    #[tokio::test]
    async fn a_command_begins_with_a_clock_of_its_own() {
        let cores = Cores::new(1);
        let runs = cores.runs(&who("a", "a1"));
        let told = Arc::new(AtomicUsize::new(0));
        let mine = told.clone();
        runs.tell(&(Arc::new(move |t: Duration| _ = mine.fetch_add(t.as_micros() as usize, Relaxed)) as Tells));
        let long = std::pin::pin!(async {
            for _ in 0..3 {
                compute(5);
                tokio::task::yield_now().await;
            }
        });
        Timed::new(&runs, None, long).await;
        let before = told.load(Relaxed);
        compute(200);
        Timed::new(&runs, None, std::pin::pin!(async { compute(2) })).await;
        let more = told.load(Relaxed) - before;
        assert!(more < 100_000, "{more} µs for a command of 2,000");
    }

    /// Nothing is kept for who isn't there, after what they had is forgotten.
    #[tokio::test]
    async fn nothing_is_kept_of_who_has_gone() {
        let cores = Cores::new(1);
        drop(cores.runs(&who("a", "a1")));
        assert!(cores.is_empty());
        // Beside a database that is used, too.
        let stays = cores.runs(&who("a", "a2"));
        let runs = cores.runs(&who("a", "a1"));
        Timed::new(&runs, None, std::pin::pin!(async { compute(20) })).await;
        drop(runs);
        let kept = || cores.state.lock().owners["a"].databases.len();
        assert_eq!(kept(), 2, "who connects anew for each statement isn't new each time");
        let began = Instant::now();
        while kept() > 1 {
            assert!(began.elapsed() < Duration::from_secs(20));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        drop(stays);
        while !cores.is_empty() {
            assert!(began.elapsed() < Duration::from_secs(20));
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!cores.state.lock().sweeping);
    }
}
