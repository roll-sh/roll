//! The order of an enum's labels as a comparison that travels like a collation does
//! (`Collation::labels`): with a call, a sort key's `<`, an index key column. Values of an enum
//! are its labels' text; enum_cmp orders them by enumsortorder.
//!
//! An index holds a label as its order key (`EnumType::order_key`), a byte string that sorts as
//! the labels do. A value added between two others gets a key between theirs, so no index is
//! written again for an ALTER TYPE ... ADD VALUE; RENAME VALUE leaves the key as it is.

use crate::types::Value;
use std::cmp::Ordering;
use std::sync::Arc;

/// An enum's labels with their places and order keys.
#[derive(Debug)]
pub struct Labels {
    pub oid: u32,
    /// By label, for a binary search: (label, its place, its order key).
    by_text: Vec<(Box<str>, u32, Box<[u8]>)>,
    /// The renamed labels and what each is hashed as (`EnumType::hashed`).
    hashed: Vec<(String, String)>,
}

/// First byte of a key of a label the type hasn't: above every order key's (`order_keys`).
const UNKNOWN: u8 = 0xFF;

impl Labels {
    /// Of `labels` in their order, each with its order key.
    pub fn new(oid: u32, labels: impl Iterator<Item = (String, Vec<u8>)>) -> Labels {
        let mut by_text: Vec<(Box<str>, u32, Box<[u8]>)> =
            labels.enumerate().map(|(i, (l, k))| (l.into(), i as u32, k.into())).collect();
        by_text.sort_by(|a, b| a.0.cmp(&b.0));
        Labels { oid, by_text, hashed: Vec::new() }
    }

    pub fn hashed_as(self, hashed: Vec<(String, String)>) -> Labels {
        Labels { hashed, ..self }
    }

    fn find(&self, label: &str) -> Option<&(Box<str>, u32, Box<[u8]>)> {
        let i = self.by_text.binary_search_by(|e| (*e.0).cmp(label)).ok()?;
        self.by_text.get(i)
    }

    /// enum_cmp.
    pub fn cmp(&self, a: &str, b: &str) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        match (self.find(a), self.find(b)) {
            (Some(x), Some(y)) => x.1.cmp(&y.1),
            _ => self.cmp_newer(a, b),
        }
    }

    /// The labels of the type as the running statement's catalog has it, when that isn't what
    /// this was made from: a label added since.
    fn newer(&self) -> Option<Arc<Labels>> {
        let now = crate::session::current::with_current(|ctx| {
            ctx.catalog().enums.get(&self.oid).and_then(|e| e.order().labels.clone())
        })??;
        (!std::ptr::eq(&*now, self)).then_some(now)
    }

    /// `cmp` with a label this doesn't have: by the type's labels now; one no longer among them
    /// (renamed under an older snapshot) after them all, by its text.
    #[cold]
    #[inline(never)]
    fn cmp_newer(&self, a: &str, b: &str) -> Ordering {
        self.key(a).cmp(&self.key(b))
    }

    /// The order key of `label`.
    pub fn key(&self, label: &str) -> std::borrow::Cow<'_, [u8]> {
        if let Some(e) = self.find(label) {
            return std::borrow::Cow::Borrowed(&e.2);
        }
        if let Some(n) = self.newer()
            && let Some(e) = n.find(label)
        {
            return std::borrow::Cow::Owned(e.2.to_vec());
        }
        let mut k = vec![UNKNOWN];
        k.extend_from_slice(label.as_bytes());
        std::borrow::Cow::Owned(k)
    }
}

