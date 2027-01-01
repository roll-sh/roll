//! Query plans. The binder produces them directly (it also picks indexes and join methods), and
//! the executor runs them as pull-based iterators.

use super::expr::Expr;
use super::func::FuncDef;
use crate::catalog::system::SysTable;
use crate::catalog::{Index, Table};
use crate::exec::agg::AggDef;
use crate::types::DataType;
use std::sync::Arc;

/// A column of a plan's output, as RowDescription reports it.
#[derive(Clone, Debug)]
pub struct OutCol {
    pub name: String,
    pub ty: DataType,
    /// Source table oid and attribute number, when the column is a plain table column.
    pub table: u32,
    pub attnum: i16,
    /// An array of a domain: its array type, which clients see (a domain itself shows as
    /// its base type).
    pub domain_array: Option<u32>,
    /// The domain (or array-of-domain) type the value has, which a table made from it keeps.
    pub domain: Option<u32>,
    /// The collation the producing query's target derives (with its strength, for set
    /// operations): `Some(Coll::None)` for a collatable column with none. None: the source
    /// column's (`table`, `attnum`), else the type's.
    pub collation: Option<crate::sql::binder::Coll>,
}

impl OutCol {
    pub fn new(name: impl Into<String>, ty: DataType) -> Self {
        OutCol {
            name: name.into(),
            ty,
            table: 0,
            attnum: 0,
            domain_array: None,
            domain: None,
            collation: None,
        }
    }

    /// The collation, by name, its values have, where that isn't its type's own.
    pub(crate) fn own_collation(&self, cat: &crate::catalog::Catalog) -> Option<String> {
        use crate::sql::binder::Coll;
        if !self.ty.collatable() {
            return None;
        }
        let c = match &self.collation {
            Some(Coll::Implicit(c) | Coll::Explicit(c, _)) => Some(c.clone()),
            Some(Coll::None | Coll::Conflict(..)) => None,
            None => crate::sql::binder::declared_collation(cat, self.table, self.attnum),
        };
        c.or_else(|| cat.typcollation(self.domain?)).filter(|c| self.ty.default_collation() != Some(c.as_str()))
    }

    /// Its collation's oid (0: a type without one, or none derived).
    pub fn collation_oid(&self, cat: &crate::catalog::Catalog) -> u32 {
        use crate::sql::binder::Coll;
        let types = crate::catalog::system::type_collation(&self.ty);
        let named = match &self.collation {
            _ if types == 0 => return 0,
            Some(Coll::Implicit(c) | Coll::Explicit(c, _)) => Some(c.clone()),
            Some(Coll::None | Coll::Conflict(..)) => return 0,
            None => crate::sql::binder::declared_collation(cat, self.table, self.attnum),
        };
        named.map_or(types, |n| crate::catalog::system::collation_oid_in(cat, &n).unwrap_or(types))
    }

    /// The type oid clients see.
    pub fn type_oid(&self) -> u32 {
        self.domain_array.unwrap_or_else(|| self.ty.oid())
    }
}

#[derive(Clone, Debug)]
pub struct SortKey {
    pub expr: Expr,
    pub desc: bool,
    pub nulls_first: bool,
    /// `ORDER BY x USING <op>`: a custom "less than".
    pub using: Option<Arc<FuncDef>>,
}

