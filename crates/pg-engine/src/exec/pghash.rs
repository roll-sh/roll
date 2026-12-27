//! The orders Postgres's hash-based executor nodes put rows in: the 32-bit hash support
//! functions of the types' default hash operator classes (hashint4, hashtext,
//! hash_numeric, …), how hash keys combine (ExecBuildHash32Expr / ExecBuildHash32FromAttrs),
//! simplehash.h's open-addressing table (a HashAggregate's, a HashSetOp's groups come out
//! in its iteration order) and a hash join's bucket chains (nodeHash.c: tuples pushed onto
//! the front of their bucket's list, buckets doubled while building, dense chunks).

use crate::catalog::Catalog;
use crate::catalog::hashidx::{hash_bytes, hash_uint32};
use crate::types::{DataType, Value};

fn hash_int8(v: i64) -> u32 {
    let lo = v as u32;
    let hi = (v >> 32) as u32;
    hash_uint32(lo ^ if v >= 0 { hi } else { !hi })
}

fn hash_float8(d: f64) -> u32 {
    if d == 0.0 {
        0
    } else if d.is_nan() {
        hash_bytes(&f64::NAN.to_le_bytes())
    } else {
        hash_bytes(&d.to_le_bytes())
    }
}

/// hash_numeric: the base-10000 digits without leading / trailing zeros, XOR the weight.
fn hash_numeric(n: &crate::types::numeric::Numeric) -> u32 {
    match n {
        crate::types::numeric::Numeric::Finite { int, scale } => {
            if let Some(h) = hash_numeric_small(int, *scale) {
                return h;
            }
            let (digits, weight) = crate::types::binary::numeric_digits(int, *scale);
            if digits.is_empty() {
                return u32::MAX;
            }
            let bytes: Vec<u8> = digits.iter().flat_map(|d| d.to_le_bytes()).collect();
            hash_bytes(&bytes) ^ (weight as i32 as u32)
        }
        _ => 0,
    }
}

/// `hash_numeric` of a value whose digits fit in a u64 at a scale of up to 16, without
/// allocating (`numeric_digits` makes its base-10000 digits in vectors: a hash join on a
/// numeric key hashed every row so). None: another value.
fn hash_numeric_small(int: &crate::types::decint::DecInt, scale: u32) -> Option<u32> {
    let v = u64::try_from(int.to_i128()?.unsigned_abs()).ok()?;
    let pad = (4 - scale % 4) % 4;
    if scale + pad > 16 || v > u64::MAX / 1000 {
        return None;
    }
    if v == 0 {
        return Some(u32::MAX);
    }
    // Base-10000 digits of v * 10^pad, least significant first.
    let mut x = v * 10u64.pow(pad);
    let mut g = [0u16; 6];
    let mut n = 0;
    while x > 0 {
        g[n] = (x % 10_000) as u16;
        x /= 10_000;
        n += 1;
    }
    let weight = n as i64 - ((scale + pad) / 4) as i64 - 1;
    // (Trailing zero digits stripped; the most significant one isn't zero.)
    let lo = g[..n].iter().position(|&d| d != 0)?;
    let mut bytes = [0u8; 12];
    let mut len = 0;
    for &d in g[lo..n].iter().rev() {
        bytes[len..len + 2].copy_from_slice(&(d as i16).to_le_bytes());
        len += 2;
    }
    Some(hash_bytes(&bytes[..len]) ^ (weight as i16 as i32 as u32))
}

/// jsonb_hash.
fn hash_jsonb(j: &crate::types::json::Jsonb) -> u32 {
    use crate::types::json::Jsonb as J;
    const ARRAY: u32 = 0x4000_0000;
    const OBJECT: u32 = 0x2000_0000;
    fn scalar(j: &J, hash: &mut u32) {
        let tmp = match j {
            J::Null => 1,
            J::String(s) => hash_bytes(s.as_bytes()),
            J::Number(n) => hash_numeric(n),
            J::Bool(b) => {
                if *b {
                    2
                } else {
                    4
                }
            }
            J::Array(_) | J::Object(_) => return walk(j, hash),
        };
        *hash = hash.rotate_left(1) ^ tmp;
    }
    fn walk(j: &J, hash: &mut u32) {
        crate::stack::grow(|| walk_here(j, hash))
    }
    fn walk_here(j: &J, hash: &mut u32) {
        match j {
            J::Array(items) => {
                *hash ^= ARRAY;
                items.iter().for_each(|v| scalar(v, hash));
            }
            J::Object(pairs) => {
                *hash ^= OBJECT;
                for (k, v) in pairs {
                    scalar(&J::String(k.clone()), hash);
                    scalar(v, hash);
                }
            }
            s => {
                *hash ^= ARRAY;
                scalar(s, hash);
            }
        }
    }
    match j {
        J::Array(v) if v.is_empty() => return 0,
        J::Object(v) if v.is_empty() => return 0,
        _ => {}
    }
    let mut hash = 0;
    walk(j, &mut hash);
    hash
}

/// A stand-in for a type Postgres can't hash (or that isn't modelled): stable, at least.
fn fallback(v: &Value) -> u32 {
    hash_bytes(format!("{v:?}").as_bytes())
}

