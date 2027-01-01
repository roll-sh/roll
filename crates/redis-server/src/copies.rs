//! A node's room for copies of primaries outside (`REPLICAOF`): each takes several times its data's size
//! while it's made, and after a release every database that follows somebody may want one.
//!
//! Copies take turns. Whoever's account has the fewest under way goes first, then whoever has waited longest,
//! so one account with many databases doesn't hold up the others. A quarter of the room is kept for small
//! copies. Nobody goes past a larger one that waits, but small ones in their part: each gets its turn, however
//! large it is (then with nothing but small ones beside it).
//!
//! A copy can't be taken up again where it stopped, so nobody is cut off for the time theirs takes. But while
//! others wait, a primary has to send at a pace ([`PACE`]), or its copy gives up its place. Each time that
//! happened half of it is enough the next time ([`LEAST_PACE`]), so a slow line gets there, too.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// A copy that takes no more than this is small.
pub const SMALL: usize = 64 << 20;
/// So much a second, over [`SLOW_FOR`], is what a primary sends at least while others wait. 256 MB take four
/// minutes then.
pub const PACE: usize = 1 << 20;
/// What it comes down to for one that had to give way before.
pub const LEAST_PACE: usize = 256 << 10;
const SLOW_FOR: Duration = Duration::from_secs(60);
/// Nothing at all for so long is too slow, too.
const SILENT_FOR: Duration = Duration::from_secs(20);
/// A primary may take so long to make its copy before the first of it comes. Twice as long each time that it
/// had to give way before, up to [`MADE_IN_MOST`].
const MADE_IN: Duration = Duration::from_secs(300);
const MADE_IN_MOST: Duration = Duration::from_secs(1200);
/// Whoever waits, goes and comes back within this time (the same `REPLICAOF` once more) has its place still.
const KEPT_FOR: Duration = Duration::from_secs(10);
/// Whoever was told to give way does so within this time.
const LISTENS: Duration = Duration::from_secs(5);
const LOOK: Duration = Duration::from_secs(1);

type Began = Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
type AccountOf = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct Copies {
    size: usize,
    /// Another process of this node has the other half.
    half: AtomicBool,
    state: Mutex<State>,
    account: OnceLock<AccountOf>,
    began: OnceLock<Began>,
}

#[derive(Default)]
struct State {
    waiting: Vec<Waiting>,
    running: Vec<Arc<Copy>>,
    came: u64,
    calls: u64,
}

struct Waiting {
    db: String,
    account: String,
    takes: usize,
    came: u64,
    tell: Arc<Notify>,
    /// Which call waits in this place.
    call: u64,
    /// None does, since then.
    left: Option<Instant>,
}

struct Copy {
    db: String,
    /// The call it was given to.
    call: u64,
    account: String,
    takes: Mutex<usize>,
    /// What it took when it began decides which rules are its.
    small: bool,
    pace: Mutex<Pace>,
    gives_way: Notify,
}

/// How fast a primary sends.
struct Pace {
    least: usize,
    made_in: Duration,
    began: Instant,
    /// How much was here when, a sample a second, back to [`SLOW_FOR`] ago. None before the first of it.
    since: VecDeque<(Instant, usize)>,
    last: Instant,
    /// All of it is here: it's on this server from here on.
    here: bool,
    /// It's to give up its place, since then.
    told: Option<Instant>,
}

impl Pace {
    fn is_slow(&self, now: Instant) -> bool {
        if self.here || self.told.is_some() {
            return false;
        }
        let Some((at, was)) = self.since.front() else { return now - self.began >= self.made_in };
        let read = self.since.back().map_or(0, |(_, n)| *n);
        now - self.last >= SILENT_FOR || now - *at >= SLOW_FOR && (read - was) / ((now - *at).as_secs().max(1) as usize) < self.least
    }

    /// (Per second, to compare.)
    fn rate(&self, now: Instant) -> usize {
        let Some((at, was)) = self.since.front() else { return 0 };
        (self.since.back().map_or(0, |(_, n)| *n) - was) / ((now - *at).as_secs().max(1) as usize)
    }
}