impl SortKey {
    /// A user operator class's ordering operator the key sorts by (`USING op`), by oid.
    pub fn ordering_op(&self) -> Option<u32> {
        self.using.as_ref()?.coll.as_ref().and_then(|c| crate::catalog::partition::comparator_op_oid(c))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    /// EXISTS / IN: left rows with at least one match.
    Semi,
    /// NOT EXISTS: left rows without a match.
    Anti,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOpKind {
    Union,
    Intersect,
    Except,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowMark {
    Update,
    NoKeyUpdate,
    Share,
    KeyShare,
}

/// A row mark of a LockRows (PlanRowMark): one relation of the query level (a table, or an
/// inheritance tree's members), the position of its rows' storage key in the LockRows's
/// input (NULL: no row, the nullable side of an outer join), and the lock its rows take
/// (None: ROW_MARK_REFERENCE, the row only re-read when a locked row changed concurrently).
#[derive(Clone, Debug)]
pub struct LockMark {
    pub col: usize,
    pub tables: Vec<Arc<Table>>,
    pub lock: Option<(RowMark, Wait)>,
    /// The relation's place in the range table (its first member's): where EXPLAIN puts
    /// its junk column among the level's other marks.
    pub rti: Rti,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Block,
    NoWait,
    SkipLocked,
}

/// How an index scan finds its range: equality on a prefix of the key columns, then an optional
/// range on the next column. `any` makes the last equality an `= ANY(array)` (several probes).
#[derive(Clone, Debug, Default)]
pub struct IndexBounds {
    pub eq: Vec<Expr>,
    pub any: Option<Expr>,
    pub lower: Option<(Expr, bool)>,
    pub upper: Option<(Expr, bool)>,
    /// The index's order when a column's made operator class orders it (its storage is in
    /// the values' own byte order): the keys an ordered scan sorts its rows by.
    pub order: Vec<SortKey>,
    /// Per key column, the collation its entries are keyed under (`BoundIndex::colls`).
    pub colls: Vec<Option<crate::storage::keys::KeyColl>>,
    /// Per key column, n for a char(n) key probed by `=` / `= ANY` with a bpchar value:
    /// the probe is trimmed of trailing spaces and padded to n, as the key is stored
    /// (`scan::padded`). 0 (or past the end): probed as it is.
    pub pads: Vec<u32>,
    /// A skip scan (PostgreSQL 18's skip arrays): within the range above, each distinct
    /// value of the first key columns read with bounds on the columns after.
    pub skip: Option<Box<SkipScan>>,
}

/// `IndexBounds::skip`.
#[derive(Clone, Debug)]
pub struct SkipScan {
    /// The types of the key columns skipped over (whose keys a scan takes apart).
    pub cols: Vec<DataType>,
    pub bounds: IndexBounds,
}

impl IndexBounds {
    /// Key column `i`'s key collation.
    pub fn coll(&self, i: usize) -> Option<&crate::storage::keys::KeyColl> {
        self.colls.get(i).and_then(Option::as_ref)
    }

    /// Key column `i`'s `pads` width.
    pub fn pad(&self, i: usize) -> Option<usize> {
        self.pads.get(i).copied().filter(|n| *n > 0).map(|n| n as usize)
    }
}

#[derive(Clone, Debug)]
pub struct ScanPlan {
    pub table: Arc<Table>,
    /// None: full scan of the primary data.
    pub index: Option<(Arc<Index>, IndexBounds)>,
    pub filter: Option<Expr>,
    /// The conjuncts of `filter` a partial index's predicate implies, and that index (its oid):
    /// set when planning chooses it for a scan that isn't an UPDATE's, DELETE's or row lock's
    /// target (`paths::apply`, `IndexInfo::implies`). The filter keeps them (a plan chosen again
    /// may read another index); the executor leaves them out while the scan reads that index
    /// (`scan::pred_reduced`), as create_indexscan_plan leaves them out of PostgreSQL's plan.
    /// (Shared: a plan's copies don't copy them.)
    pub pred_implied: Option<Arc<(u32, Vec<Expr>)>>,
    /// Append the row's storage key as an extra trailing column (for UPDATE/DELETE/locking).
    pub with_key: bool,
    pub reverse: bool,
    pub mark: Option<(RowMark, Wait)>,
    /// A locked scan's place in its level's list of locks (parse->rowMarks, in the order the
    /// locking clauses name the relations: the clause first naming it, then its place in
    /// that clause's list; a clause naming none, the range table's order).
    pub lock_order: u32,
    /// Stop after this many rows (pushed-down LIMIT without ORDER BY).
    pub limit: Option<usize>,
    /// Append the system columns (ctid, xmin, cmin, xmax, cmax) after the key.
    pub sys: bool,
    /// The FROM-clause alias, when it differs from the table name (EXPLAIN shows it).
    pub alias: Option<String>,
    /// `WHERE CURRENT OF`: the cursor's name; the scan reads just its current row.
    pub current_of: Option<Expr>,
    /// TABLESAMPLE: the scan returns a sample of the rows.
    pub sample: Option<Box<TableSample>>,
    /// Constraint exclusion: the table's validated CHECK constraints and NOT NULL columns
    /// over its row; a filter contradicting them makes the scan empty.
    pub excl: Option<Arc<Vec<Expr>>>,
    /// Partition pruning: the partition bounds of the scanned table, from its own up to the
    /// partitioned table the query names.
    pub part: Option<Arc<Vec<PartLevel>>>,
    /// A partition named directly under constraint_exclusion = on: its partition
    /// constraint (these bounds) excludes it too (relation_excluded_by_constraints).
    pub part_excl: Option<Arc<Vec<PartLevel>>>,
    /// The access path the planner chose by cost (`sql::paths`).
    pub access: Access,
    /// FROM-clause column aliases (`t AS x(a, b)`): (column name, alias), which EXPLAIN
    /// shows the columns by.
    pub col_aliases: Option<Arc<Vec<(String, String)>>>,
    /// The restriction clauses in the order Postgres's baserestrictinfo holds them (as
    /// written, equivalence-class equalities after the others): an index's conditions on
    /// one column come in that order. (`filter` is in evaluation order.)
    pub written: Vec<Expr>,
    /// Restriction clauses that read a pulled-up subquery's PlaceHolderVar (a computed
    /// output of a subquery on an outer join's nullable side): never index quals.
    pub phv_quals: Vec<Expr>,
    /// A projection right above this scan computes a pulled-up subquery's PlaceHolderVars
    /// (its columns first, then them): a join group takes the scan in as its relation,
    /// the PlaceHolderVars evaluated at it (`plan::phv_projection`).
    pub phv_proj: bool,
    /// The role privileges on the table are checked as (RTEPermissionInfo.checkAsUser: a
    /// view's owner for the tables the view reads); None: the current user.
    pub check_as: Option<u32>,
    /// The scan is under row security (policies, or security barrier views a statement writes
    /// through), which no clause that can leak may run ahead of (`optimize::promotable`,
    /// `optimize::order_restrictions`): the quals of each security level, the lowest first, as they
    /// stand in `filter`; the statement's own are above them all. A pass that rewrites one of them there
    /// alone leaves it unknown here: it is used in no index then, and the filter's order stays.
    pub secured: Option<Arc<Vec<Vec<Expr>>>>,
    /// The scan's place in the range table: a pulled-up subquery's relations after the
    /// query's own (by query level), then in the order bound; EXPLAIN's names of same-named
    /// relations of one level follow it (0: not known).
    pub rti: Rti,
    /// The orderings the planner found useful for the scan (the query's pathkeys, merge
    /// join columns), which its partial paths are built for too.
    pub useful: ScanUseful,
    /// A nested loop's parameterized inner scan: the outer expressions its parameters
    /// (`Outer(1, k)`) stand for, which its costs evaluate in the scan as Postgres does
    /// (`sql::paths` `Rel::unparam`). Not part of its Debug text.
    pub params: ScanParams,
    /// The columns its query level's join clauses read, in the order
    /// distribute_qual_to_rels met them (add_vars_to_targetlist): its reltarget after the
    /// target list's columns, kept though a clause goes later (an equivalence class with a
    /// constant replacing it, self-join elimination).
    pub reltarget: RelVars,
    /// A postgres_fdw scan's ORDER BY and LIMIT sent with it (`ext::postgres_fdw::pushdown`).
    pub fdw: Option<Arc<FdwPushdown>>,
    /// Its index in PostgreSQL's range table of the query level planning it (1-based; 0: not
    /// known): the FROM items, join and subquery entries in parse order, then the relations of
    /// subqueries pulled up (a foreign join's remote SQL names relations `r<index>`).
    pub rtindex: RtIndex,
    /// The (startup, total) cost of the access path the planner chose for it
    /// (`sql::paths` `apply`), EXPLAIN's for the scan node; None when no path was costed.
    /// Then the rows the path is expected to return (0: not costed).
    pub est: ScanEst,
    /// The columns' actual ends the planner read planning it (`ProbedEnds`).
    pub probed: ProbedEnds,
}

/// The columns' actual ends (get_actual_variable_range) the planner read when it planned a
/// scan: a planner re-deriving the scan's estimates (EXPLAIN's) takes them, as PostgreSQL
/// prints the estimates of its one planning (a probe again could find another end: an earlier
/// probe's LP_DEAD marks, a walk given up). Not part of its Debug text.
#[derive(Clone, Default)]
pub struct ProbedEnds(pub Option<Arc<std::collections::HashMap<EndKey, Option<crate::types::Value>>>>);

/// A column's actual end as a clause read it (`paths::Planner::endpoint`): the table, the
/// column, its least end or its greatest, and the clause (`costs::Est::endpoint`).
pub type EndKey = (u32, usize, bool, Box<str>);

impl std::fmt::Debug for ProbedEnds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `ScanPlan::est`. Not part of its Debug text.
#[derive(Clone, Copy, Default)]
pub struct ScanEst(pub Option<(f64, f64)>, pub f64);

impl std::fmt::Debug for ScanEst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `ScanPlan::rtindex`. Not part of its Debug text.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct RtIndex(pub u32);

impl std::fmt::Debug for RtIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// A Foreign Scan of a join or upper relation (GetForeignJoinPaths / GetForeignUpperPaths):
/// relations of one foreign server that its wrapper runs remotely as one query.
#[derive(Clone, Debug)]
pub struct ForeignRel {
    /// The base relations' scans (`Plan::Scan`s of foreign tables, their filters the
    /// relations' restriction clauses), in the order the relation's row has their columns.
    pub scans: Vec<Arc<Plan>>,
    /// Per scan, the relation row column each column of its row is.
    pub cols: Vec<Vec<Option<usize>>>,
    /// The columns of the relation's row (a join's) the node returns, in order; an upper
    /// relation returns its own target list.
    pub out: Vec<usize>,
    /// The wrapper's description of what it sends (opaque to the planner).
    pub private: FdwPrivate,
    /// The planner's estimates of the path (rows, startup and total cost, width).
    pub est: (f64, f64, f64, u32),
    /// A join's local plan for EvalPlanQual rechecks (fdw_outerpath, from
    /// GetExistingLocalJoinPath), in a level with row marks: it returns `out`, and a recheck
    /// runs it over the row marks' copies instead of the remote query. EXPLAIN shows it.
    pub outer: Option<Arc<Plan>>,
}

/// A column id of a Foreign Scan's `out` past the relation's own: base `k`'s whole row,
/// returned as its row mark's copy (ROW_MARK_COPY under a LockRows).
pub const FDW_MARK_COL: usize = 1 << 29;

/// `ForeignRel::private`. Not part of its Debug text.
#[derive(Clone)]
pub struct FdwPrivate(pub Arc<dyn crate::ext::fdw::ForeignRelOps>);

impl std::fmt::Debug for FdwPrivate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// What a foreign scan sends besides its conditions: the sort it stands for, and the LIMIT /
/// OFFSET over that (`has_limit`).
#[derive(Clone, Debug, Default)]
pub struct FdwPushdown {
    pub order: Vec<SortKey>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
    pub has_limit: bool,
    /// The scan reads the target of an UPDATE / DELETE: it locks the rows and returns their
    /// ctids (another relation's row marks copy whole rows, PostgreSQL's ROW_MARK_COPY).
    pub target: bool,
    /// The target's whole row goes up too (add_row_identity_columns: an UPDATE's, or a
    /// DELETE's under row triggers): the scan reads every column.
    pub wholerow: bool,
    /// The scan's row mark is a whole-row copy (ROW_MARK_COPY), its rows locked by the
    /// remote query's locking clause: no ctid, no LockRows.
    pub copy_mark: bool,
    /// The target is an inheritance member with row triggers: its whole row (its own columns
    /// the named table lacks too) is kept for the DML node (`modify::keep_member_row`), as
    /// PostgreSQL's member scan returns it, so no row is read again by its ctid.
    pub member: bool,
    /// The target is an inheritance member (or a partition) of an UPDATE / DELETE whose
    /// change the wrapper sends whole (postgresPlanDirectModify of an Append's child): the
    /// scan runs the remote statement and returns its RETURNING rows, not rows to change.
    pub direct: Option<Arc<DirectMember>>,
}

/// `FdwPushdown::direct`: what the member's remote UPDATE / DELETE sends.
#[derive(Clone, Debug)]
pub struct DirectMember {
    /// An UPDATE (else a DELETE).
    pub update: bool,
    /// The member's column, its new value over the member's row.
    pub sets: Vec<(usize, Expr)>,
    /// The member's columns RETURNING reads, in column order.
    pub returned: Vec<usize>,
    /// The statement has a RETURNING list (a row per row changed goes up).
    pub returning: bool,
}

/// `ScanPlan::params`.
#[derive(Clone, Default)]
pub struct ScanParams(pub Arc<Vec<Expr>>);

impl std::fmt::Debug for ScanParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `ScanPlan::reltarget`. Not part of its Debug text.
#[derive(Clone, Default)]
pub struct RelVars(pub Arc<Vec<usize>>);

impl std::fmt::Debug for RelVars {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `ScanPlan::useful`: the pathkeys (as `sql::paths` builds them) and merge columns. Not
/// part of its Debug text.
#[derive(Clone, Default)]
pub struct ScanUseful(pub Option<Arc<(Vec<crate::sql::paths::PathKey>, Vec<Expr>)>>);

impl std::fmt::Debug for ScanUseful {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// A scan's place in the range table (`ScanPlan::rti`). Not part of its Debug text, by
/// which plans are compared (the same query bound twice is the same plan).
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rti(pub usize);

impl std::fmt::Debug for Rti {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `JoinMeta::bound`: numbered afresh by each planning, read by that planning only. Not part
/// of its Debug text (as `Rti`).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct BoundId(pub u64);

impl std::fmt::Debug for BoundId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// A system catalog's scan as the planner chose it: `scan` reads a stand-in table of the
/// catalog's columns and Postgres's indexes on it (`sql::paths::sys_table`), its access path
/// planned as a table's; its rows come in that index's order when `ordered` (a sort above
/// relies on it).
#[derive(Clone, Debug)]
pub struct SysPath {
    pub scan: ScanPlan,
    pub ordered: bool,
}

/// A join method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinMethod {
    NestLoop,
    Hash,
    Merge,
}

/// The planner's decisions about a join (`sql::joins`).
#[derive(Clone, Debug, Default)]
pub struct JoinMeta {
    /// Columns of the join's row that equality clauses turned into constants read:
    /// Postgres still carries them up to the join (their attr_needed stays).
    pub kept: Vec<usize>,
    /// The method chosen by cost (None: not planned: hash when there are hash keys).
    pub method: Option<JoinMethod>,
    /// A nested loop's inner side is materialized.
    pub material: bool,
    /// The inner side has at most one match per outer row (Inner Unique).
    pub inner_unique: bool,
    /// The join relation's estimated rows (as the planner sized it).
    pub rows: Option<f64>,
    /// The semi-join factors costing used: (outer match fraction, matches per row).
    pub semi: Option<(f64, f64)>,
    /// A nested loop's inner side is an index scan using every join clause.
    pub indexed: bool,
    /// A merge join's mergejoinscansel: (outer start, outer end, inner start, inner end).
    pub scansel: Option<(f64, f64, f64, f64)>,
    /// A semi / anti join run the other way round (Hash Right Semi Join, Hash / Merge
    /// Right Anti Join): the right input is the outer one.
    pub swapped: bool,
    /// A partitionwise child join planned in the order a Merge Append above it merges by:
    /// its rows come out in that order.
    pub presorted: bool,
    /// The outer / inner input is a semi join's right side unique-ified
    /// (create_unique_path).
    pub unique_outer: bool,
    pub unique_inner: bool,
    /// A hash join's bucket count as ExecChooseHashTableSize picks it from the inner
    /// side's estimated rows and width (the executor's table follows it).
    pub hash_buckets: Option<u32>,
    /// And the inner side's estimated rows and width it sized the table from (the
    /// executor's ExecChooseHashTableSize: its batches and memory, `exec::hashjoin`).
    pub hash_inner: Option<(f64, u32)>,
    /// A hash join costed with a hash clause's bucket statistics as an earlier hash path
    /// over the clause left them (RestrictInfo's cache, `joinpath::Search::buckets`): the
    /// bucket size fraction and MCV frequency it used, which EXPLAIN costs it with.
    pub hash_bucket: Option<(f64, f64)>,
    /// A hash join's inner columns (places in its right input's row) that the Hash's target
    /// list has: its relation's reltarget, which beside what the join and the nodes above
    /// read carries an equivalence class's member up to the join of all the class's
    /// relations (add_vars_to_targetlist over ec_relids), though no clause there reads
    /// it. The table's tuples have them (their lengths, the table's memory and batches).
    pub hash_carried: Vec<usize>,
    /// A hash join reads its outer side's first row before it builds the hash table
    /// (ExecHashJoin: the outer path's startup cost is below the Hash's total, its inner
    /// path's): over an empty outer side the inner side never runs.
    pub outer_first: bool,
    /// A nested loop's parameterized inner side runs under a Memoize.
    pub memoize: Option<Memo>,
    /// The columns (of the join's row) that ON conditions pushed down into the nullable
    /// side read: the join's own clause still involves them (make_outerjoininfo).
    pub pushed: Vec<usize>,
    /// A merge join's key directions (descending, nulls first), per hash key, with the `<` they are sorted by when it isn't
    /// the keys' own: its inputs' order (empty: ascending).
    pub merge_dirs: Vec<(bool, bool, Option<Arc<FuncDef>>)>,
    /// `FROM f(...)` of a PL function (the join of an empty row and its call): EXPLAIN
    /// shows it as the one Function Scan Postgres runs.
    pub from_call: Option<Arc<FromCall>>,
    /// Per hash key: the clause was written `right = left` (its original orientation).
    pub hash_swapped: Vec<bool>,
    /// The equalities as written that deconstruct_jointree distributes here, over the
    /// join's row: an inner join's ON clause's, and the top join of a FROM list the WHERE's
    /// (in their order). process_equivalence met them so: the join search's equivalence
    /// classes list their members in that order (`Search::ec_members`).
    pub ec_written: Vec<crate::sql::expr::Expr>,
    /// An outer join's ON clause's equalities as written, over the join's row: its
    /// `ec_written` once reduce_outer_joins makes it an inner join (deconstruct_jointree
    /// then distributes them as an inner join's, before the WHERE's).
    pub on_written: Vec<crate::sql::expr::Expr>,
    /// The join's clauses that are the WHERE of a LATERAL subquery pulled up into its right
    /// side (`paths::joinpath::lift`), over the join's row. reduce_outer_joins meets them in
    /// the subquery's own FROM list: they say nothing of an outer join beside it.
    pub lateral_quals: Vec<crate::sql::expr::Expr>,
    /// A semi join's right side's columns its join relation's reltarget still has (an
    /// equivalence class's member needed at a join above, generate_base_implied_equalities'
    /// add_vars_to_targetlist over ec_relids): their widths, part of the join's width though
    /// the engine's semi join returns its left row only.
    pub semi_carried: u32,
    /// Per hash key of an inner join the planner built: the join clause it came from (an
    /// equivalence class's, of the join relation) has the right side's operand first, the
    /// sides having been put the other way round.
    pub key_flipped: Vec<bool>,
    /// An outer join reduce_outer_joins made another kind: the kind it was written as
    /// (subquery pull-up, which comes first in Postgres, decides PlaceHolderVars by it).
    pub written_kind: Option<JoinKind>,
    /// A projection above this join computes PlaceHolderVars at it (a pulled-up empty
    /// relation's outputs, remove_useless_result_rtes): not a subquery's select list to
    /// pull up again.
    pub phv_eval: bool,
    /// A projection above this join (or above its filter) computes PlaceHolderVars of a
    /// subquery pulled up into the join group above (`paths::joinpath::lift`): the group
    /// takes its relations in and evaluates each PlaceHolderVar at the lowest join of
    /// the relations it reads (ph_eval_at), as the projection would.
    pub phv_join: bool,
    /// The planner (`paths::Planner::id`) that planned this join as a lifted group's
    /// tree (`paths::joinpath::lift`): not lifted again when its walk comes to it (0: none).
    pub lifted_by: u64,
    /// The projection right above this join computes, past the join's columns, this many
    /// JOIN USING merged columns of joins in it that an outer join above nulls (the binder's
    /// `materialize_using`): flatten_join_alias_vars' expansions, PlaceHolderVars when not
    /// a standard alias expression once subqueries are pulled up (add_nullingrels_if_needed).
    pub alias_cols: usize,
    /// The order the join relation's target list has the join's columns in (indices into
    /// its row, the left input's then the right's; empty: that order): each relation's
    /// columns together, the relations as the first pair make_join_rel built the join
    /// relation from has them (build_joinrel_tlist), whichever input is outer.
    pub tlist: Vec<usize>,
    /// An inner join written as JOIN syntax (a JoinExpr, not a FROM list's comma):
    /// deconstruct_recurse folds its sides into one join problem only within
    /// join_collapse_limit.
    pub explicit: bool,
    /// The top join of a FROM subquery's join tree pulled up into the query's (`lift`): its
    /// relations are one FROM list of their own (the subquery's FromExpr), which
    /// deconstruct_recurse folds into the list above only within from_collapse_limit.
    pub from_top: bool,
    /// A FROM subquery's planned join tree: the `ExecCtx::bound_trees` entry with the tree
    /// its level had before planning (0: none).
    pub bound: BoundId,
    /// The clauses the binder pushed into that planned tree since (`optimize::add_filter`),
    /// over this join's row: the tree as bound gets them too (`lift::bound_form`).
    pub bound_pushed: Vec<Expr>,
    /// A nested loop whose outer side computes PlaceHolderVar parameters for it (the
    /// projection over that side, create_nestloop_plan's change_plan_targetlist): the
    /// outer path's width, which the plan node keeps.
    pub phv_outer_width: Option<u32>,
    /// The FROM join of a LATERAL subquery Postgres pulls up (pull_up_simple_subquery,
    /// is_simple_subquery), the subquery left unplanned by the binder: the join group
    /// above takes its relations in (`paths::joinpath::lift`).
    pub lateral_sub: bool,
    /// A LATERAL join whose right side is such a subquery (`lateral_sub`), or was before
    /// the planner simplified it: its outer join's ON clauses are still its own (not
    /// pushed into the subquery). Pulled up, or planned apart as the binder would have
    /// planned it (`Planner::settle_laterals`).
    pub lateral_held: bool,
    /// A LATERAL join whose right side is such a subquery pulled up (`lift`): its
    /// relations are the group's, the `Outer(1, k)` values read inside it this join's
    /// parameters (the left side's Vars, lateral references and PlaceHolderVars'
    /// ph_lateral).
    pub lateral_flat: bool,
    /// The query level's scan/join relation, when a foreign data wrapper can run it
    /// remotely but its Foreign Scan wasn't the cheapest path: that path's plan, over the
    /// join's row (an aggregation above may still run remotely over it).
    pub fdw_alt: FdwAlt,
    /// A join group's top join, when the group's cheapest partial path (rows spread over
    /// parallel workers) joins in another order than this tree: that path's tree, over this
    /// join's row (`paths::joinpath::partial`). EXPLAIN builds the parallel plans along it
    /// too and keeps the cheaper; the executor runs this tree.
    pub par_alt: FdwAlt,
    /// That partial path's total cost as the search estimated it.
    pub par_alt_cost: AltCost,
    /// A grouping's join group's top join, when the relation's cheapest path sorted on some
    /// of the group keys (pathkeys_useful_for_grouping) is another than this tree: that
    /// path's tree, over this join's row. EXPLAIN's grouping reads it besides this one
    /// (add_paths_to_grouping_rel); the executor runs this tree.
    pub ord_alt: FdwAlt,
    /// Under a LIMIT (consider_startup): the cheapest-to-start such path, when another tree.
    pub ord_alt_start: FdwAlt,
    /// The ORDER BY whose Sort above this join was left out, its rows coming in that order, over
    /// the join's row. Whoever plans the join again starts from the Sort (`paths::sorts_again`).
    pub sort_left_out: Vec<SortKey>,
}

/// `JoinMeta::fdw_alt`. Not part of its Debug text.
#[derive(Clone, Default)]
pub struct FdwAlt(pub Option<Arc<Plan>>);

impl std::fmt::Debug for FdwAlt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// `JoinMeta::par_alt_cost`. Not part of its Debug text.
#[derive(Clone, Copy, Default)]
pub struct AltCost(pub f64);

impl std::fmt::Debug for AltCost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("_")
    }
}

/// The FROM join of a LATERAL subquery left for the query above to pull up
/// (`JoinMeta::lateral_sub`): the subquery's plan is its select list (and WHERE) over it.
pub fn deferred_lateral(p: &Plan) -> bool {
    let mut x = p;
    loop {
        match x {
            Plan::Project { input, .. } | Plan::Filter { input, .. } => x = input,
            Plan::Join { meta, .. } => return meta.lateral_sub,
            _ => return false,
        }
    }
}

/// Mark a LATERAL subquery's FROM join as `deferred_lateral` (a select list of all the
/// join's columns, which the binder leaves out, made a projection of its own first).
pub fn mark_deferred_lateral(p: &mut Plan) {
    if matches!(p, Plan::Join { .. } | Plan::Filter { .. }) {
        let exprs = crate::sql::paths::analyzejoins::col_types(p)
            .into_iter()
            .enumerate()
            .map(|(i, t)| crate::sql::expr::Expr::Col(i, t))
            .collect();
        let input = std::mem::replace(p, Plan::One);
        *p = Plan::Project { input: Arc::new(input), exprs };
    }
    fn mark(p: &mut Plan) {
        match p {
            Plan::Project { input, .. } | Plan::Filter { input, .. } => mark(Arc::make_mut(input)),
            Plan::Join { meta, .. } => meta.lateral_sub = true,
            _ => {}
        }
    }
    mark(p);
}

/// `p` with the mark of `deferred_lateral` taken off (planned apart, or pulled up).
pub fn undefer_lateral(p: &mut Plan) {
    match p {
        Plan::Project { input, .. } | Plan::Filter { input, .. } => undefer_lateral(Arc::make_mut(input)),
        Plan::Join { meta, .. } => meta.lateral_sub = false,
        _ => {}
    }
}

/// `p` with its join (if it is one) marked as computing PlaceHolderVars in the projection
/// above it (`JoinMeta::phv_eval`).
pub fn mark_phv_eval(p: &Plan) -> Plan {
    let mut p = p.clone();
    if let Plan::Join { meta, .. } = &mut p {
        meta.phv_eval = true;
    }
    p
}

/// `p` (a join, or a filter over one) with its join marked as computing the
/// PlaceHolderVars of the projection above (`JoinMeta::phv_join`).
pub fn mark_phv_join(p: Plan) -> Plan {
    match p {
        Plan::Join { kind, left, right, cond, hash, params, nleft, nright, mut meta } => {
            meta.phv_join = true;
            meta.phv_eval = true;
            Plan::Join { kind, left, right, cond, hash, params, nleft, nright, meta }
        }
        Plan::Filter { input, pred } => Plan::Filter {
            input: Arc::new(mark_phv_join(Arc::unwrap_or_clone(input))),
            pred,
        },
        p => p,
    }
}

/// A projection computing PlaceHolderVars at the join below it (`JoinMeta::phv_join`):
/// its input, the PlaceHolderVars' expressions (over the input's row) and the input's
/// width (its columns pass through first).
pub fn phv_projection(p: &Plan) -> Option<(&Arc<Plan>, &[Expr], usize)> {
    let Plan::Project { input, exprs } = p else { return None };
    let j = match &**input {
        Plan::Filter { input: j, .. } => &**j,
        j => j,
    };
    match j {
        Plan::Join { meta, .. } if meta.phv_join => {}
        Plan::Scan(sp) if sp.phv_proj && !matches!(&**input, Plan::Filter { .. }) => {}
        _ => return None,
    }
    let n = crate::sql::binder::plan_width(input);
    (exprs.len() > n && exprs[..n].iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(j, _) if *j == i)))
        .then(|| (input, &exprs[n..], n))
}

/// One of a FROM subquery's final paths (`Plan::Barrier`'s `path`): the cheapest of those
/// sorted on `keys` (over the subquery's output columns), or with `fast` the one cheapest
/// to start.
#[derive(Clone, Debug)]
pub struct SubPath {
    pub keys: Vec<SortKey>,
    pub fast: bool,
}

/// A function called in FROM whose body runs (not inlined), as EXPLAIN shows it.
#[derive(Clone, Debug)]
pub struct FromCall {
    pub def: Arc<FuncDef>,
    /// The call as the planner leaves it, when not the call itself: the constant it
    /// evaluates to, or a SQL function's expression put in its place.
    pub call: Option<Expr>,
    pub schema: String,
    pub alias: String,
    pub cols: Vec<String>,
    /// Its estimated rows (prorows; 1 when not SETOF) and cost (procost).
    pub rows: f64,
    pub cost: f64,
    pub width: u32,
}

/// A Memoize over a nested loop's inner side: its cache keys (over the outer row), whether
/// it compares them bit by bit (Cache Mode: binary), and whether each key has at most one
/// row (a unique inner side).
#[derive(Clone, Debug)]
pub struct Memo {
    pub keys: Vec<Expr>,
    pub binary: bool,
    pub singlerow: bool,
    /// cost_memoize_rescan's (startup, total).
    pub rescan: (f64, f64),
    /// The cached tuples' columns (places in the inner side's row): the inner plan's target
    /// list, its relation's reltarget (None: the whole row).
    pub tlist: Option<Vec<usize>>,
}

/// How a table scan reads its rows, as the planner chose it by cost.
#[derive(Clone, Debug, Default)]
pub enum Access {
    /// Not costed: the binder's own choice (`ScanPlan::index`, else a sequential scan).
    #[default]
    Unplanned,
    Seq,
    /// An index scan over `ScanPlan::index` (backward when `ScanPlan::reverse`); an
    /// index-only scan when `only`.
    Index {
        only: bool,
        quals: Vec<IndexQual>,
        /// A sort above relies on the scan's order.
        ordered: bool,
        /// A nested loop's parameterized inner side: the scans it is repeated for.
        loops: f64,
    },
    /// Bitmap index scans combined, then the heap read in physical order; the scans it
    /// is repeated for (a nested loop's parameterized inner side: 1 otherwise).
    Bitmap(Arc<BitmapQual>, f64),
    /// A TID scan: the rows at the TIDs `quals` give (alternatives, implicitly ORed:
    /// `ctid = x`, `ctid = ANY (array)`); `removed` are the restriction clauses they stand
    /// for exactly, not checked again. (Run as a scan in TID order checking the filter.)
    Tid { quals: Vec<Expr>, removed: Vec<Expr> },
    /// A TID range scan: the rows whose TIDs satisfy `quals` (ANDed `ctid < x` and the like).
    TidRange(Vec<Expr>),
}

/// An index condition: an index column compared with a value fixed for the scan.
#[derive(Clone, Debug)]
pub struct IndexQual {
    /// The index column (from 0).
    pub col: usize,
    /// The condition as the index applies it: the key on the left.
    pub expr: Expr,
    /// The scan's filter conjunct it came from.
    pub orig: Expr,
    /// Derived (a LIKE prefix range): the original conjunct is still checked.
    pub lossy: bool,
}

/// The bitmap a Bitmap Heap Scan reads.
#[derive(Clone, Debug)]
pub enum BitmapQual {
    Index {
        index: Arc<Index>,
        quals: Vec<IndexQual>,
        /// The index predicate's conditions the quals don't imply (a partial index).
        pred: Vec<Expr>,
        /// The key range the executor reads (the quals are checked on each row).
        bounds: Box<IndexBounds>,
    },
    And(Vec<BitmapQual>),
    Or(Vec<BitmapQual>),
}

/// One level of a partition tree as seen from a table in it: the partitioned table, its key
/// over the table's row, and the bound of the partition the table is in.
#[derive(Clone, Debug)]
pub struct PartLevel {
    pub parent: Arc<Table>,
    pub strategy: crate::catalog::PartStrategy,
    pub key: Vec<Expr>,
    pub types: Vec<crate::types::DataType>,
    pub bound: crate::catalog::PartBound,
    /// The other partitions' bounds (what a default partition doesn't hold).
    pub siblings: Vec<crate::catalog::PartBound>,
    /// The key's collations (`catalog::partition::key_collations`).
    pub colls: Vec<Option<Arc<crate::types::collation::Collation>>>,
    /// `Catalog::partition_class_operators` of each key column.
    pub ops: Vec<Option<Vec<(String, i16)>>>,
    /// `catalog::partition::unhashable`.
    pub unhashable: Vec<(usize, String)>,
    /// Its partitions are in the order builds before gave the key, not in the key type's
    /// (`Catalog::partition_old_order`): no comparison prunes them, they aren't in the key's
    /// order one after the other, and equal keys may be in two of them. So is a key whose order only a user's function
    /// tells, where none may run (`binder::only_looking`).
    pub old_order: bool,
    /// When a hash key column's operator class has a made support function: the key as
    /// clauses name it (before hashing), for pruning.
    pub raw: Option<Arc<RawPartKey>>,
}

/// A hash partition key before its made support functions hash it: the key columns, their
/// types, and for each hashed one its support function call over the value (`Col(0)`).
#[derive(Clone, Debug)]
pub struct RawPartKey {
    pub key: Vec<Expr>,
    pub types: Vec<crate::types::DataType>,
    pub hash: Vec<Option<Expr>>,
    /// The name of each key column's operator class's equality operator (strategy 1) when
    /// it is a made operator: clauses with it prune.
    pub eq_ops: Vec<Option<String>>,
}

/// Routing rows inserted into a partitioned table to its leaf partitions.
#[derive(Clone, Debug)]
pub struct PartRouter {
    pub table: Arc<Table>,
    pub strategy: crate::catalog::PartStrategy,
    /// The key over the routed (root-layout) row, and its display names.
    pub key: Vec<Expr>,
    pub key_names: Vec<String>,
    pub types: Vec<crate::types::DataType>,
    pub parts: Vec<(crate::catalog::PartBound, PartTarget)>,
    /// The key's collations (`catalog::partition::key_collations`).
    pub colls: Vec<Option<Arc<crate::types::collation::Collation>>>,
    /// `catalog::partition::unhashable`.
    pub unhashable: Vec<(usize, String)>,
}

#[derive(Clone, Debug)]
pub enum PartTarget {
    Leaf(usize),
    Sub(Box<PartRouter>),
}

/// A partitioned insert target: the routing tree and the leaf partitions.
#[derive(Clone)]
pub struct PartRouting {
    pub router: PartRouter,
    /// The leaf partitions as they were when the statement was bound. The statement locks one when it
    /// routes the first row to it (ExecInitPartitionInfo): what it then is, `exec::dml::leaf` has.
    planned: Vec<PartLeaf>,
    /// The root's own partition constraint, when it is a partition too.
    pub check: Option<Arc<Vec<PartLevel>>>,
    /// The version of the catalog it was bound over.
    pub over: u64,
    /// What the statement adds to a leaf's rules.
    pub extra: LeafExtra,
    /// Names it among a statement's routings.
    pub id: u64,
}

/// (Without its name and its catalog's version, which each binding gives anew: plans are compared by this text.)
impl std::fmt::Debug for PartRouting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let PartRouting { router, planned, check, extra, over: _, id: _ } = self;
        f.debug_struct("PartRouting").field("router", router).field("planned", planned).field("check", check).field("extra", extra).finish()
    }
}

