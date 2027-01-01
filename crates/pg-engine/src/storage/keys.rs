//! Order-preserving key encoding: comparing encoded bytes gives the btree order of the values.
//! NULL sorts last (as in Postgres's default `NULLS LAST` for ascending order); a descending
//! column inverts every byte of its encoding, which also puts NULLs first, matching `DESC`.

use crate::types::Value;
use crate::types::json::Jsonb;
use crate::types::numeric::Numeric;

const NULL: u8 = 0xFF;
const BOOL: u8 = 0x10;
const INT: u8 = 0x20;
const FLOAT: u8 = 0x30;
const NUM_NEG_INF: u8 = 0x40;
const NUM_NEG: u8 = 0x41;
const NUM_ZERO: u8 = 0x42;
const NUM_POS: u8 = 0x43;
const NUM_POS_INF: u8 = 0x44;
const NUM_NAN: u8 = 0x45;
const BYTES: u8 = 0x50;
const INTERVAL: u8 = 0x70;
const UUID: u8 = 0x80;
const OTHER: u8 = 0x90;
const ARRAY: u8 = 0xA0;
const ARRAY_END: u8 = 0x01;
const RANGE: u8 = 0xB0;
const MULTIRANGE: u8 = 0xB1;
const GEO: u8 = 0xB2;
const TSVECTOR: u8 = 0xB3;
const TSQUERY: u8 = 0xB4;
const EXT: u8 = 0xB5;

pub fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

pub fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

/// `encode_value` of an integer `v` ascending (an int2, int4, int8 or date value's key),
/// without a `Value`: an index build's keys read from the stored rows.
#[inline]
pub fn put_int_key(out: &mut Vec<u8>, v: i64) {
    let mut k = [INT; 9];
    k[1..].copy_from_slice(&((v as u64) ^ (1 << 63)).to_be_bytes());
    out.extend_from_slice(&k);
}

