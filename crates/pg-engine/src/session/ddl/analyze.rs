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

/// A row of the sample.
enum Kept {
    /// Of a catalog or a foreign table.
    Made(Row),
    /// As stored, its out-of-line values left where they are: its key, its bytes (None: they are read again), and which of the
    /// sample's `sources` it is of.
    Stored(Box<[u8]>, Option<Box<[u8]>>, usize),
}

impl Kept {
    fn stored(batch: &crate::storage::batch::RowBatch, lz: &crate::storage::batch::LazyRows, i: usize, from: usize) -> Kept {
        Kept::Stored(batch.key(i).into(), Some(stored_row(batch, lz, i).into()), from)
    }

    /// The memory it takes, about.
    fn size(&self) -> usize {
        size_of::<(usize, Kept)>() + match self {
            Kept::Made(r) => crate::exec::workmem::row_memory(r),
            Kept::Stored(k, b, _) => k.len() + 16 + b.as_ref().map_or(0, |b| b.len() + 16),
        }
    }
}

/// A table that rows of the sample are of.
struct Source {
    table: Arc<Table>,
    /// Where it has the analyzed table's columns, if it isn't that.
    map: Option<Vec<Option<usize>>>,
    values: Option<Arc<crate::txn::toast::Source>>,
}

impl Source {
    fn of(t: &Table, map: Option<Vec<Option<usize>>>, ctx: &crate::exec::ExecCtx) -> Source {
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let values = ctx.txn.borrow().scan(&start, &crate::storage::keys::prefix_end(&start)).source().cloned();
        Source { table: Arc::new(t.clone()), map, values }
    }
}

/// The sample, in the table's order.
struct Sample {
    rows: Vec<Kept>,
    sources: Vec<Source>,
}

impl Sample {
    /// Each row, one at a time: nothing of it is held after `f`.
    fn each(&self, ctx: &crate::exec::ExecCtx, mut f: impl FnMut(&mut SampleRow) -> Result<()>) -> Result<()> {
        for kept in &self.rows {
            ctx.check()?;
            let of = match kept {
                Kept::Made(_) => None,
                Kept::Stored(_, _, from) => self.sources.get(*from),
            };
            f(&mut SampleRow { kept, of, row: Vec::new(), left: Vec::new() })?;
        }
        Ok(())
    }
}

/// A row of the sample as `Sample::each` hands it out: `read` or `whole` first.
struct SampleRow<'a> {
    kept: &'a Kept,
    of: Option<&'a Source>,
    /// Its values, in its own table's order.
    row: Row,
    /// The columns whose values weren't read, too wide to be looked at, each with its width.
    left: Vec<(usize, usize)>,
}

