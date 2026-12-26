//! A stored row read where it lies (`storage::row::encode_row`'s bytes: a count, then each
//! value's tag and payload), for a Sort that holds its scan's rows as their bytes: one walk
//! of the row (`measure`) finds each column's value and works out the tuple's length
//! PostgreSQL's sort counts (`workmem::minimal_tuple_len_of`'s number, no value made of the
//! common fixed-width kinds, of texts or of numerics), and the sort's key is packed from
//! the columns found (`fastsort::Packer::key_stored`).

use crate::storage::row::tag;
use crate::types::DataType;

/// One column of a stored row: its tag, and its payload's place and length. Of a value of
/// a kind other than those `measure` names: the whole value, from its tag, for its payload.
#[derive(Clone, Copy, Debug)]
pub(super) struct Col {
    pub tag: u8,
    pub at: u32,
    pub len: u32,
}

fn align(off: i64, a: i64) -> i64 {
    (off + a - 1) & !(a - 1)
}

/// The stored row `data` (its header gone) of columns of `types`, in one walk: its columns
/// into `cols`, and `workmem::minimal_tuple_len_of` of its values with the columns `mask`
/// leaves out NULL. An integer, a float, a boolean, a date, a time, a timestamp, an oid and
/// a text's or varchar's string (`text[i]`) are counted from their tags and lengths; a
/// numeric from its stored parts where those say its digits; a value of any other kind (a
/// bpchar's string with its padding, a bytea) is made, alone, and counted as the values'
/// function counts it. None: the row isn't of `types`' columns (one written before a
/// column was added), a value doesn't end within it or doesn't decode, or bytes are left
/// after its last value.
/// (One walk: the columns found in a first and counted in a second cost a row of twelve
/// columns 930 instructions, two jumps by its tag a column. Always inline: as a function
/// of its own, with the sort's two callers, it cost a row of three columns 40 more.)
#[inline(always)]
pub(super) fn measure(data: &[u8], types: &[DataType], text: &[bool], mask: Option<&[bool]>, ctx: &super::ExecCtx, cols: &mut Vec<Col>) -> Option<i64> {
    cols.clear();
    let mut pos = 0;
    // (The count: one byte for a row of under 128 columns.)
    let n = match data.first() {
        Some(&b) if b < 0x80 => {
            pos = 1;
            b as usize
        }
        _ => crate::storage::sst::get_varint(data, &mut pos).ok()? as usize,
    };
    if n != types.len() {
        return None;
    }
    let (mut has_null, mut off) = (false, 0i64);
    for (i, ty) in types.iter().enumerate() {
        let t = *data.get(pos)?;
        // (Its payload's place and length; its datum's alignment and bytes: -1 a NULL, 0 a
        // value not counted from its tag.)
        let (at, len, al, w): (usize, usize, i64, i64) = match t {
            tag::NULL => (pos + 1, 0, 1, -1),
            tag::FALSE | tag::TRUE => (pos + 1, 0, 1, 1),
            tag::INT2 => (pos + 1, 2, 2, 2),
            tag::INT4 | tag::FLOAT4 | tag::DATE | tag::OID => (pos + 1, 4, 4, 4),
            tag::INT8 | tag::FLOAT8 | tag::TIME | tag::TIMESTAMP | tag::TIMESTAMPTZ => (pos + 1, 8, 8, 8),
            tag::TEXT if text.get(i).copied().unwrap_or(false) => {
                let mut p = pos + 1;
                let l = crate::storage::sst::get_varint(data, &mut p).ok()? as usize;
                // (A short varlena's one-byte header; else four, aligned.)
                if l < 127 { (p, l, 1, l as i64 + 1) } else { (p, l, 4, l as i64 + 4) }
            }
            // (Any other kind: the whole value, from its tag.)
            _ => {
                let mut p = pos;
                crate::storage::row::skip_value(data, &mut p).ok()?;
                (pos, p - pos, 1, 0)
            }
        };
        if at + len > data.len() {
            return None;
        }
        if w < 0 || !mask.is_none_or(|m| m.get(i).copied().unwrap_or(true)) {
            has_null = true;
        } else if w > 0 {
            off = align(off, al) + w;
        } else {
            off = other_len(data, pos, t, ty, off, ctx)?;
        }
        cols.push(Col { tag: t, at: at as u32, len: len as u32 });
        pos = at + len;
    }
    if pos != data.len() {
        return None;
    }
    // (SizeofMinimalTupleHeader 15, the bitmap, MAXALIGNed at MINIMAL_TUPLE_OFFSET 8.)
    let bitmap = if has_null { n.div_ceil(8) as i64 } else { 0 };
    Some(super::workmem::maxalign(15 + bitmap + 8) - 8 + off)
}

