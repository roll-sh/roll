//! Who computes when many want to. All databases of a node share its cores with each other and with whatever else runs
//! there, and without this the share of each follows how many statements it has at work.
//!
//! **Places.** Work that takes long needs a place while it computes, and there are as many as cores. A statement has one
//! for a slice of a few milliseconds ([`Gate`], [`Timed`]); then the next goes in: of the owner who had the least,
//! for their plan, of that owner's database that had the least, and there who began first ([`LATER`]). Nobody has to share
//! with somebody who wants nothing, so one owner alone has all of them.
//!
//! **The least** ([`Line`]) is of all they had since somebody waits for places. Nothing of it is forgotten meanwhile: what counted
//! less after a while would count for nothing after a long round, and then each has as many turns as the others and not as much
//! time. When nobody has waited for a moment, nobody was kept from anything, and all begin anew. And who comes back after a rest
//! begins where the last one stood who was let in: they haven't saved up anything, or ten who come back at once would keep
//! everybody else waiting. What they had too much stays.
//!
//! **Nobody waits without end** ([`PATIENCE`]). However much an owner had, they have a turn once that many rounds have passed them by, a round being as
//! many turns as owners wait; and so has each of an owner's databases among these. In a database who began first goes on first.
//!
//! What runs counts from when it was let in, or whoever asks for many places at once would have all before the first one's time is
//! known.
//!
//! **Small work needs none.** The first [`FREE`] of a command run at once, unless its owner had more than a quarter of a
//! core lately ([`HEAVY`]): or many short statements would get around it. While nobody else asks for anything ([`ALONE`])
//! they may. And as it is granted to everybody it doesn't count where its owner stands in the line: or somebody whose other
//! connections do small commands all the time, more than their part of the cores comes to, would wait for a place without end. A small command
//! that waits as its owner had much is let go once that is over ([`LETS_GO`]).
//!
//! **Nobody stops for a place while having one** that it doesn't compute with: as many of those as there are places, and nobody
//! would go on. A command has one place at most. If it wants one for another thread ([`Runs::beside`]) it gives back its own
//! first, and asks for no other until it has taken that one. Whoever has a place gives it back wherever it waits for anything
//! ([`Timed`], [`Runs::waits`]). Who asks for more places than one, as roll sqlite does for a worker, goes on with what it has.
//!
//! **Rounds.** What is ready to run stands in the runtime's own queue, where nobody passes anybody. So those who need a
//! place leave that at once and wait here, and a place that was in use for [`ROUND`] stays empty until its thread has run
//! whatever else was ready and has looked at the sockets ([`Cores::pass`]). A small query waits for a slice, not for a
//! queue. But where a node is full of such work the runtime's turn takes long, and then the places have as long in a row ([`IN_A_ROW`]): so
//! what needs a place has up to about half of the time, and less the longer that queue is (a quarter at 40 ms), but not what is left. A thread that is in a long piece of work itself doesn't get to that, so places on their way are looked after
//! ([`Watch`]).
//!
//! Work that has no pause in it (a long call of a function) keeps its place on a thread beside the runtime's, and asks
//! now and then whether it's somebody else's turn ([`Runs::go_on`]). Nothing is kept here for a database that isn't in
//! use, but what it had lately, for some seconds.
//!
//! **Where a command's time went** ([`Runs::took`]) is known from the same looks at the clock, and one more each time it's woken.
//!
//! **Working time** ([`Runs::tell`]). What a command computed is told to whoever counts it: the processor's time where that
//! may differ from what passed, and without what [`Runs::apart`] does.

use crate::Who;
use crate::computed::{Computes, EXACT, thread_clock};
use parking_lot::{Condvar, Mutex, MutexGuard};
use steps::Step;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Once, OnceLock, Weak};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// So much of a command runs without a place, if its owner hasn't had much lately.
pub const FREE: Duration = Duration::from_millis(5);
/// After so long the runtime's turn comes, before anybody has that place again.
const ROUND: Duration = Duration::from_millis(2);
/// If the runtime took longer than that for its turn, as there was much to do, the places have as long in a row, up to this. Or work that needs a
/// place would have five milliseconds of every eighty where a node is full, and nobody would say for how long it waits.
/// (With 25, 50 and 100 ms fifty commands of 25 ms on a full node of two processors took 3.4, 3.0 and 2.5 s at most, and 11.4 without it; a small read
/// waited for 56, 60 and 66 ms, and 30. Longer slices than 5 ms made more of them, and the reads slower.)
const IN_A_ROW: Duration = Duration::from_millis(50);
/// In a database who began first goes on first, but a command stands behind those that began while it computed, and so many times as long: many small
/// ones are over one after the other, and not all at the end, and a long one doesn't keep them waiting.
const LATER: u64 = 4;
/// But nobody stands further from now than that, in front or behind: of several that compute for long each has only a part of the time, and would fall
/// back behind now further and further, with whoever comes then behind all of them.
const NEAR: Duration = Duration::from_millis(250);
/// So often those are let go who asked for a place with a small command, and whose owner isn't heavy any more.
const LETS_GO: Duration = Duration::from_millis(50);
/// A place that nobody had for so long: the runtime has had its turn meanwhile.
const RESTED: Duration = Duration::from_micros(200);
/// A place that is given back goes by way of the runtime ([`Cores::pass`]). The runtime's thread that has the task for it may be in a long
/// piece of work, and no other one can take it from there. So after this it is asked again, from outside, if one of its threads sleeps
/// meanwhile: then that one can. (While all have something to do the place waits, for that is what it goes by the runtime for. Point
/// reads beside forty statements that began at once took 15 ms else, and not 7, 99% under. And a slice of 5 ms or more on the same
/// thread is nothing unusual.)
const LATE: Duration = Duration::from_millis(20);
/// And when none did after so long, the next one has the place all the same: all of them are in a long piece, or the runtime has ended.
/// (Not sooner: with this at 5 ms, point reads beside a thousand long statements took 30 ms and not 4, 99% under.)
const LOST: Duration = Duration::from_millis(200);
/// So long after the last one was on its way nobody looks after them any more.
const WATCHED: Duration = Duration::from_millis(100);
/// Lately: of what somebody had, half counts after so long.
const HALF: Duration = Duration::from_millis(200);
/// So much lately, in microseconds, is what a quarter of a core comes to.
const HEAVY: f32 = 72_000.0;
/// Who had nobody beside them for so long, in milliseconds, is alone.
const ALONE: u32 = 10_000;
/// Who asks again may be owed as much as so many of the longest pieces that somebody waited for lately. (More isn't what they were kept
/// from. They asked for less than they could have had, and would keep the others waiting for all of it at once.)
const OWED: f64 = 3.0;
/// What counts as the longest piece at least, and at most: nobody makes that long for the others. In microseconds, as it counts for the
/// plan. It is halved each second.
const PIECE: (f64, f64) = (7_000.0, 150_000.0);
/// Who neither computed nor waited for so long since they were let in has rested. And when nobody waited for so long, all begin anew.
const REST: Duration = Duration::from_millis(50);
/// Less than this is nothing.
const NOTHING: f32 = 100.0;
/// Who was passed by for so many rounds is next. With 100 owners, two places and turns of 5 ms and [`ROUND`] that's 2.1 s. By this somebody gets more
/// than their share whose single pieces are longer than so many turns: beside nine others 15 % and not 10 with pieces of 50 ms, and 35 with
/// 150. So with less it would be too easy, and what computes for long has to ask in between ([`Runs::go_on`]).
const PATIENCE: u64 = 6;

/// Working time is told when it is so much, and what is left of it with the command's end if it is [`EXACT`].
const TOLD: Duration = Duration::from_secs(1);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// What somebody had: in all, and lately.
#[derive(Default)]
struct Had {
    /// Microseconds.
    all: AtomicU64,
    lately: Lately,
}

impl Had {
    /// So much of it, at the beginning of a command, needed no place.
    fn add_with(&self, granted: Duration, more: Duration, now: Instant) {
        self.all.fetch_add(more.saturating_sub(granted).as_micros() as u64, Relaxed);
        self.lately.add(more, now);
    }

    fn add(&self, more: Duration, now: Instant) {
        self.all.fetch_add(more.as_micros() as u64, Relaxed);
        self.lately.add(more, now);
    }
}

/// Where somebody stands among others: whose number is the least is next.
#[derive(Default)]
struct Line {
    had: Arc<Had>,
    /// How much of `had` is in `at`.
    seen: u64,
    at: f64,
    /// When it was let in last, and what it had by then.
    let_in: Option<(Instant, u64)>,
    /// Which beginning `at` is from.
    era: u64,
    /// So many of its places aren't counted yet, and the sum of since when, in microseconds since [`EPOCH`].
    open: f64,
    began: f64,
}

fn micros(at: Instant) -> f64 {
    at.saturating_duration_since(*EPOCH).as_secs_f64() * 1e6
}

impl Line {
    /// As whoever was let in last.
    fn new(at: f64) -> Line {
        Line { at, ..Line::default() }
    }

    /// With what it had since the last look; it is to have `percent` of what others have.
    fn look(&mut self, percent: u8) -> f64 {
        let all = self.had.all.load(Relaxed);
        self.at += all.wrapping_sub(self.seen) as f64 * 100.0 / f64::from(percent.max(1));
        self.seen = all;
        self.at
    }

    /// What isn't counted yet, too.
    fn with_open(&self, at: f64, percent: u8, now: Instant) -> f64 {
        at + (self.open * micros(now) - self.began).max(0.0) * 100.0 / f64::from(percent.max(1))
    }

    /// A place of its isn't counted since `was`, and from here on since `from`; `None`: it has none.
    fn counted(&mut self, was: Option<Instant>, from: Option<Instant>) {
        for (at, n) in [(was, -1.0), (from, 1.0)] {
            if let Some(at) = at {
                self.open += n;
                self.began += n * micros(at);
            }
        }
        // (No rounding stays.)
        if self.open < 0.5 {
            (self.open, self.began) = (0.0, 0.0);
        }
    }

    /// Where it stands, unless all have begun anew since then: `last` is where the last one stood who was let in.
    fn stands(&mut self, percent: u8, last: f64, era: u64, now: Instant) -> f64 {
        self.look(percent);
        if self.era != era {
            // (What runs counts from here on: when it's over all of it is added, and this makes up for that.)
            (self.at, self.era, self.let_in) = (last - self.with_open(0.0, percent, now), era, None);
        }
        self.at
    }

    /// Where it stands by now, if it waits: then it isn't from before.
    fn stands_now(&mut self, percent: u8, now: Instant) -> f64 {
        let at = self.look(percent);
        self.with_open(at, percent, now)
    }

    /// And if it may be from before.
    fn stands_in(&mut self, percent: u8, last: f64, era: u64, now: Instant) -> f64 {
        let at = self.stands(percent, last, era, now);
        self.with_open(at, percent, now)
    }

    /// It asks, and doesn't wait yet.
    fn asks(&mut self, percent: u8, last: f64, owed: f64, era: u64, now: Instant) {
        let at = self.stands(percent, last, era, now);
        let rested = self.let_in.is_none_or(|(then, had)| now.saturating_duration_since(then) > Duration::from_micros(self.seen.wrapping_sub(had)) + REST);
        self.at = at.max(if rested { last } else { last - owed } - self.with_open(0.0, percent, now));
    }

    /// It is let in. Where it stands.
    fn goes(&mut self, percent: u8, now: Instant) -> f64 {
        let at = self.stands_now(percent, now);
        self.let_in = Some((now, self.seen));
        self.counted(None, Some(now));
        at
    }
}

/// Those who wait, by where each stood when that was last looked at, and then by who came first. Where somebody stands only goes up while
/// they wait, also without this node's lock ([`Had::add`]): so what is here is never too much, and only whoever comes first has to be
/// looked at. ([`State::again`] is for what makes it less.)
type Asking = BTreeSet<(At, u64, Arc<str>)>;

/// The same by since which turn they wait: the last one they had, or when they came.
#[derive(Default)]
struct Passed {
    /// So many turns were given.
    turns: u64,
    since: BTreeSet<(u64, Arc<str>)>,
}

impl Passed {
    /// It waits from now on.
    fn comes(&mut self, name: &Arc<str>) -> u64 {
        self.since.insert((self.turns, name.clone()));
        self.turns
    }

    fn goes(&mut self, since: u64, name: &Arc<str>) {
        self.since.remove(&(since, name.clone()));
    }

    /// Who has waited for too long.
    fn overdue(&self) -> Option<Arc<str>> {
        let (since, name) = self.since.first()?;
        (self.turns - since >= PATIENCE * self.since.len() as u64).then(|| name.clone())
    }
}

#[derive(Clone, Copy)]
struct At(f64);