impl SampleRow<'_> {
    fn stored(&self, key: &[u8], bytes: &Option<Box<[u8]>>, ctx: &crate::exec::ExecCtx) -> Result<bytes::Bytes> {
        match bytes {
            Some(b) => Ok(bytes::Bytes::copy_from_slice(b)),
            None => {
                crate::exec::dml::SAMPLED_AGAIN[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ctx.txn.borrow().get_raw(key)?.ok_or_else(|| crate::error::internal("a row of ANALYZE's sample is gone"))
            }
        }
    }

    /// Reads it for the statistics of `cols` (of the analyzed table; whether the column's values are needed however wide they are).
    fn read(&mut self, cols: impl Iterator<Item = (usize, bool)>, ctx: &crate::exec::ExecCtx) -> Result<()> {
        use crate::storage::toast;
        let (key, bytes, of) = match (self.kept, self.of) {
            (Kept::Stored(key, bytes, _), Some(of)) => (key, self.stored(key, bytes, ctx)?, of),
            (Kept::Made(r), _) => {
                self.row = r.clone();
                return Ok(());
            }
            _ => return Err(crate::error::internal("a row of ANALYZE's sample without its table")),
        };
        let t = &of.table;
        let apart = toast::sized_pointers(&bytes)?;
        if apart.is_empty() {
            self.row = crate::exec::scan::decode_table_row(t, &bytes)?;
            return Ok(());
        }
        let utf8 = crate::types::collation::database_encoding() == crate::types::collation::dblocale::UTF8;
        let mut need = vec![false; t.columns.len()];
        for (c, reads) in cols {
            if let Some(i) = self.at(c) {
                // (A string's width is known from its length alone, where the database's encoding is the one it is stored in.)
                let wide = apart.iter().find(|a| a.0 == i).and_then(|a| match t.columns[i].ty {
                    DataType::Text | DataType::Varchar(_) | DataType::Json if !utf8 => None,
                    DataType::Text | DataType::Varchar(_) | DataType::Json | DataType::Bytea => toast::string_len(a.2).map(|l| l + 4),
                    _ => None,
                });
                match wide.filter(|w| !reads && *w > WIDTH_THRESHOLD) {
                    Some(w) => self.left.push((i, w)),
                    None => need[i] = true,
                }
            }
        }
        let data = crate::exec::scan::row_data(&bytes)?;
        let stored = crate::storage::sst::get_varint(data, &mut 0)? as usize;
        self.row = t.columns.iter().enumerate().map(|(i, c)| c.missing.clone().filter(|_| i >= stored).unwrap_or(Value::Null)).collect();
        let values = of.values.as_ref().ok_or_else(|| crate::error::internal("a row's out-of-line values without their source"))?;
        toast::decode_into(key, data, &need, &mut self.row, &mut |k| values.fetch(k))
    }

    /// Reads all of it: a row of the analyzed table.
    fn whole(&mut self, ctx: &crate::exec::ExecCtx) -> Result<&Row> {
        if let (Kept::Stored(key, bytes, _), Some(of)) = (self.kept, self.of) {
            let bytes = self.stored(key, bytes, ctx)?;
            let whole = match &of.values {
                Some(v) => v.resolve(key, bytes)?,
                None => bytes,
            };
            self.row = crate::exec::scan::decode_table_row(&of.table, &whole)?;
        } else {
            self.read(std::iter::empty(), ctx)?;
        }
        if let Some(map) = self.of.and_then(|o| o.map.as_ref()) {
            self.row = map.iter().map(|m| m.and_then(|i| self.row.get(i).cloned()).unwrap_or(Value::Null)).collect();
        }
        Ok(&self.row)
    }

    /// Where it has column `col` of the analyzed table.
    fn at(&self, col: usize) -> Option<usize> {
        match self.of.and_then(|o| o.map.as_ref()) {
            Some(map) => map.get(col).copied().flatten(),
            None => Some(col),
        }
    }

    /// Its value of column `col` goes to `to`: the memory that takes.
    fn give(&mut self, col: usize, to: &mut ColumnSample, fmt: &FormatCtx) -> usize {
        let Some(i) = self.at(col).filter(|i| *i < self.row.len()) else { return to.add(Value::Null, fmt) };
        if let Some((_, width)) = self.left.iter().find(|l| l.0 == i) {
            to.add_wide(*width);
            return 0;
        }
        to.add(std::mem::replace(&mut self.row[i], Value::Null), fmt)
    }
}

/// What the statistics of one column keep of its sampled values.
struct ColumnSample {
    ty: DataType,
    fresh: bool,
    kind: Kind,
    rows: usize,
    nulls: usize,
    /// The ones that aren't too wide, in order.
    values: Vec<Value>,
    /// How many are (past WIDTH_THRESHOLD, uncompressed).
    wide: usize,
    /// All of theirs.
    width: usize,
    /// The memory `values` takes.
    bytes: usize,
}

/// How a column's values are looked at: nothing but their size (compute_trivial_stats), as they are, by an array's elements too, or by
/// a tsvector's lexemes alone.
enum Kind {
    Counted,
    Values,
    Elements(Elements, DataType),
    Lexemes(Lexemes),
}

