//! What this thread has allocated: for work in one piece on one thread, whose memory nobody can tell beforehand.
//!
//! The program's allocator is wrapped in [`Counting`]: one addition to a thread's own number for each call, no atomics and
//! no look at whether anybody asks. The number is a constant to begin with and has no destructor, so that it's there from a
//! thread's first allocation to its last, and nothing in it allocates.
//!
//! Two use it. A script of roll search keeps its account in it (`search_painless::guard`): it sets the number to what the
//! script may still take, and puts it back afterwards. Everybody else only looks how much it moved ([`Measure`]). One after
//! the other on a thread, neither notices the other.
//!
//! One within the other they don't mix, so a measure must not span a script's execution, nor begin in one:
//! - An execution puts the number back as it was, though its instance may keep something: that is told to the script's host
//!   and to nobody else, and a measure around it would answer too little. (Only a `MemoryScope` that is just dropped leaves
//!   what it still holds in the number.)
//! - In the middle of a script the number is set anew now and then. A measure that begins there fails an assertion in debug
//!   builds.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::marker::PhantomData;

/// What [`ROOM`] is while nobody has set it: far from 0 either way.
pub const IDLE_ROOM: i64 = i64::MAX / 4;

thread_local! {
    /// [`Counting`] subtracts every allocation on this thread and adds every free back. Only `search_painless::guard` may set
    /// it, which puts it back, and [`aside`], which does the same; everybody else uses [`Measure`].
    pub static ROOM: Cell<i64> = const { Cell::new(IDLE_ROOM) };
}

#[cfg(debug_assertions)]
thread_local!(static KEPT: Cell<bool> = const { Cell::new(false) });

/// Says that a script keeps its account in [`ROOM`] from now on, or no more: its own business in between. (For the
/// assertion in [`Measure::begin`]; a release build notes nothing.)
#[inline(always)]
pub fn kept(_by_a_script: bool) {
    #[cfg(debug_assertions)]
    KEPT.set(_by_a_script);
}

/// What this thread holds of what it allocated since this began: for a piece of work that hands nothing out and is handed
/// nothing, and runs no script of roll search. What another thread frees of it stays counted.
///
/// It is this thread's, and can't be taken along to another one by an `.await`:
///
/// ```compile_fail,E0277
/// fn may_go_elsewhere<T: Send>(_: T) {}
/// may_go_elsewhere(thread_heap::Measure::begin());
/// ```
pub struct Measure {
    from: Cell<i64>,
    _thread: PhantomData<*const ()>,
}

impl Measure {
    #[inline]
    pub fn begin() -> Measure {
        #[cfg(debug_assertions)]
        assert!(!KEPT.get(), "a script keeps its account in this thread's number");
        Measure { from: Cell::new(ROOM.get()), _thread: PhantomData }
    }

    /// Bytes. When more was freed than allocated, something from before or from elsewhere was: that is no credit for what
    /// comes, and it begins anew from here.
    #[inline]
    pub fn held(&self) -> usize {
        let now = ROOM.get();
        usize::try_from(self.from.get().wrapping_sub(now)).unwrap_or_else(|_| {
            self.from.set(now);
            0
        })
    }
}

/// Runs `f` for somebody else: what it allocates and frees isn't this thread's to whoever measures around it. (Something
/// that others allocated is dropped, say, where a measure may be at work.)
pub fn aside<T>(f: impl FnOnce() -> T) -> T {
    /// (Also when `f` unwinds.)
    struct Back(i64);
    impl Drop for Back {
        fn drop(&mut self) {
            ROOM.set(self.0);
        }
    }
    let _back = Back(ROOM.get());
    f()
}

/// Whether the program's allocator counts at all.
pub fn counts() -> bool {
    let measure = Measure::begin();
    let b = std::hint::black_box(Box::new([0u8; 64]));
    let counts = measure.held() >= 64;
    drop(b);
    counts
}

