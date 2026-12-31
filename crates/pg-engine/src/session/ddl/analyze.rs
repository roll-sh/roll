//! ANALYZE's column statistics (pg_statistic), computed from a sample of the rows the way
//! Postgres's std_typanalyze (compute_scalar_stats / compute_distinct_stats /
//! compute_trivial_stats), array_typanalyze and range_typanalyze do.

use super::Ddl;
use crate::catalog::{ColStats, IndexKey, RelStats, StatExt, StatExtData, StatSlot, Table, relsize};
use crate::error::Result;
use crate::error::code;
use crate::exec::Row;
use crate::types::text::FormatCtx;
use crate::types::{DataType, Value};
use std::cmp::Ordering;
use std::sync::Arc;

const KIND_MCV: i16 = 1;
const KIND_HISTOGRAM: i16 = 2;
const KIND_CORRELATION: i16 = 3;
const KIND_MCELEM: i16 = 4;
const KIND_DECHIST: i16 = 5;
const KIND_RANGE_LENGTH: i16 = 6;
const KIND_BOUNDS: i16 = 7;
/// Values wider than this are left out of the MCV list and histogram.
const WIDTH_THRESHOLD: usize = 1024;
const ARRAY_WIDTH_THRESHOLD: usize = 0x10000;
const FLOAT8_LT: u32 = 672;

/// Ends the backend's progress report (pgstat_progress_end_command), on errors too.
pub(super) struct ProgressEnd<'a>(pub(super) &'a crate::session::state::Progress);

impl Drop for ProgressEnd<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// One column (or index expression) to analyze.
struct Target {
    attnum: i16,
    ty: DataType,
    coll: u32,
    stattarget: i32,
    /// An expression's values, new datums with full 4-byte varlena headers rather than the
    /// stored rows' short ones.
    fresh: bool,
}

impl Ddl<'_, '_> {
    /// default_statistics_target.
    fn default_target(&self) -> i32 {
        self.ctx
            .sess
            .settings
            .borrow()
            .int("default_statistics_target") as i32
    }

    /// ANALYZE of system catalog `st` (`only`: just those columns): its columns' statistics
    /// from the rows it shows, stored as a table's (they replace initdb's,
    /// `system::initdb_colstats`), and its pg_class counts.
    pub(super) fn analyze_catalog(&mut self, st: crate::catalog::system::SysTable, only: &[String]) -> Result<()> {
        let t = crate::sql::paths::sys_table(st);
        let rows = self.as_owner(t.owner, |d| d.analyze_columns(&t, only, false))?.unwrap_or(0);
        let pages = crate::sql::paths::sys_size(st, self.ctx).pages as i32;
        // (relallvisible: visibilitymap_count, the pages initdb's or the last VACUUM's
        // left all-visible.)
        let (allvisible, allfrozen) = match self.cat.relstats.get(&st.oid()) {
            Some(s) if s.pages >= 0 => (s.allvisible, s.allfrozen),
            _ => {
                let p = crate::catalog::static_rows::initdb_class_sizes().get(&st.oid()).map_or(0, |s| s.0 as i32);
                (p, p)
            }
        };
        self.cat.relstats.insert(
            st.oid(),
            RelStats { pages, tuples: rows as f64, allvisible: allvisible.min(pages), allfrozen: allfrozen.min(pages) },
        );
        Ok(())
    }

