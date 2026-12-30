//! A session: one client's statements, transactions, prepared statements, portals and
//! cursors. The wire server drives it message by message; tests drive it directly.

mod badparams;
pub(crate) mod cmdtag;
pub mod copy;
mod createdb;
pub mod current;
pub mod cursor;
pub(crate) mod explain_spi;
pub mod fastpath;
pub mod identity;
pub(crate) use utility::{bind_call, bind_call_typed};
pub mod ddl;
pub mod settings;
mod serverlog;
pub use serverlog::truncate_param as serverlog_truncate;
pub mod maintain;
pub mod state;
mod pgss;
pub(crate) mod litplan;
mod plandeps;
mod prepared;
mod temp;
pub mod sink;
mod utility;
pub(crate) use utility::{LIST_QUOTE, split_guc_list};
pub(crate) use utility::set_value;
pub(crate) use utility::routine_set;

use ddl::temp::TempDrop;
use crate::error::{Error, Result, code};
use crate::exec::{ExecCtx, Row, collect};
use crate::sql::binder::ast::inner;
use crate::sql::binder::perms::Rounds;
use crate::sql::binder::{Binder, BoundQuery};
use crate::sql::plan::{OutCol, Plan};
use crate::txn::{Isolation, Txn};
use crate::types::datetime::Clock;
use crate::types::{DataType, Value};
use parking_lot::Mutex;
use pg_query::NodeEnum;
use pg_query::protobuf::{self as pb, Node};
use state::SessionState;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use copy::{CopyIn, CopyInParsed, CopyOut};
pub use sink::RowSink;

/// Transaction status as ReadyForQuery reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxnStatus {
    Idle,
    InBlock,
    Failed,
}

impl TxnStatus {
    pub fn byte(self) -> u8 {
        match self {
            TxnStatus::Idle => b'I',
            TxnStatus::InBlock => b'T',
            TxnStatus::Failed => b'E',
        }
    }
}

/// The result of one statement.
#[derive(Clone, Debug, Default)]
pub struct QueryResult {
    /// Some: the statement returns rows (and a RowDescription), possibly none.
    pub cols: Option<Arc<[OutCol]>>,
    pub rows: Vec<Row>,
    pub tag: String,
}

impl QueryResult {
    pub fn command(tag: impl Into<String>) -> Self {
        QueryResult {
            cols: None,
            rows: Vec::new(),
            tag: tag.into(),
        }
    }

    pub fn rows(cols: impl Into<Arc<[OutCol]>>, rows: Vec<Row>, tag: impl Into<String>) -> Self {
        QueryResult {
            cols: Some(cols.into()),
            rows,
            tag: tag.into(),
        }
    }
}

/// What running a statement produced.
pub enum Outcome {
    Done(QueryResult),
    /// COPY ... FROM STDIN: the client sends data, then call `copy_in_finish`.
    CopyIn(CopyIn),
    /// COPY ... TO STDOUT: send the data, then the tag.
    CopyOut(CopyOut),
}

/// A parsed (and, for queries, bound) statement.
pub struct Prepared {
    pub sql: String,
    /// Where `sql` starts in the query string it came from, in bytes (a simple query's later
    /// statements): positions in the statement count from the start of that string.
    pub offset: usize,
    /// None: the empty query.
    pub stmt: litplan::StmtTree,
    /// Declared or inferred parameter types.
    pub param_types: Vec<DataType>,
    /// Cached binding, valid for a catalog version, search_path, and the role and row_security
    /// setting (row-level security policies are bound into the plan).
    bound: Mutex<Option<(u64, crate::catalog::names::RawPath, (u32, bool), Arc<BoundQuery>)>>,
    /// The plans it ran (plan cache choices, pg_prepared_statements).
    plans: Mutex<PlanUses>,
    /// A simple query's literals and template (`litplan`): its plan may be one kept for the
    /// template's other queries.
    lit: Option<Arc<litplan::LitStmt>>,
}

/// What a plan counted in its statement's `PlanUses`: the generic plan's use, or a custom
/// plan's with what its cost became there (`custom_cost` as it would be without it; an entry
/// of `uncosted`; `first_custom`).
enum Counted {
    Generic,
    Cost { without: f64 },
    Uncosted,
    First,
}

/// How often a prepared statement ran a generic plan and a custom one (bound with its
/// parameters' values as constants), and the result types of the last custom one.
#[derive(Default)]
struct PlanUses {
    generic: u64,
    custom: u64,
    /// What its latest plan counted: an execution bound again takes it back
    /// (`Session::planned_again`).
    counted: Option<Counted>,
    cols: Option<Vec<ResultType>>,
    /// The custom plans' costs, planning charged (total_custom_cost).
    custom_cost: f64,
    /// The generic plan's cost, and which binding it is of (generic_cost; None: not built).
    /// (A `Weak`, not an address: a later binding could take a dropped one's address.)
    generic_cost: Option<(std::sync::Weak<BoundQuery>, f64)>,
    /// The first custom plan and its parameters, its cost not found yet: costs are read only
    /// from the sixth execution on, and most statements run once (a driver's unnamed
    /// statement, re-parsed for every execution), so the first one's is found when a second
    /// custom plan is made, or never (`Session::planned`). With the catalog version it was
    /// bound under: after DDL its plan may name what is gone, and the second plan's cost
    /// stands in for it.
    first_custom: Option<(Arc<BoundQuery>, Vec<Value>, u64)>,
    /// The type oid a ParameterDescription gives a parameter in place of its value type's: a
    /// domain (named by the Parse message, or the type a cast gave it).
    param_oids: Vec<(usize, u32)>,
    /// The result row a Parse described (CompleteCachedPlan's fixed_result): a later binding
    /// (after DDL) must give the same names, types and collations.
    fixed_result: Option<ResultRow>,
    /// A query made by a Parse message: the types it gave (`litplan::ParamPlans`' key).
    parse_oids: Option<Box<[u32]>>,
    /// Its binding, as the Parse found it (sizes read then), is its custom plan
    /// (`litplan::ParamPlans`): for the Bind that follows.
    fresh_generic: bool,
    /// The unnamed statement's custom plans that ran as its generic binding, their costs not
    /// added to `custom_cost` yet: only a sixth execution (a Bind again without a Parse) reads
    /// it, and their plan is the generic one whichever it chooses.
    uncosted: Vec<(Arc<BoundQuery>, Vec<Value>)>,
    unnamed: bool,
    /// Whether a custom plan folds parameter values into constants that may fail
    /// (`fold::param_folds` of the generic binding), found at the first Bind with values.
    param_folds: Option<bool>,
    /// Its Parse binding left PL/pgSQL calls or reads of columns' ends for planning
    /// (`Procs::deferred`, `Procs::ends`): a Bind plans it.
    proc_deferred: bool,
    /// A binding of it ran or left PL/pgSQL calls (`Procs`): each custom plan is bound
    /// afresh, running them again (`litplan::param_custom`, `values_custom`).
    procs: bool,
}

/// RevalidateCachedQuery's error: a prepared statement whose result row the catalog changed
/// fails as such at Describe and Bind (before Bind checks its result formats against the
/// columns: pgx's statement cache retries on it), not described by its analysis.
fn is_result_change(e: &Error) -> bool {
    e.code == code::FEATURE_NOT_SUPPORTED && e.message == "cached plan must not change result type"
}

/// Bind and Describe distinguish the unnamed statement in their missing-statement errors
/// (raised by `routine`, exec_bind_message or exec_describe_statement_message; a named one's
/// by FetchPreparedStatement).
pub(crate) fn missing_statement(name: &str, routine: &'static str) -> Error {
    let (msg, routine) = match name {
        "" => ("unnamed prepared statement does not exist".to_string(), routine),
        n => (format!("prepared statement \"{n}\" does not exist"), "FetchPreparedStatement"),
    };
    Error::new(code::INVALID_SQL_STATEMENT_NAME, msg).routine(routine)
}

impl Prepared {
    /// What pg_prepared_statements shows of it besides its name and text: parameter types,
    /// result types (when known), generic and custom plans made.
    /// pg_prepared_statements' parameter_types (a parameter's domain, if it is of one),
    /// result_types (none for a statement that returns no rows), generic_plans and
    /// custom_plans.
    pub fn listing(&self) -> (Vec<ResultType>, Option<Vec<ResultType>>, u64, u64) {
        let plans = self.plans.lock();
        let result = self
            .bound
            .lock()
            .as_ref()
            .map(|b| result_types(&b.3.cols))
            .or_else(|| plans.cols.clone())
            .filter(|r| !r.is_empty() || matches!(self.stmt.as_ref().and_then(inner), Some(NodeEnum::SelectStmt(_))));
        let params = self
            .param_types
            .iter()
            .enumerate()
            .map(|(i, t)| (t.clone(), plans.param_oids.iter().find(|(j, _)| *j == i).map(|(_, o)| *o)))
            .collect();
        (params, result, plans.generic, plans.custom)
    }
}

/// A result column's type as pg_prepared_statements.result_types and RevalidateCachedQuery see
/// it: the value's type, and the domain (or array-of-domain) type it is declared as, which its
/// tuple descriptor names.
pub type ResultType = (DataType, Option<u32>);

pub(crate) fn result_types(cols: &[OutCol]) -> Vec<ResultType> {
    cols.iter().map(|c| (c.ty.clone(), c.domain)).collect()
}

/// The row a prepared statement was found to return, as a tuple descriptor has it (equalRowTypes).
#[derive(Clone)]
pub(crate) struct ResultRow {
    cols: Vec<ResultCol>,
    /// The catalog's version it was found under.
    version: u64,
}

#[derive(Clone)]
struct ResultCol {
    name: String,
    ty: u32,
    typmod: i32,
    /// The table the column is one of (0: of none), and its collation (0: a type without).
    table: u32,
    collation: u32,
}

impl ResultRow {
    fn of(cat: &crate::catalog::Catalog, cols: &[OutCol]) -> ResultRow {
        let col = |c: &OutCol| ResultCol { name: c.name.clone(), ty: Self::type_of(c), typmod: c.ty.typmod(), table: c.table, collation: c.collation_oid(cat) };
        ResultRow { cols: cols.iter().map(col).collect(), version: cat.version }
    }

    /// The type a column is declared as: a domain is another than its base.
    fn type_of(c: &OutCol) -> u32 {
        c.domain.unwrap_or_else(|| c.type_oid())
    }

    /// Whether `cols`, bound over `cat`, are this row. (The same column's collation is only another by DDL.)
    fn is(&self, cat: &crate::catalog::Catalog, cols: &[OutCol]) -> bool {
        let collation = |a: &ResultCol, c: &OutCol| (cat.version == self.version && a.table == c.table) || a.collation == c.collation_oid(cat);
        self.cols.len() == cols.len()
            && self.cols.iter().zip(cols).all(|(a, c)| a.name == c.name && a.ty == Self::type_of(c) && a.typmod == c.ty.typmod() && collation(a, c))
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        // A long statement's trees are as deep as it nests; their drops recurse that deep.
        // (The statement as it is: one read through a template whose tree nothing read has
        // none to make.)
        let stmt = std::mem::replace(&mut self.stmt, litplan::StmtTree::new(None));
        let trees = (stmt, self.bound.get_mut().take());
        crate::stack::drop_deep(trees, self.sql.len());
    }
}

impl Prepared {
    /// The parameters' type oids, as a ParameterDescription gives them.
    pub fn param_type_oids(&self) -> Vec<u32> {
        let over = &self.plans.lock().param_oids;
        (0..self.param_types.len())
            .map(|i| {
                over.iter()
                    .find(|(p, _)| *p == i)
                    .map_or_else(|| self.param_types[i].oid(), |(_, o)| *o)
            })
            .collect()
    }

    /// The statement's text placed where it is in its query string (blanks before it), so
    /// positions found in it count from the start of the string.
    pub fn placed_sql(&self) -> std::borrow::Cow<'_, str> {
        if self.offset == 0 {
            std::borrow::Cow::Borrowed(&self.sql)
        } else {
            std::borrow::Cow::Owned(format!("{}{}", " ".repeat(self.offset), self.sql))
        }
    }

    /// Whether the statement is a plain query the binder handles.
    pub fn is_query(&self) -> bool {
        matches!(
            self.stmt.as_ref().and_then(inner),
            Some(
                NodeEnum::SelectStmt(_)
                    | NodeEnum::InsertStmt(_)
                    | NodeEnum::UpdateStmt(_)
                    | NodeEnum::DeleteStmt(_)
                    | NodeEnum::MergeStmt(_)
            )
        )
    }
}

/// Capture SET LOCAL before transaction cleanup. Only the leader needs
/// the sibling count, taken at flush time.
fn commit_settings(state: &SessionState, txn: &mut Txn) {
    use crate::storage::CommitDelay;
    let settings = state.settings.borrow();
    let hot = settings.hot();
    txn.async_commit = hot.async_commit;
    txn.commit_delay = if hot.commit_delay == 0 {
        CommitDelay::Off
    } else {
        let (micros, minimum, me) = (hot.commit_delay, hot.commit_siblings, state.lock_owner);
        // Snapshot the database list outside WAL locks. Count XIDs later,
        // once we know which backend actually flushes the group.
        let mut dbs = Vec::new();
        if minimum != 0 {
            dbs = state.cluster.opened_databases();
            if dbs.is_empty() {
                dbs.push(state.db.clone()); // Embedded session.
            }
        }
        CommitDelay::Session(Box::new(move || {
            if crate::txn::Database::enough_siblings(&dbs, me, minimum) { micros } else { 0 }
        }))
    };
}

/// Whether `stmt` may be a superuser's change of a system catalog, which has its own ways at the Execute
/// (`ddl::catalog_dml_query` and the like).
fn changes_a_catalog(stmt: &Node) -> bool {
    let table = match inner(stmt) {
        Some(NodeEnum::InsertStmt(s)) => s.relation.as_ref(),
        Some(NodeEnum::UpdateStmt(s)) => s.relation.as_ref(),
        Some(NodeEnum::DeleteStmt(s)) => s.relation.as_ref(),
        Some(NodeEnum::MergeStmt(s)) => s.relation.as_ref(),
        _ => None,
    };
    table.is_some_and(|t| t.relname.starts_with("pg_"))
}

/// A Bind's plan, and how long planning it took (when pg_stat_statements tracks that).
type BindPlan = (Arc<BoundQuery>, std::time::Duration);

/// A bound portal (extended protocol), run on Execute; rows beyond `max_rows` wait here.
pub struct Portal {
    pub stmt: Arc<Prepared>,
    pub params: Vec<Value>,
    pub result_formats: Vec<i16>,
    /// A result format code that's neither text (0) nor binary (1): the first row sent
    /// fails (`unsupported_format`).
    pub bad_format: Option<i16>,
    run: PortalRun,
    pub cols: Option<Arc<[OutCol]>>,
    /// A SELECT suspended after an Execute's row count: its executor, which the next
    /// Execute runs on (PORTAL_ONE_SELECT runs as its rows are asked for). (Boxed: a portal
    /// moves into and out of `portals` with every Bind and Execute.)
    lazy: Option<Box<cursor::Lazy>>,
    /// The plan the Bind made (GetCachedPlan), when it planned: the Execute runs it.
    planned: Option<BindPlan>,
    /// The settings it was bound under, kept once another statement runs before its Execute, which may change them.
    /// (`Session::hold_settings`)
    settings: Option<Arc<settings::Settings>>,
    /// The catalog its plan was bound over: whether what the plan uses has changed since (`plandeps::runs_as_bound`).
    catalog: Option<Arc<crate::catalog::Catalog>>,
    /// That one's version, for the parts it is run in after the first (`SessionState::bodies_anew`).
    over: Option<u64>,
    /// `SessionState::knew` of those.
    knew: Option<Arc<crate::catalog::Catalog>>,
    /// A SELECT not run yet, READ COMMITTED: the snapshot it reads by, its Bind's (`TxnState::bind_snapshot`).
    snapshot: Option<(u64, u64)>,
    /// A SELECT, whether it has run or not (`SessionState::portal_reads`).
    reads: Option<Arc<BoundQuery>>,
    /// The savepoint level it was bound at, as a cursor's (`Cursor::subxact`).
    subxact: usize,
}

/// The session's bound portals: the unnamed one in a slot of its own (each Bind naming no
/// portal replaces it, and Execute takes it out for its run and puts it back), the named
/// ones by name.
#[derive(Default)]
pub struct Portals {
    unnamed: Option<Portal>,
    named: hashbrown::HashMap<String, Portal>,
}

impl Portals {
    pub fn get(&self, name: &str) -> Option<&Portal> {
        match name.is_empty() {
            true => self.unnamed.as_ref(),
            false => self.named.get(name),
        }
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Portal> {
        match name.is_empty() {
            true => self.unnamed.as_mut(),
            false => self.named.get_mut(name),
        }
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn remove(&mut self, name: &str) -> Option<Portal> {
        match name.is_empty() {
            true => self.unnamed.take(),
            false => self.named.remove(name),
        }
    }

    pub fn insert(&mut self, name: String, p: Portal) -> Option<Portal> {
        match name.is_empty() {
            true => self.unnamed.replace(p),
            false => self.named.insert(name, p),
        }
    }

    pub fn clear(&mut self) {
        self.unnamed = None;
        self.named.clear();
    }

    /// Those bound at savepoint level `depth` or below it go.
    fn roll_back_to(&mut self, depth: usize) {
        self.unnamed.take_if(|p| p.subxact >= depth);
        self.named.retain(|_, p| p.subxact < depth);
    }

    /// The levels past `depth` are released: their portals are its.
    fn release_to(&mut self, depth: usize) {
        for p in self.unnamed.iter_mut().chain(self.named.values_mut()) {
            p.subxact = p.subxact.min(depth);
        }
    }

    /// Whether a SELECT is bound and waits for its Execute (`Portal::snapshot`).
    fn waits(&self) -> bool {
        self.unnamed.as_ref().is_some_and(|p| p.snapshot.is_some()) || !self.named.is_empty() && self.named.values().any(|p| p.snapshot.is_some())
    }

    /// Whether one has a plan and waits for its Execute without the settings it was bound under (`Portal::settings`).
    fn unsettled(&self) -> bool {
        let due = |p: &Portal| p.planned.is_some() && p.settings.is_none();
        self.unnamed.as_ref().is_some_and(due) || !self.named.is_empty() && self.named.values().any(due)
    }

    /// Whether one is a SELECT (`Portal::reads`).
    fn some_read(&self) -> bool {
        self.unnamed.as_ref().is_some_and(|p| p.reads.is_some()) || !self.named.is_empty() && self.named.values().any(|p| p.reads.is_some())
    }

    pub fn values(&self) -> impl Iterator<Item = &Portal> {
        self.unnamed.iter().chain(self.named.values())
    }

    /// The portals' names, the unnamed one's ("") first.
    pub fn names(&self) -> Vec<String> {
        self.unnamed.iter().map(|_| String::new()).chain(self.named.keys().cloned()).collect()
    }
}

impl std::ops::Index<&String> for Portals {
    type Output = Portal;

    fn index(&self, name: &String) -> &Portal {
        self.get(name).expect("a portal")
    }
}

/// How far a portal's statement has run (its PortalStatus, and the rows PortalRun holds).
enum PortalRun {
    /// Not run yet: the next Execute runs it.
    Ready,
    /// Run to its end, its rows handed out by the Executes (PortalRunSelect): a SELECT's
    /// (PORTAL_ONE_SELECT) or the holdStore FillPortalStore filled with a RETURNING's or a
    /// utility's rows (PORTAL_ONE_RETURNING, PORTAL_ONE_MOD_WITH, PORTAL_UTIL_SELECT), which
    /// runs on the first Execute whatever its row count. `rows`: those not handed out yet;
    /// `tag`: the CommandComplete tag without its row count ("INSERT 0", "SELECT", "SHOW"),
    /// `counted` when it shows one; `at_end`: an Execute found no more rows (atEnd).
    Held { rows: VecDeque<Row>, tag: String, counted: bool, at_end: bool },
    /// A statement that returns no rows ran (PORTAL_MULTI_QUERY: MarkPortalDone), or its run
    /// failed (PORTAL_FAILED): it can't run again (seen once a savepoint's rollback has
    /// left the transaction usable).
    Done,
}

impl PortalRun {
    /// Run to its end with `rows` and the tag the statement returned.
    fn held(rows: VecDeque<Row>, tag: &str, at_end: bool) -> PortalRun {
        let (tag, counted) = match tag.rsplit_once(' ') {
            Some((verb, n)) if n.parse::<u64>().is_ok() => (verb.to_string(), true),
            _ => (tag.to_string(), false),
        };
        PortalRun::Held { rows, tag, counted, at_end }
    }

    /// An Execute on held rows (PortalRunSelect forward): the next `max_rows` (0: all of
    /// them), the tag, and whether the portal is suspended. Suspended when the row count was
    /// reached, even by the last row (PortalRun doesn't look ahead); at its end every Execute
    /// completes with no rows.
    fn fetch(&mut self, max_rows: usize) -> Option<(Vec<Row>, String, bool)> {
        let PortalRun::Held { rows, tag, counted, at_end } = self else {
            return None;
        };
        let out: Vec<Row> = if *at_end {
            Vec::new()
        } else {
            let n = if max_rows == 0 { rows.len() } else { max_rows.min(rows.len()) };
            rows.drain(..n).collect()
        };
        if max_rows == 0 || out.len() < max_rows {
            *at_end = true;
        }
        let tag = if *counted { format!("{tag} {}", out.len()) } else { tag.clone() };
        Some((out, tag, !*at_end))
    }
}

pub struct Session {
    pub state: SessionState,
    /// The command running, as the server log's %i shows it (set for every message: a
    /// static tag, not a copy).
    pub log_tag: std::cell::RefCell<std::borrow::Cow<'static, str>>,
    /// The backend is exiting (its log lines have no virtual transaction id).
    pub log_exiting: std::cell::Cell<bool>,
    txn: Option<RefCell<Txn>>,
    status: TxnStatus,
    /// The open transaction was started implicitly (no BEGIN) and ends with the batch.
    implicit: bool,
    /// BEGIN / SET TRANSACTION options for a transaction not started yet.
    txn_opts: Option<(Isolation, bool)>,
    txn_time: i64,
    /// statement_timestamp(): when the client message being run came (PostgreSQL's
    /// SetCurrentStatementStartTimestamp at each Query, Parse, Bind, Execute and fastpath
    /// call, `message_starts`), read once and shared by pg_stat_activity's query_start, the
    /// statements' contexts and a transaction the message starts. 0: no message yet. A
    /// session run through the embedding API reads it once for each call that runs or binds a
    /// statement instead (`api_starts`).
    stmt_start: std::cell::Cell<i64>,
    /// A client's messages time the session's statements (`message_starts` ran): the embedding
    /// API's calls leave the time alone.
    timed_by_messages: std::cell::Cell<bool>,
    /// When the first message since the last transaction ended came (start_xact_command's
    /// StartTransaction, whose start is that message's statement timestamp): the start of
    /// the transaction `ensure_txn` or BEGIN opens (now(), xact_start), however many
    /// messages later it does.
    xact_from: std::cell::Cell<Option<i64>>,
    /// The statement timestamp of the message whose transaction's end last touched the
    /// database (`finish_txn`).
    touched: std::cell::Cell<i64>,
    /// (Looked up by name at every Bind and Execute: hashed with hashbrown's hasher, not
    /// SipHash.)
    pub prepared: hashbrown::HashMap<String, Arc<Prepared>>,
    /// Named prepared statements: (statement text, prepare time, from SQL PREPARE).
    prepared_meta: hashbrown::HashMap<String, (String, i64, bool)>,
    /// Whether `state.prepared_list` names the statements `prepared` has (`sync_lists`);
    /// whatever adds or drops one sets it false.
    prepared_listed: bool,
    /// Plans of simple queries kept by template (`litplan`).
    lit_plans: litplan::LitPlans,
    /// Extended-protocol statements' bindings by text (`litplan::ParamPlans`).
    param_plans: litplan::ParamPlans,
    /// The analysis of the statement a Parse last bound, when it plans again alone
    /// (`litplan::analyzed_bound`).
    last_unplanned: Option<Arc<crate::sql::binder::Analyzed>>,
    pub portals: Portals,
    pub cancel: Arc<AtomicBool>,
    /// The server's loop clears `cancel` when it waits for the client (else a transaction's
    /// start does: an embedded caller's cancel ends with the statement it meant).
    pub reads_clear_cancel: bool,
    /// The running statement's timeout is armed (`exec::arm_statement_timeout`): it runs from when
    /// it started, across everything it does. Each statement of a query string and each extended-protocol message starts it afresh.
    waits_armed: bool,
    /// The catalog version in which the session's temporary schema was found empty as it began (`own_schema_is_empty`).
    temp_empty_at: Option<u64>,
    /// Its notification listener (`listener`).
    listener: std::cell::OnceCell<crate::notify::ListenerHandle>,
    /// NOTICE / WARNING messages for the client.
    pub notices: Vec<Error>,
    /// LISTEN channels.
    /// Binding infers `$n` parameter types (Parse, PREPARE, EXPLAIN GENERIC_PLAN); otherwise a
    /// statement run without parameters can't reference any.
    infer_params: bool,
    /// Binding a statement only analyzed (Parse, PREPARE, Describe): immutable PL/pgSQL
    /// calls over constants stay calls (`Binder::defer_procs`) until it is planned.
    defer_procs: bool,
    /// Running a simple query of several statements (an implicit transaction block).
    multi_stmt: bool,
    /// An Execute completed since the last Sync (XACT_FLAGS_PIPELINING): what follows in
    /// the pipeline is in an implicit transaction block.
    pipelining: bool,
    /// The Execute just run ended the transaction (`note_executed`).
    exec_ended_txn: bool,
    /// An Execute ran since the last Sync: the extended protocol's transaction is open
    /// (start_xact_command) until the Sync ends it, or an error aborts it.
    extended: bool,
    /// The statement's generic binding failed the last `describe` (an error planning would
    /// raise, which analysis doesn't): a Bind plans it then (`bind_inner`).
    generic_failed: bool,
    /// How often a prepared statement's binding stayed over a change of the catalog.
    passed_over: u64,
    /// The plan a portal's Bind made, for the `run_query` of its Execute.
    portal_plan: Option<BindPlan>,
    /// `Portal::settings` of the portal that runs.
    portal_settings: Option<Arc<settings::Settings>>,
    /// Its `Portal::catalog`.
    portal_catalog: Option<Arc<crate::catalog::Catalog>>,
    /// Its `Portal::snapshot`.
    portal_snapshot: Option<(u64, u64)>,
    /// What a chain gave the block's transaction (isolation, read-only, deferrable), set
    /// directly rather than as its settings, so an abort keeps it; None: the defaults (a BEGIN's
    /// block, whose options an abort undoes).
    chain_base: Option<(Isolation, bool, bool)>,
    /// The failed block's error came outside any savepoint: its transaction's own settings
    /// went back (AbortTransaction), not only a subtransaction's.
    top_aborted: bool,
    /// The query string of the statements being run (pg_cursors / pg_prepared_statements
    /// show it whole).
    source: String,
    /// Transaction commands a simple query sent as text (BEGIN, COMMIT), parsed once
    /// (`Session::parse`): their trees depend on nothing but the text.
    txn_cmds: Vec<(Box<str>, Arc<Prepared>)>,
    /// transaction_read_only as each open savepoint started (a subtransaction's change
    /// ends with it: CommitSubTransaction / AbortSubTransaction restore XactReadOnly).
    ro_stack: Vec<bool>,
    /// Where a top-level SELECT's rows (and COPY TO STDOUT's data, when it takes it) go as
    /// the executor makes them, instead of into its `QueryResult` (`sink`).
    pub row_sink: Option<Box<dyn RowSink>>,
    /// Some(rows): the last statement handed its rows to `row_sink` (`begin` was called);
    /// its `QueryResult` has none.
    pub sent: Option<usize>,
    /// pg_stat_statements: the top-level statement running, and the parallel workers its
    /// plan used.
    pgss_tracked: Option<pgss::Tracked>,
    /// The next `run_query` runs a SQL EXECUTE's plan (`execute_stmt`).
    sql_execute: bool,
    /// The snapshot a utility statement was given (PortalRunUtility) before it locked what else its
    /// query reads: the contexts it goes on in read under it.
    utility_snapshot: Option<crate::txn::UtilitySnapshot>,
    /// The lock manager's fast-path slot of this backend (`LockManager::fast_slot`), found
    /// once: it lasts as long as the session's state (`SessionState`'s drop ends it).
    fast_slot: Option<Option<Arc<crate::txn::locks::FastSlot>>>,
    /// This backend's slots for its transactions' snapshot pins and xmins
    /// (`Store::pin_slot`, `Xids::xmin_slot`), made once.
    pin_slot: Option<Arc<crate::storage::PinSlot>>,
    xmin_slot: Option<Arc<crate::txn::xids::XminSlot>>,
    /// The catalog versions its transactions took back.
    undone: Arc<crate::sql::binder::perms::Undone>,
    /// Time the tracked statement spent that pg_stat_statements doesn't count
    /// (`finish_txn_untimed`).
    pgss_untimed: std::time::Duration,
    pgss_workers: i64,
    /// A COPY FROM STDIN waiting for its data, to be counted when it ends.
    pgss_copy: Option<pgss::Tracked>,
    /// An Execute's row count for the portal's SELECT `run_query` runs next (0: all of it).
    fetch_limit: usize,
    /// The executor of the SELECT `run_query` stopped after `fetch_limit` rows.
    suspended: Option<Box<cursor::Lazy>>,
    /// Executor trees prepared statements' plans ran to their ends, the latest last
    /// (`KeptTree`).
    kept: Vec<KeptTree>,
    /// A custom plan whose scan was chosen again (`Analyzed::rechosen`), with the plan of
    /// the same statement it was made after: that one's kept tree takes it (`Node::adopt`).
    rechosen_after: Option<(Arc<Plan>, Arc<Plan>)>,
}

/// An executor tree a statement's plan ran to its end, for the plan's next execution to
/// restart rather than open again (`exec::collect_kept`, `Node::restart`), while the
/// plan, the catalog and the settings are the ones it was opened under.
struct KeptTree {
    plan: Arc<Plan>,
    version: u64,
    settings: u64,
    node: crate::exec::BoxNode,
}

/// How many trees a session keeps (its prepared statements run most often).
const KEPT_TREES: usize = 8;

impl Session {
    /// Login checks (CONNECT, connection limits, VALID UNTIL) and the role's/database's default
    /// settings. `others` is how many other sessions the role has open; `db_limit` the
    /// database's datconnlimit and how many other sessions it has.
    pub fn login(&self, dbname: &str, others: usize, db_limit: Option<(i32, usize)>) -> Result<()> {
        // Sessions that just ended may still be dropping their temporary objects.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.state.db.temp_cleanups.load(Ordering::SeqCst) > 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let cat = self.state.db.catalog();
        let Some(role) = cat.role_by_name(&self.state.user) else {
            return Ok(());
        };
        if !role.superuser {
            let db_owner = self.state.db_owner(&cat);
            let oid = self
                .state
                .cluster
                .databases()
                .into_iter()
                .find(|d| d.1 == dbname)
                .map(|d| d.0);
            if let Some(oid) = oid {
                let (p, _) = cat.obj_mask(
                    crate::catalog::acl::ObjKind::Database,
                    oid,
                    role.oid,
                    db_owner,
                );
                if p & crate::catalog::acl::CONNECT == 0 {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!("permission denied for database \"{dbname}\""),
                    )
                    .detail("User does not have CONNECT privilege.")
                    .fatal());
                }
            }
            // CheckMyDatabase: CountDBConnections (this one included) > datconnlimit.
            if let Some((limit, n)) = db_limit
                && limit >= 0
                && n >= limit as usize
            {
                return Err(Error::new(
                    code::TOO_MANY_CONNECTIONS,
                    format!("too many connections for database \"{dbname}\""),
                )
                .fatal());
            }
            if role.conn_limit >= 0 && others >= role.conn_limit as usize {
                return Err(Error::new(
                    code::TOO_MANY_CONNECTIONS,
                    format!("too many connections for role \"{}\"", role.name),
                )
                .fatal());
            }
        }
        // (process_settings: the most specific first, which one less so doesn't override.)
        let mut set: Vec<String> = Vec::new();
        for (r, d) in [
            (role.oid, Some(dbname)),
            (role.oid, None),
            (0, Some(dbname)),
            (0, None),
        ] {
            let Some(e) = cat.role_settings.iter().find(|e| e.role == r && e.database.as_deref() == d) else { continue };
            for (k, v) in &e.settings {
                let known = set.iter().any(|n| n.eq_ignore_ascii_case(k));
                let state = &self.state;
                // (Whoever stored it was allowed to; whom it makes the session is asked again.)
                let done = match identity::Identity::named(k) {
                    Some(i) => state.allow(&cat, i, Some(v), false).map(|a| {
                        if !known {
                            state.settings.borrow_mut().act_as(a, settings::ActAs::Default);
                        }
                    }),
                    None if known => Ok(()),
                    None => state.settings.borrow_mut().set_default(k, v, true),
                };
                match done {
                    Ok(()) => set.push(k.clone()),
                    Err(e) => settings::note_later(e.at_severity(crate::error::Severity::Warning)),
                }
            }
        }
        Ok(())
    }

