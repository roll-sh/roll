//! System catalog scans planned as table scans: a stand-in table of a catalog's columns
//! and the indexes Postgres has on it (`catalog/sys_indexes.tsv`), sized from its rows, so
//! the path a query's quals and ORDER BY make cheapest (an index scan in order, an
//! index-only scan, a bitmap scan) is chosen as for a table. The catalog's rows are
//! generated whole; an ordered path's are sorted in the index's order.

use super::*;
use crate::catalog::system::SysTable;
use crate::catalog::{Column, IndexColumn, IndexKey};
use crate::error::Result;
use crate::exec::Row;
use std::collections::HashMap;

/// The stand-in table's marker (no table of the catalog's has it).
const STAND_IN: u32 = u32::MAX;

/// The stand-in table for catalog `t` (its oid is the catalog's).
pub fn sys_table(t: SysTable) -> Arc<Table> {
    thread_local! {
        static TABLES: std::cell::RefCell<HashMap<u32, Arc<Table>>> = std::cell::RefCell::new(HashMap::new());
    }
    if let Some(t) = TABLES.with(|m| m.borrow().get(&t.oid()).cloned()) {
        return t;
    }
    let columns = t
        .columns()
        .iter()
        .map(|(n, ty)| {
            let mut c = Column::new(n.clone(), ty.clone());
            // (Catalog key columns are NOT NULL.)
            c.not_null = true;
            c
        })
        .collect();
    let table = Arc::new(Table {
        oid: t.oid(),
        schema: t.schema(),
        name: t.name().to_string(),
        owner: crate::catalog::BOOTSTRAP_SUPERUSER_OID,
        columns,
        pkey: None,
        pkey_index: None,
        pkey_unkeyed: false,
        indexes: Vec::new(),
        constraints: Vec::new(),
        next_index_id: STAND_IN,
        rowid_seq: None,
        temporary: false,
        unlogged: false,
        comment: None,
        rowtype: 0,
        rowarray: 0,
        toast: 0,
        toast_relname: None,
        toast_indname: None,
        rls: false,
        rls_force: false,
        of_type: 0,
        inherits: Vec::new(),
        partkey: None,
        partbound: None,
        options: Vec::new(),
        replident: None,
        foreign: None,
        detach_pending: false,
    });
    TABLES.with(|m| m.borrow_mut().insert(t.oid(), table.clone()));
    table
}

/// The catalog a stand-in table is for.
pub(crate) fn stand_in_of(t: &Table) -> Option<SysTable> {
    if t.next_index_id != STAND_IN || t.oid >= crate::catalog::FIRST_USER_OID {
        return None;
    }
    SysTable::by_oid(t.oid)
}

/// Postgres's btree indexes on catalog `t`: (index, unique). (Read from the list once for
/// every catalog, no lock after: planning asks for each catalog column an estimate looks at.)
fn sys_indexes(t: SysTable) -> &'static [Arc<Index>] {
    static BY_TABLE: std::sync::OnceLock<HashMap<u32, Vec<Arc<Index>>>> = std::sync::OnceLock::new();
    BY_TABLE
        .get_or_init(|| {
            // (The list's lines by catalog, split once: a process's first plan read it whole
            // for every catalog.)
            let mut lines: HashMap<&str, Vec<(usize, Vec<&str>)>> = HashMap::new();
            for (n, line) in INDEXES.lines().filter(|l| !l.starts_with('#')).enumerate() {
                let f: Vec<&str> = line.split('\t').collect();
                if f.len() >= 3 {
                    lines.entry(f[0]).or_default().push((n, f));
                }
            }
            let mut m = HashMap::new();
            for t in SysTable::all() {
                // (The first of an oid, as `SysTable::by_oid` finds it.)
                if let std::collections::hash_map::Entry::Vacant(e) = m.entry(t.oid()) {
                    e.insert(read_sys_indexes(t, lines.get(t.name()).map_or(&[][..], |v| v.as_slice())));
                }
            }
            m
        })
        .get(&t.oid())
        .map_or(&[], |v| v.as_slice())
}