    /// ANALYZE `t`'s columns (just `only`, when listed) and, with no column list, its index
    /// expressions. `inherit`: the statistics of the whole inheritance tree (parent first,
    /// then its children).
    pub(super) fn analyze_columns(
        &mut self,
        t: &Table,
        only: &[String],
        inherit: bool,
    ) -> Result<Option<usize>> {
        // pg_stat_progress_analyze: acquiring (inherited) sample rows.
        let progress = self.ctx.sess.progress.clone();
        progress.start(crate::session::state::Progress::ANALYZE, t.oid);
        progress.set(0, if inherit { 2 } else { 1 });
        let _ended = ProgressEnd(&progress);
        let default = self.default_target();
        let mut targets: Vec<Target> = Vec::new();
        for (i, c) in t.columns.iter().enumerate() {
            if c.dropped || c.virtual_gen || !only.is_empty() && !only.contains(&c.name) {
                continue;
            }
            let stattarget = c
                .stattarget
                .map_or(default, |s| if s < 0 { default } else { s as i32 });
            if stattarget == 0 {
                continue;
            }
            targets.push(Target {
                attnum: i as i16 + 1,
                ty: c.ty.clone(),
                // (A made collation's oid too: the catalog's.)
                coll: match &c.collation {
                    Some(n) if crate::catalog::system::type_collation(&c.ty) != 0 => {
                        crate::types::collation::def_by_name(&self.cat, n).map_or(100, |d| d.oid)
                    }
                    _ => crate::catalog::system::column_collation(c),
                },
                stattarget,
                fresh: false,
            });
        }
        // Index expressions (only for the table's own rows).
        let mut index_targets: Vec<(crate::sql::plan::BoundIndex, Vec<Target>)> = Vec::new();
        if !inherit && only.is_empty() && t.partkey.is_none() {
            for bix in self.binder().bound_indexes(&Arc::new(t.clone()))? {
                let mut cols = Vec::new();
                for (i, (c, k)) in bix.index.columns.iter().zip(&bix.keys).enumerate() {
                    if !matches!(c.key, IndexKey::Expr(_)) {
                        continue;
                    }
                    let stattarget = c
                        .stattarget
                        .map_or(default, |s| if s < 0 { default } else { s as i32 });
                    if stattarget == 0 {
                        continue;
                    }
                    let ty = k.ty();
                    let coll = match &c.collation {
                        Some(n) if crate::catalog::system::type_collation(&ty) != 0 => {
                            crate::types::collation::def_by_name(&self.cat, n).map_or(100, |d| d.oid)
                        }
                        _ => crate::catalog::system::type_collation(&ty),
                    };
                    cols.push(Target {
                        attnum: i as i16 + 1,
                        ty,
                        coll,
                        stattarget,
                        fresh: fresh_value(k),
                    });
                }
                if !cols.is_empty() {
                    index_targets.push((bix, cols));
                }
            }
        }
        let max_target = targets
            .iter()
            .chain(index_targets.iter().flat_map(|(_, c)| c))
            .map(|c| c.stattarget)
            .max()
            .unwrap_or(0);
        // The sample: every row while they fit in 300 × the largest target, else
        // acquire_sample_rows's: a reservoir sample (Vitter's algorithm R, as its
        // reservoir), from a fixed seed so it repeats (evenly spaced rows would alias with
        // periodic data), of the rows of that many of the table's pages, all of them when it
        // has fewer (`sampled_blocks`). Taken as the rows are read: only the reservoir is
        // held.
        let want = 300 * max_target.max(1) as usize;
        // (do_analyze_rel's targrows: 100 without a column to analyze.)
        self.targrows = if max_target > 0 { want } else { 100 };
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        // (Each kept row with its place in the table; a stored row is decoded only once it
        // is in the sample at the end, the same picks.)
        let mut reservoir: Vec<(usize, std::result::Result<Row, Vec<u8>>)> = Vec::new();
        let mut total = 0usize;
        let mut offer = |row: &mut dyn FnMut() -> std::result::Result<Row, Vec<u8>>| {
            if total < want {
                reservoir.push((total, row()));
            } else {
                let j = (next() % (total as u64 + 1)) as usize;
                if j < want {
                    reservoir[j] = (total, row());
                }
            }
            total += 1;
        };
        let (mut all_rows, mut sampled) = (0usize, false);
        // (The rows of the table's own storage, when that is what was read: how many there
        // are is what the caller would count again.)
        let mut local = None;
        if inherit {
            for row in self.inherited_rows(t)? {
                let mut row = Some(row);
                offer(&mut || Ok(row.take().unwrap()));
            }
        } else if t.foreign.is_some() && crate::ext::postgres_fdw::scan::is_postgres_fdw(&self.cat, t) {
            // postgresAcquireSampleRowsFunc: the remote table's rows, sampled remotely when
            // it has more than the sample takes; its pages and rows are pg_class's.
            let s = crate::ext::postgres_fdw::scan::remote_sample(t, self.ctx, want, &mut |row| {
                let mut row = Some(row);
                offer(&mut || Ok(row.take().unwrap()));
            })?;
            self.cat.relstats.insert(t.oid, RelStats { pages: s.pages, tuples: s.total, allvisible: 0, allfrozen: 0 });
            if s.sampled {
                (all_rows, sampled) = (s.total as usize, true);
            }
        } else if crate::ext::file_fdw::is_file_table(&self.cat, t) {
            // file_fdw's file_acquire_sample_rows.
            for row in crate::ext::file_fdw::read_all(t, self.ctx)? {
                let mut row = Some(row);
                offer(&mut || Ok(row.take().unwrap()));
            }
        } else if let Some(st) = crate::sql::paths::stand_in_of(t) {
            // A system catalog: the rows it shows.
            let rows = crate::catalog::system::rows(st, self.ctx)?;
            local = Some(rows.len());
            for row in rows {
                let mut row = Some(row);
                offer(&mut || Ok(row.take().unwrap()));
            }
        } else {
            let start = crate::storage::keys::index_prefix(t.oid, 0);
            let end = crate::storage::keys::prefix_end(&start);
            let (pages, tuples) = self
                .cat
                .relstats
                .get(&t.oid)
                .map_or((0, 0.0), |s| (s.pages.max(0) as usize, s.tuples));
            let estimated = crate::exec::sizing::is_estimated(t.oid, &self.ctx.sess.db);
            // (Rows map to pages by the tuples last counted: none yet, every row is offered;
            // unless pages are row id ranges, below.)
            let chosen = if tuples > 0.0 || estimated && t.has_rowid() { sampled_blocks(pages, want) } else { None };
            progress.set(1, chosen.as_ref().map_or(pages, |c| c.iter().filter(|b| **b).count()) as i64);
            let (mut block, mut blocks_done) = (usize::MAX, 0i64);
            // A table too big to model, keyed by row ids, sampled by pages: only the chosen
            // pages are read, each a row id range of the estimate's pages over the ids there
            // are (acquire_sample_rows' two stages: the block sampler, then the reservoir),
            // and its tuples are estimated from them, as PostgreSQL's are.
            let ranges = match &chosen {
                Some(c) if estimated && t.has_rowid() => self.rowid_blocks(t, &start, &end, c)?,
                _ => None,
            };
            if let Some(ranges) = ranges {
                let mut seen = 0usize;
                // (Chosen pages next to each other are read by one scan, each page's rows
                // those before its range's end: a seek per page was most of a big table's
                // ANALYZE when it reads every page.)
                let mut i = 0;
                while i < ranges.len() {
                    let mut j = i + 1;
                    while j < ranges.len() && ranges[j].0 == ranges[j - 1].1 {
                        j += 1;
                    }
                    let mut at = i;
                    let mut page = || -> Result<()> {
                        self.ctx.check()?;
                        blocks_done += 1;
                        progress.set(2, blocks_done);
                        self.vacuum_delay_point(1)
                    };
                    page()?;
                    // (A batch at a time: the rows by reference, as a scan node reads them,
                    // not a copy of each row's key and value.)
                    let mut scan = self.ctx.txn.borrow().scan(&ranges[i].0, &ranges[j - 1].1);
                    let mut batch = crate::storage::batch::RowBatch::default();
                    let (mut lz, cols) = (crate::storage::batch::LazyRows::default(), scan.has_cols());
                    loop {
                        if batch.pos() >= batch.len() {
                            batch.clear();
                            fill_sample(&mut scan, &mut batch, &mut lz, cols)?;
                            if batch.is_empty() {
                                break;
                            }
                        }
                        let row = batch.pos();
                        batch.advance();
                        let k = batch.key(row);
                        while k >= ranges[at].1.as_slice() {
                            at += 1;
                            page()?;
                        }
                        seen += 1;
                        offer(&mut || Err(stored_row(&batch, &lz, row)));
                    }
                    // (The run's last pages without rows.)
                    for _ in at + 1..j {
                        page()?;
                    }
                    i = j;
                }
                // (totalrows = floor(liverows / blocks read * total blocks + 0.5).)
                all_rows = (seen as f64 / ranges.len().max(1) as f64 * pages as f64 + 0.5) as usize;
            } else {
                // (A batch at a time: the rows by reference, as a scan node reads them, not a
                // copy of each row's key and value.)
                let db = &self.ctx.sess.db;
                let read_once = !estimated && t.indexes.is_empty() && t.pkey_index.is_none()
                    && db.unchanged.bulk_loaded(&db.store, t.oid);
                let mut scan = self.ctx.txn.borrow().scan(&start, &end);
                let mut batch = crate::storage::batch::RowBatch::default();
                let (mut lz, cols) = (crate::storage::batch::LazyRows::default(), scan.has_cols());
                let mut i = 0usize;
                loop {
                    if batch.pos() >= batch.len() {
                        batch.clear();
                        let mut fill = || fill_sample(&mut scan, &mut batch, &mut lz, cols);
                        if read_once { crate::storage::read_once(fill) } else { fill() }?;
                        if batch.is_empty() {
                            break;
                        }
                    }
                    let at = batch.pos();
                    batch.advance();
                    i += 1;
                    let i = i - 1;
                    self.ctx.check()?;
                    all_rows += 1;
                    // (The page row i is on, the rows filling the pages evenly in table order.)
                    let b = ((i as f64 * pages as f64 / tuples.max(1.0)) as usize).min(pages.max(1) - 1);
                    if let Some(c) = &chosen
                        && tuples > 0.0
                        && !c[b]
                    {
                        continue;
                    }
                    if b != block {
                        block = b;
                        blocks_done += 1;
                        progress.set(2, blocks_done);
                        self.vacuum_delay_point(1)?;
                    }
                    offer(&mut || Err(stored_row(&batch, &lz, at)));
                }
            }
            sampled = chosen.is_some();
            local = Some(all_rows);
            if estimated {
                self.sampled_counts(t, all_rows);
            } else {
                // do_analyze_rel updates index statistics even after VACUUM,
                // which can skip btree cleanup entirely. A non-partial index
                // has one entry per live row, regardless of dead entries.
                for oid in t.indexes.iter().chain(&t.pkey_index) {
                    if let Some(ix) = self.cat.indexes.get(oid)
                        && !ix.not_ready && ix.predicate.is_none()
                        && let Some(pages) = match ix.method.as_str() {
                            "btree" => crate::exec::sizing::btree_blocks(t.oid, *oid, &self.ctx.sess.db).map(|n| n as u64),
                            _ => crate::exec::sizing::fork_blocks(*oid, crate::exec::sizing::Fork::Main, self.ctx)?,
                        }
                    {
                        self.cat.relstats.insert(*oid, RelStats {
                            pages: pages.min(i32::MAX as u64) as i32, tuples: all_rows as f64, allvisible: 0, allfrozen: 0,
                        });
                    }
                }
            }
        }
        // (Sampled by pages: the table's rows all the same.)
        let total = if sampled { all_rows } else { total };
        // (In heap order, acquire_sample_rows' last step: the correlation is with a row's place,
        // which an UPDATE moves. Rows that say no place, or not theirs: as read.)
        let placed = !inherit && !crate::exec::sizing::heap_unstamped(t, self.ctx);
        let place = |r: &std::result::Result<Row, Vec<u8>>| match r {
            Err(bytes) if placed => crate::exec::scan::stored_tid(bytes),
            _ => None,
        };
        match reservoir.iter().map(|(i, r)| place(r).map(|t| (t, *i))).collect::<Option<Vec<_>>>() {
            Some(at) if !at.is_sorted() => {
                let mut order: Vec<_> = at.into_iter().zip(0..).collect();
                order.sort_unstable();
                let mut rows: Vec<_> = reservoir.into_iter().map(Some).collect();
                reservoir = order.into_iter().filter_map(|(_, i): (_, usize)| rows[i].take()).collect();
            }
            Some(_) => {}
            None => reservoir.sort_unstable_by_key(|(i, _)| *i),
        }
        let sample: Vec<Row> = reservoir
            .into_iter()
            .map(|(_, r)| match r {
                Ok(row) => Ok(row),
                Err(bytes) => crate::exec::scan::decode_table_row(t, &bytes),
            })
            .collect::<Result<_>>()?;
        if sample.is_empty() {
            return Ok(local);
        }
        progress.set(0, 3);
        let fmt = FormatCtx::default();
        let mut computed = Vec::new();
        for tg in &targets {
            let col = (tg.attnum - 1) as usize;
            let values: Vec<&Value> = sample
                .iter()
                .map(|r| r.get(col).unwrap_or(&Value::Null))
                .collect();
            if let Some(st) = self.column_stats(tg, &values, total as f64, &fmt)? {
                // (do_analyze_rel: the column's n_distinct, or n_distinct_inherited for the
                // inheritance tree's statistics, set by ALTER COLUMN ... SET, stands for what
                // the sample gave.)
                let opt = if inherit { "n_distinct_inherited=" } else { "n_distinct=" };
                let set = (t.columns.get(col).into_iter())
                    .flat_map(|c| c.options.iter())
                    .find_map(|o| o.strip_prefix(opt)?.parse::<f64>().ok())
                    .filter(|d| *d != 0.0);
                computed.push(ColStats {
                    attnum: tg.attnum,
                    inherit,
                    distinct: set.map_or(st.distinct, |d| d as f32),
                    ..st
                });
            }
        }
        store(&mut self.cat.colstats, t.oid, inherit, computed);
        self.analyze_statistics(t, &targets, &sample, total as f64, inherit, &fmt)?;
        for (bix, cols) in index_targets {
            let mut keys: Vec<Vec<Value>> = Vec::new();
            for row in &sample {
                if let Some(v) = super::table::index_values(&bix, row, self)? {
                    keys.push(v);
                }
            }
            if keys.is_empty() {
                continue;
            }
            // The index's share of the table, scaled from the sample.
            let total_index = (keys.len() as f64 * total as f64 / sample.len() as f64).ceil();
            let mut computed = Vec::new();
            for tg in &cols {
                let values: Vec<&Value> =
                    keys.iter().map(|k| &k[(tg.attnum - 1) as usize]).collect();
                if let Some(st) = self.column_stats(tg, &values, total_index, &fmt)? {
                    computed.push(ColStats {
                        attnum: tg.attnum,
                        inherit: false,
                        ..st
                    });
                }
            }
            store(&mut self.cat.colstats, bix.index.oid, false, computed);
        }
        Ok(local)
    }

    /// The row id ranges [from, to) of the `chosen` pages of a table keyed by row ids: its
    /// estimated pages laid over the ids from its first row's to its last's. None: no rows,
    /// or keys of another shape.
    fn rowid_blocks(&self, t: &Table, start: &[u8], end: &[u8], chosen: &[bool]) -> Result<Option<Vec<(Vec<u8>, Vec<u8>)>>> {
        // (A row key: the table's and index 0's ids, then the row id as an int8 key.)
        let id = |k: &[u8]| -> Option<i64> {
            let b: [u8; 8] = k.get(start.len() + 1..)?.try_into().ok()?;
            Some((u64::from_be_bytes(b) ^ (1 << 63)) as i64)
        };
        let txn = self.ctx.txn.borrow();
        let first = txn.scan(start, end).next().transpose()?.map(|(k, _)| k);
        let last = txn.scan_rev(start, end, None).next().transpose()?.map(|(k, _)| k);
        let (Some(lo), Some(hi)) = (first.as_deref().and_then(id), last.as_deref().and_then(id)) else {
            return Ok(None);
        };
        let per = (hi - lo + 1) as f64 / chosen.len() as f64;
        let key = |r: i64| crate::exec::scan::data_key(t, &[], Some(r));
        Ok(Some(
            chosen
                .iter()
                .enumerate()
                .filter(|(_, c)| **c)
                .map(|(b, _)| {
                    let to = if b + 1 == chosen.len() { hi + 1 } else { lo + ((b + 1) as f64 * per) as i64 };
                    (key(lo + (b as f64 * per) as i64), key(to))
                })
                .filter(|(a, z)| a < z)
                .collect(),
        ))
    }