/// The hash support function's value for a non-null `v` of type `ty` (the default hash
/// operator class's: hashint4, hashtext, hash_numeric, hash_array, …).
pub fn hash32(v: &Value, ty: &DataType, cat: Option<&Catalog>) -> u32 {
    let ty = match ty {
        DataType::Unknown => &DataType::Text,
        t => t,
    };
    match v {
        Value::Null => 0,
        Value::Bool(b) => hash_uint32(*b as u32),
        Value::Int2(x) => hash_uint32(*x as i32 as u32),
        Value::Int4(x) | Value::Date(x) => hash_uint32(*x as u32),
        Value::Int8(x) | Value::Timestamp(x) | Value::Timestamptz(x) | Value::Time(x) => {
            hash_int8(*x)
        }
        Value::Money(x) => hash_int8(*x),
        Value::PgLsn(x) | Value::Xid8(x) => hash_int8(*x as i64),
        Value::Oid(x) => hash_uint32(*x),
        Value::Char(c) => hash_uint32(*c as i8 as i32 as u32),
        Value::Float8(f) => hash_float8(*f),
        // hashfloat4 hashes the value widened to float8.
        Value::Float4(f) => hash_float8(*f as f64),
        Value::Numeric(n) => hash_numeric(n),
        Value::Uuid(u) => hash_bytes(&u.to_be_bytes()),
        Value::Text(s) => match ty {
            DataType::Bpchar(_) => hash_bytes(s.trim_end_matches(' ').as_bytes()),
            // hashenum: the label's pg_enum oid.
            DataType::Enum(oid, ..) => {
                let label = cat.and_then(|c| {
                    let e = c.enums.get(oid)?;
                    let i = e.labels.iter().position(|l| **l == **s)?;
                    Some(e.label_oid(i))
                });
                match label {
                    Some(o) => hash_uint32(o),
                    None => hash_bytes(s.as_bytes()),
                }
            }
            _ => hash_bytes(s.as_bytes()),
        },
        Value::Json(s) => hash_bytes(s.as_bytes()),
        Value::Bytea(b) => hash_bytes(b),
        Value::Macaddr(m) => hash_bytes(m),
        Value::Macaddr8(m) => hash_bytes(m),
        // hashinet: family, netmask length, then the address bytes.
        Value::Inet(addr, bits) => {
            let mut b = vec![if addr.len() == 4 { 2 } else { 3 }, *bits];
            b.extend_from_slice(addr);
            hash_bytes(&b)
        }
        // interval_hash: interval_cmp_value's span, its low 64 bits as an int8.
        Value::Interval(iv) => {
            let span = iv.micros as i128
                + (iv.months as i128 * 30 + iv.days as i128)
                    * crate::types::value::USECS_PER_DAY as i128;
            hash_int8(span as i64)
        }
        Value::Timetz(t, zone) => hash_int8(*t) ^ hash_uint32(*zone as u32),
        Value::Tid(block, off) => {
            let mut b = Vec::with_capacity(6);
            b.extend_from_slice(&((block >> 16) as u16).to_le_bytes());
            b.extend_from_slice(&(*block as u16).to_le_bytes());
            b.extend_from_slice(&off.to_le_bytes());
            hash_bytes(&b)
        }
        Value::Jsonb(j) => hash_jsonb(j),
        Value::Array(a) if matches!(ty, DataType::OidVector | DataType::Int2Vector) => {
            let b: Vec<u8> = if matches!(ty, DataType::Int2Vector) {
                a.items
                    .iter()
                    .flat_map(|v| (v.as_i64().unwrap_or(0) as i16).to_le_bytes())
                    .collect()
            } else {
                a.items
                    .iter()
                    .flat_map(|v| (v.as_i64().unwrap_or(0) as u32).to_le_bytes())
                    .collect()
            };
            hash_bytes(&b)
        }
        // hash_array: result * 31 + each element's hash (a NULL's is 0), from 1.
        Value::Array(a) => {
            let mut result: u32 = 1;
            for v in &a.items {
                let h = if v.is_null() {
                    0
                } else {
                    hash32(v, &a.elem, cat)
                };
                result = (result << 5).wrapping_sub(result).wrapping_add(h);
            }
            result
        }
        // hash_record: the same combination of the fields' hashes, from 0.
        Value::Record(fields) => {
            let types: Vec<DataType> = match ty {
                DataType::Row(rt) => rt.fields.iter().map(|f| f.1.clone()).collect(),
                _ => Vec::new(),
            };
            let mut result: u32 = 0;
            for (i, v) in fields.iter().enumerate() {
                let h = if v.is_null() {
                    0
                } else {
                    let t = types.get(i).cloned().unwrap_or_else(|| natural_type(v));
                    hash32(v, &t, cat)
                };
                result = (result << 5).wrapping_sub(result).wrapping_add(h);
            }
            result
        }
        // hash_range: the flags' hash, XOR the lower bound's, rotated, XOR the upper's.
        Value::Range(r) => {
            let sub = match ty {
                DataType::Range(rt) => rt.subtype.clone(),
                _ => r
                    .lower
                    .as_ref()
                    .or(r.upper.as_ref())
                    .map(natural_type)
                    .unwrap_or(DataType::Int4),
            };
            let mut flags: u32 = 0;
            if r.empty {
                flags |= 0x01;
            } else {
                if r.lower_inc {
                    flags |= 0x02;
                }
                if r.upper_inc {
                    flags |= 0x04;
                }
                if r.lower.is_none() {
                    flags |= 0x08;
                }
                if r.upper.is_none() {
                    flags |= 0x10;
                }
            }
            let lower = r.lower.as_ref().map_or(0, |v| hash32(v, &sub, cat));
            let upper = r.upper.as_ref().map_or(0, |v| hash32(v, &sub, cat));
            let mut result = hash_uint32(flags);
            result ^= lower;
            result = result.rotate_left(1);
            result ^ upper
        }
        v => fallback(v),
    }
}

/// The type a value of unknown type hashes as.
fn natural_type(v: &Value) -> DataType {
    match v {
        Value::Text(_) => DataType::Text,
        Value::Numeric(_) => DataType::NUMERIC,
        _ => DataType::Unknown,
    }
}

/// A row of hash keys' combined hash (ExecBuildHash32Expr with no initial value): each
/// key's hash XORed into the running value rotated left one bit; a NULL hashes as 0.
pub fn combine(keys: &[Value], types: &[DataType], cat: Option<&Catalog>) -> u32 {
    combine_refs(keys.iter(), types, cat)
}

/// As `combine`, also for key columns borrowed directly from a joined row.
pub(super) fn combine_refs<'a>(keys: impl Iterator<Item = &'a Value>, types: &[DataType], cat: Option<&Catalog>) -> u32 {
    let mut h: u32 = 0;
    for (i, v) in keys.enumerate() {
        h = h.rotate_left(1);
        if !v.is_null() {
            h ^= hash32(v, types.get(i).unwrap_or(&DataType::Unknown), cat);
        }
    }
    h
}

/// murmurhash32: TupleHashTableHash's final mix.
pub fn murmurhash32(data: u32) -> u32 {
    let mut h = data;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h
}

/// A TupleHashTable's hash of a group key (hash_iv 0).
pub fn tuple_hash(keys: &[Value], types: &[DataType], cat: Option<&Catalog>) -> u32 {
    murmurhash32(combine(keys, types, cat))
}

// ── simplehash ──

const SH_FILLFACTOR: f64 = 0.9;
const SH_MAX_FILLFACTOR: f64 = 0.98;
const SH_GROW_MAX_DIB: u32 = 25;
const SH_GROW_MAX_MOVE: u32 = 150;
const SH_GROW_MIN_FILLFACTOR: f64 = 0.1;
const SH_MAX_SIZE: u64 = 1 << 32;

/// simplehash.h's table (SH_STORE_HASH), holding entry ids: where each entry sits is what
/// matters, as iteration walks the slots.
pub struct SimpleHash {
    /// (hash, entry id) per slot, `EMPTY_SLOT` where empty: 8 bytes a slot.
    data: Vec<(u32, u32)>,
    size: u64,
    mask: u32,
    members: u64,
    grow_threshold: u64,
}

const EMPTY_SLOT: (u32, u32) = (0, u32::MAX);

/// A slot's entry: (hash, entry id).
fn slot(e: (u32, u32)) -> Option<(u32, usize)> {
    (e.1 != u32::MAX).then_some((e.0, e.1 as usize))
}

fn sh_pow2(n: u64) -> u64 {
    n.max(1).next_power_of_two()
}

impl SimpleHash {
    /// SH_CREATE for `nelements` entries.
    pub fn new(nelements: u64) -> SimpleHash {
        let size = ((nelements as f64 / SH_FILLFACTOR) as u64).min(SH_MAX_SIZE);
        let mut t = SimpleHash {
            data: Vec::new(),
            size: 0,
            mask: 0,
            members: 0,
            grow_threshold: 0,
        };
        t.compute_parameters(size);
        t.data = vec![EMPTY_SLOT; t.size as usize];
        t
    }

    fn compute_parameters(&mut self, newsize: u64) {
        let size = sh_pow2(newsize.max(2));
        self.size = size;
        self.mask = (size - 1) as u32;
        self.grow_threshold = if size == SH_MAX_SIZE {
            (size as f64 * SH_MAX_FILLFACTOR) as u64
        } else {
            (size as f64 * SH_FILLFACTOR) as u64
        };
    }

