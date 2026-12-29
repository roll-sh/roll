//! The bytes of a value, which know how much memory they keep.

use bytes::Bytes;
use std::fmt;
use std::ops::{Deref, RangeBounds};

/// The bytes of a text or a binary value. They may be a part of something larger, which stays for as long as they do: of the
/// row or the block they were read from, of a statement's text, of another value. [`Text::holds`] says how large that is.
///
/// **It isn't made of [`Bytes`] by itself**, which don't say what they are a part of: whoever has only those says it
/// ([`Text::whole`], [`Text::part_of`]) or copies them. So whoever keeps a value for longer than its row can decide
/// ([`Text::keep`]), and what is counted is what is there.
#[derive(Clone, Default)]
#[repr(C)]
pub struct Text {
    bytes: Bytes,
    /// How many bytes they are a part of. 0: of nothing else.
    of: u32,
    /// Always false. A [`crate::Value`] says in the other values this byte could have which kind it is, and so is no larger
    /// than this: it's behind what the other kinds need.
    _kind: bool,
}

/// Whoever keeps a part of more than so many times itself copies it.
const TIMES: usize = 4;

/// What the store reads at once: a row that isn't larger is a part of that, and so are the keys beside it.
pub const BLOCK: usize = 32 << 10;

impl Text {
    /// All there is of their buffer, or all that anybody still has.
    pub fn whole(bytes: Bytes) -> Text {
        Text { bytes, of: 0, _kind: false }
    }

    /// A part of a buffer of `size` bytes.
    pub fn part_of(size: usize, bytes: Bytes) -> Text {
        // (Nothing keeps nothing.)
        let of = if bytes.is_empty() || size <= bytes.len() { 0 } else { size.try_into().unwrap_or(u32::MAX) };
        Text { bytes, of, _kind: false }
    }

    /// A key, or a part of a row of `size` bytes, as they came from the store.
    pub fn read(size: usize, bytes: Bytes) -> Text {
        Text::part_of(size.max(BLOCK), bytes)
    }

    pub fn copied(bytes: &[u8]) -> Text {
        Text::whole(Bytes::copy_from_slice(bytes))
    }

    /// A part of this, which keeps what this keeps.
    pub fn part(&self, range: impl RangeBounds<usize>) -> Text {
        Text::part_of(self.holds(), self.bytes.slice(range))
    }

    /// How much memory is there for as long as this is, at most.
    pub fn holds(&self) -> usize {
        if self.of == 0 { self.bytes.len() } else { self.of as usize }
    }

    /// Before it is kept for longer than what it was read with: a small part of something large is copied.
    pub fn keep(&mut self) {
        if self.holds() > TIMES * self.bytes.len() {
            *self = Text::copied(&self.bytes);
        }
    }
}

impl Deref for Text {
    type Target = Bytes;

    fn deref(&self) -> &Bytes {
        &self.bytes
    }
}

impl AsRef<[u8]> for Text {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Where only the bytes count from here on. (There is no way back.)
impl From<Text> for Bytes {
    fn from(t: Text) -> Bytes {
        t.bytes
    }
}

impl From<Vec<u8>> for Text {
    fn from(b: Vec<u8>) -> Text {
        Text::whole(b.into())
    }
}

impl From<String> for Text {
    fn from(s: String) -> Text {
        Text::whole(s.into())
    }
}

impl From<&'static [u8]> for Text {
    fn from(b: &'static [u8]) -> Text {
        Text::whole(Bytes::from_static(b))
    }
}

impl From<&'static str> for Text {
    fn from(s: &'static str) -> Text {
        s.as_bytes().into()
    }
}

impl PartialEq for Text {
    fn eq(&self, o: &Text) -> bool {
        self.bytes == o.bytes
    }
}

impl Eq for Text {}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.bytes.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_knows_what_it_keeps() {
        let whole: Text = vec![7; 1 << 20].into();
        assert_eq!(whole.holds(), 1 << 20);
        let half = whole.part(..600_000);
        assert_eq!((half.len(), half.holds()), (600_000, 1 << 20));
        // However often it is cut: each keeps all of the first.
        let mut part = half.clone();
        while part.len() > 10 {
            part = part.part(..part.len() / 2 + 1);
            assert_eq!(part.holds(), 1 << 20);
            part = part.part(1..);
        }
        let at = part.as_ptr();
        part.keep();
        assert!(part.as_ptr() != at && part.holds() == part.len());
        // One of a quarter or more stays as it is, and counts for all.
        let mut half = half;
        let at = half.as_ptr();
        half.keep();
        assert_eq!((half.as_ptr(), half.holds()), (at, 1 << 20));
        assert_eq!((whole.part(5..5).holds(), whole.part(..).holds()), (0, 1 << 20));
        assert_eq!(Text::read(3, Bytes::from_static(b"abc")).holds(), BLOCK);
    }
}
