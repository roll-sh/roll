//! The brake for wrong passwords (docs/mysql/README.md, "Wrong passwords"): after a few of them each further try of the same network
//! waits, a right password too. Were those let in at once, whoever guesses would take "no answer yet" for "wrong".
//!
//! A try takes one from each of three stores for the moment of the comparison, and only a wrong password costs it. Whoever finds one
//! empty waits in line. What is counted is what was sent, by a hash, so a user that doesn't exist is no different.

use crate::engine::SqlError;
use parking_lot::Mutex;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

const DAY: Duration = Duration::from_secs(86_400);

/// How many a store has when it's full, and how long one takes to come back.
#[derive(Clone, Copy)]
struct Rate(u32, Duration);

/// A network's tries of one user.
const USER: Rate = Rate(20, Duration::from_secs(1));
/// The same for the day: not for one that logged in rightly within the last one. (A forgotten job would wear it out, and the good
/// ones behind its address would share what comes back.)
const USER_A_DAY: Rate = Rate(1_000, Duration::from_secs(10));
/// A network's tries of all users of a database.
const DATABASE: Rate = Rate(200, Duration::from_millis(500));

/// So many wait for a user at most, and so many for a database.
const WAIT: [usize; 2] = [8, 16];
/// So many users and databases are counted on a node, and so many of one network.
const MOST: usize = 65_536;
const EACH: usize = 1_024;

pub(crate) type Verifier = [u8; 32];
type Id = [u8; 16];

/// What a store lacks, as the moment when it will be full again.
#[derive(Clone, Copy)]
struct Store(Instant);

impl Store {
    /// Until there is one.
    fn wait(self, rate: Rate, now: Instant) -> Duration {
        self.0.saturating_duration_since(now).saturating_sub(rate.1 * (rate.0 - 1))
    }

    fn take(&mut self, rate: Rate, now: Instant) {
        self.0 = self.0.max(now) + rate.1;
    }

    fn back(&mut self, rate: Rate) {
        self.0 = self.0.checked_sub(rate.1).unwrap_or(self.0);
    }

    /// How much of it is gone, in thousandths.
    fn gone(self, rate: Rate, now: Instant) -> u64 {
        let full = (rate.1 * rate.0).as_millis();
        (self.0.saturating_duration_since(now).as_millis() * 1000 / full) as u64
    }
}

/// Whose tries: a network's, of a database and one of its users.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Key {
    network: IpAddr,
    database: Id,
    user: Id,
}

impl Key {
    pub fn new(from: IpAddr, db: &str, user: &str) -> Key {
        let id = |kind: u8| {
            let of = Sha256::new_with_prefix([kind]).chain_update((db.len() as u64).to_le_bytes()).chain_update(db);
            *(if kind == 0 { of } else { of.chain_update(user) }).finalize().first_chunk().expect("32 bytes")
        };
        // (Who has an IPv6 address may have the 65,536 networks around it.)
        let network = match from.to_canonical() {
            IpAddr::V6(a) => IpAddr::V6((u128::from(a) >> 80 << 80).into()),
            v4 => v4,
        };
        Key { network, database: id(0), user: id(1) }
    }

    fn of(&self, what: usize) -> (IpAddr, Id) {
        (self.network, [self.user, self.database][what])
    }
}

/// A network's tries of a user, or of a database.
struct Tries {
    of_user: bool,
    store: Store,
    day: Store,
    /// Wrong ones, until a day passes without any.
    wrong: u32,
    /// When it was used last.
    seen: Instant,
    right: Option<Box<Right>>,
    /// While somebody waits.
    line: Option<Arc<Line>>,
}

/// The passwords it logged in with rightly: the last, and the one before that. Once it has another, an old worker may go on with one of
/// them beside good ones. That opens nothing, and costs nothing.
struct Right {
    last: Instant,
    /// The user's number: one that is made anew under the same name is another.
    user: u64,
    passwords: [Verifier; 2],
}