impl ColumnSample {
    fn new(tg: &Target, cat: &crate::catalog::Catalog) -> ColumnSample {
        let kind = match &tg.ty {
            DataType::TsVector => Kind::Lexemes(Lexemes::new(tg)),
            DataType::Range(_) | DataType::Multirange(_) => Kind::Values,
            ty if type_ops(cat, ty).0 == 0 => Kind::Counted,
            DataType::Array(e) if matches!(type_ops(cat, e), (eq, lt) if eq != 0 && lt != 0) && cat.type_hashable(e) => {
                Kind::Elements(Elements::new(tg), (**e).clone())
            }
            _ => Kind::Values,
        };
        ColumnSample { ty: tg.ty.clone(), fresh: tg.fresh, kind, rows: 0, nulls: 0, values: Vec::new(), wide: 0, width: 0, bytes: 0 }
    }

    /// Whether the values are needed however wide they are.
    fn reads(&self) -> bool {
        matches!(self.kind, Kind::Elements(..) | Kind::Lexemes(_)) || self.keeps_all()
    }

    fn keeps_all(&self) -> bool {
        matches!(self.ty, DataType::Range(_) | DataType::Multirange(_))
    }

    /// A value too wide, of `width`.
    fn add_wide(&mut self, width: usize) {
        self.rows += 1;
        self.wide += 1;
        self.width += width;
    }