    fn bucket(&self, hash: u32) -> u32 {
        hash & self.mask
    }

    fn next(&self, cur: u32) -> u32 {
        cur.wrapping_add(1) & self.mask
    }

    fn prev(&self, cur: u32) -> u32 {
        cur.wrapping_sub(1) & self.mask
    }

    fn distance(&self, optimal: u32, bucket: u32) -> u32 {
        if optimal <= bucket {
            bucket - optimal
        } else {
            (self.size as u32).wrapping_add(bucket).wrapping_sub(optimal)
        }
    }

    /// SH_GROW.
    fn grow(&mut self, newsize: u64) {
        let old = std::mem::take(&mut self.data);
        let oldsize = old.len();
        self.compute_parameters(newsize);
        self.data = vec![EMPTY_SLOT; self.size as usize];
        // The first slot that is empty or holds an entry at its optimal position (in the
        // old table): copying from there needs no wraparound handling.
        let old_mask = (oldsize - 1) as u32;
        let mut start = 0;
        for (i, e) in old.iter().enumerate() {
            match slot(*e) {
                None => {
                    start = i;
                    break;
                }
                Some((h, _)) if (h & old_mask) as usize == i => {
                    start = i;
                    break;
                }
                _ => {}
            }
        }
        let mut copy = start;
        for _ in 0..oldsize {
            if let Some((h, _)) = slot(old[copy]) {
                let mut cur = self.bucket(h);
                while slot(self.data[cur as usize]).is_some() {
                    cur = self.next(cur);
                }
                self.data[cur as usize] = old[copy];
            }
            copy += 1;
            if copy >= oldsize {
                copy = 0;
            }
        }
    }

    /// SH_INSERT_HASH for entry `id` with hash `hash`; `existing`: the entry is in the
    /// table already (the lookup finds it — growing first, as an insert would).
    pub fn insert(&mut self, hash: u32, id: usize, existing: bool) {
        'restart: loop {
            if self.members >= self.grow_threshold {
                self.grow(self.size * 2);
            }
            let start = self.bucket(hash);
            let mut cur = start;
            let mut insertdist: u32 = 0;
            loop {
                let Some((chash, cid)) = slot(self.data[cur as usize]) else {
                    if !existing {
                        self.members += 1;
                        self.data[cur as usize] = (hash, id as u32);
                    }
                    return;
                };
                if chash == hash && cid == id {
                    return;
                }
                let curoptimal = self.bucket(chash);
                let curdist = self.distance(curoptimal, cur);
                if insertdist > curdist {
                    if existing {
                        return;
                    }
                    // Shift the following entries forward up to the next empty slot.
                    let mut empty = cur;
                    let mut emptydist: u32 = 0;
                    loop {
                        empty = self.next(empty);
                        if slot(self.data[empty as usize]).is_none() {
                            break;
                        }
                        emptydist += 1;
                        if emptydist > SH_GROW_MAX_MOVE
                            && self.members as f64 / self.size as f64 >= SH_GROW_MIN_FILLFACTOR
                        {
                            self.grow_threshold = 0;
                            continue 'restart;
                        }
                    }
                    let mut m = empty;
                    while m != cur {
                        let p = self.prev(m);
                        self.data[m as usize] = self.data[p as usize];
                        m = p;
                    }
                    self.members += 1;
                    self.data[cur as usize] = (hash, id as u32);
                    return;
                }
                cur = self.next(cur);
                insertdist += 1;
                if insertdist > SH_GROW_MAX_DIB
                    && self.members as f64 / self.size as f64 >= SH_GROW_MIN_FILLFACTOR
                {
                    self.grow_threshold = 0;
                    continue 'restart;
                }
            }
        }
    }

    /// The entries in SH_ITERATE's order: backwards from the first empty slot.
    pub fn iteration(&self) -> Vec<usize> {
        let n = self.data.len();
        let Some(start) = self.data.iter().position(|e| slot(*e).is_none()) else {
            return self.data.iter().rev().filter_map(|e| slot(*e).map(|x| x.1)).collect();
        };
        let mut out = Vec::with_capacity(self.members as usize);
        let mut cur = start;
        for _ in 0..n {
            if let Some((_, id)) = slot(self.data[cur]) {
                out.push(id);
            }
            cur = (cur + n - 1) % n;
        }
        out
    }
}

/// What sizes a hashed aggregation's tables (nodeAgg.c): the input's row width (the
/// child plan's), the transition states per group and their space, and how many hash
/// tables (grouping sets) share hash_mem, with all their groups (the estimates).
#[derive(Clone, Copy, Debug)]
pub struct AggSizing {
    pub input_width: f64,
    pub num_trans: usize,
    pub trans_space: f64,
    pub num_hashes: usize,
    pub total_groups: f64,
}

/// TupleHashEntrySize() (sizeof(TupleHashEntryData)), sizeof(AggStatePerGroupData),
/// BLCKSZ.
const TUPLE_HASH_ENTRY: f64 = 16.0;
const PER_GROUP: f64 = 16.0;
const BLCKSZ: f64 = 8192.0;

fn maxalign(x: f64) -> f64 {
    (x / 8.0).ceil() * 8.0
}

impl AggSizing {
    /// hash_agg_entry_size.
    pub fn entry_size(&self) -> f64 {
        let trans = if self.trans_space > 0.0 {
            8.0 + (self.trans_space as u64).next_power_of_two() as f64
        } else {
            0.0
        };
        TUPLE_HASH_ENTRY + maxalign(16.0 + self.input_width) + PER_GROUP * self.num_trans as f64 + trans
    }

    /// hash_agg_set_limits' memory limit.
    fn mem_limit(&self, hash_mem: f64) -> f64 {
        let entry = self.entry_size();
        if self.total_groups * entry <= hash_mem {
            return hash_mem;
        }
        // hash_choose_num_partitions (used_bits 0).
        let partition_limit = (hash_mem * 0.25 - BLCKSZ) / BLCKSZ;
        let mut d = 1.0 + 1.5 * self.total_groups * entry / hash_mem;
        if d > partition_limit {
            d = partition_limit;
        }
        let n = d.clamp(4.0, 1024.0) as u64;
        let parts = n.next_power_of_two() as f64;
        let partition_mem = BLCKSZ + BLCKSZ * parts;
        if hash_mem > 4.0 * partition_mem {
            hash_mem - partition_mem
        } else {
            (hash_mem * 0.75).floor()
        }
    }

    /// The bucket count a table for `ngroups` estimated groups asks simplehash for:
    /// build_hash_tables' hash_choose_num_buckets (half of what fits its share of the
    /// memory limit), capped by BuildTupleHashTable at what hash_mem holds of bare entries.
    pub fn nbuckets(&self, ngroups: f64, hash_mem: f64) -> u64 {
        let entry = self.entry_size();
        let memory = (self.mem_limit(hash_mem) as u64 / self.num_hashes.max(1) as u64) as f64;
        let max = ((memory / entry) as i64) >> 1;
        let ngroups = ngroups.clamp(0.0, i64::MAX as f64) as i64;
        let nb = ngroups.min(max).max(1) as u64;
        let bare = TUPLE_HASH_ENTRY + maxalign(PER_GROUP * self.num_trans as f64);
        nb.min(((hash_mem / bare) as u64).max(1))
    }
}

