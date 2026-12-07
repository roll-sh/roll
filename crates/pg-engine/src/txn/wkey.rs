//! The keys of a transaction's write buffer (`TxnState::writes`): byte strings held in
//! reverse order. A `BTreeMap` searches a node's keys from its first: a key past every one
//! held, as a statement writing rows in key order writes and looks for its own writes, was
//! compared with every key of every node on the way down (about forty memcmp calls); held in
//! reverse it is the smallest, ending each node's search at its first key. A range of the
//! buffer is bounded by `wk_range` / `wk_bounds` and yields its keys last first: where the
//! order matters, it is reversed again (`.rev()`).

use std::borrow::Borrow;
use std::cmp::Ordering;

/// A key held by the buffer.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) struct WKey(pub(crate) Vec<u8>);

/// A key looked up or bounding a range, borrowed (`WK::of`).
#[repr(transparent)]
#[derive(PartialEq, Eq, Hash, Debug)]
pub(crate) struct WK([u8]);

impl WK {
    pub(crate) fn of(b: &[u8]) -> &WK {
        // SAFETY: `WK` is a transparent wrapper of `[u8]`.
        unsafe { &*(b as *const [u8] as *const WK) }
    }
}

impl Ord for WK {
    /// `[u8]`'s order reversed.
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        other.0.cmp(&self.0)
    }
}

impl PartialOrd for WK {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WKey {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        WK::of(&self.0).cmp(WK::of(&other.0))
    }
}

impl PartialOrd for WKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Borrow<WK> for WKey {
    #[inline]
    fn borrow(&self) -> &WK {
        WK::of(&self.0)
    }
}

impl std::ops::Deref for WKey {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys of every length to 40 bytes, alike but in one byte (each place) or a prefix of
    /// one another, order as `[u8]` orders them, reversed.
    #[test]
    fn wkeys_order_as_bytes() {
        let mut keys: Vec<Vec<u8>> = Vec::new();
        for len in 0..=40usize {
            let base: Vec<u8> = (0..len).map(|i| (i * 37 % 251) as u8).collect();
            keys.push(base.clone());
            for at in 0..len {
                for d in [0u8, 0x80, 0xff] {
                    let mut k = base.clone();
                    k[at] = d;
                    keys.push(k);
                }
            }
        }
        for a in &keys {
            for b in &keys {
                assert_eq!(WK::of(a).cmp(WK::of(b)), b.cmp(a), "{a:?} {b:?}");
                assert_eq!(WKey(a.clone()).cmp(&WKey(b.clone())), b.cmp(a));
            }
        }
    }
}