impl Tries {
    fn new(of_user: bool, now: Instant) -> Tries {
        Tries { of_user, store: Store(now), day: Store(now), wrong: 0, seen: now, right: None, line: None }
    }

    fn rate(&self) -> Rate {
        if self.of_user { USER } else { DATABASE }
    }

    fn was_right(&self, now: Instant) -> bool {
        self.right.as_ref().is_some_and(|r| now.saturating_duration_since(r.last) < DAY)
    }

    /// Whether the day's store counts.
    fn by_day(&self, now: Instant) -> bool {
        self.of_user && !self.was_right(now)
    }

    fn wait(&self, now: Instant) -> Duration {
        let day = if self.by_day(now) { self.day.wait(USER_A_DAY, now) } else { Duration::ZERO };
        self.store.wait(self.rate(), now).max(day)
    }

    /// How much it matters, for [`budget::counts`]: by what is gone of its stores. A login that was right counts as little more than one
    /// or two wrong ones, and ten wrong ones within the day as more: who guesses may have a database of their own and log in there
    /// as often as they like, and isn't to push out by that what they have used up.
    fn matters(&self, now: Instant) -> Option<u64> {
        let gone = self.store.gone(self.rate(), now).max(10 * self.day.gone(USER_A_DAY, now));
        let right = if self.was_right(now) { 101 } else { 0 };
        let lives = self.line.is_some() || gone > 0 || now.saturating_duration_since(self.seen) < DAY;
        lives.then_some(gone.max(right))
    }
}

/// Those who wait for a store, one after the other.
#[derive(Default)]
struct Line {
    turn: tokio::sync::Mutex<()>,
    /// Somebody gave one back.
    back: Notify,
    waiting: AtomicUsize,
}

#[derive(Default)]
struct State {
    tries: HashMap<(IpAddr, Id), Tries>,
    /// How many of them are a network's.
    networks: HashMap<IpAddr, usize>,
    /// With so many it's looked which are over.
    look: usize,
}

impl State {
    /// Both of a try are there after this.
    fn both(&mut self, key: &Key, now: Instant) {
        let new = (0..2).filter(|w| !self.tries.contains_key(&key.of(*w))).count();
        if new == 0 {
            return;
        }
        let matters = |t: &Tries| t.matters(now);
        let here = self.networks.get(&key.network).copied().unwrap_or(0) + new > EACH;
        if here {
            budget::counts::forget(&mut self.tries, |k| k.0 == key.network, matters);
        }
        let all = self.tries.len() + new > MOST;
        if all {
            budget::counts::forget(&mut self.tries, |_| true, matters);
        }
        let look = self.tries.len() + new > self.look.max(EACH);
        if look && !all {
            self.tries.retain(|_, t| matters(t).is_some());
            self.look = 2 * self.tries.len();
        }
        if here || all || look {
            self.tries.shrink_to(2 * self.tries.len());
            self.networks.clear();
            self.tries.keys().for_each(|k| *self.networks.entry(k.0).or_default() += 1);
        }
        for what in 0..2 {
            self.tries.entry(key.of(what)).or_insert_with(|| {
                *self.networks.entry(key.network).or_default() += 1;
                Tries::new(what == 0, now)
            });
        }
    }

    /// One of each store, or how long until there is one.
    fn take(&mut self, key: &Key, now: Instant) -> Result<bool, Duration> {
        self.both(key, now);
        let wait = (0..2).map(|w| self.tries[&key.of(w)].wait(now)).max().unwrap_or_default();
        if !wait.is_zero() {
            return Err(wait);
        }
        let mut by_day = false;
        for what in 0..2 {
            let t = self.tries.get_mut(&key.of(what)).expect("made above");
            (t.seen, by_day) = (now, by_day || t.by_day(now));
            t.store.take(t.rate(), now);
            if t.by_day(now) {
                t.day.take(USER_A_DAY, now);
            }
        }
        Ok(by_day)
    }
}

/// The brake of a node.
#[derive(Default)]
pub(crate) struct Brake(Mutex<State>);

