//! Plans of simple queries kept by their template (`sql::literals`).
//!
//! PostgreSQL plans every simple query afresh with its literals as constants. Most OLTP
//! statements' plans don't depend on those values: a primary-key lookup is the same index
//! scan with the same estimates for every key, and a value stored or added to a column
//! changes nothing the planner decides. Such a statement's template is bound once with
//! those literals as parameters (the generic binding), and its later queries run that plan
//! with their values, skipping binding and planning.
//!
//! The literals made parameters are only (`candidates`): in WHERE or a join's ON, a value
//! compared by `=` with a column whose estimate is the same for every value
//! (`value_free_column`), and so for each column the conditions make equal to it, every
//! conjunct being such a comparison, `column = column` or `column IS [NOT] NULL` (which read
//! nothing that changes with time but the ends of columns merge joins are estimated from,
//! below); in an UPDATE's SET, an INSERT's VALUES rows, an ON CONFLICT's SET, a value stored as
//! it is or combined with a column by `+`, `-` or `*`. A string is one only as a value of a
//! column of a plain type, or of an array of one, and a number stored in a column of another
//! number type, either also under a cast to the column's type, is one of that type
//! (`typed_literals`): it is read as the type before the plan is used, and one the type refuses
//! goes the usual way, which says so. Other literals stay constants of the plan, which is kept
//! for their texts only. The statement reads plain tables (no rules, row security,
//! inheritance or partitions; one, unless a SELECT joins them) and no sub-select.
//!
//! When the template's plan is made, the query's own plan (bound the usual way, with its
//! literals as constants) is compared with it, parameters put in as those constants: they
//! must be the same plan with the same estimates, or the template keeps no plan (whatever a
//! literal's value changed, folding it, coercing it, estimating with it, shows there). A kept
//! plan is used while the catalog, settings, search_path, role and row security are the same
//! and each relation size the planner read when it was made reads the same
//! (`literals::SizeRead`), as PostgreSQL would plan that query now. The ends of columns it
//! read (get_actual_variable_range) are read again each time, counted in pg_stat as
//! PostgreSQL's planning of the query counts them.

use super::{Prepared, Session};
use crate::catalog::{Catalog as Cat, Table};
use crate::sql::binder::{Analyzed, Binder, BoundQuery};
use crate::sql::binder::custom::Custom;
use crate::sql::expr::Expr;
use crate::sql::literals::{EndRead, LitKind, Scan, SizeRead, Template, uncounted};
use crate::types::text::FormatCtx;
use crate::types::{DataType, Value};
use pg_query::NodeEnum;
use pg_query::protobuf::{self as pb, Node};
use std::collections::HashMap;
use std::sync::Arc;

/// A simple query read through a template.
pub(crate) struct LitStmt {
    pub text: Box<str>,
    pub scan: Scan,
    pub tpl: Arc<Template>,
    /// Where `text` starts in the query string it is a statement of (`literals::Piece`; 0: it
    /// is the string): its tree's positions count from the string's start.
    pub base: usize,
}

/// A statement's parse tree. One read through a template is made from the template and its
/// literals the first time something reads it: a query run with a plan kept for its
/// template's shape needs no tree of its own, and `shape` (the template's tree, whose
/// literals are another query's) answers what kind of statement it is.
pub struct StmtTree {
    tree: std::sync::OnceLock<Option<Node>>,
    lit: Option<Arc<LitStmt>>,
}

impl StmtTree {
    pub fn new(tree: Option<Node>) -> Self {
        StmtTree { tree: std::sync::OnceLock::from(tree), lit: None }
    }

    /// The statement of `l`, its tree made when it is read (None: `l`'s template isn't one
    /// statement that is read as it is).
    pub(super) fn lazy(l: Arc<LitStmt>) -> Option<Self> {
        let [s] = &l.tpl.stmts[..] else { return None };
        let n = s.stmt.as_deref()?;
        // (SELECT ... INTO is read as CREATE TABLE AS.)
        if crate::sql::binder::ast::select_into_as_ctas(n).is_some() {
            return None;
        }
        Some(StmtTree { tree: std::sync::OnceLock::new(), lit: Some(l) })
    }

    /// The statement's shape: its tree, or while it hasn't been made its template's (the
    /// same statement but for its literals' values and locations).
    pub(crate) fn shape(&self) -> Option<&Node> {
        match (self.tree.get(), &self.lit) {
            (Some(t), _) => t.as_ref(),
            (None, Some(l)) => l.tpl.stmts[0].stmt.as_deref(),
            (None, None) => None,
        }
    }
}

impl From<Option<Node>> for StmtTree {
    fn from(tree: Option<Node>) -> Self {
        StmtTree::new(tree)
    }
}

impl std::ops::Deref for StmtTree {
    type Target = Option<Node>;

    fn deref(&self) -> &Option<Node> {
        self.tree.get_or_init(|| {
            let l = self.lit.as_deref().expect("a statement tree to make");
            let stmts = crate::stack::with_headroom(crate::stack::tree_headroom(l.text.len()), || {
                let mut stmts = crate::sql::literals::instantiate(&l.tpl, &l.text, &l.scan);
                if l.base > 0 {
                    stmts.iter_mut().for_each(|s| crate::sql::nodewalk::shift_raw_stmt(s, l.base as i32));
                }
                stmts
            });
            stmts.into_iter().next().and_then(|s| s.stmt).map(|n| *n)
        })
    }
}

impl std::ops::DerefMut for StmtTree {
    fn deref_mut(&mut self) -> &mut Option<Node> {
        let _ = &**self;
        self.tree.get_mut().expect("made")
    }
}

impl LitStmt {
    fn lit_text(&self, k: u32) -> &str {
        let l = &self.scan.lits[k as usize];
        &self.text[l.start..l.end]
    }

    /// A hash of what a plan kept for it is kept for, `fixed` the literals such a plan has as constants: their texts, the others'
    /// kinds, and the settings and the role.
    fn kept_for(&self, fixed: &[(u32, Box<str>)], env: &Env) -> u64 {
        use std::hash::BuildHasher;
        let f = crate::exec::fasthash::FastState::default();
        let lit = |h, (i, l): (usize, &crate::sql::literals::Lit)| match fixed.iter().any(|x| x.0 as usize == i) {
            true => f.hash_one((h, &self.text[l.start..l.end])),
            false => f.hash_one((h, l.kind as u8)),
        };
        self.scan.lits.iter().enumerate().fold(f.hash_one((env.version, env.settings, env.who)), lit)
    }

    /// The value (and type) of literal `k`, negated or not, as its A_Const binds.
    fn value(&self, k: u32, neg: bool) -> Option<(Value, DataType)> {
        let text = self.lit_text(k);
        match self.scan.lits[k as usize].kind {
            LitKind::Int4 => {
                let v: i32 = text.parse().ok()?;
                Some((Value::Int4(if neg { -v } else { v }), DataType::Int4))
            }
            LitKind::Int8 | LitKind::Numeric => {
                let s = if neg { format!("-{text}") } else { text.to_string() };
                match crate::sql::binder::numeric_const(&s).ok()? {
                    Expr::Const(v, t) => Some((v, t)),
                    _ => None,
                }
            }
            LitKind::Str => None,
        }
    }

    /// The value of parameter `p`; a string's read as its type (`typed_literals`), as the binder reads an untyped literal: the type's
    /// input, then its length; a number stored in a column of another type cast to that, as the binder folds it. None for one the
    /// type doesn't take.
    fn param_value<'f>(&self, p: &Param, fmt: &dyn Fn() -> &'f FormatCtx) -> Option<Value> {
        let ty = &p.ty;
        let pb::a_const::Val::Sval(s) = crate::sql::literals::lit_val(&self.text, &self.scan.lits[p.lit as usize], p.neg) else {
            let (v, t) = self.value(p.lit, p.neg)?;
            return match v {
                v if t == *ty => Some(v),
                _ if !p.stored => None,
                Value::Int4(i) if *ty == DataType::Int8 => Some(Value::Int8(i.into())),
                v => crate::types::cast::cast_value(v, &t, ty, fmt(), false).ok(),
            };
        };
        if *ty == DataType::Text {
            return Some(Value::Text(s.sval.into()));
        }
        let fmt = fmt();
        let base = match ty {
            DataType::Interval(_) => ty.clone(),
            _ => ty.without_typmod(),
        };
        let v = crate::types::text::parse_value_ex(&s.sval, &base, fmt, false).ok()?;
        if base != *ty { crate::types::cast::cast_value(v, &base, ty, fmt, false).ok() } else { Some(v) }
    }
}

/// A parameter of a kept plan: the literal (negated or not) it is, and its type.
#[derive(Clone, PartialEq)]
struct Param {
    lit: u32,
    neg: bool,
    ty: DataType,
    /// It is stored in a column of that type: a number of another type is cast to it. (One that is compared keeps its own.)
    stored: bool,
}

/// A literal read as another type than its own (`typed_literals`).
struct Typed {
    /// Where it is.
    at: i32,
    ty: DataType,
    stored: bool,
    /// It is written with a cast to the type (without its length), which goes with it.
    cast: bool,
}

/// A session's plans of templates, by shape (`Scan::shape`: queries whose literals have other
/// lengths have other keys and one shape).
#[derive(Default)]
pub(crate) struct LitPlans {
    /// (foldhash, not SipHash: every simple query read through a template looks its shape up.)
    map: hashbrown::HashMap<Box<str>, KeyPlans>,
    /// Simple queries read through a template so far, for how long ago a plan was last used.
    clock: u64,
    /// Queries run with a kept plan (tests).
    uses: u64,
    /// Plans made to be kept (tests).
    made: u64,
    /// Queries planned from their template's analysis (tests).
    from_values: u64,
}

impl LitPlans {
    /// Whether another plan with `more` parameters may be kept (`MAX_PARAMS`), once large ones not used for long are gone.
    fn room(&mut self, more: usize) -> bool {
        let held = |m: &Self| m.map.values().flat_map(|k| &k.plans).map(|p| p.params.len()).filter(|n| *n > LARGE).sum::<usize>();
        if more <= LARGE || held(self) + more <= MAX_PARAMS {
            return true;
        }
        let clock = self.clock;
        self.map.values_mut().for_each(|k| k.plans.retain(|p| p.params.len() <= LARGE || clock - p.used.get() <= IDLE));
        held(self) + more <= MAX_PARAMS
    }
}

#[derive(Default)]
struct KeyPlans {
    /// Times a plan couldn't be kept for the template: it stops trying after a few.
    failures: u32,
    /// Plans thrown out one after the other that hadn't paid (`WORTH`), and the queries still to go by before another is made: a
    /// text that differs each time (a string is no parameter) made a plan of its own each time, at several times the cost of
    /// planning the query.
    unused: u32,
    wait: u32,
    /// While it waits: what a plan for its last query would be kept for (`LitStmt::kept_for`), and how many in a row had that.
    last: (u64, u32),
    plans: Vec<Kept>,
    /// When no plan fits every value: the template's analysis its queries are planned from.
    values: Option<Values>,
}

/// A template's analysis with its numeric literals (outside LIMIT / OFFSET) as parameters:
/// each query's plan is it with the query's values put in (`Analyzed::bind_values`), the
/// plan PostgreSQL makes of the query, without parse analysis.
struct Values {
    /// The literals it has as constants, with their texts.
    fixed: Vec<(u32, Box<str>)>,
    /// Its parameters: the literal (negated or not) each is, and its type.
    params: Vec<(u32, bool, DataType)>,
    analysis: Arc<Analyzed>,
    env: Env,
    /// Found to be the plan planning the query gives (None: not checked yet).
    ok: Option<bool>,
}

