//! Table and index scans, row decoding, and row locking (FOR UPDATE / SHARE).

use super::{BoxNode, ExecCtx, Node, Row};
use crate::catalog::{Index, Table};
use crate::error::{Error, Result, code};
use crate::sql::expr::{Expr, eval, eval_bool};
use crate::sql::plan::{Access, BitmapQual, IndexBounds, RowMark, ScanPlan, Wait};
use crate::storage::keys::{KeyColl, encode_index_value, encode_value, index_prefix, prefix_end};
use crate::storage::row::{ROW_HEADER, ROW_HEADER_EXT, ROW_HEADER_TID, ROW_HEADER_TID_EXT, decode_row};
use crate::txn::TxnScan;
use crate::txn::locks::{RowLockMode, WaitPolicy};
use crate::types::Value;
use std::rc::Rc;
use std::sync::Arc;

/// Split a stored row into its xmin, its heap TID if it has one, and the encoded values
/// (the row's header bytes: `storage::row`).
pub(crate) fn split_header_tid(bytes: &[u8]) -> Result<(u64, Option<(u32, u16)>, &[u8])> {
    let tid = match bytes.first() {
        Some(&(ROW_HEADER | ROW_HEADER_EXT)) => false,
        Some(&(ROW_HEADER_TID | ROW_HEADER_TID_EXT)) => true,
        _ => return Ok((0, None, bytes)),
    };
    let mut pos = 1;
    let xid = crate::storage::sst::get_varint(bytes, &mut pos)?;
    let tid = if tid {
        let block = crate::storage::sst::get_varint(bytes, &mut pos)?;
        let off = crate::storage::sst::get_varint(bytes, &mut pos)?;
        Some((block as u32, off as u16))
    } else {
        None
    };
    Ok((xid, tid, &bytes[pos..]))
}

/// The tuple location and data for an index fetch. Most heap headers
/// have one or two bytes per field. Leave longer fields and any errors
/// to the full decoder. The fetch still visits the same heap page.
#[inline]
fn picked_header(bytes: &[u8]) -> Result<(Option<crate::catalog::heapsim::Tid>, &[u8])> {
    let mut pos = 1;
    let mut short = || -> Option<u16> {
        let lo = *bytes.get(pos)?;
        pos += 1;
        if lo < 128 {
            return Some(lo as u16);
        }
        let hi = *bytes.get(pos)?;
        pos += 1;
        (hi < 128).then_some((lo & 127) as u16 | ((hi as u16) << 7))
    };
    if bytes.first() == Some(&ROW_HEADER_TID)
        && short().is_some()
        && let Some(block) = short()
        && let Some(off) = short()
    {
        return Ok((Some((block as u32, off)), &bytes[pos..]));
    }
    split_header_tid(bytes).map(|(_, tid, data)| (tid, data))
}

/// A stored row's encoded values (after its header).
pub(crate) fn row_data(bytes: &[u8]) -> Result<&[u8]> {
    split_header(bytes).map(|(_, d)| d)
}

/// `row_data` stepping over the header's numbers without reading them (None: not a row
/// with a header, or a truncated one). (Always in line: called for every row a scan's
/// filter reads.)
#[inline(always)]
pub(crate) fn row_data_fast(bytes: &[u8]) -> Option<&[u8]> {
    let n = match *bytes.first()? {
        ROW_HEADER | ROW_HEADER_EXT => 1,
        ROW_HEADER_TID | ROW_HEADER_TID_EXT => 3,
        _ => return None,
    };
    let mut pos = 1;
    for _ in 0..n {
        pos += bytes.get(pos..)?.iter().position(|b| *b < 0x80)? + 1;
    }
    bytes.get(pos..)
}

/// Split a stored row into its xmin and the encoded values.
fn split_header(bytes: &[u8]) -> Result<(u64, &[u8])> {
    let (xid, _, rest) = split_header_tid(bytes)?;
    Ok((xid, rest))
}

/// The heap TID a stored row was written with (None: it has none).
pub fn stored_tid(bytes: &[u8]) -> Option<(u32, u16)> {
    if !matches!(bytes.first(), Some(&(ROW_HEADER_TID | ROW_HEADER_TID_EXT))) {
        return None;
    }
    // (The xmin stepped over unread.)
    let mut pos = 1 + bytes.get(1..)?.iter().position(|b| *b < 0x80)? + 1;
    let block = crate::storage::sst::get_varint(bytes, &mut pos).ok()?;
    let off = crate::storage::sst::get_varint(bytes, &mut pos).ok()?;
    Some((block as u32, off as u16))
}

/// Decode a stored row, filling columns added after it was written.
pub fn decode_table_row(t: &Table, bytes: &[u8]) -> Result<Row> {
    decode_table_row_at(t, None, bytes)
}

/// `decode_table_row` of the row stored under `key` (when known).
pub fn decode_table_row_at(t: &Table, key: Option<&[u8]>, bytes: &[u8]) -> Result<Row> {
    let (xmin, data) = split_header(bytes)?;
    let mut row = decode_row(data)?;
    if row.len() < t.columns.len() {
        for c in &t.columns[row.len()..] {
            row.push(c.missing.clone().unwrap_or(Value::Null));
        }
    }
    row.truncate(t.columns.len());
    super::sizing::note_read(t.oid, xmin, key, &row);
    Ok(row)
}

/// `decode_table_row` building only the columns `need` marks (the others NULL), for a reader
/// that keeps none of the values (a measurement).
pub fn decode_table_row_need(t: &Table, bytes: &[u8], need: &[bool]) -> Result<Row> {
    let (_, data) = split_header(bytes)?;
    let mut row = crate::storage::row::decode_row_need(data, need)?;
    if row.len() < t.columns.len() {
        for c in &t.columns[row.len()..] {
            row.push(c.missing.clone().unwrap_or(Value::Null));
        }
    }
    row.truncate(t.columns.len());
    Ok(row)
}

/// `decode_table_row_need` of row `r` of column block `blk`, decoded from its columns
/// (`ColDir::decoded`, what `decode_value` makes of the bytes `rows_into` writes) with no row
/// made: VACUUM's measure of a table with column blocks (storage format 5).
#[inline(never)]
pub fn decode_table_row_need_block(t: &Table, blk: &crate::storage::sst::Block, r: usize, need: &[bool], scratch: &mut Vec<u8>) -> Result<Row> {
    let dir = blk.col_dir().expect("a column block");
    let mut row = dir.decode_need(&blk.data()[..], r, need, scratch)?;
    if row.len() < t.columns.len() {
        for c in &t.columns[row.len()..] {
            row.push(c.missing.clone().unwrap_or(Value::Null));
        }
    }
    row.truncate(t.columns.len());
    Ok(row)
}

/// Rows VACUUM's measure decoded from their column blocks (`decode_table_row_need_block`), for
/// tests.
pub static NEED_BLOCK_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Encode a table row for storage, written by transaction `xid`.
pub fn encode_table_row(row: &[Value], xid: u64) -> Vec<u8> {
    encode_table_row_at(row, xid, None)
}

/// Encode a table row for storage, written by transaction `xid` as the heap tuple at
/// `tid` (when the heap is modelled).
pub fn encode_table_row_at(row: &[Value], xid: u64, tid: Option<(u32, u16)>) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + row.len() * 10);
    out.push(if tid.is_some() { ROW_HEADER_TID } else { ROW_HEADER });
    crate::storage::sst::put_varint(&mut out, xid);
    if let Some((block, off)) = tid {
        crate::storage::sst::put_varint(&mut out, block as u64);
        crate::storage::sst::put_varint(&mut out, off as u64);
    }
    crate::storage::row::encode_row_into(&mut out, row);
    out
}

/// A stored row's bytes with its heap TID replaced (a table rewrite moved it).
pub fn with_tid(bytes: &[u8], tid: (u32, u16)) -> Result<Vec<u8>> {
    // (Its size at once: the tag, three varints of at most 10 bytes, the rest. Grown push by
    // push it was reallocated twice a row, a COPY's modelled rows stamped with their TIDs.)
    let mut out = Vec::with_capacity(31 + bytes.len());
    let (_, rest) = tid_header(bytes, tid, &mut out)?;
    out.extend_from_slice(rest);
    Ok(out)
}

/// `with_tid` in two parts: the header with the TID, in `head`, and the encoded values; with the row's xmin.
pub(crate) fn tid_header<'a>(bytes: &'a [u8], tid: (u32, u16), head: &mut Vec<u8>) -> Result<(u64, &'a [u8])> {
    let (xid, _, rest) = split_header_tid(bytes)?;
    head.clear();
    head.push(if crate::storage::toast::has_external(bytes) { ROW_HEADER_TID_EXT } else { ROW_HEADER_TID });
    crate::storage::sst::put_varint(head, xid);
    crate::storage::sst::put_varint(head, tid.0 as u64);
    crate::storage::sst::put_varint(head, tid.1 as u64);
    Ok((xid, rest))
}

/// Number of system columns appended to scans that ask for them.
pub const NUM_SYS_COLS: usize = 6;

/// System columns in scan order (after the user columns and the optional key). `tableoid` is
/// the row's own table: a child's, when scanning an inheritance tree.
pub const SYS_COLS: [(&str, crate::types::DataType); NUM_SYS_COLS] = [
    ("ctid", crate::types::DataType::Tid),
    ("xmin", crate::types::DataType::Xid),
    ("cmin", crate::types::DataType::Cid),
    ("xmax", crate::types::DataType::Xid),
    ("cmax", crate::types::DataType::Cid),
    ("tableoid", crate::types::DataType::Oid),
];

/// A stable tuple id for a row key (rows don't move physically, so it's derived from the key).
pub fn ctid_of(key: &[u8]) -> Value {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    Value::Tid((h >> 33) as u32, (h % 0xFFFE) as u16 + 1)
}

/// The heap TID row `key` of `table`, stored as `bytes`, shows: the one stored with it, else
/// (a row stored without, by an ALTER of an engine before 2026-12-24) where the heap model or
/// its estimate has it, else its key's stand-in. Every reader of a row takes this one: a join
/// on ctid compares what two scans of the row show, a Tid Scan finds it by the model.
pub fn shown_tid(table: u32, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> (u32, u16) {
    if let Some(tid) = stored_tid(bytes) {
        return tid;
    }
    if let Some(tid) = super::sizing::modelled_tid(table, key, ctx).or_else(|| super::sizing::estimated_ctid(table, key, &ctx.sess.db)) {
        return tid;
    }
    match ctid_of(key) {
        Value::Tid(b, o) => (b, o),
        _ => (0, 1),
    }
}

/// System column values for a row of `table`: ctid, xmin, cmin, xmax, cmax, tableoid.
/// `xmax` is the transaction that locked or replaced the version, or 0.
pub fn sys_values(key: &[u8], xmin: u64, xmax: u64, table: u32) -> [Value; NUM_SYS_COLS] {
    [
        ctid_of(key),
        Value::Oid(xmin as u32),
        Value::Oid(0),
        Value::Oid(xmax as u32),
        Value::Oid(0),
        Value::Oid(table),
    ]
}

/// The xmin recorded in a stored row.
pub fn row_xmin(bytes: &[u8]) -> Result<u64> {
    Ok(split_header(bytes)?.0)
}

/// The storage key of a row: primary key columns, or the hidden rowid.
pub fn data_key(t: &Table, row: &[Value], rowid: Option<i64>) -> Vec<u8> {
    let mut k = index_prefix(t.oid, 0);
    match t.storage_pkey() {
        Some(cols) => {
            for c in cols {
                encode_value(&mut k, &row[*c], false);
            }
        }
        None => crate::storage::keys::put_int_key(&mut k, rowid.unwrap_or(0)),
    }
    k
}

/// Key of a secondary index entry: index columns then the row's data key suffix (`colls`:
/// the columns' key collations, `BoundIndex::colls`).
pub fn index_entry_key(t: &Table, ix: &Index, keyvals: &[Value], dkey: &[u8], colls: &[Option<KeyColl>]) -> Vec<u8> {
    let mut k = index_value_prefix(t, ix, keyvals, colls);
    k.extend_from_slice(&dkey[8..]);
    k
}

/// `index_entry_key` appended to `out` (a build's entries, end to end).
pub fn index_entry_key_into(out: &mut Vec<u8>, t: &Table, ix: &Index, keyvals: &[Value], dkey: &[u8], colls: &[Option<KeyColl>]) {
    crate::storage::keys::put_u32(out, t.oid);
    crate::storage::keys::put_u32(out, ix.id);
    for (i, (v, c)) in keyvals.iter().zip(&ix.columns).enumerate() {
        encode_index_value(out, v, c.desc, c.nulls_first, colls.get(i).and_then(Option::as_ref));
    }
    out.extend_from_slice(&dkey[8..]);
}

/// `index_entry_key_into` of the key values `keyvals` gives (a DELETE's, read in place).
pub fn index_entry_key_of<'v>(out: &mut Vec<u8>, t: &Table, ix: &Index, keyvals: impl Iterator<Item = &'v Value>, dkey: &[u8], colls: &[Option<KeyColl>]) {
    crate::storage::keys::put_u32(out, t.oid);
    crate::storage::keys::put_u32(out, ix.id);
    for (i, (v, c)) in keyvals.zip(&ix.columns).enumerate() {
        encode_index_value(out, v, c.desc, c.nulls_first, colls.get(i).and_then(Option::as_ref));
    }
    out.extend_from_slice(&dkey[8..]);
}

/// Prefix of index entries with exactly these key values (for uniqueness checks): equal
/// under the columns' collations.
pub fn index_value_prefix(t: &Table, ix: &Index, keyvals: &[Value], colls: &[Option<KeyColl>]) -> Vec<u8> {
    let mut k = index_prefix(t.oid, ix.id);
    for (i, (v, c)) in keyvals.iter().zip(&ix.columns).enumerate() {
        encode_index_value(&mut k, v, c.desc, c.nulls_first, colls.get(i).and_then(Option::as_ref));
    }
    k
}

/// `index_value_prefix` appended to `out` (a unique key's lock key).
pub fn index_value_prefix_into(out: &mut Vec<u8>, t: &Table, ix: &Index, keyvals: &[Value], colls: &[Option<KeyColl>]) {
    crate::storage::keys::put_u32(out, t.oid);
    crate::storage::keys::put_u32(out, ix.id);
    for (i, (v, c)) in keyvals.iter().zip(&ix.columns).enumerate() {
        encode_index_value(out, v, c.desc, c.nulls_first, colls.get(i).and_then(Option::as_ref));
    }
}

pub fn lock_mode(m: RowMark) -> RowLockMode {
    match m {
        RowMark::Update => RowLockMode::Update,
        RowMark::NoKeyUpdate => RowLockMode::NoKeyUpdate,
        RowMark::Share => RowLockMode::Share,
        RowMark::KeyShare => RowLockMode::KeyShare,
    }
}

/// The table's key columns (RelationGetIndexAttrBitmap's INDEX_ATTR_BITMAP_KEY): those of
/// unique indexes without expressions or a predicate, as a foreign key could reference.
/// An UPDATE changing one locks its row FOR UPDATE, else FOR NO KEY UPDATE.
pub fn key_columns(t: &Table, cat: &crate::catalog::Catalog) -> Vec<usize> {
    let mut v: Vec<usize> = Vec::new();
    any_key_column(t, cat, |i| {
        if !v.contains(&i) {
            v.push(i);
        }
        false
    });
    v
}

/// Whether `f` holds for one of the table's key columns (`key_columns`, in its order,
/// possibly more than once): an UPDATE asks of every row whether it changes one.
pub fn any_key_column(t: &Table, cat: &crate::catalog::Catalog, mut f: impl FnMut(usize) -> bool) -> bool {
    if t.pkey.iter().flatten().any(|&i| f(i)) {
        return true;
    }
    for oid in t.indexes.iter().chain(t.pkey_index.iter()) {
        let Some(ix) = cat.index(*oid) else { continue };
        // (A key WITHOUT OVERLAPS is an exclusion constraint here, a unique index in PostgreSQL.)
        let temporal = || t.constraints.iter().any(|c| c.without_overlaps() && c.kind.index() == Some(ix.oid));
        if !(ix.unique || temporal())
            || ix.predicate.is_some()
            || ix.columns.iter().any(|c| !matches!(c.key, crate::catalog::IndexKey::Column(_)))
        {
            continue;
        }
        for c in &ix.columns {
            if let crate::catalog::IndexKey::Column(i) = c.key
                && f(i)
            {
                return true;
            }
        }
    }
    false
}

pub fn wait_policy(w: Wait) -> WaitPolicy {
    match w {
        Wait::Block => WaitPolicy::Block,
        Wait::NoWait => WaitPolicy::NoWait,
        Wait::SkipLocked => WaitPolicy::SkipLocked,
    }
}

/// Key ranges to scan for an index scan.
/// Whether a scan of index `ix` reads its stored entries (btree and hash), rather than the
/// heap with its conditions checked on each row (GiST, SP-GiST, GIN, BRIN).
pub fn reads_entries(ix: &Index) -> bool {
    ix.id != 0 && matches!(ix.method.as_str(), "btree" | "hash")
}

/// Whether index `bix` keeps an entry per row in storage (`index_entry_key`): a btree or
/// hash index with an id of its own, an SP-GiST index of one point column (quad_point_ops'
/// root count reads them, `dml::quad_insert_check`), and a GiST index whose exclusion
/// constraint's first operator is `=` (its check reads the rows sharing that value by their
/// entries). Nothing reads other SP-GiST, GiST, GIN or BRIN entries: their scans and size
/// models read the rows.
pub fn stores_entries(bix: &crate::sql::plan::BoundIndex) -> bool {
    bix.index.id != 0
        && match bix.index.method.as_str() {
            "btree" | "hash" => true,
            "spgist" => bix.index.columns.len() == 1 && matches!(bix.keys.first().map(|k| k.ty()), Some(crate::types::DataType::Point)),
            "gist" => bix.constraint.as_ref().is_some_and(|c| c.exclusion.is_some() && c.leading_eq),
            _ => false,
        }
}

fn ranges(
    t: &Table,
    ix: &Index,
    b: &IndexBounds,
    ctx: &ExecCtx,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    if !matches!(ix.method.as_str(), "btree" | "hash") {
        let p = index_prefix(t.oid, 0);
        return Ok(vec![(p.clone(), prefix_end(&p))]);
    }
    ranges_from(ix, b, index_prefix(t.oid, ix.id), 0, ctx)
}

/// `ranges` of a rescan, into the last scan's (`last`) buffers when both are one key's range
/// of a btree index (equalities on its columns, nothing else): a kept point lookup's rescan
/// makes its key without allocating.
fn ranges_again(
    t: &Table,
    ix: &Index,
    b: &IndexBounds,
    mut last: Vec<(Vec<u8>, Vec<u8>)>,
    ctx: &ExecCtx,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    if last.len() != 1 || ix.method != "btree" || b.any.is_some() || b.lower.is_some() || b.upper.is_some() {
        return ranges(t, ix, b, ctx);
    }
    let (mut start, mut end) = last.pop().expect("a range");
    start.clear();
    start.extend_from_slice(&t.oid.to_be_bytes());
    start.extend_from_slice(&ix.id.to_be_bytes());
    for (i, e) in b.eq.iter().enumerate() {
        let v = eval(e, &[], ctx)?;
        if v.is_null() {
            return Ok(Vec::new());
        }
        let v = padded(v, b.pad(i));
        let c = &ix.columns[i];
        encode_index_value(&mut start, &v, c.desc, c.nulls_first, b.coll(i));
    }
    // (`prefix_end`.)
    end.clear();
    end.extend_from_slice(&start);
    while let Some(l) = end.last_mut() {
        if *l < 0xFF {
            *l += 1;
            break;
        }
        end.pop();
    }
    if end.is_empty() {
        end.resize(start.len() + 1, 0xFF);
    }
    last.push((start, end));
    #[cfg(debug_assertions)]
    assert_eq!(last, ranges(t, ix, b, ctx)?, "a rescan's range");
    Ok(last)
}

/// A bpchar probe of a char(`pad`) key as the key is stored: without its trailing spaces,
/// padded to `pad` characters. One longer than that stays trimmed: bytewise it equals no
/// key (every key is `pad` characters), and a key collation keys both trimmed, so under a
/// nondeterministic one it finds the keys bpchareq calls equal. Still one search, as in
/// PostgreSQL.
pub(super) fn padded(v: Value, pad: Option<usize>) -> Value {
    let (Some(n), Value::Text(s)) = (pad, &v) else { return v };
    let t = s.trim_end_matches(' ');
    let len = t.chars().count();
    if len >= n {
        return if t.len() == s.len() { v } else { Value::Text(t.into()) };
    }
    let mut out = String::with_capacity(t.len() + n - len);
    out.push_str(t);
    out.extend(std::iter::repeat_n(' ', n - len));
    Value::Text(out.into())
}

/// `ranges` of the entries starting with `prefix` (the index's, and the key bytes of its
/// first `col0` columns), `b` bounding the columns after.
pub(super) fn ranges_from(ix: &Index, b: &IndexBounds, mut prefix: Vec<u8>, col0: usize, ctx: &ExecCtx) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    for (i, e) in b.eq.iter().enumerate() {
        let v = eval(e, &[], ctx)?;
        if v.is_null() {
            return Ok(Vec::new());
        }
        let v = padded(v, b.pad(col0 + i));
        let c = &ix.columns[col0 + i];
        encode_index_value(&mut prefix, &v, c.desc, c.nulls_first, b.coll(col0 + i));
    }
    let ncol = col0 + b.eq.len();
    if let Some(any) = &b.any {
        let arr = eval(any, &[], ctx)?;
        let Value::Array(a) = arr else {
            return Ok(Vec::new());
        };
        let desc = ix.columns.get(ncol).is_some_and(|c| c.desc);
        let kc = b.coll(ncol);
        let pad = b.pad(ncol);
        let mut keys: Vec<Vec<u8>> = a
            .items
            .iter()
            .filter(|v| !v.is_null())
            .map(|v| padded(v.clone(), pad))
            .map(|v| {
                let mut k = prefix.clone();
                encode_index_value(&mut k, &v, desc, false, kc);
                k
            })
            .collect();
        keys.sort();
        keys.dedup();
        return Ok(keys
            .into_iter()
            .map(|k| (k.clone(), prefix_end(&k)))
            .collect());
    }
    if b.lower.is_none() && b.upper.is_none() {
        return Ok(vec![(prefix.clone(), prefix_end(&prefix))]);
    }
    let desc = ix.columns.get(ncol).is_some_and(|c| c.desc);
    // (Where the column's NULLs are in key order: first or last.)
    let nulls_first = ix.columns.get(ncol).is_some_and(|c| c.nulls_first);
    let enc = |v: &Value| {
        let mut k = prefix.clone();
        encode_index_value(&mut k, v, desc, nulls_first, b.coll(ncol));
        k
    };
    // Bounds in key order: for DESC columns, the value's lower bound becomes the key's upper.
    let (lo, hi) = if desc {
        (b.upper.as_ref(), b.lower.as_ref())
    } else {
        (b.lower.as_ref(), b.upper.as_ref())
    };
    let null_key = enc(&Value::Null);
    let start = match lo {
        Some((e, incl)) => {
            let v = eval(e, &[], ctx)?;
            if v.is_null() {
                return Ok(Vec::new());
            }
            let k = enc(&v);
            if *incl { k } else { prefix_end(&k) }
        }
        // NULLs first: skip them.
        None if nulls_first => prefix_end(&null_key),
        None => prefix.clone(),
    };
    let end = match hi {
        Some((e, incl)) => {
            let v = eval(e, &[], ctx)?;
            if v.is_null() {
                return Ok(Vec::new());
            }
            let k = enc(&v);
            if *incl { prefix_end(&k) } else { k }
        }
        // NULLs last: stop before them.
        None if !nulls_first => null_key,
        None => prefix_end(&prefix),
    };
    if start >= end {
        return Ok(Vec::new());
    }
    Ok(vec![(start, end)])
}

/// The columns of its rows scan `s` decodes: what is needed above it (`need`), and what
/// its own conditions read. None: all of them.
fn scan_need(s: &ScanPlan, need: Option<&[bool]>, ctx: &ExecCtx) -> Option<Rc<[bool]>> {
    let need = need?;
    let plain_access = match (&s.access, &s.index) {
        (Access::Seq | Access::Unplanned, None) => true,
        // (And a native access method's ordered scan, pgvector's: its rows are fetched whole.)
        (Access::Index { .. } | Access::Bitmap(..), Some((ix, b))) => {
            (ix.method == "btree" && b.order.is_empty())
                || (matches!(s.access, Access::Index { .. }) && crate::ext::index_am::routine_by_name(&ctx.catalog(), &ix.method).is_some())
        }
        (Access::Bitmap(..), None) => true,
        _ => false,
    };
    if !plain_access
        || s.mark.is_some()
        || s.current_of.is_some()
        || s.sample.is_some()
        || ctx.instrumented()
    {
        return None;
    }
    let mut out = need[..need.len().min(s.table.columns.len())].to_vec();
    if let Some(f) = &s.filter
        && !super::need::mark(f, &mut out)
    {
        return None;
    }
    // (Only columns that aren't all needed are worth a mask.)
    if out.len() >= s.table.columns.len() && out.iter().all(|b| *b) {
        return None;
    }
    Some(Rc::from(out))
}

/// A foreign table's scan: postgres_fdw's (another wrapper fails as planning would).
#[inline(never)]
fn open_foreign(s: &ScanPlan, need: Option<&[bool]>, ctx: &ExecCtx) -> Result<BoxNode> {
    let epq = ctx.epq.borrow().clone();
    if let Some(test) = epq.as_ref().and_then(|m| m.get(&(s as *const ScanPlan as usize))) {
        return epq_copy_scan(s, test.as_ref().map(|(k, _)| &k[..]), ctx);
    }
    let cat = ctx.catalog();
    if crate::ext::postgres_fdw::scan::is_postgres_fdw(&cat, &s.table) {
        return crate::ext::postgres_fdw::scan::open(s, need, ctx);
    }
    if crate::ext::file_fdw::is_file_table(&cat, &s.table) {
        return crate::ext::file_fdw::open(s, need, ctx);
    }
    Err(cat.fdw_routine_error(&s.table).unwrap_or_else(|| crate::error::internal("foreign table without a wrapper")))
}

/// Whether evaluating key `e` can be seen apart from its value and its error: it runs a
/// sub-select (an InitPlan, whose scans are counted and SIRead-locked), a volatile function or
/// a user's (a notice). PostgreSQL evaluates run-time keys at the scan's first fetch only
/// (ExecIndexScan's ExecReScan), so a scan never fetched runs none: `deferred_keys`.
fn key_runs(e: &Expr) -> bool {
    let mut v = false;
    e.walk(&mut |x| match x {
        Expr::Subquery(_) => v = true,
        Expr::Call(d, ..) if d.volatility == 'v' || d.oid >= 16384 => v = true,
        // (A cast to a domain runs its CHECK constraints, which can call a function: user code
        // without a call node in the key, agent 356's review.)
        Expr::CoerceToDomain(_, d) if domain_runs(d) => v = true,
        _ => {}
    });
    v
}

/// Whether casting to domain `d` runs something (`key_runs`): one of its CHECK constraints
/// (its base domain's too) does.
fn domain_runs(d: &crate::sql::expr::DomainCoerce) -> bool {
    d.checks.iter().any(|(_, e)| key_runs(e))
        || d.base.as_deref().is_some_and(domain_runs)
        || d.fields.iter().any(|(_, f)| domain_runs(f))
}

/// Whether one of `b`'s keys runs something (`key_runs`).
fn bounds_run(b: &IndexBounds) -> bool {
    b.eq.iter()
        .chain(b.any.iter())
        .chain(b.lower.iter().map(|(e, _)| e))
        .chain(b.upper.iter().map(|(e, _)| e))
        .any(key_runs)
        || b.skip.as_ref().is_some_and(|sk| bounds_run(&sk.bounds))
}

/// A scan's keys that run something (`key_runs`) evaluated once, as PostgreSQL evaluates a
/// run-time key once as its scan begins (ExecIndexEvalRuntimeKeys): the bounds with their values
/// in place, and each key with its value, for the conditions the scan checks on its rows (which
/// would run the key again on each). (`any` and a skip scan's keys as they were.) A key's error
/// is the scan's as it begins, as PostgreSQL's run-time keys' is.
fn bind_running(b: &IndexBounds, ctx: &ExecCtx) -> Result<(IndexBounds, Vec<(Expr, Expr)>)> {
    let mut out = b.clone();
    let mut done: Vec<(Expr, Expr)> = Vec::new();
    let mut fix = |e: &mut Expr| -> Result<()> {
        if !key_runs(e) {
            return Ok(());
        }
        let v = match done.iter().find(|(k, _)| k.same_as(e)) {
            Some((_, v)) => v.clone(),
            None => {
                let v = Expr::Const(eval(e, &[], ctx)?, e.ty());
                done.push((e.clone(), v.clone()));
                v
            }
        };
        *e = v;
        Ok(())
    };
    for e in &mut out.eq {
        fix(e)?;
    }
    if let Some((e, _)) = &mut out.lower {
        fix(e)?;
    }
    if let Some((e, _)) = &mut out.upper {
        fix(e)?;
    }
    Ok((out, done))
}

/// The STABLE calls among index `ix`'s keys `b` and its conditions `quals` (a GiST or SP-GiST
/// operator's, not a range's) run once each as the scan binds them (`ExecCtx::bind_call`): its
/// range and its conditions on each row read their values, not the calls again. A hash index's scan re-checks each of its rows with the condition as written,
/// as PostgreSQL's (hashgettuple's recheck evaluates indexqualorig), running the call again on
/// each (`rechecks_every_row`).
fn bind_key_calls(ix: &Index, b: &IndexBounds, quals: &[crate::sql::plan::IndexQual], ctx: &ExecCtx) -> Result<()> {
    if rechecks_every_row(ix) {
        return Ok(());
    }
    let mut calls: Vec<crate::sql::expr::Subquery> = Vec::new();
    let keys = b.eq.iter().chain(b.any.iter()).chain(b.lower.iter().map(|(e, _)| e)).chain(b.upper.iter().map(|(e, _)| e));
    for e in keys.chain(quals.iter().map(|q| &q.expr)) {
        e.walk(&mut |x| {
            if let Expr::Subquery(s) = x
                && s.func == Some('s')
                && !calls.iter().any(|c| c.id == s.id)
            {
                calls.push((**s).clone());
            }
        });
    }
    for s in calls {
        ctx.bind_call(&s)?;
    }
    Ok(())
}

/// An index scan's conditions (`Access::Index`'s quals; none for another access).
fn index_quals(s: &ScanPlan) -> &[crate::sql::plan::IndexQual] {
    match &s.access {
        Access::Index { quals, .. } => quals,
        _ => &[],
    }
}

/// Whether PostgreSQL re-checks every row index `ix`'s scan returns with its conditions as
/// written: a hash index's (its hash codes collide). (A lossy GiST operator's candidates are
/// re-checked so too, which roll's scan doesn't model: it checks its own candidates, with the
/// bound value.)
fn rechecks_every_row(ix: &Index) -> bool {
    ix.method == "hash"
}

/// `e` with each of `keys` (`bind_running`'s) in place as its value.
fn with_values(e: &Expr, keys: &[(Expr, Expr)]) -> Expr {
    e.clone().rewrite(&mut |x| match keys.iter().find(|(k, _)| k.same_as(&x)) {
        Some((_, v)) => v.clone(),
        None => x,
    })
}

/// Whether one of a bitmap's index scans has a key that runs something (`key_runs`).
fn bitmap_runs(q: &BitmapQual) -> bool {
    match q {
        BitmapQual::Index { bounds, .. } => bounds_run(bounds),
        BitmapQual::And(list) | BitmapQual::Or(list) => list.iter().any(bitmap_runs),
    }
}

/// A btree or hash index scan with a key that runs something (`key_runs`): opened unbound,
/// its keys evaluated and its ranges decided as it begins (`ScanNode::bind_keys`), and none of
/// the decisions its keys' values feed taken at open (the point probe, `bind_scan`'s).
fn deferred_keys(s: &ScanPlan) -> bool {
    s.current_of.is_none()
        && matches!(s.access, Access::Index { .. })
        && s.index.as_ref().is_some_and(|(ix, b)| matches!(ix.method.as_str(), "btree" | "hash") && bounds_run(b))
}

/// The key ranges scan `s` reads, its keys evaluated (WHERE CURRENT OF: its cursor's row).
fn open_ranges(s: &ScanPlan, ctx: &ExecCtx) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    Ok(match (&s.current_of, &s.index) {
        (Some(c), _) => {
            // WHERE CURRENT OF: exactly the cursor's current row.
            let name = match eval(c, &[], ctx)? {
                Value::Null => {
                    return Err(Error::new(
                        code::NULL_VALUE_NOT_ALLOWED,
                        "cursor variable is null",
                    ));
                }
                v => crate::types::text::format_value(&v, &crate::types::DataType::Text, ctx.fmt()),
            };
            let cursors = ctx.sess.cursors.borrow();
            let Some(cur) = cursors.get(&name) else {
                return Err(Error::new(
                    code::INVALID_CURSOR_NAME,
                    format!("cursor \"{name}\" does not exist"),
                ));
            };
            match cur.current_key(&name, s.table.oid, &s.table.name, &ctx.catalog())? {
                Some(key) => vec![(key.to_vec(), prefix_end(&key))],
                // (Another member's row: an empty range.)
                None => {
                    let p = index_prefix(s.table.oid, 0);
                    vec![(p.clone(), p)]
                }
            }
        }
        _ => match &s.index {
            Some((ix, b)) => {
                // (A btree or hash scan's keys are bound as it begins: `deferred_keys`.)
                if !matches!(ix.method.as_str(), "btree" | "hash") {
                    bind_key_calls(ix, b, index_quals(s), ctx)?;
                }
                ranges(&s.table, ix, b, ctx)?
            }
            None => {
                let p = index_prefix(s.table.oid, 0);
                vec![(p.clone(), prefix_end(&p))]
            }
        },
    })
}

/// A scan whose keys failed to evaluate as it opened (a run-time key, a TID list, WHERE
/// CURRENT OF's cursor): PostgreSQL evaluates them at the first fetch (ExecIndexScan's
/// ExecReScan of its run-time keys, TidNext's TidListEval), so the error comes then, and a
/// scan never fetched (a hash join's outer side over an empty inner side) raises none.
struct FailOnRead(Option<Error>);

impl Node for FailOnRead {
    fn next(&mut self, _ctx: &ExecCtx) -> Result<Option<Row>> {
        match self.0.take() {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }
}

/// (`shared`: the plan node `s` is the part of, which the scan's node reads `s` through.)
pub fn open_scan(s: &ScanPlan, shared: Option<&Arc<crate::sql::plan::Plan>>, need: Option<&[bool]>, ctx: &ExecCtx) -> Result<BoxNode> {
    if ctx.gone_rels.borrow().contains(&s.table.oid) {
        return Ok(Box::new(super::nodes::VecNode::new(Vec::new())));
    }
    if super::others::barred(&s.table, ctx) {
        // (WHERE CURRENT OF finds its cursor first.)
        let cursor = s.current_of.is_some().then(|| open_ranges(s, ctx).err()).flatten();
        let error = cursor.unwrap_or_else(|| crate::sql::binder::perms::others_temporary("access"));
        return Ok(Box::new(super::others::Refused::of(s, error)));
    }
    #[cfg(debug_assertions)]
    if s.secured.is_some() {
        crate::sql::binder::optimize::check_security_order(&ctx.catalog(), s)?;
    }
    if s.table.foreign.is_some() {
        return open_foreign(s, need, ctx);
    }
    super::sizing::opens(s.table.oid, ctx)?;
    let raw_need = need;
    let need = scan_need(s, need, ctx);
    // (What the nodes above read, when the scan decodes a mask: before its filter's columns. Only
    // a filtered sequential scan's rows leave columns out, `Decode::late`: an index scan, a point
    // read's, makes no copy.)
    let above: Option<Rc<[bool]>> = (s.filter.is_some() && s.index.is_none())
        .then_some(())
        .and(need.as_ref())
        .and(raw_need)
        .map(|n| Rc::from(&n[..n.len().min(s.table.columns.len())]));
    let epq = ctx.epq.borrow().clone();
    if let Some(test) = epq.as_ref().and_then(|m| m.get(&(s as *const ScanPlan as usize))) {
        return epq_scan(s, test.as_ref(), ctx);
    }
    // (The catalog by reference: a count every session's statements write.)
    if let Some(name) = ctx.with_catalog(|cat| cat.views.get(&s.table.oid).filter(|v| !v.populated).map(|v| v.name.clone())) {
        return Err(Error::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("materialized view \"{name}\" has not been populated"),
        )
        .hint("Use the REFRESH MATERIALIZED VIEW command."));
    }
    // (A key that fails to evaluate (a run-time key's sub-select, WHERE CURRENT OF's cursor)
    // fails the scan as it begins: `FailOnRead`.)
    // (A key that runs something: not evaluated now, `deferred_keys`.)
    let deferred = deferred_keys(s);
    let ranges = match if deferred { Ok(Vec::new()) } else { open_ranges(s, ctx) } {
        Ok(r) => r,
        Err(e) => return Ok(Box::new(FailOnRead(Some(e)))),
    };
    // (EXPLAIN ANALYZE's index searches are counted as the scan begins: `ScanNode::begin`,
    // `Run`.)
    let searches = match (&s.index, &s.current_of) {
        (Some((ix, b)), None) if !deferred => super::skipcount::count(&s.table, ix, b, &ranges, ctx),
        _ => 0,
    };
    // A bitmap heap scan: the rows the bitmap selects, in heap order. A TID scan: the rows
    // at its TIDs, when the heap model says which (`tid_keys`), their conditions checked
    // on each (the filter has them).
    // (What the bitmap index scans found: `BitmapNotes`.)
    // (A bitmap heap scan's index scans run as it begins, at its first read: `BitmapRun`.)
    let mut pending = false;
    let keyed = match (&s.access, &s.current_of) {
        (Access::Bitmap(q, _), None) => {
            bitmap_at_init(&s.table, q, ctx)?;
            // (An error deciding (a bound's, a read's, a cancel) is the scan's at its first read,
            // `FailOnRead`, as the bitmap's index scans would raise it as it begins: not run again.)
            // (Not when a key runs something: its index scans evaluate it as they begin.)
            match if bitmap_runs(q) { Ok(None) } else { dense_bitmap_scan(s, q, raw_need, false, false, ctx) } {
                Ok(Some(node)) => return Ok(node),
                Ok(None) => {}
                Err(e) => return Ok(Box::new(FailOnRead(Some(e)))),
            }
            let stat = if super::pgstat::scan_counts(ctx) {
                StatTarget::Fetched(s.table.oid)
            } else {
                StatTarget::Off
            };
            pending = true;
            Some((Vec::new(), Default::default(), stat))
        }
        // (heap_fetch counts nothing in the statistics.)
        (Access::Tid { quals, .. }, None) => match tid_keys(s, quals, ctx) {
            Ok(k) => k.map(|k| (k, Default::default(), StatTarget::Off)),
            // (TidListEval's error, at the first fetch.)
            Err(e) => return Ok(Box::new(FailOnRead(Some(e)))),
        },
        _ => None,
    };
    if let Some((keys, fetched, stat)) = keyed {
        let mut plan = s.clone();
        plan.access = Access::Seq;
        // (A bitmap's filter loses the conditions its index scans checked as it begins:
        // `ScanNode::run_bitmap`.)
        return Ok(Box::new(ScanNode {
            stat,
            sample: None,
            only: None,
            key: s as *const ScanPlan as usize,
            need: if matches!(s.access, Access::Bitmap(..)) && s.index.is_none() { need } else { None },
            above: None,
            plan: super::planref::PlanRef::Own(Box::new(plan)),
            phase: Phase::Begun(Vec::new()),
            cur_range: 0,
            iter: None,
            rb: Default::default(),
            rb_max: RB_MIN as u32,
            held: false,
            one: None,
            run_blocks: Vec::new(),
            hstream: None,
            hstream_tried: false,
            any_order: false,
            skip: None,
            rev: false,
            kills: None,
            secondary: false,
            emitted: 0,
            keys: Some(if pending {
                Keys::Pending(Box::new(Run::Bitmap(BitmapRun {
                    // (Its node in the shared plan, which open_node always passes. A copy would key
                    // EXPLAIN ANALYZE's counts per bitmap node at its own addresses, lost.)
                    src: match shared {
                        Some(src) => super::planref::PlanRef::Shared(src.clone()),
                        None => {
                            debug_assert!(!ctx.instrumented(), "a bitmap scan under EXPLAIN ANALYZE without its shared plan");
                            super::planref::PlanRef::Own(Box::new(s.clone()))
                        }
                    },
                    above: raw_need.map(<[bool]>::to_vec),
                })))
            } else {
                Keys::List(keys.into_iter())
            }),
            ios: false,
            ios_entries: None,
            tid_order: false,
            sorted: None,
            streamed: false,
            par: None,
            par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
            bound: None,
            in_order: None,
            prefilter: None,
            toast: None,
            filter_cols: None,
            lazy: None,
            kfilter: None,
            implied: false,
            rest: None,
            point: false,
            proj: None,
            erb: Default::default(),
            spare: None,
            probe: Probe::Not,
            plan_decided: None,
            fscan: None,
            fetch_calls: 0,
            dscan: None,
            fmask: None,
            plain: None,
            next_mode: NEXT_UNDECIDED,
            ios_slots: None,
            ios_est: None,
            #[cfg(debug_assertions)]
            kept_cols: None,
            erow: Vec::new(),
            epos: 0,
            owned: false,
            run: Default::default(),
            pending: None,
            distinct: false,
            blocks: Default::default(),
            prune_next: 0,
            est_prune: None,
            nblocks: None,
            fetcher: None,
            fetched,
            batch: FETCH_BATCH_MIN as u32,
            ios_cols: None,
            am: None,
            keyset: None,
            ios_vis: None,
        }));
    }
    // A GiST point_ops index scan: the rows the index's consistent and distance functions
    // return, in the order the scan does (gistgettuple); its exact conditions aren't
    // checked again.
    if s.current_of.is_none()
        && let (Access::Index { quals, .. }, Some((ix, b))) = (&s.access, &s.index)
        && ix.method == "gist"
        && let Some((keys, filter)) = match gist_point_scan(s, ix, quals, b, ctx) {
            Ok(k) => k,
            Err(e) => return Ok(Box::new(FailOnRead(Some(e)))),
        }
    {
        let mut plan = s.clone();
        plan.access = Access::Seq;
        plan.index = None;
        plan.filter = filter;
        return Ok(keyed_scan(s, plan, ix, keys, None, searches, ctx));
    }
    // A KNN scan of a GiST index the search structures place: nearest-first (`knn_scan`).
    if let Some(node) = knn_scan(s, &ranges, searches, ctx)? {
        return Ok(node);
    }
    // A GiST or SP-GiST index scan (not read by its entries: `reads_entries`): the rows
    // its search structure places near the conditions (`search`), those they hold for, in
    // heap order.
    if s.current_of.is_none()
        && let (Access::Index { quals, .. }, Some((ix, b))) = (&s.access, &s.index)
        && !reads_entries(ix)
        && matches!(ix.method.as_str(), "gist" | "spgist")
        && b.order.is_empty()
        // (An index-only scan under EXPLAIN ANALYZE counts its heap fetches as it goes.)
        && !(matches!(s.access, Access::Index { only: true, .. }) && ctx.instrumented())
        // (Decided here exactly as the search decides, searched as it begins: `Run::Searched`.)
        && let Some(sd) = searched(&s.table, ix, quals, ctx)?
        && let Some(prep) = sd.prepare(ctx)?
    {
        let mut plan = s.clone();
        plan.access = Access::Seq;
        plan.index = None;
        let stat = if super::pgstat::scan_counts(ctx) { StatTarget::Index(ix.oid) } else { StatTarget::Off };
        return Ok(Box::new(ScanNode {
            stat,
            sample: None,
            only: None,
            key: s as *const ScanPlan as usize,
            need: None,
            above: None,
            plan: super::planref::PlanRef::Own(Box::new(plan)),
            phase: Phase::Begun(Vec::new()),
            cur_range: 0,
            iter: None,
            rb: Default::default(),
            rb_max: RB_MIN as u32,
            held: false,
            one: None,
            run_blocks: Vec::new(),
            hstream: None,
            hstream_tried: false,
            any_order: false,
            skip: None,
            rev: false,
            kills: None,
            secondary: false,
            emitted: 0,
            keys: Some(Keys::Pending(Box::new(Run::Searched(Box::new(SearchedRun {
                src: match shared {
                    Some(src) => super::planref::PlanRef::Shared(src.clone()),
                    None => super::planref::PlanRef::Own(Box::new(s.clone())),
                },
                searched: sd,
                prep: Some(prep),
                searches,
            }))))),
            ios: false,
            ios_entries: None,
            tid_order: false,
            sorted: None,
            streamed: false,
            par: None,
            par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
            bound: None,
            in_order: None,
            prefilter: None,
            toast: None,
            filter_cols: None,
            lazy: None,
            kfilter: None,
            implied: false,
            rest: None,
            point: false,
            proj: None,
            erb: Default::default(),
            spare: None,
            probe: Probe::Not,
            plan_decided: None,
            fscan: None,
            fetch_calls: 0,
            dscan: None,
            fmask: None,
            plain: None,
            next_mode: NEXT_UNDECIDED,
            ios_slots: None,
            ios_est: None,
            #[cfg(debug_assertions)]
            kept_cols: None,
            erow: Vec::new(),
            epos: 0,
            owned: false,
            run: Default::default(),
            pending: None,
            distinct: false,
            blocks: Default::default(),
            prune_next: 0,
            est_prune: None,
            nblocks: None,
            fetcher: None,
            fetched: Default::default(),
            batch: FETCH_BATCH_MIN as u32,
            ios_cols: None,
            am: None,
            keyset: None,
            ios_vis: None,
        }));
    }
    // An index of a native access method (pgvector's ivfflat and hnsw): the rows its scan
    // returns, in its order (approximate: the scan's, not the distances' own).
    if s.current_of.is_none()
        && let (Access::Index { .. }, Some((ix, b))) = (&s.access, &s.index)
        && let Some(r) = crate::ext::index_am::routine_by_name(&ctx.catalog(), &ix.method)
    {
        let bix = crate::sql::binder::bound_indexes(&s.table, ctx)?
            .into_iter()
            .find(|b| b.index.oid == ix.oid)
            .ok_or_else(|| crate::error::internal("index not found"))?;
        // (Its ORDER BY arguments are evaluated, the scan opened and counted at its first fetch:
        // `next_stored`.)
        let orderbys = b
            .order
            .iter()
            .map(|k| match &k.expr {
                crate::sql::expr::Expr::Call(_, args, _) if args.len() == 2 => Some(args[1].clone()),
                _ => None,
            })
            .collect();
        let mut state = crate::ext::index_am::ScanState::pending(r, ix, &bix.keys, orderbys, searches, ctx);
        // (SSI: the index's relation SIRead-locked at the first fetch, as index_beginscan locks
        // an access method's without predicate locks of its own (ampredlocks false: pgvector's
        // HNSW and IVFFlat); each row as it's fetched, before its recheck, as
        // heapam_index_fetch_tuple does: `next_stored`.)
        if predicate_locked(&s.table, ctx) {
            state.lock = Some((ix.oid, ranges.clone()));
            state.lock_rows = true;
        }
        let mut plan = s.clone();
        plan.access = Access::Seq;
        plan.index = None;
        let stat = if super::pgstat::scan_counts(ctx) { StatTarget::Index(ix.oid) } else { StatTarget::Off };
        return Ok(Box::new(ScanNode {
            stat,
            sample: None,
            only: None,
            key: s as *const ScanPlan as usize,
            // (Only the columns read above: a candidate the filter drops needn't have its
            // vector decoded.)
            need: need.clone(),
            above: None,
            plan: super::planref::PlanRef::Own(Box::new(plan)),
            phase: Phase::Begun(Vec::new()),
            cur_range: 0,
            iter: None,
            rb: Default::default(),
            rb_max: RB_MIN as u32,
            held: false,
            one: None,
            run_blocks: Vec::new(),
            hstream: None,
            hstream_tried: false,
            any_order: false,
            skip: None,
            rev: false,
            kills: None,
            secondary: false,
            emitted: 0,
            keys: None,
            ios: false,
            ios_entries: None,
            tid_order: false,
            sorted: None,
            streamed: false,
            par: None,
            par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
            bound: None,
            in_order: None,
            prefilter: None,
            toast: None,
            filter_cols: None,
            lazy: None,
            kfilter: None,
            implied: false,
            rest: None,
            point: false,
            proj: None,
            erb: Default::default(),
            spare: None,
            probe: Probe::Not,
            plan_decided: None,
            fscan: None,
            fetch_calls: 0,
            dscan: None,
            fmask: None,
            plain: None,
            next_mode: NEXT_UNDECIDED,
            ios_slots: None,
            ios_est: None,
            #[cfg(debug_assertions)]
            kept_cols: None,
            erow: Vec::new(),
            epos: 0,
            owned: false,
            run: Default::default(),
            pending: None,
            distinct: false,
            blocks: Default::default(),
            prune_next: 0,
            est_prune: None,
            nblocks: None,
            fetcher: None,
            fetched: Default::default(),
            batch: FETCH_BATCH_MIN as u32,
            ios_cols: None,
            am: Some(Box::new(state)),
            keyset: None,
            ios_vis: None,
        }));
    }
    if s.index.is_none() && s.current_of.is_none() && s.sample.is_some() {
        // A sequential scan reads (and may prune) every page. (A plain one prunes each page
        // as it reaches it: `ScanNode::prune_to`.)
        super::sizing::scanned(s.table.oid, ctx);
    }
    // An index a made operator class orders: stored in its values' own byte order, its
    // rows are put in the class's order.
    if s.current_of.is_none()
        && let Some((_, b)) = &s.index
        && !b.order.is_empty()
    {
        let mut fwd = s.clone();
        fwd.reverse = false;
        fwd.limit = None;
        let inner = open_scan_as(&fwd, None, s as *const ScanPlan as usize, ranges, None, None, deferred, ctx)?;
        // A GiST circle or polygon distance is lossy (rechecked on the heap row), which an
        // index-only scan can't do.
        let lossy_ios = matches!(s.access, Access::Index { only: true, .. })
            && s.index.as_ref().is_some_and(|(ix, _)| ix.method == "gist")
            && b.order.iter().any(|k| {
                matches!(&k.expr, crate::sql::expr::Expr::Call(_, args, _)
                    if args.first().is_some_and(|a| matches!(a.ty(), crate::types::DataType::Circle | crate::types::DataType::Polygon)))
            });
        return Ok(Box::new(Reordered {
            inner: Some(inner),
            lossy_ios,
            keys: b.order.clone(),
            reverse: s.reverse,
            limit: s.limit,
            rows: Vec::new().into_iter(),
            emitted: 0,
        }));
    }
    if s.reverse
        && s.index.is_some()
        && s.current_of.is_none()
        && matches!(s.access, Access::Index { only: true, .. })
        && ctx.instrumented()
    {
        // A backward index-only scan under EXPLAIN ANALYZE: the forward one's rows, last
        // first (its heap fetches are the forward scan's, apportioned). Otherwise a backward
        // scan reads its ranges in descending order, as far as its rows are asked for.
        let mut fwd = s.clone();
        fwd.reverse = false;
        fwd.limit = None;
        let inner = open_scan_as(&fwd, None, s as *const ScanPlan as usize, ranges, need, None, deferred, ctx)?;
        return Ok(Box::new(Backward {
            inner: Some(inner),
            rows: Vec::new(),
            limit: s.limit,
            emitted: 0,
            key: s as *const ScanPlan as usize,
            fetches: None,
        }));
    }
    open_scan_as(s, shared, s as *const ScanPlan as usize, ranges, need, above, deferred, ctx)
}

/// A scan over `ranges`, counted (EXPLAIN ANALYZE) as the scan `key`.
fn open_scan_as(
    s: &ScanPlan,
    shared: Option<&Arc<crate::sql::plan::Plan>>,
    key: usize,
    ranges: Vec<(Vec<u8>, Vec<u8>)>,
    need: Option<Rc<[bool]>>,
    above: Option<Rc<[bool]>>,
    // (`deferred_keys`, decided once by `open_scan`.)
    deferred: bool,
    ctx: &ExecCtx,
) -> Result<BoxNode> {
    // (A partial index's implied conjuncts left out: the node owns that plan.)
    let reduced = pred_reduced(s);
    let (s, shared) = match &reduced {
        Some(r) => (r, None),
        None => (s, shared),
    };
    let secondary = s.current_of.is_none() && s.index.as_ref().is_some_and(|(ix, _)| reads_entries(ix));
    let only = s.current_of.as_ref().map(|_| ranges[0].0.clone());
    let rev = s.reverse && s.index.is_some() && only.is_none();
    let sample = s
        .sample
        .as_deref()
        .map(|ts| Sampler::new(ts, ctx))
        .transpose()?;
    let ios_cols = if secondary && only.is_none() {
        index_only_columns(s, ctx)
    } else {
        None
    };
    // A `roll_pk_clustered` table's rows come in key order, as stored (read as they come,
    // its pages pruned as a sequential scan's are).
    let clustered = s.table.storage_pkey().is_some() && s.table.pk_clustered();
    let heap_read = s
        .index
        .as_ref()
        .is_some_and(|(ix, _)| !matches!(ix.method.as_str(), "btree" | "hash"));
    let tid_order =
        !clustered && only.is_none() && (s.index.is_none() || secondary || heap_read);
    // (Keys that run something: bound as it begins, `ScanNode::bind_keys`.)
    let deferred = deferred && only.is_none();
    let Bound { ranges, kills, ios_entries, skip, stat, mut begin } = if deferred {
        Bound { ranges, kills: None, ios_entries: None, skip: None, stat: StatTarget::Off, begin: Begin { only: false, prune: false, ios: false, bind: true } }
    } else {
        bind_scan(s, ranges, only.is_some(), rev, None, ctx)?
    };
    // (Its pages pruned as it begins, as a sequential scan's are.)
    begin.prune = clustered && only.is_none() && s.index.is_none() && s.sample.is_none();
    let ios = matches!(s.access, Access::Index { only: true, .. }) && ctx.instrumented();
    let implied = secondary && only.is_none() && filter_implied(s, ctx);
    let rest = if secondary && only.is_none() && !implied && ctx.snapshot().is_some() { filter_rest_plan(s) } else { None };
    let point = secondary && only.is_none() && ios_cols.is_none() && !ios && unique_point(s, ctx);
    Ok(Box::new(ScanNode {
        stat,
        sample,
        only,
        key,
        need,
        above,
        plan: shared
            .and_then(super::planref::scan)
            .unwrap_or_else(|| super::planref::PlanRef::Own(Box::new(s.clone()))),
        phase: Phase::Bound { ranges, begin },
        cur_range: 0,
        iter: None,
        rb: Default::default(),
        rb_max: RB_MIN as u32,
        held: false,
        one: None,
        run_blocks: Vec::new(),
        hstream: None,
        hstream_tried: false,
        any_order: false,
        skip,
        rev,
        kills,
        secondary,
        emitted: 0,
        keys: None,
        ios,
        ios_entries,
        tid_order,
        sorted: None,
        streamed: false,
        par: None,
        par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
        bound: ctx.scan_bound.get().filter(|b| b.0 == key).map(|b| b.1),
        in_order: None,
        prefilter: None,
        toast: None,
        filter_cols: None,
        lazy: None,
        kfilter: None,
        implied,
        rest,
        point,
        proj: None,
        erb: Default::default(),
        spare: None,
        probe: Probe::Not,
        plan_decided: None,
        fscan: None,
        fetch_calls: 0,
        dscan: None,
        fmask: None,
        plain: None,
        next_mode: NEXT_UNDECIDED,
        ios_slots: None,
        ios_est: None,
        #[cfg(debug_assertions)]
        kept_cols: None,
        erow: Vec::new(),
        epos: 0,
        owned: false,
        run: Default::default(),
        pending: None,
        blocks: Default::default(),
        prune_next: 0,
        est_prune: None,
        nblocks: None,
        fetcher: None,
        fetched: Default::default(),
        batch: first_batch(s) as u32,
        ios_cols,
        am: None,
        keyset: None,
        ios_vis: None,
        distinct: distinct_entries(s),
    }))
}

/// Whether index scan `s` reads one key of a unique index: `=` on every key column of a valid
/// btree index that a non-deferrable constraint (or none) keeps unique, plain integer columns
/// compared with values of their own types. At an MVCC snapshot such a key has at most one
/// visible row: the rows of its other entries are versions the snapshot doesn't see (`one_a_key`). An
/// UPDATE's or DELETE's rows (`with_key`) too: the newer version of the row found is followed
/// after the scan, by the row lock (`Locked::Newer` and the plan's recheck), as
/// ExecUpdate's EvalPlanQual is. Not under a row mark, nor where serializable reads take
/// predicate locks.
fn unique_point(s: &ScanPlan, ctx: &ExecCtx) -> bool {
    ctx.snapshot().is_some() && !predicate_locked(&s.table, ctx) && one_a_key(ctx) && unique_point_plan(s)
}

/// Whether the snapshot sees at most one row of a unique key. Not one a transaction keeps once it has put
/// a row under a unique key: it still sees the row another transaction has deleted since, or taken the key
/// from, beside its own new one. (Nor after its own DDL: the index may be newer than such a row.)
fn one_a_key(ctx: &ExecCtx) -> bool {
    let entered = |t: &crate::txn::Txn| t.unique_keys_taken() > 0 || t.changed_catalog().is_some();
    ctx.txn.try_borrow().is_ok_and(|t| !(t.isolation.txn_snapshot() && entered(&t)))
}

/// `unique_point`'s conditions on the plan alone.
fn unique_point_plan(s: &ScanPlan) -> bool {
    use crate::catalog::{ConstraintKind, IndexKey};
    use crate::types::DataType as T;
    let (Some((ix, b)), Access::Index { only: false, .. }) = (&s.index, &s.access) else {
        return false;
    };
    if ix.method != "btree"
        || !ix.unique
        || !ix.valid
        || ix.not_ready
        || ix.predicate.is_some()
        || b.eq.len() != ix.columns.len()
        || b.any.is_some()
        || b.skip.is_some()
        || b.lower.is_some()
        || b.upper.is_some()
        || !b.order.is_empty()
        || s.mark.is_some()
        || s.sys
        || s.reverse
        || s.limit.is_some()
        || s.current_of.is_some()
        || s.sample.is_some()
    {
        return false;
    }
    let keys = ix.columns.iter().zip(&b.eq).enumerate().all(|(i, (c, v))| {
        let IndexKey::Column(col) = c.key else { return false };
        let Some(ty) = s.table.columns.get(col).map(|c| &c.ty) else { return false };
        matches!(ty, T::Int2 | T::Int4 | T::Int8)
            && v.ty() == *ty
            && c.opclass == 0
            && c.collation.is_none()
            && b.coll(i).is_none()
            && b.pad(i).is_none()
    });
    // (A deferrable constraint's index may hold several of a key until the check is due.)
    keys && !s.table.constraints.iter().any(|c| {
        c.deferrable && matches!(c.kind, ConstraintKind::PrimaryKey { index } | ConstraintKind::Unique { index } if index == ix.oid)
    })
}

/// Whether every conjunct of scan `s`'s filter is one of its index conditions that its key
/// range applies exactly, so no row the range returns can fail it (create_indexscan_plan
/// drops such quals from the qpqual): `=` or a range bound on a plain integer key column
/// of a btree index, compared with a value of the column's own type, the bound built from
/// that very value. Read at the statement's snapshot, the entries are the rows' values
/// there; not under a row mark, whose newer versions are checked against the filter.
fn filter_implied(s: &ScanPlan, ctx: &ExecCtx) -> bool {
    ctx.snapshot().is_some() && filter_implied_plan(s)
}

/// `filter_implied`'s conditions on the plan alone.
fn filter_implied_plan(s: &ScanPlan) -> bool {
    implied_conjuncts(s).is_some_and(|c| c.iter().all(|i| *i))
}

/// The conjuncts of an index scan's filter its key range doesn't apply exactly (by
/// `implied_conjuncts`), when it applies some of them but not all (None otherwise): the
/// filter its rows are checked against at the statement's snapshot (`ScanNode::rest`). A
/// correlated SubPlan's scan (TPC-H q20's, `l_partkey = <outer> AND l_suppkey = <outer> AND
/// l_shipdate >= ..`) so has a filter of constants its kernel decides over the stored values.
fn filter_rest_plan(s: &ScanPlan) -> Option<Rc<Expr>> {
    let implied = implied_conjuncts(s)?;
    if implied.iter().all(|i| *i) || !implied.iter().any(|i| *i) {
        return None;
    }
    let mut rest: Vec<Expr> = conjuncts(s.filter.as_ref()?).into_iter().zip(implied).filter(|&(_, i)| !i).map(|(c, _)| c.clone()).collect();
    Some(Rc::new(if rest.len() == 1 { rest.pop().expect("a conjunct") } else { Expr::And(rest) }))
}

fn conjuncts(f: &Expr) -> Vec<&Expr> {
    match f {
        Expr::And(a) => a.iter().collect(),
        e => vec![e],
    }
}

/// For each conjunct of an index scan's filter, whether its key range applies it exactly
/// (`filter_implied`'s test); None: no such scan or filter.
fn implied_conjuncts(s: &ScanPlan) -> Option<Vec<bool>> {
    use crate::catalog::IndexKey;
    use crate::types::DataType as T;
    let (Some(f), Some((ix, b)), Access::Index { quals, .. }) = (&s.filter, &s.index, &s.access) else {
        return None;
    };
    if ix.method != "btree"
        || s.mark.is_some()
        || s.current_of.is_some()
        || s.sample.is_some()
        || b.any.is_some()
        || b.skip.is_some()
        || !b.order.is_empty()
    {
        return None;
    }
    let exact = |q: &crate::sql::plan::IndexQual| {
        let Expr::Call(def, args, _) = &q.expr else { return false };
        let ([Expr::Col(col, ty), v], Some(c)) = (args.as_slice(), ix.columns.get(q.col)) else { return false };
        if q.lossy
            || !matches!(ty, T::Int2 | T::Int4 | T::Int8)
            || v.ty() != *ty
            || !matches!(c.key, IndexKey::Column(i) if i == *col)
            || c.opclass != 0
            || c.collation.is_some()
            || b.coll(q.col).is_some()
            || b.pad(q.col).is_some()
        {
            return false;
        }
        let bound = |x: &Option<(Expr, bool)>, incl: bool| {
            q.col == b.eq.len() && x.as_ref().is_some_and(|(e, i)| *i == incl && e.same_as(v))
        };
        match def.name {
            "=" => b.eq.get(q.col).is_some_and(|e| e.same_as(v)),
            ">=" => bound(&b.lower, true),
            ">" => bound(&b.lower, false),
            "<=" => bound(&b.upper, true),
            "<" => bound(&b.upper, false),
            _ => false,
        }
    };
    Some(conjuncts(f).iter().map(|c| quals.iter().any(|q| q.orig.same_as(c) && exact(q))).collect())
}

/// (Checked builds: a scan that read, returned rows or not, began first, `Phase`; a path that
/// reached its rows some other way than its ranges' bounds would have counted and locked
/// nothing.)
#[cfg(debug_assertions)]
impl Drop for ScanNode {
    fn drop(&mut self) {
        let read = self.emitted > 0 || self.cur_range > 0 || self.iter.is_some();
        let unbegun = matches!(self.phase, Phase::Bound { .. }) || matches!(self.keys, Some(Keys::Pending(_)));
        if read && unbegun && !std::thread::panicking() {
            panic!("a scan of table {} read rows without beginning", self.plan.table.oid);
        }
    }
}

/// What a scan over its ranges starts with, at open and again at each rescan.
struct Bound {
    ranges: Vec<(Vec<u8>, Vec<u8>)>,
    kills: Option<super::sizing::Kills>,
    ios_entries: Option<IosEntries>,
    skip: Option<Box<Skip>>,
    stat: StatTarget,
    begin: Begin,
}

/// A range scan's ranges, and whether it has begun. PostgreSQL begins a scan at its first
/// fetch (SeqNext -> table_beginscan -> heap_beginscan: pgstat_count_heap_scan,
/// PredicateLockRelation; _bt_first: pgstat_count_index_scan and the pages it locks), not
/// when its node is made, and a rescan at its next fetch. Roll opens every node with the
/// tree, so a scan never fetched (a hash join's outer side over an empty inner side, a
/// nested loop's inner side under an empty outer side, the side a merge join leaves unread)
/// begins only when one of its ranges is first read: their bounds are reachable only with
/// `Begun`, which `ScanNode::begin` alone makes. (How many there are, `ScanNode::range_count`,
/// doesn't begin it.)
enum Phase {
    Bound { ranges: Vec<(Vec<u8>, Vec<u8>)>, begin: Begin },
    Begun(Vec<(Vec<u8>, Vec<u8>)>),
}

/// What beginning a range scan does besides its ranges (`begin_scan`): `only`, WHERE CURRENT
/// OF's one key (neither counted nor locked); `prune`, a clustered table's pages pruned as a
/// sequential scan's are; `ios`, an index-only btree scan under EXPLAIN ANALYZE's entries over
/// its whole ranges (`ScanNode::ios_entries`, `sizing::index_scanned`, which marks them).
#[derive(Clone, Copy)]
struct Begin {
    only: bool,
    prune: bool,
    ios: bool,
    /// Its keys not evaluated yet (`deferred_keys`): bound as it begins, `ScanNode::bind_keys`.
    bind: bool,
}

/// Proof that a scan has begun (`ScanNode::begin`): its ranges' bounds are read with it only.
#[derive(Clone, Copy)]
struct Begun(());

/// A range's bounds for a size decision only (`ScanNode::reads_little`): it measures, it reads
/// no row, so a scan asks it without beginning (`Phase`): one that then declines its workers
/// and is never read (a hash join's outer side over an empty table) isn't begun by asking.
#[derive(Clone, Copy)]
struct RangeSize<'a> {
    start: &'a [u8],
    end: &'a [u8],
}

impl RangeSize<'_> {
    /// Whether it holds the whole of the rows under key prefix `t`.
    fn covers(&self, t: &[u8]) -> bool {
        self.start <= t && (self.end.is_empty() || self.end >= prefix_end(t).as_slice())
    }

    /// Whether the store holds at least `bytes` in it (`Store::range_at_least`).
    fn at_least(&self, bytes: u64, ctx: &ExecCtx) -> bool {
        ctx.sess.db.store.range_at_least(self.start, self.end, bytes)
    }
}

/// The ranges of a scan that has begun (a field's borrow, so the node's other fields stay free).
fn ranges_of(phase: &Phase, _: Begun) -> &[(Vec<u8>, Vec<u8>)] {
    match phase {
        Phase::Begun(r) => r,
        Phase::Bound { ranges, .. } => {
            debug_assert!(false, "a scan's ranges read before it began");
            ranges
        }
    }
}

/// Begins a range scan of `s` over `ranges` (`Phase`): the scan counted in the statistics
/// (pgstat_count_heap_scan / pgstat_count_index_scan; a sample scan isn't counted as a scan,
/// its rows are), its modelled blocks' reads, a clustered table's pages pruned, its SSI
/// locks: a sequential scan predicate-locks the whole relation as it starts, and meets every
/// tuple concurrent transactions wrote there; an index scan locks the index pages it reads
/// (the relation, for an index without pages modelled) and meets the entries concurrent
/// transactions added in its ranges; the tuples it fetches are locked as it fetches them
/// (`ssi_fetched`; a TID scan's too).
fn begin_scan(s: &ScanPlan, ranges: &[(Vec<u8>, Vec<u8>)], begin: Begin, ctx: &ExecCtx) -> Result<()> {
    if begin.prune {
        super::sizing::scanned_pages(s.table.oid, 0, None, ctx);
    }
    if !begin.only && super::pgstat::scan_counts(ctx) {
        match &s.index {
            Some((ix, _)) => {
                // (A btree scan whose conditions can't hold, a NULL key among them, ends
                // before it is counted: _bt_first's qual_ok. A hash scan counts first.)
                if !(ranges.is_empty() && ix.method == "btree") {
                    super::pgstat::count_index_scan(ctx, ix.oid);
                }
            }
            None => {
                if s.sample.is_none() {
                    super::pgstat::count_seqscan(ctx, s.table.oid);
                    let n = super::sizing::modelled_blocks(s.table.oid, ctx).unwrap_or(0) as i64;
                    super::pgstat::count_blocks(ctx, s.table.oid, n);
                    super::pgstat::io_scan(ctx, s.table.oid, n);
                }
            }
        }
    }
    if !begin.only
        && !matches!(s.access, Access::Tid { .. } | Access::TidRange(_))
        && predicate_locked(&s.table, ctx)
    {
        let me = ctx.txn.borrow().id;
        let ssi = &ctx.sess.db.ssi;
        match &s.index {
            None => {
                ctx.txn.borrow_mut().predicate_lock(s.table.oid, None);
                ssi.read_relation(me, s.table.oid)?;
            }
            Some((ix, _)) if ix.id != 0 => {
                let prefix = index_prefix(s.table.oid, ix.id);
                // (The pages need the models: a kept table's planned from its record's sizes.)
                super::sizing::heap_blocks(&s.table, ctx)?;
                let pages = match ix.method.as_str() {
                    "btree" => super::sizing::btree_leaf_pages(s.table.oid, ix.oid, &prefix, ranges, &ctx.sess.db),
                    "hash" => hash_scan_buckets(s, ix, ctx)?,
                    _ => None,
                };
                match pages {
                    Some(ps) if !ps.is_empty() => {
                        for p in ps {
                            ctx.txn.borrow_mut().predicate_lock_page(ix.oid, p);
                        }
                    }
                    _ => ctx.txn.borrow_mut().predicate_lock(ix.oid, None),
                }
                let quals = match &s.access {
                    Access::Index { quals, .. } => &quals[..],
                    _ => &[],
                };
                ssi_index_read(me, ix, quals, ranges, ctx)?;
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// A scan of `s` starting over `ranges` (`only`: WHERE CURRENT OF's one key; `rev`: read
/// backward): its ranges in the order it reads them, its LP_DEAD marks (or EXPLAIN
/// ANALYZE's entries), its skip scan, what its rows count towards, and what beginning it
/// does (`begin_scan`, run at its first range read).
fn bind_scan(
    s: &ScanPlan,
    mut ranges: Vec<(Vec<u8>, Vec<u8>)>,
    only: bool,
    rev: bool,
    last_kills: Option<super::sizing::Kills>,
    ctx: &ExecCtx,
) -> Result<Bound> {
    if rev {
        ranges.reverse();
    }
    // A btree index scan marks the dead entries it passes (kill_prior_tuple): as it passes
    // them, or (an index-only scan under EXPLAIN ANALYZE, which counts the heap fetches of
    // the entries it passes) the whole of its ranges as it begins (`Begin::ios`).
    let ios = matches!(s.access, Access::Index { only: true, .. }) && ctx.instrumented();
    let ios_entries = None;
    let mut ios_begin = false;
    let mut kills = None;
    if let (Some((ix, _)), false) = (&s.index, only)
        && ix.method == "btree"
        && matches!(s.access, Access::Index { .. } | Access::Unplanned)
    {
        let prefix = index_prefix(s.table.oid, ix.id);
        if ios {
            ios_begin = true;
        } else {
            kills = super::sizing::Kills::again(last_kills, s.table.oid, ix.oid, &prefix, &ranges, rev, ctx);
        }
    }
    // (An index-only scan under EXPLAIN ANALYZE counts what its whole ranges hold.)
    let skip = match (&s.index, only) {
        (Some((ix, b)), false) if ix.method == "btree" && !ios && s.sample.is_none() => b.skip.as_ref().map(|sk| {
            Box::new(Skip { scan: (**sk).clone(), main: (Vec::new(), Vec::new()), pre: None, targets: Default::default(), misses: 0, plain: false })
        }),
        _ => None,
    };
    // (What the scan's rows count towards in the statistics; the scan itself is counted, and
    // its SSI locks taken, as it begins: `begin_scan`, at its first range read.)
    let stat = if only || !super::pgstat::scan_counts(ctx) {
        StatTarget::Off
    } else {
        match &s.index {
            Some((ix, _)) => StatTarget::Index(ix.oid),
            None => StatTarget::Seq(s.table.oid),
        }
    };
    Ok(Bound { ranges, kills, ios_entries, skip, stat, begin: Begin { only, prune: false, ios: ios_begin, bind: false } })
}

/// An index or bitmap heap scan fetched row `key` (stored as `bytes`): PredicateLockTID on
/// its tuple (not one this transaction wrote), and the conflicts out to the concurrent
/// transactions that changed it.
#[inline(always)]
pub fn ssi_fetched(t: &Table, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<()> {
    let mine = ctx.txn.borrow().written_by(key).is_some();
    let me = ctx.txn.borrow().id;
    if !mine {
        match stored_tid(bytes) {
            Some(tid) => ctx.txn.borrow_mut().predicate_lock(t.oid, Some(tid)),
            // (No tuple ids: the version read, when it is the latest one; an older one
            // no writer can replace any more.)
            None => {
                let txn = ctx.txn.borrow();
                if let Some((ts, _)) = txn.get_latest(key)?
                    && ts <= txn.snapshot_ts()
                {
                    ctx.sess.db.ssi.lock_row_version(me, t.oid, key, ts);
                }
            }
        }
    }
    ctx.sess.db.ssi.read_row(me, t.oid, key)
}

/// `ssi_fetched` for a row an extension access method's scan fetched (`next_stored`). Out of
/// line, and `ssi_fetched` inlined: `emit`, whose one call kept it inlined, stays as it was
/// (with the AM's rows locked in `emit`, LLVM outlined it there: point selects +1.3%).
#[inline(never)]
fn ssi_fetched_am(t: &Table, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<()> {
    ssi_fetched(t, key, bytes, ctx)
}

/// SSI for a bitmap index scan (btgetbitmap, hashgetbitmap, gingetbitmap, gistgetbitmap): SIRead
/// locks on the index pages it reads (the whole index where those aren't modelled), and the
/// conflicts out to concurrent transactions' entries there.
fn ssi_bitmap_index(
    t: &Table,
    ix: &Index,
    b: &IndexBounds,
    quals: &[crate::sql::plan::IndexQual],
    ranges: &[(Vec<u8>, Vec<u8>)],
    ctx: &ExecCtx,
) -> Result<()> {
    let table = Arc::new(t.clone());
    let prefix = index_prefix(t.oid, ix.id);
    super::sizing::heap_blocks(t, ctx)?;
    let mut size = 0;
    let pages = match ix.method.as_str() {
        "btree" => super::sizing::btree_leaf_pages(t.oid, ix.oid, &prefix, ranges, &ctx.sess.db),
        "hash" => hash_buckets(&table, ix, b, ctx)?,
        "gin" => {
            let indexes = crate::sql::binder::bound_indexes(&table, ctx)?;
            let mut vals = Vec::new();
            for q in quals {
                if let crate::sql::expr::Expr::Call(_, args, _) = &q.expr
                    && args.len() == 2
                {
                    vals.push(eval(&args[1], &[], ctx)?);
                }
            }
            match indexes.iter().find(|bx| bx.index.oid == ix.oid) {
                Some(bix) if !vals.is_empty() => {
                    super::sizing::gin_ssi_pages(&table, bix, &indexes, &vals, false, ctx)?.map(|(ps, n)| {
                        size = n;
                        ps
                    })
                }
                _ => None,
            }
        }
        "gist" if !reads_entries(ix) => match point_query(ix, quals, &[], ctx)? {
            // (Compared with a NULL: gistgetbitmap reads no page, !qual_ok.)
            Some(q) if q.none => return Ok(()),
            Some(q) => super::sizing::gist_model_of(&table, ix.oid, ctx)?.and_then(|view| {
                let (g, _) = view.model.as_ref().as_ref()?;
                let mut search = crate::catalog::gistsim::Search::new(0);
                // (Which pages it reads doesn't hang on what a leaf's operator says.)
                while search.next(g, &mut |k, leaf| q.test(k, leaf, &mut |_, _| true)).is_some() {}
                ctx.sess.db.ssi.read_area(ctx.txn.borrow().id, ix.oid, q.area());
                Some(search.read)
            }),
            None => None,
        },
        _ => None,
    };
    let me = ctx.txn.borrow().id;
    match &pages {
        Some(ps) if !ps.is_empty() => {
            for p in ps {
                ctx.txn.borrow_mut().predicate_lock_page(ix.oid, *p);
            }
        }
        _ => ctx.txn.borrow_mut().predicate_lock(ix.oid, None),
    }
    if ix.method == "gin"
        && let Some(ps) = &pages
    {
        ctx.sess.db.ssi.read_pages(me, ix.oid, ps, size)?;
    }
    ssi_index_read(me, ix, quals, ranges, ctx)
}

/// The conflicts out of an index scan `me` begins to the concurrent transactions whose new
/// entries it meets: those in its ranges, or, for an index read by its rows (`reads_entries`),
/// the rows its conditions hold for (all of them without conditions, or with one that can't be
/// told here). Its SIRead lock was taken before: one added later meets that.
fn ssi_index_read(me: u64, ix: &Index, quals: &[crate::sql::plan::IndexQual], ranges: &[(Vec<u8>, Vec<u8>)], ctx: &ExecCtx) -> Result<()> {
    let ssi = &ctx.sess.db.ssi;
    if reads_entries(ix) {
        return ssi.read_entries(me, ix.oid, ranges);
    }
    let mut met: Vec<u64> = Vec::new();
    for (writer, row) in ssi.rows_added(me, ix.oid) {
        if met.last() != Some(&writer) && row.is_none_or(|row| quals.iter().all(|q| eval_bool(&q.orig, &row, ctx).unwrap_or(true))) {
            met.push(writer);
        }
    }
    if met.is_empty() { Ok(()) } else { ssi.met(me, met) }
}

/// `ssi_index_read` of a scan by distance (a GiST or SP-GiST KNN scan, an extension's index),
/// which SIRead-locked the whole index `ix`: it may meet any row added there.
fn ssi_whole_index_read(me: u64, ix: u32, ranges: &[(Vec<u8>, Vec<u8>)], ctx: &ExecCtx) -> Result<()> {
    let ssi = &ctx.sess.db.ssi;
    ssi.read_entries(me, ix, ranges)?;
    let writers: Vec<u64> = ssi.rows_added(me, ix).into_iter().map(|(w, _)| w).collect();
    if writers.is_empty() { Ok(()) } else { ssi.met(me, writers) }
}

/// The buckets a hash index scan reads (_hash_first locks each one's primary page): one
/// per value its `=` (or `= ANY`) condition looks up. None: not modelled.
fn hash_scan_buckets(s: &ScanPlan, ix: &Index, ctx: &ExecCtx) -> Result<Option<Vec<u32>>> {
    let Some((_, b)) = &s.index else { return Ok(None) };
    hash_buckets(&s.table, ix, b, ctx)
}

fn hash_buckets(
    table: &Arc<Table>,
    ix: &Index,
    b: &IndexBounds,
    ctx: &ExecCtx,
) -> Result<Option<Vec<u32>>> {
    let mut vals = Vec::new();
    match (&b.eq[..], &b.any) {
        ([e], None) => vals.push(eval(e, &[], ctx)?),
        ([], Some(a)) => {
            if let Value::Array(arr) = eval(a, &[], ctx)? {
                vals.extend(arr.items.iter().cloned());
            }
        }
        _ => return Ok(None),
    }
    let indexes = crate::sql::binder::bound_indexes(table, ctx)?;
    let Some(bix) = indexes.iter().find(|b| b.index.oid == ix.oid) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for v in vals.iter().filter(|v| !v.is_null()) {
        match super::sizing::hash_bucket(table, bix, &indexes, v, ctx)? {
            Some(p) if !out.contains(&p) => out.push(p),
            Some(_) => {}
            None => return Ok(None),
        }
    }
    Ok(Some(out))
}

/// Whether reads of `t` take SIRead locks: a serializable transaction's, of a relation
/// using shared buffers (PredicateLockingNeededForRelation: not a temporary table).
pub(super) fn predicate_locked(t: &Table, ctx: &ExecCtx) -> bool {
    !t.temporary && ctx.txn.borrow().takes_predicate_locks()
}

thread_local! {
    /// `column_end`'s reads of every row (no index served), on this thread.
    static ENDS_BY_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Testing: how many times `column_end` read every row on this thread, no index serving.
#[doc(hidden)]
pub fn column_ends_by_rows_for_test() -> usize {
    ENDS_BY_ROWS.with(|n| n.get())
}

/// get_actual_variable_range for one end of column `col`: its least (`min`) or greatest
/// non-NULL value among the rows the snapshot sees (None: none), read from the end of a
/// btree index on it when one serves, as PostgreSQL reads only the end it was asked for.
pub fn column_end(t: &Table, col: usize, min: bool, count: bool, ctx: &ExecCtx) -> Result<Option<Value>> {
    if let Some(r) = column_end_by_index(t, col, min, count, ctx)? {
        return Ok(r);
    }
    ENDS_BY_ROWS.with(|n| n.set(n.get() + 1));
    let mut rows = Batches::table(t);
    let mut out: Option<Value> = None;
    while let Some(batch) = rows.read(ctx)? {
        for (_, v) in batch {
            ctx.check()?;
            let row = decode_table_row(t, &v)?;
            let Some(x) = row.get(col).filter(|x| !x.is_null()) else {
                continue;
            };
            let o = crate::exec::agg::cmp_rows(std::slice::from_ref(x), std::slice::from_ref(out.as_ref().unwrap_or(x)));
            if out.is_none() || (if min { o.is_lt() } else { o.is_gt() }) {
                out = Some(x.clone());
            }
        }
    }
    Ok(out)
}

/// `column_end` from the end of a btree index on the column, as get_actual_variable_range
/// reads it, instead of every row: its entries are stored in the order of the values'
/// encoding, which for these types is the order `cmp_total` gives; a bpchar's is bpcharcmp's,
/// PostgreSQL's, its key without trailing spaces (index key format 4: the indexes keyed
/// before it, `Catalog::bpchar_legacy_keys`, are INVALID until rebuilt, and no INVALID index
/// is read here). None (outer) when no index serves.
/// `count`: pg_stat counts the probe (not for a planner re-deriving a plan's estimates).
fn column_end_by_index(t: &Table, col: usize, min: bool, count: bool, ctx: &ExecCtx) -> Result<Option<Option<Value>>> {
    let Some(c) = t.columns.get(col) else {
        return Ok(None);
    };
    if !end_type(&c.ty) {
        return Ok(None);
    }
    let cat = ctx.catalog();
    let Some(ix) = cat
        .table_indexes(t)
        .iter()
        .chain(t.pkey_index.and_then(|p| cat.index(p)))
        .find(|ix| {
            ix.valid
                && ix.method == "btree"
                && ix.predicate.is_none()
                && reads_entries(ix)
                && ix.columns.first().is_some_and(|c| {
                    matches!(c.key, crate::catalog::IndexKey::Column(k) if k == col)
                        && !matches!(c.opclass, 4217..=4219)
                })
        })
        .cloned()
    else {
        return Ok(None);
    };
    end_of_index(t, &ix, EndOf::Column(col), min, count, ctx)
}

/// A type whose end an index's first entries give (`column_end_by_index`, `index_end`): its keys
/// are in its order (not an oidvector's: PostgreSQL puts a shorter one first).
fn end_type(ty: &crate::types::DataType) -> bool {
    use crate::types::DataType::{Bpchar, Int2Vector, OidVector};
    matches!(ty, Bpchar(_)) || (ty.equal_keys() && !matches!(ty, OidVector | Int2Vector))
}

/// The end of an index expression (`VarRef::expr`): the first key column of index `ix`, read
/// from the key of the entry at the end asked for, as get_actual_variable_range reads an index
/// whose first key is the expression. None: not such an index, no entry, or a key that doesn't
/// decode (a collation's sort key).
pub fn index_end(t: &Table, ix: u32, ty: &crate::types::DataType, min: bool, count: bool, ctx: &ExecCtx) -> Result<Option<Value>> {
    if !end_type(ty) {
        return Ok(None);
    }
    let cat = ctx.catalog();
    let Some(ix) = cat
        .table_indexes(t)
        .iter()
        .find(|i| {
            i.oid == ix
                && i.valid
                && i.method == "btree"
                && i.predicate.is_none()
                && reads_entries(i)
                && i.columns.first().is_some_and(|c| matches!(c.key, crate::catalog::IndexKey::Expr(_)) && !matches!(c.opclass, 4217..=4219))
        })
        .cloned()
    else {
        return Ok(None);
    };
    let desc = ix.columns[0].desc;
    Ok(end_of_index(t, &ix, EndOf::Entry(ty.clone(), desc), min, count, ctx)?.flatten())
}

/// What a planner's end read takes from the entry it stops at (`end_of_index`).
enum EndOf {
    /// A column of the table: from the row the entry points at.
    Column(usize),
    /// The index's first key column (an expression's value, its type and order): from the
    /// entry's key.
    Entry(crate::types::DataType, bool),
}

/// get_actual_variable_range's read of index `ix`'s end (`min`: its least) for `of`, counted in
/// pg_stat where `count`. None: answered by every row instead (`column_end`).
fn end_of_index(t: &Table, ix: &crate::catalog::Index, of: EndOf, min: bool, count: bool, ctx: &ExecCtx) -> Result<Option<Option<Value>>> {
    let first = &ix.columns[0];
    // A NULL's first byte in the entry key (`encode_index_value`); no other value's is.
    let null_byte = if first.nulls_first { 0x00 } else { 0xFF };
    let prefix = index_prefix(t.oid, ix.id);
    let end = prefix_end(&prefix);
    let snap = ctx.snapshot();
    // The column's value in the row an entry points at (None: no row, or a NULL).
    // (An expression's: its entry key's first column, past the table and index ids.)
    let value = |k: &[u8], dkey: &[u8]| -> Result<Option<Value>> {
        let col = match &of {
            EndOf::Column(col) => *col,
            EndOf::Entry(ty, desc) => {
                let mut pos = 8;
                return Ok(crate::storage::keys::decode_index_value(k, &mut pos, ty, *desc).filter(|v| !v.is_null()));
            }
        };
        let txn = ctx.txn.borrow();
        let row = match snap.as_deref() {
            Some(s) => txn.get_snap(dkey, s)?,
            None => txn.get(dkey)?,
        };
        drop(txn);
        let Some(row) = row else { return Ok(None) };
        Ok(decode_table_row(t, &row)?.into_iter().nth(col).filter(|v| !v.is_null()))
    };
    // The first entry in the direction of the end asked for that isn't a NULL's (18.6's
    // probe has an IS NOT NULL key: NULLs' entries aren't read). [from, to): every entry
    // that isn't a NULL's (they sort before or after every other).
    let rev = min == first.desc;
    let (from, to) = if null_byte == 0x00 {
        ([&prefix[..], &[0x01]].concat(), end.clone())
    } else {
        (prefix.clone(), [&prefix[..], &[0xFF]].concat())
    };
    // (get_actual_variable_range's index scan as pg_stat counts it. Where the table is
    // modelled, the walk 18.6's makes (`sizing::end_probe`): the index tuples it reads past
    // dead ones not marked LP_DEAD, a heap fetch for the one it stops at where that page
    // isn't all-visible, and its giving up after 100 heap pages of dead ones, the planner
    // then keeping the histogram's end. Past the model: a scan, its entry, and a fetch where
    // the row's page isn't all-visible. With no entry but NULLs' the scan alone: `_bt_first`
    // counts it as it begins.)
    let probe = crate::exec::sizing::end_probe(
        t,
        ix.oid,
        (null_byte == 0x00).then_some(&[0x01u8][..]),
        (null_byte != 0x00).then_some(&[0xFFu8][..]),
        rev,
        count,
        ctx,
    );
    if let Some(p) = &probe
        && count
    {
        // (The descent's blocks are read even when no tuple comes back: `_bt_first`.)
        crate::exec::pgstat::count_index_scan(ctx, ix.oid);
        crate::exec::pgstat::count_blocks(ctx, ix.oid, 1);
        if p.read > 0 {
            crate::exec::pgstat::count_returned(ctx, ix.oid, p.read as i64);
        }
        if p.fetched {
            crate::exec::pgstat::count_fetched(ctx, ix.oid, 1);
        }
    }
    if probe.as_ref().is_some_and(|p| p.gave_up) {
        return Ok(Some(None));
    }
    let counted = |dkey: &[u8]| {
        if probe.is_some() || !count {
            return;
        }
        crate::exec::pgstat::count_index_scan(ctx, ix.oid);
        crate::exec::pgstat::count_returned(ctx, ix.oid, 1);
        crate::exec::pgstat::count_blocks(ctx, ix.oid, 1);
        let all_visible = match crate::exec::sizing::row_locations(t, &[dkey.to_vec()], ctx) {
            Some(l) => l.into_iter().next().flatten().is_some_and(|(_, v)| v),
            None => crate::exec::sizing::estimated_entry_visible(t.oid, dkey, ctx),
        };
        if !all_visible {
            crate::exec::pgstat::count_fetched(ctx, ix.oid, 1);
        }
    };
    let none = || {
        if probe.is_none() && count {
            crate::exec::pgstat::count_index_scan(ctx, ix.oid);
        }
    };
    // (From a kept hot range: that one entry; a scan of the range would copy every entry of it.)
    {
        let found = match snap.as_deref() {
            Some(s) => ctx.txn.borrow().end_snap(&from, &to, s, rev),
            None => ctx.txn.borrow().end_now(&from, &to, rev),
        };
        match found {
            Some(Some((k, dkey))) => {
                counted(&dkey);
                return Ok(value(&k, &dkey)?.map(Some));
            }
            Some(None) => {
                none();
                return Ok(Some(None));
            }
            None => {}
        }
    }
    let dkey = {
        let txn = ctx.txn.borrow();
        let entries: Box<dyn Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>>> = match (rev, snap.as_deref()) {
            (true, s) => Box::new(txn.scan_rev(&prefix, &end, s)),
            (false, Some(s)) => Box::new(txn.scan_snap(&prefix, &end, s)),
            (false, None) => Box::new(txn.scan(&prefix, &end)),
        };
        let mut found = None;
        for e in entries {
            let (k, dkey) = e?;
            if k.get(prefix.len()) != Some(&null_byte) {
                found = Some((k, dkey));
                break;
            }
        }
        found
    };
    match dkey {
        Some((k, dkey)) => {
            counted(&dkey);
            // (None: not the entry's row as expected, every row is read instead.)
            Ok(value(&k, &dkey)?.map(Some))
        }
        None => {
            none();
            Ok(Some(None))
        }
    }
}

/// Rows of an index scan in the order of the made operator classes of its columns.
struct Reordered {
    inner: Option<BoxNode>,
    lossy_ios: bool,
    keys: Vec<crate::sql::plan::SortKey>,
    reverse: bool,
    limit: Option<usize>,
    rows: std::vec::IntoIter<Row>,
    emitted: usize,
}

impl Node for Reordered {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(mut n) = self.inner.take() {
            let mut all = Vec::new();
            while let Some(r) = n.next(ctx)? {
                all.push(r);
            }
            let mut sorted = super::nodes::sort_rows(all, &self.keys, ctx)?;
            if self.reverse {
                sorted.reverse();
            }
            self.rows = sorted.into_iter();
        }
        if self.limit.is_some_and(|l| self.emitted >= l) {
            return Ok(None);
        }
        self.emitted += 1;
        let r = self.rows.next();
        if self.lossy_ios && r.is_some() {
            return Err(crate::error::Error::new(
                crate::error::code::FEATURE_NOT_SUPPORTED,
                "lossy distance functions are not supported in index-only scans",
            ));
        }
        Ok(r)
    }
}

/// An index-only scan's index entries in its ranges (`sizing::index_scanned`), in index
/// order: (heap TID, whether its page isn't all-visible). As rows come out, the entries up
/// to each row's are passed: those of dead rows before it as well.
struct IosEntries {
    entries: Vec<(crate::catalog::heapsim::Tid, bool)>,
    at: std::collections::HashMap<crate::catalog::heapsim::Tid, usize>,
    /// The next entry not passed, and the rows the scan returned (`upto_row`). (u32s: a
    /// modelled index's entries, far below 4G; `ScanNode` holds this inline, at its size
    /// before `rows`.)
    next: u32,
    rows: u32,
}

impl IosEntries {
    fn new(entries: Vec<(crate::catalog::heapsim::Tid, bool)>) -> IosEntries {
        let mut at = std::collections::HashMap::with_capacity(entries.len());
        for (i, (t, _)) in entries.iter().enumerate() {
            at.entry(*t).or_insert(i);
        }
        debug_assert!(u32::try_from(entries.len()).is_ok(), "a modelled index's entries");
        IosEntries { entries, at, next: 0, rows: 0 }
    }

    /// The heap fetches up to and including the entry of the row at data key `key` (None:
    /// the row has no entry here).
    fn upto_row(&mut self, t: &Table, key: &[u8], ctx: &ExecCtx) -> Option<u64> {
        self.rows += 1;
        let root = super::sizing::row_roots(t, &[key.to_vec()], ctx)?.into_iter().next()??;
        let i = *self.at.get(&root)?;
        if i < self.next as usize {
            return Some(0);
        }
        let n = self.entries[self.next as usize..=i].iter().filter(|(_, f)| *f).count() as u64;
        self.next = (i + 1) as u32;
        Some(n)
    }

    /// Its entries past the rows it returned: those of versions the snapshot doesn't see,
    /// which PostgreSQL's index scan returns too (idx_tup_read) before kill_prior_tuple marks
    /// them (`index_scanned` marks them as it lists them: a scan after this one reads none).
    fn read_past_rows(&self) -> u64 {
        ((self.next as usize).min(self.entries.len()) as u64).saturating_sub(self.rows as u64)
    }

    /// The heap fetches of the entries not passed yet.
    fn rest(&mut self) -> u64 {
        let n = self.entries[(self.next as usize).min(self.entries.len())..].iter().filter(|(_, f)| *f).count();
        self.next = self.entries.len() as u32;
        n as u64
    }
}

/// Rows of a backward index scan.
struct Backward {
    inner: Option<BoxNode>,
    rows: Vec<Row>,
    limit: Option<usize>,
    emitted: usize,
    /// EXPLAIN ANALYZE: the scan's key, and its heap fetches before reading (and how many
    /// reading every row took, over how many rows): counted for the rows returned only.
    key: usize,
    fetches: Option<(u64, u64, usize)>,
}

impl Node for Backward {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(mut n) = self.inner.take() {
            let before = ctx.instr.borrow().as_ref().and_then(|i| i.get(self.key)).map_or(0, |s| s.fetches);
            while let Some(r) = n.next(ctx)? {
                self.rows.push(r);
            }
            if ctx.instrumented() {
                let after = ctx.instr.borrow().as_ref().and_then(|i| i.get(self.key)).map_or(0, |s| s.fetches);
                self.fetches = Some((before, after - before, self.rows.len()));
                ctx.count(self.key, |s| s.fetches = before);
            }
        }
        if self.limit.is_some_and(|l| self.emitted >= l) {
            return Ok(None);
        }
        let r = self.rows.pop();
        if r.is_some() {
            self.emitted += 1;
            // (A backward scan reads its rows last first: the fetches are those rows'.)
            if let Some((before, all, n)) = self.fetches
                && n > 0
            {
                let k = self.emitted as u64;
                ctx.count(self.key, |s| {
                    s.fetches = before + (all * k).div_ceil(n as u64).min(all)
                });
            }
        }
        Ok(r)
    }
}

/// What ExecInitBitmapIndexScan takes as the plan starts, fetched or not: an index whose
/// access method takes no page locks (SP-GiST, BRIN: ampredlocks false) is SIRead-locked
/// whole by index_beginscan_bitmap, and SP-GiST counts its scan in spgrescan, which the init
/// calls when the scan has no run-time keys. The rest is at the first read (`BitmapRun`).
fn bitmap_at_init(t: &Arc<Table>, q: &BitmapQual, ctx: &ExecCtx) -> Result<()> {
    match q {
        BitmapQual::Index { index, quals, bounds, .. } => {
            if index.id != 0 && locked_at_init(index) && predicate_locked(t, ctx) {
                // (Its keys evaluated at the first fetch: one that fails to here locks the whole
                // index, as the relation lock does, its error raised as the scan begins.)
                // (A key that runs something isn't evaluated now: the whole index, `key_runs`.)
                let whole = || {
                    let p = index_prefix(t.oid, index.id);
                    vec![(p.clone(), prefix_end(&p))]
                };
                let ranges = if bounds_run(bounds) { whole() } else { ranges(t, index, bounds, ctx).unwrap_or_else(|_| whole()) };
                ssi_bitmap_index(t, index, bounds, quals, &ranges, ctx)?;
            }
            if counted_at_init(index, quals) && super::pgstat::scan_counts(ctx) {
                super::pgstat::count_index_scan(ctx, index.oid);
            }
        }
        BitmapQual::And(list) | BitmapQual::Or(list) => {
            for x in list {
                bitmap_at_init(t, x, ctx)?;
            }
        }
    }
    Ok(())
}

/// A bitmap index scan SIRead-locked as its plan starts (`bitmap_at_init`), not as it reads.
fn locked_at_init(ix: &Index) -> bool {
    matches!(ix.method.as_str(), "spgist" | "brin")
}

/// A bitmap index scan counted as its plan starts (`bitmap_at_init`): SP-GiST's, its keys
/// all constants (ExecIndexBuildScanKeys: no run-time or array keys to evaluate first).
fn counted_at_init(ix: &Index, quals: &[crate::sql::plan::IndexQual]) -> bool {
    ix.method == "spgist"
        && quals.iter().all(|q| {
            matches!(&q.expr, Expr::Call(_, a, _) if a.len() == 2 && a[1].is_const() && !matches!(a[1], Expr::Const(Value::Array(_), _)))
        })
}

/// How many index entries `bitmap_keys` reads at once, with the rows to check them on.
const ENTRIES_AT_ONCE: usize = 8192;

/// The rows with data keys `keys` as snapshot `sn` sees them, read together to check an index's conditions on (`bitmap_keys`): of
/// column blocks the columns read alone where they may be; `whole`: with their out-of-line values.
fn rows_to_check(keys: &[Vec<u8>], sn: &crate::txn::Snap, cols: Option<&[bool]>, need: Option<&[bool]>, whole: bool, ctx: &ExecCtx) -> Result<Vec<Option<bytes::Bytes>>> {
    match recheck_cols(cols, need, whole, keys) {
        Some(m) => {
            RECHECK_COLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ctx.txn.borrow().get_sorted_snap_cols(keys, sn, &m)
        }
        None => get_sorted(&ctx.txn.borrow(), keys, sn, whole),
    }
}

/// How many leading columns of `cols` (an index's, `entry_columns`) two entries must share for all
/// those between them to pass `quals` when they both do: each condition a built-in `<`, `<=`, `=`,
/// `>=` or `>` of one of them with a value of a type in the same order (not a timestamp with a
/// timestamptz: a clock put back makes theirs another one), which holds for the values between two
/// it holds for. None when one isn't.
fn between_pass(cols: &[(usize, crate::types::DataType, bool)], quals: &[crate::sql::plan::IndexQual]) -> Option<usize> {
    use crate::types::DataType as T;
    // (The types that compare as one kind of number, or as moments of one kind.)
    let kind = |t: &T| match t {
        T::Int2 | T::Int4 | T::Int8 | T::Numeric(_) => 1,
        T::Date | T::Timestamp(_) => 2,
        T::Timestamptz(_) => 3,
        T::Oid => 4,
        T::Uuid => 5,
        // (Under one order, by bytes: `entry_columns` takes no other's keys, `cmp_op` knows no other's operator.)
        T::Text | T::Varchar(_) => 6,
        _ => 0,
    };
    let mut lead = 0;
    for q in quals {
        let Expr::Call(def, args, T::Bool) = &q.orig else { return None };
        let test = crate::sql::func::ops::cmp_op(def.imp)?;
        let [a, b] = &args[..] else { return None };
        let (col, with) = match (a, b) {
            (Expr::Col(i, _), x) | (x, Expr::Col(i, _)) => (*i, x),
            _ => return None,
        };
        let mut fixed = true;
        with.walk(&mut |e| fixed &= !matches!(e, Expr::Col(..)));
        if !fixed {
            return None;
        }
        // (Not `<>`.)
        if kind(&a.ty()) == 0 || kind(&a.ty()) != kind(&b.ty()) || !test(std::cmp::Ordering::Equal) && test(std::cmp::Ordering::Less) && test(std::cmp::Ordering::Greater) {
            return None;
        }
        lead = lead.max(cols.iter().position(|c| c.0 == col)?);
    }
    Some(lead)
}

/// Whether every entry of `batch` passes: its first and last do (`passes`) and share the `lead`
/// leading columns, so those between them do (`between_pass`).
fn all_between(
    batch: &crate::storage::batch::RowBatch,
    lead: usize,
    cols: &[(usize, crate::types::DataType, bool)],
    row: &mut [Value],
    mut passes: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<bool> {
    let n = batch.len();
    if n < 3 {
        return Ok(false);
    }
    let (a, b) = (batch.get(0).0, batch.get(n - 1).0);
    let Some(to) = entry_into(row, &cols[..lead], a) else { return Ok(false) };
    Ok(b.get(..to) == Some(&a[..to]) && passes(a)? && passes(b)?)
}

/// The data keys of the rows whose entries in `ranges` pass `quals`, checked on the entries' own
/// values `cols` (`entry_columns`), into `out`; into `left` those of entries that don't give theirs.
fn entry_keys(
    t: &Table,
    cols: &[(usize, crate::types::DataType, bool)],
    quals: &[crate::sql::plan::IndexQual],
    ranges: &[(Vec<u8>, Vec<u8>)],
    out: &mut Vec<Vec<u8>>,
    left: &mut Vec<Vec<u8>>,
    ctx: &ExecCtx,
) -> Result<()> {
    // (One row the entries' values are put in, checked by a kernel; what it leaves to `eval` is
    // evaluated.)
    let kernel = super::kernel::compile_bound(&Expr::And(quals.iter().map(|q| q.orig.clone()).collect()), ctx);
    let lead = between_pass(cols, quals);
    let mut row = vec![Value::Null; t.columns.len()];
    let mut batch = crate::storage::batch::RowBatch::default();
    // (The last decoded entry's values as stored, and whether they pass: the same for the next
    // entries of them.)
    let mut last: Option<(Vec<u8>, bool)> = None;
    // Whether entry `k` passes; None when it doesn't decode.
    let mut passes = |k: &[u8]| -> Result<Option<bool>> {
        if let Some((vals, pass)) = &last
            && k.get(8..8 + vals.len()) == Some(vals.as_slice())
        {
            return Ok(Some(*pass));
        }
        let Some(to) = entry_into(&mut row, cols, k) else { return Ok(None) };
        let pass = match kernel.as_ref().and_then(|f| f.passes(&row[..])) {
            Some(pass) => pass,
            None => {
                let mut ok = true;
                for c in quals {
                    if !eval_bool(&c.orig, &row, ctx)? {
                        ok = false;
                        break;
                    }
                }
                ok
            }
        };
        last = Some((k[8..to].to_vec(), pass));
        Ok(Some(pass))
    };
    let mut ends = vec![Value::Null; t.columns.len()];
    for (start, end) in ranges {
        let mut it = {
            let txn = ctx.txn.borrow();
            match ctx.snapshot().as_deref() {
                Some(sn) => txn.scan_snap(start, end, sn),
                None => txn.scan(start, end),
            }
            .raw()
        };
        loop {
            ctx.check()?;
            batch.clear();
            it.fill_batch(&mut batch, 1024)?;
            let n = batch.len();
            if n == 0 {
                break;
            }
            if let Some(lead) = lead
                && all_between(&batch, lead, cols, &mut ends, |k| Ok(passes(k)? == Some(true)))?
            {
                out.extend((0..n).map(|i| batch.get(i).1.to_vec()));
                continue;
            }
            for i in 0..n {
                let (k, v) = batch.get(i);
                match passes(k)? {
                    Some(true) => out.push(v.to_vec()),
                    Some(false) => {}
                    None => left.push(v.to_vec()),
                }
            }
        }
    }
    Ok(())
}

/// The data keys of the rows a bitmap selects, each leaf's index conditions checked on
/// the row; counted per bitmap node for EXPLAIN ANALYZE.
fn bitmap_keys(t: &Arc<Table>, q: &BitmapQual, cols: Option<&[bool]>, kept: &mut Option<KeptRows>, notes: &mut BitmapNotes, ctx: &ExecCtx) -> Result<Vec<Vec<u8>>> {
    let key = q as *const BitmapQual as usize;
    let out = match q {
        BitmapQual::Index {
            index,
            quals,
            bounds,
            ..
        } => {
            // (Keys that run something: run once as the index scan begins, the rows checked with
            // their values, `bind_running`; a hash index's rows with the condition as written,
            // which runs the key again, as PostgreSQL's Recheck Cond does: `rechecks_every_row`.)
            // (A GiST or SP-GiST operator's condition, not a range key: its STABLE call bound,
            // `bind_key_calls`.)
            bind_key_calls(index, bounds, quals, ctx)?;
            let (bound, bound_quals);
            let (bounds, quals) = if bounds_run(bounds) {
                let (b, keys) = bind_running(bounds, ctx)?;
                bound = b;
                bound_quals = if !rechecks_every_row(index) {
                    quals
                        .iter()
                        .map(|q| crate::sql::plan::IndexQual { expr: with_values(&q.expr, &keys), orig: with_values(&q.orig, &keys), ..q.clone() })
                        .collect::<Vec<_>>()
                } else {
                    quals.to_vec()
                };
                (&bound, &bound_quals[..])
            } else {
                (&**bounds, &quals[..])
            };
            let ranges = ranges(t, index, bounds, ctx)?;
            if index.id != 0 && !locked_at_init(index) && predicate_locked(t, ctx) {
                ssi_bitmap_index(t, index, bounds, quals, &ranges, ctx)?;
            }
            // (An index not read by its entries (GIN, GiST, SP-GiST, BRIN): its search
            // structure's, the index bound once.)
            let search = if reads_entries(index) { None } else { searched(t, index, quals, ctx)? };
            // (A point index's structure decides its quals on the points it placed, unread;
            // the heap side checks them again on the rows it reads.)
            if let Some(s) = &search
                && !ctx.instrumented()
                && let Some(out) = point_keys(s, quals, ctx)?
            {
                notes.unchecked.push(key);
                notes.inexact = true;
                if super::pgstat::scan_counts(ctx) {
                    if !counted_at_init(index, quals) {
                        super::pgstat::count_index_scan(ctx, index.oid);
                    }
                    super::pgstat::count_returned(ctx, index.oid, out.len() as i64);
                    super::pgstat::count_blocks(ctx, index.oid, 1);
                }
                ctx.count(key, |st| st.loops += 1);
                return Ok(out);
            }
            let secondary = reads_entries(index);
            let mut out = Vec::new();
            // (Many rows of a big table: their keys first, then the rows by one scan in
            // key order, rather than a lookup each.)
            let tuples = ctx.catalog().relstats.get(&t.oid).map_or(-1.0, |r| r.tuples);
            let dense = secondary && tuples > 0.0 && super::sizing::is_estimated(t.oid, &ctx.sess.db);
            // (Quals reading only index columns whose entries give their values back are
            // checked on the entries: the rows aren't read here and again by the heap scan. An
            // entry the snapshot, or the transaction's own command, sees names a row it sees.)
            let ecols = entry_columns(t, index, bounds, quals, ctx);
            let mut sorted_keys: Vec<Vec<u8>> = Vec::new();
            // An index not read by its entries (GIN, GiST, SP-GiST, BRIN): the rows its
            // search structure places near the conditions, else every row.
            let searched = match &search {
                Some(s) => s.keys(ctx)?,
                None => None,
            };
            // (Exactly the rows the quals hold for, as the snapshot sees them: neither read nor
            // checked here, the heap side reading them as they are.)
            let exact = match &searched {
                Some(super::search::Found::Exact(keys)) => {
                    out.extend(keys.iter().cloned());
                    true
                }
                _ => {
                    notes.inexact = true;
                    false
                }
            };
            // (Rows fetched to check the quals are read as stored, the quals' columns'
            // out-of-line values read for them: `qual_row`.)
            let qneed = super::need::of(quals.iter().map(|c| &c.orig));
            let mut values: QualValues = match ctx.snapshot().as_deref() {
                Some(sn) if secondary && super::sizing::tracked(t.oid) => {
                    let (a, b) = (index_prefix(t.oid, 0), index_prefix(t.oid, 1));
                    ctx.txn.borrow().scan_snap(&a, &b, sn).source().cloned().map(crate::txn::toast::Reader::new)
                }
                _ => None,
            };
            // (An index not read by its entries: the rows themselves, a batch at a time, as most of them may not be wanted; a
            // turn of the loop for each batch. An index's entries: a turn for each range.)
            let mut batches = (!secondary).then(|| match &searched {
                Some(super::search::Found::Keys(keys) | super::search::Found::Exact(keys)) => Batches::keys(keys),
                // (BRIN: the rows of the key ranges its zones may hold in, and the
                // transaction's own writes.)
                Some(super::search::Found::Ranges(rs, own)) => Batches::ranges(rs.clone(), own),
                None => Batches::ranges(ranges.clone(), &[]),
            });
            // (Read by batches: a skip scan's entries are found one by one, below.)
            let by_entries = ecols.as_ref().filter(|_| bounds.skip.is_none());
            if let Some(cols) = by_entries {
                entry_keys(t, cols, quals, &ranges, &mut out, &mut sorted_keys, ctx)?;
            }
            let turns = match (exact || by_entries.is_some(), secondary) {
                (true, _) => 0,
                (_, true) => ranges.len(),
                (_, false) => usize::MAX,
            };
            // (A modelled table's entries a part at a time: they, their keys and the rows read to check them took ten times what
            // stays of them. A range of more than one part gives its rows' keys alone (`many`), the rows read after the last range
            // in their own order, each block once. The rows of a table past the model may be read in another way, which goes by a
            // range's entries together: `dense`.)
            let parts = secondary && bounds.skip.is_none() && ctx.snapshot().is_some() && !super::sizing::is_estimated(t.oid, &ctx.sess.db);
            let mut turn = ranges.iter().cycle().take(turns);
            let mut rest: Option<(Vec<u8>, &Vec<u8>)> = None;
            let mut many: Vec<Vec<u8>> = Vec::new();
            loop {
                let (start, end, further) = match rest.take() {
                    Some((a, b)) => (std::borrow::Cow::Owned(a), b, true),
                    None => match turn.next() {
                        Some((a, b)) => (std::borrow::Cow::Borrowed(a), b, false),
                        None => break,
                    },
                };
                let start: &Vec<u8> = &start;
                let entries: Vec<(Vec<u8>, bytes::Bytes)> = match &mut batches {
                    Some(b) => match b.read(ctx)? {
                        Some(rows) => rows,
                        None => break,
                    },
                    None if bounds.skip.is_some() && index.method == "btree" => {
                        skip_entries(index, bounds.skip.as_deref().expect("a skip scan"), start, end, ctx)?
                    }
                    None => {
                        let txn = ctx.txn.borrow();
                        let it = match ctx.snapshot().as_deref() {
                            Some(sn) => txn.scan_snap(start, end, sn),
                            None => txn.scan(start, end),
                        };
                        let part = it.take(if parts { ENTRIES_AT_ONCE } else { usize::MAX }).collect::<Result<Vec<_>>>()?;
                        if parts && part.len() == ENTRIES_AT_ONCE {
                            let mut next = part[part.len() - 1].0.clone();
                            next.push(0);
                            rest = Some((next, end));
                        }
                        if further || rest.is_some() {
                            drop(txn);
                            ctx.check()?;
                            many.extend(part.into_iter().map(|(_, v)| v.to_vec()));
                            continue;
                        }
                        part
                    }
                };
                if let Some(cols) = &ecols {
                    let mut left = Vec::new();
                    // (One row the entries' values are put in, checked by a kernel; what it
                    // leaves to `eval` is evaluated.)
                    let kernel = super::kernel::compile(&crate::sql::expr::Expr::And(quals.iter().map(|q| q.orig.clone()).collect()));
                    let mut row = vec![Value::Null; t.columns.len()];
                    for (k, v) in entries {
                        ctx.check()?;
                        if entry_into(&mut row, cols, &k).is_none() {
                            left.push((k, v));
                            continue;
                        }
                        let ok = match kernel.as_ref().and_then(|f| f.passes(&row[..])) {
                            Some(pass) => pass,
                            None => {
                                let mut ok = true;
                                for c in quals {
                                    if !eval_bool(&c.orig, &row, ctx)? {
                                        ok = false;
                                        break;
                                    }
                                }
                                ok
                            }
                        };
                        if ok {
                            out.push(v.to_vec());
                        }
                    }
                    if left.is_empty() {
                        continue;
                    }
                    sorted_keys.extend(left.into_iter().map(|(_, v)| v.to_vec()));
                    continue;
                }
                if dense && entries.len() as f64 * 32.0 >= tuples {
                    sorted_keys.extend(entries.into_iter().map(|(_, v)| v.to_vec()));
                    continue;
                }
                // (The entries' rows at the statement's snapshot read together, by the sorted
                // multi-get: a range's entries of one key name their rows in key order. As
                // stored when the quals' columns' values are read by `qual_row`.)
                let mut fetched = match ctx.snapshot().as_deref() {
                    Some(sn) if secondary && entries.len() > 1 => {
                        let dkeys: Vec<Vec<u8>> = entries.iter().map(|(_, v)| v.to_vec()).collect();
                        let rows = rows_to_check(&dkeys, sn, cols, qneed.as_deref(), values.is_none(), ctx)?;
                        Some(dkeys.into_iter().zip(rows))
                    }
                    _ => None,
                };
                for (k, v) in entries {
                    ctx.check()?;
                    let (dkey, bytes) = if secondary {
                        let (dkey, row) = match fetched.as_mut().and_then(Iterator::next) {
                            Some(got) => got,
                            None => {
                                let dkey = v.to_vec();
                                let row = match ctx.snapshot().as_deref() {
                                    // (As stored: the quals' columns' values read by `qual_row`.)
                                    Some(sn) if values.is_some() => ctx.txn.borrow().get_many_snap_raw(std::slice::from_ref(&dkey), sn)?.pop().flatten(),
                                    Some(sn) => ctx.txn.borrow().get_snap(&dkey, sn)?,
                                    None => ctx.txn.borrow().get(&dkey)?,
                                };
                                (dkey, row)
                            }
                        };
                        match row {
                            Some(b) => (dkey, b),
                            None => continue,
                        }
                    } else {
                        (k, v)
                    };
                    // (Rows with no reader of their out-of-line values: the quals' columns
                    // decoded alone.)
                    let row = match &qneed {
                        Some(n) if values.is_none() && !secondary => decode_table_row_need(t, &bytes, n)?,
                        _ => qual_row(t, &dkey, &bytes, qneed.as_deref(), &mut values)?,
                    };
                    let mut ok = true;
                    for c in quals {
                        if !eval_bool(&c.orig, &row, ctx)? {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        if let Some(kr) = kept.as_mut()
                            && (!secondary || (kr.entries && values.is_none()))
                        {
                            kr.keep(&dkey, bytes);
                        }
                        out.push(dkey);
                    }
                }
            }
            if !many.is_empty() {
                many.sort_unstable();
                many.dedup();
                let sn = ctx.snapshot().expect("read in parts under a snapshot");
                for part in many.chunks_mut(ENTRIES_AT_ONCE) {
                    let rows = rows_to_check(part, &sn, cols, qneed.as_deref(), values.is_none(), ctx)?;
                    for (dkey, bytes) in part.iter_mut().zip(rows) {
                        ctx.check()?;
                        let (dkey, Some(bytes)) = (std::mem::take(dkey), bytes) else { continue };
                        let row = qual_row(t, &dkey, &bytes, qneed.as_deref(), &mut values)?;
                        let mut ok = true;
                        for c in quals {
                            if !eval_bool(&c.orig, &row, ctx)? {
                                ok = false;
                                break;
                            }
                        }
                        if ok {
                            if let Some(kr) = kept.as_mut()
                                && kr.entries
                                && !kr.over
                                && values.is_none()
                            {
                                // (A copy: a few rows of each block would keep all of them.)
                                kr.keep(&dkey, bytes::Bytes::copy_from_slice(&bytes));
                            }
                            out.push(dkey);
                        }
                    }
                }
            }
            if !sorted_keys.is_empty() {
                sorted_keys.sort_unstable();
                sorted_keys.dedup();
                let (rows, mut values) = rows_in_order(sorted_keys, ctx)?;
                for (dkey, bytes) in rows {
                    ctx.check()?;
                    let row = qual_row(t, &dkey, &bytes, qneed.as_deref(), &mut values)?;
                    let mut ok = true;
                    for c in quals {
                        if !eval_bool(&c.orig, &row, ctx)? {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        out.push(dkey);
                    }
                }
            }
            out.sort();
            out.dedup();
            let searches = super::skipcount::count(t, index, bounds, &ranges, ctx) as u64;
            ctx.count(key, |st| {
                st.loops += 1;
                st.rows += out.len() as u64;
                st.searches += searches;
            });
            // (Conditions no key can meet, an equality with NULL among them: _bt_first returns
            // before it counts a scan.)
            if super::pgstat::scan_counts(ctx) && !(ranges.is_empty() && index.method == "btree") {
                if !counted_at_init(index, quals) {
                    super::pgstat::count_index_scan(ctx, index.oid);
                }
                super::pgstat::count_returned(ctx, index.oid, out.len() as i64);
                super::pgstat::count_blocks(ctx, index.oid, 1);
            }
            return Ok(out);
        }
        BitmapQual::And(list) => {
            let mut acc: Option<Vec<Vec<u8>>> = None;
            for x in list {
                let ks = bitmap_keys(t, x, cols, kept, notes, ctx)?;
                acc = Some(match acc {
                    None => ks,
                    Some(a) => {
                        let set: std::collections::HashSet<&Vec<u8>> = ks.iter().collect();
                        a.into_iter().filter(|k| set.contains(k)).collect()
                    }
                });
            }
            acc.unwrap_or_default()
        }
        BitmapQual::Or(list) => {
            let mut all = Vec::new();
            for x in list {
                all.extend(bitmap_keys(t, x, cols, kept, notes, ctx)?);
            }
            all.sort();
            all.dedup();
            all
        }
    };
    ctx.count(key, |st| st.loops += 1);
    Ok(out)
}

/// `probe_keys` reads a probe's keys' index entries when the table has at least this many
/// rows a key (a range that has no entry costs about 2,000 instructions).
const PROBE_KEYS_ROWS_A_KEY: f64 = 64.0;
/// And gives up once the entries read are over this share of the table's rows (as projected
/// from the first `PROBE_KEYS_SAMPLE` keys, then counted): the rows the scan would still
/// decode. An entry read costs about 1,500 instructions (TPC-H q10: 61,368 orders' 245,000
/// lineitem entries, 0.38 G), a row dropped by its key saves 110 to 200: at 1/20 the read
/// costs at most two thirds of what it saves.
const PROBE_KEYS_SHARE: f64 = 1.0 / 20.0;
const PROBE_KEYS_SAMPLE: usize = 64;

/// How many scans read their probe's keys through an index (tests check they did).
pub static PROBE_KEYED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// For a sequential scan of a table too big to model whose first stage is a hash join's
/// probe of one of its integer columns (an inner, semi or right join: a row whose key the
/// hash table lacks gives nothing): the data keys of the rows that have one of the table's
/// keys, read from a btree index led by that column, one range a key, at the statement's
/// snapshot (`parscan::Decode::keyed`). The scan still reads every row in its order, and
/// counts it; the workers drop a row of another key before reading any column of it, where
/// the probe would have dropped it after its columns were decoded (TPC-H q17's 6 million
/// lineitem rows against 200 parts). No index scan is counted: PostgreSQL's plan has none.
/// None: no such index, too many keys or rows to pay (`PROBE_KEYS_ROWS_A_KEY`,
/// `PROBE_KEYS_SHARE`), keys of a form a `KeySet` doesn't hold, a transaction that has
/// written (its entries aren't the store's), or a snapshot the index isn't whole for.
fn probe_keys(s: &ScanPlan, stages: &[Arc<super::pipe::Stage>], ctx: &ExecCtx) -> Result<Option<Arc<super::parscan::KeySet>>> {
    use super::parscan::KeySet;
    use crate::catalog::IndexKey;
    use crate::types::DataType;
    let Some(super::pipe::Stage::Hash(p)) = stages.first().map(|s| &**s) else { return Ok(None) };
    let Some(col) = p.int_key_col() else { return Ok(None) };
    let t = &s.table;
    if s.mark.is_some()
        || s.sample.is_some()
        || s.limit.is_some()
        || s.index.is_some()
        || s.sys
        || t.pk_clustered()
        || !t.has_rowid()
        || predicate_locked(t, ctx)
        || !super::sizing::is_estimated(t.oid, &ctx.sess.db)
    {
        return Ok(None);
    }
    let tuples = ctx.catalog().relstats.get(&t.oid).map_or(-1.0, |r| r.tuples);
    let Some(keys) = p.built.int_keys() else { return Ok(None) };
    if keys.len() == 0 || keys.len() as f64 * PROBE_KEYS_ROWS_A_KEY > tuples {
        return Ok(None);
    }
    // (A key past the column's type has no row.)
    let (lo, hi, ty) = match t.columns.get(col).map(|c| &c.ty) {
        Some(DataType::Int2) => (i16::MIN as i64, i16::MAX as i64, 2),
        Some(DataType::Int4) => (i32::MIN as i64, i32::MAX as i64, 4),
        Some(DataType::Int8) => (i64::MIN, i64::MAX, 8),
        _ => return Ok(None),
    };
    let value = |x: i64| match ty {
        2 => Value::Int2(x as i16),
        4 => Value::Int4(x as i32),
        _ => Value::Int8(x),
    };
    let Some(snap) = ctx.snapshot() else { return Ok(None) };
    // (The primary key's index too, kept apart from the others: one with entries of its own.)
    let cat = ctx.catalog();
    let pkey = t.pkey_index.and_then(|o| cat.indexes.get(&o).cloned());
    let Some(ix) = cat.table_indexes(t).into_iter().chain(pkey).find(|ix| {
        ix.id != 0
            && ix.method == "btree"
            && ix.valid
            && !ix.not_ready
            && ix.predicate.is_none()
            && ix.columns.first().is_some_and(|c| matches!(c.key, IndexKey::Column(k) if k == col) && c.collation.is_none())
            && crate::sql::paths::index_readable(ctx, ix)
    }) else {
        return Ok(None);
    };
    let Some((store, ts)) = ctx.txn.borrow().store_reader(&snap) else { return Ok(None) };
    let mut ks: Vec<i64> = keys.filter(|x| (lo..=hi).contains(x)).collect();
    // (The first keys as the hash table gives them, in no order: a sample of the rows a key
    // has. The rest ascending: each range's read goes on from the last one's place.)
    let head = ks.len().min(PROBE_KEYS_SAMPLE);
    ks[head..].sort_unstable();
    let cap = (tuples * PROBE_KEYS_SHARE) as usize;
    let c0 = &ix.columns[0];
    let prefix = index_prefix(t.oid, ix.id);
    let mut set: Option<KeySet> = None;
    let mut entries: Option<crate::storage::Scan> = None;
    let mut start = Vec::new();
    let mut n = 0usize;
    // (Where the last level alone holds a key's entries they are read there, `EntryWalk`: no
    // merging scan sought from key to key.)
    let mut walk = store.entry_walk(ts);
    // (A walk's values for a key: the set takes them once the walk has read the range.)
    let (mut vals, mut spans): (Vec<u8>, Vec<u32>) = (Vec::new(), Vec::new());
    for (i, &x) in ks.iter().enumerate() {
        if i == head && n * ks.len() > cap * head {
            return Ok(None);
        }
        if i % 256 == 0 {
            ctx.check()?;
        }
        start.clear();
        start.extend_from_slice(&prefix);
        encode_index_value(&mut start, &value(x), c0.desc, c0.nulls_first, None);
        let end = prefix_end(&start);
        vals.clear();
        spans.clear();
        if walk.range(&start, &end, &mut |k| {
            vals.extend_from_slice(k);
            spans.push(vals.len() as u32);
            true
        })? {
            let mut at = 0;
            for &to in &spans {
                let k = &vals[at..to as usize];
                at = to as usize;
                let kept = match &mut set {
                    Some(s) => s.push(k),
                    None => KeySet::new(k).is_some_and(|mut s| {
                        let ok = s.push(k);
                        set = Some(s);
                        ok
                    }),
                };
                if !kept {
                    return Ok(None);
                }
                n += 1;
                if n > cap {
                    return Ok(None);
                }
            }
            continue;
        }
        if !entries.as_mut().is_some_and(|e| e.reseek(&start, &end, ts)) {
            entries = Some(store.scan(&start, &end, ts));
        }
        let it = entries.as_mut().expect("made above");
        loop {
            // (An entry's value is its row's data key.)
            let kept = it.next_value(|k| match &mut set {
                Some(s) => s.push(k),
                None => KeySet::new(k).is_some_and(|mut s| {
                    let ok = s.push(k);
                    set = Some(s);
                    ok
                }),
            });
            match kept {
                None => break,
                Some(Err(e)) => return Err(e),
                Some(Ok(false)) => return Ok(None),
                Some(Ok(true)) => n += 1,
            }
            if n > cap {
                return Ok(None);
            }
        }
    }
    // (No row has a key: the scan reads on as it would, its probe dropping every row.)
    let Some(set) = set else { return Ok(None) };
    PROBE_KEYED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Some(Arc::new(set.ready())))
}

thread_local! {
    /// Index scans this thread started with parallel workers (`start_parallel_index`), for tests:
    /// per thread, so tests running alongside don't add to it.
    pub static PAR_INDEX_WORKERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Rows under which a sparse exact bitmap (`dense_bitmap_scan`) stays on the row path: the
/// batches' setup would cost more than the rows.
const SPARSE_MIN_KEYS: f64 = 64.0;

/// Rows from which workers read a sparse exact bitmap's rows by key. TPC-H q14 at SF 0.05, a join
/// and two sums over 4,104 rows: 51.0 M cycles and 10.0 ms in workers, 31 M and 10.4 ms here.
const SPARSE_WORKERS_KEYS: usize = 8192;

/// Sparse exact bitmaps whose rows were read by key in batches (`ScanNode::sparse_keys`), for tests.
pub static SPARSE_BITMAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bitmap heap scans read as dense scans (`dense_bitmap_scan`), for tests.
pub static DENSE_BITMAPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A bitmap heap scan selecting many rows of a table too big to model, or a single
/// exact bitmap on a modelled heap (`pipeline_bitmap`), run as a
/// sequential scan checking the bitmap and the filter. With an exact, unordered
/// aggregate the keys suffice (`sparse`: however few of the rows they are, read by key:
/// `ScanNode::sparse_keys`). Other scans recheck the conditions in heap order.
/// EXPLAIN ANALYZE and predicate locking need the original bitmap scan. Both
/// paths report the bitmap's cumulative statistics.
fn dense_bitmap_scan(
    s: &ScanPlan,
    q: &BitmapQual,
    need: Option<&[bool]>,
    exact: bool,
    sparse: bool,
    ctx: &ExecCtx,
) -> Result<Option<Box<ScanNode>>> {
    if ctx.instrumented()
        || s.mark.is_some()
        || s.sample.is_some()
        || s.limit.is_some()
        || s.index.is_some()
        || s.table.pk_clustered()
        || predicate_locked(&s.table, ctx)
        || (!exact && !super::sizing::is_estimated(s.table.oid, &ctx.sess.db))
    {
        return Ok(None);
    }
    let tuples = ctx.catalog().relstats.get(&s.table.oid).map_or(-1.0, |r| r.tuples);
    if tuples <= 0.0 {
        return Ok(None);
    }
    // An exact scan needs an exact kernel for any remaining filter.
    // Check this before walking the index.
    let rest = if exact { s.filter.as_ref().and_then(|f| bitmap_filter(f, q, &[])) } else { None };
    if let Some(f) = &rest
        && !super::kernel::compile(f).as_ref().and_then(super::kernel::StoredCmps::of).is_some_and(|c| c.exact())
    {
        return Ok(None);
    }
    // The bitmap's entries (index keys only, no rows read) and its condition.
    // (`keys`: the data keys of the entries that pass, while it is Some: `KeySet`.)
    fn entries(
        t: &Arc<Table>,
        q: &BitmapQual,
        ctx: &ExecCtx,
        exact: bool,
        counted: &mut Vec<(u32, i64, bool)>,
        keys: &mut Option<Option<super::parscan::KeySet>>,
    ) -> Result<Option<(f64, crate::sql::expr::Expr)>> {
        use crate::sql::expr::Expr;
        Ok(match q {
            BitmapQual::Index { index, quals, bounds, .. } => {
                // (A skip scan reads less than its ranges.)
                if quals.is_empty() || bounds.skip.is_some() {
                    return Ok(None);
                }
                // (An index whose search structure narrows the rows: read through it.)
                if !reads_entries(index) && search_keys(t, index, quals, ctx)?.is_some() {
                    return Ok(None);
                }
                let mut n = 0i64;
                // (The range can be wider than the quals, as for a date column's bound by a
                // timestamp: entries whose values fail them aren't the bitmap's. They are
                // checked by a kernel over one row the entries' values are put in; what it
                // leaves to `eval` is evaluated.)
                let ecols = entry_columns(t, index, bounds, quals, ctx);
                if exact && ecols.is_none() {
                    return Ok(None);
                }
                let kernel = ecols.as_ref().and_then(|_| super::kernel::compile(&Expr::And(quals.iter().map(|q| q.orig.clone()).collect())));
                let mut row = vec![Value::Null; t.columns.len()];
                let lead = between_pass(ecols.as_deref().unwrap_or_default(), quals);
                let mut ends = row.clone();
                // (The entries' keys a batch at a time. An entry's values are fixed-width
                // keys: one whose encoded values are the last decoded one's has its verdict,
                // so the check runs once per distinct value, not per entry.)
                let mut batch = crate::storage::batch::RowBatch::default();
                let mut last: Option<(Vec<u8>, bool)> = None;
                for (start, end) in ranges(t, index, bounds, ctx)? {
                    let txn = ctx.txn.borrow();
                    let mut it = match ctx.snapshot().as_deref() {
                        Some(sn) => txn.scan_snap(&start, &end, sn),
                        None => txn.scan(&start, &end),
                    }
                    .raw();
                    loop {
                        batch.clear();
                        it.fill_batch(&mut batch, 1024)?;
                        if batch.is_empty() {
                            break;
                        }
                        ctx.check()?;
                        let Some(cols) = &ecols else {
                            n += batch.len() as i64;
                            for i in 0..batch.len() {
                                keep_key(keys, batch.get(i).1);
                            }
                            continue;
                        };
                        if let (Some(lead), Some(f)) = (lead, &kernel)
                            && all_between(&batch, lead, cols, &mut ends, |k| {
                                Ok(entry_into(&mut row, cols, k).is_some() && f.passes(&row[..]) == Some(true))
                            })?
                        {
                            n += batch.len() as i64;
                            for i in 0..batch.len() {
                                keep_key(keys, batch.get(i).1);
                            }
                            continue;
                        }
                        for i in 0..batch.len() {
                            let k = batch.get(i).0;
                            if let Some((vals, pass)) = &last
                                && k.get(8..8 + vals.len()) == Some(vals.as_slice())
                            {
                                n += i64::from(*pass);
                                if *pass {
                                    keep_key(keys, batch.get(i).1);
                                }
                                continue;
                            }
                            let to = entry_into(&mut row, cols, k);
                            let decoded = to.is_some();
                            let pass = match kernel.as_ref().filter(|_| decoded).and_then(|f| f.passes(&row[..])) {
                                Some(pass) => pass,
                                None if exact => return Ok(None),
                                None => !decoded || quals.iter().all(|c| eval_bool(&c.orig, &row, ctx).unwrap_or(true)),
                            };
                            last = to.map(|to| (k[8..to].to_vec(), pass));
                            n += i64::from(pass);
                            if pass {
                                keep_key(keys, batch.get(i).1);
                            }
                        }
                    }
                }
                // (Its scan counted as it begins, unless its plan's start counted it: `bitmap_at_init`.)
                counted.push((index.oid, n, !counted_at_init(index, quals)));
                Some((n as f64, Expr::And(quals.iter().map(|x| x.orig.clone()).collect())))
            }
            BitmapQual::And(list) | BitmapQual::Or(list) => {
                let mut ns = Vec::new();
                let mut es = Vec::new();
                // (The keys of one index's entries only.)
                *keys = None;
                for x in list {
                    let Some((n, e)) = entries(t, x, ctx, exact, counted, keys)? else { return Ok(None) };
                    ns.push(n);
                    es.push(e);
                }
                if matches!(q, BitmapQual::And(_)) {
                    Some((ns.iter().copied().fold(f64::INFINITY, f64::min), Expr::And(es)))
                } else {
                    Some((ns.iter().sum(), Expr::Or(es)))
                }
            }
        })
    }
    // The entries' data keys, kept while each is of one form (`KeySet`): None until the
    // first, then the set, or None again once one isn't.
    fn keep_key(keys: &mut Option<Option<super::parscan::KeySet>>, k: &[u8]) {
        let Some(set) = keys else { return };
        let ok = match set {
            Some(set) => set.push(k),
            None => super::parscan::KeySet::new(k).is_some_and(|mut s| {
                let ok = s.push(k);
                *set = Some(s);
                ok
            }),
        };
        if !ok {
            *keys = None;
        }
    }
    let mut counted = Vec::new();
    let mut keys = Some(None);
    let Some((n, cond)) = entries(&s.table, q, ctx, exact, &mut counted, &mut keys)? else {
        return Ok(None);
    };
    if n * 32.0 < tuples && !(exact && sparse && n >= SPARSE_MIN_KEYS) {
        return Ok(None);
    }
    // (Rows the bitmap doesn't select are passed over by their keys before they're decoded,
    // by the workers' chunks: `KeyedFill`.)
    let keyset = keys.flatten().map(|k| Arc::new(k.ready()));
    if exact && keyset.as_ref().is_none_or(|k| k.len() != n as usize) {
        return Ok(None);
    }
    DENSE_BITMAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // (Counted as it begins, at its first read: `ScanNode::begin`.)
    let stat = if super::pgstat::scan_counts(ctx) {
        let fetched = if exact { n } else { n.min(tuples) };
        StatTarget::Dense(Box::new(DenseCounts { indexes: counted, table: s.table.oid, fetched: fetched as i64 }))
    } else {
        StatTarget::Off
    };
    let mut plan = s.clone();
    plan.access = Access::Seq;
    plan.filter = if exact {
        rest
    } else {
        Some(match s.filter.clone() {
            Some(f) => Expr::And(vec![cond, f]),
            None => cond,
        })
    };
    let need = scan_need(&plan, need, ctx);
    let p = index_prefix(s.table.oid, 0);
    Ok(Some(Box::new(ScanNode {
        stat,
        sample: None,
        only: None,
        key: s as *const ScanPlan as usize,
        need,
        above: None,
        plan: super::planref::PlanRef::Own(Box::new(plan)),
        // (Begun at its first read, its counts then: `only`, nothing else of a scan's.)
        phase: Phase::Bound { ranges: vec![(p.clone(), prefix_end(&p))], begin: Begin { only: true, prune: false, ios: false, bind: false } },
        cur_range: 0,
        iter: None,
        rb: Default::default(),
        rb_max: RB_MIN as u32,
        held: false,
        one: None,
        run_blocks: Vec::new(),
        hstream: None,
        hstream_tried: false,
        any_order: false,
        skip: None,
        rev: false,
        kills: None,
        secondary: false,
        emitted: 0,
        keys: None,
        ios: false,
        ios_entries: None,
        tid_order: true,
        sorted: None,
        streamed: false,
        par: None,
        par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
        bound: None,
        in_order: None,
        prefilter: None,
        toast: None,
        filter_cols: None,
        lazy: None,
        kfilter: None,
        implied: false,
        rest: None,
        point: false,
        proj: None,
        erb: Default::default(),
        spare: None,
        probe: Probe::Not,
        plan_decided: None,
        fscan: None,
        fetch_calls: 0,
        dscan: None,
        fmask: None,
        plain: None,
        next_mode: NEXT_UNDECIDED,
        ios_slots: None,
        ios_est: None,
        #[cfg(debug_assertions)]
        kept_cols: None,
        erow: Vec::new(),
        epos: 0,
        owned: false,
        run: Default::default(),
        pending: None,
        distinct: false,
        blocks: Default::default(),
        prune_next: 0,
        est_prune: None,
        nblocks: None,
        fetcher: None,
        fetched: Default::default(),
        batch: FETCH_BATCH_MIN as u32,
        ios_cols: None,
        am: None,
        keyset,
        ios_vis: None,
    })))
}

/// The visible rows with these data keys (sorted, distinct), by one range scan from the
/// first to the last, in key order: what a lookup of each finds.
fn rows_in_order(keys: Vec<Vec<u8>>, ctx: &ExecCtx) -> Result<(Vec<(Vec<u8>, bytes::Bytes)>, QualValues)> {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        return Ok((Vec::new(), None));
    };
    let end = prefix_end(last);
    let txn = ctx.txn.borrow();
    let it = match ctx.snapshot().as_deref() {
        Some(s) => txn.scan_snap(first, &end, s),
        None => txn.scan(first, &end),
    };
    // (Rows as stored: `qual_row` reads the values of the columns the quals read.)
    let src = it.source().cloned().map(crate::txn::toast::Reader::new);
    let it = if src.is_some() { it.raw() } else { it };
    let mut want = keys.iter().peekable();
    let mut out = Vec::with_capacity(keys.len());
    let mut n = 0u32;
    for r in it {
        n = n.wrapping_add(1);
        if n.is_multiple_of(4096) {
            ctx.check()?;
        }
        let (k, v) = r?;
        while want.peek().is_some_and(|w| w.as_slice() < k.as_slice()) {
            want.next();
        }
        match want.peek() {
            Some(w) if w.as_slice() == k.as_slice() => {
                want.next();
                out.push((k, v));
            }
            Some(_) => {}
            None => break,
        }
    }
    Ok((out, src))
}

/// Where a bitmap index scan's rows read as stored get their out-of-line values (None: the
/// rows come with them).
type QualValues = Option<crate::txn::toast::Reader>;

/// The row a bitmap index scan checks its quals against: the table's columns `need` marks
/// (None: all) decoded from the row stored under `key`, out-of-line values read through
/// `values` (rows read with their values when None).
fn qual_row(t: &Table, key: &[u8], bytes: &[u8], need: Option<&[bool]>, values: &mut QualValues) -> Result<Row> {
    let Some(reader) = values.as_mut().filter(|_| crate::storage::toast::has_external(bytes)) else {
        // (The quals' columns alone where reading a row notes nothing, `sizing::note_read`:
        // the others were made and dropped, a customer's five strings for c_nationkey.)
        return match need {
            Some(n) if !super::sizing::tracked(t.oid) => decode_table_row_need(t, bytes, n),
            _ => decode_table_row(t, bytes),
        };
    };
    let ncols = t.columns.len();
    let (_, data) = split_header(bytes)?;
    let mask: Vec<bool> = (0..ncols).map(|i| need.is_none_or(|n| n.get(i).copied().unwrap_or(false))).collect();
    let mut row = vec![Value::Null; ncols];
    crate::storage::toast::decode_into(key, data, &mask, &mut row, &mut |k| reader.fetch(k))?;
    // (Columns added since the row was stored.)
    let stored = crate::storage::sst::get_varint(data, &mut 0)? as usize;
    for (i, c) in t.columns.iter().enumerate().skip(stored) {
        if mask[i] {
            row[i] = c.missing.clone().unwrap_or(Value::Null);
        }
    }
    Ok(row)
}

/// Fetches of a bitmap's rows to check its index's quals made of some columns (`recheck_cols`;
/// tests: that the path ran).
#[doc(hidden)]
pub static RECHECK_COLS: crate::counter::Counter = crate::counter::Counter::new();

/// The columns `bitmap_keys`' rows fetched to check an index's quals are made of, in a store
/// writing column blocks (storage format 5: a column block's row made of these alone, the others
/// NULL, `Txn::get_sorted_snap_cols`): the scan's (`cols`, `read_mask`: what its readers and its
/// filter read) and the quals'. The rows are checked, then kept for the scan (`KeptRows`), whose
/// readers read no other column. None, whole rows: no mask (`run_bitmap`: format 4, a scan
/// returning its rows' keys (an UPDATE's, DELETE's or MERGE's target, a locking level's), a
/// locked one, a table storing values out of line), the rows read with their out-of-line values
/// left for the quals (`resolved` false: `qual_row` reads them), quals reading every column, or
/// keys not ascending (`get_sorted`'s lookups).
fn recheck_cols(cols: Option<&[bool]>, qneed: Option<&[bool]>, resolved: bool, keys: &[Vec<u8>]) -> Option<Vec<bool>> {
    let (cols, qneed) = (cols?, qneed?);
    if !resolved || !keys.windows(2).all(|w| w[0] < w[1]) {
        return None;
    }
    let mut m = cols.to_vec();
    if m.len() < qneed.len() {
        m.resize(qneed.len(), false);
    }
    for (m, &q) in m.iter_mut().zip(qneed) {
        *m |= q;
    }
    Some(m)
}

/// The rows a bitmap index scan read to check its conditions on (a GIN, GiST, SP-GiST or
/// BRIN index's candidates, and a btree or hash index's entries' rows: `bitmap_keys`), by data
/// key, for the heap scan to take rather than fetch them again. Up to `KEPT_BYTES` of them; past that none are kept.
struct KeptRows {
    rows: std::collections::HashMap<Vec<u8>, bytes::Bytes>,
    bytes: usize,
    over: bool,
    /// The rows a btree or hash index's entries were fetched to check are kept too, where they
    /// were read with their values (`bitmap_keys`): the heap scan fetched each a second time
    /// (TPC-H q08's and q05's customers of a nation under their hash builds: half of the
    /// builds' instructions). Not a locked scan's (a lock reads the row again) or under
    /// EXPLAIN ANALYZE.
    entries: bool,
}

const KEPT_BYTES: usize = 8 << 20;

impl KeptRows {
    fn keep(&mut self, key: &[u8], row: bytes::Bytes) {
        if self.over {
            return;
        }
        self.bytes += key.len() + row.len() + 48;
        if self.bytes > KEPT_BYTES {
            self.over = true;
            self.rows = Default::default();
            return;
        }
        self.rows.insert(key.to_vec(), row);
    }

    /// Every one of `keys`' rows, when each was kept.
    fn take(mut self, keys: &[Vec<u8>]) -> Option<Vec<bytes::Bytes>> {
        if self.over {
            return None;
        }
        keys.iter().map(|k| self.rows.remove(k)).collect()
    }
}

/// What a bitmap's index scans found besides their keys (`bitmap_keys`).
#[derive(Default)]
struct BitmapNotes {
    /// The index scans (by address) whose quals the heap side checks again.
    unchecked: Vec<usize>,
    /// Whether one gave keys that aren't exactly the rows it selects as the snapshot sees
    /// them (`search::Found::Exact`).
    inexact: bool,
}

impl BitmapNotes {
    /// Whether the bitmap's keys are exactly its rows, as the snapshot sees them.
    fn exact(&self) -> bool {
        !self.inexact
    }
}

/// The conditions every row a bitmap selects passed (`bitmap_keys` checks an index's quals
/// on each row it keeps; an AND's rows pass each child's, an OR's only one's).
fn bitmap_checked<'a>(q: &'a BitmapQual, unchecked: &[usize], out: &mut Vec<&'a Expr>) {
    match q {
        BitmapQual::Index { quals, .. } => {
            if !unchecked.contains(&(q as *const BitmapQual as usize)) {
                out.extend(quals.iter().map(|c| &c.orig));
            }
        }
        BitmapQual::And(qs) => {
            for q in qs {
                bitmap_checked(q, unchecked, out);
            }
        }
        BitmapQual::Or(_) => {}
    }
}

/// What the heap must check after the bitmap's exact index checks.
fn bitmap_filter(f: &Expr, q: &BitmapQual, unchecked: &[usize]) -> Option<Expr> {
    let mut checked = Vec::new();
    bitmap_checked(q, unchecked, &mut checked);
    let conj: Vec<&Expr> = match f {
        Expr::And(a) => a.iter().collect(),
        e => vec![e],
    };
    let rest: Vec<Expr> = conj.into_iter().filter(|c| !checked.iter().any(|x| x.same_as(c))).cloned().collect();
    match rest.len() {
        0 => None,
        1 => rest.into_iter().next(),
        _ => Some(Expr::And(rest)),
    }
}

/// A bitmap heap scan's rows: the bitmap's keys in heap order (TID order when the heap
/// is modelled), the pages they are on counted; with their rows when the bitmap
/// index scans read each of them (`KeptRows`; only under a snapshot, which the rows read
/// later would be read at too).
fn bitmap_rows(s: &ScanPlan, q: &BitmapQual, cols: Option<&[bool]>, notes: &mut BitmapNotes, ctx: &ExecCtx) -> Result<(Vec<Vec<u8>>, Option<Vec<bytes::Bytes>>)> {
    let mut kept = ctx.snapshot().is_some().then(|| KeptRows {
        rows: Default::default(),
        bytes: 0,
        over: false,
        entries: s.mark.is_none() && !ctx.instrumented(),
    });
    let keys = bitmap_keys(&s.table, q, cols, &mut kept, notes, ctx)?;
    let keys = bitmap_order(s, keys, ctx);
    let rows = kept.filter(|_| !keys.is_empty()).and_then(|k| k.take(&keys));
    Ok((keys, rows))
}

fn bitmap_order(s: &ScanPlan, mut keys: Vec<Vec<u8>>, ctx: &ExecCtx) -> Vec<Vec<u8>> {
    // (Rows stored in heap order are in it by key already, as the bitmap's keys come:
    // looking each one's TID up is for EXPLAIN ANALYZE's pages.)
    let in_order = !ctx.instrumented() && super::sizing::heap_in_key_order(&s.table, ctx);
    if !in_order && let Some(locs) = super::sizing::row_roots(&s.table, &keys, ctx) {
        // (By their TIDs, the keys the model doesn't place last, by themselves.)
        let mut order = super::placed::by_tid(&locs);
        let placed = order.partition_point(|&i| locs[i as usize].is_some());
        order[placed..].sort_by(|&a, &b| keys[a as usize].cmp(&keys[b as usize]));
        if ctx.instrumented() {
            let page = |&i: &u32| locs[i as usize].map(|t| t.0);
            let n = order[..placed].chunk_by(|a, b| page(a) == page(b)).count() as u64;
            ctx.count(s as *const ScanPlan as usize, |st| st.pages += n);
        }
        keys = order.iter().map(|&i| std::mem::take(&mut keys[i as usize])).collect();
    }
    keys
}

/// A TID scan's rows as keys to fetch (TidListEval: the TIDs its conditions give, NULLs
/// left out, ascending and each once; then the keys of the rows the heap model has there,
/// each checked against the row it fetches). None: every row is read and its TID checked
/// (conditions reading columns, a heap the model can't map, a TID no row it finds shows,
/// SSI's tuple locks, EXPLAIN ANALYZE).
fn tid_keys(s: &ScanPlan, quals: &[crate::sql::expr::Expr], ctx: &ExecCtx) -> Result<Option<Vec<Vec<u8>>>> {
    use crate::sql::expr::Expr;
    if quals.is_empty() || s.mark.is_some() || ctx.instrumented() || predicate_locked(&s.table, ctx) {
        return Ok(None);
    }
    let mut tids: Vec<(u32, u16)> = Vec::new();
    for q in quals {
        let vals = match q {
            Expr::Call(_, args, _) if args.len() == 2 => {
                let other = match (args[0].columns().is_empty(), args[1].columns().is_empty()) {
                    (false, true) => &args[1],
                    (true, false) => &args[0],
                    _ => return Ok(None),
                };
                vec![eval(other, &[], ctx)?]
            }
            Expr::ArrayOp { right, .. } if right.columns().is_empty() => match eval(right, &[], ctx)? {
                Value::Array(a) => a.items.clone(),
                Value::Null => Vec::new(),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        for v in vals {
            match v {
                Value::Tid(b, o) => tids.push((b, o)),
                Value::Null => {}
                _ => return Ok(None),
            }
        }
    }
    tids.sort_unstable();
    tids.dedup();
    let Some(found) = super::sizing::tid_row_keys(&s.table, &tids, ctx) else {
        return Ok(None);
    };
    // The model names the row of every version at a TID (`Heap::key_at`, older versions
    // too): a TID with none is no tuple's (heap_fetch finds nothing), and each row named is
    // read as the statement's snapshot reads it. Its row is the TID's when the version it
    // shows is at that TID; another version shows when the TID's isn't visible. So the
    // rows fetched are as many as the TIDs, never the table's.
    let mut sorted: Vec<Vec<u8>> = found.iter().map(|(_, k)| k.clone()).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let rows = fetch_rows(&sorted, ctx)?;
    let mut keys = Vec::with_capacity(found.len());
    for (tid, key) in found {
        let Ok(i) = sorted.binary_search(&key) else { continue };
        if rows[i].as_deref().is_some_and(|b| shown_tid(s.table.oid, &key, b, ctx) == tid) {
            keys.push(key);
        }
    }
    Ok(Some(keys))
}

/// An index scan whose entries have no key twice where they're read at a statement's snapshot
/// (`next_secondary_ref`): a valid btree index that a non-deferrable constraint (or none) keeps
/// unique, on NOT NULL columns, not under a row mark. (Each entry is a row's value at the
/// snapshot, and those are unique: `unique_point`'s reason.)
pub(super) fn distinct_entries(s: &ScanPlan) -> bool {
    matches!(s.access, Access::Index { only: false, .. }) && unique_entries(s)
}

fn unique_entries(s: &ScanPlan) -> bool {
    use crate::catalog::{ConstraintKind, IndexKey};
    let Some((ix, _)) = &s.index else { return false };
    ix.method == "btree"
        && ix.unique
        && ix.valid
        && !ix.not_ready
        && s.mark.is_none()
        && !s.sys
        && ix.columns.iter().all(|c| matches!(c.key, IndexKey::Column(col) if s.table.columns.get(col).is_some_and(|c| c.not_null)))
        && !s.table.constraints.iter().any(|c| {
            c.deferrable && matches!(c.kind, ConstraintKind::PrimaryKey { index } | ConstraintKind::Unique { index } if index == ix.oid)
        })
}

/// Where an execution of a point scan (`ScanNode::point`) is with its probe of the key's
/// first entry (`ScanNode::probe_point`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Probe {
    Not,
    /// Its entry is in `erb`, its row not read yet.
    Fetching,
    Done,
}

/// A scan's storage iterator over one range: ascending, or descending for a backward scan.
enum StoreIter {
    Fwd(Box<TxnScan>),
    Rev(Box<crate::txn::TxnRevScan>),
    /// A range's rows, read, in heap order (`ScanNode::place_rows`).
    Placed(super::placed::PlacedFill),
}

impl Iterator for StoreIter {
    type Item = Result<(Vec<u8>, bytes::Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            StoreIter::Fwd(i) => i.next(),
            StoreIter::Rev(i) => i.next(),
            StoreIter::Placed(i) => i.next().map(Ok),
        }
    }
}

/// Rows out of heap order a page, on average, that a parallel scan's chunks read by key at most
/// (`parscan::DisplacedFill`): one costs about as much as thirty rows put in order (`placed`).
const DISPLACED_A_PAGE: usize = 2;

/// The pages of a table whose rows a scan on its own thread holds to put them in heap order, at
/// most (16 MB): of a bigger one only the rows out of place are held (`next_heap_ordered`).
const PLACED_PAGES: u32 = 2048;

/// Scans whose rows `ScanNode::place_rows` put in heap order (tests).
pub static HEAP_ORDER_PLACED: crate::counter::Counter = crate::counter::Counter::new();

/// What a scan's rows count in the cumulative statistics (`pgstat`).
enum StatTarget {
    Off,
    /// A dense bitmap scan's (`dense_bitmap_scan`): its bitmap index scans' counts, taken as
    /// it begins; its rows count nothing.
    Dense(Box<DenseCounts>),
    /// A sequential scan of the table: tuples returned.
    Seq(u32),
    /// An index scan: the index's tuples returned and heap tuples fetched.
    Index(u32),
    /// A bitmap heap scan: the table's heap tuples fetched.
    Fetched(u32),
}

/// A dense bitmap scan's counts (`StatTarget::Dense`): per index scan its oid, the entries it
/// returned and whether its scan is counted here (not by its plan's start, `bitmap_at_init`),
/// and the table's heap tuples fetched.
struct DenseCounts {
    indexes: Vec<(u32, i64, bool)>,
    table: u32,
    fetched: i64,
}

impl DenseCounts {
    fn count(&self, ctx: &ExecCtx) {
        for &(ix, rows, scan) in &self.indexes {
            if scan {
                super::pgstat::count_index_scan(ctx, ix);
            }
            super::pgstat::count_returned(ctx, ix, rows);
            super::pgstat::count_blocks(ctx, ix, 1);
        }
        super::pgstat::count_fetched(ctx, self.table, self.fetched);
    }
}

/// Entries a skip scan reads past what it wants before it seeks instead: a few distinct
/// values close together are cheaper read through than sought.
const SKIP_READS: usize = 8;

/// A btree skip scan's place (`IndexBounds::skip`, PostgreSQL 18's skip arrays): within
/// each of the scan's ranges, the entries of each distinct value of the first key columns
/// that the bounds on the columns after hold for.
struct Skip {
    scan: crate::sql::plan::SkipScan,
    /// The range being read, the key prefix of the distinct value last met, and its ranges
    /// not passed yet (in the scan's direction).
    main: (Vec<u8>, Vec<u8>),
    pre: Option<Vec<u8>>,
    targets: std::collections::VecDeque<(Vec<u8>, Vec<u8>)>,
    /// Entries read since the last one taken or sought.
    misses: usize,
    /// A key it couldn't take apart: every entry from there on is taken.
    plain: bool,
}

enum SkipStep {
    Take,
    Pass,
    /// Read this range next instead.
    Seek(Vec<u8>, Vec<u8>),
}

impl Skip {
    /// The length of entry key `k`'s prefix up to the skipped columns' end.
    fn prefix_len(&self, k: &[u8], ix: &Index) -> Option<usize> {
        let mut pos = 8;
        for (i, ty) in self.scan.cols.iter().enumerate() {
            crate::storage::keys::decode_index_value(k, &mut pos, ty, ix.columns.get(i)?.desc)?;
        }
        Some(pos)
    }

    /// What to do with entry `k`.
    fn step(&mut self, k: &[u8], ix: &Index, rev: bool, ctx: &ExecCtx) -> Result<SkipStep> {
        if !self.pre.as_ref().is_some_and(|p| k.starts_with(p)) {
            let Some(n) = self.prefix_len(k, ix) else {
                self.plain = true;
                return Ok(SkipStep::Take);
            };
            let pre = k[..n].to_vec();
            let (s, e) = &self.main;
            let mut t: Vec<(Vec<u8>, Vec<u8>)> = ranges_from(ix, &self.scan.bounds, pre.clone(), self.scan.cols.len(), ctx)?
                .into_iter()
                .map(|(a, b)| (a.max(s.clone()), b.min(e.clone())))
                .filter(|(a, b)| a < b)
                .collect();
            if rev {
                t.reverse();
            }
            self.targets = t.into();
            self.pre = Some(pre);
            self.misses = 0;
        }
        let k = k.to_vec();
        // Past a target in the scan's direction: done with it.
        while self.targets.front().is_some_and(|(a, b)| if rev { k < *a } else { k >= *b }) {
            self.targets.pop_front();
        }
        let seek = match self.targets.front() {
            Some((a, b)) if k >= *a && k < *b => {
                self.misses = 0;
                return Ok(SkipStep::Take);
            }
            // (Short of the next target: to its start, or going backward its end.)
            Some((a, b)) => if rev { (self.main.0.clone(), b.clone()) } else { (a.clone(), self.main.1.clone()) },
            // (Past every one: to the next distinct value.)
            None => {
                let pre = self.pre.as_ref().expect("a distinct value");
                if rev { (self.main.0.clone(), pre.clone()) } else { (prefix_end(pre), self.main.1.clone()) }
            }
        };
        self.misses += 1;
        if self.misses <= SKIP_READS {
            return Ok(SkipStep::Pass);
        }
        self.misses = 0;
        Ok(SkipStep::Seek(seek.0, seek.1))
    }
}

/// The entries of `[start, end)` a skip scan of `ix` reads (a bitmap index scan's).
fn skip_entries(ix: &Index, scan: &crate::sql::plan::SkipScan, start: &[u8], end: &[u8], ctx: &ExecCtx) -> Result<Vec<(Vec<u8>, bytes::Bytes)>> {
    let mut sk = Skip { scan: scan.clone(), main: (start.to_vec(), end.to_vec()), pre: None, targets: Default::default(), misses: 0, plain: false };
    let open = |a: &[u8], b: &[u8]| {
        let txn = ctx.txn.borrow();
        match ctx.snapshot().as_deref() {
            Some(sn) => txn.scan_snap(a, b, sn),
            None => txn.scan(a, b),
        }
    };
    let mut it = open(start, end);
    let mut out = Vec::new();
    while let Some(r) = it.next() {
        let (k, v) = r?;
        match if sk.plain { SkipStep::Take } else { sk.step(&k, ix, false, ctx)? } {
            SkipStep::Take => out.push((k, v)),
            SkipStep::Pass => {}
            SkipStep::Seek(a, b) => it = open(&a, &b),
        }
    }
    Ok(out)
}

/// The table columns a heap fetch's rows are read for: those decoded (`need`, which the
/// nodes above name: no scan of theirs reads others), a projection's (`pick` offers them as
/// stored) and the filter's. A column block's rows (storage format 5) are made of these
/// alone, the others NULL. None (whole rows): a row lock or DML's rows, a table whose rows go
/// out whole (`sizing::tracked`, `emit`), no `need` known.
#[cold]
#[inline(never)]
fn read_mask(p: &ScanPlan, need: Option<&[bool]>, proj: Option<&[u32]>, other: bool) -> Option<Arc<[bool]>> {
    if other || p.mark.is_some() || p.sys || super::sizing::tracked(p.table.oid) {
        return None;
    }
    let mut mask = need?.to_vec();
    mask.resize(p.table.columns.len(), false);
    for &c in proj.unwrap_or_default() {
        *mask.get_mut(c as usize)? = true;
    }
    if let Some(f) = &p.filter
        && !super::need::mark(f, &mut mask)
    {
        return None;
    }
    Some(Arc::from(mask))
}

struct ScanNode {
    /// The plan's address (EXPLAIN ANALYZE counts filtered rows by it).
    key: usize,
    /// The table columns decoded (`scan_need`; None: all).
    need: Option<Rc<[bool]>>,
    /// Of those, the ones the nodes above read (before the filter's were added; None: not
    /// known): a row the filter passed in place needs no others (`Decode::late`).
    above: Option<Rc<[bool]>>,
    stat: StatTarget,
    plan: super::planref::PlanRef<ScanPlan>,
    /// Its ranges, and whether it has begun (`Phase`): their bounds read with `begin` only.
    phase: Phase,
    cur_range: usize,
    iter: Option<StoreIter>,
    /// The rows `iter` gave and the plain path hasn't returned yet, by reference into the
    /// store's blocks (`TxnScan::fill_batch`; `refill`), `rb_max` at a time.
    rb: crate::storage::batch::RowBatch,
    rb_max: u32,
    /// `rb`'s row at its cursor was handed out by reference (`next_plain`): passed at the
    /// next call.
    held: bool,
    /// A row `next_raw_ref` handed out owned (the paths that don't read through `rb`).
    one: Option<(Vec<u8>, bytes::Bytes)>,
    /// The heap blocks of the rows `pass_run` passed last without pruning them (under heap
    /// order), for the caller to prune as it reaches them.
    run_blocks: Vec<u32>,
    /// A heap-order scan of rows not stored in heap order, streamed (`heaporder`), once
    /// started; `hstream_tried`: decided whether it can be.
    hstream: Option<Box<super::heaporder::Stream>>,
    hstream_tried: bool,
    /// count(*)'s rows, whose order nothing observes: a heap-order scan reads them as
    /// stored (`count_rest`).
    any_order: bool,
    /// A btree skip scan (`IndexBounds::skip`): which entries of its ranges it reads.
    skip: Option<Box<Skip>>,
    /// A backward index scan: its ranges (last first) read in descending key order.
    rev: bool,
    /// A btree index scan's LP_DEAD marks, made as it passes the entries.
    kills: Option<super::sizing::Kills>,
    secondary: bool,
    emitted: usize,
    /// `WHERE CURRENT OF`: the one key wanted.
    only: Option<Vec<u8>>,
    sample: Option<Sampler>,
    /// A bitmap heap scan: the data keys of the rows to read.
    keys: Option<Keys>,
    /// An index-only scan under EXPLAIN ANALYZE: count the heap fetches.
    ios: bool,
    /// Its index's entries in the scanned ranges, when the index is modelled: the heap
    /// fetches are those of the entries it passes, the dead rows' too (each entry not yet
    /// LP_DEAD on a page not all-visible).
    ios_entries: Option<IosEntries>,
    /// Rows come out in heap (TID) order, as Postgres reads its pages: a sequential
    /// scan's, and an index scan's runs of equal keys (btree keys end in the heap TID).
    tid_order: bool,
    /// A sequential scan's rows, read and put in heap order.
    sorted: Option<std::vec::IntoIter<(Vec<u8>, bytes::Bytes)>>,
    /// A sequential scan of a table whose heap isn't modelled: rows in storage order.
    streamed: bool,
    /// A sequential scan of a modelled heap: whether its rows are stored in heap order
    /// (`Heap::in_key_order`), so they're read as they're asked for (None: not decided).
    in_order: Option<bool>,
    /// `prefilter_mask`, once decided.
    prefilter: Option<Option<Rc<[bool]>>>,
    /// A plain scan's rows are read as stored (`TxnScan::raw`): the out-of-line values of
    /// the columns decoded come from here, read for the rows the filter keeps.
    toast: Option<std::cell::RefCell<crate::txn::toast::Reader>>,
    /// The columns the filter reads (`external_prefilter`), once decided.
    filter_cols: Option<Option<Rc<[bool]>>>,
    /// A plain sequential scan's rows read in place, as the parallel workers read them
    /// (`lazy_scan`), once decided.
    lazy: Option<Option<Box<LazyScan>>>,
    /// The filter's kernel, run over a row made before `eval` (an index scan's rows: their
    /// conditions checked again), once compiled; None inside: it has none.
    kfilter: Option<Option<(super::kernel::K, Option<super::kernel::StoredCmps>)>>,
    /// The filter is exactly the index conditions the scan's key range applies
    /// (`filter_implied`): not checked again on the rows it returns.
    implied: bool,
    /// Else, where the key range applies some of its conjuncts exactly, the others: what
    /// the rows are checked against (`filter_rest_plan`; at the statement's snapshot, as
    /// `implied`).
    rest: Option<Rc<Expr>>,
    /// The table columns its rows are made of, in order, for a projection above
    /// (`Node::project_columns`; None: the table's row).
    proj: Option<Box<[u32]>>,
    /// An index scan's entries read a batch at a time (`next_indexed`).
    erb: crate::storage::batch::RowBatch,
    /// The last range's store iterator once it ended, for the next range to read on with
    /// (`Txn::reseek_snap`) instead of a new one.
    spare: Option<StoreIter>,
    /// This execution's point probe (`probe_point`).
    probe: Probe,
    /// What the plan alone decides of `implied`, `point` and `rest` (`filter_implied_plan`,
    /// `unique_point_plan`, `filter_rest_plan`), asked once for the node's restarts.
    plan_decided: Option<(bool, bool, Option<Rc<Expr>>)>,
    /// The table's rows read for a few keys at a time (`fetch_kept`): one scan kept and
    /// sought from key to key, its sources staying in their blocks.
    fscan: Option<Box<TxnScan>>,
    /// Calls of `fetch_kept` so far: the first fetch is a lookup; a kept scan only pays once
    /// the scan fetches again (a rescan, more entries).
    fetch_calls: u32,
    /// Dense fetches' raw scan of the table's rows, kept from batch to batch (`fetch_dense`).
    dscan: Option<Box<TxnScan>>,
    /// `fetch_mask`, once worked out.
    fmask: Option<Option<Arc<[bool]>>>,
    /// Whether `next` makes this scan's rows itself, without `emit` (`plain_rows`), once
    /// worked out.
    plain: Option<bool>,
    /// How `next` makes this scan's rows (`NEXT_UNDECIDED`, `NEXT_ROWS`, `NEXT_IOS`): decided
    /// at its first row (and again after a rescan or a park), so that a scan of any other kind
    /// pays one byte's test a row, the one its first-row test was.
    next_mode: u8,
    /// An index-only scan's projected columns: for each index column the place in the
    /// projection's row (`u32::MAX`: not asked for), and how many index columns to decode
    /// (`ios_slots`; agent 352's review). Made when `proj` or `ios_cols` is set.
    ios_slots: Option<(Box<[u32]>, usize)>,
    /// A table past the heap model, while `next_plain_ios` reads a batch of entries: whether
    /// its rows are heap fetches (`ios_location`'s answer for every row of such a table).
    ios_est: Option<bool>,
    /// The columns its bitmap's kept rows were made of at least (`run_bitmap`, `recheck_cols`):
    /// the debug build checks, as it hands the first of them out, that every column the scan
    /// reads then is one of them.
    #[cfg(debug_assertions)]
    kept_cols: Option<Arc<[bool]>>,
    /// A secondary scan's rows for the entries in `erb` (`next_secondary_ref`): where in
    /// `rb` each entry's row is (`NO_ROW`: none visible), and the next entry to hand out.
    erow: Vec<u32>,
    epos: usize,
    /// Its entries go `next_raw`'s way, owned (`next_secondary_ref` met a batch whose rows
    /// aren't close together).
    owned: bool,
    /// Such a scan read by worker threads (`parscan`), once decided (`par_tried`).
    par: Option<super::parscan::ParScan>,
    par_tried: bool,
    /// What is left to read of the range being read, when it is read in parts (`seek`), and
    /// how many of the transaction's writes the next part may hold.
    range_rest: Option<(Vec<u8>, Vec<u8>)>,
    part_writes: u32,
    /// The rows a LIMIT or a sub-select right above reads of it (`ExecCtx::scan_bound`).
    bound: Option<usize>,
    /// The range is one key of a unique index (`unique_point`): at most one row of it is
    /// visible, so the scan reads its entries one at a time, ends at that row and takes no
    /// workers.
    point: bool,
    /// An index scan's run of rows with equal keys, in heap order.
    run: std::collections::VecDeque<(Vec<u8>, bytes::Bytes)>,
    /// The index entry that ended the last run (it starts the next).
    pending: Option<(Vec<u8>, Vec<u8>, bytes::Bytes)>,
    /// No two entries the scan reads at a snapshot have one key (`distinct_entries`): a run of
    /// equal keys is never looked for.
    distinct: bool,
    /// A sequential scan: each sorted row's heap block, the next page to prune and the
    /// table's pages when the scan started.
    blocks: std::collections::VecDeque<Option<u32>>,
    prune_next: u32,
    /// Past the exact model, follow the page of each row the scan
    /// reaches. Absent for a heap without any retired versions.
    est_prune: Option<super::sizing::EstPrune>,
    nblocks: Option<u32>,
    /// An index or bitmap heap scan's fetches noted for the heap model (pruning on reaching
    /// another page), once made; None inside: the heap isn't modelled.
    fetcher: Option<Option<super::sizing::Fetcher>>,
    /// Index entries (entry key, data key) with their rows, fetched ahead a batch at a
    /// time (`fetch_rows`); a bitmap heap scan's have an empty entry key.
    fetched: std::collections::VecDeque<(Vec<u8>, Vec<u8>, Option<bytes::Bytes>)>,
    /// How many to fetch next: a few at first (a LIMIT may want one), more as the scan
    /// goes on.
    batch: u32,
    /// An index-only scan answered from its entries (`index_only_columns`): each index
    /// column's table column, type and direction. The rows aren't fetched; the entry key
    /// stands in for the row's bytes.
    ios_cols: Option<Vec<(usize, crate::types::DataType, bool)>>,
    /// An ordered scan of an index of a native access method (`ext::index_am`): the rows in
    /// its order.
    am: Option<Box<crate::ext::index_am::ScanState>>,
    /// A dense bitmap heap scan's row keys (`dense_bitmap_scan`): its parallel chunks pass
    /// over the rows of other keys unread (`KeyedFill`).
    keyset: Option<Arc<super::parscan::KeySet>>,
    /// A modelled heap's index-only scan read in parallel (`start_parallel_index`): what its
    /// chunks fetched and reclaimed (`sizing::IosVis`), counted at its end.
    ios_vis: Option<Arc<super::sizing::IosCounts>>,
}

/// Index scans rescanned in place (`ScanNode::rescan_index`), for tests.
#[doc(hidden)]
pub static INDEX_RESCANS: crate::counter::Counter = crate::counter::Counter::new();

/// `ScanNode::next_mode`: not decided yet (its first row, or after a rescan or a park).
const NEXT_UNDECIDED: u8 = 0;
/// `ScanNode::next_mode`: rows by `next`'s loop (`next_raw_ref`, `plain_rows`, `emit`).
const NEXT_ROWS: u8 = 1;
/// `ScanNode::next_mode`: an index-only scan's rows made from its entries where they lie
/// (`next_plain_ios`).
const NEXT_IOS: u8 = 2;

/// An index-only scan's index columns `cols` against the projection's columns `proj`: each
/// column's place in the projection's row (`u32::MAX`: not asked for), and how many index
/// columns to decode (up to the last asked for).
fn ios_slots_of(cols: &[(usize, crate::types::DataType, bool)], proj: &[u32]) -> (Box<[u32]>, usize) {
    let slots: Box<[u32]> = cols
        .iter()
        .map(|c| proj.iter().position(|&p| p as usize == c.0).map_or(u32::MAX, |i| i as u32))
        .collect();
    let read = slots.iter().rposition(|&s| s != u32::MAX).map_or(0, |i| i + 1);
    (slots, read)
}

/// Rows a sequential scan passed over unmade for an OFFSET (`ScanNode::skip_rows`; tests).
#[doc(hidden)]
pub static SEQ_SKIPPED: crate::counter::Counter = crate::counter::Counter::new();

/// Batches of entries an index-only scan made its rows from where they lie
/// (`ScanNode::next_plain_ios`; tests: that the path ran).
#[doc(hidden)]
pub static IOS_PLAIN_BATCHES: crate::counter::Counter = crate::counter::Counter::new();

/// Index-only scans that made their rows of the columns a projection above reads alone
/// (`ScanNode::project_columns`, `ios_row`; tests).
#[doc(hidden)]
pub static IOS_PROJECTED: crate::counter::Counter = crate::counter::Counter::new();

/// Sequential scans that made their rows of the columns a projection above reads alone
/// (`ScanNode::project_columns`; tests: that the path ran).
#[doc(hidden)]
pub static SEQ_PROJECTED: crate::counter::Counter = crate::counter::Counter::new();

/// Unique keys' scans read by their probe (`ScanNode::point_probe`), for tests.
#[doc(hidden)]
pub static POINT_PICKS: crate::counter::Counter = crate::counter::Counter::new();

/// Rows index-only scans made from index entries alone (`ScanNode::index_row`), for tests.
#[doc(hidden)]
pub static ROWS_FROM_INDEX_ENTRIES: crate::counter::Counter = crate::counter::Counter::new();

/// Filter conjuncts a partial index's predicate implies that scans left out (`pred_reduced`), for
/// tests.
#[doc(hidden)]
pub static PRED_IMPLIED_LEFT_OUT: crate::counter::Counter = crate::counter::Counter::new();

/// `s` without the filter conjuncts its partial index's predicate implies (`ScanPlan::
/// pred_implied`, found by planning for this index): PostgreSQL's plan leaves them out
/// (create_indexscan_plan), so they're never evaluated, and an index-only scan's rows can come
/// from its entries (`index_only_columns_of` reads the filter left). None: nothing to leave out,
/// the plan's index not the one they were found for (a pass that chose again), or a target of an
/// UPDATE, DELETE, row lock or WHERE CURRENT OF, whose quals are rechecked on the row's newest
/// version. A conjunct a later pass rewrote matches none of them and is evaluated.
fn pred_reduced(s: &ScanPlan) -> Option<ScanPlan> {
    let (oid, implied) = &**s.pred_implied.as_ref()?;
    let (ix, _) = s.index.as_ref()?;
    // (Only where the scan reads the index's entries. A GiST or SP-GiST index's may read every row
    // of the table, those the index leaves out too: `search`.)
    if ix.oid != *oid || !reads_entries(ix) || s.mark.is_some() || s.with_key || s.current_of.is_some() {
        return None;
    }
    let all = conjuncts(s.filter.as_ref()?);
    let mut keep: Vec<Expr> = all.iter().filter(|c| !implied.iter().any(|i| i.same_as(c))).map(|c| (*c).clone()).collect();
    if keep.len() == all.len() {
        return None;
    }
    PRED_IMPLIED_LEFT_OUT.fetch_add((all.len() - keep.len()) as u64, std::sync::atomic::Ordering::Relaxed);
    let filter = match keep.len() {
        0 => None,
        1 => keep.pop(),
        _ => Some(Expr::And(keep)),
    };
    Some(ScanPlan { filter, ..s.clone() })
}

/// Index entries a dense fetch matched to rows of column blocks left unmade
/// (`ScanNode::fetch_dense_cols`, storage format 5), for tests.
#[doc(hidden)]
pub static DENSE_COL_ROWS: crate::counter::Counter = crate::counter::Counter::new();

/// Most rows (and their bytes) a heap-order scan holds from its first read of a range,
/// returning them from there instead of reading it again (`next_heap_ordered`).
const HELD_ROWS: usize = 1024;
const HELD_BYTES: usize = 256 << 10;

/// Heap-order scans streamed (`ScanNode::next_heap_ordered`), and the displaced rows they
/// held, for tests.
#[doc(hidden)]
pub static HEAP_ORDER_STREAMED: crate::counter::Counter = crate::counter::Counter::new();
#[doc(hidden)]
pub static HEAP_ORDER_HELD: crate::counter::Counter = crate::counter::Counter::new();
/// Held passes over a kept hot range with the filter's rejects left there (`open_kept`).
#[doc(hidden)]
pub static HEAP_ORDER_KEPT: crate::counter::Counter = crate::counter::Counter::new();

/// The index columns (table column, type, direction) a bitmap's quals can be checked on
/// from the index entries alone: a btree's plain columns of the types `index_only_columns`
/// reads back, under its conditions, with quals reading nothing else. A numeric's key gives
/// its value back without its display scale: only for quals that compare it (`compares`).
fn entry_columns(
    t: &Table,
    ix: &crate::catalog::Index,
    b: &crate::sql::plan::IndexBounds,
    quals: &[crate::sql::plan::IndexQual],
    ctx: &ExecCtx,
) -> Option<Vec<(usize, crate::types::DataType, bool)>> {
    use crate::catalog::IndexKey;
    use crate::types::DataType as T;
    if !reads_entries(ix)
        || ix.method != "btree"
        || !ix.include.is_empty()
        || b.colls.iter().flatten().any(|k| !k.trims_only())
        || super::sizing::tracked(t.oid)
        || predicate_locked(t, ctx)
    {
        return None;
    }
    let cols: Vec<_> = ix
        .columns
        .iter()
        .enumerate()
        .map(|(j, c)| {
            let IndexKey::Column(i) = c.key else { return None };
            let ty = t.columns.get(i)?.ty.clone();
            if matches!(ty, T::Bpchar(m) if m < 5) && b.colls.get(j).is_some_and(Option::is_some) {
                return None;
            }
            matches!(
                ty,
                T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Oid | T::Date | T::Timestamp(_) | T::Timestamptz(_) | T::Uuid
                    | T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Numeric(_)
            )
            .then_some((i, ty, c.desc))
        })
        .collect::<Option<_>>()?;
    let mut read = Vec::new();
    for q in quals {
        if !super::need::mark(&q.orig, &mut read) || !compares(t, &q.orig) {
            return None;
        }
    }
    let ok = read.iter().enumerate().all(|(i, &r)| !r || cols.iter().any(|c| c.0 == i));
    ok.then_some(cols)
}

/// Whether condition `e` of a bitmap reads `t`'s numeric columns only to compare them, which
/// their display scale has no say in.
fn compares(t: &Table, e: &Expr) -> bool {
    let numeric = |e: &Expr| matches!(e, Expr::Col(i, _) if matches!(t.columns.get(*i).map(|c| &c.ty), Some(crate::types::DataType::Numeric(_))));
    let free = |e: &Expr| {
        let mut free = true;
        e.walk(&mut |x| free &= !numeric(x));
        free
    };
    let side = |e: &Expr| numeric(e) || free(e);
    match e {
        Expr::Call(def, args, _) if crate::sql::func::ops::cmp_op(def.imp).is_some() => args.iter().all(side),
        Expr::ArrayOp { left, right, op, .. } if crate::sql::func::ops::cmp_op(op.imp).is_some() => side(left) && side(right),
        Expr::InList(x, list, _) => side(x) && list.iter().all(|(item, eq)| side(item) && crate::sql::func::ops::cmp_op(eq.imp).is_some()),
        Expr::IsNull(x, _) => side(x),
        e => free(e),
    }
}

/// The values of index entry `entry` (`entry_columns`) put in their columns of `row` (a
/// row of the table's width; its other columns left as they are, NULL where nothing else
/// is put); where they end in it, None when one doesn't decode.
fn entry_into(row: &mut [Value], cols: &[(usize, crate::types::DataType, bool)], entry: &[u8]) -> Option<usize> {
    // (Past the table and index ids.)
    let mut pos = 8;
    for (col, ty, desc) in cols {
        row[*col] = match ty {
            crate::types::DataType::Numeric(_) => crate::storage::keys::decode_numeric_key(entry, &mut pos, *desc)?,
            ty => crate::storage::keys::decode_index_value(entry, &mut pos, ty, *desc)?,
        };
    }
    Some(pos)
}

/// An index-only scan whose rows can come from the index entries alone: a btree's over
/// plain columns of types whose key encoding gives the value back (`decode_index_value`),
/// with no INCLUDE columns, row marks or system columns, of a table that never stored a
/// compressed or out-of-line value (whose reads aren't tracked). An entry visible to the
/// snapshot points at a row version visible to it (both are written in one commit, and a
/// row's entries go as it does), so the row isn't read: the planner asked for nothing
/// outside the index, as Postgres's index-only scans do. A modelled heap's too: each row is
/// taken through the model as before (`emit`: a heap fetch only where its page isn't
/// all-visible, the page reached and pruned), and a run of equal keys keeps its heap order
/// wherever that can be seen (`ios_any_order`).
fn index_only_columns(s: &ScanPlan, ctx: &ExecCtx) -> Option<Vec<(usize, crate::types::DataType, bool)>> {
    index_only_columns_of(s, true, ctx)
}

/// `index_only_columns`; `modelled`: of a table whose heap is modelled too (for
/// `start_parallel_index`, whose chunks take each entry through the model: `sizing::IosVis`).
fn index_only_columns_of(s: &ScanPlan, modelled: bool, ctx: &ExecCtx) -> Option<Vec<(usize, crate::types::DataType, bool)>> {
    use crate::catalog::IndexKey;
    use crate::types::DataType as T;
    let (ix, b) = s.index.as_ref()?;
    if !matches!(s.access, Access::Index { only: true, .. })
        || ix.method != "btree"
        || !ix.include.is_empty()
        // (Keys under a collation's sort keys don't give their strings back; a bpchar key
        // without its trailing spaces gives a char(n)'s back, padded: below.)
        || b.colls.iter().flatten().any(|k| !k.trims_only())
        || s.mark.is_some()
        || s.sys
        || s.sample.is_some()
        || !(modelled || super::sizing::is_estimated(s.table.oid, &ctx.sess.db))
        || super::sizing::tracked(s.table.oid)
        // (SSI predicate-locks the heap tuples a scan fetches: `ssi_fetched`.)
        || predicate_locked(&s.table, ctx)
    {
        return None;
    }
    ix.columns
        .iter()
        .enumerate()
        .map(|(j, c)| {
            let IndexKey::Column(i) = c.key else { return None };
            let ty = s.table.columns.get(i)?.ty.clone();
            // (An unbounded bpchar's trailing spaces aren't in its key (index key format 4): its
            // rows are read, as stored.)
            if matches!(ty, T::Bpchar(m) if m < 5) && b.colls.get(j).is_some_and(Option::is_some) {
                return None;
            }
            matches!(
                ty,
                T::Bool
                    | T::Int2
                    | T::Int4
                    | T::Int8
                    | T::Oid
                    | T::Date
                    | T::Timestamp(_)
                    | T::Timestamptz(_)
                    | T::Uuid
                    | T::Text
                    | T::Varchar(_)
                    | T::Bpchar(_)
                    | T::Name
            )
            .then_some((i, ty, c.desc))
        })
        .collect::<Option<Vec<_>>>()
        // (A filter reading a column the index doesn't hold, one its partial index's predicate
        // implies (PostgreSQL drops it from the plan, `onek2_u2_prtl`'s `stringu1 < 'B'`): the rows
        // read for it, an entry's row having NULL there.)
        .filter(|cols| {
            s.filter.as_ref().is_none_or(|f| {
                super::need::of([f]).is_some_and(|need| need.iter().enumerate().all(|(i, &n)| !n || cols.iter().any(|c| c.0 == i)))
            })
        })
}

/// An index scan's heap fetches made together, from this many entries up to
/// `FETCH_BATCH_MAX` as the scan goes on (`next_batch`).
const FETCH_BATCH_MIN: usize = 4;
const FETCH_BATCH_MAX: usize = 128;

/// The fetch batch after one of `batch` entries: twice as many, or at once the rest of the
/// rows planning expects `plan` to return (up to its LIMIT), when that is more. A scan read
/// past its small first batch usually reads on to its end, and each batch costs a seek of
/// the table's rows on top of its rows.
fn next_batch(batch: usize, plan: &ScanPlan) -> usize {
    let rows = plan.limit.map_or(plan.est.1, |l| plan.est.1.min(l as f64));
    let rest = if rows.is_finite() && rows > 0.0 { (rows.ceil() as usize + 1).saturating_sub(batch) } else { 0 };
    (batch * 2).max(rest).min(FETCH_BATCH_MAX)
}

/// The first fetch batch of an index scan `s`: the rows planning expects it to return
/// (`next_batch`) when its bounds are constants, else `FETCH_BATCH_MIN`. A scan whose bounds
/// come from an outer row or a parameter (a nested loop's inner side, a correlated
/// subquery's) is run again and again, and may be wanted for its first row alone each time.
fn first_batch(s: &ScanPlan) -> usize {
    let fixed = |e: &crate::sql::expr::Expr| matches!(e, crate::sql::expr::Expr::Const(..));
    let constant = s.params.0.is_empty()
        && s.index.as_ref().is_some_and(|(_, b)| {
            b.skip.is_none()
                && b.eq.iter().all(fixed)
                && b.any.as_ref().is_none_or(fixed)
                && b.lower.as_ref().is_none_or(|l| fixed(&l.0))
                && b.upper.as_ref().is_none_or(|u| fixed(&u.0))
        });
    if constant { next_batch(0, s).max(FETCH_BATCH_MIN) } else { FETCH_BATCH_MIN }
}

/// A plain scan's rows read from storage together (`ScanNode::rb`), from this many up to
/// `RB_MAX` as the scan goes on (a LIMIT may want one).
const RB_MIN: usize = 16;
const RB_MAX: usize = 256;

/// The rows stored under `keys` (None: none visible), as the statement's snapshot sees
/// them, read together (`Txn::get_many_snap`). Without a statement snapshot, one at a time
/// through the transaction's writes as they are now.
pub(super) fn fetch_rows(keys: &[Vec<u8>], ctx: &ExecCtx) -> Result<Vec<Option<bytes::Bytes>>> {
    if let Some(rows) = fetch_dense(keys, false, None, ctx)? {
        return Ok(rows);
    }
    let txn = ctx.txn.borrow();
    match ctx.snapshot().as_deref() {
        Some(s) => get_sorted(&txn, keys, s, true),
        None => keys.iter().map(|k| txn.get(k)).collect(),
    }
}

/// Rows of a table read a batch at a time, so that no more than one batch is held of those that aren't wanted.
struct Batches<'a> {
    /// Ranges of data keys not read yet, the next one last.
    ranges: Vec<(Vec<u8>, Vec<u8>)>,
    /// Data keys not read yet, and how many of them to read next: fewer where the rows are big.
    keys: &'a [Vec<u8>],
    next: usize,
}

/// A batch's rows at most, and the bytes it ends at.
const BATCH_ROWS: usize = 1024;
const BATCH_BYTES: usize = 4 << 20;

impl<'a> Batches<'a> {
    fn ranges(mut ranges: Vec<(Vec<u8>, Vec<u8>)>, keys: &'a [Vec<u8>]) -> Batches<'a> {
        ranges.reverse();
        Batches { ranges, keys, next: 64 }
    }

    /// Every row of `t`.
    fn table(t: &Table) -> Batches<'a> {
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        Batches::ranges(vec![(start, end)], &[])
    }

    fn keys(keys: &'a [Vec<u8>]) -> Batches<'a> {
        Batches::ranges(Vec::new(), keys)
    }

    /// The next rows (None: all are read), as the statement's snapshot sees them.
    fn read(&mut self, ctx: &ExecCtx) -> Result<Option<Vec<(Vec<u8>, bytes::Bytes)>>> {
        while let Some((from, end)) = self.ranges.last_mut() {
            let (mut out, mut bytes) = (Vec::new(), 0);
            let txn = ctx.txn.borrow();
            let mut it = match ctx.snapshot().as_deref() {
                Some(sn) => txn.scan_snap(from, end, sn),
                None => txn.scan(from, end),
            };
            let more = loop {
                if out.len() == BATCH_ROWS || bytes > BATCH_BYTES {
                    break true;
                }
                let Some(r) = it.next() else { break false };
                let r: (Vec<u8>, bytes::Bytes) = r?;
                bytes += r.0.len() + r.1.len();
                out.push(r);
            };
            drop(it);
            drop(txn);
            match out.last() {
                // (On from just past the last key read.)
                Some((last, _)) if more => {
                    *from = last.clone();
                    from.push(0);
                }
                _ => drop(self.ranges.pop()),
            }
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
        if self.keys.is_empty() {
            return Ok(None);
        }
        let (part, rest) = self.keys.split_at(self.next.min(self.keys.len()));
        self.keys = rest;
        let out: Vec<_> = part.iter().cloned().zip(fetch_rows(part, ctx)?).filter_map(|(k, r)| Some((k, r?))).collect();
        match out.iter().map(|r| r.1.len()).sum::<usize>() {
            n if n > BATCH_BYTES => self.next = (self.next / 2).max(8),
            n if n < BATCH_BYTES / 4 => self.next = (self.next * 2).min(BATCH_ROWS),
            _ => {}
        }
        Ok(Some(out))
    }
}

/// `fetch_rows` for a reader of the columns `cols` marks alone: rows of column blocks (storage
/// format 5) are made of those, the others NULL (`Txn::get_sorted_snap_cols`).
fn fetch_rows_cols(keys: &[Vec<u8>], cols: &[bool], ctx: &ExecCtx) -> Result<Vec<Option<bytes::Bytes>>> {
    if let Some(rows) = fetch_dense(keys, false, None, ctx)? {
        return Ok(rows);
    }
    let txn = ctx.txn.borrow();
    match ctx.snapshot().as_deref() {
        Some(s) if keys.windows(2).all(|w| w[0] < w[1]) => txn.get_sorted_snap_cols(keys, s, cols),
        Some(s) => txn.get_many_snap(keys, s),
        None => keys.iter().map(|k| txn.get(k)).collect(),
    }
}

/// `get_many_snap` (`resolve`) or `get_many_snap_raw` of `keys`: ascending ones as a sorted
/// batch of reads (`Txn::get_sorted_snap`, the store's multi-get) instead of a lookup each.
fn get_sorted(txn: &crate::txn::Txn, keys: &[Vec<u8>], s: &crate::txn::Snap, resolve: bool) -> Result<Vec<Option<bytes::Bytes>>> {
    if keys.len() < 2 || !keys.windows(2).all(|w| w[0] < w[1]) {
        return match resolve {
            true => txn.get_many_snap(keys, s),
            false => txn.get_many_snap_raw(keys, s),
        };
    }
    txn.get_sorted_snap(keys, s, resolve)
}

/// `ScanNode::erow` of an entry without a visible row.
const NO_ROW: u32 = u32::MAX;

/// An index entry's key columns' part of its key (the entry key is the key columns, then the
/// data key's suffix: its value).
fn entry_prefix(erb: &crate::storage::batch::RowBatch, i: usize) -> &[u8] {
    let k = erb.key(i);
    &k[..k.len().saturating_sub(erb.value_len(i).saturating_sub(8))]
}

/// `fetch_dense`'s keys (`n` of them, `key(i)`): ascending keys of one integer key column
/// of one table, mostly the rows between the first and the last; enough of them that a range
/// read costs no more than their lookups (as stored, a batch at a time: `raw`, fewer).
pub(super) fn dense_keys<'a>(n: usize, key: impl Fn(usize) -> &'a [u8], raw: bool) -> bool {
    let id = |k: &[u8]| -> Option<i64> {
        let mut pos = 8;
        match crate::storage::keys::decode_index_value(k, &mut pos, &crate::types::DataType::Int8, false)? {
            Value::Int8(v) if pos == k.len() => Some(v),
            _ => None,
        }
    };
    if n < if raw { 4 } else { 16 } {
        return false;
    }
    let (first, last) = (key(0), key(n - 1));
    if first[..8.min(first.len())] != last[..8.min(last.len())] || !(1..n).all(|i| key(i - 1) < key(i)) {
        return false;
    }
    let (Some(a), Some(b)) = (id(first), id(last)) else { return false };
    // (Mostly the rows between: every other one at most.)
    (b as i128 - a as i128) < 2 * n as i128
}

/// `fetch_rows` of ascending keys of one integer key column (a rowid table's, or an integer
/// primary key's) close together, as an index's entries in its table's own order fetch them
/// (an index made after its table's rows, a bulk load's): one range read, its rows matched
/// to the keys, instead of a lookup each. None: not such keys. `raw`: read as stored, a batch
/// at a time; None also when a row has values stored out of line (`fetch_rows` puts them
/// back). `kept`: a raw read's scan, kept from call to call (`ScanNode::dscan`) and sought on
/// to each call's range.
fn fetch_dense(keys: &[Vec<u8>], raw: bool, kept: Option<&mut Option<Box<TxnScan>>>, ctx: &ExecCtx) -> Result<Option<Vec<Option<bytes::Bytes>>>> {
    if !dense_keys(keys.len(), |i| &keys[i], raw) {
        return Ok(None);
    }
    let (first, last) = (&keys[0], &keys[keys.len() - 1]);
    let end = prefix_end(last);
    let txn = ctx.txn.borrow();
    let snap = ctx.snapshot();
    let mut out = Vec::with_capacity(keys.len());
    let mut want = keys.iter().peekable();
    if raw {
        // (Rows as stored, a batch at a time by reference: no key made per row. The scan of
        // the last call read on over this one's range when it can be: `kept`.)
        let mut kept = kept;
        let reused = match (kept.as_deref_mut(), snap.as_deref()) {
            (Some(k), Some(s)) => k.take().and_then(|mut it| txn.reseek_snap(&mut it, first, &end, s).then_some(it)),
            _ => None,
        };
        let mut it = match reused {
            Some(it) => it,
            None => Box::new(match snap.as_deref() {
                Some(s) => txn.scan_snap(first, &end, s),
                None => txn.scan(first, &end),
            }.raw()),
        };
        let mut b = crate::storage::batch::RowBatch::default();
        let mut external = false;
        'fill: while want.peek().is_some() {
            b.clear();
            it.fill_batch(&mut b, keys.len() - out.len())?;
            if b.is_empty() {
                break;
            }
            for i in 0..b.len() {
                let k = b.get(i).0;
                while want.next_if(|w| w.as_slice() < k).is_some() {
                    out.push(None);
                }
                if want.next_if(|w| w.as_slice() == k).is_some() {
                    // (A row with values stored out of line: they're put back after all.)
                    if crate::storage::toast::has_external(b.get(i).1) {
                        external = true;
                        break 'fill;
                    }
                    out.push(Some(b.value_bytes(i)));
                }
                if want.peek().is_none() {
                    break;
                }
            }
        }
        if let (Some(k), true) = (kept, snap.is_some()) {
            *k = Some(it);
        }
        if external {
            return Ok(None);
        }
        out.resize(keys.len(), None);
        return Ok(Some(out));
    }
    let it = match snap.as_deref() {
        Some(s) => txn.scan_snap(first, &end, s),
        None => txn.scan(first, &end),
    };
    for r in it {
        let (k, v) = r?;
        while want.next_if(|w| w.as_slice() < k.as_slice()).is_some() {
            out.push(None);
        }
        if want.next_if(|w| w.as_slice() == k.as_slice()).is_some() {
            out.push(Some(v));
        }
        if want.peek().is_none() {
            break;
        }
    }
    out.resize(keys.len(), None);
    Ok(Some(out))
}

/// TABLESAMPLE: keeps a row when the hash of its key (or, for SYSTEM, of its group of
/// rows) with the seed falls below the cutoff, so a REPEATABLE seed gives the same sample.
struct Sampler {
    cutoff: u64,
    seed: u32,
    /// SYSTEM samples whole groups of rows, as Postgres samples whole pages.
    system: bool,
    row: u64,
    /// tsm_system_rows / tsm_system_time: every row until the limit.
    limit: Option<SampleLimit>,
}

/// What ends an extension method's sample: a row count (system_rows), or a time
/// (system_time: the milliseconds since the scan's first row was asked for).
enum SampleLimit {
    Rows(u64),
    Time(Option<std::time::Instant>, f64),
}

impl Sampler {
    fn new(ts: &crate::sql::plan::TableSample, ctx: &ExecCtx) -> Result<Self> {
        if matches!(ts.method, "system_rows" | "system_time") {
            let v = eval(&ts.percent, &[], ctx)?;
            if v.is_null() {
                return Err(Error::new(code::INVALID_TABLESAMPLE_ARGUMENT, "TABLESAMPLE parameter cannot be null"));
            }
            let limit = if ts.method == "system_rows" {
                let n = v.as_i64().unwrap_or(0);
                if n < 0 {
                    return Err(Error::new(code::INVALID_TABLESAMPLE_ARGUMENT, "sample size must not be negative"));
                }
                SampleLimit::Rows(n as u64)
            } else {
                let ms = v.as_f64().unwrap_or(f64::NAN);
                if ms.is_nan() || ms < 0.0 {
                    return Err(Error::new(
                        code::INVALID_TABLESAMPLE_ARGUMENT,
                        "sample collection time must not be negative",
                    ));
                }
                SampleLimit::Time(None, ms)
            };
            return Ok(Sampler { cutoff: 0, seed: 0, system: true, row: 0, limit: Some(limit) });
        }
        let percent = match eval(&ts.percent, &[], ctx)? {
            Value::Null => {
                return Err(Error::new(
                    code::INVALID_TABLESAMPLE_ARGUMENT,
                    "TABLESAMPLE parameter cannot be null",
                ));
            }
            v => v.as_f64().unwrap_or(f64::NAN),
        };
        let seed = match &ts.repeatable {
            Some(e) => match eval(e, &[], ctx)? {
                Value::Null => {
                    return Err(Error::new(
                        code::INVALID_TABLESAMPLE_REPEAT,
                        "TABLESAMPLE REPEATABLE parameter cannot be null",
                    ));
                }
                // hashfloat8 of the seed.
                v => {
                    let f = v.as_f64().unwrap_or(0.0);
                    if f == 0.0 {
                        0
                    } else {
                        let f = if f.is_nan() { f64::NAN } else { f };
                        crate::types::hash::hash_bytes_extended(&f.to_le_bytes(), 0) as u32
                    }
                }
            },
            None => (ctx.random() * 4294967296.0) as u32,
        };
        if !(0.0..=100.0).contains(&percent) {
            return Err(Error::new(
                code::INVALID_TABLESAMPLE_ARGUMENT,
                "sample percentage must be between 0 and 100",
            ));
        }
        Ok(Sampler {
            cutoff: (4294967296.0 * percent / 100.0).round() as u64,
            seed,
            system: ts.method == "system",
            row: 0,
            limit: None,
        })
    }

    fn keep(&mut self, key: &[u8], bytes: &[u8]) -> bool {
        match &mut self.limit {
            Some(SampleLimit::Rows(n)) => {
                return match n.checked_sub(1) {
                    Some(left) => {
                        *n = left;
                        true
                    }
                    None => false,
                };
            }
            // (system_time_nextsampleblock: the clock starts at the first block; past the
            // time, no more.)
            Some(SampleLimit::Time(start, ms)) => {
                let start = *start.get_or_insert_with(std::time::Instant::now);
                return start.elapsed().as_secs_f64() * 1000.0 < *ms;
            }
            None => {}
        }
        // system_samplenextblock / bernoulli_nextsampletuple: hash_any of the block number
        // (and the tuple's offset) with the seed, against the cutoff.
        if let Some((block, off)) = stored_tid(bytes) {
            let mut input = block.to_le_bytes().to_vec();
            if !self.system {
                input.extend_from_slice(&(off as u32).to_le_bytes());
            }
            input.extend_from_slice(&self.seed.to_le_bytes());
            let h = crate::types::hash::hash_bytes_extended(&input, 0) as u32;
            return (h as u64) < self.cutoff;
        }
        let h = if self.system {
            // Rows in scan order, a page's worth at a time.
            let group = self.row / 64;
            self.row += 1;
            mix(group ^ ((self.seed as u64) << 32))
        } else {
            let mut h: u64 = 0xcbf29ce484222325 ^ self.seed as u64;
            for b in key {
                h ^= *b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            mix(h)
        };
        (h & 0xffff_ffff) < self.cutoff
    }
}

/// A 64-bit finalizer (splitmix64).
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

/// Put rows (by data key) in the order of their heap TIDs, rows the heap model doesn't
/// place last (in key order); returns each row's block then. None when the table's heap
/// isn't modelled.
/// `roots`: by their HOT chains' roots, the TIDs index entries hold (a btree's equal keys
/// are in that order: a row updated in place, HOT, keeps its place among them).
fn heap_order(
    t: &Table,
    rows: &mut Vec<(Vec<u8>, bytes::Bytes)>,
    roots: bool,
    ctx: &ExecCtx,
) -> Option<Vec<Option<u32>>> {
    let tids = if roots {
        let keys: Vec<Vec<u8>> = rows.iter().map(|(k, _)| k.clone()).collect();
        super::sizing::row_roots(t, &keys, ctx)?
    } else {
        super::sizing::row_tids(t, rows, ctx)?
    };
    // (Rows the model doesn't place go last, in storage order: `None` sorts after every
    // TID, the index breaks ties.)
    let rank = |i: usize| (tids[i].is_none(), tids[i], i);
    // Rows mostly come in heap order already (a table only inserted into).
    if (1..rows.len()).all(|i| rank(i - 1) < rank(i)) {
        return Some(tids.iter().map(|t| t.map(|x| x.0)).collect());
    }
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_unstable_by_key(|&i| rank(i));
    let blocks = order.iter().map(|&i| tids[i].map(|x| x.0)).collect();
    let mut slots: Vec<Option<(Vec<u8>, bytes::Bytes)>> = rows.drain(..).map(Some).collect();
    rows.extend(order.into_iter().filter_map(|i| slots[i].take()));
    Some(blocks)
}

/// A backward btree scan's run of rows with equal keys (entry key columns `key`) in
/// PostgreSQL's order: index tuples last first, a posting list's TIDs ascending, as
/// _bt_readpage saves them going backward. Without the index's model (or a row it doesn't
/// place): heap order reversed.
fn backward_order(s: &ScanPlan, key: &[u8], run: &mut Vec<(Vec<u8>, bytes::Bytes)>, ctx: &ExecCtx) {
    let placed = (|| {
        let (ix, _) = s.index.as_ref()?;
        let attrs = key.strip_prefix(&index_prefix(s.table.oid, ix.id)[..])?;
        let groups = super::sizing::btree_postings(s.table.oid, ix.oid, attrs, &ctx.sess.db)?;
        let keys: Vec<Vec<u8>> = run.iter().map(|(k, _)| k.clone()).collect();
        let roots = super::sizing::row_roots(&s.table, &keys, ctx)?;
        let mut at = std::collections::HashMap::new();
        for (g, tids) in groups.iter().enumerate() {
            for (i, t) in tids.iter().enumerate() {
                at.insert(*t, (std::cmp::Reverse(g), i));
            }
        }
        roots.iter().map(|r| at.get(&(*r)?).copied()).collect::<Option<Vec<_>>>()
    })();
    match placed {
        Some(rank) => {
            let mut order: Vec<usize> = (0..run.len()).collect();
            order.sort_by_key(|&i| rank[i]);
            let mut slots: Vec<Option<(Vec<u8>, bytes::Bytes)>> = run.drain(..).map(Some).collect();
            run.extend(order.into_iter().filter_map(|i| slots[i].take()));
        }
        None => {
            let _ = heap_order(&s.table, run, true, ctx);
            run.reverse();
        }
    }
}

/// The out-of-line values of the rows a scan reads from here on come from `src`; those of the rows it
/// has read and not decoded yet from where they came (`Reader::after`).
fn values_from(toast: &mut Option<std::cell::RefCell<crate::txn::toast::Reader>>, src: &std::sync::Arc<crate::txn::toast::Source>) {
    use crate::txn::toast::Reader;
    let r = match toast.take() {
        Some(last) => Reader::after(src.clone(), last.into_inner()),
        None => Reader::new(src.clone()),
    };
    *toast = Some(std::cell::RefCell::new(r));
}

/// The transaction's own writes a range's first part holds at most, where a scan reads the
/// range in parts (`ScanNode::seek`); each further part four times as many, `PART_MAX` at most.
const PART_WRITES: u32 = 64;
const PART_MAX: u32 = 1 << 20;

impl ScanNode {
    /// How many ranges it reads (a decision's, before or after it begins: doesn't begin it).
    fn range_count(&self) -> usize {
        match &self.phase {
            Phase::Bound { ranges, .. } | Phase::Begun(ranges) => ranges.len(),
        }
    }

    /// A bitmap heap scan's beginning (`BitmapRun`): its keys, the rows its index scans read,
    /// and its filter without the conditions they checked on each row they kept (read at the
    /// statement's snapshot as the heap side reads it; not under a row mark, where a newer
    /// version a lock finds is checked against them all). The filter and the columns decoded
    /// change only while nothing has been compiled from them (the first read's begin).
    fn run_bitmap(&mut self, run: &BitmapRun, ctx: &ExecCtx) -> Result<()> {
        let s: &ScanPlan = &run.src;
        let Access::Bitmap(q, _) = &s.access else { unreachable!("a bitmap scan's plan") };
        let mut notes = BitmapNotes::default();
        // (Storage format 5: the rows its index scans fetch to check their quals, kept for it, are
        // made of the columns it reads, `recheck_cols`. Not through `fetch_mask`, which is worked
        // out after its filter is cut to what the bitmap left unchecked, below. The mask marks
        // `s`'s whole filter, uncut: on a rescan, after the first loop's cut narrowed `need`, the
        // checked conditions' columns are in it still. Not a scan returning its rows' keys (a
        // DML target's, a locking level's: whole rows) nor a locked one, `read_mask`.)
        let cols = (ctx.sess.db.store.colblocks() && !s.with_key)
            .then(|| read_mask(s, self.need.as_deref(), self.proj.as_deref(), self.am.is_some() || self.ios_cols.is_some()))
            .flatten();
        // (A scan returning its rows' keys writes or locks them whole: never a partial mask, whatever
        // `need` a caller gives it. Its `need` is None today, so the gate above is defence in depth.)
        debug_assert!(
            !s.with_key || cols.as_deref().is_none_or(|m| m.iter().all(|&c| c)),
            "a scan returning its rows' keys would fetch its bitmap's rows with some columns"
        );
        let (keys, rows) = bitmap_rows(s, q, cols.as_deref(), &mut notes, ctx)?;
        #[cfg(debug_assertions)]
        if rows.is_some() {
            self.kept_cols = cols;
        }
        let visible = notes.exact() && rows.is_none();
        // (Rows the bitmap index scans read already are taken as they are.)
        self.keys = Some(match rows {
            Some(rows) => {
                self.fetched = keys.into_iter().zip(rows).map(|(k, r)| (Vec::new(), k, Some(r))).collect();
                Keys::List(Vec::new().into_iter())
            }
            // (Keys that are exactly the rows the scan returns, as the snapshot sees them: a
            // count of them needs no row read, `count_rest`.)
            None if visible => Keys::Visible(keys.into_iter()),
            None => Keys::List(keys.into_iter()),
        });
        let fresh = self.lazy.is_none() && self.filter_cols.is_none() && self.prefilter.is_none() && self.fmask.is_none() && self.kfilter.is_none();
        debug_assert!(fresh, "a bitmap scan's filter compiled before it began");
        if let (Some(f), true) = (&s.filter, fresh)
            && ctx.snapshot().is_some()
            && s.mark.is_none()
            && let super::planref::PlanRef::Own(plan) = &mut self.plan
        {
            plan.filter = bitmap_filter(f, q, &notes.unchecked);
            // (The columns decoded: those it decoded for the whole filter less those only the
            // checked conditions read; a narrowing since open, `project_columns`, kept.)
            if let (Some(had), Some(now)) = (&self.need, scan_need(plan, run.above.as_deref(), ctx)) {
                self.need = Some(had.iter().zip(now.iter().chain(std::iter::repeat(&true))).map(|(a, b)| *a && *b).collect());
            }
        }
        Ok(())
    }

    /// A GiST or SP-GiST index scan's beginning (`SearchedRun`): counted (gistgettuple's
    /// first call; spgrescan, after IndexNext's index_beginscan), then the rows the search it
    /// decided as it opened places that its conditions hold for, in heap order; every row
    /// its conditions hold for where the structure changed between (a race: the decision is
    /// `search::prepare`'s, exactly the search's).
    fn run_searched(&mut self, r: &mut SearchedRun, ctx: &ExecCtx) -> Result<()> {
        SEARCHED_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ctx.searched(self.key, r.searches);
        let s: &ScanPlan = &r.src;
        let (Access::Index { quals, .. }, Some((ix, _))) = (&s.access, &s.index) else { unreachable!("a searched scan's plan") };
        let sd = &r.searched;
        let found = match r.prep.take() {
            Some(p) => p.candidates(&sd.t, &sd.bix, Some(sd.snap), ctx)?,
            None => None,
        };
        let rows = match found {
            Some(super::search::Found::Keys(keys) | super::search::Found::Exact(keys)) => rows_checked(Batches::keys(&keys), &s.table, quals, ctx)?,
            // (Its structure changed since it opened: no longer the snapshot's.)
            _ => {
                SEARCHED_EVERY_ROW.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                rows_checked(Batches::table(&s.table), &s.table, quals, ctx)?
            }
        };
        if super::pgstat::scan_counts(ctx) {
            super::pgstat::count_index_scan(ctx, ix.oid);
        }
        self.fetched = rows.into_iter().map(|(k, r)| (Vec::new(), k, Some(r))).collect();
        self.keys = Some(Keys::List(Vec::new().into_iter()));
        Ok(())
    }

    /// Its first range, for a size decision (`RangeSize`): doesn't begin it.
    fn first_range_size(&self) -> Option<RangeSize<'_>> {
        let (Phase::Bound { ranges, .. } | Phase::Begun(ranges)) = &self.phase;
        ranges.first().map(|(start, end)| RangeSize { start, end })
    }

    /// Begins the scan, once (`Phase`, `begin_scan`): what reading its ranges' bounds needs.
    fn begin(&mut self, ctx: &ExecCtx) -> Result<Begun> {
        // heap_fetch does not prune. This also applies when the
        // estimate cannot resolve a TID and we scan to find its row.
        if (matches!(self.phase, Phase::Bound { .. }) || matches!(self.keys, Some(Keys::Pending(_))))
            && !matches!(self.plan.access, Access::Tid { .. })
        {
            self.est_prune = super::sizing::EstPrune::start(&self.plan.table, ctx);
        }
        if let Some(Keys::Pending(_)) = self.keys {
            let Some(Keys::Pending(mut run)) = self.keys.take() else { unreachable!() };
            let done = match &mut *run {
                Run::Bitmap(b) => self.run_bitmap(b, ctx),
                Run::Searched(r) => self.run_searched(r, ctx),
                Run::Index { ix, lock, searches, .. } => begin_index(*ix, lock.as_deref(), ctx).map(|()| ctx.searched(self.key, *searches)),
            };
            // (Failed, it stays to begin, as a range scan does.)
            if let Err(e) = done {
                self.keys = Some(Keys::Pending(run));
                return Err(e);
            }
            if let Run::Index { keys, .. } = *run {
                self.keys = Some(keys);
            }
        }
        if let Phase::Bound { .. } = self.phase {
            let Phase::Bound { mut ranges, mut begin } = std::mem::replace(&mut self.phase, Phase::Begun(Vec::new())) else {
                unreachable!()
            };
            if begin.bind {
                match self.bind_keys(ctx) {
                    Ok((r, b)) => (ranges, begin) = (r, b),
                    // (Failed, it stays unbound: the statement ends with the error anyway.)
                    Err(e) => {
                        self.phase = Phase::Bound { ranges, begin };
                        return Err(e);
                    }
                }
            }
            // (Failed, it stays to begin: the statement ends with the error anyway.)
            if let Err(e) = begin_scan(&self.plan, &ranges, begin, ctx) {
                self.phase = Phase::Bound { ranges, begin };
                return Err(e);
            }
            // (EXPLAIN ANALYZE's index searches, as _bt_first and its kin count them.)
            if !begin.only
                && let Some((ix, b)) = &self.plan.index
            {
                ctx.searched(self.key, super::skipcount::count(&self.plan.table, ix, b, &ranges, ctx));
            }
            if let StatTarget::Dense(_) = self.stat
                && let StatTarget::Dense(c) = std::mem::replace(&mut self.stat, StatTarget::Off)
            {
                c.count(ctx);
            }
            if begin.ios
                && let Some((ix, _)) = &self.plan.index
            {
                let prefix = index_prefix(self.plan.table.oid, ix.id);
                self.ios_entries = super::sizing::index_scanned(self.plan.table.oid, ix.oid, &prefix, &ranges, true, ctx).map(IosEntries::new);
            }
            self.phase = Phase::Begun(ranges);
        }
        Ok(Begun(()))
    }

    /// An extension AM's scan begun at its first fetch, in PostgreSQL's order: ExecIndexScan's
    /// ExecReScan evaluates its ORDER BY arguments; IndexNext's index_beginscan SIRead-locks
    /// the index; amrescan; amgettuple's first call counts the scan and its search
    /// (hnswgettuple, ivfflatgettuple), then checks the query (`AmScan::next`). Cold and out of
    /// line: `next_stored`, which calls it, is every scan's.
    #[cold]
    #[inline(never)]
    fn begin_am(&mut self, ctx: &ExecCtx) -> Result<()> {
        let Some(am) = &mut self.am else { return Ok(()) };
        let Some(p) = am.take_pending() else { return Ok(()) };
        self.est_prune = super::sizing::EstPrune::start(&self.plan.table, ctx);
        let orderbys = p.orderbys(ctx)?;
        if let Some((ix, ranges)) = am.lock.take() {
            let me = ctx.txn.borrow().id;
            ctx.txn.borrow_mut().predicate_lock(ix, None);
            ssi_whole_index_read(me, ix, &ranges, ctx)?;
        }
        let searches = p.searches;
        am.begin(p, &self.plan.table, &orderbys, ctx)?;
        if let StatTarget::Index(ix) = self.stat {
            super::pgstat::count_index_scan(ctx, ix);
        }
        ctx.searched(self.key, searches);
        Ok(())
    }

    /// A scan whose keys run something (`deferred_keys`), bound as it begins: its keys
    /// evaluated and what they decide made now (`bind_scan`: its kills, an index-only scan's
    /// entries, a skip scan, its statistics), as ExecIndexScan's first ExecReScan evaluates
    /// run-time keys.
    #[cold]
    #[inline(never)]
    fn bind_keys(&mut self, ctx: &ExecCtx) -> Result<(Vec<(Vec<u8>, Vec<u8>)>, Begin)> {
        let s: &ScanPlan = &self.plan;
        let Some((ix, b)) = &s.index else { return Err(crate::error::internal("a scan bound without its index")) };
        bind_key_calls(ix, b, index_quals(s), ctx)?;
        let r = ranges(&s.table, ix, b, ctx)?;
        let bound = bind_scan(s, r, false, s.reverse, None, ctx)?;
        self.kills = bound.kills;
        self.ios_entries = bound.ios_entries;
        self.skip = bound.skip;
        self.stat = bound.stat;
        Ok((bound.ranges, bound.begin))
    }

    /// `Node::rescan` (ExecReScanIndexScan): a btree or hash index scan's ranges bound again
    /// to the enclosing rows pushed now, and read from their start. What it compiled,
    /// decided and allocated stays (the plan, `need`, the masks, the row buffers); what it
    /// read goes. False: a scan of another kind, which the caller opens again.
    fn rescan_index(&mut self, ctx: &ExecCtx) -> Result<bool> {
        let s: &ScanPlan = &self.plan;
        let Some((ix, b)) = &s.index else { return Ok(false) };
        if self.keys.is_some()
            || self.am.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || self.par.is_some()
            || self.ios
            || ctx.instrumented()
            || !matches!(ix.method.as_str(), "btree" | "hash")
            || !matches!(s.access, Access::Index { .. })
            || !b.order.is_empty()
        {
            return Ok(false);
        }
        // (Its ranges taken from the field, the plan still borrowed: bound again below.)
        let taken = match std::mem::replace(&mut self.phase, Phase::Begun(Vec::new())) {
            Phase::Bound { ranges, .. } | Phase::Begun(ranges) => ranges,
        };
        if bounds_run(b) {
            bind_key_calls(ix, b, index_quals(s), ctx)?;
        }
        let r = ranges_again(&s.table, ix, b, taken, ctx)?;
        // (The entries the last scan passed are marked as it goes; its marker starts over.)
        let last = self.kills.take();
        let bound = bind_scan(s, r, false, self.rev, last, ctx)?;
        // (Begun again at its next read, as _bt_first counts a rescan.)
        self.phase = Phase::Bound { ranges: bound.ranges, begin: bound.begin };
        self.kills = bound.kills;
        self.ios_entries = bound.ios_entries;
        self.skip = bound.skip;
        self.stat = bound.stat;
        self.cur_range = 0;
        self.range_rest = None;
        if let Some(t) = &mut self.toast {
            t.get_mut().restart();
        }
        self.probe = Probe::Not;
        // (The last range's iterator kept: the new one reads on with it, `seek`.)
        self.spare = self.iter.take().or(self.spare.take());
        self.rb.clear();
        self.rb_max = RB_MIN as u32;
        self.held = false;
        self.one = None;
        self.run_blocks.clear();
        self.emitted = 0;
        self.run.clear();
        self.pending = None;
        self.fetched.clear();
        self.erow.clear();
        self.epos = 0;
        // (A `plain_ios` scan reads its entries from `erb` itself: the last range's go, and
        // it is decided again at its first row.)
        self.erb.clear();
        self.next_mode = NEXT_UNDECIDED;
        self.ios_est = None;
        self.owned = false;
        self.batch = FETCH_BATCH_MIN as u32;
        if let Some(Some(f)) = &mut self.fetcher {
            f.restart();
        }
        INDEX_RESCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(true)
    }

    /// Starts reading the next range (false: none left), in descending key order for a
    /// backward scan.
    fn open_range(&mut self, ctx: &ExecCtx) -> Result<bool> {
        // (What is left of the range being read, `seek`: its next part.)
        if let Some((start, end)) = self.range_rest.take() {
            self.seek(&start, &end, ctx);
            return Ok(true);
        }
        self.part_writes = PART_WRITES;
        let i = self.cur_range;
        let b = self.begin(ctx)?;
        let Some((start, end)) = ranges_of(&self.phase, b).get(i).cloned() else {
            return Ok(false);
        };
        if let Some(sk) = &mut self.skip {
            sk.main = (start.clone(), end.clone());
            sk.pre = None;
            sk.targets.clear();
            sk.misses = 0;
        }
        self.seek(&start, &end, ctx);
        self.cur_range += 1;
        Ok(true)
    }

    /// Reads entries `[start, end)` next, in the scan's direction.
    ///
    /// A range the transaction has written much in is read in parts, `range_rest` holding what is
    /// left of it (`TxnState::own_cut`): a scan copies the transaction's writes in its range
    /// when it is made, and a reader of a range's first rows (an index's first or last entry,
    /// a LIMIT's rows) paid for every write in it, each time. The parts' scans one after the
    /// other are the range's scan: a statement's snapshot sees the same whenever it is read.
    /// Not a scan without one (the transaction's view as it is now: a later part would see
    /// later writes), nor a skip scan's ranges (it seeks within them itself).
    fn seek(&mut self, start: &[u8], end: &[u8], ctx: &ExecCtx) {
        debug_assert!(matches!(self.phase, Phase::Begun(_)), "a scan read before it began");
        let txn = ctx.txn.borrow();
        let snap = ctx.snapshot();
        self.range_rest = None;
        // (The writes a part may hold: the scans below stop taking the transaction's writes
        // there and say where, in the walk of them they make anyway.)
        let part = match (&snap, &self.skip) {
            (Some(_), None) => self.part_writes as usize,
            _ => usize::MAX,
        };
        // (The last range's iterator read on over this one, when it can be: its sources keep
        // their blocks.)
        if !self.rev
            && let Some(s) = snap.as_deref()
            && let Some(StoreIter::Fwd(mut it)) = self.spare.take()
            && let Some(cut) = txn.reseek_snap_part(&mut it, start, end, s, part)
        {
            if self.toast.is_some()
                && let Some(src) = it.source()
            {
                values_from(&mut self.toast, src);
            }
            self.iter = Some(StoreIter::Fwd(it));
            drop(txn);
            self.cut_at(cut, start, end, ctx);
            return;
        }
        let mut cut = None;
        self.iter = Some(if self.rev {
            let (it, c) = txn.scan_rev_part(start, end, snap.as_deref(), part);
            cut = c;
            StoreIter::Rev(Box::new(it))
        } else {
            let it = match snap.as_deref() {
                Some(s) => {
                    let (it, c) = txn.scan_snap_part(start, end, s, part);
                    cut = c;
                    it
                }
                None => txn.scan(start, end),
            };
            // A plain scan of a table's rows reads them as stored: the out-of-line values of
            // the columns it decodes are read then (`full_row`), for the rows its filter
            // keeps. (Locking reads, samples and TID scans take whole rows.)
            let plain = self.plan.mark.is_none()
                && self.sample.is_none()
                && self.only.is_none()
                && !self.plan.sys
                && !matches!(self.plan.access, Access::Tid { .. } | Access::TidRange(_));
            StoreIter::Fwd(Box::new(match it.source() {
                Some(src) if plain => {
                    values_from(&mut self.toast, src);
                    it.raw()
                }
                _ => it,
            }))
        });
        drop(txn);
        self.cut_at(cut, start, end, ctx);
        if ctx.sess.db.store.colblocks() {
            self.seek_cols();
        }
    }

    /// `seek` opened [start, end) as far as `cut` only (None: all of it): what is left of the
    /// range, for `open_range`, and a part four times the size next.
    fn cut_at(&mut self, cut: Option<Vec<u8>>, start: &[u8], end: &[u8], ctx: &ExecCtx) {
        let Some(cut) = cut else { return };
        #[cfg(debug_assertions)]
        if let Some(s) = ctx.snapshot().as_deref() {
            ctx.txn.borrow().check_cut(start, end, &cut, s, self.rev);
        }
        let _ = ctx;
        self.part_writes = (self.part_writes * 4).min(PART_MAX);
        self.range_rest = Some(if self.rev { (start.to_vec(), cut) } else { (cut, end.to_vec()) });
    }

    /// `seek`'s scan of a table's rows in their order, in a store writing column blocks (storage
    /// format 5): rows of column blocks are made of the columns read alone, as a heap fetch's
    /// are (`read_mask`). (Out of line: `seek` stays as it was, inlined where it was.)
    #[cold]
    #[inline(never)]
    fn seek_cols(&mut self) {
        let plain = !self.rev
            && self.plan.mark.is_none()
            && self.sample.is_none()
            && self.only.is_none()
            && !self.plan.sys
            && !matches!(self.plan.access, Access::Tid { .. } | Access::TidRange(_))
            && !self.secondary
            && self.keys.is_none();
        if !plain {
            return;
        }
        let mask = read_mask(&self.plan, self.need.as_deref(), self.proj.as_deref(), self.am.is_some() || self.ios_cols.is_some());
        if let Some(StoreIter::Fwd(it)) = &mut self.iter
            && it.has_cols()
        {
            it.read_cols(mask);
        }
    }

    /// The current range's next entry (a skip scan's: the next one its bounds hold for).
    fn iter_next(&mut self, ctx: &ExecCtx) -> Option<Result<(Vec<u8>, bytes::Bytes)>> {
        if self.skip.as_ref().is_none_or(|s| s.plain) {
            return self.iter.as_mut()?.next();
        }
        loop {
            let (k, v) = match self.iter.as_mut()?.next()? {
                Ok(e) => e,
                Err(e) => return Some(Err(e)),
            };
            let step = match (self.skip.as_mut(), self.plan.index.as_ref()) {
                (Some(sk), Some((ix, _))) => sk.step(&k, ix, self.rev, ctx),
                _ => Ok(SkipStep::Take),
            };
            match step {
                Ok(SkipStep::Take) => return Some(Ok((k, v))),
                Ok(SkipStep::Pass) => {}
                Ok(SkipStep::Seek(a, b)) => {
                    // (The entries sought past weren't read: none of them is marked.)
                    if let Some(kl) = &mut self.kills {
                        kl.sought(&k, if self.rev { &b } else { &a });
                    }
                    self.spare = self.iter.take();
                    self.seek(&a, &b, ctx)
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }

    /// A sequential scan's heap order, decided at its first row: `streamed` (not modelled),
    /// or rows stored in heap order (`in_order`) or to be put in it.
    fn heap_mode(&mut self, ctx: &ExecCtx) {
        if self.sorted.is_none() && !self.streamed && self.in_order.is_none() {
            self.nblocks = super::sizing::modelled_blocks(self.plan.table.oid, ctx);
            // A table whose heap isn't modelled (too big) has its rows as stored, read as
            // they're asked for, unless some went in out of key order (an update's new
            // versions at the end) and the estimate places every row (`EstOrder::Placed`): a
            // plain scan then puts them in heap order (`next_heap_ordered`).
            if !super::sizing::heap_modelled(&self.plan.table, ctx) {
                // (An UPDATE's or DELETE's scan too: the order it takes rows in is the order
                // their new versions are placed in, and RETURNING shows it, as PostgreSQL's.)
                let plain = self.keys.is_none()
                    && self.only.is_none()
                    && self.sample.is_none()
                    && self.plan.index.is_none()
                    && self.range_count() <= 1;
                let placed = matches!(super::sizing::estimated_order(&self.plan.table, ctx), Some((super::sizing::EstOrder::Placed, _)));
                if plain && placed && ctx.snapshot().is_some() {
                    self.in_order = Some(false);
                } else {
                    self.streamed = true;
                }
            } else {
                // (A plain sequential scan's: other reads take their rows in another order.)
                let plain = self.keys.is_none() && self.only.is_none() && self.sample.is_none() && self.plan.index.is_none() && self.range_count() <= 1;
                self.in_order = Some(plain && super::sizing::heap_in_key_order(&self.plan.table, ctx));
            }
        }
    }

    /// Next (data key, stored row bytes), in heap order where Postgres's would be.
    fn next_raw(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<u8>, bytes::Bytes)>> {
        if !self.tid_order {
            let r = self.next_stored(ctx)?;
            if let Some(k) = &mut self.kills {
                match &r {
                    Some((key, _)) => k.passed_own(key, || ctx.txn.borrow().xid_if_assigned()),
                    None => k.done(),
                }
            }
            return Ok(r);
        }
        if !self.secondary {
            self.heap_mode(ctx);
            if self.streamed {
                return self.next_stored(ctx);
            }
            // Rows stored in heap order already (a table only inserted into, in key order)
            // are read as they're asked for, each page pruned as the scan reaches it. A row
            // without its TID puts the rest in heap order as below: the rows read before it
            // come before all of them there too.
            let mut first = None;
            if self.in_order == Some(true) {
                match self.next_stored(ctx)? {
                    Some(r) => match stored_tid(&r.1) {
                        Some((b, _)) => {
                            debug_assert!(b + 1 >= self.prune_next, "rows out of heap order");
                            self.prune_to(Some(b + 1), ctx);
                            return Ok(Some(r));
                        }
                        None => {
                            self.in_order = Some(false);
                            first = Some(r);
                        }
                    },
                    None => {
                        self.prune_to(self.nblocks, ctx);
                        return Ok(None);
                    }
                }
            }
            if self.sorted.is_none() {
                let mut rows: Vec<_> = first.into_iter().collect();
                while let Some(r) = self.next_stored(ctx)? {
                    ctx.check()?;
                    rows.push(r);
                }
                if let Some(b) = heap_order(&self.plan.table, &mut rows, false, ctx) {
                    self.blocks = b.into();
                }
                self.sorted = Some(rows.into_iter());
            }
            let r = self.sorted.as_mut().unwrap().next();
            // Pages are pruned as the scan reaches them (heapgetpage).
            match (&r, self.blocks.pop_front()) {
                (Some(_), Some(Some(b))) => self.prune_to(Some(b + 1), ctx),
                (None, _) => self.prune_to(self.nblocks, ctx),
                _ => {}
            }
            return Ok(r);
        }
        if let Some(r) = self.run.pop_front() {
            return Ok(Some(r));
        }
        // The next run of index entries with equal keys.
        let first = match self.pending.take() {
            Some(p) => p,
            None => match self.next_entry(ctx)? {
                Some(e) => e,
                None => {
                    if let Some(k) = &mut self.kills {
                        k.done();
                    }
                    return Ok(None);
                }
            },
        };
        let (prefix, fk, fv) = first;
        // (The entries after the first with its key; a run of one, a unique index's, makes
        // nothing more.)
        let mut more: Vec<(Vec<u8>, bytes::Bytes)> = Vec::new();
        loop {
            match self.next_entry(ctx)? {
                Some(e) if e.0 == prefix => more.push((e.1, e.2)),
                Some(e) => {
                    self.pending = Some(e);
                    break;
                }
                None => break,
            }
        }
        if more.is_empty() {
            if let Some(k) = &mut self.kills {
                k.passed_own(&prefix, || ctx.txn.borrow().xid_if_assigned());
            }
            return Ok(Some((fk, fv)));
        }
        let mut run = Vec::with_capacity(more.len() + 1);
        run.push((fk, fv));
        run.append(&mut more);
        if !self.ios_any_order(ctx) {
            if self.rev {
                backward_order(&self.plan, &prefix, &mut run, ctx);
            } else {
                let _ = heap_order(&self.plan.table, &mut run, true, ctx);
            }
        }
        if let Some(k) = &mut self.kills {
            k.passed_own(&prefix, || ctx.txn.borrow().xid_if_assigned());
            // (The run's other rows come out too: each a row the marks' count of entries walked
            // stands against, as `passed` counts its first.)
            k.rows_read(run.len() as u64 - 1);
        }
        self.run = run.into();
        Ok(self.run.pop_front())
    }

    /// Whether this index-only scan's runs of equal keys can go in any order: its rows are
    /// made from the entries alone (`ios_cols`), equal in every column, with no key, and
    /// every page of the heap is all-visible (`Fetcher::all_visible`), so the order of their
    /// heap fetches (none) and prunes (none) isn't seen either. Else the run is put in heap
    /// order as an index scan's is.
    fn ios_any_order(&mut self, ctx: &ExecCtx) -> bool {
        if self.ios_cols.is_none() || self.plan.with_key {
            return false;
        }
        let t = self.plan.table.oid;
        match self.fetcher.get_or_insert_with(|| super::sizing::Fetcher::new(t, ctx)) {
            Some(f) => f.all_visible(),
            // (A heap not modelled: no heap order to keep.)
            None => true,
        }
    }

    /// A sequential scan has read the pages before `to` (None: all of them).
    fn prune_to(&mut self, to: Option<u32>, ctx: &ExecCtx) {
        let Some(n) = self.nblocks else {
            return;
        };
        let to = to.unwrap_or(n).min(n);
        if to > self.prune_next {
            super::sizing::scanned_pages(self.plan.table.oid, self.prune_next, Some(to), ctx);
            self.prune_next = to;
        }
    }

    /// An index scan's next entry: its key columns' part of the entry key, the row's data
    /// key and the row.
    fn next_entry(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<u8>, Vec<u8>, bytes::Bytes)>> {
        let Some((mut ikey, dkey, row)) = self.next_indexed(ctx)? else {
            return Ok(None);
        };
        // The entry key is the key columns then the data key's suffix.
        let cut = ikey.len().saturating_sub(dkey.len().saturating_sub(8));
        ikey.truncate(cut);
        Ok(Some((ikey, dkey, row)))
    }

    /// The next index entry's key, with the row it points at (secondary index scans). The
    /// entries are read a batch ahead and their rows fetched together; nothing a client sees
    /// happens on fetching (the scan's counts, pruning and locks are taken as rows are
    /// returned), and the rows are read at the statement's snapshot, so reading ahead reads
    /// what reading one at a time would.
    fn next_indexed(
        &mut self,
        ctx: &ExecCtx,
    ) -> Result<Option<(Vec<u8>, Vec<u8>, bytes::Bytes)>> {
        loop {
            while let Some((k, dkey, row)) = self.fetched.pop_front() {
                if let Some(row) = row {
                    return Ok(Some((k, dkey, row)));
                }
            }
            if !self.read_entries(ctx)? {
                return Ok(None);
            }
            self.fetch_entries(ctx)?;
        }
    }

    /// The next batch of index entries read into `erb` (false: none left), and the batch
    /// after it sized.
    fn read_entries(&mut self, ctx: &ExecCtx) -> Result<bool> {
        let want = if ctx.snapshot().is_some() && !self.point { self.batch as usize } else { 1 };
        self.erb.clear();
        // (An entry's key is its columns' and the data key's, its value the data key.)
        self.erb.reserve(want, want * 32, want * 16);
        if self.probe_point(ctx)? {
            return Ok(!self.erb.is_empty());
        }
        while self.erb.len() < want {
            if self.iter.is_none() && !self.open_range(ctx)? {
                break;
            }
            // (A forward range's entries a batch at a time, by reference: `fill_batch`.)
            if let Some(StoreIter::Fwd(it)) = self.iter.as_mut()
                && self.skip.as_ref().is_none_or(|s| s.plain)
            {
                let had = self.erb.len();
                it.fill_batch(&mut self.erb, want - had)?;
                if self.erb.len() == had {
                    self.spare = self.iter.take();
                }
                continue;
            }
            match self.iter_next(ctx) {
                Some(r) => {
                    let (k, v) = r?;
                    self.erb.push(&k, v);
                }
                None => self.spare = self.iter.take(),
            }
        }
        if self.erb.is_empty() {
            return Ok(false);
        }
        self.batch = next_batch(self.batch as usize, &self.plan) as u32;
        Ok(true)
    }

    /// `erb`'s entries with their rows, owned, onto `fetched`.
    fn fetch_entries(&mut self, ctx: &ExecCtx) -> Result<()> {
        let n = self.erb.len();
        if self.ios_cols.is_some() {
            // (The entry key stands in for the row: `index_row`.)
            for i in 0..n {
                let (k, d) = self.erb.get(i);
                self.fetched.push_back((k.to_vec(), d.to_vec(), Some(bytes::Bytes::copy_from_slice(k))));
            }
            return Ok(());
        }
        let (iks, dks): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (0..n)
            .map(|i| {
                let (k, d) = self.erb.get(i);
                (k.to_vec(), d.to_vec())
            })
            .unzip();
        let rows = self.fetch_stored(&dks, ctx)?;
        if self.probe == Probe::Fetching {
            self.probe = Probe::Done;
            if rows[0].is_none() {
                // (The key's first entry names a version the snapshot doesn't see: its range
                // is read as a scan, that entry again among the rest.)
                self.cur_range = 0;
                self.range_rest = None;
                return Ok(());
            }
        }
        self.fetched
            .extend(iks.into_iter().zip(dks).zip(rows).map(|((k, d), r)| (k, d, r)));
        Ok(())
    }

    /// `next_raw`'s row of a secondary scan (not an index-only one) for `next_raw_ref`, by
    /// reference: the entries are read a batch at a time into `erb` and, when their data keys
    /// are close together, their rows as stored into `rb` (`fetch_dense_ref`), and an entry
    /// whose key no other entry has hands out its row there (in `rb` at its cursor) with
    /// nothing copied. A run of entries with equal keys is put in heap order (in reverse on a
    /// backward scan) and handed out owned (`one`), as `next_raw` does. The first batch that
    /// isn't close together sends the rest of the scan `next_raw`'s way (`owned`). False:
    /// none left.
    fn next_secondary_ref(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if let Some(r) = self.run.pop_front() {
            self.one = Some(r);
            return Ok(true);
        }
        // (The next entry with a visible row: the others are passed unseen.)
        loop {
            while self.erow.get(self.epos).is_some_and(|&r| r == NO_ROW) {
                self.epos += 1;
            }
            if self.epos < self.erow.len() {
                break;
            }
            if !self.read_entries(ctx)? {
                if let Some(k) = &mut self.kills {
                    k.done();
                }
                return Ok(false);
            }
            if !self.fetch_dense_ref(ctx)? {
                self.fetch_entries(ctx)?;
                self.owned = true;
                self.one = self.next_raw(ctx)?;
                return Ok(self.one.is_some());
            }
            // (The new batch's entries from its first.)
            self.epos = 0;
        }
        let j = self.epos;
        self.epos += 1;
        if !self.tid_order {
            self.rb.set_pos(self.erow[j] as usize);
            if let Some(k) = &mut self.kills {
                k.passed_own(self.rb.peek().expect("a row").0, || ctx.txn.borrow().xid_if_assigned());
            }
            return Ok(true);
        }
        // (The entries after it with its key: in this batch, and when it ends them, the
        // next batches'.)
        let (n, mut i) = (self.erow.len(), self.epos);
        // (Entries known to be of distinct keys at the snapshot: none compared.)
        let distinct = self.distinct && ctx.snapshot().is_some();
        let prefix = entry_prefix(&self.erb, j);
        let mut more = Vec::new();
        if !distinct {
            loop {
                while i < n && self.erow[i] == NO_ROW {
                    i += 1;
                }
                if i == n || entry_prefix(&self.erb, i) != prefix {
                    break;
                }
                more.push(i);
                i += 1;
            }
        }
        let continues = !distinct && i == n && (self.iter.is_some() || self.range_rest.is_some() || self.cur_range < self.range_count());
        if more.is_empty() && !continues {
            self.rb.set_pos(self.erow[j] as usize);
            if let Some(k) = &mut self.kills {
                k.passed_own(prefix, || ctx.txn.borrow().xid_if_assigned());
            }
            return Ok(true);
        }
        let prefix = prefix.to_vec();
        let owned = |s: &Self, i: usize| (s.erb.get(i).1.to_vec(), s.rb.value_bytes(s.erow[i] as usize));
        let mut run: Vec<(Vec<u8>, bytes::Bytes)> = std::iter::once(j).chain(more).map(|i| owned(self, i)).collect();
        self.epos = i;
        if continues {
            while self.read_entries(ctx)? {
                if !self.fetch_dense_ref(ctx)? {
                    // (The rest goes `next_raw`'s way, from the rest of this run on.)
                    self.fetch_entries(ctx)?;
                    self.owned = true;
                    loop {
                        match self.next_entry(ctx)? {
                            Some(e) if e.0 == prefix => run.push((e.1, e.2)),
                            Some(e) => {
                                self.pending = Some(e);
                                break;
                            }
                            None => break,
                        }
                    }
                    break;
                }
                let (n, mut i) = (self.erow.len(), 0);
                loop {
                    while i < n && self.erow[i] == NO_ROW {
                        i += 1;
                    }
                    if i == n || entry_prefix(&self.erb, i) != prefix.as_slice() {
                        break;
                    }
                    run.push(owned(self, i));
                    i += 1;
                }
                self.epos = i;
                if i < n {
                    break;
                }
            }
        }
        if run.len() > 1 {
            if self.rev {
                backward_order(&self.plan, &prefix, &mut run, ctx);
            } else {
                let _ = heap_order(&self.plan.table, &mut run, true, ctx);
            }
        }
        if let Some(k) = &mut self.kills {
            k.passed_own(&prefix, || ctx.txn.borrow().xid_if_assigned());
            // (The run's other rows come out too: `next_raw`'s.)
            k.rows_read(run.len().saturating_sub(1) as u64);
        }
        self.run = run.into();
        self.one = self.run.pop_front();
        Ok(true)
    }

    /// `fetch_stored` of `erb`'s data keys as `fetch_dense` reads them raw (keys close
    /// together, the table's rows as stored), the rows left in `rb` by reference and `erow`
    /// where each entry's is. False: not such keys or a row with values out of line (`rb`
    /// left empty): `fetch_stored` reads them.
    fn fetch_dense_ref(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.rb.clear();
        self.erow.clear();
        let Some(snap) = ctx.snapshot() else { return Ok(false) };
        if self.plan.mark.is_none() && !self.plan.sys && super::sizing::tracked(self.plan.table.oid) {
            return Ok(false);
        }
        let (ents, rb, erow) = (&self.erb, &mut self.rb, &mut self.erow);
        let n = ents.len();
        let key = |i: usize| ents.value_in(i).0;
        // Check every entry, including the ones between the endpoints.
        // Only a strictly increasing sequence spanning n integers is gapless.
        use crate::storage::keys::int_key_tail;
        if n < 4 {
            return Ok(false);
        }
        let Some(start) = int_key_tail(key(0)) else { return Ok(false) };
        let head = |k: &[u8]| <[u8; 8]>::try_from(&k[..8]).expect("checked: an integer key");
        let p0 = head(key(0));
        let mut last = start;
        for i in 1..n {
            let k = key(i);
            let Some(v) = int_key_tail(k) else { return Ok(false) };
            if head(k) != p0 || last >= v {
                return Ok(false);
            }
            last = v;
        }
        if last - start >= 2 * n as u64 {
            return Ok(false);
        }
        let contiguous = last - start == (n - 1) as u64;
        let tail = |i: usize| {
            if contiguous { start + i as u64 } else { int_key_tail(key(i)).expect("checked: an integer key") }
        };
        let (first, end) = (key(0), prefix_end(key(n - 1)));
        rb.reserve(n, n * 16, 0);
        let txn = ctx.txn.borrow();
        let mut it = match self.dscan.take().and_then(|mut it| txn.reseek_snap(&mut it, first, &end, &snap).then_some(it)) {
            Some(it) => it,
            None => Box::new(txn.scan_snap(first, &end, &snap).raw()),
        };
        // (Rows of column blocks, storage format 5, made of the columns read alone.)
        if it.has_cols() {
            it.read_cols(read_mask(&self.plan, self.need.as_deref(), self.proj.as_deref(), self.am.is_some() || self.ios_cols.is_some()));
        }
        let mut external = false;
        // (The rows matched to the keys by their values: the next key's, `want`.)
        let mut want = start;
        'fill: while erow.len() < n {
            let had = rb.len();
            it.fill_batch(rb, n - erow.len())?;
            if rb.len() == had {
                break;
            }
            for i in had..rb.len() {
                let (k, v) = rb.get(i);
                // (A row key of another shape in the range: the keys go `fetch_stored`'s way.)
                let Some(r) = int_key_tail(k).filter(|_| head(k) == p0) else {
                    external = true;
                    break 'fill;
                };
                while want < r {
                    erow.push(NO_ROW);
                    if erow.len() == n {
                        break;
                    }
                    want = tail(erow.len());
                }
                if erow.len() < n && want == r {
                    // (A row with values stored out of line: they're put back after all.)
                    if crate::storage::toast::has_external(v) {
                        external = true;
                        break 'fill;
                    }
                    erow.push(i as u32);
                    if erow.len() < n {
                        want = tail(erow.len());
                    }
                }
                if erow.len() == n {
                    break;
                }
            }
        }
        erow.resize(n, NO_ROW);
        self.dscan = Some(it);
        if external {
            self.rb.clear();
            self.erow.clear();
            return Ok(false);
        }
        Ok(true)
    }

    /// `next_secondary_ref` for `each_picked_cols` (storage format 5): the rows of column blocks
    /// left unmade in `rb` (`lz`, `fetch_dense_cols`), made only for a run of entries with one key
    /// (they go out owned).
    fn next_secondary_cols(&mut self, lz: &mut crate::storage::batch::LazyRows, ctx: &ExecCtx) -> Result<bool> {
        // (`next_raw_ref`'s way once the entries weren't close together.)
        self.one = None;
        if self.owned {
            self.one = self.next_raw(ctx)?;
            return Ok(self.one.is_some());
        }
        if let Some(r) = self.run.pop_front() {
            self.one = Some(r);
            return Ok(true);
        }
        // (The next entry with a visible row: the others are passed unseen.)
        loop {
            while self.erow.get(self.epos).is_some_and(|&r| r == NO_ROW) {
                self.epos += 1;
            }
            if self.epos < self.erow.len() {
                break;
            }
            if !self.read_entries(ctx)? {
                if let Some(k) = &mut self.kills {
                    k.done();
                }
                return Ok(false);
            }
            if !self.fetch_dense_cols(lz, ctx)? {
                self.fetch_entries(ctx)?;
                self.owned = true;
                self.one = self.next_raw(ctx)?;
                return Ok(self.one.is_some());
            }
            // (The new batch's entries from its first: with distinct entries the last one of a
            // batch no longer reads the next batch as a run's would, `self.epos = i` below.)
            self.epos = 0;
        }
        let j = self.epos;
        self.epos += 1;
        if !self.tid_order {
            self.rb.set_pos(self.erow[j] as usize);
            if let Some(k) = &mut self.kills {
                k.passed_own(self.rb.key(self.rb.pos()), || ctx.txn.borrow().xid_if_assigned());
            }
            return Ok(true);
        }
        // (The entries after it with its key: in this batch, and when it ends them, the
        // next batches'.)
        let (n, mut i) = (self.erow.len(), self.epos);
        // (Entries known to be of distinct keys at the snapshot: none compared, as
        // `next_secondary_ref` has it.)
        let distinct = self.distinct && ctx.snapshot().is_some();
        let same = |s: &Self, i: usize, j: usize| entry_prefix(&s.erb, i) == entry_prefix(&s.erb, j);
        let mut more = Vec::new();
        if !distinct {
            loop {
                while i < n && self.erow[i] == NO_ROW {
                    i += 1;
                }
                if i == n || !same(self, i, j) {
                    break;
                }
                more.push(i);
                i += 1;
            }
        }
        let continues = !distinct && i == n && (self.iter.is_some() || self.range_rest.is_some() || self.cur_range < self.range_count());
        if more.is_empty() && !continues {
            self.rb.set_pos(self.erow[j] as usize);
            if let Some(k) = &mut self.kills {
                k.passed_own(entry_prefix(&self.erb, j), || ctx.txn.borrow().xid_if_assigned());
            }
            return Ok(true);
        }
        let prefix = entry_prefix(&self.erb, j).to_vec();
        let owned = |s: &Self, i: usize| (s.erb.get(i).1.to_vec(), s.rb.value_bytes(s.erow[i] as usize));
        // (The run's rows made: they go out owned.)
        if !lz.is_empty() {
            let at: Vec<usize> = std::iter::once(j).chain(more.iter().copied()).map(|i| self.erow[i] as usize).collect();
            lz.make(&mut self.rb, 0, &|x| at.contains(&x));
        }
        let mut run: Vec<(Vec<u8>, bytes::Bytes)> = std::iter::once(j).chain(more).map(|i| owned(self, i)).collect();
        self.epos = i;
        if continues {
            while self.read_entries(ctx)? {
                if !self.fetch_dense_cols(lz, ctx)? {
                    // (The rest goes `next_raw`'s way, from the rest of this run on.)
                    self.fetch_entries(ctx)?;
                    self.owned = true;
                    loop {
                        match self.next_entry(ctx)? {
                            Some(e) if e.0 == prefix => run.push((e.1, e.2)),
                            Some(e) => {
                                self.pending = Some(e);
                                break;
                            }
                            None => break,
                        }
                    }
                    break;
                }
                // (The entries of the next batch that go on the run, and only their rows made:
                // every row of each batch after a range's first was made here to see whether
                // the run went on, and so read as format 4's rows are, each made first. A
                // 1,000-row range read took 23% more than format 4's.)
                let (n, mut i) = (self.erow.len(), 0);
                let mut on: Vec<usize> = Vec::new();
                loop {
                    while i < n && self.erow[i] == NO_ROW {
                        i += 1;
                    }
                    if i == n || entry_prefix(&self.erb, i) != prefix.as_slice() {
                        break;
                    }
                    on.push(i);
                    i += 1;
                }
                if !on.is_empty() && !lz.is_empty() {
                    let at: Vec<usize> = on.iter().map(|&i| self.erow[i] as usize).collect();
                    lz.make(&mut self.rb, 0, &|x| at.contains(&x));
                }
                run.extend(on.into_iter().map(|i| owned(self, i)));
                self.epos = i;
                if i < n {
                    break;
                }
            }
        }
        if run.len() > 1 {
            if self.rev {
                backward_order(&self.plan, &prefix, &mut run, ctx);
            } else {
                let _ = heap_order(&self.plan.table, &mut run, true, ctx);
            }
        }
        if let Some(k) = &mut self.kills {
            k.passed_own(&prefix, || ctx.txn.borrow().xid_if_assigned());
            // (The run's other rows come out too: `next_raw`'s.)
            k.rows_read(run.len().saturating_sub(1) as u64);
        }
        self.run = run.into();
        self.one = self.run.pop_front();
        Ok(true)
    }

    /// `fetch_dense_ref` for `next_secondary_cols`: the rows of column blocks left unmade in `rb`
    /// (`lz`: `TxnScan::fill_batch_lazy`).
    fn fetch_dense_cols(&mut self, lz: &mut crate::storage::batch::LazyRows, ctx: &ExecCtx) -> Result<bool> {
        self.rb.clear();
        lz.clear();
        self.erow.clear();
        let Some(snap) = ctx.snapshot() else { return Ok(false) };
        if self.plan.mark.is_none() && !self.plan.sys && super::sizing::tracked(self.plan.table.oid) {
            return Ok(false);
        }
        let (ents, rb, erow) = (&self.erb, &mut self.rb, &mut self.erow);
        let n = ents.len();
        let key = |i: usize| ents.get(i).1;
        // (`fetch_dense_ref`'s test and match: each key's value read once as a number, the
        // rows matched to the keys by their values, not their bytes compared.)
        use crate::storage::keys::int_key_tail;
        if n < 4 {
            return Ok(false);
        }
        let head = |k: &[u8]| <[u8; 8]>::try_from(&k[..8]).ok();
        let p0 = head(key(0));
        let tail = |i: usize| int_key_tail(key(i)).expect("checked: an integer key");
        let mut last = None;
        for i in 0..n {
            let k = key(i);
            let Some(v) = int_key_tail(k) else { return Ok(false) };
            if head(k) != p0 || last.is_some_and(|l| l >= v) {
                return Ok(false);
            }
            last = Some(v);
        }
        if last.unwrap_or(0) - tail(0) >= 2 * n as u64 {
            return Ok(false);
        }
        let (first, end) = (key(0), prefix_end(key(n - 1)));
        rb.reserve(n, n * 16, 0);
        let txn = ctx.txn.borrow();
        let mut it = match self.dscan.take().and_then(|mut it| txn.reseek_snap(&mut it, first, &end, &snap).then_some(it)) {
            Some(it) => it,
            None => Box::new(txn.scan_snap(first, &end, &snap).raw()),
        };
        // (Rows of column blocks, storage format 5, made of the columns read alone.)
        let lazy = it.has_cols();
        if lazy {
            it.read_cols(read_mask(&self.plan, self.need.as_deref(), self.proj.as_deref(), self.am.is_some() || self.ios_cols.is_some()));
        }
        let mut external = false;
        let (mut at, mut unmade) = (crate::storage::batch::RowCursor::default(), 0u64);
        // (The rows matched to the keys by their values: the next key's, `want`.)
        let mut want = tail(0);
        'fill: while erow.len() < n {
            let had = rb.len();
            match lazy {
                true => it.fill_batch_lazy(rb, lz, n - erow.len())?,
                false => it.fill_batch(rb, n - erow.len())?,
            }
            if rb.len() == had {
                break;
            }
            for i in had..rb.len() {
                let k = rb.key(i);
                // (A row key of another shape in the range: the keys go `fetch_stored`'s way.)
                let Some(r) = int_key_tail(k).filter(|_| head(k) == p0) else {
                    external = true;
                    break 'fill;
                };
                while want < r {
                    erow.push(NO_ROW);
                    if erow.len() == n {
                        break;
                    }
                    want = tail(erow.len());
                }
                if erow.len() < n && want == r {
                    // (A row with values stored out of line: they're put back after all.)
                    // (A column block's rows have none.)
                    match lz.row_from(i, &mut at) {
                        Some(_) => unmade += 1,
                        None if crate::storage::toast::has_external(rb.get(i).1) => {
                            external = true;
                            break 'fill;
                        }
                        None => {}
                    }
                    erow.push(i as u32);
                    if erow.len() < n {
                        want = tail(erow.len());
                    }
                }
                if erow.len() == n {
                    break;
                }
            }
        }
        erow.resize(n, NO_ROW);
        self.dscan = Some(it);
        if external {
            self.rb.clear();
            lz.clear();
            self.erow.clear();
            return Ok(false);
        }
        DENSE_COL_ROWS.fetch_add(unmade, std::sync::atomic::Ordering::Relaxed);
        Ok(true)
    }

    /// A unique key's lookup (`point`) before its one range is opened: the range's first
    /// entry read by a point probe (`Txn::first_snap`) into `erb`, and the range done. False:
    /// read the range as a scan (another kind of scan, the probe can't tell, or its entry's
    /// row wasn't visible: `fetch_entries`).
    fn probe_point(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if !self.point
            || self.probe != Probe::Not
            || self.rev
            || self.cur_range != 0
            || self.iter.is_some()
            || self.range_count() != 1
            || self.skip.is_some()
            || self.ios_cols.is_some()
        {
            return Ok(false);
        }
        let Some(snap) = ctx.snapshot() else {
            return Ok(false);
        };
        let b = self.begin(ctx)?;
        let (start, end) = &ranges_of(&self.phase, b)[0];
        let Some(found) = ctx.txn.borrow().first_snap(start, end, &snap)? else {
            return Ok(false);
        };
        // (Debug builds: what the range's scan finds first.)
        #[cfg(debug_assertions)]
        {
            let mut it = ctx.txn.borrow().scan_snap(start, end, &snap);
            let scanned = it.next().transpose()?;
            assert_eq!(found.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), scanned.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), "a point probe's entry");
        }
        self.cur_range = 1;
        self.probe = Probe::Fetching;
        if let Some((k, v)) = found {
            self.erb.push(&k, v);
        }
        Ok(true)
    }

    /// Next (data key, stored row bytes) in storage order.
    fn next_stored(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<u8>, bytes::Bytes)>> {
        if let Some(am) = &mut self.am {
            // (It begins at its first fetch: `begin_am`, out of this hot function.)
            if am.is_pending() {
                self.begin_am(ctx)?;
            }
            let Some(am) = &mut self.am else { unreachable!() };
            loop {
                while let Some((check, k, row)) = am.pending.pop_front() {
                    let Some(row) = row else { continue };
                    if am.lock_rows {
                        ssi_fetched_am(&self.plan.table, &k, &row, ctx)?;
                    }
                    if check.is_some() {
                        let cols = decode_table_row(&self.plan.table, &row)?;
                        if !am.keep(&k, check.as_ref(), &cols, ctx)? {
                            continue;
                        }
                    }
                    return Ok(Some((k, row)));
                }
                let want = if ctx.snapshot().is_some() { self.batch as usize } else { 1 };
                let (mut batch, mut checks) = (Vec::new(), Vec::new());
                while batch.len() < want {
                    let Some((k, c)) = am.next(ctx)? else { break };
                    batch.push(k);
                    checks.push(c);
                }
                if batch.is_empty() {
                    return Ok(None);
                }
                self.batch = next_batch(self.batch as usize, &self.plan) as u32;
                let rows = fetch_rows(&batch, ctx)?;
                am.pending.extend(checks.into_iter().zip(batch).zip(rows).map(|((c, k), r)| (c, k, r)));
            }
        }
        if let Some(Keys::Pending(_)) = self.keys {
            self.begin(ctx)?;
        }
        if let Some(Keys::Near(n)) = &mut self.keys {
            return n.next(ctx);
        }
        if self.keys.is_some() {
            loop {
                while let Some((_, k, row)) = self.fetched.pop_front() {
                    if let Some(row) = row {
                        #[cfg(debug_assertions)]
                        self.check_kept_cols();
                        return Ok(Some((k, row)));
                    }
                }
                let want = if ctx.snapshot().is_some() { self.batch as usize } else { 1 };
                let begun = self.begin(ctx)?;
                let batch = match self.keys.as_mut() {
                    Some(k) => k.take(want, begun, ctx)?,
                    None => Vec::new(),
                };
                if batch.is_empty() {
                    return Ok(None);
                }
                self.batch = next_batch(self.batch as usize, &self.plan) as u32;
                let rows = self.fetch_stored(&batch, ctx)?;
                self.fetched
                    .extend(batch.into_iter().zip(rows).map(|(k, r)| (Vec::new(), k, r)));
            }
        }
        if self.secondary {
            // Index entry → its row.
            return Ok(self.next_indexed(ctx)?.map(|(_, dkey, row)| (dkey, row)));
        }
        if !self.next_plain(ctx)? {
            return Ok(None);
        }
        self.held = false;
        Ok(self.rb.take())
    }

    /// The ranges' next row (`only` and `sample` applied) at `rb`'s cursor (false: none
    /// left), handed out by reference until the next call.
    fn next_plain(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if std::mem::take(&mut self.held) {
            self.rb.advance();
        }
        loop {
            if self.rb.remaining() == 0 {
                if !self.refill(ctx)? {
                    return Ok(false);
                }
                continue;
            }
            // (The row looked at only for a key asked for or a sample: the caller peeks at it.)
            if self.only.is_some() || self.sample.is_some() {
                let (k, v) = self.rb.peek().expect("a row");
                let skip = self.only.as_ref().is_some_and(|o| o.as_slice() != k)
                    || self.sample.as_mut().is_some_and(|s| !s.keep(k, v));
                if skip {
                    self.rb.advance();
                    continue;
                }
            }
            self.held = true;
            return Ok(true);
        }
    }

    /// `rb` emptied and filled with the ranges' next rows (false: none left): a batch of the
    /// store's rows by reference, or the next row of a skip scan or a backward one.
    fn refill(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.refill_rows(ctx, false)
    }

    /// Stored rows for a plain scan need their keys only for external values.
    /// fill_values keeps those keys, along with any needed by the merge.
    fn refill_rows(&mut self, ctx: &ExecCtx, values: bool) -> Result<bool> {
        self.rb.clear();
        loop {
            if self.iter.is_none() && !self.open_range(ctx)? {
                return Ok(false);
            }
            match &mut self.iter {
                Some(StoreIter::Fwd(it)) if self.skip.as_ref().is_none_or(|s| s.plain) => {
                    if values {
                        it.fill_values(&mut self.rb, self.rb_max as usize)?;
                    } else {
                        it.fill_batch(&mut self.rb, self.rb_max as usize)?;
                    }
                    self.rb_max = (self.rb_max * 2).min(RB_MAX as u32);
                }
                Some(StoreIter::Placed(p)) => {
                    crate::storage::batch::FillRows::fill(p, &mut self.rb, RB_MAX)?;
                    if self.rb.is_empty() {
                        self.iter = None;
                        continue;
                    }
                }
                _ => {
                    if let Some(r) = self.iter_next(ctx) {
                        let (k, v) = r?;
                        self.rb.push(&k, v);
                    }
                }
            }
            if !self.rb.is_empty() {
                return Ok(true);
            }
            self.spare = self.iter.take();
        }
    }

    /// `next_raw`'s row by reference (`entry`; false: none left): a plain scan's rows from
    /// `rb` as the store gave them, the other paths' as `next_raw` makes them (`one`).
    fn next_raw_ref(&mut self, ctx: &ExecCtx) -> Result<bool> {
        let more = self.next_raw_inner(ctx)?;
        if more && let Some(prune) = &mut self.est_prune && self.hstream.is_none() {
            // Visit in heap or index order, after any read-ahead and
            // reordering and before filtering the first row of a page.
            let (key, bytes) = match &self.one {
                Some((k, v)) => (&k[..], &v[..]),
                None => self.rb.peek().ok_or_else(|| crate::error::internal("scan returned an empty row batch"))?,
            };
            let tid = if self.ios_cols.is_some() { None } else { stored_tid(bytes) };
            prune.read(self.plan.table.oid, key, tid, ctx);
        }
        Ok(more)
    }

    fn next_raw_inner(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.one = None;
        // (An index's entries with their rows: `next_raw`'s secondary path, by reference. A
        // unique key's one row (`point`) is read one entry at a time, `next_raw`'s way.)
        if self.secondary
            && !self.owned
            && !self.point
            && self.am.is_none()
            && self.keys.is_none()
            && self.ios_cols.is_none()
        {
            return self.next_secondary_ref(ctx);
        }
        if self.am.is_none() && self.keys.is_none() && !self.secondary {
            if !self.tid_order && self.kills.is_none() {
                return self.next_plain(ctx);
            }
            if self.tid_order {
                // (Decided once: a streamed scan's mode doesn't change.)
                if !self.streamed {
                    self.heap_mode(ctx);
                }
                if self.streamed {
                    return self.next_plain(ctx);
                }
                if self.any_order {
                    // (Rows as stored; every page pruned once they are read.)
                    let more = self.next_plain(ctx)?;
                    if !more {
                        self.prune_to(self.nblocks, ctx);
                    }
                    return Ok(more);
                }
                if self.in_order == Some(true) {
                    if !self.next_plain(ctx)? {
                        self.prune_to(self.nblocks, ctx);
                        return Ok(false);
                    }
                    if let Some((b, _)) = self.rb.peek().and_then(|(_, v)| stored_tid(v)) {
                        debug_assert!(b + 1 >= self.prune_next, "rows out of heap order");
                        self.prune_to(Some(b + 1), ctx);
                        return Ok(true);
                    }
                    // (A row without its TID: `next_raw` takes it again, and the rest in
                    // heap order.)
                    self.held = false;
                }
                if self.in_order == Some(false)
                    && self.sorted.is_none()
                    && let Some(r) = self.next_heap_ordered(ctx)?
                {
                    return Ok(r);
                }
            }
        }
        self.one = self.next_raw(ctx)?;
        Ok(self.one.is_some())
    }

    /// After `next_raw_ref` handed out a row of `rb`: passes the rows after it in `rb` that
    /// it would hand out next as they are (all of them on a plain or streamed scan; under
    /// heap order those with their TID, the pages pruned up to the last one's when `prune`,
    /// else left to the caller: `run_blocks`), leaving the last one handed out. How many.
    fn pass_run(&mut self, ctx: &ExecCtx, prune: bool) -> usize {
        self.pass_run_upto(ctx, prune, usize::MAX)
    }

    /// `pass_run` of `max` rows at most (an OFFSET's: `skip_rows`).
    fn pass_run_upto(&mut self, ctx: &ExecCtx, prune: bool, max: usize) -> usize {
        self.run_blocks.clear();
        if !self.held || self.one.is_some() || self.only.is_some() || self.sample.is_some() || self.est_prune.is_some() {
            return 0;
        }
        let in_order = self.tid_order && !self.streamed && !self.any_order;
        if (!self.tid_order && self.kills.is_some()) || (in_order && self.in_order != Some(true)) {
            return 0;
        }
        let (mut n, mut block) = (0, None);
        while self.rb.remaining() > 1 && n < max {
            if in_order {
                match stored_tid(self.rb.get(self.rb.pos() + 1).1) {
                    Some((b, _)) => block = Some(b),
                    None => break,
                }
                if !prune {
                    self.run_blocks.push(block.unwrap_or_default());
                }
            }
            self.rb.advance();
            n += 1;
        }
        if let Some(b) = block.filter(|_| prune) {
            self.prune_to(Some(b + 1), ctx);
        }
        n
    }

    /// The scan's range read again from its start.
    fn restart(&mut self) {
        self.cur_range = 0;
        self.range_rest = None;
        self.spare = self.iter.take();
        self.rb.clear();
        self.erow.clear();
        self.erb.clear();
        self.epos = 0;
        self.held = false;
        self.rb_max = RB_MIN as u32;
    }

    /// Whether the row handed out last is the store's next one, in its batch: the scan reads the
    /// table forward as it is stored, by its keys, and puts nothing in another order.
    fn reads_in_key_order(&self) -> bool {
        let as_it_comes = !self.tid_order || self.streamed || self.in_order == Some(true);
        as_it_comes && matches!(self.iter, Some(StoreIter::Fwd(_))) && self.one.is_none() && self.hstream.is_none() && self.sorted.is_none()
    }

    /// The scan's rows read from its start, then to come in heap order from where they were
    /// read (`placed`), as those of a table stored in it do. False: one has no TID.
    fn place_rows(&mut self, ctx: &ExecCtx) -> Result<bool> {
        // (Its ranges as stored, one after another.)
        let rows = super::placed::Rows::read(|b, max| {
            ctx.check()?;
            let had = b.len();
            while b.len() == had && (self.iter.is_some() || self.open_range(ctx)?) {
                if let Some(StoreIter::Fwd(it)) = &mut self.iter {
                    it.fill_batch(b, max)?;
                }
                if b.len() == had {
                    self.spare = self.iter.take();
                }
            }
            Ok(())
        })?;
        let tids: Vec<_> = rows.iter().map(|(_, v)| stored_tid(v)).collect();
        if tids.iter().any(Option::is_none) {
            return Ok(false);
        }
        HEAP_ORDER_PLACED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.iter = super::placed::PlacedFill::split(rows, super::placed::by_tid(&tids), 1).pop().map(StoreIter::Placed);
        Ok(true)
    }

    /// `next_raw_ref` for a sequential scan of a modelled heap whose rows aren't stored in
    /// heap order: rows streamed in heap order (`heaporder`), none of them held but the
    /// displaced ones. None when the scan can't (no statement snapshot to read the range
    /// again at, rows stored without their TIDs or a heap laid out afresh, other reads than
    /// a plain one): `next_raw` reads them all and sorts them.
    fn next_heap_ordered(&mut self, ctx: &ExecCtx) -> Result<Option<bool>> {
        use super::heaporder::{Stream, displaced, is_set, tid_rank};
        if self.hstream.is_none() {
            if std::mem::replace(&mut self.hstream_tried, true) {
                return Ok(None);
            }
            let plain = ctx.snapshot().is_some()
                && self.only.is_none()
                && self.sample.is_none()
                && self.kills.is_none()
                && self.range_count() <= 1
                && self.cur_range == 0
                && self.iter.is_none()
                && (super::sizing::estimated_order(&self.plan.table, ctx).is_some()
                    || !super::sizing::heap_unstamped(&self.plan.table, ctx));
            if !plain {
                return Ok(None);
            }
            self.hstream = Some(Box::new(Stream::Tids(Vec::new())));
        }
        let tid = |v: &[u8]| stored_tid(v).map(tid_rank);
        let mut kept_ok = true;
        'stream: loop {
            match self.hstream.as_deref_mut().expect("a stream") {
                Stream::Tids(tids) => {
                    let mut tids = std::mem::take(tids);
                    // (A table too big to model: its rows ranked by the estimate's places,
                    // kept for the merge; what the pass finds is kept for its next scans,
                    // unless it is written meanwhile.)
                    let est = super::sizing::estimated_order(&self.plan.table, ctx).map(|e| e.1);
                    let mut last = None;
                    // (A small table's rows held as they are read, while they are few, and
                    // returned from here by TID: no second read of the range. pgbench's
                    // branches and tellers, scanned by every UPDATE of theirs.)
                    let mut held: Vec<super::heaporder::Held> = Vec::new();
                    let (mut hold, mut held_bytes) = (est.is_none(), 0usize);
                    // (Rows the filter rejects over their stored values, as `emit` would: left
                    // out of what is held, counted once the held rows are what returns. An
                    // UPDATE's `WHERE tid = $1` keeps one row of pgbench_tellers' 320.)
                    let early = hold && self.early_filter(ctx);
                    let mut rejected = 0u32;
                    // (A kept hot range's rows read with those the comparisons reject left
                    // where they are, counted here: none copied into the batch.)
                    let kept = early && kept_ok && self.open_kept(ctx, &mut rejected)?;
                    // (Every row's rank handed over by `start_parallel`, which read the range
                    // for them and found too many rows out of place for its chunks
                    // (`est_displaced`): the pass isn't made again.)
                    let ready = est.is_some() && !tids.is_empty();
                    // (The batch's rows read where they are.)
                    while !ready && self.next_plain(ctx)? {
                        ctx.check()?;
                        loop {
                            let t = match est {
                                Some(_) => self.rb.peek().and_then(|(k, v)| {
                                    super::sizing::estimated_rank(&self.plan.table, k, v, &mut last, &ctx.sess.db)
                                }),
                                None => self.rb.peek().and_then(|(_, v)| tid(v)),
                            };
                            let Some(t) = t else {
                                // (A row without its TID: all of them read and sorted; a
                                // table too big to model's as stored, having no other place.)
                                self.hstream = None;
                                self.restart();
                                if kept {
                                    self.spare = None;
                                }
                                if let Some(w) = est {
                                    super::sizing::estimated_order_found(&self.plan.table, super::sizing::EstOrder::Unplaced, w, &ctx.sess.db);
                                    self.streamed = true;
                                    return self.next_plain(ctx).map(Some);
                                }
                                return Ok(None);
                            };
                            tids.push(t);
                            if hold && early && self.stored_rejects() {
                                rejected += 1;
                            } else if hold {
                                let (k, v) = self.rb.peek().expect("a row");
                                held_bytes += k.len() + v.len();
                                if held.len() < HELD_ROWS && held_bytes <= HELD_BYTES {
                                    held.push((t, k.to_vec(), self.rb.value_bytes(self.rb.pos())));
                                } else if kept {
                                    // (Too many to hold: the other way takes every row's TID,
                                    // the rejected ones' too. The pass made again over all.)
                                    kept_ok = false;
                                    self.restart();
                                    self.spare = None;
                                    self.hstream = Some(Box::new(Stream::Tids(Vec::new())));
                                    continue 'stream;
                                } else if est.is_none() && self.nblocks.is_some_and(|n| n <= PLACED_PAGES) {
                                    // (More rows than are held so, of a table not big: all of
                                    // them held as the store gave them.)
                                    self.hstream = None;
                                    self.restart();
                                    if !self.place_rows(ctx)? {
                                        self.restart();
                                        return Ok(None);
                                    }
                                    self.in_order = Some(true);
                                    return self.next_raw_inner(ctx).map(Some);
                                } else {
                                    hold = false;
                                    held = Vec::new();
                                }
                            }
                            if self.rb.remaining() <= 1 {
                                break;
                            }
                            self.rb.advance();
                        }
                    }
                    if hold {
                        self.count_rows(ctx, rejected);
                        if rejected > 0 {
                            ctx.count(self.key, |s| s.removed += rejected as u64);
                        }
                        // (Every row held: by TID, as the merge returns them; TIDs are distinct.
                        // The TIDs sorted with the rows' places, each row then moved once.)
                        if !held.is_sorted_by_key(|r| r.0) {
                            let mut order: Vec<(u64, u32)> = held.iter().enumerate().map(|(i, r)| (r.0, i as u32)).collect();
                            order.sort_unstable();
                            let mut slots: Vec<Option<super::heaporder::Held>> = held.into_iter().map(Some).collect();
                            held = order.iter().filter_map(|&(_, i)| slots[i as usize].take()).collect();
                        }
                        self.restart();
                        self.hstream = Some(Box::new(Stream::Merge {
                            bits: Vec::new(),
                            early_bits: Vec::new(),
                            pos: usize::MAX,
                            ready: None,
                            early: held.into(),
                            late: Default::default(),
                            ranks: Vec::new(),
                        }));
                        continue;
                    }
                    let (bits, early_bits) = displaced(&tids);
                    let ranks = if est.is_some() { tids } else { Vec::new() };
                    self.restart();
                    if bits.iter().all(|w| *w == 0) {
                        // (In heap order after all.)
                        if let Some(w) = est {
                            super::sizing::estimated_order_found(&self.plan.table, super::sizing::EstOrder::InOrder, w, &ctx.sess.db);
                        }
                        self.hstream = None;
                        self.in_order = Some(true);
                        return self.next_raw_inner(ctx).map(Some);
                    }
                    // The early displaced rows, read beforehand (when there are any).
                    let mut early = Vec::new();
                    if early_bits.iter().any(|w| *w != 0) {
                        let mut at = 0;
                        while self.next_plain(ctx)? {
                            ctx.check()?;
                            loop {
                                at += 1;
                                if is_set(&early_bits, at - 1) {
                                    let (k, v) = self.rb.take().expect("a row");
                                    let t = ranks.get(at - 1).copied().or_else(|| tid(&v));
                                    early.push((t.unwrap_or(u64::MAX), k, v));
                                    if self.rb.remaining() == 0 {
                                        self.held = false;
                                        break;
                                    }
                                    continue;
                                }
                                if self.rb.remaining() <= 1 {
                                    break;
                                }
                                self.rb.advance();
                            }
                        }
                        early.sort_unstable_by_key(|r| r.0);
                        self.restart();
                    }
                    HEAP_ORDER_STREAMED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let held: u32 = bits.iter().map(|w| w.count_ones()).sum();
                    HEAP_ORDER_HELD.fetch_add(held as u64, std::sync::atomic::Ordering::Relaxed);
                    self.hstream = Some(Box::new(Stream::Merge {
                        bits,
                        early_bits,
                        pos: 0,
                        ready: None,
                        early: early.into(),
                        late: Default::default(),
                        ranks,
                    }));
                }
                Stream::Merge { bits, early_bits, pos, ready, early, late, ranks } => {
                    // A held row of a lesser TID than the run's next row first, else that row;
                    // with the run done, the held rows left, then the end.
                    if ready.is_some() || *pos == usize::MAX {
                        let t = *ready;
                        let (t, row) = match Stream::pop_below(early, late, t) {
                            Some((d, k, v)) => (d, Some((k, v))),
                            None => match t {
                                Some(t) => {
                                    *ready = None;
                                    self.held = true;
                                    (t, None)
                                }
                                None => {
                                    self.prune_to(self.nblocks, ctx);
                                    return Ok(Some(false));
                                }
                            },
                        };
                        self.one = row;
                        // The merge already has the row's heap rank.
                        let page = (t >> 16) as u32;
                        if let Some(prune) = &mut self.est_prune {
                            prune.visit(self.plan.table.oid, page, ctx);
                        } else {
                            self.prune_to(Some(page.saturating_add(1)), ctx);
                        }
                        return Ok(Some(true));
                    }
                    // The run's next row; the late displaced rows before it held.
                    let (bits, early_bits, mut at) = (std::mem::take(bits), std::mem::take(early_bits), *pos);
                    let ranks = std::mem::take(ranks);
                    let (mut next, mut met) = (None, Vec::new());
                    while self.next_plain(ctx)? {
                        at += 1;
                        if !is_set(&bits, at - 1) {
                            let t = ranks.get(at - 1).copied().or_else(|| self.rb.peek().and_then(|(_, v)| tid(v)));
                            next = Some(t.unwrap_or(u64::MAX));
                            self.held = false;
                            break;
                        }
                        if !is_set(&early_bits, at - 1) {
                            let (k, v) = self.rb.peek().expect("a row");
                            let t = ranks.get(at - 1).copied().or_else(|| tid(v));
                            met.push((t.unwrap_or(u64::MAX), k.to_vec(), bytes::Bytes::copy_from_slice(v)));
                        }
                    }
                    // (The ranks are by position, one for every row of the range: the pass that
                    // made them and this one read the same range at the same snapshot.)
                    debug_assert!(
                        next.is_some() || ranks.is_empty() || at == ranks.len(),
                        "{at} rows read, {} ranks: the rank pass and this read differ in snapshot or range",
                        ranks.len()
                    );
                    let Stream::Merge { bits: b, early_bits: eb, pos, ready, late, ranks: rk, .. } = self.hstream.as_deref_mut().expect("a stream") else {
                        unreachable!()
                    };
                    late.extend(met.into_iter().map(std::cmp::Reverse));
                    (*b, *eb, *ready, *rk) = (bits, early_bits, next, ranks);
                    *pos = if next.is_some() { at } else { usize::MAX };
                }
            }
        }
    }
}

/// What `ScanNode::est_displaced` found of a table too big to model.
enum EstDisplaced {
    /// The rows outside the longest run whose places rise with their keys, each with its
    /// place and the key of the run row after it in heap order (None: after them all): what
    /// `sizing::displaced_inserts` lists of a modelled heap.
    Rows(crate::catalog::heapsim::Displaced),
    /// None is out of place, or a row has no place: the rows come as stored (the estimate is
    /// told which, as the serial path tells it).
    AsStored,
    /// More than one row in `EST_DISPLACED_SHARE`: each would be read by its key. The serial
    /// path, with every row's rank by position when the pass made them all (the heap-order
    /// stream takes them for its own first pass, `Stream::Tids`).
    Serial(Option<Vec<u64>>),
}

/// The share of a table's rows (one in so many) `ScanNode::est_displaced` lists at most.
const EST_DISPLACED_SHARE: usize = 64;

/// The distinct keys, among `EST_PROBE_ROWS` rows read one after another, a grouping may have
/// for its scan's rows to be listed (`ScanNode::est_displaced`): half of them. Such a window
/// of rows is looked at from the range's first row and again every `EST_PROBE_EVERY` rows
/// (one row in sixteen hashed).
const EST_WINDOW_GROUPS: usize = 2048;
const EST_PROBE_ROWS: usize = 4096;
const EST_PROBE_EVERY: usize = 65_536;

thread_local! {
    /// `with_est_probe_every`'s rows on this thread (0: `EST_PROBE_EVERY`).
    static EST_PROBE_EVERY_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with `ScanNode::est_displaced` on this thread opening a window of keys every `n`
/// rows (tests: a table a tenth the size has as many windows as the big one, the later ones
/// read by no other test; agent 352's review of agent 363's smaller fixtures). Read once a
/// pass. `n` stays above `EST_PROBE_ROWS`: under it the windows would run back to back.
#[doc(hidden)]
pub fn with_est_probe_every<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&EST_PROBE_EVERY_HERE, n, "scan::EST_PROBE_EVERY_HERE");
    f()
}

/// A hash of the stored values of columns `cols` (ascending) of the stored row `bytes`, as
/// they are encoded: equal for equal encodings (None: not a row read in place).
fn stored_cols_hash(bytes: &[u8], cols: &[usize]) -> Option<u64> {
    let data = row_data_fast(bytes)?;
    let mut pos = 0;
    let n = crate::storage::sst::get_varint(data, &mut pos).ok()? as usize;
    let (mut at, mut h) = (0usize, 0xcbf2_9ce4_8422_2325u64);
    for &c in cols {
        if c >= n {
            // (A column added after the row: one value for all such rows.)
            h = (h ^ 0xff).wrapping_mul(0x0100_0000_01b3);
            continue;
        }
        crate::storage::cols::skip_cols(data, &mut pos, c - at).ok()?;
        let from = pos;
        crate::storage::cols::skip_cols(data, &mut pos, 1).ok()?;
        at = c + 1;
        for &b in data.get(from..pos)? {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    Some(h)
}

/// Scans whose rows `ScanNode::est_displaced` listed (tests).
pub static EST_DISPLACED_SCANS: crate::counter::Counter = crate::counter::Counter::new();

/// Scans whose ranks `ScanNode::est_displaced` handed to the heap-order stream (tests).
pub static EST_RANKS_HANDED: crate::counter::Counter = crate::counter::Counter::new();

impl ScanNode {
    /// The rows of the range out of their places in heap order, by the estimate of a table
    /// too big to model (`sizing::estimated_rank`, the places `next_heap_ordered` merges by):
    /// the range read once at the statement's snapshot for every row's place (8 bytes a
    /// row, dropped here), and once more, when some rows are out of place, for those rows'
    /// keys and the keys they come before.
    ///
    /// `probe`: a grouping's key columns. Where a window of `EST_PROBE_ROWS` rows holds more
    /// than `EST_WINDOW_GROUPS` distinct keys (or a row that can't be read in place) the
    /// scan is left to the serial path, with the ranks this pass goes on to make
    /// (nothing is listed, and the heap-order stream doesn't rank again). The first rows
    /// alone could hold few keys where the rest hold many: a window every `EST_PROBE_EVERY`.
    fn est_displaced(&self, start: &[u8], end: &[u8], snap: &crate::txn::Snap, probe: Option<&[usize]>, ctx: &ExecCtx) -> Result<EstDisplaced> {
        use super::heaporder::{displaced, is_set};
        use super::sizing::EstOrder;
        use crate::storage::batch::{FillRows, RowBatch};
        const FILL: usize = 4096;
        let table = &self.plan.table;
        let Some((_, writes)) = super::sizing::estimated_order(table, ctx) else {
            return Ok(EstDisplaced::AsStored);
        };
        let txn = ctx.txn.borrow();
        let mut batch = RowBatch::default();
        let mut ranks: Vec<u64> = Vec::new();
        // (Where each fill began, its row's position and key: the second pass reads from
        // the fills that hold a wanted row, not the range again.)
        let mut fills: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut last = None;
        // (Rows of a lesser rank than the row before. A run of L rows each of a lesser rank
        // than the one before holds one row of the longest rising run at most: as many rows
        // out of place as this count, at least.)
        let (mut descents, mut before) = (0usize, 0u64);
        // (The window of rows whose keys are being counted: a bit for each key's hash, 65,536
        // of them (two keys in a window share one about once in thirty: the count is that
        // much under), the bits set, its rows so far, and where the next window opens. A
        // hash set of the keys cost 420 instructions a row hashed, 1.7% of a grouping of
        // 1.2M rows.)
        let mut seen: Vec<u64> = if probe.is_some() { vec![0; 1024] } else { Vec::new() };
        let mut distinct = 0usize;
        let (mut win, mut next_win, mut many_keys) = (0usize, 0usize, false);
        let every = match EST_PROBE_EVERY_HERE.with(|c| c.get()) {
            0 => EST_PROBE_EVERY,
            n => n,
        };
        let mut scan = txn.scan_snap(start, end, snap).raw();
        loop {
            ctx.check()?;
            batch.clear();
            scan.fill(&mut batch, FILL)?;
            if batch.is_empty() {
                break;
            }
            fills.push((ranks.len(), batch.key(0).to_vec()));
            if let Some(cols) = probe
                && !many_keys
                && (win > 0 || ranks.len() >= next_win)
            {
                let n = batch.len().min(EST_PROBE_ROWS - win);
                for i in 0..n {
                    let Some(h) = stored_cols_hash(batch.get(i).1, cols) else {
                        many_keys = true;
                        break;
                    };
                    let bit = (h >> 24) as usize & 0xffff;
                    let (word, mask) = (bit >> 6, 1u64 << (bit & 63));
                    distinct += usize::from(seen[word] & mask == 0);
                    seen[word] |= mask;
                }
                win += n;
                if win == EST_PROBE_ROWS {
                    many_keys |= distinct > EST_WINDOW_GROUPS;
                    seen.fill(0);
                    (win, next_win, distinct) = (0, next_win + every, 0);
                }
            }
            // (The batch's rows ranked a few hundred under one hold of the estimate's lock,
            // each one's run looked for from the row before's: `sizing::estimated_ranks`.)
            let from = ranks.len();
            if !super::sizing::estimated_ranks(table, &batch, &mut last, &ctx.sess.db, &mut ranks) {
                // (A row without a place: the table's rows as stored, having no other.)
                super::sizing::estimated_order_found(table, EstOrder::Unplaced, writes, &ctx.sess.db);
                return Ok(EstDisplaced::AsStored);
            }
            for &t in &ranks[from..] {
                descents += usize::from(t < before);
                before = t;
            }
        }
        // (A last window cut short by the range's end, by its own rows.)
        many_keys |= win >= 512 && distinct > win / 2;
        // (Too many by that count alone: the longest rising run isn't looked for here, the
        // heap-order stream that takes the ranks finds it. Half a table's rows updated:
        // 360.4 -> 370.9 M with the run found twice.)
        if many_keys || descents > ranks.len() / EST_DISPLACED_SHARE {
            return Ok(EstDisplaced::Serial(Some(ranks)));
        }
        let (bits, _) = displaced(&ranks);
        let n: usize = bits.iter().map(|w| w.count_ones() as usize).sum();
        if n == 0 {
            // (In heap order after all.)
            super::sizing::estimated_order_found(table, EstOrder::InOrder, writes, &ctx.sess.db);
            return Ok(EstDisplaced::AsStored);
        }
        if n > ranks.len() / EST_DISPLACED_SHARE {
            // (Every row has its rank here: one without went the other way above.)
            return Ok(EstDisplaced::Serial(Some(ranks)));
        }
        // The displaced rows by place, each with the position of the run row after it: the
        // run's places rise with its positions, so one walk of both gives them.
        let mut moved: Vec<(u64, usize, Option<usize>)> =
            (0..ranks.len()).filter(|&i| is_set(&bits, i)).map(|i| (ranks[i], i, None)).collect();
        moved.sort_unstable();
        let mut m = 0;
        for (i, &t) in ranks.iter().enumerate() {
            if m == moved.len() {
                break;
            }
            if !is_set(&bits, i) {
                while m < moved.len() && moved[m].0 < t {
                    moved[m].2 = Some(i);
                    m += 1;
                }
            }
        }
        drop(ranks);
        // The keys at those positions: the rows' own and their anchors'.
        let mut want: Vec<usize> = moved.iter().flat_map(|&(_, i, a)| std::iter::once(i).chain(a)).collect();
        want.sort_unstable();
        want.dedup();
        let mut keys: Vec<Vec<u8>> = Vec::with_capacity(want.len());
        // (Read on from where the last wanted row was while the next is near; else from the
        // fill it is in. The rows out of place are few: a table of 1.2M rows with twelve
        // read 24 fills of its 293.)
        let mut scan = txn.scan_snap(start, end, snap).raw();
        let mut at = 0;
        batch.clear();
        while keys.len() < want.len() {
            ctx.check()?;
            let w = want[keys.len()];
            if w < at + batch.len() {
                keys.push(batch.key(w - at).to_vec());
                continue;
            }
            at += batch.len();
            if w >= at + 2 * FILL {
                let f = fills.partition_point(|f| f.0 <= w) - 1;
                scan = txn.scan_snap(&fills[f].1, end, snap).raw();
                at = fills[f].0;
            }
            batch.clear();
            scan.fill(&mut batch, FILL)?;
            if batch.is_empty() {
                break;
            }
        }
        if keys.len() < want.len() {
            // (The range read again gave fewer rows: not at one snapshot. The serial path.)
            return Ok(EstDisplaced::Serial(None));
        }
        let key = |i: usize| keys[want.binary_search(&i).expect("a wanted position")].clone();
        EST_DISPLACED_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // (Each one's place as its turn among them: rows of one place come in key order, as
        // the serial path's merge gives them.)
        Ok(EstDisplaced::Rows(moved.iter().enumerate().map(|(turn, &(_, i, a))| (key(i), turn as u64, a.map(key))).collect()))
    }
}

/// A serial scan reading its rows as the parallel workers do (`parscan::Lazy`): the filter's
/// kernel over the stored row in place, the columns decoded as it reads them, and a row made
/// only for the rows it keeps. The workers' per-row path, on the executor's thread.
struct LazyScan {
    d: super::parscan::Decode,
    buf: super::parscan::LazyBuf,
    /// The filter as comparisons run over the stored values (`kernel::StoredCmps`).
    cmps: Option<super::kernel::StoredCmps>,
}

impl ScanNode {
    /// The rows under `keys` an index or bitmap heap scan fetches: as stored, read as a
    /// plain sequential scan reads its rows (`toast`: the out-of-line values of the columns
    /// decoded, read then), when the statement has a snapshot and the rows aren't locked or
    /// read with their system columns; else with every value put back (`fetch_rows`).
    fn fetch_stored(&mut self, keys: &[Vec<u8>], ctx: &ExecCtx) -> Result<Vec<Option<bytes::Bytes>>> {
        // (A table that never stored a value out of line has rows only as stored.)
        let Some(snap) = ctx
            .snapshot()
            .filter(|_| self.plan.mark.is_none() && !self.plan.sys && super::sizing::tracked(self.plan.table.oid))
        else {
            // (Keys close together: one range read a batch at a time, the rows as stored when
            // none has values out of line.)
            if ctx.snapshot().is_some()
                && let Some(rows) = fetch_dense(keys, true, Some(&mut self.dscan), ctx)?
            {
                return Ok(rows);
            }
            if keys.len() < 4
                && let Some(rows) = self.fetch_kept(keys, ctx)?
            {
                return Ok(rows);
            }
            return match self.fetch_mask(ctx) {
                Some(m) => fetch_rows_cols(keys, &m, ctx),
                None => fetch_rows(keys, ctx),
            };
        };
        if !self.toast_ready(&snap, ctx) {
            return fetch_rows(keys, ctx);
        }
        get_sorted(&ctx.txn.borrow(), keys, &snap, false)
    }

    /// The columns its rows fetched by key are read for, in a store writing column blocks
    /// (storage format 5: their rows are made of those alone, `read_mask`). None: every column,
    /// or a store without them. Worked out at the first fetch.
    fn fetch_mask(&mut self, ctx: &ExecCtx) -> Option<Arc<[bool]>> {
        self.fmask
            .get_or_insert_with(|| {
                let other = self.am.is_some() || self.ios_cols.is_some();
                ctx.sess.db.store.colblocks().then(|| read_mask(&self.plan, self.need.as_deref(), self.proj.as_deref(), other)).flatten()
            })
            .clone()
    }

    /// (Debug builds: every column the scan reads now is one its bitmap's kept rows were made of,
    /// `kept_cols`: checked as it hands the first of them out. A masked row's other columns are
    /// NULL, so a reader of one would read a wrong NULL.)
    #[cfg(debug_assertions)]
    fn check_kept_cols(&mut self) {
        let Some(made) = self.kept_cols.take() else { return };
        let now = read_mask(&self.plan, self.need.as_deref(), self.proj.as_deref(), self.am.is_some() || self.ios_cols.is_some());
        let ok = now.as_deref().is_some_and(|n| n.iter().enumerate().all(|(i, &r)| !r || made.get(i).copied().unwrap_or(false)));
        assert!(ok, "a bitmap scan's kept rows hand out a column they weren't made of: made {made:?}, read {now:?}");
    }

    /// The scan's reader of its rows' out-of-line values (`toast`), made as a scan of the
    /// table's rows has it, for rows fetched as stored. False: there is none to make.
    fn toast_ready(&mut self, snap: &crate::txn::Snap, ctx: &ExecCtx) -> bool {
        if self.toast.is_none() {
            let t = self.plan.table.oid;
            let (start, end) = (index_prefix(t, 0), index_prefix(t, 1));
            let Some(src) = ctx.txn.borrow().scan_snap(&start, &end, snap).source().cloned() else {
                return false;
            };
            self.toast = Some(std::cell::RefCell::new(crate::txn::toast::Reader::new(src)));
        }
        true
    }

    /// `fetch_stored` of one key (a unique key's row): the same reads, without the vectors
    /// a batch of keys takes.
    fn fetch_stored_one(&mut self, key: &[u8], ctx: &ExecCtx) -> Result<Option<bytes::Bytes>> {
        let Some(snap) = ctx.snapshot() else {
            return Ok(self.fetch_stored(&[key.to_vec()], ctx)?.pop().flatten());
        };
        let raw = self.plan.mark.is_none() && !self.plan.sys && super::sizing::tracked(self.plan.table.oid);
        if raw {
            if !self.toast_ready(&snap, ctx) {
                return Ok(fetch_rows(&[key.to_vec()], ctx)?.pop().flatten());
            }
        } else {
            // (`fetch_kept` reads from its second call on through a scan it keeps: those as
            // `fetch_stored` reads them. Its first is counted as it counts it; `fetch_dense`
            // takes no single key.)
            if self.fetch_calls > 0 {
                return Ok(self.fetch_stored(&[key.to_vec()], ctx)?.pop().flatten());
            }
            self.fetch_calls += 1;
        }
        ctx.txn.borrow().get_one_snap(key, &snap, !raw)
    }

    /// `fetch_rows` of a few keys at the statement's snapshot through one scan kept from call
    /// to call (`fscan`), sought to each key (`Txn::reseek_snap`): the next of ascending
    /// lookups (a nested loop's inner rows, an index's entries in its table's order) reads on
    /// in the blocks the last one read, instead of a lookup from the top each. Values are put
    /// back as `fetch_rows` puts them. None: no statement snapshot, or the scan's first fetch.
    fn fetch_kept(&mut self, keys: &[Vec<u8>], ctx: &ExecCtx) -> Result<Option<Vec<Option<bytes::Bytes>>>> {
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        // (A single lookup costs less than setting up a scan to keep: pgbench's point reads.)
        self.fetch_calls += 1;
        if self.fetch_calls == 1 {
            return Ok(None);
        }
        let txn = ctx.txn.borrow();
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            // Include the timestamp suffix of every physical version of this user key.
            let end = prefix_end(k);
            let kept = self.fscan.take().and_then(|mut it| txn.reseek_snap(&mut it, k, &end, &snap).then_some(it));
            let mut it = kept.unwrap_or_else(|| Box::new(txn.scan_snap(k, &end, &snap)));
            out.push(match it.next() {
                Some(r) => {
                    let (rk, v) = r?;
                    (rk == *k).then_some(v)
                }
                None => None,
            });
            self.fscan = Some(it);
        }
        Ok(Some(out))
    }

    /// Whether this scan's rows go through `LazyScan` (decided once): a plain sequential
    /// scan, its filter one with a kernel, no row locks, system columns or index entries.
    fn lazy_scan(&mut self, ctx: &ExecCtx) -> Option<&mut LazyScan> {
        if self.lazy.is_none() {
            let p = &self.plan;
            let plain = self.ios_cols.is_none()
                && self.am.is_none()
                && self.keys.is_none()
                && self.only.is_none()
                && self.sample.is_none()
                && p.index.is_none()
                && matches!(p.access, Access::Seq | Access::Unplanned)
                && p.mark.is_none()
                && !p.sys;
            let filter = p.filter.as_ref().filter(|_| plain).and_then(|f| super::kernel::compile_bound(f, ctx));
            self.lazy = Some(filter.map(|f| {
                let d = super::parscan::Decode {
                    need: self.need.as_deref().map(Arc::from),
                    late: super::parscan::late_cols(self.need.as_deref(), self.above.as_deref(), &p.table.columns.iter().map(|c| c.ty.clone()).collect::<Vec<_>>()),
                    need_raw: None,
                    missing: p.table.columns.iter().map(|c| c.missing.clone()).collect(),
                    types: p.table.columns.iter().map(|c| c.ty.clone()).collect(),
                    with_key: p.with_key,
                    filter: Some(f),
                    filtered: true,
                    spec: None,
                    stages: Vec::new(),
                    ios: None,
                    extra: Vec::new(),
                    drop: Vec::new(),
                    raw: Vec::new(),
                    topk: None,
                    toast: None,
                    vplan: Default::default(),
                    keyed: None,
                    ahead: None,
                    proj: None,
                };
                let buf = super::parscan::LazyBuf::new(&d);
                let cmps = d.filter.as_ref().and_then(super::kernel::StoredCmps::of);
                Box::new(LazyScan { d, buf, cmps })
            }));
        }
        self.lazy.as_mut().unwrap().as_deref_mut()
    }

    /// The row stored under `key` through `LazyScan`: None when this scan or this row
    /// doesn't go that way (a row with out-of-line values, or of a table whose reads are
    /// noted: `sizing::note_read`); Some((None, _)) when the filter rejects it; else the row,
    /// and whether the filter was decided on it.
    fn lazy_row(&mut self, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<Option<(Option<Row>, bool)>> {
        let t = self.plan.table.oid;
        if crate::storage::toast::has_external(bytes) || super::sizing::tracked(t) {
            return Ok(None);
        }
        let Some(LazyScan { d, buf, cmps }) = self.lazy_scan(ctx) else {
            return Ok(None);
        };
        // (Comparisons over the stored values first: a row they reject is never read.)
        let fast = match cmps {
            Some(c) => row_data_fast(bytes).and_then(|d| c.passes(d)),
            None => None,
        };
        if fast == Some(false) {
            return Ok(Some((None, true)));
        }
        let row = buf.read(d, key, bytes)?;
        let pass = fast.or_else(|| d.filter.as_ref().and_then(|f| f.passes(&row)));
        if pass == Some(false) {
            return Ok(Some((None, true)));
        }
        let row = if pass.is_some() { row.into_row_passed()? } else { row.into_row()? };
        Ok(Some((Some(row), pass.is_some())))
    }

    /// Whether the filter keeps the stored row `bytes` under `key` (count(*)'s rows: read
    /// in place through `LazyScan` where `lazy_row` would, no row made when the kernel
    /// decides).
    fn count_keeps(&mut self, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<bool> {
        let t = self.plan.table.oid;
        if !crate::storage::toast::has_external(bytes)
            && !super::sizing::tracked(t)
            && let Some(LazyScan { d, buf, cmps }) = self.lazy_scan(ctx)
        {
            if let Some(c) = cmps
                && let Some(pass) = row_data_fast(bytes).and_then(|d| c.passes(d))
            {
                return Ok(pass);
            }
            let row = buf.read(d, key, bytes)?;
            if let Some(pass) = d.filter.as_ref().and_then(|f| f.passes(&row)) {
                return Ok(pass);
            }
            let r = row.into_row()?;
            return eval_bool(self.plan.filter.as_ref().expect("a filter"), &r, ctx);
        }
        let r = self.full_row(key, bytes, ctx)?;
        eval_bool(self.plan.filter.as_ref().expect("a filter"), &r, ctx)
    }
}

impl ScanNode {
    /// A stored row as this scan emits it: columns, then the key and system columns if asked.
    /// The columns a row's filter reads, when the row's other columns read include one
    /// passed by reference (text, numeric, an extension type's: decoding allocates) the
    /// filter doesn't read (decided once; None: the filter goes over the whole row).
    fn prefilter_mask(&mut self) -> Option<Rc<[bool]>> {
        if self.prefilter.is_none() {
            let p = &self.plan;
            // (No mask: every column read.)
            let need = |i: usize| self.need.as_ref().is_none_or(|n| n.get(i).copied().unwrap_or(false));
            let mask = match self.rest.as_deref().or(p.filter.as_ref()) {
                Some(f) if p.mark.is_none() && !matches!(p.access, Access::Tid { .. } | Access::TidRange(_)) => {
                    super::need::of([f]).filter(|fm| {
                        p.table.columns.iter().enumerate().any(|(i, c)| {
                            need(i)
                                && !fm.get(i).copied().unwrap_or(false)
                                && (matches!(&c.ty, crate::types::DataType::Base(b) if b.ext != 0)
                                    || !c.ty.by_value())
                        })
                    })
                }
                _ => None,
            };
            self.prefilter = Some(mask.map(Rc::from));
        }
        self.prefilter.clone().flatten()
    }

    /// Whether `emit` would decide this scan's filter over a row's stored values before
    /// anything else it does with the row (its `early` path): a filter, no index-only columns,
    /// no predicate locks (SSI locks a fetched row first), not implied by the key range, no
    /// fetch to note (a sequential scan's).
    /// Made ready here: the filter's kernel (`kfilter`), and whether it has stored-value
    /// comparisons.
    /// `next_heap_ordered`'s held pass over a kept hot range (`Txn::scan_snap_kept`): its one
    /// range opened as `seek` opens it, but only with the rows that the filter's stored-value
    /// comparisons don't reject (`stored_rejects`), the others counted in `rejected`. A row
    /// without its TID is taken (the pass then reads them all its other way). False: not
    /// opened (no kept range holds it, or our writes may be in it).
    fn open_kept(&mut self, ctx: &ExecCtx, rejected: &mut u32) -> Result<bool> {
        // (Its ranges' bounds read below: the scan begins now.)
        let b = self.begin(ctx)?;
        if self.iter.is_some() || self.cur_range != 0 || self.range_count() != 1 || self.rev || self.skip.is_some() {
            return Ok(false);
        }
        let Some(snap) = ctx.snapshot() else { return Ok(false) };
        let Some(Some((_, Some(c)))) = &self.kfilter else { return Ok(false) };
        let (start, end) = &ranges_of(&self.phase, b)[0];
        let mut keep = |v: &[u8]| {
            if !matches!(v.first(), Some(&(ROW_HEADER_TID | ROW_HEADER_TID_EXT))) {
                return true;
            }
            let rejects = !crate::storage::toast::has_external(v) && row_data_fast(v).and_then(|d| c.passes(d)) == Some(false);
            *rejected += rejects as u32;
            !rejects
        };
        let Some(it) = ctx.txn.borrow().scan_snap_kept(start, end, &snap, &mut keep) else {
            return Ok(false);
        };
        // (As `seek` reads a plain scan's rows: as stored.)
        let plain = self.plan.mark.is_none()
            && self.sample.is_none()
            && self.only.is_none()
            && !self.plan.sys
            && !matches!(self.plan.access, Access::Tid { .. } | Access::TidRange(_));
        let it = match it.source() {
            Some(src) if plain => {
                self.toast = Some(std::cell::RefCell::new(crate::txn::toast::Reader::new(src.clone())));
                it.raw()
            }
            _ => it,
        };
        debug_assert!(matches!(self.phase, Phase::Begun(_)), "a scan read before it began");
        self.iter = Some(StoreIter::Fwd(Box::new(it)));
        self.cur_range = 1;
        HEAP_ORDER_KEPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(true)
    }

    fn early_filter(&mut self, ctx: &ExecCtx) -> bool {
        let plan = &self.plan;
        if plan.filter.is_none()
            || plan.index.is_some()
            || self.keys.is_some()
            || self.ios_cols.is_some()
            || self.implied
            || predicate_locked(&plan.table, ctx)
        {
            return false;
        }
        let k = self.kfilter.get_or_insert_with(|| {
            plan.filter.as_ref().and_then(|f| super::kernel::compile_bound(f, ctx)).map(|k| {
                let c = super::kernel::StoredCmps::of(&k);
                (k, c)
            })
        });
        matches!(k, Some((_, Some(_))))
    }

    /// Whether the filter's stored-value comparisons (`StoredCmps`, `filter_kernel`'s first
    /// step) reject the row `rb` holds now; false when they don't decide it.
    fn stored_rejects(&mut self) -> bool {
        let Some(Some((_, Some(c)))) = &self.kfilter else { return false };
        let Some((_, v)) = self.rb.peek() else { return false };
        !crate::storage::toast::has_external(v) && row_data_fast(v).and_then(|d| c.passes(d)) == Some(false)
    }

    /// The scan's filter decided by its kernel (None: left to `eval`) for the stored row
    /// `bytes` (an index scan's rows, their conditions checked again; a row whose filter reads
    /// a few of its columns): over the stored values first (`StoredCmps`), else over `row`.
    fn filter_kernel(&mut self, bytes: &[u8], row: Option<&Row>, ctx: &ExecCtx) -> Option<bool> {
        let stored = self.ios_cols.is_none() && !crate::storage::toast::has_external(bytes);
        let (k, cmps) = self.kfilter_made(ctx).as_ref()?;
        if stored
            && let Some(c) = cmps
            && let Some(pass) = row_data_fast(bytes).and_then(|d| c.passes(d))
        {
            return Some(pass);
        }
        k.passes(row?)
    }

    /// The scan's filter as its kernel (`kfilter`), made at its first row.
    fn kfilter_made(&mut self, ctx: &ExecCtx) -> &Option<(super::kernel::K, Option<super::kernel::StoredCmps>)> {
        let filter = self.rest.as_deref().or(self.plan.filter.as_ref());
        self.kfilter.get_or_insert_with(|| {
            filter.and_then(|f| super::kernel::compile_bound(f, ctx)).map(|k| {
                let c = super::kernel::StoredCmps::of(&k);
                (k, c)
            })
        })
    }

    /// `full_row` made of just the columns `cols` (`proj`): only those decoded, the ones
    /// before stepped over, when the row has no values out of line and its table no values
    /// tracked (`sizing::note_read` notes a whole row's), else taken out of the whole row.
    fn projected_row(&self, key: &[u8], bytes: &[u8], cols: &[u32], ctx: &ExecCtx) -> Result<Row> {
        let t = &self.plan.table;
        if (self.toast.is_some() && crate::storage::toast::has_external(bytes)) || super::sizing::tracked(t.oid) {
            return Ok(pick_columns(self.full_row(key, bytes, ctx)?, cols));
        }
        let (_, data) = split_header(bytes)?;
        let mut row = Vec::with_capacity(cols.len());
        let n = crate::storage::row::decode_cols(data, cols, &mut row)?;
        // (Columns added after the row was written: their defaults.)
        for &c in &cols[row.len()..] {
            debug_assert!(c as usize >= n);
            row.push(t.columns[c as usize].missing.clone().unwrap_or(Value::Null));
        }
        Ok(row)
    }

    /// Debug builds' re-checks of a filter the key range applies: the row of the columns `f`
    /// reads alone, so a check reads no value the scan doesn't (an out-of-line value of a
    /// column only the projection reads, fetched again, was counted twice: `toast_storage`).
    #[cfg(debug_assertions)]
    fn filter_row(&self, key: &[u8], bytes: &[u8], f: &crate::sql::expr::Expr, ctx: &ExecCtx) -> Result<Row> {
        let Some(need) = super::need::of([f]) else { return self.full_row(key, bytes, ctx) };
        if self.toast.is_some() && crate::storage::toast::has_external(bytes) {
            return self.row_ext(key, bytes, Some(&need), None, ctx);
        }
        scan_row_need(&self.plan, key, bytes, &need, ctx)
    }

    fn full_row(&self, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<Row> {
        if self.toast.is_some() && crate::storage::toast::has_external(bytes) {
            return self.row_ext(key, bytes, self.need.as_deref(), None, ctx);
        }
        match &self.need {
            Some(need) => scan_row_need(&self.plan, key, bytes, need, ctx),
            None => scan_row(&self.plan, key, bytes, ctx),
        }
    }

    /// A row read as stored (`toast`) with out-of-line values, as `full_row` makes it: the
    /// columns `need` marks (None: all) decoded, the out-of-line ones read and decoded in
    /// place. `done`: the row's columns some decoded already (the filter's, `prefilter`),
    /// which are kept.
    fn row_ext(&self, key: &[u8], bytes: &[u8], need: Option<&[bool]>, done: Option<(Row, &[bool])>, ctx: &ExecCtx) -> Result<Row> {
        let t = &self.plan.table;
        let ncols = t.columns.len();
        let (xmin, data) = split_header(bytes)?;
        let mut mask: Vec<bool> = (0..ncols).map(|i| need.is_none_or(|n| n.get(i).copied().unwrap_or(false))).collect();
        let mut row = match done {
            Some((mut r, had)) => {
                r.truncate(ncols);
                for (m, h) in mask.iter_mut().zip(had) {
                    *m &= !*h;
                }
                r
            }
            None => vec![Value::Null; ncols],
        };
        let reader = self.toast.as_ref().expect("a scan reading rows as stored");
        crate::storage::toast::decode_into(key, data, &mask, &mut row, &mut |k| reader.borrow_mut().fetch(k))?;
        // (Columns added since the row was stored.)
        let stored = crate::storage::sst::get_varint(data, &mut 0)? as usize;
        for (i, c) in t.columns.iter().enumerate().skip(stored) {
            if mask[i] {
                row[i] = c.missing.clone().unwrap_or(Value::Null);
            }
        }
        super::sizing::note_read(t.oid, xmin, Some(key), &row);
        scan_row_rest(&self.plan, key, bytes, row, ctx)
    }

    /// The columns the filter reads, when a row read as stored has out-of-line values: the
    /// filter goes first, over those, and the other values are read only for the rows it
    /// keeps (None: no filter, or the row has none).
    fn external_prefilter(&mut self, bytes: &[u8]) -> Option<Rc<[bool]>> {
        if self.toast.is_none() || !crate::storage::toast::has_external(bytes) {
            return None;
        }
        if self.filter_cols.is_none() {
            let f = self.rest.as_deref().or(self.plan.filter.as_ref());
            self.filter_cols = Some(f.and_then(|f| super::need::of([f])).map(Rc::from));
        }
        self.filter_cols.clone().flatten()
    }

    /// An index-only scan's row from its index entry (`ios_cols`): the index's columns,
    /// the others NULL (nothing reads them), then the key if asked. An entry that doesn't
    /// decode (it can't: the types were checked) has its row read after all.
    fn index_row(
        &self,
        cols: &[(usize, crate::types::DataType, bool)],
        key: &[u8],
        entry: &[u8],
        ctx: &ExecCtx,
    ) -> Result<Row> {
        let mut row = vec![Value::Null; self.plan.table.columns.len()];
        // (Past the table and index ids.)
        let mut pos = 8;
        // (Up to the last column read: a count(*)'s rows decode nothing.)
        let read = match &self.need {
            Some(need) => cols.iter().rposition(|c| need.get(c.0).copied().unwrap_or(true)).map_or(0, |i| i + 1),
            None => cols.len(),
        };
        for (col, ty, desc) in &cols[..read] {
            match crate::storage::keys::decode_index_value(entry, &mut pos, ty, *desc) {
                Some(v) => row[*col] = v,
                None => {
                    let bytes = fetch_rows(&[key.to_vec()], ctx)?.pop().flatten();
                    let Some(bytes) = bytes else {
                        return Err(crate::error::internal("index entry without its row"));
                    };
                    return self.full_row(key, &bytes, ctx);
                }
            }
        }
        if self.plan.with_key {
            row.push(Value::Bytea(Arc::from(key)));
        }
        ROWS_FROM_INDEX_ENTRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(row)
    }

    /// An index-only scan's row from its index entry as it goes up: the columns the
    /// projection above asked for (`proj`, which `project_columns` gives an index-only scan
    /// only of its index's columns), in that order, decoded up to the last of them; else
    /// `index_row`'s whole row.
    fn ios_row(
        &self,
        cols: &[(usize, crate::types::DataType, bool)],
        key: &[u8],
        entry: &[u8],
        ctx: &ExecCtx,
    ) -> Result<Row> {
        let Some(proj) = self.proj.as_deref() else {
            return self.index_row(cols, key, entry, ctx);
        };
        let made;
        let (slots, read) = match &self.ios_slots {
            Some((s, r)) => (&s[..], *r),
            None => {
                made = ios_slots_of(cols, proj);
                (&made.0[..], made.1)
            }
        };
        let mut row = vec![Value::Null; proj.len()];
        // (Past the table and index ids.)
        let mut pos = 8;
        for ((_, ty, desc), &slot) in cols[..read].iter().zip(slots) {
            match crate::storage::keys::decode_index_value(entry, &mut pos, ty, *desc) {
                Some(v) => {
                    if slot != u32::MAX {
                        row[slot as usize] = v;
                    }
                }
                None => return Ok(pick_columns(self.index_row(cols, key, entry, ctx)?, proj)),
            }
        }
        ROWS_FROM_INDEX_ENTRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(row)
    }
}

/// A table row's columns `cols` (ascending), in that order.
fn pick_columns(mut row: Row, cols: &[u32]) -> Row {
    for (i, &c) in cols.iter().enumerate() {
        row.swap(i, c as usize);
    }
    row.truncate(cols.len());
    row
}

/// `scan_row` decoding only the table columns `need` marks (the others NULL). The values
/// decoded are noted as read (`sizing::note_read`) as a whole row's are: a column not
/// decoded can't be carried anywhere.
fn scan_row_need(plan: &ScanPlan, key: &[u8], bytes: &[u8], need: &[bool], ctx: &ExecCtx) -> Result<Row> {
    let t = &plan.table;
    let (xmin, data) = split_header(bytes)?;
    // (Room for the key and system columns `scan_row_rest` adds: no reallocation per row.)
    let mut row = crate::storage::row::decode_row_need_spare(data, need, rest_len(plan))?;
    if row.len() < t.columns.len() {
        for (i, c) in t.columns.iter().enumerate().skip(row.len()) {
            row.push(match need.get(i) {
                Some(true) => c.missing.clone().unwrap_or(Value::Null),
                _ => Value::Null,
            });
        }
    }
    row.truncate(t.columns.len());
    super::sizing::note_read(t.oid, xmin, Some(key), &row);
    scan_row_rest(plan, key, bytes, row, ctx)
}

/// A stored row as scan `plan` emits it: columns, then the key and system columns if asked.
fn scan_row(plan: &ScanPlan, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<Row> {
    // (Every column, as `scan_row_need` decodes them: sized once with the key and system
    // columns.)
    static ALL: [bool; 1664] = [true; 1664];
    if let Some(all) = ALL.get(..plan.table.columns.len()) {
        return scan_row_need(plan, key, bytes, all, ctx);
    }
    let row = decode_table_row_at(&plan.table, Some(key), bytes)?;
    scan_row_rest(plan, key, bytes, row, ctx)
}

/// The values `scan_row_rest` adds after a row's columns.
fn rest_len(plan: &ScanPlan) -> usize {
    plan.with_key as usize + if plan.sys { NUM_SYS_COLS } else { 0 }
}

/// The key and system columns after a scanned row's columns, if the scan asks for them.
fn scan_row_rest(plan: &ScanPlan, key: &[u8], bytes: &[u8], mut row: Row, ctx: &ExecCtx) -> Result<Row> {
    if plan.with_key {
        row.push(Value::Bytea(Arc::from(key)));
    }
    if plan.sys {
        row.extend(version_sys(plan.table.oid, key, bytes, ctx)?);
    }
    Ok(row)
}

/// The system columns of the version `bytes` of table `t`'s row `key`.
pub(crate) fn version_sys(t: u32, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<[Value; NUM_SYS_COLS]> {
    let xmin = row_xmin(bytes)?;
    let mut sys = sys_values(key, xmin, 0, t);
    // The heap TID the version was written at, when it was modelled, and the
    // command id its tuple header holds (cmin and cmax both read t_cid) and its raw
    // xmax (a deleter's, an updater's, a locker's or a MultiXactId).
    let modelled = match stored_tid(bytes) {
        Some((b, o)) => {
            sys[0] = Value::Tid(b, o);
            super::sizing::raw_cid(t, (b, o), &ctx.sess.db).map(|(c, xmax)| {
                sys[2] = Value::Oid(c);
                sys[3] = Value::Oid(xmax as u32);
                sys[4] = Value::Oid(c);
            })
        }
        // (Too big to model: where its estimate placed it, for a table keyed by row ids.)
        None => {
            let (b, o) = shown_tid(t, key, bytes, ctx);
            sys[0] = Value::Tid(b, o);
            None
        }
    };
    // (Too big to model: a lock's xmax is kept apart.)
    if modelled.is_none()
        && let Some(x) = super::sizing::estlocks::xmax_of(t, key, xmin, &ctx.sess.db)
    {
        sys[3] = Value::Oid(x.raw as u32);
    }
    Ok(sys)
}

/// EvalPlanQual (a LockRows rechecking a row a concurrent update changed): the scan returns
/// its test row, if it has one and it passes the scan's own conditions (its filter, and
/// the index or TID conditions it reads by: ExecScanFetch's recheck), else nothing.
fn epq_scan(s: &ScanPlan, test: Option<&(Vec<u8>, bytes::Bytes)>, ctx: &ExecCtx) -> Result<BoxNode> {
    fn bitmap_ok(q: &crate::sql::plan::BitmapQual, row: &Row, ctx: &ExecCtx) -> Result<bool> {
        use crate::sql::plan::BitmapQual as B;
        Ok(match q {
            B::Index { quals, .. } => {
                for x in quals {
                    if !eval_bool(&x.orig, row, ctx)? {
                        return Ok(false);
                    }
                }
                true
            }
            B::And(list) => {
                for x in list {
                    if !bitmap_ok(x, row, ctx)? {
                        return Ok(false);
                    }
                }
                true
            }
            B::Or(list) => {
                for x in list {
                    if bitmap_ok(x, row, ctx)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }
    let Some((key, bytes)) = test else {
        return Ok(Box::new(super::nodes::VecNode::new(Vec::new())));
    };
    let row = scan_row(s, key, bytes, ctx)?;
    let mut ok = match &s.filter {
        Some(f) => eval_bool(f, &row, ctx)?,
        None => true,
    };
    if ok {
        ok = match &s.access {
            Access::Index { quals, .. } => {
                let mut all = true;
                for q in quals {
                    if !eval_bool(&q.orig, &row, ctx)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            Access::Bitmap(q, _) => bitmap_ok(q, &row, ctx)?,
            Access::Tid { quals, .. } => {
                let mut any = quals.is_empty();
                for q in quals {
                    if eval_bool(q, &row, ctx)? {
                        any = true;
                        break;
                    }
                }
                any
            }
            Access::TidRange(quals) => {
                let mut all = true;
                for q in quals {
                    if !eval_bool(q, &row, ctx)? {
                        all = false;
                        break;
                    }
                }
                all
            }
            Access::Seq | Access::Unplanned => true,
        };
    }
    Ok(Box::new(super::nodes::VecNode::new(if ok { vec![row] } else { Vec::new() })))
}

/// A foreign row's copy as its row mark's key (ROW_MARK_COPY's whole-row column): the
/// table's key prefix, as a stored row's (so an inheritance tree's mark names its member),
/// then the row's columns encoded.
pub fn copy_key(oid: u32, cols: &[Value]) -> Vec<u8> {
    let mut k = crate::storage::keys::index_prefix(oid, 0);
    crate::storage::row::encode_row_into(&mut k, cols);
    k
}

/// EvalPlanQual over a foreign table's scan: its row mark's copy of the row (`copy_key`),
/// if it has one and the copy still passes the scan's conditions, remote ones included
/// (ForeignRecheck's fdw_recheck_quals); else nothing. No remote query runs.
fn epq_copy_scan(s: &ScanPlan, key: Option<&[u8]>, ctx: &ExecCtx) -> Result<BoxNode> {
    let none = || Ok(Box::new(super::nodes::VecNode::new(Vec::new())) as BoxNode);
    let Some(key) = key.filter(|k| k.len() >= 8) else { return none() };
    let mut row = crate::storage::row::decode_row(&key[8..])?;
    row.resize(s.table.columns.len(), Value::Null);
    if s.with_key {
        row.push(Value::Bytea(Arc::from(key)));
    }
    if s.sys {
        row.extend([Value::Tid(u32::MAX, 0), Value::Oid(0), Value::Oid(0), Value::Oid(0), Value::Oid(0), Value::Oid(s.table.oid)]);
    }
    if let Some(f) = &s.filter
        && !eval_bool(f, &row, ctx)?
    {
        return none();
    }
    Ok(Box::new(super::nodes::VecNode::new(vec![row])))
}

/// Worker threads for a parallel scan: max_parallel_workers_per_gather's, plus one in
/// place of the leader (this thread takes the rows), 0: none; and the pool they come
/// from (max_parallel_workers, shared by the process's scans).
/// The chunks an inline scan (`ParScan::start_inline`) is cut into: each one's rows are
/// held from its reading until they are taken.
const INLINE_CHUNKS: usize = 16;

/// The least pages of a table scanned inline: under it, the serial path.
const INLINE_MIN_PAGES: u32 = 32;
/// Fewer rows than this are fetched by their keys on the statement's thread.
const MIN_KEYS: usize = 4096;

/// The pages from which a modelled heap's scan runs in workers rather than inline (8 MB,
/// min_parallel_table_scan_size's default).
const INLINE_MAX_PAGES: u32 = 1024;

fn parallel_workers(ctx: &ExecCtx) -> (usize, usize) {
    let (pool, per_gather) = ctx.sess.settings.borrow().hot().parallel_workers;
    let n = per_gather.min(pool);
    (if n == 0 { 0 } else { (n + 1).min(8) }, pool.max(n + 1))
}

/// Whether the first condition can read its initplans before its row: a kernel call on
/// columns, constants and one scalar initplan, or IN on a plain column. Other shapes stay
/// serial: ANY skips its left expression over an empty right side, and row expressions
/// can fail or have effects before a later initplan is reached.
fn initplans_first(f: &Expr, ctx: &ExecCtx) -> bool {
    use crate::sql::expr::SubqueryKind;
    if !ctx.outer.borrow().is_empty() {
        return false;
    }
    let first = match f {
        Expr::And(v) => match v.first() {
            Some(e) => e,
            None => return false,
        },
        e => e,
    };
    fn bare(mut e: &Expr) -> &Expr {
        while let Expr::Relabel(x, _) | Expr::SqlSyntax(x) = e {
            e = x;
        }
        e
    }
    let mut first = bare(first);
    while let Expr::Not(x) = first {
        first = bare(x);
    }
    let scalar = |e: &Expr| matches!(bare(e), Expr::Subquery(s)
        if s.params.is_empty() && s.func.is_none() && s.kind == SubqueryKind::Scalar);
    match first {
        Expr::Call(d, args, _) if d.volatility == 'i' && !d.spread => {
            if args.iter().filter(|a| scalar(a)).count() != 1
                || !args.iter().all(|a| scalar(a) || matches!(bare(a), Expr::Col(..) | Expr::Const(..)))
            {
                return false;
            }
            let placeholder = first.clone().transform(&mut |e| Ok(match e {
                Expr::Subquery(s) => Expr::Const(Value::Null, s.ty.clone()),
                e => e,
            }));
            placeholder.ok().is_some_and(|e| super::kernel::compile(&e).is_some())
        }
        Expr::Subquery(s) => s.params.is_empty()
            && s.func.is_none()
            && s.kind == SubqueryKind::Any
            && matches!(&s.left[..], [e] if matches!(bare(e), Expr::Col(..)))
            && matches!(&s.ops[..], [op] if op.name == "=" && op.strict && op.volatility == 'i')
            && s.test_op.is_none(),
        _ => false,
    }
}

/// An entry filter that cannot fail when read ahead. Run an IN subplan
/// only after finding a first entry, and only if computing its list cannot
/// fail before that entry has been counted. Other subplans stay serial.
fn probe_filter(f: &Expr, ctx: &ExecCtx) -> bool {
    use crate::sql::plan::Plan;
    use super::kernel::{K, StoredCmps, compile};
    let mut e = f;
    while let Expr::Not(x) | Expr::SqlSyntax(x) | Expr::Relabel(x, _) = e {
        e = x;
    }
    let Expr::Subquery(s) = e else { return false };
    let Plan::Project { input, exprs } = &*s.plan else { return false };
    let Plan::Scan(scan) = &**input else { return false };
    let int = |t: &crate::types::DataType| matches!(t, crate::types::DataType::Int2 | crate::types::DataType::Int4 | crate::types::DataType::Int8);
    initplans_first(f, ctx) && matches!(&s.ops[..], [op] if op.oid < crate::catalog::FIRST_USER_OID && op.args.iter().all(int))
        && matches!(exprs.as_slice(), [Expr::Col(..)]) && matches!(scan.access, Access::Seq)
        && super::memo_safe(&s.plan) && !scan.table.columns.iter().any(|c| c.virtual_gen)
        && scan.filter.as_ref().is_none_or(|f| compile(f).is_some_and(|k| match &k {
            // A trailing escape can raise 22025 only when a row reaches it.
            K::Like(x, pat, _) => matches!(**x, K::Col(_)) && pat.by_bytes(),
            _ => StoredCmps::of(&k).is_some_and(|c| c.exact()),
        }))
}

/// An IN sub-select's rows put in as a list of at most this many values (more: left as
/// it is, to the executor's thread).
const INITPLAN_LIST_MAX: usize = 4096;

/// `f` with the initplans of its first condition (`initplans_first`) run and put in: a
/// scalar one as its value, `x IN (sub-select)` as `x IN (its values)` (`=` over a list
/// is ANY's: NULLs alike; none: false, for a plain column `x`). For a scan that has a row
/// (whose filter would run them at it).
fn initplans_put_in(f: &Expr, ctx: &ExecCtx) -> Result<Expr> {
    use crate::sql::expr::SubqueryKind;
    let put = |e: Expr| {
        e.transform(&mut |x| match x {
            Expr::Subquery(s) if s.params.is_empty() && s.kind == SubqueryKind::Scalar => {
                Ok(Expr::Const(ctx.eval_subquery(&s, &[])?, s.ty.clone()))
            }
            Expr::Subquery(s) if s.params.is_empty() && s.kind == SubqueryKind::Any && s.left.len() == 1 && s.ops.len() == 1 => {
                let rows = ctx.subquery_rows(&s, &[], None)?;
                let op = s.ops[0].clone();
                let ty = op.args.get(1).cloned().unwrap_or_else(|| s.left[0].ty());
                Ok(match rows.len() {
                    0 if matches!(s.left[0], Expr::Col(..)) => Expr::Const(Value::Bool(false), crate::types::DataType::Bool),
                    n if n > 0 && n <= INITPLAN_LIST_MAX && rows.iter().all(|r| r.len() == 1) => Expr::InList(
                        Box::new(s.left[0].clone()),
                        rows.iter().map(|r| (Expr::Const(r[0].clone(), ty.clone()), op.clone())).collect(),
                        false,
                    ),
                    _ => Expr::Subquery(s),
                })
            }
            x => Ok(x),
        })
    };
    Ok(match f.clone() {
        Expr::And(mut v) => {
            let first = put(v.remove(0))?;
            v.insert(0, first);
            Expr::And(v)
        }
        e => put(e)?,
    })
}

/// A parallel scan's chunk boundaries in [start, end): `split_keys`' cuts moved onto the
/// keys there are (ascending, each once). A cut made of interpolated bytes can extend a
/// key: the store bounds its sources by keys with their versions appended, the transaction
/// its own writes by keys alone, so such a key went to the chunk after the cut from the
/// store and its own write (a delete) to the chunk before: deleted rows came back. A key
/// itself never extends another (keys are prefix-free), so both agree on it. `fixed`: every
/// key in the range is as long as `fixed`'s (a table's rows by row id): a cut cut to that length
/// extends none, and no key is looked up.
pub(crate) fn keyed_cuts(
    txn: &crate::txn::Txn,
    cuts: Vec<Vec<u8>>,
    start: &[u8],
    end: &[u8],
    snap: &crate::txn::Snap,
    fixed: Option<usize>,
) -> Result<Vec<Vec<u8>>> {
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(cuts.len());
    if let Some(n) = fixed {
        for mut c in cuts {
            c.truncate(n);
            if c.as_slice() > start && c.as_slice() < end && out.last().is_none_or(|l| *l < c) {
                out.push(c);
            }
        }
        return Ok(out);
    }
    for c in cuts {
        let Some((k, _)) = txn.scan_snap(&c, end, snap).next().transpose()? else {
            break;
        };
        if k.as_slice() > start && out.last().is_none_or(|l| *l < k) {
            out.push(k);
        }
    }
    Ok(out)
}

impl ScanNode {
    /// Whether this scan of [start, end) reads too little for workers, as PostgreSQL gives a
    /// scan none (compute_parallel_worker): an index range (`table` None), or a key range of a
    /// table narrower than its keys (`table`: its key prefix; a primary key's BETWEEN, its
    /// index scan in PostgreSQL's plan), under min_parallel_index_scan_size; a table's whole
    /// scan under min_parallel_table_scan_size, only when read for fewer rows than it
    /// returns (else as before: the heap's own sizes decide it). A scan read for `bound` rows
    /// (a LIMIT's, an EXISTS's) reads that fraction of the rows the planner expects of it
    /// (the fraction of its cost the LIMIT's plan pays). A setting of 0: never too little.
    /// The range's size is its files' blocks decompressed and its memtables' entries
    /// (`Store::range_at_least`), against 8 kB pages. (A prepared statement's generic plan
    /// doesn't know its range: pgbench's 100-row ranges of a 3.2 M-row table, and `aid >= $1
    /// ORDER BY aid LIMIT 100`, were cut into chunks for workers, 3-9 M user instructions.)
    fn reads_little(&self, range: RangeSize<'_>, table: Option<&[u8]>, ctx: &ExecCtx) -> bool {
        let rows = self.plan.est.1;
        let fraction = match self.bound {
            Some(n) if rows > n as f64 => n as f64 / rows,
            _ => 1.0,
        };
        let whole = table.is_some_and(|t| range.covers(t));
        if whole && fraction >= 1.0 {
            return false;
        }
        let (table_pages, index_pages) = ctx.sess.settings.borrow().hot().min_parallel_pages;
        let pages = if whole { table_pages } else { index_pages };
        if pages <= 0.0 {
            return false;
        }
        let bytes = (pages * 8192.0 / fraction).min(u64::MAX as f64) as u64;
        !range.at_least(bytes, ctx)
    }

    /// A sequential scan of a big table (its heap not modelled: rows in storage order)
    /// read by worker threads, when nothing it does needs this thread per row.
    fn start_parallel(
        &mut self,
        spec: Option<Arc<super::partial::Spec>>,
        stages: Vec<Arc<super::pipe::Stage>>,
        computed: super::Computed,
        ctx: &ExecCtx,
    ) -> Result<Option<super::parscan::ParScan>> {
        use super::parscan::{Decode, ParScan, split_keys};
        // (A scan returning its rows' keys is an UPDATE's, DELETE's, MERGE's or a locking
        // level's: PostgreSQL plans no parallel workers under a ModifyTable or a row mark,
        // and these rows go to this thread one by one anyway.)
        if self.plan.with_key {
            return Ok(None);
        }
        // (A scan whose keys run something binds them now, at its first read, so the decisions
        // below read its ranges: `deferred_keys`; agent 356's review.)
        if self.unbound() {
            self.begin(ctx)?;
        }
        if self.secondary {
            return self.start_parallel_index(spec, stages, ctx);
        }
        if self.keys.is_some() {
            return self.start_parallel_keys(spec, stages, ctx);
        }
        let p = &self.plan;
        if !self.tid_order
            || self.secondary
            || self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || p.index.is_some()
            || !matches!(p.access, Access::Seq | Access::Unplanned)
            || p.mark.is_some()
            || p.sys
            || p.limit.is_some()
            || self.range_count() != 1
            || ctx.instrumented()
            || super::sizing::reads_tracked(&p.table)
        {
            return Ok(None);
        }
        // (An aggregating scan's rows would all go to the serial path when its filter has no
        // kernel: not worth it.)
        if spec.is_some() && p.filter.as_ref().is_some_and(|f| super::kernel::compile(f).is_none()) {
            return Ok(None);
        }
        let (workers, pool) = parallel_workers(ctx);
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        // With workers off, an aggregation right above (no joins between) still takes the
        // workers' code, on this thread (`ParScan::start_inline`): its rows are read in place
        // and aggregated in parts, never made (BENCH.md "Executor, round 6": sum over 1M rows
        // 2,545 -> 1,654 instructions a row). The plan stays serial; parts of exact
        // aggregates combine to what the serial path gives.
        let serial = workers == 0;
        // A reader of every row asking for nothing but the rows (`Computed::whole`: a sort's
        // input, an aggregation's), no filter on them: the chunks read on this thread too,
        // with workers on or off, their rows in the serial scan's order. (The serial path
        // costs more a row: `SELECT a FROM t ORDER BY a` over 1M rows of four columns, 1,760
        // instructions a row read and projected.)
        let rows_only = computed.whole
            && spec.is_none()
            && stages.is_empty()
            && computed.extra.is_empty()
            && computed.topk.is_none()
            && p.filter.is_none()
            && super::parscan::serial_inline();
        if serial && ((spec.is_none() && !rows_only) || !stages.is_empty() || !super::parscan::serial_inline()) {
            return Ok(None);
        }
        // (Decided as `next_raw` decides it.)
        self.nblocks = super::sizing::modelled_blocks(p.table.oid, ctx);
        // (A heap of a few pages keeps the serial path: the scan's setup would cost more than
        // its rows.)
        if self.nblocks.is_some_and(|n| n < INLINE_MIN_PAGES) {
            return Ok(None);
        }
        // What a worker does with a row besides decoding it: filter it by a kernel, aggregate
        // it, probe joins, compute values. Where it would only decode rows for this thread to
        // process, workers save no time and cost CPU (BENCH.md, round 21, agent 102: a GROUP
        // BY over 600,000 rows, 347 ms in parallel against 329 ms, with 41% more CPU).
        let mut filter = p.filter.as_ref().and_then(super::kernel::compile);
        // (A filter whose first condition reads initplans: compiled with their values once
        // the scan has a row, `initplans_put_in`.)
        let initplans = filter.is_none() && p.filter.as_ref().is_some_and(|f| initplans_first(f, ctx));
        if filter.is_none() && !initplans && spec.is_none() && stages.is_empty() && computed.extra.is_empty() && computed.topk.is_none() && !rows_only {
            return Ok(None);
        }
        // A modelled heap whose rows aren't all stored in heap order (some went into an
        // earlier page's free space, as PostgreSQL's free space map puts them): its rows are
        // read here and put in heap order, as the serial scan puts them (`heap_order`), and
        // the workers take runs of them (filters, probes and lookups above in parallel).
        let mut reordered = false;
        // (A table too big to model, its rows placed out of key order, aggregated on this
        // thread by something that sees their order: `est_displaced` below.)
        let mut est_ordered = false;
        // (A grouping's key columns: `est_displaced` counts their distinct values among rows it
        // reads.)
        let mut est_probe: Option<Vec<usize>> = None;
        if super::sizing::heap_modelled_or_kept(&p.table, ctx) {
            // A modelled heap's rows are read so only when no page would be pruned as the
            // scan reaches it, and not by the scan that found it unmodelled (its pages unknown
            // when it began, `nblocks`: serial). Rows stored in heap order are read in chunks
            // of keys by the workers themselves.
            if self.nblocks.is_none() || !super::sizing::heap_unprunable(&p.table, ctx) {
                return Ok(None);
            }
            // (Rows nothing reads in order come as stored: no page is pruned as the scan
            // reaches it.)
            // (Nor for an aggregation that shows no order of its rows: exact aggregates of plain
            // columns, under comparisons that can't raise: which row's error comes first would
            // show it. `in_order` says how they are: the serial path goes by it when this one
            // declines below.)
            let splits = super::sizing::heap_scan_splits(&p.table, p.sys, ctx);
            let shows_none = stages.is_empty()
                && spec.as_ref().is_some_and(|s| s.shows_no_order())
                && p.filter.as_ref().is_none_or(|_| filter.as_ref().is_some_and(super::kernel::StoredCmps::exact_covers));
            reordered = !splits && !computed.any_order && !shows_none;
            self.in_order = Some(splits);
        } else {
            // A table too big to model whose rows went in out of key order, every one placed
            // (`EstOrder::Placed`): a scan whose rows' order is seen reads them in heap order,
            // on the serial path, as PostgreSQL's serial scan gives them (`heap_mode`). Rows
            // that leave the scan (as a filter passes them, or read for their order,
            // `rows_only`, unless any order serves their reader) do where PostgreSQL scans
            // serially: with workers off, or a table under min_parallel_table_scan_size (no
            // parallel scan is considered for it). Over the size PostgreSQL plans a Gather when
            // that costs less, its rows in no fixed order, and the workers here read chunks as
            // stored. (Its cost decision isn't taken here: a table a little over the size that
            // PostgreSQL still scans serially keeps the chunks' order.) An aggregation that sees
            // the order (a float sum) does with workers off only: with workers on it keeps
            // them, under the size too, where PostgreSQL's serial sum adds in heap order. The
            // serial stream costs it 1.5 to 4.9 times as much there (agent 351, an 811-page
            // table: a sum 85.4 -> 419.2 M instructions), until the parts read in heap order
            // (agent 362's DisplacedFill route) make it cheap.
            let (table_pages, _) = ctx.sess.settings.borrow().hot().min_parallel_pages;
            let serial_scan = serial || super::sizing::estimated_pages(&p.table, ctx).is_some_and(|n| f64::from(n) < table_pages);
            let must_order = (serial && spec.as_ref().is_some_and(|s| !s.unordered)) || (spec.is_none() && !computed.any_order && serial_scan);
            // (An aggregation on this thread that sees the order needn't leave its parts: the
            // chunks read as stored with the rows out of place moved to their places,
            // `est_displaced` below, are in heap order too. `streamed` only once the chunks
            // are taken: the serial path decides its heap order itself, `heap_mode`.)
            // (Only an aggregation the batches take, `AggPlan`: the rows of one they don't go
            // through the parts' row path, which costs a grouping by a computed key more than
            // the serial path's rows do: `a % 100, max(c), count(*)` over 100,000 rows
            // 366.9 -> 391.1 M instructions.)
            // (Nor a grouping whose groups are many beside its rows: a part then holds about a
            // group a row, and costs more than the rows did. A float sum by a key of 100,000
            // rows: 1,563 groups 380.6 -> 284.9 M, 3,125 -8.1%, 4,167 +5.8%, 6,250 +29.4% (a
            // part keeps each group's floats in their order, a value at a time once the groups
            // outnumber a batch's rows); an int min / max of 300,000 groups of two rows,
            // sorted, +25.9%. Decided on the rows, not the planner's estimate (a table never
            // analyzed has 200 groups by its default): `est_displaced` counts the keys'
            // distinct values in windows of the rows it reads.)
            let ordered = serial && spec.as_ref().is_some_and(|s| !s.unordered);
            if must_order && matches!(super::sizing::estimated_order(&p.table, ctx), Some((super::sizing::EstOrder::Placed, _))) {
                let types: Vec<_> = p.table.columns.iter().map(|c| c.ty.clone()).collect();
                if !ordered || super::vector::AggPlan::compile(&types, filter.as_ref(), p.filter.is_some(), spec.as_deref(), None).is_none() {
                    return Ok(None);
                }
                if spec.as_ref().is_some_and(|s| !s.keys.is_empty()) {
                    // (The batch plan's keys are plain columns.)
                    let mut cols: Vec<usize> = spec.iter().flat_map(|s| &s.keys).filter_map(|k| if let super::kernel::K::Col(c) = k { Some(*c) } else { None }).collect();
                    cols.sort_unstable();
                    cols.dedup();
                    est_probe = Some(cols);
                }
                est_ordered = true;
            } else {
                self.streamed = true;
            }
        }
        // A modelled heap stored in heap order under 8 MB of pages (min_parallel_table_
        // scan_size's default, as for PostgreSQL's parallel scans) runs the workers' way of
        // reading rows on this thread (`ParScan::start_inline`): cheaper per row than the
        // serial path's, and threads wouldn't pay; a reordered one too. So does any aggregating
        // scan with workers off
        // (`serial`), modelled or not.
        // (A sparse bitmap's few rows by key: threads wouldn't pay. Nor for the pages from a denser
        // one's first row to its last, the only ones read, where they are few.)
        let picked = if computed.any_order { self.sparse_keys(ctx) } else { None };
        let reach = if reordered || est_ordered { 1.0 } else { self.bitmap_reach(ctx).map_or(1.0, |r| r.1) };
        let inline = serial || rows_only || self.nblocks.is_some_and(|n| f64::from(n) * reach < f64::from(INLINE_MAX_PAGES)) || picked.as_ref().is_some_and(|k| k.len() < SPARSE_WORKERS_KEYS);
        // (Decided over the range's size before the scan begins: one that declines here may
        // never be read.)
        let table_rows = index_prefix(self.plan.table.oid, 0);
        if self.first_range_size().is_some_and(|r| self.reads_little(r, Some(&table_rows), ctx)) {
            return Ok(None);
        }
        let b = self.begin(ctx)?;
        let p = &self.plan;
        let (start, end) = ranges_of(&self.phase, b)[0].clone();
        // (A heap whose rows only inserts put out of key order, as a COPY puts some in an
        // earlier page's free space: the model names them, and the chunks read keys with those
        // rows moved to their places in heap order (`DisplacedFill`). Else the rows are read
        // here and put in order by TID (`placed`): so too where the rows out of place are many,
        // each being read by its key. Not under a bitmap's keys.)
        // With only a filter above, the chunks cost less than the serial path, which reads the
        // rows twice (their TIDs, then in heap order) and makes each the filter can't decide
        // over its stored values: not where it decides every row so (`StoredCmps`), its
        // compares on the first read costing less than working out the displaced rows (TPC-H
        // q17's part, `p_brand = .. AND p_container = ..`: +2.2% through the chunks, against
        // q20's `p_name LIKE 'forest%'` -35% and q02's -13%).
        let filtering = stages.is_empty() && spec.is_none();
        if reordered && filtering && filter.as_ref().is_some_and(super::kernel::StoredCmps::covers) {
            return Ok(None);
        }
        let displaced = if reordered {
            let many = self.nblocks.map_or(0, |n| n as usize * DISPLACED_A_PAGE);
            super::sizing::displaced_inserts(&p.table, if self.keyset.is_some() { usize::MAX } else { many }, ctx)
        } else if est_ordered {
            // (The estimate's places: the rows outside their longest rising run listed as a
            // modelled heap's displaced inserts are, the chunks below reading the rest as
            // stored. Too many of them, and the serial path's merge is the cheaper way.)
            match self.est_displaced(&start, &end, &snap, est_probe.as_deref(), ctx)? {
                EstDisplaced::Rows(d) => {
                    self.streamed = true;
                    Some(Arc::new(d))
                }
                EstDisplaced::AsStored => {
                    self.streamed = true;
                    None
                }
                EstDisplaced::Serial(ranks) => {
                    // (The serial path's heap-order stream, `heap_mode` choosing it by the
                    // test that brought the scan here, starts from these ranks.)
                    if let Some(ranks) = ranks {
                        EST_RANKS_HANDED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        self.hstream = Some(Box::new(super::heaporder::Stream::Tids(ranks)));
                    }
                    return Ok(None);
                }
            }
        } else {
            None
        };
        let listed = reordered && displaced.is_none();
        // (Nor every row of a big table held for a filter's or this thread's own reading: the
        // serial path streams it.)
        if listed && (self.keyset.is_some() || (filtering || inline) && self.nblocks.is_none_or(|n| n > PLACED_PAGES)) {
            return Ok(None);
        }
        let txn = ctx.txn.borrow();
        // (Chunks read rows as stored: the workers read the out-of-line values of the columns
        // they decode, for the rows they keep. Reordered rows come with their values.)
        let toast = if listed { None } else { txn.scan_snap(&start, &end, &snap).source().cloned() };
        let scans: Vec<super::parscan::Source> = if let Some(keys) = picked {
            // (Any order serves the reader: `pipeline_bitmap`.)
            let Some(fetch) = txn.store_reader(&snap) else { return Ok(None) };
            drop(txn);
            SPARSE_BITMAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let n = if inline { INLINE_CHUNKS } else { ParScan::chunks(workers) };
            let per = keys.len().div_ceil(n).max(1);
            (0..keys.len())
                .step_by(per)
                .map(|i| super::parscan::fill_source(super::parscan::IndexChunk::keyed(keys.clone(), i..(i + per).min(keys.len()), fetch.clone()), false))
                .collect()
        } else if listed {
            let mut scan = txn.scan_snap(&start, &end, &snap);
            drop(txn);
            let rows = super::placed::Rows::read(|b, max| {
                ctx.check()?;
                scan.fill_batch(b, max)
            })?;
            // (The heap's model gone meanwhile: as stored, as `heap_order` leaves them.)
            let order = match super::sizing::row_tids_of(&p.table, rows.iter(), ctx) {
                Some(tids) => super::placed::by_tid(&tids),
                None => (0..rows.len() as u32).collect(),
            };
            super::placed::PlacedFill::split(rows, order, if inline { INLINE_CHUNKS } else { ParScan::chunks(workers) })
                .into_iter()
                .map(|f| super::parscan::Source::Fill(Box::new(f)))
                .collect()
        } else {
            // (A bitmap's rows as stored: from its first key to its last. An UPDATE's rows moved to
            // their places in heap order need the rows they come before.)
            let (start, end) = match self.keyset.as_deref().filter(|_| displaced.is_none()).and_then(super::parscan::KeySet::reach) {
                Some((first, last)) => (start.max(first), end.min(last)),
                None => (start, end),
            };
            let lo = txn.scan_snap(&start, &end, &snap).raw().next().transpose()?.map(|(k, _)| k);
            let hi = txn.scan_rev(&start, &end, Some(&*snap)).next().transpose()?.map(|(k, _)| k);
            let (Some(lo), Some(hi)) = (lo, hi) else {
                return Ok(None);
            };
            // (An inline scan's chunks bound the rows it holds at a time. A table's rows by
            // row id: keys of one length.)
            let fixed = (p.table.has_rowid() && lo.len() == hi.len()).then_some(lo.len());
            let n = if inline {
                INLINE_CHUNKS
            } else if let Some(keys) = &self.keyset
                && let Some(s) = &spec
                && s.bitmap_groups
                && let [super::kernel::K::Col(c)] = s.keys.as_slice()
                && let Some(st) = crate::sql::costs::col_stats(&ctx.catalog(), p.table.oid, *c)
            {
                // Only selected rows enter the partial hash tables. Size
                // their chunks from the bitmap, even with displaced rows.
                ParScan::grouped_chunks(workers, keys.len() as u64, st.distinct)
            } else if fixed.is_some() && displaced.is_none() && stages.is_empty() && p.filter.is_none()
                && let Some(c) = spec.as_ref().and_then(|s| s.ordered_group_column())
                && let Some(st) = crate::sql::costs::col_stats(&ctx.catalog(), p.table.oid, c)
                && let (Some(a), Some(b)) = (crate::storage::keys::rowid_of(&lo), crate::storage::keys::rowid_of(&hi))
            {
                ParScan::grouped_chunks(workers, a.abs_diff(b).saturating_add(1), st.distinct)
            } else {
                ParScan::chunks(workers)
            };
            let cuts = keyed_cuts(&txn, split_keys(&lo, &hi, n), &start, &end, &snap, fixed)?;
            if cuts.is_empty() && !inline {
                return Ok(None);
            }
            let mut bounds = vec![start];
            bounds.extend(cuts);
            bounds.push(end);
            let bulk = ctx.sess.db.store.bulk_range(&bounds[0], &bounds[bounds.len() - 1]);
            let scans = match displaced {
                Some(d) => {
                    // (Each displaced row goes to the chunk of the row it comes before in
                    // heap order, and is passed over in the chunk its key is in.)
                    let cuts = &bounds[1..bounds.len() - 1];
                    let chunk = |k: &[u8]| cuts.partition_point(|c| c.as_slice() <= k);
                    let mut fills: Vec<super::parscan::DisplacedFill<crate::txn::TxnScan>> = bounds
                        .windows(2)
                        .map(|w| {
                            let s = txn.scan_snap(&w[0], &w[1], &snap);
                            super::parscan::DisplacedFill::new(if toast.is_some() { s.raw() } else { s })
                        })
                        .collect();
                    let (lo, hi) = (bounds[0].clone(), bounds[bounds.len() - 1].clone());
                    // (A row the snapshot doesn't see isn't listed at all: the source doesn't read it either.)
                    for (key, at, anchor) in d.iter().filter(|(k, ..)| *k >= lo && *k < hi).cloned() {
                        let s = txn.scan_snap(&key, &prefix_end(&key), &snap);
                        let row = if toast.is_some() { s.raw() } else { s }.next().transpose()?;
                        if let Some((k, v)) = row.filter(|(k, _)| *k == key) {
                            fills[chunk(&key)].skip.push(key.clone());
                            let c = anchor.as_deref().map_or(fills.len() - 1, chunk);
                            fills[c].put.push((at, anchor, k, v));
                        }
                    }
                    fills.into_iter().map(|f| match &self.keyset {
                        Some(k) => super::parscan::fill_source(f.keyed(k.clone()).ready(), bulk),
                        None => super::parscan::fill_source(f.ready(), bulk),
                    }).collect()
                }
                None => bounds
                    .windows(2)
                    .map(|w| {
                        let s = txn.scan_snap(&w[0], &w[1], &snap);
                        let s = if toast.is_some() { s.raw() } else { s };
                        match &self.keyset {
                            Some(k) => super::parscan::fill_source(super::parscan::KeyedFill::new(s, k.clone()), bulk),
                            None => super::parscan::fill_source(s, bulk),
                        }
                    })
                    .collect(),
            };
            drop(txn);
            scans
        };
        if scans.is_empty() {
            return Ok(None);
        }
        if initplans && let Some(f) = &p.filter {
            filter = super::kernel::compile(&initplans_put_in(f, ctx)?);
            if filter.is_none() && spec.is_none() && stages.is_empty() && computed.extra.is_empty() && computed.topk.is_none() {
                return Ok(None);
            }
        }
        // (The columns decoded for a row whose values come from its stored bytes.)
        let need_raw = (!computed.raw.is_empty()).then(|| {
            let mut n: Vec<bool> = self.need.as_deref().map_or_else(|| vec![true; p.table.columns.len()], <[bool]>::to_vec);
            for &c in &computed.raw {
                if let Some(x) = n.get_mut(c) {
                    *x = false;
                }
            }
            Arc::from(n)
        });
        // (No computed values: they read the row after the filter.)
        let late = match computed.extra.is_empty() && computed.topk.is_none() && computed.raw.is_empty() {
            true => super::parscan::late_cols(self.need.as_deref(), self.above.as_deref(), &p.table.columns.iter().map(|c| c.ty.clone()).collect::<Vec<_>>()),
            false => None,
        };
        let mut d = Decode {
            need: self.need.as_deref().map(Arc::from),
            late,
            need_raw,
            missing: p.table.columns.iter().map(|c| c.missing.clone()).collect(),
            types: p.table.columns.iter().map(|c| c.ty.clone()).collect(),
            with_key: p.with_key,
            filter,
            filtered: p.filter.is_some(),
            spec,
            stages,
            ios: None,
            extra: computed.extra,
            drop: computed.drop,
            raw: computed.raw,
            topk: computed.topk,
            toast,
            vplan: Default::default(),
            keyed: None,
            ahead: None,
            proj: computed.proj,
        };
        // (A table too big to model, its chunks read as stored, under a probe of few keys:
        // the rows that have one of them are known from an index on the probed column.)
        if self.streamed && self.keyset.is_none() && super::parscan::keyed_fits(&d) {
            d.keyed = probe_keys(p, &d.stages, ctx)?;
        }
        if inline {
            return Ok(Some(ParScan::start_inline(scans, d)));
        }
        Ok(ParScan::start(scans, workers, pool, d, ctx))
    }

    /// A full scan of a big table's secondary btree index read by worker threads (for a
    /// pipeline above, or rows for this thread: a merge join's ordered input fetches its
    /// rows in the workers, as a sequential scan's are read there): its entry range cut
    /// into chunks the workers read in index order, fetching their rows at the statement's
    /// snapshot (an index-only scan: decoding the entries). The executor's thread takes the
    /// chunks in order: the serial scan's rows in its order (a table not modelled has no
    /// heap order for equal keys' rows).
    fn start_parallel_index(
        &mut self,
        spec: Option<Arc<super::partial::Spec>>,
        stages: Vec<Arc<super::pipe::Stage>>,
        ctx: &ExecCtx,
    ) -> Result<Option<super::parscan::ParScan>> {
        use super::parscan::{Decode, IndexChunk, ParScan, split_keys};
        let p = &self.plan;
        let Some((ix, b)) = &p.index else { return Ok(None) };
        if self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || self.ios
            || self.ios_entries.is_some()
            || !matches!(p.access, Access::Index { .. })
            || ix.method != "btree"
            // (One key range, bounded or not: its chunks cut where its keys are; the filter
            // checks the conditions on each row as the serial scan's does.)
            || b.any.is_some()
            || b.skip.is_some()
            || !b.order.is_empty()
            || p.reverse
            || p.mark.is_some()
            || p.sys
            || p.limit.is_some()
            || self.range_count() != 1
            || ctx.instrumented()
            || super::sizing::tracked(p.table.oid)
            || predicate_locked(&p.table, ctx)
        {
            return Ok(None);
        }
        if spec.is_some() && p.filter.as_ref().is_some_and(|f| super::kernel::compile(f).is_none()) {
            return Ok(None);
        }
        let (workers, pool) = parallel_workers(ctx);
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        // (A scan run for each outer row, its range bound by the outer row's values, a SubPlan's
        // or a nested loop's inner side: PostgreSQL puts no Gather there, and threads started
        // per run cost more than its few rows. TPC-H q20's 8,332 runs took 9 s.)
        if !ctx.outer.borrow().is_empty() {
            return Ok(None);
        }
        // With workers off, a modelled heap's aggregating index-only scan (below) still takes
        // the workers' code, on this thread (`ParScan::start_inline`), as a sequential scan's
        // aggregation does (`start_parallel`'s `serial`): one chunk, read in index order, its
        // entries made rows in batches (361's GROUP BY over an index, 734 M user instructions
        // a run on the row-at-a-time path).
        let serial = workers == 0;
        let mut ios_cols = self.ios_cols.clone();
        let mut vis = None;
        let modelled = super::sizing::heap_modelled_or_kept(&p.table, ctx);
        if modelled {
            if !stages.is_empty() {
                // A whole hash probe can use the same visibility accounting
                // as an aggregate. No ties, no writes, and no early exit.
                // Workers check each batch even if a concurrent write clears
                // a visibility bit. The serial path has no first-entry check.
                if serial || spec.is_some() || stages.len() != 1
                    || !matches!(&*stages[0], super::pipe::Stage::Hash(h) if h.whole)
                    || self.bound.is_some() || self.proj.is_some() || self.ios_cols.is_none()
                    || !unique_entries(p) || p.table.columns.iter().any(|c| c.virtual_gen)
                    || !matches!(&p.access, Access::Index { only: true, quals, .. } if quals.is_empty())
                    || !super::sizing::fetches_change_nothing(p.table.oid, &ctx.sess.db, true)
                    || ctx.txn.borrow().store_reader(&snap).is_none()
                    || p.filter.as_ref().is_some_and(|f| !probe_filter(f, ctx))
                {
                    return Ok(None);
                }
            } else if spec.is_none() {
                return Ok(None);
            }
            if self.distinct {
                let Some(spec) = &spec else { return Ok(None) };
                // A regular index scan feeding a whole GroupAggregate. Unique entries
                // have no ties to put in heap order. Each fetch through the snapshot
                // counts once and reaching its page would prune nothing. Keep checked
                // arithmetic and expressions on the row path.
                use super::{kernel::K, partial::Partial};
                if !spec.whole_stream
                    || spec.words.is_none()
                    || !spec.keys.iter().all(|k| matches!(k, K::Col(_)))
                    || !spec.aggs.iter().all(|(arg, _, a)| matches!(arg, None | Some(K::Col(_))) && !matches!(a, Partial::SumInt(_)))
                    || self.bound.is_some()
                    || p.filter.is_some()
                    || p.table.columns.iter().any(|c| c.virtual_gen)
                    || !super::sizing::heap_unprunable(&p.table, ctx)
                {
                    return Ok(None);
                }
            } else {
                // Index-only scan. Take each entry through the visibility map and
                // prune the pages reached by heap fetches, as on the row path.
                let counts = Arc::new(super::sizing::IosCounts::default());
                let snap = super::sizing::IosVis::snapshot(ctx);
                if super::sizing::IosVis::new(p.table.oid, counts.clone(), snap.clone(), ctx).is_none() {
                    return Ok(None);
                }
                let Some(cols) = index_only_columns_of(p, true, ctx) else { return Ok(None) };
                ios_cols = Some(cols);
                vis = Some((counts, snap));
            }
        }
        if serial && vis.is_none() {
            return Ok(None);
        }
        // (Decided over the range's size before the scan begins: one that declines here may
        // never be read.)
        if self.first_range_size().is_some_and(|r| self.reads_little(r, None, ctx)) {
            return Ok(None);
        }
        // (Its range's bounds read below: the scan begins, before the transaction is borrowed
        // for the reads, as beginning takes its SSI locks through it.)
        let b = self.begin(ctx)?;
        let p = &self.plan;
        let txn = ctx.txn.borrow();
        let fetch = match &ios_cols {
            Some(_) => None,
            None => match txn.store_reader(&snap) {
                Some(r) => Some(r),
                None => return Ok(None),
            },
        };
        let (start, end) = ranges_of(&self.phase, b)[0].clone();
        // (Inline: the range as one chunk, no seeks for its ends or cuts.)
        let bounds = if serial {
            vec![start, end]
        } else {
            let lo = txn.scan_snap(&start, &end, &snap).next().transpose()?.map(|(k, _)| k);
            let hi = txn.scan_rev(&start, &end, Some(&*snap)).next().transpose()?.map(|(k, _)| k);
            let (Some(lo), Some(hi)) = (lo, hi) else {
                return Ok(None);
            };
            let cuts = keyed_cuts(&txn, split_keys(&lo, &hi, ParScan::chunks(workers)), &start, &end, &snap, None)?;
            if cuts.is_empty() {
                return Ok(None);
            }
            let mut bounds = vec![start];
            bounds.extend(cuts);
            bounds.push(end);
            bounds
        };
        // (A full index scan fetching its rows reads the whole table: a bulk read when the
        // table's rows are.)
        let bulk = {
            let t = index_prefix(p.table.oid, 0);
            ctx.sess.db.store.bulk_range(&t, &prefix_end(&t))
        };
        let pages = self.est_prune.as_mut().and_then(|prune| prune.index_pages(p.table.oid, ctx));
        let partial_vm = (fetch.is_none() && vis.is_none() && super::sizing::estimated_visibility(p.table.oid, &ctx.sess.db).is_none())
            .then(|| Arc::new(super::sizing::IosCounts::default()));
        let mut scans = Vec::with_capacity(bounds.len() - 1);
        for w in bounds.windows(2) {
            let mut c = IndexChunk::new(txn.scan_snap(&w[0], &w[1], &snap), fetch.clone());
            c.pages = pages.clone();
            if let Some((counts, snap)) = &vis {
                let Some(v) = super::sizing::IosVis::new(p.table.oid, counts.clone(), snap.clone(), ctx) else { return Ok(None) };
                c.vis = Some(v);
            } else if let Some(counts) = &partial_vm {
                c.vis = Some(super::sizing::IosVis::estimated(p.table.oid, counts.clone(), snap.ts(), ctx));
            }
            scans.push(super::parscan::fill_source(c, bulk));
        }
        drop(txn);
        // (The index has an entry: initplans its filter reads first run now, `initplans_put_in`.)
        let filter = match &p.filter {
            Some(f) => match super::kernel::compile(f) {
                None if initplans_first(f, ctx) => super::kernel::compile(&initplans_put_in(f, ctx)?),
                k => k,
            },
            None => None,
        };
        let d = Decode {
            need: self.need.as_deref().map(Arc::from),
            late: None,
            missing: p.table.columns.iter().map(|c| c.missing.clone()).collect(),
            types: p.table.columns.iter().map(|c| c.ty.clone()).collect(),
            with_key: p.with_key,
            filter,
            filtered: p.filter.is_some(),
            spec,
            stages,
            ios: ios_cols,
            extra: Vec::new(),
            drop: Vec::new(),
            raw: Vec::new(),
            need_raw: None,
            topk: None,
            toast: None,
            vplan: Default::default(),
            keyed: None,
            ahead: None,
            proj: None,
        };
        // (An index-only scan below a probe: its entries probed before they are made rows. In a
        // store writing column blocks too: an index's entries are never column blocks.)
        let ahead = super::parscan::IosAhead::of(&d);
        // An IN list too large to compile or an unsupported key leaves
        // the probe on the row path. Its subplan is cached for the statement.
        if modelled && !d.stages.is_empty() && ahead.is_none() {
            return Ok(None);
        }
        let d = Decode { ahead, ..d };
        let par = match serial {
            true => Some(ParScan::start_inline(scans, d)),
            false => ParScan::start(scans, workers, pool, d, ctx),
        };
        if par.is_some() {
            self.ios_vis = vis.map(|(counts, _)| counts).or(partial_vm);
            if !serial {
                PAR_INDEX_WORKERS.with(|c| c.set(c.get() + 1));
            }
        }
        Ok(par)
    }

    /// Whether its keys aren't bound yet (`deferred_keys`, `Begin::bind`).
    fn unbound(&self) -> bool {
        matches!(&self.phase, Phase::Bound { begin, .. } if begin.bind)
    }
}

thread_local! {
    /// `with_min_parallel_keys`'s count on this thread (0: `start_parallel_keys`'s `MIN_KEYS`).
    static MIN_KEYS_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with the bitmap heap scans it starts on this thread fetching their rows in workers
/// from `n` rows on (tests: a table a tenth the size, its bitmaps a tenth the rows, keeps the
/// workers the big one's bitmaps had; agent 363's smaller fixtures). Read once a scan.
#[doc(hidden)]
pub fn with_min_parallel_keys<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&MIN_KEYS_HERE, n, "scan::MIN_KEYS_HERE");
    f()
}

impl ScanNode {
    /// The keys of an exact bitmap under 1/32 of the rows from its first to its last
    /// (`bitmap_reach`; `dense_bitmap_scan`): fetched by key, where a denser one's rows are
    /// picked out of a scan of those.
    fn sparse_keys(&self, ctx: &ExecCtx) -> Option<Arc<[Vec<u8>]>> {
        let k = self.keyset.as_ref()?;
        ((k.len() as f64) * 32.0 < self.bitmap_reach(ctx)?.0).then(|| k.data_keys().into())
    }

    /// The rows from a bitmap's first key to its last, all of the table's where that isn't known, and
    /// the part of the table they are.
    fn bitmap_reach(&self, ctx: &ExecCtx) -> Option<(f64, f64)> {
        let k = self.keyset.as_ref()?;
        let tuples = ctx.catalog().relstats.get(&self.plan.table.oid).map_or(-1.0, |r| r.tuples);
        let rows = k.span().map_or(tuples, |n| tuples.min(n as f64));
        (tuples > 0.0).then_some((rows, rows / tuples))
    }

    /// Both a whole prefix join and an exact aggregate can consume
    /// an exact bitmap in chunks. Only a global aggregate can ignore heap order,
    /// right above or over inner hash joins none of whose probes can fail.
    fn pipeline_bitmap(
        &mut self,
        spec: Option<&Arc<super::partial::Spec>>,
        stages: &[Arc<super::pipe::Stage>],
        ctx: &ExecCtx,
    ) -> Result<Option<super::parscan::ParScan>> {
        use super::kernel::K;
        use super::partial::Partial;
        let Some(Keys::Pending(run)) = &self.keys else { return Ok(None) };
        let Run::Bitmap(b) = &**run else { return Ok(None) };
        let s = &*b.src;
        let Access::Bitmap(q, _) = &s.access else { return Ok(None) };
        let BitmapQual::Index { index, bounds, .. } = &**q else { return Ok(None) };
        let aggregate = stages.is_empty();
        let groups = spec.is_some_and(|s| s.bitmap_groups);
        // (Where `start_parallel` declines (workers off, a heap of a few pages), it is declined
        // before the bitmap is read: the row path would read it again.)
        let paged = super::sizing::modelled_blocks(s.table.oid, ctx).is_some_and(|n| n >= INLINE_MIN_PAGES);
        let sums = !aggregate
            && spec.is_some_and(|s| s.total_sums)
            && paged
            && parallel_workers(ctx).0 > 0
            && stages.iter().all(|st| matches!(&**st, super::pipe::Stage::Hash(h)
                if h.kind == crate::sql::plan::JoinKind::Inner && !h.defer && h.cond.is_none()
                    && h.keys.iter().all(|(k, _)| matches!(k, K::Col(_)))));
        if aggregate {
            let Some(spec) = spec else { return Ok(None) };
            if groups {
                // Reject a sparse range before collecting its entries.
                if super::sizing::reads_tracked(&s.table)
                    || s.est.1 > super::parscan::KeySet::MAX as f64
                    || super::sizing::modelled_blocks(s.table.oid, ctx).is_none_or(|n| n < INLINE_MIN_PAGES)
                    || (s.est.1 > 0.0 && ctx.catalog().relstats.get(&s.table.oid).is_some_and(|r| s.est.1 * 32.0 < r.tuples))
                    || !super::sizing::bitmap_groups_in_heap_order(&s.table, ctx)
                {
                    return Ok(None);
                }
            } else if !spec.keys.is_empty() || !spec.unordered {
                return Ok(None);
            }
        } else if !sums
            && (!stages.iter().any(|st| matches!(&**st, super::pipe::Stage::Lookup(l) if l.distinct_prefix))
                || !super::sizing::bitmap_in_heap_order(s.table.oid, &ctx.sess.db))
        {
            return Ok(None);
        }
        if self.bound.is_some() || self.proj.is_some()
            || s.sys || s.with_key || ctx.instrumented() || index.method != "btree" || index.predicate.is_some()
            || bounds.any.is_some() || bitmap_runs(q) || !ctx.outer.borrow().is_empty()
            || s.table.columns.iter().any(|c| c.virtual_gen)
            || !super::sizing::heap_unprunable(&s.table, ctx)
            || ctx.snapshot().is_none_or(|snap| ctx.txn.borrow().store_reader(&snap).is_none())
        {
            return Ok(None);
        }
        // Plain arguments or a single arithmetic operation on two bounded
        // numerics. Leave integer sums that might leave an int8 and fallible expressions
        // serial: no sum of int2s or int4s does over the rows of a modelled heap.
        let small = |i: &usize| matches!(s.table.columns.get(*i).map(|c| &c.ty), Some(crate::types::DataType::Int2 | crate::types::DataType::Int4));
        let bounded = |k: &K| matches!(k, K::Col(i) if matches!(s.table.columns.get(*i).map(|c| &c.ty),
            Some(crate::types::DataType::Numeric(m)) if *m >= 0));
        if aggregate && !groups && let Some(spec) = spec
            && !spec.aggs.iter().all(|(arg, _, state)| match arg {
                None => !matches!(state, Partial::SumInt(_)),
                Some(K::Col(i)) => !matches!(state, Partial::SumInt(_)) || small(i),
                Some(K::Num { args, .. }) => args.iter().all(bounded),
                _ => false,
            }) {
            return Ok(None);
        }
        // (Rows by key in any order, of a modelled heap whose values are all in its rows.)
        let any_order = (aggregate && !groups) || sums;
        let sparse = any_order && paged && !super::sizing::tracked(s.table.oid);
        let Some(mut dense) = dense_bitmap_scan(s, q, b.above.as_deref(), true, sparse, ctx)? else { return Ok(None) };
        // Keep the pending bitmap and its counts intact until the chunks have
        // started. Both joins and hash groups replay the bitmap in heap
        // order, including inserts displaced into earlier pages.
        let counts = std::mem::replace(&mut dense.stat, StatTarget::Off);
        let computed = super::Computed { any_order, ..Default::default() };
        let Some(par) = dense.start_parallel(spec.cloned(), stages.to_vec(), computed, ctx)? else {
            return Ok(None);
        };
        if let StatTarget::Dense(c) = counts {
            c.count(ctx);
        }
        self.stat = StatTarget::Off;
        self.keys = Some(Keys::List(Vec::new().into_iter()));
        if groups {
            self.keyset = dense.keyset.take();
        }
        std::mem::swap(&mut self.plan, &mut dense.plan);
        Ok(Some(par))
    }

    /// A bitmap heap scan of a big table (its row keys collected, `bitmap_rows`) whose rows
    /// worker threads fetch, decode and filter: the keys cut into runs taken in order, so the
    /// rows come as the serial scan's. Workers also mark the estimated pages they reached.
    fn start_parallel_keys(
        &mut self,
        spec: Option<Arc<super::partial::Spec>>,
        stages: Vec<Arc<super::pipe::Stage>>,
        ctx: &ExecCtx,
    ) -> Result<Option<super::parscan::ParScan>> {
        use super::parscan::{Decode, IndexChunk, ParScan};
        let min_keys = match MIN_KEYS_HERE.with(|c| c.get()) {
            0 => MIN_KEYS,
            n => n,
        };
        let par = self.pipeline_bitmap(spec.as_ref(), &stages, ctx)?;
        // Grouped parts require the exact bitmap and its saved keys.
        if par.is_some() || spec.as_ref().is_some_and(|s| s.bitmap_groups) {
            return Ok(par);
        }
        let begun = self.begin(ctx)?;
        let p = &self.plan;
        if self.keys.as_ref().is_none_or(|k| k.len() < min_keys)
            || self.only.is_some()
            || self.sample.is_some()
            || self.ios
            || p.index.is_some()
            || p.mark.is_some()
            || p.sys
            || p.limit.is_some()
            || ctx.instrumented()
            || super::sizing::tracked(p.table.oid)
            || predicate_locked(&p.table, ctx)
        {
            return Ok(None);
        }
        if spec.is_some() && p.filter.as_ref().is_some_and(|f| super::kernel::compile(f).is_none()) {
            return Ok(None);
        }
        let (workers, pool) = parallel_workers(ctx);
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        if workers == 0 || super::sizing::heap_modelled_or_kept(&p.table, ctx) {
            return Ok(None);
        }
        let Some(fetch) = ctx.txn.borrow().store_reader(&snap) else {
            return Ok(None);
        };
        let keys: Arc<[Vec<u8>]> = match self.keys.take().and_then(|k| k.into_list(begun)) {
            Some(l) => l.collect(),
            None => Arc::new([]),
        };
        let per = keys.len().div_ceil(ParScan::chunks(workers)).max(1);
        let pages = self.est_prune.as_mut().and_then(|prune| prune.index_pages(p.table.oid, ctx));
        let scans = (0..keys.len())
            .step_by(per)
            .map(|i| {
                let mut c = IndexChunk::keyed(keys.clone(), i..(i + per).min(keys.len()), fetch.clone());
                c.pages = pages.clone();
                super::parscan::fill_source(c, false)
            })
            .collect();
        let d = Decode {
            need: self.need.as_deref().map(Arc::from),
            late: None,
            missing: p.table.columns.iter().map(|c| c.missing.clone()).collect(),
            types: p.table.columns.iter().map(|c| c.ty.clone()).collect(),
            with_key: p.with_key,
            filter: p.filter.as_ref().and_then(super::kernel::compile),
            filtered: p.filter.is_some(),
            spec,
            stages,
            ios: None,
            extra: Vec::new(),
            drop: Vec::new(),
            raw: Vec::new(),
            need_raw: None,
            topk: None,
            toast: None,
            vplan: Default::default(),
            keyed: None,
            ahead: None,
            proj: None,
        };
        let par = ParScan::start(scans, workers, pool, d, ctx);
        // (No worker started: the keys are read here after all.)
        self.keys = Some(Keys::List(if par.is_some() { Vec::new() } else { keys.to_vec() }.into_iter()));
        Ok(par)
    }

    /// `n` rows a parallel scan read, in its statistics as the serial scan counts them.
    fn count_read(&mut self, n: i64, ctx: &ExecCtx) {
        if n == 0 {
            return;
        }
        if let Some(k) = &mut self.kills {
            k.rows_read(n as u64);
        }
        match self.stat {
            StatTarget::Seq(t) => super::pgstat::count_returned(ctx, t, n),
            StatTarget::Index(ix) => {
                super::pgstat::count_returned(ctx, ix, n);
                // (A modelled heap's index-only scan: its heap fetches alone, at its end. One of
                // a table past the model: none while its visibility map since a VACUUM has
                // every page all-visible, as the serial scan's `ios_heap_fetch`.)
                let all_visible = matches!(self.plan.access, Access::Index { only: true, .. })
                    && super::sizing::estimated_all_visible(self.plan.table.oid, &ctx.sess.db);
                if self.ios_vis.is_none() && !all_visible {
                    super::pgstat::count_fetched(ctx, ix, n);
                }
                super::pgstat::count_blocks(ctx, ix, n);
            }
            StatTarget::Fetched(t) => super::pgstat::count_fetched(ctx, t, n),
            StatTarget::Off | StatTarget::Dense(_) => {}
        }
    }

    /// Mark every index range passed at exhaustion and count entries beyond the
    /// snapshot's rows. Index-only scans also report heap fetches and reclaimed tuples.
    fn finish_parallel_index(&mut self, ctx: &ExecCtx) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(k) = &mut self.kills {
            k.done();
            self.count_kill_reads(ctx);
        }
        if let Some(prune) = self.est_prune.take() {
            let full = self.plan.index.is_none()
                && self.keys.is_none()
                && self.keyset.is_none()
                && self.first_range_size().is_some_and(|r| r.covers(&index_prefix(self.plan.table.oid, 0)));
            prune.complete(self.plan.table.oid, full, ctx);
        }
        let Some(c) = self.ios_vis.take() else { return };
        let (fetched, reclaimed) = (c.fetched.swap(0, Relaxed), c.reclaimed.swap(0, Relaxed));
        if let StatTarget::Index(ix) = self.stat
            && fetched > 0
        {
            super::pgstat::count_fetched(ctx, ix, fetched as i64);
        }
        super::pgstat::count_reclaimed(ctx, self.plan.table.oid, reclaimed);
    }

    /// Whether a parallel sequential scan's workers make this scan's rows of `cols` alone
    /// (`Computed::proj`), `c`'s values after them: a scan `start_parallel` reads by its
    /// table's rows (not an index's entries, not a list of keys), with no filter (its kernel
    /// reads the table's columns by their places), each value one of `cols`, none read
    /// from the stored bytes or dropped, no bounded sort, every one of `cols` among the
    /// columns the scan decodes (their out-of-line values are fetched); of column blocks too
    /// (storage format 5): their columns go into the flat batch from the blocks
    /// (`parscan::run_rows_proj_cols`), the made rows as `run_rows_proj` has them.
    fn projects(&self, cols: &[u32], c: &super::Computed) -> bool {
        let p = &self.plan;
        !self.secondary
            && self.keys.is_none()
            && p.filter.is_none()
            && !p.with_key
            && c.topk.is_none()
            && c.raw.is_empty()
            && c.drop.is_empty()
            && cols.windows(2).all(|w| w[0] < w[1])
            && cols.last().is_some_and(|&l| (l as usize) < p.table.columns.len())
            && self.need.as_deref().is_none_or(|n| cols.iter().all(|&c| n.get(c as usize).copied().unwrap_or(false)))
            && c.extra.iter().all(|k| matches!(k, super::kernel::K::Col(i) if cols.binary_search(&(*i as u32)).is_ok()))
    }

    /// A parallel scan's next row (with its level) or part.
    fn next_par(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        use super::parscan::Piece;
        loop {
            ctx.check()?;
            let par = self.par.as_mut().unwrap();
            let Some(piece) = par.next_piece()? else {
                let n = par.trailing() as i64;
                self.count_read(n, ctx);
                self.finish_parallel_index(ctx);
                // (A modelled heap's pages, as the serial scan's end prunes them.)
                self.prune_to(self.nblocks, ctx);
                return Ok(None);
            };
            match piece {
                Piece::Part(p) => {
                    self.count_read(p.read as i64, ctx);
                    // (A part is a chunk's rows, joins and all: `check`, which looks once in 256
                    // calls, would let a scan of a few chunks run to its end uncancelled.)
                    ctx.check_now()?;
                    return Ok(Some(super::pipe::Item::Part(p)));
                }
                Piece::Row(row, lvl, done, read) => {
                    // (Rows the workers' filter or joins dropped were read all the same.)
                    self.count_read(read as i64, ctx);
                    if !done
                        && let Some(f) = &self.plan.filter
                        && !eval_bool(f, &row, ctx)?
                    {
                        ctx.filtered(self.key);
                        continue;
                    }
                    if lvl == 0 {
                        self.emitted += 1;
                    }
                    return Ok(Some(super::pipe::Item::Row(row, lvl)));
                }
            }
        }
    }
}

/// Sequential scans that supplied a right semi join's first matches.
pub static SEMI_MATCHES: crate::counter::Counter = crate::counter::Counter::new();

impl Node for ScanNode {
    /// The order of a right semi join is the order of the first matching
    /// probe for each key. On a stamped heap, keep that TID per key instead
    /// of putting every probe row in heap order before testing it.
    fn semi_matches(&mut self, col: usize, built: &super::pipe::Built, ctx: &ExecCtx) -> Result<Option<Vec<(u32, u32)>>> {
        use crate::types::DataType;
        let p = &self.plan;
        if !self.tid_order || !self.seq_plan() || self.secondary || self.am.is_some() || self.keys.is_some()
            || self.only.is_some() || self.sample.is_some() || self.kills.is_some() || self.par_tried
            || self.range_count() > 1 || self.cur_range != 0 || self.iter.is_some()
            || self.emitted != 0 || p.limit.is_some() || p.mark.is_some() || p.with_key || p.sys
            || ctx.instrumented() || ctx.snapshot().is_none() || predicate_locked(&p.table, ctx)
            || !matches!(self.stat, StatTarget::Off | StatTarget::Seq(_))
            || !p.table.columns.get(col).is_some_and(|c| !c.dropped && matches!(c.ty, DataType::Int2 | DataType::Int4 | DataType::Int8))
            || super::sizing::tracked(p.table.oid) || p.table.columns.iter().any(|c| c.virtual_gen)
            || !super::sizing::heap_modelled(&p.table, ctx) || super::sizing::heap_unstamped(&p.table, ctx)
        {
            return Ok(None);
        }
        // Only comparisons that cannot raise an error may be skipped on a miss.
        let filter = match &p.filter {
            None => None,
            Some(f) => match super::kernel::compile_bound(f, ctx).as_ref().and_then(super::kernel::StoredCmps::of) {
                Some(c) if c.exact() => Some(c),
                _ => return Ok(None),
            },
        };
        let mut first = vec![u64::MAX; built.rows.len()];
        let mut matches = Vec::new();
        let mut probe = |bytes: &[u8]| {
            if bytes.first() != Some(&ROW_HEADER_TID) {
                return None;
            }
            let data = row_data_fast(bytes)?;
            let mut pos = 0;
            if crate::storage::sst::get_varint(data, &mut pos).ok()? as usize <= col {
                return None;
            }
            crate::storage::cols::skip_cols(data, &mut pos, col).ok()?;
            let Some(x) = super::kernel::stored_int(data, pos)? else { return Some(()) };
            let span = built.int_span(x)?;
            if span.1 == 0 {
                return Some(());
            }
            if let Some(c) = &filter && !c.passes(data)? {
                return Some(());
            }
            let tid = super::heaporder::tid_rank(stored_tid(bytes)?);
            let slot = &mut first[span.0 as usize];
            if *slot == u64::MAX {
                matches.push(span);
            }
            *slot = (*slot).min(tid);
            Some(())
        };
        let mut read = 0;
        self.heap_mode(ctx);
        while self.refill_rows(ctx, true)? {
            ctx.check()?;
            read += self.rb.len() as i64;
            for i in 0..self.rb.len() {
                if probe(self.rb.value_in(i).0).is_none() {
                    // A missing column, external value or unexpected encoding:
                    // restart at the same snapshot. No counts or matches escaped.
                    self.restart();
                    return Ok(None);
                }
            }
        }
        self.count_read(read, ctx);
        self.prune_to(self.nblocks, ctx);
        matches.sort_unstable_by_key(|s| first[s.0 as usize]);
        SEMI_MATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(matches))
    }

    /// count(*) over a plain sequential scan: its rows counted as `next` would return them
    /// (pruned, counted in the statistics, filtered as `LazyScan` filters them), none made.
    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        if let Some(Keys::Pending(_)) = self.keys {
            self.begin(ctx)?;
        }
        // (A bitmap's rows known to be exactly those it returns: counted without reading
        // them, as the heap side would count their fetches.)
        if let Some(Keys::Visible(keys)) = &mut self.keys
            && self.fetched.is_empty()
            && self.plan.filter.is_none()
            && self.plan.mark.is_none()
            && self.plan.limit.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && !ctx.instrumented()
        {
            let n = keys.len() as u64;
            keys.by_ref().for_each(drop);
            self.count_read(n as i64, ctx);
            self.emitted += n as usize;
            return Ok(Some(n));
        }
        let p = &self.plan;
        // (A scan the aggregation's partial counts can take, `partial_run`, is left to them:
        // in workers, PostgreSQL's parallel plan in its time, or inline, the workers' code on
        // this thread, which counts a filtered modelled heap's rows for less.)
        if !self.par_tried
            && parallel_workers(ctx).0 > 0
            && super::sizing::modelled_blocks(p.table.oid, ctx).is_none_or(|n| n >= INLINE_MIN_PAGES)
        {
            return Ok(None);
        }
        if self.par.is_some()
            || self.emitted > 0
            || ctx.instrumented()
            || p.limit.is_some()
            || self.ios_cols.is_some()
            || self.am.is_some()
            || self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || p.index.is_some()
            || !matches!(p.access, Access::Seq | Access::Unplanned)
            || p.mark.is_some()
            || p.sys
            || !matches!(self.stat, StatTarget::Off | StatTarget::Seq(_) | StatTarget::Dense(_))
        {
            return Ok(None);
        }
        self.par_tried = true;
        // (Nothing observes the order of the rows counted, under a filter of kernels either:
        // rows not stored in heap order are counted as stored, not put in it.)
        if self.tid_order
            && !self.secondary
            && self.am.is_none()
            && self.keys.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && (self.plan.filter.is_none() || self.lazy_scan(ctx).is_some())
        {
            self.heap_mode(ctx);
            self.any_order = self.in_order == Some(false) && self.sorted.is_none() && self.hstream.is_none();
        }
        let mut n = 0u64;
        while self.next_raw_ref(ctx)? {
            ctx.check()?;
            // (The rest of the batch counted with it: all of it without a filter, else when
            // the filter is a kernel's, which nothing it calls can observe the order of.)
            let filtered = self.plan.filter.is_some();
            let run = if !filtered || self.lazy_scan(ctx).is_some() { self.pass_run(ctx, !filtered) } else { 0 };
            let rows = 1 + run as u64;
            let (kept, read) = match filtered {
                false => (Ok(rows), rows),
                true => {
                    // (The rows borrowed from the batch while the filter runs over them, each
                    // page pruned as the scan reaches it; the rows up to one the filter fails
                    // on counted as read.)
                    let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
                    let (mut kept, mut read) = (Ok(0), 0);
                    let rows_of = |i: usize| match &one {
                        Some((k, v)) => (&k[..], &v[..]),
                        None => rb.get(i),
                    };
                    for (j, i) in (rb.pos() - run..=rb.pos()).enumerate() {
                        let (k, v) = rows_of(i);
                        if let Some(&b) = j.checked_sub(1).and_then(|j| self.run_blocks.get(j)) {
                            self.prune_to(Some(b + 1), ctx);
                        }
                        read += 1;
                        match self.count_keeps(k, v, ctx) {
                            Ok(keep) => kept = kept.map(|n| n + u64::from(keep)),
                            Err(e) => {
                                kept = Err(e);
                                break;
                            }
                        }
                    }
                    self.rb = rb;
                    // (No `ctx.filtered` per row rejected: count_rest runs only where
                    // nothing is instrumented.)
                    (kept, read)
                }
            };
            if let StatTarget::Seq(t) = self.stat {
                super::pgstat::count_returned(ctx, t, read as i64);
            }
            let kept = kept?;
            n += kept;
            self.emitted += kept as usize;
        }
        Ok(Some(n))
    }

    /// A plain sequential scan's rows as stored, as `next` would return them (counted,
    /// pruned, in heap order where it reads in it), without its parallel workers: COPY TO
    /// of a table formats them from their bytes, as PostgreSQL's reads them serially.
    fn each_stored(&mut self, f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        let p = &self.plan;
        if self.par.is_some()
            || self.emitted > 0
            || ctx.instrumented()
            || p.limit.is_some()
            || p.filter.is_some()
            || p.with_key
            || self.secondary
            || self.ios_cols.is_some()
            || self.am.is_some()
            || self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || p.index.is_some()
            || !matches!(p.access, Access::Seq | Access::Unplanned)
            || p.mark.is_some()
            || p.sys
            || !matches!(self.stat, StatTarget::Off | StatTarget::Seq(_) | StatTarget::Dense(_))
            || super::sizing::tracked(p.table.oid)
            || p.table.columns.iter().any(|c| c.virtual_gen)
        {
            return Ok(None);
        }
        self.par_tried = true;
        loop {
            ctx.check()?;
            // Once heap_mode chose to stream, next_raw_ref would take the
            // next row of rb as is. No filter, system columns or tracked
            // values require its key, even if the caller needs it decoded.
            if self.streamed && self.held && self.one.is_none() && self.est_prune.is_none() {
                self.rb.advance();
                if self.rb.remaining() == 0 && !self.refill_rows(ctx, true)? {
                    self.held = false;
                    return Ok(Some(()));
                }
            } else if !self.next_raw_ref(ctx)? {
                return Ok(Some(()));
            }
            let (key, bytes) = match &self.one {
                Some((k, v)) => (&k[..], &v[..]),
                None => self.rb.peek().expect("a row handed out"),
            };
            if let StatTarget::Seq(t) = self.stat {
                super::pgstat::count_returned(ctx, t, 1);
            }
            if !f(super::Stored::Bytes(bytes))? {
                let row = self.full_row(key, bytes, ctx)?;
                f(super::Stored::Row(row))?;
            }
            self.emitted += 1;
        }
    }

    /// A plain sequential scan's rows with their keys (a DELETE's source), as `next` would
    /// return them: as stored where its filter is decided over the stored values (or it has
    /// none) and nothing is out of line, else as `emit` makes them.
    fn each_keyed(&mut self, f: &mut dyn FnMut(&[u8], super::Stored<'_>) -> Result<()>, mut rest: Option<&mut dyn super::Rest>, ctx: &ExecCtx) -> Result<Option<()>> {
        // (A fetch: the scan begins, as its first range read would begin it, `Phase`.)
        let b = self.begin(ctx)?;
        let p = &self.plan;
        if self.par.is_some()
            || self.emitted > 0
            || ctx.instrumented()
            || p.limit.is_some()
            || !p.with_key
            || self.secondary
            || self.ios
            || self.ios_cols.is_some()
            || self.am.is_some()
            || self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || self.point
            || self.implied
            || p.index.is_some()
            || !matches!(p.access, Access::Seq | Access::Unplanned)
            || p.mark.is_some()
            || p.sys
            || !matches!(self.stat, StatTarget::Off | StatTarget::Seq(_) | StatTarget::Dense(_))
            || super::sizing::tracked(p.table.oid)
            || p.table.columns.iter().any(|c| c.virtual_gen)
            || predicate_locked(&p.table, ctx)
        {
            return Ok(None);
        }
        self.par_tried = true;
        // (A bulk DELETE's rows of a table past the model, its rewrite reading them as stored,
        // streamed as `heap_mode` streams a table it doesn't put in heap order: a placed
        // table's would otherwise come in heap order, ranked a row at a time. Nothing shows
        // the order: a DELETE places no new versions, and one with RETURNING doesn't come
        // here. A modelled heap's are read as before.)
        if !super::sizing::heap_modelled(&p.table, ctx) {
            self.streamed = true;
        }
        let filtered = p.filter.is_some();
        // (The rows left out go to `rest` as stored when the scan reads all of the table's,
        // forward, a batch at a time from the store, `next_plain`: told once when it doesn't.)
        let whole = {
            let rows = index_prefix(p.table.oid, 0);
            let rg = ranges_of(&self.phase, b);
            rg.len() == 1 && rg[0].0 == rows && rg[0].1 == prefix_end(&rows)
        } && self.cur_range == 0 && self.iter.is_none() && !self.rev && self.skip.is_none() && p.current_of.is_none();
        if !whole && let Some(r) = rest.take() {
            r.none();
        }
        // (Where in the store's batch they are: `rest` is shown the batch once its last row
        // is read, before the scan fills it again, and no row is copied for it.)
        let mut left: Vec<u32> = Vec::new();
        // (And every row read: what `rest` and `f` were given has to be the same.)
        let mut seen = crate::storage::rewrite::Marks::default();
        // (The rows read, counted for the statistics a batch at a time.)
        let mut read = 0u32;
        if filtered {
            self.kfilter_made(ctx);
        }
        // (A bulk DELETE of a table past the model prunes the pages an UPDATE left now, all at
        // once: to prune each as the scan comes to it, every row's page is looked up. PostgreSQL
        // prunes a page before it deletes there, and a deletion changes no other page, so it is the
        // same in the end. Nothing may look at the pages meanwhile: the filter only compares stored
        // values, and no other session holds a lock that could make this one wait. One that takes
        // its first lock on the table later still can, and finds free space PostgreSQL would only
        // make after the wait.)
        if whole
            && self.est_prune.is_some()
            && (!filtered || matches!(self.kfilter, Some(Some((_, Some(_))))))
            && !ctx.txn.borrow().others_change(self.plan.table.oid)
            && let Some(prune) = self.est_prune.take()
        {
            prune.all_now(self.plan.table.oid, ctx)?;
        }
        loop {
            if let Err(e) = ctx.check() {
                self.count_rows(ctx, read);
                return Err(e);
            }
            if self.held && self.rb.remaining() <= 1 {
                self.count_rows(ctx, std::mem::take(&mut read));
                if let Some(r) = &mut rest
                    && !left.is_empty()
                {
                    r.batch(&self.rb, &left);
                    left.clear();
                }
            }
            match self.next_raw_ref(ctx) {
                Ok(true) => {}
                r => {
                    self.count_rows(ctx, read);
                    if let Some(r) = &mut rest {
                        r.end(seen);
                    }
                    return r.map(|_| Some(()));
                }
            }
            if rest.is_some() && !self.reads_in_key_order()
                && let Some(r) = rest.take()
            {
                r.none();
            }
            // (The row borrowed from the batch, or from `one`, while `f` reads it, as `next`
            // makes its rows; the filter decided on its stored values, `filter_kernel`'s
            // first way. Only a row that way can't decide is taken out for `emit`.)
            let ios = self.ios_cols.is_none();
            let (key, bytes) = match &self.one {
                Some((k, v)) => (&k[..], &v[..]),
                None => self.rb.peek().expect("a row handed out"),
            };
            if rest.is_some() {
                seen.add(key);
            }
            let pass = match crate::storage::toast::has_external(bytes) {
                true => None,
                false if filtered => match self.kfilter.as_ref().and_then(|k| k.as_ref()) {
                    Some((_, Some(c))) if ios => row_data_fast(bytes).and_then(|d| c.passes(d)),
                    _ => None,
                },
                false => Some(true),
            };
            // (A row left out, for `rest`: as stored only when it came in the store's batch,
            // of a scan that leaves out-of-line values where they are, `seek`.)
            let stored = self.one.is_none() && self.toast.is_some();
            #[inline(always)]
            fn leave(stored: bool, rest: &mut Option<&mut dyn super::Rest>, left: &mut Vec<u32>, at: usize) {
                match rest {
                    Some(_) if stored => left.push(at as u32),
                    Some(r) => {
                        r.none();
                        *rest = None;
                    }
                    None => {}
                }
            }
            let r = match pass {
                Some(pass) => {
                    read += 1;
                    if !pass {
                        ctx.filtered(self.key);
                        leave(stored, &mut rest, &mut left, self.rb.pos());
                        Ok(())
                    } else {
                        self.emitted += 1;
                        f(key, super::Stored::Bytes(bytes))
                    }
                }
                None => {
                    // (The kernel's other way, or `emit`, over the row taken out of the batch.)
                    let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
                    let (key, bytes) = match &one {
                        Some((k, v)) => (&k[..], &v[..]),
                        None => rb.peek().expect("a row handed out"),
                    };
                    let pass = match filtered && !crate::storage::toast::has_external(bytes) {
                        true => self.filter_kernel(bytes, None, ctx),
                        false => None,
                    };
                    let r = match pass {
                        Some(pass) => {
                            read += 1;
                            if !pass {
                                ctx.filtered(self.key);
                                leave(stored, &mut rest, &mut left, rb.pos());
                                Ok(())
                            } else {
                                self.emitted += 1;
                                f(key, super::Stored::Bytes(bytes))
                            }
                        }
                        None => match self.emit(key, bytes, ctx) {
                            Ok(Some(row)) => f(key, super::Stored::Row(row)),
                            Ok(None) => {
                                leave(stored, &mut rest, &mut left, rb.pos());
                                Ok(())
                            }
                            Err(e) => Err(e),
                        },
                    };
                    self.rb = rb;
                    r
                }
            };
            self.one = None;
            if let Err(e) = r {
                self.count_rows(ctx, read);
                return Err(e);
            }
            // (The rows after it in the store's batch, while the filter decides each on its
            // stored values: each handed to `f` here, as `next_raw_ref` would hand it out next,
            // without its calls. The batch's last row, one the filter can't decide so, and the
            // rows of a scan that does more for each (heap order, kills) go the way above.)
            if self.est_prune.is_none() && self.held && (if self.tid_order { self.streamed } else { self.kills.is_none() }) {
                let kf = match self.kfilter.as_ref().and_then(|k| k.as_ref()) {
                    Some((_, Some(c))) if ios => Some(c),
                    _ => None,
                };
                while self.rb.remaining() > 1 {
                    if let Err(e) = ctx.check() {
                        self.count_rows(ctx, read);
                        return Err(e);
                    }
                    let at = self.rb.pos() + 1;
                    let (key, bytes) = self.rb.get(at);
                    let pass = if crate::storage::toast::has_external(bytes) {
                        None
                    } else if !filtered {
                        Some(true)
                    } else {
                        match (kf, row_data_fast(bytes)) {
                            (Some(c), Some(d)) => c.passes(d),
                            _ => None,
                        }
                    };
                    let Some(pass) = pass else { break };
                    read += 1;
                    if rest.is_some() {
                        seen.add(key);
                    }
                    // (A row filtered out isn't counted, `ExecCtx::filtered`: nothing counts
                    // under this way, which EXPLAIN ANALYZE doesn't take.)
                    let r = if !pass {
                        leave(stored, &mut rest, &mut left, at);
                        Ok(())
                    } else {
                        self.emitted += 1;
                        f(key, super::Stored::Bytes(bytes))
                    };
                    self.rb.advance();
                    if let Err(e) = r {
                        self.count_rows(ctx, read);
                        return Err(e);
                    }
                }
            }
        }
    }

    /// Use the same ordered index fetches and accounting as each_picked.
    /// The projection belongs to this read only. A scan that declines,
    /// or one rescanned later, still returns the original row shape.
    fn each_column(&mut self, col: usize, f: &mut dyn FnMut(&Value) -> Result<()>, ctx: &ExecCtx) -> Result<Option<()>> {
        use super::Stored;
        if !self.secondary || self.proj.is_some() || self.point || self.ios_cols.is_some()
            || col >= self.plan.table.columns.len() || !self.project_columns(&[col as u32], ctx)
        {
            return Ok(None);
        }
        let result = self.each_picked(&mut |r| {
            match r {
                Stored::Cols(data, cols) => {
                    // Column blocks can offer a packed row with a different
                    // column number. Use the one offered by the scan.
                    let [col] = cols else { return Ok(false) };
                    let mut pos = 0;
                    if crate::storage::sst::get_varint(data, &mut pos)? <= *col as u64 {
                        // projected_row supplies ADD COLUMN's missing value.
                        return Ok(false);
                    }
                    crate::storage::cols::skip_cols(data, &mut pos, *col as usize)?;
                    use crate::storage::row::tag;
                    match data.get(pos..) {
                        Some([tag::FLOAT8, rest @ ..]) if rest.len() >= 8 => {
                            f(&Value::Float8(f64::from_le_bytes(rest[..8].try_into().unwrap())))?;
                        }
                        Some([tag::FLOAT4, rest @ ..]) if rest.len() >= 4 => {
                            f(&Value::Float4(f32::from_le_bytes(rest[..4].try_into().unwrap())))?;
                        }
                        _ => f(&crate::storage::cols::decode_value_fast(data, &mut pos)?)?,
                    }
                }
                Stored::Row(row) => {
                    let [v] = row.as_slice() else { return Err(crate::error::internal("expected one projected index column")) };
                    f(v)?;
                }
                Stored::Bytes(_) => return Ok(false),
            }
            Ok(true)
        }, ctx);
        self.proj = None;
        result
    }

    /// A plain index scan's rows (`picks`) as `next` returns them, each offered as its stored
    /// values (`pick`). Its parallel workers are tried first, as `next` tries them (None when
    /// they run: `next` reads their rows).
    fn each_picked(&mut self, f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        if !self.picks(ctx) {
            return Ok(None);
        }
        if !self.par_tried {
            self.par_tried = true;
            if self.sorted.is_none() && !self.streamed && !self.point {
                self.par = self.start_parallel(None, Vec::new(), super::Computed::default(), ctx)?;
            }
        }
        if self.par.is_some() {
            return Ok(None);
        }
        // (A copy: `emit`, for a row `pick` can't offer as stored, reads the scan's own. A scan
        // making the table's whole rows, `whole_rows`: every column.)
        let cols = match &self.proj {
            Some(c) => c.clone(),
            None => (0..self.plan.table.columns.len() as u32).collect(),
        };
        // (A store writing column blocks, storage format 5: loops of its own.)
        let colblocks = ctx.txn.borrow().colblocks();
        // (The entries the scan's marks walked past its rows counted once it ends, not a
        // row at a time: `count_kill_reads`.)
        if self.point {
            let r = match colblocks {
                true => self.each_picked_point_cols(&cols, f, ctx),
                false => self.each_picked_point(&cols, f, ctx),
            };
            self.count_kill_reads(ctx);
            return r.map(Some);
        }
        if !self.owned && colblocks {
            let r = self.each_picked_cols(&cols, f, ctx);
            self.count_kill_reads(ctx);
            return r.map(Some);
        }
        loop {
            ctx.check()?;
            if !self.next_raw_ref(ctx)? {
                self.count_kill_reads(ctx);
                return Ok(Some(()));
            }
            let one = self.one.take();
            self.pick_or_batch(one.as_ref().map(|(k, v)| (&k[..], &v[..])), &cols, f, ctx)?;
            // A dense batch often has many entries with no equal key.
            // Stop before any tie, missing row or possible continuation
            // in the following batch. next_secondary_ref handles those.
            if !self.owned && self.tid_order && self.run.is_empty() {
                let distinct = self.distinct && ctx.snapshot().is_some();
                while self.epos + 1 < self.erow.len() {
                    let i = self.epos;
                    let row = self.erow[i];
                    if row == NO_ROW || self.erow[i + 1] == NO_ROW {
                        break;
                    }
                    let prefix = entry_prefix(&self.erb, i);
                    if !distinct && prefix == entry_prefix(&self.erb, i + 1) {
                        break;
                    }
                    ctx.check()?;
                    self.epos += 1;
                    self.rb.set_pos(row as usize);
                    if let Some(k) = &mut self.kills {
                        k.passed_own(prefix, || ctx.txn.borrow().xid_if_assigned());
                    }
                    if let Some(prune) = &mut self.est_prune {
                        let (key, bytes) = self.rb.get(row as usize);
                        prune.read(self.plan.table.oid, key, stored_tid(bytes), ctx);
                    }
                    self.pick_or_batch(None, &cols, f, ctx)?;
                }
            }
        }
    }

    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        use crate::catalog::IndexKey;
        let p = &self.plan;
        let (ix, b) = p.index.as_ref()?;
        // (A btree scan of one key range: its rows in the index's order, or the reverse. Keys under
        // a collation's sort keys or a made operator class are left out; a bpchar key without
        // its trailing spaces (index key format 4) is in bpchar's order.)
        if !matches!(p.access, Access::Index { .. } | Access::Unplanned)
            || p.current_of.is_some()
            || ix.method != "btree"
            || !b.order.is_empty()
            || b.colls.iter().flatten().any(|k| !k.trims_only())
            || self.range_count() != 1
            || self.keys.is_some()
            || self.am.is_some()
            || self.sample.is_some()
            || self.only.is_some()
            || self.par.is_some()
            || self.emitted > 0
        {
            return None;
        }
        // (A column by its place in the rows the scan makes: once a projection above has asked for
        // some columns only (`project_columns`), those, in their order. A key that isn't among them
        // ends the order: what comes after it is sorted only within it.)
        let place = |c: usize| match self.proj.as_deref() {
            Some(p) => p.iter().position(|&x| x as usize == c),
            None => Some(c),
        };
        let cols: Vec<(usize, bool, bool)> = ix
            .columns
            .iter()
            .map_while(|c| match c.key {
                // (A backward scan: each key the other way.)
                IndexKey::Column(i) if c.opclass == 0 && c.collation.is_none() => Some((place(i)?, c.desc != p.reverse, c.nulls_first != p.reverse)),
                _ => None,
            })
            .collect();
        (!cols.is_empty()).then_some(cols)
    }

    fn pipeline(
        &mut self,
        above: Vec<Arc<super::pipe::Stage>>,
        spec: Option<Arc<super::partial::Spec>>,
        ctx: &ExecCtx,
    ) -> Result<Option<u8>> {
        if self.par_tried || self.emitted > 0 || self.sorted.is_some() || self.streamed || self.plan.limit.is_some() {
            return Ok(None);
        }
        if above.is_empty() && spec.is_none() {
            return Ok(None);
        }
        let Some(par) = self.start_parallel(spec, above, super::Computed::default(), ctx)? else {
            return Ok(None);
        };
        self.par_tried = true;
        self.par = Some(par);
        Ok(Some(0))
    }

    fn compute_in_workers(&mut self, mut c: super::Computed, ctx: &ExecCtx) -> Result<Option<usize>> {
        if self.par_tried || self.emitted > 0 || self.sorted.is_some() || self.streamed || self.plan.limit.is_some() {
            return Ok(None);
        }
        // (A sequential scan asked for its rows of some columns one at a time,
        // `project_columns`: it makes them so, and nothing is computed below it.)
        if self.proj.is_some() && !self.secondary {
            return Ok(None);
        }
        // (Rows asked for whole, `Computed::whole`: a sequential scan's.)
        if c.whole && (self.secondary || self.keys.is_some() || self.point) {
            return Ok(None);
        }
        // (A column the filter reads is decoded.)
        if let Some(f) = &self.plan.filter {
            let reads = super::need::of([f]);
            c.raw.retain(|&i| reads.as_ref().is_some_and(|n| !n.get(i).copied().unwrap_or(false)));
        }
        // (The rows of `c.proj`'s columns alone where the workers only decode them and each
        // value is one of those columns, read from the row so made.)
        let proj = c.proj.take();
        c.proj = proj.filter(|cols| self.projects(cols, &c));
        if let Some(cols) = &c.proj {
            for k in &mut c.extra {
                if let super::kernel::K::Col(i) = k {
                    *i = cols.binary_search(&(*i as u32)).unwrap_or(usize::MAX);
                }
            }
        }
        let width = match &c.proj {
            Some(cols) => cols.len(),
            None => self.plan.table.columns.len() + usize::from(self.plan.with_key),
        };
        let Some(par) = self.start_parallel(None, Vec::new(), c, ctx)? else {
            return Ok(None);
        };
        self.par_tried = true;
        self.par = Some(par);
        Ok(Some(width))
    }

    fn take_skipped(&mut self) -> usize {
        self.par.as_mut().map_or(0, |p| std::mem::take(&mut p.skipped))
    }

    fn has_flat(&self) -> bool {
        self.par.as_ref().is_some_and(|p| p.flat()) && self.plan.filter.is_none() && self.plan.limit.is_none()
    }

    /// (A sequential scan that reads its chunks on this thread for a reader of every row,
    /// `Computed::whole`, hands them on as they are stored: `ParScan::take_stored`.)
    fn stored_rows(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if self.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?.is_none() {
            return Ok(false);
        }
        Ok(self.plan.filter.is_none() && self.plan.limit.is_none() && self.par.as_mut().is_some_and(|p| p.take_stored()))
    }

    /// (`stored_rows` for a reader that picks its columns. A filter, a limit or rows read
    /// with their keys say no before anything is asked of the scan.)
    fn stored_rows_picked(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if self.plan.filter.is_some() || self.plan.limit.is_some() || self.plan.with_key {
            return Ok(false);
        }
        if self.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?.is_none() {
            return Ok(false);
        }
        Ok(self.par.as_mut().is_some_and(|p| p.take_stored_picked()))
    }

    /// (A batch counted where `next_par` counts its rows, the scan's end as `next_flat`'s.)
    fn next_stored_batch(&mut self, ctx: &ExecCtx) -> Result<Option<super::StoredBatch>> {
        ctx.check()?;
        let Some(par) = self.par.as_mut() else {
            return Err(crate::error::internal("a scan without stored rows was asked for them"));
        };
        match par.next_stored()? {
            Some((b, read)) => {
                self.count_read(read as i64, ctx);
                self.emitted += b.ends.len();
                Ok(Some(b))
            }
            None => {
                let n = par.trailing() as i64;
                self.count_read(n, ctx);
                self.finish_parallel_index(ctx);
                // (A modelled heap's pages, as the serial scan's end prunes them.)
                self.prune_to(self.nblocks, ctx);
                Ok(None)
            }
        }
    }

    /// (A parallel scan's batch whole, counted where `next_par` counts its rows: the rows
    /// read once a batch, the scan's end as there.)
    fn next_flat(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<Value>, usize)>> {
        ctx.check()?;
        let Some(par) = self.par.as_mut() else {
            return Err(crate::error::internal("a scan without batches was asked for one"));
        };
        match par.next_flat()? {
            Some((vals, width, read)) => {
                self.count_read(read as i64, ctx);
                self.emitted += vals.len() / width;
                Ok(Some((vals, width)))
            }
            None => {
                let n = par.trailing() as i64;
                self.count_read(n, ctx);
                self.finish_parallel_index(ctx);
                // (A modelled heap's pages, as the serial scan's end prunes them.)
                self.prune_to(self.nblocks, ctx);
                Ok(None)
            }
        }
    }

    fn pending_bitmap(&self, ctx: &ExecCtx) -> bool {
        matches!(&self.keys, Some(Keys::Pending(run)) if matches!(&**run, Run::Bitmap(_)))
            && super::sizing::heap_modelled(&self.plan.table, ctx)
    }

    fn replay_bitmap(&mut self, ctx: &ExecCtx) -> Result<()> {
        let Some(keys) = self.keyset.take() else { return Err(crate::error::internal("missing bitmap keys")) };
        // The parallel scan has its own iterators. This scan has not
        // fetched a row, and its filter already excludes the index quals.
        self.par = None;
        self.emitted = 0;
        self.keys = Some(Keys::List(bitmap_order(&self.plan, keys.data_keys(), ctx).into_iter()));
        Ok(())
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<super::pipe::Item>> {
        if self.par.is_some() {
            return self.next_par(ctx);
        }
        Ok(self.next(ctx)?.map(|r| super::pipe::Item::Row(r, super::pipe::ALL)))
    }

    /// (`next`, then the rest of the workers' batch its row came in, where `next` does nothing
    /// to a row but count it: no filter left to this thread, no limit, no columns picked.
    /// The reads counted once for the run; a cancel is seen at the next run.)
    fn next_run(&mut self, out: &mut Vec<Row>, ctx: &ExecCtx) -> Result<bool> {
        let Some(r) = self.next(ctx)? else { return Ok(false) };
        out.push(r);
        if self.plan.filter.is_none()
            && self.plan.limit.is_none()
            && self.proj.is_none()
            && let Some(par) = &mut self.par
        {
            let (mut read, mut level) = (0i64, 0usize);
            for (row, lvl, _, rd) in par.rest_of_batch() {
                read += rd as i64;
                level += usize::from(lvl == 0);
                out.push(row);
            }
            self.emitted += level;
            self.count_read(read, ctx);
        }
        Ok(true)
    }

    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.count_kill_reads(ctx);
        self.rescan_index(ctx)
    }

    /// (`rescan_index`'s checks of the scan itself.)
    fn can_rescan(&self) -> bool {
        let s: &ScanPlan = &self.plan;
        let Some((ix, b)) = &s.index else { return false };
        self.keys.is_none()
            && self.am.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && self.par.is_none()
            && !self.ios
            && matches!(ix.method.as_str(), "btree" | "hash")
            && matches!(s.access, Access::Index { .. })
            && b.order.is_empty()
    }

    /// (A serial or parallel index scan by its entries checking no filter on the rows it
    /// makes, nor locking them: they are only read. And a sequential scan with no filter,
    /// read a row at a time (`seq_plan`; no filter is `implied` for it, that being an index
    /// range's doing, and one it had would read the stored row before `emit` makes it,
    /// `lazy_row`): the projection above made a second row of each and dropped the scan's,
    /// 607 instructions of the 2,176 a row of four columns read for one, by an exact count.
    /// A reader of every row has the scan's chunks give it the columns instead,
    /// `chunks_for_whole`.)
    fn project_columns(&mut self, cols: &[u32], ctx: &ExecCtx) -> bool {
        let p = &self.plan;
        let seq = self.seq_plan();
        if !(self.secondary || seq)
            || (p.filter.is_some() && !self.implied)
            || self.emitted > 0
            || self.par_tried
            || p.mark.is_some()
            || p.with_key
            || p.sys
            || self
                .ios_cols
                .as_ref()
                .is_some_and(|ic| cols.iter().any(|&c| !ic.iter().any(|x| x.0 == c as usize)))
            || self.ios
            || self.am.is_some()
            || self.keys.is_some()
            || self.only.is_some()
            || self.sample.is_some()
            || ctx.instrumented()
            || cols.last().is_none_or(|&c| c as usize >= p.table.columns.len())
        {
            return false;
        }
        if seq {
            SEQ_PROJECTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if self.ios_cols.is_some() {
            IOS_PROJECTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.proj = Some(cols.into());
        self.ios_slots = self.ios_cols.as_deref().map(|ic| ios_slots_of(ic, cols));
        true
    }

    /// (A scan `next` makes the rows of itself, `plain_rows`, reading them serially: a row
    /// passed over is read from the batch and counted as `next` counts it, its pages pruned
    /// as the scan passes them (`next_raw_ref`, `pass_run`), and never decoded: a batch's
    /// rows at a step. The first row goes through `next`, which decides how the scan reads.)
    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        let mut k = 0;
        if n > 0 && !self.par_tried {
            if self.next(ctx)?.is_none() {
                return Ok(0);
            }
            k = 1;
        }
        let unmade = self.par.is_none() && !self.point && self.plain_rows();
        while k < n {
            if !unmade {
                if self.next(ctx)?.is_none() {
                    break;
                }
                k += 1;
                continue;
            }
            // (The scan's own bound, a LIMIT's with its OFFSET, `ScanPlan::limit`: no row
            // past it, as `next` gives none.)
            let room = self.plan.limit.map_or(usize::MAX, |l| l.saturating_sub(self.emitted));
            if room == 0 {
                break;
            }
            ctx.check()?;
            if !self.next_raw_ref(ctx)? {
                self.count_kill_reads(ctx);
                break;
            }
            // (A row `next_raw` made, not the batch's: `next`'s way.)
            if let Some((key, bytes)) = self.one.take() {
                if self.emit(&key, &bytes, ctx)?.is_some() {
                    k += 1;
                }
                continue;
            }
            self.count_row(ctx);
            // (And the rows after it in the batch that it would hand out next, `pass_run`:
            // their pages pruned as the scan passes them, counted together.)
            let run = self.pass_run_upto(ctx, true, usize::try_from(n - k - 1).unwrap_or(usize::MAX).min(room - 1));
            self.count_rows(ctx, run as u32);
            self.emitted += 1 + run;
            k += 1 + run as u64;
            SEQ_SKIPPED.fetch_add(1 + run as u64, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(k)
    }

    /// (A sequential scan: a projection whose every row is read asks its chunks for the
    /// columns, `Computed::whole` with `proj`, before it asks for rows made of them. One
    /// with a filter too: its chunks apply the filter, and `project_columns` would say no
    /// to it anyway.)
    fn chunks_for_whole(&self) -> bool {
        self.seq_plan()
    }

    /// (Its table's columns, when its rows are those: not with system columns or a key added,
    /// an index-only scan's, or rows already narrowed.)
    fn row_width(&self) -> Option<usize> {
        let p = &self.plan;
        (self.proj.is_none() && self.ios_cols.is_none() && !self.ios && !p.sys && !p.with_key && p.mark.is_none())
            .then(|| p.table.columns.len())
    }

    /// (A btree or hash index scan `rescan_index` starts over, of a table `open_scan` would
    /// scan the same way again: of its own storage, not dropped while the statement waited,
    /// not an EvalPlanQual test's.)
    fn restartable(&self, ctx: &ExecCtx) -> bool {
        let s: &ScanPlan = &self.plan;
        s.table.foreign.is_none()
            && s.current_of.is_none()
            && s.sample.is_none()
            && matches!(s.access, Access::Index { only: false, .. })
            && s.index.as_ref().is_some_and(|(ix, b)| {
                matches!(ix.method.as_str(), "btree" | "hash") && b.order.is_empty() && b.any.is_none() && b.skip.is_none()
            })
            && self.keys.is_none()
            && self.am.is_none()
            && !ctx.instrumented()
            && ctx.epq.borrow().is_none()
            && !ctx.gone_rels.borrow().contains(&s.table.oid)
    }

    fn park(&mut self) {
        // Everything else as `open_scan_as` makes it, and nothing held that dropping the node
        // would let go of: what the plan alone decides is kept; what one execution read,
        // decided or holds (its snapshot's iterators and rows, the LP_DEAD marks still
        // queued, the heap model's watch unless its marker is idle, a temporary table's
        // transaction) goes now. (Every field named: a new one is decided here.)
        let ScanNode {
            key: _,
            need: _,
            above: _,
            stat: _,
            plan,
            phase,
            cur_range,
            iter,
            rb,
            rb_max,
            held,
            one,
            run_blocks,
            hstream,
            hstream_tried,
            any_order,
            skip,
            rev: _,
            kills,
            secondary: _,
            emitted,
            only: _,
            sample: _,
            keys: _,
            ios: _,
            ios_entries,
            tid_order: _,
            sorted,
            streamed,
            in_order,
            prefilter,
            toast,
            filter_cols,
            lazy,
            kfilter,
            implied,
            rest,
            point,
            proj,
            erb,
            spare,
            probe,
            plan_decided: _,
            // (Kept: the LIMIT's count as the execution that opened it read it; a count
            // given as a parameter only moves the choice of workers.)
            bound: _,
            fscan,
            fetch_calls,
            dscan,
            fmask: _,
            plain,
            next_mode,
            ios_slots,
            ios_est,
            #[cfg(debug_assertions)]
            kept_cols: _,
            erow,
            epos,
            owned,
            par,
            par_tried,
            range_rest,
            part_writes: _,
            run,
            pending,
            distinct: _,
            blocks,
            prune_next,
            est_prune,
            nblocks,
            fetcher,
            fetched,
            batch,
            ios_cols,
            am: _,
            keyset,
            ios_vis,
        } = self;
        *keyset = None;
        *ios_vis = None;
        // (One range's buffers stay for the restart to write its key into: `ranges_again`,
        // which binds it again, so the next execution begins it at its first read.)
        match phase {
            Phase::Bound { ranges, .. } | Phase::Begun(ranges) => ranges.truncate(1),
        }
        *cur_range = 0;
        *range_rest = None;
        *iter = None;
        rb.clear();
        *rb_max = RB_MIN as u32;
        *held = false;
        *one = None;
        run_blocks.clear();
        *hstream = None;
        *hstream_tried = false;
        *any_order = false;
        *skip = None;
        // (A marker with nothing left to mark stays for the restart to start over,
        // `Kills::again`: its drop would do nothing, now or later, and a new one would take
        // the heap model's watch again, a count every session's scans write.)
        if !kills.as_ref().is_some_and(super::sizing::Kills::idle) {
            *kills = None;
        }
        *emitted = 0;
        *ios_entries = None;
        *sorted = None;
        *streamed = false;
        *in_order = None;
        *prefilter = None;
        *toast = None;
        *filter_cols = None;
        *lazy = None;
        *kfilter = None;
        *implied = false;
        *rest = None;
        *point = false;
        *probe = Probe::Not;
        // (Asked again by the projection above as it starts over.)
        *proj = None;
        // (Decided again at the next execution's first row: the plan may be another, `adopt`.)
        *plain = None;
        *next_mode = NEXT_UNDECIDED;
        *ios_slots = None;
        *ios_est = None;
        erb.clear();
        *spare = None;
        *fscan = None;
        *fetch_calls = 0;
        *dscan = None;
        erow.clear();
        *epos = 0;
        *owned = false;
        *par = None;
        *par_tried = false;
        run.clear();
        *pending = None;
        blocks.clear();
        *prune_next = 0;
        *est_prune = None;
        *nblocks = None;
        // (A fetcher with nothing to note stays for the restart, `Fetcher::keeps`: a new one
        // per execution took the heap model's lock and cloned the database's, the id table's
        // and the model's references, counts every session's scans write.)
        if !matches!(fetcher, Some(Some(f)) if f.keeps()) {
            *fetcher = None;
        }
        fetched.clear();
        *batch = first_batch(plan) as u32;
        *ios_cols = None;
    }

    /// (The same table, access, index and direction: what `open_scan_as` decides from the
    /// plan is decided again as `restart` runs, but for the columns decoded, which the
    /// new filter must read as the old one does, and the run of equal keys.)
    fn adopt(&mut self, plan: &Arc<crate::sql::plan::Plan>) -> bool {
        let crate::sql::plan::Plan::Scan(new) = &**plan else { return false };
        let old: &ScanPlan = &self.plan;
        let index = |s: &ScanPlan| s.index.as_ref().map(|(ix, b)| (ix.oid, b.order.is_empty()));
        let filter_cols = |s: &ScanPlan| {
            let mut out = Vec::new();
            s.filter.as_ref().is_none_or(|f| super::need::mark(f, &mut out)).then_some(out)
        };
        if new.table.oid != old.table.oid
            || !Arc::ptr_eq(&new.table, &old.table)
            || index(new) != index(old)
            || new.reverse != old.reverse
            || new.mark.is_some()
            || old.mark.is_some()
            || new.current_of.is_some()
            || new.sample.is_some()
            || new.with_key != old.with_key
            || new.limit != old.limit
            || new.sys != old.sys
            || !matches!((&new.access, &old.access), (Access::Index { only: a, .. }, Access::Index { only: b, .. }) if a == b)
            || filter_cols(new).is_none()
            || filter_cols(new) != filter_cols(old)
        {
            return false;
        }
        let Some(shared) = super::planref::scan(plan) else { return false };
        self.key = &**new as *const ScanPlan as usize;
        self.plan = shared;
        self.plan_decided = None;
        true
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        // `open_scan`'s check, then its ranges and binding (`rescan_index`'s).
        let s: &ScanPlan = &self.plan;
        super::sizing::opens(s.table.oid, ctx)?;
        // (The catalog by reference: a count every session's statements write.)
        if let Some(name) = ctx.with_catalog(|cat| cat.views.get(&s.table.oid).filter(|v| !v.populated).map(|v| v.name.clone())) {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("materialized view \"{name}\" has not been populated"),
            )
            .hint("Use the REFRESH MATERIALIZED VIEW command."));
        }
        if !self.rescan_index(ctx)? {
            return Err(crate::error::internal("an index scan that restarts without a rescan"));
        }
        self.batch = first_batch(&self.plan) as u32;
        self.ios_cols = if self.secondary { index_only_columns(&self.plan, ctx) } else { None };
        self.ios_slots = match (&self.ios_cols, &self.proj) {
            (Some(ic), Some(p)) => Some(ios_slots_of(ic, p)),
            _ => None,
        };
        // (As `open_scan_as` decides them, at this execution's snapshot and isolation; what
        // the plan alone decides, once.)
        let (implied, point, rest) = self
            .plan_decided
            .get_or_insert_with(|| (filter_implied_plan(&self.plan), unique_point_plan(&self.plan), filter_rest_plan(&self.plan)))
            .clone();
        let snap = ctx.snapshot().is_some();
        self.implied = self.secondary && self.only.is_none() && snap && implied;
        self.rest = rest.filter(|_| self.secondary && self.only.is_none() && snap);
        self.point = self.secondary
            && self.only.is_none()
            && self.ios_cols.is_none()
            && !self.ios
            && snap
            && point
            && !predicate_locked(&self.plan.table, ctx)
            && one_a_key(ctx);
        Ok(())
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.plan.limit.is_some_and(|l| self.emitted >= l) {
            return Ok(None);
        }
        // (The one test a row that the first row's was: past it, the rows of any scan but a
        // `plain_ios` one, by the loop below as before; the first row's work out of line.)
        if self.next_mode != NEXT_ROWS {
            if self.next_mode == NEXT_IOS {
                return self.next_plain_ios(ctx);
            }
            if let Some(r) = self.next_not_rows(ctx)? {
                return Ok(r);
            }
        }
        if self.par.is_some() {
            return match self.next_par(ctx)? {
                None => Ok(None),
                Some(super::pipe::Item::Row(r, _)) => Ok(Some(match &self.proj {
                    Some(cols) => pick_columns(r, cols),
                    None => r,
                })),
                Some(super::pipe::Item::Part(_)) => Err(crate::error::internal("parts from a scan")),
            };
        }
        loop {
            ctx.check()?;
            if self.point && self.probe == Probe::Not && let Some(r) = self.point_probe(ctx)? {
                self.one = Some(r);
            } else if !self.next_raw_ref(ctx)? {
                // (The entries after the last row returned were passed too.)
                if let Some(e) = &mut self.ios_entries {
                    let n = e.rest();
                    if n > 0 {
                        ctx.count(self.key, |s| s.fetches += n);
                    }
                    let past = e.read_past_rows();
                    if let StatTarget::Index(ix) = self.stat
                        && past > 0
                    {
                        super::pgstat::count_returned(ctx, ix, past as i64);
                    }
                }
                self.count_kill_reads(ctx);
                return Ok(None);
            };
            // (A sequential scan that does nothing to a row but count and make it,
            // `plain_rows`: made here from the batch where it lies. `emit` has a row's every
            // other case to pass first, and its caller moves the batch out and back for it:
            // 400 instructions a row of the 1,569 `SELECT k FROM t` reads, an exact count.)
            // (A scan decided not to be one passes on one byte's test: the DML and filtered
            // scans' rows, which this must not cost.)
            if self.plain != Some(false) && self.plain_rows() && self.one.is_none() {
                let (key, bytes) = self.rb.peek().expect("a row handed out");
                self.count_row(ctx);
                let row = match &self.proj {
                    Some(cols) => self.projected_row(key, bytes, cols, ctx)?,
                    None => self.full_row(key, bytes, ctx)?,
                };
                self.emitted += 1;
                return Ok(Some(row));
            }
            // (The row borrowed from the batch while its row is made.)
            let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
            let (key, bytes) = match &one {
                Some((k, v)) => (&k[..], &v[..]),
                None => rb.peek().expect("a row handed out"),
            };
            let r = self.emit(key, bytes, ctx);
            self.rb = rb;
            if let Some(row) = r? {
                // (Debug builds read on, and check that the key has no other visible row.)
                debug_assert!(!self.point || self.emitted <= 1, "a second visible row of a unique key");
                if self.point && !cfg!(debug_assertions) {
                    self.end_point_range();
                }
                return Ok(Some(row));
            }
        }
    }
}

impl ScanNode {
    /// A unique key's one visible row was returned: the range is done, its entries after it
    /// name versions the snapshot doesn't see.
    fn end_point_range(&mut self) {
        self.cur_range = self.range_count();
        self.range_rest = None;
        self.fetched.clear();
        self.erow.clear();
        self.epos = 0;
        if let Some(it) = self.iter.take() {
            self.spare = Some(it);
        }
    }

    /// What `next` returns for the stored row `bytes` under `key`: counted, read, checked
    /// against the filter and locked (None: skipped).
    /// A row handed out, counted as its scan counts it.
    /// `count_row` of `n` rows.
    fn count_rows(&self, ctx: &ExecCtx, n: u32) {
        match self.stat {
            StatTarget::Seq(t) if n > 0 => super::pgstat::count_returned(ctx, t, n as i64),
            StatTarget::Seq(_) | StatTarget::Off | StatTarget::Dense(_) => {}
            _ => (0..n).for_each(|_| self.count_row(ctx)),
        }
    }

    fn count_row(&self, ctx: &ExecCtx) {
        match self.stat {
            StatTarget::Off | StatTarget::Dense(_) => {}
            StatTarget::Seq(t) => super::pgstat::count_returned(ctx, t, 1),
            StatTarget::Index(ix) => super::pgstat::count_index_tuple(ctx, ix),
            StatTarget::Fetched(t) => super::pgstat::count_fetched(ctx, t, 1),
        }
    }

    /// The index tuples the scan's marks walked past its rows (`Kills::take_read`: entries
    /// of versions the snapshot doesn't see, which PostgreSQL's index scan returns and counts
    /// in idx_tup_read before its heap fetch or kill_prior_tuple passes them), counted. Where
    /// the scan ends (`each_picked`'s paths, `next`'s end, `finish_parallel_index`) and before a
    /// rescan, not a row at a time (that cost range reads ~5 instructions a row). A scan
    /// stopped before its end and parked (under a LIMIT) leaves its out: `park` has no context.
    /// (Out of line: inlined at `each_picked`'s exits, it changed the registers of the row loop
    /// `pick` is inlined into: range reads +0.1%.)
    #[inline(never)]
    fn count_kill_reads(&mut self, ctx: &ExecCtx) {
        if let (Some(k), &StatTarget::Index(ix)) = (&mut self.kills, &self.stat) {
            let n = k.take_read();
            if n > 0 {
                super::pgstat::count_returned(ctx, ix, n as i64);
            }
        }
    }

    /// Whether an index-only scan's row under `key` was a heap fetch, as PostgreSQL's
    /// index-only scan decides it (pgstat_count_heap_fetch, idx_tup_fetch): its page not
    /// all-visible. Every page all-visible (the model's watch, `Fetcher::all_visible`): none.
    /// A heap not modelled (its visibility map not known): a fetch, as before.
    fn ios_heap_fetch(&self, key: &[u8], ctx: &ExecCtx) -> bool {
        if let Some(Some(f)) = &self.fetcher
            && f.all_visible()
        {
            return false;
        }
        match super::sizing::row_locations(&self.plan.table, &[key.to_vec()], ctx) {
            Some(l) => l.into_iter().next().flatten().is_none_or(|(_, all_visible)| !all_visible),
            // (Past the model: its visibility map since a VACUUM, where known.)
            None => !super::sizing::estimated_entry_visible(self.plan.table.oid, key, ctx),
        }
    }

    /// An index-only scan's row made from its entry (`ios_cols`, no stored row to give its TID):
    /// its TID in the model's heap and whether reaching it is a heap fetch (`ios_heap_fetch`), in
    /// one lookup, the TID then given to `note_fetch` as a stored row's would be. Every page
    /// all-visible: no lookup, no fetch. A row the model doesn't place: a fetch, as before; a
    /// table past the model: its map since a VACUUM (`estimated_all_visible`).
    fn ios_location(&self, key: &[u8], ctx: &ExecCtx) -> (Option<crate::catalog::heapsim::Tid>, Option<bool>) {
        if let Some(Some(f)) = &self.fetcher
            && f.all_visible()
        {
            return (None, Some(false));
        }
        match super::sizing::row_locations(&self.plan.table, &[key.to_vec()], ctx) {
            Some(l) => match l.into_iter().next().flatten() {
                Some((tid, all_visible)) => (Some(tid), Some(!all_visible)),
                None => (None, Some(true)),
            },
            // (Past the model: its visibility map since a VACUUM, where known.)
            None => (None, Some(!super::sizing::estimated_entry_visible(self.plan.table.oid, key, ctx))),
        }
    }

    /// The row under `key` (stored with the heap TID `tid`) fetched, for the heap's model:
    /// an index scan's or a scan by keys'.
    fn note_fetch(&mut self, key: &[u8], tid: Option<crate::catalog::heapsim::Tid>, ctx: &ExecCtx) {
        if (self.plan.index.is_some() || self.keys.is_some()) && self.only.is_none() {
            Self::note_heap_fetch(&mut self.fetcher, self.plan.table.oid, key, tid, ctx);
        }
    }

    /// Borrow just the fetch state so the key and row can stay in the batch.
    fn note_heap_fetch(
        fetcher: &mut Option<Option<super::sizing::Fetcher>>,
        t: u32,
        key: &[u8],
        tid: Option<crate::catalog::heapsim::Tid>,
        ctx: &ExecCtx,
    ) {
        if let Some(f) = fetcher.get_or_insert_with(|| super::sizing::Fetcher::new(t, ctx)) {
            f.fetched_at(key, tid);
            super::pgstat::count_reclaimed(ctx, t, f.take_reclaimed());
        }
    }

    /// `Node::each_picked` of a plain index scan: whether this scan's rows can go out as
    /// their stored values (`Stored::Cols`), decided once per execution. Only where `emit`
    /// would do nothing per row but count it, note its fetch and decode its columns `proj`:
    /// no filter it doesn't imply, no lock, mark, system or key columns, LIMIT or
    /// instrumentation, no predicate locks, an index scan of the table's rows by reference.
    fn picks(&self, ctx: &ExecCtx) -> bool {
        let p = &self.plan;
        (self.proj.is_some() || self.whole_rows())
            && self.emitted == 0
            && self.par.is_none()
            && self.secondary
            && !self.ios
            && self.ios_cols.is_none()
            && self.am.is_none()
            && self.keys.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && !ctx.instrumented()
            && p.limit.is_none()
            && (p.filter.is_none() || self.implied)
            && !p.with_key
            && p.mark.is_none()
            && !p.sys
            && p.index.is_some()
            && matches!(p.access, Access::Index { only: false, .. })
            && !predicate_locked(&p.table, ctx)
            && !p.table.columns.iter().any(|c| c.virtual_gen)
    }

    /// A sequential scan by its plan: the table's rows in its heap's order, no index.
    /// (`Access::Unplanned` with no index is the binder's sequential scan, as
    /// `start_parallel` and `each_stored` read it. Fixed when the node is made.)
    fn seq_plan(&self) -> bool {
        let p = &self.plan;
        matches!(p.access, Access::Seq | Access::Unplanned) && p.index.is_none()
    }

    /// Whether `emit` would do nothing with this scan's row but count it and make it
    /// (`projected_row`, or `full_row` with its system columns): a sequential scan
    /// (`seq_plan`) of the table's rows as they come, with no filter (so no `lazy_row`, no
    /// kernel, nothing to check), no lock, its rows' keys not asked for (`with_key`: an
    /// UPDATE's or DELETE's target, whose rows `emit` notes for the change), no sample, no
    /// one row asked for. `note_fetch` does nothing without an index or keys, and a
    /// predicate lock is the relation's, taken as the scan begins. Decided once an execution.
    /// (Always inline, its deciding out of line: `next` asks it for every row of every scan,
    /// one byte's test. As a function of its own, which a second caller made it, it cost
    /// every scan's row five instructions.)
    #[inline(always)]
    fn plain_rows(&mut self) -> bool {
        match self.plain {
            Some(p) => p,
            None => self.plain_decided(),
        }
    }

    /// `plain_rows`, decided.
    #[inline(never)]
    fn plain_decided(&mut self) -> bool {
        let p = &self.plan;
        let plain = self.seq_plan()
            && !self.secondary
            && self.keys.is_none()
            && self.am.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && !self.ios
            && self.ios_cols.is_none()
            && !self.implied
            && p.filter.is_none()
            && p.mark.is_none()
            && !p.with_key;
        self.plain = Some(plain);
        plain
    }

    /// `next` at a scan's first row (and after a rescan or a park, `NEXT_UNDECIDED`): a keyed
    /// scan begun, workers started, and how its rows are made: a `plain_ios` scan's first row
    /// (`Some`), else `None` (by `next`'s loop).
    #[inline(never)]
    fn next_not_rows(&mut self, ctx: &ExecCtx) -> Result<Option<Option<Row>>> {
        if !self.par_tried {
            self.par_tried = true;
            // (A keyed scan begins at its first read; a bitmap's before its filter is
            // compiled: it takes out of the filter what the bitmap checked.)
            if let Some(Keys::Pending(_)) = self.keys {
                self.begin(ctx)?;
            }
            if self.sorted.is_none() && !self.streamed && !self.point {
                self.par = self.start_parallel(None, Vec::new(), super::Computed::default(), ctx)?;
            }
        }
        // (An index-only scan that does nothing to a row but count it and make it from its
        // entry: the entries read by reference, none copied.)
        if self.par.is_none() && self.plain_ios_decided(ctx) {
            self.next_mode = NEXT_IOS;
            return self.next_plain_ios(ctx).map(Some);
        }
        self.next_mode = NEXT_ROWS;
        Ok(None)
    }

    /// `plain_ios`, decided at the scan's first row: an index-only scan of rows made from
    /// its entries (`ios_cols`) whose `emit` would only note its fetch, count it and make it:
    /// no filter it doesn't imply, no lock, mark or key, no LP_DEAD marks, no EXPLAIN ANALYZE
    /// count, no sample, not a unique key's probe; its runs of equal keys in any order
    /// (`ios_any_order`: no heap order to put them in). Else (and from a row where that no
    /// longer holds, `ios_leave_plain`) `next_raw` and `emit`.
    #[inline(never)]
    fn plain_ios_decided(&mut self, ctx: &ExecCtx) -> bool {
        let p = &self.plan;
        self.ios_cols.is_some()
            && matches!(self.stat, StatTarget::Index(_))
            && matches!(p.access, Access::Index { only: true, .. })
            && self.secondary
            && !self.owned
            && !self.point
            && self.keys.is_none()
            && self.am.is_none()
            && self.only.is_none()
            && self.sample.is_none()
            && self.kills.is_none()
            && !self.ios
            && self.par.is_none()
            && self.rest.is_none()
            && (p.filter.is_none() || self.implied)
            && p.mark.is_none()
            && !p.with_key
            && self.emitted == 0
            && self.run.is_empty()
            && self.pending.is_none()
            && self.fetched.is_empty()
            && self.ios_any_order(ctx)
    }

    /// `next` of a `plain_ios` scan: its next entry's row, from the entry where it lies in
    /// `erb` (at `epos`), as `emit` makes an index-only scan's: its fetch noted and counted
    /// (`ios_location`: none on an all-visible heap; for a table past the model, its map
    /// since a VACUUM, asked once a batch), its index tuple and block counted.
    fn next_plain_ios(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let StatTarget::Index(ix) = self.stat else { return Err(crate::error::internal("an index-only scan without its index")) };
        let t = self.plan.table.oid;
        loop {
            if self.epos >= self.erb.len() {
                ctx.check()?;
                if !self.read_entries(ctx)? {
                    return Ok(None);
                }
                self.epos = 0;
                self.ios_est = None;
                IOS_PLAIN_BATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // (Run-time keys bound at the first read, `bind_keys`, can bring LP_DEAD marks:
                // the rest by `emit`, which passes them.)
                if self.kills.is_some() {
                    self.ios_leave_plain();
                    return self.next(ctx);
                }
                continue;
            }
            let (tid, fetch) = match self.fetcher.get_or_insert_with(|| super::sizing::Fetcher::new(t, ctx)) {
                Some(f) if f.all_visible() => (None, Some(false)),
                // (A page no longer all-visible: the rest by `emit`, in heap order.)
                Some(_) => {
                    self.ios_leave_plain();
                    return self.next(ctx);
                }
                None => match self.ios_est {
                    Some(f) => (None, Some(f)),
                    None if super::sizing::is_estimated(t, &ctx.sess.db) => {
                        self.ios_est = super::sizing::estimated_visibility(t, &ctx.sess.db).map(|v| !v);
                        (None, self.ios_est)
                    }
                    None => self.ios_location(self.erb.get(self.epos).1, ctx),
                },
            };
            let (k, d) = self.erb.get(self.epos);
            // (`note_fetch`, by its fields apart from `erb`'s.)
            if let Some(Some(f)) = &mut self.fetcher {
                f.fetched_at(d, tid);
                super::pgstat::count_reclaimed(ctx, t, f.take_reclaimed());
            }
            super::pgstat::count_returned(ctx, ix, 1);
            if fetch.unwrap_or_else(|| self.ios_heap_fetch(d, ctx)) {
                if let Some(prune) = &mut self.est_prune {
                    prune.read(t, d, tid, ctx);
                }
                super::pgstat::count_fetched(ctx, ix, 1);
            }
            super::pgstat::count_blocks(ctx, ix, 1);
            let cols = self.ios_cols.as_deref().expect("index-only columns");
            let row = self.ios_row(cols, d, k, ctx)?;
            #[cfg(debug_assertions)]
            if self.implied
                && let Some(f) = &self.plan.filter
                && !key_runs(f)
            {
                let whole = if self.proj.is_some() { self.index_row(cols, d, k, ctx)? } else { row.clone() };
                assert!(eval_bool(f, &whole, ctx).unwrap_or(true), "a row outside its index range");
            }
            self.epos += 1;
            self.emitted += 1;
            return Ok(Some(row));
        }
    }

    /// A `plain_ios` scan goes on by `next_raw` and `emit`: the entries of its batch not yet
    /// returned owned onto `fetched`, as `fetch_entries` puts them.
    #[cold]
    fn ios_leave_plain(&mut self) {
        self.next_mode = NEXT_ROWS;
        // (The rows it returned weren't passed: the marks' count of entries walked stands
        // against them as against a parallel chunk's, agent 352's review.)
        if let Some(k) = &mut self.kills {
            k.rows_read(self.emitted as u64);
        }
        for i in self.epos..self.erb.len() {
            let (k, d) = self.erb.get(i);
            self.fetched.push_back((k.to_vec(), d.to_vec(), Some(bytes::Bytes::copy_from_slice(k))));
        }
        self.epos = self.erb.len();
    }

    /// Without a projection above (`proj`), whether the scan's rows are its table's rows
    /// whole, every column decoded in order, nothing after them: then `projected_row` of every
    /// column is the row `full_row` makes (no dropped column, no column left undecoded).
    fn whole_rows(&self) -> bool {
        let p = &self.plan;
        self.proj.is_none()
            && self.need.as_ref().is_none_or(|n| n.len() >= p.table.columns.len() && n.iter().all(|&b| b))
            && !p.with_key
            && !p.sys
            && !p.table.columns.iter().any(|c| c.dropped || c.virtual_gen)
    }

    /// One row of `each_picked` (`key`, stored as `bytes`) offered to `f`: its stored values
    /// with the columns `proj` (`Stored::Cols`), else decoded as `emit` makes it.
    #[inline(always)]
    fn pick(&mut self, key: &[u8], bytes: &[u8], cols: &[u32], f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<()> {
        self.pick_or_batch(Some((key, bytes)), cols, f, ctx)
    }

    /// With no separate row, use the dense reader's current row in place.
    /// Only emit needs the entire scan mutably and thus the batch moved out.
    #[inline(always)]
    fn pick_or_batch(
        &mut self,
        row: Option<(&[u8], &[u8])>,
        cols: &[u32],
        f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        let (key, bytes) = row.unwrap_or_else(|| self.rb.get(self.rb.pos()));
        if (self.toast.is_some() && crate::storage::toast::has_external(bytes)) || super::sizing::tracked(self.plan.table.oid) {
            let made = match row {
                Some((k, v)) => self.emit(k, v, ctx)?,
                None => {
                    let rb = std::mem::take(&mut self.rb);
                    let (k, v) = rb.peek().expect("a row handed out");
                    let result = self.emit(k, v, ctx);
                    self.rb = rb;
                    result?
                }
            };
            if let Some(r) = made {
                f(super::Stored::Row(r))?;
            }
            return Ok(());
        }
        self.count_row(ctx);
        let (tid, data) = picked_header(bytes)?;
        // picks requires an index and excludes a scan of one given row.
        Self::note_heap_fetch(&mut self.fetcher, self.plan.table.oid, key, tid, ctx);
        // (A filter the key range applies exactly holds: checked again in debug builds, not one
        // that runs something (`key_runs`: a domain's CHECK calling a function would run again
        // a row; a debug check must have no effect of its own).)
        #[cfg(debug_assertions)]
        if let Some(flt) = &self.plan.filter
            && !key_runs(flt)
        {
            let whole = self.full_row(key, bytes, ctx)?;
            assert!(eval_bool(flt, &whole, ctx).unwrap_or(true), "a row outside its index range");
        }
        self.emitted += 1;
        if !f(super::Stored::Cols(data, cols))? {
            let row = self.projected_row(key, bytes, cols, ctx)?;
            f(super::Stored::Row(row))?;
        }
        Ok(())
    }

    /// `each_picked` of a unique key's scan (`point`): its rows as the loop over
    /// `next_raw_ref` makes them, the key's entry and row read by the probe first
    /// (`point_probe`), the range ended at the key's one visible row as `next` ends it.
    #[inline(never)]
    fn each_picked_point(&mut self, cols: &[u32], f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<()> {
        loop {
            ctx.check()?;
            if self.point && self.probe == Probe::Not && let Some(r) = self.point_probe(ctx)? {
                self.one = Some(r);
            } else if !self.next_raw_ref(ctx)? {
                return Ok(());
            }
            let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
            let (key, bytes) = match &one {
                Some((k, v)) => (&k[..], &v[..]),
                None => rb.peek().expect("a row handed out"),
            };
            let r = self.pick(key, bytes, cols, f, ctx);
            self.rb = rb;
            r?;
            debug_assert!(self.emitted <= 1, "a second visible row of a unique key");
            if !cfg!(debug_assertions) {
                self.end_point_range();
            }
        }
    }

    /// `each_picked_point` in a store writing column blocks (storage format 5): the probe's
    /// row a column block's row as its block and row (`point_probe_cols`), offered as
    /// `pick_col` offers it; the rest as `each_picked_point` has it.
    #[inline(never)]
    fn each_picked_point_cols(&mut self, cols: &[u32], f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<()> {
        use crate::storage::point::Found;
        let (mut buf, picked) = (Vec::new(), (0..cols.len() as u32).collect::<Vec<u32>>());
        let plain = self.col_plain(cols);
        let mut rows = self.cols_unsent(cols);
        loop {
            ctx.check()?;
            if self.point && self.probe == Probe::Not && let Some((k, found)) = self.point_probe_cols(ctx)? {
                match found {
                    Found::Bytes(v) => self.one = Some((k, v)),
                    Found::Col(blk, row) => {
                        self.pick_col(&k, &blk, row, cols, &picked, plain, &mut buf, &mut rows, f, ctx)?;
                        debug_assert!(self.emitted <= 1, "a second visible row of a unique key");
                        if !cfg!(debug_assertions) {
                            self.end_point_range();
                        }
                        continue;
                    }
                }
            } else if !self.next_raw_ref(ctx)? {
                return Ok(());
            }
            let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
            let (key, bytes) = match &one {
                Some((k, v)) => (&k[..], &v[..]),
                None => rb.peek().expect("a row handed out"),
            };
            let r = self.pick(key, bytes, cols, f, ctx);
            self.rb = rb;
            r?;
            debug_assert!(self.emitted <= 1, "a second visible row of a unique key");
            if !cfg!(debug_assertions) {
                self.end_point_range();
            }
        }
    }

    /// `each_picked` in a store writing column blocks (storage format 5): the entries' rows
    /// fetched as `next_secondary_ref` fetches them, but those of column blocks left unmade
    /// (`next_secondary_cols`, `fetch_dense_cols`), each offered as the values of the columns
    /// picked, read from its block (`pick_col`); the others as `pick` offers them. Format 4's
    /// loop keeps its code: this is chosen once per execution, before a row is read.
    #[inline(never)]
    fn each_picked_cols(&mut self, cols: &[u32], f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<()> {
        let mut lz = crate::storage::batch::LazyRows::default();
        let (mut buf, picked) = (Vec::new(), (0..cols.len() as u32).collect::<Vec<u32>>());
        let plain = self.col_plain(cols);
        // (Whether the rows go as rows decoded from their blocks: a column the wire writer
        // doesn't send from stored values, or the consumer turned a row's down.)
        let mut rows = self.cols_unsent(cols);
        // (The rows are offered in the batch's order: each found from where the last was.)
        let mut at = crate::storage::batch::RowCursor::default();
        loop {
            ctx.check()?;
            if !self.next_secondary_cols(&mut lz, ctx)? {
                return Ok(());
            }
            let (rb, one) = (std::mem::take(&mut self.rb), self.one.take());
            let r = match &one {
                Some((k, v)) => self.pick(k, v, cols, f, ctx),
                None => match lz.row_from(rb.pos(), &mut at) {
                    Some((blk, row)) => self.pick_col(rb.key(rb.pos()), blk, row, cols, &picked, plain, &mut buf, &mut rows, f, ctx),
                    None => {
                        let (key, bytes) = rb.peek().expect("a row handed out");
                        self.pick(key, bytes, cols, f, ctx)
                    }
                },
            };
            self.rb = rb;
            r?;
        }
    }

    /// Whether one of the columns `cols` is of a type the wire writer doesn't send from its
    /// stored value in text format (`server::put_data_row_stored`: booleans, strings,
    /// integers, OIDs), so a column block's rows had better go decoded from the start (a
    /// guess either way costs only an offer turned down).
    /// `pick_col`'s checks that don't depend on the block, made once per execution (a prepared
    /// statement's each execution asks again): how many of a row's columns `cols` reach (a block
    /// of fewer, rows stored before a column was added, has its rows made), and whether the
    /// table's values may be compressed or out of line (`sizing::tracked`: they are put back).
    fn col_plain(&self, cols: &[u32]) -> (u32, bool) {
        (cols.iter().map(|&c| c + 1).max().unwrap_or(0), super::sizing::tracked(self.plan.table.oid))
    }

    fn cols_unsent(&self, cols: &[u32]) -> bool {
        use crate::types::DataType as T;
        let t = &self.plan.table.columns;
        cols.iter().any(|&c| !t.get(c as usize).is_some_and(|c| matches!(c.ty, T::Bool | T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Int2 | T::Int4 | T::Int8 | T::Oid)))
    }

    /// `pick` of a column block's row `row` (`key`, left unmade): the values of its columns
    /// `cols` written as a row of those alone (`ColDir::picked_into`) and offered with the
    /// columns `picked` (0, 1, ...); turned down (a type the consumer doesn't send from stored
    /// values: a numeric), the row of those columns decoded from the block (`ColDir::decoded`),
    /// and the rows after it so at once (`rows`). Else (a column added since the row was
    /// stored, a table whose rows are tracked) the row made and offered as `pick` offers it.
    #[allow(clippy::too_many_arguments)]
    fn pick_col(
        &mut self,
        key: &[u8],
        blk: &crate::storage::sst::Block,
        row: u32,
        cols: &[u32],
        picked: &[u32],
        (width, tracked): (u32, bool),
        buf: &mut Vec<u8>,
        rows: &mut bool,
        f: &mut dyn FnMut(super::Stored<'_>) -> Result<bool>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        let dir = blk.col_dir().expect("a column block");
        let d = &blk.data()[..];
        buf.clear();
        if width > dir.ncols || tracked {
            blk.row_into(row, None, buf);
            return self.pick(key, buf, cols, f, ctx);
        }
        self.count_row(ctx);
        self.note_fetch(key, dir.tid_of(d, row as usize), ctx);
        // (A filter the key range applies exactly holds: checked again in debug builds.)
        #[cfg(debug_assertions)]
        if let Some(flt) = &self.plan.filter
            && !key_runs(flt)
        {
            let mut bytes = Vec::new();
            blk.row_into(row, None, &mut bytes);
            let whole = self.full_row(key, &bytes, ctx)?;
            assert!(eval_bool(flt, &whole, ctx).unwrap_or(true), "a row outside its index range");
        }
        self.emitted += 1;
        if !*rows {
            dir.picked_into(d, row as usize, cols, buf);
            if f(super::Stored::Cols(buf, picked))? {
                return Ok(());
            }
            *rows = true;
        }
        let mut out = Vec::with_capacity(cols.len());
        for &c in cols {
            out.push(dir.decoded(d, c as usize, row as usize, buf)?);
        }
        f(super::Stored::Row(out))?;
        Ok(())
    }

    /// A unique key's scan (`point`) at its start: its entry read by one probe
    /// (`probe_point`'s `first_snap`) and its row fetched (`fetch_stored`), as `next_raw`'s
    /// run of one has them, the entry passed for the dead-entry marker: (data key, row).
    /// None: the loop over `next_raw_ref` goes on as it would after `probe_point` (the probe
    /// declined: nothing done; no entry: the scan ends there; the entry's row not visible:
    /// the range is read as a scan, as `fetch_entries` has it).
    fn point_probe(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<u8>, bytes::Bytes)>> {
        if !self.point
            || self.probe != Probe::Not
            || self.rev
            || self.cur_range != 0
            || self.iter.is_some()
            || self.range_count() != 1
            || self.skip.is_some()
            || self.ios_cols.is_some()
            || self.emitted != 0
            || !self.tid_order
            || !self.secondary
            || self.am.is_some()
            || self.keys.is_some()
        {
            return Ok(None);
        }
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        let b = self.begin(ctx)?;
        let found = {
            let (start, end) = &ranges_of(&self.phase, b)[0];
            ctx.txn.borrow().first_snap(start, end, &snap)?
        };
        let Some(found) = found else {
            return Ok(None);
        };
        // (Debug builds: what the range's scan finds first.)
        #[cfg(debug_assertions)]
        {
            let (start, end) = &ranges_of(&self.phase, b)[0];
            let mut it = ctx.txn.borrow().scan_snap(start, end, &snap);
            let scanned = it.next().transpose()?;
            assert_eq!(found.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), scanned.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), "a point probe's entry");
        }
        POINT_PICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cur_range = 1;
        self.probe = Probe::Fetching;
        let Some((ikey, dkey)) = found else {
            return Ok(None);
        };
        let row = self.fetch_stored_one(&dkey, ctx)?;
        self.probe = Probe::Done;
        let Some(row) = row else {
            self.cur_range = 0;
            return Ok(None);
        };
        // (The entry's key columns: the entry key less the data key's suffix, `next_entry`.)
        let cut = ikey.len().saturating_sub(dkey.len().saturating_sub(8));
        if let Some(k) = &mut self.kills {
            k.passed_own(&ikey[..cut], || ctx.txn.borrow().xid_if_assigned());
        }
        if let Some(prune) = &mut self.est_prune {
            prune.read(self.plan.table.oid, &dkey, stored_tid(&row), ctx);
        }
        Ok(Some((dkey.to_vec(), row)))
    }

    /// `point_probe` for `each_picked_point_cols` (storage format 5): the entry's row fetched as
    /// `fetch_found_one` fetches it, a column block's row as its block and row.
    fn point_probe_cols(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<u8>, crate::storage::point::Found)>> {
        if !self.point
            || self.probe != Probe::Not
            || self.rev
            || self.cur_range != 0
            || self.iter.is_some()
            || self.range_count() != 1
            || self.skip.is_some()
            || self.ios_cols.is_some()
            || self.emitted != 0
            || !self.tid_order
            || !self.secondary
            || self.am.is_some()
            || self.keys.is_some()
        {
            return Ok(None);
        }
        let Some(snap) = ctx.snapshot() else {
            return Ok(None);
        };
        let b = self.begin(ctx)?;
        let found = {
            let (start, end) = &ranges_of(&self.phase, b)[0];
            ctx.txn.borrow().first_snap(start, end, &snap)?
        };
        let Some(found) = found else {
            return Ok(None);
        };
        // (Debug builds: what the range's scan finds first.)
        #[cfg(debug_assertions)]
        {
            let (start, end) = &ranges_of(&self.phase, b)[0];
            let mut it = ctx.txn.borrow().scan_snap(start, end, &snap);
            let scanned = it.next().transpose()?;
            assert_eq!(found.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), scanned.as_ref().map(|(k, v)| (k.as_slice(), &v[..])), "a point probe's entry");
        }
        POINT_PICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cur_range = 1;
        self.probe = Probe::Fetching;
        let Some((ikey, dkey)) = found else {
            return Ok(None);
        };
        let row = self.fetch_found_one(&dkey, ctx)?;
        self.probe = Probe::Done;
        let Some(row) = row else {
            self.cur_range = 0;
            return Ok(None);
        };
        // (The entry's key columns: the entry key less the data key's suffix, `next_entry`.)
        let cut = ikey.len().saturating_sub(dkey.len().saturating_sub(8));
        if let Some(k) = &mut self.kills {
            k.passed_own(&ikey[..cut], || ctx.txn.borrow().xid_if_assigned());
        }
        Ok(Some((dkey.to_vec(), row)))
    }

    /// `fetch_stored_one` for `point_probe_cols`: its first fetch of a row with its values put
    /// back through `Txn::get_one_found_snap` (a column block's row not made); any other as
    /// `fetch_stored_one` fetches it.
    fn fetch_found_one(&mut self, key: &[u8], ctx: &ExecCtx) -> Result<Option<crate::storage::point::Found>> {
        use crate::storage::point::Found;
        let raw = self.plan.mark.is_none() && !self.plan.sys && super::sizing::tracked(self.plan.table.oid);
        match ctx.snapshot() {
            Some(snap) if !raw && self.fetch_calls == 0 => {
                self.fetch_calls += 1;
                ctx.txn.borrow().get_one_found_snap(key, &snap)
            }
            _ => Ok(self.fetch_stored_one(key, ctx)?.map(Found::Bytes)),
        }
    }

    fn emit(&mut self, key: &[u8], bytes: &[u8], ctx: &ExecCtx) -> Result<Option<Row>> {
        // (An index-only scan's row from its entry: `bytes` is the entry, no stored row's.)
        let tid = if self.ios_cols.is_some() { None } else { stored_tid(bytes) };
        match (matches!(self.plan.access, Access::Index { only: true, .. }), &self.stat) {
            // (An index-only scan's row: a heap fetch only where its page isn't all-visible.)
            (true, &StatTarget::Index(ix)) => {
                let (tid, fetch) = match self.ios_cols {
                    Some(_) => self.ios_location(key, ctx),
                    None => (tid, None),
                };
                self.note_fetch(key, tid, ctx);
                super::pgstat::count_returned(ctx, ix, 1);
                if fetch.unwrap_or_else(|| self.ios_heap_fetch(key, ctx)) {
                    super::pgstat::count_fetched(ctx, ix, 1);
                }
                super::pgstat::count_blocks(ctx, ix, 1);
            }
            _ => {
                self.count_row(ctx);
                self.note_fetch(key, tid, ctx);
            }
        }
        // (An UPDATE's or DELETE's row: the TID its old version is stored with, for a table
        // past the model's page record, `sizing::scanned_for_change`.)
        if self.plan.with_key {
            super::sizing::scanned_for_change(self.plan.table.oid, key, tid, &ctx.sess.db);
        }
        if self.ios {
            let counted = match &mut self.ios_entries {
                Some(e) => e.upto_row(&self.plan.table, key, ctx),
                None => None,
            };
            let fetches = match counted {
                Some(n) => n,
                None => {
                    let fetch = match super::sizing::row_locations(&self.plan.table, &[key.to_vec()], ctx) {
                        Some(l) => l.into_iter().next().flatten().is_none_or(|(_, all_visible)| !all_visible),
                        // (Past the model: its visibility map since a VACUUM, where known.)
                        None => !super::sizing::estimated_entry_visible(self.plan.table.oid, key, ctx),
                    };
                    u64::from(fetch)
                }
            };
            if fetches > 0 {
                ctx.count(self.key, |s| s.fetches += fetches);
            }
        }
        // (An index-only scan from the entries never takes predicate locks:
        // `index_only_columns`.)
        // A filter over a few columns of rows whose other columns read include big values
        // (pgvector's): the filter first, over its own columns, and the rest decoded only
        // for the rows it keeps. (Not where a fetched row takes a predicate lock first.)
        // A plain sequential scan's row read in place, the filter's kernel first (`LazyScan`).
        let lazy = match self.lazy_row(key, bytes, ctx)? {
            Some((None, _)) => {
                ctx.filtered(self.key);
                return Ok(None);
            }
            Some((Some(r), decided)) => Some((r, decided)),
            None => None,
        };
        let mut prefiltered = false;
        // (A row with out-of-line values: the filter's columns decoded once, for both.)
        let mut probed: Option<(Row, Rc<[bool]>)> = None;
        let early = lazy.is_none()
            && self.ios_cols.is_none()
            && !self.implied
            && self.plan.filter.is_some()
            && !predicate_locked(&self.plan.table, ctx);
        // (Decided over the stored values, nothing decoded: `StoredCmps`. Any scan's row,
        // an UPDATE's or a locking clause's too: pgbench's `UPDATE pgbench_branches ... WHERE
        // bid = $1` reads its table's every row by a sequential scan.)
        if early {
            match self.filter_kernel(bytes, None, ctx) {
                Some(false) => {
                    ctx.filtered(self.key);
                    return Ok(None);
                }
                Some(true) => prefiltered = true,
                None => {}
            }
        }
        // (Else over the filter's columns by its kernel, else `eval`.)
        if early
            && !prefiltered
            && let Some(fm) = self.prefilter_mask().or_else(|| self.external_prefilter(bytes))
        {
            let ext = self.toast.is_some() && crate::storage::toast::has_external(bytes);
            let probe = match ext {
                true => self.row_ext(key, bytes, Some(&fm), None, ctx)?,
                false => scan_row_need(&self.plan, key, bytes, &fm, ctx)?,
            };
            let pass = match self.filter_kernel(bytes, Some(&probe), ctx) {
                Some(p) => p,
                None => eval_bool(self.rest.as_deref().or(self.plan.filter.as_ref()).expect("a filter"), &probe, ctx)?,
            };
            if !pass {
                ctx.filtered(self.key);
                return Ok(None);
            }
            prefiltered = true;
            if ext {
                probed = Some((probe, fm));
            }
        }
        let mut row = match (lazy, &self.ios_cols, probed) {
            (Some((r, decided)), ..) => {
                prefiltered = decided;
                r
            }
            (None, Some(cols), _) => self.ios_row(cols, key, bytes, ctx)?,
            (None, None, Some((probe, fm))) => self.row_ext(key, bytes, self.need.as_deref(), Some((probe, &fm)), ctx)?,
            (None, None, None) => match &self.proj {
                Some(cols) => self.projected_row(key, bytes, cols, ctx)?,
                None => self.full_row(key, bytes, ctx)?,
            },
        };
        if (self.plan.index.is_some() || self.keys.is_some())
            && self.only.is_none()
            && self.ios_cols.is_none()
            && predicate_locked(&self.plan.table, ctx)
        {
            ssi_fetched(&self.plan.table, key, bytes, ctx)?;
        }
        // SSI: a TID scan locks each tuple it fetches (before its other quals are
        // checked): here, the rows its TID conditions select.
        let fetched = |row: &Row| match &self.plan.access {
            Access::Tid { quals, .. } => {
                quals.iter().any(|q| eval_bool(q, row, ctx).unwrap_or(false))
            }
            Access::TidRange(quals) => {
                quals.iter().all(|q| eval_bool(q, row, ctx).unwrap_or(false))
            }
            _ => false,
        };
        if matches!(self.plan.access, Access::Tid { .. } | Access::TidRange(_))
            && predicate_locked(&self.plan.table, ctx)
            && fetched(&row)
        {
            let tid = shown_tid(self.plan.table.oid, key, bytes, ctx);
            ctx.txn
                .borrow_mut()
                .predicate_lock(self.plan.table.oid, Some(tid));
            let me = ctx.txn.borrow().id;
            ctx.sess.db.ssi.read_row(me, self.plan.table.oid, key)?;
        }
        // (A filter the key range applies exactly holds: checked again in debug builds.)
        #[cfg(debug_assertions)]
        if self.implied
            && let Some(f) = &self.plan.filter
            && !key_runs(f)
        {
            let whole = match &self.ios_cols {
                Some(cols) if self.proj.is_some() => self.index_row(cols, key, bytes, ctx)?,
                _ if self.proj.is_some() => self.filter_row(key, bytes, f, ctx)?,
                _ => row.clone(),
            };
            assert!(eval_bool(f, &whole, ctx).unwrap_or(true), "a row outside its index range");
        }
        if !prefiltered
            && !self.implied
            && self.plan.filter.is_some()
            && !match self.filter_kernel(bytes, Some(&row), ctx) {
                Some(pass) => pass,
                None => eval_bool(self.rest.as_deref().or(self.plan.filter.as_ref()).expect("a filter"), &row, ctx)?,
            }
        {
            ctx.filtered(self.key);
            return Ok(None);
        }
        // (The conjuncts the key range applies hold: checked in debug builds, those alone, the
        // others possibly having effects: a function's NOTICE.)
        #[cfg(debug_assertions)]
        if self.rest.is_some()
            && let Some(f) = &self.plan.filter
            && let Some(implied) = implied_conjuncts(&self.plan)
        {
            // (An index-only scan's row is made from its index entry, `bytes` being the entry's:
            // the conjuncts its key range applies read only the index's columns, which it has.)
            let whole = if self.ios_cols.is_some() { row.clone() } else { self.filter_row(key, bytes, f, ctx)? };
            for (c, _) in conjuncts(f).into_iter().zip(implied).filter(|&(c, i)| i && !key_runs(c)) {
                assert!(eval_bool(c, &whole, ctx).unwrap_or(true), "a row outside its index range");
            }
        }
        if let Some((mark, wait)) = self.plan.mark {
            let locked = lock_row(&self.plan.table, key, mark, wait, Xltw::Lock, ctx)?;
            if matches!(locked, Locked::Same | Locked::Newer(_)) {
                super::sizing::row_locked(&self.plan.table, key, lock_mode(mark), ctx)?;
            }
            match locked {
                Locked::Gone | Locked::Skipped | Locked::Later => return Ok(None),
                Locked::Same => {}
                Locked::Newer(fresh) => {
                    // READ COMMITTED: re-check the newest version against the filter.
                    row = self.full_row(key, &fresh, ctx)?;
                    if let Some(f) = &self.plan.filter
                        && !eval_bool(f, &row, ctx)?
                    {
                        return Ok(None);
                    }
                }
            }
        }
        self.emitted += 1;
        Ok(Some(row))
    }
}

/// What a row is once its lock is held. A copy of it from before is good only where this says `Same`:
/// what waited for the lock let another transaction's change in. To change a row, `lock_current`.
/// (Name each answer where it is read: one taken for another is a wrong result nobody sees.)
#[must_use = "a row read before its lock may have changed since"]
pub enum Locked {
    /// Another transaction deleted the row.
    Gone,
    /// SKIP LOCKED: another transaction holds it.
    Skipped,
    /// A later command of this transaction wrote it (TM_SelfModified): the row is there, but not as this command
    /// sees it. Only where `lock_row_with`'s `later` asks.
    Later,
    /// Unchanged since our snapshot.
    Same,
    /// Changed: here is the newest committed version.
    Newer(bytes::Bytes),
}

/// TidRecheck for an UPDATE / DELETE's EvalPlanQual: whether the newer version (at `tid`)
/// still has a TID a TID scan of `t` in `plan` asks for. None: no such scan (or its
/// conditions aren't constant TIDs).
pub fn tid_recheck(
    plan: &crate::sql::plan::Plan,
    t: u32,
    tid: (u32, u16),
    ctx: &ExecCtx,
) -> Result<Option<bool>> {
    use crate::sql::expr::Expr;
    use crate::sql::plan::Plan;
    fn find(p: &Plan, t: u32) -> Option<&ScanPlan> {
        match p {
            Plan::Scan(s) if s.table.oid == t => Some(s),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Sort { input, .. } => find(input, t),
            Plan::Join { left, right, .. } => find(left, t).or_else(|| find(right, t)),
            _ => None,
        }
    }
    let Some(s) = find(plan, t) else { return Ok(None) };
    let want = Value::Tid(tid.0, tid.1);
    // A TID range scan (TidRangeRecheck): the new version's TID within every bound.
    if let Access::TidRange(quals) = &s.access {
        for q in quals {
            let Expr::Call(def, args, ty) = q else { return Ok(None) };
            if args.len() != 2 {
                return Ok(None);
            }
            let tid_arg = Expr::Const(want.clone(), crate::types::DataType::Tid);
            let call = match (args[0].columns().is_empty(), args[1].columns().is_empty()) {
                (false, true) => Expr::Call(def.clone(), vec![tid_arg, args[1].clone()], ty.clone()),
                (true, false) => Expr::Call(def.clone(), vec![args[0].clone(), tid_arg], ty.clone()),
                _ => return Ok(None),
            };
            if eval(&call, &[], ctx)? != Value::Bool(true) {
                return Ok(Some(false));
            }
        }
        return Ok(Some(true));
    }
    let Access::Tid { quals, .. } = &s.access else { return Ok(None) };
    for q in quals {
        let consts: Vec<Value> = match q {
            Expr::Call(_, args, _) if args.len() == 2 && args[1].columns().is_empty() => {
                vec![eval(&args[1], &[], ctx)?]
            }
            Expr::ArrayOp { right, .. } if right.columns().is_empty() => match eval(right, &[], ctx)? {
                Value::Array(a) => a.items.clone(),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        if consts.contains(&want) {
            return Ok(Some(true));
        }
    }
    Ok(Some(false))
}

/// heap_lock_tuple finding the row moved to another partition by a concurrent UPDATE.
pub const MOVED_TO_PARTITION: &str =
    "tuple to be locked was already moved to another partition due to concurrent update";

/// Lock a row, then check whether it changed after our snapshot. `oper` is what the lock is
/// for, named by the CONTEXT of a failed wait for the holder's transaction.
pub fn lock_row(t: &Table, key: &[u8], mark: RowMark, wait: Wait, oper: Xltw, ctx: &ExecCtx) -> Result<Locked> {
    lock_row_mode(t, key, lock_mode(mark), wait, oper, ctx)
}

/// Lock row `key` of `t`, read as `read`, to change it, and give it as it is now (EvalPlanQual's part for one
/// table): its newest version if another transaction changed it meanwhile, when `still` holds for that. None: it is
/// gone, or no longer one to change.
pub fn lock_current(
    t: &Table,
    key: &[u8],
    read: Row,
    mark: RowMark,
    oper: Xltw,
    still: impl FnOnce(&Row) -> Result<bool>,
    ctx: &ExecCtx,
) -> Result<Option<Row>> {
    match lock_row(t, key, mark, Wait::Block, oper, ctx)? {
        Locked::Gone | Locked::Skipped => Ok(None),
        Locked::Later => Err(super::dml::triggered_change("updated")),
        Locked::Same => Ok(Some(read)),
        Locked::Newer(b) => {
            let now = decode_table_row(t, &b)?;
            Ok(still(&now)?.then_some(now))
        }
    }
}

/// Lock row `key`, which this statement has locked to update already, as an UPDATE of its key columns does (what
/// foreign key checks' FOR KEY SHARE conflicts with). Nobody else can have changed it since the first lock.
pub fn lock_row_key(t: &Table, key: &[u8], ctx: &ExecCtx) -> Result<()> {
    lock_row(t, key, RowMark::Update, Wait::Block, Xltw::Update, ctx).map(|_| ())
}

/// XLTW_Oper: what a wait for a row's locker or writer was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Xltw {
    /// heap_update.
    Update,
    /// heap_delete.
    Delete,
    /// heap_lock_tuple (SELECT ... FOR ..., ON CONFLICT DO UPDATE, foreign key checks).
    Lock,
    /// A unique index's check of a row being inserted (_bt_check_unique), in the index.
    InsertIndex,
}

/// XactLockTableWait's error context callback: the CONTEXT line of a failed wait (a
/// timeout, cancel or deadlock) for the transaction holding `key` of `rel` (a table, or
/// the index for `InsertIndex`), naming the version our snapshot sees by its TID. Read
/// only when the wait fails, without the transaction (it is borrowed while it waits).
pub fn xltw_context<'a>(oper: Xltw, rel: &'a str, key: &'a [u8], ctx: &ExecCtx) -> impl Fn() -> Option<String> + 'a {
    let db = ctx.sess.db.clone();
    let ts = ctx.txn.try_borrow().map_or(u64::MAX >> 1, |t| t.snapshot_ts());
    move || {
        let bytes = db.store.get(key, ts).ok().flatten();
        let (b, o) = match bytes.as_deref().and_then(stored_tid) {
            Some(t) => t,
            None => match ctid_of(key) {
                Value::Tid(b, o) => (b, o),
                _ => return None,
            },
        };
        let verb = match oper {
            Xltw::Update => "updating",
            Xltw::Delete => "deleting",
            Xltw::Lock => "locking",
            Xltw::InsertIndex => "inserting index",
        };
        Some(format!("while {verb} tuple ({b},{o}) in relation \"{rel}\""))
    }
}

/// `lock_row` in a row lock strength.
pub fn lock_row_mode(
    t: &Table,
    key: &[u8],
    mode: RowLockMode,
    wait: Wait,
    oper: Xltw,
    ctx: &ExecCtx,
) -> Result<Locked> {
    lock_row_with(t, key, mode, wait, oper, true, ctx)
}

/// `lock_row_mode`; `later`: a later command of this transaction may have written the row
/// (false for a statement that runs nothing that writes while it runs: not looked for).
pub fn lock_row_with(
    t: &Table,
    key: &[u8],
    mode: RowLockMode,
    wait: Wait,
    oper: Xltw,
    later: bool,
    ctx: &ExecCtx,
) -> Result<Locked> {
    ctx.txn.borrow_mut().output_cid();
    let xact_ctx = xltw_context(oper, &t.name, key, ctx);
    let got = ctx
        .txn
        .borrow_mut()
        .lock_row(t.oid, key, mode, wait_policy(wait), &|| t.name.clone(), &xact_ctx)?;
    if !got {
        return Ok(Locked::Skipped);
    }
    after_lock(t, key, mode, oper, later, ctx)
}

/// What `lock_row_with` returns for row `key` once its lock is taken. (Inline: in
/// `lock_row_with` as it was before a bulk DELETE's batches called it too.)
#[inline(always)]
pub fn after_lock(t: &Table, key: &[u8], mode: RowLockMode, oper: Xltw, later: bool, ctx: &ExecCtx) -> Result<Locked> {
    let txn = ctx.txn.borrow();
    // Changed by a later command of this transaction (TM_SelfModified): skipped.
    if later
        && let (Some(w), Some(cid)) = (txn.written_by(key), ctx.command_id())
        && w > cid
    {
        return Ok(Locked::Later);
    }
    if !txn.changed_since_snapshot(key)? {
        return Ok(Locked::Same);
    }
    let latest = txn.get_latest(key)?;
    // (A row a CLUSTER kept for our snapshot, gone or changed since: `RewriteView`.)
    let kept = txn.rewrite_gone(key);
    // FOR KEY SHARE doesn't conflict with an update that left the key alone: the row stays
    // the version our snapshot saw (heap_lock_tuple, HEAP_KEYS_UPDATED unset).
    if mode == RowLockMode::KeyShare
        && kept.is_none()
        && let Some((_, Some(new))) = &latest
        && let Some(old) = txn.get(key)?
    {
        let cat = txn.catalog();
        let keys = key_columns(t, &cat);
        let (old, new) = (decode_table_row(t, &old)?, decode_table_row(t, new)?);
        if keys.iter().all(|&i| old.get(i) == new.get(i)) {
            return Ok(Locked::Same);
        }
    }
    let moved = matches!(latest, Some((ts, None)) if txn.moved_at(key, ts));
    if txn.isolation.txn_snapshot() {
        // (A row lock says "update" either way: ExecLockRows; UPDATE and DELETE tell a
        // delete apart, ExecUpdate / ExecDelete.)
        let updated = oper == Xltw::Lock || moved || kept.unwrap_or(matches!(latest, Some((_, Some(_)))));
        return Err(Error::new(
            code::SERIALIZATION_FAILURE,
            if updated {
                "could not serialize access due to concurrent update"
            } else {
                "could not serialize access due to concurrent delete"
            },
        ));
    }
    if moved {
        return Err(Error::new(code::SERIALIZATION_FAILURE, MOVED_TO_PARTITION));
    }
    match latest {
        Some((_, Some(b))) => Ok(Locked::Newer(b)),
        Some((_, None)) | None => Ok(Locked::Gone),
    }
}

/// What the search structures (`search`) take for a scan of index `ix` (one not read by its
/// entries) with conditions `quals`: the index bound, its conditions and the snapshot. None:
/// every row is to be read (under predicate locking, or a condition's argument fails to
/// evaluate: reading the rows raises that as it did).
struct Searched {
    t: Arc<Table>,
    bix: crate::sql::plan::BoundIndex,
    conds: super::search::Conds,
    snap: u64,
}

fn searched(t: &Arc<Table>, ix: &Index, quals: &[crate::sql::plan::IndexQual], ctx: &ExecCtx) -> Result<Option<Searched>> {
    if predicate_locked(t, ctx) {
        return Ok(None);
    }
    let Some(bix) = crate::sql::binder::bound_indexes(t, ctx)?.into_iter().find(|b| b.index.oid == ix.oid) else {
        return Ok(None);
    };
    let Some(conds) = search_conds(quals, ctx) else { return Ok(None) };
    let snap = ctx.snapshot().map_or_else(|| ctx.txn.borrow().snapshot_ts(), |s| s.ts());
    Ok(Some(Searched { t: t.clone(), bix, conds, snap }))
}

impl Searched {
    /// The data keys the scan may return, from its search structure: more than it returns,
    /// never fewer. None: no structure (every row is to be read).
    fn keys(&self, ctx: &ExecCtx) -> Result<Option<super::search::Found>> {
        super::search::candidates(&self.t, &self.bix, &self.conds, Some(self.snap), ctx)
    }

    /// `keys`' decision before it searches (`search::prepare`): None exactly where `keys` is.
    fn prepare(&self, ctx: &ExecCtx) -> Result<Option<super::search::Prepared>> {
        super::search::prepare(&self.t, &self.bix, &self.conds, Some(self.snap), ctx)
    }
}

/// `Searched::keys` of a scan of `ix` with conditions `quals` (None: every row is to be read).
fn search_keys(
    t: &Arc<Table>,
    ix: &Index,
    quals: &[crate::sql::plan::IndexQual],
    ctx: &ExecCtx,
) -> Result<Option<super::search::Found>> {
    match searched(t, ix, quals, ctx)? {
        Some(s) => s.keys(ctx),
        None => Ok(None),
    }
}

/// `bitmap_keys`' rows of a point index's structure (`search::candidate_points`) when every
/// qual is on the point column: decided on the point each row was placed with, the rows it
/// has no point for read and checked. None: no such structure.
fn point_keys(s: &Searched, quals: &[crate::sql::plan::IndexQual], ctx: &ExecCtx) -> Result<Option<Vec<Vec<u8>>>> {
    // (Only a GiST or SP-GiST index with every qual on a point column has one.)
    if !matches!(s.bix.index.method.as_str(), "gist" | "spgist")
        || quals.iter().any(|q| !matches!(s.bix.keys.get(q.col).map(|k| k.ty()), Some(crate::types::DataType::Point)))
    {
        return Ok(None);
    }
    let Some((icol, col, cands)) = super::search::candidate_points(&s.t, &s.bix, &s.conds, Some(s.snap), ctx)? else {
        return Ok(None);
    };
    if quals.iter().any(|q| q.col != icol) {
        return Ok(None);
    }
    let t = &s.t;
    let mut row = vec![Value::Null; t.columns.len()];
    let (mut out, mut read) = (Vec::new(), Vec::new());
    'cand: for (k, p) in cands {
        let Some(p) = p else {
            read.push(k);
            continue;
        };
        row[col] = Value::Geo(Arc::new(crate::types::geo::Geo::Point(p)));
        for q in quals {
            if !eval_bool(&q.orig, &row, ctx)? {
                continue 'cand;
            }
        }
        out.push(k);
    }
    ctx.check()?;
    if !read.is_empty() {
        let need = super::need::of(quals.iter().map(|q| &q.orig));
        let rows = fetch_rows(&read, ctx)?;
        'row: for (k, r) in read.into_iter().zip(rows) {
            let Some(bytes) = r else { continue };
            let row = match &need {
                Some(n) => decode_table_row_need(t, &bytes, n)?,
                None => decode_table_row(t, &bytes)?,
            };
            for q in quals {
                if !eval_bool(&q.orig, &row, ctx)? {
                    continue 'row;
                }
            }
            out.push(k);
        }
        out.sort_unstable();
    }
    Ok(Some(out))
}

/// An index scan's conditions as the search structures take them. None: an argument fails to
/// evaluate (reading the rows raises it).
fn search_conds(quals: &[crate::sql::plan::IndexQual], ctx: &ExecCtx) -> Option<super::search::Conds> {
    let mut conds = super::search::Conds::new();
    for q in quals {
        conds.add(q.col, &q.expr, |a| eval(a, &[], ctx)).ok()?;
    }
    Some(conds)
}

/// The rows at `keys` (a search's) that `quals` hold for, in heap order (`heap_order`; in
/// key order where the heap isn't modelled, as a sequential scan reads it).
fn rows_checked(mut rows: Batches, t: &Arc<Table>, quals: &[crate::sql::plan::IndexQual], ctx: &ExecCtx) -> Result<Vec<(Vec<u8>, bytes::Bytes)>> {
    let need = super::need::of(quals.iter().map(|q| &q.orig));
    let mut out = Vec::new();
    while let Some(batch) = rows.read(ctx)? {
        for (k, bytes) in batch {
            ctx.check()?;
            let row = match &need {
                Some(n) => decode_table_row_need(t, &bytes, n)?,
                None => decode_table_row(t, &bytes)?,
            };
            let mut ok = true;
            for q in quals {
                if !eval_bool(&q.orig, &row, ctx)? {
                    ok = false;
                    break;
                }
            }
            if ok {
                out.push((k, bytes));
            }
        }
    }
    // (None: the heap isn't modelled, the rows stay in key order, which is the heap's then.)
    let _ = heap_order(t, &mut out, false, ctx);
    Ok(out)
}

/// Scans that read through a search structure as they began (`ScanNode::run_searched`), for tests.
pub static SEARCHED_SCANS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Searched scans that read every row as they began (`run_searched`), for tests.
pub static SEARCHED_EVERY_ROW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// GiST point_ops and KNN scans begun (`begin_index`), for tests.
pub static INDEX_RUNS_BEGUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// An index scan's beginning whose keys are made already (`Run::Index`): its SIRead lock
/// over `lock`'s entry ranges where it takes one, then its count.
fn begin_index(ix: u32, lock: Option<&[(Vec<u8>, Vec<u8>)]>, ctx: &ExecCtx) -> Result<()> {
    INDEX_RUNS_BEGUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(ranges) = lock {
        let me = ctx.txn.borrow().id;
        ctx.txn.borrow_mut().predicate_lock(ix, None);
        ssi_whole_index_read(me, ix, ranges, ctx)?;
    }
    if super::pgstat::scan_counts(ctx) {
        super::pgstat::count_index_scan(ctx, ix);
    }
    Ok(())
}

enum PointCond {
    /// << >> <<| |>> (and <^ >^) against a point: (strategy name, point).
    Pos(&'static str, crate::types::geo::Point),
    Same(crate::types::geo::Point),
    /// <@ box: a non-fuzzy overlap test.
    InBox(crate::types::geo::GBox),
    /// <@ polygon / circle: the bounding box overlapping (box_ov, fuzzy), then on a leaf
    /// the operator itself.
    Within(crate::types::geo::GBox, crate::sql::expr::Expr),
    Null(bool),
}

/// A point_ops scan's conditions and ordering operators (the points `p <-> point` measures
/// from; None for a null one).
struct PointQuery {
    conds: Vec<PointCond>,
    origins: Vec<Option<crate::types::geo::Point>>,
    /// A condition against a null: no rows.
    none: bool,
}

impl PointQuery {
    /// The points its conditions can hold for (`Ssi::read_area`): a box with every one of them in it.
    fn area(&self) -> crate::txn::ssi::Area {
        // (Twice the operators' EPSILON, so that rounding leaves none out.)
        const EPS: f64 = 2.0e-6;
        let mut a = crate::txn::ssi::Area::ALL;
        for c in &self.conds {
            // (min and max keep the other bound where one is a NaN.)
            let mut within = |low: (f64, f64), high: (f64, f64)| {
                a.low = (a.low.0.max(low.0), a.low.1.max(low.1));
                a.high = (a.high.0.min(high.0), a.high.1.min(high.1));
            };
            let (least, most) = ((f64::NEG_INFINITY, f64::NEG_INFINITY), (f64::INFINITY, f64::INFINITY));
            match c {
                PointCond::Pos("<<", p) => within(least, (p.x, f64::INFINITY)),
                PointCond::Pos(">>", p) => within((p.x, f64::NEG_INFINITY), most),
                PointCond::Pos("<<|" | "<^", p) => within(least, (f64::INFINITY, p.y)),
                PointCond::Pos(_, p) => within((f64::NEG_INFINITY, p.y), most),
                PointCond::Same(p) => within((p.x - EPS, p.y - EPS), (p.x + EPS, p.y + EPS)),
                PointCond::InBox(q) => within((q.low.x, q.low.y), (q.high.x, q.high.y)),
                PointCond::Within(q, _) => within((q.low.x - EPS, q.low.y - EPS), (q.high.x + EPS, q.high.y + EPS)),
                // (No point at all: a box that is none.)
                PointCond::Null(true) => {
                    within(most, least);
                    continue;
                }
                PointCond::Null(false) => {}
            }
            a.nulls = false;
        }
        a
    }

    /// Whether a `<@ polygon / circle` condition runs its operator on each leaf.
    fn evaluates(&self) -> bool {
        self.conds.iter().any(|c| matches!(c, PointCond::Within(..)))
    }

    /// The scan's consistent and distance functions (`Gist::search`'s `test`); `within`
    /// runs a `Within` condition's operator on a leaf's point.
    fn test(
        &self,
        key: Option<&crate::catalog::gistsim::Key>,
        leaf: bool,
        within: &mut dyn FnMut(&crate::sql::expr::Expr, crate::types::geo::Point) -> bool,
    ) -> Option<Vec<Option<f64>>> {
        use crate::types::geo::{GBox, Point};
        const EPS: f64 = 1.0e-6;
        let fp_lt = |a: f64, b: f64| a + EPS < b;
        let fp_le = |a: f64, b: f64| a <= b + EPS;
        let fp_gt = |a: f64, b: f64| a > b + EPS;
        let fp_ge = |a: f64, b: f64| a + EPS >= b;
        let fp_eq = |a: f64, b: f64| a == b || (a - b).abs() <= EPS;
        let box_ov = |k: &crate::catalog::gistsim::GBox, q: &GBox| {
            fp_le(k.lx, q.high.x) && fp_le(q.low.x, k.hx) && fp_le(k.ly, q.high.y) && fp_le(q.low.y, k.hy)
        };
        if self.none {
            return None;
        }
        let k = key.and_then(crate::catalog::gistsim::Gist::key_box);
        for c in &self.conds {
            let ok = match (c, &k) {
                // (gistindex_keytest: an inner entry has the box of what isn't NULL under it, and is
                // NULL only where everything is.)
                (PointCond::Null(true), _) => !leaf || k.is_none(),
                (PointCond::Null(false), _) => k.is_some(),
                (_, None) => false,
                (PointCond::Pos(op, p), Some(k)) => match *op {
                    "<<" => fp_lt(k.lx, p.x),
                    ">>" => fp_gt(k.hx, p.x),
                    "<<|" | "<^" => fp_lt(k.ly, p.y),
                    _ => fp_gt(k.hy, p.y),
                },
                (PointCond::Same(p), Some(k)) => {
                    if leaf {
                        fp_eq(k.lx, p.x) && fp_eq(k.ly, p.y)
                    } else {
                        fp_le(p.x, k.hx) && fp_ge(p.x, k.lx) && fp_le(p.y, k.hy) && fp_ge(p.y, k.ly)
                    }
                }
                (PointCond::InBox(q), Some(k)) => {
                    k.hx >= q.low.x && k.lx <= q.high.x && k.hy >= q.low.y && k.ly <= q.high.y
                }
                (PointCond::Within(bb, e), Some(k)) => box_ov(k, bb) && (!leaf || within(e, Point { x: k.lx, y: k.ly })),
            };
            if !ok {
                return None;
            }
        }
        Some(
            self.origins
                .iter()
                .map(|o| {
                    let (o, k) = ((*o)?, k?);
                    Some(if leaf { crate::types::geo::hypot(o.x - k.lx, o.y - k.ly) } else { gist_box_distance(&k, &o) })
                })
                .collect(),
        )
    }
}

/// A GiST point_ops index scan searched as its rows are asked for (`gistsim::Search`): a
/// KNN scan under a LIMIT reads the entries nearest its point, not the whole index.
struct GistKeys {
    model: super::sizing::GistView,
    search: crate::catalog::gistsim::Search,
    query: PointQuery,
    /// The index, and whether the scan takes SIRead locks on the pages it reads.
    index: u32,
    ssi: bool,
    /// An unordered scan that takes them: its index and conditions, for what it registers as it
    /// begins (`Ssi::read_area`).
    begin: Option<Box<(Index, Vec<crate::sql::plan::IndexQual>)>>,
    /// It has registered them.
    area: bool,
    /// An unordered scan: the table, its index's history version (None: no history), and
    /// the dead entries returned from the leaf page read last (kill_prior_tuple: marked
    /// LP_DEAD once the scan reads another page).
    kill: Option<(u32, usize)>,
    dead: Vec<u32>,
}

impl GistKeys {
    /// Up to `n` more rows' keys: one at a time when a condition runs its operator on the
    /// leaves (which may fail), so that only the pages PostgreSQL's scan would read before
    /// a LIMIT stops it are read. SSI: gistScanPage's SIRead lock on each page read, and the
    /// conflicts out to the transactions adding entries there.
    fn take(&mut self, n: usize, ctx: &ExecCtx) -> Result<Vec<Vec<u8>>> {
        use crate::sql::expr::Expr;
        use crate::types::geo::{Geo, Point};
        // (A NULL to compare with: gistgettuple reads no page, !qual_ok.)
        if self.query.none {
            return Ok(Vec::new());
        }
        if let Some(b) = self.begin.take() {
            let me = ctx.txn.borrow().id;
            ctx.sess.db.ssi.read_area(me, self.index, self.query.area());
            self.area = true;
            ssi_index_read(me, &b.0, &b.1, &[], ctx)?;
        }
        let n = if self.query.evaluates() { 1 } else { n };
        let mut out = Vec::new();
        let mut err: Option<Error> = None;
        let mut left: Vec<u32> = Vec::new();
        if let Some((g, _)) = self.model.model.as_ref() {
            let mut within = |e: &Expr, p: Point| {
                let pt = Expr::Const(Value::Geo(Arc::new(Geo::Point(p))), crate::types::DataType::Point);
                let Expr::Call(d, args, ty) = e else { return false };
                let call = Expr::Call(d.clone(), vec![pt, args[1].clone()], ty.clone());
                match eval_bool(&call, &[], ctx) {
                    Ok(b) => b,
                    Err(x) => {
                        err.get_or_insert(x);
                        false
                    }
                }
            };
            let q = &self.query;
            let mut pages = self.search.read.len();
            while out.len() < n {
                // (The scan's end marks the last page's too: gistgettuple asked once more.)
                let Some(r) = self.search.next(g, &mut |k, leaf| q.test(k, leaf, &mut within)) else {
                    left.append(&mut self.dead);
                    break;
                };
                if self.search.read.len() != pages {
                    pages = self.search.read.len();
                    left.append(&mut self.dead);
                }
                match self.model.key(r) {
                    Some(k) => out.push(k.to_vec()),
                    // (Another version's entry, or a dead tuple's: the heap fetch finds it
                    // dead.)
                    None if self.kill.is_some() => self.dead.push(r),
                    None => {}
                }
            }
        }
        if let Some((table, version)) = self.kill
            && !left.is_empty()
        {
            left.sort_unstable();
            self.kill = super::sizing::gist_kill(table, self.index, version, &left, ctx).map(|v| (table, v));
        }
        if self.ssi && !self.search.read.is_empty() {
            let pages = std::mem::take(&mut self.search.read);
            for p in &pages {
                ctx.txn.borrow_mut().predicate_lock_page(self.index, *p);
            }
            if !self.area {
                let me = ctx.txn.borrow().id;
                let size = self.model.model.as_ref().as_ref().map_or(0, |(g, _)| g.nblocks());
                ctx.sess.db.ssi.read_pages(me, self.index, &pages, size)?;
            }
        }
        match err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }
}

/// The data keys of the rows a scan reads, in its order: listed (a bitmap's, a searched
/// structure's), or a GiST scan's as it goes.
enum Keys {
    List(std::vec::IntoIter<Vec<u8>>),
    /// `List`'s, each a row the snapshot sees that the scan's conditions hold for (a bitmap
    /// of exact selections: `BitmapNotes::exact`).
    Visible(std::vec::IntoIter<Vec<u8>>),
    Gist(Box<GistKeys>),
    /// A KNN scan's rows, read already (`ScanNode::next_keyed` takes them as they are).
    Near(Box<super::nearest::NearestRows>),
    /// The keys of a scan that hasn't begun: found, counted and locked as it begins
    /// (`ScanNode::begin`), at its first read, as PostgreSQL's scan begins at its first fetch.
    Pending(Box<Run>),
}

/// What a keyed scan does as it begins (`Keys::Pending`).
enum Run {
    /// A bitmap heap scan's bitmap index scans (BitmapHeapNext).
    Bitmap(BitmapRun),
    /// A GiST or SP-GiST index scan's search (`ScanNode::run_searched`): the rows found, counted.
    /// (Boxed: its structure, conditions and prepared search are the largest of the three.)
    Searched(Box<SearchedRun>),
    /// An index scan whose keys are made already, read as it goes (a GiST point_ops scan's,
    /// a KNN scan's): counted as it begins (gistgettuple's first call, spgrescan after
    /// IndexNext's index_beginscan), and SIRead-locked then where `lock` says, over those
    /// entry ranges (a KNN scan: the index's relation, its pages not modelled).
    /// (`searches`: EXPLAIN ANALYZE's index searches, counted as it begins.)
    Index { ix: u32, keys: Keys, lock: Option<Vec<(Vec<u8>, Vec<u8>)>>, searches: usize },
}

/// A GiST or SP-GiST index scan's search at its first read (`Run::Searched`).
struct SearchedRun {
    /// The scan's own plan node (shared, as `BitmapRun`'s).
    src: super::planref::PlanRef<ScanPlan>,
    /// Its structure and conditions, and the search they decided as it opened
    /// (`search::prepare`), taken as it begins.
    searched: Searched,
    prep: Option<super::search::Prepared>,
    /// EXPLAIN ANALYZE's index searches, counted as it begins.
    searches: usize,
}

impl Keys {
    /// How many are left (a GiST scan's: not known, 0). (Read after the scan began.)
    fn len(&self) -> usize {
        match self {
            Keys::List(l) | Keys::Visible(l) => l.len(),
            Keys::Gist(_) | Keys::Near(_) => 0,
            Keys::Pending(_) => {
                debug_assert!(false, "a keyed scan's keys counted before it began");
                0
            }
        }
    }

    /// Up to `n` more (a KNN scan's rows aren't taken as keys: `ScanNode::next_keyed`), of a
    /// scan that has begun.
    fn take(&mut self, n: usize, _: Begun, ctx: &ExecCtx) -> Result<Vec<Vec<u8>>> {
        match self {
            Keys::List(l) | Keys::Visible(l) => Ok(l.by_ref().take(n).collect()),
            Keys::Gist(g) => g.take(n, ctx),
            Keys::Near(_) => Ok(Vec::new()),
            Keys::Pending(_) => unreachable!("a begun scan's keys are found"),
        }
    }

    /// The listed keys (a bitmap's, a searched structure's) of a scan that has begun.
    fn into_list(self, _: Begun) -> Option<std::vec::IntoIter<Vec<u8>>> {
        match self {
            Keys::List(l) | Keys::Visible(l) => Some(l),
            Keys::Gist(_) | Keys::Near(_) => None,
            Keys::Pending(_) => unreachable!("a begun scan's keys are found"),
        }
    }
}

/// A bitmap heap scan's work at its first read (BitmapTableScanSetup): its bitmap index scans
/// (counted, their SSI locks, the index read), the keys in heap order, the rows they read
/// kept, and the conditions they checked taken out of the heap side's filter.
struct BitmapRun {
    /// The scan's own plan node (shared): its bitmap's quals at their addresses, which key
    /// EXPLAIN ANALYZE's counts per bitmap node.
    src: super::planref::PlanRef<ScanPlan>,
    /// The columns the nodes above read (`open_scan`'s `need`).
    above: Option<Vec<bool>>,
}

/// The conditions and ordering operators of a scan of `ix`, a GiST index of points alone. None: not
/// such an index, or a condition that isn't point_ops'.
fn point_query(ix: &Index, quals: &[crate::sql::plan::IndexQual], order: &[crate::sql::plan::SortKey], ctx: &ExecCtx) -> Result<Option<PointQuery>> {
    use crate::sql::expr::Expr;
    use crate::types::DataType;
    use crate::types::geo::{GBox, Geo, Point};
    if ix.columns.len() != 1 || !ix.include.is_empty() {
        return Ok(None);
    }
    let geo = |v: &Value| match v {
        Value::Geo(g) => Some((**g).clone()),
        _ => None,
    };
    let mut conds = Vec::new();
    let mut none = false;
    for q in quals {
        match &q.expr {
            // (Another type's key isn't a point's box: it would read as NULL in every row.)
            Expr::IsNull(x, _) if !matches!(x.ty(), DataType::Point) => return Ok(None),
            Expr::IsNull(_, not) => conds.push(PointCond::Null(!*not)),
            Expr::Call(def, args, ty) if args.len() == 2 => {
                if !matches!(args[0].ty(), DataType::Point) {
                    return Ok(None);
                }
                let v = eval(&args[1], &[], ctx)?;
                if v.is_null() {
                    none = true;
                    continue;
                }
                let Some(g) = geo(&v) else { return Ok(None) };
                conds.push(match (def.name, g) {
                    ("<<" | ">>" | "<<|" | "|>>" | "<^" | ">^", Geo::Point(p)) => {
                        PointCond::Pos(def.name, p)
                    }
                    ("~=", Geo::Point(p)) => PointCond::Same(p),
                    ("<@", Geo::Box(bx)) => PointCond::InBox(bx),
                    ("<@", Geo::Polygon(poly)) => PointCond::Within(
                        poly.boundbox,
                        Expr::Call(def.clone(), vec![args[0].clone(), Expr::Const(v.clone(), args[1].ty())], ty.clone()),
                    ),
                    ("<@", Geo::Circle(c)) => PointCond::Within(
                        GBox {
                            high: Point { x: c.center.x + c.radius, y: c.center.y + c.radius },
                            low: Point { x: c.center.x - c.radius, y: c.center.y - c.radius },
                        },
                        Expr::Call(def.clone(), vec![args[0].clone(), Expr::Const(v.clone(), args[1].ty())], ty.clone()),
                    ),
                    _ => return Ok(None),
                });
            }
            _ => return Ok(None),
        }
    }
    // The ordering operators: point <-> point.
    let mut origins = Vec::new();
    for k in order {
        match &k.expr {
            Expr::Call(def, args, _) if def.name == "<->" && args.len() == 2 => {
                match geo(&eval(&args[1], &[], ctx)?) {
                    Some(Geo::Point(p)) => origins.push(Some(p)),
                    None => origins.push(None),
                    _ => return Ok(None),
                }
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(PointQuery { conds, origins, none }))
}

/// The rows of a GiST index scan over a point_ops index (in its order), and the scan's
/// filter without the conditions the index checked exactly. None: not modelled.
fn gist_point_scan(
    s: &ScanPlan,
    ix: &Index,
    quals: &[crate::sql::plan::IndexQual],
    b: &IndexBounds,
    ctx: &ExecCtx,
) -> Result<Option<(Keys, Option<crate::sql::expr::Expr>)>> {
    use crate::sql::expr::Expr;
    let Some(query) = point_query(ix, quals, &b.order, ctx)? else { return Ok(None) };
    // The filter without the conditions the index applied (exactly, for point_ops).
    let filter = s.filter.as_ref().and_then(|f| {
        let mut parts = Vec::new();
        crate::sql::binder::optimize::conjuncts(f.clone(), &mut parts);
        let rest: Vec<Expr> = parts
            .into_iter()
            .filter(|p| !quals.iter().any(|q| q.orig.same_as(p)))
            .collect();
        match rest.len() {
            0 => None,
            1 => rest.into_iter().next(),
            _ => Some(Expr::And(rest)),
        }
    });
    // Searched as the rows are asked for: a KNN scan under a LIMIT, or a LIMITed `<@
    // polygon / circle` (its operator runs on the leaves of the pages read), reads the pages
    // PostgreSQL's scan reads, and SSI locks those.
    let Some(model) = super::sizing::gist_model_of(&s.table, ix.oid, ctx)? else {
        return Ok(None);
    };
    let search = crate::catalog::gistsim::Search::new(query.origins.len());
    let ssi = predicate_locked(&s.table, ctx);
    let kill = if query.origins.is_empty() { super::sizing::gist_log_version(s.table.oid, ix.oid, ctx).map(|v| (s.table.oid, v)) } else { None };
    // (A KNN scan reads as far as it is asked to: known by its pages alone.)
    let begin = (ssi && query.origins.is_empty() && !reads_entries(ix)).then(|| Box::new((ix.clone(), quals.to_vec())));
    let keys = GistKeys { model, search, query, index: ix.oid, ssi, begin, area: false, kill, dead: Vec::new() };
    Ok(Some((Keys::Gist(Box::new(keys)), filter)))
}

/// A scan of `s`'s index `ix` reading the rows `keys` name, in their order, as `plan`.
#[inline(never)]
fn keyed_scan(s: &ScanPlan, plan: ScanPlan, ix: &Index, keys: Keys, lock: Option<Vec<(Vec<u8>, Vec<u8>)>>, searches: usize, ctx: &ExecCtx) -> BoxNode {
    let stat = if super::pgstat::scan_counts(ctx) { StatTarget::Index(ix.oid) } else { StatTarget::Off };
    // (Counted, and locked where `lock` says, as it begins: `Run::Index`.)
    let keys = Keys::Pending(Box::new(Run::Index { ix: ix.oid, keys, lock, searches }));
    Box::new(ScanNode {
        stat,
        sample: None,
        only: None,
        key: s as *const ScanPlan as usize,
        need: None,
        above: None,
        plan: super::planref::PlanRef::Own(Box::new(plan)),
        phase: Phase::Begun(Vec::new()),
        cur_range: 0,
        iter: None,
        rb: Default::default(),
        rb_max: RB_MIN as u32,
        held: false,
        one: None,
        run_blocks: Vec::new(),
        hstream: None,
        hstream_tried: false,
        any_order: false,
        skip: None,
        rev: false,
        kills: None,
        secondary: false,
        emitted: 0,
        keys: Some(keys),
        ios: false,
        ios_entries: None,
        tid_order: false,
        sorted: None,
        streamed: false,
        par: None,
        par_tried: false,
            range_rest: None,
            part_writes: PART_WRITES,
        bound: None,
        in_order: None,
        prefilter: None,
        toast: None,
        filter_cols: None,
        lazy: None,
        kfilter: None,
        implied: false,
        rest: None,
        point: false,
        proj: None,
        erb: Default::default(),
        spare: None,
        probe: Probe::Not,
        plan_decided: None,
        fscan: None,
        fetch_calls: 0,
        dscan: None,
        fmask: None,
        plain: None,
        next_mode: NEXT_UNDECIDED,
        ios_slots: None,
        ios_est: None,
        #[cfg(debug_assertions)]
        kept_cols: None,
        erow: Vec::new(),
        epos: 0,
        owned: false,
        run: Default::default(),
        pending: None,
        distinct: false,
        blocks: Default::default(),
        prune_next: 0,
        est_prune: None,
        nblocks: None,
        fetcher: None,
        fetched: Default::default(),
        batch: FETCH_BATCH_MIN as u32,
        ios_cols: None,
        am: None,
        keyset: None,
        ios_vis: None,
    })
}

/// A KNN scan of a GiST index the search structures place (box, circle, polygon,
/// btree_gist, pg_trgm): its rows nearest-first (`exec/nearest.rs`), read as they are asked
/// for. SSI: the index's relation lock, as the scan reading every row took, and the rows it
/// fetches (PostgreSQL locks the pages it reads; these trees are built by inserts, their
/// pages not modelled). (Not inlined: `open_scan`'s frame is on deep plans' stacks.)
#[inline(never)]
fn knn_scan(s: &ScanPlan, ranges: &[(Vec<u8>, Vec<u8>)], searches: usize, ctx: &ExecCtx) -> Result<Option<BoxNode>> {
    let (Access::Index { quals, only, .. }, Some((ix, b))) = (&s.access, &s.index) else { return Ok(None) };
    if s.current_of.is_some() || s.reverse || (*only && ctx.instrumented()) || b.order.is_empty() {
        return Ok(None);
    }
    let Some(near) = nearest_scan(s, ix, quals, b, ctx)? else { return Ok(None) };
    // (The index's relation locked as it begins, at its first read: `Run::Index`.)
    let lock = predicate_locked(&s.table, ctx).then(|| ranges.to_vec());
    let mut parts = Vec::new();
    if let Some(f) = &s.filter {
        crate::sql::binder::optimize::conjuncts(f.clone(), &mut parts);
    }
    for q in quals {
        if !parts.iter().any(|p| p.same_as(&q.orig)) {
            parts.push(q.orig.clone());
        }
    }
    let mut plan = s.clone();
    plan.access = Access::Seq;
    plan.index = None;
    plan.filter = match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(crate::sql::expr::Expr::And(parts)),
    };
    Ok(Some(keyed_scan(s, plan, ix, Keys::Near(Box::new(near)), lock, searches, ctx)))
}

/// A KNN scan's rows nearest-first (`nearest`; None: not one the search structures place,
/// read every row and sort them).
fn nearest_scan(
    s: &ScanPlan,
    ix: &Index,
    quals: &[crate::sql::plan::IndexQual],
    b: &IndexBounds,
    ctx: &ExecCtx,
) -> Result<Option<super::nearest::NearestRows>> {
    use crate::sql::expr::Expr;
    use crate::types::DataType;
    let [k] = &b.order[..] else { return Ok(None) };
    let Expr::Call(def, args, _) = &k.expr else { return Ok(None) };
    if ix.method != "gist"
        || k.desc
        || k.nulls_first
        || k.using.is_some()
        || args.len() != 2
        || !matches!(k.expr.ty(), DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Float4 | DataType::Float8 | DataType::Interval(_))
        // (A lossy distance in an index-only scan fails: `Reordered`.)
        || (matches!(s.access, Access::Index { only: true, .. }) && matches!(args[0].ty(), DataType::Circle | DataType::Polygon))
    {
        return Ok(None);
    }
    let t = s.table.clone();
    let Some(bix) = crate::sql::binder::bound_indexes(&t, ctx)?.into_iter().find(|b| b.index.oid == ix.oid) else {
        return Ok(None);
    };
    let Some(col) = bix.keys.iter().position(|e| e.same_as(&args[0])) else { return Ok(None) };
    let Ok(arg) = eval(&args[1], &[], ctx) else { return Ok(None) };
    let Some(conds) = search_conds(quals, ctx) else { return Ok(None) };
    let snap = ctx.snapshot().map_or_else(|| ctx.txn.borrow().snapshot_ts(), |s| s.ts());
    let Some(near) = super::search::nearest(&t, &bix, col, def.name, &arg, &conds, Some(snap), ctx)? else {
        return Ok(None);
    };
    Ok(Some(super::nearest::NearestRows::new(near, t, k.expr.clone())))
}

/// computeDistance for an inner GiST point_ops key: the distance from `p` to the box.
fn gist_box_distance(b: &crate::catalog::gistsim::GBox, p: &crate::types::geo::Point) -> f64 {
    use crate::types::geo::hypot;
    if p.x <= b.hx && p.x >= b.lx && p.y <= b.hy && p.y >= b.ly {
        0.0
    } else if p.x <= b.hx && p.x >= b.lx {
        if p.y > b.hy { p.y - b.hy } else { b.ly - p.y }
    } else if p.y <= b.hy && p.y >= b.ly {
        if p.x > b.hx { p.x - b.hx } else { b.lx - p.x }
    } else {
        let mut r = hypot(p.x - b.lx, p.y - b.ly);
        r = r.min(hypot(p.x - b.hx, p.y - b.hy));
        r = r.min(hypot(p.x - b.lx, p.y - b.hy));
        r.min(hypot(p.x - b.hx, p.y - b.ly))
    }
}
