//! What a statement may take while it is bound and planned.
//!
//! That is done in one piece on one thread, by functions that call each other to any depth, and a text of a line can make
//! work and memory that double with each of its levels. The forms that did are gone (`tests/doubling.rs`), but nobody knows
//! them all. So whatever they do, they are watched: every step deeper into a tree, and every expression that is copied,
//! goes through [`crate::walk::deeper`], and that comes here. Now and then it is asked whether the statement is to end, and
//! what the thread has allocated since it began, by the allocator's own count ([`thread_heap`]).
//!
//! Few of these functions can return an error. One that is to end is left by unwinding, to [`bounded`] and no further.

use crate::bind::Grown;
use crate::exec::work::WorkOptions;
use mysql_types::{Error, Result, Work};
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::time::{Duration, Instant};

/// Of so many steps one asks. (Between two may be so many copies of a list of columns.)
const EVERY: u32 = 64;
/// What is there more than was counted, before it's counted too.
const STEP: usize = 256 << 10;
/// At most so much is left out for constants: some may be gone and nobody said so.
const CONSTANTS: usize = 64 << 20;

thread_local! {
    /// The innermost that is at work on this thread.
    static AT_WORK: Cell<*const Bounds<'static>> = const { Cell::new(std::ptr::null()) };
}

struct Bounds<'a> {
    grown: &'a Grown,
    /// What was counted of the statement when this began.
    counted: usize,
    /// (It is this thread's: so is the whole of it.)
    measure: thread_heap::Measure,
    options: &'a WorkOptions,
    began: Instant,
    /// How long others had the thread meanwhile.
    waited: Cell<Duration>,
    /// Bytes of constants that were computed.
    constants: Cell<isize>,
    work: RefCell<Work>,
    left: Cell<u32>,
}

/// What it is left with.
struct Ended(Error);

/// Runs `f`, and ends it with 1041 when it holds more than a statement may or than its database has room for, with 3024
/// when the statement's time is over or it works at this for longer than any may, and with 1317 when it is killed. What
/// `f` made and still holds is counted in `grown`, less what is counted for it anyway: a plan of the usual size with the
/// text it is made of, and what functions of constants answered, which is the statement's until its last copy is gone
/// (`mysql_types::Work`).
pub fn bounded<T>(grown: &Grown, work: &Work, options: &WorkOptions, f: impl FnOnce() -> T) -> Result<T> {
    let b = Bounds { grown, counted: grown.bytes(), measure: thread_heap::Measure::begin(), options, began: Instant::now(), waited: Cell::default(), constants: Cell::new(0), work: RefCell::new(work.clone()), left: Cell::new(EVERY) };
    struct Around(*const Bounds<'static>);
    impl Drop for Around {
        fn drop(&mut self) {
            AT_WORK.set(self.0);
        }
    }
    let around = Around(AT_WORK.replace((&raw const b).cast()));
    // (What `f` works on is its statement's own, and is dropped with it.)
    let out = catch_unwind(AssertUnwindSafe(f));
    drop(around);
    match out {
        Ok(made) => b.look().map(|()| made),
        Err(why) => match why.downcast::<Ended>() {
            Ok(ended) => Err(ended.0),
            Err(panic) => resume_unwind(panic),
        },
    }
}

/// One step more of whatever is watched on this thread; nothing, if nothing is.
#[inline]
pub fn step() {
    let b = AT_WORK.get();
    if !b.is_null() {
        // SAFETY: it is there until `bounded` returns, on this thread, and that takes it away before.
        unsafe { &*b }.step();
    }
}

/// The same for a step that is long by itself: it asks each time.
#[inline]
pub fn long_step() {
    let b = AT_WORK.get();
    if !b.is_null() {
        // SAFETY: as above.
        let b = unsafe { &*b };
        b.left.set(1);
        b.step();
    }
}

/// A function of constants answered `made` bytes, and its arguments of `gone` bytes aren't there any more.
pub fn constant(made: usize, gone: usize) {
    let b = AT_WORK.get();
    if made + gone > 0 && !b.is_null() {
        // SAFETY: as above.
        let constants = unsafe { &(*b).constants };
        constants.set(constants.get().saturating_add_unsigned(made).saturating_sub_unsigned(gone));
    }
}

impl Bounds<'_> {
    #[inline]
    fn step(&self) {
        let left = self.left.get() - 1;
        self.left.set(left);
        if left == 0 {
            self.ask();
        }
    }

    #[cold]
    fn ask(&self) {
        self.left.set(EVERY);
        if std::thread::panicking() {
            return;
        }
        if let Err(e) = self.look() {
            // (No panic: nothing is wrong, and nobody is told.)
            resume_unwind(Box::new(Ended(e)));
        }
    }

    fn look(&self) -> Result<()> {
        if let Ok(mut work) = self.work.try_borrow_mut() {
            let asked = Instant::now();
            work.ask()?;
            self.waited.set(self.waited.get() + asked.elapsed());
        }
        let most = self.options.binding;
        if self.began.elapsed().saturating_sub(self.waited.get()) > most {
            return Err(Error::new(3024, format!("Query execution was interrupted: a statement may be bound and planned for {} seconds", most.as_secs_f32())));
        }
        let holds = self.measure.held();
        let most = self.options.statement_most;
        if holds > most {
            return Err(Error::new(1041, format!("Out of memory; the statement needs more than the {} MB one may have", most >> 20)));
        }
        let more = holds.saturating_sub(self.grown.is_planned() + (self.constants.get().max(0) as usize).min(CONSTANTS));
        // Some of it was counted where it was made: a view's columns.
        let counted = self.grown.bytes().saturating_sub(self.counted);
        if more > counted + STEP { self.grown.add(more - counted) } else { Ok(()) }
    }
}

/// For tests, in a debug build: what doubled is to double again.
#[cfg(debug_assertions)]
pub static DOUBLES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn doubles() -> bool {
    #[cfg(debug_assertions)]
    return DOUBLES.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(debug_assertions))]
    false
}