/// Templates a session keeps plans for, and plans per template.
const MAX_KEYS: usize = 256;
/// A plan with more parameters than this is a large one: an INSERT of many rows has one for each value, and a shape for each number of
/// rows. Those together have `MAX_PARAMS` at most (a parameter takes up to 2 KB in a plan, its analysis and its tree).
const LARGE: usize = 32;
const MAX_PARAMS: usize = 2048;
/// A large plan not used for so many queries makes room for another.
const IDLE: u64 = 2048;
const MAX_PER_KEY: usize = 4;
const MAX_FAILURES: u32 = 2;
/// The most queries that go by before a template whose plans didn't pay gets another (2 to this power).
const MAX_WAIT: u32 = 8;
/// So many queries one after the other that one plan would do for end the wait.
const AGAIN: u32 = 8;
/// The runs after which a plan was worth making.
const WORTH: u32 = 8;

struct Kept {
    /// The literals it has as constants, with their texts.
    fixed: Vec<(u32, Box<str>)>,
    /// Its parameters: the literal (negated or not) each is, and its type.
    params: Vec<Param>,
    /// The statement with those literals as parameters.
    generic: Node,
    bq: Arc<BoundQuery>,
    /// Its analysis, planned again when a size changes (`Analyzed::replannable`).
    unplanned: Option<Arc<Analyzed>>,
    env: Env,
    reads: Watched,
    /// Queries that ran it.
    runs: std::cell::Cell<u32>,
    /// When it was made or last ran (`LitPlans::clock`).
    used: std::cell::Cell<u64>,
}

/// What a plan read (`SizeRead`), with a watch on each read's relation taken before the
/// reads were last found to read the same (`sizing::size_watch`): while every watch holds,
/// so do the reads, with no lock and nothing read again. (None: a size the model doesn't
/// answer, an estimate, compared again each time.)
#[derive(Clone, Default)]
pub(super) struct Watched {
    reads: Arc<[SizeRead]>,
    watches: Arc<[Option<crate::catalog::heapsim::SizeWatch>]>,
    /// The ends of columns it read: nothing watches them (`Session::ends_hold`).
    ends: Arc<[EndRead]>,
}

impl Watched {
    fn new(reads: Vec<SizeRead>) -> Self {
        let mut ends = Vec::new();
        let mut sizes = reads;
        sizes.retain(|r| match r {
            SizeRead::End(e) => {
                ends.push((**e).clone());
                false
            }
            _ => true,
        });
        Watched { reads: sizes.into(), watches: Arc::new([]), ends: ends.into() }
    }

    /// Whether every size read is watched and its watch holds.
    fn watched(&self) -> bool {
        self.watches.len() == self.reads.len() && self.watches.iter().all(|w| w.as_ref().is_some_and(|w| w.holds()))
    }
}

/// A binding, and its analysis when planning it again gives what binding it again would.
struct Bound {
    bq: BoundQuery,
    unplanned: Option<Arc<Analyzed>>,
}

/// What a binding depends on besides relation sizes.
#[derive(Clone, PartialEq)]
pub(super) struct Env {
    version: u64,
    settings: u64,
    path: crate::catalog::names::RawPath,
    who: (u32, bool),
}

impl Session {
    /// The environment plans kept now are kept under, and kept plans must match to run. None
    /// when the next statement's snapshot doesn't read every index (`reads_every_index`):
    /// then no plan is kept or reused.
    pub(super) fn lit_env(&mut self) -> Option<Env> {
        self.ensure_txn();
        if !self.reads_every_index() {
            return None;
        }
        // (The catalog the statement will begin with: another session's DDL may have
        // committed since the last one began.)
        let cat = self.txn.as_ref().unwrap().borrow().next_catalog();
        let st = self.state.settings.borrow();
        let who = (self.state.current_role(&cat), st.hot().row_security);
        Some(Env { version: cat.version, settings: st.generation(), path: self.state.shared_search_path(), who })
    }

    /// The plan kept for `p`'s template that fits it now, with the values of its parameters
    /// (not while auto_explain may show the plan: it has the literals as parameters).
    pub(super) fn lit_plan_for(&mut self, p: &Prepared, params: &[Value]) -> Option<(Arc<BoundQuery>, Vec<Value>)> {
        if !params.is_empty() || p.lit.is_none() || self.state.settings.borrow().module_loaded("auto_explain") || !self.reads_every_index() {
            return None;
        }
        self.lit_plans.clock += 1;
        let r = self.lit_plan(p);
        self.lit_plans.uses += r.is_some() as u64;
        r
    }

    /// Whether the transaction's next statement reads every index (`Txn::reads_every_index`):
    /// else its plans aren't kept, nor kept plans run.
    pub(super) fn reads_every_index(&self) -> bool {
        self.txn.as_ref().is_none_or(|t| t.try_borrow().is_ok_and(|t| t.reads_every_index()))
    }

    /// Whether what was kept under `was` for binding `bq`, analyzed as `u`, stands under `now`: the same
    /// environment, or one whose catalog changed in nothing the binding reads since (`plandeps::Reads`;
    /// both are of the new catalog then).
    fn env_stands(&mut self, was: &mut Env, now: &Env, bq: &BoundQuery, u: &mut Option<Arc<Analyzed>>) -> bool {
        if *was == *now {
            return true;
        }
        let Some(reads) = bq.reads.get().and_then(|r| r.downcast_ref::<super::plandeps::Reads>()) else { return false };
        if (was.settings, &was.path, was.who) != (now.settings, &now.path, now.who) || bq.procs.deferred || bq.procs.ends {
            return false;
        }
        let Some(txn) = self.txn.as_ref() else { return false };
        let (cat, bound) = (txn.borrow().next_catalog(), txn.borrow().bound(now.version));
        // (Not over the transaction's own changes: what is marked as standing on those, `Bound::own`, may be another
        // session's plan too, `SHARED`.)
        if bound.own || cat.version != now.version || !reads.hold(&cat) {
            return false;
        }
        was.version = now.version;
        bq.perms.bound_over(bound);
        *u = u.as_ref().map(|u| Arc::new(u.over(&cat, bound)));
        self.passed_over += 1;
        true
    }

    /// `env_stands` of the binding kept for `sql` with `oids`.
    fn param_stands(&mut self, sql: &str, oids: &[u32], env: &Env) -> bool {
        let Some(e) = self.param_entry(sql, oids) else { return false };
        if e.env == *env {
            return true;
        }
        let (mut was, bq, mut u) = (e.env.clone(), e.parsed.bq.clone(), e.unplanned.clone());
        if !self.env_stands(&mut was, env, &bq, &mut u) {
            return false;
        }
        let Some(bound) = self.txn.as_ref().map(|t| t.borrow().bound(env.version)) else { return false };
        let Some(e) = self.param_entry(sql, oids) else { return false };
        (e.env, e.unplanned) = (was, u);
        if let Some(k) = &e.kept {
            k.bq.perms.bound_over(bound);
        }
        true
    }

    /// How this session's next statement reads its literals (`ExecCtx::fmt`, without the catalog's names).
    fn literal_fmt(&self) -> FormatCtx {
        self.state.settings.borrow().format_ctx(crate::types::datetime::Clock::at(self.txn_time))
    }

    /// How many queries ran with a plan kept for their template.
    pub fn kept_plan_uses(&self) -> u64 {
        self.lit_plans.uses
    }

    pub fn kept_plans_made(&self) -> u64 {
        self.lit_plans.made
    }

    /// How many statements took their table's rules as they were kept (`binder::kept_rules`).
    pub fn kept_rule_uses(&self) -> u64 {
        self.state.kept_rules.borrow().uses
    }

    /// Why the last rules that couldn't be kept couldn't.
    pub fn rules_not_kept(&self) -> String {
        self.state.kept_rules.borrow().why.clone()
    }

    fn lit_plan(&mut self, p: &Prepared) -> Option<(Arc<BoundQuery>, Vec<Value>)> {
        let l = p.lit.as_deref()?;
        if self.lit_plans.map.get(&l.scan.shape)?.plans.is_empty() {
            return None;
        }
        let env = self.lit_env()?;
        let kp = self.lit_plans.map.get(&l.scan.shape)?;
        let at = kp.plans.iter().position(|k| k.fixed.iter().all(|(i, t)| l.lit_text(*i) == &**t))?;
        if kp.plans[at].env != env {
            let k = &kp.plans[at];
            let (mut was, bq, mut u) = (k.env.clone(), k.bq.clone(), k.unplanned.clone());
            if !self.env_stands(&mut was, &env, &bq, &mut u) {
                return None;
            }
            let k = &mut self.lit_plans.map.get_mut(&l.scan.shape)?.plans[at];
            (k.env, k.unplanned) = (was, u);
        }
        let k = &self.lit_plans.map.get(&l.scan.shape)?.plans[at];
        let mut vals = Vec::with_capacity(k.params.len());
        let fmt = std::cell::OnceCell::new();
        for p in &k.params {
            vals.push(l.param_value(p, &|| fmt.get_or_init(|| self.literal_fmt()))?);
        }
        k.runs.set(k.runs.get().saturating_add(1));
        k.used.set(self.lit_plans.clock);
        // (The ends' reads are counted once, as the query's planning counts them: here, else
        // by planning it again below.)
        let mut counted = false;
        let (bq, mut reads) = (k.bq.clone(), k.reads.clone());
        let watched = reads.watched();
        if watched || self.reads_hold(&mut reads) {
            let ends = reads.ends.clone();
            if !watched {
                self.lit_plans.map.get_mut(&l.scan.shape)?.plans[at].reads = reads;
            }
            if self.ends_hold(&ends, true) {
                return Some((bq, vals));
            }
            counted = true;
        }
        // What it read changed: the plan another session made since, while what that read holds.
        // (Not one of many rows: what all sessions share is few plans, and small ones.)
        let small = self.lit_plans.map.get(&l.scan.shape)?.plans[at].params.len() <= MAX_SHARED_PARAMS;
        let shared = self.shared_env(&env).filter(|_| small);
        let k = &self.lit_plans.map.get(&l.scan.shape)?.plans[at];
        if let Some(mut s) = shared.as_ref().and_then(|e| shared_plan(&l.scan.shape, e, k))
            && self.reads_hold(&mut s.2)
            && {
                let same = self.ends_hold(&s.2.ends.clone(), !counted);
                counted = true;
                same
            }
        {
            let k = &mut self.lit_plans.map.get_mut(&l.scan.shape)?.plans[at];
            (k.bq, k.unplanned, k.reads) = (s.0.clone(), s.1, s.2);
            return Some((s.0, vals));
        }
        // A relation's size changed: the template's binding planned again, as the query would
        // be (its plan doesn't depend on the values, whatever the sizes); a data-modifying
        // statement's analysis is kept, and only its access paths are planned again.
        let k = &self.lit_plans.map.get(&l.scan.shape)?.plans[at];
        let (generic, types) = (k.generic.clone(), k.params.iter().map(|p| p.ty.clone()).collect());
        let (bound, reads) = match k.unplanned.clone() {
            Some(u) => {
                let (b, reads) = match counted {
                    true => uncounted(|| self.lit_replan(&u, &env.path)),
                    false => self.lit_replan(&u, &env.path),
                };
                // (Debug builds: what binding it again gives. A table's size that another session changes in between makes
                // them differ: then both once more. Another session's DDL does too, for good: `u` was analyzed over the catalog of
                // `env`, and a statement asks for the catalog's version again once it has its locks. So nothing is said then.)
                #[cfg(debug_assertions)]
                {
                    let types: Vec<DataType> = types;
                    let mut b = b.clone();
                    let mut same = false;
                    for _ in 0..5 {
                        let again = uncounted(|| self.lit_bind(&generic, types.clone(), &env.path)).0;
                        same = match (&b, &again) {
                            (Some(b), Some(again)) => same_plan(&again.bq, b, &[], &[]),
                            (None, None) => true,
                            _ => false,
                        };
                        same = same || self.lit_env().as_ref() != Some(&env);
                        if same {
                            break;
                        }
                        b = uncounted(|| self.lit_replan(&u, &env.path)).0;
                    }
                    assert!(same, "re-planned {:?}: binding it gives another plan", p.sql);
                }
                (b.map(|bq| Bound { bq, unplanned: Some(u) }), reads)
            }
            None if counted => uncounted(|| self.lit_bind(&generic, types, &env.path)),
            None => self.lit_bind(&generic, types, &env.path),
        };
        let kp = self.lit_plans.map.get_mut(&l.scan.shape)?;
        match bound {
            Some(b) => {
                let k = &mut kp.plans[at];
                carry_reads(&k.bq, &b.bq);
                k.bq = Arc::new(b.bq);
                k.unplanned = b.unplanned;
                k.reads = Watched::new(reads);
                if let Some(e) = shared {
                    share_plan(&l.scan.shape, e, k);
                }
                Some((k.bq.clone(), vals))
            }
            None => {
                kp.plans.remove(at);
                None
            }
        }
    }