impl Ord for At {
    fn cmp(&self, other: &At) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl PartialOrd for At {
    fn partial_cmp(&self, other: &At) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for At {
    fn eq(&self, other: &At) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for At {}

/// Who stands first now. `stands` says where somebody does, and keeps it as where they are in `asking`: never less than before.
fn least(asking: &mut Asking, mut stands: impl FnMut(&str) -> f64) -> Option<Arc<str>> {
    loop {
        let (was, _, name) = asking.first()?;
        let at = At(stands(name));
        if at <= *was {
            return Some(name.clone());
        }
        let (_, came, name) = asking.pop_first()?;
        asking.insert((at, came, name));
    }
}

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

/// Somebody has it.
#[derive(Clone, Copy)]
struct Place {
    /// When the runtime had its turn before that, and for how long the place may be in use until its next one.
    turn: Instant,
    row: Duration,
    since: Instant,
    /// Since when what is done with it isn't in what its owner had. `None`: that is told by itself.
    counted: Option<Instant>,
}

struct State {
    /// Places that nobody has: when the runtime last had its turn before them, and since when they are free. Those where
    /// it has its turn now aren't here. Whenever one is, there are at least as many of those as wait.
    free: Vec<(Instant, Instant)>,
    /// Those on their way to the next one by the runtime: since when. When the last one set out, and whether they are looked after
    /// ([`Watch`]).
    passing: VecDeque<Passing>,
    passed: Instant,
    /// So many ever set out.
    numbers: u64,
    /// So many of those who wait are [`Asks::small`], and when somebody last looked whether they may go.
    small: usize,
    looked: Instant,
    watched: bool,
    waiting: usize,
    /// If anybody waits: since when somebody does without a break. And when the last of them was let in.
    wanted: Instant,
    let_in: Instant,
    /// The longest that one of them waited for a place which somebody else had, and when that was ([`PIECE`]).
    longest: (f64, Instant),
    owners: HashMap<Arc<str>, Owner>,
    /// Those of them who wait, and how many ever began to.
    asking: Asking,
    passed_by: Passed,
    came: u64,
    /// Where the last owner stood who was let in from those who waited.
    last: f64,
    /// So many places somebody has.
    held: usize,
    /// Since when nobody waits for one that somebody has, if nobody does, and how often all have begun anew. (Who waits only for
    /// the runtime's turn isn't kept from anything.)
    calm: Instant,
    short: bool,
    era: u64,
    /// Owners and databases that may be forgotten soon: they aren't there any more, but had something lately. Somebody looks after them.
    gone: HashSet<(Arc<str>, Arc<str>)>,
    sweeping: bool,
}

/// A place on its way.
struct Passing {
    /// Its task brings this back. (One that arrived for any other would hide that this one's own is stuck.)
    n: u64,
    since: Instant,
    /// What it goes by, unless that was asked again.
    runtime: Option<tokio::runtime::Handle>,
}

struct Owner {
    line: Line,
    percent: u8,
    databases: HashMap<Arc<str>, Database>,
    /// Those that wait, and where it is itself in the node's.
    asking: Asking,
    passed_by: Passed,
    asks: Option<(At, u64)>,
    since: u64,
    /// Where the last of its databases stood.
    last: f64,
}

struct Database {
    line: Line,
    /// Connections and the like.
    users: usize,
    /// By whose turn it is among them ([`Asks`]).
    waiting: BTreeMap<(u64, u64), Arc<Ask>>,
    /// Where it is in its owner's `asking` and `passed_by`.
    asks: Option<(At, u64)>,
    since: u64,
}

/// Somebody waits for a place, as whom, and where they stand in their database's line.
struct Ask(Mutex<Asked>, Asks, (u64, u64));

/// For what a place is asked.
#[derive(Clone, Copy)]
struct Asks {
    /// When its command began, in microseconds, and [`LATER`] for what it computed since, [`NEAR`] now.
    began: u64,
    /// It computed less than what needs no place, and asks only as its owner had much lately.
    small: bool,
}

impl Asks {
    /// Of a command that began then and computed so much, and asks now.
    fn of(began: Instant, used: Duration, small: bool, now: Instant) -> Asks {
        let (now, near) = (micros(now) as u64, NEAR.as_micros() as u64);
        Asks { began: (micros(began) as u64 + LATER * used.as_micros() as u64).clamp(now.saturating_sub(near), now + near), small }
    }
}

enum Asked {
    Waits(Waker),
    Has(Place),
    /// It needs none any more.
    Free,
    /// It isn't wanted any more.
    Gone,
}

impl Cores {
    /// `places` computes at a time.
    pub fn new(places: usize) -> Arc<Cores> {
        let (places, now) = (places.max(1), Instant::now());
        LazyLock::force(&EPOCH);
        Arc::new(Cores { state: Mutex::new(State { free: vec![(now, now); places], passing: VecDeque::new(), passed: now, numbers: 0, small: 0, looked: now, watched: false, waiting: 0, wanted: now, let_in: now, longest: (0.0, now), owners: HashMap::new(), asking: Asking::new(), passed_by: Passed::default(), came: 0, last: 0.0, held: 0, calm: now, short: false, era: 0, gone: HashSet::new(), sweeping: false }), last: AtomicUsize::new(0), changed: AtomicU32::new(Lately::ms(now).wrapping_sub(ALONE)), places })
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
        let last = state.last;
        let owner = state.owners.entry(who.owner.clone()).or_insert_with(|| Owner { line: Line::new(last), percent: who.percent, databases: HashMap::new(), asking: Asking::new(), passed_by: Passed::default(), asks: None, since: 0, last: 0.0 });
        // (What it had until now was for the plan before.)
        owner.line.look(owner.percent);
        owner.percent = who.percent;
        let database = owner.databases.entry(who.database.clone()).or_insert_with(|| Database { line: Line::new(owner.last), users: 0, waiting: BTreeMap::new(), asks: None, since: 0 });
        database.users += 1;
        let had = [owner.line.had.clone(), database.line.had.clone()];
        // (With another plan what runs counts for more or less.)
        state.again(who, Instant::now());
        drop(state);
        let mut owner = std::hash::DefaultHasher::new();
        who.owner.hash(&mut owner);
        let woken = Arc::new(Woken { at: AtomicU64::new(0), whom: Mutex::new(Waker::noop().clone()) });
        Arc::new(Runs { cores: self.clone(), who: who.clone(), owner: owner.finish() as usize | 1, had, now: Mutex::default(), goes_back: Mutex::default(), tells: OnceLock::new(), wakes: woken.clone().into(), woken })
    }

    /// Somebody waits for a place: who has one gives it back after a slice.
    pub fn wanted(&self) -> bool {
        self.state.lock().waiting > 0
    }

    /// For how long somebody waits by now and nobody was let in (tests).
    pub fn stands_still(&self) -> Duration {
        let (now, state) = (Instant::now(), self.state.lock());
        if state.waiting == 0 { Duration::ZERO } else { now.saturating_duration_since(state.wanted.max(state.let_in)) }
    }

    /// Whether nothing is kept here (tests).
    pub fn is_empty(&self) -> bool {
        self.state.lock().owners.is_empty()
    }

    /// A place now, or in turn: then `ask` hears of it.
    /// `rested`: the runtime had its turn after that.
    fn enter(self: &Arc<Self>, who: &Who, rested: Option<Instant>, asks: Asks, waker: impl FnOnce() -> Waker) -> Result<Place, Arc<Ask>> {
        let now = Instant::now();
        let mut state = self.state.lock();
        state.lost(now, self.places);
        if state.waiting == 0 && now.saturating_duration_since(state.calm) > REST {
            state.era += 1;
        }
        let (last, era, owed) = (state.last, state.era, OWED * state.longest(now).clamp(PIECE.0, PIECE.1));
        let owner = state.owners.get_mut(&who.owner).expect("it is there as long as its runs are");
        if owner.asking.is_empty() {
            owner.line.asks(owner.percent, last, owed, era, now);
        }
        let database = owner.databases.get_mut(&who.database).expect("as its owner");
        if database.waiting.is_empty() {
            database.line.asks(100, owner.last, owed, era, now);
        }
        // (Whoever took nothing for a while has let the runtime do what it wanted.)
        let place = state.free.pop().map(|(turn, since)| if now.saturating_duration_since(since) > RESTED { now } else { rested.map_or(turn, |r| r.max(turn)) });
        if state.waiting == 0
            && let Some(turn) = place
            && now.saturating_duration_since(turn) < ROUND
        {
            state.goes(&who.owner, &who.database, now);
            return Ok(Place { turn, row: ROUND, since: now, counted: Some(now) });
        }
        state.short |= state.held >= self.places;
        state.came += 1;
        let came = state.came;
        let ask = Arc::new(Ask(Mutex::new(Asked::Waits(waker())), asks, (asks.began, came)));
        state.small += usize::from(asks.small);
        if asks.small && !std::mem::replace(&mut state.watched, true) {
            Watch::over(self);
        }
        let State { owners, asking, passed_by, .. } = &mut *state;
        let owner = owners.get_mut(&who.owner).expect("as before");
        let database = owner.databases.get_mut(&who.database).expect("as before");
        database.waiting.insert(ask.2, ask.clone());
        if database.asks.is_none() {
            let at = At(database.line.stands_now(100, now));
            database.asks = Some((at, came));
            owner.asking.insert((at, came, who.database.clone()));
            database.since = owner.passed_by.comes(&who.database);
        }
        if owner.asks.is_none() {
            let at = At(owner.line.stands_now(owner.percent, now));
            owner.asks = Some((at, came));
            asking.insert((at, came, who.owner.clone()));
            owner.since = passed_by.comes(&who.owner);
        }
        if state.waiting == 0 {
            state.wanted = now;
        }
        state.waiting += 1;
        if let Some(turn) = place {
            self.next(state, (turn, ROUND), now);
        }
        Err(ask)
    }

    /// `who` gives back a place.
    fn leave(self: &Arc<Self>, who: &Who, place: Place, now: Instant) {
        let mut state = self.state.lock();
        state.lost(now, self.places);
        state.counted(who, place.counted, None);
        // (Whoever tells by themselves what they had asks each slice whether to give it back ([`Runs::yields`]), and keeps it only as
        // long as they are owed something. If that were a piece, being owed much would make more of it.)
        if place.counted.is_some() {
            state.waited_for(who, place.since, now);
        }
        state.held -= 1;
        self.next(state, (place.turn, place.row), now);
    }

    /// Whether `who` keeps a place, as what it was used for is counted now: if nobody waits.
    fn keeps(&self, who: &Who, place: &mut Place, now: Instant) -> bool {
        let mut state = self.state.lock();
        state.counted(who, place.counted, Some(now));
        place.counted = Some(now);
        state.waiting == 0
    }

    /// Whoever's turn it is has the place, unless it's the runtime's.
    fn next(self: &Arc<Self>, mut state: MutexGuard<'_, State>, (turn, row): (Instant, Duration), now: Instant) {
        if state.waiting == 0 || now.saturating_duration_since(turn) < row {
            state.settle((turn, row), now, self.places);
            return;
        }
        state.numbers += 1;
        let n = state.numbers;
        state.passing.push_back(Passing { n, since: now, runtime: tokio::runtime::Handle::try_current().ok() });
        state.passed = now;
        let first = !std::mem::replace(&mut state.watched, true);
        drop(state);
        self.pass(n);
        if first {
            Watch::over(self);
        }
    }

    /// Let the runtime have its turn, and then let in whoever's turn it is.
    fn pass(self: &Arc<Self>, n: u64) {
        let me = self.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => _ = runtime.spawn(me.goes_by(n)),
            Err(_) => _ = std::thread::spawn(move || me.arrives(n)),
        }
    }

    /// It comes back when its worker has nothing else to run, and has looked at the sockets.
    async fn goes_by(self: Arc<Self>, n: u64) {
        tokio::task::yield_now().await;
        self.arrives(n);
    }

    /// One that was on its way is there, unless it was late, and the next one has it already.
    fn arrives(&self, n: u64) {
        let mut state = self.state.lock();
        if let Some(at) = state.passing.iter().position(|p| p.n == n) {
            let (p, now) = (state.passing.remove(at).expect("it was found there"), Instant::now());
            state.settle((now, in_a_row(p.since, now)), now, self.places);
        }
    }

    /// Not by one of the runtime's threads: see to those that are late. Whether they are to be looked after any longer.
    fn looks_after(self: &Arc<Self>) -> bool {
        let now = Instant::now();
        let (again, watched) = {
            let mut state = self.state.lock();
            state.lost(now, self.places);
            let late = state.passing.iter_mut().filter(|p| now.saturating_duration_since(p.since) >= LATE);
            let again: Vec<_> = late.filter_map(|p| p.runtime.take_if(|r| has_a_sleeper(r)).map(|r| (p.n, r))).collect();
            if state.small > 0 && now.saturating_duration_since(state.looked) >= LETS_GO && !self.alone(now) {
                state.looked = now;
                state.lets_go(now);
            }
            state.watched = !state.passing.is_empty() || state.small > 0 || now.saturating_duration_since(state.passed) < WATCHED;
            (again, state.watched)
        };
        for (n, runtime) in again {
            drop(runtime.spawn(self.clone().goes_by(n)));
        }
        watched
    }

    /// Nobody asks for a place any more, and maybe has one.
    fn forget(self: &Arc<Self>, who: &Who, ask: &Ask) {
        let mut state = self.state.lock();
        match std::mem::replace(&mut *ask.0.lock(), Asked::Gone) {
            Asked::Waits(_) => {
                if let Some(d) = state.owners.get_mut(&who.owner).and_then(|o| o.databases.get_mut(&who.database)) {
                    d.waiting.remove(&ask.2);
                }
                state.small -= usize::from(ask.1.small);
                state.one_less(&who.owner, &who.database, Instant::now());
            }
            Asked::Has(place) => {
                drop(state);
                self.leave(who, place, Instant::now());
            }
            Asked::Free | Asked::Gone => {}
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
        } else if stays || o.databases.is_empty() {
            state.gone.insert((who.owner.clone(), who.database.clone()));
            let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
            if std::mem::replace(&mut state.sweeping, true) {
                return;
            }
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

/// For how long places may be in use after the runtime's turn, if that began then.
fn in_a_row(since: Instant, now: Instant) -> Duration {
    now.saturating_duration_since(since).clamp(ROUND, IN_A_ROW)
}

/// Many were there, and few are left.
fn shrink<T>(map: &mut HashMap<Arc<str>, T>) {
    if map.capacity() > 64 && map.len() < map.capacity() / 8 {
        map.shrink_to(map.len() * 2);
    }
}

/// Whether a thread of it has nothing to do.
fn has_a_sleeper(runtime: &tokio::runtime::Handle) -> bool {
    let m = runtime.metrics();
    // (Once for falling asleep, and once for waking up.)
    (0..m.num_workers()).any(|w| m.worker_park_unpark_count(w) % 2 == 1)
}

/// Looks after places on their way: one thread for all, which has nothing to do with any runtime. While there are none it sleeps, without
/// a timer.
#[derive(Default)]
struct Watch {
    over: Mutex<Vec<Weak<Cores>>>,
    call: Condvar,
}

impl Watch {
    fn over(cores: &Arc<Cores>) {
        static WATCH: LazyLock<Watch> = LazyLock::new(Watch::default);
        static BEGINS: Once = Once::new();
        WATCH.over.lock().push(Arc::downgrade(cores));
        WATCH.call.notify_one();
        // (Without a thread for it they still go by the runtime.)
        BEGINS.call_once(|| _ = std::thread::Builder::new().name("cores".into()).spawn(|| WATCH.run()));
    }

    fn run(&self) {
        loop {
            let mut over = self.over.lock();
            while over.is_empty() {
                self.call.wait(&mut over);
            }
            drop(over);
            std::thread::sleep(LATE / 4);
            // (Who comes meanwhile is in the new list, and isn't lost with those who go.)
            let mut all = std::mem::take(&mut *self.over.lock());
            all.retain(|c| c.upgrade().is_some_and(|c| c.looks_after()));
            self.over.lock().append(&mut all);
        }
    }
}

impl State {
    /// A place that is here, whose runtime had its turn then, and for how long it may be in use: for whoever's turn it is, if anybody waits.
    fn settle(&mut self, (turn, row): (Instant, Duration), now: Instant, places: usize) {
        if self.waiting == 0 {
            self.free.push((turn, now));
            return;
        }
        self.grant((turn, row), now);
        // (Who still waits is kept from it now.)
        self.short |= self.waiting > 0 && self.held >= places;
    }

    /// The runtime doesn't come to these.
    fn lost(&mut self, now: Instant, places: usize) {
        while self.passing.front().is_some_and(|p| now.saturating_duration_since(p.since) >= LOST) {
            self.passing.pop_front();
            self.settle((now, IN_A_ROW), now, places);
        }
    }

    /// Whose turn it is of those who wait: the owner and the database, and for each whether that is because they have waited for too long.
    fn first(&mut self, now: Instant) -> Option<[(Arc<str>, bool); 2]> {
        // (Never less than before: the clock was looked at before the lock was taken, and with many threads that may be 70 ms ago. Then
        // whoever has a place would stand further in front than what is kept in order says.)
        let keeps = |asks: &mut Option<(At, u64)>, at: f64| {
            let asks = asks.as_mut().expect("who is in `asking` knows where");
            asks.0 = asks.0.max(At(at));
            asks.0.0
        };
        let State { owners, asking, passed_by, .. } = self;
        let owner = match passed_by.overdue() {
            Some(name) => (name, true),
            None => (least(asking, |n| {
                let o = owners.get_mut(n).expect("who waits is there");
                keeps(&mut o.asks, o.line.stands_now(o.percent, now))
            })?, false),
        };
        let Owner { asking, passed_by, databases, .. } = owners.get_mut(&owner.0)?;
        let database = match passed_by.overdue() {
            Some(name) => (name, true),
            None => (least(asking, |n| {
                let d = databases.get_mut(n).expect("who waits is there");
                keeps(&mut d.asks, d.line.stands_now(100, now))
            })?, false),
        };
        Some([owner, database])
    }

    /// `who` may stand further in front than before, if they wait: what runs and isn't counted yet was in it, and is over, or counts
    /// otherwise.
    fn again(&mut self, who: &Who, now: Instant) {
        let State { owners, asking, .. } = self;
        let Some(o) = owners.get_mut(&who.owner) else { return };
        let moves = |asking: &mut Asking, asks: &mut Option<(At, u64)>, name: &Arc<str>, at: f64| {
            if let Some((was, came)) = *asks {
                asking.remove(&(was, came, name.clone()));
                asking.insert((At(at), came, name.clone()));
                *asks = Some((At(at), came));
            }
        };
        moves(asking, &mut o.asks, &who.owner, o.line.stands_now(o.percent, now));
        if let Some(d) = o.databases.get_mut(&who.database) {
            moves(&mut o.asking, &mut d.asks, &who.database, d.line.stands_now(100, now));
        }
    }

    /// Whether these, who are the first of those who wait, had less than `who`, by `slice` at least, or have waited for too long.
    fn is_next(&mut self, who: &Who, [(owner, o_overdue), (database, d_overdue)]: &[(Arc<str>, bool); 2], slice: f64, now: Instant) -> bool {
        let (last, era) = (self.last, self.era);
        let mut of = |owner: &str| self.owners.get_mut(owner).map_or(0.0, |o| o.line.stands_in(o.percent, last, era, now));
        if *owner != who.owner {
            return *o_overdue || of(owner) + slice < of(&who.owner);
        }
        let Some(o) = self.owners.get_mut(owner) else { return false };
        let last = o.last;
        let mut of = |database: &str| o.databases.get_mut(database).map_or(0.0, |d| d.line.stands_in(100, last, era, now));
        *database != who.database && (*d_overdue || of(database) + slice < of(&who.database))
    }

    /// A place of `who` isn't counted since `was`, and from here on since `from`.
    fn counted(&mut self, who: &Who, was: Option<Instant>, from: Option<Instant>) {
        let Some(o) = self.owners.get_mut(&who.owner) else { return };
        o.line.counted(was, from);
        if let Some(d) = o.databases.get_mut(&who.database) {
            d.line.counted(was, from);
        }
        self.again(who, Instant::now());
    }

    fn longest(&self, now: Instant) -> f64 {
        self.longest.0 * (-now.saturating_duration_since(self.longest.1).as_secs_f64()).exp2()
    }

    /// `who` had a place since then. (What counts isn't how much was done with it, and only from when somebody waited.)
    fn waited_for(&mut self, who: &Who, since: Instant, now: Instant) {
        if self.waiting == 0 {
            return;
        }
        let percent = self.owners.get(&who.owner).map_or(100, |o| o.percent.max(1));
        let piece = now.saturating_duration_since(since.max(self.wanted)).as_secs_f64() * 1e8 / f64::from(percent);
        if piece > PIECE.0 && piece > self.longest(now) {
            self.longest = (piece, now);
        }
    }

    /// This one is let in. Where it stands, and its database.
    fn goes(&mut self, owner: &str, database: &str, now: Instant) -> Option<(f64, f64)> {
        self.held += 1;
        let o = self.owners.get_mut(owner)?;
        Some((o.line.goes(o.percent, now), o.databases.get_mut(database)?.line.goes(100, now)))
    }

    /// A place for whoever's turn it is of those who wait.
    fn grant(&mut self, (turn, row): (Instant, Duration), now: Instant) {
        let Some([(name, o_overdue), (database, d_overdue)]) = self.first(now) else { return };
        let Some(ask) = self.owners.get_mut(&name).and_then(|o| o.databases.get_mut(&database)).and_then(|d| d.waiting.pop_first()).map(|(_, a)| a) else { return };
        self.small -= usize::from(ask.1.small);
        // (Only here: whoever takes a free place may have had much more than those who come next. And so has who waited for too long: if
        // the others began there after a rest, they'd stand behind all who never rest.)
        if let Some((at, of_database)) = self.goes(&name, &database, now)
            && let Some(o) = self.owners.get_mut(&name)
        {
            if !o_overdue {
                self.last = self.last.max(at);
            }
            if !d_overdue {
                o.last = o.last.max(of_database);
            }
        }
        self.had_a_turn(&name, &database);
        self.one_less(&name, &database, now);
        self.let_in = now;
        // (Who goes takes its place in the queue along, under the same lock: this one is there.)
        if let Asked::Waits(waker) = std::mem::replace(&mut *ask.0.lock(), Asked::Has(Place { turn, row, since: now, counted: Some(now) })) {
            waker.wake();
        }
    }

    /// Small commands whose owner isn't heavy any more go on without a place: whoever comes now with one does too, and would pass them.
    fn lets_go(&mut self, now: Instant) {
        let mut go = Vec::new();
        for (_, _, name) in &self.asking {
            let Some(o) = self.owners.get_mut(name).filter(|o| o.line.had.lately.get(now) < HEAVY) else { continue };
            for (_, _, database) in &o.asking {
                let Some(d) = o.databases.get_mut(database) else { continue };
                d.waiting.retain(|_, ask| {
                    if ask.1.small {
                        go.push((name.clone(), database.clone(), ask.clone()));
                    }
                    !ask.1.small
                });
            }
        }
        for (owner, database, ask) in go {
            self.small -= 1;
            self.one_less(&owner, &database, now);
            if let Asked::Waits(waker) = std::mem::replace(&mut *ask.0.lock(), Asked::Free) {
                waker.wake();
            }
        }
    }

    /// A turn is given to these, who stand in the line for the next one from here on, if more of theirs wait.
    fn had_a_turn(&mut self, owner: &Arc<str>, database: &Arc<str>) {
        let Some(o) = self.owners.get_mut(owner) else { return };
        for (passed_by, since, name) in [(&mut self.passed_by, Some(&mut o.since), owner), (&mut o.passed_by, o.databases.get_mut(database).map(|d| &mut d.since), database)] {
            passed_by.turns += 1;
            if let Some(since) = since {
                passed_by.goes(*since, name);
                *since = passed_by.comes(name);
            }
        }
    }

    /// One who waited for a place of `database` isn't in its queue any more.
    fn one_less(&mut self, owner: &Arc<str>, database: &Arc<str>, now: Instant) {
        self.waiting -= 1;
        if self.waiting == 0 && std::mem::take(&mut self.short) {
            self.calm = now;
        }
        let Some(o) = self.owners.get_mut(owner) else { return };
        if let Some(d) = o.databases.get_mut(database)
            && d.waiting.is_empty()
            && let Some((at, came)) = d.asks.take()
        {
            o.asking.remove(&(at, came, database.clone()));
            o.passed_by.goes(d.since, database);
        }
        if o.asking.is_empty()
            && let Some((at, came)) = o.asks.take()
        {
            self.asking.remove(&(at, came, owner.clone()));
            self.passed_by.goes(o.since, owner);
        }
    }

    /// Forget who isn't there any more and has had nothing lately. Whether all who are left are there. (It looks only at those who went:
    /// many may be there.)
    fn sweep(&mut self, now: Instant) -> bool {
        let State { gone, owners, .. } = self;
        gone.retain(|(owner, database)| {
            let Some(o) = owners.get_mut(owner) else { return false };
            if let Some(d) = o.databases.get(database) {
                if d.users > 0 || !d.is_nothing(now) {
                    // (Who came back is looked after when they go again.)
                    return d.users == 0;
                }
                o.databases.remove(database);
                shrink(&mut o.databases);
            }
            if o.is_nothing(now) {
                owners.remove(owner);
                return false;
            }
            o.databases.is_empty()
        });
        shrink(owners);
        if gone.is_empty() {
            *gone = HashSet::new();
        }
        gone.is_empty()
    }
}

impl Owner {
    fn is_nothing(&self, now: Instant) -> bool {
        self.databases.is_empty() && self.line.had.lately.get(now) < NOTHING
    }
}

impl Database {
    fn is_nothing(&self, now: Instant) -> bool {
        self.users == 0 && self.line.had.lately.get(now) < NOTHING
    }
}

/// What one connection computes, one command after the other.
pub struct Runs {
    cores: Arc<Cores>,
    who: Who,
    /// Its owner's name, as a number that isn't zero.
    owner: usize,
    /// What its owner had, and its database.
    had: [Arc<Had>; 2],
    now: Mutex<Now>,
    /// Called when others have the thread ([`Runs::with_its_place`]).
    goes_back: Mutex<Option<GoesBack>>,
    tells: OnceLock<Tells>,
    woken: Arc<Woken>,
    /// It is what wakes the command.
    wakes: Waker,
}

type GoesBack = Arc<dyn Fn() + Send + Sync>;

/// Told of working time.
pub type Tells = Arc<dyn Fn(Duration) + Send + Sync>;

/// Where a command's time went. What is left of `all` it waited for something else: a lock, the disk, its client, or that it goes on
/// after a rest it took by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Took {
    pub all: Duration,
    /// For a place.
    pub place: Duration,
    pub computed: Duration,
    /// For what it was said to wait for ([`Runs::waits_for`]): its commit to be stored, and memory.
    pub commit: Duration,
    pub memory: Duration,
    /// It was woken and no thread came to it, or it had one that no processor came to.
    pub ready: Duration,
    /// So long it held its thread at a stretch, at most ([`steps`]).
    pub longest: Duration,
    /// So long it was busy with one thing at a stretch, at most, and with what ([`Runs::doing`]). Empty: with none that has a name.
    pub piece: Duration,
    pub piece_in: &'static str,
}

impl Took {
    /// It was busy with `what` for so long.
    fn was(&mut self, what: &'static str, piece: Duration) {
        if piece > self.piece {
            (self.piece, self.piece_in) = (piece, what);
        }
    }

    pub fn other(&self) -> Duration {
        self.all.saturating_sub(self.place + self.computed + self.commit + self.memory + self.ready)
    }
}

/// What a command may wait for that has a number of its own in [`Took`].
#[derive(Clone, Copy, Debug)]
pub enum For {
    /// A turn of another kind than a place here.
    Place,
    Commit,
    Memory,
}

/// Wakes whoever has the command, and keeps when that was asked first.
struct Woken {
    /// Microseconds since [`EPOCH`], and 0 if it isn't woken.
    at: AtomicU64,
    whom: Mutex<Waker>,
}

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if self.at.load(Relaxed) == 0 {
            self.at.store((micros(Instant::now()) as u64).max(1), Relaxed);
        }
        self.whom.lock().wake_by_ref();
    }
}

#[derive(Default)]
struct Now {
    /// It computes since then.
    since: Option<Computes>,
    /// Of the command that runs.
    used: Duration,
    /// Working time that nobody was told of yet.
    work: Duration,
    /// Since `since`, what isn't.
    apart: Duration,
    place: Option<Place>,
    ask: Option<Arc<Ask>>,
    /// It asks for so many beside.
    beside: usize,
    /// It waits for one since then.
    asked: Option<Instant>,
    /// Where its time went so far, and when it began and last gave its thread back.
    took: Took,
    began: Option<Instant>,
    paused: Option<Instant>,
    /// What it does now with the runtime's thread.
    step: Option<Step>,
    /// What it is busy with by name, and since when, or since it has the thread.
    doing: &'static str,
    marked: Option<Instant>,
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
        if let Some(place) = now.place {
            self.cores.leave(&self.who, place, Instant::now());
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

    /// The same for so little that nobody has to take turns for it: unless they did much of it, its owner doesn't count as being there, and it doesn't count
    /// where they stand in the line.
    pub fn did(&self, worked: Duration) {
        let now = Instant::now();
        let granted = if self.is_heavy_at(now) { Duration::ZERO } else { worked };
        self.had.iter().for_each(|h| h.add_with(granted, worked, now));
        if self.had[0].lately.get(now) >= HEAVY {
            self.asks();
        }
    }

    /// Whether its owner takes more than what is taken for granted while others are there.
    pub fn is_heavy(&self) -> bool {
        self.is_heavy_at(Instant::now())
    }

    fn is_heavy_at(&self, now: Instant) -> bool {
        !self.cores.alone(now) && self.had[0].lately.get(now) >= HEAVY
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
        (now.took, now.paused, now.asked, now.doing) = (Took::default(), None, None, "");
        let step = Step::begins();
        now.began = Some(step.began());
        Self::start_at(&mut now, step.began());
        now.step = Some(step);
    }

    /// Where the time of the command went that was polled last ([`Timed`]).
    pub fn took(&self) -> Took {
        let now = self.now.lock();
        Took { all: now.began.zip(now.paused).map_or(Duration::ZERO, |(began, paused)| paused - began), ..now.took }
    }

    /// From here on it's busy with `what`: a name out of the program, never anything of a client's. What it was busy with before, to go back to.
    pub fn doing(&self, what: &'static str) -> &'static str {
        let (at, mut now) = (Instant::now(), self.now.lock());
        let before = std::mem::replace(&mut now.doing, what);
        if let Some(marked) = now.marked.replace(at) {
            now.took.was(before, at.saturating_duration_since(marked));
        }
        before
    }

    /// `f` is a wait for `what`.
    pub async fn waits_for<F: Future>(&self, what: For, f: F) -> F::Output {
        // (What it computes meanwhile, or waits for a thread, isn't counted twice.)
        let counted = || {
            let now = self.now.lock();
            let t = &now.took;
            t.place + t.computed + t.ready + t.commit + t.memory + now.since.map_or(Duration::ZERO, |s| s.began().elapsed())
        };
        let (began, before) = (Instant::now(), counted());
        let r = f.await;
        let waited = began.elapsed().saturating_sub(counted().saturating_sub(before));
        let took = &mut self.now.lock().took;
        *match what {
            For::Place => &mut took.place,
            For::Commit => &mut took.commit,
            For::Memory => &mut took.memory,
        } += waited;
        r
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
            let worked = since.until(at);
            let granted = if now.place.is_none() { FREE.saturating_sub(now.used) } else { Duration::ZERO };
            now.used += worked;
            now.took.computed += worked;
            now.took.ready += at.saturating_duration_since(since.began()).saturating_sub(worked);
            self.had.iter().for_each(|h| h.add_with(granted, worked, at));
            now.work += worked.saturating_sub(now.apart);
        }
    }

    fn start(now: &mut Now) {
        Self::start_at(now, Instant::now());
    }

    fn start_at(now: &mut Now, at: Instant) {
        now.apart = Duration::ZERO;
        now.marked = Some(at);
        now.since = Some(Computes::since(at));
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
        self.had.iter().for_each(|h| h.add(worked, at));
    }

    /// Its owner and its database had so much more, somewhere this doesn't see (another process, say). It takes no place.
    pub fn had(&self, worked: Duration) {
        self.asks();
        self.add(worked, Instant::now());
    }

    /// Do it here, on another thread than the command's, and without a place: others wait for what it lets go of, so it can't wait
    /// for its turn. It counts all the same, and is working time. (Only for what took more to come to, with a place: whatever is
    /// cheap to ask for and long to do would get around them here.)
    pub fn aside<T>(&self, f: impl FnOnce() -> T) -> T {
        let began = thread_clock();
        let r = f();
        let worked = thread_clock().saturating_sub(began);
        self.had(worked);
        self.now.lock().work += worked;
        r
    }

    /// It has the thread.
    fn resume(&self) {
        Self::start(&mut self.now.lock());
    }

    /// The same where it was woken for it.
    fn resume_woken(&self) {
        let woken = self.woken.at.swap(0, Relaxed);
        let (mut now, step) = (self.now.lock(), Step::begins());
        Self::start_at(&mut now, step.began());
        // (It may have been woken while it still ran.)
        if let (1.., Some(paused)) = (woken, now.paused) {
            now.took.ready += step.began().saturating_duration_since(paused.max(*EPOCH + Duration::from_micros(woken)));
        }
        now.step = Some(step);
    }

    /// Others have the thread, and its place.
    fn pause(&self) {
        let (at, mut now) = (Instant::now(), self.now.lock());
        self.count(&mut now, at);
        now.paused = Some(at);
        if let Some(step) = now.step.take() {
            now.took.longest = now.took.longest.max(step.held_until(at));
        }
        if let Some(marked) = now.marked.take() {
            let doing = now.doing;
            now.took.was(doing, at.saturating_duration_since(marked));
        }
        if let Some(place) = now.place.take() {
            self.cores.leave(&self.who, place, at);
        }
        let much = now.work >= TOLD;
        drop(now);
        let goes_back = self.goes_back.lock().clone();
        if let Some(give) = goes_back {
            give();
        }
        if much {
            self.told(TOLD);
        }
    }

    /// Something else that is only for who computes: `give` is called each time that others have the thread, whatever is waited for,
    /// as its place goes back then. (Not in [`Runs::go_on`], which waits for a place and nothing else.)
    pub fn with_its_place(&self, give: impl Fn() + Send + Sync + 'static) {
        *self.goes_back.lock() = Some(Arc::new(give));
    }

    /// The one way to a place.
    fn enter(&self, now: &Now, rested: Option<Instant>, small: bool, waker: impl FnOnce() -> Waker) -> Result<Place, Arc<Ask>> {
        debug_assert!(now.place.is_none() && now.ask.is_none(), "who has a place, or waits for one, asks for no other");
        self.cores.enter(&self.who, rested, {
            let at = Instant::now();
            Asks::of(now.began.unwrap_or(at), now.used, small, at)
        }, waker)
    }

    /// Whom it computes for.
    pub fn who(&self) -> &Who {
        &self.who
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
                Asked::Has(place) => {
                    let mut place = *place;
                    // (If it stood in the runtime's queue for long with its place, that was the runtime's turn.)
                    let here = Instant::now();
                    if here.saturating_duration_since(place.since) >= ROUND {
                        (place.turn, place.row) = (here, in_a_row(place.since, here));
                    }
                    *asked = Asked::Gone;
                    drop(asked);
                    (now.place, now.ask) = (Some(place), None);
                    if let Some(asked) = now.asked.take() {
                        now.took.place += place.since.saturating_duration_since(asked);
                    }
                    return true;
                }
                Asked::Free => {
                    *asked = Asked::Gone;
                    drop(asked);
                    now.ask = None;
                    if let Some(asked) = now.asked.take() {
                        now.took.place += asked.elapsed();
                    }
                    // (It looks again below, as one that has just come: those who were let go with it may have made their owner heavy by now.)
                }
                Asked::Waits(w) if !now.ends => {
                    *w = waker();
                    return false;
                }
                _ => {}
            }
        }
        if now.ends {
            self.waits_no_more(&mut now);
            return true;
        }
        // It does nothing but wait for a place beside, or take the one that it was given.
        if now.beside > 0 {
            return true;
        }
        // (It has just got the thread, if it's a command's: that saves a look at the clock.)
        if now.used < FREE && !self.is_heavy_at(now.since.map_or_else(Instant::now, |s| s.began())) {
            return true;
        }
        match self.enter(&now, now.rested, now.used < FREE, waker) {
            Ok(place) => now.place = Some(place),
            Err(ask) => (now.ask, now.asked) = (Some(ask), Some(Instant::now())),
        }
        now.place.is_some()
    }

    /// It is to end, and wants no place any more. (It never had one, and waited for it all the same.)
    fn waits_no_more(&self, now: &mut Now) {
        if let Some(ask) = now.ask.take() {
            self.cores.forget(&self.who, &ask);
        }
        if let Some(asked) = now.asked.take() {
            now.took.place += asked.elapsed();
        }
    }

    /// In the middle of work without a pause, on a thread that nobody else needs: go on if it's still its turn, or wait
    /// for the next one here. `ends`: asked meanwhile, every few milliseconds, whether it is to end.
    pub fn go_on<E>(&self, mut ends: impl FnMut() -> Result<(), E>) -> Result<(), E> {
        {
            let (at, mut now) = (Instant::now(), self.now.lock());
            self.count(&mut now, at);
            if let Some(marked) = now.marked.take() {
                let doing = now.doing;
                now.took.was(doing, at.saturating_duration_since(marked));
            }
            if let Some(mut place) = now.place.take() {
                if self.cores.keeps(&self.who, &mut place, at) {
                    now.place = Some(place);
                } else {
                    self.cores.leave(&self.who, place, at);
                }
            }
        }
        self.told(TOLD);
        let _back = Back(self);
        let me = std::thread::current();
        loop {
            // (Its first milliseconds are over, whatever its owner had.)
            {
                let mut now = self.now.lock();
                now.used = now.used.max(FREE);
            }
            if self.may(|| Arc::new(Unpark(me.clone())).into()) {
                // (Let through without a place, because it is to end.)
                let ended = self.now.lock().ends;
                return if ended { ends() } else { Ok(()) };
            }
            if let Err(e) = ends() {
                self.waits_no_more(&mut self.now.lock());
                return Err(e);
            }
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }

    /// Wait for something on this thread, without a place, and without counting it. Only where what else the thread had to do goes on on
    /// another one ([`steps::aside`]), or on one that isn't the runtime's: a thread that is held so shows nowhere.
    pub fn waits<T>(&self, f: impl FnOnce() -> T) -> T {
        self.pause();
        let _back = Back(self);
        f()
    }

    /// Whether somebody waits for a place who had less than this one, by `slice` at least. (Who only looks for [`Cores::wanted`] gives
    /// its place back to whoever asks, and asks again: that shares by turns, and not by what each of them had.)
    pub fn yields(&self, slice: Duration) -> bool {
        let (now, mut state) = (Instant::now(), self.cores.state.lock());
        let Some(next) = state.first(now) else { return false };
        state.is_next(&self.who, &next, slice.as_micros() as f64, now)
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
        let (mut asks, began) = (Asks(self, None), Instant::now());
        if let Some(place) = own {
            self.cores.leave(&self.who, place, Instant::now());
        }
        let place = std::future::poll_fn(|cx| {
            if let Some(ask) = &asks.1 {
                let mut asked = ask.0.lock();
                return match &mut *asked {
                    Asked::Has(place) => {
                        let place = *place;
                        *asked = Asked::Gone;
                        Poll::Ready(place)
                    }
                    Asked::Waits(w) => {
                        w.clone_from(cx.waker());
                        Poll::Pending
                    }
                    Asked::Free | Asked::Gone => unreachable!("only who asks goes, and it isn't small"),
                };
            }
            let entered = self.enter(&self.now.lock(), None, false, || cx.waker().clone());
            match entered {
                Ok(place) => Poll::Ready(place),
                Err(ask) => {
                    asks.1 = Some(ask);
                    Poll::Pending
                }
            }
        })
        .await;
        drop(asks);
        self.now.lock().took.place += place.since.saturating_duration_since(began);
        Beside { runs: self.clone(), place, since: Some(Instant::now()) }
    }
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
    place: Place,
    /// `None`: what was done with it is counted already.
    since: Option<Instant>,
}

impl Beside {
    /// What is done with it is told as it's seen ([`Runs::had`]).
    pub fn uncounted(mut self) -> Self {
        self.since = None;
        self.runs.cores.state.lock().counted(&self.runs.who, self.place.counted.take(), None);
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
        self.runs.cores.leave(&self.runs.who, self.place, now);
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
        {
            debug_assert!(!self.runs.wakes.will_wake(cx.waker()), "one command inside another of the same connection would wake itself for ever");
            let mut whom = self.runs.woken.whom.lock();
            if !whom.will_wake(cx.waker()) {
                whom.clone_from(cx.waker());
            }
        }
        match self.begins.take() {
            Some(waited) => {
                self.runs.woken.at.store(0, Relaxed);
                self.runs.begin(waited);
            }
            None => self.runs.resume_woken(),
        }
        // (Also if it panics.)
        let _pause = Pause(self.runs);
        let runs = self.runs;
        Pin::new(&mut self.f).poll(&mut Context::from_waker(&runs.wakes))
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

    /// A command that begins now, and isn't small.
    fn begins() -> Asks {
        Asks::of(Instant::now(), Duration::ZERO, false, Instant::now())
    }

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
                        // (What goes on after that would have the thread beside whatever the test does next.)
                        if over.load(Relaxed) {
                            break;
                        }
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

    /// Where a command's time went: each part is at least what it was made to be, and they don't overlap.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_command_knows_where_its_time_went() {
        let cores = Cores::new(1);
        let (runs, other) = (cores.runs(&who("a", "a")), cores.runs(&who("b", "b")));
        // Somebody has the only place, until 40 ms after it was asked for.
        let holds = std::thread::spawn(move || {
            let held = other.cores.enter(&other.who, None, begins(), || Waker::noop().clone()).ok().unwrap();
            while other.cores.state.lock().waiting == 0 {
                std::thread::sleep(MS);
            }
            std::thread::sleep(MS * 40);
            other.cores.leave(&other.who, held, Instant::now());
        });
        while cores.state.lock().held == 0 {
            tokio::time::sleep(MS).await;
        }
        let of = runs.clone();
        let command = tokio::spawn(async move {
            let runs = of.clone();
            // (Its first milliseconds need no place.)
            let work = std::pin::pin!(async move {
                compute(FREE.as_millis() as u64 + 1);
                tokio::task::yield_now().await;
                Gate::new(&runs, std::pin::pin!(async { compute(20) })).await;
                // (Each sleep begins within what is waited for: a machine that is busy may stop here for a while.)
                runs.waits_for(For::Commit, async { tokio::time::sleep(MS * 40).await }).await;
                runs.waits_for(For::Memory, async { tokio::time::sleep(MS * 25).await }).await;
                // It's woken, and its one worker has something else to do.
                let (tell, told) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let _ = tell.send(());
                    compute(30);
                });
                told.await.unwrap();
                tokio::time::sleep(MS * 50).await;
            });
            Timed::new(&of, None, work).await;
        });
        command.await.unwrap();
        holds.join().unwrap();
        let t = runs.took();
        // (A machine that is busy may stop it on its way into each wait, and that isn't waiting yet: so there's room in all of them.)
        let least = [(t.place, 30), (t.computed, 26), (t.longest, 20), (t.commit, 25), (t.memory, 15), (t.ready, 20), (t.other(), 30)];
        assert!(least.iter().all(|(had, least)| *had >= MS * *least), "{t:?}");
        assert!(t.place + t.computed + t.commit + t.memory + t.ready <= t.all, "{t:?}");
        // The next one begins anew.
        Timed::new(&runs, None, std::pin::pin!(async {})).await;
        assert!(runs.took().all < t.all / 2 && runs.took().commit.is_zero(), "{:?}", runs.took());
    }

