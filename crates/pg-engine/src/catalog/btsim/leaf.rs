//! A leaf page's items, packed in one buffer (`BPage::items`). A model holds one item per
//! index entry, so each takes its bytes and nothing else: a flags byte (LP_DEAD), its heap
//! TIDs' count (u16) and TIDs (6 bytes each), then its key's encoding, which gives its own
//! length; and the item's place in the buffer (a u32, in index order). An item rewritten
//! or removed leaves its old bytes behind until they outweigh the live ones.
//! The model encoding can exceed 64 KiB on a legal page with many NULL attributes.
//! Readers get `ItemRef`s; the passes that rework a page (deduplication, deletion, splits)
//! take the items out as owned `Item`s and put them back (`take`, `put`).
//! A page whose items each have one TID, no LP_DEAD mark and a key of one length (a unique
//! index's, most of a primary key's pages) is kept plain: each item its TID and key, back to
//! back, no flags, count or place (`Leaf::stride`). Appending more such items preserves it.

use crate::catalog::modelmem::MVec;
use super::{Item, KeyBytes, Tid, maxalign};

/// A packed item, borrowed.
#[derive(Clone, Copy)]
pub(super) struct ItemRef<'a> {
    pub key: &'a KeyBytes,
    pub tids: Tids<'a>,
    pub dead: bool,
}

impl ItemRef<'_> {
    /// The tuple's size (`Item::size`).
    pub fn size(&self) -> usize {
        if self.tids.len() > 1 {
            maxalign(self.key.size() + 6 * self.tids.len())
        } else {
            self.key.size()
        }
    }

    pub fn to_item(self) -> Item {
        let mut it = Item::posting(self.key.to_key(), self.tids.to_vec());
        it.dead = self.dead;
        it
    }
}

/// An item's heap TIDs, packed (ascending).
#[derive(Clone, Copy)]
pub(super) struct Tids<'a>(&'a [u8]);

impl<'a> Tids<'a> {
    pub fn len(&self) -> usize {
        self.0.len() / 6
    }

    pub fn get(&self, i: usize) -> Tid {
        let b = &self.0[6 * i..6 * i + 6];
        (u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u16::from_le_bytes([b[4], b[5]]))
    }

    pub fn first(&self) -> Tid {
        self.get(0)
    }

    pub fn last(&self) -> Tid {
        self.get(self.len() - 1)
    }

    pub fn iter(self) -> impl Iterator<Item = Tid> + 'a {
        self.0.as_chunks::<6>().0.iter().map(|b| (u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u16::from_le_bytes([b[4], b[5]])))
    }

    pub fn to_vec(self) -> Vec<Tid> {
        self.iter().collect()
    }

    /// Packed, 6 bytes a TID (`Leaf::push_packed` takes them so).
    pub fn bytes(&self) -> &'a [u8] {
        self.0
    }
}

const HEAD: usize = 3;

#[derive(Clone, Debug, Default)]
pub(super) struct Leaf {
    buf: MVec<u8>,
    at: MVec<u32>,
    /// On a small packed page receiving out-of-order inserts, the top half of each
    /// offset holds two bytes of the first attribute following this prefix.
    prefix: Option<[u8; 7]>,
    /// Bytes of `buf` no item holds.
    garbage: usize,
    /// Items not LP_DEAD: a page of none is passed whole by a scan's marking
    /// (`Btree::kill`), without stepping over its items.
    live: u32,
    /// A plain page's bytes per item (6 of TID, then the key), `at` and `garbage` unused;
    /// 0 for a page laid out item by item.
    stride: u32,
}

