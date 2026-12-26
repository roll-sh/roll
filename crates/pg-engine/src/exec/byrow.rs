//! What an index's writers computed, by row (`Index::by_row`).
//!
//! PostgreSQL never computes an index's expression of an old row again: a DELETE leaves the entry, a VACUUM finds it
//! by its heap TID. Here a row's entries go with it, so their keys have to be known. Computed again they may be other
//! ones: the function was replaced, or one it calls, or it reads a table or a setting; the old entry then stayed, or
//! the statement failed. So an index whose values aren't the same for everybody and always (`derive::varies`) keeps
//! one entry a row beside its own, `[table][BY_ROW][index][the row's data key past its table's prefix]`: the values
//! its writer computed (`row::encode_row`), or nothing for a row its predicate left out. Every other index's values
//! are computed from the row.

use super::ExecCtx;
use super::dml::index_values;
use crate::catalog::{Index, IndexKey, Table};
use crate::error::Result;
use crate::sql::plan::BoundIndex;
use crate::storage::keys::{BY_ROW, index_prefix, put_u32};
use crate::types::Value;

/// Whether index `ix` has something to compute, so that it may keep its rows' values. (Who clears its entries asks
/// this, not the flag: a command may have made some that the catalog it reads doesn't tell of yet.)
pub fn computed(ix: &Index) -> bool {
    ix.id != 0 && (ix.predicate.is_some() || ix.columns.iter().any(|c| matches!(c.key, IndexKey::Expr(_))))
}

/// The entries by row of the index with storage id `index` of table `table` start so.
pub fn prefix(table: u32, index: u32) -> Vec<u8> {
    let mut k = index_prefix(table, BY_ROW);
    put_u32(&mut k, index);
    k
}

/// The key of row `dkey`'s.
pub fn key(t: &Table, bix: &BoundIndex, dkey: &[u8]) -> Vec<u8> {
    let mut k = prefix(t.oid, bix.index.id);
    k.extend_from_slice(&dkey[8..]);
    k
}

/// The entry of values `vals` (None: the predicate leaves the row out).
pub fn entry(vals: Option<&[Value]>) -> Vec<u8> {
    vals.map(crate::storage::row::encode_row).unwrap_or_default()
}

/// Row `dkey`'s values in `bix`, computed now, are kept. (`fresh`: its key was never used, `Txn::put_fresh`.)
pub fn keep(t: &Table, bix: &BoundIndex, vals: Option<&[Value]>, dkey: &[u8], fresh: bool, ctx: &ExecCtx) -> Result<()> {
    if !bix.index.by_row {
        return Ok(());
    }
    let mut txn = ctx.txn.borrow_mut();
    if fresh {
        return txn.keep_new(&prefix_of(t, bix), &dkey[8..], |out| {
            if let Some(v) = vals {
                crate::storage::row::encode_row_into(out, v);
            }
        });
    }
    settle(&mut txn, t, bix, dkey)?;
    txn.put(key(t, bix, dkey), entry(vals))
}

fn prefix_of(t: &Table, bix: &BoundIndex) -> [u8; 12] {
    let mut k = [0; 12];
    k[..4].copy_from_slice(&t.oid.to_be_bytes());
    k[4..8].copy_from_slice(&BY_ROW.to_be_bytes());
    k[8..].copy_from_slice(&bix.index.id.to_be_bytes());
    k
}

/// What the transaction holds back goes in before row `dkey`'s is written over (`TxnState::keep_new`).
fn settle(txn: &mut crate::txn::TxnState, t: &Table, bix: &BoundIndex, dkey: &[u8]) -> Result<()> {
    match txn.new_kept(&prefix_of(t, bix), &dkey[8..]).is_some() {
        true => txn.settle_new_kept(),
        false => Ok(()),
    }
}

/// Row `dkey` goes, and its values with it (`defer`: `Txn::defer_entry_delete`).
pub fn forget(t: &Table, bix: &BoundIndex, dkey: &[u8], defer: bool, ctx: &ExecCtx) -> Result<()> {
    if !bix.index.by_row {
        return Ok(());
    }
    let k = key(t, bix, dkey);
    let mut txn = ctx.txn.borrow_mut();
    settle(&mut txn, t, bix, dkey)?;
    if defer { txn.defer_entry_delete(k) } else { txn.delete(k) }
}

/// The values the newest version `row` of the row at `dkey`, which the caller has locked or wrote, has in `bix` (None:
/// its predicate left the row out): what its writer computed. One that isn't there is computed, with a warning in the
/// log: nobody's DELETE fails for it.
pub fn old_values(t: &Table, bix: &BoundIndex, row: &[Value], dkey: &[u8], ctx: &ExecCtx) -> Result<Option<Vec<Value>>> {
    if !bix.index.by_row {
        return index_values(bix, row, ctx);
    }
    let kept = {
        let txn = ctx.txn.borrow();
        match txn.new_kept(&prefix_of(t, bix), &dkey[8..]) {
            Some(v) => return read(v),
            None => txn.get_latest(&key(t, bix, dkey))?.and_then(|(_, v)| v),
        }
    };
    match kept {
        Some(v) => read(&v),
        // (Being built concurrently: there is no entry either.)
        None if !bix.index.valid => Ok(None),
        None => {
            tracing::warn!(table = t.oid, index = bix.index.oid, "an index's values of a row aren't kept: REINDEX it");
            index_values(bix, row, ctx)
        }
    }
}