    /// ANALYZE of a table too big to model, which isn't measured (`Ddl::measure_quiet`):
    /// its tuples are the rows the sample's pass read, its indexes' tuples follow them, and
    /// their pages grow with them (an index's file doesn't shrink), as PostgreSQL's ANALYZE
    /// reads the table once and takes the files' sizes.
    fn sampled_counts(&mut self, t: &Table, rows: usize) {
        let Some(st) = self.cat.relstats.get(&t.oid).copied() else {
            return;
        };
        let rows = rows as f64;
        self.cat.relstats.insert(t.oid, RelStats { tuples: rows, ..st });
        for oid in t.indexes.iter().chain(t.pkey_index.iter()) {
            let Some(s) = self.cat.relstats.get(oid).copied() else {
                continue;
            };
            let tuples = if st.tuples > 0.0 { (s.tuples * rows / st.tuples).round() } else { rows };
            let pages = if s.tuples > 0.0 && tuples > s.tuples {
                (s.pages as f64 * tuples / s.tuples).ceil() as i32
            } else {
                s.pages
            };
            self.cat.relstats.insert(*oid, RelStats { pages, tuples, ..s });
        }
    }

    /// BuildRelationExtStatistics: the statistics objects on `t`, from the same sample.
    /// `targets`: the columns analyzed; objects using any other column are skipped.
    fn analyze_statistics(
        &mut self,
        t: &Table,
        targets: &[Target],
        sample: &[Row],
        total: f64,
        inherit: bool,
        fmt: &FormatCtx,
    ) -> Result<()> {
        if targets.is_empty() {
            return Ok(());
        }
        let objs: Vec<Arc<StatExt>> = self
            .cat
            .statistics
            .values()
            .filter(|s| s.table == t.oid)
            .cloned()
            .collect();
        let ta = Arc::new(t.clone());
        let numrows = sample.len();
        for st in objs {
            let cols: Option<Vec<&Target>> = st
                .columns
                .iter()
                .map(|&c| targets.iter().find(|tg| tg.attnum == c as i16 + 1))
                .collect();
            let Some(cols) = cols else {
                let msg = format!(
                    "statistics object \"{}.{}\" could not be computed for relation \"{}.{}\"",
                    self.cat.schema_name(st.schema),
                    st.name,
                    self.cat.schema_name(t.schema),
                    t.name
                );
                self.ctx.notice(
                    crate::session::warning(code::INVALID_OBJECT_DEFINITION, msg)
                        .table(self.cat.schema_name(t.schema), &t.name),
                );
                continue;
            };
            // statext_compute_stattarget: the object's, else its columns' largest.
            let stattarget = match st.stattarget {
                Some(v) if v >= 0 => v as i32,
                _ => cols
                    .iter()
                    .map(|c| c.stattarget)
                    .max()
                    .filter(|m| *m >= 0)
                    .unwrap_or_else(|| self.default_target()),
            };
            if stattarget == 0 {
                continue;
            }
            let mut keys: Vec<StatKey> = cols
                .iter()
                .map(|c| {
                    let col = &t.columns[c.attnum as usize - 1];
                    let values = sample
                        .iter()
                        .map(|r| r.get(c.attnum as usize - 1).cloned().unwrap_or(Value::Null))
                        .collect();
                    StatKey {
                        attnum: c.attnum,
                        ty: c.ty.clone(),
                        type_oid: col.domain.unwrap_or_else(|| c.ty.oid()),
                        coll: c.coll,
                        values,
                        fresh: false,
                    }
                })
                .collect();
            for (i, e) in st.exprs.iter().enumerate() {
                let ex = self.binder().bind_def_at(crate::sql::binder::place::Place::Key(&ta), e)?;
                let values = sample
                    .iter()
                    .map(|r| crate::sql::expr::eval(&ex, r, self.ctx))
                    .collect::<Result<Vec<_>>>()?;
                let ty = ex.ty();
                keys.push(StatKey {
                    attnum: -(i as i16) - 1,
                    type_oid: ty.oid(),
                    coll: crate::catalog::system::type_collation(&ty),
                    ty,
                    values,
                    fresh: fresh_value(&ex),
                });
            }
            let cmps: Vec<Box<dyn Fn(&Value, &Value) -> Ordering>> =
                keys.iter().map(|k| value_cmp(&self.cat, &k.ty, k.coll)).collect();
            // Rows with a value too wide to sort (build_sorted_items leaves them out).
            let wide: Vec<Vec<bool>> = keys
                .iter()
                .map(|k| {
                    let text =
                        |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
                    k.values
                        .iter()
                        .map(|v| {
                            !v.is_null()
                                && relsize::typlen(&k.ty) < 0
                                && relsize::datum_width(v, &k.ty, &text) > WIDTH_THRESHOLD
                        })
                        .collect()
                })
                .collect();
            let sets = StatSets {
                keys: &keys,
                cmps: &cmps,
                wide: &wide,
                numrows,
            };
            let mut data = StatExtData {
                inherit,
                ..Default::default()
            };
            for kind in st.stxkind() {
                match kind {
                    'd' => data.ndistinct = Some(sets.ndistinct(total)),
                    'f' => data.dependencies = sets.dependencies(),
                    'm' => {
                        let enum_oid = |ty: u32, label: &str| {
                            self.cat
                                .enums
                                .get(&ty)
                                .and_then(|e| {
                                    e.labels
                                        .iter()
                                        .position(|l| l == label)
                                        .map(|i| e.label_oid(i))
                                })
                                .unwrap_or(0)
                        };
                        data.mcv = sets.mcv(total, stattarget as usize, &enum_oid);
                    }
                    'e' => {
                        let mut out = Vec::new();
                        for k in &keys[cols.len()..] {
                            let tg = Target {
                                attnum: 0,
                                ty: k.ty.clone(),
                                coll: k.coll,
                                stattarget,
                                fresh: k.fresh,
                            };
                            let vals: Vec<&Value> = k.values.iter().collect();
                            out.push(self.column_stats(&tg, &vals, numrows as f64, fmt)?.map(
                                |cs| ColStats {
                                    attnum: 0,
                                    inherit: false,
                                    ..cs
                                },
                            ));
                        }
                        data.exprs = Some(out);
                    }
                    _ => {}
                }
            }
            let mut new = (*st).clone();
            new.data.retain(|d| d.inherit != inherit);
            new.data.push(data);
            new.data.sort_by_key(|d| d.inherit);
            self.cat.statistics.insert(st.oid, Arc::new(new));
        }
        Ok(())
    }