    pub fn new(state: SessionState) -> Session {
        state.db.sessions.fetch_add(1, Ordering::SeqCst);
        Session {
            state,
            log_tag: Default::default(),
            log_exiting: std::cell::Cell::new(false),
            txn: None,
            status: TxnStatus::Idle,
            implicit: false,
            txn_opts: None,
            txn_time: 0,
            stmt_start: std::cell::Cell::new(0),
            timed_by_messages: std::cell::Cell::new(false),
            xact_from: std::cell::Cell::new(None),
            touched: std::cell::Cell::new(0),
            prepared: Default::default(),
            prepared_meta: Default::default(),
            prepared_listed: false,
            lit_plans: Default::default(),
            param_plans: Default::default(),
            last_unplanned: None,
            portals: Default::default(),
            cancel: Arc::new(AtomicBool::new(false)),
            reads_clear_cancel: false,
            waits_armed: false,
            temp_empty_at: None,
            listener: std::cell::OnceCell::new(),
            notices: Vec::new(),
            infer_params: false,
            defer_procs: false,
            multi_stmt: false,
            pipelining: false,
            exec_ended_txn: false,
            extended: false,
            generic_failed: false,
            passed_over: 0,
            portal_plan: None,
            portal_settings: None,
            portal_catalog: None,
            portal_snapshot: None,
            chain_base: None,
            top_aborted: false,
            ro_stack: Vec::new(),
            source: String::new(),
            txn_cmds: Vec::new(),
            row_sink: None,
            sent: None,
            pgss_tracked: None,
            sql_execute: false,
            utility_snapshot: None,
            fast_slot: None,
            pin_slot: None,
            xmin_slot: None,
            undone: Default::default(),
            pgss_untimed: Default::default(),
            pgss_workers: 0,
            pgss_copy: None,
            fetch_limit: 0,
            suspended: None,
            kept: Vec::new(),
            rechosen_after: None,
        }
    }

    /// A notice or warning the session itself raises: to the client now when it streams
    /// them (after what was collected before), else collected; through client_min_messages.
    pub(crate) fn raise_notice(&mut self, e: Error) {
        if !settings::notice_wanted(&self.state.settings.borrow(), e.severity) {
            return;
        }
        if self.state.notice_hold.get() == 0 && crate::exec::notices_stream() {
            let queued = std::mem::take(&mut self.notices);
            let mut it = queued.into_iter();
            while let Some(q) = it.next() {
                if !self.state.stream_notice(&q) {
                    self.notices.push(q);
                    self.notices.extend(it);
                    self.notices.push(e);
                    return;
                }
            }
        }
        if !self.state.stream_notice(&e) {
            self.notices.push(e);
        }
    }

    pub fn status(&self) -> TxnStatus {
        self.status
    }

    /// The open transaction's id and the xmin of the snapshot it holds between statements
    /// (a REPEATABLE READ / SERIALIZABLE transaction's), for pg_stat_activity.
    pub fn activity_xids(&self) -> (Option<u64>, Option<u64>) {
        match &self.txn {
            Some(t) => {
                let t = t.borrow();
                let xmin = if t.isolation.txn_snapshot() { t.snapshot_xmin() } else { None };
                // (AbortTransaction ended it: ProcArrayEndTransaction.)
                let ended = self.status == TxnStatus::Failed && self.top_aborted;
                (t.xid_if_assigned().filter(|_| !ended), xmin.filter(|_| !ended))
            }
            None => (None, None),
        }
    }

    /// The session is about to send ReadyForQuery and wait for its client: a READ COMMITTED
    /// transaction's statement snapshot goes, unless a cursor or a suspended portal still
    /// reads with it (their snapshots stay registered, as Postgres's do).
    pub fn note_idle(&self) {
        let Some(t) = &self.txn else { return };
        if self.state.cursors.borrow().is_empty() && self.portals.values().all(|p| p.lazy.is_none() && p.snapshot.is_none()) {
            t.borrow_mut().release_statement_snapshot();
        }
    }

    /// When a session waiting for its client's next query (after ReadyForQuery) times out,
    /// and the FATAL it ends with (ProcessInterrupts' idle timeouts): in a transaction
    /// block, idle_in_transaction_session_timeout or the transaction's transaction_timeout,
    /// whichever comes first; outside one, idle_session_timeout.
    pub fn idle_timeout(&self) -> Option<(std::time::Instant, Error)> {
        let st = self.state.settings.borrow();
        let after = |v: i64| std::time::Instant::now() + std::time::Duration::from_millis(v as u64);
        if self.status == TxnStatus::Idle {
            let v = st.hot().idle_session_timeout;
            return (v > 0).then(|| {
                let e = Error::new(
                    code::IDLE_SESSION_TIMEOUT,
                    "terminating connection due to idle-session timeout",
                );
                (after(v), e.fatal())
            });
        }
        let v = st.hot().idle_in_transaction_timeout;
        let idle = (v > 0).then(|| {
            let e = Error::new(
                code::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
                "terminating connection due to idle-in-transaction timeout",
            );
            (after(v), e.fatal())
        });
        let txn = st.limits().deadline();
        match (idle, txn) {
            (Some((i, e)), Some(d)) if i <= d => Some((i, e)),
            (_, Some(d)) => Some((d, crate::txn::locks::transaction_timeout())),
            (idle, None) => idle,
        }
    }

    /// When a session waiting for a message before the Sync (no ReadyForQuery since the last) times out: with its transaction.
    /// (The session isn't idle: no idle timeout runs.)
    pub fn message_timeout(&self) -> Option<(std::time::Instant, Error)> {
        self.txn.as_ref()?;
        let d = self.state.settings.borrow().limits().deadline()?;
        Some((d, crate::txn::locks::transaction_timeout()))
    }

    /// The open transaction block's transaction (begun if it hasn't yet), None outside a
    /// block: what a walsender's CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use') sets up.
    pub fn block_txn(&mut self) -> Option<&RefCell<Txn>> {
        if self.status == TxnStatus::Idle {
            return None;
        }
        self.ensure_txn();
        self.txn.as_ref()
    }

    /// Whether a CALL or DO now must run atomically (no COMMIT / ROLLBACK inside): in a
    /// transaction block, explicit or of a multi-statement query.
    fn atomic(&self) -> bool {
        self.status != TxnStatus::Idle || self.multi_stmt || self.pipelining
    }

    /// PreventInTransactionBlock: in an explicit block, the implicit block of a
    /// multi-statement query, or an implicit transaction that wrote.
    fn in_block(&self) -> bool {
        self.status != TxnStatus::Idle
            || self.multi_stmt
            || self.pipelining
            || self.implicit && self.txn.as_ref().is_some_and(|t| t.borrow().has_writes())
    }

    /// Whether a transaction is open around the running statement, whose abort undoes what
    /// it SETs: an explicit block, an implicit transaction already begun, the implicit block
    /// of a multi-statement query (which PostgreSQL's first statement opens, however little
    /// it needs one), or the extended protocol's (Execute to Sync).
    pub(crate) fn guc_in_txn(&self) -> bool {
        self.status != TxnStatus::Idle
            || self.txn.is_some()
            || self.multi_stmt
            || self.pipelining
            || self.extended
    }

    /// An Execute message completed (exec_execute_message's XACT_FLAGS_PIPELINING).
    /// (One that ended the transaction leaves a new one's first statement next.)
    pub fn note_executed(&mut self) {
        self.pipelining = !std::mem::take(&mut self.exec_ended_txn);
    }

    /// Statements of one simple-query message run in one implicit transaction block.
    pub fn set_batch_len(&mut self, n: usize) {
        self.multi_stmt = n > 1;
    }

    /// Deliver notifications to this session's client through `sink` while it is idle.
    pub fn attach_notifications(&self, sink: crate::notify::Sink) {
        self.state.db.notify.attach(self.state.pid, sink);
    }

    /// Notifications received and not yet delivered. (Through the session's own listener:
    /// at every ReadyForQuery, so not under the lock of the hub every session shares.)
    pub fn take_notifications(&self) -> Vec<crate::notify::Notification> {
        self.listener().map(crate::notify::ListenerHandle::take).unwrap_or_default()
    }

    /// The client is waiting: deliver notifications directly (outside a transaction block).
    pub fn notifications_idle(&self) {
        if self.status == TxnStatus::Idle
            && let Some(l) = self.listener()
        {
            l.idle();
        }
    }

    /// Handling a client message: hold notifications.
    pub fn notifications_busy(&self) {
        if let Some(l) = self.listener() {
            l.busy();
        }
    }

    /// This session's notification listener, found in the hub once it has one.
    fn listener(&self) -> Option<&crate::notify::ListenerHandle> {
        if self.listener.get().is_none()
            && let Some(l) = self.state.db.notify.handle(self.state.pid)
        {
            let _ = self.listener.set(l);
        }
        self.listener.get()
    }

    pub(crate) fn now() -> i64 {
        Clock::system().now
    }

    /// A client message starts (Query, Parse, Bind, Execute, a fastpath call): the clock
    /// read once for it (`stmt_start`), and, when no transaction is open, for the one it
    /// starts (`xact_from`). Returns it.
    pub fn message_starts(&self) -> i64 {
        self.timed_by_messages.set(true);
        self.starts_at()
    }

    /// A call of the embedding API that runs or binds a statement, in a session no client
    /// message times: the clock read once for it, as for a message (the statement's
    /// timestamp, the transaction it starts, the database's last use), not by each reader.
    /// Returns whether it did (`api_ends` then).
    fn api_starts(&self) -> bool {
        let api = !self.timed_by_messages.get();
        if api {
            self.starts_at();
        }
        api
    }

    /// The end of a call `api_starts` timed, as of a message (finish_xact_command): outside a
    /// transaction block the transaction it began is over, and what runs outside such a call
    /// reads the clock itself again.
    fn api_ends(&self, api: bool) {
        if api {
            self.stmt_start.set(0);
            if self.txn.is_none() && self.status == TxnStatus::Idle {
                self.xact_from.set(None);
            }
        }
    }

    fn starts_at(&self) -> i64 {
        let now = Self::now();
        self.stmt_start.set(now);
        if self.txn.is_none() && self.status == TxnStatus::Idle && self.xact_from.get().is_none() {
            self.xact_from.set(Some(now));
        }
        now
    }

    /// statement_timestamp(): the message's (`message_starts`), or the clock's now.
    pub(crate) fn statement_time(&self) -> i64 {
        match self.stmt_start.get() {
            0 => Self::now(),
            t => t,
        }
    }

    /// The start of a transaction opened now (StartTransaction: the statement timestamp of
    /// the message that began it).
    fn txn_start_time(&self) -> i64 {
        self.xact_from.take().unwrap_or_else(|| self.statement_time())
    }

    fn default_txn_opts(&self) -> (Isolation, bool) {
        default_txn_opts(&self.state)
    }

    /// Make sure a transaction is open (implicitly, outside BEGIN).
    fn ensure_txn(&mut self) {
        if self.txn.is_some() {
            return;
        }
        if self.status == TxnStatus::Idle {
            self.implicit = true;
            self.txn_time = self.txn_start_time();
        }
        let (iso, ro) = self
            .txn_opts
            .take()
            .unwrap_or_else(|| self.default_txn_opts());
        if !self.reads_clear_cancel {
            self.cancel.store(false, Ordering::Relaxed);
        }
        let pins = self.pin_slot.get_or_insert_with(|| self.state.db.store.pin_slot()).clone();
        let xmins = self.xmin_slot.get_or_insert_with(|| self.state.db.xids().xmin_slot()).clone();
        let mut txn = self.state.db.begin_in(iso, ro, self.cancel.clone(), Some(pins), Some(xmins));
        txn.undone = self.undone.clone();
        txn.lock_peer = Some(self.state.lock_owner);
        let (db, owner) = (&self.state.db, self.state.lock_owner);
        txn.use_fast_slot(self.fast_slot.get_or_insert_with(|| db.locks.fast_slot(owner)).clone());
        txn.vxid = self.state.proc.begin();
        txn.backend_proc = Some(self.state.proc.clone());
        self.state.proc.set_owner(txn.id);
        self.state.temp_used.set(false);
        // (A block's run since its BEGIN, before anything needed its transaction.)
        let block = self.status != TxnStatus::Idle;
        txn.limits = if block { self.state.settings.borrow().limits() } else { self.state.settings.borrow_mut().start_limits() };
        txn_settings(&self.state, iso, ro);
        if self.status == TxnStatus::Idle {
            default_deferrable(&self.state);
        }
        self.txn = Some(RefCell::new(txn));
    }

    /// `finish_txn` for COMMIT / ROLLBACK, which PostgreSQL runs after the statement
    /// (finish_xact_command): pg_stat_statements' time for the statement leaves it out.
    fn finish_txn_untimed(&mut self, commit: bool) -> Result<()> {
        let started = std::time::Instant::now();
        let r = self.finish_txn(commit);
        self.pgss_untimed += started.elapsed();
        r
    }

    /// End the current transaction.
    fn finish_txn(&mut self, commit: bool) -> Result<()> {
        // (The rows a CLUSTER held for the commit, `Txn::RewriteView`.)
        if commit
            && self.txn.as_ref().is_some_and(|t| t.borrow().has_rewrite_views())
            && let Err(e) = self.with_ctx(&[], |ctx| crate::session::ddl::apply_rewrite_views(ctx, None))
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        if commit
            && self.txn.as_ref().is_some_and(|t| {
                !t.borrow().deferred.is_empty() || !t.borrow().deferred_triggers.is_empty()
            })
            && let Err(e) = self.with_ctx(&[], |ctx| {
                crate::exec::trigger::fire_deferred(ctx, None, false)?;
                crate::exec::dml::check_deferred(ctx, None, false)
            })
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // Holdable cursors run into a store before the transaction commits (failing, it
        // rolls back).
        if commit
            && self.txn.is_some()
            && crate::session::cursor::any_to_persist(&self.state, true)
            && let Err(e) =
                self.with_ctx(&[], |ctx| crate::session::cursor::persist_for_commit(ctx, true))
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        if commit && let Err(e) = (|| {
            let names = self.portals.names();
            for name in names {
                self.close_portal(&name)?;
            }
            let names: Vec<_> = self.state.cursors.borrow().iter()
                .filter(|(_, c)| !c.hold).map(|(n, _)| n.clone()).collect();
            for name in names {
                self.close_portal(&name)?;
            }
            Ok::<(), Error>(())
        })() {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // ON COMMIT DELETE ROWS / DROP of temporary tables (PreCommit_on_commit_actions), after the
        // cursors that read them are held or closed (PreCommit_Portals): the COMMIT failed beside one that was open.
        if commit
            && self.txn.is_some()
            && !self.state.on_commit.borrow().is_empty()
            && let Err(e) = self.run_on_commit_actions()
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        // (What it raised couldn't be sent, and nothing looked since: the interrupt PostgreSQL takes at the send.)
        if commit
            && self.txn.is_some()
            && let Some(end) = crate::exec::client_end().filter(|e| e.unsent)
        {
            let _ = self.finish_txn(false);
            return Err(end.error);
        }
        // XACT_EVENT_PRE_COMMIT: postgres_fdw's remote transactions commit first (a failure
        // aborts the local one).
        if commit
            && self.txn.is_some()
            && let Err(e) = crate::ext::postgres_fdw::connection::pre_commit(&self.state)
        {
            let _ = self.finish_txn(false);
            return Err(e);
        }
        if !commit {
            crate::ext::postgres_fdw::connection::abort(&self.state);
        }
        let txn = self.txn.take();
        self.state.proc.end();
        self.implicit = false;
        self.status = TxnStatus::Idle;
        self.txn_opts = None;
        // The portals go with their transaction, whichever way it ends.
        self.portals.clear();
        crate::session::cursor::end_transaction(&self.state, commit, false);
        let mut stats = crate::exec::pgstat::XactStats::default();
        let had_txn = txn.is_some();
        let r = match txn {
            Some(t) if commit => {
                let mut t = t.into_inner();
                let notes = std::mem::take(&mut t.notifies);
                stats = std::mem::take(&mut t.pgstat);
                let origin = crate::repl::origin::before_commit(&self.state, &mut t);
                let stamp = crate::repl::commit_ts::before_commit(&self.state, &mut t);
                commit_settings(&self.state, &mut t);
                let r = self.state.cluster.commit(t).map(|_| ());
                if let (Ok(()), Some(o)) = (&r, origin) {
                    crate::repl::origin::after_commit(&self.state, o);
                }
                if let (Ok(()), Some(s)) = (&r, stamp) {
                    crate::repl::commit_ts::after_commit(&self.state, s);
                }
                committed_notify(&self.state, r.is_ok(), &notes);
                r
            }
            Some(t) => {
                let mut t = t.into_inner();
                stats = std::mem::take(&mut t.pgstat);
                t.rollback();
                committed_notify(&self.state, false, &[]);
                Ok(())
            }
            None => {
                committed_notify(&self.state, false, &[]);
                Ok(())
            }
        };
        if had_txn {
            crate::exec::pgstat::end_xact(
                &self.state,
                stats,
                commit && r.is_ok(),
                &self.state.db.catalog(),
            );
        }
        self.state
            .settings
            .borrow_mut()
            .end_transaction(commit && r.is_ok());
        crate::exec::pgstat::clear_snapshot(&self.state);
        // (`Database::touch` keeps the last use to a millisecond: not read again for the
        // transactions of messages less than one apart. A database with a session is never
        // idle, and the session's end touches it.)
        let at = self.stmt_start.get();
        if at == 0 || at - self.touched.get() >= 1000 {
            self.touched.set(at);
            self.state.db.touch();
        }
        r
    }

    /// Empty or drop the temporary tables registered with ON COMMIT actions
    /// (PreCommit_on_commit_actions): all the DELETE ROWS ones at once, then the DROP ones,
    /// cascading and quietly.
    fn run_on_commit_actions(&mut self) -> Result<()> {
        let actions = self.state.on_commit.borrow().clone();
        let cat = self.txn.as_ref().unwrap().borrow().catalog();
        let name = |t: &crate::catalog::Table| {
            format!(
                "{}.{}",
                crate::catalog::quote_ident(cat.schema_name(t.schema)),
                crate::catalog::quote_ident(&t.name)
            )
        };
        let live: Vec<(u32, bool)> = actions
            .into_iter()
            .filter(|(oid, _)| cat.tables.contains_key(oid))
            .collect();
        // (Each table's own rows only; partitioned ones have none.)
        let truncate: Vec<String> = live
            .iter()
            .filter(|(_, drop)| !drop)
            .filter_map(|(oid, _)| cat.tables.get(oid))
            .filter(|t| t.partkey.is_none())
            .map(|t| format!("ONLY {}", name(t)))
            .collect();
        let drop: Vec<u32> = live.iter().filter(|(_, drop)| *drop).map(|(oid, _)| *oid).collect();
        *self.state.on_commit.borrow_mut() = live.into_iter().filter(|(_, d)| !d).collect();
        if !truncate.is_empty() {
            let sql = format!("TRUNCATE TABLE {}", truncate.join(", "));
            let parsed = crate::sql::parse::parse(&sql)?;
            let Some(node) = parsed.first().and_then(|s| s.stmt.as_deref()).and_then(inner).cloned() else {
                return Err(crate::error::internal("ON COMMIT DELETE ROWS"));
            };
            // The server does this, whoever the current user is, without notices.
            self.state
                .definer
                .borrow_mut()
                .push(crate::catalog::BOOTSTRAP_SUPERUSER_OID);
            let before = self.notices.len();
            self.state.on_commit_truncating.set(true);
            let held = self.state.notice_hold.replace(self.state.notice_hold.get() + 1);
            // (Also at the end of a read-only transaction: it failed at its COMMIT.)
            let r = self.with_ctx(&[], |ctx| {
                let _writable = ddl::temp::Writable::new(ctx);
                ddl::execute(ctx, &node, "").map(|_| ())
            });
            self.state.notice_hold.set(held);
            self.state.on_commit_truncating.set(false);
            self.notices.truncate(before);
            self.state.definer.borrow_mut().pop();
            r.map_err(|e| {
                if e.message == "cannot truncate a table referenced in a foreign key constraint" {
                    let detail = e
                        .detail
                        .as_deref()
                        .map(|d| d.trim_end_matches('.').to_string())
                        .unwrap_or_default();
                    Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "unsupported ON COMMIT and foreign key combination",
                    )
                    .detail(format!(
                        "{detail}, but they do not have the same ON COMMIT setting."
                    ))
                } else {
                    e
                }
            })?;
        }
        if !drop.is_empty() {
            self.drop_temporary(&TempDrop::OnCommit(drop))?;
        }
        Ok(())
    }

    /// After an engine panic caught around this session's work (the server's `guard`): the
    /// statement failed as after an error, and the session goes on.
    pub fn recover_from_panic(&mut self) {
        self.row_sink = None;
        self.state.clear_running();
        self.set_batch_len(0);
        self.on_error();
        crate::scoped::reset_statement_scratch();
    }

    /// After an error: an explicit block fails; an implicit transaction rolls back.
    pub(crate) fn on_error(&mut self) {
        // (PostgresMain's error recovery: ReplicationSlotRelease, ReplicationSlotCleanup.)
        if let Some(r) = self.state.db.repl() {
            for db in r.slots.backend_exit(self.state.pid) {
                r.slots_changed(db);
            }
        }
        let keep = self.state.commit_on_error.replace(false);
        if self.status == TxnStatus::InBlock || self.status == TxnStatus::Failed {
            // AbortTransaction / AbortSubTransaction: the failing level's settings go back
            // now, not at the ROLLBACK (their ParameterStatus goes with the error).
            if self.status == TxnStatus::InBlock {
                self.state.settings.borrow_mut().abort_level();
                self.state.settings.borrow().limits().stop();
                self.top_aborted = !self.txn.as_ref().is_some_and(|t| t.borrow().in_savepoint());
            }
            let first = self.status == TxnStatus::InBlock;
            self.status = TxnStatus::Failed;
            // (Once: a statement the failed block refuses has taken nothing, and both go over every
            // released subtransaction.)
            if first
                && let Some(t) = &self.txn
                && let Ok(mut t) = t.try_borrow_mut()
            {
                t.end_aborted_ids();
                t.release_aborted_locks();
            }
        } else {
            let _ = self.finish_txn(keep);
        }
    }

    /// End of a simple-query batch or Sync: commit an implicit transaction.
    /// Login event triggers (EventTriggerOnLogin): run in a transaction of their own as the
    /// session starts, when the database has any.
    pub fn run_login_triggers(&mut self) -> Result<()> {
        if self.state.db.catalog().event_triggers.is_empty() {
            return Ok(());
        }
        self.ensure_txn();
        let r = self.with_ctx(&[], ddl::event_trigger::login);
        match r {
            Ok(()) => self.finish_txn(true),
            Err(e) => {
                let _ = self.finish_txn(false);
                Err(e)
            }
        }
    }