/// What a statement adds to a leaf's own rules.
#[derive(Clone, Debug, Default)]
pub struct LeafExtra {
    /// The views' check options, over the root's columns, that a foreign leaf checks itself.
    pub view_checks: Vec<(String, Expr)>,
    /// COPY: only generated columns' domains are checked at the insertion.
    pub generated_domains: bool,
}

impl PartRouting {
    pub fn new(router: PartRouter, planned: Vec<PartLeaf>, check: Option<Arc<Vec<PartLevel>>>, over: u64) -> PartRouting {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        PartRouting { router, planned, check, over, extra: Default::default(), id }
    }

    /// The leaves as they were bound: for what doesn't write to them.
    pub fn planned(&self) -> &[PartLeaf] {
        &self.planned
    }

    /// `extra` in force, in the leaves bound already too.
    pub fn with_extra(mut self, extra: LeafExtra) -> PartRouting {
        self.extra = extra;
        let root = self.router.table.clone();
        self.planned.iter_mut().for_each(|l| self.extra.put(l, &root));
        self
    }
}

impl LeafExtra {
    pub fn put(&self, leaf: &mut PartLeaf, root: &Table) {
        if self.generated_domains {
            leaf.rules.keep_generated_domains();
        }
        if !self.view_checks.is_empty() && leaf.rules.table.foreign.is_some() {
            let t = leaf.rules.table.clone();
            leaf.rules.view_checks = self.view_checks.iter().map(|(n, e)| (n.clone(), crate::sql::binder::inherit::to_child(e.clone(), root, &t))).collect();
        }
    }
}