impl std::fmt::Debug for Copies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Copies").field("size", &self.size).finish()
    }
}

impl Copies {
    pub fn new(size: usize) -> Arc<Copies> {
        Arc::new(Copies { size: size.max(SMALL * 4), half: AtomicBool::new(false), state: Default::default(), account: OnceLock::new(), began: OnceLock::new() })
    }

    /// While two processes of a node overlap, each has half.
    pub fn halve(&self, half: bool) {
        self.half.store(half, SeqCst);
        self.give(&mut self.state.lock());
    }

    /// Whose a database is. One that's nobody's counts for itself.
    pub fn accounts(&self, of: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        let _ = self.account.set(Box::new(of));
    }

    /// Told, and waited for, before a copy begins that had to wait.
    pub fn before_one_begins(&self, f: impl Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static) {
        let _ = self.began.set(Box::new(f));
    }

    fn size(&self) -> usize {
        if self.half.load(SeqCst) { self.size / 2 } else { self.size }
    }

    /// Wait for a turn for a copy of `db`'s primary that takes `takes` bytes. `gave_way`: how often one of
    /// its copies did before.
    pub async fn turn(self: &Arc<Self>, db: &str, takes: usize, gave_way: u32) -> Turn {
        let account = self.account_of(db).await;
        let (tell, mut waits) = self.wait(db, account, takes);
        let mut waited = false;
        loop {
            if let Some(copy) = self.took(waits.call, gave_way) {
                waits.had = true;
                let turn = Turn { of: self.clone(), copy };
                if waited && let Some(f) = self.began.get() {
                    f(db.to_string()).await;
                }
                return turn;
            }
            waited = true;
            let _ = tokio::time::timeout(LOOK, tell.notified()).await;
            let mut s = self.state.lock();
            s.waiting.retain(|w| w.left.is_none_or(|at| at.elapsed() < KEPT_FOR));
            s.hurry(Instant::now());
            self.give(&mut s);
        }
    }

    /// A turn, if there's one right now and nobody goes before.
    pub async fn at_once(self: &Arc<Self>, db: &str, takes: usize, gave_way: u32) -> Option<Turn> {
        let account = self.account_of(db).await;
        let (_, mut waits) = self.wait(db, account, takes);
        let copy = self.took(waits.call, gave_way)?;
        waits.had = true;
        Some(Turn { of: self.clone(), copy })
    }

    /// (It asks a catalog.)
    async fn account_of(self: &Arc<Self>, db: &str) -> Option<String> {
        let (me, id) = (self.clone(), db.to_string());
        tokio::task::spawn_blocking(move || me.account.get().and_then(|of| of(&id))).await.ok().flatten()
    }

    fn wait(self: &Arc<Self>, db: &str, account: Option<String>, takes: usize) -> (Arc<Notify>, Waits) {
        let mut s = self.state.lock();
        let (tell, call) = s.place(db, account, takes);
        self.give(&mut s);
        (tell, Waits { of: self.clone(), call, had: false })
    }

    /// The copy that was given to `call`, if it's its turn.
    fn took(&self, call: u64, gave_way: u32) -> Option<Arc<Copy>> {
        let copy = self.state.lock().running.iter().find(|c| c.call == call)?.clone();
        {
            let (mut p, times) = (copy.pace.lock(), gave_way.min(16));
            p.least = (PACE >> times).max(LEAST_PACE);
            p.made_in = (MADE_IN * (1 << times)).min(MADE_IN_MOST);
        }
        Some(copy)
    }