    /// Bind `generic` (a template with parameters of `types`), and what the planner read
    /// (None when it failed, or read a column's data).
    fn lit_bind(&mut self, generic: &Node, types: Vec<DataType>, path: &crate::catalog::names::RawPath) -> (Option<Bound>, Vec<SizeRead>) {
        let (bound, reads) = crate::sql::literals::recording(|| {
            self.with_ctx_path(&[], Some(path.clone()), |ctx| {
                let _own = ctx.own_planning();
                let (bq, unplanned) = analyzed_bound(Binder::new(ctx, types).analyze_statement(generic)?, ctx)?;
                Ok(Bound { bq, unplanned })
            })
        });
        (bound.ok().filter(|_| !reads.contains(&SizeRead::Data)), reads)
    }

    /// `u`'s statement planned again, and what the planner read.
    fn lit_replan(&mut self, u: &Analyzed, path: &crate::catalog::names::RawPath) -> (Option<BoundQuery>, Vec<SizeRead>) {
        let (bound, reads) =
            crate::sql::literals::recording(|| self.with_ctx_path(&[], Some(path.clone()), |ctx| {
                let _own = ctx.own_planning();
                u.plan(ctx)
            }));
        let mut bound = bound.ok().filter(|_| !reads.contains(&SizeRead::Data));
        if let Some(bq) = &mut bound {
            bq.procs.ends = reads.iter().any(|r| matches!(r, SizeRead::End(_)));
        }
        (bound, reads)
    }

    /// After `p` (read through a template) was planned the usual way as `planned`: keep a plan
    /// of its template for the queries that follow, when one fits every value (see above).
    pub(super) fn lit_learn(&mut self, p: &Prepared, stmt: &Node, planned: &BoundQuery) {
        let Some(l) = p.lit.as_deref() else { return };
        // (Planning runs its PL/pgSQL calls each time: a kept plan wouldn't.)
        if planned.procs.folded {
            return;
        }
        if self.state.settings.borrow().module_loaded("auto_explain") || !self.reads_every_index() {
            return;
        }
        // (Not the first time the session sees the template: a query sent once isn't bound
        // twice.)
        let full = self.lit_plans.map.len() >= MAX_KEYS;
        let waits = self.lit_plans.map.get(&l.scan.shape).is_some_and(|kp| kp.wait > 0);
        let env = if waits { self.lit_env() } else { None };
        match self.lit_plans.map.get_mut(&l.scan.shape) {
            None if !full => {
                self.lit_plans.map.insert(l.scan.shape.clone(), KeyPlans::default());
                return;
            }
            Some(kp) if kp.failures >= MAX_FAILURES => return,
            Some(kp) if kp.wait > 0 => {
                let s = kp.plans.last().zip(env).map_or(0, |(k, e)| l.kept_for(&k.fixed, &e));
                kp.last = (s, if kp.last.0 == s { kp.last.1 + 1 } else { 1 });
                kp.wait = if kp.last.1 < AGAIN { kp.wait - 1 } else { 0 };
                return;
            }
            _ => {}
        }
        // (Without room a large one is planned each time, as it would be if no plan were kept: one made and thrown away again costs more.)
        if !self.lit_plans.room(l.scan.lits.len()) {
            return;
        }
        let kept = self.lit_make(l, stmt, planned);
        self.lit_plans.made += 1;
        if self.lit_plans.map.len() >= MAX_KEYS && !self.lit_plans.map.contains_key(&l.scan.shape) {
            self.lit_plans.map.clear();
        }
        let kp = self.lit_plans.map.entry(l.scan.shape.clone()).or_default();
        match kept {
            Some(k) => {
                // (The plan it takes the place of: the same but for the settings or the numbers' types, else one that hasn't
                // paid, else the oldest.)
                let paid = |o: &Kept| o.runs.get() >= WORTH;
                let out = kp.plans.iter().position(|o| o.fixed == k.fixed);
                let out = out.or_else(|| (kp.plans.len() >= MAX_PER_KEY).then(|| kp.plans.iter().position(|o| !paid(o)).unwrap_or(0)));
                if let Some(i) = out {
                    kp.unused = if paid(&kp.plans.remove(i)) { 0 } else { (kp.unused + 1).min(MAX_WAIT) };
                    // (Even: of queries that take turns each has its try.)
                    kp.wait = (1 << kp.unused) & !1;
                }
                kp.plans.push(k);
            }
            None => {
                kp.failures += 1;
                if kp.values.is_none() {
                    let v = self.lit_values(l, stmt);
                    if let Some(kp) = self.lit_plans.map.get_mut(&l.scan.shape) {
                        kp.values = v;
                    }
                }
            }
        }
    }

    fn lit_make(&mut self, l: &LitStmt, stmt: &Node, planned: &BoundQuery) -> Option<Kept> {
        let (cat, tables) = planned_tables(self, planned)?;
        let cands = candidates(stmt, &cat, &tables)?;
        let texts = typed_literals(stmt, &tables);
        // (Without them where one's value matters to the plan after all.)
        let with = if texts.is_empty() { None } else { self.lit_make_with(l, stmt, planned, &cands, &texts) };
        with.or_else(|| self.lit_make_with(l, stmt, planned, &cands, &[]))
    }

    /// `lit_make` with the literals `cands` as parameters, a string only where `texts` has it too.
    fn lit_make_with(&mut self, l: &LitStmt, stmt: &Node, planned: &BoundQuery, cands: &[Slot], texts: &[Typed]) -> Option<Kept> {
        let fmt = self.literal_fmt();
        // The statement with the candidate literals' A_Consts made parameters.
        let mut generic = stmt.clone();
        let (mut j, mut ok) = (0, true);
        let mut params: Vec<Param> = Vec::new();
        let mut vals = Vec::new();
        let mut kept_const = vec![false; l.scan.lits.len()];
        crate::sql::nodewalk::node(&mut generic, &mut |n| {
            // (A cast to the column's type goes with its literal, which isn't met by itself then.)
            let (c, cast) = match &n.node {
                Some(NodeEnum::SubLink(_)) => return ok = false,
                Some(NodeEnum::FuncCall(f)) if f.over.is_some() => return ok = false,
                Some(NodeEnum::AConst(c)) => (c.location, None),
                Some(NodeEnum::TypeCast(t)) => match cast_literal(t) {
                    Some(c) if texts.iter().any(|t| t.cast && t.at == c.location) => (c.location, Some(())),
                    _ => return,
                },
                _ => return,
            };
            let slot = l.tpl.consts.get(j).copied().flatten();
            j += 1;
            let Some((lit, neg)) = slot else { return ok &= cast.is_none() };
            let typed = texts.iter().find(|t| t.at == c);
            let p = match typed {
                Some(t) if t.cast == cast.is_some() => Some(Param { lit, neg, ty: t.ty.clone(), stored: t.stored }),
                Some(_) => None,
                None => l.value(lit, neg).map(|(_, ty)| Param { lit, neg, ty, stored: false }),
            };
            let value = p.filter(|_| cast.is_some() || cands.contains(&Slot::Const(c))).and_then(|p| Some((l.param_value(&p, &|| &fmt)?, p)));
            let Some((v, p)) = value else {
                kept_const[lit as usize] = true;
                return ok &= cast.is_none();
            };
            params.push(p);
            vals.push(v);
            n.node = Some(NodeEnum::ParamRef(pb::ParamRef { number: params.len() as i32, location: c }));
        });
        if !ok || j != l.tpl.consts.len() || params.is_empty() {
            return None;
        }
        let env = self.lit_env()?;
        let types: Vec<DataType> = params.iter().map(|p| p.ty.clone()).collect();
        // (The query's own planning read, and counted, the ends of columns already.)
        let ((bound, reads), named) = crate::catalog::planepoch::naming(|| uncounted(|| self.lit_bind(&generic, types.clone(), &env.path)));
        let (Bound { bq, unplanned }, named) = (bound?, Some(named));
        if !same_plan(planned, &bq, &types, &vals) {
            return None;
        }
        let fixed = (0..l.scan.lits.len() as u32)
            .filter(|&k| kept_const[k as usize] || !params.iter().any(|p| p.lit == k))
            .map(|k| (k, Box::from(l.lit_text(k))))
            .collect();
        if let Some(r) = named.and_then(|n| self.txn.as_ref()?.borrow().with_catalog(|cat| (cat.version == env.version).then(|| super::plandeps::Reads::of(cat, &bq, n)).flatten())) {
            let _ = bq.reads.set(Arc::new(r));
        }
        Some(Kept { fixed, params, generic, bq: Arc::new(bq), unplanned, env, reads: Watched::new(reads), runs: 0.into(), used: self.lit_plans.clock.into() })
    }

