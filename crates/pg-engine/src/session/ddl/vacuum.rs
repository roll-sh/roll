//! VACUUM, ANALYZE and CLUSTER. Storage needs no vacuuming (old versions go with their
//! transactions), so these validate like Postgres and refresh what they would have
//! measured: pg_class.relpages / reltuples / relallvisible of tables and their indexes.
//! CLUSTER also rewrites a table in index order.

use super::Ddl;
use crate::catalog::{Index, RelStats, Relation, Table, relsize};
use crate::error::{Error, Result, code};
use crate::sql::binder::ast::{const_str, def_arg_str, inner, ival, sval, with_pos};
use crate::types::{DataType, Value};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::sync::Arc;

/// A VACUUM or ANALYZE runs in the session (vacuum()'s `in_vacuum`) until this goes. (The
/// session's: a nested statement may run on another thread.)
struct InVacuum<'s>(&'s std::cell::Cell<bool>, bool);

impl Drop for InVacuum<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

impl Ddl<'_, '_> {
    pub(super) fn vacuum(&mut self, s: &pb::VacuumStmt) -> Result<String> {
        let what = if s.is_vacuumcmd { "VACUUM" } else { "ANALYZE" };
        // No VACUUM or ANALYZE inside one (an index expression's function, say).
        if self.ctx.sess.in_vacuum.get() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!("{what} cannot be executed from VACUUM or ANALYZE"),
            ));
        }
        let _in = InVacuum(&self.ctx.sess.in_vacuum, self.ctx.sess.in_vacuum.replace(true));
        self.start_vacuum_cost();
        let mut vacuum = s.is_vacuumcmd;
        let mut analyze = !s.is_vacuumcmd;
        let (mut full, mut skip_pages, mut only_db, mut verbose) = (false, false, false, false);
        let mut freeze = false;
        let mut skip_db = false;
        let mut skip_locked = false;
        let (mut process_main, mut process_toast) = (true, true);
        let mut truncate: Option<bool> = None;
        let mut index_cleanup: Option<bool> = None;
        let (mut ring_size, mut nworkers) = (None::<i64>, 0i64);
        for d in super::def_elems(&s.options) {
            let flag = || bool_option(d);
            match (s.is_vacuumcmd, d.defname.as_str()) {
                (_, "verbose") => verbose = flag()?,
                (_, "skip_locked") => skip_locked = flag()?,
                (_, "buffer_usage_limit") => {
                    let Some(v) = def_arg_str(d) else {
                        return Err(Error::new(
                            code::SYNTAX_ERROR,
                            "buffer_usage_limit requires a parameter",
                        ));
                    };
                    // 0, or between 128 kB and 16 GB.
                    let bad = |hint: Option<&'static str>| {
                        let e = Error::new(
                            code::INVALID_PARAMETER_VALUE,
                            "BUFFER_USAGE_LIMIT option must be 0 or between 128 kB and 16777216 kB",
                        );
                        match hint {
                            Some(h) => e.hint(h),
                            None => e,
                        }
                    };
                    match crate::session::settings::parse_int_kb(&v) {
                        Ok(n) if n == 0 || (128..=16_777_216).contains(&n) => ring_size = Some(n),
                        Ok(_) => return Err(bad(None)),
                        Err(h) => return Err(bad(h)),
                    }
                }
                (true, "analyze") => analyze = flag()?,
                (true, "full") => full = flag()?,
                (true, "freeze") => freeze = flag()?,
                (true, "disable_page_skipping") => skip_pages = flag()?,
                (true, "only_database_stats") => only_db = flag()?,
                (true, "process_main") => process_main = flag()?,
                (true, "process_toast") => process_toast = flag()?,
                (true, "truncate") => truncate = Some(flag()?),
                (true, "skip_database_stats") => skip_db = flag()?,
                (true, "index_cleanup") => {
                    index_cleanup = if def_arg_str(d).is_some_and(|v| v.eq_ignore_ascii_case("auto")) {
                        None
                    } else {
                        Some(flag()?)
                    };
                }
                (true, "parallel") => match d.arg.as_deref().and_then(ival) {
                    Some(n) if (0..=1024).contains(&n) => nworkers = n,
                    Some(_) => {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "parallel workers for vacuum must be between 0 and 1024",
                            ),
                            d.location,
                        ));
                    }
                    _ => {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "parallel option requires a value between 0 and 1024",
                            ),
                            d.location,
                        ));
                    }
                },
                (_, o) => {
                    return Err(with_pos(
                        Error::new(
                            code::SYNTAX_ERROR,
                            format!("unrecognized {what} option \"{o}\""),
                        ),
                        d.location,
                    ));
                }
            }
        }
        vacuum &= s.is_vacuumcmd;
        crate::exec::sizing::set_vacuum_truncate(truncate);
        crate::exec::sizing::set_vacuum_index_cleanup(index_cleanup);
        crate::exec::sizing::set_vacuum_skip(freeze, skip_pages);
        if full && nworkers > 0 {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "VACUUM FULL cannot be performed in parallel",
            ));
        }
        if ring_size.is_some() && full && !analyze {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "BUFFER_USAGE_LIMIT cannot be specified for VACUUM FULL",
            ));
        }
        if full && skip_pages {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "VACUUM option DISABLE_PAGE_SKIPPING cannot be used with FULL",
            ));
        }
        if full && !process_toast {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "PROCESS_TOAST required with VACUUM FULL",
            ));
        }
        let rels: Vec<&pb::VacuumRelation> = s
            .rels
            .iter()
            .filter_map(|n| match inner(n) {
                Some(NodeEnum::VacuumRelation(r)) => Some(r),
                _ => None,
            })
            .collect();
        if only_db {
            if !rels.is_empty() {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "ONLY_DATABASE_STATS cannot be specified with a list of tables",
                ));
            }
            // vac_update_datfrozenxid: the database's pg_database row, in place.
            let db = self.ctx.sess.db.oid;
            self.ctx.txn.borrow_mut().inplace_lock_catalog_row(1262, db)?;
            return Ok(what.into());
        }
        if !analyze && rels.iter().any(|r| !r.va_cols.is_empty()) {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "ANALYZE option must be specified when a column list is provided",
            ));
        }
        // The relations, each resolved and checked before any is processed.
        let mut targets: Vec<(Arc<Table>, Vec<String>, bool)> = Vec::new();
        let mut catalogs_named: Vec<(crate::catalog::system::SysTable, Vec<String>)> = Vec::new();
        let mut catalogs_vacuumed: Vec<u32> = Vec::new();
        for r in &rels {
            let Some(rv) = &r.relation else { continue };
            // expand_vacuum_rel: found under ACCESS SHARE, let go again before the relation is
            // opened (SKIP_LOCKED doesn't wait for it here either).
            let mark = self.ctx.txn.borrow().lock_mark();
            let found = match skip_locked {
                true => self.lookup(rv)?,
                false => self.open_rel_locked(rv, super::table::lockmode::ACCESS_SHARE)?,
            };
            self.ctx.txn.borrow_mut().release_locks_since(mark);
            let t = match found {
                // A foreign table isn't vacuumed; its wrapper would analyze it.
                Some(Relation::Table(t)) if t.is_foreign() => {
                    if vacuum {
                        let msg = format!(
                            "skipping \"{}\" --- cannot vacuum non-tables or special system tables",
                            rv.relname
                        );
                        self.ctx.notice(crate::session::warning(code::WARNING, msg));
                    }
                    // (A skipped VACUUM skips its ANALYZE too.)
                    if !analyze || vacuum {
                        continue;
                    }
                    if let Some(e) = self.cat.fdw_routine_error(&t) {
                        return Err(e);
                    }
                    // postgres_fdw samples the remote table (and sets its pg_class counts).
                    if crate::ext::postgres_fdw::scan::is_postgres_fdw(&self.cat, &t) {
                        self.as_owner(t.owner, |d| d.analyze_columns(&t, &[], false))?;
                        self.save()?;
                    }
                    // file_fdw's AnalyzeForeignTable runs with the relations below.
                    if !crate::ext::file_fdw::is_file_table(&self.cat, &t) {
                        continue;
                    }
                    t
                }
                Some(Relation::Table(t)) => t,
                Some(Relation::View(v)) if v.materialized => match &v.storage {
                    Some(st) => st.clone(),
                    None => continue,
                },
                Some(_) => {
                    let verb = if vacuum { "vacuum" } else { "analyze" };
                    let msg = format!(
                        "skipping \"{}\" --- cannot {verb} non-tables or special system tables",
                        rv.relname
                    );
                    self.ctx.notice(crate::session::warning(code::WARNING, msg));
                    continue;
                }
                // A system catalog: analyzed from the rows it shows (below), for its owner (a
                // superuser) or pg_maintain.
                None if crate::catalog::system::SysTable::lookup(
                    Self::rv_schema(rv),
                    &rv.relname,
                    self.search_path(),
                )
                .is_some() =>
                {
                    if !self.is_superuser()
                        && !self.cat.has_privs_of_role(
                            self.me(),
                            crate::catalog::acl::PG_MAINTAIN,
                            self.db_owner(),
                        )
                    {
                        let verb = if vacuum { "vacuum" } else { "analyze" };
                        self.ctx.notice(crate::session::warning(
                            code::INSUFFICIENT_PRIVILEGE,
                            format!("permission denied to {verb} \"{}\", skipping it", rv.relname),
                        ));
                        continue;
                    }
                    let st = crate::catalog::system::SysTable::lookup(Self::rv_schema(rv), &rv.relname, self.search_path())
                        .expect("found above");
                    let cols: Vec<String> = r.va_cols.iter().filter_map(sval).map(str::to_string).collect();
                    for (i, c) in cols.iter().enumerate() {
                        if !st.columns().iter().any(|(n, _)| n == c) || cols[..i].contains(c) {
                            let what = if cols[..i].contains(c) { "appears more than once" } else { "does not exist" };
                            return Err(Error::new(
                                if cols[..i].contains(c) { code::DUPLICATE_COLUMN } else { code::UNDEFINED_COLUMN },
                                format!("column \"{c}\" of relation \"{}\" {what}", st.name()),
                            ));
                        }
                    }
                    if vacuum && !st.is_view() {
                        catalogs_vacuumed.push(st.oid());
                    }
                    if analyze && !st.is_view() {
                        catalogs_named.push((st, cols));
                    }
                    continue;
                }
                None => {
                    return Err(crate::catalog::no_such_relation(
                        Self::rv_schema(rv),
                        &rv.relname,
                    ));
                }
            };
            let cols: Vec<&str> = r.va_cols.iter().filter_map(sval).collect();
            for (i, c) in cols.iter().enumerate() {
                if t.column_index(c).is_none_or(|j| t.columns[j].dropped) {
                    return Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{c}\" of relation \"{}\" does not exist", t.name),
                    ));
                }
                if cols[..i].contains(c) {
                    return Err(Error::new(
                        code::DUPLICATE_COLUMN,
                        format!(
                            "column \"{c}\" of relation \"{}\" appears more than once",
                            t.name
                        ),
                    ));
                }
            }
            if !self.may_maintain(t.oid) {
                let verb = if vacuum { "vacuum" } else { "analyze" };
                self.ctx.notice(crate::session::warning(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied to {verb} \"{}\", skipping it", t.name),
                ));
                // (expand_vacuum_rel: a partitioned table's partitions are each taken
                // on their own all the same.)
                if t.partkey.is_some() && rv.inh {
                    for o in self.cat.inheritors(t.oid).into_iter().skip(1) {
                        if let Some(c) = self.cat.tables.get(&o).cloned() {
                            if !self.may_maintain(c.oid) {
                                self.ctx.notice(crate::session::warning(
                                    code::INSUFFICIENT_PRIVILEGE,
                                    format!("permission denied to {verb} \"{}\", skipping it", c.name),
                                ));
                                continue;
                            }
                            targets.push((c, cols.iter().map(|c| c.to_string()).collect(), false));
                        }
                    }
                }
                continue;
            }
            targets.push((t, cols.iter().map(|c| c.to_string()).collect(), rv.inh));
        }
        if rels.is_empty() {
            let temp = self.ctx.sess.temp_schema();
            let mine = self.cat.schema_unchecked(&temp).map(|s| s.oid);
            let mut all: Vec<Arc<Table>> = self
                .cat
                .tables
                .values()
                .filter(|t| (!t.temporary || Some(t.schema) == mine) && !t.is_foreign())
                .cloned()
                .collect();
            all.extend(self.cat.views.values().filter_map(|v| v.storage.clone()));
            targets = all
                .into_iter()
                .filter(|t| self.may_maintain(t.oid))
                .map(|t| (t, Vec::new(), false))
                .collect();
        }
        // (vacuum_get_cutoffs: FREEZE makes it aggressive, so does DISABLE_PAGE_SKIPPING.)
        let aggressive = freeze || skip_pages;
        let mut analyzed = Vec::new();
        let own_xacts =
            vacuum || super::TOP_LEVEL.with(|t| t.get()) == Some(false);
        let mut mark: Option<usize> = None;
        // vacuum()'s use_own_xacts, by which each relation is a virtual transaction id of its
        // own: VACUUM, or ANALYZE outside a transaction block of more than one relation (a
        // partitioned table's partitions count).
        let rel_count: usize = targets
            .iter()
            .map(|(t, _, recurse)| if *recurse && t.partkey.is_some() { self.cat.inheritors(t.oid).len().max(1) } else { 1 })
            .sum();
        // (A database-wide one also processes the system catalogs, PostgreSQL 18.6's 68
        // tables, 39 with a TOAST table, when the role may: each a transaction of its own.)
        let catalogs = if rels.is_empty() && self.may_maintain(1259) { (68, 39) } else { (0, 0) };
        let own_vxids = vacuum || (own_xacts && rel_count + catalogs.0 > 1);
        for (t, cols, recurse) in targets {
            if vacuum && !recurse && t.partkey.is_some() && !rels.is_empty() {
                self.ctx.notice(crate::session::warning(
                    code::WARNING,
                    format!(
                        "VACUUM ONLY of partitioned table \"{}\" has no effect",
                        t.name
                    ),
                ));
            }
            // Every table in the inheritance tree, unless ONLY.
            let tree: Vec<Arc<Table>> = if recurse && self.cat.tables.contains_key(&t.oid) {
                self.cat
                    .inheritors(t.oid)
                    .iter()
                    .filter_map(|o| self.cat.tables.get(o).cloned())
                    .collect()
            } else {
                vec![t.clone()]
            };
            for r in tree {
                // Each relation in a transaction of its own (vacuum's use_own_xacts: VACUUM,
                // and ANALYZE outside a transaction block): the locks one took are gone
                // before the next is processed.
                if own_xacts && let Some(m) = mark.take() {
                    self.ctx.txn.borrow_mut().release_locks_since(m);
                }
                // (Each one's transaction is a new virtual transaction id: vacuum_rel's,
                // then its TOAST table's, then analyze_rel's.)
                if own_vxids {
                    let toast = vacuum && !full && process_toast && r.toast != 0;
                    let n = usize::from(vacuum) + usize::from(toast) + usize::from(vacuum && analyze);
                    for _ in 0..n.max(1) {
                        self.ctx.sess.proc.next_transaction();
                    }
                }
                mark = Some(self.ctx.txn.borrow().lock_mark());
                // A foreign child is sampled by its wrapper.
                if r.is_foreign() {
                    if analyze && let Some(e) = self.cat.fdw_routine_error(&r) {
                        return Err(e);
                    }
                    if analyze && !vacuum && crate::ext::file_fdw::is_program_table(&self.cat, &r) {
                        // analyze_rel: the wrapper declined.
                        if r.oid == t.oid {
                            self.ctx.notice(crate::session::warning(
                                code::WARNING,
                                format!("skipping \"{}\" --- cannot analyze this foreign table", r.name),
                            ));
                        }
                        continue;
                    }
                    if analyze && !vacuum && crate::ext::file_fdw::is_file_table(&self.cat, &r) {
                        self.as_owner(r.owner, |d| d.analyze_columns(&r, &cols, false))?;
                        // fileAnalyzeForeignTable: the file's pages, the rows it has.
                        let tuples = crate::ext::file_fdw::read_all(&r, self.ctx)?.len() as f64;
                        let pages = crate::ext::file_fdw::estimate(&r, 0, self.ctx).map_or(1.0, |s| s.pages);
                        self.cat.relstats.insert(
                            r.oid,
                            RelStats {
                                pages: pages as i32,
                                tuples,
                                allvisible: 0,
                                allfrozen: 0,
                            },
                        );
                        analyzed.push(r.oid);
                    }
                    continue;
                }
                if r.oid != t.oid && !self.may_maintain(r.oid) {
                    let verb = if vacuum { "vacuum" } else { "analyze" };
                    self.ctx.notice(crate::session::warning(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!("permission denied to {verb} \"{}\", skipping it", r.name),
                    ));
                    continue;
                }
                // vacuum_open_relation: SHARE UPDATE EXCLUSIVE (VACUUM FULL: ACCESS
                // EXCLUSIVE), or skipped when SKIP_LOCKED finds it taken; a relation named in
                // the command and dropped while we waited is skipped with a warning.
                let named = r.oid == t.oid && !rels.is_empty();
                let verb = if vacuum { "vacuum" } else { "analyze" };
                let mode = if vacuum && full {
                    super::table::lockmode::ACCESS_EXCLUSIVE
                } else {
                    super::table::lockmode::SHARE_UPDATE_EXCLUSIVE
                };
                // (A plain VACUUM is PROC_IN_VACUUM from before it waits for the lock to the
                // relation's end: others' WaitForOlderSnapshots don't wait for it, as for a safe
                // concurrent index build, the set `Xids::set_safe_ic` keeps. A VACUUM queued
                // behind a concurrent build's session lock would deadlock with it otherwise.)
                // (PROC_IN_VACUUM: others' WaitForOlderSnapshots skip it.)
                let _in_vacuum = super::SafeIc::mark(self, vacuum && !full);
                if skip_locked {
                    if !self.try_lock(r.oid, mode)? {
                        if named {
                            self.ctx.notice(crate::session::warning(
                                code::LOCK_NOT_AVAILABLE,
                                format!("skipping {verb} of \"{}\" --- lock not available", r.name),
                            ));
                        }
                        continue;
                    }
                } else if !self.note_lock_ok(r.oid, mode)? {
                    // vacuum_open_relation: a relation dropped while its lock was waited for is
                    // skipped, with a warning where the command named it.
                    if named {
                        self.ctx.notice(crate::session::warning(
                            code::UNDEFINED_TABLE,
                            format!("skipping {verb} of \"{}\" --- relation no longer exists", r.name),
                        ));
                    }
                    continue;
                }
                // ANALYZE of a parent samples its children (acquire_inherited_sample_rows,
                // their locks taken without SKIP_LOCKED).
                if analyze && (r.partkey.is_some() || !self.cat.children(r.oid).is_empty()) {
                    for c in self.cat.inheritors(r.oid).into_iter().skip(1) {
                        self.note_lock(c, super::table::lockmode::ACCESS_SHARE)?;
                    }
                }
                self.refresh_catalog()?;
                let r = match self.cat.tables.get(&r.oid).cloned() {
                    Some(r) => r,
                    None if self.cat.views.values().any(|v| v.storage.as_ref().is_some_and(|s| s.oid == r.oid)) => r,
                    None => {
                        if named {
                            self.ctx.notice(crate::session::warning(
                                code::UNDEFINED_TABLE,
                                format!("skipping {verb} of \"{}\" --- relation no longer exists", r.name),
                            ));
                        }
                        continue;
                    }
                };
                // (vacuum_rel, do_analyze_rel.)
                self.as_owner(r.owner, |d| -> Result<()> {
                    // (do_analyze_rel's vac_open_indexes.)
                    if analyze && !vacuum {
                        for i in r.indexes.iter().chain(&r.pkey_index) {
                            d.note_lock(*i, super::table::lockmode::ACCESS_SHARE)?;
                        }
                    }
                    if r.partkey.is_none() {
                        // (dead_items_alloc: a temporary table with two indexes or more isn't
                        // vacuumed in parallel.)
                        if vacuum
                            && !full
                            && nworkers > 0
                            && r.temporary
                            && r.indexes.len() + usize::from(r.pkey_index.is_some()) > 1
                        {
                            d.ctx.notice(crate::session::warning(
                                code::WARNING,
                                format!(
                                    "disabling parallel option of vacuum on \"{}\" --- cannot vacuum temporary tables in parallel",
                                    r.name
                                ),
                            ));
                        }
                        // VACUUM FULL rewrites the table and rebuilds its indexes.
                        let started = std::time::Instant::now();
                        let ms = |s: std::time::Instant| s.elapsed().as_secs_f64() * 1000.0;
                        if vacuum && full {
                            // (Its indexes' rebuilds report no CREATE INDEX progress.)
                            let sess = d.ctx.sess;
                            let _progress = super::idxprogress::command(&sess.index_progress, 0);
                            // PROCESS_MAIN false: only the TOAST table gets new files.
                            if process_main {
                                // (copy_table_data's report: what it left out and kept of the
                                // old heap, and its pages.)
                                let before = if verbose {
                                    d.send_rewrite_start(&r, None);
                                    let pages = match crate::exec::sizing::heap_blocks(&r, d.ctx)? {
                                        Some(b) => b as i64,
                                        None => d.cat.relstats.get(&r.oid).map_or(0, |s| s.pages.max(0) as i64),
                                    };
                                    Some((pages, crate::exec::sizing::dead_counts(&r, d.ctx)?, super::vacreport::Began::now()))
                                } else {
                                    None
                                };
                                d.ctx.txn.borrow().ssi_rewritten(r.oid);
                                let native = d.native_files(&r);
                                let kept = d.measure_rewritten(&r, None)?;
                                if let Some((pages, dead, began)) = before {
                                    d.send_rewrite_end(&r, pages, dead, kept, &began);
                                }
                                d.rebuild_vacuum_indexes(&r, native)?;
                                d.rebuild_invalid_indexes(&r, false)?;
                                crate::exec::pgstat::io_rewrite(d.ctx, r.oid);
                            } else if process_toast && r.toast != 0 {
                                d.cat.new_filenode(r.toast);
                                d.cat.new_filenode(r.toast + 1);
                            }
                        } else {
                            // PROCESS_MAIN false: only the TOAST table is vacuumed.
                            let mut live = None;
                            // pg_stat_progress_vacuum: scanning the heap, then final cleanup.
                            let progress = d.ctx.sess.progress.clone();
                            let _ended = vacuum.then(|| {
                                progress.start(crate::session::state::Progress::VACUUM, r.oid);
                                progress.set(0, 1);
                                let pages = d.cat.relstats.get(&r.oid).map_or(0, |s| s.pages.max(0));
                                progress.set(1, pages as i64);
                                let indexes = r.indexes.len() + usize::from(r.pkey_index.is_some());
                                progress.set(8, indexes as i64);
                                super::analyze::ProgressEnd(&progress)
                            });
                            // (Old enough by its relfrozenxid or relminmxid: aggressive too.)
                            let aggressive = aggressive || (vacuum && d.aged(&r));
                            crate::exec::sizing::set_vacuum_skip_aggressive(freeze, skip_pages, aggressive);
                            let report = (verbose && vacuum).then(|| {
                                let schema = d.cat.schema_name(r.schema).to_string();
                                if process_main {
                                    d.vacuuming_info(&schema, &r.name, aggressive);
                                }
                                (schema, super::vacreport::Began::now())
                            });
                            d.vacuumed = None;
                            if vacuum && process_main {
                                d.vacuum_am_indexes(&r)?;
                            }
                            if process_main || !vacuum {
                                live = Some(d.measure(&r, vacuum)?);
                            }
                            // (The table's store files holding dead entries a compaction marked,
                            // `Store::mark_dead`, aren't written again here: those entries are
                            // unreadable already, and their space goes back with the next compaction
                            // meeting the file or the store's reclaim on pressure or idleness, as
                            // PostgreSQL's VACUUM leaves its freed space in the table's pages.)
                            // lazy_truncate_heap's AccessExclusiveLock is WAL-logged for hot
                            // standbys (LogAccessExclusiveLock), which gives the VACUUM's
                            // transaction an id: btree pages it deleted are recyclable once it
                            // is past.
                            let truncated = d.vacuumed.as_ref().is_some_and(|(oid, m, t)| {
                                *oid == r.oid
                                    && (m.heap.pages < m.heap.rel_pages
                                        || t.as_ref().is_some_and(|t| t.heap.pages < t.heap.rel_pages))
                            });
                            if vacuum {
                                progress.set(0, 6);
                            }
                            if vacuum {
                                // vac_update_relstats: the table's pg_class row, in place.
                                d.ctx.txn.borrow_mut().inplace_lock_catalog_row(1259, r.oid)?;
                                let first = crate::txn::xids::FIRST_NORMAL_XID;
                                let frozen = |d: &Ddl, oid: u32| d.cat.frozen_xids.get(&oid).copied().unwrap_or(first);
                                let frozen_before = (frozen(d, r.oid), frozen(d, r.toast));
                                let cutoff = d.recent_xmin();
                                d.advance_frozen_xid(&r, freeze, process_main, process_toast)?;
                                let minmxid = d.advance_min_mxid(&r, process_main, process_toast);
                                // (Given after the cutoffs it took at its start.)
                                if truncated {
                                    d.ctx.txn.borrow_mut().xid();
                                }
                                if let Some((schema, began)) = report {
                                    let advanced = |d: &Ddl, oid: u32, old: u64| {
                                        let new = frozen(d, oid);
                                        (new > old).then_some((old, new))
                                    };
                                    let delay = progress.params[10].load(std::sync::atomic::Ordering::Relaxed);
                                    let (main, toast) = match d.vacuumed.take() {
                                        Some((oid, m, t)) if oid == r.oid => (Some(m), t),
                                        _ => (None, None),
                                    };
                                    if process_main {
                                        let f = advanced(d, r.oid, frozen_before.0);
                                        d.vacuumed_info(r.oid, &schema, &r.name, main.as_ref(), cutoff, f, minmxid.0, delay, &began);
                                    }
                                    if process_toast && r.toast != 0 {
                                        let name = r.toast_relname(false);
                                        d.vacuuming_info("pg_toast", &name, aggressive);
                                        let f = advanced(d, r.toast, frozen_before.1);
                                        let began = super::vacreport::Began::now();
                                        d.vacuumed_info(r.toast, "pg_toast", &name, toast.as_ref(), cutoff, f, minmxid.1, 0, &began);
                                    }
                                }
                                // pgstat_report_vacuum, of the table and of its TOAST table.
                                if let Some(live) = live {
                                    let pages = crate::exec::sizing::modelled_blocks(r.oid, d.ctx)
                                        .unwrap_or(0) as i64;
                                    crate::exec::pgstat::count_io(d.ctx, "relation", "vacuum", "reads", pages.max(1));
                                    crate::exec::pgstat::count_io(d.ctx, "relation", "vacuum", "reuses", 1);
                                    crate::exec::pgstat::report_vacuum(d.ctx, r.oid, live as i64, crate::exec::sizing::take_vacuum_kept(r.oid, &d.ctx.sess.db), ms(started));
                                }
                                if process_toast && r.toast != 0 {
                                    crate::exec::pgstat::report_vacuum(d.ctx, r.toast, 0, 0, 0.0);
                                }
                            }
                        }
                        if analyze {
                            let started = std::time::Instant::now();
                            let began = verbose.then(|| {
                                d.analyzing_info(&r, false);
                                super::vacreport::Began::now()
                            });
                            let read = d.analyze_columns(&r, &cols, false)?;
                            let live = match read {
                                Some(n) => n,
                                None => d.count_rows(&r)?,
                            } as i64;
                            // acquire_sample_rows' deadrows: the dead and recently dead versions
                            // and dead line pointers in the heap model (the whole table, as a full
                            // sample reads it).
                            // (A table too big to model: what pg_stat counts dead.)
                            let dead = crate::exec::sizing::analyze_dead_rows(r.oid, d.ctx)?
                                .map_or_else(|| crate::exec::pgstat::dead_now(d.ctx, r.oid), |d| d as i64);
                            if let Some(began) = began {
                                let targrows = d.targrows;
                                d.sample_info(&r, targrows, Some(live as u64))?;
                                d.analyzed_info(&r, &began);
                            }
                            crate::exec::pgstat::report_analyze(
                                d.ctx,
                                r.oid,
                                live,
                                dead,
                                cols.is_empty(),
                                false,
                                ms(started),
                            );
                        }
                    }
                    if !analyze {
                        return Ok(());
                    }
                    analyzed.push(r.oid);
                    // An inheritance parent without children any more: relhassubclass goes
                    // (acquire_inherited_sample_rows finds none).
                    let had_children = d.cat.class_has_subclass.contains(&r.oid);
                    if d.cat.children(r.oid).is_empty() {
                        d.cat.class_has_subclass.remove(&r.oid);
                    }
                    // Statistics over the whole tree below a partitioned table or a parent.
                    let tree = r.partkey.is_some() || !d.cat.children(r.oid).is_empty();
                    if verbose && (tree && !d.cat.children(r.oid).is_empty() || had_children && r.partkey.is_none()) {
                        d.analyzing_info(&r, true);
                        let began = super::vacreport::Began::now();
                        if tree {
                            d.analyze_columns(&r, &cols, true)?;
                        }
                        d.inherited_sample_info(&r)?;
                        d.analyzed_info(&r, &began);
                    } else if tree {
                        d.analyze_columns(&r, &cols, true)?;
                    }
                    if r.partkey.is_some() {
                        crate::exec::pgstat::report_analyze(d.ctx, r.oid, 0, 0, cols.is_empty(), true, 0.0);
                        let mut tuples = 0.0;
                        for leaf in d.cat.leaves(r.oid) {
                            tuples += d.count_rows(&leaf)? as f64;
                        }
                        d.cat.relstats.insert(
                            r.oid,
                            RelStats {
                                pages: -1,
                                tuples,
                                allvisible: 0,
                                allfrozen: 0,
                            },
                        );
                    }
                    Ok(())
                })?;
            }
        }
        // The system catalogs named, or every one in a database-wide ANALYZE the role may
        // run on them: their statistics from the rows they show and their pg_class counts.
        if analyze {
            let all = catalogs.0 > 0;
            let named = std::mem::take(&mut catalogs_named);
            let list: Vec<(crate::catalog::system::SysTable, Vec<String>)> = if all {
                crate::catalog::system::SysTable::all()
                    .filter(|st| !st.is_view() && crate::catalog::system::SysTable::by_oid(st.oid()) == Some(*st))
                    .map(|st| (st, Vec::new()))
                    .collect()
            } else {
                named
            };
            for (st, cols) in list {
                self.analyze_catalog(st, &cols)?;
                analyzed.push(st.oid());
            }
        }
        // VACUUM updates pg_class in place, taking no transaction id; so does ANALYZE unless
        // it stores statistics (it found rows).
        // (Then vac_update_datfrozenxid updates the database's pg_database row in place,
        // waiting for a transaction updating it: a GRANT on the database.)
        if vacuum {
            self.catalogs_vacuumed(&catalogs_vacuumed, catalogs.0 > 0);
        }
        if vacuum && !skip_db {
            let db = self.ctx.sess.db.oid;
            self.ctx.txn.borrow_mut().inplace_lock_catalog_row(1262, db)?;
            self.update_datminmxid(catalogs.0 > 0)?;
        }
        // (vacuum()'s closing StartTransactionCommand.)
        if own_vxids {
            let toast = if vacuum && !full && process_toast { catalogs.1 } else { 0 };
            let per = usize::from(vacuum) + usize::from(analyze);
            for _ in 0..catalogs.0 * per + toast + 1 {
                self.ctx.sess.proc.next_transaction();
            }
        }
        let stored = analyzed
            .iter()
            .any(|o| self.cat.colstats.get(o).is_some_and(|s| !s.is_empty()));
        if !full && !stored {
            self.save_inplace()?;
        } else {
            self.save()?;
        }
        Ok(what.into())
    }

    /// VacuumCostActive's setup at the start of vacuum(): autovacuum's delay and limit in
    /// a worker (autovacuum_vacuum_cost_delay / _limit, -1 for vacuum_cost_*), else
    /// vacuum_cost_delay / _limit.
    fn start_vacuum_cost(&self) {
        let st = self.ctx.sess.settings.borrow();
        let real = |n: &str| st.get_str(n).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let (mut delay, mut limit) = (real("vacuum_cost_delay"), st.int("vacuum_cost_limit"));
        if self.ctx.sess.autovacuum.get() {
            let d = real("autovacuum_vacuum_cost_delay");
            if d >= 0.0 {
                delay = d;
            }
            let l = st.int("autovacuum_vacuum_cost_limit");
            if l > 0 {
                limit = l;
            }
        }
        let timed = st.bool("track_cost_delay_timing");
        self.ctx.sess.vacuum_cost.set((0, delay, limit.max(1), st.int("vacuum_cost_page_hit"), timed));
    }

    /// vacuum_delay_point after `pages` pages read (each a buffer hit: the engine's pages
    /// are in memory): past the cost limit, sleep delay × balance / limit (at most 4 ×
    /// delay) and start over. A cancel ends the wait.
    pub(super) fn vacuum_delay_point(&self, pages: i64) -> Result<()> {
        let sess = self.ctx.sess;
        let (balance, delay, limit, hit, timed) = sess.vacuum_cost.get();
        if delay <= 0.0 || !sess.in_vacuum.get() {
            return Ok(());
        }
        let balance = balance + pages * hit;
        if balance < limit {
            sess.vacuum_cost.set((balance, delay, limit, hit, timed));
            return Ok(());
        }
        sess.vacuum_cost.set((0, delay, limit, hit, timed));
        let ms = (delay * balance as f64 / limit as f64).min(delay * 4.0);
        let started = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_secs_f64(ms / 1000.0));
        if timed {
            // (delay_time: the VACUUM's parameter 10, the ANALYZE's 8, in nanoseconds.)
            let i = if sess.progress.command.load(std::sync::atomic::Ordering::Relaxed) == crate::session::state::Progress::VACUUM { 10 } else { 8 };
            sess.progress.params[i].fetch_add(started.elapsed().as_nanos() as i64, std::sync::atomic::Ordering::Relaxed);
        }
        self.ctx.check()
    }

    /// VACUUM's new relfrozenxid: OldestXmin, held back by the oldest xmin of a row not yet
    /// frozen (those older than the current relfrozenxid are; FREEZE freezes them all). It
    /// never goes back. The TOAST table's is held back the same way by the rows with values
    /// stored out of line (their chunks have the row's xmin). PROCESS_MAIN / PROCESS_TOAST
    /// false leave the heap's / the TOAST table's alone.
    fn advance_frozen_xid(
        &mut self,
        t: &Table,
        freeze: bool,
        main: bool,
        toast: bool,
    ) -> Result<()> {
        // (A VACUUM that skipped an all-visible page not all-frozen can't know that page's
        // oldest xmin: it leaves relfrozenxid as it was, skippedallvis.)
        let skipped = self.vacuumed.as_ref().filter(|v| v.0 == t.oid).map_or((false, false), |v| {
            (v.1.heap.skipped_all_visible, v.2.as_ref().is_some_and(|r| r.heap.skipped_all_visible))
        });
        let main = main && !skipped.0;
        let oldest = self.recent_xmin();
        let first = crate::txn::xids::FIRST_NORMAL_XID;
        let old = self.cat.frozen_xids.get(&t.oid).copied().unwrap_or(first);
        let toast = toast && t.toast != 0 && !skipped.1;
        let old_toast = self.cat.frozen_xids.get(&t.toast).copied().unwrap_or(first);
        let (mut new, mut new_toast) = (oldest, oldest);
        // (Pages a version's xmax made the VACUUM freeze: their rows' xmins are frozen.)
        let frozen_blocks: std::collections::HashSet<u32> = (self.vacuumed.as_ref())
            .filter(|v| v.0 == t.oid)
            .map(|v| v.1.heap.frozen_blocks.iter().copied().collect())
            .unwrap_or_default();
        let measured = self.measured_xmin.take().filter(|m| m.0 == t.oid && m.1 == old && frozen_blocks.is_empty());
        let measured_toast = measured.and_then(|m| m.3).filter(|m| m.0 == old_toast).map(|m| m.1);
        // (The xmins kept of a table nothing changed in since: `txn::unchanged`.)
        let db = self.ctx.sess.db.clone();
        let kept = db
            .unchanged
            .valid(&db.store, t.oid)
            .filter(|m| m.ts <= self.ctx.txn.borrow().snapshot_ts() && !(toast && m.may_toast) && frozen_blocks.is_empty())
            .and_then(|m| m.oldest_xmin(old));
        if !freeze && let Some((_, _, m, _)) = measured && (!toast || measured_toast.is_some()) {
            // (Seen by the measure's pass over the rows.)
            new = new.min(m);
            new_toast = new_toast.min(measured_toast.unwrap_or(u64::MAX));
        } else if !freeze && let Some(m) = kept {
            // (No row has values out of line: the TOAST table has no xmin to hold back.)
            new = new.min(m);
            crate::txn::unchanged::XMIN_SKIPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else if !freeze {
            let start = crate::storage::keys::index_prefix(t.oid, 0);
            let end = crate::storage::keys::prefix_end(&start);
            let snap = self.ctx.txn.borrow().snapshot_ts();
            // Only row headers and values matter here. TxnScan still resolves
            // external values and merges any writes from this transaction.
            let mut scan = self.ctx.txn.borrow().scan(&start, &end);
            let none = std::collections::HashSet::new();
            let (mut rows, mut xmins, mut external) = (0usize, (u64::MAX, 0u64), false);
            let types: Vec<_> = t.columns.iter().map(|c| c.ty.clone()).collect();
            let nulled: Vec<_> = t.columns.iter().map(|c| c.virtual_gen || c.dropped).collect();
            let mut batch = crate::storage::batch::RowBatch::default();
            loop {
                batch.clear();
                scan.fill_values(&mut batch, 256)?;
                if batch.is_empty() {
                    break;
                }
                rows += batch.len();
                for i in 0..batch.len() {
                    let (v, _) = batch.value_in(i);
                    let (x, tid, data) = crate::exec::scan::split_header_tid(v)?;
                    xmins = (xmins.0.min(x), xmins.1.max(x));
                    // (Values out of line, or a row big enough that its values could be.)
                    external |= crate::storage::toast::has_external(v) || v.len() > crate::exec::sizing::TOAST_THRESHOLD;
                    if main && x >= old && x < new && !tid.is_some_and(|(b, _)| frozen_blocks.contains(&b)) {
                        new = x;
                    }
                    // As in layout, a tuple at or below the threshold needs
                    // no TOAST storage. Decode larger or unsized rows in full.
                    if toast && x >= old_toast && x < new_toast
                        && crate::storage::row::stored_tuple_len(data, &types, &nulled)
                            .is_none_or(|n| n > crate::exec::sizing::TOAST_THRESHOLD)
                    {
                        let row = crate::exec::scan::decode_table_row(t, v)?;
                        if !crate::exec::sizing::layout(t, &row, self.ctx, &none).1.is_empty() {
                            new_toast = x;
                        }
                    }
                }
            }
            // (The xmins kept for the next VACUUM while nothing changes; not its heap's
            // numbers: a layout no measure has, so `unchanged_measure` doesn't take them.)
            let m = crate::txn::unchanged::Measured { ts: snap, armed: 0, from_load: false, layout: 0, rows, live: 0, xmin: xmins, may_toast: external };
            db.unchanged.keep(&db.store, t.oid, m);
        }
        if main {
            self.cat.frozen_xids.insert(t.oid, new.max(old));
        }
        if toast {
            self.cat.frozen_xids.insert(t.toast, new_toast.max(old_toast));
        }
        Ok(())
    }

    /// vacuum_get_cutoffs' table ages: a relfrozenxid at or before the next xid less
    /// vacuum_freeze_table_age, or a relminmxid at or before the next multi less
    /// vacuum_multixact_freeze_table_age (each at most 0.95 of its autovacuum max age), makes
    /// the VACUUM aggressive.
    fn aged(&self, t: &Table) -> bool {
        use crate::txn::multixact::FIRST_MULTI;
        let first = crate::txn::xids::FIRST_NORMAL_XID as u32;
        let (xage, mage) = {
            let s = self.ctx.sess.settings.borrow();
            let age = |n: &str, max: &str| s.int(n).min((s.int(max) as f64 * 0.95) as i64).max(0) as u32;
            (age("vacuum_freeze_table_age", "autovacuum_freeze_max_age"), age("vacuum_multixact_freeze_table_age", "autovacuum_multixact_freeze_max_age"))
        };
        // (TransactionIdPrecedesOrEquals / MultiXactIdPrecedesOrEquals: wraparound order.)
        let at_or_before = |a: u32, b: u32| (a.wrapping_sub(b) as i32) <= 0;
        let db = &self.ctx.sess.db;
        let xlimit = match (db.xids().next() as u32).wrapping_sub(xage) {
            l if l < first => first,
            l => l,
        };
        let frozen = self.cat.frozen_xids.get(&t.oid).map_or(first, |x| *x as u32);
        let mlimit = match db.multis.lock().next.wrapping_sub(mage) {
            l if l < FIRST_MULTI => FIRST_MULTI,
            l => l,
        };
        let minmxid = self.cat.min_mxids.get(&t.oid).map_or(FIRST_MULTI, |m| *m as u32);
        at_or_before(frozen, xlimit) || at_or_before(minmxid, mlimit)
    }

    /// vac_update_relstats' relminmxid: the oldest MultiXactId the VACUUM left in a version's
    /// xmax, else OldestMxact (`heapsim::VacuumResult::min_multi`), when it read every page
    /// it couldn't know all frozen; it never goes back. The (old, new) values of the heap's
    /// and the TOAST table's, where they advanced.
    fn advance_min_mxid(&mut self, t: &Table, main: bool, toast: bool) -> (super::vacreport::FrozenXid, super::vacreport::FrozenXid) {
        use crate::txn::multixact::{FIRST_MULTI, precedes};
        let toast = toast && t.toast != 0;
        let found = |r: &crate::catalog::heapsim::VacuumResult| (!r.skipped_all_visible).then_some(r.min_multi).flatten();
        let (heap, toasted) = match self.vacuumed.as_ref().filter(|v| v.0 == t.oid) {
            Some((_, m, tv)) => (main.then(|| found(&m.heap)).flatten(), toast.then(|| tv.as_ref().and_then(|v| found(&v.heap))).flatten()),
            // (A table not modelled: the multis its kept locks name hold it back,
            // `sizing::estlocks`.)
            None => {
                let o = self.oldest_mxact();
                let held = crate::exec::sizing::estlocks::min_multi(t.oid, &self.ctx.sess.db).filter(|m| precedes(*m, o));
                (main.then_some(held.unwrap_or(o)), toast.then_some(o))
            }
        };
        let mut set = |rel: u32, new: Option<u32>| {
            let new = new?;
            let old = self.cat.min_mxids.get(&rel).map_or(FIRST_MULTI, |m| *m as u32);
            if !precedes(old, new) {
                return None;
            }
            self.cat.min_mxids.insert(rel, new as u64);
            Some((old as u64, new as u64))
        };
        (set(t.oid, heap), set(t.toast, toasted))
    }

    /// The system catalogs a VACUUM processed (`named`, or every one in a database-wide
    /// VACUUM), with their TOAST tables: their relminmxid becomes OldestMxact (no version of
    /// theirs is locked by a multi here).
    fn catalogs_vacuumed(&mut self, named: &[u32], all: bool) {
        use crate::txn::multixact::{FIRST_MULTI, precedes};
        let rels = crate::catalog::static_rows::catalog_storage();
        let oids: Vec<u32> = if all {
            rels.iter().map(|r| r.0).collect()
        } else {
            rels.iter()
                .filter(|r| named.contains(&r.0))
                .flat_map(|r| [r.0, r.1])
                .filter(|&o| o != 0)
                .collect()
        };
        if oids.is_empty() {
            return;
        }
        let new = self.oldest_mxact();
        for &oid in &oids {
            let old = self.cat.min_mxids.get(&oid).map_or(FIRST_MULTI, |m| *m as u32);
            if precedes(old, new) {
                self.cat.min_mxids.insert(oid, new as u64);
            }
        }
        // vac_update_relstats: each catalog's pages and the live rows the scan found, every
        // page all-visible (what the planner's estimates start from after it).
        for oid in oids {
            if let Some(st) = crate::catalog::system::SysTable::by_oid(oid).filter(|t| !t.is_view()) {
                let pages = crate::sql::paths::sys_size(st, self.ctx).pages as i32;
                let tuples = crate::sql::explain::sys_live_rows(st, self.ctx);
                self.cat.relstats.insert(oid, RelStats { pages, tuples, allvisible: pages, allfrozen: pages });
            }
        }
    }

    /// vac_update_datfrozenxid's datminmxid: the oldest relminmxid of the database's tables,
    /// materialized views and TOAST tables, its catalogs' too, never going back; then
    /// vac_truncate_clog's TruncateMultiXact when it moved (`Database::truncate_multis`). A
    /// database-wide VACUUM (`all`) of a database with no multi left moves its bound on the
    /// others' multis (`MinMxid::bound`) though its own ids stay: PostgreSQL's datminmxid
    /// would be the cluster's OldestMxact.
    fn update_datminmxid(&mut self, all: bool) -> Result<()> {
        use crate::txn::multixact::{FIRST_MULTI, precedes};
        let db = self.ctx.sess.db.clone();
        let mut min = db.multis.lock().next;
        for oid in crate::catalog::system::relminmxid_rels(&self.cat) {
            let m = self.cat.min_mxids.get(&oid).map_or(FIRST_MULTI, |m| *m as u32);
            if precedes(m, min) {
                min = m;
            }
        }
        let cluster = &self.ctx.sess.cluster;
        let stored = cluster.database_min_mxid(db.oid);
        let advanced = precedes(stored.map_or(FIRST_MULTI, |m| m.multi), min);
        let none_left = all && min == db.multis.lock().next;
        if !advanced && !none_left {
            return Ok(());
        }
        let xids = db.xids();
        let (running, next_xid) = (xids.oldest_running(), xids.next());
        let m = db.multis.lock().min_mxid(min, (running < next_xid).then_some(running), next_xid);
        if !advanced && stored.is_some_and(|s| s.bound >= m.bound) {
            return Ok(());
        }
        cluster.set_database_min_mxid(db.oid, m)?;
        // (The cluster's truncation reaches every open database: another one's multis may
        // have waited for this one's.)
        for other in cluster.opened_databases() {
            if let Some(own) = cluster.database_min_mxid(other.oid) {
                other.truncate_multis(own.multi, cluster.others_min_mxid_bound(other.oid));
            }
        }
        if !cluster.opened_databases().iter().any(|o| o.oid == db.oid) {
            db.truncate_multis(m.multi, cluster.others_min_mxid_bound(db.oid));
        }
        Ok(())
    }

    /// TRUNCATE (and a matview's refill) leave a table and its indexes unmeasured.
    /// heap_truncate_one_rel's statistics: its indexes rebuilt over the empty heap
    /// (index_update_stats: the heap's reltuples 0, unless unknown, or left alone with
    /// autovacuum off for it; nothing changes without indexes).
    pub(super) fn truncated_in_place(&mut self, t: &Table) {
        let indexes: Vec<u32> = t.indexes.iter().chain(&t.pkey_index).copied().collect();
        if indexes.is_empty() {
            return;
        }
        let autovacuum_off = t.options.iter().any(|o| {
            o.split_once('=').is_some_and(|(k, v)| {
                k == "autovacuum_enabled"
                    && crate::types::text::parse_bool(v.trim_matches('\'')).is_ok_and(|b| !b)
            })
        });
        if !autovacuum_off {
            let tuples = match self.cat.relstats.get(&t.oid) {
                Some(s) if s.tuples >= 0.0 => 0.0,
                _ => -1.0,
            };
            self.cat.relstats.insert(
                t.oid,
                RelStats {
                    pages: 0,
                    tuples,
                    allvisible: 0,
                    allfrozen: 0,
                },
            );
        }
        for i in indexes {
            self.cat.relstats.remove(&i);
        }
    }

    pub(super) fn reset_stats(&mut self, t: &Table) {
        self.cat.relstats.remove(&t.oid);
        for i in t.indexes.iter().chain(&t.pkey_index) {
            self.cat.relstats.insert(
                *i,
                RelStats {
                    pages: 0,
                    tuples: -1.0,
                    allvisible: 0,
                    allfrozen: 0,
                },
            );
        }
    }

    /// Whether the current role may VACUUM / ANALYZE a relation (owner or MAINTAIN).
    fn may_maintain(&self, oid: u32) -> bool {
        let me = self.me();
        self.cat.is_superuser(me)
            || self
                .cat
                .rel_mask(oid, me, self.db_owner())
                .is_none_or(|(p, _)| p & crate::catalog::acl::MAINTAIN != 0)
    }

    /// Measure a table into pg_class as VACUUM (every page is then all-visible; btree
    /// indexes with nothing to clean up keep their stats) or ANALYZE (its indexes too)
    /// does; returns the table's tuple count.
    /// `measure_quiet`: what the modelling's evaluations of index expressions say isn't
    /// Postgres's (it doesn't compute them there).
    fn measure(&mut self, t: &Table, vacuum: bool) -> Result<f64> {
        let hold = self.ctx.sess.hold_notices();
        let quiet = self.ctx.notices.borrow().len();
        let r = self.measure_quiet(t, vacuum);
        self.ctx.notices.borrow_mut().truncate(quiet);
        drop(hold);
        r
    }

    /// VACUUM FULL runs expressions as the owner in index order. A native
    /// build already evaluates its predicate and keys during the heap scan.
    fn rebuild_vacuum_indexes(&mut self, t: &Arc<Table>, mut native: Vec<(u32, (u32, u32))>) -> Result<()> {
        let indexes = self.binder().bound_indexes(t)?;
        let blocks = crate::exec::sizing::heap_blocks_known(t, &self.cat, &self.ctx.sess.db)
            .flatten()
            .or_else(|| self.cat.relstats.get(&t.oid).map(|s| s.pages.max(0) as u32));
        for b in &indexes {
            if let Some(i) = native.iter().position(|(oid, _)| *oid == b.index.oid) {
                let (oid, old) = native.swap_remove(i);
                self.rebuild_am_index(oid, old)?;
                continue;
            }
            if b.predicate.is_none() && b.keys.iter().all(|k| matches!(k, crate::sql::expr::Expr::Col(..))) {
                continue;
            }
            let progress = super::idxprogress::IndexProgress::start(self, t, &b.index, blocks);
            progress.scanning();
            let mut n = 0u64;
            for r in self.scan_rows(t) {
                self.ctx.check()?;
                let (_, r) = r?;
                n += 1;
                progress.scanned(n);
                super::table::index_values(b, &r, self)?;
            }
            progress.scanned_all(n);
        }
        // A not-ready index has a replacement file too, but bound_indexes
        // omits it from the indexes maintained by writers.
        for (oid, old) in native {
            self.rebuild_am_index(oid, old)?;
        }
        Ok(())
    }

    fn measure_quiet(&mut self, t: &Table, vacuum: bool) -> Result<f64> {
        if vacuum {
            // (Its SP-GiST indexes' root leaf pages lose their dead tuples.)
            crate::exec::dml::spgist_vacuumed(t.oid, &self.ctx.sess.db);
        }
        // (A lazy VACUUM doesn't compute index expressions; when modelling the indexes
        // would, and that fails, the heap isn't modelled.)
        if vacuum && let Some(mut v) = crate::exec::sizing::vacuum(t, self.ctx).ok().flatten() {
            let all = v.report.heap.scanned >= v.report.heap.rel_pages;
            self.vacuumed = Some((t.oid, std::mem::take(&mut v.report), v.toast.take()));
            // The modelled heap, vacuumed: indexes it cleaned up are measured too.
            self.cat.had_triggers.remove(&t.oid);
            self.cat.relstats.insert(
                t.oid,
                RelStats {
                    pages: v.pages,
                    tuples: v.tuples,
                    allvisible: v.allvisible,
                    allfrozen: 0,
                },
            );
            // (ginvacuumcleanup counts its pages each time, the heap's tuples when all were seen.)
            let gin: Vec<u32> = t.indexes.iter().filter(|i| all && self.cat.indexes.get(i).is_some_and(|ix| ix.method == "gin" && !ix.not_ready)).copied().collect();
            for oid in gin {
                if let Some(n) = crate::exec::sizing::fork_blocks(oid, crate::exec::sizing::Fork::Main, self.ctx)? {
                    v.indexes.push((oid, n.min(i32::MAX as u64) as i32, v.tuples));
                }
            }
            for (oid, pages, tuples) in v.indexes {
                self.cat.relstats.insert(
                    oid,
                    RelStats {
                        pages,
                        tuples,
                        allvisible: 0,
                        allfrozen: 0,
                    },
                );
            }
            return Ok(v.tuples);
        }
        // (ANALYZE measures the indexes too, from the same pass over the rows.)
        // A table too big to model isn't measured by ANALYZE: its pages are the estimate kept
        // as it grew (acquire_sample_rows takes the relation's block count), and its tuples
        // and indexes are counted by the sample's own pass (`analyze_columns`,
        // `sampled_counts`), as PostgreSQL reads the table once.
        if !vacuum
            && crate::exec::sizing::is_estimated(t.oid, &self.ctx.sess.db)
            && let Some(pages) = crate::exec::sizing::heap_blocks(t, self.ctx)?
        {
            let prev = self.cat.relstats.get(&t.oid).cloned();
            let tuples = prev.as_ref().map_or(-1.0, |s| s.tuples);
            self.cat.relstats.insert(
                t.oid,
                RelStats {
                    pages: pages as i32,
                    tuples,
                    allvisible: prev.as_ref().map_or(0, |s| s.allvisible.min(pages as i32)),
                    allfrozen: prev.as_ref().map_or(0, |s| s.allfrozen),
                },
            );
            return Ok(tuples);
        }
        let m = self.measure_rows(t, (!vacuum).then_some(None))?;
        let mut pages = self.heap_pages(t, &m);
        if vacuum && m.rows == 0 && pages > 0
            && crate::exec::sizing::may_truncate_empty(t, self.ctx)
            && self.try_lock(t.oid, super::table::lockmode::ACCESS_EXCLUSIVE)?
            && let Some(report) = crate::exec::sizing::truncate_empty(t, self.ctx)
        {
            self.vacuumed = Some((t.oid, report, None));
            pages = 0;
        }
        let tuples = m.rows as f64;
        let before = self.cat.relstats.get(&t.oid).map_or(0, |s| s.allvisible);
        let modelled = if vacuum {
            crate::exec::sizing::measured(t, self.ctx).ok().flatten()
        } else {
            crate::exec::sizing::measured(t, self.ctx)?
        };
        let allvisible = match &modelled {
            Some((_, av, _)) if !vacuum => *av,
            _ if vacuum => pages - crate::exec::sizing::estimated_not_visible(t.oid, &self.ctx.sess.db).min(pages.max(0) as u32) as i32,
            _ => before.min(pages),
        };
        if vacuum {
            // relhastriggers is cleared once no triggers are left.
            self.cat.had_triggers.remove(&t.oid);
        }
        // ANALYZE keeps the all-frozen count VACUUM (or a restore) last set.
        let allfrozen = if vacuum {
            0
        } else {
            self.cat.relstats.get(&t.oid).map_or(0, |s| s.allfrozen)
        };
        self.cat.relstats.insert(
            t.oid,
            RelStats {
                pages,
                tuples,
                allvisible,
                allfrozen,
            },
        );
        if !vacuum {
            self.store_index_measures(m.indexes);
        } else if crate::exec::sizing::is_estimated(t.oid, &self.ctx.sess.db) {
            // Its btrees as their summarized leaves have them, the dead entries gone
            // (btbulkdelete; the file keeps its pages).
            let partial: Vec<u32> = t
                .indexes
                .iter()
                .copied()
                .filter(|i| self.cat.indexes.get(i).is_some_and(|ix| ix.predicate.is_some()))
                .collect();
            let ixs = crate::exec::sizing::est_btrees_vacuumed(t, &partial, tuples, &self.ctx.sess.db);
            self.store_index_measures(ixs.into_iter().map(|(i, pages, n)| (i, pages as i32, n)).collect());
        }
        Ok(tuples)
    }

    /// A rewritten table (VACUUM FULL, CLUSTER): heap and every index measured afresh,
    /// nothing all-visible yet.
    fn measure_rewritten(&mut self, t: &Table, order: Option<&[Vec<u8>]>) -> Result<f64> {
        self.measure_rewritten_laid(t, order, false, None)
    }

    /// `measure_rewritten`, the heap laid out already where `laid` (CLUSTER's rows stored with
    /// their places in it: `write_rows_clustered`).
    fn measure_rewritten_laid(&mut self, t: &Table, order: Option<&[Vec<u8>]>, laid: bool, measured: Option<RowMeasure>) -> Result<f64> {
        self.rewritten_check_xmin(t);
        let hold = self.ctx.sess.hold_notices();
        let quiet = self.ctx.notices.borrow().len();
        let r = self.measure_rewritten_quiet(t, order, laid, measured);
        self.ctx.notices.borrow_mut().truncate(quiet);
        drop(hold);
        r
    }

    fn measure_rewritten_quiet(&mut self, t: &Table, order: Option<&[Vec<u8>]>, laid: bool, measured: Option<RowMeasure>) -> Result<f64> {
        // The new heap and index files take oids (the TOAST table's contents are swapped,
        // so it keeps its oid).
        if let Some(st) = self.cat.index_table(t.oid) {
            let mut st = (*st).clone();
            self.cat.rewrite_heap(&mut st, true);
            self.ctx.txn.borrow_mut().mark_new_storage(st.oid);
            // copy_table_data freezes everything older than OldestXmin.
            let xmin = self.recent_xmin();
            self.set_frozen_xid(&st, xmin);
            self.cat.put_storage(st);
        }
        let repack = if !laid && order.is_none() && self.ctx.sess.in_vacuum.get()
            && t.has_rowid() && !t.columns.iter().any(|c| c.dropped || c.virtual_gen)
        {
            // Check the indexes the measurement will see, including
            // changes picked up when we took the table lock.
            let indexes = self.binder().bound_indexes(&Arc::new(t.clone()))?;
            crate::exec::sizing::Repack::start(t, &indexes, self.ctx)?
        } else {
            None
        };
        // (Debug builds lay a heap laid out already out again: it moves no row.)
        if repack.is_none() && (!laid || cfg!(debug_assertions)) {
            let moved = crate::exec::sizing::rewritten(t, order, self.ctx)?;
            assert!(!laid || moved == 0, "{moved} rows of {} moved by laying out again what CLUSTER laid out", t.name);
        }
        let m = match measured {
            Some(m) => {
                if cfg!(debug_assertions) {
                    assert_eq!(m, self.measure_rows(t, Some(None))?, "CLUSTER measures of {}", t.name);
                }
                m
            }
            None => self.measure_rows_from(t, Some(None), None, false, None, repack)?.expect("a measure"),
        };
        let pages = self.heap_pages(t, &m);
        let tuples = m.rows as f64;
        self.cat.relstats.insert(
            t.oid,
            RelStats {
                pages,
                tuples,
                allvisible: 0,
                allfrozen: 0,
            },
        );
        self.store_index_measures(m.indexes);
        Ok(tuples)
    }

    pub(super) fn cluster(&mut self, s: &pb::ClusterStmt) -> Result<String> {
        let mut verbose = false;
        for d in super::def_elems(&s.params) {
            match d.defname.as_str() {
                "verbose" => verbose = bool_option(d)?,
                o => {
                    return Err(with_pos(
                        Error::new(
                            code::SYNTAX_ERROR,
                            format!("unrecognized CLUSTER option \"{o}\""),
                        ),
                        d.location,
                    ));
                }
            }
        }
        let Some(rv) = &s.relation else {
            // Every table with a clustered index the current role may maintain.
            let mut all: Vec<Arc<Table>> = self.cat.tables.values().cloned().collect();
            all.extend(self.cat.views.values().filter_map(|v| v.storage.clone()));
            for t in all {
                if let Some(ix) = self.clustered_index(&t)
                    && self.may_maintain(t.oid)
                {
                    self.cluster_rel(&t, &ix, verbose)?;
                }
            }
            self.save()?;
            return Ok("CLUSTER".into());
        };
        // cluster: ACCESS EXCLUSIVE once the table is one the user may maintain.
        let takes = |r: &Relation| match r {
            Relation::Table(_) => true,
            Relation::View(v) => v.materialized,
            _ => false,
        };
        let found = self.open_locked(rv, |r| if takes(r) { super::table::lockmode::ACCESS_EXCLUSIVE } else { 0 }, |d, r| match takes(r) {
            true => d.require_rel_priv(r.oid(), crate::catalog::acl::MAINTAIN, false),
            false => Ok(()),
        })?;
        let t = match found {
            Some(Relation::Table(t)) => t,
            Some(Relation::View(v)) if v.materialized => v
                .storage
                .clone()
                .ok_or_else(|| crate::error::internal("materialized view without storage"))?,
            Some(_) => {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{}\" is not a table or materialized view", rv.relname),
                ));
            }
            // A built-in catalog's TOAST table, with its index: built in, so already in order.
            None if self.is_superuser() && builtin_toast_index(rv, &s.indexname) => {
                return Ok("CLUSTER".into());
            }
            // A system catalog (test_decoding's rewrite test clusters pg_class by its oid
            // index): its rows are generated in order, so nothing to rewrite; what
            // cluster_rel checks first still fails as it does.
            None if !rv.relname.is_empty()
                && let Some(st) = crate::catalog::system::SysTable::lookup(
                    Self::rv_schema(rv),
                    &rv.relname,
                    self.search_path(),
                )
                && !st.is_view() =>
            {
                return self.cluster_system(st, &s.indexname);
            }
            None => {
                return Err(crate::catalog::no_such_relation(
                    Self::rv_schema(rv),
                    &rv.relname,
                ));
            }
        };
        self.require_rel_priv(t.oid, crate::catalog::acl::MAINTAIN, false)?;
        self.not_others(t.schema, "cluster")?;
        let t = self.lock_to_rewrite(t.oid)?;
        let ix = if s.indexname.is_empty() {
            self.clustered_index(&t).ok_or_else(|| {
                Error::new(
                    code::UNDEFINED_OBJECT,
                    format!(
                        "there is no previously clustered index for table \"{}\"",
                        t.name
                    ),
                )
            })?
        } else {
            let ix = self.index_of(&t, &s.indexname)?;
            check_clusterable(&ix)?;
            ix
        };
        if t.partkey.is_some() {
            for leaf in self.cat.leaves(t.oid) {
                let Some(lix) = self
                    .cat
                    .table_indexes(&leaf)
                    .into_iter()
                    .find(|i| self.index_descends(i, ix.oid))
                else {
                    continue;
                };
                // (Partitions the user may not maintain are skipped.)
                if !self.may_maintain(leaf.oid) {
                    self.ctx.notice(crate::session::warning(
                        code::WARNING,
                        format!("permission denied to cluster \"{}\", skipping it", leaf.name),
                    ));
                    continue;
                }
                let leaf = self.lock_to_rewrite(leaf.oid)?;
                let Some(lix) = self.cat.indexes.get(&lix.oid).cloned() else {
                    continue;
                };
                self.cluster_rel(&leaf, &lix, verbose)?;
            }
        } else {
            self.cluster_rel(&t, &ix, verbose)?;
        }
        self.save()?;
        Ok("CLUSTER".into())
    }

    /// Whether `ix` is `root` or attached (through partitioned indexes) to it.
    fn index_descends(&self, ix: &Index, root: u32) -> bool {
        let mut cur = Some(ix.oid);
        while let Some(o) = cur {
            if o == root {
                return true;
            }
            cur = self
                .cat
                .indexes
                .get(&o)
                .map(|i| i.parent)
                .filter(|&p| p != 0);
        }
        false
    }

    /// CLUSTER of system catalog `st` (by index `index`, or none): cluster()'s and
    /// cluster_rel's checks, then nothing to rewrite (a catalog's rows are generated).
    fn cluster_system(&mut self, st: crate::catalog::system::SysTable, index: &str) -> Result<String> {
        use crate::catalog::static_rows::{oid_at, rows};
        use crate::catalog::system::SysTable;
        if !self.is_superuser()
            && !self.cat.has_privs_of_role(self.me(), crate::catalog::acl::PG_MAINTAIN, self.db_owner())
        {
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for table {}", st.name()),
            ));
        }
        let class = rows(SysTable::PgClass);
        let row = |oid: u32| class.iter().find(|r| oid_at(r, 0) == oid);
        let name_of = |r: &[Value]| match &r[1] {
            Value::Text(n) => n.to_string(),
            v => v.as_str().unwrap_or_default().to_string(),
        };
        // (The index is looked for by name in the catalog's schema first.)
        let ix = if index.is_empty() {
            None
        } else {
            let found = class.iter().find(|r| {
                oid_at(r, 2) == st.schema() && matches!(r.get(17), Some(Value::Char(b'i'))) && name_of(r) == index
            });
            Some(found.map(|r| oid_at(r, 0)).ok_or_else(|| {
                Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("index \"{index}\" for table \"{}\" does not exist", st.name()),
                )
            })?)
        };
        if row(st.oid()).is_some_and(|r| matches!(r.get(15), Some(Value::Bool(true)))) {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "cannot cluster a shared catalog"));
        }
        let Some(ix) = ix else {
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("there is no previously clustered index for table \"{}\"", st.name()),
            ));
        };
        if !rows(SysTable::PgIndex).iter().any(|r| oid_at(r, 0) == ix && oid_at(r, 1) == st.oid()) {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("\"{index}\" is not an index for table \"{}\"", st.name()),
            ));
        }
        Ok("CLUSTER".into())
    }

    fn clustered_index(&self, t: &Table) -> Option<Arc<Index>> {
        t.indexes
            .iter()
            .chain(&t.pkey_index)
            .filter_map(|i| self.cat.indexes.get(i))
            .find(|i| i.clustered)
            .cloned()
    }

    /// The index `name` of table `t` (in its schema).
    fn index_of(&self, t: &Table, name: &str) -> Result<Arc<Index>> {
        match self.cat.relation_in(t.schema, name) {
            Some(Relation::Index(i)) if i.table == t.oid => Ok(i),
            Some(Relation::Index(_)) => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("\"{name}\" is not an index for table \"{}\"", t.name),
            )),
            _ => Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("index \"{name}\" for table \"{}\" does not exist", t.name),
            )),
        }
    }

    /// ALTER TABLE ... CLUSTER ON (`Some`) / SET WITHOUT CLUSTER (`None`).
    pub(super) fn cluster_on(&mut self, t: &Table, name: Option<&str>) -> Result<()> {
        let ix = match name {
            Some(n) => {
                let ix = self.index_of(t, n)?;
                check_clusterable(&ix)?;
                Some(ix.oid)
            }
            None => None,
        };
        if t.partkey.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot mark index clustered in partitioned table",
            ));
        }
        self.mark_clustered(t, ix);
        Ok(())
    }

    fn mark_clustered(&mut self, t: &Table, ix: Option<u32>) {
        for i in t.indexes.iter().chain(&t.pkey_index) {
            if let Some(x) = self.cat.indexes.get(i)
                && x.clustered != (Some(*i) == ix)
            {
                let x = Index {
                    clustered: Some(*i) == ix,
                    ..(**x).clone()
                };
                self.cat.put_index(x);
            }
        }
    }

    /// Rewrite a table in the order of one of its indexes, which becomes its clustered one.
    fn cluster_rel(&mut self, t: &Arc<Table>, ix: &Index, verbose: bool) -> Result<()> {
        self.not_in_use(t.oid, "CLUSTER", &t.name)?;
        self.as_owner(t.owner, |d| d.cluster_rel_inner(t, ix, verbose))?;
        // (finish_heap_swap's reindex_relation opens the table again with ShareLock: a lock
        // the transaction holds besides its AccessExclusiveLock, pg_locks shows it.)
        self.note_lock(t.oid, super::table::lockmode::SHARE)
    }

    fn cluster_rel_inner(&mut self, t: &Arc<Table>, ix: &Index, verbose: bool) -> Result<()> {
        // (Its indexes' rebuilds report no CREATE INDEX progress: reindex_relation's.)
        let sess = self.ctx.sess;
        let _progress = super::idxprogress::command(&sess.index_progress, 0);
        self.mark_clustered(t, Some(ix.oid));
        let before = if verbose {
            self.send_rewrite_start(t, Some("using sequential scan and sort"));
            let pages = match crate::exec::sizing::heap_blocks(t, self.ctx)? {
                Some(b) => b as i64,
                None => self.cat.relstats.get(&t.oid).map_or(0, |s| s.pages.max(0) as i64),
            };
            Some((pages, crate::exec::sizing::dead_counts(t, self.ctx)?, super::vacreport::Began::now()))
        } else {
            None
        };
        let bixs = self.binder().bound_indexes(t)?;
        let bix = bixs
            .iter()
            .find(|b| b.index.oid == ix.oid)
            .ok_or_else(|| crate::error::internal("index not found"))?;
        // plan_cluster_use_sort: with index scans disabled, a sequential scan feeds a sort
        // on the index key (tuplesort_begin_cluster), whose quicksort leaves equal keys in
        // the order it does; else the rows come in index order.
        let sort = self
            .ctx
            .sess
            .settings
            .borrow()
            .get_raw("enable_indexscan")
            .is_some_and(|v| crate::types::text::parse_bool(&v).is_ok_and(|b| !b));
        let both = t.has_rowid() && self.adopt_latest(t)?;
        let mut laid = false;
        let mut measured = None;
        let mut order = None;
        if t.has_rowid() {
            let plain: Option<Vec<_>> = bix.keys.iter().map(|k| match k {
                crate::sql::expr::Expr::Col(i, _) if *i < t.columns.len() => Some(*i),
                _ => None,
            }).collect();
            // (`_holds`: what they take, until the indexes are built from them.)
            let (input, _holds) = if !both && !sort && bix.predicate.is_none() && ix.method == "btree"
                && let Some(cols) = plain
            {
                self.cluster_index_order(t, bix, &cols)?
            } else {
                let items = self.cluster_items(t, bix, sort, both)?;
                let mut copied = Vec::with_capacity(items.len());
                let (rows, kept) = items.into_iter().map(|(_, (_, r, c))| {
                    let x = match c {
                        Copied::Both(x) | Copied::Newer(x) | Copied::Older(x, _) => x,
                    };
                    copied.push(c);
                    (r, x)
                }).unzip();
                (ClusterInput::Decoded(rows, kept, copied), crate::exec::workmem::Held::new(self.ctx))
            };
            // New row ids put the rows in index order. reform_and_rewrite_tuple keeps each
            // version's xmin, including versions held for the commit.
            self.ctx.txn.borrow().ssi_rewritten(t.oid);
            crate::exec::dml::truncate(t, self.ctx)?;
            let (given, held) = match input {
                ClusterInput::Sorted(rows) => {
                    laid = self.write_cluster_sorted(t, rows)?;
                    (None, None)
                }
                ClusterInput::Stored(packed, order) => {
                    laid = true;
                    (Some(self.write_cluster_batches(t, packed, order)?), None)
                }
                ClusterInput::Decoded(rows, kept, copied) => {
                    let newer: Vec<crate::exec::Row> =
                        rows.iter().zip(&copied).filter(|(_, c)| matches!(c, Copied::Newer(_))).map(|(r, _)| r.clone()).collect();
                    // (Rows copied as the snapshot and the newest version alike: nothing reads them back
                    // from the buffer, `hold_for_commit`, so they go in through the sink, each once with
                    // its place in the rewritten heap.)
                    let bulk = copied.iter().all(|c| matches!(c, Copied::Both(_)));
                    let (written, live);
                    (written, laid, live) = self.write_rows_clustered(t, rows, &kept, bulk)?;
                    let held = self.hold_for_commit(&written, &copied, newer)?;
                    drop((kept, copied));
                    let given = live.map(|live| super::parbuild::ClusterRows {
                        rows: super::parbuild::ClusterData::Decoded(written), live,
                    });
                    (given, held)
                }
            };
            let given = match given {
                Some(g) if self.builds_from_copy(t, &bixs)? => Some(g),
                _ => None,
            };
            measured = given.as_ref().map(|g| RowMeasure::new(g.rows.len(), g.live, Vec::new()));
            // (Of rows that weren't held: what the builds measured, each reading the new heap.)
            let mut read = None;
            for b in &bixs {
                // Native builds clear their file outside the transaction.
                // Wait for the heap swap to assign a replacement file.
                if crate::ext::index_am::is_native(&self.cat, &b.index.method) {
                    continue;
                }
                // (An INVALID one that is ready may be over duplicates: a rewrite checks none, reindex_index's
                // skip_constraint_checks. A valid one's rows were checked as they came.)
                let ix = crate::catalog::Index { unique: b.index.unique && b.index.valid, ..(*b.index).clone() };
                let built = self.build_index_from(t, &ix, given.as_ref())?;
                if let Some(m) = built.as_ref().filter(|_| given.is_none()) {
                    RowMeasure::add(&mut read, m);
                }
                match (&mut measured, built) {
                    (Some(m), Some(ix)) if !ix.estimated => m.indexes.extend(ix.indexes),
                    _ => measured = None,
                }
            }
            if laid && held.is_none() && measured.is_none() {
                measured = read.and_then(|m| m.of(&bixs.iter().map(|b| (*b.index).clone()).collect::<Vec<_>>()));
            }
            if let Some((gone, puts)) = held {
                self.ctx.txn.borrow_mut().add_rewrite_view(t.oid, gone, puts);
            }
        } else {
            let items = self.cluster_items(t, bix, sort, both)?;
            order = Some(items.into_iter().map(|(k, _)| k).collect::<Vec<_>>());
        }
        let native = self.native_files(t);
        let n = self.measure_rewritten_laid(t, order.as_deref(), laid, measured)?;
        for (oid, old) in native {
            self.rebuild_am_index(oid, old)?;
        }
        self.rebuild_invalid_indexes(t, false)?;
        if let Some((pages, dead, began)) = before {
            self.send_rewrite_end(t, pages, dead, n, &began);
        }
        Ok(())
    }

    /// Current versions in a plain btree's order. Sort only key prefixes and
    /// offsets. Ties compare the complete entry keys, including the old row id.
    /// The rows and their xmins stay together until the final permutation.
    fn cluster_index_order(
        &self,
        t: &Table,
        bix: &crate::sql::plan::BoundIndex,
        cols: &[usize],
    ) -> Result<(ClusterInput, crate::exec::workmem::Held)> {
        use crate::exec::sizing;
        // For these scalar types the stored representation survives a
        // decode/encode unchanged. Leave tracked compression and schema
        // changes to the ordinary row writer.
        // A cold heap may have no estimate in memory yet. Decide from
        // the scanned count before actually bypassing the model.
        let mut packed = (!sizing::within_model(t.oid, &self.ctx.sess.db)
            && !sizing::reads_tracked(t)
            && t.columns.iter().all(|c| !c.dropped && !c.virtual_gen && matches!(c.ty,
                DataType::Bool | DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Date
                | DataType::Float4 | DataType::Float8 | DataType::Timestamp(_) | DataType::Timestamptz(_)
                | DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_))))
            .then(ClusterPacked::default);
        // (What it may hold, in bytes held; the rows' own first.)
        let mut holds = crate::exec::workmem::Held::new(self.ctx);
        let mut held = 0;
        let mut sorted: Option<crate::exec::bytesort::ByteSort> = None;
        let copies = packed.is_some();
        let types: Vec<_> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let mut scan = self.ctx.txn.borrow().scan(&start, &crate::storage::keys::prefix_end(&start));
        let mut batch = crate::storage::batch::RowBatch::default();
        let mut rows: Vec<(crate::exec::Row, u64)> = Vec::new();
        let mut order = Vec::new();
        let mut keys = Vec::new();
        let mut ends = vec![0];
        loop {
            batch.clear();
            scan.fill_batch(&mut batch, 256)?;
            if batch.is_empty() {
                break;
            }
            for i in 0..batch.len() {
                self.ctx.check()?;
                let (k, bytes) = batch.get(i);
                let row = crate::exec::scan::decode_table_row(t, bytes)?;
                if let Some(sort) = &mut sorted {
                    keys.clear();
                    crate::exec::scan::index_entry_key_of(&mut keys, t, &bix.index, cols.iter().map(|&i| &row[i]), k, &bix.colls);
                    match copies && ClusterPacked::takes(bytes, &types)?.is_some() {
                        true => sort.push(&keys, [&[COPIED], bytes])?,
                        false => push_values(sort, &keys, &row, crate::exec::scan::row_xmin(bytes)?)?,
                    }
                    continue;
                }
                let at = keys.len();
                crate::exec::scan::index_entry_key_of(&mut keys, t, &bix.index, cols.iter().map(|&i| &row[i]), k, &bix.colls);
                let prefix = crate::exec::sizing::btest::key_prefix(&keys[at + 8..]);
                order.push(([(prefix >> 64) as u64, prefix as u64], order.len()));
                ends.push(keys.len());
                if let Some(copy) = &mut packed {
                    if copy.push(bytes, &types)? {
                        debug_assert_eq!(crate::exec::scan::row_data(bytes)?, crate::storage::row::encode_row(&row));
                        continue;
                    }
                    // One row needs the ordinary rewrite. Expand the prefix
                    // already scanned, without starting a second heap scan.
                    let copy = packed.take().expect("compact prefix");
                    rows = copy.decode(t, self.ctx)?;
                    held = rows.iter().map(|(r, _)| CLUSTER_ROW + crate::exec::workmem::row_memory(r)).sum();
                }
                held += CLUSTER_ROW + crate::exec::workmem::row_memory(&row);
                rows.push((row, crate::exec::scan::row_xmin(bytes)?));
            }
            // (Every row so far goes into the sort, and those that come.)
            let list = |v: &Vec<_>| v.capacity() * size_of::<([u64; 2], usize)>();
            let bytes = held + keys.capacity() + list(&order) + ends.capacity() * size_of::<usize>()
                + packed.as_ref().map_or(0, |p| p.data.capacity() + p.rows.capacity() * size_of::<(std::ops::Range<usize>, usize)>());
            if sorted.is_none() && holds.now(bytes) {
                let mut sort = crate::exec::bytesort::ByteSort::new(crate::exec::workmem::rewrite_sort_memory(self.ctx), self.ctx)?;
                let key = |i: usize| &keys[ends[i]..ends[i + 1]];
                match packed.take() {
                    Some(p) => p.rows.iter().enumerate().try_for_each(|(i, r)| sort.push(key(i), [&[COPIED], &p.data[r.0.clone()]]))?,
                    // (Each goes as it is in the sort.)
                    None => std::mem::take(&mut rows).into_iter().enumerate().try_for_each(|(i, (r, xmin))| push_values(&mut sort, key(i), &r, xmin))?,
                }
                (keys, ends, order) = (Vec::new(), Vec::new(), Vec::new());
                holds.now(0);
                sorted = Some(sort);
            }
        }
        drop((scan, batch));
        if let Some(sort) = sorted {
            return Ok((ClusterInput::Sorted(sort), holds));
        }
        let key = |i: usize| &keys[ends[i]..ends[i + 1]];
        crate::sort::radix_sort_by(&mut order, |e| e.0, |a, b| a.0.cmp(&b.0).then_with(|| key(a.1).cmp(key(b.1))));
        drop((keys, ends));
        if let Some(copy) = packed {
            if order.len() > sizing::max_versions() {
                return Ok((ClusterInput::Stored(copy, order.into_iter().map(|(_, i)| i).collect()), holds));
            }
            rows = copy.decode(t, self.ctx)?;
            holds.now(rows.iter().map(|(r, _)| CLUSTER_ROW + crate::exec::workmem::row_memory(r)).sum());
        }
        let (rows, kept) = order.into_iter().map(|(_, i)| std::mem::take(&mut rows[i])).unzip();
        Ok((ClusterInput::Decoded(rows, kept, Vec::new()), holds))
    }

    /// New row ids, the old xmins and the new heap locations. Keep the
    /// exact bytes sent to the sink for the index builds. Short batches
    /// bound the offsets in RowBatch even for a multi-gigabyte rewrite.
    fn write_cluster_batches(&self, t: &Table, packed: ClusterPacked, order: Vec<usize>) -> Result<super::parbuild::ClusterRows> {
        let mut ids = Vec::with_capacity(order.len());
        self.ctx.sess.db.nextval_by_one_n(t.oid, order.len(), || super::table::rowid_sequence(t), &mut ids)?;
        crate::exec::pgstat::io_insert(self.ctx, t, order.len() as i64, "bulkwrite");
        let mut layout = crate::exec::sizing::ClusterLayout::new(t);
        let mut batches = Vec::new();
        let mut key = crate::storage::keys::index_prefix(t.oid, 0);
        super::table::with_bulk_sink(self.ctx, true, |sink| {
            let mut batch = crate::storage::batch::RowBatch::default();
            for (id, i) in ids.into_iter().zip(order) {
                self.ctx.check()?;
                key.truncate(8);
                crate::storage::keys::put_int_key(&mut key, id);
                let (range, len) = &packed.rows[i];
                let tid = layout.place(&key, *len)?;
                let row = crate::exec::scan::with_tid(&packed.data[range.clone()], tid)?;
                batch.push_copy(&key, &row);
                if batch.len() == 4096 {
                    batches.push(std::mem::take(&mut batch));
                }
                let mut txn = self.ctx.txn.borrow_mut();
                if sink {
                    txn.put_fresh_parts(&key, &row, &[])?;
                } else {
                    txn.put(key.clone(), row)?;
                }
            }
            if !batch.is_empty() {
                batches.push(batch);
            }
            Ok(())
        })?;
        let live = layout.finish(t, self.ctx);
        Ok(super::parbuild::ClusterRows { rows: super::parbuild::ClusterData::Stored(batches), live })
    }

    /// `write_cluster_batches` of rows that were sorted in runs, each written as it is read. Nothing is kept for the index builds, which
    /// read the new heap. Whether the heap is laid out by it: a few rows' heap is modelled, from their lengths, and one with columns that
    /// `clustered_estimate` doesn't size is looked at again (`sizing::rewritten`).
    fn write_cluster_sorted(&self, t: &Table, sorted: crate::exec::bytesort::ByteSort) -> Result<bool> {
        use crate::exec::sizing;
        crate::exec::dml::CLUSTERS_SORTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ctx = self.ctx;
        let types: Vec<_> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let mut left = sorted.len();
        crate::exec::pgstat::io_insert(ctx, t, left as i64, "bulkwrite");
        let few = left <= sizing::max_versions();
        let laid = !few && t.columns.iter().all(|c| !c.dropped && !c.virtual_gen);
        let mut layout = sizing::ClusterLayout::new(t);
        let mut load = sizing::Loading::start(t, false, true);
        load.begin_estimate(ctx);
        let mut lens = Vec::new();
        let mut key = crate::storage::keys::index_prefix(t.oid, 0);
        let mut ids = Vec::new();
        super::table::with_bulk_sink(ctx, true, |sink| {
            sorted.each(|row| {
                ctx.check()?;
                if ids.is_empty() {
                    ctx.sess.db.nextval_by_one_n(t.oid, left.min(4096), || super::table::rowid_sequence(t), &mut ids)?;
                    left -= ids.len();
                    ids.reverse();
                }
                key.truncate(8);
                crate::storage::keys::put_int_key(&mut key, ids.pop().expect("a batch of row ids"));
                let (how, bytes) = row.split_first().ok_or_else(|| crate::error::internal("a sorted row without its kind"))?;
                if *how == COPIED && laid {
                    let len = ClusterPacked::takes(bytes, &types)?.ok_or_else(|| crate::error::internal("a row that can't be copied"))?;
                    let row = crate::exec::scan::with_tid(bytes, layout.place(&key, len)?)?;
                    let mut txn = ctx.txn.borrow_mut();
                    return if sink { txn.put_fresh_parts(&key, &row, &[]) } else { txn.put(key.clone(), row) };
                }
                let (xmin, values) = match *how {
                    COPIED => (crate::exec::scan::row_xmin(bytes)?, crate::exec::scan::row_data(bytes)?),
                    _ => {
                        let (xmin, values) = bytes.split_first_chunk::<8>().ok_or_else(|| crate::error::internal("a sorted row without its xmin"))?;
                        (u64::from_le_bytes(*xmin), values)
                    }
                };
                let row = crate::storage::row::decode_row(values)?;
                let tid = if laid {
                    layout.place(&key, sizing::clustered_len(t, &key, &row, ctx))?
                } else {
                    let (len, exts) = load.measure(&key, &row, ctx);
                    if few {
                        lens.push((smallvec::SmallVec::from_slice(&key), len, exts));
                    }
                    load.place(&key, len)
                };
                let mut txn = ctx.txn.borrow_mut();
                match sink {
                    true => crate::exec::toast::put_new_row(t, key.clone(), &row, xmin, Some(tid), &mut txn),
                    false => crate::exec::toast::put_row(t, key.clone(), &row, xmin, Some(tid), &mut txn),
                }
            })
        })?;
        if laid {
            layout.finish(t, ctx);
        } else if few {
            sizing::Loading::model(t, false, lens.into_iter(), ctx);
        } else {
            load.finish(ctx);
        }
        Ok(laid)
    }

    /// The general copy also handles expressions, heap-order sorting, primary-key
    /// storage and a snapshot with multiple versions of one row.
    fn cluster_items(
        &self,
        t: &Table,
        bix: &crate::sql::plan::BoundIndex,
        sort: bool,
        both: bool,
    ) -> Result<Vec<(Vec<u8>, (Vec<u8>, crate::exec::Row, Copied))>> {
        // A transaction whose snapshot misses changes copies both sets of versions.
        // Otherwise read each xmin with its row, before the range deletion hides it.
        let rows = if both {
            self.snapshot_and_latest(t)?
        } else {
            let start = crate::storage::keys::index_prefix(t.oid, 0);
            let mut rows = Vec::new();
            let scan = self.ctx.txn.borrow().scan(&start, &crate::storage::keys::prefix_end(&start));
            for entry in scan {
                self.ctx.check()?;
                let (key, bytes) = entry?;
                let row = crate::exec::scan::decode_table_row(t, &bytes)?;
                rows.push((key, row, Copied::Both(crate::exec::scan::row_xmin(&bytes)?)));
            }
            rows
        };
        let mut items = Vec::with_capacity(rows.len());
        for (k, r, c) in rows {
            let vals = super::table::index_values(bix, &r, self)?.unwrap_or_default();
            let key = if sort {
                crate::exec::scan::index_value_prefix(t, &bix.index, &vals, &bix.colls)
            } else {
                crate::exec::scan::index_entry_key(t, &bix.index, &vals, &k, &bix.colls)
            };
            items.push((k, (key, r, c)));
        }
        if sort {
            crate::exec::sizing::in_heap_order(t, &mut items, self.ctx);
            crate::sort::pg_qsort(&mut items, |a, b| a.1.0.cmp(&b.1.0));
        } else {
            items.sort_by(|a, b| a.1.0.cmp(&b.1.0));
        }
        // rewrite_heap_tuple writes a version an update replaced only once the newer one it
        // points to is written: one whose newer version sorts after it goes right after that.
        if items.iter().any(|i| matches!(i.1.2, Copied::Older(_, true))) {
            let mut waiting = std::collections::HashMap::new();
            let mut written = std::collections::HashSet::new();
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                match it.1.2 {
                    Copied::Older(_, true) if !written.contains(&it.0) => {
                        waiting.insert(it.0.clone(), it);
                    }
                    Copied::Newer(_) => {
                        let k = it.0.clone();
                        out.push(it);
                        if let Some(w) = waiting.remove(&k) {
                            out.push(w);
                        }
                        written.insert(k);
                    }
                    _ => out.push(it),
                }
            }
            out.extend(waiting.into_values());
            items = out;
        }
        Ok(items)
    }

    /// Rebuild plain btrees from a CLUSTER copy in storage order. An expression
    /// or other access method could run user code between builds.
    fn builds_from_copy(&self, t: &Table, indexes: &[crate::sql::plan::BoundIndex]) -> Result<bool> {
        Ok(indexes.iter().all(|b| {
            b.index.method == "btree" && self.measures_in_build(t, &b.index)
                && b.predicate.is_none() && b.keys.iter().all(|k| matches!(k, crate::sql::expr::Expr::Col(..)))
        }) && super::parbuild::index_workers(self, t, crate::exec::sizing::heap_blocks_for_build(t, self.ctx)?.unwrap_or(0)) > 0)
    }

    /// The rows CLUSTER copies in a snapshot transaction whose snapshot misses changes to
    /// `t` (`Txn::RewriteView`): those its snapshot sees (with its own writes), and the
    /// newest, as one list: a row in both alike once, else each version. A table it
    /// clustered before has its own writes as its snapshot's rows, and those the commit
    /// puts in besides (written now: the newest rows are its own from here on).
    fn snapshot_and_latest(&self, t: &Table) -> Result<Vec<(Vec<u8>, crate::exec::Row, Copied)>> {
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let end = crate::storage::keys::prefix_end(&start);
        let read = |ts: Option<u64>| -> Result<std::collections::BTreeMap<Vec<u8>, bytes::Bytes>> {
            let txn = self.ctx.txn.borrow();
            match ts {
                Some(ts) => txn.scan_at(&start, &end, ts).collect(),
                None => txn.scan(&start, &end).collect(),
            }
        };
        let (old, new) = if self.ctx.txn.borrow().rewrite_view(t.oid).is_some() {
            let old = read(None)?;
            apply_rewrite_views(self.ctx, Some(t.oid))?;
            (old, read(None)?)
        } else {
            let ts = self.ctx.txn.borrow().statement_snapshot_ts();
            (read(Some(ts))?, read(None)?)
        };
        let decode = |v: &bytes::Bytes| -> Result<(crate::exec::Row, u64)> {
            Ok((crate::exec::scan::decode_table_row(t, v)?, crate::exec::scan::row_xmin(v)?))
        };
        let mut out = Vec::with_capacity(new.len().max(old.len()));
        let mut newer = new.iter().peekable();
        for (k, v) in &old {
            while let Some((nk, nv)) = newer.next_if(|(nk, _)| *nk < k) {
                let (r, x) = decode(nv)?;
                out.push((nk.clone(), r, Copied::Newer(x)));
            }
            match newer.next_if(|(nk, _)| *nk == k) {
                Some((_, nv)) if nv == v => {
                    let (r, x) = decode(v)?;
                    out.push((k.clone(), r, Copied::Both(x)));
                }
                Some((_, nv)) => {
                    let (r, x) = decode(v)?;
                    out.push((k.clone(), r, Copied::Older(x, true)));
                    let (r, x) = decode(nv)?;
                    out.push((k.clone(), r, Copied::Newer(x)));
                }
                None => {
                    let (r, x) = decode(v)?;
                    out.push((k.clone(), r, Copied::Older(x, false)));
                }
            }
        }
        for (nk, nv) in newer {
            let (r, x) = decode(nv)?;
            out.push((nk.clone(), r, Copied::Newer(x)));
        }
        Ok(out)
    }

    /// After CLUSTER wrote `written` (`snapshot_and_latest`'s rows, in the new
    /// order): the newer rows' writes taken out of the transaction's (they go in at the
    /// commit), and the new keys of the rows only its snapshot sees, for
    /// `Txn::add_rewrite_view`. None: the snapshot misses nothing here.
    #[allow(clippy::type_complexity)]
    fn hold_for_commit(
        &self,
        written: &[(Vec<u8>, crate::exec::Row)],
        copied: &[Copied],
        mut newer: Vec<crate::exec::Row>,
    ) -> Result<Option<(std::collections::HashMap<Vec<u8>, bool>, Vec<crate::txn::RewritePut>)>> {
        if copied.iter().all(|c| matches!(c, Copied::Both(_))) {
            return Ok(None);
        }
        let mut gone = std::collections::HashMap::new();
        let mut puts = Vec::new();
        newer.reverse();
        let mut txn = self.ctx.txn.borrow_mut();
        for ((k, _), c) in written.iter().zip(copied) {
            match c {
                Copied::Both(_) => {}
                Copied::Older(_, updated) => {
                    gone.insert(k.clone(), *updated);
                }
                Copied::Newer(_) => {
                    let mut one = k.clone();
                    one.push(0);
                    let mut kvs: Vec<(Vec<u8>, bytes::Bytes)> =
                        txn.writes_in(k, &one)?.into_iter().filter_map(|(k, v)| Some((k, v?))).collect();
                    if let Some((lo, hi)) = crate::storage::toast::value_range(k, k) {
                        kvs.extend(txn.writes_in(&lo, &hi)?.into_iter().filter_map(|(k, v)| Some((k, v?))));
                    }
                    for (w, _) in &kvs {
                        txn.delete(w.clone())?;
                    }
                    let row = newer.pop().expect("a newer row");
                    puts.push(crate::txn::RewritePut { key: k.clone(), row, kvs });
                }
            }
        }
        Ok(Some((gone, puts)))
    }

    /// CREATE INDEX measures the new index and its table (an empty table that was never
    /// measured keeps its unknown tuple count).
    pub(super) fn index_built(&mut self, t: &Table, index: &crate::catalog::Index) -> Result<()> {
        self.index_built_from(t, index, None, None, None)
    }

    /// `index_built`, with the measure the build's own pass took (`measures_in_build`), or
    /// the rows and entries it counted (`counted`).
    pub(super) fn index_built_from(
        &mut self,
        t: &Table,
        index: &crate::catalog::Index,
        measured: Option<RowMeasure>,
        counted: Option<(usize, usize)>,
        prebuilt: Option<(crate::catalog::btsim::Btree, u64)>,
    ) -> Result<()> {
        // (Modelling the index's pages evaluates its expressions again: what they say then
        // isn't Postgres's.)
        // index_update_stats updates the table's pg_class row in place (relhasindex and its
        // statistics): heap_inplace_lock waits for a transaction updating the row.
        self.ctx.txn.borrow_mut().inplace_lock_catalog_row(1259, t.oid)?;
        let hold = self.ctx.sess.hold_notices();
        let quiet = self.ctx.notices.borrow().len();
        let r = self.index_built_measured(t, index, measured, counted, prebuilt);
        self.ctx.notices.borrow_mut().truncate(quiet);
        drop(hold);
        r
    }

    /// `index_built` of each of `indexes`, `t`'s, built anew together (a table rewrite's
    /// reindex_relation): each one's model built, then one pass over the rows measures the
    /// table and all of them (`measure_rows` of every index), where a pass each read the
    /// table once an index. What each stores is what `index_built` one after the other
    /// stores: an index's measure reads its own model and the heap's, and the table's
    /// statistics are the same pass's each time.
    pub(super) fn indexes_built(&mut self, t: &Table, indexes: &[crate::catalog::Index], rows: Option<super::table::RewrittenRows>) -> Result<()> {
        if indexes.is_empty() {
            return Ok(());
        }
        self.ctx.txn.borrow_mut().inplace_lock_catalog_row(1259, t.oid)?;
        let hold = self.ctx.sess.hold_notices();
        let quiet = self.ctx.notices.borrow().len();
        let r = (|| {
            for index in indexes {
                crate::exec::sizing::index_built(t, index.oid, crate::exec::sizing::models_build(&index.method), None, self.ctx)?;
            }
            let given = rows.is_some();
            let (measure, rows) = match rows {
                Some(r) if r.rows.is_empty() => (r.measure.and_then(|m| m.of(indexes)), None),
                rows => (None, rows),
            };
            let m = match measure {
                Some(m) => m,
                None => self.measure_rows_from(t, Some(None), None, false, rows, None)?.expect("a measure"),
            };
            // (Debug builds measure the rows as stored too: the given rows' measure is the scan's.)
            if cfg!(debug_assertions) && given {
                let mut scanned = self.measure_rows(t, Some(None))?;
                let place = |i: &(u32, i32, f64)| m.indexes.iter().position(|x| x.0 == i.0);
                scanned.indexes.sort_by_key(place);
                assert_eq!(scanned, m, "the measure of {}'s rows as given and as stored", t.name);
            }
            self.store_table_measure(t, m)
        })();
        self.ctx.notices.borrow_mut().truncate(quiet);
        drop(hold);
        r
    }

    fn index_built_measured(
        &mut self,
        t: &Table,
        index: &crate::catalog::Index,
        measured: Option<RowMeasure>,
        counted: Option<(usize, usize)>,
        prebuilt: Option<(crate::catalog::btsim::Btree, u64)>,
    ) -> Result<()> {
        crate::exec::sizing::index_built(t, index.oid, crate::exec::sizing::models_build(&index.method), prebuilt, self.ctx)?;
        // (A modelled table and a modelled btree: the measure's pass would count only the
        // rows and the index's tuples, which the build's pass counted.)
        let db = &self.ctx.sess.db;
        let measured = measured.or_else(|| {
            let (rows, tuples) = counted?;
            if index.method != "btree" || crate::exec::sizing::is_estimated(t.oid, db) {
                return None;
            }
            let heap = crate::exec::sizing::heap_blocks_known(t, &self.cat, db).flatten()?;
            let pages = crate::exec::sizing::btree_blocks(t.oid, index.oid, db)?;
            Some(RowMeasure { rows, modelled: Some(heap as i32), live: heap as i32, estimated: false, indexes: vec![(index.oid, pages as i32, tuples as f64)] })
        });
        let m = match measured {
            Some(m) => m,
            None => self.measure_rows(t, Some(Some(index.oid)))?,
        };
        self.store_table_measure(t, m)
    }

    /// index_update_stats of a build's measure `m`: the table's pg_class statistics (unless
    /// autovacuum is off for it) and its indexes'.
    fn store_table_measure(&mut self, t: &Table, m: RowMeasure) -> Result<()> {
        // index_update_stats leaves the table's statistics alone when autovacuum is off
        // for it (a dump restoring statistics before its indexes keeps them), or isn't
        // running at all (AutoVacuumingActive: autovacuum and track_counts).
        let active = {
            let s = self.ctx.sess.settings.borrow();
            s.bool("autovacuum") && s.bool("track_counts")
        };
        let autovacuum_off = !active || t.options.iter().any(|o| {
            o.split_once('=').is_some_and(|(k, v)| {
                k == "autovacuum_enabled"
                    && crate::types::text::parse_bool(v.trim_matches('\'')).is_ok_and(|b| !b)
            })
        });
        let before = self.cat.relstats.get(&t.oid).copied();
        if !autovacuum_off && (m.rows > 0 || before.is_some_and(|s| s.tuples >= 0.0)) {
            let pages = self.heap_pages(t, &m);
            self.cat.relstats.insert(
                t.oid,
                RelStats {
                    pages,
                    tuples: m.rows as f64,
                    allvisible: before.map_or(0, |s| s.allvisible).min(pages),
                    allfrozen: before.map_or(0, |s| s.allfrozen).min(pages),
                },
            );
        }
        self.store_index_measures(m.indexes);
        Ok(())
    }

    /// One pass over a table's rows for what measuring it takes, nothing but the row being
    /// read held: how many there are, the heap's pages (modelled, or packed from the
    /// rows' tuples when the table is too big to model), and for its indexes (`indexes`:
    /// None, none; Some(None), all of them; else that one) their pages and tuples.
    fn measure_rows(&self, t: &Table, indexes: Option<Option<u32>>) -> Result<RowMeasure> {
        Ok(self.measure_rows_with(t, indexes, None, false)?.expect("a measure"))
    }

    /// Whether building index `ix` of `t` measures them in the build's own pass over the
    /// rows (`measure_rows_with`): an index of a built-in method on a table too big to
    /// model, whose measure is the rows' stored sizes and the index's keys sorted
    /// (`btree_pages_est`, for every method), none of which the build changes.
    pub(super) fn measures_in_build(&self, t: &Table, ix: &crate::catalog::Index) -> bool {
        let db = &self.ctx.sess.db;
        ix.id != 0
            && crate::ext::index_am::builtin_method(&ix.method)
            && crate::exec::sizing::is_estimated(t.oid, db)
            && crate::exec::sizing::btree_blocks(t.oid, ix.oid, db).is_none()
    }

    /// `measure_rows`, handing `each` (when given) the data key, index values and decoded
    /// row of the one index measured, as its measure computes them: a build's own pass
    /// (`measures_in_build`), so the rows are read and the keys computed once. None (nothing
    /// read): the index isn't measured by its keys alone after all. `own`: `each` measures its
    /// pages (`parbuild::SerialBuild`), which are 0 here (`RowMeasure::set_pages`).
    pub(super) fn measure_rows_with(
        &self,
        t: &Table,
        indexes: Option<Option<u32>>,
        each: Option<&mut dyn FnMut(&[u8], &[Value], &[Value]) -> Result<()>>,
        own: bool,
    ) -> Result<Option<RowMeasure>> {
        self.measure_rows_from(t, indexes, each, own, None, None)
    }

    /// `measure_rows_with`, its rows given (`rows`: data key and row, in key order, which is
    /// heap order) when a rewrite just wrote them, laid out as it wrote them
    /// (`Ddl::laid_out_rows`): measured as they are instead of read and decoded again. Only
    /// for a pass that sizes every row and reads nothing else of them (not a VACUUM's, nor
    /// with `each`, a kept or an estimated heap); else they are read as always.
    pub(super) fn measure_rows_from(
        &self,
        t: &Table,
        indexes: Option<Option<u32>>,
        mut each: Option<&mut dyn FnMut(&[u8], &[Value], &[Value]) -> Result<()>>,
        own: bool,
        rows_in: Option<super::table::RewrittenRows>,
        mut repack: Option<Box<crate::exec::sizing::Repack>>,
    ) -> Result<Option<RowMeasure>> {
        let db = &self.ctx.sess.db;
        let blocks = crate::exec::sizing::heap_blocks(t, self.ctx);
        let modelled = match blocks {
            Ok(Some(n)) if !crate::exec::sizing::is_estimated(t.oid, db) => Some(n as i32),
            _ => None,
        };
        let types: Vec<DataType> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let fmt = self.ctx.fmt().clone();
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, &fmt);
        // Virtual generated columns are stored as nulls.
        let virt: Vec<usize> = t
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.virtual_gen)
            .map(|(i, _)| i)
            .collect();
        struct Ix {
            bix: crate::sql::plan::BoundIndex,
            types: Vec<DataType>,
            /// Its pages when they are modelled (only its tuples are counted then).
            modelled: Option<u32>,
            tuples: usize,
            /// (sort key, index tuple size), when its pages aren't modelled.
            keys: super::parbuild::MeasureKeys,
            /// A btree's keys as its model has them, when its pages aren't modelled: sized
            /// by the model's sorted build (`sizing::btree_build_blocks`).
            btree_keys: Option<Vec<(crate::catalog::btsim::Key, Vec<u8>)>>,
            /// A BRIN or GIN index's pages measured as its build lays them out, when its pages
            /// and the heap's aren't modelled (`am_measure`).
            own: Option<super::am_measure::AmMeasure>,
            /// A hash index's measure, when its pages and the heap's aren't modelled
            /// (`sizing::BigIndex`).
            big: Option<crate::exec::sizing::BigIndex>,
        }
        let mwm_kb = {
            let s = self.ctx.sess.settings.borrow();
            s.get_str("maintenance_work_mem").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(65536)
        };
        let mut ixs: Vec<Ix> = Vec::new();
        let heap_modelled = modelled.is_some();
        if let Some(only) = indexes {
            let table = Arc::new(t.clone());
            // (One index built: another whose functions name what isn't found is none of its concern.)
            let all = match only {
                Some(_) => crate::exec::derive::indexes_for_one(&mut self.binder(), &table, self.ctx)?,
                None => self.binder().bound_indexes(&table)?,
            };
            // (What the lists of them all hold together, or beside a build's entries.)
            let room = super::parbuild::maintenance_share(self, if each.is_some() { 2 } else { all.len() });
            for bix in all.iter().cloned() {
                if only.is_some_and(|o| o != bix.index.oid) {
                    continue;
                }
                let mut types: Vec<DataType> = bix.keys.iter().map(|k| k.ty()).collect();
                types.extend(bix.index.include.iter().map(|&i| t.columns[i].ty.clone()));
                // (An index of a native access method has its own size.)
                let am = crate::ext::index_am::routine_by_name(&self.cat, &bix.index.method).is_some();
                let modelled = if am {
                    let a = crate::ext::index_am::AmIndex::of(&self.cat, t, &bix.index, &bix.keys, self.ctx);
                    let r = crate::ext::index_am::routine_by_name(&self.cat, &bix.index.method).expect("routine");
                    Some(r.am.blocks(&a, self.ctx)? as u32)
                } else if let Some(n) = crate::exec::sizing::modelled_index_pages(&table, &bix, &all, self.ctx)? {
                    // (A modelled table's hash or GIN index: its model's pages, as its size.)
                    Some(n.min(u32::MAX as u64) as u32)
                } else {
                    crate::exec::sizing::btree_blocks(t.oid, bix.index.oid, db)
                };
                // (By the model's sorted build only for a table small enough to model: for a
                // bigger one, a key object per row costs more than its pages are worth.)
                let btree_keys = (modelled.is_none()
                    && bix.index.method == "btree"
                    && crate::exec::sizing::within_model(t.oid, db))
                    .then(Vec::new);
                // (A GIN index over its model's limit too: `ginsim::model_bytes`.)
                let own = (modelled.is_none() && (!heap_modelled || bix.index.method == "gin"))
                    .then(|| super::am_measure::AmMeasure::of(&bix, &types, mwm_kb))
                    .flatten();
                let big = (modelled.is_none() && own.is_none() && crate::exec::sizing::is_estimated(t.oid, db))
                    .then(|| crate::exec::sizing::BigIndex::new(&bix))
                    .flatten();
                ixs.push(Ix {
                    bix,
                    types,
                    modelled,
                    tuples: 0,
                    keys: super::parbuild::MeasureKeys::new(&db.store, room),
                    btree_keys,
                    own,
                    big,
                });
            }
        }
        if each.is_some() && (ixs.len() != 1 || ixs[0].modelled.is_some() || ixs[0].btree_keys.is_some()) {
            return Ok(None);
        }
        let mut rows = 0usize;
        // (The heap's pages packed afresh, a tuple at a time: where each row goes is its TID
        // for an index measured as its access method lays it out.)
        let mut packer = relsize::HeapPacker::default();
        // (Indexes of plain columns read only theirs: the other values aren't decoded, and
        // the heap's tuples are sized from the stored bytes where they can be.)
        let need: Option<Vec<bool>> = ixs
            .iter()
            .all(|ix| {
                ix.btree_keys.is_none()
                    && ix.bix.predicate.is_none()
                    && ix.bix.keys.iter().all(|k| matches!(k, crate::sql::expr::Expr::Col(..)))
            })
            .then(|| {
                let mut cols = std::collections::HashSet::new();
                for ix in &ixs {
                    crate::exec::sizing::each_index_column(&ix.bix, &mut |c| {
                        cols.insert(c);
                    });
                }
                (0..t.columns.len()).map(|i| cols.contains(&i)).collect()
            });
        let virt_mask: Vec<bool> = (0..t.columns.len()).map(|i| virt.contains(&i)).collect();
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        // (A VACUUM's pages, for its delay points and pg_stat_progress_vacuum.)
        let per_page = self.cat.relstats.get(&t.oid).filter(|s| s.pages > 0).map_or(64, |s| ((s.tuples / s.pages as f64) as usize).max(1));
        let progress = self.ctx.sess.in_vacuum.get().then(|| self.ctx.sess.progress.clone());
        // (VACUUM: the oldest xmin past the frozen one, for `advance_frozen_xid`, in this pass.)
        let frozen = self.ctx.sess.in_vacuum.get().then(|| {
            self.cat.frozen_xids.get(&t.oid).copied().unwrap_or(crate::txn::xids::FIRST_NORMAL_XID)
        });
        let mut oldest_xmin = u64::MAX;
        // (And the TOAST table's: the oldest xmin past its frozen one of a row with values
        // out of line, which only a row past TOAST_TUPLE_THRESHOLD can have.)
        let toast_frozen = frozen.filter(|_| t.toast != 0).map(|_| {
            self.cat.frozen_xids.get(&t.toast).copied().unwrap_or(crate::txn::xids::FIRST_NORMAL_XID)
        });
        let mut oldest_toast = u64::MAX;
        // (A VACUUM's measure of the heap alone is kept, and taken again while nothing
        // changed in the table: `txn::unchanged`.)
        let whole = frozen.is_some() && ixs.is_empty() && each.is_none() && modelled.is_none();
        let layout = crate::txn::unchanged::layout_of(&types, &virt_mask);
        if whole && let Some(m) = self.unchanged_measure(t, layout, frozen, toast_frozen) {
            return Ok(Some(m));
        }
        let (mut xmins, mut may_toast) = ((u64::MAX, 0u64), false);
        let snap = self.ctx.txn.borrow().snapshot_ts();
        // (An index's measure of a table nothing changed in since its last measure: the
        // heap's live pages are the kept ones, so only the index's columns are decoded.
        // Sizing a row's tuple decodes all of it: a jsonb or tsvector is parsed for it.)
        let kept_live = (frozen.is_none() && modelled.is_none() && !ixs.is_empty())
            .then(|| self.kept_live(t, layout, snap))
            .flatten();
        // (An index build of a table too big to model takes the heap's pages from its estimate,
        // as index_update_stats takes the file's: its rows aren't sized but for a sample at
        // its start, whose density spreads the rest over pages for the TIDs an index measured
        // as its access method lays it out needs. A VACUUM or ANALYZE measures the live rows,
        // which tell the space reusable.)
        let estimated = match blocks {
            Ok(Some(n)) if each.is_some() && modelled.is_none() && kept_live.is_none() => Some(n as i32),
            _ => None,
        };
        let mut sampled: Option<(u32, usize)> = None;
        let mut sample_bytes = 0usize;
        let unpinned = std::collections::HashSet::new();
        // (A batch at a time: the rows by reference, as a scan node reads them, not a copy of
        // each row's key and value.)
        let mut scan = self.ctx.txn.borrow().scan(&start, &crate::storage::keys::prefix_end(&start));
        let mut batch = crate::storage::batch::RowBatch::default();
        // (A scan with column blocks, storage format 5: each such row's tuple length from its
        // block (`ColDir::tuple_len`), and a row sized so made of the indexed columns alone, the
        // others whole; `lens` by the batch's rows. With a TOAST table to freeze, only where
        // every row is sized: a row sized below the threshold is never read whole for it.)
        let sizing_all = modelled.is_none() && kept_live.is_none() && estimated.is_none();
        if repack.is_some() {
            debug_assert!(sizing_all && frozen.is_some() && !ixs.is_empty());
            scan = scan.raw();
        }
        let fast = repack.is_none() && scan.has_cols() && need.is_some() && (toast_frozen.is_none() || sizing_all);
        let (mut lz, mut lens) = (crate::storage::batch::LazyRows::default(), Vec::<Option<usize>>::new());
        // (`decode_table_row_need_block`'s buffer for a value it decodes through its bytes.)
        let mut scratch = Vec::new();
        // (A row's index entries measured: the scan's loop's and the given rows'.)
        macro_rules! measure_indexes {
            ($dkey:expr, $row:expr, $tid:expr) => {
                for ix in &mut ixs {
                    let Some(mut vals) = super::table::index_values(&ix.bix, &$row, self)? else {
                        continue;
                    };
                    if let Some(f) = each.as_mut() {
                        f($dkey, &vals, &$row)?;
                    }
                    ix.tuples += 1;
                    if let Some(own) = &mut ix.own {
                        // (A modelled heap's rows aren't packed here: a place for each as they come.)
                        let tid = if heap_modelled { ((ix.tuples / 64) as u32, (ix.tuples % 64) as u16 + 1) } else { $tid };
                        own.row(&vals, tid, &|| self.ctx.check_now())?;
                    } else if let Some(keys) = &mut ix.btree_keys {
                        keys.push((crate::exec::sizing::btree_key(t, &ix.bix, vals, &$row, self.ctx), $dkey.to_vec()));
                    } else if let Some(big) = &mut ix.big {
                        big.add(&vals);
                    } else if ix.modelled.is_none() && !own {
                        let sort = super::table::key_bytes(&vals);
                        vals.extend(ix.bix.index.include.iter().map(|&i| $row[i].clone()));
                        let size = relsize::index_tuple(&ix.types, &vals, &text);
                        // (A long value was compressed for it.)
                        if sort.len() > 1 << 14 {
                            self.ctx.check_now()?;
                        }
                        ix.keys.push(measure_key(&sort, size))?;
                    }
                }
            };
        }
        // (Rows given: each sized as the scan sizes a row it reads, `row_tuple_size` being what
        // its stored length gives below TOAST_TUPLE_THRESHOLD and its layout above; virtual
        // columns null, as stored.)
        let rows_in = rows_in.filter(|_| frozen.is_none() && each.is_none() && kept_live.is_none() && estimated.is_none() && progress.is_none());
        let given_done = rows_in.is_some();
        if given_done {
            MEASURED_FROM_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // A large ALTER or VACUUM FULL may pack the heap while placing
        // its rows. For btrees on columns the pass needs only the key bytes
        // and tuple sizes. Read those by reference as key_bytes and index_tuple do.
        let packed = repack.is_some() || rows_in.as_ref().is_some_and(|r| r.live.is_some());
        let plain = packed && modelled.is_none() && need.is_some() && ixs.iter().all(|ix| {
            ix.bix.index.method == "btree" && ix.modelled.is_none() && ix.big.is_none() && ix.own.is_none()
                && ix.bix.keys.iter().all(|k| matches!(k, crate::sql::expr::Expr::Col(i, _) if *i < t.columns.len()))
        });
        let keys: Vec<_> = ixs.iter().filter(|_| plain).map(|ix| {
            let cols: Vec<_> = ix.bix.keys.iter().map(|k| match k {
                crate::sql::expr::Expr::Col(i, _) => *i,
                _ => unreachable!(),
            }).chain(ix.bix.index.include.iter().copied()).collect();
            (cols, relsize::fixed_index_tuple(&ix.types))
        }).collect();
        let mut key = Vec::new();
        let mut measure_plain = |ixs: &mut [Ix], row: &[Value]| -> Result<()> {
            for (ix, (cols, fixed)) in ixs.iter_mut().zip(&keys) {
                ix.tuples += 1;
                key.clear();
                for &i in &cols[..ix.bix.keys.len()] {
                    crate::storage::keys::encode_value(&mut key, &row[i], false);
                }
                let size = fixed.filter(|_| cols.iter().all(|&i| !row[i].is_null())).unwrap_or_else(|| {
                    let mut size = relsize::IndexTupleSize::default();
                    for (&i, ty) in cols.iter().zip(&ix.types) {
                        size.push(&row[i], ty, &text);
                    }
                    size.size()
                });
                ix.keys.push(measure_key(&key, size))?;
            }
            Ok(())
        };
        let mut packed_live = None;
        if let Some(given) = rows_in {
            if plain {
                packed_live = given.live;
                rows = given.rows.len();
                for (_, row) in given.rows {
                    self.ctx.check()?;
                    measure_plain(&mut ixs, &row)?;
                }
            } else {
                for (dkey, mut row) in given.rows {
                    self.ctx.check()?;
                    rows += 1;
                    for &i in &virt {
                        if let Some(v) = row.get_mut(i) {
                            *v = Value::Null;
                        }
                    }
                    let mut tid = (0, 0);
                    if modelled.is_none() {
                        let size = self.row_tuple_size(t, &types, &virt, &mut row);
                        packer.push(size);
                        sample_bytes += size;
                        tid = packer.last();
                    }
                    measure_indexes!(&dkey[..], row, tid);
                }
            }
        }
        // (The loop twice: for a scan with column blocks whose rows it decodes from them
        // (`fast`, storage format 5) and for one without, format 4's, in which every format 5
        // branch folds away and its code is as it was.)
        macro_rules! measure_loop {
            ($fast:expr, $full:expr) => {
                loop {
                    if batch.pos() >= batch.len() {
                        batch.clear();
                        lens.clear();
                        match $fast {
                            true => {
                                lz.clear();
                                scan.fill_batch_lazy(&mut batch, &mut lz, 256)?;
                                lens.resize(batch.len(), None);
                                for run in lz.runs() {
                                    let blk = lz.block(run.buf);
                                    let dir = blk.col_dir().expect("a column block");
                                    for j in 0..run.n {
                                        lens[(run.at + j) as usize] = dir.tuple_len(blk.data(), (run.row + j) as usize, &types, &virt_mask);
                                    }
                                }
                                // (A row sized so is left unmade: its indexed columns are decoded from the
                                // block below, `decode_table_row_need_block`, and its xmin read there. The
                                // others are made whole. Debug builds make every row whole: the sizing's
                                // check decodes the row.)
                                let small = |i: usize| lens[i].is_some_and(|l| l <= crate::exec::sizing::TOAST_THRESHOLD);
                                if !lz.is_empty() {
                                    match cfg!(debug_assertions) {
                                        false => {
                                            lz.make_cols(&mut batch, 0, &|i| !small(i), None);
                                            crate::exec::scan::NEED_BLOCK_ROWS.fetch_add(lz.rows() as u64, std::sync::atomic::Ordering::Relaxed);
                                        }
                                        true => lz.make_cols(&mut batch, 0, &|_| true, None),
                                    }
                                }
                            }
                            false => scan.fill_batch(&mut batch, 256)?,
                        }
                        if batch.is_empty() {
                            break;
                        }
                    }
                    let at = batch.pos();
                    batch.advance();
                    // (A row of a column block left unmade above: its block and row, and no bytes: only
                    // its key is read from the batch.)
                    let unmade = match $fast {
                        true => lz.row_of(at),
                        false => None,
                    };
                    let (dkey, bytes): (&[u8], &[u8]) = match unmade {
                        Some(_) => (batch.key(at), &[]),
                        None => batch.get(at),
                    };
                    let raw = bytes;
                    let resolved;
                    let bytes = if $full && crate::storage::toast::has_external(raw) {
                        resolved = scan.source().expect("heap scan").splice(dkey, raw, None)?;
                        &resolved[..]
                    } else {
                        raw
                    };
                    let xmin = || match unmade {
                        Some((blk, r)) => Ok(block_xmin(blk, r)),
                        None => crate::exec::scan::row_xmin(bytes),
                    };
                    self.ctx.check()?;
                    rows += 1;
                    if let Some(old) = frozen {
                        let x = xmin()?;
                        if x >= old {
                            oldest_xmin = oldest_xmin.min(x);
                        }
                        xmins = (xmins.0.min(x), xmins.1.max(x));
                    }
                    if let Some(p) = &progress
                        && rows.is_multiple_of(per_page)
                    {
                        if p.command.load(std::sync::atomic::Ordering::Relaxed) == crate::session::state::Progress::VACUUM {
                            p.set(2, (rows / per_page) as i64);
                        }
                        self.vacuum_delay_point(1)?;
                    }
                    let sizing = modelled.is_none() && kept_live.is_none() && (estimated.is_none() || rows <= SIZED_SAMPLE);
                    let stored = match sizing {
                        // (Format 5: the length its block gave, `lens`.)
                        true if $fast => match lens.get(at).copied().flatten() {
                            Some(len) => {
                                debug_assert_eq!(Some(len), crate::storage::row::stored_tuple_len(crate::exec::scan::row_data(bytes)?, &types, &virt_mask));
                                Some(len)
                            }
                            None => crate::storage::row::stored_tuple_len(crate::exec::scan::row_data(bytes)?, &types, &virt_mask),
                        },
                        true => {
                            crate::storage::row::stored_tuple_len(crate::exec::scan::row_data(bytes)?, &types, &virt_mask)
                        }
                        _ => None,
                    };
                    may_toast |= stored.is_none_or(|len| len > crate::exec::sizing::TOAST_THRESHOLD);
                    if let Some(floor) = toast_frozen {
                        let x = xmin()?;
                        if x >= floor
                            && x < oldest_toast
                            && stored.is_none_or(|len| len > crate::exec::sizing::TOAST_THRESHOLD)
                            && !crate::exec::sizing::layout(t, &crate::exec::scan::decode_table_row(t, bytes)?, self.ctx, &unpinned)
                                .1
                                .is_empty()
                        {
                            oldest_toast = x;
                        }
                    }
                    let mut row = match &need {
                        Some(need) if !sizing || stored.is_some_and(|len| len <= crate::exec::sizing::TOAST_THRESHOLD) => match unmade {
                            Some((blk, r)) => crate::exec::scan::decode_table_row_need_block(t, blk, r as usize, need, &mut scratch)?,
                            None => crate::exec::scan::decode_table_row_need(t, bytes, need)?,
                        },
                        _ => crate::exec::scan::decode_table_row(t, bytes)?,
                    };
                    // The row's heap tuple, packed (its TID: where it went), or with the heap's kept
                    // measure, a TID as if its rows were spread evenly over its pages.
                    let mut tid = (0, 0);
                    if modelled.is_none() {
                        match kept_live {
                            Some((live, kept_rows)) => {
                                let per = kept_rows.div_ceil(live.max(1) as usize).max(1);
                                tid = (((rows - 1) / per) as u32, ((rows - 1) % per + 1) as u16);
                            }
                            None if !sizing => {
                                // (Past the sample: its tuples' mean size, as many a page as fit.)
                                let (first, per) = *sampled.get_or_insert_with(|| {
                                    let mean = (sample_bytes / SIZED_SAMPLE).max(1);
                                    (packer.pages() as u32, (relsize::HEAP_PAGE_ROOM / mean).clamp(1, relsize::MAX_HEAP_TUPLES))
                                });
                                let i = rows - 1 - SIZED_SAMPLE;
                                let last = estimated.map_or(u32::MAX, |n| (n.max(1) - 1) as u32);
                                tid = ((first + (i / per) as u32).min(last), (i % per + 1) as u16);
                            }
                            None => {
                                let size;
                                if let Some(len) = stored.filter(|&len| len <= crate::exec::sizing::TOAST_THRESHOLD) {
                                    // (Debug builds check it against the size of the row decoded.)
                                    #[cfg(debug_assertions)]
                                    {
                                        let mut full = crate::exec::scan::decode_table_row(t, &bytes)?;
                                        for &i in &virt {
                                            if i < full.len() {
                                                full[i] = Value::Null;
                                            }
                                        }
                                        debug_assert_eq!(relsize::heap_tuple_of_len(len), relsize::heap_tuple(&types, &full, &text));
                                    }
                                    size = relsize::heap_tuple_of_len(len);
                                } else {
                                    size = self.row_tuple_size(t, &types, &virt, &mut row);
                                }
                                if $full && let Some(copy) = &mut repack {
                                    // add_in aligns the tuple length, so the packed
                                    // size less the line pointer suffices.
                                    let len = size - crate::catalog::heapsim::ITEM_ID;
                                    #[cfg(debug_assertions)]
                                    {
                                        let full = crate::exec::scan::decode_table_row(t, bytes)?;
                                        let actual = crate::exec::sizing::layout(t, &full, self.ctx, &unpinned).0;
                                        debug_assert_eq!(size, relsize::heap_tuple_of_len(actual));
                                    }
                                    copy.row(dkey, raw, len, self.ctx)?;
                                }
                                packer.push(size);
                                sample_bytes += size;
                                tid = packer.last();
                            }
                        }
                    }
                    if $full && plain {
                        measure_plain(&mut ixs, &row)?;
                    } else {
                        measure_indexes!(dkey, row, tid);
                    }
                }
            };
        }
        // (ANALYZE of a table modelled with all its indexes, those on columns and of every row:
        // the pages are the models', the tuples of each the rows. Counted, none read. A
        // VACUUM's measure, of no index, wants the rows' xmins.)
        let counted = !given_done && repack.is_none() && each.is_none() && indexes.is_some()
            && modelled.is_some() && need.is_some() && ixs.iter().all(|ix| ix.modelled.is_some());
        if counted {
            loop {
                self.ctx.check()?;
                let n = scan.fill_count(&mut batch, 4096)?;
                if n == 0 {
                    break;
                }
                rows += n;
            }
            ixs.iter_mut().for_each(|ix| ix.tuples = rows);
        }
        // Ordinary VACUUM never stamps rows or resolves raw TOAST
        // pointers here. Keep both tests outside its row loop.
        match (given_done || counted, fast, repack.is_some()) {
            (true, _, _) => {}
            (false, true, _) => measure_loop!(true, false),
            (false, false, false) => measure_loop!(false, false),
            (false, false, true) => measure_loop!(false, true),
        }
        if let Some(copy) = repack {
            copy.finish(t, self.ctx)?;
        }
        if let Some(old) = frozen {
            self.measured_xmin.set(Some((t.oid, old, oldest_xmin, toast_frozen.map(|f| (f, oldest_toast)))));
        }
        let (modelled, live) = match modelled {
            Some(n) => (Some(n), n),
            None => (None, estimated.or(kept_live.map(|k| k.0)).or(packed_live).unwrap_or_else(|| packer.pages())),
        };
        if whole {
            let m = crate::txn::unchanged::Measured { ts: snap, armed: 0, from_load: false, layout, rows, live, xmin: xmins, may_toast };
            let db = &self.ctx.sess.db;
            db.unchanged.keep(&db.store, t.oid, m);
        }
        let mut measured = Vec::with_capacity(ixs.len());
        for mut ix in ixs {
            let built = ix
                .btree_keys
                .take()
                .and_then(|keys| crate::exec::sizing::btree_build_blocks(t, &ix.bix, keys, db));
            let pages = match (ix.modelled.or(built), ix.own.take()) {
                (Some(n), _) => n as i32,
                (None, Some(own)) => own.pages(live as u32, &|| self.ctx.check_now())?,
                (None, None) => match ix.big.take().map(|b| b.pages(t, &ix.bix, self.ctx)) {
                    Some(n) => n.min(i32::MAX as u64) as i32,
                    None if own => 0,
                    None => {
                        let (pages, est) = ix.keys.pages(&ix.bix, &ix.types, &|| self.ctx.check_now())?;
                        if ix.bix.index.method == "btree" {
                            crate::exec::sizing::btree_estimated(t.oid, ix.bix.index.oid, est, db);
                        }
                        pages
                    }
                },
            };
            measured.push((ix.bix.index.oid, pages, ix.tuples as f64));
        }
        Ok(Some(RowMeasure {
            rows,
            modelled,
            live,
            estimated: estimated.is_some(),
            indexes: measured,
        }))
    }

    /// A VACUUM's measure of `t`'s heap without reading it: the one kept from the last
    /// (`txn::unchanged`), when the rows are sized alike, nothing committed in the table
    /// since and its xmins tell the oldest past the frozen one (and, with a TOAST table,
    /// none of its rows can have values out of line).
    fn unchanged_measure(&self, t: &Table, layout: u64, frozen: Option<u64>, toast_frozen: Option<u64>) -> Option<RowMeasure> {
        let db = &self.ctx.sess.db;
        let m = db.unchanged.valid(&db.store, t.oid)?;
        let snap = self.ctx.txn.borrow().snapshot_ts();
        if m.layout != layout || snap < m.ts || (toast_frozen.is_some() && m.may_toast) {
            return None;
        }
        let old = frozen?;
        let oldest = m.oldest_xmin(old)?;
        self.measured_xmin.set(Some((t.oid, old, oldest, toast_frozen.map(|f| (f, u64::MAX)))));
        crate::txn::unchanged::note_skip();
        Some(RowMeasure::new(m.rows, m.live, Vec::new()))
    }

    /// The heap tuple of decoded row `row` of `t` (columns of `types`, virtual generated
    /// columns `virt`), as `measure_rows_with` sizes a row it can't size from its stored bytes.
    fn row_tuple_size(&self, t: &Table, types: &[DataType], virt: &[usize], row: &mut [Value]) -> usize {
        let fmt = self.ctx.fmt();
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
        // (The virtual columns' values are put back for the indexes.)
        let held: Vec<(usize, Value)> = virt.iter().filter_map(|&i| row.get(i).map(|v| (i, v.clone()))).collect();
        // DROP does not rewrite old tuples: their stored values still occupy
        // space. Virtual columns, in contrast, have no stored representation.
        for &i in virt {
            if let Some(value) = row.get_mut(i) {
                *value = Value::Null;
            }
        }
        let raw = relsize::heap_tuple_len(types, row, &text);
        // Large scan values are detoasted, so use their on-page layout.
        let len = if raw <= crate::exec::sizing::TOAST_THRESHOLD {
            raw
        } else {
            crate::exec::sizing::layout(t, row, self.ctx, &std::collections::HashSet::new()).0
        };
        for (i, v) in held {
            row[i] = v;
        }
        relsize::heap_tuple_of_len(len)
    }

    /// The heap tuple of stored row `bytes` of `t`, as `measure_rows_with` sizes it (from
    /// its stored bytes where it can).
    pub(super) fn stored_tuple_size(&self, t: &Table, types: &[DataType], virt: &[usize], virt_mask: &[bool], bytes: &[u8]) -> Result<usize> {
        let stored = crate::storage::row::stored_tuple_len(crate::exec::scan::row_data(bytes)?, types, virt_mask);
        Ok(match stored.filter(|&len| len <= crate::exec::sizing::TOAST_THRESHOLD) {
            Some(len) => relsize::heap_tuple_of_len(len),
            None => self.row_tuple_size(t, types, virt, &mut crate::exec::scan::decode_table_row(t, bytes)?),
        })
    }

    /// The live heap pages (and rows) of `t`'s measure kept from its last (`txn::unchanged`), while
    /// nothing changed in it since, its rows are sized alike, the snapshot `snap` sees what
    /// the measure did and the transaction wrote none of its rows.
    pub(super) fn kept_live(&self, t: &Table, layout: u64, snap: u64) -> Option<(i32, usize)> {
        let db = &self.ctx.sess.db;
        let m = db.unchanged.valid(&db.store, t.oid)?;
        if m.layout != layout || snap < m.ts {
            return None;
        }
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let end = crate::storage::keys::prefix_end(&start);
        if self.ctx.txn.borrow().wrote_in(&start, &end).ok()? {
            return None;
        }
        Some((m.live, m.rows))
    }

    /// pg_class stats of indexes measured (`measure_rows`).
    fn store_index_measures(&mut self, indexes: Vec<(u32, i32, f64)>) {
        for (oid, pages, tuples) in indexes {
            self.cat.relstats.insert(
                oid,
                RelStats {
                    pages,
                    tuples,
                    allvisible: 0,
                    allfrozen: 0,
                },
            );
        }
    }
}