/// One of each store, for a comparison. It goes back, unless the password was wrong.
pub(crate) struct Try {
    of: Arc<Brake>,
    key: Key,
    by_day: bool,
    wrong: bool,
}

/// A place in a line.
struct Waits<'b> {
    of: &'b Brake,
    at: (IpAddr, Id),
    line: Arc<Line>,
}

impl Drop for Waits<'_> {
    fn drop(&mut self) {
        let mut s = self.of.0.lock();
        if self.line.waiting.fetch_sub(1, SeqCst) == 1
            && let Some(t) = s.tries.get_mut(&self.at).filter(|t| t.line.as_ref().is_some_and(|l| Arc::ptr_eq(l, &self.line)))
        {
            t.line = None;
        }
    }
}

fn refused() -> SqlError {
    // (Not 1045: an application would take its right password for a wrong one.)
    SqlError { own: true, ..SqlError::new(1040, "08004", "Too many connections: too many wrong passwords for this user from this address, try again later") }
}

impl Brake {
    /// Before anything is looked up. Who finds a store empty waits for their turn, and has it from here on.
    pub async fn enter(self: &Arc<Self>, key: &Key, until: Instant) -> Result<Option<Try>, SqlError> {
        let free = {
            let (s, now) = (self.0.lock(), Instant::now());
            (0..2).all(|w| s.tries.get(&key.of(w)).is_none_or(|t| t.line.is_none() && t.wait(now).is_zero()))
        };
        if free { Ok(None) } else { self.wait(key, until).await.map(Some) }
    }

    /// For the comparison. `None`: others were faster, and it's to be waited for.
    pub fn take(self: &Arc<Self>, key: &Key) -> Option<Try> {
        let mut s = self.0.lock();
        if (0..2).any(|w| s.tries.get(&key.of(w)).is_some_and(|t| t.line.is_some())) {
            return None;
        }
        s.take(key, Instant::now()).ok().map(|by_day| self.taken(key, by_day))
    }

    fn taken(self: &Arc<Self>, key: &Key, by_day: bool) -> Try {
        Try { of: self.clone(), key: *key, by_day, wrong: false }
    }

    /// A place behind those who wait already, if there is one.
    fn line(&self, key: &Key, what: usize) -> Result<Waits<'_>, SqlError> {
        let mut s = self.0.lock();
        s.both(key, Instant::now());
        let at = key.of(what);
        let line = s.tries.get_mut(&at).expect("made above").line.get_or_insert_default().clone();
        if line.waiting.load(SeqCst) >= WAIT[what] {
            return Err(refused());
        }
        line.waiting.fetch_add(1, SeqCst);
        drop(s);
        Ok(Waits { of: self, at, line })
    }

    pub async fn wait(self: &Arc<Self>, key: &Key, until: Instant) -> Result<Try, SqlError> {
        crate::told::braked();
        let user = self.line(key, 0)?;
        let _turn = user.line.turn.lock().await;
        // First for the user's: who waits for that isn't in the way of the database's other users.
        while let Some(wait) = { let (s, now) = (self.0.lock(), Instant::now()); s.tries.get(&user.at).map(|t| t.wait(now)).filter(|w| !w.is_zero()) } {
            pause(wait, until, &[&user.line]).await?;
        }
        let all = self.line(key, 1)?;
        let _turn = all.line.turn.lock().await;
        loop {
            let taken = self.0.lock().take(key, Instant::now());
            match taken {
                Ok(by_day) => return Ok(self.taken(key, by_day)),
                Err(wait) => pause(wait, until, &[&user.line, &all.line]).await?,
            }
        }
    }

    /// The passwords with which this network logged in as `user` lately. Where there is none it's one that nobody has.
    pub fn were_right(&self, key: &Key, user: Option<u64>) -> [Verifier; 2] {
        let s = self.0.lock();
        s.tries.get(&key.of(0)).and_then(|t| t.right.as_ref()).filter(|r| Some(r.user) == user).map_or([[0; 32]; 2], |r| r.passwords)
    }

    /// From how many networks the wrong passwords of one user came within a day, where it's most.
    pub fn networks(&self) -> usize {
        let (s, now) = (self.0.lock(), Instant::now());
        let mut of = HashMap::<Id, usize>::new();
        s.tries.iter().filter(|(_, t)| t.of_user && t.wrong > 0 && now.saturating_duration_since(t.seen) < DAY).for_each(|(k, _)| *of.entry(k.1).or_default() += 1);
        of.into_values().max().unwrap_or(0)
    }
}

