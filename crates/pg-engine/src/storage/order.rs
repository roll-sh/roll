//! An MVCC version sorts by the entire user key, then by the inverted
//! timestamp. The concatenation has this order for equal-length keys,
//! but a timestamp must never be compared to a longer user's next byte.

use super::sst::user_key;
use smallvec::SmallVec;
use std::cmp::Ordering;

#[inline]
pub(super) fn cmp(a: &[u8], b: &[u8]) -> Ordering {
    if a.len() == b.len() {
        a.cmp(b)
    } else {
        // For full versions of unequal length the user parts cannot
        // tie. The codec also accepts suffixes shorter than 8 bytes.
        user_key(a).cmp(user_key(b)).then_with(|| a.cmp(b))
    }
}

/// A range bound before even the newest version of this key.
pub(super) fn first(k: &[u8]) -> Vec<u8> {
    super::mvcc_key(k, u64::MAX)
}

/// A temporary search bound. Ordinary probes fit on the stack.
#[inline]
pub(super) fn probe(k: &[u8]) -> SmallVec<[u8; 64]> {
    let mut key = SmallVec::with_capacity(k.len() + 8);
    key.extend_from_slice(k);
    key.extend_from_slice(&[0; 8]);
    key
}

/// Reuse a cursor's bound. Empty limits stay unbounded.
pub(super) fn set_limit(out: &mut Vec<u8>, k: &[u8]) {
    out.clear();
    if !k.is_empty() {
        out.reserve(k.len() + 8);
        out.extend_from_slice(k);
        out.extend_from_slice(&[0; 8]);
    }
}

/// The first possible version after every version of this user key.
pub(super) fn past(k: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(k.len() + 9);
    v.extend_from_slice(k);
    v.extend_from_slice(&[0; 9]);
    v
}

#[derive(Eq, PartialEq)]
pub(super) struct MemKey(pub(super) SmallVec<[u8; 40]>);

#[repr(transparent)]
#[derive(Eq, PartialEq)]
pub(super) struct Version([u8]);

impl Version {
    #[inline]
    pub(super) fn of(k: &[u8]) -> &Self {
        // SAFETY: transparent wrapper of the same slice. Like txn::wkey::WK,
        // gives borrowed skip-list probes the order of the stored keys.
        unsafe { &*(k as *const [u8] as *const Self) }
    }
}

impl Ord for Version {
    #[inline]
    fn cmp(&self, rhs: &Self) -> Ordering {
        cmp(&self.0, &rhs.0)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl Ord for MemKey {
    #[inline]
    fn cmp(&self, rhs: &Self) -> Ordering {
        cmp(&self.0, &rhs.0)
    }
}

impl PartialOrd for MemKey {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl std::borrow::Borrow<Version> for MemKey {
    fn borrow(&self) -> &Version {
        Version::of(self)
    }
}

impl std::ops::Deref for MemKey {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

pub(super) fn limit(k: &[u8]) -> Vec<u8> {
    if k.is_empty() { Vec::new() } else { first(k) }
}