    /// The analysis of a SELECT template whose plan depends on its values (`Values`).
    fn lit_values(&mut self, l: &LitStmt, stmt: &Node) -> Option<Values> {
        let Some(NodeEnum::SelectStmt(s)) = &stmt.node else { return None };
        // (A LIMIT's or OFFSET's literal stays a constant: `push_limit` decides by it.)
        let mut kept_locs = Vec::new();
        for n in [s.limit_count.as_deref(), s.limit_offset.as_deref()].into_iter().flatten() {
            crate::sql::nodewalk::node(&mut n.clone(), &mut |x| {
                if let Some(NodeEnum::AConst(c)) = &x.node {
                    kept_locs.push(c.location);
                }
            });
        }
        // (So does the 1 of an ORDER BY 1, at any level: it names a column.)
        let mut generic = stmt.clone();
        crate::sql::nodewalk::node(&mut generic, &mut |x| {
            if let Some(NodeEnum::SortBy(o)) = &x.node
                && let Some(NodeEnum::AConst(c)) = o.node.as_deref().and_then(|n| n.node.as_ref())
            {
                kept_locs.push(c.location);
            }
        });
        let (mut j, mut ok) = (0, true);
        let mut params: Vec<(u32, bool, DataType)> = Vec::new();
        let mut kept_const = vec![false; l.scan.lits.len()];
        crate::sql::nodewalk::node(&mut generic, &mut |n| match &n.node {
            Some(NodeEnum::SubLink(_)) => ok = false,
            Some(NodeEnum::AConst(c)) => {
                let slot = l.tpl.consts.get(j).copied().flatten();
                j += 1;
                let Some((k, neg)) = slot else { return };
                let value = (!kept_locs.contains(&c.location)).then(|| l.value(k, neg)).flatten();
                let Some((_, ty)) = value else {
                    kept_const[k as usize] = true;
                    return;
                };
                params.push((k, neg, ty));
                let location = c.location;
                n.node = Some(NodeEnum::ParamRef(pb::ParamRef { number: params.len() as i32, location }));
            }
            _ => {}
        });
        if !ok || j != l.tpl.consts.len() {
            return None;
        }
        let env = self.lit_env()?;
        let types: Vec<DataType> = params.iter().map(|p| p.2.clone()).collect();
        // (An analysis that raised a notice, folding a constant, isn't kept: PostgreSQL
        // raises it each time it plans the query. Its notices were the query's already.)
        let notices = self.notices.len();
        let clock = crate::types::datetime::read_by_clock();
        let a = crate::exec::collected_notices(|| {
            self.with_ctx_path(&[], Some(env.path.clone()), |ctx| {
                let mut b = Binder::new(ctx, types);
                b.keep_site = true;
                b.analyze_statement(&generic)
            })
        });
        if self.notices.len() > notices {
            self.notices.truncate(notices);
            return None;
        }
        // (Nor one with a literal read by the clock.)
        if crate::types::datetime::read_by_clock() != clock {
            return None;
        }
        let a = a.ok()?;
        if !a.substitutes() {
            return None;
        }
        let fixed = (0..l.scan.lits.len() as u32)
            .filter(|&k| kept_const[k as usize] || !params.iter().any(|p| p.0 == k))
            .map(|k| (k, Box::from(l.lit_text(k))))
            .collect();
        Some(Values { fixed, params, analysis: Arc::new(a), env, ok: None })
    }

    /// A simple query's plan from its template's analysis with its values put in (`Values`):
    /// the first one checked against planning it the usual way (each one in debug builds).
    pub(super) fn lit_values_plan(&mut self, p: &Prepared, params: &[Value]) -> Option<Arc<BoundQuery>> {
        if !params.is_empty() || self.state.settings.borrow().module_loaded("auto_explain") {
            return None;
        }
        let l = p.lit.as_deref()?;
        let env = self.lit_env()?;
        let v = self.lit_plans.map.get(&l.scan.shape)?.values.as_ref()?;
        if v.env != env || v.ok == Some(false) || !v.fixed.iter().all(|(i, t)| l.lit_text(*i) == &**t) {
            return None;
        }
        let mut vals = Vec::with_capacity(v.params.len());
        for (i, neg, ty) in &v.params {
            let (val, t) = l.value(*i, *neg)?;
            if t != *ty {
                return None;
            }
            vals.push(val);
        }
        let (a, checked) = (v.analysis.clone(), v.ok == Some(true));
        let made = self.with_ctx_path(&[], Some(env.path.clone()), |ctx| Ok(a.bind_values(&vals, ctx))).ok()?;
        let mut bq = match made {
            Custom::Plan(Ok(bq)) => bq,
            Custom::Plan(Err(_)) | Custom::Rebind => return None,
            Custom::Never => {
                self.lit_plans.map.get_mut(&l.scan.shape)?.values = None;
                return None;
            }
        };
        bq.params.clear();
        if checked && !cfg!(debug_assertions) {
            self.lit_plans.from_values += 1;
            return Some(Arc::new(bq));
        }
        // (Planned the usual way to check it: the notices folding raises are the plan's
        // already.)
        let notices = self.notices.len();
        let own = crate::exec::collected_notices(|| match p.stmt.as_ref() {
            Some(stmt) => uncounted(|| self.planned(p, stmt, &[])).map(|r| r.0),
            None => Err(crate::error::internal("a query without a tree")),
        });
        self.notices.truncate(notices);
        let own = own.ok()?;
        let same = same_plan(&own, &bq, &[], &[]);
        debug_assert!(same, "plan from the analysis of {:?}:\n{:?}\n{:?}", p.sql, own.plan, bq.plan);
        if let Some(v) = self.lit_plans.map.get_mut(&l.scan.shape)?.values.as_mut() {
            v.ok = Some(same);
        }
        self.lit_plans.from_values += u64::from(same);
        Some(own)
    }

    /// How many simple queries were planned from their template's analysis (`Values`).
    pub fn analysis_query_uses(&self) -> u64 {
        self.lit_plans.from_values
    }

    /// What a plan kept now may be shared under (`SHARED`): None in a session with
    /// temporary objects, which its plans may name where another session's would name its own, and
    /// in a transaction with changes of the catalog, which may be undone (`perms::Bound::own`).
    fn shared_env(&self, env: &Env) -> Option<SharedEnv> {
        if !self.reads_every_index() {
            return None;
        }
        let txn = self.txn.as_ref()?.borrow();
        if txn.bound(env.version).own {
            return None;
        }
        let cat = txn.next_catalog();
        if cat.schema_unchecked(&self.state.temp_schema()).is_some() {
            return None;
        }
        Some(SharedEnv {
            db: self.state.db.instance,
            version: env.version,
            values: self.state.settings.borrow().values_key(),
            path: env.path.clone(),
            who: env.who,
        })
    }
}

/// Plans of templates as a size change left them, shared by the process's sessions: the
/// first session to see a relation's size change plans the template again, and the others
/// take that plan while what it read reads the same. By shape, at most
/// `MAX_SHARED_KEYS` shapes and `MAX_SHARED_PER_KEY` plans each.
static SHARED: std::sync::LazyLock<std::sync::Mutex<HashMap<Box<str>, Vec<SharedKept>>>> =
    std::sync::LazyLock::new(Default::default);
const MAX_SHARED_KEYS: usize = 128;
const MAX_SHARED_PER_KEY: usize = 2;
const MAX_SHARED_PARAMS: usize = 64;

/// What a shared plan was made under: a session's `Env` in its database, settings by value.
#[derive(PartialEq)]
struct SharedEnv {
    db: u64,
    version: u64,
    values: Arc<crate::session::settings::ValuesKey>,
    path: crate::catalog::names::RawPath,
    who: (u32, bool),
}

struct SharedKept {
    env: SharedEnv,
    fixed: Vec<(u32, Box<str>)>,
    params: Vec<Param>,
    bq: Arc<BoundQuery>,
    unplanned: Option<Arc<Analyzed>>,
    reads: Watched,
}

type SharedPlan = (Arc<BoundQuery>, Option<Arc<Analyzed>>, Watched);

/// The plan of `shape` shared under `env` for `k`'s literals.
fn shared_plan(shape: &str, env: &SharedEnv, k: &Kept) -> Option<SharedPlan> {
    let map = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let s = map.get(shape)?.iter().find(|s| s.env == *env && s.fixed == k.fixed && s.params == k.params)?;
    Some((s.bq.clone(), s.unplanned.clone(), s.reads.clone()))
}

/// Share `k`, planned again under `env`.
fn share_plan(shape: &str, env: SharedEnv, k: &Kept) {
    let mut map = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    // (What goes is dropped once the lock is let go.)
    let mut gone = Vec::new();
    if map.len() >= MAX_SHARED_KEYS && !map.contains_key(shape) {
        gone.extend(map.drain().flat_map(|(_, v)| v));
    }
    let v = map.entry(shape.into()).or_default();
    // (Plans of older catalogs of the database go: an analysis holds its catalog.)
    let (old, keep): (Vec<_>, Vec<_>) =
        std::mem::take(v).into_iter().partition(|s| s.env.db == env.db && s.env.version < env.version);
    (*v, gone) = (keep, old.into_iter().chain(gone).collect());
    if let Some(at) = v.iter().position(|s| s.env == env && s.fixed == k.fixed && s.params == k.params) {
        gone.push(v.remove(at));
    } else if v.len() >= MAX_SHARED_PER_KEY {
        gone.push(v.remove(0));
    }
    let (bq, unplanned, reads) = (k.bq.clone(), k.unplanned.clone(), k.reads.clone());
    v.push(SharedKept { env, fixed: k.fixed.clone(), params: k.params.clone(), bq, unplanned, reads });
    drop(map);
    drop(gone);
}

/// Extended-protocol statements' bindings by text and the Parse message's parameter types.
///
/// A Parse binds its query (the generic plan, which reads relation sizes); the binding is
/// kept for the next Parse of the same text while what it depends on reads the same, so an
/// unnamed statement sent again isn't bound again. And PostgreSQL plans an unnamed statement,
/// and a named one's first five executions, afresh with the parameters' values as constants
/// (custom plans): a statement whose plan can't depend on those values (`candidates` over
/// its parameters, checked once against a custom plan with `same_plan`) runs the generic
/// binding instead, counted and costed as the custom plan it is.
#[derive(Default)]
pub(crate) struct ParamPlans {
    map: hashbrown::HashMap<Box<str>, Vec<ParamEntry>>,
    /// Custom plans run with the generic binding (tests).
    uses: u64,
    /// Custom plans made from their Parse's analysis with the values put in (tests).
    from_analysis: u64,
    /// Of those, the last custom plan with its scan chosen again (tests).
    rechosen: u64,
}

struct ParamEntry {
    oids: Box<[u32]>,
    env: Env,
    reads: Watched,
    parsed: Parsed,
    /// Its analysis, planned again when a size changes (`Analyzed::replannable`).
    unplanned: Option<Arc<Analyzed>>,
    /// Whether its custom plans are its binding (None: not checked yet).
    custom_is_generic: Option<bool>,
    /// A custom plan's cost, planning charged.
    custom_cost: Option<f64>,
    /// Whether its analysis with a custom plan's values put in (`Analyzed::bind_values`) was
    /// found to be the custom plan binding them gives (None: not checked yet).
    values_ok: Option<bool>,
    /// The last custom plan made from its analysis, for the next values to choose its scan
    /// again (`Analyzed::rechosen`).
    kept: Option<KeptCustom>,
}

/// A custom plan of a lone scan kept for the next execution: the choice of its scan's path
/// (`paths::ScanChoice`) and the sizes planning read, which must read the same.
struct KeptCustom {
    bq: Arc<BoundQuery>,
    choice: Arc<crate::sql::paths::ScanChoice>,
    reads: Watched,
    /// The custom plan made last (`bq`'s, or the last one rechosen): the next rechosen one
    /// takes its executor tree (`Session::kept_tree`).
    last: Arc<crate::sql::plan::Plan>,
}

/// What a Parse of a query found.
#[derive(Clone)]
pub(super) struct Parsed {
    pub param_types: Vec<DataType>,
    pub param_oids: Vec<(usize, u32)>,
    pub fixed_result: Option<super::ResultRow>,
    /// `PlanUses::literals`.
    pub literals: Option<Arc<FormatCtx>>,
    pub bq: Arc<BoundQuery>,
}