    pub fn end_batch(&mut self) -> Result<()> {
        if self.implicit && self.status == TxnStatus::Idle {
            self.finish_txn(true)?;
        } else if self.status == TxnStatus::Idle {
            // Utility-only transactions (such as SET) need statistics cleanup too.
            crate::exec::pgstat::clear_snapshot(&self.state);
            // An implicit block that never needed a transaction of the engine's (SETs, SHOWs)
            // commits what it set; SET TRANSACTION's options were its transaction's.
            self.txn_opts = None;
            self.portals.clear();
            let mut st = self.state.settings.borrow_mut();
            if st.in_transaction() {
                st.end_transaction(true);
            }
        }
        Ok(())
    }

    /// Run `f` with an execution context over the current transaction.
    fn with_ctx<T>(
        &mut self,
        params: &[Value],
        f: impl FnOnce(&ExecCtx) -> Result<T>,
    ) -> Result<T> {
        self.with_ctx_path(params, None, f)
    }

    /// Run `f` as a statement in a transaction of its own (a walsender's row filters).
    pub(crate) fn own_step<T>(&mut self, f: impl FnOnce(&ExecCtx) -> Result<T>) -> Result<T> {
        self.ensure_txn();
        let r = crate::stack::grow(|| self.with_ctx(&[], |ctx| ctx.statement(|| f(ctx))));
        let end = self.finish_txn(r.is_ok());
        r.and_then(|v| end.map(|_| v))
    }

    /// One change of a logical replication apply worker in its open transaction
    /// (begin_replication_step .. end_replication_step): `f` runs as a statement of its own,
    /// with its snapshot and command id, and no SQL text, plan or command tag. An error fails
    /// the transaction.
    pub(crate) fn apply_step<T>(&mut self, f: impl FnOnce(&ExecCtx) -> Result<T>) -> Result<T> {
        let r = crate::stack::grow(|| self.with_ctx(&[], |ctx| ctx.statement(|| f(ctx))));
        if r.is_err() {
            self.on_error();
        }
        r
    }

    /// BEGIN as the apply worker runs it, without a statement: a transaction block with the
    /// session's default options (its transaction starts with the first step).
    pub(crate) fn apply_begin(&mut self) {
        if self.status != TxnStatus::Idle {
            return;
        }
        let opts = self.default_txn_opts();
        default_deferrable(&self.state);
        self.implicit = false;
        self.txn_time = Self::now();
        self.txn_opts = Some(opts);
        self.state.settings.borrow_mut().start_limits();
        self.chain_base = None;
        self.status = TxnStatus::InBlock;
    }

    /// COMMIT as the apply worker runs it: the block's transaction commits (a failed one rolls
    /// back).
    pub(crate) fn apply_commit(&mut self) -> Result<()> {
        let failed = self.status == TxnStatus::Failed;
        crate::stack::grow(|| self.finish_txn(!failed))
    }

    /// `with_ctx`, given the session's search path when the caller has it at hand
    /// (`SessionState::search_path`, after `ensure_txn`).
    fn with_ctx_path<T>(
        &mut self,
        params: &[Value],
        search_path: Option<crate::catalog::names::RawPath>,
        f: impl FnOnce(&ExecCtx) -> Result<T>,
    ) -> Result<T> {
        self.ensure_txn();
        self.sync_lex();
        crate::exec::pgstat::busy(&self.state);
        // (What a panic left half-set in an earlier statement goes.)
        crate::scoped::reset_statement_scratch();
        let txn = self.txn.as_ref().unwrap();
        {
            let mut t = txn.borrow_mut();
            if t.isolation == crate::txn::Isolation::Serializable && t.read_only {
                t.deferrable = self.state.settings.borrow().bool("transaction_deferrable");
            }
            if !std::mem::replace(&mut self.waits_armed, true) {
                crate::exec::arm_statement_timeout(&mut t, &self.state.settings.borrow());
            }
            t.begin_statement(!self.state.no_snapshot.get())?;
            if let Some(s) = &self.utility_snapshot {
                t.read_as_of(s);
            }
            if let Some(b) = self.portal_snapshot {
                t.read_bound(b);
            }
        }
        // (The catalog the statement reads, which `begin_statement` took.)
        crate::sql::binder::note_catalog(&txn.borrow().catalog());
        let search_path = search_path.unwrap_or_else(|| self.state.shared_search_path());
        let ctx = ExecCtx::with_search_path(
            txn,
            &self.state,
            params,
            self.txn_time,
            self.statement_time(),
            search_path,
        );
        let entered = current::enter(&ctx);
        // (What may fail by a comparison said so itself: a DROP goes on, as PostgreSQL's asks for none.)
        let r = crate::catalog::partition::apart(|| f(&ctx));
        drop(entered);
        ctx.take_input_notices();
        self.notices.extend(ctx.notices.borrow_mut().drain(..));
        r
    }

    // ── simple query ──

    /// Make the scanner read strings under this session's settings.
    pub(crate) fn sync_lex(&self) {
        crate::sql::scs::set_opts(self.state.settings.borrow().lex_opts());
    }

    /// Statement text as the client wrote it (its literals as sent, not made standard).
    /// The whole query string statement `p` came in (its own text when that's unknown).
    fn whole_query(&self, p: &Prepared) -> String {
        if self.source.get(p.offset..).is_some_and(|rest| rest.starts_with(p.sql.as_str())) {
            self.source.clone()
        } else {
            self.source_text(&p.sql, p.offset)
        }
    }

    fn source_text(&self, sql: &str, offset: usize) -> String {
        crate::sql::scs::source_of(sql, Some(offset)).unwrap_or_else(|| sql.to_string())
    }

    /// Scanner warnings from parsing a client's query.
    fn take_lex_warnings(&mut self) {
        let ws = crate::sql::scs::take_warnings();
        if !ws.is_empty() {
            let st = self.state.settings.borrow();
            self.notices
                .extend(ws.into_iter().filter(|w| settings::notice_wanted(&st, w.severity)));
        }
    }

    /// Parse a query string into statements.
    pub fn parse(&mut self, sql: &str) -> Result<Vec<Arc<Prepared>>> {
        // (`pg_temp` is this session's while it binds, on a thread another session may
        // have run on: an embedder's Parse / Describe before any execute.)
        crate::catalog::set_session_temp_schema_of(self.state.proc.number());
        self.sync_lex();
        if let Some((_, p)) = self.txn_cmds.iter().find(|(t, _)| **t == *sql) {
            let p = p.clone();
            self.take_lex_warnings();
            // (Into the last statement's buffer: BEGIN and COMMIT come every transaction.)
            self.source.clear();
            self.source.push_str(sql);
            crate::sql::scs::set_source(None);
            return Ok(vec![p]);
        }
        let parsed = crate::sql::parse::parse_live_lazy(sql);
        self.take_lex_warnings();
        let (text, stmts) = parsed?;
        // (Into the last statement's buffer, unless a long one left it big.)
        if self.source.capacity() <= 4096 {
            self.source.clear();
            self.source.push_str(sql);
        } else {
            self.source = sql.to_string();
        }
        crate::sql::scs::set_source(match &text {
            std::borrow::Cow::Owned(t) => Some((t.clone(), sql.to_string())),
            _ => None,
        });
        let prepared = |s: &pg_query::protobuf::RawStmt, stmt: litplan::StmtTree, lit| {
            Arc::new(Prepared {
                sql: crate::sql::parse::stmt_text(&text, s).to_string(),
                offset: crate::sql::parse::stmt_offset(&text, s),
                stmt,
                param_types: Vec::new(),
                bound: Mutex::new(None),
                plans: Default::default(),
                lit,
            })
        };
        let (stmts, lit) = match stmts {
            // (A query read through a template: its tree is made only if something reads
            // it; a plan kept for its template's shape needs none.)
            crate::sql::literals::Stmts::Template(scan, tpl) => {
                let l = Arc::new(litplan::LitStmt { text: sql.into(), scan, tpl, base: 0 });
                if let Some(stmt) = litplan::StmtTree::lazy(l.clone()) {
                    return Ok(vec![prepared(&l.clone().tpl.stmts[0], stmt, Some(l))]);
                }
                let headroom = crate::stack::tree_headroom(sql.len());
                (crate::stack::with_headroom(headroom, || crate::sql::literals::instantiate(&l.tpl, sql, &l.scan)), Some(l))
            }
            crate::sql::literals::Stmts::Trees(t) => (t, None),
            // (A string of several statements, each read as a query of that one statement
            // is: through its template, its plan one kept for the template's shape.)
            crate::sql::literals::Stmts::Pieces(pieces) => {
                let headroom = crate::stack::tree_headroom(sql.len());
                let out = pieces
                    .into_iter()
                    .map(|p| {
                        // (Where the statement stands, for its text and offset.)
                        let (stmt_location, stmt_len) = p.span();
                        let at = pg_query::protobuf::RawStmt { stmt: None, stmt_location, stmt_len };
                        if let crate::sql::literals::Stmts::Template(..) = &p.stmts {
                            let crate::sql::literals::Piece { at: base, end, stmts, .. } = p;
                            let crate::sql::literals::Stmts::Template(scan, tpl) = stmts else { unreachable!() };
                            let l = Arc::new(litplan::LitStmt { text: sql[base..end].into(), scan, tpl, base });
                            if let Some(stmt) = litplan::StmtTree::lazy(l.clone()) {
                                return prepared(&at, stmt, Some(l));
                            }
                            let mut s = crate::stack::with_headroom(headroom, || {
                                crate::sql::literals::instantiate(&l.tpl, &l.text, &l.scan).swap_remove(0)
                            });
                            if base > 0 {
                                crate::sql::nodewalk::shift_raw_stmt(&mut s, base as i32);
                            }
                            let tree = s.stmt.take().map(|n| crate::sql::binder::ast::select_into_as_ctas(&n).unwrap_or(*n));
                            return prepared(&at, tree.into(), None);
                        }
                        let mut s = crate::stack::with_headroom(headroom, || p.tree(sql));
                        let tree = s.stmt.take().map(|n| crate::sql::binder::ast::select_into_as_ctas(&n).unwrap_or(*n));
                        prepared(&at, tree.into(), None)
                    })
                    .collect();
                return Ok(out);
            }
        };
        let mut lit = lit.filter(|_| stmts.len() == 1);
        let out: Vec<Arc<Prepared>> = stmts
            .into_iter()
            .map(|mut s| {
                let tree = s.stmt.take().map(|n| crate::sql::binder::ast::select_into_as_ctas(&n).unwrap_or(*n));
                prepared(&s, tree.into(), lit.take())
            })
            .collect();
        // (Text the scanner reads alike under every setting: letters, spaces and `;`.)
        if let [p] = &out[..]
            && matches!(&text, std::borrow::Cow::Borrowed(_))
            && sql.len() <= 32
            && sql.bytes().all(|b| b.is_ascii_alphabetic() || b == b' ' || b == b';')
            && matches!(p.stmt.shape().and_then(|n| n.node.as_ref()), Some(NodeEnum::TransactionStmt(_)))
        {
            if self.txn_cmds.len() >= 8 {
                self.txn_cmds.remove(0);
            }
            self.txn_cmds.push((sql.into(), p.clone()));
        }
        Ok(out)
    }

    /// Refresh the prepared statements pg_prepared_statements shows, when the set changed
    /// (`prepared_listed`): their plan counts and result types are read as the view is
    /// (`Prepared::listing`), not copied for every statement.
    fn sync_lists(&mut self) {
        if std::mem::replace(&mut self.prepared_listed, true) {
            return;
        }
        let mut pl = self.state.prepared_list.borrow_mut();
        pl.clear();
        for (name, p) in &self.prepared {
            if name.is_empty() {
                continue;
            }
            let (text, at, from_sql) = self
                .prepared_meta
                .get(name)
                .cloned()
                .unwrap_or_else(|| (p.sql.clone(), 0, true));
            pl.push((name.clone(), text, at, from_sql, p.clone()));
        }
        // (A stable order: by name.)
        pl.sort_by(|a, b| a.0.cmp(&b.0));
    }

    /// The catalog this session sees: its open transaction's, else the database's.
    fn visible_catalog(&self) -> Arc<crate::catalog::Catalog> {
        match &self.txn {
            Some(t) => t.borrow().catalog(),
            None => self.state.db.catalog(),
        }
    }

    /// How values are rendered as text for this session (settings plus catalog names).
    pub fn format_ctx(&self) -> crate::types::text::FormatCtx {
        let mut f = self.state.settings.borrow().format_ctx();
        let cat = self.visible_catalog();
        let path = self.state.lookup_path(&cat);
        f.names = Some(Arc::new(crate::catalog::names::CatalogNames::new(cat, path)));
        f
    }

    /// Run one statement of a simple query.
    pub fn execute(&mut self, p: &Arc<Prepared>) -> Result<Outcome> {
        let api = self.api_starts();
        let r = self.execute_here(p);
        self.api_ends(api);
        r
    }

    /// `execute`, timed by the call or message it is part of.
    pub(crate) fn execute_here(&mut self, p: &Arc<Prepared>) -> Result<Outcome> {
        self.waits_armed = false;
        self.execute_with(p, &[], 0)
    }

    /// Convenience for tests and embedding: run a query string, stopping at the first error.
    pub fn query(&mut self, sql: &str) -> Result<Vec<QueryResult>> {
        self.query_copy(sql, &[])
    }

    /// `query`, each SELECT's rows handed to `f` as the executor makes them instead of
    /// collected (`f(cols, None)` first, as each starts: a RowDescription): any result in
    /// bounded memory, the first row as soon as it is made, the rows before an error seen.
    /// Their `QueryResult`s have the command tags and no rows; other statements' rows
    /// (RETURNING, EXECUTE, FETCH, SHOW) are in theirs as with `query`.
    pub fn query_each(
        &mut self,
        sql: &str,
        f: impl FnMut(&[OutCol], Option<Row>) -> Result<()> + 'static,
    ) -> Result<Vec<QueryResult>> {
        self.row_sink = Some(Box::new(sink::FnSink(f)));
        let r = self.query_copy(sql, &[]);
        self.row_sink = None;
        r
    }

    /// `query`, with `copy_data` as the input of a COPY FROM STDIN.
    pub fn query_copy(&mut self, sql: &str, copy_data: &[u8]) -> Result<Vec<QueryResult>> {
        // (Every entry runs with the red zone below it: an embedder's thread may be small.)
        let api = self.api_starts();
        let r = crate::stack::grow(|| self.query_copy_here(sql, copy_data));
        self.api_ends(api);
        r
    }

    /// A reload published new configuration values: take them before the next message, as a
    /// backend's ProcessConfigFile does at SIGHUP.
    pub fn poll_config(&self) {
        if let Some(conf) = self.state.cluster.server_config()
            && conf.generation() != self.state.settings.borrow().file_generation()
        {
            self.state.settings.borrow_mut().adopt_file_layer(conf.loaded());
        }
    }

    fn query_copy_here(&mut self, sql: &str, copy_data: &[u8]) -> Result<Vec<QueryResult>> {
        self.poll_config();
        let stmts = match self.parse(sql) {
            Ok(s) => s,
            Err(e) => {
                self.on_error();
                return Err(e.in_chars(sql));
            }
        };
        let mut out = Vec::new();
        self.set_batch_len(stmts.len());
        let r = self.run_batch(&stmts, copy_data, &mut out, sql);
        self.set_batch_len(0);
        r?;
        Ok(out)
    }

    fn run_batch(
        &mut self,
        stmts: &[Arc<Prepared>],
        copy_data: &[u8],
        out: &mut Vec<QueryResult>,
        sql: &str,
    ) -> Result<()> {
        for s in stmts {
            match self.execute_here(s) {
                Ok(Outcome::Done(r)) => out.push(r),
                Ok(Outcome::CopyIn(c)) => match self.copy_in_finish(c, copy_data) {
                    Ok(r) => out.push(r),
                    Err(e) => {
                        let _ = self.end_batch();
                        return Err(e);
                    }
                },
                // (A row the query or its conversion failed on: the statement's error.)
                Ok(Outcome::CopyOut(c)) if c.error.is_some() => {
                    self.on_error();
                    let _ = self.end_batch();
                    return Err(c.error.unwrap().in_chars(sql));
                }
                Ok(Outcome::CopyOut(c)) => {
                    let mut r = QueryResult::command(c.tag.clone());
                    // (Binary COPY's messages as their bytes.)
                    r.rows = c
                        .data
                        .iter()
                        .map(|d| match c.binary {
                            true => vec![Value::Bytea(d.as_slice().into())],
                            false => vec![Value::Text(String::from_utf8_lossy(d).into())],
                        })
                        .collect();
                    out.push(r);
                    self.notices.extend(c.trailing);
                }
                Err(e) => {
                    let _ = self.end_batch();
                    return Err(e.in_chars(sql));
                }
            }
        }
        self.end_batch()
    }

    /// Run a statement with parameters; `max_rows` is ignored here (portals handle it).
    pub(crate) fn execute_with(
        &mut self,
        p: &Arc<Prepared>,
        params: &[Value],
        max_rows: usize,
    ) -> Result<Outcome> {
        let before = self.notices.len();
        crate::catalog::set_session_temp_schema_of(self.state.proc.number());
        // pg_stat_statements (when preloaded): what runs inside is one level down.
        let tracked = self.pgss_begin(p);
        let mine = tracked.is_some();
        if mine {
            self.pgss_tracked = tracked;
            self.pgss_workers = 0;
        }
        let counted = self.state.cluster.statements().is_some();
        if counted {
            self.state.pgss.borrow_mut().level += 1;
        }
        self.hold_settings();
        // (The portal that runs isn't in `portals`.)
        let others = self.portals.some_read().then(|| {
            let reads = self.portals.values().filter_map(|p| p.reads.clone()).collect();
            self.state.portal_reads.replace(reads)
        });
        let r = self.execute_with_inner(p, params, max_rows);
        if let Some(was) = others {
            self.state.portal_reads.replace(was);
        }
        if counted {
            self.state.pgss.borrow_mut().level -= 1;
        }
        if mine && let Some(t) = self.pgss_tracked.take() {
            self.pgss_end(t, &r);
        }
        // Every message the statement raised goes through client_min_messages.
        if self.notices.len() > before {
            let st = self.state.settings.borrow();
            let mut i = 0;
            self.notices.retain(|n| {
                i += 1;
                i <= before || settings::notice_wanted(&st, n.severity)
            });
        }
        r
    }

    fn execute_with_inner(
        &mut self,
        p: &Arc<Prepared>,
        params: &[Value],
        _max_rows: usize,
    ) -> Result<Outcome> {
        crate::stack::mark();
        // A long statement's trees are walked deep: it runs with the red zone they need.
        let _len = crate::stack::StatementLen::enter(p.sql.len());
        crate::stack::grow(|| self.execute_statement(p, params))
    }

