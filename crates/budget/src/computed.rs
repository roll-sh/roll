//! How much a thread computed, which is less than what passed meanwhile where the processors are short: others were on them, or nobody
//! was, as a container's limit was used up. Who is charged by the clock on the wall pays for that too, and where it's tight a command of
//! one millisecond counts as thirty.

use std::cell::Cell;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Less than this is taken from the clock on the wall: the processor's takes longer to read. And it isn't read more often than that.
pub(crate) const EXACT: Duration = Duration::from_millis(1);

thread_local! {
    /// What this thread's clock said last, and when.
    static READ: Cell<Option<(Instant, Duration)>> = const { Cell::new(None) };
}

/// The processor's time of this thread.
pub(crate) fn thread_clock() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Whether it says so little as [`EXACT`]. A sandbox's kernel may count in steps of ten milliseconds (gVisor does): the clock on the wall is nearer then.
static IS_FINE: LazyLock<bool> = LazyLock::new(|| {
    let (first, began) = (thread_clock(), Instant::now());
    let mut next = first;
    while next == first && began.elapsed() < EXACT {
        next = thread_clock();
    }
    next != first && next - first < EXACT
});

/// Something that computes from now on, on this thread.
#[derive(Clone, Copy, Debug)]
pub struct Computes {
    since: Instant,
    /// This thread's clock then, or a little before. And which thread it is.
    clock: Duration,
    thread: usize,
}

impl Computes {
    pub fn begins() -> Computes {
        Computes::since(Instant::now())
    }

    /// For whoever has just looked at the clock.
    pub fn since(since: Instant) -> Computes {
        READ.with(|read| {
            let clock = match read.get() {
                _ if !*IS_FINE => Duration::ZERO,
                // (So what it did in that one millisecond may be counted once more. But never more than what passed.)
                Some((at, clock)) if since.saturating_duration_since(at) < EXACT => clock,
                _ => {
                    let clock = thread_clock();
                    read.set(Some((since, clock)));
                    clock
                }
            };
            Computes { since, clock, thread: std::ptr::from_ref(read).addr() }
        })
    }

    pub fn began(&self) -> Instant {
        self.since
    }

    /// How much until now.
    pub fn so_far(&self) -> Duration {
        self.until(Instant::now())
    }

    /// Whether it's as much as that. (Most ask long before, and then no clock but the one on the wall is read.)
    pub fn had(&self, much: Duration) -> bool {
        self.since.elapsed() >= much && self.so_far() >= much
    }

    /// The same for whoever has just looked at the clock. On another thread than it began on, all that passed.
    pub fn until(&self, now: Instant) -> Duration {
        let passed = now.saturating_duration_since(self.since);
        if passed < EXACT || !*IS_FINE || READ.with(|read| std::ptr::from_ref(read).addr()) != self.thread {
            return passed;
        }
        let clock = thread_clock();
        READ.set(Some((now, clock)));
        passed.min(clock.saturating_sub(self.clock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn compute(much: Duration) {
        let began = thread_clock();
        while thread_clock() - began < much {
            std::hint::spin_loop();
        }
    }

    #[test]
    fn what_passes_while_nothing_is_computed_isnt_counted() {
        if !*IS_FINE {
            eprintln!("skipped: this kernel's thread clock has steps too long for it");
            return;
        }
        let c = Computes::begins();
        compute(MS * 10);
        std::thread::sleep(MS * 60);
        let had = c.so_far();
        assert!(had >= MS * 10 && had < MS * 40, "{had:?}");
        assert!(c.had(MS * 10) && !c.had(MS * 40));
        // The next one begins anew, also if the clock was read a moment ago.
        let c = Computes::begins();
        std::thread::sleep(MS * 30);
        assert!(c.so_far() < MS * 10);
        // (Of another thread nothing can be said but what passed.)
        let all = std::thread::spawn(move || c.so_far()).join().unwrap();
        assert!(all >= MS * 30, "{all:?}");
    }
}
