//! REINDEX CONCURRENTLY in ReindexRelationConcurrently's transactions (`Ddl::next_phase`),
//! roll's own for PostgreSQL 18's.

use super::Ddl;
use super::table::lockmode::SHARE_UPDATE_EXCLUSIVE as SUE;
use crate::catalog::{Catalog, ConstraintKind, Index, IndexKey, Table};
use crate::error::{Error, Result, code};
use crate::txn::locks::LockMode;

impl Ddl<'_, '_> {
    /// REINDEX CONCURRENTLY of `indexes` of table `table` (not temporary; a materialized
    /// view's storage too), each built again as a copy beside it:
    /// 1. each index's copy (`<name>_ccnew`, a new oid and its own entry range; an index whose
    ///    entries are the rows, `id` 0, keeps that) goes in the catalog INVALID and not ready,
    ///    and commits: a failure from here on leaves every copy so, as 18.6 does;
    /// 2. once the table's writers that may not know of the copies have ended (WaitForLockers,
    ///    ShareLock), each copy is built from the rows (`build_index`) and made ready, in its
    ///    own transaction: writers from its commit on maintain it;
    /// 3. once the writers that began before the copies were ready have ended, each copy gets
    ///    the entries of the rows its build's snapshot didn't see (`validate_index`, of the
    ///    rows that changed since), and then every transaction whose snapshot is older has ended
    ///    (WaitForOlderSnapshots);
    /// 4. each copy takes its index's place (index_concurrently_swap): its name, constraint,
    ///    primary key, partition parent, CLUSTER and replica identity marks, comment and column
    ///    statistics, and is valid; the old index, renamed `<name>_ccold`, is invalid and
    ///    still maintained (a transaction that planned with it may be using it);
    /// 5. once every transaction using the table has ended (WaitForLockers,
    ///    AccessExclusiveLock), the old indexes are no longer maintained (not ready);
    /// 6. once those have ended too, the old indexes and their entries are dropped.
    ///
    /// Each transaction locks the table, its TOAST table and index, and the indexes again
    /// (ShareUpdateExclusiveLock), as the session locks PostgreSQL takes hold them across the
    /// statement. The TOAST index has no entries (`storage::toast`): its copy is an oid and its
    /// size model laid out again at the swap.
    pub(super) fn reindex_concurrently(
        &mut self,
        table: u32,
        indexes: &[u32],
        toast_rel: u32,
        spc: Option<u32>,
        verbose: bool,
    ) -> Result<()> {
        use super::idxprogress::report_phase;
        let Some(t) = self.cat.index_table(table).map(|t| (*t).clone()) else { return Ok(()) };
        let olds: Vec<Index> = indexes.iter().filter_map(|i| self.cat.indexes.get(i).map(|x| (**x).clone())).collect();
        if olds.is_empty() && toast_rel == 0 {
            return Ok(());
        }
        let schema = t.schema;
        // (1) The copies.
        let mut tt = t.clone();
        let mut pairs: Vec<(u32, u32)> = Vec::new();
        for ix in &olds {
            let name = self.cat.choose_name(t.schema, &Catalog::object_name(&ix.name, &[], "ccnew"));
            let oid = self.cat.alloc_oid();
            let id = if ix.id == 0 { 0 } else { tt.new_index_id(oid) };
            tt.indexes.push(oid);
            self.cat.put_index(Index {
                oid,
                name,
                id,
                valid: false,
                not_ready: true,
                primary: false,
                parent: 0,
                clustered: false,
                replident: false,
                check_xmin: 0,
                ..ix.clone()
            });
            let here = self.cat.rel_tablespace(ix.oid);
            self.cat.set_rel_tablespace(oid, here);
            pairs.push((ix.oid, oid));
        }
        // (The TOAST index's copy: its oid.)
        if toast_rel != 0 {
            self.cat.alloc_oid();
        }
        self.cat.put_storage(tt);
        let copies: Vec<u32> = pairs.iter().map(|p| p.1).collect();
        if let Some(spc) = spc {
            self.reindex_move(&copies, spc, true)?;
        }
        let mut relock = vec![(table, SUE)];
        if toast_rel != 0 {
            relock.extend([(toast_rel, SUE), (toast_rel + 1, SUE)]);
        }
        relock.extend(olds.iter().map(|ix| (ix.oid, SUE)));
        relock.extend(copies.iter().map(|&c| (c, SUE)));
        let _held = self.session_locks(&relock)?;
        // (pg_stat_progress_create_index for the table's phases; each build's report goes in.)
        let first = pairs.first().and_then(|p| self.cat.indexes.get(&p.1)).map(|x| (**x).clone());
        let _report = first.map(|first| super::idxprogress::IndexProgress::start(self, &t, &first, None));
        let heaps: Vec<u32> = std::iter::once(table).chain((toast_rel != 0).then_some(toast_rel)).collect();
        let wait = |d: &mut Self, mode: LockMode| -> Result<()> {
            let mut txn = d.ctx.txn.borrow_mut();
            for &r in &heaps {
                txn.wait_for_lockers(r, mode)?;
            }
            Ok(())
        };
        self.next_phase(&relock)?;
        // (2) The builds.
        report_phase(self, 1);
        wait(self, LockMode::Share)?;
        self.next_phase(&relock)?;
        let mut built: Vec<(u32, u64)> = Vec::new();
        for &copy in &copies {
            let (t, ix) = self.reindex_objects(table, copy)?;
            let safe = safe_build(&ix);
            self.ctx.txn.borrow().set_safe_index_build(safe);
            self.fold_index_predicate(&t, &ix)?;
            // (No newer than the snapshot the build reads the rows at.)
            built.push((copy, self.ctx.txn.borrow().snapshot_ts()));
            self.build_index(&t, &ix)?;
            self.cat.put_index(Index { not_ready: false, ..(*self.cat.indexes[&copy]).clone() });
            self.ctx.txn.borrow().set_safe_index_build(false);
            self.next_phase(&relock)?;
        }
        // (3) Validation, then the older snapshots, for each.
        report_phase(self, 3);
        wait(self, LockMode::Share)?;
        self.next_phase(&relock)?;
        for &(copy, build_ts) in &built {
            let (t, ix) = self.reindex_objects(table, copy)?;
            let safe = safe_build(&ix);
            self.ctx.txn.borrow().set_safe_index_build(safe);
            report_phase(self, 6);
            // (Only rows committed after the build's snapshot can lack an entry, and an index
            // whose entries are the rows lacks none.)
            let rows = crate::storage::keys::index_prefix(table, 0);
            if ix.id != 0 {
                let changed = self.ctx.sess.db.store.keys_changed_since(&rows, &crate::storage::keys::prefix_end(&rows), build_ts)?;
                if !changed.is_empty() {
                    self.validate_index(&t, &ix, &changed)?;
                }
            }
            self.ctx.txn.borrow().set_safe_index_build(false);
            self.next_phase(&relock)?;
            report_phase(self, 7);
            self.ctx.txn.borrow_mut().wait_for_older_snapshots()?;
            self.next_phase(&relock)?;
        }
        // (4) The swap.
        let Some(mut t) = self.cat.index_table(table).map(|t| (*t).clone()) else {
            return Err(removed("table"));
        };
        for &(old, copy) in &pairs {
            let (Some(o), Some(c)) = (self.cat.indexes.get(&old).cloned(), self.cat.indexes.get(&copy).cloned()) else {
                return Err(removed("index"));
            };
            let ccold = self.cat.choose_name(t.schema, &Catalog::object_name(&o.name, &[], "ccold"));
            self.cat.remove_name(t.schema, &c.name);
            self.cat.remove_name(t.schema, &o.name);
            self.cat.put_index(Index {
                name: o.name.clone(),
                valid: true,
                primary: o.primary,
                parent: o.parent,
                clustered: o.clustered,
                replident: o.replident,
                ..(*c).clone()
            });
            self.cat.put_index(Index {
                name: ccold,
                valid: false,
                primary: false,
                parent: 0,
                clustered: false,
                replident: false,
                ..(*o).clone()
            });
            // The copy in the index's place in the table's lists, the old one where the copy was.
            for i in t.indexes.iter_mut().chain(t.pkey_index.iter_mut()) {
                if *i == old {
                    *i = copy;
                } else if *i == copy {
                    *i = old;
                }
            }
            for con in &mut t.constraints {
                match &mut con.kind {
                    ConstraintKind::PrimaryKey { index }
                    | ConstraintKind::Unique { index }
                    | ConstraintKind::Exclusion { index, .. }
                        if *index == old =>
                    {
                        *index = copy
                    }
                    _ => {}
                }
            }
            self.cat.move_comments(old, copy);
            if let Some(s) = self.cat.colstats.remove(&old) {
                self.cat.colstats.insert(copy, s);
            }
            self.cat.bpchar_legacy_keys.remove(&old);
        }
        self.cat.put_storage(t);
        if toast_rel != 0
            && let Some(t) = self.cat.index_table(table)
        {
            crate::exec::sizing::toast_index_rebuilt(&t, self.ctx);
        }
        self.next_phase(&relock)?;
        // (5) The old indexes no longer maintained.
        report_phase(self, 8);
        wait(self, LockMode::AccessExclusive)?;
        for &(old, _) in &pairs {
            if let Some(o) = self.cat.indexes.get(&old).map(|x| (**x).clone()) {
                self.cat.put_index(Index { not_ready: true, ..o });
            }
        }
        self.next_phase(&relock)?;
        // (6) And dropped.
        report_phase(self, 9);
        wait(self, LockMode::AccessExclusive)?;
        for &(old, _) in &pairs {
            if let Some(o) = self.cat.indexes.get(&old).map(|x| (**x).clone()) {
                self.drop_index_tree(&o)?;
                self.cat.set_rel_tablespace(old, 0);
            }
        }
        self.next_phase(&relock)?;
        if verbose {
            for &(_, copy) in &pairs {
                if let Some(x) = self.cat.indexes.get(&copy) {
                    let mut e = crate::session::notice(format!(
                        "index \"{}.{}\" was reindexed",
                        self.cat.schema_name(schema),
                        x.name
                    ));
                    e.severity = crate::error::Severity::Info;
                    self.ctx.notice(e);
                }
            }
        }
        Ok(())
    }

    /// A REINDEX CONCURRENTLY's table (or materialized view's storage) and index copy as its
    /// next transaction reads them, or the error when one went meanwhile.
    fn reindex_objects(&self, table: u32, oid: u32) -> Result<(Table, Index)> {
        let t = self.cat.index_table(table).map(|t| (*t).clone()).ok_or_else(|| removed("table"))?;
        let ix = self.cat.indexes.get(&oid).map(|i| (**i).clone()).ok_or_else(|| removed("index"))?;
        Ok((t, ix))
    }
}

/// A build on plain columns, which others' WaitForOlderSnapshots skip (PROC_IN_SAFE_IC).
fn safe_build(ix: &Index) -> bool {
    ix.predicate.is_none() && ix.columns.iter().all(|c| matches!(c.key, IndexKey::Column(_)))
}

fn removed(what: &str) -> Error {
    Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("{what} was removed concurrently"))
}