    /// What a command was busy with longest at a stretch is known by name: a rest ends it, and so does something else.
    #[tokio::test]
    async fn a_command_knows_what_it_was_busy_with_longest() {
        let cores = Cores::new(1);
        let runs = cores.runs(&who("a", "a"));
        let command = std::pin::pin!(async {
            compute(2);
            let before = runs.doing("sort");
            compute(20);
            tokio::task::yield_now().await;
            compute(20);
            assert_eq!(runs.doing("scan"), "sort");
            compute(60);
            assert_eq!(runs.doing(before), "scan");
            compute(2);
        });
        Timed::new(&runs, None, command).await;
        let took = runs.took();
        assert!(took.piece_in == "scan" && took.piece >= 60 * MS && took.piece <= took.longest, "{took:?}");
        // The next one begins anew.
        Timed::new(&runs, None, std::pin::pin!(async { compute(1) })).await;
        assert_eq!(runs.took().piece_in, "");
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

    /// One place, ten customers with pieces of 60 ms, and one with pieces of 5: it has as much time as each of them, and not as
    /// many turns. (Nobody computes here, so a busy machine changes little.)
    #[tokio::test]
    async fn a_share_is_of_time_however_long_the_pieces_are() {
        let cores = Cores::new(1);
        let (over, mut all) = (Arc::new(AtomicBool::new(false)), vec![]);
        for n in 0..11 {
            // (Each has two that want a place, so that it always waits for one.)
            let had = Arc::new(AtomicUsize::new(0));
            for _ in 0..2 {
                let (runs, over, had) = (cores.runs(&who(&format!("o{n}"), "d")), over.clone(), had.clone());
                let piece = MS * if n == 0 { 5 } else { 60 };
                tokio::spawn(async move {
                    while !over.load(Relaxed) {
                        let place = runs.beside().await;
                        tokio::time::sleep(piece).await;
                        place.end(piece);
                        had.fetch_add(piece.as_millis() as usize, Relaxed);
                    }
                });
            }
            all.push(had);
        }
        tokio::time::sleep(Duration::from_secs(8)).await;
        over.store(true, Relaxed);
        let had: Vec<usize> = all.iter().map(|h| h.load(Relaxed)).collect();
        let others = had[1..].iter().sum::<usize>() / 10;
        assert!(had[0] * 2 > others, "{had:?}");
    }

    /// Each of these asks again as soon as it had its place, for 100 ms as they say. Whose turn it was, so many times. (No time
    /// passes for that.)
    async fn turns(asks: &mut [(usize, Arc<Runs>)], n: usize) -> Vec<usize> {
        let mut all: Vec<_> = asks.iter().map(|(_, r)| Box::pin(r.beside())).collect();
        let mut turns = vec![];
        while turns.len() < n {
            let (k, place) = std::future::poll_fn(|cx| {
                // (All of them, for each to ask.)
                let mut there = Poll::Pending;
                for (k, ask) in all.iter_mut().enumerate() {
                    if let Poll::Ready(place) = ask.as_mut().poll(cx) {
                        there = Poll::Ready((k, place));
                    }
                }
                there
            })
            .await;
            place.end(100 * MS);
            turns.push(asks[k].0);
            all[k] = Box::pin(asks[k].1.beside());
        }
        turns
    }

    /// Who had the cores alone for an hour doesn't wait for as long afterwards.
    #[tokio::test]
    async fn who_was_alone_isnt_behind_for_long() {
        let cores = Cores::new(1);
        let (busy, other) = (cores.runs(&who("busy", "d")), cores.runs(&who("other", "d")));
        for _ in 0..100 {
            busy.beside().await.end(Duration::from_secs(36));
        }
        tokio::time::sleep(REST + 30 * MS).await;
        // (Each asks twice, so that both always wait.)
        let had = turns(&mut [(0, busy.clone()), (0, busy), (1, other.clone()), (1, other)], 80).await;
        let first = had[1..].iter().position(|n| *n == 0).expect("it has a turn");
        assert!(first <= 3, "{had:?}");
        assert!(had[40..].iter().filter(|n| **n == 0).count() >= 18, "{had:?}");
    }

    /// Four connections that ask at once are let in before the first one's time is counted, and then pause for a moment: what they
    /// had too much isn't forgotten by that. (Found by rv-wire. The places are held by sleeping.)
    #[tokio::test]
    async fn a_pause_after_each_round_is_no_way_to_more() {
        let cores = Cores::new(4);
        let (over, had) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        for n in 0..12 {
            let (runs, over) = (cores.runs(&who(&format!("o{n}"), "d")), over.clone());
            tokio::spawn(async move {
                while !over.load(Relaxed) {
                    let place = runs.beside().await;
                    tokio::time::sleep(10 * MS).await;
                    drop(place);
                }
            });
        }
        let (runs, began) = (cores.runs(&who("pauses", "d")), Instant::now());
        while began.elapsed() < 5000 * MS {
            let mut round = tokio::task::JoinSet::new();
            for _ in 0..4 {
                let (runs, had) = (runs.clone(), had.clone());
                round.spawn(async move {
                    let place = runs.beside().await;
                    let since = Instant::now();
                    tokio::time::sleep(100 * MS).await;
                    drop(place);
                    had.fetch_add(since.elapsed().as_millis() as usize, Relaxed);
                });
            }
            round.join_all().await;
            tokio::time::sleep(60 * MS).await;
        }
        over.store(true, Relaxed);
        let share = had.load(Relaxed) as f64 / began.elapsed().as_millis() as f64;
        assert!(share < 1.6 * 4.0 / 13.0, "{share} places of 4, among 13");
    }

    /// Commands of so many milliseconds one after the other, which sleep in their places: how much they had, and the longest.
    fn sleepers(cores: &Arc<Cores>, owner: &str, connections: usize, piece: u64, over: &Arc<AtomicBool>) -> Arc<[AtomicUsize; 2]> {
        let told = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        for _ in 0..connections {
            let (runs, over, told) = (cores.runs(&who(owner, "d")), over.clone(), told.clone());
            tokio::spawn(async move {
                while !over.load(Relaxed) {
                    let asked = Instant::now();
                    let place = runs.beside().await;
                    let since = Instant::now();
                    tokio::time::sleep(piece as u32 * MS).await;
                    drop(place);
                    told[0].fetch_add(since.elapsed().as_millis() as usize, Relaxed);
                    told[1].fetch_max(asked.elapsed().as_millis() as usize, Relaxed);
                }
            });
        }
        told
    }

    /// Two long pieces at once and then a pause, in which nobody waits: that is no new beginning which makes the next two free, as what
    /// runs counts. (This and the next one found by rv-wire.)
    #[tokio::test]
    async fn what_runs_counts_before_it_is_over() {
        let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
        let small = sleepers(&cores, "small", 2, 4, &over);
        let (runs, began) = (cores.runs(&who("pauses", "d")), Instant::now());
        while began.elapsed() < 5000 * MS {
            let mut round = tokio::task::JoinSet::new();
            for _ in 0..2 {
                let runs = runs.clone();
                round.spawn(async move {
                    let _place = runs.beside().await;
                    tokio::time::sleep(300 * MS).await;
                });
            }
            round.join_all().await;
            tokio::time::sleep(60 * MS).await;
        }
        over.store(true, Relaxed);
        let had = small[0].load(Relaxed) as f64 / began.elapsed().as_millis() as f64;
        assert!(had > 0.25, "{had} places of 2");
    }

    /// Who took much of what nobody wanted owes nothing for that once somebody wants it.
    #[tokio::test]
    async fn who_took_what_was_free_owes_nothing() {
        let (cores, over) = (Cores::new(6), Arc::new(AtomicBool::new(false)));
        // (A statement that asks again after each slice waits for the runtime's turn now and then, though places are free.)
        let long = |n: usize| (0..n).for_each(|_| _ = sleepers(&cores, "long", 1, 5, &over));
        let short = sleepers(&cores, "short", 4, 4, &over);
        long(1);
        tokio::time::sleep(3000 * MS).await;
        short[1].store(0, Relaxed);
        long(40);
        tokio::time::sleep(1500 * MS).await;
        over.store(true, Relaxed);
        let longest = short[1].load(Relaxed);
        assert!(longest < 200, "a command of 4 ms took {longest}");
    }

    /// A long piece that began when nobody else was there counts from when others are, for its owner's other statements too. (Found
    /// by rv-wire.)
    #[tokio::test]
    async fn a_long_piece_from_before_isnt_owed_for() {
        let (cores, over) = (Cores::new(2), Arc::new(AtomicBool::new(false)));
        let (sorts, small) = (cores.runs(&who("a", "d")), cores.runs(&who("a", "d")));
        let sort = tokio::spawn(async move {
            let _place = sorts.beside().await;
            tokio::time::sleep(1500 * MS).await;
        });
        tokio::time::sleep(1300 * MS).await;
        for n in 0..6 {
            sleepers(&cores, &format!("o{n}"), 2, 20, &over);
        }
        tokio::time::sleep(10 * MS).await;
        // (0.2 s of it are beside the others, and by about 0.5 s later they have had as much.)
        let began = Instant::now();
        drop(tokio::time::timeout(Duration::from_secs(10), small.beside()).await.expect("it has a turn"));
        let waited = began.elapsed();
        over.store(true, Relaxed);
        sort.await.unwrap();
        assert!(waited < 2000 * MS, "{waited:?}");
    }

    /// Who uses less than they could have, with short pauses, saves nothing up: when they begin something long, whoever is busy goes
    /// on in turn with them. (Found by control and rv-worker.)
    #[tokio::test]
    async fn who_asks_for_little_saves_nothing_up() {
        let (cores, over) = (Cores::new(1), Arc::new(AtomicBool::new(false)));
        let busy = sleepers(&cores, "busy", 2, 5, &over);
        let (runs, began) = (cores.runs(&who("saves", "d")), Instant::now());
        while began.elapsed() < 6000 * MS {
            let place = runs.beside().await;
            tokio::time::sleep(5 * MS).await;
            drop(place);
            tokio::time::sleep(12 * MS).await;
        }
        busy[1].store(0, Relaxed);
        sleepers(&cores, "saves", 2, 5, &over);
        tokio::time::sleep(2500 * MS).await;
        over.store(true, Relaxed);
        let longest = busy[1].load(Relaxed);
        assert!(longest < 300, "a command of 5 ms took {longest}");
    }

    /// A worker of roll sqlite's keeps its place while it's owed something, a slice at a time. That is no long piece, which would make
    /// it be owed more the next time. (Found by rv-worker.)
    #[tokio::test]
    async fn to_be_owed_much_doesnt_make_more_of_it() {
        async fn works(runs: &Arc<Runs>, slices: usize, slice: u64) {
            let mut place = None;
            for _ in 0..slices {
                if place.is_none() {
                    place = Some(runs.beside().await.uncounted());
                }
                tokio::time::sleep(slice as u32 * MS).await;
                runs.had(slice as u32 * MS);
                if runs.yields(5 * MS) {
                    place = None;
                }
            }
        }
        let (cores, over) = (Cores::new(1), Arc::new(AtomicBool::new(false)));
        let longest = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let (runs, over, longest) = (cores.runs(&who("busy", "d")), over.clone(), longest.clone());
            tokio::spawn(async move {
                while !over.load(Relaxed) {
                    let asked = Instant::now();
                    let place = runs.beside().await.uncounted();
                    longest.fetch_max(asked.elapsed().as_millis() as usize, Relaxed);
                    tokio::time::sleep(5 * MS).await;
                    runs.had(5 * MS);
                    drop(place);
                }
            });
        }
        let runs = cores.runs(&who("saves", "d"));
        let mut all = vec![];
        for _ in 0..5 {
            for _ in 0..30 {
                works(&runs, 1, 4).await;
                tokio::time::sleep(12 * MS).await;
            }
            longest.store(0, Relaxed);
            works(&runs, 40, 5).await;
            // (Who still waits says so when they have a place.)
            tokio::time::sleep(20 * MS).await;
            all.push(longest.load(Relaxed));
        }
        over.store(true, Relaxed);
        println!("a busy one waited for so many ms in each round: {all:?}");
        assert!(all.iter().filter(|l| **l > 100).count() <= 1, "a busy one waited for so many ms in each round: {all:?}");
    }