    /// An inheritance tree's rows in the parent's column order: the parent's own, then each
    /// child's.
    fn inherited_rows(&self, t: &Table) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        for oid in self.cat.inheritors(t.oid) {
            let Some(c) = self.cat.tables.get(&oid).cloned() else {
                continue;
            };
            if c.partkey.is_some() {
                continue;
            }
            let map: Vec<Option<usize>> = t
                .columns
                .iter()
                .map(|pc| {
                    if pc.dropped {
                        None
                    } else {
                        c.column_index(&pc.name)
                    }
                })
                .collect();
            for (_, r) in self.table_rows(&c)? {
                out.push(
                    map.iter()
                        .map(|m| m.map_or(Value::Null, |i| r[i].clone()))
                        .collect(),
                );
            }
        }
        Ok(out)
    }

    /// The statistics of one column over its sampled values (`None`: nothing to store).
    fn column_stats(
        &self,
        tg: &Target,
        values: &[&Value],
        total: f64,
        fmt: &FormatCtx,
    ) -> Result<Option<ColStats>> {
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
        let width = |v: &Value| match relsize::datum_width(v, &tg.ty, &text) {
            // A short header (1 byte) where a new datum has 4.
            w if tg.fresh && relsize::typlen(&tg.ty) == -1 && w <= 127 => w + 3,
            w => w,
        };
        let raw = |v: &Value| {
            if relsize::typlen(&tg.ty) < 0 {
                relsize::datum_width(v, &tg.ty, &text)
            } else {
                0
            }
        };
        match &tg.ty {
            DataType::Range(rt) | DataType::Multirange(rt) => {
                let ranges: Vec<Option<crate::types::range::Range>> = values
                    .iter()
                    .map(|v| match v {
                        Value::Range(r) => Some((**r).clone()),
                        Value::Multirange(m) => Some(match (m.first(), m.last()) {
                            (Some(a), Some(b)) => crate::types::range::Range {
                                empty: false,
                                lower: a.lower.clone(),
                                upper: b.upper.clone(),
                                lower_inc: a.lower_inc,
                                upper_inc: b.upper_inc,
                            },
                            _ => crate::types::range::Range::empty(),
                        }),
                        _ => None,
                    })
                    .collect();
                let widths: Vec<usize> = values
                    .iter()
                    .filter(|v| !v.is_null())
                    .map(|v| width(v))
                    .collect();
                return Ok(self.range_stats(tg, rt, &ranges, &widths, fmt));
            }
            _ => {}
        }
        if tg.ty == DataType::TsVector {
            return Ok(Some(tsvector_stats(tg, values, &width)));
        }
        let (eq, lt) = type_ops(&self.cat, &tg.ty);
        // (Values sort and compare under the column's collation, attcollation: a
        // non-byte-order one's groups and order are its own.)
        let coll = type_coll(&self.cat, &tg.ty, tg.coll);
        let mut st = if lt != 0 {
            scalar_stats(tg, values, total, eq, lt, &width, &raw, fmt, coll.as_deref())
        } else if eq != 0 {
            distinct_stats(tg, values, total, eq, &width, &raw, fmt)
        } else {
            trivial_stats(&tg.ty, values, &width)
        };
        if let (Some(st), DataType::Array(elem)) = (&mut st, &tg.ty) {
            let (eeq, elt) = type_ops(&self.cat, elem);
            if eeq != 0 && elt != 0 && self.cat.type_hashable(elem) {
                array_stats(tg, elem, eeq, values, st, &raw, fmt, coll.as_deref());
            }
        }
        Ok(st)
    }

    /// compute_range_stats: a bounds histogram and a length histogram with the empty fraction.
    fn range_stats(
        &self,
        tg: &Target,
        rt: &crate::types::range::RangeType,
        ranges: &[Option<crate::types::range::Range>],
        widths: &[usize],
        fmt: &FormatCtx,
    ) -> Option<ColStats> {
        let samplerows = ranges.len();
        let null_cnt = ranges.iter().filter(|r| r.is_none()).count();
        let non_null = samplerows - null_cnt;
        if non_null == 0 {
            return (null_cnt > 0).then(|| ColStats {
                attnum: 0,
                inherit: false,
                nullfrac: 1.0,
                width: 0,
                distinct: 0.0,
                slots: Vec::new(),
            });
        }
        let nonempty: Vec<&crate::types::range::Range> =
            ranges.iter().flatten().filter(|r| !r.empty).collect();
        let empty_cnt = non_null - nonempty.len();
        let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
        let mut st = ColStats {
            attnum: 0,
            inherit: false,
            nullfrac,
            width: (widths.iter().sum::<usize>() as f64 / non_null as f64) as i32,
            distinct: -(1.0 - nullfrac as f64) as f32,
            slots: Vec::new(),
        };
        let num_bins = tg.stattarget as usize;
        let range_ty = DataType::Range(Arc::new(rt.clone()));
        let _g = crate::types::range::under(rt.coll().or_else(|| crate::types::collation::for_type(&self.cat, &rt.subtype)));
        let mut lengths: Vec<f64> = Vec::new();
        if nonempty.len() >= 2 {
            let mut lowers: Vec<crate::types::range::Bound> =
                nonempty.iter().map(|r| r.lower_bound()).collect();
            let mut uppers: Vec<crate::types::range::Bound> =
                nonempty.iter().map(|r| r.upper_bound()).collect();
            lowers.sort_by(crate::types::range::cmp_bounds);
            uppers.sort_by(crate::types::range::cmp_bounds);
            let picks = evenly(nonempty.len(), num_bins);
            let vals: Vec<String> = picks
                .iter()
                .map(|&p| {
                    let r = crate::types::range::Range {
                        empty: false,
                        lower: lowers[p].val.clone(),
                        upper: uppers[p].val.clone(),
                        lower_inc: lowers[p].inclusive,
                        upper_inc: uppers[p].inclusive,
                    };
                    crate::types::text::format_value(&Value::Range(Arc::new(r)), &range_ty, fmt)
                })
                .collect();
            st.slots.push(StatSlot {
                kind: KIND_BOUNDS,
                op: 0,
                coll: 0,
                numbers: None,
                values: Some((range_ty.clone(), vals)),
                parsed: Default::default(),
            });
            for r in &nonempty {
                lengths.push(match (&r.lower, &r.upper) {
                    (Some(l), Some(u)) => self.subdiff(rt, u, l),
                    _ => f64::INFINITY,
                });
            }
            lengths.sort_by(f64::total_cmp);
        }
        let length_hist: Vec<String> = if lengths.len() >= 2 {
            evenly(lengths.len(), num_bins)
                .into_iter()
                .map(|p| crate::types::text::format_float8(lengths[p], 1))
                .collect()
        } else {
            Vec::new()
        };
        st.slots.push(StatSlot {
            kind: KIND_RANGE_LENGTH,
            op: FLOAT8_LT,
            coll: 0,
            numbers: Some(vec![(empty_cnt as f64 / non_null as f64) as f32]),
            values: Some((DataType::Float8, length_hist)),
            parsed: Default::default(),
        });
        let _ = tg.coll;
        Some(st)
    }

    /// A range type's subtype_diff of two bounds (compute_range_stats' 1.0 without one).
    fn subdiff(&self, rt: &crate::types::range::RangeType, upper: &Value, lower: &Value) -> f64 {
        let Some(name) = rt.subdiff.as_deref() else {
            return 1.0;
        };
        // (The type's own function, whatever others are called the same.)
        let def = self.cat.ranges.values().find(|r| r.oid == rt.oid);
        let theirs = match def.map(|d| d.subdiff_function(&self.cat)) {
            Some(None) => return 1.0,
            Some(Some(oid)) => self.cat.functions.get(&oid).cloned(),
            None => None,
        };
        if let Some(f) = theirs {
            let rows = crate::plpgsql::call_function(self.ctx, &f, vec![upper.clone(), lower.clone()]).ok();
            return rows.as_ref().and_then(|r| r.first()?.first()?.as_f64()).unwrap_or(0.0);
        }
        match name {
            "int4range_subdiff" | "int8range_subdiff" | "float8mi" => {
                upper.as_f64().unwrap_or(0.0) - lower.as_f64().unwrap_or(0.0)
            }
            "numrange_subdiff" => upper.as_f64().unwrap_or(0.0) - lower.as_f64().unwrap_or(0.0),
            "daterange_subdiff" => match (upper, lower) {
                (Value::Date(a), Value::Date(b)) => *a as f64 - *b as f64,
                _ => 0.0,
            },
            "tsrange_subdiff" | "tstzrange_subdiff" => match (upper, lower) {
                (Value::Timestamp(a), Value::Timestamp(b))
                | (Value::Timestamptz(a), Value::Timestamptz(b)) => {
                    (*a as f64 - *b as f64) / 1_000_000.0
                }
                _ => 0.0,
            },
            _ => 0.0,
        }
    }
}

/// One column or expression of a statistics object, over the sample.
struct StatKey {
    /// The column's number; expressions -1, -2, ...
    attnum: i16,
    ty: DataType,
    /// The type as pg_statistic_ext_data records it (a domain's own oid).
    type_oid: u32,
    coll: u32,
    values: Vec<Value>,
    fresh: bool,
}

/// A statistics object's sampled keys, with their orderings.
struct StatSets<'a> {
    keys: &'a [StatKey],
    cmps: &'a [Box<dyn Fn(&Value, &Value) -> Ordering>],
    wide: &'a [Vec<bool>],
    numrows: usize,
}

impl StatSets<'_> {
    /// multi_sort_compare over the keys `dims` of rows `a` and `b`.
    fn cmp_rows(&self, a: usize, b: usize, dims: &[usize]) -> Ordering {
        for &d in dims {
            let o = (self.cmps[d])(&self.keys[d].values[a], &self.keys[d].values[b]);
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// build_sorted_items: the rows without too-wide values in `dims`, sorted.
    fn sorted_rows(&self, dims: &[usize]) -> Vec<usize> {
        let mut rows: Vec<usize> = (0..self.numrows)
            .filter(|&i| !dims.iter().any(|&d| self.wide[d][i]))
            .collect();
        crate::sort::pg_qsort(&mut rows, |a, b| self.cmp_rows(*a, *b, dims));
        rows
    }

    /// statext_ndistinct_build: the estimated distinct count of every combination of two or
    /// more keys.
    fn ndistinct(&self, totalrows: f64) -> Vec<u8> {
        let n = self.keys.len();
        let mut items = Vec::new();
        for k in 2..=n {
            for comb in combinations(n, k) {
                let mut rows: Vec<usize> = (0..self.numrows).collect();
                rows.sort_by(|a, b| self.cmp_rows(*a, *b, &comb));
                let (mut f1, mut cnt, mut d) = (0usize, 1usize, 1usize);
                for i in 1..rows.len() {
                    if self.cmp_rows(rows[i], rows[i - 1], &comb) != Ordering::Equal {
                        if cnt == 1 {
                            f1 += 1;
                        }
                        d += 1;
                        cnt = 0;
                    }
                    cnt += 1;
                }
                if cnt == 1 {
                    f1 += 1;
                }
                let numrows = self.numrows as f64;
                let nd = (numrows * d as f64)
                    / ((self.numrows - f1) as f64 + f1 as f64 * numrows / totalrows);
                let nd = nd.max(d as f64).min(totalrows);
                items.push((
                    comb.iter().map(|&c| self.keys[c].attnum).collect(),
                    (nd + 0.5).floor(),
                ));
            }
        }
        crate::types::extstats::ndistinct_bytes(&items)
    }

    /// statext_dependencies_build: for each set of keys implying another, the fraction of rows
    /// in groups where it holds (None: no dependency at all).
    fn dependencies(&self) -> Option<Vec<u8>> {
        let n = self.keys.len();
        let mut deps = Vec::new();
        for k in 2..=n {
            for dep in dependency_sets(n, k) {
                let rows = self.sorted_rows(&dep);
                let (given, implied) = dep.split_at(k - 1);
                let (mut group, mut violations, mut supporting) = (1usize, 0usize, 0usize);
                for i in 1..=rows.len() {
                    if i == rows.len()
                        || self.cmp_rows(rows[i - 1], rows[i], given) != Ordering::Equal
                    {
                        if violations == 0 {
                            supporting += group;
                        }
                        violations = 0;
                        group = 1;
                        continue;
                    }
                    if self.cmp_rows(rows[i - 1], rows[i], implied) != Ordering::Equal {
                        violations += 1;
                    }
                    group += 1;
                }
                let degree = supporting as f64 / self.numrows as f64;
                if degree == 0.0 {
                    continue;
                }
                deps.push((dep.iter().map(|&c| self.keys[c].attnum).collect(), degree));
            }
        }
        (!deps.is_empty()).then(|| crate::types::extstats::dependencies_bytes(&deps))
    }

    /// statext_mcv_build: the most common combinations of values (None: none common enough).
    fn mcv(
        &self,
        totalrows: f64,
        stattarget: usize,
        enum_oid: &dyn Fn(u32, &str) -> u32,
    ) -> Option<Vec<u8>> {
        let dims: Vec<usize> = (0..self.keys.len()).collect();
        let rows = self.sorted_rows(&dims);
        if rows.is_empty() {
            return None;
        }
        // Distinct groups (each represented by its first row), most frequent first.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for (i, &r) in rows.iter().enumerate() {
            if i == 0 || self.cmp_rows(rows[i - 1], r, &dims) != Ordering::Equal {
                groups.push((r, 0));
            }
            groups.last_mut().unwrap().1 += 1;
        }
        crate::sort::pg_qsort(&mut groups, |a, b| b.1.cmp(&a.1));
        let (n, nn) = (self.numrows as f64, totalrows);
        let denom = nn - n + 0.04 * n * (nn - 1.0);
        let mincount = if denom == 0.0 {
            0.0
        } else {
            n * (nn - n) / denom
        };
        let mut nitems = stattarget.min(groups.len());
        if let Some(i) = groups[..nitems]
            .iter()
            .position(|g| (g.1 as f64) < mincount)
        {
            nitems = i;
        }
        if nitems == 0 {
            return None;
        }
        let items: Vec<crate::types::extstats::McvItem> = groups[..nitems]
            .iter()
            .map(|&(r, count)| {
                let values: Vec<Value> = self.keys.iter().map(|k| k.values[r].clone()).collect();
                let mut base = 1.0;
                for (d, v) in values.iter().enumerate() {
                    let same: usize = groups
                        .iter()
                        .filter(|g| (self.cmps[d])(&self.keys[d].values[g.0], v) == Ordering::Equal)
                        .map(|g| g.1)
                        .sum();
                    base *= same as f64 / self.numrows as f64;
                }
                crate::types::extstats::McvItem {
                    nulls: values.iter().map(Value::is_null).collect(),
                    values,
                    frequency: count as f64 / self.numrows as f64,
                    base_frequency: base,
                }
            })
            .collect();
        let mcv_dims: Vec<crate::types::extstats::McvDim> = self
            .keys
            .iter()
            .zip(self.cmps)
            .map(|(k, c)| crate::types::extstats::McvDim {
                type_oid: k.type_oid,
                ty: k.ty.clone(),
                cmp: c.as_ref(),
            })
            .collect();
        Some(crate::types::extstats::mcv_bytes(
            &items, &mcv_dims, enum_oid,
        ))
    }
}

