//! CPU time charged to the request that caused it (metering: `search_server::Node`'s per-cluster
//! request CPU, priced by `search_control::pricing`).
//!
//! A request's work runs on several threads: its future is polled on tokio workers (a search's
//! own `block_in_place` stays on the polling thread), a search runs on a blocking thread
//! (`search_es::rest::handle_shared`), and its segment slices run on [`crate::search::pool`]'s
//! workers. Each of those regions runs inside [`charge`] (or [`Charged`] for a future), which
//! reads the thread's CPU clock around it and adds the difference to the request's [`Sink`]; the
//! sink is the thread's current one meanwhile, so work handed to another thread ([`current`],
//! then [`charge`] there) is charged to the same request.
//!
//! Regions nest: an inner region charges its own sink and the outer one is charged only what
//! ran outside it, so no nanosecond is counted twice (a request that calls another cluster in
//! process charges each its own share).
//!
//! The cost is two reads of the thread's CPU clock per region (a poll, a blocking section, a
//! pool job) and no allocation: a sink is an `Arc` the caller made once per cluster instance.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// CPU nanoseconds charged to one account (a cluster instance's requests).
pub type Sink = Arc<AtomicU64>;

thread_local! {
    /// The sink of the region running on this thread.
    static CURRENT: RefCell<Option<Sink>> = const { RefCell::new(None) };
    /// CPU nanoseconds that inner regions of the running one charged themselves.
    static INNER: Cell<u64> = const { Cell::new(0) };
}

/// The calling thread's CPU time.
#[cfg(unix)]
pub fn thread_cpu() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `clock_gettime` only writes the timespec we own.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
        return Duration::ZERO;
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

/// No thread CPU clock: nothing is charged.
#[cfg(not(unix))]
pub fn thread_cpu() -> Duration {
    Duration::ZERO
}

/// The sink of the work running on this thread, to charge work it hands to another thread.
pub fn current() -> Option<Sink> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Restores the outer region's state when a region ends, also by a panic.
struct Region {
    start: u64,
    sink: Sink,
    prev: Option<Sink>,
    outer_inner: u64,
}

impl Drop for Region {
    fn drop(&mut self) {
        let total = nanos(thread_cpu()).saturating_sub(self.start);
        let inner = INNER.with(|i| i.replace(self.outer_inner.saturating_add(total)));
        self.sink.fetch_add(total.saturating_sub(inner), Ordering::Relaxed);
        CURRENT.with(|c| *c.borrow_mut() = self.prev.take());
    }
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// Runs `f`, charging the CPU time it takes on this thread to `sink` (nothing without one), with
/// `sink` as the thread's current sink meanwhile.
pub fn charge<R>(sink: Option<Sink>, f: impl FnOnce() -> R) -> R {
    let Some(sink) = sink else { return f() };
    let prev = CURRENT.with(|c| c.borrow_mut().replace(sink.clone()));
    let outer_inner = INNER.with(|i| i.replace(0));
    let _region = Region { start: nanos(thread_cpu()), sink, prev, outer_inner };
    f()
}

/// A future whose every poll is charged to `sink` ([`charge`]; nothing without one). Work a
/// request hands to a task of its own and doesn't wait for (a by-query run in the background)
/// wraps that task with the request's [`current`] sink.
pub struct Charged<F> {
    sink: Option<Sink>,
    fut: F,
}

impl<F> Charged<F> {
    pub fn new(sink: Option<Sink>, fut: F) -> Charged<F> {
        Charged { sink, fut }
    }
}

impl<F: Future> Future for Charged<F> {
    type Output = F::Output;

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<F::Output> {
        // SAFETY: `fut` is structurally pinned: nothing moves it out of `self`, and `sink` is
        // never pinned.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: as above, `fut` stays where the pinned `self` holds it.
        let fut = unsafe { std::pin::Pin::new_unchecked(&mut this.fut) };
        charge(this.sink.clone(), || fut.poll(cx))
    }
}

/// The nice value of threads that only do background work: merges and buffer conversions.
pub const BACKGROUND_NICE: i32 = 10;

thread_local! {
    /// [`background_priority`] ran on this thread.
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread runs at background priority ([`background_priority`]): it must start no
/// thread that serves requests, since a thread inherits its creator's priority
/// (`search::pool` queues such a thread's jobs instead of starting a worker for them).
pub fn is_background() -> bool {
    BACKGROUND.with(Cell::get)
}

/// Lowers the calling thread's CPU priority to [`BACKGROUND_NICE`] for good, so request threads
/// win the CPU from it when both want it (merges and buffer conversions are about half of a
/// flood's CPU and nobody waits on them). Threads it starts inherit it. Call once at the start
/// of a thread that only does such work, never on a request's thread: an unprivileged thread
/// can raise its own nice but never lower it again. A thread already at that nice or more is
/// left alone; a failure is logged and the thread runs on as it was.
pub fn background_priority() {
    BACKGROUND.with(|b| b.set(true));
    #[cfg(target_os = "linux")]
    {
        // SAFETY: gettid, getpriority and setpriority take no pointers; errno is the calling
        // thread's.
        unsafe {
            let tid = libc::gettid() as libc::id_t;
            *libc::__errno_location() = 0;
            let now = libc::getpriority(libc::PRIO_PROCESS, tid);
            if *libc::__errno_location() == 0 && now >= BACKGROUND_NICE {
                return;
            }
            if libc::setpriority(libc::PRIO_PROCESS, tid, BACKGROUND_NICE) != 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "couldn't lower a background thread's CPU priority");
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn spin(d: Duration) {
        let start = thread_cpu();
        while thread_cpu() - start < d {
            std::hint::black_box(0u64.wrapping_add(1));
        }
    }

    #[test]
    fn nested_regions_charge_each_its_own_share() {
        let (outer, inner) = (Sink::default(), Sink::default());
        charge(Some(outer.clone()), || {
            spin(Duration::from_millis(5));
            charge(Some(inner.clone()), || {
                assert!(Arc::ptr_eq(&current().unwrap(), &inner));
                spin(Duration::from_millis(10));
            });
            assert!(Arc::ptr_eq(&current().unwrap(), &outer));
        });
        assert!(current().is_none());
        let (o, i) = (outer.load(Ordering::Relaxed), inner.load(Ordering::Relaxed));
        assert!((10_000_000..12_000_000).contains(&i), "{i}");
        assert!((5_000_000..7_000_000).contains(&o), "{o}");
    }

    #[test]
    fn work_handed_to_another_thread_is_charged_to_the_same_sink() {
        let sink = Sink::default();
        charge(Some(sink.clone()), || {
            let handed = current();
            std::thread::spawn(move || charge(handed, || spin(Duration::from_millis(5)))).join().unwrap();
        });
        assert!(sink.load(Ordering::Relaxed) >= 5_000_000);
    }

    /// A background thread runs at nice 10 or lower priority, and the threads it starts too; the
    /// caller's thread keeps its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn background_threads_run_at_lower_priority() {
        let nice = || unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t) };
        let mine = nice();
        let (bg, child, flagged) = std::thread::spawn(move || {
            background_priority();
            (nice(), std::thread::spawn(nice).join().unwrap(), is_background())
        })
        .join()
        .unwrap();
        assert!(bg >= BACKGROUND_NICE && bg >= mine, "background nice {bg}");
        assert!(flagged && !is_background(), "only the background thread is flagged");
        assert_eq!(child, bg, "a thread it starts inherits it");
        assert_eq!(nice(), mine, "the caller's thread kept its priority");
    }
}