static INDEXES: &str = include_str!("../../catalog/sys_indexes.tsv");

/// Catalog `t`'s indexes from its lines of the list: (line number, fields).
fn read_sys_indexes(t: SysTable, lines: &[(usize, Vec<&str>)]) -> Vec<Arc<Index>> {
    let cols = t.columns();
    let mut out = Vec::new();
    for (n, f) in lines {
        let n = *n;
        let keys: Option<Vec<usize>> = f[2]
            .split(',')
            .map(|k| cols.iter().position(|(c, _)| c == k))
            .collect();
        let Some(keys) = keys else { continue };
        out.push(Arc::new(Index {
            // (Apart from every real relation's.)
            oid: 0xF000_0000 + n as u32,
            name: f[1].to_string(),
            table: t.oid(),
            id: 0,
            columns: keys
                .iter()
                .map(|&k| IndexColumn {
                    key: IndexKey::Column(k),
                    desc: false,
                    nulls_first: false,
                    opclass: 0,
                    collation: None,
                    stattarget: None,
                    storage: None,
                    opclass_options: Vec::new(),
                })
                .collect(),
            include: Vec::new(),
            unique: f.get(3) == Some(&"t"),
            primary: false,
            nulls_not_distinct: false,
            predicate: None,
            method: "btree".into(),
            valid: true,
            options: Vec::new(),
            parent: 0,
            clustered: false,
            replident: false,
            not_ready: false,
            dead: false,
            check_xmin: 0,
        }));
    }
    out
}

/// A stand-in table's indexes: its catalog's (None: not a stand-in).
pub(crate) fn stand_in_indexes(t: &Table) -> Option<&'static [Arc<Index>]> {
    stand_in_of(t).map(sys_indexes)
}

/// get_actual_variable_range of stand-in table `t`'s column `col`: the least or greatest of
/// its catalog's rows' values there, when one of Postgres's btree indexes on the catalog has it
/// as its first column (None otherwise, as for a table without such an index). A comparison
/// past the histogram's ends, or a merge join's scan fractions, then see the catalog's actual
/// range: `pg_class.oid < 1` selects nothing rather than the histogram's cutoff, so a merge
/// join of pg_constraint.confrelid (all 0 in initdb's statistics) against pg_class.oid is
/// costed as the full scan Postgres costs it, not stopping after a few rows.
pub(super) fn sys_column_end(t: &Table, col: usize, min: bool, ctx: &ExecCtx) -> Option<Value> {
    let st = stand_in_of(t)?;
    let leads = |ix: &Arc<Index>| matches!(ix.columns.first().map(|c| &c.key), Some(IndexKey::Column(k)) if *k == col);
    if !sys_indexes(st).iter().any(leads) {
        return None;
    }
    let mut out: Option<Value> = None;
    let mut see = |x: &Value| {
        if x.is_null() {
            return;
        }
        let better = out.as_ref().is_none_or(|o| {
            let ord = crate::exec::agg::cmp_rows(std::slice::from_ref(x), std::slice::from_ref(o));
            if min { ord.is_lt() } else { ord.is_gt() }
        });
        if better {
            out = Some(x.clone());
        }
    };
    if crate::catalog::system::rows_cacheable(st) {
        let rows = crate::catalog::system::rows_shared(st, ctx).ok()?;
        for c in rows.chunks() {
            for i in 0..c.len() {
                c.with_value(i, col, &mut see);
            }
        }
    } else {
        for r in crate::catalog::system::rows(st, ctx).ok()? {
            see(&r[col]);
        }
    }
    out
}

/// Whether stand-in table `t`'s column `col` is the one key of a unique index of its
/// catalog's (examine_variable's isunique).
pub(crate) fn sys_unique_col(t: &Table, col: usize) -> bool {
    stand_in_of(t).is_some_and(|st| {
        sys_indexes(st).iter().any(|ix| {
            ix.unique && ix.columns.len() == 1 && matches!(ix.columns[0].key, IndexKey::Column(c) if c == col)
        })
    })
}