impl Leaf {
    pub fn len(&self) -> usize {
        match self.stride {
            0 => self.at.len(),
            n => self.buf.len() / n as usize,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Plain if it can be (`stride`).
    pub(super) fn plain(&mut self) {
        if self.stride != 0 || self.at.is_empty() || self.live as usize != self.at.len() {
            return;
        }
        let first = self.get(0);
        let n = 6 + first.key.as_bytes().len();
        if n > u16::MAX as usize || self.iter().any(|it| it.tids.len() != 1 || 6 + it.key.as_bytes().len() != n) {
            return;
        }
        let mut buf = MVec::with_capacity(n * self.len());
        for it in self.iter() {
            buf.extend_from_slice(it.tids.0);
            buf.extend_from_slice(it.key.as_bytes());
        }
        *self = Leaf { buf, live: self.live, stride: n as u32, ..Leaf::default() };
    }

    /// A plain leaf is already a portable little-endian array of TIDs and keys.
    pub(super) fn image(&self) -> Option<(u32, &[u8])> {
        (self.stride != 0).then_some((self.stride, &self.buf))
    }

    pub(super) fn from_image(stride: usize, bytes: &[u8]) -> Option<Self> {
        if !(8..=u16::MAX as usize).contains(&stride) || !bytes.len().is_multiple_of(stride) {
            return None;
        }
        for item in bytes.chunks_exact(stride) {
            let off = u16::from_le_bytes([item[4], item[5]]);
            if off == 0 || off as usize > crate::catalog::heapsim::MAX_HEAP_TUPLES || !super::Key::well_formed(&item[6..]) {
                return None;
            }
        }
        Some(Self {
            stride: stride as u32,
            live: u32::try_from(bytes.len() / stride).ok()?,
            buf: bytes.into(),
            ..Self::default()
        })
    }

    /// A split can copy a plain page's items as one span.
    pub(super) fn plain_range(&self, range: std::ops::Range<usize>) -> Option<Leaf> {
        let n = self.stride as usize;
        if n == 0 {
            return None;
        }
        Some(Leaf {
            buf: self.buf[range.start * n..range.end * n].into(),
            live: range.len() as u32,
            stride: self.stride,
            ..Leaf::default()
        })
    }

    /// Laid out item by item again, for a change.
    pub(super) fn unplain(&mut self) {
        let n = self.stride as usize;
        if n == 0 {
            return;
        }
        let old = std::mem::take(&mut self.buf);
        self.stride = 0;
        self.buf = MVec::with_capacity(old.len() + old.len() / n * HEAD + 64);
        self.at = MVec::with_capacity(old.len() / n);
        for item in old.chunks_exact(n) {
            self.at.push(self.buf.len() as u32);
            self.buf.push(0);
            self.buf.extend_from_slice(&1u16.to_le_bytes());
            self.buf.extend_from_slice(item);
        }
    }

    /// Items not LP_DEAD.
    pub fn live(&self) -> usize {
        self.live as usize
    }

    fn offset(&self, i: usize) -> usize {
        let slot = self.at[i];
        if self.prefix.is_some() { slot as u16 as usize } else { slot as usize }
    }

    /// Monotone in the first attribute. Values outside the prefix saturate at
    /// the ends. Even there a tie always compares the full key and TID.
    fn abbrev(prefix: &[u8; 7], key: &[u8]) -> u32 {
        use std::cmp::Ordering::*;
        match key[..key.len().min(prefix.len())].cmp(prefix) {
            Less => 0,
            Greater => 0xffff0000,
            Equal => {
                let hi = key.get(7).copied().unwrap_or(0);
                let lo = key.get(8).copied().unwrap_or(0);
                u32::from_be_bytes([hi, lo, 0, 0])
            }
        }
    }

    fn slot(&mut self, offset: usize, k: &[u8]) -> u32 {
        if let Some(prefix) = self.prefix {
            if self.buf.len() <= u16::MAX as usize {
                return Self::abbrev(&prefix, KeyBytes::of(k).key_bytes(1)) | offset as u32;
            }
            // Even a legal page can need the whole u32 for its offsets.
            for a in &mut self.at {
                *a &= 0xffff;
            }
            self.prefix = None;
        }
        offset as u32
    }

    fn span(&self, i: usize) -> (usize, usize) {
        let a = self.offset(i);
        let n = u16::from_le_bytes([self.buf[a + 1], self.buf[a + 2]]) as usize;
        let k = a + HEAD + 6 * n;
        (a, k + KeyBytes::len_of(&self.buf[k..]))
    }

    pub fn get(&self, i: usize) -> ItemRef<'_> {
        if self.stride != 0 {
            let b = &self.buf[i * self.stride as usize..(i + 1) * self.stride as usize];
            return ItemRef { key: KeyBytes::of(&b[6..]), tids: Tids(&b[..6]), dead: false };
        }
        self.packed(self.offset(i))
    }

    fn packed(&self, a: usize) -> ItemRef<'_> {
        let b = &self.buf[a..];
        let n = u16::from_le_bytes([b[1], b[2]]) as usize;
        let k = &b[HEAD + 6 * n..];
        ItemRef {
            key: KeyBytes::of(&k[..KeyBytes::len_of(k)]),
            tids: Tids(&b[HEAD..HEAD + 6 * n]),
            dead: b[0] & 1 != 0,
        }
    }