/// A HashSetOp's table (nodeSetOp.c): sized for its estimated groups, capped by
/// BuildTupleHashTable at what hash_mem holds of entries with a SetOpStatePerGroupData.
pub fn setop_nbuckets(ngroups: f64, hash_mem: f64) -> u64 {
    let ngroups = ngroups.clamp(1.0, i64::MAX as f64) as u64;
    ngroups.min(((hash_mem / (TUPLE_HASH_ENTRY + 16.0)) as u64).max(1))
}

/// Groups' output order through a TupleHashTable created for `nbuckets` entries:
/// `hashes[i]` is input row i's group hash and its group (numbered by first appearance);
/// every row looks its group up (inserting it the first time).
pub fn table_order(nbuckets: u64, hashes: &[(u32, usize)]) -> Vec<usize> {
    let mut t = SimpleHash::new(nbuckets.max(1));
    let mut seen = 0usize;
    for &(h, g) in hashes {
        let existing = g < seen;
        if !existing {
            seen = g + 1;
        }
        t.insert(h, g, existing);
    }
    t.iteration()
}

// ── hash join tables ──

/// HASH_CHUNK_SIZE and HASH_CHUNK_THRESHOLD.
const HASH_CHUNK_SIZE: usize = 32 * 1024;
const HASH_CHUNK_THRESHOLD: usize = HASH_CHUNK_SIZE / 4;
/// HJTUPLE_OVERHEAD.
const HJTUPLE_OVERHEAD: usize = 16;

/// A hash join's in-memory table (single batch): bucket chains of inner row indexes, the
/// most recently inserted first. The chains are kept flat, bucket by bucket (a start per
/// bucket, a row index per tuple), not as a list per bucket: 8 bytes a tuple instead of a
/// vector header per bucket and an allocation per chain.
pub struct JoinTable {
    pub nbuckets: u32,
    /// Where each bucket's chain starts in `items`, and the end.
    starts: Vec<u32>,
    /// The chains' row indexes, bucket by bucket, each in insertion order (its head last).
    items: Vec<u32>,
}

impl JoinTable {
    /// ExecHashTableCreate with `nbuckets` (ExecChooseHashTableSize's), then each tuple
    /// inserted: `(row, hash value, MinimalTuple length)`. NTUP_PER_BUCKET exceeded while
    /// building doubles the bucket count; the buckets are rebuilt at the end
    /// (ExecHashIncreaseNumBuckets), walking the dense chunks newest first.
    pub fn build(nbuckets: u32, tuples: Vec<(usize, u32, usize)>) -> JoinTable {
        let mut nb = nbuckets.max(1).next_power_of_two();
        let initial = nb;
        for i in 0..tuples.len() {
            // ntuples (before this one counted) over the optimal bucket count.
            if i as u64 > nb as u64 && nb <= (i32::MAX / 2) as u32 {
                nb *= 2;
            }
        }
        if nb == initial {
            return Self::flat(initial, tuples.iter().map(|&(row, h, _)| (row, h)));
        }
        Self::rebucket(nb, &tuples)
    }

    /// The table of `nb` buckets with `seq`'s rows pushed onto their chains in order.
    pub(crate) fn flat(nb: u32, seq: impl Iterator<Item = (usize, u32)>) -> JoinTable {
        let seq: Vec<(u32, u32)> = seq.map(|(row, h)| (row as u32, h & (nb - 1))).collect();
        let mut starts = vec![0u32; nb as usize + 1];
        for &(_, b) in &seq {
            starts[b as usize + 1] += 1;
        }
        for b in 0..nb as usize {
            starts[b + 1] += starts[b];
        }
        let mut fill = starts.clone();
        let mut items = vec![0u32; seq.len()];
        for (row, b) in seq {
            items[fill[b as usize] as usize] = row;
            fill[b as usize] += 1;
        }
        JoinTable { nbuckets: nb, starts, items }
    }

    /// ExecHashIncreaseNumBuckets: the table again with `nb` buckets.
    fn rebucket(nb: u32, tuples: &[(usize, u32, usize)]) -> JoinTable {
        // dense_alloc's chunks (the list's head first): (tuples, maxlen, used). A tuple
        // over HASH_CHUNK_THRESHOLD gets a chunk of its own, second in the list.
        let mut list: Vec<(Vec<usize>, usize, usize)> = Vec::new();
        for (i, (_, _, len)) in tuples.iter().enumerate() {
            let size = (HJTUPLE_OVERHEAD + len).div_ceil(8) * 8;
            if size > HASH_CHUNK_THRESHOLD {
                let at = if list.is_empty() { 0 } else { 1 };
                list.insert(at, (vec![i], size, size));
                continue;
            }
            match list.first_mut() {
                Some((ts, maxlen, used)) if *maxlen - *used >= size => {
                    ts.push(i);
                    *used += size;
                }
                _ => list.insert(0, (vec![i], HASH_CHUNK_SIZE, size)),
            }
        }
        Self::flat(nb, list.iter().flat_map(|(ts, _, _)| ts.iter().map(|&i| (tuples[i].0, tuples[i].1))))
    }

    fn bucket(&self, b: usize) -> &[u32] {
        &self.items[self.starts[b] as usize..self.starts[b + 1] as usize]
    }

    /// The bucket chain (head first) a probe with hash value `h` walks.
    pub fn chain(&self, h: u32) -> impl Iterator<Item = usize> + '_ {
        self.bucket((h & (self.nbuckets - 1)) as usize).iter().rev().map(|&i| i as usize)
    }

    /// Every tuple, bucket by bucket (ExecScanHashTableForUnmatched's order), then the
    /// skew buckets' (`with_skew`).
    pub fn scan(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.starts.len() - 1).flat_map(|b| self.bucket(b).iter().rev().map(|&i| i as usize))
    }

    /// The skew buckets' chains (each head first, in the order the buckets were made)
    /// after the table's buckets.
    pub(crate) fn with_skew(mut self, chains: Vec<Vec<usize>>) -> JoinTable {
        for c in chains {
            self.items.extend(c.iter().rev().map(|&i| i as u32));
            self.starts.push(self.items.len() as u32);
        }
        self
    }
}

/// What the planner says of an aggregation or grouping node: its group count, its
/// input's row width, and for a sorted grouping (GroupAggregate, Group) the keys its input
/// is sorted on (key, descending, NULLS FIRST), in order: its groups come out so.
#[derive(Debug)]
pub struct AggEstimate {
    pub rows: f64,
    pub input_width: f64,
    pub sorted: Option<Vec<(usize, bool, bool)>>,
    /// The serial plan's grouping sorts its whole input (a GroupAggregate over a Sort): the
    /// keys, as `sorted`. Its aggregates (the serial plan's, also where the plan is a
    /// parallel one) see each group's rows in that sort's order.
    pub presort: Option<Vec<(usize, bool, bool)>>,
    /// The plan's grouping reads an Incremental Sort: how many of `sorted`'s keys its input
    /// comes sorted on already (0: no such sort).
    pub incr: usize,
    /// The plan's DISTINCT is a Unique over rows in order.
    pub unique: bool,
    /// The node is right under a LIMIT (`note_limit_grouping`, `note_limit_distinct`): its
    /// input is read only as far as the rows the LIMIT takes need.
    pub under_limit: bool,
    /// The tuple of the Sort PostgreSQL's plan has below this grouping (`AggNode::sort_tuple`),
    /// for each of its node's two pre-sorts, made at the first sort and kept with the
    /// estimate for the statement: a grouping inside a correlated sub-select is opened anew
    /// for every row of the enclosing query, and its node keeps nothing from one to the next.
    pub sort_tuples: [std::cell::OnceCell<Option<std::rc::Rc<super::agg::SortTuple>>>; 2],
}

