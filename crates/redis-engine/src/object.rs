//! How Valkey would hold a string: as an integer (`int`), in one allocation with its object and
//! key while they fit 128 bytes (`embstr`), or in an allocation of its own (`raw`). Entries record
//! what their history decided ([`Entry::obj`](crate::value::Entry)), so OBJECT ENCODING answers
//! what Valkey's does.

use crate::keyspace::{Fields, FieldsMut};
use crate::value::ValueRef;

/// A string kept as SET keeps it: `int` when it reads as one, `embstr` while it fits with its key,
/// otherwise `raw`.
pub const ENC_AUTO: u8 = 0;
/// Never `int` (INCRBYFLOAT's result): `embstr` or `raw` by size.
pub const ENC_STR: u8 = 1;
/// `raw`: changed in place (APPEND, SETRANGE, SETBIT…), created raw (BITOP) or moved next to a
/// key or an expiry it doesn't fit with.
pub const ENC_RAW: u8 = 2;

/// The most an object with its key and value embedded may take (`shouldEmbedStringObject`).
const EMBED_MAX: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrEnc {
    Int,
    Embstr,
    Raw,
}

impl StrEnc {
    pub fn name(self) -> &'static str {
        match self {
            StrEnc::Int => "int",
            StrEnc::Embstr => "embstr",
            StrEnc::Raw => "raw",
        }
    }
}

/// Whether a value reads as a `long` the way `string2l` does (no sign, spaces or leading zeros).
pub fn int_encodable(s: &[u8]) -> bool {
    s.len() <= 20 && crate::util::is_int(s)
}

/// Bytes of a string with its header and terminator (`sdsReqSize`).
fn sds_size(len: usize) -> usize {
    let header = match len {
        0..32 => 1,
        32..253 => 3,
        253..65531 => 5,
        _ => 9,
    };
    header + len + 1
}

/// Whether a value of `val_len` is embedded next to a key of `key_len` and an expiry
/// (`shouldEmbedStringObject`): the object without its value pointer, then each part.
fn embeds(key_len: usize, val_len: usize, expire: bool) -> bool {
    let object = 8 + 1 + sds_size(key_len) + if expire { 8 } else { 0 };
    let value = 3 + val_len + 1;
    object + value <= EMBED_MAX
}

/// The stored encoding of a string under a key of `key_len`.
pub fn str_encoding(obj: u8, key_len: usize, s: &[u8]) -> StrEnc {
    match obj {
        ENC_AUTO if int_encodable(s) => StrEnc::Int,
        ENC_RAW => StrEnc::Raw,
        _ if embeds(key_len, s.len(), false) => StrEnc::Embstr,
        _ => StrEnc::Raw,
    }
}

/// How Valkey would hold a stored value.
pub trait Object: Fields {
    /// The encoding OBJECT ENCODING reports, given the entry's key length.
    fn encoding(&self, key_len: usize) -> &'static str {
        match self.value() {
            ValueRef::Str(s) => str_encoding(self.obj(), key_len, s).name(),
            v => v.encoding(),
        }
    }
}

impl<T: Fields + ?Sized> Object for T {}

/// Keeping the encoding up to date as an entry changes.
pub trait ObjectMut: FieldsMut {
    /// `dbUnshareStringValue`: a string about to change in place becomes raw.
    fn unshare(&mut self) {
        if matches!(self.value(), ValueRef::Str(_)) {
            self.set_obj(ENC_RAW);
        }
    }

    /// `objectSetKeyAndExpire`: the object made with this key and, when it has one, its expiry. A
    /// string that doesn't fit with them becomes raw and stays raw.
    fn settle(&mut self, key_len: usize) {
        if let ValueRef::Str(s) = self.value()
            && self.expire() != 0
            && str_encoding(self.obj(), key_len, s) == StrEnc::Embstr
            && !embeds(key_len, s.len(), true)
        {
            self.set_obj(ENC_RAW);
        }
    }

    /// The object made again for another key (RENAME, COPY): an embedded string that doesn't fit
    /// next to the new key becomes raw. What was raw stays raw.
    fn rekey(&mut self, old_len: usize, new_len: usize) {
        if let ValueRef::Str(s) = self.value()
            && [old_len, new_len].iter().any(|&n| str_encoding(self.obj(), n, s) == StrEnc::Raw)
        {
            self.set_obj(ENC_RAW);
        }
        self.settle(new_len);
    }
}

impl<T: FieldsMut + ?Sized> ObjectMut for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_embed_up_to_128_bytes() {
        // 8 + 1 + (1 + 1 + 1) + (3 + 112 + 1) is 128.
        assert_eq!(str_encoding(ENC_AUTO, 1, &[b'x'; 112]), StrEnc::Embstr);
        assert_eq!(str_encoding(ENC_AUTO, 1, &[b'x'; 113]), StrEnc::Raw);
        assert!(embeds(1, 104, true) && !embeds(1, 105, true));
        assert_eq!(str_encoding(ENC_AUTO, 1, b"12"), StrEnc::Int);
        assert_eq!(str_encoding(ENC_STR, 1, b"12"), StrEnc::Embstr);
        assert_eq!(str_encoding(ENC_RAW, 1, b"12"), StrEnc::Raw);
    }
}