/// Whether an expression's value is a new datum rather than one of the row's own (a column,
/// or whatever COALESCE / CASE / a binary-compatible cast passes through).
/// A pseudo-random stream from a fixed seed (splitmix64), so a sample repeats.
fn splitmix(seed: u64) -> impl FnMut() -> u64 {
    let mut state = seed;
    move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// BlockSampler's choice of `targ` of a table's `blocks` pages (Knuth's Algorithm S, from a
/// fixed seed), when it has more; None when every page is read.
///
/// Sampling pages, not rows, matters for a column clustered by page (TPC-H's l_orderkey:
/// an order's lines share a page): the rows sampled from one page repeat its values, and
/// n_distinct comes out as low as Postgres's does.
/// ANALYZE's next batch of the table's rows: a scan with column blocks among its sources
/// (storage format 5) leaves their rows unmade (`lz`), since only those the sample takes are
/// read (`stored_row`); any other fills as a scan does.
fn fill_sample(scan: &mut crate::txn::TxnScan, batch: &mut crate::storage::batch::RowBatch, lz: &mut crate::storage::batch::LazyRows, cols: bool) -> Result<()> {
    match cols {
        true => {
            lz.clear();
            scan.fill_batch_lazy(batch, lz, 256)
        }
        false => scan.fill_batch(batch, 256),
    }
}

/// Row `i` of `batch` as stored, made from its column block when `fill_sample` left it unmade.
fn stored_row(batch: &crate::storage::batch::RowBatch, lz: &crate::storage::batch::LazyRows, i: usize) -> Vec<u8> {
    match lz.row_of(i) {
        Some((blk, row)) => blk.row_vec(row),
        None => batch.get(i).1.to_vec(),
    }
}

fn sampled_blocks(blocks: usize, targ: usize) -> Option<Vec<bool>> {
    if blocks <= targ {
        return None;
    }
    let mut rand = splitmix(0x5DEE_CE66_D1CE_4E5B);
    let mut chosen = vec![false; blocks];
    let mut left = targ;
    for (b, c) in chosen.iter_mut().enumerate() {
        let u = (rand() >> 11) as f64 / (1u64 << 53) as f64;
        if u * ((blocks - b) as f64) < left as f64 {
            *c = true;
            left -= 1;
            if left == 0 {
                break;
            }
        }
    }
    Some(chosen)
}

fn fresh_value(e: &crate::sql::expr::Expr) -> bool {
    use crate::sql::expr::Expr;
    match e {
        Expr::Col(..)
        | Expr::Coalesce(..)
        | Expr::Case { .. }
        | Expr::MinMax(..)
        | Expr::NullIf(..) => false,
        Expr::Cast(inner, from, to, _)
            if from.oid() == to.oid()
                || matches!(
                    (from, to),
                    (
                        DataType::Varchar(_) | DataType::Text,
                        DataType::Varchar(_) | DataType::Text
                    )
                ) =>
        {
            fresh_value(inner)
        }
        _ => true,
    }
}

/// The k-element subsets of 0..n in lexicographic order.
fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    fn rec(n: usize, k: usize, start: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..n {
            cur.push(i);
            rec(n, k, i + 1, cur, out);
            cur.pop();
        }
    }
    let mut out = Vec::new();
    rec(n, k, 0, &mut Vec::new(), &mut out);
    out
}

/// generate_dependencies: k-1 keys in ascending order, then any other key they would imply.
fn dependency_sets(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    for given in combinations(n, k - 1) {
        for i in (0..n).filter(|i| !given.contains(i)) {
            let mut d = given.clone();
            d.push(i);
            out.push(d);
        }
    }
    out
}

/// How a column of type `ty` and collation `coll` (0: none) sorts and compares, when that isn't
/// as its values are: under its collation, or by its type's own order (an enum's labels by their
/// places, a composite's fields under theirs).
fn type_coll(cat: &crate::catalog::Catalog, ty: &DataType, coll: u32) -> Option<Arc<crate::types::collation::Collation>> {
    use crate::types::collation;
    if !ty.collatable() {
        return collation::for_type(cat, ty);
    }
    let c = collation::by_oid(cat, if coll == 0 { collation::DEFAULT_OID } else { coll })?;
    collation::for_strings(c, ty)
}

/// The type's default btree ordering under its collation, NULLs last.
fn value_cmp(
    cat: &crate::catalog::Catalog,
    ty: &DataType,
    coll: u32,
) -> Box<dyn Fn(&Value, &Value) -> Ordering> {
    match type_coll(cat, ty, coll) {
        Some(c) => Box::new(move |a, b| match a.is_null() || b.is_null() {
            true => a.cmp_total(b),
            false => crate::types::collation::cmp_values(&c, a, b),
        }),
        None => Box::new(|a, b| a.cmp_total(b)),
    }
}

/// Replace a relation's statistics rows for these columns (others are kept).
fn store(
    all: &mut crate::catalog::pmap::PMap<std::sync::Arc<Vec<ColStats>>>,
    rel: u32,
    inherit: bool,
    computed: Vec<ColStats>,
) {
    if computed.is_empty() {
        return;
    }
    if !all.contains_key(&rel) {
        all.insert(rel, Default::default());
    }
    let Some(rows) = all.get_mut(&rel) else { unreachable!() };
    let rows = std::sync::Arc::make_mut(rows);
    for st in computed {
        rows.retain(|r| !(r.attnum == st.attnum && r.inherit == inherit));
        rows.push(st);
    }
    rows.sort_by_key(|r| (r.attnum, r.inherit));
}

/// Indexes of `num_hist` values spread evenly over `nvals` sorted ones (first and last
/// included), with at most `num_bins + 1` of them.
fn evenly(nvals: usize, num_bins: usize) -> Vec<usize> {
    let num_hist = if nvals > num_bins {
        num_bins + 1
    } else {
        nvals
    };
    hist_positions(nvals, num_hist)
}

fn hist_positions(nvals: usize, num_hist: usize) -> Vec<usize> {
    let delta = (nvals - 1) / (num_hist - 1);
    let deltafrac = (nvals - 1) % (num_hist - 1);
    let (mut pos, mut posfrac) = (0, 0);
    let mut out = Vec::with_capacity(num_hist);
    for _ in 0..num_hist {
        out.push(pos);
        pos += delta;
        posfrac += deltafrac;
        if posfrac >= num_hist - 1 {
            pos += 1;
            posfrac -= num_hist - 1;
        }
    }
    out
}

/// The values of a slot as stored: arrays (whose stavalues are arrays of arrays) as their
/// text.
fn slot_values(ty: &DataType, vals: &[&Value], fmt: &FormatCtx) -> (DataType, Vec<String>) {
    (
        ty.clone(),
        vals.iter()
            .map(|v| crate::types::text::format_value(v, ty, fmt))
            .collect(),
    )
}

/// Haas and Stokes's Duj1 estimate of the distinct values in the table, clamped and rounded.
fn haas_stokes(f1: usize, d: usize, n: f64, total_nonnull: f64) -> f64 {
    let mut est = if total_nonnull > 0.0 {
        (n * d as f64) / ((n - f1 as f64) + f1 as f64 * n / total_nonnull)
    } else {
        0.0
    };
    if est < d as f64 {
        est = d as f64;
    }
    if est > total_nonnull {
        est = total_nonnull;
    }
    (est + 0.5).floor()
}