/// The rows at the start of a table too big to model an index build sizes
/// (`measure_rows_with`).
pub(super) const SIZED_SAMPLE: usize = 256;

/// Measures taken from a rewrite's rows as given (`measure_rows_from`), not read again (tests).
#[doc(hidden)]
pub static MEASURED_FROM_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What `measure_rows` found.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RowMeasure {
    rows: usize,
    /// The heap's modelled pages (None: too big to model), else the live rows' tuples
    /// packed afresh (`Ddl::heap_pages`).
    modelled: Option<i32>,
    live: i32,
    /// `live` is the heap's estimated pages, not a measure of its live rows (an index
    /// build's: `measure_rows_with`).
    estimated: bool,
    /// (index, pages, tuples).
    indexes: Vec<(u32, i32, f64)>,
}

impl RowMeasure {
    /// The measure of a table too big to model (`parbuild`).
    pub(super) fn new(rows: usize, live: i32, indexes: Vec<(u32, i32, f64)>) -> RowMeasure {
        RowMeasure {
            rows,
            modelled: None,
            live,
            estimated: false,
            indexes,
        }
    }

    /// The pages of an index that its build measured (`measure_rows_with`'s `own`).
    pub(super) fn set_pages(&mut self, index: u32, pages: i32) {
        if let Some(i) = self.indexes.iter_mut().find(|i| i.0 == index) {
            i.1 = pages;
        }
    }