/// `v`, compared under `c`, with every label as it is hashed for a hash partition (the name it
/// was first routed by); None when that is `v`.
pub fn hashed(c: &super::Collation, v: &Value) -> Option<Value> {
    let each = |items: &[Value], of: &dyn Fn(usize) -> Option<Arc<super::Collation>>| {
        let mut out: Option<Vec<Value>> = None;
        for (i, x) in items.iter().enumerate() {
            if let Some(n) = of(i).and_then(|c| hashed(&c, x)) {
                out.get_or_insert_with(|| items.to_vec())[i] = n;
            }
        }
        out
    };
    match v {
        Value::Text(s) => {
            let l = c.labels.as_ref()?;
            let (_, h) = l.hashed.iter().find(|(n, _)| **n == **s)?;
            Some(Value::text(h.as_str()))
        }
        Value::Record(r) => {
            let f = c.fields.as_ref()?;
            each(r, &|i| f.get(i).cloned().flatten()).map(|x| Value::Record(Arc::new(x)))
        }
        Value::Array(a) => {
            let mut out: Option<Vec<Value>> = None;
            for (i, x) in a.items.iter().enumerate() {
                if let Some(n) = hashed(c, x) {
                    out.get_or_insert_with(|| a.items.clone())[i] = n;
                }
            }
            out.map(|items| Value::Array(Arc::new(crate::types::array::ArrayValue { items, ..(**a).clone() })))
        }
        Value::Range(r) => {
            let b = |x: &Option<Value>| x.as_ref().and_then(|x| hashed(c, x));
            let (l, u) = (b(&r.lower), b(&r.upper));
            (l.is_some() || u.is_some()).then(|| {
                let mut r = (**r).clone();
                r.lower = l.or(r.lower);
                r.upper = u.or(r.upper);
                Value::Range(Arc::new(r))
            })
        }
        _ => None,
    }
}

/// An enum's order, made from its labels when first asked for. A copy of the type (made to be
/// changed: a label added, renamed) starts without one.
#[derive(Default)]
pub struct Order(std::sync::OnceLock<Arc<super::Collation>>);

impl Order {
    pub fn get(&self, make: impl FnOnce() -> Arc<super::Collation>) -> &Arc<super::Collation> {
        self.0.get_or_init(make)
    }
}

impl Clone for Order {
    fn clone(&self) -> Self {
        Order::default()
    }
}

impl std::fmt::Debug for Order {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Order")
    }
}

// Order keys: byte strings of the digits 1 to 254 that compare as their labels do. The last
// digit is never 1, so there is a key between any two, and below and above every one. The keys
// of the labels a type was created with aren't stored (`initial_keys` gives them again), so what
// it returns for a number of labels must never change: indexes hold it.

const MIN: u8 = 2;
const MAX: u8 = 254;

/// The order keys of a type created with `n` labels, spread evenly: one digit each up to 200
/// labels, then two (three past 60,000).
pub fn initial_keys(n: usize) -> Vec<Vec<u8>> {
    let span = (MAX - MIN) as usize + 1;
    let mut digits = 1;
    let mut room = span;
    while n * 5 > room * 4 {
        digits += 1;
        room *= span;
    }
    (0..n)
        .map(|i| {
            let mut v = (2 * i + 1) * room / (2 * n);
            let mut k = vec![0; digits];
            for d in k.iter_mut().rev() {
                *d = MIN + (v % span) as u8;
                v /= span;
            }
            k
        })
        .collect()
}

/// A key above `lo` (None: any) and below `hi` (None: any). Next to its neighbour at either end
/// of the type, so that values added one after another make a key a digit longer every couple of
/// hundred of them; half way elsewhere.
pub fn key_between(lo: Option<&[u8]>, hi: Option<&[u8]>) -> Vec<u8> {
    let (first, last) = (lo.is_none(), hi.is_none());
    // (What the digits so far still equal; past a difference that side bounds no more.)
    let (mut lo, mut hi) = (lo, hi);
    let mut out = Vec::new();
    loop {
        let i = out.len();
        let l = lo.and_then(|k| k.get(i)).copied().unwrap_or(0);
        let h = hi.map_or(MAX + 1, |k| k.get(i).copied().unwrap_or(0));
        debug_assert!(l <= h && h > 0, "order keys out of order");
        if l == h {
            out.push(l);
            continue;
        }
        let least = (l + 1).max(MIN);
        if least < h {
            out.push(match (first, last) {
                (false, true) => least,
                (true, false) => h - 1,
                _ => (((l as u16 + h as u16) / 2) as u8).max(least),
            });
            return out;
        }
        // No digit between them to end on: above `lo` by the digits after its own, or below
        // `hi` by those after a 1.
        if l > 0 {
            out.push(l);
            hi = None;
        } else {
            out.push(1);
            lo = None;
            if h > 1 {
                hi = None;
            }
        }
    }
}