/// The data bytes of a tuple through the value of tag `t` at `start`, `off` before it: a
/// value of a kind not counted from its tag. A numeric of a numeric column by its stored
/// parts (`numeric_len`); any other made and counted by the values' function.
#[inline(never)]
fn other_len(data: &[u8], start: usize, t: u8, ty: &DataType, off: i64, ctx: &super::ExecCtx) -> Option<i64> {
    if matches!(ty, DataType::Numeric(_))
        && let Some(n) = numeric_len(data, start, t, off as usize, ty)
    {
        return Some(off + n as i64);
    }
    let mut pos = start;
    let v = crate::storage::row::decode_value(data, &mut pos).ok()?;
    Some(super::workmem::data_len_from(off, std::iter::once((&v, ty)), ctx))
}

/// The datum's bytes, at offset `off` of a tuple, of the numeric stored at `start` with tag
/// `t`: a short numeric's 2-byte header and 2 bytes a base-10000 digit, the digits from its
/// stored scale and integer (`relsize::scaled_numeric_digits`), no `Numeric` made; NaN and
/// the infinities have none. None (the value is made and counted): one whose digits are
/// counted from its text. (As `storage::row`'s own `numeric_len` sizes a stored row's for
/// the heap model; a numeric made for its length alone was 400 instructions a row.)
fn numeric_len(data: &[u8], start: usize, t: u8, off: usize, ty: &DataType) -> Option<usize> {
    let digits = match t {
        tag::NUMERIC => {
            let mut pos = start + 1;
            let scale = crate::storage::sst::get_varint(data, &mut pos).ok()?;
            let len = crate::storage::sst::get_varint(data, &mut pos).ok()? as usize;
            let v = data.get(pos..pos.checked_add(len)?)?;
            if v.is_empty() || v.len() > 16 || scale > u32::MAX as u64 {
                return None;
            }
            // (Its bytes sign-extended, as `decode_value` makes its integer.)
            let mut w = [if v[v.len() - 1] & 0x80 != 0 { 0xFF } else { 0 }; 16];
            w[..v.len()].copy_from_slice(v);
            crate::catalog::relsize::scaled_numeric_digits(i128::from_le_bytes(w).unsigned_abs(), scale as u32)?
        }
        tag::NUM_NAN | tag::NUM_PINF | tag::NUM_NINF => 0,
        _ => return None,
    };
    Some(crate::catalog::relsize::datum_len_at(off, ty, Some(2 + 2 * digits)))
}

/// A column of `pick`'s that is a NULL, not one of the row's.
pub(super) const PICK_NULL: u32 = u32::MAX;