    /// A runtime that always has forty tasks ready, each for a millisecond, and three owners who compute without an end on its one place: between two
    /// rounds of all the others they have several slices, and not one. (As many as the runtime lets follow each other at once, then its queue comes.)
    #[test]
    fn places_have_several_slices_between_two_rounds_of_a_full_runtime() {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let (cores, over) = (Cores::new(1), Arc::new(AtomicBool::new(false)));
        // What ran, one after the other: a slice of somebody's who has a place, or another task.
        let ran = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..40 {
            let (over, ran) = (over.clone(), ran.clone());
            runtime.spawn(async move {
                while !over.load(Relaxed) {
                    compute(1);
                    ran.lock().push(false);
                    tokio::task::yield_now().await;
                }
            });
        }
        for i in 0..3 {
            let (runs, over, ran) = (cores.runs(&who(&format!("o{i}"), "d")), over.clone(), ran.clone());
            runtime.spawn(async move {
                let works = std::pin::pin!(async {
                    while !over.load(Relaxed) {
                        compute(5);
                        ran.lock().push(true);
                        tokio::task::yield_now().await;
                    }
                });
                Timed::new(&runs, None, Gate::new(&runs, works)).await;
            });
        }
        std::thread::sleep(2000 * MS);
        over.store(true, Relaxed);
        runtime.shutdown_background();
        let ran = std::mem::take(&mut *ran.lock());
        let (slices, others) = (ran.iter().filter(|s| **s).count(), ran.iter().filter(|s| !**s).count());
        // (Rounds of the others, by how many of them there are.)
        let each = slices as f64 / (others as f64 / 40.0);
        println!("who needs a place had {each:.1} slices for each round of a full runtime, {:.2} of its time", (slices * 5) as f64 / (slices * 5 + others) as f64);
        assert!(each >= 1.6, "{slices} slices, and {others} others");
    }