/// A global allocator that counts.
pub struct Counting<A>(pub A);

#[inline(always)]
fn take(bytes: usize) {
    ROOM.set(ROOM.get().wrapping_sub(bytes as i64));
}

#[inline(always)]
fn give(bytes: usize) {
    ROOM.set(ROOM.get().wrapping_add(bytes as i64));
}

// SAFETY: every call is forwarded to the wrapped allocator unchanged; the counter is a
// thread-local cell with a constant initializer and no destructor, which is usable at any time
// on any thread and never allocates.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Counting<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc(layout) };
        if !p.is_null() {
            take(layout.size());
        }
        p
    }
    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc_zeroed(layout) };
        if !p.is_null() {
            take(layout.size());
        }
        p
    }
    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        give(layout.size());
        unsafe { self.0.dealloc(ptr, layout) }
    }
    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { self.0.realloc(ptr, layout, new_size) };
        // a failed realloc leaves the old block as it was
        if !p.is_null() {
            take(new_size.wrapping_sub(layout.size()));
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[global_allocator]
    static ALLOCATOR: Counting<std::alloc::System> = Counting(std::alloc::System);

    #[test]
    fn it_is_what_the_thread_holds() {
        assert!(counts());
        let m = Measure::begin();
        let mut v: Vec<u8> = Vec::with_capacity(1000);
        assert_eq!(m.held(), 1000);
        // One that grows is counted as large as it is, not twice.
        v.reserve_exact(5000);
        assert_eq!(m.held(), 5000);
        // One in another counts its own, and leaves the outer one right.
        let inner = Measure::begin();
        let zeros = vec![0u8; 300];
        assert_eq!((m.held(), inner.held()), (5300, 300));
        drop((v, zeros));
        assert_eq!(m.held(), 0);
    }

    #[test]
    fn what_is_freed_of_anothers_is_no_credit() {
        let theirs = vec![1u8; 10_000];
        let (m, mine) = (Measure::begin(), vec![2u8; 700]);
        let (seen, mine) = std::thread::spawn(move || {
            let m = Measure::begin();
            drop(theirs);
            let after = m.held();
            // The next bytes count from the first on, though much more was freed.
            let own = vec![3u8; 500];
            let seen = (after, m.held());
            drop(own);
            (seen, mine)
        }).join().unwrap();
        assert_eq!(seen, (0, 500));
        // What the other thread was handed is still this one's.
        assert!(m.held() >= 700);
        drop(mine);
    }

    #[test]
    fn what_is_done_aside_isnt_counted() {
        let theirs = std::thread::spawn(|| vec![1u8; 10_000]).join().unwrap();
        let (m, mine) = (Measure::begin(), vec![2u8; 700]);
        let theirs = aside(move || (drop(theirs), vec![3u8; 50]).1);
        assert_eq!(m.held(), 700);
        let kept = Cell::new(None);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| aside(|| {
            kept.set(Some(vec![4u8; 9000]));
            std::panic::resume_unwind(Box::new(()));
        })));
        // (What the unwinding itself took is little, and is given back.)
        assert!((700..1200).contains(&m.held()), "{}", m.held());
        drop((mine, theirs, kept));
    }

    /// Until a thread's very end, when its own variables are dropped.
    #[test]
    fn it_is_there_to_the_last() {
        struct Last(Vec<u8>);
        impl Drop for Last {
            fn drop(&mut self) {
                let m = Measure::begin();
                self.0 = vec![1; 4000];
                assert_eq!(m.held(), 4000 - 10);
            }
        }
        thread_local!(static LAST: std::cell::RefCell<Option<Last>> = const { std::cell::RefCell::new(None) });
        std::thread::spawn(|| LAST.with(|l| *l.borrow_mut() = Some(Last(vec![0; 10])))).join().unwrap();
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic = "a script keeps its account"]
    fn not_in_the_middle_of_a_script() {
        kept(true);
        Measure::begin();
    }
}