    fn execute_statement(&mut self, p: &Arc<Prepared>, params: &[Value]) -> Result<Outcome> {
        // (The caller holds `p`: its statement is borrowed, not copied.)
        let p = p.clone();
        // A plain query read through a template runs on its template's tree until something
        // needs its own (`StmtTree::shape`): only binding it reads its literals' values
        // (`run_query`). Any other statement runs on its own tree.
        let shape = p.stmt.shape();
        let stmt = match shape.and_then(inner) {
            Some(n) if plain_query(n) => shape,
            _ => p.stmt.as_ref(),
        };
        let Some(stmt) = stmt else {
            return Ok(Outcome::Done(QueryResult::command("")));
        };
        let node = inner(stmt);
        // A failed transaction accepts only its end.
        if self.status == TxnStatus::Failed && !ends_failed_txn(node) {
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ));
        }
        // (No `Database::touch` here: a database with a session is never idle, and the
        // session's transactions and its end touch it.)
        self.sync_lists();
        // Only a SELECT's rows and COPY TO's data go to the sink as they're made; what else
        // returns rows (EXECUTE, FETCH, EXPLAIN, SHOW, RETURNING) sends them once it's done,
        // and a statement it runs inside (EXECUTE's query) collects them.
        self.sent = None;
        let direct = matches!(node, Some(NodeEnum::SelectStmt(_) | NodeEnum::CopyStmt(_)));
        let sink = if direct { None } else { self.row_sink.take() };
        let r = self.dispatch(&p, stmt, node, params);
        if sink.is_some() {
            self.row_sink = sink;
            self.sent = None;
        }
        self.state.no_snapshot.set(false);
        if r.is_err() {
            self.on_error();
        }
        r
    }

    fn dispatch(
        &mut self,
        p: &Arc<Prepared>,
        stmt: &Node,
        node: Option<&NodeEnum>,
        params: &[Value],
    ) -> Result<Outcome> {
        let Some(node) = node else {
            return Ok(Outcome::Done(QueryResult::command("")));
        };
        let done = |r: QueryResult| Ok(Outcome::Done(r));
        self.state.no_snapshot.set(matches!(
            node,
            NodeEnum::TransactionStmt(_)
                | NodeEnum::LockStmt(_)
                | NodeEnum::VariableSetStmt(_)
                | NodeEnum::VariableShowStmt(_)
                | NodeEnum::ConstraintsSetStmt(_)
                | NodeEnum::FetchStmt(_)
                | NodeEnum::ListenStmt(_)
                | NodeEnum::NotifyStmt(_)
                | NodeEnum::UnlistenStmt(_)
                | NodeEnum::CheckPointStmt(_)
        ));
        // DETACH PARTITION CONCURRENTLY commits on its own.
        if let NodeEnum::AlterTableStmt(a) = node
            && a.cmds.iter().any(|c| matches!(inner(c), Some(NodeEnum::AlterTableCmd(c)) if matches!(c.def.as_deref().and_then(inner), Some(NodeEnum::PartitionCmd(pc)) if pc.concurrent)))
            && self.in_block()
        {
            return Err(Error::new(code::ACTIVE_SQL_TRANSACTION, "ALTER TABLE ... DETACH CONCURRENTLY cannot run inside a transaction block"));
        }
        if let Some(cmd) = ddl::write_command(node) {
            self.ensure_txn();
            if self.txn.as_ref().is_some_and(|t| t.borrow().read_only) && !self.writes_temp_only(node)
            {
                return Err(Error::new(
                    code::READ_ONLY_SQL_TRANSACTION,
                    format!("cannot execute {cmd} in a read-only transaction"),
                ));
            }
        }
        // ExecCheckXactReadOnly: row locks are UPDATE permission, refused on a non-temporary
        // relation (CreateCommandTag names the first row mark's strength).
        if let NodeEnum::SelectStmt(s) = node
            && let Some(cmd) = crate::sql::binder::lock_tag(&s.locking_clause)
            && !s.from_clause.is_empty()
        {
            self.ensure_txn();
            if self.txn.as_ref().is_some_and(|t| t.borrow().read_only) && !self.locks_temp_only(s) {
                return Err(Error::new(
                    code::READ_ONLY_SQL_TRANSACTION,
                    format!("cannot execute {cmd} in a read-only transaction"),
                ));
            }
        }
        match node {
            // (First: a statement that may be its template's tree goes nowhere else.)
            n if plain_query(n) => done(self.run_query(p, stmt, params)?),
            // SELECT ... INTO t is CREATE TABLE t AS SELECT ...
            NodeEnum::SelectStmt(sel) if crate::sql::binder::ast::select_into(sel).is_some() => {
                let ctas = crate::sql::binder::ast::select_into_as_ctas(stmt)
                    .and_then(|n| n.node)
                    .unwrap();
                let tag = self.with_ctx(params, |ctx| ddl::execute(ctx, &ctas, ""))?;
                done(QueryResult::command(tag))
            }
            // CREATE TABLE ... AS EXECUTE: the prepared query, over the EXECUTE's values.
            NodeEnum::CreateTableAsStmt(c)
                if matches!(
                    c.query.as_deref().and_then(inner),
                    Some(NodeEnum::ExecuteStmt(_))
                ) =>
            {
                done(self.as_utility(|me| me.ctas_execute(c))?)
            }
            n if ddl::is_pg_description_dml(n) => {
                let tag = self.with_ctx(params, |ctx| ddl::pg_description_dml(ctx, node))?;
                done(QueryResult::command(tag))
            }
            NodeEnum::UpdateStmt(u) if ddl::is_pg_class_update(u) => {
                let tag = self.with_ctx(params, |ctx| ddl::execute(ctx, node, ""))?;
                done(QueryResult::command(tag))
            }
            NodeEnum::DeleteStmt(d) if ddl::is_pg_depend_delete(d) => {
                let (cols, rows, tag) = self.with_ctx(params, |ctx| ddl::pg_depend_dml(ctx, node))?;
                done(if cols.is_empty() {
                    QueryResult::command(tag)
                } else {
                    QueryResult::rows(cols, rows, tag)
                })
            }
            NodeEnum::MergeStmt(m) if ddl::might_merge_pg_class(m) => {
                if let Some((cols, rows, tag)) =
                    self.with_ctx(params, |ctx| ddl::merge_pg_class(ctx, m))?
                {
                    return done(if cols.is_empty() {
                        QueryResult::command(tag)
                    } else {
                        QueryResult::rows(cols, rows, tag)
                    });
                }
                done(self.run_query(p, stmt, params)?)
            }
            NodeEnum::InsertStmt(i) if ddl::is_pg_depend_insert(i) => {
                let (_, _, tag) = self.with_ctx(params, |ctx| ddl::pg_depend_dml(ctx, node))?;
                done(QueryResult::command(tag))
            }
            NodeEnum::UpdateStmt(u) if ddl::is_pg_depend_update(u) => {
                let (_, _, tag) = self.with_ctx(params, |ctx| ddl::pg_depend_dml(ctx, node))?;
                done(QueryResult::command(tag))
            }
            NodeEnum::SelectStmt(_)
            | NodeEnum::InsertStmt(_)
            | NodeEnum::UpdateStmt(_)
            | NodeEnum::DeleteStmt(_)
            | NodeEnum::MergeStmt(_) => done(self.run_query(p, stmt, params)?),
            NodeEnum::TransactionStmt(t) => done(self.transaction_stmt(t)?),
            NodeEnum::ConstraintsSetStmt(s) => done(self.set_constraints(s)?),
            NodeEnum::VariableSetStmt(s) => {
                settings::take_name_notices();
                let r = self.set_stmt(s);
                for e in settings::take_name_notices() {
                    self.raise_notice(e);
                }
                done(r?)
            }
            NodeEnum::VariableShowStmt(s) => done(self.show_stmt(&s.name)?),
            NodeEnum::PrepareStmt(s) => {
                let text = self.whole_query(p);
                done(self.prepare_stmt(s, &text)?)
            }
            NodeEnum::ExecuteStmt(s) => self.execute_stmt(s),
            NodeEnum::DeallocateStmt(s) => done(self.deallocate_stmt(s)?),
            NodeEnum::ExplainStmt(s) => done(self.as_utility(|me| me.explain_stmt(s, params, &p.param_types))?),
            NodeEnum::DeclareCursorStmt(s) => {
                let text = self.whole_query(p);
                done(self.as_utility(|me| me.declare_cursor(s, params, &text))?)
            }
            NodeEnum::FetchStmt(s) => done(self.fetch_stmt(s)?),
            NodeEnum::ClosePortalStmt(s) => done(self.close_cursor(s)?),
            NodeEnum::DiscardStmt(s) => done(self.discard_stmt(s)?),
            NodeEnum::LoadStmt(s) => done(self.load_stmt(s)?),
            NodeEnum::CopyStmt(s) => self.as_utility(|me| me.copy_stmt(s, params)),
            NodeEnum::CheckPointStmt(_) => {
                let cat = self.state.db.catalog();
                let me = self.state.current_role(&cat);
                if !cat.has_privs_of_role(me, crate::catalog::PG_CHECKPOINT_OID, self.state.db_owner(&cat)) {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        "permission denied to execute CHECKPOINT command",
                    )
                    .detail("Only roles with privileges of the \"pg_checkpoint\" role may execute this command."));
                }
                let log = self.state.settings.borrow().bool("log_checkpoints");
                let db = self.state.db.clone();
                crate::exec::pgstat::report_checkpoint(&db, log, || db.store.flush_all())?;
                done(QueryResult::command("CHECKPOINT"))
            }
            // (A multi-statement query's implicit block is a transaction block.)
            NodeEnum::LockStmt(_) if self.status == TxnStatus::Idle && !self.implicit && !self.multi_stmt => {
                Err(Error::new(
                    code::NO_ACTIVE_SQL_TRANSACTION,
                    "LOCK TABLE can only be used in transaction blocks",
                ))
            }
            NodeEnum::ClusterStmt(c) => {
                // CLUSTER of every table, or of a partitioned one, commits as it goes.
                let partitioned = c.relation.as_ref().is_some_and(|rv| {
                    self.ensure_txn();
                    let cat = self.txn.as_ref().unwrap().borrow().catalog();
                    let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
                    matches!(cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat)), Ok(Some(crate::catalog::Relation::Table(t))) if t.partkey.is_some())
                });
                if (c.relation.is_none() || partitioned) && self.in_block() {
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        "CLUSTER cannot run inside a transaction block",
                    ));
                }
                let tag = self.with_ctx(params, |ctx| ddl::execute(ctx, node, &p.placed_sql()))?;
                done(QueryResult::command(tag))
            }
            NodeEnum::VacuumStmt(v) => {
                if v.is_vacuumcmd && self.in_block() {
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        "VACUUM cannot run inside a transaction block",
                    ));
                }
                // (Top level: VACUUM and ANALYZE outside a block take a transaction per
                // relation, their locks with it.)
                let in_block = self.in_block();
                let tag = ddl::run_top_level(in_block, || {
                    self.with_ctx(params, |ctx| ddl::execute(ctx, node, &p.placed_sql()))
                })?;
                done(QueryResult::command(tag))
            }
            NodeEnum::CreatedbStmt(_) | NodeEnum::DropdbStmt(_) => {
                // (A multi-statement query's implicit block too: `DROP DATABASE x; CREATE
                // DATABASE x` in one Query fails at its first statement.)
                if self.in_block() {
                    let what = if matches!(node, NodeEnum::CreatedbStmt(_)) {
                        "CREATE DATABASE"
                    } else {
                        "DROP DATABASE"
                    };
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        format!("{what} cannot run inside a transaction block"),
                    ));
                }
                done(self.database_stmt(node)?)
            }
            NodeEnum::DoStmt(d) => {
                let body = crate::plpgsql::do_body(d)?;
                let sql = p.placed_sql();
                let atomic = self.atomic();
                self.with_ctx(params, |ctx| {
                    crate::plpgsql::check_do(ctx, &body, &sql)?;
                    crate::plpgsql::run_do(ctx, &body, atomic)
                })?;
                done(QueryResult::command("DO"))
            }
            NodeEnum::CallStmt(c) => done(self.call_stmt(c, params, &p.param_types)?),
            NodeEnum::AlterSystemStmt(s) => {
                if self.in_block() {
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        "ALTER SYSTEM cannot run inside a transaction block",
                    ));
                }
                done(self.alter_system(s)?)
            }
            _ => {
                let in_block = self.in_block();
                let tag = ddl::run_top_level(in_block, || {
                    self.with_ctx(params, |ctx| ddl::execute(ctx, node, &p.placed_sql()))
                })?;
                done(QueryResult::command(tag))
            }
        }
    }

    // ── queries ──

    /// Bind (or reuse the cached binding of) a query statement.
    fn bound(&mut self, p: &Prepared, stmt: &Node, params: &[Value]) -> Result<Arc<BoundQuery>> {
        self.bound_as(p, stmt, params, false)
    }

    /// `bound`, for a DECLAREd cursor's query when `cursor`: planned for
    /// cursor_tuple_fraction of its rows (CURSOR_OPT_FAST_PLAN), never kept.
    pub(super) fn bound_as(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
        cursor: bool,
    ) -> Result<Arc<BoundQuery>> {
        let mut rounds = Rounds::default();
        loop {
            match self.bound_with(p, stmt, params, cursor, false) {
                // (What is wrong with it may be another transaction's change that has only just committed, or that the
                // one it would have waited for undoes.)
                Err(e) if e.code.starts_with("42") || e.code == code::FEATURE_NOT_SUPPORTED => {
                    if !self.with_ctx(&[], |ctx| crate::sql::binder::perms::lock_written(stmt, ctx))? {
                        return Err(e);
                    }
                    self.bound_round(p, &[], &mut rounds)?;
                }
                r => return r,
            }
        }
    }

    /// `bound_as`; `as_planned`: for EXPLAIN of a statement of its own (`p` is kept by nobody
    /// else), `Binder::as_planned`.
    pub(super) fn bound_with(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
        cursor: bool,
        as_planned: bool,
    ) -> Result<Arc<BoundQuery>> {
        self.ensure_txn();
        // (A binding that left its PL/pgSQL calls for planning is only an analysis: a plan
        // to run is bound again, running them. Nor is one kept or reused for a cursor, or
        // while the statement's snapshot doesn't read every index (`reads_every_index`): a
        // plan with an index it can't read would read nothing through it, one without an index
        // would stick. Then `version` is UNKEPT, which no kept binding has.)
        const UNKEPT: u64 = u64::MAX;
        let (version, role) = {
            let t = self.txn.as_ref().unwrap().borrow();
            let (v, r) = t.with_catalog(|cat| (cat.version, self.state.current_role(cat)));
            (if !cursor && t.reads_every_index() { v } else { UNKEPT }, r)
        };
        let path = self.state.shared_search_path();
        let who = (role, self.state.settings.borrow().hot().row_security);
        if let Some((v, sp, w, b)) = &*p.bound.lock()
            && *v == version
            && *sp == path
            && *w == who
            && (!(b.procs.deferred || b.procs.ends) || self.defer_procs)
            && !b.perms.bind_again()
        {
            return Ok(b.clone());
        }
        // (Only the role is another than when it was bound, and the path is the same for both: see
        // `Binder::names_known`.)
        let names_known = p.bound.lock().as_ref().is_some_and(|(v, sp, w, _)| {
            use crate::catalog::names::SearchPath;
            *v == version
                && *sp == path
                && w.0 != role
                && self.txn.as_ref().unwrap().borrow().with_catalog(|cat| {
                    let owner = self.state.db_owner(cat);
                    SearchPath::of_role(sp, cat, w.0, owner) == SearchPath::of_role(&path, cat, role, owner)
                })
        });
        // (Planning ran PL/pgSQL calls and only objects its plan doesn't depend on changed
        // since, the search path resolving to the same schemas (SearchPathMatcher): PostgreSQL's
        // plan is still valid, its calls don't run again.)
        if version != UNKEPT
            && let Some(b) = self.passed_over(p, version, &path, who)
        {
            #[cfg(debug_assertions)]
            self.check_passed_over(p, stmt, params, &b);
            return Ok(b);
        }
        let memo = if cursor {
            None
        } else {
            p.bound
                .lock()
                .as_ref()
                .filter(|(.., w, b)| *w == who && !b.perms.bind_again())
                .and_then(|(_, sp, _, b)| Some((sp.clone(), b.procs.calls.clone()?)))
        };
        let memo = memo.and_then(|(sp, c)| {
            let holds = c.deps.get().and_then(|d| d.downcast_ref::<plandeps::Deps>()).is_some_and(|d| {
                self.txn
                    .as_ref()
                    .unwrap()
                    .borrow()
                    .with_catalog(|cat| d.hold(cat) && (sp == path || cat.effective_path(&sp) == cat.effective_path(&path)))
            });
            holds.then_some(c)
        });
        let types = p.param_types.clone();
        let no_params = !self.infer_params && params.is_empty() && types.is_empty();
        // (Parameters a Parse message declared as domains keep them: a bare `$n` of a
        // domain-array parameter is a column of that type; sqlx.)
        let domains = p.plans.lock().param_oids.clone();
        let fraction = cursor.then(|| {
            self.state
                .settings
                .borrow()
                .get_raw("cursor_tuple_fraction")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.1)
        });
        let keep_unplanned = self.infer_params && !cursor;
        let defer_procs = self.defer_procs;
        let (bound, named) = crate::catalog::planepoch::naming(|| self.with_ctx_path(params, Some(path.clone()), |ctx| {
            let mut b = Binder::new(ctx, types);
            b.no_params = no_params;
            b.defer_procs = defer_procs;
            if names_known {
                b.names_known();
            }
            // (Not an analysis that is kept to be planned again.)
            b.as_planned = as_planned && !keep_unplanned;
            b.proc_memo = memo.clone();
            b.param_domains = domains;
            // (The query's own level: 1.)
            if let Some(f) = fraction {
                b.arm_limit = crate::sql::paths::cursor_limit(f).map(|(c, o)| (1, c, o));
            }
            let _serial = crate::scoped::set(&crate::sql::paths::parallel::SERIAL, cursor, "parallel::SERIAL");
            // (Only prepared: a STABLE function the planner would run for an estimate
            // waits for the planning of an execution, as the PL/pgSQL calls it folds do.)
            ctx.defer_estimates(defer_procs);
            let bound = if keep_unplanned {
                b.keep_site = true;
                litplan::analyzed_bound(b.analyze_statement(stmt)?, ctx)
            } else {
                b.bind_statement(stmt).map(|bq| (bq, None))
            };
            let waited = ctx.defer_estimates(false);
            bound.map(|(mut bq, u)| {
                bq.procs.deferred |= waited.call;
                bq.procs.ends |= waited.end;
                (bq, u)
            })
        }));
        let (b, unplanned) = bound?;
        // (An analysis only, its calls left for planning: the values still valid go with it
        // to the planning that follows.)
        let mut b = b;
        if b.procs.deferred && b.procs.calls.is_none() {
            b.procs.calls = memo;
        }
        // (A Parse's binding: `litplan::ParamPlans` may plan its analysis again.)
        self.last_unplanned = unplanned;
        if let Some(fixed) = &p.plans.lock().fixed_result
            && !fixed.is(&self.visible_catalog(), &b.cols)
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cached plan must not change result type",
            )
            .routine("RevalidateCachedQuery"));
        }
        let b = Arc::new(b);
        if cursor {
            return Ok(b);
        }
        if b.procs.folded || b.procs.deferred {
            p.plans.lock().procs = true;
        }
        if let Some(c) = &b.procs.calls {
            c.deps.get_or_init(|| {
                Arc::new(self.txn.as_ref().unwrap().borrow().with_catalog(|cat| plandeps::Deps::of(cat, &b)))
            });
        }
        if version != UNKEPT {
            // (A simple query's names are looked up each time: its plan is kept by the version.)
            if p.lit.is_none()
                && let Some(r) = self.txn.as_ref().unwrap().borrow().with_catalog(|cat| {
                    (cat.version == version).then(|| plandeps::Reads::of(cat, &b, named)).flatten()
                })
            {
                let _ = b.reads.set(Arc::new(r));
            }
            *p.bound.lock() = Some((version, path, who, b.clone()));
        }
        Ok(b)
    }

    /// The binding of `p`, if what others changed in the catalog since is none of what it reads
    /// (`plandeps::Reads`): it is the catalog's of `version` then.
    #[inline(never)]
    fn passed_over(&mut self, p: &Prepared, version: u64, path: &crate::catalog::names::RawPath, who: (u32, bool)) -> Option<Arc<BoundQuery>> {
        let mut slot = p.bound.lock();
        let (v, .., b) = slot.as_mut().filter(|(_, sp, w, b)| sp == path && *w == who && !b.procs.deferred && !b.procs.ends)?;
        let reads = b.reads.get()?.downcast_ref::<plandeps::Reads>()?;
        let txn = self.txn.as_ref()?.borrow();
        // (`env_stands`: not over changes of its own.)
        let bound = txn.bound(version);
        if bound.own || !txn.with_catalog(|cat| cat.version == version && reads.hold(cat)) {
            return None;
        }
        *v = version;
        b.perms.bound_over(bound);
        drop(txn);
        let b = b.clone();
        drop(slot);
        self.passed_over += 1;
        Some(b)
    }

    /// How often a prepared statement's binding stayed over a change of the catalog.
    pub fn passed_over_uses(&self) -> u64 {
        self.passed_over
    }

    /// Debug builds: binding `p` again reads what `b`, passed over, does.
    #[cfg(debug_assertions)]
    fn check_passed_over(&mut self, p: &Prepared, stmt: &Node, params: &[Value], b: &BoundQuery) {
        let (types, path) = (p.param_types.clone(), self.state.shared_search_path());
        let (no_params, domains) = (!self.infer_params && params.is_empty() && types.is_empty(), p.plans.lock().param_oids.clone());
        let version = self.txn.as_ref().unwrap().borrow().catalog_version();
        let notices = self.notices.len();
        let own = crate::exec::collected_notices(|| {
            crate::sql::literals::uncounted(|| {
                self.with_ctx_path(params, Some(path), |ctx| {
                    let mut b = Binder::new(ctx, types);
                    (b.no_params, b.param_domains) = (no_params, domains);
                    b.bind_statement(stmt)
                })
            })
        });
        self.notices.truncate(notices);
        if self.txn.as_ref().unwrap().borrow().catalog_version() != version {
            return;
        }
        let of = |b: &BoundQuery| {
            let mut l: Vec<_> = b.perms.locks[..b.perms.named_locks].iter().map(|l| (l.0, l.1.name())).collect();
            l.sort_unstable();
            (l, b.perms.funcs.clone(), format!("{:?}", b.cols))
        };
        let own = own.unwrap_or_else(|e| panic!("a plan of {:?} passed over DDL that breaks it: {e:?}", p.sql));
        assert_eq!(of(&own), of(b), "a plan of {:?} passed over DDL that changes it", p.sql);
    }

    /// A statement being prepared (PREPARE, a Parse message) whose planned binding failed
    /// with `planned`: Postgres only analyzes it then, so what fails only when it's planned
    /// or starts (folding a constant call, a merge join without a collation, inlining a SQL
    /// function) waits for EXECUTE. The parameter types its analysis infers and its result
    /// columns (none known: empty), or the error.
    pub(super) fn analyzed_params(
        &mut self,
        stmt: &Node,
        types: &[DataType],
        planned: Error,
    ) -> Result<(Vec<DataType>, Vec<OutCol>)> {
        let inlining = |e: &Error| {
            e.context
                .as_deref()
                .is_some_and(|c| c.lines().any(|l| l.ends_with("during inlining")))
        };
        match self.analyzed(stmt, types) {
            Ok(b) => Ok((b.params.clone(), b.cols.to_vec())),
            Err(e) if inlining(&e) && inlining(&planned) => Ok((types.to_vec(), Vec::new())),
            Err(_) => Err(planned),
        }
    }

    /// Statement `stmt` analyzed, not planned, with the relations it names locked, as parse analysis locks them.
    fn analyzed(&mut self, stmt: &Node, types: &[DataType]) -> Result<BoundQuery> {
        let mut rounds = Rounds::default();
        loop {
            let b = self.with_ctx(&[], |ctx| {
                let mut b = Binder::new(ctx, types.to_vec());
                b.unplanned = true;
                b.bind_statement(stmt)
            })?;
            if self.hold_named(&b)? {
                return Ok(b);
            }
            self.with_ctx(&[], |ctx| rounds.again(ctx))?;
        }
    }

    /// A custom plan: the statement's analysis with the parameters' values put in
    /// (`litplan::values_custom`; `reuse`: the custom plan before with its scan chosen again
    /// when it can be), or bound afresh with them as constants.
    fn bound_custom(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
        reuse: bool,
    ) -> Result<Arc<BoundQuery>> {
        self.ensure_txn();
        let b = match self.values_custom(p, stmt, params, reuse) {
            Some(b) => b,
            None => Arc::new(self.bound_custom_afresh(p, stmt, params)?),
        };
        if let Some(fixed) = &p.plans.lock().fixed_result
            && !fixed.is(&self.visible_catalog(), &b.cols)
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cached plan must not change result type",
            )
            .routine("RevalidateCachedQuery"));
        }
        Ok(b)
    }

    /// A custom plan bound afresh: the statement with the parameters' values as constants.
    pub(super) fn bound_custom_afresh(&mut self, p: &Prepared, stmt: &Node, params: &[Value]) -> Result<BoundQuery> {
        let types = p.param_types.clone();
        let domains = p.plans.lock().param_oids.clone();
        self.with_ctx(params, |ctx| {
            let mut b = Binder::new(ctx, types);
            b.param_consts = true;
            b.param_domains = domains;
            let bq = b.bind_statement(stmt)?;
            if b.kept_casts {
                crate::sql::binder::custom::estimate_casts(&bq.plan, ctx)?;
            }
            Ok(bq)
        })
    }

    /// Whether running `p` with `params` takes a custom plan (choose_custom_plan): with
    /// parameter values, the first five times, unless plan_cache_mode decides (None: it's up
    /// to the costs).
    fn custom_plan(&self, p: &Prepared, params: &[Value]) -> Option<bool> {
        if params.is_empty() || p.param_types.is_empty() {
            return Some(false);
        }
        match self.state.settings.borrow().hot().force_custom {
            Some(c) => Some(c),
            None if p.plans.lock().custom < 5 => Some(true),
            None => None,
        }
    }

    /// The plan to run `p` with (GetCachedPlan): a custom or the generic one, counted. After
    /// five custom plans the generic one is used when it costs less than their average (whose
    /// costs include a charge for planning), its cost found when it is (re)built.
    fn planned(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
    ) -> Result<(Arc<BoundQuery>, bool)> {
        self.planned_as(p, stmt, params, true)
    }

    /// `planned`; a custom plan that is the generic binding (`litplan::ParamPlans`) is that
    /// binding when `share` (not for EXPLAIN, which shows the values in place of `$n`).
    pub(super) fn planned_as(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
        share: bool,
    ) -> Result<(Arc<BoundQuery>, bool)> {
        let fresh = std::mem::take(&mut p.plans.lock().fresh_generic);
        let custom = match self.custom_plan(p, params) {
            Some(c) => c,
            None => {
                let bq = self.bound(p, stmt, params)?;
                let known = p
                    .plans
                    .lock()
                    .generic_cost
                    .as_ref()
                    .filter(|(g, _)| std::ptr::eq(g.as_ptr(), Arc::as_ptr(&bq)))
                    .map(|(_, c)| *c);
                let cost = match known {
                    Some(c) => c,
                    None => {
                        let c = self.plan_cost(&bq, params, false);
                        p.plans.lock().generic_cost = Some((Arc::downgrade(&bq), c));
                        c
                    }
                };
                // (The unnamed statement's custom plans whose costs waited, and a first custom
                // plan's: after DDL since, the others' average stands in for it.)
                let uncosted = std::mem::take(&mut p.plans.lock().uncosted);
                for (bq, vals) in uncosted {
                    let c = self.plan_cost(&bq, &vals, true);
                    p.plans.lock().custom_cost += c;
                }
                let first = p.plans.lock().first_custom.take();
                if let Some((b, v, at)) = first {
                    let version = self.txn.as_ref().map_or(0, |t| t.borrow().catalog().version);
                    let c = if at == version {
                        self.plan_cost(&b, &v, true)
                    } else {
                        let plans = p.plans.lock();
                        plans.custom_cost / (plans.custom.max(2) - 1) as f64
                    };
                    p.plans.lock().custom_cost += c;
                }
                let plans = p.plans.lock();
                let avg = plans.custom_cost / plans.custom as f64;
                drop(plans);
                if cost < avg {
                    let mut plans = p.plans.lock();
                    plans.generic += 1;
                    plans.counted = Some(Counted::Generic);
                    return Ok((bq, false));
                }
                true
            }
        };
        if custom {
            if share && let Some((bq, cost)) = self.param_custom(p, params, fresh) {
                // (Debug builds: it is the custom plan, costing what that does.)
                #[cfg(debug_assertions)]
                {
                    let own = crate::sql::literals::uncounted(|| self.bound_custom(p, stmt, params, false))?;
                    assert!(litplan::same_plan(&own, &bq, &p.param_types, params), "custom plan of {:?}", p.sql);
                    let c = self.plan_cost(&own, params, true);
                    let cost = cost.unwrap_or_else(|| self.plan_cost(&bq, params, true));
                    assert!((c - cost).abs() <= 1e-9 * c.abs().max(1.0), "custom cost of {:?}: {c} {cost}", p.sql);
                }
                let mut plans = p.plans.lock();
                plans.custom += 1;
                plans.counted = Some(match cost {
                    Some(c) => {
                        let without = plans.custom_cost;
                        plans.custom_cost += c;
                        Counted::Cost { without }
                    }
                    None => {
                        plans.uncosted.push((bq.clone(), params.to_vec()));
                        Counted::Uncosted
                    }
                });
                plans.cols = Some(result_types(&bq.cols));
                // (Kept few: only an unnamed statement bound again and again has more.)
                let fold = (plans.uncosted.len() > 4).then(|| std::mem::take(&mut plans.uncosted));
                drop(plans);
                for (b, vals) in fold.into_iter().flatten() {
                    let c = self.plan_cost(&b, &vals, true);
                    let mut plans = p.plans.lock();
                    // (This plan's entry is the last: its cost is in the total from here.)
                    plans.counted = Some(Counted::Cost { without: plans.custom_cost });
                    plans.custom_cost += c;
                }
                return Ok((bq, true));
            }
            let bq = self.bound_custom(p, stmt, params, share)?;
            let version = self.txn.as_ref().map_or(0, |t| t.borrow().catalog().version);
            let first = p.plans.lock().first_custom.take();
            let learns = share && self.param_learns(p);
            let cost = if p.plans.lock().custom == 0 && !learns {
                None
            } else {
                Some(self.plan_cost(&bq, params, true))
            };
            let first = first.map(|(b, v, at)| match cost {
                Some(c) if at != version => c,
                _ => self.plan_cost(&b, &v, true),
            });
            let mut plans = p.plans.lock();
            plans.custom += 1;
            plans.custom_cost += first.unwrap_or(0.0);
            plans.counted = Some(match cost {
                Some(c) => {
                    let without = plans.custom_cost;
                    plans.custom_cost += c;
                    Counted::Cost { without }
                }
                None => {
                    plans.first_custom = Some((bq.clone(), params.to_vec(), version));
                    Counted::First
                }
            });
            plans.cols = Some(result_types(&bq.cols));
            drop(plans);
            if let Some(cost) = cost.filter(|_| learns) {
                self.param_learn(p, stmt, &bq, params, cost);
            }
            return Ok((bq, true));
        }
        let bq = self.bound(p, stmt, params)?;
        let mut plans = p.plans.lock();
        plans.generic += 1;
        plans.counted = Some(Counted::Generic);
        drop(plans);
        Ok((bq, false))
    }

    /// `planned` for an execution that has a plan already, bound under a catalog its locks
    /// then found changed (another transaction's DDL, committed while it waited for them or
    /// since its statement began): the execution is bound again and counted once.
    /// PostgreSQL's GetCachedPlan counts an execution's plan once, after
    /// RevalidateCachedQuery has taken the locks and analyzed again whatever it found. So
    /// the earlier plan's count is taken back before this one is chosen: counted twice, a
    /// fifth execution chose with five custom plans behind it and could take the generic
    /// plan where PostgreSQL makes its fifth custom one (regress's plancache beside other
    /// sessions' DDL: generic_plans 2 for 1). A custom plan's cost goes with its count: left
    /// in the total, five plans' average was six plans' costs over five, a fifth more, and a
    /// generic plan up to that much dearer than the custom ones was taken from the sixth
    /// execution on, where PostgreSQL goes on making custom plans (agent 361).
    /// (`rounds`: how often it was, `Rounds::again`.)
    fn planned_again(&mut self, p: &Prepared, stmt: &Node, params: &[Value], rounds: &mut Rounds) -> Result<Arc<BoundQuery>> {
        Self::uncounted_plan(p);
        self.bound_round(p, params, rounds)?;
        Ok(self.planned(p, stmt, params)?.0)
    }

    /// A statement is about to run, which may change the settings: the portals that were bound and wait for their Execute keep
    /// those of their Bind. A plan that has to be made again at the Execute is made under them (18.6 runs the one it has):
    /// another search_path would find other tables, another DateStyle read a literal as another day.
    pub(crate) fn hold_settings(&mut self) {
        if !self.portals.unsettled() {
            return;
        }
        let now = Arc::new(self.state.settings.borrow().clone());
        for p in self.portals.unnamed.iter_mut().chain(self.portals.named.values_mut()) {
            if p.planned.is_some() && p.settings.is_none() {
                p.settings = Some(now.clone());
            }
        }
    }

    /// `planned_again` of a portal's plan: under the settings of its Bind (`under`), where another statement ran since, and with
    /// the functions it calls as `functions` has them.
    fn planned_as_bound(
        &mut self,
        p: &Prepared,
        stmt: &Node,
        params: &[Value],
        rounds: &mut Rounds,
        under: Option<&settings::Settings>,
        functions: Option<&state::FunctionsAs>,
    ) -> Result<Arc<BoundQuery>> {
        if under.is_none() && functions.is_none() {
            return self.planned_again(p, stmt, params, rounds);
        }
        // (What is kept for the statement has such bodies in it, or was made without, for this execution alone.)
        let drop_kept = |me: &mut Self| {
            *p.bound.lock() = None;
            me.forget_plans(p);
        };
        drop_kept(self);
        let now = under.map(|under| self.state.settings.replace(under.clone()));
        self.state.bodies_when_called.set(under.is_some());
        *self.state.functions_as.borrow_mut() = functions.cloned();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.planned_again(p, stmt, params, rounds)));
        self.state.bodies_when_called.set(false);
        *self.state.functions_as.borrow_mut() = None;
        if let Some(now) = now {
            self.state.settings.replace(now);
        }
        drop_kept(self);
        r.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// Statement `p` is bound once more, the same execution's: from its text, if what is kept for it didn't fit this
    /// catalog before.
    pub(super) fn bound_round(&mut self, p: &Prepared, params: &[Value], rounds: &mut Rounds) -> Result<()> {
        if self.with_ctx(params, |ctx| rounds.again(ctx))? {
            *p.bound.lock() = None;
            self.forget_plans(p);
        }
        Ok(())
    }

    /// The execution's latest plan isn't counted after all (`planned_again`).
    fn uncounted_plan(p: &Prepared) {
        let mut plans = p.plans.lock();
        let counted = plans.counted.take();
        match counted {
            Some(Counted::Generic) => plans.generic = plans.generic.saturating_sub(1),
            Some(_) => plans.custom = plans.custom.saturating_sub(1),
            None => {}
        }
        match counted {
            Some(Counted::Cost { without }) => plans.custom_cost = without,
            Some(Counted::Uncosted) => drop(plans.uncosted.pop()),
            Some(Counted::First) => plans.first_custom = None,
            Some(Counted::Generic) | None => {}
        }
    }

    /// `planned_as` of an execution that doesn't lock its plan's relations itself (`run_query` does):
    /// they are locked, and its one plan counted is the one it found under the locks.
    pub(super) fn locked_planned(&mut self, p: &Prepared, stmt: &Node, params: &[Value], share: bool) -> Result<(Arc<BoundQuery>, bool)> {
        let (mut custom, mut again) = (false, false);
        let bind = |me: &mut Self| {
            if std::mem::replace(&mut again, true) {
                Self::uncounted_plan(p);
            }
            let (bq, c) = me.planned_as(p, stmt, params, share)?;
            custom = c;
            Ok(bq)
        };
        let bq = self.locked_plan(p, params, bind, |_, _| Ok(()))?;
        Ok((bq, custom))
    }

    /// `perms::locked` for a statement bound in contexts of the session's: `bind` binds it, again if
    /// a lock it needs lets in what changed its relations.
    /// (The snapshot of the utility statement whose query it is, EXPLAIN's or DECLARE CURSOR's, is
    /// taken once what the query names is locked, by parse analysis: before the rest is.)
    /// `named`: what is refused once that is locked, not after a wait for the rest.
    pub(super) fn locked_plan(
        &mut self,
        p: &Prepared,
        params: &[Value],
        mut bind: impl FnMut(&mut Self) -> Result<Arc<BoundQuery>>,
        named: impl Fn(&Self, &BoundQuery) -> Result<()>,
    ) -> Result<Arc<BoundQuery>> {
        let mut rounds = Rounds::default();
        loop {
            let bq = bind(self)?;
            if self.utility_snapshot.is_none() {
                self.with_ctx(params, |ctx| crate::sql::binder::perms::lock_directly_named(&bq.perms, ctx))?;
                named(self, &bq)?;
                self.utility_snapshot = self.with_ctx(params, |ctx| Ok(ctx.txn.borrow().utility_snapshot()))?;
            }
            if self.with_ctx(params, |ctx| crate::sql::binder::perms::lock(&bq.perms, ctx))? {
                return Ok(bq);
            }
            self.bound_round(p, params, &mut rounds)?;
        }
    }

    /// CREATE TABLE ... AS EXECUTE: the prepared query, over the EXECUTE's values.
    fn ctas_execute(&mut self, c: &pb::CreateTableAsStmt) -> Result<QueryResult> {
        let Some(NodeEnum::ExecuteStmt(es)) = c.query.as_deref().and_then(inner) else { unreachable!() };
        // (CreateTableAsRelExists comes before anything of the EXECUTE.)
        if self.with_ctx(&[], |ctx| ddl::ctas_rel_exists(ctx, c))? {
            return Ok(QueryResult::command("CREATE TABLE AS"));
        }
        let (prep, values) = self.prepared_args(es)?;
        self.revalidate(&prep, &values)?;
        if !prep.is_query()
            || !matches!(prep.stmt.as_ref().and_then(inner), Some(NodeEnum::SelectStmt(_)))
        {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                "prepared statement is not a SELECT",
            ));
        }
        let mut ctas = c.clone();
        ctas.query = prep.stmt.clone().map(Box::new);
        let node = NodeEnum::CreateTableAsStmt(Box::new(ctas));
        let types = prep.param_types.clone();
        let domains = prep.plans.lock().param_oids.clone();
        let tag = self.with_ctx(&values, |ctx| {
            ddl::execute_with_params(ctx, &node, &types, &domains)
        })?;
        // The prepared query runs (with no rows WITH NO DATA): a SELECT's tag.
        let skip = c.into.as_ref().is_some_and(|i| i.skip_data);
        Ok(QueryResult::command(if skip && tag == "CREATE TABLE AS" {
            "SELECT 0".to_string()
        } else {
            tag
        }))
    }

    /// Run `f`, a utility statement that may keep to a snapshot from before its locks.
    pub(super) fn as_utility<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let r = f(self);
        self.utility_snapshot = None;
        r
    }

    /// cached_plan_cost (`plan_cost_estimate`).
    fn plan_cost(&mut self, bq: &BoundQuery, params: &[Value], planning: bool) -> f64 {
        // (A cost already found for the plan needs no statement of its own; debug builds
        // check it against EXPLAIN's below.)
        #[cfg(not(debug_assertions))]
        if let Some((p, t)) = bq.cost.get()
            && Arc::ptr_eq(p, &bq.plan)
        {
            return if planning { *t + planning_charge(&bq.plan, bq.hidden_rtes) } else { *t };
        }
        self.with_ctx(params, |ctx| {
            // (One EXPLAIN tree gives the cost and the Gathers the plan runs with: a custom
            // plan, made for one execution, needs both.)
            let total = match bq.cost.get() {
                Some((p, t)) if Arc::ptr_eq(p, &bq.plan) => *t,
                _ => {
                    // (A lone scan's cost is its access path's, with no Gather: no tree.)
                    let (t, found) = match crate::sql::paths::planned_total(&bq.plan, ctx, planning) {
                        Some(t) => {
                            // (Debug builds: it is EXPLAIN's, when read now, unless a concurrent
                            // writer changed the sizes or statistics in between: then reading it
                            // once more gives another cost. The planner's own is checked as the
                            // plan is made, `paths::check_planned_total`.)
                            #[cfg(debug_assertions)]
                            if !planning {
                                let (e, g) = crate::sql::explain::total_and_gathers(&bq.plan, ctx);
                                assert!(
                                    (g.is_empty() && e == t) || crate::sql::paths::planned_total(&bq.plan, ctx, false) != Some(t),
                                    "a lone scan's cost {t} isn't EXPLAIN's {e} ({g:?})"
                                );
                            }
                            (t, Vec::new())
                        }
                        None => crate::sql::explain::total_and_gathers(&bq.plan, ctx),
                    };
                    let gathers = crate::exec::parallel_part::of_explain(&bq.plan, found, ctx);
                    let _ = bq.gathers.set((bq.plan.clone(), gathers.into()));
                    let _ = bq.cost.set((bq.plan.clone(), t));
                    t
                }
            };
            let cost = if planning { total + planning_charge(&bq.plan, bq.hidden_rtes) } else { total };
            #[cfg(debug_assertions)]
            check_cost_estimate(ctx, bq, params, planning, cost);
            Ok(cost)
        })
        .unwrap_or_default()
    }

    /// The tree kept for `plan` (`KeptTree`), taken out (None inside: none, or one opened
    /// under another catalog or other settings, dropped).
    fn kept_tree(&mut self, plan: &Arc<Plan>, version: u64, settings: u64) -> Option<crate::exec::BoxNode> {
        // (A rechosen plan: the tree of the plan it was made after, when that adopts it.)
        let after = self.rechosen_after.take().filter(|(p, _)| Arc::ptr_eq(p, plan)).map(|(_, a)| a);
        let i = self.kept.iter().position(|k| Arc::ptr_eq(&k.plan, plan) || after.as_ref().is_some_and(|a| Arc::ptr_eq(&k.plan, a)))?;
        let mut k = self.kept.remove(i);
        if !Arc::ptr_eq(&k.plan, plan) && !k.node.adopt(plan) {
            return None;
        }
        (k.version == version && k.settings == settings).then_some(k.node)
    }

    /// Run query `p`; `stmt` is its tree or its template's (`StmtTree::shape`): only its
    /// kind is read from it, and `own` is its own.
    fn run_query(&mut self, p: &Prepared, stmt: &Node, params: &[Value]) -> Result<QueryResult> {
        self.ensure_txn();
        let fetch = std::mem::take(&mut self.fetch_limit);
        // (Timed only for pg_stat_statements' planning time, which alone reads it.)
        let planning = self.pgss_tracked.is_some().then(std::time::Instant::now);
        fn own(p: &Prepared) -> Result<&Node> {
            p.stmt.as_ref().ok_or_else(|| Error::new(code::INTERNAL_ERROR, "a query without a tree"))
        }
        // (A simple query's template's kept plan, run with its literals' values; or the plan
        // a portal's Bind made.)
        let mut bind_took = None;
        // (None: as they were at its Bind.)
        // (Set and set back, by a CREATE FUNCTION .. SET say, they are the same.)
        let under = self.portal_settings.take().filter(|s| {
            let now = self.state.settings.borrow();
            s.generation() != now.generation() && s.values_key() != now.values_key()
        });
        let bound_over = self.portal_catalog.take();
        let (mut bq, mut lit_vals) = if let Some((bind, took)) = self.portal_plan.take() {
            bind_took = Some(took);
            (bind, Vec::new())
        } else {
            #[cfg(debug_assertions)]
            let env = self.lit_env();
            match self.lit_plan_for(p, params) {
                Some(kept) => {
                    // (Debug builds: the kept plan is the one the query plans to, unless another session's
                    // DDL is in between.)
                    #[cfg(debug_assertions)]
                    {
                        let own = crate::sql::literals::uncounted(|| self.planned(p, own(p)?, params))?.0;
                        // (Nor its tables' sizes, which another session's VACUUM or INSERT changes: it is kept still.)
                        let same = litplan::same_plan(&own, &kept.0, &kept.0.params, &kept.1) || self.lit_env() != env;
                        let stays = |s: &mut Self| s.lit_plan_for(p, params).is_some_and(|k| Arc::ptr_eq(&k.0, &kept.0));
                        assert!(same || !stays(self), "kept plan of {:?}: {:?}, planned now: {:?}", p.sql, kept.0.plan, own.plan);
                    }
                    kept
                }
                None => match self.lit_values_plan(p, params) {
                    // (A plan that depends on the values: the template's analysis with them in.)
                    Some(bq) => (bq, Vec::new()),
                    None => {
                        let bq = self.planned(p, own(p)?, params)?.0;
                        if p.lit.is_some() && params.is_empty() {
                            self.lit_learn(p, own(p)?, &bq);
                        }
                        (bq, Vec::new())
                    }
                },
            }
        };
        if let Some(p) = planning {
            self.pgss_planned(p.elapsed() + bind_took.unwrap_or_default());
        }
        // Its relations are locked before it runs; a wait for a lock may end with another
        // transaction's DDL committed, which the statement then sees (Postgres analyzes it
        // only once it holds them): it is bound again over the catalog it finds. The first
        // try locks them in the context the statement then runs in (`fused`: one statement
        // begun, not two); one whose locking finds another catalog is bound again and runs
        // the loop below.
        let version = |s: &Self| s.txn.as_ref().map_or(0, |t| t.borrow().catalog_version());
        let needs_snapshot = !self.state.no_snapshot.get();
        // SQL EXECUTE runs its plan under the snapshot taken before the plan's locks
        // (ExecuteQuery's PortalStart with the active snapshot); a query's own Bind or
        // simple query takes a new one once it holds them (PortalStart's
        // GetTransactionSnapshot), and so does an EXECUTE whose plan writes, which the executor starts
        // only when it is run. (A portal's SELECT has its Bind's.)
        let bound_snapshot = self.portal_snapshot.is_some();
        let keep_snapshot = std::mem::take(&mut self.sql_execute);
        // pg_stat_statements' execution time starts once the locks are held (the executor's).
        let timed = self.pgss_tracked.is_some();
        let mut locked_at = None;
        let given = params;
        let mut fused = true;
        let mut rounds = Rounds::default();
        let mut functions = None;
        let (r, streams, sink, suspended, made, sent, parallel, workers, ae, ae_plan, ran, keyed) = loop {
            if !fused {
                while !self.with_ctx(given, |ctx| crate::sql::binder::perms::lock(&bq.perms, ctx))? {
                    bq = self.planned_as_bound(p, own(p)?, given, &mut rounds, under.as_deref(), functions.as_ref())?;
                    lit_vals.clear();
                }
                if timed {
                    locked_at = Some(std::time::Instant::now());
                }
            }
            let params: &[Value] = if lit_vals.is_empty() { given } else { &lit_vals };
            self.pgss_measure(false);
            // A SELECT's rows go out as they're made (PORTAL_ONE_SELECT); a data-modifying
            // query's when it has finished.
            let streams = !bq.plan.writes() && matches!(inner(stmt), Some(NodeEnum::SelectStmt(_)));
            // Its rows go to the sink as they're made (the client's DataRows), else into `made`.
            let mut sink = if streams { self.row_sink.take() } else { None };
            let mut suspended = None;
            let mut made = Vec::new();
            let mut sent = None;
            let mut parallel = false;
            // pg_stat_statements: the workers the plan's Gathers launch.
            let count_workers = self.pgss_counts_workers();
            let parallel_workers_alone = self.state.settings.borrow().workers_alone();
            let mut workers = 0;
            // auto_explain (explain_ExecutorStart / End): the plan, with what ran, when it took
            // long enough.
            let ae = crate::ext::auto_explain::start(&self.state.settings.borrow(), false);
            let mut ae_plan = None;
            // The tree an earlier execution of the plan ran to its end, under this catalog and
            // these settings (not under auto_explain, which may instrument it, nor for a portal
            // run a few rows at a time).
            let keyed = (ae.is_none() && fetch == 0 && !matches!(*bq.plan, Plan::Context { .. })).then(|| {
                (version(self), self.state.settings.borrow().generation())
            });
            let mut kept = keyed.map(|(v, g)| self.kept_tree(&bq.plan, v, g));
            let mut ran = None;
            let r = self.with_ctx(params, |ctx| {
                let mut kept_over = None;
                // (Of a plan made anew: `functions`.)
                if let Some((_, started)) = &functions {
                    ctx.sess.started.replace(started.clone());
                }
                if fused {
                    // Its own transaction changed the catalog since the Bind: it is bound again, or refused, where something it uses
                    // has changed. And what writes finds its relations as they are now, which 18.6 looks up as it starts, at the
                    // Execute: another session may have attached a partition, for which the Bind's locks don't make it wait.
                    // The body of an SQL function that isn't inlined is read when it is called: the plan with one read at the Bind
                    // doesn't do where the settings are others now. (Where the catalog has changed: `SessionState::bodies_anew`.)
                    let read_otherwise = bq.procs.bodies && under.is_some();
                    let own = bind_took.is_some() && bq.perms.own_since(ctx);
                    let moved = own || bind_took.is_some() && !bq.perms.over_this(ctx);
                    let as_bound = moved && !read_otherwise && bound_over.as_deref().is_some_and(|was| ctx.with_catalog(|now| {
                        let others = own.then(|| ctx.txn.borrow().catalog_base()).flatten();
                        plandeps::runs_as_bound(was, now, &bq, others.as_deref().or(own.then_some(now)))
                    }));
                    let bound = bound_over.as_ref().filter(|_| moved);
                    let writes = moved && bq.plan.writes();
                    let started = bound.map(|was| plandeps::Started::of(was, writes, &ctx.txn.borrow())).unwrap_or_default();
                    // (What a plan made anew calls runs as what this one's calls do, whatever changes while that waits for a lock.)
                    let anew = || bound_over.as_ref().map(|was| (was.clone(), if moved { started.clone() } else { plandeps::Started::unmoved(was, bq.plan.writes()) }));
                    let aggregates = |was: &Arc<crate::catalog::Catalog>| ctx.with_catalog(|now| plandeps::aggregates_run_as_bound(was, now, &bq, writes && own || bq.plan.changes_rows()));
                    if bind_took.is_some() && read_otherwise || moved && !as_bound && (own || writes) || bound.is_some_and(|was| !aggregates(was)) {
                        functions = anew();
                        return Ok(None);
                    }
                    // (An INSERT locks nothing between its Bind and the calls of its functions, wherever it stands: 18.6 finds them as they
                    // were. The others open their relations first, and may have heard of what others have done by then.)
                    if as_bound && bq.plan.changes_rows() {
                        ctx.txn.borrow_mut().hears();
                    }
                    let stays = as_bound;
                    ctx.sess.bodies_anew.set(bound.map(|c| c.version));
                    ctx.sess.anew_writes.set(writes);
                    ctx.sess.started.replace(started.clone());
                    // (Over this catalog now: its own, for the plan may be a prepared statement's too, which looks its names up again.)
                    kept_over = stays.then(|| {
                        let p = (*bq.perms).clone();
                        p.bound_over(ctx.bound(ctx.catalog_version()));
                        p
                    });
                    // (A portal's plan is locked since its Bind, and no lock since has let in another catalog.)
                    if !stays && !(bind_took.is_some() && bq.perms.current(ctx)) && !crate::sql::binder::perms::lock(&bq.perms, ctx)? {
                        functions = anew();
                        return Ok(None);
                    }
                    if timed {
                        locked_at = Some(std::time::Instant::now());
                    }
                    // (What the context after the locks would begin again: READ COMMITTED's
                    // snapshot, when a transaction ended while they were taken. Its xmin is
                    // the backend's from then on.)
                    let mut t = ctx.txn.borrow_mut();
                    if !(bound_snapshot || keep_snapshot && !bq.plan.writes()) && (t.snapshot_behind() || t.xmin_stale()) {
                        let was = t.snapshot_xmin();
                        t.begin_statement(needs_snapshot)?;
                        if let Some(x) = t.snapshot_xmin().filter(|x| Some(*x) != was) {
                            ctx.sess.cluster.set_backend_xmin(ctx.sess.pid, x);
                        }
                    }
                }
                match &kept_over {
                    Some(p) => crate::sql::binder::perms::check(p, ctx)?,
                    None => bq.check_perms(ctx)?,
                }
                let ae_instr = ae.as_ref().filter(|a| a.opts.analyze).map(|_| {
                    let i = std::rc::Rc::new(crate::exec::Instr::default());
                    *ctx.instr.borrow_mut() = Some(i.clone());
                    i
                });
                let ae_start = ae.as_ref().map(|_| std::time::Instant::now());
                // The Gathers' workers (other backends see them while the statement runs); the
                // part below each Gather that only the workers would run (its locks end with
                // them).
                let _launched = crate::exec::parallel_part::start(&bq.plan, &bq.perms.locks, ctx, count_workers, parallel_workers_alone, &mut workers, &bq.gathers, &bq.found);
                // ExecutorRun begins (past ExecutorStart's permission checks): the RowDescription
                // goes out, so an error from here on follows it.
                let mut feed = sink.as_deref_mut().map(|k| sink::Feed::new(k, &bq.cols));
                if let Some(f) = feed.as_mut() {
                    sent = Some(0);
                    f.sink.begin(&bq.cols)?;
                }
                let mut put = |r: Row, ctx: &ExecCtx| -> Result<()> {
                    match feed.as_mut() {
                        Some(f) => {
                            let r = f.row(ctx, r);
                            sent = Some(f.sent);
                            r
                        }
                        None => {
                            made.push(r);
                            Ok(())
                        }
                    }
                };
                // (The less common ways are functions of their own: what this frame holds is
                // on the stack while the plan runs.)
                if streams && in_parallel_worker(ctx, &bq.plan) {
                    parallel = true;
                    run_as_parallel_worker(ctx, &bq.plan, &mut put)?;
                } else if streams && fetch > 0 {
                    suspended = Some(Box::new(run_suspendable(ctx, &bq.plan, params, fetch, &mut put)?));
                } else if streams && let Some(k) = kept.take() {
                    // (Rows a plain index scan gives as stored go out from their stored
                    // values where the sink can send them so: `RowSink::row_stored`.)
                    ran = crate::exec::run_each_kept_picked(&bq.plan, k, ctx, |s| {
                        let r = match (feed.as_mut(), s) {
                            (Some(f), crate::exec::Stored::Cols(data, picked)) => f.row_stored(ctx, data, picked),
                            (Some(f), crate::exec::Stored::Row(r)) => f.row(ctx, r).map(|()| true),
                            (None, crate::exec::Stored::Row(r)) => {
                                made.push(r);
                                Ok(true)
                            }
                            (None, _) | (Some(_), crate::exec::Stored::Bytes(_)) => Ok(false),
                        };
                        if let Some(f) = feed.as_ref() {
                            sent = Some(f.sent);
                        }
                        r
                    })?;
                } else if streams {
                    crate::exec::run_each(&bq.plan, ctx, |r| put(r, ctx))?;
                } else if let Some(k) = kept.take() {
                    drop(put);
                    (made, ran) = crate::exec::collect_kept(&bq.plan, k, ctx)?;
                } else {
                    drop(put);
                    made = collect(&bq.plan, ctx, None)?;
                }
                // (A cancel while the last row went out.)
                if sent.is_some() {
                    ctx.txn.borrow().check_cancel()?;
                }
                if let (Some(a), Some(ae_start)) = (&ae, ae_start) {
                    let secs = ae_start.elapsed().as_secs_f64();
                    if ae_instr.is_some() {
                        *ctx.instr.borrow_mut() = None;
                    }
                    let plan = ctx.explained.borrow_mut().take().unwrap_or((bq.plan.clone(), bq.hidden_rtes));
                    if let Some(text) = a.message(secs * 1000.0, "", "", &[]).map(|_| {
                        crate::sql::explain::explain(&plan.0, plan.1, &a.opts, ctx, params, ae_instr.as_deref(), 0.0, secs)
                    }) {
                        ae_plan = Some((secs * 1000.0, text));
                    }
                }
                Ok(Some(ctx.processed.get()))
            });
            self.state.bodies_anew.set(None);
            self.state.started.take();
            if let Ok(None) = r {
                // (Nothing ran: bound again over the catalog the locks found, then locked as
                // that binding needs, as the loop above does.)
                if streams {
                    self.row_sink = sink;
                }
                bq = self.planned_as_bound(p, own(p)?, given, &mut rounds, under.as_deref(), functions.as_ref())?;
                lit_vals.clear();
                fused = false;
                continue;
            }
            break (r.map(|n| n.unwrap_or(0)), streams, sink, suspended, made, sent, parallel, workers, ae, ae_plan, ran, keyed);
        };
        if let (Some(at), Some(t)) = (locked_at, self.pgss_tracked.as_mut()) {
            t.executing_since(at);
        }
        let params: &[Value] = if lit_vals.is_empty() { given } else { &lit_vals };
        if let (Some(a), Some((ms, plan))) = (&ae, ae_plan) {
            // (A prepared statement's source text: its PREPARE's, or its Parse message's.)
            let query = self
                .prepared
                .iter()
                .find(|(_, v)| std::ptr::eq(&***v, p))
                .and_then(|(k, _)| self.prepared_meta.get(k))
                .map(|m| m.0.clone())
                .unwrap_or_else(|| self.whole_query(p));
            let fmt = self.format_ctx();
            let shown: Vec<Option<String>> = params
                .iter()
                .enumerate()
                .map(|(i, v)| match v {
                    Value::Null => None,
                    v => Some(crate::types::text::format_value(
                        v,
                        p.param_types.get(i).unwrap_or(&crate::types::DataType::Text),
                        &fmt,
                    )),
                })
                .collect();
            if let Some(m) = a.message(ms, &plan, &query, &shown) {
                self.log_at(a.level, &m, None);
            }
        }
        if streams {
            self.row_sink = sink;
        }
        self.sent = sent;
        if let (Ok(_), Some(node), Some((version, settings))) = (&r, ran, keyed) {
            self.kept.push(KeptTree { plan: bq.plan.clone(), version, settings, node });
            if self.kept.len() > KEPT_TREES {
                self.kept.remove(0);
            }
        }
        let processed = r?;
        let rows = made;
        // (debug_parallel_query's single-copy run counts 2, as pg_stat_statements' did before
        // workers were counted per Gather.)
        if parallel {
            self.pgss_workers += 2;
        }
        self.pgss_workers += workers;
        self.pgss_measure(true);
        self.suspended = suspended;
        let tag = query_tag(&bq.plan, stmt, sent.unwrap_or(rows.len()), processed);
        let returns = !bq.cols.is_empty() || matches!(inner(stmt), Some(NodeEnum::SelectStmt(_)));
        Ok(QueryResult {
            cols: if returns { Some(bq.cols.clone()) } else { None },
            rows,
            tag,
        })
    }

    // ── extended protocol ──

    /// Parse message: a named (or unnamed, "") prepared statement.
    pub fn parse_message(
        &mut self,
        name: &str,
        sql: &str,
        param_oids: &[u32],
    ) -> Result<Arc<Prepared>> {
        // (Every entry runs with the red zone below it: an embedder's thread may be small.)
        crate::stack::grow(|| self.parse_message_here(name, sql, param_oids))
    }

    fn parse_message_here(
        &mut self,
        name: &str,
        sql: &str,
        param_oids: &[u32],
    ) -> Result<Arc<Prepared>> {
        // (`pg_temp` is this session's while it binds, on a thread another session may
        // have run on: an embedder's Parse / Describe before any execute.)
        crate::catalog::set_session_temp_schema_of(self.state.proc.number());
        self.waits_armed = false;
        if !name.is_empty() && self.prepared.contains_key(name) {
            return Err(Error::new(
                code::DUPLICATE_PREPARED_STATEMENT,
                format!("prepared statement \"{name}\" already exists"),
            ));
        }
        let r = self.parse_message_inner(sql, param_oids);
        match r {
            Ok(p) => {
                p.plans.lock().unnamed = name.is_empty();
                self.prepared.insert(name.to_string(), p.clone());
                self.prepared_listed = false;
                self.prepared_meta
                    .insert(name.to_string(), (sql.to_string(), self.statement_time(), false));
                Ok(p)
            }
            Err(e) => {
                self.on_error();
                Err(e)
            }
        }
    }

    /// A query's Parse locks what it names, in a transaction it starts, until the Sync (in a block: its
    /// end), as parse analysis does. One that waited, and let in another catalog, reads the statement again.
    fn parse_message_inner(&mut self, sql: &str, param_oids: &[u32]) -> Result<Arc<Prepared>> {
        let mut rounds = Rounds::default();
        loop {
            let p = self.parse_message_once(sql, param_oids)?;
            let bound = p.bound.lock().as_ref().map(|b| b.3.clone());
            match bound {
                Some(bq) if p.is_query() && !self.hold_named(&bq)? => self.bound_round(&p, &[], &mut rounds)?,
                _ => return Ok(p),
            }
        }
    }

    /// Lock the relations `bq` names (parse analysis's locks). False: it was bound to an older catalog than
    /// they let in.
    pub(super) fn hold_named(&mut self, bq: &BoundQuery) -> Result<bool> {
        if !self.lock_free(bq, bq.perms.named_locks)? {
            self.with_ctx(&[], |ctx| crate::sql::binder::perms::lock_named_relations(&bq.perms, ctx))?;
        }
        Ok(bq.perms.current_in(&self.txn.as_ref().unwrap().borrow()))
    }

    /// Lock all the relations of plan `bq` (AcquireExecutorLocks). False: it is to be made again.
    fn hold_plan(&mut self, bq: &BoundQuery, params: &[Value]) -> Result<bool> {
        if self.lock_free(bq, bq.perms.locks.len())? && bq.perms.current_in(&self.txn.as_ref().unwrap().borrow()) {
            return Ok(true);
        }
        self.with_ctx(params, |ctx| crate::sql::binder::perms::lock(&bq.perms, ctx))
    }

    /// Take the first `n` locks of `bq` while they are free, in the transaction this starts; whether all were.
    /// (Without a statement of its own: a Bind and its Execute cost together what the Execute did.)
    pub(super) fn lock_free(&mut self, bq: &BoundQuery, n: usize) -> Result<bool> {
        self.ensure_txn();
        let mut t = self.txn.as_ref().unwrap().borrow_mut();
        for (oid, mode) in &bq.perms.locks[..n.min(bq.perms.locks.len())] {
            if !t.lock_relation(*oid, *mode, crate::txn::locks::WaitPolicy::SkipLocked, &|| oid.to_string())? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn parse_message_once(&mut self, sql: &str, param_oids: &[u32]) -> Result<Arc<Prepared>> {
        self.sync_lex();
        let parsed = crate::sql::parse::parse_live(sql);
        self.take_lex_warnings();
        let (sql, stmts) = parsed?;
        let sql = &*sql;
        if stmts.len() > 1 {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement",
            ));
        }
        let mut types = Vec::new();
        // (Parameters given an oid no type has: typed as if unspecified until the statement
        // is analyzed, then `missing_param_types`.)
        let mut missing = Vec::new();
        for (i, o) in param_oids.iter().enumerate() {
            types.push(if *o == 0 {
                DataType::Unknown
            } else {
                match self.visible_catalog().any_data_type(*o) {
                    Some(t) => t,
                    None => {
                        missing.push((i, *o));
                        DataType::Unknown
                    }
                }
            });
        }
        let stmt = stmts.into_iter().next().and_then(|s| {
            s.stmt.map(|n| crate::sql::binder::ast::select_into_as_ctas(&n).unwrap_or(*n))
        });
        let mut p = Prepared {
            sql: sql.to_string(),
            offset: 0,
            stmt: stmt.into(),
            param_types: types,
            bound: Mutex::new(None),
            plans: Default::default(),
            lit: None,
        };
        // exec_parse_message: a failed transaction parses only its end.
        if self.status == TxnStatus::Failed
            && p.stmt.is_some()
            && !ends_failed_txn(p.stmt.as_ref().and_then(inner))
        {
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ).routine("exec_parse_message"));
        }
        // Parameters of a type no oid has: the first lookup analysis makes of one fails the
        // Parse; none looked up keep their oid (bound as text meanwhile).
        let mut accepted = false;
        if !missing.is_empty()
            && let Some(s) = p.stmt.as_ref()
        {
            match badparams::verdict(s, &missing) {
                badparams::Verdict::Fails(e) => return Err(e),
                badparams::Verdict::Accepted => {
                    for (i, _) in &missing {
                        p.param_types[*i] = DataType::Text;
                    }
                    accepted = true;
                }
                badparams::Verdict::Unmodelled => {}
            }
        }
        // A superuser's DML on a system catalog the engine derives: the query it runs types
        // its parameters; it returns no rows.
        if let Some(q) = p.stmt.as_ref().and_then(inner).and_then(ddl::catalog_dml_query) {
            let types = p.param_types.clone();
            p.param_types = self.with_ctx(&[], |ctx| {
                Binder::new(ctx, types).bind_statement(&q).map(|b| b.params)
            })?;
            p.plans.lock().fixed_result = Some(ResultRow::of(&self.visible_catalog(), &[]));
        } else if p.is_query()
            && let Some((parsed, version, path, who, custom)) = self.param_parsed(sql, param_oids)
        {
            // Bound by an earlier Parse of the text, as binding it now would (`litplan`).
            // (Debug builds: binding it now gives that.)
            #[cfg(debug_assertions)]
            if let Some(stmt) = p.stmt.as_ref() {
                self.infer_params = true;
                let own = crate::sql::literals::uncounted(|| self.bound(&p, stmt, &[]));
                self.infer_params = false;
                *p.bound.lock() = None;
                let own = own.expect("a kept Parse binding binds again");
                // (A call that planning ran, or left to run, is in it as the value it gave or as it stands.)
                let ran = |b: &BoundQuery| b.procs.calls.is_some() || b.procs.deferred || b.procs.folded || b.procs.ends;
                assert!(
                    ran(&own) || ran(&parsed.bq) || litplan::same_plan(&own, &parsed.bq, &[], &[]) || !self.param_reads_same(sql, param_oids),
                    "kept Parse binding of {sql:?}: {:?}, bound now: {:?}",
                    parsed.bq.plan,
                    own.plan
                );
                assert_eq!(own.params, parsed.param_types, "parameter types of {sql:?}");
            }
            p.param_types = parsed.param_types;
            let mut plans = p.plans.lock();
            plans.proc_deferred = parsed.bq.procs.deferred || parsed.bq.procs.ends;
            plans.procs = parsed.bq.procs.deferred || parsed.bq.procs.folded;
            plans.param_oids = parsed.param_oids;
            plans.fixed_result = parsed.fixed_result;
            plans.parse_oids = Some(param_oids.into());
            plans.fresh_generic = custom;
            drop(plans);
            *p.bound.lock() = Some((version, path, who, parsed.bq));
        } else if p.is_query() {
            // (Taken and put back: a statement of 65,535 VALUES rows is a big tree to copy.)
            let stmt = p.stmt.take().unwrap();
            {
                let cat = self.visible_catalog();
                p.plans.lock().param_oids = param_oids
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| cat.domain_type(**o).is_some())
                    .map(|(i, o)| (i, *o))
                    .collect();
            }
            self.infer_params = true;
            self.defer_procs = true;
            let notices = self.notices.len();
            let (b, reads) = crate::sql::literals::recording(|| self.bound(&p, &stmt, &[]));
            let unplanned = self.last_unplanned.take();
            let keep = b.is_ok() && self.notices.len() == notices;
            self.infer_params = false;
            self.defer_procs = false;
            p.param_types = match b {
                Ok(b) => {
                    let cat = self.visible_catalog();
                    let mut oids: Vec<(usize, u32)> = param_oids
                        .iter()
                        .enumerate()
                        .filter(|(_, o)| cat.domain_type(**o).is_some())
                        .map(|(i, o)| (i, *o))
                        .collect();
                    for d in &b.param_domains {
                        if !oids.iter().any(|(j, _)| *j == d.0) {
                            oids.push(*d);
                        }
                    }
                    let mut plans = p.plans.lock();
                    plans.param_oids = oids;
                    plans.proc_deferred = b.procs.deferred || b.procs.ends;
                    plans.procs = b.procs.deferred || b.procs.folded;
                    plans.fixed_result = Some(ResultRow::of(&self.visible_catalog(), &b.cols));
                    drop(plans);
                    b.params.clone()
                }
                Err(e) => {
                    let (params, cols) = self.analyzed_params(&stmt, &p.param_types, e)?;
                    if !cols.is_empty() {
                        p.plans.lock().fixed_result = Some(ResultRow::of(&self.visible_catalog(), &cols));
                    }
                    params
                }
            };
            // The query as written types its parameters, before rules rewrite it (an INSERT
            // a DO INSTEAD NOTHING rule drops still has its $n).
            let used = param_numbers(&stmt, sql);
            let max = used.iter().copied().max().unwrap_or(0).max(0) as usize;
            if p.param_types.len() < max {
                let types = p.param_types.clone();
                if let Ok(t) = self.with_ctx(&[], |ctx| {
                    let mut b = Binder::new(ctx, types);
                    b.unplanned = true;
                    b.rule_validate = true;
                    b.bind_statement(&stmt).map(|q| q.params)
                }) && t.len() > p.param_types.len()
                {
                    p.param_types = t;
                }
            }
            if stmt.node.is_some() {
                check_unused_params(p.param_types.len(), &used, |i| {
                    param_oids.get(i).is_some_and(|o| *o != 0)
                })?;
            }
            let bound = p.bound.lock().as_ref().map(|b| b.3.clone());
            if let Some(bq) = bound.filter(|bq| keep && bq.params == p.param_types) {
                let plans = p.plans.lock();
                let parsed = litplan::Parsed {
                    param_types: p.param_types.clone(),
                    param_oids: plans.param_oids.clone(),
                    fixed_result: plans.fixed_result.clone(),
                    bq,
                };
                drop(plans);
                let custom = self.param_keep(sql, param_oids, parsed, reads, unplanned);
                p.plans.lock().fresh_generic = custom;
            }
            p.plans.lock().parse_oids = Some(param_oids.into());
            *p.stmt = Some(stmt);
        } else if let Some(NodeEnum::CallStmt(c)) = p.stmt.as_ref().and_then(inner).cloned() {
            // CALL: parameter types from the procedure's.
            let max = max_param(p.stmt.as_ref().unwrap(), sql);
            while p.param_types.len() < max {
                p.param_types.push(DataType::Unknown);
            }
            let types = p.param_types.clone();
            let inferred = self.with_ctx(&[], |ctx| {
                let mut b = crate::sql::binder::Binder::new(ctx, types);
                let fc = c
                    .funccall
                    .as_deref()
                    .ok_or_else(|| Error::new(code::SYNTAX_ERROR, "syntax error in CALL"))?;
                let fname = crate::sql::binder::ast::names(&fc.funcname);
                let (schema, name) = match fname.as_slice() {
                    [s, n] => (Some(s.as_str()), n.as_str()),
                    _ => (None, fname.last().map(String::as_str).unwrap_or("")),
                };
                b.resolve_routine(schema, name, &fc.args, fc.func_variadic, fc.location, true)?;
                Ok(b.params)
            })?;
            p.param_types = inferred
                .into_iter()
                .map(|t| {
                    if matches!(t, DataType::Unknown) {
                        DataType::Text
                    } else {
                        t
                    }
                })
                .collect();
        } else if let Some(n) = p.stmt.as_ref() {
            // A utility statement's parameters are those of the query parse analysis looks
            // into: EXPLAIN's, CREATE TABLE AS's, DECLARE CURSOR's (transformStmt; others,
            // such as PREPARE ... AS or COPY (query), stay utility statements, whose $n
            // nothing types: ParameterDescription lists only the Parse message's).
            fn analyzed(n: &Node) -> Option<&Node> {
                match inner(n)? {
                    NodeEnum::ExplainStmt(ex) => analyzed(ex.query.as_deref()?),
                    NodeEnum::CreateTableAsStmt(c) => analyzed(c.query.as_deref()?),
                    NodeEnum::DeclareCursorStmt(d) => analyzed(d.query.as_deref()?),
                    NodeEnum::SelectStmt(_)
                    | NodeEnum::InsertStmt(_)
                    | NodeEnum::UpdateStmt(_)
                    | NodeEnum::DeleteStmt(_)
                    | NodeEnum::MergeStmt(_) => Some(n),
                    _ => None,
                }
            }
            if let Some(q) = analyzed(n) {
                // transformCreateTableAsStmt.
                if let Some(NodeEnum::CreateTableAsStmt(c)) = inner(n)
                    && c.objtype == pb::ObjectType::ObjectMatview as i32
                    && max_param(q, sql) > 0
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "materialized views may not be defined using bound parameters",
                    ));
                }
                // (It types $n and locks the tables; its errors wait for execution.)
                let types = p.param_types.clone();
                match self.analyzed(q, &types) {
                    Ok(b) => p.param_types = b.params,
                    Err(e) if matches!(e.code, code::LOCK_NOT_AVAILABLE | code::QUERY_CANCELED | code::DEADLOCK_DETECTED) => return Err(e),
                    Err(_) => {}
                }
                let max = max_param(q, sql);
                while p.param_types.len() < max {
                    p.param_types.push(DataType::Text);
                }
            }
            for t in &mut p.param_types {
                if matches!(t, DataType::Unknown) {
                    *t = DataType::Text;
                }
            }
        }
        if !missing.is_empty() {
            missing_param_types(&mut p, sql, &missing, accepted)?;
        }
        Ok(Arc::new(p))
    }

    /// Result columns of a statement, without running it.
    pub fn describe(&mut self, p: &Arc<Prepared>) -> Result<Option<Arc<[OutCol]>>> {
        // (Describe doesn't plan: PL/pgSQL calls the planner runs wait for the Bind.)
        let defer = std::mem::replace(&mut self.defer_procs, true);
        let r = crate::stack::grow(|| self.describe_here(p));
        self.defer_procs = defer;
        r
    }

    fn describe_here(&mut self, p: &Arc<Prepared>) -> Result<Option<Arc<[OutCol]>>> {
        // (`pg_temp` is this session's while it binds, on a thread another session may
        // have run on: an embedder's Parse / Describe before any execute.)
        crate::catalog::set_session_temp_schema_of(self.state.proc.number());
        let Some(stmt) = p.stmt.as_ref() else {
            return Ok(None);
        };
        let r = (|| -> Result<Option<Arc<[OutCol]>>> {
            match inner(stmt) {
                // (DML on a derived system catalog: no RETURNING, no rows.)
                Some(n) if ddl::catalog_dml_query(n).is_some() => Ok(None),
                // (Describe doesn't plan: what fails only when planned, ON CONFLICT's arbiter
                // inference say, is described by the statement's analysis.)
                Some(NodeEnum::SelectStmt(_)) => Ok(Some(match self.bound(p, stmt, &[]) {
                    Ok(b) => b.cols.clone(),
                    Err(e) if is_result_change(&e) => return Err(e),
                    Err(_) if let Some(e) = self.stale_param_error(p, stmt) => return Err(e),
                    Err(e) => {
                        self.generic_failed = true;
                        self.analyzed_params(stmt, &p.param_types, e)?.1.into()
                    }
                })),
                Some(
                    NodeEnum::InsertStmt(_)
                    | NodeEnum::UpdateStmt(_)
                    | NodeEnum::DeleteStmt(_)
                    | NodeEnum::MergeStmt(_),
                ) => {
                    // (One without RETURNING has no result row, PlanCacheComputeResultDesc's
                    // NULL: exec_describe_statement_message sends NoData without analysing it
                    // again, whatever the catalog has done since: a parameter's type dropped.)
                    let no_result = || {
                        use crate::sql::binder::ast::returning;
                        match inner(stmt) {
                            Some(NodeEnum::InsertStmt(s)) => returning(&s.returning_clause).is_empty(),
                            Some(NodeEnum::UpdateStmt(s)) => returning(&s.returning_clause).is_empty(),
                            Some(NodeEnum::DeleteStmt(s)) => returning(&s.returning_clause).is_empty(),
                            Some(NodeEnum::MergeStmt(s)) => returning(&s.returning_clause).is_empty(),
                            _ => false,
                        }
                    };
                    let cols = match self.bound(p, stmt, &[]) {
                        Ok(b) => b.cols.clone(),
                        Err(e) if is_result_change(&e) => return Err(e),
                        Err(_) if no_result() => {
                            self.generic_failed = true;
                            return Ok(None);
                        }
                        Err(_) if let Some(e) = self.stale_param_error(p, stmt) => return Err(e),
                        Err(e) => {
                            self.generic_failed = true;
                            self.analyzed_params(stmt, &p.param_types, e)?.1.into()
                        }
                    };
                    Ok((!cols.is_empty()).then_some(cols))
                }
                Some(NodeEnum::VariableShowStmt(s)) => Ok(Some(self.show_cols(&s.name).into())),
                Some(NodeEnum::ExplainStmt(e)) => {
                    // (ExplainResultDesc: json for FORMAT JSON, xml for XML, else text.)
                    let format = e.options.iter().find_map(|o| match inner(o) {
                        Some(NodeEnum::DefElem(d)) if d.defname == "format" => {
                            match d.arg.as_deref().and_then(inner) {
                                Some(NodeEnum::String(s)) => Some(s.sval.to_ascii_lowercase()),
                                _ => None,
                            }
                        }
                        _ => None,
                    });
                    let ty = match format.as_deref() {
                        Some("json") => DataType::Json,
                        Some("xml") => DataType::Xml,
                        _ => DataType::Text,
                    };
                    Ok(Some(Arc::from([OutCol::new("QUERY PLAN", ty)])))
                }
                Some(NodeEnum::CallStmt(c)) => {
                    // A procedure with output parameters returns them as one row.
                    let nulls: Vec<Value> = vec![Value::Null; p.param_types.len()];
                    let f = self
                        .with_ctx(&nulls, |ctx| {
                            utility::bind_call_typed(ctx, c, &p.param_types)
                        })?
                        .0;
                    Ok((!f.out_cols.is_empty()).then(|| {
                        f.out_cols
                            .iter()
                            .map(|(n, t)| OutCol::new(n.clone(), t.clone()))
                            .collect()
                    }))
                }
                Some(NodeEnum::FetchStmt(f)) => Ok(self
                    .state
                    .cursors
                    .borrow()
                    .get(&f.portalname)
                    .map(|c| c.cols.as_slice().into())),
                Some(NodeEnum::ExecuteStmt(e)) => match self.prepared.get(&e.name).cloned() {
                    Some(inner_p) => self.describe(&inner_p),
                    None => Ok(None),
                },
                _ => Ok(None),
            }
        })();
        if r.is_err() {
            self.on_error();
        }
        r
    }

    /// Describe's analysis of a statement one of whose parameters' types is gone (dropped
    /// since the Parse, an enum a migration made again): RevalidateCachedQuery's analysis
    /// fails where it first looks the old oid up (`badparams`), not as the statement
    /// analysed with the type's namesake does.
    fn stale_param_error(&self, p: &Prepared, stmt: &Node) -> Option<Error> {
        let cat = self.visible_catalog();
        let gone: Vec<(usize, u32)> = p
            .param_type_oids()
            .into_iter()
            .enumerate()
            .filter(|&(i, o)| {
                o >= crate::catalog::FIRST_USER_OID
                    && p.param_types.get(i).is_some_and(|t| t.missing_oid().is_none())
                    && cat.any_data_type(o).is_none()
            })
            .collect();
        if gone.is_empty() {
            return None;
        }
        match badparams::verdict(stmt, &gone) {
            badparams::Verdict::Fails(e) => Some(e),
            _ => None,
        }
    }

    /// Bind message: create a portal. `trailing`: the message has bytes after its result
    /// formats (pq_getmsgend's error, once the parameters are read).
    pub fn bind_message(
        &mut self,
        portal: &str,
        stmt: &str,
        params: Vec<Option<Vec<u8>>>,
        formats: &[i16],
        result_formats: Vec<i16>,
        trailing: bool,
    ) -> Result<()> {
        let params: smallvec::SmallVec<[Option<&[u8]>; 8]> = params.iter().map(|p| p.as_deref()).collect();
        self.bind_message_in(portal, stmt, &params, formats, result_formats, trailing)
    }

    /// `bind_message` with the parameters borrowed (a Bind message's, read in place).
    pub fn bind_message_in(
        &mut self,
        portal: &str,
        stmt: &str,
        params: &[Option<&[u8]>],
        formats: &[i16],
        result_formats: Vec<i16>,
        trailing: bool,
    ) -> Result<()> {
        let api = self.api_starts();
        self.waits_armed = false;
        let r = crate::stack::grow(|| self.bind_inner(portal, stmt, params, formats, result_formats, trailing));
        if r.is_err() {
            self.on_error();
        }
        self.api_ends(api);
        r
    }

    fn bind_inner(
        &mut self,
        portal: &str,
        stmt: &str,
        params: &[Option<&[u8]>],
        formats: &[i16],
        result_formats: Vec<i16>,
        trailing: bool,
    ) -> Result<()> {
        let Some(p) = self.prepared.get(stmt).cloned() else {
            return Err(missing_statement(stmt, "exec_bind_message"));
        };
        if formats.len() > 1 && formats.len() != params.len() {
            return Err(Error::new(
                code::PROTOCOL_VIOLATION,
                format!(
                    "bind message has {} parameter formats but {} parameters",
                    formats.len(),
                    params.len()
                ),
            ));
        }
        if params.len() != p.param_types.len() {
            return Err(Error::new(
                code::PROTOCOL_VIOLATION,
                format!(
                    "bind message supplies {} parameters, but prepared statement \"{stmt}\" requires {}",
                    params.len(),
                    p.param_types.len()
                ),
            ));
        }
        if self.status == TxnStatus::Failed && !ends_failed_txn(p.stmt.as_ref().and_then(inner)) {
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ).routine("exec_bind_message"));
        }
        // CreatePortal: a named portal can't replace one (or a cursor) of its name.
        if !portal.is_empty()
            && (self.portals.contains_key(portal) || self.state.cursors.borrow().contains_key(portal))
        {
            return Err(Error::new(code::DUPLICATE_CURSOR, format!("cursor \"{portal}\" already exists")));
        }
        // An object identifier type's input (regclassin, ...) looks its name up in the
        // transaction's catalog, through the search path; an enum's checks its labels.
        fn needs_names(t: &DataType) -> bool {
            use DataType as T;
            match t {
                T::Regclass
                | T::Regtype
                | T::Regproc
                | T::Regprocedure
                | T::Regnamespace
                | T::Regrole
                | T::Regconfig
                | T::Regdictionary
                | T::Regoper
                | T::Regoperator
                | T::Regcollation
                | T::Enum(..) => true,
                T::Array(e) => needs_names(e),
                // (A named composite's fields may be domains, which record_recv checks.)
                T::Row(r) => r.oid != 0 || r.fields.iter().any(|(_, t)| needs_names(t)),
                T::Range(r) | T::Multirange(r) => needs_names(&r.subtype),
                _ => false,
            }
        }
        let fmt = if p.param_types.iter().any(needs_names) {
            self.format_ctx()
        } else {
            self.state.settings.borrow().format_ctx()
        };
        let mut values = Vec::with_capacity(params.len());
        // Parameters of a domain type: their input is domain_in / domain_recv, which checks
        // the domain's constraints here, whether or not the statement reads them.
        let (domains, param_folds, procs) = {
            let plans = p.plans.lock();
            ((!plans.param_oids.is_empty()).then(|| plans.param_oids.clone()), plans.param_folds, plans.proc_deferred)
        };
        for (i, &raw) in params.iter().enumerate() {
            let f = match formats.len() {
                0 => 0,
                1 => formats[0],
                _ => formats.get(i).copied().unwrap_or(0),
            };
            if !matches!(f, 0 | 1) {
                return Err(Error::new(
                    code::INVALID_PARAMETER_VALUE,
                    format!("unsupported format code: {f}"),
                ));
            }
            let ty = &p.param_types[i];
            // bind_param_error_callback: an error names the parameter (a text one's value
            // as log_parameter_max_length_on_error allows).
            let param_err = |e: Error, text: Option<&str>| {
                let mut c = match portal {
                    "" => format!("unnamed portal parameter ${}", i + 1),
                    p => format!("portal \"{p}\" parameter ${}", i + 1),
                };
                if let Some(t) = text {
                    c.push_str(&format!(" = {}", param_log_string(t, &self.state)));
                }
                match e.context.as_deref().map(str::to_string) {
                    Some(old) => e.context(format!("{old}\n{c}")),
                    None => e.context(c),
                }
            };
            // (getTypeInputInfo / getTypeBinaryInputInfo of a type no oid has: only where
            // its input fails, which it always does. A statement prepared before its
            // parameter's type was dropped (and made again: an enum a migration recreated)
            // keeps the old oid, which no type has now.)
            let gone = ty.oid() >= crate::catalog::FIRST_USER_OID
                && ty.missing_oid().is_none()
                && self.visible_catalog().any_data_type(ty.oid()).is_none();
            let ty = &if gone { std::borrow::Cow::Owned(DataType::missing(ty.oid())) } else { std::borrow::Cow::Borrowed(ty) };
            let missing = |e: Error| match ty.missing_oid() {
                Some(o) => param_err(
                    missing_type(o, if f == 1 { "getTypeBinaryInputInfo" } else { "getTypeInputInfo" }),
                    None,
                ),
                None => e,
            };
            values.push(match raw {
                None if ty.missing_oid().is_some() => return Err(missing(Error::new(code::INTERNAL_ERROR, ""))),
                None => Value::Null,
                // Bytes the type's recv leaves over name the parameter; its own errors are its.
                Some(b) if f == 1 => crate::types::binary::decode(b, ty, &fmt)
                    .map_err(|e| match e.code {
                        code::INVALID_BINARY_REPRESENTATION
                            if e.message.starts_with("incorrect binary data format") =>
                        {
                            Error::new(
                                code::INVALID_BINARY_REPRESENTATION,
                                format!("incorrect binary data format in bind parameter {}", i + 1),
                            )
                        }
                        _ => e,
                    })
                    .map_err(|e| param_err(e, None))
                    .map_err(missing)?,
                // Text arrives in the client's encoding (pg_client_to_server, which checks it).
                Some(b) => {
                    let s = crate::types::mbconv::server::from_client(b, fmt.client_encoding, fmt.server_encoding)
                        .map_err(|e| param_err(e, None))?;
                    crate::types::text::parse_value(&s, ty, &fmt)
                        .map_err(|e| param_err(e, Some(&s)))
                        .map_err(missing)?
                }
            });
            if let Some(d) = domains.as_ref().and_then(|ds| ds.iter().find(|(j, _)| *j == i)).map(|(_, d)| *d) {
                let v = &values[i];
                let named = match portal {
                    "" => format!("unnamed portal parameter ${}", i + 1),
                    p => format!("portal \"{p}\" parameter ${}", i + 1),
                };
                self.ensure_txn();
                self.with_ctx(&[], |ctx| {
                    if let Some(dc) = crate::sql::binder::Binder::new(ctx, Vec::new()).domain_coerce(d)? {
                        dc.check(v, ctx)?;
                    }
                    Ok(())
                })
                .map_err(|e| e.context(named))?;
            }
        }
        if trailing {
            return Err(Error::new(code::PROTOCOL_VIOLATION, "invalid message format"));
        }
        self.generic_failed = false;
        let cols = self.describe(&p)?;
        let generic_failed = std::mem::take(&mut self.generic_failed);
        // PortalSetResultFormat's count check (after GetCachedPlan and PortalStart: an error
        // planning the query or starting its executor comes first).
        let mismatch = cols
            .as_ref()
            .is_some_and(|cols| result_formats.len() > 1 && result_formats.len() != cols.len());
        // GetCachedPlan: a query is planned at its Bind, and what planning raises (a constant
        // expression failing to fold, in the generic plan or in a custom one that has the
        // values in) fails the Bind; the portal keeps the plan for its Execute. A statement
        // whose generic binding stands and whose custom plans fold no value can't fail
        // there: the Execute plans it, as it would have.
        let folds = !values.is_empty()
            && p.is_query()
            && param_folds.unwrap_or_else(|| {
                let f = p.bound.lock().as_ref().is_some_and(|b| crate::sql::binder::fold::param_folds(&b.3.plan));
                p.plans.lock().param_folds = Some(f);
                f
            });
        // (A statement whose analysis left PL/pgSQL calls or reads of columns' ends for the
        // planner, `procs`: planning runs them, at the Bind.)
        let mut planned = None;
        // (A transaction's own snapshot is taken by its first Bind.)
        if p.is_query() && self.txn.as_ref().is_some_and(|t| t.borrow().snapshot_due()) {
            self.with_ctx(&[], |_| Ok(()))?;
        }
        if p.is_query()
            && !(mismatch || generic_failed || folds || procs)
            && let Some(stmt) = p.stmt.as_ref()
            && !changes_a_catalog(stmt)
        {
            // (Asked for only where the extension is loaded: the setting is looked up by its name.)
            let timed = self.state.cluster.statements().is_some() && crate::ext::pg_stat_statements::track_planning(&self.state);
            let started = timed.then(std::time::Instant::now);
            self.ensure_txn();
            let mut bq = self.planned(&p, stmt, &values)?.0;
            let mut rounds = Rounds::default();
            while !self.hold_plan(&bq, &values)? {
                bq = self.planned_again(&p, stmt, &values, &mut rounds)?;
            }
            planned = Some((bq, started.map(|s| s.elapsed()).unwrap_or_default()));
        }
        if p.is_query()
            && (mismatch || generic_failed || folds || procs)
            && let Some(stmt) = p.stmt.as_ref()
        {
            self.ensure_txn();
            let bq = self.as_utility(|me| me.locked_planned(&p, stmt, &values, true))?.0;
            if mismatch {
                self.with_ctx(&values, |ctx| bq.check_perms(ctx))?;
            }
            planned = Some((bq, Default::default()));
        }
        if let Some(cols) = &cols
            && mismatch
        {
            return Err(Error::new(
                code::PROTOCOL_VIOLATION,
                format!(
                    "bind message has {} result formats but query has {} columns",
                    result_formats.len(),
                    cols.len()
                ),
            ));
        }
        // (A format code that's neither text nor binary fails the first row an Execute
        // sends: printtup_prepare_info.)
        let bad_format = result_formats.iter().copied().find(|f| !matches!(f, 0 | 1));
        if portal.is_empty() {
            self.close_portal(portal)?;
        }
        // (PORTAL_ONE_SELECT is started here; what writes takes its snapshot when it runs.)
        let (snapshot, reads) = match &planned {
            Some((bq, _)) if matches!(p.stmt.as_ref().and_then(inner), Some(NodeEnum::SelectStmt(_))) && !bq.plan.writes() => {
                let alone = !self.portals.waits();
                (self.txn.as_ref().and_then(|t| t.borrow_mut().bind_snapshot(alone)), Some(bq.clone()))
            }
            _ => (None, None),
        };
        let catalog = planned.as_ref().and(self.txn.as_ref()).map(|t| t.borrow().with_catalog(|c| c.clone()));
        self.portals.insert(
            portal.to_string(),
            Portal {
                stmt: p,
                params: values,
                result_formats,
                bad_format,
                run: PortalRun::Ready,
                cols,
                lazy: None,
                planned,
                settings: None,
                over: catalog.as_ref().map(|c| c.version),
                knew: None,
                catalog,
                snapshot,
                reads,
                subxact: self.txn.as_ref().map_or(0, |t| t.borrow().subtxn_depth()),
            },
        );
        Ok(())
    }

    /// Execute message. Returns the outcome and whether the portal was suspended (more rows).
    pub fn execute_portal(&mut self, portal: &str, max_rows: usize) -> Result<(Outcome, bool)> {
        let api = self.api_starts();
        self.waits_armed = false;
        self.extended = true;
        let r = crate::stack::grow(|| self.execute_portal_here(portal, max_rows));
        self.api_ends(api);
        r
    }

    fn execute_portal_here(&mut self, portal: &str, max_rows: usize) -> Result<(Outcome, bool)> {
        let Some(mut pt) = self.portals.remove(portal) else {
            if self.state.cursors.borrow().contains_key(portal) {
                let r = self.execute_cursor_portal(portal, max_rows);
                if r.is_err() {
                    self.on_error();
                }
                return r;
            }
            let e = Error::new(
                code::INVALID_CURSOR_NAME,
                format!("portal \"{portal}\" does not exist"),
            ).routine("exec_execute_message");
            self.on_error();
            return Err(e);
        };
        // exec_execute_message refuses a failed transaction's commands (all but its end)
        // before PortalRun, which leaves the portal as it was.
        if self.status == TxnStatus::Failed
            && (pt.lazy.is_some()
                || matches!(pt.run, PortalRun::Held { .. })
                || !ends_failed_txn(pt.stmt.stmt.as_ref().and_then(inner)))
        {
            self.portals.insert(portal.to_string(), pt);
            self.on_error();
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ).routine("exec_execute_message"));
        }
        if let Some(lazy) = pt.lazy.take() {
            let r = self.execute_suspended(&mut pt, lazy, max_rows);
            if r.is_err() {
                pt.run = PortalRun::Done;
            }
            self.portals.insert(portal.to_string(), pt);
            if r.is_err() {
                self.on_error();
            }
            return r;
        }
        // Run already: PortalRun hands out the rows held, or refuses a portal that's done.
        if !matches!(pt.run, PortalRun::Ready) {
            let r = match pt.run.fetch(max_rows) {
                Some((rows, tag, more)) => {
                    Ok((Outcome::Done(QueryResult { cols: pt.cols.clone(), rows, tag }), more))
                }
                // (MarkPortalActive: a portal done or failed.)
                None => Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("portal \"{portal}\" cannot be run"),
                )),
            };
            self.portals.insert(portal.to_string(), pt);
            if r.is_err() {
                self.on_error();
            }
            return r;
        }
        let stmt = pt.stmt.clone();
        // (Lent for the run, not copied: the portal is out of `portals` meanwhile.)
        let params = std::mem::take(&mut pt.params);
        // A SELECT runs only as far as the row count (PortalRunSelect); its executor waits
        // in the portal for the next Execute.
        if max_rows > 0 && matches!(stmt.stmt.as_ref().and_then(inner), Some(NodeEnum::SelectStmt(_))) {
            self.fetch_limit = max_rows;
        }
        self.portal_plan = pt.planned.take();
        self.portal_settings = pt.settings.take();
        let bound = pt.catalog.clone();
        self.portal_catalog = pt.catalog.take();
        self.portal_snapshot = pt.snapshot.take();
        let ends = self.state.txn_ends.get();
        let out = self.execute_with(&stmt, &params, max_rows);
        // A transaction the statement ended itself (a procedure's COMMIT) took the other
        // portals; COMMIT, ROLLBACK and the like end theirs after the run, this one with it
        // (exec_execute_message's finish_xact_command), as an error does out of a block.
        // (VACUUM commits as it goes; DISCARD ALL is committed at once.)
        let node = stmt.stmt.as_ref().and_then(inner);
        let ended = self.state.txn_ends.get() != ends
            || out.is_ok() && matches!(node, Some(NodeEnum::VacuumStmt(v)) if v.is_vacuumcmd);
        if ended {
            self.portals.clear();
        }
        let gone = match node {
            Some(NodeEnum::TransactionStmt(t)) if out.is_ok() => {
                self.exec_ended_txn = ended;
                ended || self.leaves_savepoint(t, &mut pt)
            }
            Some(NodeEnum::DiscardStmt(d)) if out.is_ok() => d.target == pb::DiscardMode::DiscardAll as i32,
            _ => ended && out.is_err(),
        };
        pt.params = params;
        self.portal_plan = None;
        self.portal_settings = None;
        self.portal_catalog = None;
        if self.portal_snapshot.take().is_some() {
            self.bound_gone();
        }
        self.fetch_limit = 0;
        pt.lazy = self.suspended.take();
        if let (Some(_), Some(over), Some(t)) = (&pt.lazy, pt.over, &self.txn) {
            pt.knew = t.borrow().heard_since(over).cloned();
            pt.catalog = bound;
        }
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                pt.run = PortalRun::Done;
                if !gone {
                    self.portals.insert(portal.to_string(), pt);
                }
                return Err(e);
            }
        };
        let r = match out {
            // A SELECT whose rows went to the client as it made them (`sent`): suspended
            // when it made as many as were asked for (its executor in `lazy`, or at its end
            // without knowing it), else at its end.
            Outcome::Done(r) if r.cols.is_some() && self.sent.is_some() => {
                let more = max_rows > 0 && self.sent == Some(max_rows);
                if pt.lazy.is_none() {
                    pt.run = PortalRun::held(VecDeque::new(), &r.tag, !more);
                }
                (Outcome::Done(r), more)
            }
            // Rows made to the statement's end, held for this Execute and the next.
            Outcome::Done(mut r) if r.cols.is_some() => {
                pt.run = PortalRun::held(std::mem::take(&mut r.rows).into(), &r.tag, false);
                let (rows, tag, more) = pt.run.fetch(max_rows).expect("held rows");
                r.rows = rows;
                r.tag = tag;
                (Outcome::Done(r), more)
            }
            o => {
                pt.run = PortalRun::Done;
                (o, false)
            }
        };
        if !gone {
            self.portals.insert(portal.to_string(), pt);
        }
        Ok(r)
    }

    /// Portal `pt` has run `t`: whether a ROLLBACK TO took the portal with the savepoint levels
    /// it left (one RELEASE leaves is its parent's).
    fn leaves_savepoint(&self, t: &pb::TransactionStmt, pt: &mut Portal) -> bool {
        use pb::TransactionStmtKind as K;
        let depth = self.txn.as_ref().map_or(0, |t| t.borrow().subtxn_depth());
        match K::try_from(t.kind) {
            Ok(K::TransStmtRollbackTo) => pt.subxact >= depth,
            Ok(K::TransStmtRelease) => {
                pt.subxact = pt.subxact.min(depth);
                false
            }
            _ => false,
        }
    }

    /// FETCH / MOVE on a portal the protocol bound (one namespace with cursors): forward
    /// only, as a portal made without SCROLL. None: no such portal.
    pub(super) fn fetch_protocol_portal(
        &mut self,
        s: &pb::FetchStmt,
    ) -> Result<Option<QueryResult>> {
        use pb::FetchDirection as D;
        if !self.portals.contains_key(&s.portalname) {
            return Ok(None);
        }
        let dir = D::try_from(s.direction).unwrap_or(D::FetchForward);
        let count = match dir {
            D::FetchForward if s.how_many >= 0 => s.how_many,
            D::FetchAbsolute | D::FetchRelative if s.how_many > 0 => {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "cursor can only scan forward",
                )
                .hint("Declare it with SCROLL option to enable backward scan."));
            }
            _ => {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cursor can only scan forward",
                )
                .hint("Declare it with SCROLL option to enable backward scan."));
            }
        };
        // A SELECT an Execute suspended: its executor makes the rows FETCH / MOVE pass.
        if self.portals[&s.portalname].lazy.is_some() && count > 0 {
            let mut pt = self.portals.remove(&s.portalname).unwrap();
            let lazy = pt.lazy.take().unwrap();
            let n = if count >= i32::MAX as i64 { 0 } else { count as usize };
            let r = self.execute_suspended(&mut pt, lazy, n);
            if r.is_err() {
                pt.run = PortalRun::Done;
            }
            let cols = pt.cols.clone().unwrap_or_default();
            self.portals.insert(s.portalname.clone(), pt);
            let rows = match r? {
                (Outcome::Done(r), _) => r.rows,
                _ => Vec::new(),
            };
            return Ok(Some(if s.ismove {
                QueryResult::command(format!("MOVE {}", rows.len()))
            } else {
                let tag = format!("FETCH {}", rows.len());
                QueryResult::rows(cols, rows, tag)
            }));
        }
        // (PortalRunFetch's MarkPortalActive: a portal done or failed.)
        if matches!(self.portals[&s.portalname].run, PortalRun::Done) {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!("portal \"{}\" cannot be run", s.portalname),
            ));
        }
        // (PortalRunFetch's default strategy: a statement that returns no rows isn't run.)
        if self.portals[&s.portalname].cols.is_none() {
            return Err(Error::new(code::INTERNAL_ERROR, "unsupported portal strategy"));
        }
        if matches!(self.portals[&s.portalname].run, PortalRun::Ready) {
            // Run it, keeping every row in the portal for this FETCH and what follows.
            let (o, _) = self.execute_portal(&s.portalname, 0)?;
            let Some(pt) = self.portals.get_mut(&s.portalname) else {
                return Err(crate::error::internal(format!("portal \"{}\" ended while it ran", s.portalname)));
            };
            if let Outcome::Done(r) = o
                && matches!(pt.run, PortalRun::Held { .. })
            {
                pt.run = PortalRun::held(r.rows.into(), &r.tag, false);
            }
        }
        let pt = self.portals.get_mut(&s.portalname).unwrap();
        let rows = match count {
            0 => Vec::new(),
            n => pt.run.fetch(n as usize).map(|(rows, _, _)| rows).unwrap_or_default(),
        };
        let cols = pt.cols.clone().unwrap_or_default();
        Ok(Some(if s.ismove {
            QueryResult::command(format!("MOVE {}", rows.len()))
        } else {
            let tag = format!("FETCH {}", rows.len());
            QueryResult::rows(cols, rows, tag)
        }))
    }

    /// Execute on a portal whose SELECT was suspended: its next `max_rows` rows (0: the rest).
    fn execute_suspended(
        &mut self,
        pt: &mut Portal,
        mut lazy: Box<cursor::Lazy>,
        max_rows: usize,
    ) -> Result<(Outcome, bool)> {
        if self.status == TxnStatus::Failed {
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ).routine("exec_execute_message"));
        }
        let mut rows = Vec::new();
        let mut sink = self.row_sink.take();
        let cols = pt.cols.clone().unwrap_or_default();
        let mut sent = None;
        self.state.bodies_anew.set(pt.over);
        *self.state.knew.borrow_mut() = Some(pt.knew.clone());
        if let (Some(was), Some(t)) = (&pt.catalog, &self.txn) {
            self.state.started.replace(plandeps::Started::of(was, false, &t.borrow()));
        }
        let r = self.with_ctx(&pt.params.clone(), |ctx| match sink.as_deref_mut() {
            Some(k) => {
                let mut feed = sink::Feed::new(k, &cols);
                sent = Some(0);
                feed.sink.begin(&cols)?;
                let r = lazy.each_row(ctx, max_rows, |r, ctx| feed.row(ctx, r));
                sent = Some(feed.sent);
                r
            }
            None => lazy.next_rows(ctx, max_rows, &mut rows),
        });
        self.state.bodies_anew.set(None);
        *self.state.knew.borrow_mut() = None;
        self.state.started.take();
        self.row_sink = sink;
        self.sent = sent;
        // (The rows made before an error went out before it.)
        let done = r?;
        let count = sent.unwrap_or(rows.len());
        let more = max_rows > 0 && count == max_rows;
        if done {
            // (Run to its end, it stays there: Execute again returns no rows.)
            pt.run = PortalRun::held(VecDeque::new(), "SELECT 0", !more);
        }
        pt.lazy = Some(lazy);
        let tag = format!("SELECT {count}");
        Ok((Outcome::Done(QueryResult { cols: pt.cols.clone(), rows, tag }), more))
    }

    /// Execute on a cursor DECLARE made (cursors are portals, in one namespace with the
    /// protocol's): the next `max_rows` rows (all for 0), tagged as its SELECT; suspended
    /// unless it ran out of rows.
    fn execute_cursor_portal(&mut self, name: &str, max_rows: usize) -> Result<(Outcome, bool)> {
        if self.status == TxnStatus::Failed {
            return Err(Error::new(
                code::IN_FAILED_SQL_TRANSACTION,
                "current transaction is aborted, commands ignored until end of transaction block",
            ).routine("exec_execute_message"));
        }
        let count = if max_rows == 0 { i64::MAX } else { max_rows as i64 };
        let got = self.with_ctx(&[], |ctx| {
            cursor::fetch(ctx, name, pb::FetchDirection::FetchForward, count, true)
        })?;
        let Some((rows, cols, _)) = got else {
            return Err(Error::new(
                code::INVALID_CURSOR_NAME,
                format!("portal \"{name}\" does not exist"),
            ).routine("exec_execute_message"));
        };
        let more = max_rows > 0 && rows.len() == max_rows;
        let tag = format!("SELECT {}", rows.len());
        Ok((Outcome::Done(QueryResult::rows(cols, rows, tag)), more))
    }

    /// A portal's result columns for Describe: a bound one's, or a cursor's (in text).
    pub fn portal_cols(&self, name: &str) -> Option<(Option<Arc<[OutCol]>>, Vec<i16>)> {
        if let Some(pt) = self.portals.get(name) {
            return Some((pt.cols.clone(), pt.result_formats.clone()));
        }
        self.state
            .cursors
            .borrow()
            .get(name)
            .map(|c| (Some(c.cols.as_slice().into()), Vec::new()))
    }

    pub fn close_statement(&mut self, name: &str) {
        self.prepared.remove(name);
        self.prepared_meta.remove(name);
        self.prepared_listed = false;
    }

    /// A bound SELECT was run or closed: its snapshot isn't kept any longer, unless another waits.
    fn bound_gone(&self) {
        if !self.portals.waits() && let Some(t) = &self.txn {
            t.borrow_mut().bound_run();
        }
    }

    /// Close message on a portal: a bound one, or a cursor.
    pub fn close_portal(&mut self, name: &str) -> Result<()> {
        if let Some(mut pt) = self.portals.remove(name) {
            if pt.snapshot.is_some() {
                self.bound_gone();
            }
            if self.status != TxnStatus::Failed && let Some(lazy) = &mut pt.lazy {
                lazy.close()?;
            }
        } else if let Some(c) = self.state.cursors.borrow_mut().remove(name)
            && self.status != TxnStatus::Failed
        {
            c.close()?;
        }
        Ok(())
    }

    /// A simple query's statement is about to run: it does in the unnamed portal, replacing the one bound
    /// (exec_simple_query's CreatePortal and PortalDrop).
    #[inline]
    pub fn drop_unnamed_portal(&mut self) -> Result<()> {
        if self.portals.unnamed.is_none() {
            return Ok(());
        }
        self.close_portal("").inspect_err(|_| self.on_error())
    }

    /// Sync: end an implicit transaction, and with it its portals (the unnamed one too). In
    /// a transaction block the portals stay till its end: an Execute after the Sync goes on
    /// with a suspended unnamed portal.
    pub fn sync(&mut self) -> Result<()> {
        self.pipelining = false;
        self.extended = false;
        if !matches!(self.status, TxnStatus::InBlock | TxnStatus::Failed)
            && let Err(e) = self.close_portal("")
        {
            self.on_error();
            return Err(e);
        }
        let r = self.end_batch();
        if self.status == TxnStatus::Idle {
            self.portals.clear();
        }
        r
    }

    // ── transactions ──

    fn transaction_stmt(&mut self, t: &pb::TransactionStmt) -> Result<QueryResult> {
        use pb::TransactionStmtKind as K;
        let kind = K::try_from(t.kind).unwrap_or(K::TransStmtBegin);
        match kind {
            K::TransStmtBegin | K::TransStmtStart => {
                let tag = if kind == K::TransStmtStart {
                    "START TRANSACTION"
                } else {
                    "BEGIN"
                };
                if self.status != TxnStatus::Idle {
                    self.raise_notice(warning(
                        code::ACTIVE_SQL_TRANSACTION,
                        "there is already a transaction in progress",
                    ));
                    // (Its options are SET LOCALs all the same, checked as SET TRANSACTION's are.)
                    if !t.options.is_empty() {
                        self.set_transaction(&t.options)?;
                    }
                    return Ok(QueryResult::command(tag));
                }
                if self.txn.is_some() {
                    // The implicit block's transaction (a multi-statement query's, a
                    // pipeline's) becomes the block: the statements before join it, and the
                    // options are SET LOCALs in it, checked as SET TRANSACTION's are
                    // (BeginTransactionBlock in TBLOCK_IMPLICIT_INPROGRESS).
                    self.set_txn_options(&t.options)?;
                    self.implicit = false;
                } else {
                    // (Over what SET TRANSACTION gave the implicit block before it.)
                    let (mut iso, mut ro) =
                        self.txn_opts.unwrap_or_else(|| self.default_txn_opts());
                    apply_txn_options(&t.options, &mut iso, &mut ro)?;
                    default_deferrable(&self.state);
                    set_deferrable(&self.state, &t.options);
                    self.txn_time = self.txn_start_time();
                    self.txn_opts = Some((iso, ro));
                    self.state.settings.borrow_mut().start_limits();
                }
                self.chain_base = None;
                self.status = TxnStatus::InBlock;
                Ok(QueryResult::command(tag))
            }
            K::TransStmtCommit => {
                if t.chain {
                    return self.chain(true);
                }
                let failed = self.status == TxnStatus::Failed;
                // (An implicit transaction, of a multi-statement query too, isn't one:
                // EndTransactionBlock's TBLOCK_IMPLICIT_INPROGRESS or TBLOCK_STARTED.)
                if self.status == TxnStatus::Idle {
                    let line = if self.multi_stmt || self.pipelining { 4073 } else { 4152 };
                    self.raise_notice(
                        warning(code::NO_ACTIVE_SQL_TRANSACTION, "there is no transaction in progress")
                            .routine_at("EndTransactionBlock", line),
                    );
                }
                self.finish_txn_untimed(!failed)?;
                Ok(QueryResult::command(if failed {
                    "ROLLBACK"
                } else {
                    "COMMIT"
                }))
            }
            K::TransStmtRollback => {
                if t.chain {
                    return self.chain(false);
                }
                if self.status == TxnStatus::Idle {
                    self.raise_notice(
                        warning(code::NO_ACTIVE_SQL_TRANSACTION, "there is no transaction in progress")
                            .routine("UserAbortTransactionBlock"),
                    );
                }
                self.finish_txn_untimed(false)?;
                Ok(QueryResult::command("ROLLBACK"))
            }
            K::TransStmtSavepoint => {
                self.require_block("SAVEPOINT")?;
                self.ensure_txn();
                let ro = self.txn.as_ref().unwrap().borrow().read_only;
                self.txn
                    .as_ref()
                    .unwrap()
                    .borrow_mut()
                    .savepoint(&t.savepoint_name);
                let depth = self.txn.as_ref().unwrap().borrow().subtxn_depth();
                self.ro_stack.truncate(depth.saturating_sub(1));
                self.ro_stack.push(ro);
                self.state.settings.borrow_mut().subxact_begin(depth);
                Ok(QueryResult::command("SAVEPOINT"))
            }
            K::TransStmtRelease => {
                self.require_block("RELEASE SAVEPOINT")?;
                self.ensure_txn();
                let before = self.txn.as_ref().unwrap().borrow().subtxn_depth();
                self.txn
                    .as_ref()
                    .unwrap()
                    .borrow_mut()
                    .release_savepoint(&t.savepoint_name)?;
                let depth = self.txn.as_ref().unwrap().borrow().subtxn_depth();
                crate::ext::postgres_fdw::connection::subxacts_end(&self.state, before + 1, depth + 2, true)?;
                self.state.settings.borrow_mut().subxact_commit(depth);
                self.restore_read_only(depth, depth);
                self.portals.release_to(depth);
                cursor::end_subtransactions(&self.state, depth + 1, true);
                Ok(QueryResult::command("RELEASE"))
            }
            K::TransStmtRollbackTo => {
                self.require_block("ROLLBACK TO SAVEPOINT")?;
                self.ensure_txn();
                let before = self.txn.as_ref().unwrap().borrow().subtxn_depth();
                self.txn
                    .as_ref()
                    .unwrap()
                    .borrow_mut()
                    .rollback_to(&t.savepoint_name)?;
                let depth = self.txn.as_ref().unwrap().borrow().subtxn_depth();
                let _ = crate::ext::postgres_fdw::connection::subxacts_end(&self.state, before + 1, depth + 1, false);
                self.state.settings.borrow_mut().subxact_abort(depth);
                self.restore_read_only(depth.saturating_sub(1), depth);
                self.portals.roll_back_to(depth);
                cursor::end_subtransactions(&self.state, depth, false);
                self.status = TxnStatus::InBlock;
                Ok(QueryResult::command("ROLLBACK"))
            }
            // PREPARE TRANSACTION ends the block; preparing it then fails here.
            K::TransStmtPrepare if self.status == TxnStatus::Failed => {
                self.finish_txn(false)?;
                Ok(QueryResult::command("ROLLBACK"))
            }
            K::TransStmtPrepare if self.status == TxnStatus::InBlock => {
                self.prepare_txn(&t.gid)?;
                Ok(QueryResult::command("PREPARE TRANSACTION"))
            }
            // FinishPreparedTransaction (PreventInTransactionBlock first).
            K::TransStmtCommitPrepared | K::TransStmtRollbackPrepared => {
                let commit = kind == K::TransStmtCommitPrepared;
                let what = if commit { "COMMIT PREPARED" } else { "ROLLBACK PREPARED" };
                // (A multi-statement query string is an implicit block too.)
                if self.in_block() {
                    return Err(Error::new(
                        code::ACTIVE_SQL_TRANSACTION,
                        format!("{what} cannot run inside a transaction block"),
                    ));
                }
                self.finish_prepared(&t.gid, commit)?;
                Ok(QueryResult::command(what))
            }
            // Outside a block (EndTransactionBlock's warning; no PREPARE result tag).
            K::TransStmtPrepare => {
                // (PrepareTransactionBlock's EndTransactionBlock, as COMMIT's.)
                let line = if self.multi_stmt || self.pipelining { 4073 } else { 4152 };
                self.raise_notice(
                    warning(code::NO_ACTIVE_SQL_TRANSACTION, "there is no transaction in progress")
                        .routine_at("EndTransactionBlock", line),
                );
                Ok(QueryResult::command("ROLLBACK"))
            }
            _ => Err(crate::error::unsupported("this transaction command")),
        }
    }

    /// COMMIT AND CHAIN / ROLLBACK AND CHAIN: a new transaction with the same options.
    fn chain(&mut self, commit: bool) -> Result<QueryResult> {
        if self.status == TxnStatus::Idle {
            let what = if commit {
                "COMMIT AND CHAIN"
            } else {
                "ROLLBACK AND CHAIN"
            };
            return Err(Error::new(
                code::NO_ACTIVE_SQL_TRANSACTION,
                format!("{what} can only be used in transaction blocks"),
            ));
        }
        let failed = self.status == TxnStatus::Failed;
        // The chained transaction takes the ending one's characteristics
        // (SaveTransactionCharacteristics). A failed one's abort already put back those its
        // BEGIN or SET TRANSACTION set to what it started with: the defaults, or what the chain
        // that started it gave (set directly, not undone); an error in a savepoint undid only
        // the subtransaction's.
        let (opts, deferrable) = if failed && self.top_aborted {
            match self.chain_base {
                Some((iso, ro, d)) => (Some((iso, ro)), Some(d)),
                None => (None, None),
            }
        } else {
            let opts = self.txn.as_ref().map(|t| {
                let t = t.borrow();
                (t.isolation, t.read_only)
            });
            (opts.or(self.txn_opts), Some(self.state.settings.borrow().bool("transaction_deferrable")))
        };
        self.finish_txn(commit && !failed)?;
        self.status = TxnStatus::InBlock;
        self.txn_opts = opts;
        self.state.settings.borrow_mut().start_limits();
        match deferrable {
            Some(d) => {
                let mut st = self.state.settings.borrow_mut();
                let _ = st.set("transaction_deferrable", Some(if d { "on" } else { "off" }), true, true);
                st.changed.retain(|n| n != "transaction_deferrable");
            }
            None => default_deferrable(&self.state),
        }
        let (iso, ro) = opts.unwrap_or_else(|| self.default_txn_opts());
        self.chain_base = Some((iso, ro, self.state.settings.borrow().bool("transaction_deferrable")));
        self.txn_time = Self::now();
        Ok(QueryResult::command(if commit && !failed {
            "COMMIT"
        } else {
            "ROLLBACK"
        }))
    }

    /// SET CONSTRAINTS { ALL | name, ... } { DEFERRED | IMMEDIATE }.
    fn set_constraints(&mut self, s: &pb::ConstraintsSetStmt) -> Result<QueryResult> {
        if self.status == TxnStatus::Idle {
            self.raise_notice(warning(
                code::NO_ACTIVE_SQL_TRANSACTION,
                "SET CONSTRAINTS can only be used in transaction blocks",
            ));
        }
        let names: Vec<(Option<String>, String)> = s
            .constraints
            .iter()
            .filter_map(|n| match &n.node {
                Some(NodeEnum::RangeVar(rv)) => Some((
                    (!rv.schemaname.is_empty()).then(|| rv.schemaname.clone()),
                    rv.relname.clone(),
                )),
                _ => None,
            })
            .collect();
        let deferred = s.deferred;
        self.with_ctx(&[], |ctx| {
            let cat = ctx.catalog();
            let mut oids = std::collections::HashSet::new();
            for (schema, name) in &names {
                let schemas = match schema {
                    Some(s) => vec![ctx.search_path.namespace_oid(&cat, s)?],
                    None => cat.effective_path(&ctx.search_path),
                };
                let mut found = false;
                for sch in schemas {
                    for con in cat
                        .tables
                        .values()
                        .filter(|t| t.schema == sch)
                        .flat_map(|t| t.constraints.iter())
                        .filter(|c| &c.name == name)
                    {
                        if !con.deferral().0 {
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                format!("constraint \"{name}\" is not deferrable"),
                            ));
                        }
                        oids.insert(con.oid);
                        found = true;
                    }
                    // Constraint triggers are constraints too.
                    for x in cat.triggers.values().filter(|x| {
                        x.constraint
                            && &x.name == name
                            && cat.tables.get(&x.table).is_some_and(|t| t.schema == sch)
                    }) {
                        if !x.deferrable {
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                format!("constraint \"{name}\" is not deferrable"),
                            ));
                        }
                        oids.insert(x.oid);
                        found = true;
                    }
                    if found {
                        break;
                    }
                }
                if !found {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!("constraint \"{name}\" does not exist"),
                    ));
                }
            }
            // A partitioned table's constraint takes its partitions' along (conparentid).
            loop {
                let more: Vec<u32> = cat
                    .tables
                    .values()
                    .flat_map(|t| t.constraints.iter())
                    .filter(|c| c.parent != 0 && oids.contains(&c.parent) && !oids.contains(&c.oid))
                    .map(|c| c.oid)
                    .collect();
                if more.is_empty() {
                    break;
                }
                oids.extend(more);
            }
            {
                let mut txn = ctx.txn.borrow_mut();
                if names.is_empty() {
                    txn.all_deferred = Some(deferred);
                    txn.constraint_modes.clear();
                } else {
                    txn.constraint_modes
                        .extend(oids.iter().map(|o| (*o, deferred)));
                }
            }
            if !deferred {
                crate::exec::trigger::fire_deferred(ctx, (!names.is_empty()).then_some(&oids), true)?;
                crate::exec::dml::check_deferred(ctx, (!names.is_empty()).then_some(&oids), true)?;
            }
            Ok(())
        })?;
        Ok(QueryResult::command("SET CONSTRAINTS"))
    }

    /// After a subtransaction ends: transaction_read_only as savepoint `at` (0-based)
    /// found it, and the savepoints still open are `depth`.
    fn restore_read_only(&mut self, at: usize, depth: usize) {
        if let Some(&ro) = self.ro_stack.get(at)
            && let Some(t) = &self.txn
        {
            t.borrow_mut().read_only = ro;
            let _ = self.state.settings.borrow_mut().set(
                "transaction_read_only",
                Some(if ro { "on" } else { "off" }),
                true,
                true,
            );
        }
        self.ro_stack.truncate(depth);
    }

    /// INSERT / UPDATE / DELETE / MERGE of a temporary table: allowed in a read-only
    /// transaction (only writes to permanent relations are refused).
    /// A SELECT ... FOR UPDATE whose FROM items are all temporary tables (or one that names
    /// a relation that doesn't exist, whose own error comes first).
    fn locks_temp_only(&self, s: &pg_query::protobuf::SelectStmt) -> bool {
        let Some(t) = &self.txn else {
            return false;
        };
        let cat = t.borrow().catalog();
        s.from_clause.iter().all(|f| match f.node.as_ref() {
            Some(NodeEnum::RangeVar(rv)) => {
                let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
                match cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat)) {
                    Ok(Some(crate::catalog::Relation::Table(t))) => cat.schema_name(t.schema).starts_with("pg_temp"),
                    Ok(Some(_)) => false,
                    _ => true,
                }
            }
            _ => false,
        })
    }

    fn writes_temp_only(&self, node: &NodeEnum) -> bool {
        let rv = match node {
            NodeEnum::InsertStmt(s) => s.relation.as_ref(),
            NodeEnum::UpdateStmt(s) => s.relation.as_ref(),
            NodeEnum::DeleteStmt(s) => s.relation.as_ref(),
            NodeEnum::MergeStmt(s) => s.relation.as_ref(),
            _ => None,
        };
        let Some(rv) = rv else {
            return false;
        };
        let has_with = match node {
            NodeEnum::InsertStmt(s) => s.with_clause.is_some(),
            NodeEnum::UpdateStmt(s) => s.with_clause.is_some(),
            NodeEnum::DeleteStmt(s) => s.with_clause.is_some(),
            NodeEnum::MergeStmt(s) => s.with_clause.is_some(),
            _ => true,
        };
        if has_with {
            return false;
        }
        let Some(t) = &self.txn else {
            return false;
        };
        let cat = t.borrow().catalog();
        let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
        matches!(
            cat.lookup(schema, &rv.relname, &self.state.lookup_path(&cat)),
            Ok(Some(crate::catalog::Relation::Table(t))) if cat.schema_name(t.schema).starts_with("pg_temp")
        )
    }

    fn require_block(&self, what: &str) -> Result<()> {
        if self.status == TxnStatus::Idle {
            return Err(Error::new(
                code::NO_ACTIVE_SQL_TRANSACTION,
                format!("{what} can only be used in transaction blocks"),
            ));
        }
        Ok(())
    }

    fn database_stmt(&mut self, node: &NodeEnum) -> Result<QueryResult> {
        let cluster = self.state.cluster.clone();
        match node {
            NodeEnum::CreatedbStmt(c) => {
                let cat = self.state.db.catalog();
                let me = self.state.current_role(&cat);
                let mut owner = cat
                    .roles
                    .get(&me)
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| self.state.user.clone());
                let mut template = None;
                let mut opts = createdb::Options::default();
                let mut db_opts = crate::session::ddl::database::DbOptionElems::default();
                for o in &c.options {
                    if let Some(NodeEnum::DefElem(d)) = inner(o) {
                        opts.read(d)?;
                        if db_opts.take(d)? {
                            continue;
                        }
                        match d.defname.as_str() {
                            "owner" => {
                                owner = crate::sql::binder::ast::def_arg_str(d).unwrap_or(owner)
                            }
                            "template" => template = crate::sql::binder::ast::def_arg_str(d),
                            _ => {}
                        }
                    }
                }
                let options = crate::session::ddl::database::apply_values(
                    crate::session::state::DbOptions::default(),
                    db_opts.values()?,
                );
                let Some(owner_oid) = cat.role_by_name(&owner).map(|r| r.oid) else {
                    return Err(Error::new(code::UNDEFINED_OBJECT, format!("role \"{owner}\" does not exist")));
                };
                if !cat
                    .roles
                    .get(&me)
                    .is_some_and(|r| r.create_db || r.superuser)
                {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        "permission denied to create database",
                    ));
                }
                if !cat.can_set_role(me, owner_oid) {
                    return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, format!("must be able to SET ROLE \"{owner}\"")));
                }
                // The template's locale is the default (createdb's get_db_info).
                let tname = template.as_deref().unwrap_or("template1");
                let src = cluster.database_locale(tname).ok_or_else(|| {
                    Error::new(
                        code::INVALID_CATALOG_NAME,
                        format!("template database \"{tname}\" does not exist"),
                    )
                })?;
                // It must be valid, and one not marked datistemplate may be copied only by
                // its owner.
                if let Some((src_oid, _, src_owner)) =
                    self.state.databases(&cat).into_iter().find(|d| d.1 == tname)
                {
                    let src_options = self.state.database_options(&cat, src_oid);
                    if src_options.is_invalid() {
                        return Err(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            format!("cannot use invalid database \"{tname}\" as template"),
                        )
                        .hint("Use DROP DATABASE to drop invalid databases."));
                    }
                    if !src_options.is_template
                        && !cat.has_privs_of_role(me, src_owner, self.state.db_owner(&cat))
                    {
                        return Err(Error::new(
                            code::INSUFFICIENT_PRIVILEGE,
                            format!("permission denied to copy database \"{tname}\""),
                        ));
                    }
                }
                opts.check_strategy()?;
                let superuser = cat.roles.get(&me).is_some_and(|r| r.superuser);
                let locale = self.createdb_locale(&opts, tname, &src, superuser)?;
                // The owner is locked until the database is there (shdepLockAndCheckObject).
                let mut txn = self.state.db.begin(Isolation::ReadCommitted, false, self.cancel.clone());
                txn.lock_peer = Some(self.state.lock_owner);
                txn.limits = self.state.settings.borrow_mut().start_limits();
                if let Some(oid) = Some(owner_oid).filter(|o| *o >= crate::catalog::FIRST_USER_OID) {
                    let key = crate::txn::locks::object_key(0, crate::session::ddl::ROLE_CLASS, oid, 0);
                    cluster.lock_shared(&mut txn, &key, crate::txn::locks::LockMode::AccessShare)?;
                    if !self.state.db.catalog().roles.contains_key(&oid) {
                        return Err(Error::new(code::UNDEFINED_OBJECT, format!("role {oid} was concurrently dropped")));
                    }
                }
                cluster.create_database(
                    &c.dbname,
                    &owner,
                    template.as_deref(),
                    &locale,
                    options,
                )?;
                Ok(QueryResult::command("CREATE DATABASE"))
            }
            NodeEnum::DropdbStmt(d) => {
                let force = d.options.iter().any(
                    |o| matches!(inner(o), Some(NodeEnum::DefElem(e)) if e.defname == "force"),
                );
                let cat = self.state.db.catalog();
                let me = self.state.current_role(&cat);
                let Some((oid, _, owner)) = self.state.databases(&cat).into_iter().find(|x| x.1 == d.dbname) else {
                    if !d.missing_ok {
                        return Err(Error::new(
                            code::INVALID_CATALOG_NAME,
                            format!("database \"{}\" does not exist", d.dbname),
                        ));
                    }
                    self.raise_notice(notice(format!(
                        "database \"{}\" does not exist, skipping",
                        d.dbname
                    )));
                    return Ok(QueryResult::command("DROP DATABASE"));
                };
                if !cat.has_privs_of_role(me, owner, self.state.db_owner(&cat)) {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!("must be owner of database {}", d.dbname),
                    ));
                }
                cluster.drop_database(oid, force, self.state.db.oid)?;
                Ok(QueryResult::command("DROP DATABASE"))
            }
            _ => unreachable!(),
        }
    }

    /// Changed reportable settings (for ParameterStatus), as (name, value).
    /// ReportChangedGUCOptions: the reported parameters changed since the last report, the
    /// last one marked first (guc_report_list takes each at its first change, at its head),
    /// those whose value the client has already left out (ReportGUCOption).
    pub fn take_changed_settings(&mut self) -> Vec<(String, String)> {
        let mut s = self.state.settings.borrow_mut();
        if s.changed.is_empty() {
            return Vec::new();
        }
        let names = std::mem::take(&mut s.changed);
        let mut marked: Vec<String> = Vec::with_capacity(names.len());
        for n in names {
            if !marked.contains(&n) {
                marked.push(n);
            }
        }
        let mut out = Vec::new();
        for n in marked.into_iter().rev() {
            let v = s.show_value(&n);
            if s.reported.get(&n) != Some(&v) {
                s.reported.insert(n.clone(), v.clone());
                out.push((n, v));
            }
        }
        out
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.finish_txn(false);
        // RemoveTempRelationsCallback: the session's temporary objects go with it, before the session is gone:
        // another session looking at the schema afterwards finds it empty.
        self.end_temp();
        self.state.db.notify.detach(self.state.pid);
        self.state.db.sessions.fetch_sub(1, Ordering::Relaxed);
        self.state.db.touch();
    }
}