    /// The runtime's thread that a place is given back on goes on in a long piece of work, and nobody else can take over what it has to
    /// do: the next one has the place all the same, by another of its threads, or without any if all are busy. (Found in a statement
    /// that computed for seconds beside others that waited.)
    #[tokio::test]
    async fn a_place_doesnt_wait_for_a_thread_that_is_busy() {
        for (all, most) in [(false, 100 * MS), (true, 500 * MS)] {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            let cores = Cores::new(1);
            let mut longest = vec![];
            for _ in 0..3 {
                let (first, next) = (cores.runs(&who("a", "d")), cores.runs(&who("b", "d")));
                let place = first.beside().await;
                let mut waits = std::pin::pin!(next.beside());
                assert!(tokio::time::timeout(10 * MS, &mut waits).await.is_err());
                let other = all.then(|| runtime.spawn(async { std::thread::sleep(1100 * MS) }));
                tokio::time::sleep(20 * MS).await;
                let given = Instant::now();
                let busy = runtime.spawn(async move {
                    drop(place);
                    std::thread::sleep(1000 * MS);
                });
                drop(waits.await);
                longest.push(given.elapsed());
                busy.await.unwrap();
                if let Some(other) = other {
                    other.await.unwrap();
                }
            }
            // (A busy machine may be late itself.)
            longest.sort();
            assert!(longest[0] < most && longest[2] < 700 * MS, "all threads busy: {all}, {longest:?}");
            runtime.shutdown_background();
        }
    }

