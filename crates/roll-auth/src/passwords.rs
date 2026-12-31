//! Passwords are checked a few at a time.
//!
//! A hash of a password takes 19 MiB and some hundredths of a second on purpose (`roll_crypto::password`), so whoever may have one
//! checked waits for a turn: [`CHECKS`] run at once in the whole process, storage's console's and protected apps' together. One of
//! the turns is never a stranger's: people who are signed in already don't wait behind those who aren't. (Storage's sign-ins all run
//! on the node that has its metadata, so one line is the whole fleet's there. roll accounts' email codes aren't in it: they are
//! limited before they are hashed.)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

/// How many run at once.
pub const CHECKS: usize = 3;
/// How many strangers, and how many others, may wait for a turn.
pub const WAITING: usize = 32;
/// How long.
pub const WAIT: Duration = Duration::from_secs(5);

/// Whose password it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    /// Somebody who signs in.
    Stranger,
    /// Somebody who is known: signed in, or by the password that was just right.
    Known,
}

/// Too many wait, or it took too long: nothing was hashed. To be answered with a 429 and [`RETRY_AFTER_S`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Busy;

pub const RETRY_AFTER_S: u32 = 5;

/// Turns of one kind of check.
pub struct Line {
    turns: Semaphore,
    /// Strangers need one of these too.
    strangers: Semaphore,
    waiting: [AtomicUsize; 2],
    /// How many of a kind may wait, and how long.
    most: usize,
    wait: Duration,
}

static LINE: Line = Line::new(CHECKS, CHECKS - 1, WAITING, WAIT);

/// One place among those that wait.
struct Place<'a>(&'a AtomicUsize);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Line {
    /// `checks` run at once, of which strangers have `strangers`; `most` of either kind wait, for `wait`.
    pub const fn new(checks: usize, strangers: usize, most: usize, wait: Duration) -> Self {
        Self { turns: Semaphore::const_new(checks), strangers: Semaphore::const_new(strangers), waiting: [const { AtomicUsize::new(0) }; 2], most, wait }
    }

    async fn turn(&self, who: Who) -> Result<(Option<SemaphorePermit<'_>>, SemaphorePermit<'_>), Busy> {
        let stranger = who == Who::Stranger;
        let at_once = || {
            let s = if stranger { Some(self.strangers.try_acquire().ok()?) } else { None };
            Some((s, self.turns.try_acquire().ok()?))
        };
        if let Some(turn) = at_once() {
            return Ok(turn);
        }
        let waiting = &self.waiting[usize::from(stranger)];
        let place = Place(waiting);
        if waiting.fetch_add(1, Ordering::SeqCst) >= self.most {
            return Err(Busy);
        }
        let turn = tokio::time::timeout(self.wait, async {
            let s = if stranger { Some(self.strangers.acquire().await.map_err(|_| Busy)?) } else { None };
            Ok((s, self.turns.acquire().await.map_err(|_| Busy)?))
        });
        let turn = turn.await.unwrap_or(Err(Busy));
        drop(place);
        turn
    }

    /// Run `f`, which hashes, on the blocking pool once it's its turn.
    pub async fn run<T: Send + 'static>(&'static self, who: Who, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Busy> {
        let turn = self.turn(who).await?;
        // The turn goes along: a caller who goes away doesn't end the work, nor the turn before it.
        tokio::task::spawn_blocking(move || {
            let out = f();
            drop(turn);
            out
        })
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "checking a password failed");
            Busy
        })
    }
}

/// Run `f`, which hashes one password, on the blocking pool once it's its turn.
pub async fn run<T: Send + 'static>(who: Who, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Busy> {
    LINE.run(who, f).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};

    fn line() -> &'static Line {
        Box::leak(Box::new(Line::new(CHECKS, CHECKS - 1, WAITING, WAIT)))
    }

    /// Work that says how much of it runs at once, and goes on until it's let go.
    #[derive(Default)]
    struct Work {
        now: AtomicUsize,
        most: AtomicUsize,
        done: AtomicUsize,
        go: (Mutex<bool>, Condvar),
    }

    impl Work {
        fn one(self: &Arc<Self>) -> impl FnOnce() + Send + 'static {
            let w = self.clone();
            move || {
                w.most.fetch_max(w.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                let mut go = w.go.0.lock().unwrap();
                while !*go {
                    go = w.go.1.wait(go).unwrap();
                }
                drop(go);
                w.now.fetch_sub(1, Ordering::SeqCst);
                w.done.fetch_add(1, Ordering::SeqCst);
            }
        }

        fn let_go(&self) {
            *self.go.0.lock().unwrap() = true;
            self.go.1.notify_all();
        }

        async fn runs(&self, n: usize) {
            while self.now.load(Ordering::SeqCst) != n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_few_run_at_a_time() {
        let (line, work) = (line(), Arc::new(Work::default()));
        let strangers: Vec<_> = (0..300).map(|_| tokio::spawn(line.run(Who::Stranger, work.one()))).collect();
        work.runs(CHECKS - 1).await;
        // Those past the ones that wait are refused at once, however long the others take.
        while strangers.iter().filter(|s| s.is_finished()).count() < 300 - (CHECKS - 1) - WAITING {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Somebody who is known has a turn all the same.
        let known = tokio::spawn(line.run(Who::Known, work.one()));
        work.runs(CHECKS).await;
        work.let_go();
        known.await.unwrap().unwrap();
        let mut ran = 0;
        for s in strangers {
            ran += usize::from(s.await.unwrap().is_ok());
        }
        assert_eq!((ran, work.most.load(Ordering::SeqCst)), (CHECKS - 1 + WAITING, CHECKS));
        assert!(line.waiting.iter().all(|w| w.load(Ordering::SeqCst) == 0));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_waits_for_long_and_who_goes_away_keeps_the_turn_until_its_work_is_done() {
        let (line, work) = (line(), Arc::new(Work::default()));
        let gone: Vec<_> = (0..CHECKS).map(|_| tokio::spawn(line.run(Who::Known, work.one()))).collect();
        work.runs(CHECKS).await;
        gone.iter().for_each(|g| g.abort());
        let began = std::time::Instant::now();
        assert_eq!(line.run(Who::Known, || ()).await, Err(Busy), "their work still runs");
        assert!((WAIT..WAIT * 3).contains(&began.elapsed()), "{:?}", began.elapsed());
        work.let_go();
        assert_eq!(line.run(Who::Known, || 7).await, Ok(7));
        // (The first of them to end gave its turn; the others may take a moment more.)
        while work.done.load(Ordering::SeqCst) < CHECKS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}