    /// The measure `all`, of builds over the same rows, with `m`'s index.
    pub(super) fn add(all: &mut Option<RowMeasure>, m: &RowMeasure) {
        let Some(all) = all else {
            *all = Some(m.clone());
            return;
        };
        if all.estimated && !m.estimated {
            (all.live, all.estimated) = (m.live, false);
        }
        all.indexes.retain(|i| m.indexes.iter().all(|x| x.0 != i.0));
        all.indexes.extend_from_slice(&m.indexes);
    }

    /// The measure when it has all of `indexes`, of those alone, and of the heap's rows.
    pub(super) fn of(self, indexes: &[crate::catalog::Index]) -> Option<RowMeasure> {
        let found: Option<Vec<_>> = indexes.iter().map(|ix| self.indexes.iter().find(|m| m.0 == ix.oid).copied()).collect();
        found.filter(|_| !self.estimated).map(|indexes| RowMeasure { indexes, ..self })
    }

    /// `new`, its heap's pages the estimate when `estimated` (`measure_rows_with`'s).
    pub(super) fn with_estimate(rows: usize, live: i32, estimated: bool, indexes: Vec<(u32, i32, f64)>) -> RowMeasure {
        RowMeasure { estimated, ..RowMeasure::new(rows, live, indexes) }
    }
}

