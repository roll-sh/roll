//! A step is what a task does with its thread of the runtime at a stretch, until it waits for something. Meanwhile nothing else runs on
//! that thread, and what stands in its queue waits: a task that rests there ([`tokio::task::yield_now`]) too, as no other thread can
//! take it. With two threads, one of them held for 2 s, and a hundred tasks that compute 5 ms and rest, 51 waited for over a second.
//! None did when the holder did its work [`aside`].
//!
//! So no step is long: what takes more than some 10 ms goes [`aside`], or onto a thread of its own. [`longest`] finds those that are.

use std::cell::Cell;
use std::future::Future;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

thread_local! {
    /// How many steps have begun here, one inside the other (a request that asks the same routes in process), and since when they hold
    /// nobody up any more.
    static HERE: Cell<(u32, Option<Instant>)> = const { Cell::new((0, None)) };
    /// Whether what runs here runs [`aside`].
    static ASIDE: Cell<bool> = const { Cell::new(false) };
}

/// What is over sooner didn't free the thread: the runtime takes its queue back if no other thread has come for it yet.
const SHORT: Duration = Duration::from_micros(50);

/// `f`, which takes long and has no pause, or waits without the runtime. Whatever else this thread has to do goes on on another one, from
/// now until the task next waits. (What runs in the same task doesn't: the other arm of a `join!`.) Only if `f` takes a while, though: after
/// some microseconds the thread may have its queue again, and what follows holds it. Where there is only this thread, `f` just runs.
pub fn aside<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => {
            let (_, was) = HERE.get();
            let began = Instant::now();
            HERE.set((HERE.get().0, was.or(Some(began))));
            struct Was(bool);
            impl Drop for Was {
                fn drop(&mut self) {
                    ASIDE.set(self.0);
                }
            }
            let outer = Was(ASIDE.replace(true));
            let r = tokio::task::block_in_place(f);
            drop(outer);
            if was.is_none() && began.elapsed() < SHORT {
                HERE.set((HERE.get().0, None));
            }
            r
        }
        _ => f(),
    }
}

/// For who finds out in the middle of a step that it takes long: from now until the task next waits, whatever else this thread has to
/// do goes on on another one. It takes until another thread has come for the queue: some hundred microseconds, more on a busy machine.
/// If none came in 10 ms, nothing has changed. Where there is only this thread, or no runtime, or who calls it is aside already, it does
/// nothing.
pub fn leave() {
    if ASIDE.get() {
        return;
    }
    let Ok(h) = tokio::runtime::Handle::try_current() else { return };
    if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
        let was = HERE.get();
        let left = aside(|| {
            // The runtime's threads for blocking work take turns: whoever does this comes after the one that came for the queue.
            let (here, came) = std::sync::mpsc::channel();
            h.spawn_blocking(move || here.send(()));
            let left = came.recv_timeout(Duration::from_millis(10)).is_ok();
            std::thread::sleep(SHORT);
            left
        });
        if !left {
            HERE.set(was);
        }
    }
}

/// How many compute aside ([`computes_aside`]).
static COMPUTING: AtomicUsize = AtomicUsize::new(0);

/// [`aside`] for what computes, and doesn't wait: as many at a time as there are cores. One more would only be one more thread that wants
/// them, of those that files need too; so whoever finds no room computes where it is.
pub fn computes_aside<T>(f: impl FnOnce() -> T) -> T {
    static CORES: LazyLock<usize> = LazyLock::new(|| std::thread::available_parallelism().map_or(2, |n| n.get()));
    struct Place;
    impl Drop for Place {
        fn drop(&mut self) {
            COMPUTING.fetch_sub(1, Relaxed);
        }
    }
    // (Counted before it's known whether there is room: two who come at once don't both take the last place.)
    let (before, _place) = (COMPUTING.fetch_add(1, Relaxed), Place);
    if before < *CORES { aside(f) } else { f() }
}

/// [`aside`] for pieces of some milliseconds, as many at a time as there are cores. Who comes later waits for a place, and holds no thread
/// meanwhile. Also says how long it waited. It is one line for the whole node, first come, first served: behind a piece of some seconds
/// everybody stands still, so what takes longer pauses in between, or needs turns by customer (`budget::cores`).
pub async fn aside_in_turn<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    static PLACES: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(std::thread::available_parallelism().map_or(2, |n| n.get())));
    let came = Instant::now();
    let _place = PLACES.acquire().await.expect("never closed");
    let waited = came.elapsed();
    (aside(f), waited)
}

/// One that has begun. It ends on the thread that it began on.
pub struct Step(Instant);

impl Step {
    pub fn begins() -> Step {
        let (inside, aside) = HERE.get();
        // (What another task did aside here is over.)
        HERE.set((inside + 1, aside.filter(|_| inside > 0)));
        Step(Instant::now())
    }

    pub fn began(&self) -> Instant {
        self.0
    }

    /// It is over: for so long it held its thread, without what came after it, or the step around it, went [`aside`].
    pub fn held(self) -> Duration {
        self.held_until(Instant::now())
    }