    /// Item `i`'s key attributes' encodings (`KeyBytes::key_bytes`), without the rest of
    /// `get`'s decoding: a binary search or a scan's walk compares only these.
    pub fn key_bytes(&self, i: usize, nkey: usize) -> &[u8] {
        if self.stride != 0 {
            let b = &self.buf[i * self.stride as usize + 6..(i + 1) * self.stride as usize];
            return KeyBytes::of(b).key_bytes(nkey);
        }
        let a = self.offset(i);
        let n = u16::from_le_bytes([self.buf[a + 1], self.buf[a + 2]]) as usize;
        // (The encoding's header gives where its key attributes end: its length isn't needed.)
        KeyBytes::of(&self.buf[a + HEAD + 6 * n..]).key_bytes(nkey)
    }

    /// Whether item `i` is LP_DEAD.
    pub fn is_dead(&self, i: usize) -> bool {
        self.stride == 0 && self.buf[self.offset(i)] & 1 != 0
    }

    /// Item `i`'s heap TIDs.
    pub fn tids(&self, i: usize) -> Tids<'_> {
        if self.stride != 0 {
            let s = i * self.stride as usize;
            return Tids(&self.buf[s..s + 6]);
        }
        let a = self.offset(i);
        let n = u16::from_le_bytes([self.buf[a + 1], self.buf[a + 2]]) as usize;
        Tids(&self.buf[a + HEAD..a + HEAD + 6 * n])
    }

    /// Search the offsets alone until an abbreviation ties. No need to
    /// fetch the item or follow its posting list on the other comparisons.
    pub fn insert_pos(&self, key: &KeyBytes, tid: Tid, nkey: usize) -> usize {
        let k = key.key_bytes(nkey);
        if let Some(prefix) = &self.prefix && nkey != 0 {
            let code = Self::abbrev(prefix, key.key_bytes(1));
            return self.at.partition_point(|&slot| {
                let other = slot & 0xffff0000;
                if other != code {
                    return other < code;
                }
                let it = self.packed(slot as u16 as usize);
                it.key.key_bytes(nkey).cmp(k).then_with(|| it.tids.first().cmp(&tid)).is_lt()
            });
        }
        self.partition_point_keys(nkey, |ik, i| ik.cmp(k).then_with(|| self.tids(i).first().cmp(&tid)).is_lt())
    }

    /// The first item for which `f` of its key attributes' encodings and its index is false.
    pub fn partition_point_keys(&self, nkey: usize, mut f: impl FnMut(&[u8], usize) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if f(self.key_bytes(mid, nkey), mid) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    pub fn last(&self) -> Option<ItemRef<'_>> {
        self.len().checked_sub(1).map(|i| self.get(i))
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = ItemRef<'_>> + '_ {
        (0..self.len()).map(|i| self.get(i))
    }

    pub fn set_dead(&mut self, i: usize) {
        self.unplain();
        let a = self.offset(i);
        if self.buf[a] & 1 == 0 {
            self.live -= 1;
        }
        self.buf[a] |= 1;
    }

    fn reserve(&mut self, need: usize) {
        let a = self.buf.len();
        assert!(a + need <= u32::MAX as usize, "leaf page bytes");
        if self.buf.capacity() < a + need {
            // (Grow by an eighth, not double: a model holds a buffer per leaf page.)
            self.buf.reserve_exact(need.max(a / 8).max(64));
        }
    }

    /// Append an item's bytes, compacting when garbage outweighs the live bytes.
    fn encode(&mut self, dead: bool, tids: &[Tid], k: &[u8]) -> u32 {
        self.unplain();
        if self.garbage > self.buf.len() / 2 {
            self.compact();
        }
        self.reserve(HEAD + 6 * tids.len() + k.len());
        let a = self.buf.len();
        self.buf.push(dead as u8);
        self.buf.extend_from_slice(&(tids.len() as u16).to_le_bytes());
        let t = self.buf.len();
        self.buf.resize(t + 6 * tids.len(), 0);
        for (c, &(b, o)) in self.buf[t..].as_chunks_mut::<6>().0.iter_mut().zip(tids) {
            c[..4].copy_from_slice(&b.to_le_bytes());
            c[4..].copy_from_slice(&o.to_le_bytes());
        }
        self.buf.extend_from_slice(k);
        self.live += !dead as u32;
        self.slot(a, k)
    }

    /// Restore a run of live, single-TID items directly in plain layout. A posting
    /// list, dead item or change of width makes `push_parts` unpack it once.
    pub(super) fn push_image(&mut self, (block, off): Tid, key: &[u8], count: usize) {
        let n = 6 + key.len();
        if self.buf.is_empty() && n <= u16::MAX as usize {
            self.stride = n as u32;
            self.buf.reserve_exact(count.saturating_mul(n).min(2 * super::BLCKSZ));
        }
        if self.stride as usize == n {
            self.reserve(n);
            self.buf.extend_from_slice(&block.to_le_bytes());
            self.buf.extend_from_slice(&off.to_le_bytes());
            self.buf.extend_from_slice(key);
            self.live += 1;
        } else {
            self.push_parts(false, &[(block, off)], key);
        }
    }

    /// Append an item given by its parts (`k`: a well-formed key encoding).
    pub fn push_parts(&mut self, dead: bool, tids: &[Tid], k: &[u8]) {
        let a = self.encode(dead, tids, k);
        self.at.push(a);
    }

    /// An empty page laid out item by item, with room for `bytes` of items and `n` items: a
    /// pass that lays a page out anew (deduplication, a split) appends to it, then `plain`.
    pub fn with_capacity(bytes: usize, n: usize) -> Leaf {
        Leaf { buf: MVec::with_capacity(bytes), at: MVec::with_capacity(n), ..Leaf::default() }
    }

    /// The bytes its items take laid out item by item (`with_capacity` for a copy).
    pub fn packed_len(&self) -> usize {
        match self.stride {
            0 => self.buf.len() - self.garbage,
            _ => self.buf.len() + HEAD * self.len(),
        }
    }

    /// Append item `i` of `from` as it is (its LP_DEAD mark, TIDs and key), unpacked into
    /// nothing owned.
    pub fn push_from(&mut self, from: &Leaf, i: usize) {
        let it = from.get(i);
        self.push_packed(it.dead, it.tids.0, it.key.as_bytes());
    }

    /// Append an item of these TIDs, packed (`Tids::bytes`), and key encoding.
    pub fn push_packed(&mut self, dead: bool, tids: &[u8], k: &[u8]) {
        self.unplain();
        let a = self.buf.len();
        assert!(a + HEAD + tids.len() + k.len() <= u32::MAX as usize, "leaf page bytes");
        self.buf.push(dead as u8);
        self.buf.extend_from_slice(&((tids.len() / 6) as u16).to_le_bytes());
        self.buf.extend_from_slice(tids);
        self.buf.extend_from_slice(k);
        self.live += !dead as u32;
        let slot = self.slot(a, k);
        self.at.push(slot);
    }

    pub fn insert(&mut self, i: usize, it: &Item) {
        if self.stride != 0 && i == self.len() {
            return self.push(it);
        }
        let a = self.encode(it.dead, &it.tids, it.key.as_bytes());
        self.at.insert(i, a);
        // Nine-byte attributes (a tag and an ordered word, e.g. integers)
        // often differ only at the end within a leaf. Leave builds and
        // right-edge appends alone.
        if self.prefix.is_none() && i + 1 < self.at.len() && self.buf.len() <= u16::MAX as usize
            && let Some((&prefix, [_, _])) = it.key.key_bytes(1).split_first_chunk::<7>()
        {
            for j in 0..self.at.len() {
                let code = Self::abbrev(&prefix, self.key_bytes(j, 1));
                self.at[j] |= code;
            }
            self.prefix = Some(prefix);
        }
    }

    pub fn push(&mut self, it: &Item) {
        let key = it.key.as_bytes();
        if self.stride as usize == 6 + key.len() && !it.dead && let &[(block, off)] = &*it.tids {
            self.reserve(self.stride as usize);
            self.buf.extend_from_slice(&block.to_le_bytes());
            self.buf.extend_from_slice(&off.to_le_bytes());
            self.buf.extend_from_slice(key);
            self.live += 1;
        } else {
            self.push_parts(it.dead, &it.tids, key);
        }
    }

    pub fn pop(&mut self) -> Option<Item> {
        self.unplain();
        let i = self.len().checked_sub(1)?;
        let it = self.get(i).to_item();
        let (a, b) = self.span(i);
        self.at.pop();
        self.live -= !it.dead as u32;
        self.garbage += b - a;
        Some(it)
    }

    /// Every item, owned; the page is left empty.
    pub fn take(&mut self) -> Vec<Item> {
        let out = self.iter().map(ItemRef::to_item).collect();
        *self = Leaf::default();
        out
    }

    /// The page's items are `items` (in index order).
    pub fn put(&mut self, items: &[Item]) {
        let bytes: usize = items.iter().map(|it| HEAD + 6 * it.tids.len() + it.key.as_bytes().len()).sum();
        *self = Leaf {
            buf: MVec::with_capacity(bytes),
            at: MVec::with_capacity(items.len()),
            ..Leaf::default()
        };
        for it in items {
            self.push(it);
        }
        self.plain();
    }

    /// VACUUM's bulk delete on this page (_bt_delitems_vacuum): the TIDs `keep` rejects go,
    /// an item with none left goes, a posting list that loses some is rewritten (its LP_DEAD
    /// mark cleared: PageIndexTupleOverwrite), other items stay as they are. Packed in place,
    /// no item unpacked. Returns (TIDs removed, TIDs left, the items' bytes now).
    pub fn retain_tids(&mut self, keep: impl Fn(Tid) -> bool) -> (usize, usize, usize) {
        let (mut removed, mut left, mut used) = (0, 0, 0);
        // (A plain page's items move up where they are.)
        if let n @ 1.. = self.stride as usize {
            let mut to = 0;
            for i in 0..self.len() {
                let it = self.get(i);
                if !keep(it.tids.first()) {
                    removed += 1;
                    continue;
                }
                left += 1;
                used += it.key.size();
                if to != i {
                    self.buf.copy_within(i * n..(i + 1) * n, to * n);
                }
                to += 1;
            }
            self.buf.truncate(to * n);
            self.live = to as u32;
            if to == 0 {
                *self = Leaf::default();
            } else if self.buf.len() * 2 < self.buf.capacity() {
                self.buf.shrink_to_fit();
            }
            return (removed, left, used);
        }
        if let Some(r) = self.retain_as_plain(&keep) {
            return r;
        }
        let mut out = Leaf::with_capacity(self.packed_len(), self.len());
        let mut tids = Vec::new();
        for it in self.iter() {
            if it.tids.len() == 1 {
                if keep(it.tids.first()) {
                    left += 1;
                    used += it.key.size();
                    out.push_packed(it.dead, it.tids.bytes(), it.key.as_bytes());
                } else {
                    removed += 1;
                }
                continue;
            }
            // Keep the surviving six-byte TIDs in their packed form.
            tids.clear();
            for bytes in it.tids.bytes().as_chunks::<6>().0 {
                if keep(Tids(bytes).first()) {
                    tids.extend_from_slice(bytes);
                }
            }
            let n = tids.len() / 6;
            removed += it.tids.len() - n;
            if n != 0 {
                left += n;
                used += if n > 1 { maxalign(it.key.size() + 6 * n) } else { it.key.size() };
                out.push_packed(it.dead && n == it.tids.len(), &tids, it.key.as_bytes());
            }
        }
        out.plain();
        *self = out;
        (removed, left, used)
    }

    /// `retain_tids` of a page laid out item by item whose items left make a plain one (`plain`):
    /// written as that at once. None: they don't, nothing changed.
    fn retain_as_plain(&mut self, keep: &impl Fn(Tid) -> bool) -> Option<(usize, usize, usize)> {
        if self.live as usize != self.at.len() {
            return None;
        }
        let (mut buf, mut n) = (MVec::new(), 0);
        let (mut removed, mut left, mut used) = (0, 0, 0);
        for it in self.iter() {
            // (A posting list may be left one TID, an UPDATE's row's.)
            let mut one = None;
            for bytes in it.tids.bytes().as_chunks::<6>().0 {
                if !keep(Tids(bytes).first()) {
                    removed += 1;
                } else if one.replace(bytes).is_some() {
                    return None;
                }
            }
            let Some(tid) = one else { continue };
            let key = it.key.as_bytes();
            if left == 0 {
                n = 6 + key.len();
                if n > u16::MAX as usize {
                    return None;
                }
                buf.reserve_exact(n * self.at.len());
            } else if n != 6 + key.len() {
                return None;
            }
            buf.extend_from_slice(tid);
            buf.extend_from_slice(key);
            left += 1;
            used += it.key.size();
        }
        if buf.len() * 2 < buf.capacity() {
            buf.shrink_to_fit();
        }
        *self = match left {
            0 => Leaf::default(),
            _ => Leaf { buf, live: left as u32, stride: n as u32, ..Leaf::default() },
        };
        Some((removed, left, used))
    }

    /// The buffer without the bytes no item holds.
    fn compact(&mut self) {
        if self.stride != 0 {
            return;
        }
        let mut buf = MVec::with_capacity(self.buf.len() - self.garbage + 64);
        for i in 0..self.len() {
            let (a, b) = self.span(i);
            self.at[i] = buf.len() as u32;
            buf.extend_from_slice(&self.buf[a..b]);
        }
        self.buf = buf;
        self.prefix = None;
        self.garbage = 0;
    }

    /// Without the bytes no item holds, and plain if it can be: its smallest form, the same items.
    pub fn tidy(&mut self) {
        if self.garbage > 0 {
            self.compact();
        }
        self.plain();
    }

    /// All of it, for a place out of memory (`cell`), and back.
    pub fn to_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.stride.to_le_bytes());
        out.extend_from_slice(&self.live.to_le_bytes());
        out.extend_from_slice(&(self.garbage as u32).to_le_bytes());
        out.extend_from_slice(&(self.at.len() as u32).to_le_bytes());
        out.push(self.prefix.is_some() as u8);
        out.extend_from_slice(&self.prefix.unwrap_or_default());
        self.at.iter().for_each(|a| out.extend_from_slice(&a.to_le_bytes()));
        out.extend_from_slice(&self.buf);
    }

    pub fn from_bytes(b: &[u8]) -> Option<Leaf> {
        let (head, b) = b.split_at_checked(24)?;
        let n = |i: usize| u32::from_le_bytes(head[4 * i..4 * i + 4].try_into().expect("four bytes"));
        let (at, buf) = b.split_at_checked(4 * n(3) as usize)?;
        Some(Leaf {
            stride: n(0),
            live: n(1),
            garbage: n(2) as usize,
            prefix: (head[16] != 0).then(|| head[17..24].try_into().expect("seven bytes")),
            at: at.as_chunks::<4>().0.iter().map(|a| u32::from_le_bytes(*a)).collect(),
            buf: buf.into(),
        })
    }

    /// The bytes it holds (for memory accounting).
    pub fn bytes(&self) -> usize {
        self.buf.capacity() + size_of::<u32>() * self.at.capacity()
    }
}

