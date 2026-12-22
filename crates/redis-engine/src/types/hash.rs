//! The `hash` type: a field → value map where each field may carry its own expiry.
//!
//! Encodings, named as `OBJECT ENCODING` reports them:
//!
//! - `listpack`: a [`Pack`] of field/value pairs in insertion order, with the fields' expiries
//!   beside it (8 bytes a field) while any field has one.
//! - `hashtable`: a [`Dict`] (its cursors are HSCAN's) plus, once any field got a TTL, an index
//!   of the expiring fields (by field, and ordered by time for expiry).
//!
//! A hash starts as `listpack` and becomes `hashtable` once it outgrows
//! `hash-max-listpack-entries` / `hash-max-listpack-value`. It never converts back.
//!
//! Expiry times are absolute Unix milliseconds; 0 means "no TTL". The type itself never looks at
//! the clock: readers that care pass `now` ([`Hash::iter_live`]) and the command layer decides
//! when expired fields are deleted ([`Hash::expire_due`]).

use crate::config::Config;
use crate::dict::Dict;
use crate::pack::Pack;
use crate::util::Rng;
use crate::value::Str;
use std::collections::BTreeSet;

/// Listpack size limits (`hash-max-listpack-entries`, `hash-max-listpack-value`).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub entries: usize,
    pub value: usize,
}

impl Limits {
    pub fn of(cfg: &Config) -> Self {
        Self { entries: cfg.hash_max_listpack_entries, value: cfg.hash_max_listpack_value }
    }
}

#[derive(Clone, Debug)]
pub struct Hash {
    enc: Enc,
}

#[derive(Clone, Debug)]
enum Enc {
    Pack(Packed),
    Table(Box<Table>),
}

/// The `listpack` encoding.
#[derive(Clone, Debug, Default)]
struct Packed {
    pack: Pack,
    /// Pair `i` expires at `ttl[i]` (0 = never). Empty while no field has a TTL.
    ttl: Vec<i64>,
}

#[derive(Clone, Debug)]
struct Table {
    map: crate::pairmap::PairMap,
    /// Expiring fields, allocated the first time a field gets a TTL.
    ttl: Option<Box<Ttls>>,
    /// Heap bytes of nodes, fields, values and TTL index entries (tables excluded).
    heap: usize,
}

#[derive(Clone, Debug, Default)]
struct Ttls {
    at: Dict<Str, i64>,
    order: BTreeSet<(i64, Str)>,
}

#[inline]
fn spill(s: &Str) -> usize {
    if s.spilled() { s.capacity() } else { 0 }
}

/// Bytes of one field/value node of the hashtable encoding, by the lengths of the two.
#[inline]
fn node_cost(f: usize, v: usize) -> usize {
    Dict::<Str, Str>::NODE_OVERHEAD + str_spill(f) + str_spill(v)
}

/// A `Str` spills past 23 bytes, exactly sized.
#[inline]
fn str_spill(n: usize) -> usize {
    if n > 23 { n } else { 0 }
}

/// Bytes of one entry of the TTL index (dict node plus B-tree slot, field stored twice).
#[inline]
fn ttl_cost(f: &Str) -> usize {
    Dict::<Str, i64>::NODE_OVERHEAD + std::mem::size_of::<(i64, Str)>() + 16 + 2 * spill(f)
}

impl Ttls {
    fn get(&self, f: &[u8]) -> i64 {
        self.at.get(f).copied().unwrap_or(0)
    }
}

impl Table {
    fn with_capacity(n: usize) -> Self {
        Table { map: crate::pairmap::PairMap::with_capacity(n), ttl: None, heap: 0 }
    }

    /// Replace an existing field's value.
    fn update(&mut self, f: &[u8], value: &[u8]) {
        let old = self.map.get(f).map_or(0, |v| str_spill(v.len()));
        self.map.set_value(f, value);
        self.heap = (self.heap + str_spill(value.len())).saturating_sub(old);
    }

    fn ttl_of(&self, f: &[u8]) -> i64 {
        self.ttl.as_ref().map_or(0, |t| t.get(f))
    }

    fn insert_new(&mut self, f: &[u8], v: &[u8]) {
        self.heap += node_cost(f.len(), v.len());
        self.map.insert_new(f, v);
    }