    /// A place whose task is stuck is late, however many others go on their way meanwhile.
    #[tokio::test]
    async fn a_stuck_place_isnt_hidden_behind_the_others() {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        // Two places, four who take turns of 5 ms: how many turns a second.
        let within = async |stuck: bool| {
            let (cores, turns) = (Cores::new(2), Arc::new(AtomicUsize::new(0)));
            let place = cores.state.lock().free.pop().unwrap();
            let all: Vec<_> = (0..4).map(|n| {
                let (runs, turns) = (cores.runs(&who(&format!("o{n}"), "d")), turns.clone());
                runtime.spawn(async move {
                    loop {
                        let place = runs.beside().await;
                        tokio::time::sleep(5 * MS).await;
                        drop(place);
                        turns.fetch_add(1, Relaxed);
                    }
                })
            }).collect();
            tokio::time::sleep(50 * MS).await;
            {
                let mut state = cores.state.lock();
                if stuck {
                    // (Nothing brings back this number.)
                    state.passing.push_back(Passing { n: 0, since: Instant::now(), runtime: None });
                } else {
                    state.settle((place.0, ROUND), Instant::now(), 2);
                }
            }
            tokio::time::sleep(LOST + 100 * MS).await;
            let (was, began) = (turns.load(Relaxed), Instant::now());
            tokio::time::sleep(400 * MS).await;
            let had = (turns.load(Relaxed) - was) as f64 / began.elapsed().as_secs_f64();
            all.iter().for_each(|t| t.abort());
            had
        };
        // (The middle one of three: on a busy machine the turns come unevenly.)
        let mut had = [vec![], vec![]];
        for _ in 0..3 {
            for stuck in [false, true] {
                had[usize::from(stuck)].push(within(stuck).await);
            }
        }
        had.iter_mut().for_each(|h| h.sort_by(f64::total_cmp));
        assert!(had[1][1] > had[0][1] * 0.75, "turns a second if no place was stuck, and after one was: {had:.0?}");
        runtime.shutdown_background();
    }

    /// The runtime is asked again for a late place while a thread of it sleeps, long before the place goes to the next one without it.
    #[tokio::test]
    async fn a_late_place_is_asked_for_again() {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        // (On a busy machine the thread that looks may be late itself.)
        let mut took = vec![];
        for _ in 0..5 {
            let cores = Cores::new(1);
            cores.state.lock().free.clear();
            let next = cores.runs(&who("a", "d"));
            let mut waits = std::pin::pin!(next.beside());
            assert!(tokio::time::timeout(10 * MS, &mut waits).await.is_err());
            let began = Instant::now();
            {
                // It set out, and its task is stuck.
                let mut state = cores.state.lock();
                (state.numbers, state.passed, state.watched) = (1, began, true);
                state.passing.push_back(Passing { n: 1, since: began, runtime: Some(runtime.handle().clone()) });
            }
            Watch::over(&cores);
            drop(waits.await);
            took.push(began.elapsed());
        }
        took.sort();
        assert!(took[0] >= LATE && took[1] < LOST / 2, "{took:?}");
        runtime.shutdown_background();
    }

    /// A place that is on its way when its runtime ends isn't lost.
    #[tokio::test]
    async fn a_place_outlives_the_runtime_it_was_given_back_in() {
        let cores = Cores::new(1);
        let (first, next) = (cores.runs(&who("a", "d")), cores.runs(&who("b", "d")));
        let place = first.beside().await;
        let mut waits = std::pin::pin!(next.beside());
        assert!(tokio::time::timeout(10 * MS, &mut waits).await.is_err());
        std::thread::spawn(move || {
            // (It never runs anything, but has what it was given.)
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let _in = runtime.enter();
            drop(place);
        })
        .join()
        .unwrap();
        drop(tokio::time::timeout(Duration::from_secs(5), waits).await.expect("the place is lost"));
        tokio::time::sleep(WATCHED + 50 * MS).await;
        let state = cores.state.lock();
        assert_eq!((state.free.len(), state.passing.len(), state.watched), (1, 0, false));
    }

