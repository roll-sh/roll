//! A table's rows in the store.
//!
//! ```text
//!   clustered index   prefix · key parts                      → the row, its values by column id
//!   secondary index   prefix · key parts · clustered parts    → 0 · where the clustered parts begin · kept
//!   … unique, no NULL prefix · key parts                      → 1 · clustered parts · kept
//! ```
//!
//! So a unique entry's key is there once whoever inserts it, and any entry leads to its row. *Kept*
//! are the values of parts whose key only sorts (a text in most collations): with them an index
//! alone answers for all of its columns.

use crate::catalog::{Index, IndexKind, IndexPart, Table, keys};
use bytes::Bytes;
use crate::exec::work::{Budget, Charge};
use kv_store::{Pieces, Span};
use mysql_types::codec::{self, KeyPart, Prefix};
use mysql_types::{Error, Result, Type, Value, Work};
use std::sync::Arc;

/// A value from this size is a piece of its row by itself.
pub(crate) const LARGE: usize = 256 << 10;

/// Whether a text of a row is so much shorter than the row that it's better copied than kept as a part of it.
pub(crate) fn is_a_little_of(text: usize, row: usize) -> bool {
    row >= 4 << 10 && text < row / 4
}

/// A table with what reading and writing it needs worked out once.
pub struct Rows {
    pub table: Arc<Table>,
    /// By place in the row a statement sees, which is the definition's order.
    pub types: Arc<[Type]>,
    /// By column id, the dropped ones too: how a stored row is laid out.
    stored: Vec<Type>,
    pub indexes: Vec<Entries>,
    /// Where a writer notes the rows it changes, for an ALTER TABLE at work, and its connection.
    pub noted: Option<(Arc<crate::online::Notes>, u32)>,
}

/// One index's entries.
pub struct Entries {
    pub span: Span,
    /// The column's place in a statement's row, and how it's in the key.
    pub parts: Vec<(usize, KeyPart)>,
    pub unique: bool,
    /// Places in `parts` whose values are kept beside the key.
    kept: Vec<usize>,
    kept_types: Vec<Type>,
}

/// Columns to be read of every row: by their ids, which is how a row is laid out, and where each goes.
pub struct Wanted {
    ids: Vec<usize>,
    places: Vec<usize>,
}

impl Rows {
    pub fn new(table: Arc<Table>) -> Result<Rows> {
        let types: Arc<[Type]> = table.columns.iter().map(|c| c.ty.to_type()).collect::<Result<_>>()?;
        let mut stored = vec![Type::new(mysql_types::Kind::Null); table.next_column as usize];
        for (c, t) in table.columns.iter().zip(types.iter()) {
            stored[c.id as usize] = t.clone();
        }
        for (id, t) in &table.dropped {
            stored[*id as usize] = t.to_type()?;
        }
        let indexes = table.indexes.iter().map(|i| Entries::new(&table, i, &types)).collect::<Result<_>>()?;
        Ok(Rows { table, types, stored, indexes, noted: None })
    }

    /// The row with this clustered key is about to change.
    pub fn note(&self, key: &[u8]) {
        if let Some((notes, connection)) = &self.noted {
            notes.add(*connection, key);
        }
    }

    fn by_id(&self, row: &[Value]) -> Vec<Value> {
        let mut by_id = vec![Value::Null; self.stored.len()];
        for (c, v) in self.table.columns.iter().zip(row) {
            by_id[c.id as usize] = v.clone();
        }
        by_id
    }

    /// The row as the clustered index stores it.
    pub fn encode(&self, row: &[Value]) -> Bytes {
        let mut out = Vec::new();
        codec::encode(&self.by_id(row), &self.stored, &mut out);
        // It stays in memory until it is in a table, and nobody counts what is to spare: a small row is copied
        // without it. A large value has next to nothing.
        if out.capacity() - out.len() > out.len() / 8 { Bytes::copy_from_slice(&out) } else { out.into() }
    }