    /// Set or clear (0) the TTL of field `f`.
    fn set_ttl(&mut self, f: &[u8], at: i64) {
        let old = self.ttl_of(f);
        if old == at {
            return;
        }
        let t = self.ttl.get_or_insert_with(Box::default);
        let key = Str::from_slice(f);
        if old != 0 {
            t.order.remove(&(old, key.clone()));
        }
        if at == 0 {
            t.at.remove(f);
            self.heap = self.heap.saturating_sub(ttl_cost(&key));
        } else {
            t.order.insert((at, key.clone()));
            if old == 0 {
                self.heap += ttl_cost(&key);
            }
            t.at.insert(key, at);
        }
    }

    fn remove(&mut self, f: &[u8]) -> bool {
        let Some((fl, vl)) = self.map.remove(f) else { return false };
        self.heap = self.heap.saturating_sub(node_cost(fl, vl));
        self.set_ttl(f, 0);
        true
    }

    fn mem(&self) -> usize {
        self.heap
            + self.map.table_bytes()
            + self.ttl.as_ref().map_or(0, |t| std::mem::size_of::<Ttls>() + t.at.table_bytes())
    }
}

impl Packed {
    fn index(&self, f: &[u8]) -> Option<usize> {
        self.pack.iter_pairs().position(|(k, _)| k == f)
    }

    fn ttl_at(&self, i: usize) -> i64 {
        self.ttl.get(i).copied().unwrap_or(0)
    }

    fn set_ttl_at(&mut self, i: usize, at: i64) {
        if self.ttl.is_empty() {
            if at == 0 {
                return;
            }
            self.ttl = vec![0; self.pack.pairs()];
        }
        self.ttl[i] = at;
        self.drop_ttls_if_none();
    }

    fn drop_ttls_if_none(&mut self) {
        if !self.ttl.is_empty() && self.ttl.iter().all(|&t| t == 0) {
            self.ttl = Vec::new();
        }
    }

    fn push(&mut self, f: &[u8], v: &[u8], at: i64) {
        if at != 0 && self.ttl.is_empty() {
            self.ttl = vec![0; self.pack.pairs()];
        }
        self.pack.push_back(f);
        self.pack.push_back(v);
        if at != 0 || !self.ttl.is_empty() {
            self.ttl.push(at);
        }
    }

    fn remove_at(&mut self, i: usize) {
        self.pack.pair_remove_at(i);
        if !self.ttl.is_empty() {
            self.ttl.remove(i);
            self.drop_ttls_if_none();
        }
    }
}

impl Default for Hash {
    fn default() -> Self {
        Self::new()
    }
}

impl Hash {
    pub fn new() -> Self {
        Hash { enc: Enc::Pack(Packed::default()) }
    }

    /// Build from field/value pairs (later duplicates overwrite), choosing the encoding by `lim`.
    pub fn from_pairs<I, F, V>(pairs: I, lim: Limits) -> Self
    where
        I: IntoIterator<Item = (F, V)>,
        F: AsRef<[u8]>,
        V: AsRef<[u8]>,
    {
        let mut h = Hash::new();
        for (f, v) in pairs {
            h.set(f.as_ref(), v.as_ref(), 0, lim);
        }
        h
    }

    /// RDB load: append a pair to a `listpack` as stored, whatever its size.
    pub fn load_pack_entry(&mut self, field: &[u8], value: &[u8]) {
        if let Enc::Pack(p) = &mut self.enc {
            p.push(field, value, 0);
        }
    }