/// A btree's pages by its keys (sort key, key bytes, index tuple size; `measure_rows_with`):
/// sorted, deduplicated where PostgreSQL's btree would, packed as its build packs them.
/// The pages of a btree built over these keys (`relsize::btree_pages`), with the build's
/// leaves summarized (`sizing::btest`).
pub(super) fn btree_pages_est(
    bix: &crate::sql::plan::BoundIndex,
    types: &[DataType],
    keys: &mut Vec<MeasureKey>,
) -> (i32, crate::exec::sizing::btest::BtEst) {
    sort_measure_keys(keys);
    let n = keys.len();
    btree_pages_sorted(bix, types, std::mem::take(keys).into_iter(), n)
}

/// `btree_pages_est` of keys given in their order (`n` of them): a parallel build's
/// participants' sorted keys merged, without putting them in one list first.
pub(super) fn btree_pages_sorted(
    bix: &crate::sql::plan::BoundIndex,
    types: &[DataType],
    keys: impl Iterator<Item = MeasureKey>,
    _n: usize,
) -> (i32, crate::exec::sizing::btest::BtEst) {
    let mut b = BtreeMeasure::new(bix, types);
    let mut group: Option<(MeasureKey, usize)> = None;
    for k in keys {
        match &mut group {
            Some((g, count)) if b.dedup && g.0 == k.0 && g.1 == k.1 => *count += 1,
            _ => {
                if let Some((g, count)) = group.replace((k, 1)) {
                    b.group((g.0[0] as u128) << 64 | g.0[1] as u128, g.2, count);
                }
            }
        }
    }
    if let Some((g, count)) = group {
        b.group((g.0[0] as u128) << 64 | g.0[1] as u128, g.2, count);
    }
    b.finish()
}