/// IsTransactionExitStmt: what a failed transaction block still runs.
fn ends_failed_txn(n: Option<&NodeEnum>) -> bool {
    use pb::TransactionStmtKind as K;
    match n {
        Some(NodeEnum::TransactionStmt(t)) => matches!(
            K::try_from(t.kind),
            Ok(K::TransStmtCommit
                | K::TransStmtPrepare
                | K::TransStmtRollback
                | K::TransStmtRollbackTo)
        ),
        _ => false,
    }
}

fn apply_txn_options(opts: &[Node], iso: &mut Isolation, ro: &mut bool) -> Result<()> {
    for o in opts {
        let Some(NodeEnum::DefElem(d)) = inner(o) else {
            continue;
        };
        let v = crate::sql::binder::ast::def_arg_str(d).unwrap_or_default();
        match d.defname.as_str() {
            "transaction_isolation" => {
                *iso = Isolation::parse(&v).ok_or_else(|| {
                    Error::new(
                        code::INVALID_PARAMETER_VALUE,
                        format!("invalid isolation level \"{v}\""),
                    )
                })?
            }
            "transaction_read_only" => {
                *ro = crate::sql::binder::ast::def_arg_int(d)
                    .map(|i| i != 0)
                    .unwrap_or(v == "true")
            }
            _ => {}
        }
    }
    Ok(())
}