/// The catalog's size as the planner sees it (`explain::sys_rel_size`).
pub fn sys_size(t: SysTable, ctx: &ExecCtx) -> RelSize {
    crate::sql::explain::sys_rel_size(t, ctx)
}

const PG_STATISTIC_RELID_ATT_INH_INDEX: u32 = 2696;

/// The index paths' view of the catalog's indexes (all its rows visible: index-only scans
/// read no heap).
pub(super) fn sys_index_infos(t: SysTable, tuples: f64) -> Vec<IndexInfo> {
    let table = sys_table(t);
    let fresh = crate::catalog::static_rows::initdb_class_sizes();
    let fresh_tuples = fresh.get(&t.oid()).map_or(0.0, |s| s.1 as f64);
    let mut out: Vec<IndexInfo> = sys_indexes(t)
        .iter()
        .cloned()
        .map(|ix| {
            let keys: Vec<Expr> = ix
                .columns
                .iter()
                .filter_map(|c| match c.key {
                    IndexKey::Column(k) => Some(Expr::Col(k, table.columns[k].ty.clone())),
                    _ => None,
                })
                .collect();
            // (Leaf pages at 90% full: the keys and their tuple headers.)
            let kw: u32 = keys.iter().map(|k| costs::type_width(&k.ty())).sum();
            let built = ((tuples * (kw as f64 + 16.0)) / (8192.0 * 0.9)).ceil().max(1.0) + 1.0;
            // A fresh database's index has initdb's pages (pg_statistic's grew to four with
            // initdb's ANALYZE after the VACUUM that set its relpages), more in proportion
            // once the catalog's rows outgrow initdb's.
            let pages = match fresh.get(&ix.oid) {
                Some(&(p, _)) if fresh_tuples > 0.0 => {
                    let p = if ix.oid == PG_STATISTIC_RELID_ATT_INH_INDEX { 4.0 } else { p as f64 };
                    if tuples > fresh_tuples { (p * tuples / fresh_tuples).ceil() } else { p }
                }
                Some(&(p, _)) => built.max(p as f64),
                None => built,
            };
            let height = if pages <= 2.0 { 0 } else { 1 };
            let n = keys.len();
            IndexInfo {
                // (A system index is by its types' own classes.)
                ops_order: Vec::new(),
                canreturn: keys
                    .iter()
                    .filter_map(|k| match k {
                        Expr::Col(c, _) => Some(*c),
                        _ => None,
                    })
                    .collect(),
                ix,
                am: Am::Btree,
                keys,
                pred: Vec::new(),
                target: false,
                pages,
                tuples,
                height,
                order: vec![None; n],
                colls: vec![None; n],
                kcolls: Vec::new(),
                key_colls: Vec::new(),
                unnamed: Vec::new(),
                fam_ops: Vec::new(),
                user_ops: Vec::new(),
                gin: None,
            }
        })
        .collect();
    // (get_relation_info's list: descending OIDs.)
    out.sort_by_key(|a| std::cmp::Reverse(a.ix.oid));
    out
}

/// A system catalog's rows in the order of the index `s` reads (backward when it scans so),
/// and the position each came from.
pub fn sys_index_order(rows: Vec<Row>, s: &ScanPlan, ctx: &ExecCtx) -> Result<(Vec<Row>, Vec<usize>)> {
    let Some((ix, _)) = &s.index else {
        let n = rows.len();
        return Ok((rows, (0..n).collect()));
    };
    let keys: Vec<usize> = ix
        .columns
        .iter()
        .filter_map(|c| match c.key {
            IndexKey::Column(k) => Some(k),
            _ => None,
        })
        .collect();
    let sk = SortKey {
        expr: Expr::Col(0, DataType::Unknown),
        desc: false,
        nulls_first: false,
        using: None,
    };
    let mut idx: Vec<usize> = (0..rows.len()).collect();
    let mut err = None;
    idx.sort_by(|&a, &b| {
        for &k in &keys {
            match crate::exec::nodes::compare_values(&rows[a][k], &rows[b][k], &sk, ctx) {
                Ok(Ordering::Equal) => {}
                Ok(o) => return o,
                Err(e) => {
                    err.get_or_insert(e);
                    return Ordering::Equal;
                }
            }
        }
        Ordering::Equal
    });
    if let Some(e) = err {
        return Err(e);
    }
    if s.reverse {
        idx.reverse();
    }
    let mut slots: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
    let out = idx.iter().map(|&i| slots[i].take().expect("each once")).collect();
    Ok((out, idx))
}