/// `btree_pages_sorted`'s builder, given its keys' groups: each group of keys equal where the
/// btree deduplicates (`dedup`; else each key its own group), in order.
pub(super) struct BtreeMeasure {
    pub(super) dedup: bool,
    b: crate::exec::sizing::btest::EstBuilder,
}

impl BtreeMeasure {
    pub(super) fn new(bix: &crate::sql::plan::BoundIndex, types: &[DataType]) -> BtreeMeasure {
        let dedup = !bix.index.unique
            && bix.index.include.is_empty()
            && types.iter().all(relsize::equal_image)
            && bix.colls.iter().flatten().all(|k| k.coll.deterministic);
        BtreeMeasure { dedup, b: crate::exec::sizing::btest::EstBuilder::new(dedup) }
    }

    /// `count` keys whose sort key's first 16 bytes are `key` (`btest::key_prefix`), each
    /// index tuple `size` bytes.
    pub(super) fn group(&mut self, key: u128, size: u32, count: usize) {
        let base = size as usize;
        // (One key, a unique index's every group: `posting_split`'s one plain tuple.)
        if count == 1 {
            self.b.push(base, base, key, 1, true, base);
            return;
        }
        let mut first = true;
        let b = &mut self.b;
        relsize::posting_split(base, count, |size, pivot, tids| {
            b.push(size, pivot, key, tids, first, base);
            first = false;
        });
    }