/// DEFERRABLE / NOT DEFERRABLE among BEGIN / SET TRANSACTION options: transaction_deferrable.
/// BuildParamLogString: a parameter's text, quoted, cut to log_parameter_max_length_on_error
/// bytes (whole characters; -1: all of it) with "..." after a cut.
fn param_log_string(v: &str, state: &SessionState) -> String {
    let max = state.settings.borrow().int("log_parameter_max_length_on_error");
    let mut cut = v.len();
    if max >= 0 && (max as usize) < v.len() {
        cut = max as usize;
        while !v.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    let mut out = format!("'{}", v[..cut].replace('\'', "''"));
    if cut < v.len() {
        out.push_str("...");
    }
    out.push('\'');
    out
}

/// StartTransaction: XactDeferrable = DefaultXactDeferrable (transaction_deferrable starts
/// as default_transaction_deferrable; it's off unless that is on).
fn default_deferrable(state: &SessionState) {
    if !state.settings.borrow().hot().default_deferrable {
        return;
    }
    let mut st = state.settings.borrow_mut();
    if st.bool("default_transaction_deferrable") && !st.bool("transaction_deferrable") {
        let _ = st.set("transaction_deferrable", Some("on"), true, true);
        st.changed.retain(|n| n != "transaction_deferrable");
    }
}

pub(crate) fn set_deferrable(state: &SessionState, opts: &[Node]) {
    for o in opts {
        let Some(NodeEnum::DefElem(d)) = inner(o) else {
            continue;
        };
        if d.defname == "transaction_deferrable" {
            let on = crate::sql::binder::ast::def_arg_int(d).map_or_else(
                || crate::sql::binder::ast::def_arg_str(d).as_deref() == Some("true"),
                |i| i != 0,
            );
            let mut st = state.settings.borrow_mut();
            let _ = st.set(
                "transaction_deferrable",
                Some(if on { "on" } else { "off" }),
                true,
                true,
            );
            st.changed.retain(|n| n != "transaction_deferrable");
        }
    }
}

fn default_txn_opts(state: &SessionState) -> (Isolation, bool) {
    state.settings.borrow().default_txn()
}

/// A new transaction's characteristics, as `transaction_isolation` / `transaction_read_only`.
fn txn_settings(state: &SessionState, iso: Isolation, ro: bool) {
    let mut s = state.settings.borrow_mut();
    s.start_transaction(iso.name(), ro);
    if !s.changed.is_empty() {
        s.changed.retain(|n| n != "transaction_isolation" && n != "transaction_read_only");
    }
}

/// COMMIT / ROLLBACK [AND CHAIN] inside a procedure or DO block run non-atomically: end the
/// transaction and carry on in a new one (with the same characteristics when chained).
pub(crate) fn end_txn_in_routine(ctx: &ExecCtx, commit: bool, chain: bool) -> Result<()> {
    end_txn_midway(ctx, commit, chain).map(|_| ())
}

/// `end_txn_in_routine`, with the commit's timestamp (None: rolled back).
pub(crate) fn end_txn_midway(ctx: &ExecCtx, commit: bool, chain: bool) -> Result<Option<u64>> {
    if ctx.txn.borrow().in_savepoint() {
        let what = if commit { "commit" } else { "roll back" };
        return Err(Error::new(
            code::INVALID_TRANSACTION_TERMINATION,
            format!("cannot {what} while a subtransaction is active"),
        ));
    }
    if commit {
        crate::session::ddl::apply_rewrite_views(ctx, None)?;
    }
    if commit
        && (!ctx.txn.borrow().deferred.is_empty() || !ctx.txn.borrow().deferred_triggers.is_empty())
    {
        crate::exec::trigger::fire_deferred(ctx, None, false)?;
        crate::exec::dml::check_deferred(ctx, None, false)?;
    }
    // A loop's cursor (and, committing, a holdable one) outlives the transaction: its query
    // runs to the end in it.
    crate::session::cursor::persist_for_commit(ctx, commit)?;
    let (iso, ro) = {
        let t = ctx.txn.borrow();
        if chain {
            (t.isolation, t.read_only)
        } else {
            default_txn_opts(ctx.sess)
        }
    };
    let next = {
        let t = ctx.txn.borrow();
        let mut next = ctx.sess.db.begin(iso, ro, t.cancel.clone());
        next.lock_peer = Some(ctx.sess.lock_owner);
        // (The procedure's next transaction: CommitTransactionCommand, then
        // StartTransactionCommand.)
        ctx.sess.proc.end();
        next.vxid = ctx.sess.proc.begin();
        next.backend_proc = Some(ctx.sess.proc.clone());
        ctx.sess.proc.set_owner(next.id);
        // (statement_timeout is the statement's, across its transactions: a CONCURRENTLY
        // command's waits in its later ones time out as 18.6's do.)
        next.deadline = t.deadline;
        next.seq_last = t.seq_last.clone();
        next
    };
    let mut old = std::mem::replace(&mut *ctx.txn.borrow_mut(), next);
    let stats = std::mem::take(&mut old.pgstat);
    let r = if commit {
        let notes = std::mem::take(&mut old.notifies);
        commit_settings(ctx.sess, &mut old);
        let r = ctx.sess.cluster.commit(old).map(Some);
        committed_notify(ctx.sess, r.is_ok(), &notes);
        r
    } else {
        old.rollback();
        committed_notify(ctx.sess, false, &[]);
        Ok(None)
    };
    crate::exec::pgstat::end_xact(ctx.sess, stats, commit && r.is_ok(), &ctx.sess.db.catalog());
    ctx.sess
        .settings
        .borrow_mut()
        .end_transaction(commit && r.is_ok());
    // (Only now: until its end, what the old transaction sets is for its own waits.)
    ctx.txn.borrow_mut().limits = ctx.sess.settings.borrow_mut().start_limits();
    crate::exec::pgstat::clear_snapshot(ctx.sess);
    txn_settings(ctx.sess, iso, ro);
    // Cursors end with the transaction, except holdable ones and those a loop is reading.
    crate::session::cursor::end_transaction(ctx.sess, commit, true);
    ctx.sess.db.touch();
    ctx.set_txn_time(Session::now());
    ctx.txn.borrow_mut().begin_statement(true)?;
    r
}

/// A transaction ended: when it committed, apply its LISTEN / UNLISTENs and send its NOTIFYs.
fn committed_notify(state: &SessionState, committed: bool, notes: &[(String, String)]) {
    let listens = std::mem::take(&mut *state.listen_actions.borrow_mut());
    if !committed {
        return;
    }
    let hub = &state.db.notify;
    for (listen, ch) in listens {
        match (listen, ch) {
            (true, Some(ch)) => {
                state.ever_listened.set(true);
                hub.listen(state.pid, &ch)
            }
            (_, ch) => hub.unlisten(state.pid, ch.as_deref()),
        }
    }
    let zeroed = hub.queue_entries(notes);
    crate::exec::pgstat::count_slru_zeroed(state, "notify", zeroed);
    hub.notify(state.pid, notes);
}

pub(crate) fn warning(c: &'static str, msg: impl Into<String>) -> Error {
    let mut e = Error::new(c, msg);
    e.severity = crate::error::Severity::Warning;
    e
}

pub(crate) fn notice(msg: impl Into<String>) -> Error {
    let mut e = Error::new(code::SUCCESSFUL_COMPLETION, msg);
    e.severity = crate::error::Severity::Notice;
    e
}

/// A SELECT, INSERT, UPDATE or DELETE `dispatch` runs as a query (`run_query`), none of the
/// statements on system catalogs it runs otherwise: one read through a template may run on
/// its template's tree (`StmtTree::shape`).
fn plain_query(n: &NodeEnum) -> bool {
    match n {
        NodeEnum::SelectStmt(s) => crate::sql::binder::ast::select_into(s).is_none(),
        NodeEnum::InsertStmt(i) => !ddl::is_pg_depend_insert(i) && !ddl::is_pg_description_dml(n),
        NodeEnum::UpdateStmt(u) => {
            !ddl::is_pg_class_update(u) && !ddl::is_pg_depend_update(u) && !ddl::is_pg_description_dml(n)
        }
        NodeEnum::DeleteStmt(d) => !ddl::is_pg_depend_delete(d) && !ddl::is_pg_description_dml(n),
        _ => false,
    }
}

/// The command tag of a finished query.
fn query_tag(plan: &Plan, stmt: &Node, nrows: usize, processed: u64) -> String {
    // (Its word and count put together without the formatting machinery: a tag per statement.)
    let tag = |word: &str, n: u64| {
        let mut b = itoa::Buffer::new();
        let n = b.format(n);
        let mut s = String::with_capacity(word.len() + n.len());
        s.push_str(word);
        s.push_str(n);
        s
    };
    match inner(stmt) {
        Some(NodeEnum::InsertStmt(_)) => tag("INSERT 0 ", processed),
        Some(NodeEnum::UpdateStmt(_)) => tag("UPDATE ", processed),
        Some(NodeEnum::DeleteStmt(_)) => tag("DELETE ", processed),
        Some(NodeEnum::MergeStmt(_)) => tag("MERGE ", processed),
        _ => {
            let _ = plan;
            tag("SELECT ", nrows as u64)
        }
    }
}

/// Highest `$n` in a statement (parsed from `sql`).
fn max_param(n: &Node, sql: &str) -> usize {
    param_numbers(n, sql).into_iter().max().unwrap_or(0).max(0) as usize
}

/// The `$n` a statement reads. (pg_query's node walker skips some clauses, an INSERT's
/// VALUES lists among them: the whole tree is read, through its Debug text, scanned as it is
/// written: a VALUES of 65,535 parameters once made a text of hundreds of megabytes.) A text
/// without a `$` has none: only the lexer's `$n` makes a ParamRef.
/// Parse's parameters of oids no type has (`missing`: index, oid). One the statement reads
/// fails as PostgreSQL's analysis or planning does when it looks the type up: a bare result
/// column builds its tuple descriptor (TupleDescInitEntry), one the statement gives a type
/// to coerces it (getBaseTypeAndTypmod). One it doesn't read keeps the oid (its
/// ParameterDescription's) and fails at Bind (getTypeInputInfo).
fn missing_param_types(p: &mut Prepared, sql: &str, missing: &[(usize, u32)], accepted: bool) -> Result<()> {
    // (A utility statement's text isn't analyzed: PREPARE ... AS's $n aren't the Parse's.)
    let used = match p.stmt.as_ref() {
        Some(s) if p.is_query() && !accepted => param_numbers(s, sql),
        _ => Default::default(),
    };
    for &(i, oid) in missing {
        if used.contains(&(i as i32 + 1)) {
            let routine = match p.param_types.get(i) {
                Some(DataType::Unknown | DataType::Text) | None => "TupleDescInitEntry",
                Some(_) => "getBaseTypeAndTypmod",
            };
            return Err(missing_type(oid, routine));
        }
        if let Some(t) = p.param_types.get_mut(i) {
            *t = DataType::missing(oid);
        }
    }
    Ok(())
}

/// The syscache's miss for type `oid`, in `routine`.
fn missing_type(oid: u32, routine: &'static str) -> Error {
    Error::new(code::INTERNAL_ERROR, format!("cache lookup failed for type {oid}")).routine(routine)
}

/// Parse and SQL PREPARE need a declared type for every parameter the query skips.
fn check_unused_params(
    count: usize,
    used: &std::collections::HashSet<i32>,
    declared: impl Fn(usize) -> bool,
) -> Result<()> {
    for i in 0..count {
        if !declared(i) && !used.contains(&(i as i32 + 1)) {
            return Err(Error::new(
                code::INDETERMINATE_DATATYPE,
                format!("could not determine data type of parameter ${}", i + 1),
            ));
        }
    }
    Ok(())
}

fn param_numbers(n: &Node, sql: &str) -> std::collections::HashSet<i32> {
    if !sql.contains('$') {
        return Default::default();
    }
    const NEEDLE: &str = "ParamRef { number: ";
    struct Scan {
        buf: String,
        found: std::collections::HashSet<i32>,
    }
    impl Scan {
        /// The numbers of the complete matches in `buf`; keeps what may start one.
        fn drain(&mut self, last: bool) {
            let mut keep_from = self.buf.len().saturating_sub(NEEDLE.len() + 12);
            let mut at = 0;
            while let Some(i) = self.buf[at..].find(NEEDLE) {
                let start = at + i + NEEDLE.len();
                let digits = self.buf[start..].bytes().take_while(u8::is_ascii_digit).count();
                if start + digits == self.buf.len() && !last {
                    // (Its digits may go on in the next write.)
                    keep_from = keep_from.min(at + i);
                    break;
                }
                if let Ok(v) = self.buf[start..start + digits].parse() {
                    self.found.insert(v);
                }
                at = start + digits;
            }
            keep_from = keep_from.max(at.min(self.buf.len()));
            while !self.buf.is_char_boundary(keep_from) {
                keep_from -= 1;
            }
            self.buf.drain(..keep_from);
        }
    }
    impl std::fmt::Write for Scan {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.buf.push_str(s);
            if self.buf.len() > 4096 {
                self.drain(false);
            }
            Ok(())
        }
    }
    if n.node.is_none() {
        return Default::default();
    }
    let mut scan = Scan { buf: String::new(), found: Default::default() };
    let _ = std::fmt::Write::write_fmt(&mut scan, format_args!("{n:?}"));
    scan.drain(true);
    scan.found
}

