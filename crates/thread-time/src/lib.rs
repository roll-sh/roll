//! Until when what runs on this thread may go on: for work in one piece whose length its input decides (a script, a pattern that
//! backtracks, a number of a million digits), deep in code that is handed neither a deadline nor a request.
//!
//! Whoever begins the work says when it ends ([`until`]), its loops say what they do ([`spend`]), and get an error once the time has
//! passed or whoever waited is gone. Most calls only count down a number of this thread. How often the clock is read follows from how
//! long the units took so far: a unit may be a comparison or the sorting of a list.
//!
//! It is this thread's: work that goes on on another one takes its [`Until`] along. Nobody said anything: it goes on for ever.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Why the work has to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// Its time has passed.
    Late,
    /// Nobody waits for it any more.
    Gone,
}

#[derive(Clone, Debug, Default)]
pub struct Until {
    pub at: Option<Instant>,
    /// Set when nobody waits any more.
    pub gone: Option<Arc<AtomicBool>>,
}

/// The most units between two looks at the clock, and how long they should take.
const MOST: u32 = 4096;
const STRIDE: Duration = Duration::from_millis(1);

thread_local! {
    static UNTIL: RefCell<Until> = const { RefCell::new(Until { at: None, gone: None }) };
    /// Units before the next look.
    static LEFT: Cell<u32> = const { Cell::new(u32::MAX) };
    static EVERY: Cell<u32> = const { Cell::new(1) };
    static LOOKED: Cell<Option<Instant>> = const { Cell::new(None) };
    static OVER: Cell<Option<Over>> = const { Cell::new(None) };
    /// What to do when the work goes on for long, and when that is.
    static LONG: Cell<Option<fn()>> = const { Cell::new(None) };
    static THEN: Cell<Option<Instant>> = const { Cell::new(None) };
    /// What it waited since the last [`until`].
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Work that goes on for so long is long, and it's said again every [`AGAIN`].
const SOME_TIME: Duration = Duration::from_millis(3);
const AGAIN: Duration = Duration::from_millis(50);

/// Puts back what was said before (on the same thread: none is held across an `.await` of a task that may move).
#[must_use]
pub struct Said {
    before: Until,
    over: Option<Over>,
    long: Option<fn()>,
    waited: Duration,
    #[cfg(debug_assertions)]
    thread: std::thread::ThreadId,
}

/// From now on, the thread's work may go on until `until`, whatever was said before.
pub fn until(until: Until) -> Said {
    let before = UNTIL.replace(until);
    look_soon();
    Said {
        before,
        over: OVER.take(),
        long: LONG.get(),
        waited: WAITED.take(),
        #[cfg(debug_assertions)]
        thread: std::thread::current().id(),
    }
}

impl Drop for Said {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        assert!(std::thread::panicking() || self.thread == std::thread::current().id(), "said on one thread, taken back on another");
        // (What it waited in between, whoever said so then, isn't the outer work's time either.)
        let waited = WAITED.get();
        let mut before = std::mem::take(&mut self.before);
        before.at = before.at.and_then(|at| at.checked_add(waited));
        UNTIL.replace(before);
        OVER.set(self.over);
        LONG.set(self.long);
        WAITED.set(self.waited + waited);
        look_soon();
    }
}

fn look_soon() {
    EVERY.set(1);
    LEFT.set(0);
    LOOKED.set(None);
    THEN.set(None);
}

/// Until the last [`until`] is taken back: `f` is called when the work turns out to take some milliseconds, and now and then after that.
/// For who does it on a thread that others need, and leaves it then.
pub fn when_long(f: fn()) {
    LONG.set(Some(f));
}

/// `f` waits, for somebody else's work or a disk. That may take long, and isn't the work's own time: its end moves on by as much.
pub fn waits<T>(f: impl FnOnce() -> T) -> T {
    if let Some(long) = LONG.get() {
        THEN.set(Some(Instant::now() + AGAIN));
        long();
    }
    let began = Instant::now();
    let r = f();
    let took = began.elapsed();
    WAITED.set(WAITED.get() + took);
    UNTIL.with_borrow_mut(|u| u.at = u.at.and_then(|at| at.checked_add(took)));
    r
}

/// How long the work has waited since the last [`until`].
pub fn waited() -> Duration {
    WAITED.get()
}