impl Parsed {
    /// Whether it is how `p` was parsed: with these parameters' types, and its literals, where a setting or the clock read them, read
    /// then. (The same text may have been prepared twice under different settings: each statement has its own dates.)
    fn is_of(&self, p: &Prepared) -> bool {
        let literals = match (&self.literals, &p.plans.lock().literals) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        literals && self.param_types == p.param_types
    }
}

const MAX_PARAM_KEYS: usize = 256;
/// Longer statements aren't kept: their trees are big, and seldom sent again and again.
const MAX_PARAM_SQL: usize = 8192;

impl Session {
    /// How many custom plans ran with their statement's generic binding.
    pub fn generic_custom_uses(&self) -> u64 {
        self.param_plans.uses
    }

    /// How many custom plans were their Parse's analysis with the values put in
    /// (`Analyzed::bind_values`).
    pub fn analysis_custom_uses(&self) -> u64 {
        self.param_plans.from_analysis
    }

    /// How many custom plans were the one before with their scan chosen again for the
    /// values (`Analyzed::rechosen`).
    pub fn rechosen_custom_uses(&self) -> u64 {
        self.param_plans.rechosen
    }

    /// What is kept for statement `p`, by its text or its template, goes.
    pub(super) fn forget_plans(&mut self, p: &Prepared) {
        self.param_plans.map.remove(&*p.sql);
        if let Some(l) = p.lit.as_deref() {
            self.lit_plans.map.remove(&l.scan.shape);
        }
    }

    fn param_entry(&mut self, sql: &str, oids: &[u32]) -> Option<&mut ParamEntry> {
        self.param_plans.map.get_mut(sql)?.iter_mut().find(|e| &*e.oids == oids)
    }

    /// Whether `w`'s reads read now what they read: while each watch holds, they do; else
    /// they are read again (and watched again when they read the same).
    fn reads_hold(&mut self, w: &mut Watched) -> bool {
        if w.watched() {
            return true;
        }
        // (Watched before they are read: a change after the read is one the watch sees.)
        let cat = self.txn.as_ref().unwrap().borrow().next_catalog();
        let watches: Vec<_> = w.reads.iter().map(|r| r.watch(&cat, &self.state.db)).collect();
        if !self.values_hold(&w.reads) {
            return false;
        }
        w.watches = watches.into();
        true
    }

    /// Whether the ends of columns `ends` read now what they read, each read again (`count`:
    /// counted in pg_stat, as the planning this stands for counts them).
    fn ends_hold(&mut self, ends: &[EndRead], count: bool) -> bool {
        ends.is_empty()
            || self
                .with_ctx(&[], |ctx| {
                    let mut same = true;
                    for e in ends {
                        same &= e.again(count, ctx) == e.value;
                    }
                    Ok(same)
                })
                .unwrap_or(false)
    }

    /// Whether `reads` read now what they read (the size model's answers first, without a
    /// statement).
    fn values_hold(&mut self, reads: &[SizeRead]) -> bool {
        if reads.is_empty() {
            return true;
        }
        let cat = self.txn.as_ref().unwrap().borrow().next_catalog();
        let mut unknown = false;
        for r in reads {
            match r.holds_known(&cat, &self.state.db) {
                Some(false) => return false,
                Some(true) => {}
                None => unknown = true,
            }
        }
        !unknown || self.with_ctx(&[], |ctx| Ok(reads.iter().all(|r| r.holds(ctx)))).unwrap_or(false)
    }

    /// What a Parse of `sql` with `oids` found before, with the binding's catalog version,
    /// search_path and role, when binding it now would find the same; and whether its custom
    /// plans are that binding.
    pub(super) fn param_parsed(&mut self, sql: &str, oids: &[u32]) -> Option<(Parsed, u64, crate::catalog::names::RawPath, (u32, bool), bool)> {
        self.param_plans.map.get(sql)?;
        let env = self.lit_env()?;
        let mut e = self.param_entry(sql, oids)?;
        if e.env != env {
            if !self.param_stands(sql, oids, &env) {
                return None;
            }
            e = self.param_entry(sql, oids)?;
        }
        let custom = e.custom_is_generic == Some(true);
        if e.reads.watched() {
            return Some((e.parsed.clone(), env.version, env.path, env.who, custom));
        }
        let (parsed, mut reads) = (e.parsed.clone(), e.reads.clone());
        if self.reads_hold(&mut reads) {
            self.param_entry(sql, oids)?.reads = reads;
            return Some((parsed, env.version, env.path, env.who, custom));
        }
        // A size changed: its analysis planned again (`Analyzed::replannable`; PostgreSQL plans
        // nothing at a Parse, so nothing is counted, and ends that moved are seen when an
        // execution plans it, `param_current`).
        let u = self.param_entry(sql, oids)?.unplanned.clone()?;
        let (bq, reads) = uncounted(|| self.lit_replan(&u, &env.path));
        let bq = bq?;
        carry_reads(&parsed.bq, &bq);
        let parsed = Parsed { bq: Arc::new(bq), ..parsed };
        let e = self.param_entry(sql, oids)?;
        (e.parsed, e.reads, e.custom_cost, e.kept) = (parsed.clone(), Watched::new(reads), None, None);
        Some((parsed, env.version, env.path, env.who, custom))
    }

    /// Keep what a Parse of `sql` with `oids` found, its binding having read `reads`; whether
    /// its custom plans are known to be that binding.
    pub(super) fn param_keep(
        &mut self,
        sql: &str,
        oids: &[u32],
        parsed: Parsed,
        reads: Vec<SizeRead>,
        unplanned: Option<Arc<Analyzed>>,
    ) -> bool {
        if sql.len() > MAX_PARAM_SQL || reads.contains(&SizeRead::Data) {
            return false;
        }
        let Some(env) = self.lit_env() else { return false };
        if let Some(e) = self.param_entry(sql, oids) {
            // (The same catalog and settings: whether custom plans are the binding stands.)
            if e.env != env {
                e.custom_is_generic = None;
                e.values_ok = None;
            }
            (e.env, e.reads, e.parsed, e.unplanned, e.custom_cost, e.kept) = (env, Watched::new(reads), parsed, unplanned, None, None);
            return e.custom_is_generic == Some(true);
        }
        if self.param_plans.map.len() >= MAX_PARAM_KEYS {
            self.param_plans.map.clear();
        }
        let reads = Watched::new(reads);
        let e = ParamEntry { oids: oids.into(), env, reads, parsed, unplanned, custom_is_generic: None, custom_cost: None, values_ok: None, kept: None };
        self.param_plans.map.entry(sql.into()).or_default().push(e);
        false
    }

    /// Whether a custom plan of `p` with `params` may be its generic binding: values not
    /// null, no domain parameters, no auto_explain (which would show `$n`); the Parse's types.
    fn param_custom_key(&self, p: &Prepared, params: &[Value]) -> Option<Box<[u32]>> {
        let plans = p.plans.lock();
        let oids = plans.parse_oids.clone()?;
        let plain = plans.param_oids.is_empty()
            && !params.is_empty()
            && !params.iter().any(Value::is_null)
            && !self.state.settings.borrow().module_loaded("auto_explain");
        plain.then_some(oids)
    }

    /// A custom plan of `p` with `params` when it is the statement's generic binding: that
    /// binding, and the custom plan's cost (None for the unnamed statement: found when a later
    /// execution needs it, `PlanUses::uncosted`). `fresh`: the Bind right after a Parse that
    /// found the binding to be its custom plan (`PlanUses::fresh_generic`).
    pub(super) fn param_custom(&mut self, p: &Prepared, params: &[Value], fresh: bool) -> Option<(Arc<BoundQuery>, Option<f64>)> {
        let (unnamed, procs) = {
            let plans = p.plans.lock();
            (plans.unnamed, plans.procs)
        };
        if procs {
            return None;
        }
        let oids = self.param_custom_key(p, params)?;
        if fresh
            && unnamed
            && self.reads_every_index()
            && let Some(bq) = p.bound.lock().as_ref().map(|b| b.3.clone()).filter(|bq| !bq.procs.ends)
        {
            self.param_plans.uses += 1;
            return Some((bq, None));
        }
        // (Custom plans not known to be the binding need no environment read: the caller
        // binds them, starting the transaction itself.)
        if self.param_entry(&p.sql, &oids)?.custom_is_generic != Some(true) {
            return None;
        }
        let env = self.lit_env()?;
        let mut e = self.param_entry(&p.sql, &oids)?;
        if e.env != env {
            if !self.param_stands(&p.sql, &oids, &env) {
                return None;
            }
            e = self.param_entry(&p.sql, &oids)?;
        }
        if !e.parsed.is_of(p) {
            return None;
        }
        let (bq, cost) = self.param_current(&p.sql, &oids, &env, true)?;
        let cost = match cost {
            _ if unnamed => None,
            Some(c) => Some(c),
            None => {
                let c = self.plan_cost(&bq, params, true);
                self.param_entry(&p.sql, &oids)?.custom_cost = Some(c);
                Some(c)
            }
        };
        self.param_plans.uses += 1;
        Some((bq, cost))
    }

    /// The generic binding kept for `sql` with `oids` as planning it now under `env`, the
    /// entry's, would give it, and its cost as a custom plan when known: the one kept, while
    /// what it read reads the same, else its analysis planned again (as the next Parse would,
    /// `param_parsed`; a named statement has none). `count`: this stands for a planning
    /// PostgreSQL makes, its reads of columns' ends counted once.
    fn param_current(&mut self, sql: &str, oids: &[u32], env: &Env, count: bool) -> Option<(Arc<BoundQuery>, Option<f64>)> {
        let e = self.param_entry(sql, oids)?;
        let (bq, mut reads, cost) = (e.parsed.bq.clone(), e.reads.clone(), e.custom_cost);
        let mut count = count;
        if self.reads_hold(&mut reads) {
            let ends = reads.ends.clone();
            self.param_entry(sql, oids)?.reads = reads;
            if self.ends_hold(&ends, count) {
                return Some((bq, cost));
            }
            count = false;
        }
        let u = self.param_entry(sql, oids)?.unplanned.clone()?;
        let (b, reads) = if count { self.lit_replan(&u, &env.path) } else { uncounted(|| self.lit_replan(&u, &env.path)) };
        let b = b?;
        carry_reads(&bq, &b);
        let bq = Arc::new(b);
        let e = self.param_entry(sql, oids)?;
        (e.parsed.bq, e.reads, e.custom_cost, e.kept) = (bq.clone(), Watched::new(reads), None, None);
        Some((bq, None))
    }

    /// Whether what the binding kept for `sql` read, sizes and ends of columns, still reads the
    /// same: another session may change either while the query is planned again to check it.
    #[cfg(debug_assertions)]
    pub(super) fn param_reads_same(&mut self, sql: &str, oids: &[u32]) -> bool {
        let reads = self.param_entry(sql, oids).map(|e| e.reads.clone());
        reads.is_none_or(|r| self.values_hold(&r.reads) && self.ends_hold(&r.ends, false))
    }

    /// Whether `param_learn` may note something of `p` (its text has generic bindings kept):
    /// then its custom plan's cost is needed as the plan is made.
    pub(super) fn param_learns(&self, p: &Prepared) -> bool {
        self.param_plans.map.contains_key(&*p.sql)
    }