/// About how many range table entries the planned statement has (relations, functions and
/// VALUES lists scanned, a DML statement's target), as the plan cache's planning charge
/// counts them; FROM items without a scan of their own are counted apart.
fn range_entries(plan: &Plan) -> usize {
    match plan {
        Plan::Scan(_)
        | Plan::SysScan { .. }
        | Plan::FunctionScan { .. }
        | Plan::CteScan { .. }
        | Plan::WorkScan { .. }
        | Plan::EnrScan { .. } => 1,
        Plan::Values { rows, .. } => (rows.len() > 1) as usize,
        Plan::Insert(i) => 1 + range_entries(&i.source),
        Plan::Update(u) => range_entries(&u.source),
        Plan::Delete(d) => range_entries(&d.source),
        Plan::Merge(m) => 1 + range_entries(&m.source),
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Agg { input, .. }
        | Plan::Window { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Distinct { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. } | Plan::Context { input, .. } => range_entries(input),
        Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => {
            range_entries(left) + range_entries(right)
        }
        Plan::Append { inputs, .. } => inputs.iter().map(|p| range_entries(p)).sum(),
        Plan::With { ctes, body, .. } => {
            ctes.iter().map(|(_, p)| range_entries(p)).sum::<usize>() + range_entries(body)
        }
        Plan::Recursive {
            base, recursive, ..
        } => range_entries(base) + range_entries(recursive),
        _ => 0,
    }
}

/// debug_parallel_query = on: a parallel-safe SELECT runs in the one worker of a single-copy
/// Gather (standard_planner), when a worker can be launched; the leader relays the worker's
/// errors and notices with the CONTEXT line "parallel worker" (HandleParallelMessage; not
/// in `regress` mode), and pg_stat_database counts the worker.
/// debug_parallel_query's single worker: the query run as a worker's, rows to `put`.
#[inline(never)]
fn run_as_parallel_worker(
    ctx: &ExecCtx,
    plan: &Arc<Plan>,
    put: &mut dyn FnMut(Row, &ExecCtx) -> Result<()>,
) -> Result<()> {
    crate::exec::pgstat::count_parallel_workers(ctx, 1, 1);
    let frame = crate::error::Frame::Text("parallel worker".into());
    // The worker's own locks (an advisory lock its functions take) go when it ends: its
    // transaction is its own.
    let mark = ctx.txn.borrow().lock_mark();
    let r = ctx.sess.framed(frame, |_| crate::exec::run_each(plan, ctx, |r| put(r, ctx)));
    ctx.txn.borrow_mut().release_locks_since(mark);
    r
}

/// An Execute with a row count: as many rows to `put`, retaining the executor through
/// portal close, including when it reaches EOF (PortalRunSelect).
#[inline(never)]
fn run_suspendable(
    ctx: &ExecCtx,
    plan: &Arc<Plan>,
    params: &[Value],
    fetch: usize,
    put: &mut dyn FnMut(Row, &ExecCtx) -> Result<()>,
) -> Result<cursor::Lazy> {
    let mut lazy = cursor::Lazy::new(ctx, plan.clone(), std::rc::Rc::new(Vec::new()), None, ctx.child(&[]).keep())
        .with_params(params.to_vec());
    lazy.each_row(ctx, fetch, put)?;
    Ok(lazy)
}

fn in_parallel_worker(ctx: &crate::exec::ExecCtx, plan: &crate::sql::plan::Plan) -> bool {
    if !ctx.sess.settings.borrow().forced_parallel() {
        return false;
    }
    crate::sql::paths::parallel::ParCfg::read(ctx).max_workers > 0
        && !plan.writes()
        && crate::sql::paths::parallel::plan_hazard(plan, &ctx.catalog()) == 's'
}

/// cached_plan_cost: `plan`'s total cost, from the planner's estimate without making EXPLAIN's
/// text; a custom plan's with a charge for planning it (1000 * cpu_operator_cost per range
/// table entry, plus one). Prepared statements, SQL functions and PL/pgSQL statements.
pub(crate) fn plan_cost_estimate(
    ctx: &crate::exec::ExecCtx,
    plan: &Arc<Plan>,
    hidden_rtes: usize,
    planning: bool,
) -> f64 {
    let total = crate::sql::explain::estimate(plan, ctx).total;
    if planning { total + planning_charge(plan, hidden_rtes) } else { total }
}

/// cached_plan_cost's charge for planning a custom plan (1000 * cpu_operator_cost per range
/// table entry).
fn planning_charge(plan: &Plan, hidden_rtes: usize) -> f64 {
    2.5 * (range_entries(plan) + hidden_rtes + 1) as f64
}

/// Debug builds: `plan_cost_estimate`'s `cost` is the total EXPLAIN (FORMAT JSON) shows for the
/// plan, to its two decimals (what prepared statements were costed by before). (Unless the
/// estimate changed meanwhile: another session's writes grew a table it reads.)
#[cfg(debug_assertions)]
fn check_cost_estimate(
    ctx: &crate::exec::ExecCtx,
    bq: &BoundQuery,
    params: &[Value],
    planning: bool,
    cost: f64,
) {
    let shown = plan_total_cost(ctx, &bq.plan, bq.hidden_rtes, params, planning);
    if plan_cost_estimate(ctx, &bq.plan, bq.hidden_rtes, planning) != cost {
        return;
    }
    let planned = if planning {
        2.5 * (range_entries(&bq.plan) + bq.hidden_rtes + 1) as f64
    } else {
        0.0
    };
    let est = cost - planned;
    assert!(
        (est - (shown - planned)).abs() <= 0.005 + est.abs() * 1e-12,
        "a prepared statement's estimated cost {est} isn't EXPLAIN's {}",
        shown - planned
    );
}

/// `plan_cost_estimate` read from EXPLAIN (FORMAT JSON)'s text (debug builds' check).
#[cfg(debug_assertions)]
fn plan_total_cost(
    ctx: &crate::exec::ExecCtx,
    plan: &Arc<Plan>,
    hidden_rtes: usize,
    params: &[Value],
    planning: bool,
) -> f64 {
    let Ok(mut o) = crate::sql::explain::options(&[]) else {
        return 0.0;
    };
    o.format = crate::sql::explain::Format::Json;
    o.costs = true;
    o.summary = false;
    let text = crate::sql::explain::explain(plan, hidden_rtes, &o, ctx, params, None, 0.0, 0.0);
    let total = (text.split("\"Total Cost\": ").nth(1))
        .and_then(|r| r.split([',', '\n', ' ']).next())
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    if planning {
        total + 2.5 * (range_entries(plan) + hidden_rtes + 1) as f64
    } else {
        total
    }
}