/// The SysScan under a Sort's projections, its keys over its row.
fn sys_target(p: &mut Plan, keys: Vec<Expr>) -> Option<(&mut Plan, Vec<Expr>)> {
    match p {
        Plan::Project { input, exprs } => {
            let keys = keys
                .into_iter()
                .map(|k| {
                    k.transform(&mut |e| {
                        Ok(match e {
                            Expr::Col(i, t) => exprs.get(i).cloned().unwrap_or(Expr::Col(i, t)),
                            e => e,
                        })
                    })
                    .unwrap()
                })
                .collect();
            sys_target(take(input), keys)
        }
        Plan::SysScan { .. } => Some((p, keys)),
        _ => None,
    }
}

impl Planner<'_, '_> {
    /// The relation path generation sees for a catalog scan.
    pub(super) fn sys_rel(&self, t: SysTable, filter: Option<&Expr>, needed: &[bool]) -> Rel {
        let table = sys_table(t);
        let mut s = stand_in_scan(table, filter.cloned());
        s.written = written_order(filter);
        self.rel(&s, needed).expect("a stand-in relation")
    }

    /// A catalog's scan alone: its path chosen as a table's (sequential, index, index-only
    /// or bitmap scan, for a LIMIT's fraction). Whether it was planned here.
    pub(super) fn sys_plain_scan(&self, p: &mut Plan, needed: &[bool], lim: Option<(f64, f64)>) -> bool {
        let Plan::SysScan { table, filter, path, mark: None, .. } = p else {
            return false;
        };
        if path.is_some() || table.is_view() || sys_indexes(*table).is_empty() {
            return false;
        }
        let rel = self.sys_rel(*table, filter.as_ref(), needed);
        let want = Want { merge: Vec::new(), merge_coll: Vec::new(), keys: Vec::new(), limit: lim, group: false };
        let chosen = self.choose(&rel, &want, 0);
        let mut s = stand_in_scan(rel.table.clone(), filter.clone());
        s.written = rel.written.as_ref().clone();
        apply(&rel, &mut s, &chosen);
        // (An index scan's rows come in its index's order, which a Sort above may count on: an
        // Incremental Sort over a join of it.)
        let ordered = matches!(s.access, Access::Index { .. });
        *path = Some(Arc::new(crate::sql::plan::SysPath { scan: s, ordered }));
        true
    }