    /// Number of stored fields, including expired ones not deleted yet (what HLEN reports).
    pub fn len(&self) -> usize {
        match &self.enc {
            Enc::Pack(p) => p.pack.pairs(),
            Enc::Table(t) => t.map.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Heap bytes owned, maintained incrementally so this is O(1).
    pub fn mem(&self) -> usize {
        match &self.enc {
            Enc::Pack(p) => p.pack.mem() + p.ttl.capacity() * 8,
            Enc::Table(t) => std::mem::size_of::<Table>() + t.mem(),
        }
    }

    /// DEBUG HTSTATS-KEY: the hashtable's statistics (`None` unless hashtable-encoded).
    pub fn dict_stats(&self, full: bool) -> Option<Vec<crate::dict::DictStats>> {
        match &self.enc {
            Enc::Table(t) => Some(t.map.stats(full)),
            Enc::Pack(_) => None,
        }
    }

    pub fn encoding(&self) -> &'static str {
        match &self.enc {
            Enc::Pack(_) => "listpack",
            Enc::Table(_) => "hashtable",
        }
    }

    pub fn is_listpack(&self) -> bool {
        matches!(self.enc, Enc::Pack(_))
    }

    // ---- reads ----

    /// Value and expiry (0 = none) of `field`, whether or not it has expired.
    pub fn get_entry(&self, field: &[u8]) -> Option<(&[u8], i64)> {
        match &self.enc {
            Enc::Pack(p) if p.ttl.is_empty() => p.pack.pair_get(field).map(|v| (v, 0)),
            Enc::Pack(p) => p.pack.iter_pairs().zip(&p.ttl).find(|((f, _), _)| *f == field).map(|((_, v), &at)| (v, at)),
            Enc::Table(t) => t.map.get(field).map(|v| (v, t.ttl_of(field))),
        }
    }

    /// Value of `field`, ignoring expiry.
    pub fn get(&self, field: &[u8]) -> Option<&[u8]> {
        self.get_entry(field).map(|(v, _)| v)
    }

    pub fn contains(&self, field: &[u8]) -> bool {
        self.get_entry(field).is_some()
    }

    /// Expiry of `field`: `None` if missing, `Some(0)` if it has no TTL.
    pub fn expire_of(&self, field: &[u8]) -> Option<i64> {
        self.get_entry(field).map(|(_, at)| at)
    }

    /// The earliest field expiry (0 if no field has a TTL).
    pub fn min_expire(&self) -> i64 {
        match &self.enc {
            Enc::Pack(p) => p.ttl.iter().copied().filter(|&t| t != 0).min().unwrap_or(0),
            Enc::Table(t) => t.ttl.as_ref().and_then(|t| t.order.first()).map_or(0, |(at, _)| *at),
        }
    }

    /// Does any field have a TTL? O(1).
    pub fn has_expiring(&self) -> bool {
        match &self.enc {
            Enc::Pack(p) => !p.ttl.is_empty(),
            Enc::Table(t) => t.ttl.as_ref().is_some_and(|t| !t.order.is_empty()),
        }
    }

    /// Every stored field as `(field, value, expire)` (expire 0 = no TTL), including expired ones:
    /// insertion order for `listpack`, table order for `hashtable`.
    pub fn iter(&self) -> Iter<'_> {
        match &self.enc {
            Enc::Pack(p) => Iter(Inner::Pack(p.pack.iter(), p.ttl.iter())),
            Enc::Table(t) => Iter(Inner::Table(t.map.iter(), t.ttl.as_deref())),
        }
    }