    pub(super) fn finish(self) -> (i32, crate::exec::sizing::btest::BtEst) {
        self.b.finish()
    }
}

impl Ddl<'_, '_> {
    /// The heap's pages as `measure_rows` found them: a table too big to model keeps its
    /// estimated pages (its file doesn't shrink), the space past the live rows free.
    fn heap_pages(&self, t: &Table, m: &RowMeasure) -> i32 {
        match m.modelled {
            Some(n) => n,
            None if m.estimated => m.live,
            None => crate::exec::sizing::measured_live(t.oid, m.live.max(0) as u32, &self.ctx.sess.db)
                .map_or(m.live, |p| p as i32),
        }
    }
}

/// A btree measure's key: its sort key's first 16 bytes (`key_prefix`), the rest of the key
/// when it is longer, and the index tuple's size. Keys are prefix-free, so equal prefixes of
/// keys of up to 16 bytes are equal keys, and no copy of those is kept to compare. (None, not
/// an empty `Vec`: comparing two empty `Vec`s ran memcmp over their dangling pointers, a
/// microcode assist of about 80 ns each, an eighth of a CREATE INDEX. Two words and a `u32`,
/// not a `u128` and a `usize`: 40 bytes a key, not 48, which a big build holds a million of.)
pub(super) type MeasureKey = ([u64; 2], Option<Box<[u8]>>, u32);