/// analyze_mcv_list: how many of the (descending) counts are common enough to keep.
fn analyze_mcv_list(
    counts: &[usize],
    stadistinct: f64,
    nullfrac: f64,
    samplerows: usize,
    totalrows: f64,
) -> usize {
    let mut num_mcv = counts.len();
    if samplerows as f64 == totalrows || totalrows <= 1.0 {
        return num_mcv;
    }
    let ndistinct_table = if stadistinct < 0.0 {
        -stadistinct * totalrows
    } else {
        stadistinct
    };
    let mut sumcount: f64 = counts[..num_mcv.saturating_sub(1)]
        .iter()
        .map(|&c| c as f64)
        .sum();
    while num_mcv > 0 {
        let mut selec = (1.0 - sumcount / samplerows as f64 - nullfrac).clamp(0.0, 1.0);
        let otherdistinct = ndistinct_table - (num_mcv as f64 - 1.0);
        if otherdistinct > 1.0 {
            selec /= otherdistinct;
        }
        let n_total = totalrows;
        let n = samplerows as f64;
        let k = n_total * counts[num_mcv - 1] as f64 / n;
        let variance =
            n * k * (n_total - k) * (n_total - n) / (n_total * n_total * (n_total - 1.0));
        let stddev = variance.sqrt();
        if counts[num_mcv - 1] as f64 > selec * samplerows as f64 + 2.0 * stddev + 0.5 {
            break;
        }
        num_mcv -= 1;
        if num_mcv == 0 {
            break;
        }
        sumcount -= counts[num_mcv - 1] as f64;
    }
    num_mcv
}

/// stadistinct when more than 10% of the rows are distinct: a (negative) fraction.
fn scale_distinct(d: f32, totalrows: f64) -> f32 {
    if d as f64 > 0.1 * totalrows {
        (-(d as f64 / totalrows)) as f32
    } else {
        d
    }
}

fn avg_width(ty: &DataType, total: usize, nonnull: usize) -> i32 {
    let len = relsize::typlen(ty);
    if len > 0 {
        len as i32
    } else if nonnull == 0 {
        0
    } else {
        (total as f64 / nonnull as f64) as i32
    }
}

/// `v`'s place among values of its kind as a number that rises with `Value::cmp_total`, and
/// whether it says all of it (equal numbers: equal values). None: a kind without one.
fn sort_key(v: &Value) -> Option<(u64, bool)> {
    let int = |i: i64| (i as u64 ^ 1 << 63, true);
    let float = |f: f64| {
        // (NaN last, the zeros equal: `float_cmp`.)
        let b = if f.is_nan() { f64::NAN.abs().to_bits() } else { (f + 0.0).to_bits() };
        (if b >> 63 == 1 { !b } else { b | 1 << 63 }, true)
    };
    // (The bytes compare first where they differ; short ones end in zeros, which others may hold.)
    let bytes = |s: &[u8]| {
        let mut k = [0u8; 8];
        let n = s.len().min(8);
        k[..n].copy_from_slice(&s[..n]);
        (u64::from_be_bytes(k), false)
    };
    Some(match v {
        Value::Bool(b) => int(i64::from(*b)),
        Value::Int2(i) => int(i64::from(*i)),
        Value::Int4(i) | Value::Date(i) => int(i64::from(*i)),
        Value::Int8(i) | Value::Time(i) | Value::Timestamp(i) | Value::Timestamptz(i) | Value::Money(i) => int(*i),
        Value::Oid(i) => int(i64::from(*i)),
        Value::Float4(f) => float(f64::from(*f)),
        Value::Float8(f) => float(*f),
        Value::Text(s) => bytes(s.as_bytes()),
        Value::Bytea(b) => bytes(b),
        _ => return None,
    })
}

/// The values' `sort_key`s with their places, and whether they say all of the values. None: one
/// has none, or they aren't all of one kind.
fn sort_keys(values: &[(&Value, usize)]) -> Option<(Vec<(u64, u32)>, bool)> {
    let kind = std::mem::discriminant(values.first()?.0);
    let mut whole = true;
    let mut keys = Vec::with_capacity(values.len());
    for (i, (v, _)) in values.iter().enumerate() {
        let (k, all) = sort_key(v).filter(|_| std::mem::discriminant(*v) == kind)?;
        whole &= all;
        keys.push((k, i as u32));
    }
    Some((keys, whole))
}

/// compute_scalar_stats: types with a "<" — MCV list, histogram and correlation.
#[allow(clippy::too_many_arguments)]
fn scalar_stats(
    tg: &Target,
    values: &[&Value],
    totalrows: f64,
    eq: u32,
    lt: u32,
    width: &dyn Fn(&Value) -> usize,
    raw: &dyn Fn(&Value) -> usize,
    fmt: &FormatCtx,
    coll: Option<&crate::types::collation::Collation>,
) -> Option<ColStats> {
    let cmpv = |a: &Value, b: &Value| match coll {
        Some(c) => crate::types::collation::cmp_values(c, a, b),
        None => a.cmp_total(b),
    };
    let samplerows = values.len();
    let (mut null_cnt, mut nonnull_cnt, mut toowide_cnt, mut total_width) =
        (0usize, 0usize, 0usize, 0usize);
    let mut sorted: Vec<(&Value, usize)> = Vec::new();
    let varlena = relsize::typlen(&tg.ty) < 0;
    for v in values {
        if v.is_null() {
            null_cnt += 1;
            continue;
        }
        nonnull_cnt += 1;
        if varlena {
            total_width += width(v);
            if raw(v) > WIDTH_THRESHOLD {
                toowide_cnt += 1;
                continue;
            }
        }
        let tupno = sorted.len();
        sorted.push((v, tupno));
    }
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    let values_cnt = sorted.len();
    if values_cnt == 0 {
        if nonnull_cnt > 0 {
            return Some(ColStats {
                attnum: 0,
                inherit: false,
                nullfrac,
                width: avg_width(&tg.ty, total_width, nonnull_cnt),
                distinct: -(1.0 - nullfrac as f64) as f32,
                slots: Vec::new(),
            });
        }
        if null_cnt > 0 {
            return Some(ColStats {
                attnum: 0,
                inherit: false,
                nullfrac: 1.0,
                width: avg_width(&tg.ty, 0, 0),
                distinct: 0.0,
                slots: Vec::new(),
            });
        }
        return None;
    }
    // `same[i]`: the i-th in order equals the one before it.
    let same: Vec<bool> = match sort_keys(&sorted).filter(|_| coll.is_none()) {
        Some((mut keys, whole)) => {
            let ties = |a: u32, b: u32| if whole { Ordering::Equal } else { cmpv(sorted[a as usize].0, sorted[b as usize].0) };
            keys.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| ties(a.1, b.1)).then(a.1.cmp(&b.1)));
            let same = (0..keys.len()).map(|i| i > 0 && keys[i - 1].0 == keys[i].0 && ties(keys[i - 1].1, keys[i].1).is_eq()).collect();
            sorted = keys.iter().map(|k| sorted[k.1 as usize]).collect();
            same
        }
        None => {
            sorted.sort_by(|a, b| cmpv(a.0, b.0).then(a.1.cmp(&b.1)));
            (0..values_cnt).map(|i| i > 0 && cmpv(sorted[i - 1].0, sorted[i].0).is_eq()).collect()
        }
    };
    // Groups of equal values, their counts, and the most common (by count, then value).
    let num_mcv_max = tg.stattarget as usize;
    let mut track: Vec<(usize, usize)> = Vec::new(); // (count, first)
    let (mut ndistinct, mut nmultiple, mut corr_xysum) = (0usize, 0usize, 0f64);
    let mut i = 0;
    while i < values_cnt {
        let mut j = i + 1;
        while j < values_cnt && same[j] {
            j += 1;
        }
        for (k, item) in sorted.iter().enumerate().take(j).skip(i) {
            corr_xysum += k as f64 * item.1 as f64;
        }
        let dups = j - i;
        ndistinct += 1;
        if dups > 1 {
            nmultiple += 1;
            if track.len() < num_mcv_max || dups > track.last().map_or(0, |t| t.0) {
                if track.len() == num_mcv_max {
                    track.pop();
                }
                let pos = track.iter().position(|t| dups > t.0).unwrap_or(track.len());
                track.insert(pos, (dups, i));
            }
        }
        i = j;
    }
    let mut st = ColStats {
        attnum: 0,
        inherit: false,
        nullfrac,
        width: avg_width(&tg.ty, total_width, nonnull_cnt),
        distinct: 0.0,
        slots: Vec::new(),
    };
    let mut distinct = if nmultiple == 0 {
        -(1.0 - nullfrac as f64) as f32
    } else if toowide_cnt == 0 && nmultiple == ndistinct {
        ndistinct as f32
    } else {
        let f1 = ndistinct - nmultiple + toowide_cnt;
        let d = f1 + nmultiple;
        haas_stokes(
            f1,
            d,
            (samplerows - null_cnt) as f64,
            totalrows * (1.0 - nullfrac as f64),
        ) as f32
    };
    distinct = scale_distinct(distinct, totalrows);
    st.distinct = distinct;
    let num_mcv = if track.len() == ndistinct
        && toowide_cnt == 0
        && distinct > 0.0
        && track.len() <= num_mcv_max
    {
        track.len()
    } else {
        let n = num_mcv_max.min(track.len());
        if n > 0 {
            let counts: Vec<usize> = track[..n].iter().map(|t| t.0).collect();
            analyze_mcv_list(
                &counts,
                distinct as f64,
                nullfrac as f64,
                samplerows,
                totalrows,
            )
        } else {
            0
        }
    };
    let coll = tg.coll;
    if num_mcv > 0 {
        let vals: Vec<&Value> = track[..num_mcv].iter().map(|t| sorted[t.1].0).collect();
        st.slots.push(StatSlot {
            kind: KIND_MCV,
            op: eq,
            coll,
            numbers: Some(
                track[..num_mcv]
                    .iter()
                    .map(|t| (t.0 as f64 / samplerows as f64) as f32)
                    .collect(),
            ),
            values: Some(slot_values(&tg.ty, &vals, fmt)),
            parsed: Default::default(),
        });
    }
    let num_bins = tg.stattarget as usize;
    let mut num_hist = ndistinct as isize - num_mcv as isize;
    if num_hist > num_bins as isize {
        num_hist = num_bins as isize + 1;
    }
    if num_hist >= 2 {
        let mut mcv: Vec<(usize, usize)> = track[..num_mcv].to_vec();
        mcv.sort_by_key(|t| t.1);
        let mut rest: Vec<&Value> = Vec::with_capacity(values_cnt);
        let mut m = 0;
        let mut src = 0;
        while src < values_cnt {
            if m < mcv.len() && src >= mcv[m].1 {
                src = mcv[m].1 + mcv[m].0;
                m += 1;
                continue;
            }
            let end = if m < mcv.len() { mcv[m].1 } else { values_cnt };
            rest.extend(sorted[src..end].iter().map(|x| x.0));
            src = end;
        }
        let vals: Vec<&Value> = hist_positions(rest.len(), num_hist as usize)
            .into_iter()
            .map(|p| rest[p])
            .collect();
        st.slots.push(StatSlot {
            kind: KIND_HISTOGRAM,
            op: lt,
            coll,
            numbers: None,
            values: Some(slot_values(&tg.ty, &vals, fmt)),
            parsed: Default::default(),
        });
    }
    if values_cnt > 1 {
        let n = values_cnt as f64;
        let xsum = (n - 1.0) * n / 2.0;
        let x2sum = (n - 1.0) * n * (2.0 * n - 1.0) / 6.0;
        let corr = (n * corr_xysum - xsum * xsum) / (n * x2sum - xsum * xsum);
        st.slots.push(StatSlot {
            kind: KIND_CORRELATION,
            op: lt,
            coll,
            numbers: Some(vec![corr as f32]),
            values: None,
            parsed: Default::default(),
        });
    }
    Some(st)
}