    /// Fields that have not expired at `now`, as `(field, value)`.
    pub fn iter_live(&self, now: i64) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.iter().filter(move |&(_, _, at)| !expired(at, now)).map(|(f, v, _)| (f, v))
    }

    /// The pair at position `i` of a listpack (`None` for a hashtable or out of range).
    pub fn pack_pair(&self, i: usize) -> Option<(&[u8], &[u8])> {
        match &self.enc {
            Enc::Pack(p) => Some((p.pack.get(2 * i)?, p.pack.get(2 * i + 1)?)),
            Enc::Table(_) => None,
        }
    }

    /// A random field (uniform for listpacks, bucket-uniform for hashtables), expired or not.
    pub fn random(&self, rng: &mut Rng) -> Option<(&[u8], &[u8])> {
        if self.is_empty() {
            return None;
        }
        match &self.enc {
            Enc::Table(t) => t.map.random(rng),
            Enc::Pack(_) => self.pack_pair(rng.below(self.len())),
        }
    }

    /// One HSCAN step over a hashtable: calls `f(field, value, expire)` for the bucket(s) at
    /// `cursor` and returns the next cursor. `None` for a listpack (scanned in one go).
    pub fn scan_table(&self, cursor: u64, mut f: impl FnMut(&[u8], &[u8], i64)) -> Option<u64> {
        match &self.enc {
            Enc::Table(t) => {
                let ttl = t.ttl.as_deref();
                Some(t.map.scan(cursor, |k, v| f(k, v, ttl.map_or(0, |x| x.get(k)))))
            }
            Enc::Pack(_) => None,
        }
    }

    // ---- writes ----

    /// Convert to `hashtable` ahead of a write of `pairs` field/value pairs whose argument lengths
    /// are `lens` (`hashTypeTryConversion`).
    pub fn prepare(&mut self, pairs: usize, lens: impl IntoIterator<Item = usize>, lim: Limits) {
        if !self.is_listpack() {
            return;
        }
        if pairs > lim.entries {
            self.convert_to_table(pairs);
        } else if lens.into_iter().any(|l| l > lim.value) {
            self.convert_to_table(0);
        }
    }

    fn convert_to_table(&mut self, hint: usize) {
        let Enc::Pack(p) = &self.enc else { return };
        let mut t = Table::with_capacity(self.len().max(hint));
        for (i, (f, v)) in p.pack.iter_pairs().enumerate() {
            t.insert_new(f, v);
            if p.ttl_at(i) != 0 {
                t.set_ttl(f, p.ttl_at(i));
            }
        }
        self.enc = Enc::Table(Box::new(t));
    }

    /// Set `field` to `value`, expiring at `at` (0 = never, whatever it had before). Returns true
    /// when the field is new. Converts to `hashtable` past the limits.
    pub fn set(&mut self, field: &[u8], value: &[u8], at: i64, lim: Limits) -> bool {
        self.prepare(1, [field.len(), value.len()], lim);
        let new = match &mut self.enc {
            Enc::Pack(p) if at == 0 && p.ttl.is_empty() => p.pack.pair_set(field, value),
            Enc::Pack(p) => match p.index(field) {
                Some(i) => {
                    p.pack.set(2 * i + 1, value);
                    p.set_ttl_at(i, at);
                    false
                }
                None => {
                    p.push(field, value, at);
                    true
                }
            },
            Enc::Table(t) => {
                let new = !t.map.contains_key(field);
                if new {
                    t.insert_new(field, value);
                } else {
                    t.update(field, value);
                }
                if at != 0 || t.ttl.is_some() {
                    t.set_ttl(field, at);
                }
                new
            }
        };
        // An update converts as well as an insert, once the hash is past the limit (lowered since
        // it was built).
        if self.is_listpack() && self.len() > lim.entries {
            self.convert_to_table(0);
        }
        new
    }

    /// Delete `field` (expired or not). Returns true if it existed.
    pub fn remove(&mut self, field: &[u8]) -> bool {
        match &mut self.enc {
            Enc::Pack(p) if p.ttl.is_empty() => p.pack.pair_remove(field).is_some(),
            Enc::Pack(p) => match p.index(field) {
                Some(i) => {
                    p.remove_at(i);
                    true
                }
                None => false,
            },
            Enc::Table(t) => t.remove(field),
        }
    }

    /// Set (or clear, with 0) the expiry of an existing `field`. Returns false if it doesn't
    /// exist.
    pub fn set_expire(&mut self, field: &[u8], at: i64) -> bool {
        match &mut self.enc {
            Enc::Pack(p) => match p.index(field) {
                Some(i) => {
                    p.set_ttl_at(i, at);
                    true
                }
                None => false,
            },
            Enc::Table(t) => {
                let found = t.map.contains_key(field);
                if found {
                    t.set_ttl(field, at);
                }
                found
            }
        }
    }

    /// Delete every field whose expiry is `<= now`, returning them.
    pub fn expire_due(&mut self, now: i64) -> Vec<Str> {
        let mut out = Vec::new();
        match &mut self.enc {
            Enc::Pack(p) => {
                let mut i = 0;
                while i < p.ttl.len() {
                    if p.ttl[i] != 0 && p.ttl[i] <= now {
                        out.extend(p.pack.get(2 * i).map(Str::from_slice));
                        p.pack.pair_remove_at(i);
                        p.ttl.remove(i);
                    } else {
                        i += 1;
                    }
                }
                p.drop_ttls_if_none();
            }
            Enc::Table(t) => {
                while let Some((at, f)) = t.ttl.as_ref().and_then(|x| x.order.first().cloned()) {
                    if at > now {
                        break;
                    }
                    t.remove(&f);
                    out.push(f);
                }
            }
        }
        out
    }

    /// Release excess capacity (after bulk deletions).
    pub fn shrink(&mut self) {
        if let Enc::Pack(p) = &mut self.enc {
            p.pack.shrink_to_fit();
            p.ttl.shrink_to_fit();
        }
    }
}

/// Is a field with expiry `at` expired at `now`? (Visible while `at >= now`.)
#[inline]
pub fn expired(at: i64, now: i64) -> bool {
    at != 0 && at < now
}

/// Iterator over `(field, value, expire)`; see [`Hash::iter`].
pub struct Iter<'a>(Inner<'a>);

enum Inner<'a> {
    Pack(crate::pack::PackIter<'a>, std::slice::Iter<'a, i64>),
    Table(crate::pairmap::Iter<'a>, Option<&'a Ttls>),
}