#[derive(Clone, Debug)]
pub struct PartLeaf {
    pub rules: TableRules,
    /// The leaf's whole partition constraint (ON CONFLICT DO UPDATE keeps rows in place).
    pub check: Option<Arc<Vec<PartLevel>>>,
    /// The leaf's column for each root column.
    pub map: Vec<Option<usize>>,
}

/// `TABLESAMPLE method (percent) [REPEATABLE (seed)]`.
#[derive(Clone, Debug)]
pub struct TableSample {
    /// `bernoulli` (each row) or `system` (groups of rows).
    pub method: &'static str,
    /// The sample percentage (real).
    pub percent: Expr,
    /// The seed (double precision); none: a new random sample each scan.
    pub repeatable: Option<Expr>,
}

#[derive(Clone, Debug)]
pub struct AggCall {
    pub def: Arc<AggDef>,
    pub args: Vec<Expr>,
    pub distinct: bool,
    pub filter: Option<Expr>,
    pub order_by: Vec<SortKey>,
    /// Ordered-set aggregates (percentile_cont(0.5) WITHIN GROUP (ORDER BY x)): direct args.
    pub direct: Vec<Expr>,
    pub ty: DataType,
    /// Argument types (after coercion).
    pub arg_types: Vec<DataType>,
    /// `<` for min/max over types whose order isn't the storage order (enums).
    pub cmp: Option<Arc<FuncDef>>,
    /// Written as JSON_ARRAYAGG / JSON_OBJECTAGG (a view shows it so).
    pub json_ctor: bool,
    /// A user-defined aggregate (CREATE AGGREGATE).
    pub user: Option<Arc<UserAgg>>,
}

/// A user-defined aggregate as a call runs it: its transition and final functions.
#[derive(Debug)]
pub struct UserAgg {
    /// The next state, over `[state, args…]`.
    pub trans: Expr,
    /// The transition function is strict: rows with a NULL argument are skipped, and without
    /// an initial value the first row's value is the state.
    pub trans_strict: bool,
    /// The result, over `[state]`; none: the state is the result.
    pub final_: Option<Expr>,
    pub final_strict: bool,
    /// The initial state (INITCOND); none: NULL.
    pub init: Option<Expr>,
    /// The moving-aggregate implementation (MSFUNC / MINVFUNC / MFINALFUNC / MINITCOND), for
    /// window frames whose head moves.
    pub moving: Option<Box<UserAgg>>,
    /// In a moving implementation: the inverse transition, over `[state, args…]`, and
    /// whether it is strict.
    pub inverse: Option<(Expr, bool)>,
    /// The combine function (COMBINEFUNC), over `[state, state]`, and whether it is strict:
    /// what a Finalize Aggregate runs over the partial aggregations' states.
    pub combine: Option<(Expr, bool)>,
    /// The transition and final functions are a built-in aggregate's internal ones over an
    /// `internal` state (intagg's `int_agg_state AS 'array_agg_transfn'`): the call runs as
    /// that aggregate (its `AggDef::make`), and `trans` / `final_` are never evaluated.
    pub internal: bool,
    /// The transition function's oid (two calls with the same one, initial value and inputs
    /// share a state) and get_func_cost of the transition and final functions times
    /// cpu_operator_cost: their procost, not an inlined body's (get_agg_clause_costs).
    pub trans_fn: u32,
    pub trans_cost: f64,
    pub final_cost: f64,
}