/// Measure keys in their order: by the first 16 bytes, then the key, then the size (the
/// keys' order, the prefix compared without reading the key), a byte of the prefix at a time
/// (`radix_sort_by`). Unstable: keys equal as (key, size) are interchangeable.
pub(super) fn sort_measure_keys(keys: &mut [MeasureKey]) {
    crate::sort::radix_sort_by(keys, |k| k.0, |a, b| a.cmp(b));
}

/// The measure's key of the index tuple of `size` bytes with sort key `sort` (`key_bytes`).
pub(super) fn measure_key(sort: &[u8], size: usize) -> MeasureKey {
    (key_prefix(sort), (sort.len() > 16).then(|| sort.into()), size as u32)
}

/// A sort key's first 16 bytes as two big-endian words, zero-padded: ordering by them, then by
/// the whole key, orders keys as the whole key does.
fn key_prefix(k: &[u8]) -> [u64; 2] {
    let mut b = [0u8; 16];
    let n = k.len().min(16);
    b[..n].copy_from_slice(&k[..n]);
    let (hi, lo) = b.split_at(8);
    [u64::from_be_bytes(hi.try_into().unwrap()), u64::from_be_bytes(lo.try_into().unwrap())]
}

/// A boolean VACUUM option's value (no argument: true).
fn bool_option(d: &pb::DefElem) -> Result<bool> {
    let Some(arg) = d.arg.as_deref() else {
        return Ok(true);
    };
    let v = match inner(arg) {
        Some(NodeEnum::Integer(i)) => match i.ival {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        _ => const_str(arg).and_then(|s| match s.to_ascii_lowercase().as_str() {
            "true" | "on" => Some(true),
            "false" | "off" => Some(false),
            _ => None,
        }),
    };
    v.ok_or_else(|| {
        Error::new(
            code::SYNTAX_ERROR,
            format!("{} requires a Boolean value", d.defname),
        )
    })
}

/// CLUSTER needs a valid, complete btree index.
fn check_clusterable(ix: &Index) -> Result<()> {
    if ix.method != "btree" {
        return Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            format!(
                "cannot cluster on index \"{}\" because access method does not support clustering",
                ix.name
            ),
        ));
    }
    if ix.predicate.is_some() {
        return Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("cannot cluster on partial index \"{}\"", ix.name),
        ));
    }
    if !ix.valid {
        return Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            format!("cannot cluster on invalid index \"{}\"", ix.name),
        ));
    }
    Ok(())
}