/// `AggEstimate` of plan node `plan` (EXPLAIN's), kept for the statement.
pub fn agg_estimate(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> std::rc::Rc<AggEstimate> {
    let key = std::sync::Arc::as_ptr(plan) as usize;
    if let Some(e) = ctx.agg_estimates.borrow().get(&key) {
        return e.clone();
    }
    // (Under an ORDER BY whose plan decides its form: `note_order_grouping`.)
    if let Some(e) = estimate_above(plan, false, ctx) {
        return e;
    }
    let e = crate::sql::explain::run_estimate(plan, ctx);
    let made = std::rc::Rc::new(agg_estimate_of(e, plan, ctx));
    ctx.agg_estimates.borrow_mut().insert(key, made.clone());
    made
}

/// Before the grouping `agg` right under the LIMIT `limit` is opened: its estimate is the
/// form the LIMIT's plan has of it (`explain::grouping_under_limit`: sorted, where its
/// cheapest-to-start form wins for the rows the LIMIT reads), so the grouping runs as EXPLAIN
/// shows it and stops its input where PostgreSQL's does.
pub fn note_limit_grouping(
    limit: &std::sync::Arc<crate::sql::plan::Plan>,
    agg: &std::sync::Arc<crate::sql::plan::Plan>,
    ctx: &super::ExecCtx,
) {
    let key = std::sync::Arc::as_ptr(agg) as usize;
    if ctx.agg_estimates.borrow().contains_key(&key) {
        return;
    }
    // (A Sort above this LIMIT, an ORDER BY over the subquery this LIMIT is in, whose plan
    // decides the grouping's form: `note_order_grouping`.)
    if estimate_above(agg, true, ctx).is_some() {
        return;
    }
    let own = crate::sql::explain::estimate(agg, ctx);
    // (Only a grouping with such a form beside its cheapest.)
    let e = match own.has_alt.then(|| crate::sql::explain::grouping_under_limit(limit, ctx)).flatten() {
        Some(under) if under.group_sort.is_some() && own.group_sort.is_none() => under,
        _ => own,
    };
    let mut made = agg_estimate_of(e, agg, ctx);
    made.under_limit = true;
    ctx.agg_estimates.borrow_mut().insert(key, std::rc::Rc::new(made));
}

/// Before the Sort `top` (or the LIMIT over a Sort) is opened: the grouping below it (`from`
/// down, through projections, a HAVING, and subqueries planned apart with their own ORDER BY
/// or LIMIT) is to run in the form `top`'s plan has of it. The grouping's node estimated
/// alone (`agg_estimate`) doesn't see the ORDER BY above: where PostgreSQL's plan is a
/// GroupAggregate over a Sort because the groups then come in the ORDER BY's order, the
/// node alone hashed (its cheapest form) and a Sort was run over it, so an aggregate that
/// depends on its input's order (a float sum, string_agg, array_agg) saw each group's rows
/// in the table's order, not the sort's.
///
/// Nothing is built here: the grouping is noted with the node above it (`ABOVE`, for the
/// plan), and its estimate, when something asks for it (`agg_estimate`,
/// `note_limit_grouping`), is read off one build of that node's level
/// (`explain::grouping_below`) in place of the build of the grouping's node alone. A
/// grouping nothing asks about costs no build, as before.
pub fn note_order_grouping(
    top: &std::sync::Arc<crate::sql::plan::Plan>,
    from: &std::sync::Arc<crate::sql::plan::Plan>,
    _ctx: &super::ExecCtx,
) {
    use crate::sql::plan::Plan;
    let mut chain = vec![std::sync::Arc::as_ptr(top) as usize];
    // (Right under a LIMIT, through projections and a HAVING: `AggEstimate::under_limit`.)
    let mut under_limit = false;
    let mut q = from;
    let agg = loop {
        chain.push(std::sync::Arc::as_ptr(q) as usize);
        match &**q {
            Plan::Agg { sets: None, groups, .. } if !groups.is_empty() => break q,
            Plan::Distinct { .. } => break q,
            // (A set operation too: `setop_order` reads the note.)
            Plan::SetOp { kind, all, .. } if !(*all && *kind == crate::sql::plan::SetOpKind::Union) => break q,
            Plan::Project { input, .. } | Plan::Filter { input, .. } => q = input,
            Plan::Limit { input, .. } => {
                under_limit = true;
                q = input;
            }
            Plan::Barrier { input, .. } | Plan::Sort { input, .. } => {
                under_limit = false;
                q = input;
            }
            _ => return,
        }
    };
    let key = std::sync::Arc::as_ptr(agg) as usize;
    // (Noted for the plan already, by its outermost such node: the LIMIT over this Sort, or
    // an earlier execution.)
    if ABOVE.with_borrow(|m| m.get(&key).is_some_and(|a| a.agg.strong_count() > 0)) {
        return;
    }
    let level = Some(std::sync::Arc::downgrade(top));
    ABOVE.with_borrow_mut(|m| {
        if m.len() >= PRESORTED_MAX {
            m.retain(|_, a| a.agg.strong_count() > 0);
            if m.len() >= PRESORTED_MAX {
                m.clear();
            }
        }
        m.insert(key, Above { agg: std::sync::Arc::downgrade(agg), top: level, chain, under_limit });
    });
}

/// The estimate of grouping `agg` as the node noted above it has it (`note_order_grouping`),
/// kept for the statement; `under_limit`: asked by the LIMIT right over it. None: none noted,
/// or that node's level shows no grouping of the chain (remembered for the plan: the level
/// isn't built for nothing again).
fn estimate_above(
    agg: &std::sync::Arc<crate::sql::plan::Plan>,
    under_limit: bool,
    ctx: &super::ExecCtx,
) -> Option<std::rc::Rc<AggEstimate>> {
    let key = std::sync::Arc::as_ptr(agg) as usize;
    let (top, chain, limited) = ABOVE.with_borrow(|m| {
        let a = m.get(&key).filter(|a| a.agg.strong_count() > 0)?;
        Some((a.top.as_ref()?.upgrade()?, a.chain.clone(), a.under_limit))
    })?;
    let Some(e) = crate::sql::explain::grouping_below(&top, &chain, ctx) else {
        ABOVE.with_borrow_mut(|m| {
            if let Some(a) = m.get_mut(&key) {
                a.top = None;
            }
        });
        return None;
    };
    let mut made = agg_estimate_of(e, agg, ctx);
    made.under_limit = limited || under_limit;
    let made = std::rc::Rc::new(made);
    ctx.agg_estimates.borrow_mut().insert(key, made.clone());
    Some(made)
}

/// The sorted form set operation `setop` runs in: the one the node noted above it has of it
/// (`note_order_grouping`: a Sort its columns lead takes its sorted form where, planned
/// alone, it hashes), else its own. None: hashed. One build of an EXPLAIN level either way.
pub fn setop_order(
    setop: &std::sync::Arc<crate::sql::plan::Plan>,
    ctx: &super::ExecCtx,
) -> Option<crate::sql::explain::SetOpOrder> {
    let key = std::sync::Arc::as_ptr(setop) as usize;
    let top = ABOVE.with_borrow(|m| m.get(&key).filter(|a| a.agg.strong_count() > 0).and_then(|a| a.top.as_ref()?.upgrade()));
    if let Some(top) = top {
        match kept(Asked::SetOpBelow, setop, &top, ctx, || crate::sql::explain::setop_below(&top, key, ctx)) {
            Some(form) => return form,
            // (That node's level shows none of it: remembered for the plan.)
            None => ABOVE.with_borrow_mut(|m| {
                if let Some(a) = m.get_mut(&key) {
                    a.top = None;
                }
            }),
        }
    }
    kept(Asked::SetOpOrder, setop, setop, ctx, || crate::sql::explain::setop_order(setop, ctx))
}

/// A grouping and the node above it whose plan decides its form (`note_order_grouping`).
struct Above {
    agg: std::sync::Weak<crate::sql::plan::Plan>,
    /// The Sort (or the LIMIT over it); None: its level shows no form of the grouping to
    /// take (or the grouping isn't to take one).
    top: Option<std::sync::Weak<crate::sql::plan::Plan>>,
    /// The plan nodes from `top` down to the grouping.
    chain: Vec<usize>,
    under_limit: bool,
}

/// Before the plain DISTINCT `distinct` right under the LIMIT `limit` is opened: when the
/// LIMIT's plan has it as a Unique over its input in order (its cheapest-to-start form) where
/// its own cheapest form hashes, the columns that input is sorted on and the sort below (kept
/// as a grouping's estimate: `sorted` the columns, `incr` an Incremental Sort's presorted
/// keys, `presort` a Sort), for `nodes::UniqueNode`.
pub fn note_limit_distinct(
    limit: &std::sync::Arc<crate::sql::plan::Plan>,
    distinct: &std::sync::Arc<crate::sql::plan::Plan>,
    ctx: &super::ExecCtx,
) {
    let key = std::sync::Arc::as_ptr(distinct) as usize;
    if ctx.agg_estimates.borrow().contains_key(&key) {
        return;
    }
    // (A Unique already, or one beside the hashed form that the LIMIT takes.)
    let e = kept(Asked::DistinctUnderLimit, limit, distinct, ctx, || {
        let own = crate::sql::explain::estimate(distinct, ctx);
        if own.unique_keys.is_some() {
            Some(own)
        } else if own.has_alt {
            crate::sql::explain::grouping_under_limit(limit, ctx)
        } else {
            None
        }
    });
    let Some(e) = e else { return };
    let Some(cols) = e.unique_keys.clone() else { return };
    let sorted: Vec<(usize, bool, bool)> = cols.into_iter().map(|c| (c, false, false)).collect();
    let made = AggEstimate {
        rows: e.rows,
        input_width: e.input_width as f64,
        presort: (e.input_type == "Sort").then(|| sorted.clone()),
        incr: if e.input_type == "Incremental Sort" { e.input_presorted } else { 0 },
        unique: true,
        sorted: Some(sorted),
        under_limit: true,
        sort_tuples: Default::default(),
    };
    ctx.agg_estimates.borrow_mut().insert(key, std::rc::Rc::new(made));
}

fn agg_estimate_of(
    e: crate::sql::explain::PlanEstimate,
    plan: &std::sync::Arc<crate::sql::plan::Plan>,
    ctx: &super::ExecCtx,
) -> AggEstimate {
    let sorted = e.group_sort.clone();
    AggEstimate {
        rows: e.rows,
        input_width: e.input_width as f64,
        sorted,
        presort: {
            // (A parallel plan's aggregates: the serial plan's.)
            let serial;
            let s = if matches!(e.input_type, "Gather" | "Gather Merge") {
                serial = crate::sql::explain::estimate_serial(plan, ctx);
                &serial
            } else {
                &e
            };
            if s.input_type == "Sort" { s.group_sort.clone() } else { None }
        },
        incr: if e.input_type == "Incremental Sort" { e.input_presorted } else { 0 },
        unique: e.unique_keys.is_some(),
        under_limit: false,
        sort_tuples: Default::default(),
    }
}

/// hash_mem in bytes.
pub(crate) fn hash_mem(ctx: &super::ExecCtx) -> f64 {
    let s = ctx.sess.settings.borrow();
    let num = |n: &str, d: f64| {
        s.get_raw(n)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(d)
    };
    num("work_mem", 4096.0) * num("hash_mem_multiplier", 2.0) * 1024.0
}

/// Collects a hashed node's groups as their rows arrive, for their output order: a model
/// of the node's TupleHashTable (`SimpleHash`, 8 bytes a slot) fed each row's lookup as it
/// comes once the table's size is known (`size`), the lookups kept until then.
pub struct GroupOrder {
    types: Vec<DataType>,
    cat: std::sync::Arc<Catalog>,
    /// Per looked-up row before the table is sized: (hash, group).
    lookups: Vec<(u32, usize)>,
    table: Option<SimpleHash>,
    /// Groups seen (numbered by first appearance): a lookup of a lower one finds it.
    seen: usize,
}

impl GroupOrder {
    pub fn new(types: Vec<DataType>, ctx: &super::ExecCtx) -> GroupOrder {
        GroupOrder {
            types,
            cat: ctx.catalog(),
            lookups: Vec::new(),
            table: None,
            seen: 0,
        }
    }

    /// The table is created for `nbuckets` entries (the lookups so far replayed).
    pub fn size(&mut self, nbuckets: u64) {
        if self.table.is_some() {
            return;
        }
        self.table = Some(SimpleHash::new(nbuckets.max(1)));
        for (h, g) in std::mem::take(&mut self.lookups) {
            self.lookup(h, g);
        }
    }

    /// A row of group `group` (numbered by first appearance) with key values `key`.
    pub fn row(&mut self, key: &[Value], group: usize) {
        let h = self.hash(key);
        self.lookup(h, group);
    }

    /// The hash the table keeps key values `key` under.
    pub fn hash(&self, key: &[Value]) -> u32 {
        tuple_hash(key, &self.types, Some(&self.cat))
    }

    /// A row of group `group` whose key hashes to `hash`.
    pub fn lookup(&mut self, hash: u32, group: usize) {
        let Some(t) = &mut self.table else {
            self.lookups.push((hash, group));
            return;
        };
        let existing = group < self.seen;
        if !existing {
            self.seen = group + 1;
        }
        t.insert(hash, group, existing);
    }

    /// The groups in the hash table's iteration order, the table created for `nbuckets`
    /// (unless `size` made it already).
    pub fn order(&mut self, nbuckets: u64) -> Vec<usize> {
        self.size(nbuckets);
        self.table.as_ref().map(SimpleHash::iteration).unwrap_or_default()
    }

    /// The table's slots (0 before it is sized).
    pub fn slots(&self) -> u64 {
        self.table.as_ref().map_or(0, |t| t.size)
    }

    /// The table emptied for another batch of groups, its size kept (ResetTupleHashTable).
    pub fn reset(&mut self) {
        if let Some(t) = &mut self.table {
            t.data.fill(EMPTY_SLOT);
            t.members = 0;
        }
        self.lookups.clear();
        self.seen = 0;
    }
}

/// What a node asks of its own plan each time it is opened (`kept`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Asked {
    DistinctOrder,
    DistinctSort,
    DistinctUnderLimit,
    SortIsUnique,
    SetOpShape(bool),
    SetOpOrder,
    SetOpBelow,
    AggSplit,
    RedundantKeys,
    SetsSorted,
    SetsStrategy,
    SetsTables,
    SetGroups,
    InputRows,
}