impl UserAgg {
    /// One that runs as the built-in aggregate its functions are.
    pub fn as_builtin() -> UserAgg {
        UserAgg {
            trans: Expr::Const(crate::types::Value::Null, DataType::Text),
            trans_strict: false,
            final_: None,
            final_strict: false,
            init: None,
            moving: None,
            inverse: None,
            combine: None,
            internal: true,
            trans_fn: 0,
            trans_cost: 0.0,
            final_cost: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameUnit {
    Rows,
    Range,
    Groups,
}

#[derive(Clone, Debug)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(Expr),
    CurrentRow,
    Following(Expr),
    UnboundedFollowing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameExclude {
    NoOthers,
    CurrentRow,
    Group,
    Ties,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub unit: FrameUnit,
    pub start: FrameBound,
    pub end: FrameBound,
    pub exclude: FrameExclude,
    /// Written with BETWEEN (FRAMEOPTION_BETWEEN): shown so.
    pub between: bool,
}

impl Default for Frame {
    fn default() -> Self {
        Frame {
            unit: FrameUnit::Range,
            start: FrameBound::UnboundedPreceding,
            end: FrameBound::CurrentRow,
            exclude: FrameExclude::NoOthers,
            between: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinKind {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
}

// One per window call in a plan; boxing the aggregate buys nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum WinFunc {
    Builtin(WinKind),
    Agg(AggCall),
}

#[derive(Clone, Debug)]
pub struct WindowCall {
    pub func: WinFunc,
    pub args: Vec<Expr>,
    /// Sorted as the ORDER BY item of the same expression is, else ascending
    /// (transformGroupClause).
    pub partition_by: Vec<SortKey>,
    pub order_by: Vec<SortKey>,
    pub frame: Frame,
    pub ty: DataType,
    /// lag/lead/first_value ... IGNORE NULLS
    pub ignore_nulls: bool,
    /// The FROM subquery whose window this is: its alias and column names (EXPLAIN's
    /// Subquery Scan over it).
    pub subquery: Option<Arc<(String, Vec<String>)>>,
    /// With `subquery`: the projection right over these windows was that subquery's top node
    /// when it was bound (its select list, no ORDER BY, LIMIT or DISTINCT of its own above).
    pub sub_top: bool,
    /// The named window it is computed over (`OVER w`): EXPLAIN shows the window by it.
    pub name: Option<String>,
    /// On a query level's first call: the target list PostgreSQL's planner gives the windows'
    /// input (make_window_input_target), as expressions over the input's row: the level's
    /// target entries that are window keys, whole and in the target list's order (resjunk
    /// ones: a window's ORDER BY keys before its PARTITION BY ones), then the input columns
    /// the other entries read. The tuple the Sort below a WindowAgg holds, in this order
    /// (`exec::window::sort_tuple`).
    pub input_target: Option<Arc<[Expr]>>,
    /// The sort group references (tleSortGroupRef) of its partition keys, then of its ORDER
    /// BY keys: numbered over the level, its ORDER BY first, then GROUP BY, DISTINCT and the
    /// windows (`window_sequence`). Empty when nothing set them.
    pub sort_refs: Arc<[u32]>,
}

/// select_active_windows: the order the WindowAggs of `wins` (a call of each window) are
/// computed in, bottom first: by their sort clauses (common_prefix_cmp: higher references
/// first, one that is a prefix of another after it), so windows needing the same order are
/// adjacent and the longer order is sorted for first.
pub fn window_sequence(wins: &[&WindowCall]) -> Vec<usize> {
    let set = wins.iter().all(|c| c.sort_refs.len() == c.partition_by.len() + c.order_by.len());
    let refs: Vec<Vec<u32>> = if set { wins.iter().map(|c| c.sort_refs.to_vec()).collect() } else { sort_refs(wins, Vec::new()) };
    let orders: Vec<Vec<(u32, bool, bool)>> = wins
        .iter()
        .zip(&refs)
        .map(|(c, r)| {
            let mut u: Vec<(u32, bool, bool)> = Vec::new();
            for (k, &r) in c.partition_by.iter().chain(&c.order_by).zip(r) {
                // (uniqueOrder: list_concat_unique.)
                let x = (r, k.desc, k.nulls_first);
                if !u.contains(&x) {
                    u.push(x);
                }
            }
            u
        })
        .collect();
    let mut sequence: Vec<usize> = (0..wins.len()).collect();
    sequence.sort_by(|&a, &b| {
        for (x, y) in orders[a].iter().zip(&orders[b]) {
            let o = y.0.cmp(&x.0).then(y.1.cmp(&x.1)).then(y.2.cmp(&x.2));
            if o.is_ne() {
                return o;
            }
        }
        // (Equal keys: the WINDOW clause's windows come before those of OVER clauses.)
        orders[b].len().cmp(&orders[a].len()).then(wins[b].name.is_some().cmp(&wins[a].name.is_some()))
    });
    sequence
}

/// The `sort_refs` of `wins`, windows in the order of the WINDOW clause: the references of
/// the expressions in `before` come first, then each window's ORDER BY and PARTITION BY keys
/// (transformWindowDefinitions).
pub fn sort_refs(wins: &[&WindowCall], before: Vec<Expr>) -> Vec<Vec<u32>> {
    // (A COLLATE as written makes another target list entry; one the binder added, at a
    // location below 0, doesn't.)
    fn bare(mut e: &Expr) -> &Expr {
        while let Expr::Collate(x, _, i32::MIN..0) | Expr::Relabel(x, _) = e {
            e = x;
        }
        e
    }
    let mut refs = before;
    let mut ref_of = |e: &Expr| match refs.iter().position(|r| bare(r).same_as(bare(e))) {
        Some(i) => i as u32,
        None => {
            refs.push(e.clone());
            refs.len() as u32 - 1
        }
    };
    wins.iter()
        .map(|c| {
            let order: Vec<u32> = c.order_by.iter().map(|k| ref_of(&k.expr)).collect();
            c.partition_by.iter().map(|k| ref_of(&k.expr)).collect::<Vec<_>>().into_iter().chain(order).collect()
        })
        .collect()
}

impl WindowCall {
    /// Its partition keys' and ORDER BY keys' expressions.
    pub fn key_exprs(&self) -> impl Iterator<Item = &Expr> {
        self.partition_by.iter().chain(&self.order_by).map(|k| &k.expr)
    }

    /// Whether `other` is over the same partitions in the same order.
    pub fn sorts_as(&self, other: &WindowCall) -> bool {
        let same = |a: &[SortKey], b: &[SortKey]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.expr.same_as(&b.expr) && a.desc == b.desc && a.nulls_first == b.nulls_first)
        };
        same(&self.partition_by, &other.partition_by) && same(&self.order_by, &other.order_by)
    }

    /// What its input is sorted on: the partition keys, then the ORDER BY's, one of an
    /// expression sorted on already being redundant (make_pathkeys_for_window).
    pub fn sort_keys(&self) -> Vec<SortKey> {
        let mut out: Vec<SortKey> = Vec::new();
        for k in self.partition_by.iter().chain(&self.order_by) {
            if !out.iter().any(|x| x.expr.same_as(&k.expr)) {
                out.push(k.clone());
            }
        }
        out
    }
}

#[derive(Clone, Debug)]
pub struct SrfCall {
    pub func: Arc<FuncDef>,
    pub args: Vec<Expr>,
    pub ty: DataType,
    /// Number of output columns (1 unless the function returns several).
    pub ncols: usize,
    /// A CREATE FUNCTION function's body: it runs with the arguments as the outer row.
    pub body: Option<Arc<Plan>>,
    /// The domains of the columns a column definition list declares (`AS r(a d)`), by
    /// column: each row's values are checked against them as the function returns it, read
    /// or not (the record's tuple descriptor has the domain types).
    pub domains: Vec<Option<u32>>,
}

#[derive(Clone, Debug)]
pub enum ConflictAction {
    Nothing,
    /// SET columns from expressions over (existing row ++ excluded row), with optional WHERE.
    Update {
        sets: Vec<(usize, Expr)>,
        filter: Option<Expr>,
        rls_existing: Vec<RlsCheck>,
        rls_new: Vec<RlsCheck>,
    },
}

#[derive(Clone, Debug)]
pub struct OnConflict {
    /// Indexes that arbitrate conflicts (empty = any unique index).
    pub arbiters: Vec<u32>,
    pub action: ConflictAction,
}

/// A row-level security WITH CHECK option.
#[derive(Clone, Debug)]
pub struct RlsCheck {
    /// The restrictive policy it comes from (permissive ones are combined).
    pub policy: Option<String>,
    pub table: String,
    pub expr: Expr,
    /// ON CONFLICT DO UPDATE's check of the existing row ("(USING expression)").
    pub conflict: bool,
}

/// Bound per-table write rules: defaults, generated columns, checks, NOT NULLs.
#[derive(Clone, Debug)]
pub struct TableRules {
    pub table: Arc<Table>,
    /// Default per column (None = NULL).
    pub defaults: Vec<Option<Expr>>,
    /// The columns whose default can't be bound, and why: only a statement that uses it fails (`needs`).
    pub late: Vec<(usize, crate::error::Error)>,
    /// The columns whose domain's CHECK can't be bound: fails the first value of one, and a statement whose plan coerces to it.
    pub late_domains: Vec<(usize, crate::error::Error)>,
    /// The columns of domains that no UPDATE of the statement sets (`assigned`): a value they keep isn't checked again.
    pub untouched: Vec<usize>,
    /// Generated (stored) column expressions over the row.
    pub generated: Vec<Option<Expr>>,
    /// CHECK constraints: (name, expr over the row).
    pub checks: Vec<(String, Expr)>,
    /// What an execution does itself for each of them before it checks its first row (`binder::dml::checks_now`).
    pub checks_anew: Vec<Anew>,
    /// The constant calls left in them (`Anew::Calls`), and what each runs in, for CONTEXT.
    pub left_calls: Vec<LeftCall>,
    /// The catalog they were bound over (`Catalog::plan_epoch`).
    pub checks_epoch: u64,
    /// Indexes with bound key expressions / predicates.
    pub indexes: Vec<BoundIndex>,
    /// The unique and exclusion indexes an index key upgrade couldn't rebuild
    /// (`Catalog::unbuilt_indexes`), with the columns each reads: they have no entries, so a row that
    /// needs one is refused (`dml::refuse_unbuilt`).
    pub unbuilt: Vec<(Arc<Index>, Vec<usize>)>,
    /// Domain checks per column: (domain name, constraint name, expr over the value as Col(0)).
    pub domain_checks: Vec<Option<Arc<crate::sql::expr::DomainCoerce>>>,
    /// Triggers on the table, in firing (name) order.
    pub triggers: Vec<BoundTrigger>,
    /// Row-level security checks of written rows.
    pub rls_checks: Vec<RlsCheck>,
    /// The target is a view: INSTEAD OF row triggers stand in for the write.
    pub view: bool,
    /// WITH CHECK OPTION conditions of the updatable views written through, innermost first.
    pub view_checks: Vec<(String, Expr)>,
    /// A partition: its partition constraint (every level up to the root), checked on
    /// direct writes.
    pub part_check: Option<Arc<Vec<PartLevel>>>,
}

/// See `TableRules::checks_anew`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anew {
    /// The plan's is right.
    No,
    /// It computes the constant calls in it.
    Calls,
    /// It binds it.
    Bind,
}

/// A call planning would have run, or what a merged body computes from ones, and the SQL functions whose inlining it was met in.
#[derive(Clone)]
pub struct LeftCall {
    pub e: Expr,
    pub frames: Arc<[crate::error::Frame]>,
}

/// (Plans are compared by their Debug text, a parameter's in place of its value: the `$1` of a function's source isn't one.)
impl std::fmt::Debug for LeftCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.e)
    }
}

impl LeftCall {
    /// The id of the call, if it is one.
    pub fn id(&self) -> Option<usize> {
        match &self.e {
            Expr::Subquery(s) => Some(s.id),
            _ => None,
        }
    }
}

impl TableRules {
    /// Whether an execution prepares a CHECK itself (`checks_anew`).
    pub fn asks_anew(&self) -> bool {
        self.checks_anew.iter().any(|a| *a != Anew::No)
    }

    /// An error if the default of column `i`, which a statement uses, can't be bound (and none is in its place).
    pub fn needs(&self, i: usize) -> crate::error::Result<()> {
        match self.late.iter().find(|x| x.0 == i) {
            Some((_, e)) if self.defaults[i].as_ref().is_some_and(crate::sql::expr::is_raising) => Err(e.clone()),
            _ => Ok(()),
        }
    }

    /// An UPDATE that assigns the columns of which `set` says so: only those are coerced to their domains (18.6 has the
    /// coercion in the target list). A value of another may break its domain, by a CHECK that is NOT VALID.
    /// (And a generated column that reads one, which is computed again: ExecInitGenerated. All, if a trigger may set others.)
    pub fn assigned(&mut self, set: impl Fn(usize) -> bool) {
        use crate::catalog::trigger_type as tt;
        const BEFORE_UPDATE: i16 = tt::ROW as i16 | tt::BEFORE as i16 | tt::UPDATE as i16;
        let fired = self.triggers.iter().any(|t| t.trig.tgtype as i16 & BEFORE_UPDATE == BEFORE_UPDATE);
        let again = |i: usize| self.generated[i].as_ref().is_some_and(|e| fired || e.columns().iter().any(|&c| set(c)));
        self.untouched = (0..self.domain_checks.len()).filter(|&i| self.domain_checks[i].is_some() && !set(i) && !again(i)).collect();
    }