    /// The same for the store, in pieces: a large value isn't copied to be in the row. What is made for it all the same (a
    /// large document, or a buffer of many smaller values) is counted first, for as long as the charge is there.
    pub fn pieces(&self, row: &[Value], budget: &Arc<Budget>) -> Result<(Pieces, Option<Charge>)> {
        // (Where a row of a few hundred bytes is written this is all it costs.)
        if row.iter().map(Value::heap_size).sum::<usize>() < LARGE {
            return Ok((self.encode(row).into(), None));
        }
        let made: usize = row.iter().filter(|v| matches!(v, Value::Json(_)) || v.heap_size() < LARGE).map(Value::heap_size).sum();
        let mut held = None;
        if made >= LARGE {
            held.insert(Charge::new(budget)).add(made)?;
        }
        Ok((Pieces(codec::encode_pieces(&self.by_id(row), &self.stored, LARGE)), held))
    }

    /// Some columns, by their places in a statement's row, as [`Rows::fill`] finds them.
    pub fn wanted(&self, columns: &[usize]) -> Wanted {
        // The definition's order is not the ids' once a column was moved or dropped.
        let mut all: Vec<(usize, usize)> = columns.iter().map(|c| (self.table.columns[*c].id as usize, *c)).collect();
        all.sort_unstable();
        let (ids, places) = all.into_iter().unzip();
        Wanted { ids, places }
    }

    /// Fill `columns` (places in a statement's row, rising) of `row`.
    pub fn decode(&self, stored: &Bytes, columns: &[usize], row: &mut [Value]) -> Result<()> {
        self.fill(stored, &self.wanted(columns), row, &mut Work::default())
    }

    /// [`Rows::decode`] for one row of many.
    pub fn fill(&self, stored: &Bytes, wanted: &Wanted, row: &mut [Value], work: &mut Work) -> Result<()> {
        let mut values = Vec::with_capacity(wanted.ids.len());
        codec::decode_with(stored, &self.stored, &wanted.ids, &mut values, work)?;
        for (c, v) in wanted.places.iter().zip(values) {
            row[*c] = match v {
                // Texts are parts of the row as it is stored. Whoever keeps a short one would keep all of that, and count
                // the text.
                Some(Value::Bytes(b)) if is_a_little_of(b.len(), stored.len()) => Value::bytes(b.to_vec()),
                Some(v) => v,
                None => self.absent(*c)?,
            };
        }
        Ok(())
    }

    /// What a row that is older than the column has in it.
    fn absent(&self, c: usize) -> Result<Value> {
        let Some(b) = &self.table.columns[c].absent else { return Ok(Value::Null) };
        let mut out = Vec::new();
        codec::decode(&Bytes::copy_from_slice(b), &self.types[c..=c], &[0], &mut out)?;
        Ok(out.pop().flatten().unwrap_or(Value::Null))
    }

    /// A row's clustered key. `hidden` numbers the rows of a table that has no key of its own.
    pub fn key(&self, row: &[Value], hidden: Option<u64>) -> Result<Vec<u8>> {
        let e = &self.indexes[0];
        let mut key = begun(&e.span.start, 32);
        match hidden {
            Some(n) if self.table.clustered().kind == IndexKind::Hidden => {
                // A partition's number, or nothing.
                e.encode_parts(row, &mut key)?;
                key.extend_from_slice(&n.to_be_bytes());
            }
            _ => e.encode_parts(row, &mut key)?,
        }
        Ok(key)
    }

    /// The clustered key of a row that had `before`.
    pub fn key_again(&self, row: &[Value], before: &[u8]) -> Result<Vec<u8>> {
        let number = before.last_chunk().filter(|_| self.table.clustered().kind == IndexKind::Hidden);
        self.key(row, number.map(|n| u64::from_be_bytes(*n)))
    }

    /// The entry of the row with the clustered key `key` in a secondary index.
    pub fn entry(&self, index: usize, row: &[Value], key: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        let e = &self.indexes[index];
        let suffix = &key[self.indexes[0].span.start.len()..];
        let mut k = begun(&e.span.start, 64 + suffix.len());
        e.encode_parts(row, &mut k)?;
        let mut v = Vec::with_capacity(8 + suffix.len());
        if e.whole_key_is_unique(row) {
            v.push(1);
            v.extend_from_slice(&length(suffix.len())?);
            v.extend_from_slice(suffix);
        } else {
            v.push(0);
            v.extend_from_slice(&length(k.len())?);
            k.extend_from_slice(suffix);
        }
        if !e.kept.is_empty() {
            let kept: Vec<Value> = e.kept.iter().map(|p| row[e.parts[*p].0].clone()).collect();
            codec::encode(&kept, &e.kept_types, &mut v);
        }
        Ok((k, v))
    }