    /// Give turns to whoever is next, while there's room.
    fn give(&self, s: &mut State) {
        let size = self.size();
        let rest = size - size / 4;
        loop {
            let running = |account: &str| s.running.iter().filter(|c| c.account == account).count();
            let mut next: Vec<(usize, u64, usize)> = s.waiting.iter().enumerate().filter(|(_, w)| w.left.is_none()).map(|(i, w)| (running(&w.account), w.came, i)).collect();
            next.sort_unstable();
            let all = s.running.iter().map(|c| *c.takes.lock()).fold(0, usize::saturating_add);
            let larger = s.running.iter().filter(|c| !c.small).map(|c| *c.takes.lock()).fold(0, usize::saturating_add);
            // (While a larger one waits, small ones keep to what's theirs, or there'd never be room for it.)
            let small_only = s.waiting.iter().any(|w| w.left.is_none() && w.takes > SMALL);
            let mut waits = false;
            let mut found = None;
            for (.., i) in next {
                let takes = s.waiting[i].takes;
                if takes <= SMALL {
                    if all - larger + takes <= size - rest || !small_only && all + takes <= size {
                        found = Some((i, takes));
                        break;
                    }
                    continue;
                }
                let takes = takes.min(rest);
                // (Nobody goes past one that waits for room, or it would never be there.)
                if !waits && larger + takes <= rest && all + takes <= size {
                    found = Some((i, takes));
                    break;
                }
                waits = true;
            }
            let Some((i, takes)) = found else { return };
            let w = s.waiting.remove(i);
            let now = Instant::now();
            let pace = Pace { least: PACE, made_in: MADE_IN, began: now, since: VecDeque::new(), last: now, here: false, told: None };
            s.running.push(Arc::new(Copy { db: w.db, call: w.call, account: w.account, takes: Mutex::new(takes), small: takes <= SMALL, pace: Mutex::new(pace), gives_way: Notify::new() }));
            w.tell.notify_one();
        }
    }
}

impl State {
    /// `db`'s place among those who wait: the one it had, or the last.
    fn place(&mut self, db: &str, account: Option<String>, takes: usize) -> (Arc<Notify>, u64) {
        self.calls += 1;
        let call = self.calls;
        if let Some(w) = self.waiting.iter_mut().find(|w| w.db == db) {
            (w.takes, w.left, w.call) = (takes, None, call);
            if let Some(a) = account {
                w.account = a;
            }
            return (w.tell.clone(), call);
        }
        self.came += 1;
        let tell = Arc::new(Notify::new());
        // (Two names can't be one: an account's has no such beginning.)
        let account = account.unwrap_or_else(|| format!("db:{db}"));
        self.waiting.push(Waiting { db: db.to_string(), account, takes, came: self.came, tell: tell.clone(), call, left: None });
        (tell, call)
    }

    /// Somebody waits: the slowest of those that are too slow gives its place up.
    fn hurry(&mut self, now: Instant) {
        // (One after the other. But nobody waits for one that doesn't listen, or whose copy is here by now.)
        let leaves = |p: &Pace| !p.here && p.told.is_some_and(|at| now - at < LISTENS);
        if self.waiting.iter().all(|w| w.left.is_some()) || self.running.iter().any(|c| leaves(&c.pace.lock())) {
            return;
        }
        let slowest = self.running.iter().filter(|c| c.pace.lock().is_slow(now)).min_by_key(|c| c.pace.lock().rate(now));
        if let Some(c) = slowest {
            c.pace.lock().told = Some(now);
            c.gives_way.notify_one();
        }
    }
}

/// Until it's dropped, somebody waits.
struct Waits {
    of: Arc<Copies>,
    call: u64,
    had: bool,
}

impl Drop for Waits {
    fn drop(&mut self) {
        if self.had {
            return;
        }
        let mut s = self.of.state.lock();
        if let Some(w) = s.waiting.iter_mut().find(|w| w.call == self.call) {
            w.left = Some(Instant::now());
        }
        // (Given just now, and nobody takes it.)
        s.running.retain(|c| c.call != self.call);
        self.of.give(&mut s);
    }
}

/// A copy's turn, until it's dropped.
pub struct Turn {
    of: Arc<Copies>,
    copy: Arc<Copy>,
}

impl Turn {
    /// Whose it is.
    pub fn db(&self) -> &str {
        &self.copy.db
    }