    /// Only its generated columns' domains are checked as a row is stored: COPY checks the others' as
    /// it reads them.
    pub fn keep_generated_domains(&mut self) {
        for (check, generated) in self.domain_checks.iter_mut().zip(&self.generated) {
            if generated.is_none() {
                *check = None;
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct BoundTrigger {
    pub trig: Arc<crate::catalog::Trigger>,
    pub func: Arc<crate::catalog::Function>,
    /// WHEN over (OLD columns ++ NEW columns).
    pub when: Option<Expr>,
    /// A foreign key's internal trigger: (the constraint, the referencing table that has it).
    pub ri: Option<(u32, u32)>,
}

#[derive(Clone)]
pub struct BoundIndex {
    pub index: Arc<Index>,
    /// Key expressions over the table row (plain columns become Col(i)).
    pub keys: Vec<Expr>,
    pub predicate: Option<Expr>,
    /// The primary key, unique or exclusion constraint the index enforces.
    pub constraint: Option<Arc<IndexConstraint>>,
    /// Per key column, the collation its entries are keyed under (`binder::key_colls`;
    /// empty: all by bytes).
    pub colls: Vec<Option<crate::storage::keys::KeyColl>>,
    /// Of a unique index with a column by a made operator class (`Catalog::index_made_order`): the comparison of
    /// each such column. Its entries are in their values' own order, so equal keys are looked for among all rows,
    /// as an exclusion constraint's are (`dml::exclusion_conflict`).
    pub by_class: Option<Arc<[Option<Arc<crate::types::collation::Collation>>]>>,
    /// The table's columns its keys, predicate and INCLUDE columns read (`cols`), found the
    /// first time they are asked for: what an UPDATE and the size model look at for every
    /// row, without walking the expressions again. (Empty when made: a copy with other keys
    /// or predicate, `search::unpredicated`, starts empty too.)
    pub col_list: std::sync::OnceLock<Vec<usize>>,
    /// Bound inside an operation of the table's owner (`session::maintain`), the names in its functions looked up as
    /// there: the owner's commands compute it.
    pub as_owner: bool,
}

/// (Without `col_list`: whether the cache is filled yet says nothing of the plan, and plans
/// are compared by their `Debug` text, `litplan::same_plan`.)
impl std::fmt::Debug for BoundIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundIndex")
            .field("index", &self.index)
            .field("keys", &self.keys)
            .field("predicate", &self.predicate)
            .field("constraint", &self.constraint)
            .field("colls", &self.colls)
            .finish()
    }
}

impl BoundIndex {
    /// Whether it computes what a setting gives, which builds before took for immutable (`Expr::converts_by_a_setting`): no query may
    /// read it, its entries are of the settings they were made with.
    pub fn by_a_setting(&self) -> bool {
        self.keys.iter().chain(&self.predicate).any(Expr::converts_by_a_setting)
    }

    /// The table's columns its keys, predicate and INCLUDE columns read, in that order, each
    /// as often as they name it (`columns_of`).
    pub fn cols(&self) -> &[usize] {
        self.col_list.get_or_init(|| Self::columns_of(&self.keys, self.predicate.as_ref(), &self.index.include))
    }

    /// `cols` of an index with these keys, predicate and INCLUDE columns.
    pub fn columns_of(keys: &[Expr], predicate: Option<&Expr>, include: &[usize]) -> Vec<usize> {
        let mut out = Vec::new();
        for e in keys.iter().chain(predicate) {
            e.walk(&mut |x| {
                if let Expr::Col(i, _) = x {
                    out.push(*i);
                }
            });
        }
        out.extend_from_slice(include);
        out
    }
}

#[derive(Clone, Debug)]
pub struct IndexConstraint {
    pub oid: u32,
    pub name: String,
    /// (DEFERRABLE, INITIALLY DEFERRED).
    pub deferral: (bool, bool),
    /// EXCLUDE: per key column, `new op existing` over the new key values followed by the
    /// existing row's.
    pub exclusion: Option<Vec<Expr>>,
    /// Those operators' names, and whether each is pg_catalog's: what its name says holds then.
    pub ops: Vec<(String, bool)>,
    /// The first exclusion operator is `=`: only rows sharing the first key value can conflict.
    pub leading_eq: bool,
    /// How many of its first operators are `=` on columns whose equal values have one key in the
    /// entries the index keeps: only rows with entries of those values can conflict. 0: the search
    /// structure is asked, or every row read.
    pub by_values: usize,
    /// A primary key or unique constraint WITHOUT OVERLAPS: its last key can't be empty.
    pub without_overlaps: bool,
}

impl IndexConstraint {
    /// Whether key column `i`'s operator does what one of its name does to values of a type of PostgreSQL's.
    pub fn told_by_name(&self, i: usize) -> bool {
        self.ops.get(i).is_some_and(|o| o.1)
    }

    /// Whether key column `i`'s operator is an `=`, whoever's.
    pub fn equals(&self, i: usize) -> bool {
        self.ops.get(i).is_some_and(|o| o.0 == "=")
    }
}

/// RETURNING old / new: the row RETURNING sees is padded to `width`, then the old row and the
/// new row follow, each `ncols` values (the columns, then the system columns) and a flag
/// saying it exists.
#[derive(Clone, Copy, Debug)]
pub struct OldNew {
    pub width: usize,
    pub ncols: usize,
    /// The target's rows carry system columns (after their key, for UPDATE and DELETE).
    pub sys: bool,
    /// What RETURNING calls the old and new rows (`WITH (OLD AS o, NEW AS n)`).
    pub old_alias: &'static str,
    pub new_alias: &'static str,
}

#[derive(Clone, Debug)]
pub struct InsertPlan {
    pub rules: TableRules,
    /// Rows from here have one value per `target` column.
    pub source: Arc<Plan>,
    pub target: Vec<usize>,
    /// A written multirow VALUES list coerces its inputs before omitted defaults.
    /// Keep this through optimization: SELECT from a Values plan uses column order.
    pub values_domains_first: bool,
    pub on_conflict: Option<OnConflict>,
    /// Over the new row.
    pub returning: Vec<Expr>,
    pub old_new: Option<OldNew>,
    /// OVERRIDING SYSTEM VALUE
    pub overriding_system: bool,
    pub overriding_user: bool,
    /// RETURNING sees system columns after the row.
    pub sys: bool,
    /// The target is partitioned: rows go to its partitions.
    pub route: Option<Arc<PartRouting>>,
    /// COPY FROM: each source row's input line, for errors.
    pub copy: Option<Arc<CopyLines>>,
    /// `INSERT INTO t AS alias` (EXPLAIN shows it).
    pub alias: Option<String>,
}

/// A COPY FROM row as read: a plain COPY's values (no WHERE, DEFAULT markers or domain input
/// checks: `session::copy`'s `CopyInParsed::plain`), or the columns' expressions, a DEFAULT
/// marker's default evaluated as the row goes in.
#[derive(Debug)]
pub enum CopyRow {
    Values(Vec<crate::types::Value>),
    /// A plain COPY's rows into a table it may copy stored rows into (`CopyInParsed::stored`),
    /// of lines that follow each other: each one's values encoded as a stored row holds them after its header (the column count,
    /// then each value: `storage::row::encode_value`), for `dml::StoredInsert`. Never a NULL.
    Stored(StoredLines),
    Exprs(Vec<Expr>),
    /// A line ON_ERROR ignore skipped: its defaults are evaluated as its place in the data
    /// comes (NextCopyFrom computes them before CopyFrom drops the row), nothing goes in.
    Skipped(Vec<Expr>, String),
}

impl CopyRow {
    /// How many rows it is.
    pub fn count(&self) -> usize {
        match self {
            CopyRow::Stored(s) => s.rows.len(),
            _ => 1,
        }
    }
}

/// See `CopyRow::Stored`.
#[derive(Debug)]
pub struct StoredLines {
    /// The rows' values, end to end.
    pub data: Vec<u8>,
    /// Each row's end in `data`, and its line in the chunk (`CopyRaw`).
    pub rows: Vec<(usize, usize, usize)>,
    pub chunk: Arc<str>,
}

impl StoredLines {
    pub fn row(&self, i: usize) -> &[u8] {
        &self.data[if i == 0 { 0 } else { self.rows[i - 1].0 }..self.rows[i].0]
    }

    pub fn raw_len(&self, i: usize) -> usize {
        self.rows[i].2 - self.rows[i].1
    }

    pub fn raw(&self, i: usize) -> CopyRaw {
        CopyRaw { chunk: self.chunk.clone(), start: self.rows[i].1, end: self.rows[i].2 }
    }
}

/// COPY FROM's input: the table, and its rows as they are read (`CopyFromErrorCallback`).
#[derive(Debug)]
pub struct CopyLines {
    pub table: std::sync::Arc<str>,
    /// Rows are buffered (no BEFORE ROW triggers, no volatile defaults): index
    /// insertion happens later, when the line's text is gone.
    pub multi: bool,
    /// Input needs no WHERE, DEFAULT marker or domain expression evaluation.
    pub plain: bool,
    /// FREEZE: the rows go in frozen (HEAP_INSERT_FROZEN), their new pages all-visible.
    pub freeze: bool,
    /// FORMAT binary: an error's CONTEXT names the line without its text
    /// (CopyFromErrorCallback).
    pub binary: bool,
    /// The rows read and not inserted yet: COPY FROM reads its data a batch at a time as
    /// the insert takes it (`session::copy`), as CopyFrom does.
    pub feed: std::sync::Mutex<CopyFeed>,
}

/// A COPY record's text, for its CONTEXT line: a range of the data chunk it was parsed from
/// (one copy of the chunk for all its records, not a string each).
#[derive(Clone, Debug)]
pub struct CopyRaw {
    chunk: Arc<str>,
    start: usize,
    end: usize,
}

impl Default for CopyRaw {
    fn default() -> CopyRaw {
        CopyRaw::from("")
    }
}

impl From<&str> for CopyRaw {
    fn from(s: &str) -> CopyRaw {
        CopyRaw { chunk: Arc::from(s), start: 0, end: s.len() }
    }
}

impl CopyRaw {
    /// `part`, a slice of `text`, as a range of `chunk` (a copy of `text`).
    pub fn within(chunk: &Arc<str>, text: &str, part: &str) -> CopyRaw {
        let start = (part.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize);
        debug_assert!(start <= text.len() && start + part.len() <= text.len(), "a slice of the chunk");
        CopyRaw { chunk: chunk.clone(), start, end: start + part.len() }
    }

    pub fn as_str(&self) -> &str {
        &self.chunk[self.start..self.end]
    }

    pub fn len(&self) -> usize {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

#[derive(Debug, Default)]
pub struct CopyFeed {
    /// Each row with its line number and text.
    pub rows: std::collections::VecDeque<(CopyRow, usize, CopyRaw)>,
    /// The data has all been read.
    pub done: bool,
    /// Rows read so far.
    pub fed: usize,
    /// ON_ERROR IGNORE's notice of the rows skipped, raised after the rows are in and
    /// before the AFTER STATEMENT triggers fire (set once the data is all read).
    pub skipped_notice: Option<String>,
}

#[derive(Clone, Debug)]
pub struct UpdatePlan {
    pub rules: TableRules,
    /// Rows: the target table's columns, its storage key, then any FROM-clause columns.
    pub source: Arc<Plan>,
    /// (column, expression over the source row)
    pub sets: Vec<(usize, Expr)>,
    /// Over (new row ++ source row's extra columns).
    pub returning: Vec<Expr>,
    pub old_new: Option<OldNew>,
    pub recheck: Asked,
    /// The source scan appends system columns after the key.
    pub sys: bool,
    /// A partitioned table (or an inheritance tree with partitioned members) updated: rows
    /// that leave their partition move through this routing (the table named by the
    /// statement).
    pub route: Option<Arc<PartRouting>>,
    /// The table named heads an inheritance tree (or is partitioned): the source reads every
    /// member through one Append, each row over the named table's columns and telling which
    /// table it is in by its tableoid (row identity: the key and tableoid), and each row is
    /// changed in its own table by that table's rules (`members`; `rules` for the named
    /// table's own rows).
    pub inh: bool,
    /// The named table's descendants holding rows (result relations), in expansion order.
    pub members: Vec<UpdateMember>,
    /// The target's alias (EXPLAIN names the target by it when the plan reads no row of it).
    pub alias: Option<String>,
}

/// An inheritance child (or leaf partition) an UPDATE of its ancestor changes.
#[derive(Clone, Debug)]
pub struct UpdateMember {
    /// Its own rules (row triggers only; the parent's row-level security and check options
    /// over its columns).
    pub rules: TableRules,
    /// (its column, the new value over the source row)
    pub sets: Vec<(usize, Expr)>,
    /// The named table's column → the member's.
    pub map: Vec<Option<usize>>,
}

/// An inheritance child (or leaf partition) a DELETE of its ancestor deletes from.
#[derive(Clone, Debug)]
pub struct DeleteMember {
    pub table: Arc<Table>,
    /// Its row triggers.
    pub triggers: Vec<BoundTrigger>,
    pub indexes: Vec<BoundIndex>,
    /// The named table's column → the member's.
    pub map: Vec<Option<usize>>,
}

/// The whole of what an UPDATE or DELETE asks of a row, over the source row: checked again with the newest version of a
/// row another transaction changed (READ COMMITTED, `exec::epq`).
#[derive(Clone, Debug, Default)]
pub struct Asked {
    /// Row security, and the conditions of security barrier views: checked first, their sub-selects run again.
    pub secure: Vec<Expr>,
    /// The WHERE clause and the other views' conditions.
    pub quals: Vec<Expr>,
}

/// A member's row over its ancestor's columns (`map`: the ancestor's column → the member's).
pub fn row_as_parent(map: &[Option<usize>], row: &[crate::types::Value]) -> Vec<crate::types::Value> {
    map.iter()
        .map(|m| {
            m.and_then(|j| row.get(j).cloned())
                .unwrap_or(crate::types::Value::Null)
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct DeletePlan {
    pub table: Arc<Table>,
    pub triggers: Vec<BoundTrigger>,
    pub source: Arc<Plan>,
    pub returning: Vec<Expr>,
    pub old_new: Option<OldNew>,
    pub recheck: Asked,
    pub indexes: Vec<BoundIndex>,
    /// The target is a view with INSTEAD OF DELETE triggers.
    pub view: bool,
    /// The target's rows carry system columns (after their key).
    pub sys: bool,
    /// As `UpdatePlan::inh`.
    pub inh: bool,
    pub members: Vec<DeleteMember>,
    /// As `UpdatePlan::alias`.
    pub alias: Option<String>,
}

/// Which rows a MERGE WHEN clause applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeWhen {
    Matched,
    NotMatchedBySource,
    NotMatchedByTarget,
}

#[derive(Clone, Debug)]
pub enum MergeCmd {
    /// (column, expression over the joined row); row-level security checks of the existing
    /// row and of the new one.
    Update {
        sets: Vec<(usize, Expr)>,
        rls_existing: Vec<RlsCheck>,
        rls_new: Vec<RlsCheck>,
    },
    Delete {
        rls_existing: Vec<RlsCheck>,
    },
    /// One value per `target` column, over the joined row.
    Insert {
        target: Vec<usize>,
        values: Vec<Expr>,
        rls_new: Vec<RlsCheck>,
    },
    Nothing,
}

#[derive(Clone, Debug)]
pub struct MergeAction {
    pub when: MergeWhen,
    /// Over the joined row.
    pub cond: Option<Expr>,
    pub cmd: MergeCmd,
}

#[derive(Clone, Debug)]
pub struct MergePlan {
    pub rules: TableRules,
    /// The source joined with the target. Rows: the source's columns, then the target
    /// table's columns from `target`, its storage key (NULL without a target row) and any
    /// system columns.
    pub source: Arc<Plan>,
    pub target: usize,
    /// A column that is TRUE when the row has a source row (for NOT MATCHED BY SOURCE).
    pub source_flag: Option<usize>,
    pub actions: Vec<MergeAction>,
    /// The join condition, re-checked against a concurrently updated target row.
    pub join_cond: Option<Expr>,
    /// What the target's rows are read under (a view's conditions, the SELECT policies), over the joined row:
    /// re-checked before `join_cond`.
    pub visible: Option<Expr>,
    /// Over the joined row with the target's columns replaced by the new (or deleted) row,
    /// then merge_action().
    pub returning: Vec<Expr>,
    pub old_new: Option<OldNew>,
    pub sys: bool,
    /// The target's inheritance children (matched rows say which table they are in by
    /// their tableoid system column).
    pub members: Vec<MergeMember>,
    /// A partitioned target: where new rows (and rows leaving their partition) go.
    pub route: Option<Arc<PartRouting>>,
    /// As `UpdatePlan::alias`.
    pub alias: Option<String>,
}

/// A child table of a MERGE target: its own rules, and each action's UPDATE / DELETE over
/// its row (columns mapped from the parent's).
#[derive(Clone, Debug)]
pub struct MergeMember {
    pub rules: TableRules,
    pub cmds: Vec<MergeCmd>,
    /// Parent column → the child's column.
    pub map: Vec<Option<usize>>,
    /// UPDATE columns, as the child's.
    pub update_cols: Vec<usize>,
}

impl MergePlan {
    /// Statement-level events, in BEFORE trigger order.
    pub fn events(&self) -> Vec<u16> {
        use crate::catalog::trigger_type as tt;
        let has = |f: fn(&MergeCmd) -> bool| self.actions.iter().any(|a| f(&a.cmd));
        let mut ev = Vec::new();
        if has(|c| matches!(c, MergeCmd::Insert { .. })) {
            ev.push(tt::INSERT);
        }
        if has(|c| matches!(c, MergeCmd::Update { .. })) {
            ev.push(tt::UPDATE);
        }
        if has(|c| matches!(c, MergeCmd::Delete { .. })) {
            ev.push(tt::DELETE);
        }
        ev
    }

    /// Columns any UPDATE action sets (for UPDATE OF triggers).
    pub fn update_cols(&self) -> Vec<usize> {
        let mut cols = Vec::new();
        for a in &self.actions {
            if let MergeCmd::Update { sets, .. } = &a.cmd {
                for (c, _) in sets {
                    if !cols.contains(c) {
                        cols.push(*c);
                    }
                }
            }
        }
        cols
    }
}

/// A relation proven empty (a dummy rel), as the planner left it.
#[derive(Clone, Debug, Default)]
pub struct DummyInfo {
    /// Per column, the relation it was read from (EXPLAIN qualifies its name with it).
    pub rels: Vec<Option<String>>,
    /// The equivalence classes its quals made before it was found empty (per column: its
    /// class's representative column, and whether the class holds a constant), empty when
    /// unknown: group and sort keys they make redundant stay so.
    pub ec: Vec<(usize, bool)>,
    /// The table it is when it is one (a partitioned table without partitions, or read
    /// ONLY), its columns the table's: its unique indexes still prove a join's inner side
    /// unique.
    pub table: Option<u32>,
    /// FROM subqueries proven empty before they were planned (by alias): the relations
    /// their queries read (flatten_unplanned_rtes keeps them in the range table), and what
    /// their record columns hold is unknown (EXPLAIN shows their fields as `fN`).
    pub unplanned: Vec<(String, usize)>,
    /// Empty by a constant false (or NULL) qual of its own, a pulled-up subquery's `WHERE
    /// false` (that constant): remove_useless_results_recurse merges it into the ON clause
    /// of an outer join above whose nullable side it is.
    pub qual_false: Option<Expr>,
    /// Constant expressions left unfolded in what it replaced (they failed to fold):
    /// Postgres simplified them before it found the relation empty, so one that fails still
    /// fails the statement (`binder::fold`).
    pub kept: Vec<Expr>,
    /// Those that only a reader of an output column would have simplified (per column: a
    /// subquery's output its query above reads, which pull_up_subqueries substitutes before
    /// eval_const_expressions): they fail the statement once something above reads the
    /// column (`analyzejoins::settle_kept_cols`).
    pub kept_cols: Vec<(usize, Expr)>,
}

/// What failed to fold in a function's statement as it was bound, with the errors (`Plan::Context::folds`), for the plans of its
/// calls. PostgreSQL makes those with the calls: only the first has just been made.
#[derive(Debug)]
pub struct Folds {
    failed: Vec<(Expr, crate::error::Error)>,
    seen: std::sync::atomic::AtomicU8,
}

impl Folds {
    /// No call has been planned yet: the failures are its own.
    const NEW: u8 = 0;
    /// A custom plan took them; its generic plan is to be made.
    const TAKEN: u8 = 1;
    /// The generic plan was made: it stays as it is.
    const PLANNED: u8 = 2;
    /// Making it failed, so there is none: the statement is to be bound again before it runs again.
    const NONE: u8 = 3;

    pub fn new(failed: Vec<(Expr, crate::error::Error)>) -> Folds {
        Folds { failed, seen: Self::NEW.into() }
    }

    /// Of a statement whose constants fail when a row comes to them, not as its generic plan is made.
    pub fn when_reached() -> Folds {
        Folds { failed: Vec::new(), seen: Self::PLANNED.into() }
    }

    /// The failures a custom plan of a call has seen already.
    pub fn for_custom(&self) -> Vec<(Expr, crate::error::Error)> {
        use std::sync::atomic::Ordering::Relaxed;
        match self.seen.compare_exchange(Self::NEW, Self::TAKEN, Relaxed, Relaxed) {
            Ok(_) => self.failed.clone(),
            Err(_) => Vec::new(),
        }
    }

    /// The error of making the generic plan `plan`: that of the first failure still in it.
    pub fn of_generic(&self, plan: &Arc<Plan>, ctx: &crate::exec::ExecCtx) -> Option<crate::error::Error> {
        use std::sync::atomic::Ordering::Relaxed;
        let error = |failed: &[(Expr, crate::error::Error)]| crate::sql::binder::planning_error(plan, failed, ctx);
        let (e, made) = match self.seen.load(Relaxed) {
            Self::PLANNED => return None,
            Self::NEW => {
                let e = error(&self.failed);
                let made = e.is_none();
                (e, made)
            }
            // (Planned later than it was bound: what they read may have changed. One that doesn't fail now is a constant of
            // the plan once that is bound again.)
            _ => {
                let again = |x: &Expr| crate::sql::expr::eval(x, &[], ctx).err();
                let failed: Vec<_> = self.failed.iter().filter_map(|(x, _)| Some((x.clone(), again(x)?))).collect();
                let made = failed.len() == self.failed.len();
                let e = error(&failed);
                (e.clone(), made && e.is_none())
            }
        };
        self.seen.store(if made { Self::PLANNED } else { Self::NONE }, Relaxed);
        e
    }

    /// Whether the plan it is in isn't to be run again.
    pub fn bind_again(&self) -> bool {
        self.seen.load(std::sync::atomic::Ordering::Relaxed) == Self::NONE
    }
}

/// A SQL function call's statement bound with its calling statement (`Plan::Context`),
/// which functions.c plans per call through the plan cache: custom plans bind the body
/// again with the arguments as constants, wrapped as the call's place wraps it.
#[derive(Clone, Debug)]
pub struct SqlFnCustom {
    pub func: Arc<crate::catalog::Function>,
    pub place: SqlFnPlace,
    /// The arguments' types as the call passes them (a polymorphic function's actual ones).
    pub arg_types: Vec<DataType>,
    /// The call's input collation, its parameters' collation.
    pub coll: Option<String>,
}

/// Which binder wrapping a SQL function's body takes (`Binder::sql_fn_body`).
#[derive(Clone, Debug)]
pub enum SqlFnPlace {
    /// A scalar call (one row, coerced to the result type).
    Scalar,
    /// A set-returning call in a select list.
    Srf,
    /// A FROM item's call, its column named `name`.
    From { name: String },
    /// A FROM item's call with a column definition list or ordinality: the columns as
    /// defined (`record`: by the list).
    FromCols { cols: Vec<OutCol>, record: bool },
}

/// Whether two set operations compare their columns alike (`Plan::SetOp::nondet`): only then is a UNION inside a UNION one with it
/// (plan_union_children asks for the same colCollations). Under another collation the inner one makes rows one that the outer doesn't.
pub fn same_nondet(a: &[Option<String>], b: &[Option<String>]) -> bool {
    let of = |x: &[Option<String>], i: usize| x.get(i).cloned().flatten();
    (0..a.len().max(b.len())).all(|i| of(a, i) == of(b, i))
}

/// What a call that runs its function (`Plan::PlCall`) gives for a composite result: its
/// columns are not enough where a NULL one is not a row of NULLs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallRow {
    /// Its columns (FROM): NULL's are NULL.
    #[default]
    Columns,
    /// Its columns, and no row for NULL (a scalar call: a sub-select without a row).
    OrNone,
    /// One column, the row value.
    Value,
}

/// What the binder knows of a set operation (transformSetOperationTree) and nothing in its plan tells: a view's or a FROM
/// subquery's is made of the same nodes, and a cast over an arm may be the query's own.
#[derive(Clone, Debug, Default)]
pub struct SetTree {
    /// An operand of the set operation above it. (Else its statement's outermost, a leaf query's own FROM's among them.)
    pub nested: bool,
    /// Per output column: some leaf query under it has another type there than it (compare_tlist_datatypes: by the
    /// type's oid, a length is none).
    pub others: Vec<bool>,
    /// Per output column: no clause reading it goes into the leaf queries (subquery_is_pushdown_safe's unsafeFlags, and
    /// every column where one of them has a LIMIT or grouping sets). Of the leaf queries themselves: what a FROM
    /// subquery of theirs has is its own matter.
    pub barred: Vec<bool>,
}

#[derive(Clone, Debug)]
pub enum Plan {
    /// One row with no columns (SELECT without FROM).
    One,
    /// No rows.
    Empty {
        ncols: usize,
        /// A relation proven empty (a dummy rel): its columns' names, as an expression
        /// above shows them.
        cols: Option<Arc<Vec<String>>>,
        /// What else is known of the relation found empty.
        info: Option<Arc<DummyInfo>>,
    },
    Values {
        rows: Vec<Vec<Expr>>,
        ncols: usize,
        /// Its place in the range table, as a scan's (`ScanPlan::rti`; 0: not a FROM item):
        /// the order of the level's row marks (preprocess_rowmarks) puts its whole row by it.
        rti: Rti,
    },
    Scan(Box<ScanPlan>),
    /// A pg_catalog / information_schema virtual table.
    SysScan {
        table: SysTable,
        filter: Option<Expr>,
        /// The access path the planner chose for it, when not a sequential scan (or
        /// when its order matters).
        path: Option<Arc<SysPath>>,
        /// The FROM-clause alias, when it has one (EXPLAIN's reference name).
        alias: Option<String>,
        /// A locking clause's strength for its rows (catalogs with an `oid` column: their
        /// rows are locked as the scan returns them, `locks::catalog_row_key`).
        mark: Option<(RowMark, Wait)>,
    },
    /// ROWS FROM (f(...), g(...)) [WITH ORDINALITY]
    FunctionScan {
        calls: Vec<SrfCall>,
        ordinality: bool,
        alias: String,
        cols: Vec<String>,
        /// Its place in the range table, as a scan's (`ScanPlan::rti`; 0: not a FROM item):
        /// the order of the level's row marks (preprocess_rowmarks) puts its whole row by it.
        rti: Rti,
    },
    /// A PL/pgSQL function call; `args` are evaluated against the outer row.
    PlCall {
        func: Arc<crate::catalog::Function>,
        args: Vec<Expr>,
        ncols: usize,
        /// The call's input collation (None: the default, or none determined), which the
        /// function's collatable variables take.
        coll: Option<String>,
        /// A FROM item's call (a function scan), like `Context::scan`.
        scan: bool,
        row: CallRow,
    },
    /// A security_barrier view's query (or a subquery planned apart): the statement's
    /// quals that may leak its rows' values stay above it; EXPLAIN shows a Subquery Scan
    /// on `alias` (columns `cols`) when one does.
    Barrier {
        input: Arc<Plan>,
        alias: String,
        cols: Vec<String>,
        /// A security barrier's (leaky clauses stay above); else a subquery Postgres
        /// doesn't pull up (grouping sets, set-returning or volatile outputs), which takes
        /// the clauses safe to push down into it.
        secure: bool,
        /// The subquery's ORDER BY keys, when it has one: its rows come in that order, as
        /// many of its plan's sort keys as the query above may use (its useful pathkeys).
        sorted: Option<usize>,
        /// The subquery's path the query above took, when not its cheapest
        /// (set_subquery_pathlist makes a Subquery Scan path of each of its final paths;
        /// the join search picks one): its rows come in that path's order.
        path: Option<Arc<SubPath>>,
        /// Its place in the range table, as a scan's (`ScanPlan::rti`; 0: not a FROM item):
        /// the order of the level's row marks (preprocess_rowmarks) puts its whole row by it.
        rti: Rti,
        /// A LATERAL subquery's references to PlaceHolderVars of the query above holding
        /// sub-selects: per reference, the PlaceHolderVar's expression with copies of them
        /// (extract_lateral_references' preprocess_phv_expression), each a SubPlan of the
        /// query above that nothing runs or reads. EXPLAIN shows an uncorrelated one as an
        /// InitPlan of that level; the executor ignores them.
        copies: Vec<Expr>,
    },
    /// `input` runs inside `frame` (a SQL function's statement), which errors and notices
    /// name in their CONTEXT, once it has the privileges `perms`.
    Context {
        input: Arc<Plan>,
        frame: crate::error::Frame,
        perms: Option<Arc<crate::sql::binder::perms::Perms>>,
        /// A VOLATILE function's statement: each run is a command of its own, with its own
        /// snapshot (a non-volatile one reads the calling query's).
        volatile: bool,
        /// A FROM item's call (a function scan), whose executor frames count towards the
        /// depth of the calls inside it (`stack::PG_FUNCSCAN_FRAME`).
        scan: bool,
        /// How to plan the statement again over the call's argument values (a custom plan,
        /// GetCachedPlan): `input` is its generic plan. None: always `input`.
        custom: Option<Arc<SqlFnCustom>>,
        /// A SECURITY DEFINER function's owner: the session's user while it runs, for all it calls too.
        definer: Option<u32>,
        /// The constants of `input` that failed to fold as it was bound, with their errors (`Binder::fold_err`): the first still
        /// in it fails the call, as its planning (`binder::planning_error`).
        folds: Option<Arc<Folds>>,
    },
    Filter {
        input: Arc<Plan>,
        pred: Expr,
    },
    Project {
        input: Arc<Plan>,
        exprs: Vec<Expr>,
    },
    /// Select list with set-returning functions: `exprs` reference SRF results as Expr::Srf(i).
    ProjectSet {
        input: Arc<Plan>,
        exprs: Vec<Expr>,
        srfs: Vec<SrfCall>,
    },
    /// Output: group keys, then aggregate results. `sets` lists grouping sets as indexes into
    /// `groups` (None = plain GROUP BY). With grouping sets a trailing int column holds the
    /// GROUPING() bitmask.
    Agg {
        input: Arc<Plan>,
        groups: Vec<Expr>,
        sets: Option<Vec<Vec<usize>>>,
        aggs: Vec<AggCall>,
    },
    /// Output: input columns, then one column per window call.
    Window {
        input: Arc<Plan>,
        calls: Vec<WindowCall>,
    },
    Sort {
        input: Arc<Plan>,
        keys: Vec<SortKey>,
    },
    Limit {
        input: Arc<Plan>,
        limit: Option<Expr>,
        offset: Option<Expr>,
        with_ties: Option<Vec<SortKey>>,
        /// Its query has an ORDER BY: which rows it keeps is for that order to say. (Checked builds ask
        /// that something below makes one: `exec::widths::still_sorted`.)
        sorted: bool,
    },
    /// DISTINCT (all columns) or DISTINCT ON (exprs; input sorted by them first).
    Distinct {
        input: Arc<Plan>,
        on: Option<Vec<Expr>>,
        /// DISTINCT ON: how many of its sorted input's leading keys the query's ORDER BY
        /// asks for (the rest order the rows of a group, or only group them).
        order: usize,
        /// With `on`: grouped by hashing on those keys, its input unsorted, each group's
        /// first row coming out whole, the columns that aren't keys passed through (a
        /// unique path's AGG_HASHED plan: create_unique_plan keeps the subpath's target
        /// list, its Agg grouping on the semi join's operands only).
        hashed: bool,
        /// Without `on`: per output column, the nondeterministic collation it compares under
        /// (empty when none does), as `SetOp`'s: rows it finds equal are duplicates. Another
        /// where the input's column has a nondeterministic one it doesn't compare by.
        nondet: Vec<Option<String>>,
    },
    SetOp {
        kind: SetOpKind,
        all: bool,
        left: Arc<Plan>,
        right: Arc<Plan>,
        /// Per output column, the nondeterministic collation it compares under (empty when
        /// none does): rows it finds equal are duplicates. Another collation where an arm's column has a nondeterministic one of
        /// its own and the operation doesn't compare by that.
        nondet: Vec<Option<String>>,
        /// The FROM subquery it is (its alias and column names), for EXPLAIN's Subquery
        /// Scan.
        sub: Option<Arc<(String, Vec<String>)>>,
        /// An INTERSECT whose arms stand the other way round than written (the smaller one
        /// first): planned again with a condition from above, it is decided from the order
        /// written.
        turned: bool,
        /// (As an Append's.)
        tree: Option<Arc<SetTree>>,
    },
    /// Each input in turn. `inh`: the scans of an inheritance tree, under the parent's
    /// reference name (each input reads one table, projected to the parent's columns).
    Append {
        inputs: Vec<Arc<Plan>>,
        inh: Option<String>,
        /// A UNION ALL flattened into an appendrel (pull_up_simple_union_all,
        /// flatten_simple_union_all): its parent range table entry's name, which the Append
        /// references (its apprelids) and so takes first: the FROM subquery's alias, or
        /// `*SELECT* 1` for a query level's own UNION ALL.
        alias: Option<String>,
        /// A partitionwise join's Append of child joins: the id the planner keeps its
        /// partitioning under (a stable id, not the plan's address, which a dropped plan's
        /// replacement may reuse).
        pw: Option<u64>,
        /// A UNION ALL as it was written: where it stands in its statement of set operations.
        tree: Option<Arc<SetTree>>,
    },
    /// Output: left columns, then right columns (Semi/Anti: left only).
    /// `hash`: equi-join keys (left exprs over left row, right exprs over right row).
    /// `params`: for LATERAL, expressions over the left row the right side reads as Outer(1, i).
    Join {
        kind: JoinKind,
        left: Arc<Plan>,
        right: Arc<Plan>,
        cond: Option<Expr>,
        hash: Option<(Vec<Expr>, Vec<Expr>)>,
        params: Vec<Expr>,
        nleft: usize,
        nright: usize,
        /// What the planner decided about it.
        meta: Box<JoinMeta>,
    },
    /// Materialise CTE `id` (run at most once), then run `body`.
    With {
        ctes: Vec<(usize, Arc<Plan>)>,
        body: Arc<Plan>,
        names: Vec<String>,
    },
    CteScan {
        id: usize,
        ncols: usize,
        name: String,
        alias: String,
        cols: Vec<String>,
        /// Its place in the range table, as a scan's (`ScanPlan::rti`; 0: not a FROM item):
        /// the order of the level's row marks (preprocess_rowmarks) puts its whole row by it.
        rti: Rti,
    },
    /// WITH RECURSIVE: base, then iterate `recursive` (reading WorkScan{id}) until no new rows.
    Recursive {
        id: usize,
        base: Arc<Plan>,
        recursive: Arc<Plan>,
        all: bool,
        ncols: usize,
    },
    WorkScan {
        id: usize,
        ncols: usize,
        name: String,
        alias: String,
        cols: Vec<String>,
    },
    /// A trigger's transition table, by name.
    EnrScan {
        name: String,
        ncols: usize,
        /// The FROM alias, if any (EXPLAIN's reference name).
        alias: Option<String>,
        /// Column names (after any column aliases).
        cols: Vec<String>,
    },
    /// SELECT ... FOR UPDATE / SHARE: the query level's rows locked once joined and filtered,
    /// at the level's top (Postgres's LockRows over its row marks). `input`'s row is the
    /// level's `width` columns, then the storage key of each relation's row (`marks`), which
    /// isn't returned.
    LockRows {
        input: Arc<Plan>,
        marks: Arc<Vec<LockMark>>,
        width: usize,
    },
    Insert(Box<InsertPlan>),
    Update(Box<UpdatePlan>),
    Delete(Box<DeletePlan>),
    Merge(Box<MergePlan>),
    /// A Foreign Scan of a join or upper relation.
    Foreign(Box<ForeignRel>),
}

impl Plan {
    pub fn arc(self) -> Arc<Plan> {
        Arc::new(self)
    }

    /// Whether this is the scan `rowmarks::stored` put in place of a join side that calls something volatile, and so counts as that side does (the only
    /// CTE scan without a name).
    pub(crate) fn stands_in(&self) -> bool {
        matches!(self, Plan::CteScan { name, .. } if name.is_empty())
    }

    /// Whether the statement itself writes (in WITH: query.hasModifyingCTE), not a function it calls.
    pub fn modifies(&self) -> bool {
        match self {
            Plan::With { ctes, body, .. } => ctes.iter().any(|(_, p)| p.modifies()) || body.modifies(),
            Plan::Context { .. } => false,
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Agg { input, .. }
            | Plan::Window { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Distinct { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::Barrier { input, .. } => input.modifies(),
            Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => left.modifies() || right.modifies(),
            Plan::Append { inputs, .. } => inputs.iter().any(|p| p.modifies()),
            Plan::Recursive { base, recursive, .. } => base.modifies() || recursive.modifies(),
            _ => self.writes(),
        }
    }

    /// Whether running this plan writes.
    pub fn writes(&self) -> bool {
        match self {
            Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_) => true,
            Plan::With { ctes, body, .. } => ctes.iter().any(|(_, p)| p.writes()) || body.writes(),
            Plan::Filter { input, .. }
            | Plan::Project { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Agg { input, .. }
            | Plan::Window { input, .. }
            | Plan::Sort { input, .. }
            | Plan::Limit { input, .. }
            | Plan::Distinct { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::Barrier { input, .. } | Plan::Context { input, .. } => input.writes(),
            Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => {
                left.writes() || right.writes()
            }
            Plan::Append { inputs, .. } => inputs.iter().any(|p| p.writes()),
            Plan::Recursive {
                base, recursive, ..
            } => base.writes() || recursive.writes(),
            _ => false,
        }
    }
}