/// Until there may be one, or somebody gave one back. An error if that is later than `until`.
async fn pause(wait: Duration, until: Instant, lines: &[&Line]) -> Result<(), SqlError> {
    if Instant::now() + wait > until {
        return Err(refused());
    }
    let back = futures::future::select_all(lines.iter().map(|l| Box::pin(l.back.notified())));
    _ = tokio::time::timeout(wait, back).await;
    Ok(())
}

impl Try {
    /// It was right for the user with this number, and is given back.
    pub fn right(self, user: u64, password: &Verifier) {
        let mut s = self.of.0.lock();
        let Some(t) = s.tries.get_mut(&self.key.of(0)) else { return drop(s) };
        let last = Instant::now();
        match &mut t.right {
            Some(r) if r.user == user => {
                if r.passwords[0] != *password {
                    r.passwords = [*password, r.passwords[0]];
                }
                r.last = last;
            }
            other => *other = Some(Box::new(Right { last, user, passwords: [*password, [0; 32]] })),
        }
        // (It's given back as this goes, which takes the lock.)
        drop(s);
    }

    /// It was wrong. `Some`: that was the last in the store, with how many wrong ones there were and whether this network ever logged
    /// in as this user.
    pub fn wrong(mut self) -> Option<(u32, bool)> {
        self.wrong = true;
        let mut s = self.of.0.lock();
        let t = s.tries.get_mut(&self.key.of(0))?;
        t.wrong = t.wrong.saturating_add(1);
        (!t.wait(Instant::now()).is_zero()).then_some((t.wrong, t.right.is_some()))
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        if self.wrong {
            return;
        }
        let mut s = self.of.0.lock();
        for what in 0..2 {
            let Some(t) = s.tries.get_mut(&self.key.of(what)) else { continue };
            t.store.back(t.rate());
            if what == 0 && self.by_day {
                t.day.back(USER_A_DAY);
            }
            t.line.iter().for_each(|l| l.back.notify_one());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(10);

    fn from(n: u32) -> IpAddr {
        IpAddr::V4((0x0a00_0000 + n).into())
    }

    fn app(n: u32) -> Key {
        Key::new(from(n), "my-1", "app")
    }

    /// As at a login: whether its comparison took place, and how long that took.
    async fn compares(b: &Arc<Brake>, key: Key, right: bool) -> Option<Duration> {
        let began = Instant::now();
        let turn = b.enter(&key, began + LONG).await.ok()?;
        let turn = match turn.or_else(|| b.take(&key)) {
            Some(t) => t,
            None => b.wait(&key, began + LONG).await.ok()?,
        };
        if right { turn.right(1, &[1; 32]) } else { _ = turn.wrong() }
        Some(began.elapsed())
    }

    async fn many(b: &Arc<Brake>, key: Key, right: bool, n: usize) -> Vec<Duration> {
        let all = futures::future::join_all((0..n).map(|_| compares(b, key, right))).await;
        all.into_iter().flatten().collect()
    }

    #[tokio::test(start_paused = true)]
    async fn after_twenty_wrong_ones_everybody_from_there_waits_and_nobody_else() {
        let b = Arc::new(Brake::default());
        assert_eq!(many(&b, app(1), false, 19).await, [Duration::ZERO; 19]);
        assert_eq!(many(&b, app(1), true, 100).await, [Duration::ZERO; 100], "right ones cost nothing");
        assert_eq!(many(&b, app(1), false, 1).await, [Duration::ZERO]);
        // Eight wait, and once there is one again they all go: each gives it back.
        let waited = many(&b, app(1), true, 64).await;
        assert!(waited.len() == WAIT[0] && waited.iter().all(|w| (900..1100).contains(&w.as_millis())), "{waited:?}");
        // Whoever guesses has one a second from here on.
        many(&b, app(1), false, 1).await;
        let waited = many(&b, app(1), false, 5).await;
        assert!(waited.iter().zip(1..).all(|(w, n)| w.as_millis().abs_diff(1000 * n) < 50), "{waited:?}");
        // From elsewhere, and for another user from there.
        assert_eq!(compares(&b, app(2), true).await, Some(Duration::ZERO));
        assert_eq!(compares(&b, Key::new(from(1), "my-1", "other"), true).await, Some(Duration::ZERO));
        // An IPv6 network is the 65,536 that somebody may have.
        let v6 = |a: &str| Key::new(a.parse().unwrap(), "my-1", "app");
        assert!(v6("2001:db8:1:2::3") == v6("2001:db8:1:ffff::4") && v6("2001:db8:1::") != v6("2001:db8:2::"));
        assert!(Key::new("::ffff:10.0.0.1".parse().unwrap(), "my-1", "app") == app(1));
    }

    #[tokio::test(start_paused = true)]
    async fn who_comes_later_doesnt_overtake_those_who_wait() {
        let b = Arc::new(Brake::default());
        many(&b, app(1), false, 20).await;
        let order = Arc::new(Mutex::new(vec![]));
        let all = (0..4).map(|n| {
            let (b, order) = (b.clone(), order.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300 * n)).await;
                compares(&b, app(1), false).await.unwrap();
                order.lock().push(n);
            })
        });
        futures::future::join_all(all.collect::<Vec<_>>()).await;
        assert_eq!(*order.lock(), [0, 1, 2, 3]);
        assert!(b.0.lock().tries.values().all(|t| t.line.is_none()), "no line is left");
    }

    #[tokio::test(start_paused = true)]
    async fn a_thousand_a_day_and_no_more_but_for_who_has_logged_in() {
        let b = Arc::new(Brake::default());
        let (mut guessed, began) = (0, Instant::now());
        while began.elapsed() < DAY {
            guessed += u32::from(compares(&b, app(1), false).await.is_some());
            if guessed == 1_000 {
                assert!(began.elapsed() < Duration::from_secs(1_000));
            }
        }
        assert!((9_500..9_700).contains(&guessed), "{guessed}");
        // A forgotten job beside good ones doesn't wear theirs out.
        compares(&b, app(2), true).await.unwrap();
        for _ in 0..1_500 {
            compares(&b, app(2), false).await.expect("one a second");
        }
        assert!(compares(&b, app(2), true).await.unwrap() <= Duration::from_secs(1));
    }

    /// One password for all users of a database.
    #[tokio::test(start_paused = true)]
    async fn many_users_of_a_database_have_a_store_together() {
        let b = Arc::new(Brake::default());
        let user = |n: usize| Key::new(from(1), "my-1", &format!("u{n}"));
        for n in 0..200 {
            assert_eq!(compares(&b, user(n), false).await, Some(Duration::ZERO));
        }
        let waited = futures::future::join_all((200..300).map(|n| compares(&b, user(n), false))).await;
        let waited: Vec<_> = waited.into_iter().flatten().collect();
        assert!(waited.len() == WAIT[1] && waited[15].as_millis().abs_diff(8_000) < 50, "{waited:?}");
        assert_eq!(compares(&b, Key::new(from(1), "my-2", "u1"), false).await, Some(Duration::ZERO));
        assert_eq!(compares(&b, Key::new(from(2), "my-1", "u1"), false).await, Some(Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn who_gives_up_costs_nothing_and_leaves_the_line() {
        let b = Arc::new(Brake::default());
        for _ in 0..50 {
            drop(b.take(&app(1)).unwrap());
        }
        many(&b, app(1), false, 20).await;
        for _ in 0..20 {
            assert!(tokio::time::timeout(Duration::from_millis(1), b.enter(&app(1), Instant::now() + LONG)).await.is_err());
        }
        assert!(compares(&b, app(1), true).await.is_some());
        // Nobody waits for what comes too late.
        many(&b, app(1), false, 1).await;
        assert!(b.enter(&app(1), Instant::now() + Duration::from_millis(500)).await.is_err());
    }

    #[test]
    fn the_last_two_passwords_are_remembered_for_the_user_who_had_them() {
        let b = Arc::new(Brake::default());
        let right = |user, p| b.take(&app(1)).unwrap().right(user, &[p; 32]);
        right(7, 1);
        assert_eq!(b.were_right(&app(1), Some(7)), [[1; 32], [0; 32]], "the one that's old as soon as there is a new one");
        right(7, 2);
        right(7, 2);
        assert_eq!(b.were_right(&app(1), Some(7)), [[2; 32], [1; 32]]);
        right(7, 3);
        assert_eq!(b.were_right(&app(1), Some(7)), [[3; 32], [2; 32]]);
        // One that is gone, or made anew under the same name.
        assert_eq!([None, Some(8)].map(|u| b.were_right(&app(1), u)), [[[0; 32]; 2]; 2]);
        right(8, 4);
        assert_eq!((b.were_right(&app(1), Some(8)), b.were_right(&app(1), Some(7))), ([[4; 32], [0; 32]], [[0; 32]; 2]));
        assert_eq!(b.were_right(&app(2), Some(8)), [[0; 32]; 2], "from elsewhere nobody did");
    }

    /// Whoever guesses may have a database of their own, and log in there rightly as often as they like.
    #[tokio::test(start_paused = true)]
    async fn nobody_loses_the_count_of_their_guesses_by_other_logins() {
        let b = Arc::new(Brake::default());
        let own = |n: usize| b.take(&Key::new(from(1), "my-own", &format!("u{n}"))).unwrap().right(1, &[1; 32]);
        many(&b, app(1), false, 20).await;
        (0..3 * EACH).for_each(own);
        assert!(b.take(&app(1)).is_none(), "its twenty are gone still");
        // Also once those are back, if it has used up much of the day's.
        for _ in 0..200 {
            compares(&b, app(1), false).await;
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        (0..3 * EACH).for_each(own);
        assert!(b.0.lock().tries[&app(1).of(0)].day.gone(USER_A_DAY, Instant::now()) > 150);
        let s = b.0.lock();
        assert!(s.networks[&from(1)] <= EACH && s.tries.len() <= EACH + 1, "{}", s.tries.len());
    }

    /// Made-up names don't push out somebody who logs in, nor take more room than there is.
    #[tokio::test(start_paused = true)]
    async fn made_up_names_have_a_bound_and_dont_push_out_who_logs_in() {
        let b = Arc::new(Brake::default());
        b.take(&app(0)).unwrap().right(7, &[1; 32]);
        for n in 0..2 * MOST as u32 {
            _ = b.take(&Key::new(from(1 + n / 200), &format!("my-{n}"), "x")).unwrap().wrong();
        }
        assert_eq!(b.were_right(&app(0), Some(7))[0], [1; 32]);
        let s = b.0.lock();
        assert!(s.tries.len() <= MOST && s.networks.values().sum::<usize>() == s.tries.len(), "{}", s.tries.len());
    }

    /// Nothing stays of those that are over, and it's known from how many networks somebody was guessed at.
    #[tokio::test(start_paused = true)]
    async fn a_day_later_it_is_forgotten() {
        let b = Arc::new(Brake::default());
        for n in 0..3_000 {
            _ = b.take(&app(n)).unwrap().wrong();
        }
        assert_eq!(b.networks(), 3_000);
        tokio::time::sleep(DAY + LONG).await;
        assert_eq!(b.networks(), 0);
        for n in 0..2 * 6_000 {
            _ = b.take(&app(10_000 + n)).unwrap().wrong();
        }
        assert!(b.0.lock().tries.keys().all(|k| k.0 >= from(10_000)));
    }
}