    /// A Sort over a catalog's scan (through projections): read an index in order when
    /// that is cheapest (the sort goes), or the catalog by a bitmap scan. Whether the scan
    /// was planned here.
    pub(super) fn sys_ordered_scan(&self, p: &mut Plan, needed: &[bool], lim: Option<(f64, f64)>) -> bool {
        let Plan::Sort { input, keys } = p else {
            return false;
        };
        if keys.iter().any(|k| k.using.is_some()) {
            return false;
        }
        let key_exprs: Vec<Expr> = keys.iter().map(|k| k.expr.clone()).collect();
        let dirs: Vec<(bool, bool)> = keys.iter().map(|k| (k.desc, k.nulls_first)).collect();
        let scan_needed = scan_needs(input, needed);
        let Some((scan, mapped)) = sys_target(take(input), key_exprs) else {
            return false;
        };
        let Plan::SysScan { table, filter, path, .. } = scan else {
            return false;
        };
        if path.is_some() || table.is_view() || sys_indexes(*table).is_empty() {
            return false;
        }
        let rel = self.sys_rel(*table, filter.as_ref(), &scan_needed);
        let width: u32 = table
            .columns()
            .iter()
            .enumerate()
            .filter(|(i, _)| scan_needed.get(*i).copied().unwrap_or(true))
            .map(|(_, (_, ty))| costs::type_width(ty))
            .sum();
        let want = Want {
            merge_coll: Vec::new(),
            merge: Vec::new(),
            group: false,
            keys: mapped
                .into_iter()
                .zip(dirs)
                // (A key an equality fixes is no pathkey.)
                .filter(|(expr, _)| !const_equated(&rel, expr))
                .map(|(expr, (desc, nulls_first))| PathKey {
                    expr,
                    desc,
                    nulls_first,
                    cmp: 0,
                    coll: 0,
                    ident: None,
                    op: None,
                })
                .collect(),
            limit: lim,
        };
        let chosen = self.choose(&rel, &want, width);
        let (ordered, base) = match &chosen.kind {
            PathKind::Sort(inner) => (false, (**inner).clone()),
            _ => (true, chosen.clone()),
        };
        // (A sequential scan sorted: as the catalog is scanned already.)
        if !ordered && matches!(base.kind, PathKind::Seq) && self.g.seqscan {
            return false;
        }
        let mut s = stand_in_scan(rel.table.clone(), filter.clone());
        s.written = rel.written.as_ref().clone();
        apply(&rel, &mut s, &base);
        if let Access::Index { ordered: o, .. } = &mut s.access {
            *o = ordered;
        }
        // (Its rows in its index's order too where a Sort stays: an Incremental one.)
        let in_order = ordered || matches!(s.access, Access::Index { .. });
        *path = Some(Arc::new(crate::sql::plan::SysPath { scan: s, ordered: in_order }));
        if ordered {
            let Plan::Sort { input, .. } = std::mem::replace(p, Plan::One) else {
                unreachable!()
            };
            *p = Arc::try_unwrap(input).unwrap_or_else(|a| (*a).clone());
        }
        true
    }
}

/// A catalog's scan as a join group's relation (its paths chosen as a table's, a
/// parameterized index scan among them): the stand-in table's scan with the catalog scan's
/// filter. None for a view, or a catalog without indexes.
pub(super) fn sys_leaf_scan(t: SysTable, filter: Option<&Expr>) -> Option<ScanPlan> {
    if t.is_view() || sys_indexes(t).is_empty() {
        return None;
    }
    let mut s = stand_in_scan(sys_table(t), filter.cloned());
    s.written = written_order(filter);
    Some(s)
}

/// A stand-in table's scan with the catalog scan's filter.
fn stand_in_scan(table: Arc<Table>, filter: Option<Expr>) -> ScanPlan {
    ScanPlan {
        table,
        index: None,
        filter,
        pred_implied: None,
        with_key: false,
        reverse: false,
        mark: None,
        lock_order: 0,
        limit: None,
        sys: false,
        alias: None,
        current_of: None,
        sample: None,
        excl: None,
        part_excl: None,
        part: None,
        access: Default::default(),
        col_aliases: None,
        written: Vec::new(),
        phv_quals: Vec::new(),
        phv_proj: false,
        check_as: None,
        secured: None,
        rti: Default::default(),
        useful: Default::default(),
        params: Default::default(),
        reltarget: Default::default(),
        fdw: None,
        rtindex: Default::default(),
        est: Default::default(),
        probed: Default::default(),
    }
}

/// The filter's conjuncts as baserestrictinfo holds them: equalities with a constant
/// (equivalence classes') after the others.
fn written_order(filter: Option<&Expr>) -> Vec<Expr> {
    let mut parts = Vec::new();
    if let Some(f) = filter {
        conjuncts(f.clone(), &mut parts);
    }
    let ec = |e: &Expr| {
        matches!(e, Expr::Call(d, a, _) if d.name == "=" && a.len() == 2
            && (matches!(a[0], Expr::Col(..)) && a[1].columns().is_empty()
                || matches!(a[1], Expr::Col(..)) && a[0].columns().is_empty()))
    };
    let (mut first, rest): (Vec<Expr>, Vec<Expr>) = parts.into_iter().partition(|e| !ec(e));
    first.extend(rest);
    first
}