crate::catalog::pack::pack_struct!(Leaf { buf, at, prefix, garbage, live, stride });

#[cfg(test)]
mod tests {
    use super::super::Key;
    use super::*;

    fn show(key: &[u8], tids: Vec<Tid>, dead: bool) -> String {
        format!("{key:?} {tids:?} {dead}")
    }

    #[test]
    fn vacuum_keeps_dead_marks_only_on_unchanged_items() {
        let mut leaf = Leaf::default();
        for (i, n) in [1, 3, 2, 1, 3].into_iter().enumerate() {
            let key = Key::new(&[vec![i as u8]], &[16]);
            let tids: Vec<_> = (1..=n).map(|off| (i as u32, off)).collect();
            leaf.push_parts(true, &tids, key.as_bytes());
        }
        let result = leaf.retain_tids(|(b, off)| b != 3 && (b == 4 || off != 2));
        assert_eq!(result, (3, 7, 16 + 32 + 16 + 40));
        let items: Vec<_> = leaf.iter().map(|it| (it.dead, it.tids.to_vec())).collect();
        assert_eq!(items, [
            (true, vec![(0, 1)]),
            (false, vec![(1, 1), (1, 3)]),
            (false, vec![(2, 1)]),
            (true, vec![(4, 1), (4, 2), (4, 3)]),
        ]);
    }