/// compute_distinct_stats: types with only "=" — an MCV list.
fn distinct_stats(
    tg: &Target,
    values: &[&Value],
    totalrows: f64,
    eq: u32,
    width: &dyn Fn(&Value) -> usize,
    raw: &dyn Fn(&Value) -> usize,
    fmt: &FormatCtx,
) -> Option<ColStats> {
    let samplerows = values.len();
    let num_mcv_max = tg.stattarget as usize;
    let track_max = (2 * num_mcv_max).max(10);
    let mut track: Vec<(&Value, usize)> = Vec::new();
    let (mut null_cnt, mut nonnull_cnt, mut toowide_cnt, mut total_width) =
        (0usize, 0usize, 0usize, 0usize);
    let varlena = relsize::typlen(&tg.ty) < 0;
    for v in values {
        if v.is_null() {
            null_cnt += 1;
            continue;
        }
        nonnull_cnt += 1;
        if varlena {
            total_width += width(v);
            if raw(v) > WIDTH_THRESHOLD {
                toowide_cnt += 1;
                continue;
            }
        }
        let mut firstcount1 = track.len();
        let mut found = None;
        for (j, t) in track.iter().enumerate() {
            if t.0.cmp_total(v) == Ordering::Equal {
                found = Some(j);
                break;
            }
            if j < firstcount1 && t.1 == 1 {
                firstcount1 = j;
            }
        }
        match found {
            Some(mut j) => {
                track[j].1 += 1;
                while j > 0 && track[j].1 > track[j - 1].1 {
                    track.swap(j, j - 1);
                    j -= 1;
                }
            }
            None => {
                if track.len() < track_max {
                    track.push((v, 0));
                }
                for j in (firstcount1 + 1..track.len()).rev() {
                    track[j] = track[j - 1];
                }
                if firstcount1 < track.len() {
                    track[firstcount1] = (v, 1);
                }
            }
        }
    }
    if nonnull_cnt == 0 {
        return (null_cnt > 0).then(|| ColStats {
            attnum: 0,
            inherit: false,
            nullfrac: 1.0,
            width: avg_width(&tg.ty, 0, 0),
            distinct: 0.0,
            slots: Vec::new(),
        });
    }
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    let nmultiple = track.iter().take_while(|t| t.1 > 1).count();
    let summultiple: usize = track[..nmultiple].iter().map(|t| t.1).sum();
    let mut distinct = if nmultiple == 0 {
        -(1.0 - nullfrac as f64) as f32
    } else if track.len() < track_max && toowide_cnt == 0 && nmultiple == track.len() {
        track.len() as f32
    } else {
        let f1 = nonnull_cnt - summultiple;
        haas_stokes(
            f1,
            f1 + nmultiple,
            (samplerows - null_cnt) as f64,
            totalrows * (1.0 - nullfrac as f64),
        ) as f32
    };
    distinct = scale_distinct(distinct, totalrows);
    let mut st = ColStats {
        attnum: 0,
        inherit: false,
        nullfrac,
        width: avg_width(&tg.ty, total_width, nonnull_cnt),
        distinct,
        slots: Vec::new(),
    };
    let num_mcv = if track.len() < track_max
        && toowide_cnt == 0
        && distinct > 0.0
        && track.len() <= num_mcv_max
    {
        track.len()
    } else {
        let n = num_mcv_max.min(track.len());
        if n > 0 {
            let counts: Vec<usize> = track[..n].iter().map(|t| t.1).collect();
            analyze_mcv_list(
                &counts,
                distinct as f64,
                nullfrac as f64,
                samplerows,
                totalrows,
            )
        } else {
            0
        }
    };
    if num_mcv > 0 {
        let vals: Vec<&Value> = track[..num_mcv].iter().map(|t| t.0).collect();
        st.slots.push(StatSlot {
            kind: KIND_MCV,
            op: eq,
            coll: tg.coll,
            numbers: Some(
                track[..num_mcv]
                    .iter()
                    .map(|t| (t.1 as f64 / samplerows as f64) as f32)
                    .collect(),
            ),
            values: Some(slot_values(&tg.ty, &vals, fmt)),
            parsed: Default::default(),
        });
    }
    Some(st)
}

/// compute_trivial_stats: types without "=": the null fraction and width.
fn trivial_stats(
    ty: &DataType,
    values: &[&Value],
    width: &dyn Fn(&Value) -> usize,
) -> Option<ColStats> {
    let null_cnt = values.iter().filter(|v| v.is_null()).count();
    let nonnull: Vec<&&Value> = values.iter().filter(|v| !v.is_null()).collect();
    let total: usize = if relsize::typlen(ty) < 0 {
        nonnull.iter().map(|v| width(v)).sum()
    } else {
        0
    };
    Some(ColStats {
        attnum: 0,
        inherit: false,
        nullfrac: (null_cnt as f64 / values.len() as f64) as f32,
        width: avg_width(ty, total, nonnull.len()),
        distinct: 0.0,
        slots: Vec::new(),
    })
}

/// compute_tsvector_stats (ts_typanalyze): the null fraction, the average width, the column
/// taken as unique, and the most common lexemes by Lossy Counting, sorted by length then bytes
/// (tsmatchsel's binary search), their frequencies followed by the least and the greatest.
fn tsvector_stats(tg: &Target, values: &[&Value], width: &dyn Fn(&Value) -> usize) -> ColStats {
    let num_mcelem = tg.stattarget as usize * 10;
    let bucket_width = (num_mcelem + 10) * 1000 / 7;
    // (lexeme, frequency, delta)
    let mut items: Vec<(String, usize, usize)> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let (mut null_cnt, mut total_width, mut lexeme_no, mut b_current) = (0usize, 0f64, 0usize, 1usize);
    for v in values {
        let Value::TsVector(tv) = v else {
            null_cnt += 1;
            continue;
        };
        total_width += width(v) as f64;
        for lx in &tv.lexemes {
            match index.get(&lx.word) {
                Some(&i) => items[i].1 += 1,
                None => {
                    index.insert(lx.word.clone(), items.len());
                    items.push((lx.word.clone(), 1, b_current - 1));
                }
            }
            lexeme_no += 1;
            if lexeme_no % bucket_width == 0 {
                // prune_lexemes_hashtable.
                items.retain(|it| it.1 + it.2 > b_current);
                index = items.iter().enumerate().map(|(i, it)| (it.0.clone(), i)).collect();
                b_current += 1;
            }
        }
    }
    let samplerows = values.len();
    if null_cnt >= samplerows {
        return ColStats { attnum: 0, inherit: false, nullfrac: 1.0, width: 0, distinct: 0.0, slots: Vec::new() };
    }
    let nonnull_cnt = (samplerows - null_cnt) as f64;
    let nullfrac = null_cnt as f64 / samplerows as f64;
    let mut st = ColStats {
        attnum: 0,
        inherit: false,
        nullfrac: nullfrac as f32,
        width: (total_width / nonnull_cnt) as i32,
        distinct: -(1.0 - nullfrac) as f32,
        slots: Vec::new(),
    };
    let cutoff = 9 * lexeme_no / bucket_width;
    let mut track: Vec<&(String, usize, usize)> = items.iter().filter(|it| it.1 > cutoff).collect();
    let mut minfreq = track.iter().map(|t| t.1).min().unwrap_or(lexeme_no).min(lexeme_no);
    let maxfreq = track.iter().map(|t| t.1).max().unwrap_or(0);
    let mut keep = track.len();
    if num_mcelem < track.len() {
        track.sort_by_key(|t| std::cmp::Reverse(t.1));
        minfreq = track[num_mcelem - 1].1;
        keep = num_mcelem;
    }
    track.truncate(keep);
    if !track.is_empty() {
        track.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.as_bytes().cmp(b.0.as_bytes())));
        let mut numbers: Vec<f32> = track.iter().map(|t| (t.1 as f64 / nonnull_cnt) as f32).collect();
        numbers.push((minfreq as f64 / nonnull_cnt) as f32);
        numbers.push((maxfreq as f64 / nonnull_cnt) as f32);
        st.slots.push(StatSlot {
            kind: KIND_MCELEM,
            // (TextEqualOperator, the default collation.)
            op: 98,
            coll: 100,
            numbers: Some(numbers),
            values: Some((DataType::Text, track.iter().map(|t| t.0.clone()).collect())),
            parsed: Default::default(),
        });
    }
    st
}