    /// After a custom plan `custom` (costing `cost`) of `p` with `params` was made the usual
    /// way: note whether its custom plans are its generic binding, when not known yet.
    pub(super) fn param_learn(&mut self, p: &Prepared, stmt: &Node, custom: &BoundQuery, params: &[Value], cost: f64) {
        let Some(oids) = self.param_custom_key(p, params) else { return };
        if !self.param_plans.map.contains_key(&*p.sql) {
            return;
        }
        let Some(env) = self.lit_env() else { return };
        let Some(mut e) = self.param_entry(&p.sql, &oids) else { return };
        if e.env != env {
            if !self.param_stands(&p.sql, &oids, &env) {
                return;
            }
            let Some(now) = self.param_entry(&p.sql, &oids) else { return };
            e = now;
        }
        if e.custom_is_generic.is_some() || e.env != env || !e.parsed.is_of(p) {
            return;
        }
        // (Bound over other sizes, it could differ by its estimates alone.)
        let Some((bq, _)) = self.param_current(&p.sql, &oids, &env, false) else { return };
        let ok = params_free(self, stmt, custom) && same_plan(custom, &bq, &p.param_types, params);
        if let Some(e) = self.param_entry(&p.sql, &oids) {
            e.custom_is_generic = Some(ok);
            e.custom_cost = ok.then_some(cost);
        }
    }
}

impl Session {
    /// A custom plan of `p` with `params` made from its Parse's analysis with the values put
    /// in (`Analyzed::bind_values`), PostgreSQL's custom plan of its cached query tree. The
    /// first one of an entry is checked against binding the values afresh (and every one in
    /// debug builds); None: bind afresh. `reuse`: when the custom plan before is a lone scan
    /// whose sizes read the same, its scan's path chosen again for these values
    /// (`Analyzed::rechosen`, planning's result) instead (not for EXPLAIN EXECUTE).
    pub(super) fn values_custom(&mut self, p: &Prepared, stmt: &Node, params: &[Value], reuse: bool) -> Option<Arc<BoundQuery>> {
        let oids = {
            let plans = p.plans.lock();
            if plans.procs || !plans.param_oids.is_empty() {
                return None;
            }
            plans.parse_oids.clone()?
        };
        self.param_plans.map.get(&*p.sql)?;
        let env = self.lit_env()?;
        let mut e = self.param_entry(&p.sql, &oids)?;
        if e.env != env {
            if !self.param_stands(&p.sql, &oids, &env) {
                return None;
            }
            e = self.param_entry(&p.sql, &oids)?;
        }
        if !e.parsed.is_of(p) || e.values_ok == Some(false) {
            return None;
        }
        let (a, checked) = (e.unplanned.clone()?, e.values_ok == Some(true));
        let kept = e.kept.as_ref().filter(|_| reuse && checked).map(|k| (k.bq.clone(), k.choice.clone(), k.reads.clone()));
        if let Some((kb, choice, mut reads)) = kept
            && self.reads_hold(&mut reads)
            && let Some(bq) = self.with_ctx(params, |ctx| Ok(a.rechosen(&kb, &choice, params, ctx))).ok().flatten()
        {
            // (Debug builds: it is the plan planning the values gives, costing the same.)
            #[cfg(debug_assertions)]
            if let Ok(Custom::Plan(Ok(own))) = self.with_ctx(params, |ctx| Ok(a.bind_values(params, ctx))) {
                assert!(same_plan(&own, &bq, &[], &[]), "rechosen custom plan of {:?} with {params:?}:\n{:?}\n{:?}", p.sql, own.plan, bq.plan);
                let (c, r) = (self.plan_cost(&own, params, true), self.plan_cost(&bq, params, true));
                assert!((c - r).abs() <= 1e-9 * c.abs().max(1.0), "rechosen custom cost of {:?}: {c} {r}", p.sql);
            }
            let bq = Arc::new(bq);
            if let Some(k) = self.param_entry(&p.sql, &oids).and_then(|e| e.kept.as_mut()) {
                k.reads = reads;
                let last = std::mem::replace(&mut k.last, bq.plan.clone());
                self.rechosen_after = Some((bq.plan.clone(), last));
            }
            self.param_plans.from_analysis += 1;
            self.param_plans.rechosen += 1;
            return Some(bq);
        }
        let ((made, choice), mut reads) = crate::sql::literals::recording(|| {
            crate::sql::paths::keeping_choice(|| self.with_ctx(params, |ctx| Ok(a.bind_values(params, ctx))))
        });
        for r in &reads {
            crate::sql::literals::note_read(|| r.clone());
        }
        let bq = match made.ok()? {
            Custom::Plan(Ok(bq)) => Arc::new(bq),
            Custom::Plan(Err(_)) | Custom::Rebind => return None,
            Custom::Never => {
                self.param_entry(&p.sql, &oids)?.values_ok = Some(false);
                return None;
            }
        };
        // (A scan's estimates read from its data are made again as its path is chosen.)
        reads.retain(|r| !matches!(r, SizeRead::Data | SizeRead::End(_)));
        let kept = choice.filter(|_| a.rechoosable()).map(|choice| KeptCustom { last: bq.plan.clone(), bq: bq.clone(), choice, reads: Watched::new(reads) });
        if checked && !cfg!(debug_assertions) {
            if let Some(e) = self.param_entry(&p.sql, &oids) {
                e.kept = kept;
            }
            self.param_plans.from_analysis += 1;
            return Some(bq);
        }
        let notices = self.notices.len();
        let own = crate::exec::collected_notices(|| uncounted(|| self.bound_custom_afresh(p, stmt, params)));
        self.notices.truncate(notices);
        let own = own.ok()?;
        let same = same_plan(&own, &bq, &[], &[]);
        debug_assert!(same, "custom plan from the analysis of {:?} with {params:?}:\n{:?}\n{:?}", p.sql, own.plan, bq.plan);
        if let Some(e) = self.param_entry(&p.sql, &oids) {
            e.values_ok = Some(same);
            e.kept = kept.filter(|_| same);
        }
        self.param_plans.from_analysis += u64::from(same);
        Some(Arc::new(own))
    }
}

/// Whether every parameter of `stmt` (planned as `planned`) is one whose value can't change
/// its plan (`candidates`), with no sub-select or window function.
fn params_free(s: &Session, stmt: &Node, planned: &BoundQuery) -> bool {
    let Some((cat, tables)) = planned_tables(s, planned) else { return false };
    let Some(cands) = candidates(stmt, &cat, &tables) else { return false };
    let mut ok = true;
    crate::sql::nodewalk::node(&mut stmt.clone(), &mut |n| match &n.node {
        Some(NodeEnum::SubLink(_)) => ok = false,
        Some(NodeEnum::FuncCall(f)) if f.over.is_some() => ok = false,
        Some(NodeEnum::ParamRef(r)) => ok &= cands.contains(&Slot::Param(r.number)),
        _ => {}
    });
    ok
}

/// `a` planned, with `a` itself when planning it again gives what analyzing and planning it
/// again would (`Analyzed::replannable`).
pub(super) fn analyzed_bound(a: Analyzed, ctx: &crate::exec::ExecCtx) -> crate::error::Result<(BoundQuery, Option<Arc<Analyzed>>)> {
    if a.replannable() {
        Ok((a.plan(ctx)?, Some(Arc::new(a))))
    } else {
        Ok((a.into_bound(ctx)?, None))
    }
}

/// `made`, `was` planned again as sizes changed, rests on what that did.
fn carry_reads(was: &BoundQuery, made: &BoundQuery) {
    if let Some(r) = was.reads.get() {
        let _ = made.reads.set(r.clone());
    }
}

/// Whether `generic` with `vals` for its parameters is the plan `planned` is.
pub(super) fn same_plan(planned: &BoundQuery, generic: &BoundQuery, types: &[DataType], vals: &[Value]) -> bool {
    if generic.hidden_rtes != planned.hidden_rtes || format!("{:?}", generic.cols) != format!("{:?}", planned.cols) {
        return false;
    }
    let consts: Vec<String> = types.iter().zip(vals).map(|(t, v)| format!("{:?}", Expr::Const(v.clone(), t.clone()))).collect();
    with_values(&renumbered(&format!("{:?}", generic.plan)), &consts) == renumbered(&format!("{:?}", planned.plan))
}