    /// Compare each out-of-order insertion to a full search. Exercise ties in
    /// the first attribute, both ends of a prefix, mixed lengths, posting
    /// lists and a buffer that grows beyond a 16-bit offset.
    #[test]
    fn insertion_order_matches_full_keys() {
        let mut leaf = Leaf::default();
        let mut items: Vec<Item> = Vec::new();
        for n in 0..800u32 {
            let v = (n * 7919 % 31) as i64 - 15;
            let mut first = Vec::new();
            match n % 17 {
                2 => first.push(0),
                3 => first.push(255),
                4 => first.extend_from_slice(&[32, 128, 0, 0, 0, 0, 0, 1]),
                5 => crate::storage::keys::put_int_key(&mut first, i64::MAX),
                6 => crate::storage::keys::put_int_key(&mut first, i64::MIN),
                _ => crate::storage::keys::put_int_key(&mut first, v),
            }
            let key = Key::new(&[first, vec![(n % 3) as u8; 100]], &[16, 120]);
            let tid = (n * 877 % 809, 1);
            let want = items.partition_point(|it| {
                it.key.cmp_keys(&key, 2).then_with(|| it.tids[0].cmp(&tid)).is_lt()
            });
            assert_eq!(leaf.insert_pos(&key, tid, 2), want, "entry {n}");
            let it = Item::posting(key, vec![tid, (tid.0, 2)]);
            leaf.insert(want, &it);
            items.insert(want, it);
            if n == 200 {
                leaf.compact();
            }
        }
        for (it, expected) in leaf.iter().zip(items) {
            assert_eq!(it.key.as_bytes(), expected.key.as_bytes());
            assert_eq!(it.tids.first(), expected.tids[0]);
        }
    }

