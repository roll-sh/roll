//! What building several automata may take together.
//!
//! The work limit and a [`Budget`](super::Budget) are for one automaton, and an expression can
//! be made of several: each operand of `&` and `~` is one of its own. A caller that builds
//! [`within`] a number of steps bounds all of them at once. What each goes through and makes is
//! taken from that number and never given back, and once it's used up the next one fails with
//! [`TooComplex`](super::TooComplex). Outside nothing is counted.

use std::cell::Cell;

/// What the patterns of one request may take, a few seconds at most: those of a search's
/// aggregations or of an ES|QL query together, and each regexp query.
pub const REQUEST: u64 = 200_000_000;

/// What a state or a transition takes to make.
pub(super) const MADE: usize = 16;
/// What a member of a determinized state's set takes.
pub(super) const MEMBER: usize = 2;
/// What a state takes to become one over bytes, and each node its characters' bytes make there.
pub(super) const STATE: usize = 9 * MADE;
pub(super) const NODE: usize = 3 * MADE;

thread_local! {
    static LEFT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Runs `f`, whose automata (those built on this thread) take at most `steps` together, and
/// leaves in it what they didn't take.
pub fn within<T>(steps: &mut u64, f: impl FnOnce() -> T) -> T {
    /// Puts back what was left before, also when `f` panics.
    struct Before<'a>(Option<u64>, &'a mut u64);
    impl Drop for Before<'_> {
        fn drop(&mut self) {
            *self.1 = LEFT.replace(self.0).unwrap_or(0);
        }
    }
    let _before = Before(LEFT.replace(Some(*steps)), steps);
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
        let mut left = u64::MAX;
        within(&mut left, build).unwrap();
        let one = u64::MAX - left;
        assert!(one > 0);
        within(&mut (2 * one), || {
            assert!(build().is_ok() && build().is_ok());
            assert!(matches!(build(), Err(RegexpError::TooComplex(_))));
            // Those of another caller are its own.
            assert!(within(&mut { one }, build).is_ok());
            assert!(build().is_err());
        });
        // What one caller leaves is there for the next.
        let mut left = 2 * one;
        assert!(within(&mut left, build).is_ok());
        assert_eq!(left, one);
        assert!(within(&mut left, build).is_ok());
        assert!(within(&mut left, build).is_err());
        assert!(within(&mut (one - 1), build).is_err());
        assert!(build().is_ok());
    }

    #[test]
    fn characters_of_several_bytes_take_more_steps() {
        let steps = |pattern: &str| {
            let mut left = u64::MAX;
            within(&mut left, || regexp::compile(pattern, regexp::ALL, false, DEFAULT_WORK_LIMIT)).unwrap();
            u64::MAX - left
        };
        assert!(steps("[a-z]{3}") < steps("[à-ÿ]{3}"));
        assert!(steps("[à-ÿ]{3}") < steps(".{3}"));
    }
}
