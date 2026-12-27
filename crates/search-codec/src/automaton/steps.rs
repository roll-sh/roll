//! What building several automata may take together.
//!
//! The work limit and a [`Budget`](super::Budget) are for one automaton, and an expression can
//! be made of several: each operand of `&` and `~` is one of its own. A caller that builds
//! [`within`] a number of steps bounds all of them at once. What each goes through and makes is
//! taken from that number and never given back, and once it's used up the next one fails with
//! [`TooComplex`](super::TooComplex). Outside nothing is counted.

use std::cell::Cell;

/// What a state or a transition takes to make.
pub(super) const MADE: usize = 16;
/// What a member of a determinized state's set takes.
pub(super) const MEMBER: usize = 2;
/// How many comparisons of two ranges are one step.
pub(super) const COMPARED: usize = 16;

thread_local! {
    static LEFT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Runs `f`, whose automata (those built on this thread) take at most `steps` together.
pub fn within<T>(steps: u64, f: impl FnOnce() -> T) -> T {
    /// Puts back what was left before, also when `f` panics.
    struct Before(Option<u64>);
    impl Drop for Before {
        fn drop(&mut self) {
            LEFT.set(self.0);
        }
    }
    let _before = Before(LEFT.replace(Some(steps)));
    f()
}

/// Takes `n` steps: false when there are fewer left.
#[must_use]
pub(super) fn take(n: usize) -> bool {
    let Some(left) = LEFT.get() else { return true };
    let after = left.checked_sub(n as u64);
    LEFT.set(Some(after.unwrap_or(0)));
    after.is_some()
}

#[cfg(test)]
mod tests {
    use super::super::dfa::DEFAULT_WORK_LIMIT;
    use super::super::regexp::{self, RegexpError};
    use super::*;

    #[test]
    fn automata_built_together_share_their_steps() {
        let build = || regexp::compile("(logs|metrics)-.*&~(.*-old)", regexp::ALL, false, DEFAULT_WORK_LIMIT);
        let one = within(u64::MAX, || {
            build().unwrap();
            u64::MAX - LEFT.get().unwrap()
        });
        assert!(one > 0);
        within(2 * one, || {
            assert!(build().is_ok() && build().is_ok());
            assert!(matches!(build(), Err(RegexpError::TooComplex(_))));
            // Those of another caller are its own.
            assert!(within(one, build).is_ok());
            assert!(build().is_err());
        });
        assert!(within(one - 1, build).is_err());
        assert!(build().is_ok());
    }
}