/// `pg_toast.pg_toast_N` of a built-in catalog, with `index` its TOAST index (or none given).
fn builtin_toast_index(rv: &pb::RangeVar, index: &str) -> bool {
    use crate::catalog::static_rows::{oid_at, rows};
    use crate::catalog::system::SysTable;
    const PG_TOAST_NAMESPACE: u32 = 99;
    if rv.schemaname != "pg_toast" || !rv.relname.starts_with("pg_toast_") {
        return false;
    }
    let class = rows(SysTable::PgClass);
    let named = |name: &str, kind: u8| {
        class.iter().any(|r| {
            matches!(&r[1], Value::Text(n) if &**n == name)
                && oid_at(r, 2) == PG_TOAST_NAMESPACE
                && match &r[17] {
                    Value::Char(k) => *k == kind,
                    Value::Text(k) => k.as_bytes() == [kind],
                    _ => false,
                }
        })
    };
    named(&rv.relname, b't')
        && (index.is_empty() || (index == format!("{}_index", rv.relname) && named(index, b'i')))
}

enum ClusterInput {
    Decoded(Vec<crate::exec::Row>, Vec<u64>, Vec<Copied>),
    Stored(ClusterPacked, Vec<usize>),
    /// Past maintenance_work_mem: each row after a byte that says how it is there (`Ddl::write_cluster_sorted`).
    Sorted(crate::exec::bytesort::ByteSort),
}

/// What CLUSTER holds of a row besides itself (`row_memory`), from above: its xmin, its place in the new order, its new key and TID.
const CLUSTER_ROW: usize = 96;

/// How a row of `ClusterInput::Sorted` is there: as it was stored, to be copied (`ClusterPacked::takes`), or its xmin and values.
const COPIED: u8 = 1;
const VALUES: u8 = 0;

#[derive(Default)]
struct ClusterPacked {
    data: Vec<u8>,
    rows: Vec<(std::ops::Range<usize>, usize)>,
}

impl ClusterPacked {
    /// Only complete, inline tuples that need neither TOAST processing
    /// nor a missing value. The ordinary decoder already validated them.
    fn push(&mut self, bytes: &[u8], types: &[DataType]) -> Result<bool> {
        let Some(len) = Self::takes(bytes, types)? else { return Ok(false) };
        let start = self.data.len();
        self.data.extend_from_slice(bytes);
        self.rows.push((start..self.data.len(), len));
        Ok(true)
    }

    /// The tuple length of a row that can be copied as it is stored.
    fn takes(bytes: &[u8], types: &[DataType]) -> Result<Option<usize>> {
        let data = crate::exec::scan::row_data(bytes)?;
        let mut pos = 0;
        if data.len() >= crate::exec::toast::MIN_THRESHOLD || crate::storage::toast::has_external(bytes)
            || crate::storage::sst::get_varint(data, &mut pos)? as usize != types.len()
        {
            return Ok(None);
        }
        Ok(crate::storage::row::stored_tuple_len(data, types, &[]).filter(|len| *len <= crate::exec::sizing::TOAST_THRESHOLD))
    }

    fn decode(self, t: &Table, ctx: &crate::exec::ExecCtx) -> Result<Vec<(crate::exec::Row, u64)>> {
        self.rows.into_iter().map(|(range, _)| {
            ctx.check()?;
            let bytes = &self.data[range];
            Ok((crate::exec::scan::decode_table_row(t, bytes)?, crate::exec::scan::row_xmin(bytes)?))
        }).collect()
    }
}

/// A row of `ClusterInput::Sorted` that is to be written anew.
fn push_values(sort: &mut crate::exec::bytesort::ByteSort, key: &[u8], row: &[crate::types::Value], xmin: u64) -> Result<()> {
    let mut head = [VALUES; 9];
    head[1..].copy_from_slice(&xmin.to_le_bytes());
    sort.push(key, [&head, &crate::storage::row::encode_row(row)])
}

/// Which rows a CLUSTER copy holds a row as (`Ddl::snapshot_and_latest`), with its xmin.
#[derive(Clone, Copy)]
enum Copied {
    /// The newest version, the one the transaction sees too.
    Both(u64),
    /// Committed after the transaction's snapshot: it doesn't see it, the commit keeps it.
    Newer(u64),
    /// Only the transaction's snapshot sees it: true, changed since; false, deleted since.
    Older(u64, bool),
}

/// The rows a CLUSTER held out of the transaction's writes for its commit
/// (`Txn::RewriteView`) go in, with their index entries, and those only its snapshot saw go
/// out: at the commit (or PREPARE), and before a statement that reads or changes the table
/// otherwise (`ddl::execute`; the transaction sees the newest rows from then on).
pub fn apply_rewrite_views(ctx: &crate::exec::ExecCtx, table: Option<u32>) -> Result<()> {
    if !ctx.txn.borrow().has_rewrite_views() {
        return Ok(());
    }
    let views = ctx.txn.borrow_mut().take_rewrite_views(table);
    for (oid, gone, puts) in views {
        let Some(t) = ctx.catalog().tables.get(&oid).cloned() else { continue };
        let bixs = crate::sql::binder::bound_indexes(&t, ctx)?;
        for key in &gone {
            let Some(bytes) = ctx.txn.borrow().get(key)? else { continue };
            let row = crate::exec::scan::decode_table_row(&t, &bytes)?;
            crate::exec::dml::delete_index_entries(&t, &bixs, &row, key, false, ctx)?;
            crate::exec::sizing::deleted(&t, &bixs, key, &row, ctx)?;
            let mut txn = ctx.txn.borrow_mut();
            if let Some((lo, hi)) = crate::storage::toast::value_range(key, key) {
                for (k, v) in txn.writes_in(&lo, &hi)? {
                    if v.is_some() {
                        txn.delete(k)?;
                    }
                }
            }
            txn.delete(key.clone())?;
        }
        for p in puts.iter() {
            for (k, v) in &p.kvs {
                ctx.txn.borrow_mut().put(k.clone(), v.to_vec())?;
            }
            crate::exec::dml::put_index_entries(&t, &bixs, &p.row, &p.key, ctx)?;
        }
    }
    Ok(())
}

/// Row `r`'s xmin from its column block (`measure_rows_with`, a row left unmade). Out of line: the
/// loop's code for rows made, format 4's, stays as it was.
#[inline(never)]
fn block_xmin(blk: &crate::storage::sst::Block, r: u32) -> u64 {
    blk.col_dir().expect("a column block").xmin_of(&blk.data()[..], r as usize)
}