impl<'a> Iterator for Iter<'a> {
    type Item = (&'a [u8], &'a [u8], i64);

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            Inner::Pack(it, ttl) => Some((it.next()?, it.next()?, ttl.next().copied().unwrap_or(0))),
            Inner::Table(it, ttl) => {
                let (f, v) = it.next()?;
                Some((f, v, ttl.map_or(0, |t| t.get(f))))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = match &self.0 {
            Inner::Pack(it, _) => it.len() / 2,
            Inner::Table(it, _) => it.size_hint().0,
        };
        (n, Some(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIM: Limits = Limits { entries: 4, value: 8 };

    fn fields(h: &Hash) -> Vec<String> {
        h.iter().map(|(f, _, _)| String::from_utf8_lossy(f).into_owned()).collect()
    }

    #[test]
    fn listpack_keeps_insertion_order_and_converts() {
        let mut h = Hash::new();
        assert!(h.set(b"a", b"1", 0, LIM));
        assert!(h.set(b"b", b"2", 0, LIM));
        assert!(!h.set(b"a", b"11", 0, LIM));
        assert_eq!(fields(&h), ["a", "b"]);
        assert_eq!(h.get(b"a"), Some(&b"11"[..]));
        assert_eq!(h.encoding(), "listpack");
        for f in [b"c", b"d", b"e"] {
            h.set(f, b"x", 0, LIM);
        }
        assert_eq!(h.encoding(), "hashtable");
        assert_eq!(h.len(), 5);
        assert_eq!(h.get(b"a"), Some(&b"11"[..]));
        let mut long = Hash::new();
        long.prepare(1, [1, 9], LIM);
        assert_eq!(long.encoding(), "hashtable");
    }

    #[test]
    fn listpack_ttls_keep_the_order() {
        let mut h = Hash::new();
        for f in [b"a", b"b", b"c", b"d"] {
            h.set(f, b"v", 0, LIM);
        }
        let bare = h.mem();
        h.set_expire(b"c", 100);
        h.set_expire(b"a", 200);
        assert_eq!((h.encoding(), h.min_expire()), ("listpack", 100));
        assert_eq!(fields(&h), ["a", "b", "c", "d"]);
        // A plain set drops the TTL.
        h.set(b"a", b"w", 0, LIM);
        assert_eq!((h.expire_of(b"a"), h.expire_of(b"c")), (Some(0), Some(100)));
        h.set(b"b", b"w", 300, LIM);
        assert_eq!(h.iter_live(150).count(), 3);
        assert_eq!(h.expire_due(150), vec![Str::from_slice(b"c")]);
        assert_eq!((h.min_expire(), fields(&h)), (300, vec!["a".into(), "b".into(), "d".into()]));
        assert!(h.set_expire(b"b", 0) && !h.set_expire(b"zz", 5));
        assert!(!h.has_expiring() && h.mem() <= bare);
    }

    #[test]
    fn table_ttls() {
        let mut h = Hash::new();
        h.prepare(10, [1], LIM);
        assert_eq!(h.encoding(), "hashtable");
        for (i, f) in [b"a", b"b", b"c"].iter().enumerate() {
            h.set(*f, b"v", 100 * (3 - i as i64), LIM);
        }
        assert_eq!(h.min_expire(), 100);
        assert_eq!(h.iter_live(101).count(), 2);
        assert_eq!(h.iter_live(100).count(), 3);
        let mem = h.mem();
        assert_eq!(h.expire_due(200), vec![Str::from_slice(b"c"), Str::from_slice(b"b")]);
        assert!(h.mem() < mem);
        assert_eq!(h.len(), 1);
        h.set(b"a", b"w", 0, LIM);
        assert_eq!(h.min_expire(), 0);
        assert!(h.remove(b"a"));
        assert!(h.is_empty());
    }

    #[test]
    fn listpack_converts_with_ttls() {
        let mut h = Hash::new();
        h.set(b"a", b"1", 500, LIM);
        for f in [b"b", b"c", b"d", b"e"] {
            h.set(f, b"x", 0, LIM);
        }
        assert_eq!(h.encoding(), "hashtable");
        assert_eq!(h.expire_of(b"a"), Some(500));
        assert_eq!(h.min_expire(), 500);
        assert_eq!(h.iter().filter(|x| x.2 != 0).count(), 1);
    }
}