/// `old_values` a conflict is looked for with: None too where the index, being built concurrently, has values of an
/// older version of the row, whose last writer didn't maintain it.
pub fn present_values(t: &Table, bix: &BoundIndex, row: &[Value], dkey: &[u8], ctx: &ExecCtx) -> Result<Option<Vec<Value>>> {
    if !bix.index.by_row || bix.index.valid {
        return old_values(t, bix, row, dkey, ctx);
    }
    let (kept, ts) = {
        let txn = ctx.txn.borrow();
        if let Some(v) = txn.new_kept(&prefix_of(t, bix), &dkey[8..]) {
            return read(v);
        }
        (txn.get_latest(&key(t, bix, dkey))?, txn.get_latest(dkey)?.map_or(0, |(ts, _)| ts))
    };
    let Some((kept_ts, Some(kept))) = kept else { return Ok(None) };
    let vals = read(&kept)?;
    Ok(if current(t, bix, (ts, row), (kept_ts, vals.as_deref()), dkey, ctx)? { vals } else { None })
}

/// The kept values of row `dkey` as the transaction's snapshot sees them, and when they were committed.
pub fn at_snapshot(t: &Table, bix: &BoundIndex, dkey: &[u8], ctx: &ExecCtx) -> Result<Option<(u64, Option<Vec<Value>>)>> {
    let at = ctx.txn.borrow().snapshot_ts();
    match ctx.sess.db.store.get_version(&key(t, bix, dkey), at)? {
        Some((ts, Some(v))) => Ok(Some((ts, read(&v)?))),
        _ => Ok(None),
    }
}

/// Whether the values `kept` of row `dkey`, in an index being built concurrently, are those of the version `row` of it
/// (each with its commit's time): the row's last writer maintained the index, or changed no column of it. The columns
/// tell, not the function, which may be another one by now; it is asked where the version they were computed of isn't
/// known any more.
pub fn current(t: &Table, bix: &BoundIndex, row: (u64, &[Value]), kept: (u64, Option<&[Value]>), dkey: &[u8], ctx: &ExecCtx) -> Result<bool> {
    // (Both the last writer's.)
    if row.0 == kept.0 {
        return Ok(true);
    }
    // (The validation's own, of the row as its snapshot sees it.)
    if kept.0 == u64::MAX {
        return Ok(!ctx.txn.borrow().changed_since_snapshot(dkey)?);
    }
    let store = &ctx.sess.db.store;
    let of = match ctx.sess.db.built_at(bix.index.oid) {
        Some((read, commit)) if kept.0 == commit => store.get(dkey, read)?,
        _ => store.get_version(dkey, kept.0)?.filter(|v| v.0 == kept.0).and_then(|v| v.1),
    };
    match of {
        Some(b) => Ok(super::sizing::columns_unchanged(bix, &super::scan::decode_table_row(t, &b)?, row.1)),
        None => Ok(index_values(bix, row.1, ctx)?.as_deref() == kept.1),
    }
}

fn read(v: &[u8]) -> Result<Option<Vec<Value>>> {
    if v.is_empty() { Ok(None) } else { crate::storage::row::decode_row(v).map(Some) }
}

/// The kept values of rows read in their keys' order (a bulk DELETE's): one scan beside theirs, not a lookup each.
pub struct Reader {
    prefix: [u8; 12],
    scan: Option<crate::txn::TxnScan>,
    at: Option<(Vec<u8>, bytes::Bytes)>,
}

impl Reader {
    /// (The transaction's own new rows' are written first: `TxnState::settle_new_kept`.)
    pub fn new(t: &Table, bix: &BoundIndex) -> Reader {
        Reader { prefix: prefix_of(t, bix), scan: None, at: None }
    }

    /// Row `dkey`'s (None: not there).
    pub fn get(&mut self, dkey: &[u8], ctx: &ExecCtx) -> Result<Option<Option<Vec<Value>>>> {
        let tail = &dkey[8..];
        let n = self.prefix.len();
        // (A gap, or a row before the last one: from there anew.)
        let mut steps = 0;
        loop {
            match &self.at {
                Some((k, v)) if &k[n..] == tail => return read(v).map(Some),
                Some((k, _)) if steps > 0 && &k[n..] > tail => return Ok(None),
                Some((k, _)) if steps < 64 && &k[n..] < tail && self.scan.is_some() => {}
                _ if steps == usize::MAX => return Ok(None),
                _ => {
                    let from = [&self.prefix[..], tail].concat();
                    self.scan = Some(ctx.txn.borrow().scan_latest(&from, &crate::storage::keys::prefix_end(&self.prefix)));
                    steps = usize::MAX - 1;
                }
            }
            steps += 1;
            self.at = self.scan.as_mut().and_then(Iterator::next).transpose()?;
            if self.at.is_none() {
                self.scan = None;
                return Ok(None);
            }
        }
    }
}
