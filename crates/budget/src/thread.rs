//! What this thread has allocated: for work that is done in one piece on one thread, and whose memory nobody can tell
//! beforehand (what a statement becomes when it is bound and planned).
//!
//! The program's allocator is wrapped in [`Counting`]: one addition to a thread's own number for each call, no atomics and
//! no look at whether anybody asks. The number is a constant to begin with and has no destructor, so that it's there from a
//! thread's first allocation to its last, and nothing in it allocates.

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;

thread_local! {
    static HELD: Cell<i64> = const { Cell::new(0) };
}

/// This thread's number now, to ask [`since`] with later.
#[derive(Clone, Copy)]
pub struct Mark(i64);

#[inline]
pub fn mark() -> Mark {
    Mark(HELD.get())
}

/// Bytes this thread holds of what it allocated since then. What it frees of another's counts against that (it can't tell
/// them apart), but never below nothing; and what another frees of this one's stays counted: a piece of work that hands
/// nothing out and is handed nothing knows what it holds.
#[inline]
pub fn since(then: Mark) -> usize {
    usize::try_from(HELD.get().wrapping_sub(then.0)).unwrap_or(0)
}

/// Whether the program's allocator counts at all.
pub fn counts() -> bool {
    let before = mark();
    let b = std::hint::black_box(Box::new([0u8; 64]));
    let counts = since(before) >= 64;
    drop(b);
    counts
}

pub struct Counting<A>(pub A);

#[inline(always)]
fn add(bytes: usize) {
    HELD.set(HELD.get().wrapping_add(bytes as i64));
}

// SAFETY: every call goes to the allocator inside unchanged. The number is a thread's own, begins as a constant and has no
// destructor: it can be used at any time on any thread, and allocates nothing.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Counting<A> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc(layout) };
        if !p.is_null() {
            add(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc_zeroed(layout) };
        if !p.is_null() {
            add(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        HELD.set(HELD.get().wrapping_sub(layout.size() as i64));
        unsafe { self.0.dealloc(p, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let q = unsafe { self.0.realloc(p, layout, new) };
        // (One that failed left the old block as it was.)
        if !q.is_null() {
            HELD.set(HELD.get().wrapping_add(new as i64 - layout.size() as i64));
        }
        q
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
        let m = mark();
        let mut v: Vec<u8> = Vec::with_capacity(1000);
        assert_eq!(since(m), 1000);
        // One that grows is counted as large as it is, not twice.
        v.reserve_exact(5000);
        assert_eq!(since(m), 5000);
        let zeros = vec![0u8; 300];
        assert_eq!(since(m), 5300);
        drop((v, zeros));
        assert_eq!(since(m), 0);
    }

    #[test]
    fn a_free_on_another_thread_is_that_threads() {
        let theirs = vec![1u8; 10_000];
        let (m, mine) = (mark(), vec![2u8; 700]);
        let (after, mine) = std::thread::spawn(move || {
            let m = mark();
            // It holds less than nothing of its own: nothing.
            drop(theirs);
            let after = since(m);
            // And what it takes then shows only once it is more than what it gave up.
            let own = vec![3u8; 10_500];
            let shown = since(m);
            drop(own);
            ((after, shown), mine)
        }).join().unwrap();
        assert_eq!(after, (0, 500));
        // (The thread's own handle and result are gone again; what was freed there stays counted here.)
        assert!(since(m) >= 700);
        drop(mine);
    }

    /// Until a thread's very end, when its own variables are dropped.
    #[test]
    fn it_is_there_to_the_last() {
        struct Last(Vec<u8>);
        impl Drop for Last {
            fn drop(&mut self) {
                let m = mark();
                self.0 = vec![1; 4000];
                assert_eq!(since(m), 4000 - 10);
            }
        }
        thread_local!(static LAST: std::cell::RefCell<Option<Last>> = const { std::cell::RefCell::new(None) });
        std::thread::spawn(|| LAST.with(|l| *l.borrow_mut() = Some(Last(vec![0; 10])))).join().unwrap();
    }
}