    /// Ten who rested come back at once: they have saved up nothing, and whoever was there goes on in turn with them.
    #[tokio::test]
    async fn who_rested_comes_back_as_one_of_the_others() {
        let cores = Cores::new(1);
        let mut all: Vec<_> = (0..22).map(|n| (n / 2, cores.runs(&who(&format!("o{}", n / 2), "d")))).collect();
        turns(&mut all, 22).await;
        // (The 100 ms that they said, and then the rest.)
        tokio::time::sleep(100 * MS + REST + 30 * MS).await;
        turns(&mut all[..2], 100).await;
        let had = turns(&mut all, 66).await;
        let between = had.split(|n| *n == 0).map(|others| others.len()).max().unwrap();
        assert!(between <= 22, "{between} others' turns between two: {had:?}");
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

    /// Many databases of one owner that each do a little do much: it counts for their turn from the moment that they need places.
    #[test]
    fn many_little_things_count_once_they_are_much() {
        let cores = Cores::new(1);
        let [little, much] = ["a", "b"].map(|o| (0..20).map(|d| cores.runs(&who(o, &format!("{o}{d}")))).collect::<Vec<_>>());
        let had = |of: &[Arc<Runs>]| of[0].had[0].all.load(Relaxed);
        // (Nobody is heavy who is the only one there.)
        [&little[0], &much[0]].iter().for_each(|r| r.asks());
        little.iter().for_each(|r| r.did(MS / 2));
        assert_eq!(had(&little), 0);
        (0..50).for_each(|_| much.iter().for_each(|r| r.did(MS / 2)));
        // (500 ms at once, of which the first 72 are granted.)
        assert!((400_000..=430_000).contains(&had(&much)), "{}", had(&much));
    }

    /// A small command needs a place while its owner is heavy, and is let go once they aren't: a place needn't come free for that. Whoever comes
    /// then with another one goes on at once, and would pass it.
    #[tokio::test]
    async fn a_small_command_in_line_is_let_go_once_its_owner_isnt_heavy() {
        let cores = Cores::new(1);
        let (runs, other) = (cores.runs(&who("a", "a")), cores.runs(&who("b", "b")));
        let _place = other.beside().await;
        runs.had(120 * MS);
        let command = std::pin::pin!(async { compute(1) });
        let small = Timed::new(&runs, None, Gate::new(&runs, command));
        tokio::time::timeout(Duration::from_secs(20), small).await.expect("nobody gives the place back");
        let took = runs.took();
        assert!(took.place >= 20 * MS, "its owner was heavy when it came: {took:?}");
        let state = cores.state.lock();
        assert_eq!((state.waiting, state.small, state.asking.len(), state.held), (0, 0, 0, 1));
    }

    /// Of one database: who began first is let in first, also if others asked before. But what a command computed puts it behind those that began since.
    #[test]
    fn in_a_database_who_began_first_goes_first() {
        let cores = Cores::new(1);
        let who = who("a", "a");
        let _runs = cores.runs(&who);
        let place = cores.enter(&who, Some(Instant::now()), begins(), || Waker::noop().clone()).ok().unwrap();
        let t = Instant::now();
        let asks = |began: u32, computed: u32| cores.enter(&who, None, Asks::of(t + began * MS, computed * MS, false, t + 30 * MS), || Waker::noop().clone()).err().unwrap();
        let line = [("third", asks(20, 0)), ("long", asks(0, 100)), ("first", asks(0, 0)), ("second", asks(0, 4))];
        let mut came = vec![];
        for _ in 0..4 {
            let now = Instant::now();
            cores.state.lock().grant((now, ROUND), now);
            came.extend(line.iter().filter(|(n, a)| matches!(&*a.0.lock(), Asked::Has(_)) && !came.contains(n)).map(|(n, _)| *n).collect::<Vec<_>>());
        }
        assert_eq!(came, ["first", "second", "third", "long"]);
        let _ = place;
    }

    /// Five commands of a database compute without an end, and together they have a third of the place: each falls back behind now by what the others
    /// have. A small one that comes then doesn't stand behind them until they have caught up.
    #[test]
    fn a_small_command_passes_long_ones_of_its_database() {
        let cores = Cores::new(1);
        let who = who("a", "a");
        let _runs = cores.runs(&who);
        let ask = |began: Instant, used: Duration, now: Instant| cores.enter(&who, None, Asks::of(began, used, false, now), || Waker::noop().clone());
        // (A clock of our own: each turn is 15 ms, and one of them has 5 to compute.)
        let t = Instant::now();
        let mut has = (0, ask(t, Duration::ZERO, t).ok().unwrap());
        let mut line: Vec<(usize, Arc<Ask>)> = (1..5).map(|k| (k, ask(t, Duration::ZERO, t).err().unwrap())).collect();
        const SMALL: usize = 5;
        let (mut used, mut came, mut longest, mut waits) = ([Duration::ZERO; 5], 0, 0, 0);
        for n in 1..=3_000u32 {
            let now = t + n * 15 * MS;
            if n % 50 == 0 && !line.iter().any(|(k, _)| *k == SMALL) {
                line.push((SMALL, ask(now, Duration::ZERO, now).err().unwrap()));
                (came, waits) = (n, waits + 1);
            }
            let (k, place) = has;
            {
                let (mut state, at) = (cores.state.lock(), Instant::now());
                state.held -= 1;
                state.counted(&who, place.counted, None);
                state.grant((at, ROUND), at);
            }
            let at = line.iter().position(|(_, a)| matches!(&*a.0.lock(), Asked::Has(_))).expect("somebody is next");
            let (next, a) = line.remove(at);
            let Asked::Has(place) = *a.0.lock() else { unreachable!() };
            has = (next, place);
            if next == SMALL {
                longest = longest.max(n - came);
            }
            if k != SMALL {
                used[k] += 5 * MS;
                line.push((k, ask(t, used[k], now).err().unwrap()));
            }
        }
        println!("a small command beside five long ones of its database waited for {longest} turns of 15 ms at most, {waits} times");
        assert!(waits > 50 && longest * 15 <= 1_000, "{longest} turns, {waits} waits");
    }

    /// Two hundred small ones of an owner are let go together, and don't all compute at once for that.
    #[tokio::test]
    async fn who_is_let_go_looks_again_whether_their_owner_is_heavy() {
        let cores = Cores::new(1);
        let (runs, other) = (cores.runs(&who("a", "a")), cores.runs(&who("b", "b")));
        let _place = other.beside().await;
        runs.had(100 * MS);
        let over = Arc::new(AtomicUsize::new(0));
        let mut all = tokio::task::JoinSet::new();
        for _ in 0..200 {
            let (runs, over) = (cores.runs(&who("a", "a")), over.clone());
            all.spawn(async move {
                Timed::new(&runs, None, Gate::new(&runs, std::pin::pin!(async { compute(4) }))).await;
                over.fetch_add(1, Relaxed);
            });
        }
        // (By turns and not by time: when the first are over, those who were let go with them have all had the thread soon after.)
        while over.load(Relaxed) == 0 {
            tokio::time::sleep(MS).await;
        }
        tokio::time::sleep(20 * MS).await;
        let n = over.load(Relaxed);
        println!("of 200 small commands that were let go together {n} went on at once");
        assert!(n < 100, "{n}");
        all.shutdown().await;
    }

    /// Who is ended while they wait for a place waited for that, also in the middle of a commit: nothing else says why it took so long.
    #[tokio::test]
    async fn a_wait_for_a_place_that_never_came_is_one() {
        let cores = Cores::new(1);
        let (runs, other) = (cores.runs(&who("a", "a")), cores.runs(&who("b", "b")));
        let _place = other.beside().await;
        let command = std::pin::pin!(async {
            compute(6);
            runs.waits_for(For::Commit, tokio::time::sleep(5 * MS)).await;
        });
        let ends = async {
            tokio::time::sleep(200 * MS).await;
            runs.end();
        };
        tokio::join!(Timed::new(&runs, None, Gate::new(&runs, command)), ends);
        let took = runs.took();
        assert!(took.place >= 150 * MS && took.commit < 50 * MS, "{took:?}");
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
            // (The runtime may still have its turn.)
            let began = Instant::now();
            while cores.state.lock().free.len() < places {
                assert!(began.elapsed() < Duration::from_secs(5), "a place is lost");
                tokio::time::sleep(MS).await;
            }
            assert_eq!(cores.state.lock().held, 0);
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
            let without = runs.clone();
            tokio::task::spawn_blocking(move || without.aside(|| compute(200))).await.unwrap();
            compute(20);
            std::future::pending::<()>().await;
        });
        assert!(tokio::time::timeout(Duration::from_millis(1000), Timed::new(&runs, None, work)).await.is_err());
        let told = told.load(Relaxed);
        // (Of what passes while others have the core, the processor's clock counts nothing.)
        assert!((80_000..=275_000).contains(&told), "{told} µs of about 260,000");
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