fn put_i64(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(&((v as u64) ^ (1 << 63)).to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    for &c in b {
        if c == 0 {
            out.extend_from_slice(&[0x00, 0xFF]);
        } else {
            out.push(c);
        }
    }
    out.extend_from_slice(&[0x00, 0x01]);
}

fn put_f64(out: &mut Vec<u8>, f: f64) {
    let f = if f == 0.0 { 0.0 } else { f };
    let bits = if f.is_nan() {
        u64::MAX
    } else {
        let b = f.to_bits();
        if b & (1 << 63) != 0 {
            !b
        } else {
            b | (1 << 63)
        }
    };
    out.extend_from_slice(&bits.to_be_bytes());
}

fn put_numeric(out: &mut Vec<u8>, n: &Numeric) {
    match n {
        Numeric::NaN => out.push(NUM_NAN),
        Numeric::PosInf => out.push(NUM_POS_INF),
        Numeric::NegInf => out.push(NUM_NEG_INF),
        Numeric::Finite { int, scale } => {
            if int.is_zero() {
                out.push(NUM_ZERO);
                return;
            }
            let neg = int.is_negative();
            let digits = int.abs().to_string();
            let digits = digits.trim_end_matches('0');
            // Exponent of the leading digit.
            let exp = int.abs().to_string().len() as i64 - 1 - *scale as i64;
            let start = out.len();
            out.push(if neg { NUM_NEG } else { NUM_POS });
            out.extend_from_slice(&((exp as i32 as u32) ^ (1 << 31)).to_be_bytes());
            for d in digits.bytes() {
                out.push(d - b'0' + 1);
            }
            out.push(0);
            if neg {
                for b in &mut out[start + 1..] {
                    *b = !*b;
                }
            }
        }
    }
}

thread_local! {
    /// Encode index keys as before index key format 1 (`Catalog::index_key_format`), which
    /// put a NULL where the column's direction alone says: for testing the upgrade.
    static LEGACY_INDEX_KEYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this thread runs in `with_legacy_index_keys`.
pub fn legacy_index_keys() -> bool {
    LEGACY_INDEX_KEYS.with(|l| l.get())
}

/// Run `f` encoding index keys the legacy way (format 0), on this thread; partition keys and
/// bounds compare as before format 5 too.
#[doc(hidden)]
pub fn with_legacy_index_keys<R>(f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&LEGACY_INDEX_KEYS, true, "keys::LEGACY_INDEX_KEYS");
    f()
}

/// The index key format this build writes (`Catalog::index_key_format`): 1 places a NULL
/// as its column's NULLS FIRST / LAST says; 2 keys strings under a collation that doesn't
/// sort by bytes by its sort keys (`KeyColl`); 3 keys composite values' fields so too, each
/// under its own collation (`Collation::record`); 4 keys bpchar strings without their
/// trailing spaces under a collation that sorts by bytes too (`KeyColl::trims_only`), as
/// bpcharcmp compares them; 5 keys an enum's labels by their order keys, bare and inside a
/// composite, an array or a range (`Collation::enumeration`), bpchar values inside one without
/// their trailing spaces (`Collation::blank_trimmed`), the strings of a range inside one under
/// its subtype's collation, jsonb in jsonb_cmp's order (`put_jsonb`), and an array's dimensions
/// and lower bounds after its elements (`put_shape`: `{1,2}` and `[2:3]={1,2}` shared a key);
/// 6 keys a GiST index's strings under a nondeterministic collation by its sort keys, and what an expression or a predicate compares inside it compares
/// under the collation PostgreSQL derives (a simple CASE's operand, a SQL function's parameters);
/// 7 the same of what a function gives: under the collation of the domain it is declared to return, a set-returning one in a select
/// list under its arguments' (`Engine::results_recollated`);
/// 8 keys a column by a made operator class over a type's own comparison function as the type's own class does (`Catalog::class_keys`), not by the bytes;
/// and it says format 7 again, whose rules grew after databases had been opened with it (no build with format 7 was shipped): everything since 6 is built again.
pub const INDEX_KEY_FORMAT: u32 = 8;

thread_local! {
    /// Store tables with a primary key the way builds before storage format 1
    /// (`Catalog::storage_format`) did, rows keyed by the key's values (a deferrable one's
    /// too): for testing the upgrade.
    static LEGACY_PK_STORAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` storing new primary-keyed tables the legacy way (format 0), on this thread.
#[doc(hidden)]
pub fn with_legacy_pk_storage<R>(f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&LEGACY_PK_STORAGE, true, "keys::LEGACY_PK_STORAGE");
    f()
}

/// The table storage format this build writes (`Catalog::storage_format`): 1 stores every
/// table's rows under a hidden row id (heap order), a primary key being an index of its own.
pub const STORAGE_FORMAT: u32 = 1;

/// Whether a new primary key keys its table's rows (index id 0) rather than having entries
/// of its own: only in the legacy layout.
pub fn primary_key_keys_rows() -> bool {
    LEGACY_PK_STORAGE.with(|l| l.get())
}

/// An index column's value: as `encode_value`, a NULL placed first or last in key order as
/// the column's NULLS FIRST / LAST says (the plain encoding puts it last ascending, first
/// descending); strings under `kc`, the column's collation when it doesn't sort by bytes.
pub fn encode_index_value(out: &mut Vec<u8>, v: &Value, desc: bool, nulls_first: bool, kc: Option<&KeyColl>) {
    let legacy = legacy_index_keys;
    if v.is_null() && nulls_first != desc && !legacy() {
        out.push(if desc { NULL } else { !NULL });
        return;
    }
    match kc {
        Some(kc) if !legacy() => {
            let start = out.len();
            encode_collated(out, v, kc);
            if desc {
                for b in &mut out[start..] {
                    *b = !*b;
                }
            }
        }
        _ => encode_value(out, v, desc),
    }
}

/// `encode_index_value` of a non-NULL integer `v` (int2 / int4 / int8, as `Value::Int8` of
/// it): its tag and its 8 bytes, all of them inverted for a descending column. In line, for
/// a bulk DELETE's index keys made from the stored rows (`exec::dml::BulkDels`).
#[inline(always)]
pub fn encode_index_int(out: &mut Vec<u8>, v: i64, desc: bool) {
    let mut b = [0u8; 9];
    b[0] = INT;
    b[1..].copy_from_slice(&((v as u64) ^ (1 << 63)).to_be_bytes());
    if desc {
        for x in &mut b {
            *x = !*x;
        }
    }
    out.extend_from_slice(&b);
}

/// How an index column's strings are keyed when its collation doesn't sort by bytes (ICU)
/// or is nondeterministic: by the collation's sort keys, which compare as the collation
/// does (`varstr_cmp`), then, deterministic, by their bytes. Index key format 2.
#[derive(Clone, Debug)]
pub struct KeyColl {
    pub coll: std::sync::Arc<crate::types::collation::Collation>,
    /// bpchar: trailing spaces don't count (bpcharcmp).
    pub bpchar: bool,
}

impl KeyColl {
    /// A bpchar key under a collation that sorts by bytes (index key format 4): its string
    /// without trailing spaces, by its bytes, nothing else. A key without trailing spaces is
    /// keyed as without a `KeyColl`.
    pub fn trims_only(&self) -> bool {
        self.bpchar && self.coll.bytewise() && self.coll.deterministic && self.coll.fields.is_none()
    }

    /// The key of a string: its sort key where the collation has one (without ICU's
    /// terminating 0), then its bytes; an enum's label, its order key (`Collation::index_key`).
    pub fn put(&self, out: &mut Vec<u8>, s: &str) {
        let s = if self.bpchar { s.trim_end_matches(' ') } else { s };
        self.coll.index_key(s, &mut |part| put_bytes(out, part));
    }
}

/// An array's dimensions after its elements (index key format 5), as `ArrayValue::cmp_shape`
/// orders them. One dimension from 1, nearly every array, takes two bytes.
fn put_shape(out: &mut Vec<u8>, a: &crate::types::array::ArrayValue) {
    out.push(a.dims.len() as u8);
    let bound = |out: &mut Vec<u8>, lb: i32| put_u32(out, (lb as u32) ^ (1 << 31));
    match a.dims.as_slice() {
        // (Its length is its number of elements.)
        &[(_, lb)] => {
            out.push(match lb.cmp(&1) {
                std::cmp::Ordering::Less => 1,
                std::cmp::Ordering::Equal => 2,
                std::cmp::Ordering::Greater => 3,
            });
            if lb != 1 {
                bound(out, lb);
            }
        }
        dims => {
            dims.iter().for_each(|d| put_u32(out, d.0 as u32));
            dims.iter().for_each(|d| bound(out, d.1));
        }
    }
}

/// `encode_value` (ascending) with strings, also an array's elements, a range's bounds and
/// a citext's, keyed under `kc`.
fn encode_collated(out: &mut Vec<u8>, v: &Value, kc: &KeyColl) {
    match v {
        Value::Text(s) => {
            out.push(BYTES);
            kc.put(out, s);
        }
        Value::Ext(k, b) if *k == crate::ext::types::CITEXT => {
            out.push(EXT);
            out.extend_from_slice(&k.to_be_bytes());
            let l = crate::ext::types::canon(*k, b);
            kc.put(out, &String::from_utf8_lossy(&l));
        }
        Value::Array(a) => {
            out.push(ARRAY);
            for item in &a.items {
                encode_collated(out, item, kc);
            }
            out.push(ARRAY_END);
            put_shape(out, a);
        }
        // A composite's fields under their collations, as `encode_value` lays a record out.
        Value::Record(items) if let Some(f) = &kc.coll.fields => {
            out.push(ARRAY);
            for (i, item) in items.iter().enumerate() {
                match f.get(i).and_then(Option::as_ref) {
                    Some(c) => encode_collated(out, item, &KeyColl { coll: c.clone(), bpchar: false }),
                    None => encode_value(out, item, false),
                }
            }
            out.push(ARRAY_END);
        }
        Value::Range(r) => encode_range(out, r, Some(kc)),
        Value::Multirange(m) => {
            out.push(MULTIRANGE);
            for r in m.iter() {
                encode_range(out, r, Some(kc));
            }
            out.push(ARRAY_END);
        }
        v => encode_value(out, v, false),
    }
}

/// Append the ordered encoding of `v`.
pub fn encode_value(out: &mut Vec<u8>, v: &Value, desc: bool) {
    let start = out.len();
    match v {
        Value::Null => out.push(NULL),
        Value::Bool(b) => {
            out.push(BOOL);
            out.push(*b as u8);
        }
        Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Oid(_) | Value::Char(_) => {
            out.push(INT);
            put_i64(out, v.as_i64().unwrap());
        }
        Value::Date(d) => {
            out.push(INT);
            put_i64(out, *d as i64);
        }
        Value::Time(t) | Value::Timestamp(t) | Value::Timestamptz(t) | Value::Money(t) => {
            out.push(INT);
            put_i64(out, *t);
        }
        Value::Timetz(t, z) => {
            out.push(INT);
            put_i64(out, t + *z as i64 * 1_000_000);
            put_i64(out, *z as i64);
        }
        Value::PgLsn(l) | Value::Xid8(l) => {
            out.push(INT);
            put_u64(out, *l);
        }
        Value::Snapshot(s) => {
            out.push(BYTES);
            put_bytes(out, s.format().as_bytes());
        }
        Value::Float4(_) | Value::Float8(_) => {
            out.push(FLOAT);
            put_f64(out, v.as_f64().unwrap());
        }
        Value::Numeric(n) => put_numeric(out, n),
        Value::Text(s) | Value::Json(s) => {
            out.push(BYTES);
            put_bytes(out, s.as_bytes());
        }
        Value::Bytea(b) => {
            out.push(BYTES);
            put_bytes(out, b);
        }
        Value::Interval(i) => {
            out.push(INTERVAL);
            let k = i.cmp_key();
            out.extend_from_slice(&((k as u128) ^ (1 << 127)).to_be_bytes());
        }
        Value::Uuid(u) => {
            out.push(UUID);
            out.extend_from_slice(&u.to_be_bytes());
        }
        Value::Jsonb(j) => {
            out.push(OTHER);
            if legacy_index_keys() {
                put_bytes(out, j.to_string().as_bytes());
            } else {
                put_jsonb(out, j);
            }
        }
        Value::Array(a) => {
            out.push(ARRAY);
            for item in &a.items {
                encode_value(out, item, false);
            }
            out.push(ARRAY_END);
            if !legacy_index_keys() {
                put_shape(out, a);
            }
        }
        Value::Record(items) => {
            out.push(ARRAY);
            for item in items.iter() {
                encode_value(out, item, false);
            }
            out.push(ARRAY_END);
        }
        Value::Bits(len, b) => {
            out.push(BYTES);
            put_bytes(out, b);
            put_u32(out, *len);
        }
        // Postgres's order: family, the prefix bits (a shorter prefix sorts first on a tie),
        // then the whole address. Prefix bits are 2-bit symbols 01/10 ended by 00.
        Value::Inet(a, m) => {
            out.push(BYTES);
            out.push(a.len() as u8);
            let bit = |i: usize| a[i / 8] & (0x80 >> (i % 8)) != 0;
            let syms: Vec<u8> = (0..*m as usize)
                .map(|i| if bit(i) { 2 } else { 1 })
                .chain([0])
                .collect();
            for chunk in syms.chunks(4) {
                out.push(
                    chunk
                        .iter()
                        .enumerate()
                        .fold(0, |b, (j, s)| b | s << (6 - 2 * j)),
                );
            }
            out.extend_from_slice(a);
        }
        Value::Macaddr(m) => {
            out.push(BYTES);
            out.extend_from_slice(m);
        }
        Value::Macaddr8(m) => {
            out.push(BYTES);
            out.extend_from_slice(m);
        }
        Value::Tid(b, o) => {
            out.push(INT);
            put_u64(out, ((*b as u64) << 16) | *o as u64);
        }
        Value::Range(r) => encode_range(out, r, None),
        Value::Multirange(m) => {
            out.push(MULTIRANGE);
            for r in m.iter() {
                encode_range(out, r, None);
            }
            out.push(ARRAY_END);
        }
        Value::TsVector(v) => {
            out.push(TSVECTOR);
            crate::types::tsearch::tsvector_key(v, out);
        }
        // An extension's native type: its own order-preserving key.
        Value::Ext(k, b) => {
            out.push(EXT);
            out.extend_from_slice(&k.to_be_bytes());
            crate::ext::types::key(*k, b, out);
        }
        Value::TsQuery(q) => {
            out.push(TSQUERY);
            crate::types::tsearch::tsquery_key(q, out);
        }
        // Geometric values have no btree order: any stable one will do.
        Value::Geo(g) => {
            out.push(GEO);
            out.push(g.kind() * 2 + g.is_closed_path() as u8);
            for f in g.floats() {
                put_f64(out, f);
            }
        }
    }
    if desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// Ranges order as `range_cmp`: empty first, then by lower bound (unbounded, then inclusive
/// before exclusive at the same value), then by upper bound (exclusive before inclusive,
/// unbounded last).
/// A jsonb value in jsonb_cmp's order (index key format 5, `json::compare`), the same for equal
/// ones (1 and 1.0).
fn put_jsonb(out: &mut Vec<u8>, j: &Jsonb) {
    match j {
        // (A scalar at the top is stored as an array of one, which an empty array is below and
        // any other array above.)
        Jsonb::Array(a) if a.is_empty() => out.push(JSONB_EMPTY),
        j => put_jsonb_inner(out, j),
    }
}

fn put_jsonb_inner(out: &mut Vec<u8>, j: &Jsonb) {
    crate::stack::grow(|| put_jsonb_here(out, j))
}

const JSONB_EMPTY: u8 = 0x01;

fn put_jsonb_here(out: &mut Vec<u8>, j: &Jsonb) {
    // (varstr_cmp under the database's default collation.)
    let string = |out: &mut Vec<u8>, s: &str| match crate::types::collation::default_unless_bytewise() {
        Some(c) => c.index_key(s, &mut |part| put_bytes(out, part)),
        None => put_bytes(out, s.as_bytes()),
    };
    match j {
        Jsonb::Null => out.push(0x02),
        Jsonb::String(s) => {
            out.push(0x03);
            string(out, s);
        }
        Jsonb::Number(n) => {
            out.push(0x04);
            put_numeric(out, n);
        }
        Jsonb::Bool(b) => out.extend_from_slice(&[0x05, *b as u8]),
        // (By length first.)
        Jsonb::Array(a) => {
            out.push(0x10);
            put_u32(out, a.len() as u32);
            for x in a {
                put_jsonb_inner(out, x);
            }
        }
        Jsonb::Object(o) => {
            out.push(0x11);
            put_u32(out, o.len() as u32);
            for (k, v) in o {
                string(out, k);
                put_jsonb_inner(out, v);
            }
        }
    }
}

fn encode_range(out: &mut Vec<u8>, r: &crate::types::range::Range, kc: Option<&KeyColl>) {
    let bound = |out: &mut Vec<u8>, v: &Value| match kc {
        Some(kc) => encode_collated(out, v, kc),
        None => encode_value(out, v, false),
    };
    out.push(RANGE);
    if r.empty {
        out.push(0);
        return;
    }
    out.push(1);
    match &r.lower {
        None => out.push(0),
        Some(v) => {
            out.push(1);
            bound(out, v);
            out.push(if r.lower_inc { 0 } else { 1 });
        }
    }
    match &r.upper {
        Some(v) => {
            out.push(0);
            bound(out, v);
            out.push(if r.upper_inc { 1 } else { 0 });
        }
        None => out.push(1),
    }
}

/// Key prefix for an index of a table: `table_oid | index_id`.
/// The row id of a data key of a table keyed by row ids (`scan::data_key`: the table's prefix
/// and an int8); None for any other key.
pub fn rowid_of(key: &[u8]) -> Option<i64> {
    if key.len() != 17 || key[8] != INT {
        return None;
    }
    Some((u64::from_be_bytes(key[9..17].try_into().ok()?) ^ (1 << 63)) as i64)
}

pub fn index_prefix(table: u32, index: u32) -> Vec<u8> {
    let mut k = Vec::with_capacity(32);
    put_u32(&mut k, table);
    put_u32(&mut k, index);
    k
}

/// The smallest key greater than every key starting with `prefix`.
pub fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.last_mut() {
        if *last < 0xFF {
            *last += 1;
            return end;
        }
        end.pop();
    }
    vec![0xFF; prefix.len() + 1]
}

/// The value `encode_index_value` encoded at `*pos` for a column of type `ty`, moving `pos`
/// past it, for the types whose encoding gives the stored value back exactly (an
/// index-only scan reads them from the entry); None for any other type (or bad bytes).
/// A key of one integer column after its 8-byte prefix, ascending (as `decode_index_value`
/// reads an `Int8` from byte 8 to the end): the value's 8 stored bytes as a number, which
/// orders as the keys do among keys of one prefix. None: a key of another shape.
#[inline(always)]
pub fn int_key_tail(k: &[u8]) -> Option<u64> {
    match k {
        [_, _, _, _, _, _, _, _, INT, t @ ..] => Some(u64::from_be_bytes(<[u8; 8]>::try_from(t).ok()?)),
        _ => None,
    }
}

/// `decode_index_value` of a column keyed under collation `kc`: its string follows its sort key where the collation
/// is deterministic (`KeyColl::put`).
pub fn decode_index_key(b: &[u8], pos: &mut usize, ty: &crate::types::DataType, desc: bool, kc: Option<&KeyColl>) -> Option<Value> {
    use crate::types::DataType as T;
    let Some(kc) = kc.filter(|k| !k.trims_only()) else { return decode_index_value(b, pos, ty, desc) };
    let first = *b.get(*pos)?;
    if first == 0x00 || first == 0xFF {
        return decode_index_value(b, pos, ty, desc);
    }
    if !matches!(ty, T::Text | T::Varchar(_) | T::Name) || !kc.coll.deterministic || kc.coll.fields.is_some() {
        return None;
    }
    let mut at = *pos;
    let flip = if desc { 0xFF } else { 0 };
    if first ^ flip != BYTES {
        return None;
    }
    at += 1;
    // (Its sort key, then the string itself.)
    unput_bytes(b, &mut at, flip)?;
    let s = unput_bytes(b, &mut at, flip)?;
    *pos = at;
    Some(Value::Text(std::sync::Arc::from(String::from_utf8(s).ok()?)))
}

/// What `put_bytes` wrote at `p`: a 0 byte as 0 0xFF, the end as 0 1.
fn unput_bytes(b: &[u8], p: &mut usize, flip: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let c = *b.get(*p)? ^ flip;
        *p += 1;
        if c != 0 {
            out.push(c);
            continue;
        }
        let end = *b.get(*p)? ^ flip;
        *p += 1;
        match end {
            0xFF => out.push(0),
            0x01 => return Some(out),
            _ => return None,
        }
    }
}

/// The numeric a key has at `pos` (`put_numeric`), moved past it: equal to the one stored, its
/// display scale the smallest that holds it. None: another value's key, or one of more digits
/// than are worth making.
pub fn decode_numeric_key(b: &[u8], pos: &mut usize, desc: bool) -> Option<Value> {
    let flip = if desc { 0xFF } else { 0 };
    let first = *b.get(*pos)?;
    if first == 0x00 || first == 0xFF {
        *pos += 1;
        return Some(Value::Null);
    }
    let mut p = *pos + 1;
    let n = match first ^ flip {
        NUM_NAN => Numeric::NaN,
        NUM_POS_INF => Numeric::PosInf,
        NUM_NEG_INF => Numeric::NegInf,
        NUM_ZERO => Numeric::zero(),
        tag @ (NUM_POS | NUM_NEG) => {
            let flip = if tag == NUM_NEG { !flip } else { flip };
            let e: [u8; 4] = b.get(p..p + 4)?.try_into().ok()?;
            let exp = (u32::from_be_bytes(e.map(|x| x ^ flip)) ^ (1 << 31)) as i32;
            p += 4;
            // (Its digits without trailing zeros, each one more than it is; a 0 ends them.)
            let mut digits = String::new();
            loop {
                let d = *b.get(p)? ^ flip;
                p += 1;
                match d {
                    0 => break,
                    1..=10 => digits.push((b'0' + d - 1) as char),
                    _ => return None,
                }
            }
            let scale = digits.len() as i64 - 1 - exp as i64;
            if digits.is_empty() || !(-1000..=20_000).contains(&scale) {
                return None;
            }
            digits.extend(std::iter::repeat_n('0', (-scale).max(0) as usize));
            let whole: Numeric = digits.parse().ok()?;
            let Numeric::Finite { int, .. } = whole else { return None };
            let n = Numeric::from_parts(int, scale.max(0) as u32);
            if tag == NUM_NEG { n.neg() } else { n }
        }
        _ => return None,
    };
    *pos = p;
    Some(Value::numeric(n))
}

pub fn decode_index_value(
    b: &[u8],
    pos: &mut usize,
    ty: &crate::types::DataType,
    desc: bool,
) -> Option<Value> {
    use crate::types::DataType as T;
    let flip = if desc { 0xFF } else { 0 };
    let first = *b.get(*pos)?;
    // NULL is 0xFF, inverted when descending, or the other one where NULLS FIRST / LAST
    // moves it (no tag is either).
    if first == 0x00 || first == 0xFF {
        *pos += 1;
        return Some(Value::Null);
    }
    let tag = first ^ flip;
    let mut p = *pos + 1;
    let fixed = |p: &mut usize, n: usize| -> Option<Vec<u8>> {
        let s = b.get(*p..*p + n)?;
        *p += n;
        Some(s.iter().map(|x| x ^ flip).collect())
    };
    let v = match (tag, ty) {
        (BOOL, T::Bool) => Value::Bool(fixed(&mut p, 1)?[0] != 0),
        (INT, T::Int2 | T::Int4 | T::Int8 | T::Oid | T::Date | T::Timestamp(_) | T::Timestamptz(_)) => {
            let raw = u64::from_be_bytes(fixed(&mut p, 8)?.try_into().ok()?);
            let i = (raw ^ (1 << 63)) as i64;
            match ty {
                T::Int2 => Value::Int2(i16::try_from(i).ok()?),
                T::Int4 => Value::Int4(i32::try_from(i).ok()?),
                T::Int8 => Value::Int8(i),
                T::Oid => Value::Oid(u32::try_from(i).ok()?),
                T::Date => Value::Date(i32::try_from(i).ok()?),
                T::Timestamp(_) => Value::Timestamp(i),
                _ => Value::Timestamptz(i),
            }
        }
        (UUID, T::Uuid) => Value::Uuid(crate::types::Uuid128::from_be_bytes(fixed(&mut p, 16)?.try_into().ok()?)),
        (BYTES, T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name) => {
            let mut s = String::from_utf8(unput_bytes(b, &mut p, flip)?).ok()?;
            // (A char(n)'s key has no trailing spaces (index key format 4): its value is the
            // string padded to n characters again, as stored.)
            if let T::Bpchar(m) = ty
                && *m >= 5
            {
                let n = (*m - 4) as usize;
                let have = s.chars().count();
                s.extend(std::iter::repeat_n(' ', n.saturating_sub(have)));
            }
            Value::Text(std::sync::Arc::from(s))
        }
        _ => return None,
    };
    *pos = p;
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    fn enc(v: &Value) -> Vec<u8> {
        let mut o = Vec::new();
        encode_value(&mut o, v, false);
        o
    }

    #[test]
    fn order_matches_values() {
        let nums = [
            "-1e10", "-12.5", "-12.25", "-1", "-0.5", "0", "0.001", "0.5", "1", "1.2", "1.25",
            "12", "1e10",
        ];
        let vals: Vec<Value> = nums
            .iter()
            .map(|s| Value::numeric(s.parse().unwrap()))
            .collect();
        for w in vals.windows(2) {
            assert_eq!(
                enc(&w[0]).cmp(&enc(&w[1])),
                Ordering::Less,
                "{:?} < {:?}",
                w[0],
                w[1]
            );
        }
        assert_eq!(
            enc(&Value::numeric("1.50".parse().unwrap())),
            enc(&Value::numeric("1.5".parse().unwrap()))
        );
        let ints = [i64::MIN, -5, 0, 7, i64::MAX];
        for w in ints.windows(2) {
            assert!(enc(&Value::Int8(w[0])) < enc(&Value::Int8(w[1])));
        }
        let floats = [
            f64::NEG_INFINITY,
            -1.5,
            -0.0,
            0.0,
            1e-300,
            2.0,
            f64::INFINITY,
            f64::NAN,
        ];
        for w in floats.windows(2) {
            assert!(enc(&Value::Float8(w[0])) <= enc(&Value::Float8(w[1])));
        }
        let strs = ["", "a", "a\0", "ab", "b"];
        for w in strs.windows(2) {
            assert!(enc(&Value::text(w[0])) < enc(&Value::text(w[1])));
        }
        assert!(enc(&Value::Int4(5)) < enc(&Value::Null));
        // Composite keys: field boundaries are unambiguous.
        let mut a = enc(&Value::text("a"));
        a.extend(enc(&Value::text("b")));
        let mut b = enc(&Value::text("ab"));
        b.extend(enc(&Value::text("")));
        assert!(a < b);
    }

    #[test]
    fn numeric_keys_give_an_equal_number_back() {
        let of = |s: &str| Value::numeric(s.parse().unwrap());
        let mut all: Vec<Value> = ["0", "0.00", "1", "-1", "10", "1000000", "-1000", "1.50", "-1.50", "0.001", "-0.00012300", "123456789012345678901234567890.123456789", "99999999999999999999999999999999999999999999", "1e30", "-1e-30"].map(of).to_vec();
        all.extend([Numeric::NaN, Numeric::PosInf, Numeric::NegInf].map(Value::numeric));
        for v in &all {
            for desc in [false, true] {
                let mut k = Vec::new();
                encode_value(&mut k, v, desc);
                let end = k.len();
                encode_value(&mut k, &Value::Int4(7), desc);
                let mut at = 0;
                let back = decode_numeric_key(&k, &mut at, desc).unwrap();
                assert_eq!((back.cmp_total(v), at), (Ordering::Equal, end), "{v:?}, {desc}");
                assert!((0..end).all(|n| decode_numeric_key(&k[..n], &mut 0, desc).is_none()), "{v:?} cut short");
            }
        }
        assert!(decode_numeric_key(&enc(&Value::Int4(7)), &mut 0, false).is_none());
    }

    #[test]
    fn index_values_decode() {
        use crate::types::DataType as T;
        let cases = [
            (Value::Int4(-7), T::Int4),
            (Value::Int4(i32::MAX), T::Int4),
            (Value::Int2(3), T::Int2),
            (Value::Int8(i64::MIN), T::Int8),
            (Value::Oid(4_000_000_000), T::Oid),
            (Value::Bool(true), T::Bool),
            (Value::Date(-12), T::Date),
            (Value::Timestamp(1_234_567), T::Timestamp(-1)),
            (Value::Timestamptz(-9), T::Timestamptz(-1)),
            (Value::Uuid(crate::types::Uuid128::new(0x0123_4567_89ab_cdef_0011_2233_4455_6677)), T::Uuid),
            (Value::text(""), T::Text),
            (Value::text("a\0b\u{ff}é"), T::Varchar(14)),
            (Value::Null, T::Int4),
            (Value::Null, T::Text),
        ];
        for desc in [false, true] {
            for nulls_first in [false, true] {
                // Two columns in a row, then the data key's suffix.
                for (v, ty) in &cases {
                    let mut k = vec![0u8; 8];
                    encode_index_value(&mut k, v, desc, nulls_first, None);
                    encode_index_value(&mut k, &Value::Int4(5), desc, nulls_first, None);
                    k.extend_from_slice(&[0x20, 1, 2, 3]);
                    let mut pos = 8;
                    let got = decode_index_value(&k, &mut pos, ty, desc);
                    assert_eq!(got.as_ref(), Some(v), "{v:?} desc {desc} nulls first {nulls_first}");
                    assert_eq!(
                        decode_index_value(&k, &mut pos, &T::Int4, desc),
                        Some(Value::Int4(5))
                    );
                    assert_eq!(&k[pos..], &[0x20, 1, 2, 3]);
                }
            }
        }
        // Types whose encoding loses something aren't decoded.
        let mut k = Vec::new();
        encode_value(&mut k, &Value::numeric("1.50".parse().unwrap()), false);
        assert_eq!(decode_index_value(&k, &mut 0, &T::Numeric(-1), false), None);
    }
}