    /// So much of the copy is here by now.
    pub fn read(&self, all: usize) {
        let (mut p, now) = (self.copy.pace.lock(), Instant::now());
        p.last = now;
        match p.since.back_mut() {
            Some((at, n)) if now - *at < LOOK => *n = all,
            _ => p.since.push_back((now, all)),
        }
        while p.since.get(1).is_some_and(|(at, _)| now - *at >= SLOW_FOR) {
            p.since.pop_front();
        }
    }

    /// All of it is.
    pub fn is_here(&self) {
        self.copy.pace.lock().here = true;
    }

    /// What it takes, now that more is known.
    pub fn takes(&self, bytes: usize) {
        // (Nobody adds up what the others take meanwhile.)
        let mut s = self.of.state.lock();
        *self.copy.takes.lock() = bytes;
        self.of.give(&mut s);
    }

    /// Returns when others wait, and this one is too slow for that.
    pub async fn gives_way(&self) {
        self.copy.gives_way.notified().await
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut s = self.of.state.lock();
        s.running.retain(|c| !Arc::ptr_eq(c, &self.copy));
        self.of.give(&mut s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: usize = 1 << 20;

    /// Whose turn it is by now, of those that wait.
    async fn given(waiting: &mut Vec<(&'static str, tokio::task::JoinHandle<Turn>)>) -> Vec<(&'static str, Turn)> {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut out = Vec::new();
        for i in (0..waiting.len()).rev() {
            if waiting[i].1.is_finished() {
                let (name, t) = waiting.remove(i);
                out.push((name, t.await.unwrap()));
            }
        }
        out.reverse();
        out
    }

    async fn asks(c: &Arc<Copies>, all: &[(&'static str, usize)]) -> Vec<(&'static str, tokio::task::JoinHandle<Turn>)> {
        let mut waiting = Vec::new();
        for &(db, takes) in all {
            let c = c.clone();
            waiting.push((db, tokio::spawn(async move { c.turn(db, takes, 0).await })));
            // (One after the other.)
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        waiting
    }

    fn names(of: &[(&'static str, Turn)]) -> Vec<&'static str> {
        of.iter().map(|(n, _)| *n).collect()
    }

    /// `a1` is account a's, and so on.
    fn room(size: usize) -> Arc<Copies> {
        let c = Copies::new(size);
        c.accounts(|db| Some(db[..1].to_string()));
        c
    }

    #[tokio::test(start_paused = true)]
    async fn accounts_take_turns() {
        let c = room(1000 * MB);
        let mut waiting = asks(&c, &[("a1", 300 * MB), ("a2", 300 * MB), ("a3", 300 * MB), ("a4", 300 * MB), ("b1", 300 * MB), ("c1", 300 * MB)]).await;
        let mut first = given(&mut waiting).await;
        assert_eq!(names(&first), ["a1", "a2"]);
        first.remove(0);
        let second = given(&mut waiting).await;
        assert_eq!(names(&second), ["b1"], "a has one under way");
        first.clear();
        assert_eq!(names(&given(&mut waiting).await), ["a3"], "nobody of a's is under way any more, and it came before c's");
    }

    #[tokio::test(start_paused = true)]
    async fn a_large_one_gets_its_turn_and_small_ones_go_on() {
        let c = room(1000 * MB);
        let mut waiting = asks(&c, &[("a1", 300 * MB), ("b1", 9000 * MB), ("c1", 200 * MB), ("d1", 60 * MB), ("e1", 60 * MB)]).await;
        let mut going = given(&mut waiting).await;
        assert_eq!(names(&going), ["a1", "d1", "e1"], "nobody but small ones goes past the large one");
        going.clear();
        let large = given(&mut waiting).await;
        assert_eq!(names(&large), ["b1"]);
        let mut small = asks(&c, &[("f1", 60 * MB)]).await;
        assert_eq!(names(&given(&mut small).await), ["f1"]);
        drop(large);
        assert_eq!(names(&given(&mut waiting).await), ["c1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn who_goes_and_comes_back_has_its_place() {
        let c = room(1000 * MB);
        let first = c.turn("a1", 700 * MB, 0).await;
        let mut waiting = asks(&c, &[("b1", 700 * MB), ("c1", 700 * MB)]).await;
        waiting.remove(0).1.abort();
        tokio::time::sleep(Duration::from_secs(5)).await;
        waiting.extend(asks(&c, &[("b1", 700 * MB)]).await);
        drop(first);
        let going = given(&mut waiting).await;
        assert_eq!(names(&going), ["b1"]);
        // Not after a while. And what it was given it doesn't keep.
        waiting.extend(asks(&c, &[("d1", 700 * MB)]).await);
        waiting.remove(0).1.abort();
        tokio::time::sleep(Duration::from_secs(20)).await;
        waiting.extend(asks(&c, &[("c1", 700 * MB)]).await);
        drop(going);
        assert_eq!(names(&given(&mut waiting).await), ["d1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_slow_one_gives_way_and_only_while_others_wait() {
        let c = room(1000 * MB);
        let (slow, fast) = (c.turn("a1", 300 * MB, 0).await, c.turn("b1", 300 * MB, 0).await);
        let send = async |secs: usize, from: usize| {
            for i in from..from + secs {
                slow.read((i * 300) << 10);
                fast.read(i * 2 * MB);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        let told = async |t: &Turn| tokio::time::timeout(Duration::from_millis(1), t.gives_way()).await.is_ok();
        send(200, 0).await;
        assert!(!told(&slow).await && !told(&fast).await, "nobody waits");
        let mut waiting = asks(&c, &[("c1", 300 * MB)]).await;
        send(3, 200).await;
        assert!(told(&slow).await && !told(&fast).await);
        drop(slow);
        assert_eq!(names(&given(&mut waiting).await), ["c1"]);
        // The next time half of it is enough, and later a quarter.
        for (gave_way, enough) in [(1, false), (2, true)] {
            drop(waiting);
            let c = room(400 * MB);
            let again = c.turn("a1", 300 * MB, gave_way).await;
            waiting = asks(&c, &[("c1", 300 * MB)]).await;
            for i in 0..90 {
                again.read((i * 300) << 10);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            assert_eq!(!told(&again).await, enough, "{gave_way}");
        }
    }

    /// One that was told to give way and doesn't listen, or is done by then, keeps nobody else from being told.
    #[tokio::test(start_paused = true)]
    async fn nobody_waits_for_one_that_doesnt_listen() {
        let c = room(1000 * MB);
        let (deaf, slow) = (c.turn("a1", 300 * MB, 0).await, c.turn("b1", 300 * MB, 0).await);
        let _waiting = asks(&c, &[("c1", 300 * MB)]).await;
        tokio::time::sleep(MADE_IN + LISTENS * 3).await;
        for t in [&deaf, &slow] {
            assert!(tokio::time::timeout(Duration::from_millis(1), t.gives_way()).await.is_ok());
        }
    }

    /// A primary that needs long to make its copy has more time for it the next time.
    #[tokio::test(start_paused = true)]
    async fn who_makes_its_copy_slowly_gets_it_in_the_end() {
        for (gave_way, minutes) in [(0, 5), (1, 10), (2, 20), (9, 20)] {
            let c = room(400 * MB);
            let began = Instant::now();
            let turn = c.turn("a1", 300 * MB, gave_way).await;
            let _waiting = asks(&c, &[("c1", 300 * MB)]).await;
            turn.gives_way().await;
            assert_eq!(began.elapsed().as_secs() / 60, minutes, "{gave_way}");
        }
    }

    /// One that has its turn at once counts for its account, too.
    #[tokio::test(start_paused = true)]
    async fn at_once_is_a_turn_of_the_account() {
        let c = room(1000 * MB);
        let _first = c.at_once("a1", 300 * MB, 0).await.unwrap();
        let second = c.at_once("b1", 300 * MB, 0).await.unwrap();
        let mut waiting = asks(&c, &[("a2", 300 * MB), ("c1", 300 * MB)]).await;
        drop(second);
        assert_eq!(names(&given(&mut waiting).await), ["c1"]);
    }
}