/// An answer of `kept`: the plan nodes it is of, the settings' generation it was made under.
struct Answer {
    of: [std::sync::Weak<crate::sql::plan::Plan>; 2],
    settings: u64,
    value: Box<dyn std::any::Any>,
}

thread_local! {
    /// `kept`'s answers (the nodes held weakly, as in `PRESORTED`).
    static KEPT: std::cell::RefCell<std::collections::HashMap<(Asked, usize, usize), Answer>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The answer of `make`, which builds an EXPLAIN tree of plan node `a` (or `a` and `b`; else
/// `a` twice), made once for the plan under the settings it is asked in: the nodes of a
/// sub-select run for each row of the query around it are opened for each, and a kept plan's
/// at every execution.
fn kept<T: Clone + 'static>(
    asked: Asked,
    a: &std::sync::Arc<crate::sql::plan::Plan>,
    b: &std::sync::Arc<crate::sql::plan::Plan>,
    ctx: &super::ExecCtx,
    make: impl FnOnce() -> T,
) -> T {
    use std::sync::Arc;
    let key = (asked, Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
    let settings = ctx.sess.settings.borrow().generation();
    if let Some(v) = KEPT.with_borrow(|m| m.get(&key).filter(|e| e.settings == settings).and_then(|e| e.value.downcast_ref::<T>().cloned())) {
        return v;
    }
    let v = make();
    if !ctx.estimates_settled() {
        return v;
    }
    KEPT.with_borrow_mut(|m| {
        if m.len() >= PRESORTED_MAX {
            m.retain(|_, e| e.of.iter().all(|w| w.strong_count() > 0));
            if m.len() >= PRESORTED_MAX {
                m.clear();
            }
        }
        m.insert(key, Answer { of: [Arc::downgrade(a), Arc::downgrade(b)], settings, value: Box::new(v.clone()) });
    });
    v
}

/// `explain::distinct_order` of the DISTINCT `plan`.
pub fn distinct_order(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> Option<Vec<usize>> {
    kept(Asked::DistinctOrder, plan, plan, ctx, || crate::sql::explain::distinct_order(plan, ctx))
}

/// The sort EXPLAIN shows below the DISTINCT `plan`'s Unique: None when it shows none, else
/// the keys an Incremental Sort has presorted (0: a Sort).
pub fn distinct_sort(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> Option<usize> {
    kept(Asked::DistinctSort, plan, plan, ctx, || {
        let e = crate::sql::explain::estimate(plan, ctx);
        match e.input_type {
            "Sort" => Some(0),
            "Incremental Sort" => Some(e.input_presorted),
            _ => None,
        }
    })
}

/// `explain::sort_is_unique` of the Sort `plan`.
pub fn sort_is_unique(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> bool {
    kept(Asked::SortIsUnique, plan, plan, ctx, || crate::sql::explain::sort_is_unique(plan, ctx))
}

/// `explain::setop_shape` of a set operation's inputs.
pub fn setop_shape(
    left: &std::sync::Arc<crate::sql::plan::Plan>,
    right: &std::sync::Arc<crate::sql::plan::Plan>,
    intersect: bool,
    ctx: &super::ExecCtx,
) -> (bool, f64) {
    kept(Asked::SetOpShape(intersect), left, right, ctx, || crate::sql::explain::setop_shape(left, right, intersect, ctx))
}

/// `explain::agg_split` of the grouping `plan`.
pub fn agg_split(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> bool {
    kept(Asked::AggSplit, plan, plan, ctx, || crate::sql::explain::agg_split(plan, ctx))
}

/// `explain::agg_redundant_keys` of the grouping `plan` (empty: none, or no grouping).
pub fn redundant_keys(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> std::rc::Rc<Vec<bool>> {
    kept(Asked::RedundantKeys, plan, plan, ctx, || {
        std::rc::Rc::new(match &**plan {
            crate::sql::plan::Plan::Agg { input, groups, sets, .. } => crate::sql::explain::agg_redundant_keys(input, groups, sets.as_deref(), ctx),
            _ => Vec::new(),
        })
    })
}

/// `explain::sets_sorted` of the grouping sets `plan`.
pub fn sets_sorted(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> bool {
    kept(Asked::SetsSorted, plan, plan, ctx, || crate::sql::explain::sets_sorted(plan, ctx))
}

/// `explain::sets_strategy` of the grouping sets `plan`.
pub fn sets_strategy(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> (bool, f64) {
    kept(Asked::SetsStrategy, plan, plan, ctx, || crate::sql::explain::sets_strategy(plan, ctx))
}

/// `explain::sets_tables` of the grouping sets `plan` over `input`, its node's `groups` and
/// `sets`.
pub fn sets_tables(
    plan: &std::sync::Arc<crate::sql::plan::Plan>,
    input: &std::sync::Arc<crate::sql::plan::Plan>,
    groups: &[crate::sql::expr::Expr],
    sets: &[Vec<usize>],
    ctx: &super::ExecCtx,
) -> (Vec<f64>, Vec<bool>) {
    kept(Asked::SetsTables, plan, input, ctx, || crate::sql::explain::sets_tables(input, groups, sets, ctx))
}

/// `explain::set_group_estimates` of the grouping sets `plan` over `input`, its node's
/// `groups` and `sets`.
pub fn set_group_estimates(
    plan: &std::sync::Arc<crate::sql::plan::Plan>,
    input: &std::sync::Arc<crate::sql::plan::Plan>,
    groups: &[crate::sql::expr::Expr],
    sets: &[Vec<usize>],
    ctx: &super::ExecCtx,
) -> Vec<f64> {
    kept(Asked::SetGroups, plan, input, ctx, || crate::sql::explain::set_group_estimates(input, groups, sets, ctx))
}

/// The rows `plan`, a grouping's input, is estimated at.
pub fn input_rows(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> f64 {
    kept(Asked::InputRows, plan, plan, ctx, || crate::sql::explain::estimate(plan, ctx).rows)
}

/// How many leading keys of Sort node `plan` its input is already sorted on, when the
/// planner makes it an Incremental Sort (0: a full sort).
pub fn presorted_keys(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> usize {
    use crate::sql::plan::Plan;
    // A sequential scan (under projections and filters) has no order to build on.
    let crate::sql::plan::Plan::Sort { input, .. } = &**plan else {
        return 0;
    };
    let mut p: &Plan = input;
    loop {
        match p {
            Plan::Project { input, .. } | Plan::Filter { input, .. } => p = input,
            Plan::Scan(s) if s.index.is_none() && !matches!(s.access, crate::sql::plan::Access::Index { .. }) => {
                return 0;
            }
            Plan::Values { .. } | Plan::FunctionScan { .. } | Plan::Agg { .. } | Plan::SetOp { .. } => {
                return 0;
            }
            _ => break,
        }
    }
    let key = std::sync::Arc::as_ptr(plan) as usize;
    if let Some(r) = PRESORTED.with_borrow(|m| m.get(&key).map(|e| e.1)) {
        return r;
    }
    let mut r = crate::sql::explain::run_estimate(plan, ctx).presorted;
    // (Below a Gather Merge that isn't run, the engine reads the input as its serial plan does:
    // only the order that one has.)
    if r > 0 && crate::sql::paths::parallel::ParCfg::read(ctx).enabled().is_some() {
        r = r.min(crate::sql::explain::estimate_serial(plan, ctx).presorted);
    }
    PRESORTED.with_borrow_mut(|m| {
        if m.len() >= PRESORTED_MAX {
            m.retain(|_, (w, _)| w.strong_count() > 0);
            if m.len() >= PRESORTED_MAX {
                m.clear();
            }
        }
        m.insert(key, (std::sync::Arc::downgrade(plan), r));
    });
    r
}

/// Whether Sort node `plan` right over a grouping isn't one of
/// PostgreSQL's: the grouping's output comes in its order already (a sorted grouping by the
/// sort's keys), so its plan has no Sort and the grouping's rows go up as they're made (a
/// LIMIT above stops it). Decided once for a plan, as `presorted_keys`.
pub fn sort_elided(plan: &std::sync::Arc<crate::sql::plan::Plan>, ctx: &super::ExecCtx) -> bool {
    use crate::sql::plan::Plan;
    let Plan::Sort { input, .. } = &**plan else {
        return false;
    };
    // (Or a set operation, right below or the query of a subquery read as it is: its sorted
    // form's rows come in every column's order.)
    let below = match &**input {
        Plan::Barrier { input, path: None, .. } => input,
        _ => input,
    };
    if !matches!(&**input, Plan::Agg { groups, sets: None, .. } if !groups.is_empty())
        && !matches!(&**below, Plan::SetOp { kind, all, .. } if !(*all && *kind == crate::sql::plan::SetOpKind::Union))
    {
        return false;
    }
    let key = std::sync::Arc::as_ptr(plan) as usize;
    if let Some(r) = ELIDED.with_borrow(|m| m.get(&key).map(|e| e.1)) {
        return r;
    }
    let r = !matches!(crate::sql::explain::run_estimate(plan, ctx).node_type, "Sort" | "Incremental Sort");
    ELIDED.with_borrow_mut(|m| {
        if m.len() >= PRESORTED_MAX {
            m.retain(|_, (w, _)| w.strong_count() > 0);
            if m.len() >= PRESORTED_MAX {
                m.clear();
            }
        }
        m.insert(key, (std::sync::Arc::downgrade(plan), r));
    });
    r
}

thread_local! {
    /// `note_order_grouping`'s notes by grouping node, decided once for a plan (held weakly,
    /// as in `PRESORTED`).
    static ABOVE: std::cell::RefCell<std::collections::HashMap<usize, Above>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// `sort_elided` by Sort node (held weakly, as in `PRESORTED`).
    static ELIDED: std::cell::RefCell<std::collections::HashMap<usize, (std::sync::Weak<crate::sql::plan::Plan>, bool)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// `presorted_keys` by Sort node, decided once for a plan, as the planner decides it:
    /// a kept plan's executions built an EXPLAIN tree each (3-9% of some applications'
    /// CPU). The node is held weakly, which keeps its memory: no other node is made at
    /// its address while it is here.
    static PRESORTED: std::cell::RefCell<std::collections::HashMap<usize, (std::sync::Weak<crate::sql::plan::Plan>, usize)>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}
const PRESORTED_MAX: usize = 4096;

#[cfg(test)]
mod tests {
    use super::*;

    /// The allocation-free numeric hash is the general one wherever it answers.
    #[test]
    fn small_numeric_hash_is_hash_numeric() {
        let mut cases: Vec<String> = ["0", "0.00", "1", "-1", "771.64", "0.0001", "0.00001", "10000", "9999.9999", "123456789.123", "-0.5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        for i in 0..2000u64 {
            let x = i.wrapping_mul(2654435761) % 1_000_000_007;
            cases.push(format!("{}.{:0w$}", x / 1000, x % 1000, w = (i % 7) as usize + 1));
            cases.push(format!("-{}", x * 10u64.pow((i % 9) as u32)));
        }
        let mut small = 0;
        for c in &cases {
            let n: crate::types::numeric::Numeric = c.parse().unwrap();
            let crate::types::numeric::Numeric::Finite { int, scale } = &n else { unreachable!() };
            if let Some(h) = hash_numeric_small(int, *scale) {
                let (digits, weight) = crate::types::binary::numeric_digits(int, *scale);
                let general = if digits.is_empty() {
                    u32::MAX
                } else {
                    let bytes: Vec<u8> = digits.iter().flat_map(|d| d.to_le_bytes()).collect();
                    hash_bytes(&bytes) ^ (weight as i32 as u32)
                };
                assert_eq!(h, general, "{c}");
                small += 1;
            }
        }
        assert!(small > 3000);
    }

    /// nodeAgg's bucket counts for tables PostgreSQL 18.6 built (work_mem 4MB: hash_mem
    /// 8MB), and the simplehash sizes they make.
    #[test]
    fn agg_buckets_follow_postgres() {
        let hash_mem = 8.0 * 1024.0 * 1024.0;
        let sizing = |input_width: f64, num_trans: usize, trans_space: f64, groups: f64| AggSizing {
            input_width,
            num_trans,
            trans_space,
            num_hashes: 1,
            total_groups: groups,
        };
        // `k % 50, count(*)` over 2M rows, 100,112 groups estimated: all of hash_mem,
        // halved, under the estimate.
        let s = sizing(4.0, 1, 0.0, 100112.0);
        assert_eq!(s.entry_size(), 56.0);
        assert_eq!(s.nbuckets(100112.0, hash_mem), 74898);
        assert_eq!(SimpleHash::new(74898).size, 131072);
        // With sum(x): wider entries, half the table.
        let s = sizing(12.0, 2, 0.0, 100112.0);
        assert_eq!(s.nbuckets(100112.0, hash_mem), 52428);
        assert_eq!(SimpleHash::new(52428).size, 65536);
        // Expected to spill: the partitions' buffers come out of the limit (8 of them).
        let s = sizing(43.0, 3, 160.0, 100112.0);
        assert_eq!(s.entry_size(), 392.0);
        assert_eq!(s.nbuckets(100112.0, hash_mem), 10605);
        assert_eq!(SimpleHash::new(10605).size, 16384);
        // Few groups: the estimate.
        assert_eq!(sizing(4.0, 1, 0.0, 50.0).nbuckets(50.0, hash_mem), 50);
        // Two grouping sets share the memory.
        let mut s = sizing(12.0, 2, 0.0, 200000.0);
        s.num_hashes = 2;
        assert_eq!(s.nbuckets(100000.0, hash_mem), 26086);
        // A HashSetOp: its estimate, at most what hash_mem holds of 32-byte entries.
        assert_eq!(setop_nbuckets(100000.0, hash_mem), 100000);
        assert_eq!(setop_nbuckets(1e9, hash_mem), 262144);
    }

    #[test]
    fn matches_postgres() {
        // hashint4(5..10), as Postgres computes them.
        let want = [
            -1330264708i32,
            566031088,
            -978793473,
            -2047600124,
            1672378334,
            -1547814713,
        ];
        for (i, w) in want.iter().enumerate() {
            assert_eq!(hash32(&Value::Int4(i as i32 + 5), &DataType::Int4, None) as i32, *w);
        }
    }
}