    /// The clustered key an entry of a secondary index leads to.
    pub fn key_of_entry(&self, key: &[u8], value: &[u8]) -> Result<Vec<u8>> {
        let (suffix, _) = split(key, value)?;
        Ok([&self.indexes[0].span.start[..], suffix].concat())
    }

    /// Fill `columns` of `row` from an entry that [`covers`] them.
    pub fn decode_entry(&self, index: usize, key: &[u8], value: &Bytes, columns: &[usize], row: &mut [Value], work: &mut Work) -> Result<()> {
        let e = &self.indexes[index];
        let (suffix, kept) = split(key, value)?;
        let mut missing: Vec<usize> = columns.to_vec();
        let mut take = |at: usize, v: Option<Value>, row: &mut [Value]| {
            if let (Some(v), Some(n)) = (v, missing.iter().position(|c| *c == at)) {
                row[at] = v;
                missing.swap_remove(n);
            }
            !missing.is_empty()
        };
        let mut more = true;
        let mut b = &key[e.span.start.len()..];
        for (at, p) in &e.parts {
            more = take(*at, codec::decode_key(&mut b, p)?, row);
        }
        if !e.kept.is_empty() {
            let mut values = Vec::with_capacity(e.kept.len());
            let all: Vec<usize> = (0..e.kept.len()).collect();
            codec::decode_with(&value.slice_ref(kept), &e.kept_types, &all, &mut values, work)?;
            for (p, v) in e.kept.iter().zip(values) {
                more = take(e.parts[*p].0, v, row);
            }
        }
        if more && self.table.clustered().kind != IndexKind::Hidden {
            let mut b = suffix;
            for (at, p) in &self.indexes[0].parts {
                take(*at, codec::decode_key(&mut b, p)?, row);
            }
        }
        Ok(())
    }
}

fn key_part(ty: Type, p: &IndexPart, unique: bool) -> KeyPart {
    KeyPart { ty, prefix: p.prefix.map(if unique { Prefix::Characters } else { Prefix::Weights }), desc: p.desc }
}

/// Does the index have all of these columns (places in a statement's row), their values and not only
/// their sort keys?
pub fn covers(table: &Table, index: usize, columns: &[usize]) -> bool {
    let holds = |p: &IndexPart, at: usize| {
        let c = &table.columns[at];
        p.column == c.id && c.ty.to_type().is_ok_and(|ty| codec::key_holds_value(&key_part(ty, p, false)))
    };
    let clustered = table.clustered();
    columns.iter().all(|c| {
        table.indexes[index].parts.iter().any(|p| p.column == table.columns[*c].id && p.prefix.is_none())
            || clustered.kind != IndexKind::Hidden && clustered.parts.iter().any(|p| holds(p, *c))
    })
}

impl Entries {
    fn new(table: &Table, i: &Index, types: &[Type]) -> Result<Entries> {
        let part = |p: &IndexPart| {
            let at = table.columns.iter().position(|c| c.id == p.column).ok_or_else(|| Error::new(1033, "Incorrect information in the catalog: an index of a column that isn't there"))?;
            Ok((at, key_part(types[at].clone(), p, i.is_unique())))
        };
        let parts = i.parts.iter().map(part).collect::<Result<Vec<_>>>()?;
        let kept: Vec<usize> = (0..parts.len()).filter(|n| parts[*n].1.prefix.is_none() && !codec::key_holds_value(&parts[*n].1)).collect();
        let kept_types = kept.iter().map(|n| parts[*n].1.ty.clone()).collect();
        Ok(Entries { span: Span::prefix(keys::index(table.id, i.id)), parts, unique: i.is_unique(), kept, kept_types })
    }

    pub fn encode_parts(&self, row: &[Value], out: &mut Vec<u8>) -> Result<()> {
        self.parts.iter().try_for_each(|(at, p)| codec::encode_key(&row[*at], p, out))
    }

    /// No other row can have this entry's key parts: a NULL is like no other.
    pub fn whole_key_is_unique(&self, row: &[Value]) -> bool {
        self.unique && self.parts.iter().all(|(at, _)| !row[*at].is_null())
    }
}