/// The stored row `data`'s columns `sel` (each a column's place, or `PICK_NULL`), in that
/// order, appended to `out` as a stored row of those: each value's bytes as they lie, no
/// value made (a projection that moves columns, over a scan that hands its rows on as they
/// are stored). `last`: the highest column among `sel`; the row is walked that far, each
/// value's place into `starts`. None, nothing appended: a row of fewer columns than that
/// (written before one was added), or a value that doesn't end within it.
#[inline]
pub(super) fn pick(data: &[u8], sel: &[u32], last: usize, starts: &mut Vec<u32>, out: &mut Vec<u8>) -> Option<()> {
    starts.clear();
    let mut pos = 0;
    let n = match data.first() {
        Some(&b) if b < 0x80 => {
            pos = 1;
            b as usize
        }
        _ => crate::storage::sst::get_varint(data, &mut pos).ok()? as usize,
    };
    if n <= last {
        return None;
    }
    for _ in 0..=last {
        starts.push(pos as u32);
        crate::storage::row::skip_value_fast(data, &mut pos).ok()?;
    }
    if pos > data.len() {
        return None;
    }
    starts.push(pos as u32);
    crate::storage::sst::put_varint(out, sel.len() as u64);
    for &c in sel {
        match c {
            PICK_NULL => out.push(tag::NULL),
            c => out.extend_from_slice(&data[starts[c as usize] as usize..starts[c as usize + 1] as usize]),
        }
    }
    Some(())
}