/// Whether the work since the last [`until`] had anything to [`spend`].
pub fn looked() -> bool {
    LOOKED.get().is_some()
}

/// What was said last: for a part of the work that goes on on another thread.
pub fn said() -> Until {
    UNTIL.with_borrow(Until::clone)
}

/// `n` units of work are done: an error when no more may follow, and from then on every time.
#[inline]
pub fn spend(n: u32) -> Result<(), Over> {
    let left = LEFT.get();
    if left > n {
        LEFT.set(left - n);
        return Ok(());
    }
    look()
}

/// Whether work on this thread was told to end since the last [`until`]: what it made is not whole.
pub fn over() -> Option<Over> {
    OVER.get()
}

#[cold]
#[inline(never)]
fn look() -> Result<(), Over> {
    if let Some(o) = OVER.get() {
        return Err(o);
    }
    let (at, gone) = UNTIL.with_borrow(|u| (u.at, u.gone.as_ref().map(|g| g.load(Relaxed))));
    if at.is_none() && gone.is_none() && LONG.get().is_none() {
        LEFT.set(u32::MAX);
        return Ok(());
    }
    let now = Instant::now();
    let last = LOOKED.replace(Some(now));
    if let Some(f) = LONG.get() {
        let then = THEN.get().unwrap_or(now + SOME_TIME);
        let long = now >= then;
        THEN.set(Some(if long { now + AGAIN } else { then }));
        if long {
            f();
        }
    }
    let over = if gone == Some(true) { Some(Over::Gone) } else { at.filter(|at| now >= *at).map(|_| Over::Late) };
    if let Some(o) = over {
        LEFT.set(0);
        OVER.set(Some(o));
        return Err(o);
    }
    let every = EVERY.get();
    let every = match last.map(|then| now - then) {
        None => 1,
        Some(took) if took <= STRIDE => (every * 2).min(MOST),
        // (So many that they'd have taken a stride.)
        Some(took) => ((every as u128 * STRIDE.as_nanos() / took.as_nanos()) as u32).max(1),
    };
    EVERY.set(every);
    LEFT.set(every);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_ms(ms: u64) -> Until {
        Until { at: Some(Instant::now() + Duration::from_millis(ms)), gone: None }
    }

    /// Short units and long ones end about when they should, and every further one fails too, until somebody else's time counts.
    #[test]
    fn work_ends_when_its_time_has_passed() {
        assert_eq!(spend(u32::MAX), Ok(()));
        for unit in [Duration::ZERO, Duration::from_millis(5)] {
            let began = Instant::now();
            let said = until(in_ms(60));
            while spend(1).is_ok() {
                std::thread::sleep(unit);
            }
            assert!((Duration::from_millis(60)..Duration::from_millis(400)).contains(&began.elapsed()), "{unit:?}: {:?}", began.elapsed());
            assert_eq!((spend(1), over()), (Err(Over::Late), Some(Over::Late)));
            {
                let _inner = until(in_ms(10_000));
                assert_eq!((spend(1), over()), (Ok(()), None));
            }
            assert_eq!(over(), Some(Over::Late));
            drop(said);
            assert_eq!((spend(1), over()), (Ok(()), None));
        }
    }

    #[test]
    fn waiting_isnt_work() {
        let outer = until(in_ms(50));
        {
            let _inner = until(super::said());
            waits(|| std::thread::sleep(Duration::from_millis(100)));
            assert_eq!(spend(1), Ok(()));
        }
        assert_eq!(spend(1), Ok(()));
        assert!(waited() >= Duration::from_millis(100));
        drop(outer);
    }

    #[test]
    fn long_work_is_told_so() {
        thread_local!(static TOLD: Cell<u32> = const { Cell::new(0) });
        let work = |units: u32| {
            let _said = until(in_ms(10_000));
            when_long(|| TOLD.set(TOLD.get() + 1));
            for _ in 0..units {
                spend(1).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            TOLD.take()
        };
        assert_eq!(work(2), 0);
        assert!((1..20).contains(&work(60)));
    }

    #[test]
    fn work_ends_when_nobody_waits() {
        let gone = Arc::new(AtomicBool::new(false));
        let _said = until(Until { at: None, gone: Some(gone.clone()) });
        assert!((0..100_000).all(|_| spend(1).is_ok()));
        gone.store(true, Relaxed);
        assert!((0..=MOST).any(|_| spend(1) == Err(Over::Gone)));
    }
}