/// A plan's Debug text with each parameter's (`$1`) replaced by its value's. (A number read to its end: `$1` isn't in `$10`. In one
/// pass: an INSERT of many rows has hundreds. What is in a string is no parameter.)
fn with_values(text: &str, vals: &[String]) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len() + vals.iter().map(String::len).sum::<usize>());
    let (mut from, mut i) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'"' => i = string_end(b, i),
            b'$' => {
                let end = i + 1 + b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
                if let Some(v) = text[i + 1..end].parse::<usize>().ok().and_then(|n| vals.get(n.checked_sub(1)?)) {
                    out.push_str(&text[from..i]);
                    out.push_str(v);
                    from = end;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Past the string of a Debug text that begins at `i`.
fn string_end(b: &[u8], i: usize) -> usize {
    let mut i = i + 1;
    while i < b.len() && b[i] != b'"' {
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    (i + 1).min(b.len())
}

/// A plan's Debug text with the numbers each binding gives its sub-selects and CTEs
/// (`Binder::fresh_id`) in the order they appear: the same query bound twice reads the same, and
/// what refers to one still has to refer to the same one.
pub(crate) fn renumbered(text: &str) -> String {
    const MARKS: [&str; 3] = ["SUBQUERY#", "CteScan { id: ", "ctes: [("];
    let mut ids: Vec<&str> = Vec::new();
    let mut out = String::with_capacity(text.len());
    // (The CTE lists being read: the nesting each one's items are at.)
    let (mut lists, mut depth): (Vec<usize>, usize) = (Vec::new(), 0);
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let mut taken = c.len_utf8();
        let mut numbered = false;
        if let Some(m) = MARKS.iter().find(|m| rest.starts_with(**m)) {
            taken = m.len();
            numbered = true;
            if *m == MARKS[2] {
                lists.push(depth + 1);
                depth += 2;
            } else if *m == MARKS[1] {
                depth += 1;
            }
        } else {
            match c {
                // (A string's brackets aren't the plan's.)
                '"' => {
                    taken = string_end(rest.as_bytes(), 0);
                }
                '(' | '[' | '{' => {
                    numbered = c == '(' && lists.last() == Some(&depth);
                    depth += 1;
                }
                ')' | ']' | '}' => {
                    if c == ']' && lists.last() == Some(&depth) {
                        lists.pop();
                    }
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        out.push_str(&rest[..taken]);
        rest = &rest[taken..];
        if numbered {
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            if n > 0 {
                let at = ids.iter().position(|i| *i == &rest[..n]).unwrap_or_else(|| {
                    ids.push(&rest[..n]);
                    ids.len() - 1
                });
                out.push_str(&at.to_string());
                rest = &rest[n..];
            }
        }
    }
    out
}

/// The tables a planned statement reads or writes, each once, when all are plain (no rules,
/// row security, inheritance or partitions).
fn planned_tables(s: &Session, planned: &BoundQuery) -> Option<(Arc<Cat>, Vec<Arc<Table>>)> {
    let cat = s.txn.as_ref()?.borrow().catalog();
    let mut tables: Vec<Arc<Table>> = Vec::with_capacity(planned.perms.rels.len());
    for rel in &planned.perms.rels {
        if rel.as_user.is_some() {
            return None;
        }
        if !tables.iter().any(|t| t.oid == rel.oid) {
            tables.push(plain_table(&cat, rel.oid, &s.state)?);
        }
    }
    (!tables.is_empty()).then_some((cat, tables))
}

/// Table `oid`, a user's with no rules, row security, inheritance or partitions, and no CHECK
/// constraint under constraint_exclusion = on (which some values contradict, others not).
pub(crate) fn plain_table(cat: &Cat, oid: u32, sess: &super::state::SessionState) -> Option<Arc<Table>> {
    let t = cat.table(oid)?.clone();
    let plain = t.oid >= crate::catalog::FIRST_USER_OID
        && !t.rls
        && t.inherits.is_empty()
        && t.partkey.is_none()
        && t.partbound.is_none()
        && t.foreign.is_none()
        && cat.children(t.oid).is_empty()
        && !cat.class_has_subclass.contains(&t.oid)
        && !cat.class_has_rules.contains(&t.oid)
        && !(t.constraints.iter().any(|c| matches!(c.kind, crate::catalog::ConstraintKind::Check { .. }))
            && sess.settings.borrow().get_str("constraint_exclusion") == Some("on"));
    plain.then_some(t)
}

/// The literals and parameters of `stmt` (on `tables`) whose values may be parameters of a
/// plan kept for every value (see above); None when the statement keeps no plan.
pub(crate) fn candidates(stmt: &Node, cat: &Cat, tables: &[Arc<Table>]) -> Option<Vec<Slot>> {
    let mut out = Vec::new();
    let mut from = Joined { cat, tables, rels: Vec::new(), using: Vec::new(), equal: Vec::new(), values: Vec::new() };
    match stmt.node.as_ref()? {
        NodeEnum::UpdateStmt(u) => {
            if !u.from_clause.is_empty() || u.with_clause.is_some() {
                return None;
            }
            for t in &u.target_list {
                let Some(NodeEnum::ResTarget(r)) = &t.node else { return None };
                if !r.indirection.is_empty() {
                    return None;
                }
                stored(r.val.as_deref()?, &mut out);
            }
            from.table(u.relation.as_ref()?)?;
            from.quals(u.where_clause.as_deref()?)?;
        }
        NodeEnum::DeleteStmt(d) => {
            if !d.using_clause.is_empty() || d.with_clause.is_some() {
                return None;
            }
            from.table(d.relation.as_ref()?)?;
            from.quals(d.where_clause.as_deref()?)?;
        }
        NodeEnum::InsertStmt(i) => {
            if i.with_clause.is_some() {
                return None;
            }
            let Some(NodeEnum::SelectStmt(s)) = i.select_stmt.as_deref()?.node.as_ref() else { return None };
            if s.values_lists.is_empty() {
                return None;
            }
            for row in &s.values_lists {
                let Some(NodeEnum::List(row)) = &row.node else { return None };
                for v in &row.items {
                    out.extend(v.node.as_ref().and_then(slot));
                }
            }
            // (What an ON CONFLICT's conditions compare stays as it is: an index's predicate may be implied by it.)
            for t in i.on_conflict_clause.iter().flat_map(|c| &c.target_list) {
                let Some(NodeEnum::ResTarget(r)) = &t.node else { return None };
                if !r.indirection.is_empty() {
                    return None;
                }
                stored(r.val.as_deref()?, &mut out);
            }
            from.table(i.relation.as_ref()?)?;
        }
        NodeEnum::SelectStmt(s) => {
            let plain = s.distinct_clause.is_empty()
                && s.into_clause.is_none()
                && s.group_clause.is_empty()
                && s.having_clause.is_none()
                && s.window_clause.is_empty()
                && s.values_lists.is_empty()
                && s.with_clause.is_none()
                && s.op == pb::SetOperation::SetopNone as i32;
            if !plain {
                return None;
            }
            let mut on = Vec::new();
            for f in &s.from_clause {
                from.item(f, &mut on)?;
            }
            for q in on {
                from.quals(q)?;
            }
            s.where_clause.as_deref().map_or(Some(()), |w| from.quals(w))?;
            // (A parameter that is a LIMIT's or OFFSET's too: the plan is made for that many rows.)
            let limits = |p: i32| {
                [&s.limit_count, &s.limit_offset].into_iter().filter_map(|n| n.as_deref()).any(|n| {
                    crate::sql::nodewalk::any(n, &mut |x| matches!(&x.node, Some(NodeEnum::ParamRef(r)) if r.number == p))
                })
            };
            if from.values.iter().any(|(_, v)| matches!(v, Slot::Param(p) if limits(*p))) {
                return None;
            }
        }
        _ => return None,
    }
    from.value_free(&mut out)?;
    Some(out)
}

/// The literal a cast is of, when it is of one.
fn cast_literal(t: &pb::TypeCast) -> Option<&pb::AConst> {
    match t.arg.as_deref()?.node.as_ref()? {
        NodeEnum::AConst(c) => Some(c),
        _ => None,
    }
}

/// The literals of `stmt` that are read as a column's type, a plain one: a string or a number stored in it (an INSERT's rows, a SET), with
/// its length, or with a cast to it; a string compared with it by "=", as the type that is compared. (Where that isn't what the binder
/// makes of one, `same_plan` says so.)
fn typed_literals(stmt: &Node, tables: &[Arc<Table>]) -> Vec<Typed> {
    use DataType::*;
    use pb::a_const::Val;
    let [t] = tables else { return Vec::new() };
    let string = |n: Option<&Node>| match n.and_then(|n| n.node.as_ref()) {
        Some(NodeEnum::AConst(c)) if matches!(c.val, Some(Val::Sval(_))) => Some(c.location),
        _ => None,
    };
    let number = |ty: &DataType| matches!(ty, Int2 | Int4 | Int8 | Float4 | Float8 | Numeric(_));
    // (What a type's input reads by the text, the settings and the clock alone. A domain's checks are the usual way's.)
    let plain = |ty: &DataType| {
        number(ty)
            || matches!(ty, Text | Varchar(_) | Bpchar(_) | Bool | Date | Time(_) | Timetz(_) | Timestamp(_) | Timestamptz(_) | Interval(_) | Uuid
                | Json | Jsonb | Bytea | Inet | Cidr | Macaddr | Macaddr8)
    };
    let column = |name: &str| t.columns.iter().find(|c| !c.dropped && c.name == name);
    let typed = |name: &str| column(name).filter(|c| c.ty == Text || c.domain.is_none() && plain(&c.ty)).map(|c| c.ty.clone());
    let compared = |n: Option<&Node>| match n.and_then(|n| n.node.as_ref()) {
        Some(NodeEnum::ColumnRef(r)) => r.fields.last().and_then(crate::sql::binder::ast::sval).and_then(typed).map(|ty| match ty {
            Varchar(_) => Text,
            ty => ty.without_typmod(),
        }),
        _ => None,
    };
    let mut out = Vec::new();
    // `v` stored in column `name`.
    let mut stored = |v: Option<&Node>, name: &str| {
        let Some(c) = column(name) else { return };
        let array = matches!(&c.ty, Array(e) if plain(e) && e.without_typmod() == **e);
        if !(c.ty == Text || c.domain.is_none() && (array || plain(&c.ty))) {
            return;
        }
        let (lit, cast) = match v.and_then(|v| v.node.as_ref()) {
            Some(NodeEnum::AConst(l)) => (l, false),
            Some(NodeEnum::TypeCast(x)) => match cast_literal(x).zip(x.type_name.as_ref()) {
                Some((l, tn)) if casts_to(tn, &c.ty) => (l, true),
                _ => return,
            },
            _ => return,
        };
        let takes = match lit.val {
            Some(Val::Sval(_)) => true,
            Some(Val::Ival(_) | Val::Fval(_)) => number(&c.ty),
            _ => false,
        };
        if takes {
            out.push(Typed { at: lit.location, ty: c.ty.clone(), stored: true, cast });
        }
    };
    let mut set = |targets: &[Node]| {
        for r in targets {
            if let Some(NodeEnum::ResTarget(r)) = &r.node
                && r.indirection.is_empty()
            {
                stored(r.val.as_deref(), &r.name);
            }
        }
    };
    match &stmt.node {
        Some(NodeEnum::InsertStmt(i)) => {
            set(i.on_conflict_clause.as_ref().map_or(&[], |c| &c.target_list));
            let Some(NodeEnum::SelectStmt(s)) = i.select_stmt.as_deref().and_then(|n| n.node.as_ref()) else { return out };
            let all: Vec<&str> = match &i.cols[..] {
                [] => t.columns.iter().filter(|c| !c.dropped).map(|c| c.name.as_str()).collect(),
                cols => cols.iter().map(|c| if let Some(NodeEnum::ResTarget(r)) = &c.node && r.indirection.is_empty() { r.name.as_str() } else { "" }).collect(),
            };
            for row in &s.values_lists {
                if let Some(NodeEnum::List(row)) = &row.node {
                    row.items.iter().zip(&all).for_each(|(v, c)| stored(Some(v), c));
                }
            }
        }
        Some(NodeEnum::UpdateStmt(u)) => set(&u.target_list),
        _ => {}
    }
    crate::sql::nodewalk::any(stmt, &mut |n| {
        if let Some(NodeEnum::AExpr(e)) = &n.node
            && op_name(e) == Some("=")
        {
            let (l, r) = (e.lexpr.as_deref(), e.rexpr.as_deref());
            let found = string(r).zip(compared(l)).or_else(|| string(l).zip(compared(r)));
            out.extend(found.map(|(at, ty)| Typed { at, ty, stored: false, cast: false }));
        }
        false
    });
    out
}

/// Whether a cast to `tn` is one to column type `ty` as it is without a length, by its name. (A type of another schema with that name
/// is seen by `same_plan`, and a change of the search_path by the plan's `Env`.)
fn casts_to(tn: &pb::TypeName, ty: &DataType) -> bool {
    let (elem, array) = match ty {
        DataType::Array(e) => (&**e, true),
        ty => (ty, false),
    };
    let name = match &tn.names[..] {
        [n] => crate::sql::binder::ast::sval(n),
        [s, n] if crate::sql::binder::ast::sval(s) == Some("pg_catalog") => crate::sql::binder::ast::sval(n),
        _ => None,
    };
    !tn.setof && !tn.pct_type && tn.typmods.is_empty() && array != tn.array_bounds.is_empty() && name.is_some_and(|n| n == elem.typname())
}

/// The FROM of a statement `candidates` reads: its relations, each one of `tables`, and what
/// its conditions compare.
struct Joined<'a> {
    cat: &'a Cat,
    tables: &'a [Arc<Table>],
    /// Each relation's name in the query, and its table (in `tables`).
    rels: Vec<(&'a str, usize)>,
    /// The columns of JOIN ... USING.
    using: Vec<&'a str>,
    /// Columns (a relation, a column of its table) the conditions make equal.
    equal: Vec<[(usize, usize); 2]>,
    /// Values, with the column each is compared with.
    values: Vec<((usize, usize), Slot)>,
}

impl<'a> Joined<'a> {
    fn table(&mut self, rv: &'a pb::RangeVar) -> Option<()> {
        let mut named = (0..self.tables.len()).filter(|&i| self.tables[i].name == rv.relname);
        let at = named.next().filter(|_| named.next().is_none())?;
        // (Another name for a column, `AS t(a, b)`, isn't its table's.)
        if rv.alias.as_ref().is_some_and(|a| !a.colnames.is_empty()) {
            return None;
        }
        let name = crate::sql::binder::ast::rv_refname(rv);
        if self.rels.iter().any(|r| r.0 == name) {
            return None;
        }
        self.rels.push((name, at));
        Some(())
    }

    /// An item of FROM: a table, or a join of them, whose ON goes to `on`.
    fn item(&mut self, n: &'a Node, on: &mut Vec<&'a Node>) -> Option<()> {
        match n.node.as_ref()? {
            NodeEnum::RangeVar(rv) => self.table(rv),
            NodeEnum::JoinExpr(j) if !j.is_natural && j.alias.is_none() && j.join_using_alias.is_none() => {
                self.item(j.larg.as_deref()?, on)?;
                self.item(j.rarg.as_deref()?, on)?;
                for c in &j.using_clause {
                    let Some(NodeEnum::String(c)) = &c.node else { return None };
                    if c.sval != crate::sql::binder::ast::IMPLICIT_USING {
                        self.using.push(&c.sval);
                    }
                }
                on.extend(j.quals.as_deref());
                Some(())
            }
            _ => None,
        }
    }

    /// The column a reference names (one of a USING's: any relation's column of the name,
    /// `value_free` taking them all as equal).
    fn column(&self, r: &pb::ColumnRef) -> Option<(usize, usize)> {
        let mut names = r.fields.iter().map(|f| match &f.node {
            Some(NodeEnum::String(s)) => Some(s.sval.as_str()),
            _ => None,
        });
        let (first, second) = (names.next()??, names.next());
        if names.next().is_some() {
            return None;
        }
        let (rel, name) = match second {
            Some(c) => (Some(first), c?),
            None => (None, first),
        };
        let mut found = self
            .rels
            .iter()
            .enumerate()
            .filter(|(_, r)| rel.is_none_or(|n| n == r.0))
            .filter_map(|(i, r)| Some((i, self.position(r.1, name)?)));
        let c = found.next()?;
        (found.next().is_none() || self.using.contains(&name)).then_some(c)
    }

    fn position(&self, table: usize, name: &str) -> Option<usize> {
        self.tables[table].columns.iter().position(|c| !c.dropped && c.name == name)
    }

    /// A conjunction of `column = value`, `column = column` and `column IS [NOT] NULL`.
    fn quals(&mut self, n: &'a Node) -> Option<()> {
        match n.node.as_ref()? {
            NodeEnum::BoolExpr(b) if b.boolop == pb::BoolExprType::AndExpr as i32 => {
                b.args.iter().try_for_each(|a| self.quals(a))
            }
            NodeEnum::NullTest(t) => match t.arg.as_deref()?.node.as_ref()? {
                NodeEnum::ColumnRef(r) => self.column(r).map(|_| ()),
                _ => None,
            },
            NodeEnum::AExpr(e) if e.kind == pb::AExprKind::AexprOp as i32 && op_name(e) == Some("=") => {
                match (e.lexpr.as_deref()?.node.as_ref()?, e.rexpr.as_deref()?.node.as_ref()?) {
                    (NodeEnum::ColumnRef(l), NodeEnum::ColumnRef(r)) => {
                        self.equal.push([self.column(l)?, self.column(r)?]);
                    }
                    (NodeEnum::ColumnRef(r), v) | (v, NodeEnum::ColumnRef(r)) => {
                        self.values.push((self.column(r)?, slot(v)?));
                    }
                    _ => return None,
                }
                Some(())
            }
            _ => None,
        }
    }

    /// The values compared, to `out`: None unless every column equal to one, by the
    /// conditions, has the same estimates whatever it is, and is equal to no other value (the
    /// planner compares every column of an equivalence class with its constant; two would
    /// have to be the same one).
    fn value_free(&self, out: &mut Vec<Slot>) -> Option<()> {
        // (Every table the plan reads is in FROM: a view's, or an inlined function's, isn't.)
        if (0..self.tables.len()).any(|t| !self.rels.iter().any(|r| r.1 == t)) {
            return None;
        }
        // (Two values of a join that are one constant are one equivalence class's
        // (process_equivalence finds the constant already a member), which joins its
        // relations or removes one, remove_useless_self_joins; two different ones aren't.)
        if self.rels.len() > 1
            && let Some((_, first)) = self.values.first()
            && !self.values.iter().all(|(_, v)| matches!(v, Slot::Param(_)) && v == first)
            && self.values.len() > 1
        {
            return None;
        }
        let mut seen: Vec<(usize, usize)> = Vec::new();
        for (c, v) in &self.values {
            if seen.contains(c) {
                return None;
            }
            let from = seen.len();
            seen.push(*c);
            let mut i = from;
            while i < seen.len() {
                let at = seen[i];
                i += 1;
                let mut add = |o: (usize, usize)| {
                    if !seen[from..].contains(&o) {
                        seen.push(o);
                    }
                };
                for e in &self.equal {
                    if e.contains(&at) {
                        e.iter().for_each(|o| add(*o));
                    }
                }
                let name = &self.tables[self.rels[at.0].1].columns[at.1].name;
                if self.using.contains(&name.as_str()) {
                    (0..self.rels.len()).for_each(|r| {
                        if let Some(k) = self.position(self.rels[r].1, name) {
                            add((r, k));
                        }
                    });
                }
            }
            if !seen[from..].iter().all(|(r, k)| value_free_column(self.cat, &self.tables[self.rels[*r].1], *k)) {
                return None;
            }
            out.push(*v);
        }
        Some(())
    }
}

/// A literal (its A_Const's location) or a parameter (its number) of a statement.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Slot {
    Const(i32),
    Param(i32),
}

fn slot(n: &NodeEnum) -> Option<Slot> {
    match n {
        NodeEnum::AConst(c) => Some(Slot::Const(c.location)),
        NodeEnum::ParamRef(p) => Some(Slot::Param(p.number)),
        _ => None,
    }
}

/// A value stored (a literal or a parameter), or combined with a column by `+`, `-` or `*`.
fn stored(n: &Node, out: &mut Vec<Slot>) {
    match n.node.as_ref() {
        Some(NodeEnum::AExpr(e)) if e.kind == pb::AExprKind::AexprOp as i32 && matches!(op_name(e), Some("+" | "-" | "*")) => {
            match (e.lexpr.as_deref().and_then(|x| x.node.as_ref()), e.rexpr.as_deref().and_then(|x| x.node.as_ref())) {
                (Some(NodeEnum::ColumnRef(_)), Some(v)) | (Some(v), Some(NodeEnum::ColumnRef(_))) => out.extend(slot(v)),
                _ => {}
            }
        }
        Some(v) => out.extend(slot(v)),
        None => {}
    }
}

fn op_name(e: &pb::AExpr) -> Option<&str> {
    let [n] = &e.name[..] else { return None };
    match &n.node {
        Some(NodeEnum::String(s)) => Some(&s.sval),
        _ => None,
    }
}

/// Whether what the planner estimates and chooses for `column = value` (column `col` of
/// `table`) can't depend on the value: a valid unique btree index on it alone (no predicate)
/// covers it (1 / rows), or it has no most-common-values list and no extended statistics
/// (var_eq_const's estimate is then the same for every value: the fraction not null over the
/// distinct values); and no partial index's predicate reads it, which some values would imply
/// (predicate_implied_by) and others not, except its being not null, which every value does.
/// (A trigram index's cost depends on the string in PostgreSQL, which has more trigrams the longer it is; the planner here doesn't
/// cost it so. If it ever does, a column with one isn't free of the value.)
fn value_free_column(cat: &Cat, table: &Table, col: usize) -> bool {
    let name = &table.columns[col].name;
    let implied = |ix: &Arc<crate::catalog::Index>| {
        ix.predicate.as_ref().is_some_and(|p| {
            let p = p.sql.trim_matches(['(', ')', ' ']);
            // (A name with a quote is written with two.)
            (p.contains(name.as_str()) || name.contains('"')) && p.strip_suffix(" IS NOT NULL") != Some(name)
        })
    };
    if table.indexes.iter().filter_map(|o| cat.indexes.get(o)).any(implied) {
        return false;
    }
    // (A virtual generated column is its expression, estimated from the columns that reads.)
    if table.columns[col].virtual_gen {
        return false;
    }
    // (Compared as another type the column is an expression, `(col)::numeric`, which an index
    // on that expression has statistics for.)
    let common = |ix: &Arc<crate::catalog::Index>| {
        ix.columns.iter().enumerate().any(|(i, c)| match &c.key {
            crate::catalog::IndexKey::Expr(e) => {
                (e.sql.contains(name.as_str()) || name.contains('"'))
                    && crate::sql::costs::col_stats(cat, ix.oid, i).is_some_and(|s| s.slots.iter().any(|sl| sl.kind == 1))
            }
            _ => false,
        })
    };
    if table.indexes.iter().filter_map(|o| cat.indexes.get(o)).any(common) {
        return false;
    }
    if unique_column(cat, table, col) {
        return true;
    }
    if cat.statistics.contains_key(&table.oid) {
        return false;
    }
    let stats = cat.colstats.get(&table.oid);
    let mcv = stats.is_some_and(|all| {
        all.iter()
            .filter(|s| s.attnum as usize == col + 1)
            .any(|s| s.slots.iter().any(|sl| sl.kind == 1))
    }) || crate::sql::costs::col_stats(cat, table.oid, col).is_some_and(|s| s.slots.iter().any(|sl| sl.kind == 1));
    !mcv
}

/// Whether a valid unique btree index on column `col` of `table` alone (no predicate)
/// covers it.
fn unique_column(cat: &Cat, table: &Table, col: usize) -> bool {
    table
        .indexes
        .iter()
        .chain(&table.pkey_index)
        .filter_map(|o| cat.indexes.get(o))
        .any(|ix| {
            ix.unique
                && ix.valid
                && ix.method == "btree"
                && ix.predicate.is_none()
                && ix.columns.len() == 1
                && matches!(ix.columns[0].key, crate::catalog::IndexKey::Column(c) if c == col)
        })
}

#[cfg(test)]
mod tests {
    use super::renumbered;

    /// Numbers of one binding and of another read alike; what they link must be the same.
    #[test]
    fn bindings_numbers_are_told_by_what_they_link() {
        let with = |a: u32, b: u32, x: u32, y: u32| {
            format!("With {{ ctes: [({a}, Scan {{ f: [(1, 2)] }}), ({b}, Values {{ v: Text(\"])}}(\\\"9\") }})], body: Join {{ l: CteScan {{ id: {x}, ncols: 1 }}, q: SUBQUERY#{y}, r: 7 }} }}")
        };
        assert_eq!(renumbered(&with(11, 12, 12, 40)), renumbered(&with(86, 90, 90, 95)));
        assert_ne!(renumbered(&with(11, 12, 12, 40)), renumbered(&with(86, 90, 86, 95)));
        assert_ne!(renumbered(&with(11, 12, 12, 40)), renumbered(&with(11, 12, 12, 12)));
        assert_ne!(renumbered(&with(11, 12, 12, 40)), renumbered(&with(11, 12, 12, 40).replace("r: 7", "r: 8")));
        assert_ne!(renumbered(&with(11, 12, 12, 40)), renumbered(&with(11, 12, 12, 40).replace("(1, 2)", "(3, 2)")));
        assert!(renumbered(&with(11, 12, 12, 40)).contains("(1, Values"));
    }
}