    /// A packed page reads back as the items put in it, through inserts, LP_DEAD marks,
    /// pops (whose bytes stay until compacted), takes and puts, and repeated buffer rebuilds.
    #[test]
    fn items_read_back() {
        let mut l = Leaf::default();
        let mut want: Vec<Item> = Vec::new();
        let mut x = 3u64;
        for n in 0..6000u32 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = 1 + (x >> 40) as usize % 40;
            let key = Key::new(&[vec![(x >> 8) as u8; len]], &[8 + len]);
            let tids: Vec<Tid> = (0..1 + (x >> 30) as u16 % 3).map(|i| (n, i)).collect();
            match (x >> 50) % 8 {
                0 | 1 if want.len() > 250 || (!want.is_empty() && (x >> 50).is_multiple_of(8)) => {
                    l.pop();
                    want.pop();
                }
                1 if !want.is_empty() => {
                    let i = (x >> 20) as usize % want.len();
                    l.set_dead(i);
                    want[i].dead = true;
                }
                2 => {
                    let items = l.take();
                    assert_eq!(items.len(), want.len());
                    l.put(&items);
                }
                3 if !want.is_empty() => {
                    // (One TID each, none LP_DEAD, keys of one length: put back plain.)
                    for (i, w) in want.iter_mut().enumerate() {
                        *w = Item::posting(Key::new(&[vec![7; 9]], &[17]), vec![(n, i as u16)]);
                    }
                    l.put(&want);
                    assert!(l.stride != 0 && l.at.is_empty());
                }
                _ => {
                    let i = (x >> 20) as usize % (want.len() + 1);
                    let it = Item::posting(key, tids);
                    l.insert(i, &it);
                    want.insert(i, it);
                }
            }
            assert_eq!(l.len(), want.len());
            assert_eq!(l.live(), want.iter().filter(|w| !w.dead).count());
            for (i, w) in want.iter().enumerate() {
                let it = l.get(i);
                assert_eq!(show(it.key.as_bytes(), it.tids.to_vec(), it.dead), show(w.key.as_bytes(), w.tids.to_vec(), w.dead));
            }
        }
    }
}