/// Which of `types` are strings `measure` counts by their bytes.
pub(super) fn text_cols(types: &[DataType]) -> Vec<bool> {
    use DataType as T;
    types.iter().map(|t| matches!(t, T::Text | T::Varchar(_))).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::exec::ExecCtx;
    use crate::session::state::{SessionState, SingleCluster};
    use crate::sql::expr::Expr;
    use crate::sql::plan::SortKey;
    use crate::storage::{Store, StoreOptions};
    use crate::txn::{Database, Isolation};
    use crate::types::{DataType as T, Value};
    use std::cell::RefCell;
    use std::sync::Arc;

    pub(in crate::exec) fn with_ctx(f: impl FnOnce(&ExecCtx)) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions {
            sync: false,
            memtable_bytes: 2 << 20,
            cache: crate::storage::cache::BlockCache::new(4 << 20),
            ..StoreOptions::default()
        })
        .unwrap();
        let db = Database::open("storedrow", 16384, store, "postgres").unwrap();
        let cluster = Arc::new(SingleCluster { name: "storedrow".into(), started: 0, locale: Default::default(), conf: Default::default() });
        let sess = SessionState::new(db.clone(), cluster, "postgres", 4242);
        let txn = RefCell::new(db.begin(Isolation::ReadCommitted, false, Arc::default()));
        f(&ExecCtx::new(&txn, &sess, &[], 0, 0));
    }

    /// Values of every kind the walk takes, by a number: several of each type, NULLs among
    /// them, strings on both sides of a one-byte header's 126 bytes.
    fn value(ty: &T, i: u64) -> Value {
        if i % 7 == 3 {
            return Value::Null;
        }
        let x = (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7) as i64;
        match ty {
            T::Bool => Value::Bool(i.is_multiple_of(2)),
            T::Int2 => Value::Int2(x as i16),
            T::Int4 => Value::Int4(x as i32),
            T::Int8 => Value::Int8(if i.is_multiple_of(5) { i64::MIN + i as i64 } else { x - (1 << 55) }),
            T::Oid => Value::Oid(x as u32),
            T::Float4 => Value::Float4(if i.is_multiple_of(11) { f32::NAN } else { x as f32 / -3.5 }),
            T::Float8 => Value::Float8(match i % 13 {
                0 => f64::NAN,
                1 => -0.0,
                2 => f64::NEG_INFINITY,
                _ => x as f64 / 7.0,
            }),
            T::Date => Value::Date(x as i32 % 100_000),
            T::Time(_) => Value::Time(x.rem_euclid(86_400_000_000)),
            T::Timestamp(_) => Value::Timestamp(x),
            T::Timestamptz(_) => Value::Timestamptz(-x),
            T::Numeric(_) => Value::numeric(match i % 5 {
                0 => "NaN".parse().unwrap(),
                1 => "-12345678901234567890.123456789".parse().unwrap(),
                2 => crate::types::numeric::Numeric::from_i64(0),
                _ => format!("{}.{:04}", x % 1_000_000, i % 10_000).parse().unwrap(),
            }),
            T::Bytea => Value::Bytea(Arc::from(vec![i as u8; [0usize, 3, 126, 127, 300][(i % 5) as usize]])),
            // (A bpchar's string as stored: padded to its width or over it.)
            T::Bpchar(_) => Value::Text(Arc::from(["ab    ", "abcdef", "é     ", "", "abcdefghij"][(i % 5) as usize])),
            _ => {
                // (Of 126, 127 and 128 bytes: the last string of a one-byte header and the
                // first two of four.)
                let n = [0usize, 1, 126, 127, 128, 500][(i % 6) as usize];
                let s = if i.is_multiple_of(4) && n >= 2 { format!("é{}", "x".repeat(n - 2)) } else { "x".repeat(n) };
                Value::Text(Arc::from(s.as_str()))
            }
        }
    }

    fn types() -> Vec<T> {
        vec![
            T::Int2, T::Text, T::Int8, T::Bool, T::Int4, T::Float8, T::Varchar(-1), T::Date, T::Oid, T::Float4,
            T::Timestamp(-1), T::Bool, T::Timestamptz(-1), T::Time(-1), T::Text, T::Int2, T::Int8, T::NUMERIC, T::Bpchar(10),
            T::Bytea, T::Numeric(-1),
        ]
    }

    /// `tuple_len` of a stored row is `workmem::minimal_tuple_len_of` of its values: the
    /// kinds counted from their tags and the others (numerics, bpchars, byteas: made alone
    /// and counted as values), in rows of 1 to 21 columns (the bitmap's second and third
    /// bytes, every alignment after every width), NULLs, columns masked out.
    #[test]
    fn a_stored_rows_length_is_its_values() {
        with_ctx(|ctx| {
            let all = types();
            let mut cols = Vec::new();
            let mut n = 0u64;
            for width in 1..=all.len() {
                for rot in 0..all.len() {
                    let ts: Vec<T> = (0..width).map(|i| all[(i + rot) % all.len()].clone()).collect();
                    let text = text_cols(&ts);
                    for rep in 0..6u64 {
                        let row: Vec<Value> = ts.iter().enumerate().map(|(i, t)| value(t, rot as u64 * 31 + rep * 17 + i as u64 * 5 + width as u64)).collect();
                        let data = crate::storage::row::encode_row(&row);
                        let masks: [Option<Vec<bool>>; 3] = [None, Some((0..width).map(|i| i % 3 != 1).collect()), Some(vec![true; width / 2])];
                        for m in &masks {
                            assert_eq!(
                                measure(&data, &ts, &text, m.as_deref(), ctx, &mut cols),
                                Some(super::super::workmem::minimal_tuple_len_of(&row, &ts, m.as_deref(), ctx)),
                                "{row:?} of {ts:?}, mask {m:?}"
                            );
                            n += 1;
                        }
                    }
                }
            }
            assert!(n > 5000);
        });
    }

    /// The walk refuses a row of another width and bytes cut short or left over; a value of
    /// any kind is found by its extent.
    #[test]
    fn the_walk_refuses_other_rows() {
        with_ctx(|ctx| {
            let mut cols = Vec::new();
            let ts = [T::Int4, T::Text, T::Int8];
            let text = text_cols(&ts);
            let row = vec![Value::Int4(7), Value::Text(Arc::from("abc")), Value::Null];
            let data = crate::storage::row::encode_row(&row);
            assert!(measure(&data, &ts, &text, None, ctx, &mut cols).is_some());
            assert_eq!(cols.len(), 3);
            assert_eq!(&data[cols[1].at as usize..(cols[1].at + cols[1].len) as usize], b"abc");
            assert!(measure(&data, &ts[..2], &text, None, ctx, &mut cols).is_none(), "a row of more columns");
            let four = [T::Int4, T::Text, T::Int8, T::Int4];
            assert!(measure(&data, &four, &text_cols(&four), None, ctx, &mut cols).is_none(), "a row written before a column was added");
            assert!(measure(&data[..data.len() - 2], &ts, &text, None, ctx, &mut cols).is_none(), "cut short");
            let mut long = data.clone();
            long.push(0);
            assert!(measure(&long, &ts, &text, None, ctx, &mut cols).is_none(), "bytes after the last value");
            // (A count other than the columns', the bytes those columns' exactly: only the
            // count says it isn't a row of them.)
            let two = crate::storage::row::encode_row(&[Value::Int4(7), Value::Text(Arc::from("abc"))]);
            let mut miscounted = two.clone();
            miscounted[0] = 3;
            assert!(measure(&two, &ts[..2], &text, None, ctx, &mut cols).is_some());
            assert!(measure(&miscounted, &ts[..2], &text, None, ctx, &mut cols).is_none(), "a count of three over two columns' bytes");
            for (other, ty) in [(Value::Bytea(Arc::from(&b"xyz"[..])), T::Bytea), (Value::numeric(crate::types::numeric::Numeric::from_i64(5)), T::NUMERIC)] {
                let ts = [T::Int4, ty, T::Int2];
                let data = crate::storage::row::encode_row(&[Value::Int4(1), other.clone(), Value::Int2(3)]);
                assert!(measure(&data, &ts, &text_cols(&ts), None, ctx, &mut cols).is_some(), "{other:?}");
                assert_eq!((cols[1].at, cols[1].at + cols[1].len), (6, data.len() as u32 - 3), "{other:?}: the whole value");
                assert_eq!(cols[2].at as usize, data.len() - 2, "{other:?}: the value after it found");
            }
        });
    }

    /// A sort fed rows as they are stored (`ExtSort::put_stored`, `put_made` for a row it
    /// doesn't take) gives what the sort fed the same rows as values gives: the rows in the
    /// same order, the same method and the same kB (memory in memory, the tapes' blocks on
    /// disk), with every row read in place, with rows that aren't (a numeric among the
    /// columns), and when a row's key doesn't pack and the rest are made values (`unstore`).
    #[test]
    fn a_sort_of_stored_rows_is_the_sort_of_their_values() {
        with_ctx(|ctx| {
            let ts = vec![T::Int4, T::Int8, T::Text, T::Float8, T::NUMERIC];
            let key = |c: usize, desc: bool| SortKey { expr: Expr::Col(c, ts[c].clone()), desc, nulls_first: desc, using: None };
            let keys = vec![key(1, false), key(0, true)];
            // (20,000 rows stay in memory under the default work_mem; 150,000 go to runs.)
            for (n, odd, wide) in [(20_000u64, false, false), (150_000, false, false), (150_000, true, false), (20_000, false, true), (150_000, false, true)] {
                let rows: Vec<Vec<Value>> = (0..n)
                    .map(|i| {
                        vec![
                            // (An int8 in the int4 key column: its key doesn't pack.)
                            if wide && i == n / 2 { Value::Int8(7) } else { value(&T::Int4, i) },
                            Value::Int8((i.wrapping_mul(7919) % 5000) as i64 - 2500),
                            if i % 31 == 0 { Value::Null } else { Value::Text(Arc::from(format!("t{}", i % 97).as_str())) },
                            value(&T::Float8, i * 3),
                            if odd && i % 9 == 0 { Value::numeric(crate::types::numeric::Numeric::from_i64(i as i64)) } else { Value::Null },
                        ]
                    })
                    .collect();
                let mut a = super::super::extsort::ExtSort::new(&keys, ts.clone(), None, None, false, ctx);
                for r in &rows {
                    a.put(r.clone(), None, ctx).unwrap();
                }
                let mut b = super::super::extsort::ExtSort::new(&keys, ts.clone(), None, None, false, ctx);
                assert!(b.begin_stored());
                let mut taken = 0;
                for r in &rows {
                    let data = crate::storage::row::encode_row(r);
                    if b.put_stored(&data, ctx).unwrap() {
                        taken += 1;
                    } else {
                        b.put_made(crate::storage::row::decode_row(&data).unwrap(), ctx).unwrap();
                    }
                }
                match wide {
                    false => assert_eq!(taken, n, "every row held as stored, numerics among them"),
                    true => assert_eq!(taken, n / 2, "the rows before the one whose key doesn't pack"),
                }
                let (mut a, am, akb) = a.finish(ctx).unwrap();
                let (mut b, bm, bkb) = b.finish(ctx).unwrap();
                assert_eq!((am.name(), akb), (bm.name(), bkb), "{n} rows, numerics {odd}, a wide key {wide}");
                assert_eq!(am.on_disk(), n > 100_000);
                let mut i = 0;
                loop {
                    let (x, y) = (a.next(ctx).unwrap(), b.next(ctx).unwrap());
                    assert_eq!(format!("{x:?}"), format!("{y:?}"), "row {i} of {n}, numerics {odd}, a wide key {wide}");
                    if x.is_none() {
                        break;
                    }
                    i += 1;
                }
                assert_eq!(i, n);
            }
        });
    }

    /// `pick` of a stored row's columns is the stored row of those values: any columns in any
    /// order, one twice, NULLs put among them; a row short of the last column read is refused
    /// and nothing of it appended.
    #[test]
    fn picked_columns_are_the_row_of_their_values() {
        let all = types();
        let (mut starts, mut n) = (Vec::new(), 0u64);
        for rep in 0..40u64 {
            let row: Vec<Value> = all.iter().enumerate().map(|(i, t)| value(t, rep * 13 + i as u64 * 3)).collect();
            let data = crate::storage::row::encode_row(&row);
            for width in 1..=6usize {
                for step in [1usize, 5, 8, 20] {
                    let sel: Vec<u32> = (0..width)
                        .map(|j| if (j + rep as usize) % 4 == 3 { PICK_NULL } else { ((rep as usize + j * step) % all.len()) as u32 })
                        .collect();
                    let Some(last) = sel.iter().filter(|&&c| c != PICK_NULL).max().map(|&c| c as usize) else { continue };
                    let want: Vec<Value> = sel.iter().map(|&c| if c == PICK_NULL { Value::Null } else { row[c as usize].clone() }).collect();
                    let mut out = vec![0xAB];
                    assert!(pick(&data, &sel, last, &mut starts, &mut out).is_some(), "{sel:?} of {row:?}");
                    assert_eq!(out[1..], crate::storage::row::encode_row(&want)[..], "{sel:?} of {row:?}");
                    // (A row written before the last column read was added.)
                    let short = crate::storage::row::encode_row(&row[..last]);
                    assert!(pick(&short, &sel, last, &mut starts, &mut out).is_none(), "{sel:?} of {last} columns");
                    assert_eq!(out.len(), 1 + crate::storage::row::encode_row(&want).len(), "nothing appended of a row refused");
                    n += 1;
                }
            }
        }
        assert!(n > 800);
    }

    /// Picking an integer between other fields directly must give the
    /// same values, NULL order and disk usage as sorting decoded datums.
    #[test]
    fn stored_integer_presort_matches_values() {
        with_ctx(|ctx| {
            ctx.sess.settings.borrow_mut().set("work_mem", Some("64kB"), false, false).unwrap();
            for ty in [T::Int2, T::Int4, T::Int8] {
                for desc in [false, true] {
                    let keys = [SortKey { expr: Expr::Col(0, ty.clone()), desc, nulls_first: desc, using: None }];
                    let make = || super::super::extsort::ExtSort::new(&keys, vec![ty.clone()], None, None, false, ctx);
                    let (mut a, mut b) = (make(), make());
                    assert!(b.begin_stored_datums());
                    for i in 0..20_000 {
                        let v = value(&ty, i);
                        let data = crate::storage::row::encode_row(&[Value::text("prefix"), v.clone(), Value::Int8(-1)]);
                        b.put_integer_column(&data, 1, ctx).unwrap();
                        a.put(vec![v], None, ctx).unwrap();
                    }
                    let (mut a, am, akb) = a.finish(ctx).unwrap();
                    let (mut b, bm, bkb) = b.finish(ctx).unwrap();
                    assert!(am.on_disk());
                    assert_eq!((am.name(), akb), (bm.name(), bkb));
                    for _ in 0..=20_000 {
                        assert_eq!(a.next(ctx).unwrap(), b.next(ctx).unwrap());
                    }
                }
            }
        });
    }

    /// A sort of one column's datums fed its rows as they are stored
    /// (`ExtSort::put_stored_datum`) gives what the sort fed the same values gives: the same
    /// order, method and kB, in memory and through runs, of a type passed by value, of
    /// numerics and of dates, NULLs among them, and when a value's key doesn't pack (a
    /// numeric of over nineteen digits: the rest are made values).
    #[test]
    fn a_sort_of_stored_datums_is_the_sort_of_their_values() {
        with_ctx(|ctx| {
            for (ty, wide) in [(T::Int4, false), (T::NUMERIC, false), (T::NUMERIC, true), (T::Date, false), (T::Int8, false), (T::Text, false)] {
                let ts = vec![ty.clone()];
                for desc in [false, true] {
                    let keys = vec![SortKey { expr: Expr::Col(0, ty.clone()), desc, nulls_first: desc, using: None }];
                    for n in [20_000u64, 400_000] {
                        let datum = |i: u64| -> Value {
                            match &ty {
                                _ if i % 29 == 0 => Value::Null,
                                T::Numeric(_) if wide && i == n / 2 => Value::numeric("-12345678901234567890.123456789".parse().unwrap()),
                                // (Equal values of different scales: ties between rows whose bytes differ.)
                                T::Numeric(_) => Value::numeric(format!("{}.{}", i * 7919 % 5000, ["0", "00", "50", "500"][(i % 4) as usize]).parse().unwrap()),
                                t => value(t, i * 3 + 1),
                            }
                        };
                        let mut a = super::super::extsort::ExtSort::new(&keys, ts.clone(), None, None, false, ctx);
                        let mut b = super::super::extsort::ExtSort::new(&keys, ts.clone(), None, None, false, ctx);
                        assert!(a.is_datum() && b.begin_stored_datums() && !a.begin_stored(), "{ty:?}");
                        let (byval, mut taken) = (b.datum_byval(), 0);
                        for i in 0..n {
                            let row = vec![datum(i)];
                            let data = crate::storage::row::encode_row(&row);
                            if b.put_stored_datum(&data, byval, ctx).unwrap() {
                                taken += 1;
                            } else {
                                b.put_made_datum(crate::storage::row::decode_row(&data).unwrap(), ctx).unwrap();
                            }
                            a.put(row, None, ctx).unwrap();
                        }
                        assert_eq!(taken, if wide { n / 2 } else { n }, "{ty:?}: every datum held as stored but after one whose key doesn't pack");
                        let (mut a, am, akb) = a.finish(ctx).unwrap();
                        let (mut b, bm, bkb) = b.finish(ctx).unwrap();
                        assert_eq!((am.name(), akb), (bm.name(), bkb), "{n} of {ty:?}, desc {desc}, wide {wide}");
                        assert_eq!(am.on_disk(), n > 100_000, "{n} of {ty:?}");
                        let mut i = 0;
                        loop {
                            let (x, y) = (a.next(ctx).unwrap(), b.next(ctx).unwrap());
                            assert_eq!(format!("{x:?}"), format!("{y:?}"), "row {i} of {n} of {ty:?}, desc {desc}, wide {wide}");
                            if x.is_none() {
                                break;
                            }
                            i += 1;
                        }
                        assert_eq!(i, n);
                    }
                }
            }
        });
    }

    /// `Packer::key_stored` of a stored row is `Packer::key` of its values: every key type,
    /// ascending and descending, NULLS FIRST and LAST, one key and several.
    #[test]
    fn a_stored_rows_key_is_its_values() {
        with_ctx(key_is_its_values);
    }

    fn key_is_its_values(ctx: &ExecCtx) {
        let all = types();
        let text = text_cols(&all);
        let mut cols = Vec::new();
        let mut n = 0u64;
        let key = |c: usize, t: &T, desc: bool, nulls_first: bool| SortKey { expr: Expr::Col(c, t.clone()), desc, nulls_first, using: None };
        for a in 0..all.len() {
            for b in [None, Some((a + 3) % all.len()), Some((a + 8) % all.len())] {
                for flags in 0..4u8 {
                    let mut keys = vec![key(a, &all[a], flags & 1 != 0, flags & 2 != 0)];
                    if let Some(b) = b {
                        keys.push(key(b, &all[b], flags & 2 != 0, flags & 1 == 0));
                    }
                    // (A packer with a numeric key is no stored sort's: `ExtSort::begin_stored`.)
                    let Some(p) = super::super::fastsort::Packer::of(&keys).filter(|p| !p.numeric()) else { continue };
                    for rep in 0..40u64 {
                        let row: Vec<Value> = all.iter().enumerate().map(|(i, t)| value(t, rep * 13 + i as u64 * 3 + a as u64)).collect();
                        let data = crate::storage::row::encode_row(&row);
                        assert!(measure(&data, &all, &text, None, ctx, &mut cols).is_some());
                        assert_eq!(p.key_stored(&data, &cols), p.key(&row), "keys {a} {b:?} flags {flags}: {row:?}");
                        assert!(p.key(&row).is_some());
                        n += 1;
                    }
                }
            }
        }
        assert!(n > 2000, "{n}");
        // (A value narrower than its key's type, an int4 or an int2 under an int8 key, an
        // int2 under an int4: its sign carried to the key's width, as `Packer::key` carries
        // it. Under a key of its own width a sign extended or not is the same bits. And a
        // value wider than its key's type: no key, either way.)
        use super::super::fastsort::Packer;
        let narrower = [
            (T::Int8, vec![Value::Int4(-5), Value::Int4(7), Value::Int4(i32::MIN), Value::Int2(-3), Value::Int2(9)]),
            (T::Int4, vec![Value::Int2(-3), Value::Int2(i16::MAX), Value::Int2(i16::MIN)]),
        ];
        for (ty, vals) in narrower {
            let ts = [ty.clone(), T::Int4];
            let text = text_cols(&ts);
            for desc in [false, true] {
                let p = Packer::of(&[key(0, &ty, desc, desc)]).unwrap();
                for v in &vals {
                    let row = vec![v.clone(), Value::Int4(1)];
                    let data = crate::storage::row::encode_row(&row);
                    assert!(measure(&data, &ts, &text, None, ctx, &mut cols).is_some());
                    assert!(p.key(&row).is_some(), "{v:?} under {ty:?}");
                    assert_eq!(p.key_stored(&data, &cols), p.key(&row), "{v:?} under {ty:?}, desc {desc}");
                }
            }
        }
        let ts = [T::Int4, T::Int4];
        let p = Packer::of(&[key(0, &T::Int4, false, false)]).unwrap();
        let row = vec![Value::Int8(1 << 40), Value::Int4(1)];
        let data = crate::storage::row::encode_row(&row);
        assert!(measure(&data, &ts, &text_cols(&ts), None, ctx, &mut cols).is_some());
        assert_eq!((p.key_stored(&data, &cols), p.key(&row)), (None, None), "an int8 under an int4 key");
    }
}