    /// The same for whoever has just looked at the clock.
    pub fn held_until(self, now: Instant) -> Duration {
        HERE.get().1.unwrap_or(now).saturating_duration_since(self.0)
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        let (inside, aside) = HERE.get();
        HERE.set((inside.saturating_sub(1), aside));
    }
}

/// `f`, and for how long the longest of its steps held its thread.
pub async fn longest<F: Future>(f: F) -> (F::Output, Duration) {
    let (mut f, mut longest) = (std::pin::pin!(f), Duration::ZERO);
    let done = std::future::poll_fn(|cx| {
        let step = Step::begins();
        let r = f.as_mut().poll(cx);
        longest = longest.max(step.held());
        r
    })
    .await;
    (done, longest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread::sleep;

    const MS: Duration = Duration::from_millis(1);

    /// The only thread there is: somebody who stands in its queue goes on while long work is done aside, and that isn't a long step.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn who_works_aside_holds_nobody_up() {
        let work = async |how: fn()| {
            tokio::spawn(longest(async move {
                let waits = tokio::spawn(async { Instant::now() });
                how();
                let over = Instant::now();
                waits.await.unwrap() < over
            }))
            .await
            .unwrap()
        };
        let (went_on, held) = work(|| sleep(MS * 200)).await;
        assert!(!went_on && held >= MS * 200, "{held:?}");
        let (went_on, held) = work(|| aside(|| sleep(MS * 200))).await;
        assert!(went_on && held < MS * 200, "{held:?}");
        let found_out = || {
            sleep(MS * 5);
            leave();
            sleep(MS * 200);
        };
        let (went_on, held) = work(found_out).await;
        assert!(went_on && held < MS * 200, "{held:?}");
        // The next step counts again.
        let (_, held) = tokio::spawn(longest(async {
            aside(|| sleep(MS * 20));
            tokio::time::sleep(MS).await;
            sleep(MS * 100);
        }))
        .await
        .unwrap();
        assert!(held >= MS * 100, "{held:?}");
    }

    /// Many who compute at once don't take a thread each, and all get done.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_more_compute_aside_than_there_are_cores() {
        let cores = std::thread::available_parallelism().unwrap().get();
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let all: Vec<_> = (0..cores * 8 + 40)
            .map(|_| {
                let (now, most) = (now.clone(), most.clone());
                tokio::spawn(async move {
                    computes_aside(|| {
                        most.fetch_max(now.fetch_add(1, Relaxed) + 1, Relaxed);
                        sleep(MS * 5);
                        now.fetch_sub(1, Relaxed);
                    });
                })
            })
            .collect();
        for a in all {
            a.await.unwrap();
        }
        // (Beside those that are aside, each of the runtime's two threads may have one that found no room.)
        assert!(most.load(Relaxed) <= cores + 2, "{} at once", most.load(Relaxed));
        assert_eq!(COMPUTING.load(Relaxed), 0);
    }

    /// A step inside a step: each counts what it held, and what goes aside in the inner one frees the outer one's thread too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn steps_inside_each_other_know_what_went_aside() {
        let run = async |before: bool, inside: bool, after: bool| {
            let part = |away: bool| if away { aside(|| sleep(MS * 400)) } else { sleep(MS * 10) };
            let all = longest(async move {
                part(before);
                let ((), inner) = longest(async { part(inside) }).await;
                part(after);
                inner
            });
            tokio::spawn(all).await.unwrap()
        };
        for (before, inside, after, outer_held, inner_held) in [(true, false, false, 0, 0), (false, true, false, 10, 0), (false, false, true, 20, 10), (false, false, false, 30, 10)] {
            let (inner, outer) = run(before, inside, after).await;
            let about = |d: Duration, ms: u32| d >= MS * ms && d < MS * (ms + 350);
            assert!(about(outer, outer_held) && about(inner, inner_held), "{before} {inside} {after}: {outer:?}, {inner:?}");
        }
    }

    /// Whoever hands on what a thread has to do does it here, or a request that only waits would be said to hold it (`held_ms`). Not the
    /// CLI, which serves nobody, nor pg-engine, a process of its own.
    #[test]
    fn nobody_hands_on_a_threads_work_but_here() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (mut walk, mut looked, mut others) = (Vec::new(), 0, Vec::new());
        for c in std::fs::read_dir(crates).unwrap().flatten() {
            if !["steps", "roll-cli", "pg-engine"].iter().any(|n| c.file_name() == **n) {
                walk.push(c.path().join("src"));
            }
        }
        while let Some(dir) = walk.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = e.path();
                if path.is_dir() {
                    walk.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    looked += 1;
                    if std::fs::read_to_string(&path).unwrap().contains(concat!("task::block_in", "_place")) {
                        others.push(path);
                    }
                }
            }
        }
        assert!(looked > 1000 && others.is_empty(), "these call the runtime themselves, instead of steps::aside: {others:?}");
    }

    #[tokio::test]
    async fn where_there_is_one_thread_it_just_runs() {
        assert_eq!(aside(|| 7), 7);
    }
}