/// `v` of type `ty` with label `old` of enum `oid` renamed to `new` wherever it is in it; None
/// when it isn't.
pub fn relabel(v: &Value, ty: &crate::types::DataType, oid: u32, old: &str, new: &str) -> Option<Value> {
    use crate::types::DataType as T;
    let range = |r: &crate::types::range::Range, sub: &T| {
        let bound = |b: &Option<Value>| b.as_ref().and_then(|v| relabel(v, sub, oid, old, new));
        let (l, u) = (bound(&r.lower), bound(&r.upper));
        (l.is_some() || u.is_some()).then(|| {
            let mut r = r.clone();
            r.lower = l.or(r.lower);
            r.upper = u.or(r.upper);
            r
        })
    };
    let each = |items: &[Value], ty: &dyn Fn(usize) -> Option<T>| {
        let mut out: Option<Vec<Value>> = None;
        for (i, x) in items.iter().enumerate() {
            if let Some(t) = ty(i)
                && let Some(n) = relabel(x, &t, oid, old, new)
            {
                out.get_or_insert_with(|| items.to_vec())[i] = n;
            }
        }
        out
    };
    match (v, ty) {
        (Value::Text(s), T::Enum(o, ..)) => (*o == oid && &**s == old).then(|| Value::text(new)),
        (Value::Array(a), T::Array(e)) => each(&a.items, &|_| Some((**e).clone())).map(|items| {
            let mut a = (**a).clone();
            a.items = items;
            Value::Array(Arc::new(a))
        }),
        (Value::Record(r), T::Row(rt)) => {
            each(r, &|i| rt.fields.get(i).map(|f| f.1.clone())).map(|items| Value::Record(Arc::new(items)))
        }
        (Value::Range(r), T::Range(rt)) => range(r, &rt.subtype).map(|r| Value::Range(Arc::new(r))),
        (Value::Multirange(m), T::Multirange(rt)) => {
            let mut out: Option<Vec<_>> = None;
            for (i, r) in m.iter().enumerate() {
                if let Some(n) = range(r, &rt.subtype) {
                    out.get_or_insert_with(|| m.to_vec())[i] = n;
                }
            }
            out.map(|m| Value::Multirange(Arc::new(m)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legal(k: &[u8]) {
        assert!(!k.is_empty() && k.iter().all(|d| (1..=MAX).contains(d)) && *k.last().unwrap() >= MIN, "{k:?}");
    }

    /// The keys indexes hold: these never change.
    #[test]
    fn initial_keys_are_fixed() {
        assert_eq!(initial_keys(0), Vec::<Vec<u8>>::new());
        assert_eq!(initial_keys(1), [[128]]);
        assert_eq!(initial_keys(3), [[44], [128], [212]]);
        assert_eq!(initial_keys(5), [[27], [77], [128], [179], [229]]);
        assert_eq!(initial_keys(203)[..2], [[2, 159], [3, 221]]);
        for n in [1, 2, 7, 202, 203, 5000, 60_000] {
            let k = initial_keys(n);
            k.iter().for_each(|k| legal(k));
            assert!(k.windows(2).all(|w| w[0] < w[1]), "{n}");
        }
    }

    /// A key fits between any two, however often one is put there.
    #[test]
    fn keys_between() {
        let mut state = 7u64;
        let mut rnd = |n: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as usize % n
        };
        // (Anywhere; always last; always first; always in one gap, from either side.)
        for how in 0..5 {
            let mut keys = initial_keys(if how == 0 { 0 } else { 3 });
            for i in 0..1500 {
                let at = match how {
                    0 => rnd(keys.len() + 1),
                    1 => keys.len(),
                    2 => 0,
                    3 => 1,
                    _ => i + 1,
                };
                let k = key_between(at.checked_sub(1).map(|i| &keys[i][..]), keys.get(at).map(|k| &k[..]));
                legal(&k);
                keys.insert(at, k);
                assert!(at == 0 || keys[at - 1] < keys[at], "{how} {i}: {:?} {:?}", keys[at - 1], keys[at]);
                assert!(at + 1 == keys.len() || keys[at] < keys[at + 1], "{how} {i}: {:?} {:?}", keys[at], keys[at + 1]);
            }
            let longest = keys.iter().map(Vec::len).max().unwrap();
            assert!(longest < if how < 3 { 40 } else { 260 }, "{how}: {longest}");
        }
    }
}