    /// Whoever is chosen stands before all others who wait, whatever they do meanwhile, and nobody's place in the order is lost.
    #[test]
    fn who_is_chosen_stands_before_all_others() {
        let cores = Cores::new(3);
        // (A generator of our own: the same each time.)
        let mut seed = 7u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let whos: Vec<Who> = (0..40).map(|i| who(&format!("o{}", i % 12), &format!("d{i}")).with_percent([100, 50, 10][i % 3])).collect();
        let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
        let (mut waits, mut has) = (VecDeque::new(), Vec::<(usize, Place)>::new());
        for _ in 0..3_000 {
            let k = any(whos.len());
            match any(7) {
                0 | 1 => match cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone()) {
                    Ok(place) => has.push((k, place)),
                    Err(ask) => waits.push_back((k, ask)),
                },
                // It has worked, with a place or without one.
                2 => runs[k].add(Duration::from_micros(any(30_000) as u64), Instant::now()),
                3 if !waits.is_empty() => {
                    let (k, ask) = waits.remove(any(waits.len())).unwrap();
                    cores.forget(&whos[k], &ask);
                }
                // What is done with a place is told by itself from here on, as roll sqlite's workers do.
                5 if !has.is_empty() => {
                    let n = any(has.len());
                    let (k, place) = &mut has[n];
                    cores.state.lock().counted(&whos[*k], place.counted.take(), None);
                }
                // Another plan.
                4 => drop(cores.runs(&whos[k].clone().with_percent([100, 50, 10][any(3)]))),
                _ if !has.is_empty() => {
                    let (k, place) = has.swap_remove(any(has.len()));
                    runs[k].add(Duration::from_micros(any(5_000) as u64), Instant::now());
                    cores.leave(&whos[k], place, Instant::now());
                }
                _ => {}
            }
            // (A place that went to the runtime first comes back on a thread of its own.)
            while !cores.state.lock().passing.is_empty() {
                std::thread::sleep(MS);
            }
            // Who waited may have a place now.
            for _ in 0..waits.len() {
                let (k, ask) = waits.pop_front().unwrap();
                let got = match &*ask.0.lock() {
                    Asked::Has(place) => Some(*place),
                    _ => None,
                };
                match got {
                    Some(place) => has.push((k, place)),
                    None => waits.push_back((k, ask)),
                }
            }
            let (now, mut state) = (Instant::now(), cores.state.lock());
            let state = &mut *state;
            let waiting = |o: &Owner| o.databases.values().filter(|d| !d.waiting.is_empty()).count();
            assert_eq!(state.waiting, waits.len());
            assert_eq!(state.asking.len(), state.owners.values().filter(|o| waiting(o) > 0).count());
            assert!(state.owners.values().all(|o| o.asking.len() == waiting(o) && o.passed_by.since.len() == waiting(o) && o.asks.is_some() == (waiting(o) > 0)));
            assert_eq!(state.passed_by.since.len(), state.asking.len());
            let Some([(name, o_overdue), (database, d_overdue)]) = state.first(now) else {
                assert_eq!(state.waiting, 0);
                continue;
            };
            // (Whose clock was looked at a moment later may be a microsecond or two further on.)
            let near = 50.0;
            let at = |o: &mut Owner| o.line.stands_now(o.percent, now);
            let mine = at(state.owners.get_mut(&name).unwrap());
            for o in state.owners.values_mut().filter(|o| waiting(o) > 0) {
                assert!(o_overdue || mine <= at(o) + near, "{mine}, and somebody stands at {}", at(o));
            }
            let o = state.owners.get_mut(&name).unwrap();
            let mine = o.databases.get_mut(&database).unwrap().line.stands_now(100, now);
            assert!(d_overdue || o.databases.values_mut().filter(|d| !d.waiting.is_empty()).all(|d| mine <= d.line.stands_now(100, now) + near));
        }
    }

    /// What somebody had changes while they wait, and so does who is next: whose other connections work goes behind, and whose running piece
    /// was less than it looked comes forward again.
    #[test]
    fn whose_cost_changes_while_they_wait_has_another_turn() {
        let cores = Cores::new(2);
        let [a, b, c] = ["a", "b", "c"].map(|n| cores.runs(&who(n, n)));
        let ask = |r: &Arc<Runs>| cores.enter(r.who(), Some(Instant::now()), begins(), || Waker::noop().clone());
        let Ok(place) = ask(&a) else { panic!("it's free") };
        let Ok(_other) = ask(&c) else { panic!("it's free") };
        let next = || cores.state.lock().first(Instant::now()).unwrap()[0].0.to_string();
        // `a` waits with another connection beside the one that has a place.
        let _waits = [ask(&a), ask(&b)].map(|r| r.err().expect("both are taken"));
        b.add(Duration::from_millis(20), Instant::now());
        assert_eq!(next(), "a");
        a.add(Duration::from_millis(50), Instant::now());
        assert_eq!(next(), "b");
        b.add(Duration::from_millis(60), Instant::now());
        assert_eq!(next(), "a");
        // By what can be seen `a` has computed for as long as it has its place. In truth that was next to nothing.
        std::thread::sleep(50 * MS);
        assert_eq!(next(), "b");
        cores.state.lock().counted(a.who(), place.counted, None);
        assert_eq!(next(), "a");
    }

    /// Everybody waits all the time but for their pieces, which are of any length, and works beside their waiting too. One of them has
    /// a thousand databases that wait. Nobody waits for longer than it takes the others to have as much as they had.
    #[test]
    fn nobody_waits_for_more_than_their_share() {
        const OTHERS: usize = 50;
        let cores = Cores::new(2);
        let whos: Vec<Who> = (0..1_000).map(|i| who("large", &format!("d{i}"))).chain((0..OTHERS).map(|i| who(&format!("o{i}"), "d"))).collect();
        let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
        let owner = |k: usize| k.saturating_sub(999);
        let mut seed = 7u64;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let (mut waits, mut has) = (VecDeque::new(), VecDeque::new());
        // (For how many choices its owner has waited by now, and at most; and what each owner had.)
        let (mut since, mut longest, mut had) = ([0; OTHERS + 1], [0; OTHERS + 1], [0; OTHERS + 1]);
        for (k, w) in whos.iter().enumerate() {
            match cores.enter(w, Some(Instant::now()), begins(), || Waker::noop().clone()) {
                Ok(place) => has.push_back((k, place)),
                Err(ask) => waits.push_back((k, ask)),
            }
        }
        for n in 1..=3_000 {
            let (k, place): (usize, Place) = has.pop_front().unwrap();
            let piece = 1 + any(10);
            had[owner(k)] += piece;
            runs[k].add(Duration::from_millis(piece as u64), Instant::now());
            let now = Instant::now();
            cores.leave(&whos[k], Place { turn: now, ..place }, now);
            while !cores.state.lock().passing.is_empty() {
                std::thread::sleep(MS);
            }
            let at = waits.iter().position(|(_, a): &(usize, Arc<Ask>)| matches!(&*a.0.lock(), Asked::Has(_))).expect("somebody is next");
            let (next, ask) = waits.remove(at).unwrap();
            let Asked::Has(place) = *ask.0.lock() else { unreachable!() };
            has.push_back((next, place));
            let o = owner(next);
            (longest[o], since[o]) = (longest[o].max(n - since[o]), n);
            let Err(ask) = cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone()) else { panic!("both are taken") };
            waits.push_back((k, ask));
        }
        // (A piece of ten is made up for by the others' of five and a half each, about.)
        let most = OTHERS * 4;
        assert!(longest.iter().zip(since).all(|(l, s)| *l <= most && 3_000 - s <= most), "{longest:?}");
        let (least, largest) = (had.iter().min().unwrap(), had.iter().max().unwrap());
        assert!(largest - least <= 30, "the large one had {} ms, the others {least} to {largest}", had[0]);
    }

    /// One place, thirty owners who always have somebody waiting for it, and one with twenty connections: nineteen of them do small commands all the time,
    /// an eighth of a core together, and the twentieth has something longer to do, piece by piece. What the small ones do mustn't keep it from its
    /// turn: it has one about as often as the others.
    #[test]
    fn small_commands_dont_keep_who_waits_from_a_turn() {
        const OTHERS: usize = 30;
        let cores = Cores::new(1);
        let whos: Vec<Who> = (0..OTHERS).map(|i| who(&format!("o{i}"), "d")).chain([who("many", "d")]).collect();
        let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
        let small = cores.runs(&whos[OTHERS]);
        let (mut waits, mut has) = (VecDeque::new(), None);
        for (k, w) in whos.iter().enumerate() {
            match cores.enter(w, Some(Instant::now()), begins(), || Waker::noop().clone()) {
                Ok(place) => has = Some((k, place)),
                Err(ask) => waits.push_back((k, ask)),
            }
        }
        // (For how many choices each has waited.)
        let (mut since, mut waited) = ([0; OTHERS + 1], vec![vec![]; OTHERS + 1]);
        for n in 1..=2_000 {
            let (k, place): (usize, Place) = has.take().unwrap();
            let (piece, now) = (4 * MS, Instant::now());
            // Each piece is four milliseconds long, and of these half a one is what the small commands do beside it.
            let mut command = Now { since: Some(Computes::since(now - piece / 8)), ..Now::default() };
            small.count(&mut command, now);
            runs[k].add(piece, now);
            cores.leave(&whos[k], Place { turn: now, ..place }, now);
            while !cores.state.lock().passing.is_empty() {
                std::thread::sleep(MS / 10);
            }
            let at = waits.iter().position(|(_, a): &(usize, Arc<Ask>)| matches!(&*a.0.lock(), Asked::Has(_))).expect("somebody is next");
            let (next, ask) = waits.remove(at).unwrap();
            let Asked::Has(place) = *ask.0.lock() else { unreachable!() };
            has = Some((next, place));
            waited[next].push(n - since[next]);
            since[next] = n;
            let Err(ask) = cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone()) else { panic!("it is taken") };
            waits.push_back((k, ask));
        }
        let longest: Vec<usize> = waited.iter().zip(since).map(|(w, s)| w.iter().copied().max().unwrap_or(0).max(2_000 - s)).collect();
        let middle = { let mut l = longest.clone(); l.sort_unstable(); l[l.len() / 2] };
        println!("the longest wait, in turns of others: {} for the one beside small commands, {middle} for the middle one; turns: {} and {}", longest[OTHERS], waited[OTHERS].len(), waited[0].len());
        assert!(longest[OTHERS] <= 2 * middle, "{longest:?}");
    }

    /// `runs` had a place for so long, and somebody of `waits` has it then: who.
    fn gives_to_the_next(runs: &Runs, piece: Duration, place: Place, waits: &mut VecDeque<(usize, Arc<Ask>)>) -> (usize, Place) {
        let now = Instant::now();
        runs.add(piece, now);
        let mut state = runs.cores.state.lock();
        state.held -= 1;
        state.counted(&runs.who, place.counted, None);
        state.grant((now, ROUND), now);
        drop(state);
        let at = waits.iter().position(|(_, a)| matches!(&*a.0.lock(), Asked::Has(_))).expect("somebody is next");
        let (next, ask) = waits.remove(at).unwrap();
        let Asked::Has(place) = *ask.0.lock() else { unreachable!() };
        (next, place)
    }

    /// Whoever rests between small commands waits no longer because somebody else had a turn after they were passed by for too long: that one stands
    /// far ahead of all others, and nobody begins there. The same for the databases of one owner.
    #[test]
    fn who_rests_doesnt_begin_where_the_overdue_stand() {
        const BUSY: usize = 30;
        // How long the one who rests waited at most, in turns of others, and how many turns the one had who is counted `more` at each turn.
        let waits_for = |more: Duration, of_one: bool| {
            let cores = Cores::new(1);
            let whos: Vec<Who> = (0..BUSY + 2).map(|i| if of_one { who("one", &format!("d{i}")) } else { who(&format!("o{i}"), "d") }).collect();
            let (much, rests) = (BUSY, BUSY + 1);
            let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
            let asks = |k: usize| cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone());
            let (mut waits, mut has) = (VecDeque::new(), None);
            for k in 0..=much {
                match asks(k) {
                    Ok(place) => has = Some((k, place)),
                    Err(ask) => waits.push_back((k, ask)),
                }
            }
            let (mut since, mut longest, mut turns) = (None, 0, 0);
            for n in 0..3_000 {
                let (k, place): (usize, Place) = has.take().unwrap();
                runs[much].add(more, Instant::now());
                // It comes every twenty turns, if it doesn't wait yet, and hasn't had anything for a while then.
                if n % 20 == 0 && since.is_none() && k != rests {
                    let mut state = cores.state.lock();
                    let owner = state.owners.get_mut(&whos[rests].owner).unwrap();
                    owner.databases.get_mut(&whos[rests].database).unwrap().line.let_in = None;
                    if !of_one {
                        owner.line.let_in = None;
                    }
                    drop(state);
                    waits.push_back((rests, asks(rests).err().expect("it is taken")));
                    since = Some(n);
                }
                let (next, place) = gives_to_the_next(&runs[k], 5 * MS, place, &mut waits);
                has = Some((next, place));
                turns += usize::from(next == much);
                longest = longest.max(since.map_or(0, |s| n - s));
                if next == rests {
                    since = None;
                }
                if k != rests {
                    waits.push_back((k, asks(k).err().expect("it is taken")));
                }
            }
            (longest, turns)
        };
        for of_one in [false, true] {
            let ((without, _), (with, turns)) = (waits_for(Duration::ZERO, of_one), waits_for(20 * MS, of_one));
            println!("who rests waits for {without} turns at most, and for {with} beside one who had {turns} because they were passed by for too long");
            assert!(turns >= 2_500 / (PATIENCE as usize * (BUSY + 2)), "{turns}");
            assert!(with <= without + 3, "{with} turns, and {without} without");
        }
    }

    /// To be let in after so many rounds is no way to more than one's share, if the single pieces aren't much longer than a turn: of ten owners one
    /// has pieces of 30 ms, and the others of five.
    #[test]
    fn long_pieces_get_no_more_by_waiting() {
        const OWNERS: usize = 10;
        let share = |long: u64| {
            let cores = Cores::new(1);
            let whos: Vec<Who> = (0..OWNERS).map(|i| who(&format!("o{i}"), "d")).collect();
            let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
            let asks = |k: usize| cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone());
            let (mut waits, mut has) = (VecDeque::new(), None);
            for k in 0..OWNERS {
                match asks(k) {
                    Ok(place) => has = Some((k, place)),
                    Err(ask) => waits.push_back((k, ask)),
                }
            }
            let mut had = [0; OWNERS];
            for _ in 0..10_000 {
                let (k, place): (usize, Place) = has.take().unwrap();
                let piece = if k == 0 { long } else { 5 };
                had[k] += piece;
                has = Some(gives_to_the_next(&runs[k], piece as u32 * MS, place, &mut waits));
                waits.push_back((k, asks(k).err().expect("it is taken")));
            }
            had[0] as f64 / had.iter().sum::<u64>() as f64
        };
        let of: Vec<(u64, f64)> = [5, 20, 30, 40, 50, 150].map(|long| (long, share(long))).to_vec();
        println!("the part of one of ten owners by the length of its pieces in ms: {of:.3?}");
        assert!(of[2].1 <= 0.115, "{of:?}");
    }

    /// Nobody waits without end, whatever they had and however it's counted: of 100 owners on two places one is counted far more than it does, and of its ten
    /// databases one more still. Each owner has a turn within [`PATIENCE`] rounds of all who wait, and in them each database and each statement.
    #[test]
    fn whoever_waits_has_a_turn_within_so_many_rounds() {
        const OWNERS: usize = 100;
        const DATABASES: usize = 10;
        let cores = Cores::new(2);
        let much = || (0..DATABASES).map(|d| who("much", &format!("d{d}")));
        let whos: Vec<Who> = (1..OWNERS).map(|i| who(&format!("o{i}"), "d")).chain(much()).chain(much()).collect();
        let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
        let (mut waits, mut has) = (VecDeque::new(), VecDeque::new());
        for (k, w) in whos.iter().enumerate() {
            match cores.enter(w, Some(Instant::now()), begins(), || Waker::noop().clone()) {
                Ok(place) => has.push_back((k, place)),
                Err(ask) => waits.push_back((k, ask)),
            }
        }
        // The turns of the one with much: when, and whose.
        let (mut last, mut longest, mut of) = (0, 0, vec![0; DATABASES]);
        for n in 1..=100_000 {
            let (k, place): (usize, Place) = has.pop_front().unwrap();
            // (Of its databases the first is counted so much at each turn, and its owner with it.)
            runs[OWNERS - 1].add(20 * MS, Instant::now());
            let (next, place) = gives_to_the_next(&runs[k], 5 * MS, place, &mut waits);
            has.push_back((next, place));
            if next >= OWNERS - 1 {
                (longest, last) = (longest.max(n - last), n);
                of[(next - (OWNERS - 1)) % DATABASES] += 1;
            }
            let Err(ask) = cores.enter(&whos[k], Some(Instant::now()), begins(), || Waker::noop().clone()) else { panic!("both are taken") };
            waits.push_back((k, ask));
        }
        println!("the longest wait of an owner who is counted much, in turns of others: {longest}; its databases' turns: {of:?}");
        let rounds = PATIENCE as usize;
        assert!(longest.max(100_000 - last) <= rounds * OWNERS + 2, "{longest}");
        let turns: usize = of.iter().sum();
        assert!(of.iter().all(|t| *t >= turns / (rounds * DATABASES) - 1), "{of:?}");
    }

    /// As many may wait as a node has connections: who is next is found at once all the same. (When all of them were looked at, one
    /// choice among 50,000 took 8 to 13 ms.)
    #[test]
    fn who_is_next_is_found_among_many() {
        for each_a_customer in [true, false] {
            let cores = Cores::new(2);
            let whos: Vec<Who> = (0..5_000).map(|i| who(&format!("o{}", if each_a_customer { i } else { 0 }), &format!("d{i}"))).collect();
            let runs: Vec<_> = whos.iter().map(|w| cores.runs(w)).collect();
            let asks: Vec<_> = whos.iter().map(|w| cores.enter(w, None, begins(), || Waker::noop().clone())).collect();
            let (began, now) = (Instant::now(), Instant::now());
            for _ in 0..1_000 {
                cores.state.lock().grant((now, ROUND), now);
            }
            assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
            drop((asks, runs));
        }
    }
}