/// compute_array_stats: the most common elements (with the minimum, maximum and null-element
/// frequencies after them) and a histogram of distinct-element counts.
fn array_stats(
    tg: &Target,
    elem: &DataType,
    eq: u32,
    values: &[&Value],
    st: &mut ColStats,
    raw: &dyn Fn(&Value) -> usize,
    fmt: &FormatCtx,
    coll: Option<&crate::types::collation::Collation>,
) {
    let num_mcelem = tg.stattarget as usize * 10;
    let bucket_width = num_mcelem * 1000 / 7;
    // (element, frequency, delta, last array)
    let mut items: Vec<(Value, usize, usize, usize)> = Vec::new();
    let mut index: std::collections::HashMap<Value, usize> = std::collections::HashMap::new();
    let mut counts: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    let (mut analyzed_rows, mut element_no, mut null_elem_cnt, mut b_current) =
        (0usize, 0usize, 0usize, 1usize);
    for (array_no, v) in values.iter().enumerate() {
        let Value::Array(a) = v else { continue };
        if raw(v) > ARRAY_WIDTH_THRESHOLD {
            continue;
        }
        analyzed_rows += 1;
        let mut null_present = false;
        let mut distinct_count = 0;
        for x in &a.items {
            if x.is_null() {
                null_present = true;
                continue;
            }
            match index.get(x) {
                Some(&i) => {
                    if items[i].3 == array_no {
                        continue;
                    }
                    items[i].1 += 1;
                    items[i].3 = array_no;
                }
                None => {
                    index.insert(x.clone(), items.len());
                    items.push((x.clone(), 1, b_current - 1, array_no));
                }
            }
            distinct_count += 1;
            element_no += 1;
            if element_no % bucket_width == 0 {
                // Prune items that can't be frequent.
                let keep: Vec<(Value, usize, usize, usize)> = items
                    .drain(..)
                    .filter(|it| it.1 + it.2 > b_current)
                    .collect();
                items = keep;
                index = items
                    .iter()
                    .enumerate()
                    .map(|(i, it)| (it.0.clone(), i))
                    .collect();
                b_current += 1;
            }
        }
        if null_present {
            null_elem_cnt += 1;
        }
        *counts.entry(distinct_count).or_default() += 1;
    }
    if analyzed_rows == 0 {
        return;
    }
    let nonnull_cnt = analyzed_rows as f64;
    let cutoff = 9 * element_no / bucket_width;
    let mut track: Vec<&(Value, usize, usize, usize)> =
        items.iter().filter(|it| it.1 > cutoff).collect();
    let mut minfreq = track
        .iter()
        .map(|t| t.1)
        .min()
        .unwrap_or(analyzed_rows)
        .min(analyzed_rows);
    let maxfreq = track.iter().map(|t| t.1).max().unwrap_or(0);
    let mut keep = track.len();
    if num_mcelem < track.len() {
        track.sort_by_key(|b| std::cmp::Reverse(b.1));
        minfreq = track[num_mcelem - 1].1;
        keep = num_mcelem;
    }
    track.truncate(keep);
    if !track.is_empty() {
        track.sort_by(|a, b| match coll {
            Some(c) => crate::types::collation::cmp_values(c, &a.0, &b.0),
            None => a.0.cmp_total(&b.0),
        });
        let mut numbers: Vec<f32> = track
            .iter()
            .map(|t| (t.1 as f64 / nonnull_cnt) as f32)
            .collect();
        numbers.push((minfreq as f64 / nonnull_cnt) as f32);
        numbers.push((maxfreq as f64 / nonnull_cnt) as f32);
        numbers.push((null_elem_cnt as f64 / nonnull_cnt) as f32);
        let vals: Vec<&Value> = track.iter().map(|t| &t.0).collect();
        st.slots.push(StatSlot {
            kind: KIND_MCELEM,
            op: eq,
            coll: tg.coll,
            numbers: Some(numbers),
            values: Some(slot_values(elem, &vals, fmt)),
            parsed: Default::default(),
        });
    }
    if !counts.is_empty() {
        let num_hist = (tg.stattarget as usize).max(2);
        let sorted: Vec<(usize, usize)> = counts.into_iter().collect();
        let mut hist = vec![0f32; num_hist + 1];
        hist[num_hist] = (element_no as f64 / nonnull_cnt) as f32;
        let delta = analyzed_rows as i64 - 1;
        let mut j = 0;
        let mut frac = sorted[0].1 as i64 * (num_hist as i64 - 1);
        for h in hist.iter_mut().take(num_hist) {
            while frac <= 0 {
                j += 1;
                frac += sorted[j].1 as i64 * (num_hist as i64 - 1);
            }
            *h = sorted[j].0 as f32;
            frac -= delta;
        }
        st.slots.push(StatSlot {
            kind: KIND_DECHIST,
            op: eq,
            coll: tg.coll,
            numbers: Some(hist),
            values: None,
            parsed: Default::default(),
        });
    }
}

/// The "=" and "<" operators of a type's default btree opclass (0 when it has none; hash-only
/// types have just "=").
pub(super) fn type_ops(cat: &crate::catalog::Catalog, ty: &DataType) -> (u32, u32) {
    use DataType as T;
    match ty {
        // An extension's type: its script's default operator class, which `ExtType::cmp` is.
        T::Base(b) if b.ext != 0 => match cat.opclasses.get(&cat.default_opclass(403, ty)) {
            Some(c) => (
                cat.opfamily_member(c.family, c.intype, c.intype, 3),
                cat.opfamily_member(c.family, c.intype, c.intype, 1),
            ),
            None => (0, 0),
        },
        T::Bool => (91, 58),
        T::Bytea => (1955, 1957),
        T::Char => (92, 631),
        T::Name => (93, 660),
        T::Int8 => (410, 412),
        T::Int2 => (94, 95),
        T::Int4 => (96, 97),
        T::Text | T::Varchar(_) | T::Refcursor | T::PgNodeTree => (98, 664),
        T::Bpchar(_) => (1054, 1058),
        T::Oid
        | T::Regclass
        | T::Regtype
        | T::Regproc
        | T::Regprocedure
        | T::Regnamespace
        | T::Regrole
        | T::Regconfig
        | T::Regdictionary
        | T::Regoper
        | T::Regoperator
        | T::Regcollation => (607, 609),
        T::Tid => (387, 2799),
        T::OidVector => (649, 645),
        T::Float4 => (620, 622),
        T::Float8 => (670, 672),
        T::Money => (900, 902),
        T::Macaddr => (1220, 1222),
        T::Macaddr8 => (3362, 3364),
        T::Inet | T::Cidr => (1201, 1203),
        T::Date => (1093, 1095),
        T::Time(_) => (1108, 1110),
        T::Timestamp(_) => (2060, 2062),
        T::Timestamptz(_) => (1320, 1322),
        T::Interval(_) => (1330, 1332),
        T::Timetz(_) => (1550, 1552),
        T::Bit(_) => (1784, 1786),
        T::Varbit(_) => (1804, 1806),
        T::Numeric(_) => (1752, 1754),
        T::Record => (2988, 2990),
        // (A tsvector field compares too; a column of them has statistics of its own.)
        T::Row(r) if r.fields.iter().all(|(_, t)| matches!(t, T::TsVector) || type_ops(cat, t).1 != 0) => (2988, 2990),
        T::Int2Vector => (1070, 1072),
        T::Array(e) => match type_ops(cat, e) {
            (0, _) => (0, 0),
            (_, 0) => (1070, 0),
            _ => (1070, 1072),
        },
        T::Uuid => (2972, 2974),
        T::TsQuery => (3676, 3674),
        T::Xid8 => (5068, 5073),
        T::PgLsn => (3222, 3224),
        T::Enum(..) => (3516, 3518),
        T::Jsonb => (3240, 3242),
        T::Range(_) => (3882, 3884),
        T::Multirange(_) => (2860, 2862),
        T::Xid => (352, 0),
        T::Cid => (385, 0),
        T::Aclitem => (974, 0),
        _ => (0, 0),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_keys_order_as_the_values_compare() {
        let floats = [f64::NEG_INFINITY, -1.5, -f64::MIN_POSITIVE, -0.0, 0.0, 5e-324, 1.0, 1e300, f64::INFINITY, f64::NAN, -f64::NAN];
        let texts = ["", "\0", "a", "a\0", "ab", "abcdefgh", "abcdefgh\0", "abcdefghi", "abcdefgi", "é", "\u{7f}", "zz"];
        let kinds: Vec<Vec<Value>> = vec![
            floats.iter().map(|f| Value::Float8(*f)).collect(),
            floats.iter().map(|f| Value::Float4(*f as f32)).collect(),
            [i64::MIN, -1, 0, 1, i64::MAX].iter().flat_map(|i| [Value::Int8(*i), Value::Int8(*i)]).collect(),
            [i32::MIN, -7, 0, 7, i32::MAX].map(Value::Date).to_vec(),
            [i64::MIN, -7, 0, i64::MAX].map(Value::Timestamptz).to_vec(),
            [0u32, 1, u32::MAX].map(Value::Oid).to_vec(),
            [true, false].map(Value::Bool).to_vec(),
            texts.iter().map(|t| Value::Text((*t).into())).collect(),
            [&b""[..], b"\0", b"\xff", b"\xff\0", b"12345678", b"123456789"].iter().map(|b| Value::Bytea((*b).into())).collect(),
        ];
        for k in kinds {
            for a in &k {
                for b in &k {
                    let ((x, whole), (y, _)) = (sort_key(a).unwrap(), sort_key(b).unwrap());
                    let o = x.cmp(&y);
                    assert!(o == a.cmp_total(b) || (!whole && o.is_eq()), "{a:?} {b:?}: {o:?}");
                }
            }
        }
        // (Of two kinds: as before.)
        assert!(sort_keys(&[(&Value::Int4(1), 0), (&Value::Int8(1), 1)]).is_none());
    }
}