    /// The next row's value: the memory it takes from now on.
    fn add(&mut self, v: Value, fmt: &FormatCtx) -> usize {
        self.rows += 1;
        if v.is_null() {
            self.nulls += 1;
            return 0;
        }
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
        let len = relsize::typlen(&self.ty);
        let raw = if len < 0 { relsize::datum_width(&v, &self.ty, &text) } else { 0 };
        // A short header (1 byte) where a new datum has 4.
        self.width += if self.fresh && len == -1 && raw <= 127 { raw + 3 } else { raw };
        match &mut self.kind {
            Kind::Counted => return 0,
            Kind::Lexemes(l) => {
                l.add(&v);
                return 0;
            }
            Kind::Elements(e, _) if raw <= ARRAY_WIDTH_THRESHOLD => e.add(&v),
            _ => {}
        }
        if raw > WIDTH_THRESHOLD && !self.keeps_all() {
            self.wide += 1;
            return 0;
        }
        self.values.push(v);
        let more = crate::exec::workmem::row_memory(&self.values[self.values.len() - 1..]);
        self.bytes += more;
        more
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
        // is in the sample at the end, the same picks, and its out-of-line values are read then.)
        let mut reservoir: Vec<(usize, Kept)> = Vec::new();
        let mut sources: Vec<Source> = Vec::new();
        let mut held = crate::exec::workmem::Held::new(self.ctx);
        let (mut total, mut keys) = (0usize, false);
        let mut offer = |row: &mut dyn FnMut() -> Kept| {
            let at = if total < want { reservoir.len() } else { (next() % (total as u64 + 1)) as usize };
            if at < want {
                let mut row = row();
                if let (true, Kept::Stored(_, bytes, _)) = (keys, &mut row) {
                    *bytes = None;
                }
                let mut size = held.bytes() + row.size();
                match reservoir.get_mut(at) {
                    Some(r) => {
                        size -= r.1.size();
                        *r = (total, row);
                    }
                    None => reservoir.push((total, row)),
                }
                if held.now(size) && !keys {
                    // (Too much for the rows as well: they are read again by their keys.)
                    keys = true;
                    for (_, r) in &mut reservoir {
                        if let Kept::Stored(_, bytes, _) = r {
                            *bytes = None;
                        }
                    }
                    held.now(reservoir.iter().map(|r| r.1.size()).sum());
                }
            }
            total += 1;
        };
        let (mut all_rows, mut sampled) = (0usize, false);
        // (The rows of the table's own storage, when that is what was read: how many there
        // are is what the caller would count again.)
        let mut local = None;
        if inherit {
            self.inherited_rows(t, &mut sources, &mut offer)?;
        } else if t.foreign.is_some() && crate::ext::postgres_fdw::scan::is_postgres_fdw(&self.cat, t) {
            // postgresAcquireSampleRowsFunc: the remote table's rows, sampled remotely when
            // it has more than the sample takes; its pages and rows are pg_class's.
            let s = crate::ext::postgres_fdw::scan::remote_sample(t, self.ctx, want, &mut |row| {
                let mut row = Some(row);
                offer(&mut || Kept::Made(row.take().unwrap()));
            })?;
            self.cat.relstats.insert(t.oid, RelStats { pages: s.pages, tuples: s.total, allvisible: 0, allfrozen: 0 });
            if s.sampled {
                (all_rows, sampled) = (s.total as usize, true);
            }
        } else if crate::ext::file_fdw::is_file_table(&self.cat, t) {
            // file_fdw's file_acquire_sample_rows.
            for row in crate::ext::file_fdw::read_all(t, self.ctx)? {
                let mut row = Some(row);
                offer(&mut || Kept::Made(row.take().unwrap()));
            }
        } else if let Some(st) = crate::sql::paths::stand_in_of(t) {
            // A system catalog: the rows it shows.
            let rows = crate::catalog::system::rows(st, self.ctx)?;
            local = Some(rows.len());
            for row in rows {
                let mut row = Some(row);
                offer(&mut || Kept::Made(row.take().unwrap()));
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
            sources.push(Source::of(t, None, self.ctx));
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
                    let mut scan = self.ctx.txn.borrow().scan(&ranges[i].0, &ranges[j - 1].1).raw();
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
                        offer(&mut || Kept::stored(&batch, &lz, row, 0));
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
                let mut scan = self.ctx.txn.borrow().scan(&start, &end).raw();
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
                    offer(&mut || Kept::stored(&batch, &lz, at, 0));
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
        reservoir.sort_unstable_by_key(|(i, _)| *i);
        if reservoir.is_empty() {
            return Ok(local);
        }
        let sample = Sample { rows: reservoir.into_iter().map(|(_, r)| r).collect(), sources };
        progress.set(0, 3);
        let fmt = FormatCtx::default();
        let mut computed = Vec::new();
        // (As many columns at a time as may be held of the sample: the others' values with another pass over it.)
        let mut left: Vec<&Target> = targets.iter().collect();
        while !left.is_empty() {
            let mut cols: Vec<ColumnSample> = left.iter().map(|tg| ColumnSample::new(tg, &self.cat)).collect();
            let mut held = crate::exec::workmem::Held::new(self.ctx);
            sample.each(self.ctx, |r| {
                r.read(left[..cols.len()].iter().zip(&cols).map(|(tg, c)| ((tg.attnum - 1) as usize, c.reads())), self.ctx)?;
                let mut more = 0;
                for (tg, c) in left.iter().zip(&mut cols) {
                    more += r.give((tg.attnum - 1) as usize, c, &fmt);
                }
                if held.add(more) && cols.len() > 1 {
                    // (The last columns go: of what each holds, enough for the rest.)
                    let had = held.bytes();
                    let mut now = had;
                    while cols.len() > 1 && now > had / 2 {
                        now -= cols.pop().map_or(0, |c| c.bytes).min(now);
                    }
                    held.now(now);
                }
                Ok(())
            })?;
            if cols.len() < left.len() {
                crate::exec::dml::SAMPLED_AGAIN[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            for (tg, values) in left.drain(..cols.len()).zip(cols) {
                let col = (tg.attnum - 1) as usize;
                if let Some(st) = self.column_stats(tg, values, total as f64, &fmt)? {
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
        }
        store(&mut self.cat.colstats, t.oid, inherit, computed);
        self.analyze_statistics(t, &targets, &sample, total as f64, inherit, &fmt)?;
        for (bix, cols) in index_targets {
            let mut values: Vec<ColumnSample> = cols.iter().map(|tg| ColumnSample::new(tg, &self.cat)).collect();
            sample.each(self.ctx, |r| {
                if let Some(mut keys) = super::table::index_values(&bix, r.whole(self.ctx)?, self)? {
                    for (tg, c) in cols.iter().zip(&mut values) {
                        c.add(std::mem::replace(&mut keys[(tg.attnum - 1) as usize], Value::Null), &fmt);
                    }
                }
                Ok(())
            })?;
            let Some(keys) = values.first().map(|c| c.rows).filter(|n| *n > 0) else { continue };
            // The index's share of the table, scaled from the sample.
            let total_index = (keys as f64 * total as f64 / sample.rows.len() as f64).ceil();
            let mut computed = Vec::new();
            for (tg, values) in cols.iter().zip(values) {
                if let Some(st) = self.column_stats(tg, values, total_index, &fmt)? {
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
        sample: &Sample,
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
        let numrows = sample.rows.len();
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
            let key = |attnum, ty: DataType, type_oid, coll, fresh| StatKey {
                like: type_coll(&self.cat, &ty, coll).filter(|c| !c.deterministic),
                attnum, ty, type_oid, coll, values: Vec::with_capacity(numrows), wide: Vec::with_capacity(numrows), fresh,
            };
            let mut keys: Vec<StatKey> = cols
                .iter()
                .map(|c| key(c.attnum, c.ty.clone(), t.columns[c.attnum as usize - 1].domain.unwrap_or_else(|| c.ty.oid()), c.coll, false))
                .collect();
            let exprs = st.exprs.iter().map(|e| self.binder().bind_def_at(crate::sql::binder::place::Place::Key(&ta), e)).collect::<Result<Vec<_>>>()?;
            for (i, ex) in exprs.iter().enumerate() {
                let ty = ex.ty();
                keys.push(key(-(i as i16) - 1, ty.clone(), ty.oid(), crate::catalog::system::type_collation(&ty), fresh_value(ex)));
            }
            let mut held = crate::exec::workmem::Held::new(self.ctx);
            sample.each(self.ctx, |r| {
                let row = r.whole(self.ctx)?;
                let mut more = 0;
                for (i, k) in keys.iter_mut().enumerate() {
                    let v = match i.checked_sub(cols.len()) {
                        None => row.get(cols[i].attnum as usize - 1).cloned().unwrap_or(Value::Null),
                        Some(e) => crate::sql::expr::eval(&exprs[e], row, self.ctx)?,
                    };
                    more += k.add(v, fmt);
                }
                held.add(more);
                Ok(())
            })?;
            let cmps: Vec<Box<dyn Fn(&Value, &Value) -> Ordering>> =
                keys.iter().map(|k| value_cmp(&self.cat, &k.ty, k.coll)).collect();
            let sets = StatSets {
                keys: &keys,
                cmps: &cmps,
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
                            let mut vals = ColumnSample::new(&tg, &self.cat);
                            k.values.iter().zip(&k.wide).for_each(|(v, w)| match w {
                                Some(w) => vals.add_wide(w.size),
                                None => _ = vals.add(v.clone(), fmt),
                            });
                            out.push(self.column_stats(&tg, vals, numrows as f64, fmt)?.map(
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

    /// An inheritance tree's rows, the parent's own, then each child's (whose columns `Source::map` puts in the parent's order).
    fn inherited_rows(&self, t: &Table, sources: &mut Vec<Source>, offer: &mut dyn FnMut(&mut dyn FnMut() -> Kept)) -> Result<()> {
        for oid in self.cat.inheritors(t.oid) {
            let Some(c) = self.cat.tables.get(&oid).cloned() else {
                continue;
            };
            if c.partkey.is_some() {
                continue;
            }
            let map = t.columns.iter().map(|pc| if pc.dropped { None } else { c.column_index(&pc.name) }).collect();
            let from = sources.len();
            sources.push(Source::of(&c, Some(map), self.ctx));
            let mut scan = self.scan_rows(&c).scan.raw();
            let mut batch = crate::storage::batch::RowBatch::default();
            let (mut lz, cols) = (crate::storage::batch::LazyRows::default(), scan.has_cols());
            loop {
                batch.clear();
                fill_sample(&mut scan, &mut batch, &mut lz, cols)?;
                if batch.is_empty() {
                    break;
                }
                for i in batch.pos()..batch.len() {
                    self.ctx.check()?;
                    offer(&mut || Kept::stored(&batch, &lz, i, from));
                }
            }
        }
        Ok(())
    }

    /// The statistics of one column over its sampled values (`None`: nothing to store).
    fn column_stats(
        &self,
        tg: &Target,
        values: ColumnSample,
        total: f64,
        fmt: &FormatCtx,
    ) -> Result<Option<ColStats>> {
        if let DataType::Range(rt) | DataType::Multirange(rt) = &tg.ty {
            let ranges = values.values.iter().filter_map(|v| match v {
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
            });
            return Ok(self.range_stats(tg, rt, ranges.collect(), &values, fmt));
        }
        let (eq, lt) = type_ops(&self.cat, &tg.ty);
        // (Values sort and compare under the column's collation, attcollation: a
        // non-byte-order one's groups and order are its own.)
        let coll = type_coll(&self.cat, &tg.ty, tg.coll);
        Ok(match &values.kind {
            Kind::Lexemes(c) => Some(c.stats(tg, &values)),
            Kind::Counted => trivial_stats(&tg.ty, &values),
            Kind::Values | Kind::Elements(..) => {
                let mut st = if lt != 0 {
                    scalar_stats(tg, &values, total, eq, lt, fmt, coll.as_deref())
                } else {
                    distinct_stats(tg, &values, total, eq, fmt)
                };
                if let (Some(st), Kind::Elements(c, elem)) = (&mut st, &values.kind) {
                    c.stats(tg, elem, type_ops(&self.cat, elem).0, st, fmt, coll.as_deref());
                }
                st
            }
        })
    }

    /// compute_range_stats: a bounds histogram and a length histogram with the empty fraction.
    fn range_stats(
        &self,
        tg: &Target,
        rt: &crate::types::range::RangeType,
        ranges: Vec<crate::types::range::Range>,
        values: &ColumnSample,
        fmt: &FormatCtx,
    ) -> Option<ColStats> {
        let (samplerows, null_cnt) = (values.rows, values.nulls);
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
            ranges.iter().filter(|r| !r.empty).collect();
        let empty_cnt = non_null - nonempty.len();
        let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
        let mut st = ColStats {
            attnum: 0,
            inherit: false,
            nullfrac,
            width: (values.width as f64 / non_null as f64) as i32,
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
    /// Its values; NULL stands for a wide one.
    values: Vec<Value>,
    wide: Vec<Option<Wide>>,
    fresh: bool,
    /// The collation, where unequal strings may be equal under it.
    like: Option<Arc<crate::types::collation::Collation>>,
}

/// A value past WIDTH_THRESHOLD, which isn't held: statistics of several columns count its row, by its hash, but don't show it.
#[derive(Clone, Copy)]
struct Wide {
    hash: u128,
    size: usize,
}

impl StatKey {
    /// The next row's value: what it takes in memory.
    fn add(&mut self, v: Value, fmt: &FormatCtx) -> usize {
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
        let size = if v.is_null() || relsize::typlen(&self.ty) >= 0 { 0 } else { relsize::datum_width(&v, &self.ty, &text) };
        if size <= WIDTH_THRESHOLD {
            self.wide.push(None);
            self.values.push(v);
            return crate::exec::workmem::row_memory(&self.values[self.values.len() - 1..]);
        }
        let half = |seed: u8| {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            seed.hash(&mut h);
            match (&self.like, &v) {
                (Some(c), Value::Text(s)) => c.key(s).hash(&mut h),
                _ => v.hash(&mut h),
            }
            u128::from(h.finish())
        };
        self.wide.push(Some(Wide { hash: half(0) << 64 | half(1), size }));
        self.values.push(Value::Null);
        size_of::<Value>() + size_of::<Option<Wide>>()
    }
}

/// A statistics object's sampled keys, with their orderings.
struct StatSets<'a> {
    keys: &'a [StatKey],
    cmps: &'a [Box<dyn Fn(&Value, &Value) -> Ordering>],
    numrows: usize,
}

impl StatSets<'_> {
    /// multi_sort_compare over the keys `dims` of rows `a` and `b`.
    fn cmp_rows(&self, a: usize, b: usize, dims: &[usize]) -> Ordering {
        for &d in dims {
            let k = &self.keys[d];
            let o = match (&k.wide[a], &k.wide[b]) {
                (None, None) => (self.cmps[d])(&k.values[a], &k.values[b]),
                (a, b) => a.map(|w| w.hash).cmp(&b.map(|w| w.hash)),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// build_sorted_items: the rows without too-wide values in `dims`, sorted.
    fn sorted_rows(&self, dims: &[usize]) -> Vec<usize> {
        let mut rows: Vec<usize> = (0..self.numrows)
            .filter(|&i| !dims.iter().any(|&d| self.keys[d].wide[i].is_some()))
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
    values: &ColumnSample,
    totalrows: f64,
    eq: u32,
    lt: u32,
    fmt: &FormatCtx,
    coll: Option<&crate::types::collation::Collation>,
) -> Option<ColStats> {
    let cmpv = |a: &Value, b: &Value| match coll {
        Some(c) => crate::types::collation::cmp_values(c, a, b),
        None => a.cmp_total(b),
    };
    let (samplerows, null_cnt, toowide_cnt, total_width) = (values.rows, values.nulls, values.wide, values.width);
    let nonnull_cnt = samplerows - null_cnt;
    let mut sorted: Vec<(&Value, usize)> = values.values.iter().zip(0..).collect();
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
    values: &ColumnSample,
    totalrows: f64,
    eq: u32,
    fmt: &FormatCtx,
) -> Option<ColStats> {
    let (samplerows, null_cnt, toowide_cnt, total_width) = (values.rows, values.nulls, values.wide, values.width);
    let nonnull_cnt = samplerows - null_cnt;
    let num_mcv_max = tg.stattarget as usize;
    let track_max = (2 * num_mcv_max).max(10);
    let mut track: Vec<(&Value, usize)> = Vec::new();
    for v in &values.values {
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
fn trivial_stats(ty: &DataType, values: &ColumnSample) -> Option<ColStats> {
    Some(ColStats {
        attnum: 0,
        inherit: false,
        nullfrac: (values.nulls as f64 / values.rows as f64) as f32,
        width: avg_width(ty, values.width, values.rows - values.nulls),
        distinct: 0.0,
        slots: Vec::new(),
    })
}

/// compute_tsvector_stats (ts_typanalyze): the null fraction, the average width, the column
/// taken as unique, and the most common lexemes by Lossy Counting, sorted by length then bytes
/// (tsmatchsel's binary search), their frequencies followed by the least and the greatest.
struct Lexemes {
    bucket_width: usize,
    /// (lexeme, frequency, delta)
    items: Vec<(String, usize, usize)>,
    index: std::collections::HashMap<String, usize>,
    lexeme_no: usize,
    b_current: usize,
}

impl Lexemes {
    fn new(tg: &Target) -> Lexemes {
        let bucket_width = (tg.stattarget as usize * 10 + 10) * 1000 / 7;
        Lexemes { bucket_width, items: Vec::new(), index: Default::default(), lexeme_no: 0, b_current: 1 }
    }

    fn add(&mut self, v: &Value) {
        let Value::TsVector(tv) = v else { return };
        for lx in &tv.lexemes {
            match self.index.get(&lx.word) {
                Some(&i) => self.items[i].1 += 1,
                None => {
                    self.index.insert(lx.word.clone(), self.items.len());
                    self.items.push((lx.word.clone(), 1, self.b_current - 1));
                }
            }
            self.lexeme_no += 1;
            if self.lexeme_no % self.bucket_width == 0 {
                // prune_lexemes_hashtable.
                let b = self.b_current;
                self.items.retain(|it| it.1 + it.2 > b);
                self.index = self.items.iter().enumerate().map(|(i, it)| (it.0.clone(), i)).collect();
                self.b_current += 1;
            }
        }
    }

    fn stats(&self, tg: &Target, values: &ColumnSample) -> ColStats {
        let num_mcelem = tg.stattarget as usize * 10;
        let (samplerows, null_cnt, total_width) = (values.rows, values.nulls, values.width as f64);
        let (items, lexeme_no, bucket_width) = (&self.items, self.lexeme_no, self.bucket_width);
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
}

/// compute_array_stats: the most common elements (with the minimum, maximum and null-element
/// frequencies after them) and a histogram of distinct-element counts.
struct Elements {
    bucket_width: usize,
    /// (element, frequency, delta, last array)
    items: Vec<(Value, usize, usize, usize)>,
    index: std::collections::HashMap<Value, usize>,
    counts: std::collections::BTreeMap<usize, usize>,
    analyzed_rows: usize,
    element_no: usize,
    null_elem_cnt: usize,
    b_current: usize,
}

impl Elements {
    fn new(tg: &Target) -> Elements {
        Elements {
            bucket_width: tg.stattarget as usize * 10 * 1000 / 7,
            items: Vec::new(),
            index: Default::default(),
            counts: Default::default(),
            analyzed_rows: 0,
            element_no: 0,
            null_elem_cnt: 0,
            b_current: 1,
        }
    }

    fn add(&mut self, v: &Value) {
        let Value::Array(a) = v else { return };
        let array_no = self.analyzed_rows;
        self.analyzed_rows += 1;
        let mut null_present = false;
        let mut distinct_count = 0;
        for x in &a.items {
            if x.is_null() {
                null_present = true;
                continue;
            }
            match self.index.get(x) {
                Some(&i) => {
                    if self.items[i].3 == array_no {
                        continue;
                    }
                    self.items[i].1 += 1;
                    self.items[i].3 = array_no;
                }
                None => {
                    self.index.insert(x.clone(), self.items.len());
                    self.items.push((x.clone(), 1, self.b_current - 1, array_no));
                }
            }
            distinct_count += 1;
            self.element_no += 1;
            if self.element_no % self.bucket_width == 0 {
                // Prune items that can't be frequent.
                let b = self.b_current;
                self.items.retain(|it| it.1 + it.2 > b);
                self.index = self.items.iter().enumerate().map(|(i, it)| (it.0.clone(), i)).collect();
                self.b_current += 1;
            }
        }
        if null_present {
            self.null_elem_cnt += 1;
        }
        *self.counts.entry(distinct_count).or_default() += 1;
    }

    fn stats(
        &self,
        tg: &Target,
        elem: &DataType,
        eq: u32,
        st: &mut ColStats,
        fmt: &FormatCtx,
        coll: Option<&crate::types::collation::Collation>,
    ) {
        let num_mcelem = tg.stattarget as usize * 10;
        let (items, counts, bucket_width) = (&self.items, &self.counts, self.bucket_width);
        let (analyzed_rows, element_no, null_elem_cnt) = (self.analyzed_rows, self.element_no, self.null_elem_cnt);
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
            let sorted: Vec<(usize, usize)> = counts.iter().map(|(c, n)| (*c, *n)).collect();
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