/// A key that `more` bytes will follow, about: most need no other place then.
fn begun(start: &[u8], more: usize) -> Vec<u8> {
    let mut key = Vec::with_capacity(start.len() + more);
    key.extend_from_slice(start);
    key
}

pub(crate) fn length(n: usize) -> Result<[u8; 2]> {
    u16::try_from(n).map(u16::to_be_bytes).map_err(|_| Error::new(1071, "Specified key was too long; max key length is 3072 bytes"))
}

/// An entry's clustered parts, and what is kept.
pub(crate) fn split<'a>(key: &'a [u8], value: &'a [u8]) -> Result<(&'a [u8], &'a [u8])> {
    let damaged = || Error::new(1712, "Index entry is corrupted");
    let (head, rest) = value.split_at_checked(3).ok_or_else(damaged)?;
    let n = u16::from_be_bytes([head[1], head[2]]) as usize;
    match head[0] {
        0 => Ok((key.get(n..).ok_or_else(damaged)?, rest)),
        1 => rest.split_at_checked(n).ok_or_else(damaged),
        _ => Err(damaged()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql_types::Row;
    use crate::catalog::{Column, StoredType};
    use mysql_types::{Collation, Kind};

    fn table() -> Rows {
        let column = |id, name: &str, ty: Type| Column {
            id, name: name.into(), ty: StoredType::of(&ty, true), nullable: true, default: None, on_update_now: None,
            auto_increment: false, generated: None, invisible: false, comment: String::new(), absent: None,
        };
        let index = |id, kind, parts: &[(u32, bool)]| Index {
            id, name: format!("i{id}"), kind, invisible: false, comment: String::new(), using_written: false, implicit: false, ngram: false, rules: None,
            parts: parts.iter().map(|(column, desc)| IndexPart { column: *column, prefix: None, desc: *desc }).collect(),
        };
        let text = Type::varchar(20, Collation::DEFAULT);
        Rows::new(Arc::new(Table {
            id: 7, schema: "s".into(), name: "t".into(),
            // `b` was moved before `a`: the row's order isn't the ids'.
            columns: vec![column(1, "b", text.clone()), column(0, "a", Type::new(Kind::Int)), column(2, "c", text)],
            indexes: vec![index(0, IndexKind::Primary, &[(0, false)]), index(1, IndexKind::Unique, &[(1, false)]), index(2, IndexKind::Plain, &[(2, true), (1, false)])],
            foreign_keys: vec![], checks: vec![], triggers: vec![], collation: Collation::DEFAULT.id(), comment: String::new(), options: vec![],
            next_column: 3, next_index: 3, version: 1, created_ms: 0, dropped: vec![], stats: None, partitioning: None,
        })).unwrap()
    }

    #[test]
    fn an_entry_finds_its_row_and_gives_its_values_back() {
        let t = table();
        let row: Row = vec![Value::str("Bee"), Value::Int(-5), Value::Null];
        let key = t.key(&row, None).unwrap();
        let mut back = vec![Value::Null; 3];
        t.decode(&t.encode(&row), &[0, 1, 2], &mut back).unwrap();
        assert_eq!(back, row);
        for index in [1, 2] {
            let (k, v) = t.entry(index, &row, &key).unwrap();
            assert_eq!(t.key_of_entry(&k, &v).unwrap(), key);
            let columns: &[usize] = if index == 1 { &[0, 1] } else { &[0, 1, 2] };
            assert!(covers(&t.table, index, columns));
            let mut back = vec![Value::Null; 3];
            t.decode_entry(index, &k, &Bytes::from(v), columns, &mut back, &mut Work::default()).unwrap();
            assert_eq!(back, row);
        }
        assert!(!covers(&t.table, 1, &[2]));
    }

    #[test]
    fn a_unique_key_is_one_whatever_its_case_and_nulls_are_many() {
        let t = table();
        let entry = |b: Value, a: i64| {
            let row = vec![b, Value::Int(a), Value::Null];
            t.entry(1, &row, &t.key(&row, None).unwrap()).unwrap().0
        };
        assert_eq!(entry(Value::str("bee"), 1), entry(Value::str("BEE"), 2));
        assert_ne!(entry(Value::Null, 1), entry(Value::Null, 2));
    }
}
