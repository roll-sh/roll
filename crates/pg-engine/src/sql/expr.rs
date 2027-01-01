//! Bound expressions and their evaluation.

use super::func::{FnCtx, FuncDef, call2};
use super::plan::Plan;
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::types::array::ArrayValue;
use crate::types::cast::cast_value;
use crate::types::{DataType, Value};
use crate::{bail, err};
use std::fmt;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolTest {
    IsTrue,
    IsNotTrue,
    IsFalse,
    IsNotFalse,
    IsUnknown,
    IsNotUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubqueryKind {
    /// `(SELECT x)`: one row, one column (or NULL).
    Scalar,
    Exists,
    /// `x op ANY (SELECT …)`
    Any,
    /// `x op ALL (SELECT …)`
    All,
    /// `ARRAY(SELECT …)`. The input type distinguishes a NULL array from a NULL
    /// element even though the result type is the same.
    Array { nested: bool },
    /// `ROW(a, …) op (SELECT x, …)`, correlated: the subquery's one row (NULL without
    /// one) compared with `left` by `ops` (ROWCOMPARE_SUBLINK).
    RowCompare,
}

#[derive(Clone)]
pub struct Subquery {
    pub id: usize,
    pub kind: SubqueryKind,
    pub plan: Arc<Plan>,
    /// Values from the enclosing query (expressions in its scope) that the subquery reads as
    /// Outer(1, i). Empty = uncorrelated: run once per statement.
    pub params: Vec<Expr>,
    /// For ANY/ALL: the left operands and the comparison per column.
    pub left: Vec<Expr>,
    pub ops: Vec<Arc<FuncDef>>,
    pub ty: DataType,
    /// An inlined call of a user-defined function: its volatility.
    pub func: Option<char>,
    /// That call as EXPLAIN shows it (the planner inlines it or keeps the call).
    pub call: Option<Arc<FnShow>>,
    /// ANY / ALL over a user-defined operator's results (`x op c` computed in the
    /// subquery's last projection, tested against true): the subquery's own parameter
    /// count; EXPLAIN shows the comparison as Postgres's test expression,
    /// `x op (SubPlan n).col1`.
    pub test_op: Option<usize>,
    /// The sub-select's output column names (an IN / ANY sublink's; empty when not
    /// recorded): a subquery the semi join reads names them so.
    pub names: Arc<Vec<String>>,
    /// Bound in a WHERE or JOIN ... ON clause (the join tree's quals, which
    /// subquery_planner preprocesses in their order, the order they were bound in).
    pub qual: bool,
    /// Bound in the target list (the select list and what becomes resjunk entries of it:
    /// ORDER BY, DISTINCT ON, window clauses; an UPDATE's SET, RETURNING), which
    /// subquery_planner preprocesses before everything else of its level.
    pub tlist: bool,
    /// What PostgreSQL makes of an EXISTS or ANY, from the query as written (`Binder::joined`).
    pub joined: Joined,
    /// An EXISTS that stays a sub-plan and whose runs can be seen: PostgreSQL's other plan for it.
    pub hashed: Option<Arc<HashedExists>>,
}

/// convert_EXISTS_to_ANY's plan of a correlated EXISTS, `outer = ANY (inner values)`, run once and hashed. Its copies (a plan's
/// conditions, and what a recheck asks) share the choice between the two.
pub struct HashedExists {
    /// The ANY, its left sides over the EXISTS's parameters as a row.
    pub any: Subquery,
    /// The left sides over `Outer(1, _)`, as the EXISTS has them.
    pub outer: Vec<Expr>,
    /// It runs, not the EXISTS (fix_alternative_subplan). Decided once the query level that has the EXISTS is planned.
    pub chosen: Arc<std::sync::atomic::AtomicBool>,
}

impl HashedExists {
    pub fn runs(&self) -> bool {
        self.chosen.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// What pull_up_sublinks and pull_up_subqueries make of an EXISTS or ANY sub-select. Decided as it is bound, by where and how it is written: the
/// bound plan has conditions pushed below joins, constants folded and joins made that they never see. The pull-up here and the
/// recheck after a lock wait (`exec::epq`) both go by it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Joined {
    /// No join: a sub-plan, asked again for a new version of the row. One under OR, NOT (but NOT EXISTS), CASE, a function's argument .. , also when
    /// folding brings it to the top of the condition; an EXISTS whose FROM reads the row; and any that isn't a condition's.
    #[default]
    No,
    /// An EXISTS that has all else a join needs, but whose WHERE clause, as written, doesn't read the row, or calls something volatile: a sub-plan.
    Apart,
    /// Its tables and conditions are the statement's own.
    Merged,
    /// A subquery of the statement, which has a row of it alone (ROW_MARK_COPY): what is in it isn't asked again.
    Copy,
    /// A UNION ALL: its arms' tables are the statement's, without a mark: read again whole.
    Union,
}

/// A call of a user-defined function run as a subquery (`Subquery::func`), as the planner
/// leaves it: the call itself (its arguments are the subquery's first `nargs` params), or
/// (`inline`) its body put in place of it.
#[derive(Debug)]
pub struct FnShow {
    /// (A STRICT one's call is NULL where one of its arguments, each computed once, is: `ExecCtx::run_with_params`.)
    pub def: Arc<FuncDef>,
    pub nargs: usize,
    pub inline: bool,
    /// Its estimated execution cost, in cpu_operator_cost units (procost).
    pub cost: f64,
    /// A SQL function's statement as pg_stat_statements counts it each time the call runs:
    /// the body's text and its parameters by name (set only when the library is preloaded).
    pub pgss: Option<(Arc<str>, Vec<(String, i32)>)>,
    /// The call's value as the planner ran it for an estimate (`ExecCtx::estimate_call`),
    /// once for the planned statement.
    pub est: std::sync::OnceLock<Option<Value>>,
    /// The call is a user-defined operator's (its name as shown): EXPLAIN shows `(a op b)`,
    /// an OpExpr, where the function isn't inlined.
    pub oper: Option<&'static str>,
    /// It is in a condition no row of its query changes, tested once as a scan of it starts and not for each row
    /// (RestrictInfo.pseudoconstant, a Result's One-Time Filter).
    pub gates: std::sync::OnceLock<()>,
}

/// The constructs a user routine's `=` is called in, written out (it has no function for a
/// DistinctExpr or a NullIfExpr to call), and read back for display. `ln` / `rn`: whether each
/// side's value is NULL (`null_tested` reads the side back); `eq`: the operator's call.
impl Expr {
    /// `l IS [NOT] DISTINCT FROM r` (ExecEvalDistinct): both NULL: not distinct; one:
    /// distinct; else NOT the operator's result.
    pub fn routine_distinct(ln: Expr, rn: Expr, not: bool, eq: Expr) -> Expr {
        let b = |v: bool| Expr::Const(Value::Bool(v), DataType::Bool);
        Expr::Case {
            operand: None,
            whens: vec![(Expr::And(vec![ln.clone(), rn.clone()]), b(not)), (Expr::Or(vec![ln, rn]), b(!not))],
            else_: Some(Box::new(if not { eq } else { Expr::Not(Box::new(eq)) })),
            ty: DataType::Bool,
        }
    }

    /// `routine_distinct`'s sides and whether it is IS NOT DISTINCT FROM.
    pub fn as_routine_distinct(&self) -> Option<(&Expr, &Expr, bool)> {
        let Expr::Case { operand: None, whens, else_: Some(_), ty: DataType::Bool } = self else { return None };
        let [(Expr::And(both), Expr::Const(Value::Bool(n1), _)), (Expr::Or(either), Expr::Const(Value::Bool(n2), _))] = &whens[..] else {
            return None;
        };
        let ([ln, rn], [ln2, rn2]) = (&both[..], &either[..]) else { return None };
        if n1 == n2 || !ln.same_as(ln2) || !rn.same_as(rn2) {
            return None;
        }
        Some((null_tested(ln)?, null_tested(rn)?, *n1))
    }

    /// `NULLIF(l, r)` (ExecEvalNullIf): neither NULL and the operator true: NULL; else `l`.
    pub fn routine_nullif(l: Expr, ln: Expr, rn: Expr, eq: Expr) -> Expr {
        let ty = l.ty();
        Expr::Case {
            operand: None,
            whens: vec![(Expr::And(vec![Expr::Not(Box::new(Expr::Or(vec![ln, rn]))), eq]), Expr::Const(Value::Null, ty.clone()))],
            else_: Some(Box::new(l)),
            ty,
        }
    }

    /// `routine_nullif`'s sides.
    pub fn as_routine_nullif(&self) -> Option<(&Expr, &Expr)> {
        let Expr::Case { operand: None, whens, else_: Some(first), .. } = self else { return None };
        let [(Expr::And(parts), Expr::Const(Value::Null, _))] = &whens[..] else { return None };
        let [Expr::Not(nulls), _eq] = &parts[..] else { return None };
        let Expr::Or(tests) = &**nulls else { return None };
        let [ln, rn] = &tests[..] else { return None };
        let l = null_tested(ln)?;
        l.same_as(first).then_some((l, null_tested(rn)?))
    }
}

/// The value a NULL test of the value itself tests: `x IS NOT DISTINCT FROM NULL` (a
/// composite's) or `x IS NULL`.
fn null_tested(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::IsDistinct(x, n, true, _) if matches!(**n, Expr::Const(Value::Null, _)) => Some(x),
        Expr::IsNull(x, false) => Some(x),
        _ => None,
    }
}

/// A domain's NOT NULL and CHECK constraints (its ancestors' too), applied when a value is
/// cast to the domain or stored in a column of it.
#[derive(Debug)]
pub struct DomainCoerce {
    /// The type: the domain, or its array type.
    pub oid: u32,
    pub name: String,
    /// The name as messages show it (schema-qualified when not on the search path).
    pub shown: String,
    /// The domain's schema (the error's SCHEMA NAME).
    pub schema: String,
    /// The value is an array of the domain: each element is checked.
    pub array: bool,
    pub not_null: bool,
    /// (constraint name, check over Col(0) = the value).
    pub checks: Vec<(String, Expr)>,
    /// Only marks the type a value is declared as (for `pg_typeof`), which Postgres has no
    /// node for: nothing is checked, and deparsing shows just the value.
    pub tag: bool,
    /// A domain over an array of a domain: that array type's coercion, applied first.
    pub base: Option<Arc<DomainCoerce>>,
    /// Not a domain's coercion but a composite type's (`oid`; with `array`, its array
    /// type's): the fields that are of domains, by position, each checked with its own
    /// coercion (a nested composite's with one of this kind). PostgreSQL coerces each field
    /// to its type wherever a row becomes the composite; the value's type stays the
    /// composite, and deparsing shows just the value.
    pub fields: Vec<(usize, Arc<DomainCoerce>)>,
    /// The collation a domain was declared with, by name, which its values have (never "default": those have their operand's).
    pub coll: Option<String>,
}

impl DomainCoerce {
    /// Whether the value shows as itself where an expression is deparsed: a mark of its
    /// declared type (`tag`), or a composite's fields' checks (`fields`).
    pub fn transparent(&self) -> bool {
        self.tag || !self.fields.is_empty()
    }

    pub fn check(&self, v: &Value, ctx: &ExecCtx) -> Result<()> {
        self.refusal(v, ctx)?.map_or(Ok(()), Err)
    }

    /// Why `v` isn't a value of the domain; an error is one that a CHECK raised (18.6's soft and hard errors).
    pub fn refusal(&self, v: &Value, ctx: &ExecCtx) -> Result<Option<Error>> {
        // (A literal of a stored definition was checked when that was made.)
        if ctx.sess.nobodys() {
            return Ok(None);
        }
        self.refusal_even_nobodys(v, ctx)
    }

    /// `refusal`, though nothing of a role's may run (`SessionState::nobodys`): only where the CHECKs are known to be made of what the
    /// engine brings alone (`Binder::plain_domains`).
    pub fn refusal_even_nobodys(&self, v: &Value, ctx: &ExecCtx) -> Result<Option<Error>> {
        if self.tag {
            return Ok(None);
        }
        // The first of `items` that `f` refuses.
        fn first<'v>(items: impl IntoIterator<Item = &'v Value>, f: impl Fn(&Value) -> Result<Option<Error>>) -> Result<Option<Error>> {
            for x in items {
                if let Some(e) = f(x)? {
                    return Ok(Some(e));
                }
            }
            Ok(None)
        }
        let one = |v: &Value| self.refusal_of_one(v, ctx);
        match v {
            Value::Array(a) if self.array => first(&a.items, one),
            _ if self.array && self.fields.is_empty() => Ok(None),
            v => one(v),
        }
    }

    fn refusal_of_one(&self, v: &Value, ctx: &ExecCtx) -> Result<Option<Error>> {
        if !self.fields.is_empty() {
            if let Value::Record(r) = v {
                for (i, d) in &self.fields {
                    if let Some(x) = r.get(*i)
                        && let Some(e) = d.refusal_even_nobodys(x, ctx)?
                    {
                        return Ok(Some(e));
                    }
                }
            }
            return Ok(None);
        }
        if let Some(b) = &self.base
            && let Some(e) = b.refusal_even_nobodys(v, ctx)?
        {
            return Ok(Some(e));
        }
        if v.is_null() && self.not_null {
            let e = Error::new(code::NOT_NULL_VIOLATION, format!("domain {} does not allow null values", self.shown));
            return Ok(Some(e.datatype(&self.schema, &self.name)));
        }
        for (name, check) in &self.checks {
            if eval(check, std::slice::from_ref(v), ctx)? == Value::Bool(false) {
                let e = Error::new(code::CHECK_VIOLATION, format!("value for domain {} violates check constraint \"{name}\"", self.shown));
                return Ok(Some(e.datatype(&self.schema, &self.name).constraint(name)));
            }
        }
        Ok(None)
    }
}

pub enum Expr {
    Const(Value, DataType),
    /// Column of the current input row.
    Col(usize, DataType),
    /// Column of an enclosing query's row: (levels up, column).
    Outer(usize, usize, DataType),
    /// `$n` (0-based).
    Param(usize, DataType),
    Call(Arc<FuncDef>, Vec<Expr>, DataType),
    Cast(Box<Expr>, DataType, DataType, bool),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    IsNull(Box<Expr>, bool),
    BoolTest(Box<Expr>, BoolTest),
    /// IS [NOT] DISTINCT FROM, with the type's `=`.
    IsDistinct(Box<Expr>, Box<Expr>, bool, Arc<FuncDef>),
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        else_: Option<Box<Expr>>,
        ty: DataType,
    },
    /// The CASE operand inside WHEN comparisons.
    CaseTest(DataType),
    Coalesce(Vec<Expr>, DataType),
    MinMax(Vec<Expr>, bool, DataType, Arc<FuncDef>),
    NullIf(Box<Expr>, Box<Expr>, Arc<FuncDef>, DataType),
    /// `x [NOT] IN (a, b, …)` with the comparison per element.
    InList(Box<Expr>, Vec<(Expr, Arc<FuncDef>)>, bool),
    /// `x op ANY/ALL (array)`.
    ArrayOp {
        left: Box<Expr>,
        right: Box<Expr>,
        op: Arc<FuncDef>,
        all: bool,
    },
    Subquery(Box<Subquery>),
    Array(Vec<Expr>, DataType),
    /// ROW(...): the fields, and the row type (`Record`, or `Row` with field names).
    Row(Vec<Expr>, DataType),
    /// Array subscripts / slices: (lower, upper, is_slice) per dimension.
    Subscript(Box<Expr>, Vec<(Option<Expr>, Option<Expr>, bool)>, DataType),
    /// Field of a composite (`(rec).f`).
    Field(Box<Expr>, usize, DataType),
    /// `base` with an element or slice (`subs`) or a field replaced by `value`: the new value of
    /// a column in `UPDATE ... SET a[i] = v` / `SET c.f = v`.
    Assign {
        base: Box<Expr>,
        subs: Vec<(Option<Expr>, Option<Expr>, bool)>,
        field: Option<usize>,
        value: Box<Expr>,
        ty: DataType,
    },
    /// Placeholder for an aggregate during binding.
    Agg(usize, DataType),
    /// Placeholder for a window function during binding.
    Window(usize, DataType),
    /// Placeholder for a grouping-set key during binding / GROUPING().
    Grouping(Vec<usize>),
    /// A SET-returning function used in the select list (expanded by ProjectSet).
    Srf(usize, DataType),
    /// DEFAULT in INSERT/UPDATE.
    Default(DataType),
    /// A cast to a domain: the base-type value, checked against the domain's constraints.
    CoerceToDomain(Box<Expr>, Arc<DomainCoerce>),
    /// A domain-typed value used as its base type: Postgres's implicit RelabelType, which
    /// deparsing shows (`(col)::integer`). Only built when deparsing.
    Relabel(Box<Expr>, DataType),
    /// A function call written in SQL-standard syntax (`POSITION(a IN b)`, `TRIM(…)`,
    /// `x AT TIME ZONE z`, …), which deparsing shows the same way. Only built when deparsing.
    SqlSyntax(Box<Expr>),
    /// `expr COLLATE name`: the collation's name, and where the clause is (-1: none).
    Collate(Box<Expr>, String, i32),
    /// XMLELEMENT, XMLFOREST, XMLPARSE, … and `IS DOCUMENT` (`XmlExpr`).
    Xml(Box<XmlExpr>),
    /// `ROW(a, b, …) op ROW(x, y, …)` for an ordering operator (RowCompareExpr).
    RowCompare(Box<RowCompare>),
}

// Expressions nest as deep as the statement does (thousands of levels), so a copy grows the
// stack as it descends (a derived `Clone` would recurse unguarded).
impl Clone for Expr {
    fn clone(&self) -> Self {
        use Expr as E;
        crate::stack::grow(|| match self {
            E::Const(v, t) => E::Const(v.clone(), t.clone()),
            E::Col(i, t) => E::Col(*i, t.clone()),
            E::Outer(l, i, t) => E::Outer(*l, *i, t.clone()),
            E::Param(i, t) => E::Param(*i, t.clone()),
            E::Call(f, a, t) => E::Call(f.clone(), a.clone(), t.clone()),
            E::Cast(e, a, b, x) => E::Cast(e.clone(), a.clone(), b.clone(), *x),
            E::And(a) => E::And(a.clone()),
            E::Or(a) => E::Or(a.clone()),
            E::Not(e) => E::Not(e.clone()),
            E::IsNull(e, n) => E::IsNull(e.clone(), *n),
            E::BoolTest(e, t) => E::BoolTest(e.clone(), *t),
            E::IsDistinct(a, b, n, f) => E::IsDistinct(a.clone(), b.clone(), *n, f.clone()),
            E::Case { operand, whens, else_, ty } => E::Case {
                operand: operand.clone(),
                whens: whens.clone(),
                else_: else_.clone(),
                ty: ty.clone(),
            },
            E::CaseTest(t) => E::CaseTest(t.clone()),
            E::Coalesce(a, t) => E::Coalesce(a.clone(), t.clone()),
            E::MinMax(a, g, t, f) => E::MinMax(a.clone(), *g, t.clone(), f.clone()),
            E::NullIf(a, b, f, t) => E::NullIf(a.clone(), b.clone(), f.clone(), t.clone()),
            E::InList(e, l, n) => E::InList(e.clone(), l.clone(), *n),
            E::ArrayOp { left, right, op, all } => E::ArrayOp {
                left: left.clone(),
                right: right.clone(),
                op: op.clone(),
                all: *all,
            },
            E::Subquery(s) => E::Subquery(s.clone()),
            E::Array(a, t) => E::Array(a.clone(), t.clone()),
            E::Row(a, t) => E::Row(a.clone(), t.clone()),
            E::Subscript(e, s, t) => E::Subscript(e.clone(), s.clone(), t.clone()),
            E::Field(e, i, t) => E::Field(e.clone(), *i, t.clone()),
            E::Assign { base, subs, field, value, ty } => E::Assign {
                base: base.clone(),
                subs: subs.clone(),
                field: *field,
                value: value.clone(),
                ty: ty.clone(),
            },
            E::Agg(i, t) => E::Agg(*i, t.clone()),
            E::Window(i, t) => E::Window(*i, t.clone()),
            E::Grouping(g) => E::Grouping(g.clone()),
            E::Srf(i, t) => E::Srf(*i, t.clone()),
            E::Default(t) => E::Default(t.clone()),
            E::CoerceToDomain(e, d) => E::CoerceToDomain(e.clone(), d.clone()),
            E::Relabel(e, t) => E::Relabel(e.clone(), t.clone()),
            E::SqlSyntax(e) => E::SqlSyntax(e.clone()),
            E::Collate(e, c, l) => E::Collate(e.clone(), c.clone(), *l),
            E::Xml(x) => E::Xml(x.clone()),
            E::RowCompare(r) => E::RowCompare(r.clone()),
        })
    }
}

/// A row comparison, column by column: the first pair that isn't equal decides it (NULL
/// when a pair has a NULL), `op` on the last pair when all before it are equal.
#[derive(Clone, Debug)]
pub struct RowCompare {
    /// `<`, `<=`, `>` or `>=` (or the pattern family's `~<~` …).
    pub op: &'static str,
    /// Per column: `l op r` (the operands as the comparison coerced them).
    pub cmps: Vec<Expr>,
    /// Per column: `l = r`.
    pub eqs: Vec<Expr>,
}

impl RowCompare {
    /// The left / right operands of each pair.
    pub fn sides(&self) -> (Vec<&Expr>, Vec<&Expr>) {
        let side = |k: usize| {
            self.cmps
                .iter()
                .map(|c| match c {
                    Expr::Call(_, a, _) if a.len() == 2 => &a[k],
                    c => c,
                })
                .collect()
        };
        (side(0), side(1))
    }
}

/// `XmlExprOp`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum XmlOp {
    Concat,
    Element,
    Forest,
    Parse,
    Pi,
    Root,
    Serialize,
    IsDocument,
}

/// `XmlExpr`: `name` and `arg_names` are already mapped to XML names.
#[derive(Clone, Debug)]
pub struct XmlExpr {
    pub op: XmlOp,
    pub name: Option<String>,
    pub named_args: Vec<Expr>,
    pub arg_names: Vec<String>,
    pub args: Vec<Expr>,
    /// DOCUMENT (rather than CONTENT), for XMLPARSE and XMLSERIALIZE.
    pub document: bool,
    pub indent: bool,
    /// XMLSERIALIZE's target type, only for deparsing.
    pub target: DataType,
}

/// Whether nothing in the body of an SQL function, one simple SELECT, gives a value for a NULL (contain_nonstrict_functions), once its own
/// calls are merged.
pub fn body_strict(p: &crate::sql::plan::Plan) -> bool {
    use crate::sql::plan::Plan;
    match p {
        Plan::Project { input, exprs } => body_strict(input) && !exprs.iter().any(Expr::answers_null),
        Plan::Limit { input, .. } | Plan::Context { input, .. } => body_strict(input),
        _ => true,
    }
}

/// Whether each value the body of an SQL function gives, one simple SELECT, is computed from all `n` parameters but those `known` (what
/// the planner has computed of it already may have been from them), or is NULL whatever they are.
pub fn body_reads(p: &crate::sql::plan::Plan, n: usize, known: &dyn Fn(usize) -> bool) -> bool {
    use crate::sql::plan::Plan;
    match p {
        Plan::Project { input, exprs } if matches!(**input, Plan::One) => exprs.iter().all(|e| {
            let mut read = vec![false; n];
            e.walk(&mut |x| {
                if let Expr::Outer(1, i, _) = x
                    && let Some(r) = read.get_mut(*i)
                {
                    *r = true;
                }
            });
            e.only_null() || read.iter().enumerate().all(|(i, r)| *r || known(i))
        }),
        Plan::Project { input, .. } | Plan::Limit { input, .. } | Plan::Context { input, .. } => body_reads(input, n, known),
        _ => true,
    }
}

/// Whether the body of an SQL function that is one simple SELECT is immutable once its own calls are inlined (None:
/// another body).
pub fn body_immutable(p: &crate::sql::plan::Plan) -> Option<bool> {
    use crate::sql::plan::Plan;
    match p {
        Plan::One => Some(true),
        Plan::Project { input, exprs } => Some(body_immutable(input)? && exprs.iter().all(Expr::is_immutable_after_planning)),
        Plan::Limit { input, .. } | Plan::Context { input, .. } => body_immutable(input),
        _ => None,
    }
}

impl Expr {
    /// The expression a value of the row outside stands for: `Outer(1, k)` of type `ty` under a
    /// join (or in a sub-select) that passes `params`. (Of another type in a checked build, it is
    /// a clause's that was moved a level in and reads another relation's column:
    /// `exec::widths::passed_as_named` checks the plans.)
    #[track_caller]
    pub fn passed(params: &[Expr], k: usize, ty: &DataType) -> Option<Expr> {
        let p = params.get(k)?;
        debug_assert!(Expr::stands_for(p, ty), "value {k} ({ty:?}) of the row outside is {p:?} of {params:?}");
        Some(p.clone())
    }

    /// Whether `p`, passed in, may be a value named as of type `ty` (columns of a semi join's
    /// pulled-up side are of no type).
    pub(crate) fn stands_for(p: &Expr, ty: &DataType) -> bool {
        matches!((&p.ty(), ty), (DataType::Unknown, _) | (_, DataType::Unknown)) || p.ty().same_base(ty)
    }

    pub fn ty(&self) -> DataType {
        match self {
            Expr::Const(_, t)
            | Expr::Col(_, t)
            | Expr::Outer(_, _, t)
            | Expr::Param(_, t)
            | Expr::Call(_, _, t) => t.clone(),
            Expr::Cast(_, _, to, _) => to.clone(),
            Expr::And(_)
            | Expr::Or(_)
            | Expr::Not(_)
            | Expr::IsNull(..)
            | Expr::BoolTest(..)
            | Expr::IsDistinct(..) => DataType::Bool,
            Expr::InList(..) | Expr::ArrayOp { .. } => DataType::Bool,
            Expr::Case { ty, .. }
            | Expr::CaseTest(ty)
            | Expr::Coalesce(_, ty)
            | Expr::MinMax(_, _, ty, _)
            | Expr::NullIf(_, _, _, ty) => ty.clone(),
            Expr::Subquery(s) => s.ty.clone(),
            Expr::Array(_, t) => t.clone(),
            Expr::Row(_, t) => t.clone(),
            Expr::Subscript(_, _, t)
            | Expr::Field(_, _, t)
            | Expr::Agg(_, t)
            | Expr::Window(_, t)
            | Expr::Srf(_, t) => t.clone(),
            Expr::Assign { ty, .. } => ty.clone(),
            Expr::RowCompare(_) => DataType::Bool,
            Expr::Grouping(_) => DataType::Int4,
            Expr::Default(t) => t.clone(),
            Expr::CoerceToDomain(e, _) => e.ty(),
            Expr::Relabel(_, t) => t.clone(),
            Expr::SqlSyntax(e) | Expr::Collate(e, ..) => e.ty(),
            Expr::Xml(x) => match x.op {
                XmlOp::Serialize => DataType::Text,
                XmlOp::IsDocument => DataType::Bool,
                _ => DataType::Xml,
            },
        }
    }

    /// Whether this is of type bpchar (`ty`'s, without making the type): its values compare
    /// without their trailing spaces (bpcharcmp), not by their bytes.
    pub fn is_bpchar(&self) -> bool {
        match self {
            Expr::Const(_, t)
            | Expr::Col(_, t)
            | Expr::Outer(_, _, t)
            | Expr::Param(_, t)
            | Expr::Call(_, _, t)
            | Expr::Cast(_, _, t, _)
            | Expr::Case { ty: t, .. }
            | Expr::CaseTest(t)
            | Expr::Coalesce(_, t)
            | Expr::MinMax(_, _, t, _)
            | Expr::NullIf(_, _, _, t)
            | Expr::Subscript(_, _, t)
            | Expr::Field(_, _, t)
            | Expr::Agg(_, t)
            | Expr::Window(_, t)
            | Expr::Srf(_, t)
            | Expr::Assign { ty: t, .. }
            | Expr::Default(t)
            | Expr::Relabel(_, t) => matches!(t, DataType::Bpchar(_)),
            Expr::Subquery(s) => matches!(s.ty, DataType::Bpchar(_)),
            Expr::CoerceToDomain(e, _) | Expr::SqlSyntax(e) | Expr::Collate(e, ..) => e.is_bpchar(),
            _ => false,
        }
    }

    pub fn null(ty: DataType) -> Expr {
        Expr::Const(Value::Null, ty)
    }

    pub fn bool(b: bool) -> Expr {
        Expr::Const(Value::Bool(b), DataType::Bool)
    }

    pub fn is_const(&self) -> bool {
        matches!(self, Expr::Const(..))
    }

    /// The named composite type this is a `ROW(...)` of, when it is one (a RowExpr of
    /// that type in Postgres).
    pub fn named_row(&self) -> Option<&crate::types::RowType> {
        match self {
            Expr::Row(_, DataType::Row(r)) if r.oid != 0 => Some(r),
            Expr::Cast(inner, _, DataType::Row(r), _)
                if r.oid != 0 && matches!(**inner, Expr::Row(..)) =>
            {
                Some(r)
            }
            _ => None,
        }
    }

    /// Visit every sub-expression (not descending into subquery plans).
    pub fn walk<'e>(&'e self, f: &mut dyn FnMut(&'e Expr)) {
        crate::stack::grow(|| self.walk_here(f))
    }

    fn walk_here<'e>(&'e self, f: &mut dyn FnMut(&'e Expr)) {
        f(self);
        match self {
            Expr::Call(_, args, _)
            | Expr::And(args)
            | Expr::Or(args)
            | Expr::Coalesce(args, _)
            | Expr::Array(args, _)
            | Expr::Row(args, _) => {
                for a in args {
                    a.walk(f);
                }
            }
            Expr::MinMax(args, ..) => {
                for a in args {
                    a.walk(f);
                }
            }
            Expr::Cast(e, ..)
            | Expr::Not(e)
            | Expr::IsNull(e, _)
            | Expr::BoolTest(e, _)
            | Expr::Field(e, _, _)
            | Expr::CoerceToDomain(e, _)
            | Expr::Relabel(e, _)
            | Expr::SqlSyntax(e)
            | Expr::Collate(e, ..) => e.walk(f),
            Expr::IsDistinct(a, b, ..) | Expr::NullIf(a, b, ..) => {
                a.walk(f);
                b.walk(f);
            }
            Expr::Case {
                operand,
                whens,
                else_,
                ..
            } => {
                if let Some(o) = operand {
                    o.walk(f);
                }
                for (w, t) in whens {
                    w.walk(f);
                    t.walk(f);
                }
                if let Some(e) = else_ {
                    e.walk(f);
                }
            }
            Expr::InList(e, list, _) => {
                e.walk(f);
                for (x, _) in list {
                    x.walk(f);
                }
            }
            Expr::ArrayOp { left, right, .. } => {
                left.walk(f);
                right.walk(f);
            }
            Expr::Subquery(s) => {
                for l in s.left.iter().chain(&s.params) {
                    l.walk(f);
                }
            }
            Expr::Assign {
                base, subs, value, ..
            } => {
                base.walk(f);
                value.walk(f);
                for (a, b, _) in subs {
                    if let Some(a) = a {
                        a.walk(f);
                    }
                    if let Some(b) = b {
                        b.walk(f);
                    }
                }
            }
            Expr::Subscript(e, idx, _) => {
                e.walk(f);
                for (a, b, _) in idx {
                    if let Some(a) = a {
                        a.walk(f);
                    }
                    if let Some(b) = b {
                        b.walk(f);
                    }
                }
            }
            Expr::Xml(x) => {
                for a in x.named_args.iter().chain(&x.args) {
                    a.walk(f);
                }
            }
            Expr::RowCompare(rc) => {
                for a in rc.cmps.iter().chain(&rc.eqs) {
                    a.walk(f);
                }
            }
            _ => {}
        }
    }

    /// The direct children `walk` visits (not into subquery plans), in its order.
    pub fn children(&self) -> Vec<&Expr> {
        let mut out: Vec<&Expr> = Vec::new();
        match self {
            Expr::Call(_, args, _)
            | Expr::And(args)
            | Expr::Or(args)
            | Expr::Coalesce(args, _)
            | Expr::Array(args, _)
            | Expr::Row(args, _)
            | Expr::MinMax(args, ..) => out.extend(args),
            Expr::Cast(e, ..)
            | Expr::Not(e)
            | Expr::IsNull(e, _)
            | Expr::BoolTest(e, _)
            | Expr::Field(e, _, _)
            | Expr::CoerceToDomain(e, _)
            | Expr::Relabel(e, _)
            | Expr::SqlSyntax(e)
            | Expr::Collate(e, ..) => out.push(e),
            Expr::IsDistinct(a, b, ..) | Expr::NullIf(a, b, ..) => out.extend([&**a, &**b]),
            Expr::Case { operand, whens, else_, .. } => {
                out.extend(operand.as_deref());
                for (w, t) in whens {
                    out.extend([w, t]);
                }
                out.extend(else_.as_deref());
            }
            Expr::InList(e, list, _) => {
                out.push(e);
                out.extend(list.iter().map(|(x, _)| x));
            }
            Expr::ArrayOp { left, right, .. } => out.extend([&**left, &**right]),
            Expr::Subquery(s) => out.extend(s.left.iter().chain(&s.params)),
            Expr::Assign { base, subs, value, .. } => {
                out.extend([&**base, &**value]);
                for (a, b, _) in subs {
                    out.extend(a.iter().chain(b.iter()));
                }
            }
            Expr::Subscript(e, idx, _) => {
                out.push(e);
                for (a, b, _) in idx {
                    out.extend(a.iter().chain(b.iter()));
                }
            }
            Expr::Xml(x) => out.extend(x.named_args.iter().chain(&x.args)),
            Expr::RowCompare(rc) => out.extend(rc.cmps.iter().chain(&rc.eqs)),
            _ => {}
        }
        out
    }

    /// Apply `f` to each direct child (not descending further, not into subquery plans).
    pub fn map_children(self, f: &mut dyn FnMut(Expr) -> Result<Expr>) -> Result<Expr> {
        Ok(match self {
            Expr::Call(d, args, t) => {
                Expr::Call(d, args.into_iter().map(&mut *f).collect::<Result<_>>()?, t)
            }
            Expr::And(args) => Expr::And(args.into_iter().map(&mut *f).collect::<Result<_>>()?),
            Expr::Or(args) => Expr::Or(args.into_iter().map(&mut *f).collect::<Result<_>>()?),
            Expr::Coalesce(args, t) => {
                Expr::Coalesce(args.into_iter().map(&mut *f).collect::<Result<_>>()?, t)
            }
            Expr::Array(args, t) => {
                Expr::Array(args.into_iter().map(&mut *f).collect::<Result<_>>()?, t)
            }
            Expr::Row(args, t) => {
                Expr::Row(args.into_iter().map(&mut *f).collect::<Result<_>>()?, t)
            }
            Expr::MinMax(args, g, t, op) => Expr::MinMax(
                args.into_iter().map(&mut *f).collect::<Result<_>>()?,
                g,
                t,
                op,
            ),
            Expr::Cast(e, a, b, x) => Expr::Cast(Box::new(f(*e)?), a, b, x),
            Expr::Not(e) => Expr::Not(Box::new(f(*e)?)),
            Expr::CoerceToDomain(e, d) => Expr::CoerceToDomain(Box::new(f(*e)?), d),
            Expr::Relabel(e, t) => Expr::Relabel(Box::new(f(*e)?), t),
            Expr::SqlSyntax(e) => Expr::SqlSyntax(Box::new(f(*e)?)),
            Expr::Collate(e, c, l) => Expr::Collate(Box::new(f(*e)?), c, l),
            Expr::Xml(mut x) => {
                x.named_args = std::mem::take(&mut x.named_args)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                x.args = std::mem::take(&mut x.args)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                Expr::Xml(x)
            }
            Expr::RowCompare(mut rc) => {
                rc.cmps = std::mem::take(&mut rc.cmps)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                rc.eqs = std::mem::take(&mut rc.eqs)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                Expr::RowCompare(rc)
            }
            Expr::IsNull(e, n) => Expr::IsNull(Box::new(f(*e)?), n),
            Expr::BoolTest(e, k) => Expr::BoolTest(Box::new(f(*e)?), k),
            Expr::Field(e, i, t) => Expr::Field(Box::new(f(*e)?), i, t),
            Expr::IsDistinct(a, b, n, op) => {
                Expr::IsDistinct(Box::new(f(*a)?), Box::new(f(*b)?), n, op)
            }
            Expr::NullIf(a, b, op, t) => Expr::NullIf(Box::new(f(*a)?), Box::new(f(*b)?), op, t),
            Expr::Case {
                operand,
                whens,
                else_,
                ty,
            } => Expr::Case {
                operand: match operand {
                    Some(o) => Some(Box::new(f(*o)?)),
                    None => None,
                },
                whens: whens
                    .into_iter()
                    .map(|(w, t)| Ok((f(w)?, f(t)?)))
                    .collect::<Result<_>>()?,
                else_: match else_ {
                    Some(e) => Some(Box::new(f(*e)?)),
                    None => None,
                },
                ty,
            },
            Expr::InList(e, list, n) => Expr::InList(
                Box::new(f(*e)?),
                list.into_iter()
                    .map(|(x, op)| Ok((f(x)?, op)))
                    .collect::<Result<_>>()?,
                n,
            ),
            Expr::ArrayOp {
                left,
                right,
                op,
                all,
            } => Expr::ArrayOp {
                left: Box::new(f(*left)?),
                right: Box::new(f(*right)?),
                op,
                all,
            },
            Expr::Subquery(mut s) => {
                s.left = std::mem::take(&mut s.left)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                s.params = std::mem::take(&mut s.params)
                    .into_iter()
                    .map(&mut *f)
                    .collect::<Result<_>>()?;
                Expr::Subquery(s)
            }
            Expr::Assign {
                base,
                subs,
                field,
                value,
                ty,
            } => {
                let mut opt =
                    |e: Option<Expr>| -> Result<Option<Expr>> { e.map(&mut *f).transpose() };
                let subs = subs
                    .into_iter()
                    .map(|(a, b, s)| Ok((opt(a)?, opt(b)?, s)))
                    .collect::<Result<_>>()?;
                Expr::Assign {
                    base: Box::new(f(*base)?),
                    subs,
                    field,
                    value: Box::new(f(*value)?),
                    ty,
                }
            }
            Expr::Subscript(e, idx, t) => Expr::Subscript(
                Box::new(f(*e)?),
                idx.into_iter()
                    .map(|(a, b, s)| {
                        Ok((
                            match a {
                                Some(a) => Some(f(a)?),
                                None => None,
                            },
                            match b {
                                Some(b) => Some(f(b)?),
                                None => None,
                            },
                            s,
                        ))
                    })
                    .collect::<Result<_>>()?,
                t,
            ),
            e => e,
        })
    }

    /// `transform` for a rewrite that can't fail (a substitution over an expression made
    /// already): the stack grows for it, as for copies and drops, instead of meeting the
    /// depth limit (whose error a caller with nowhere to return it would turn into a panic).
    pub fn rewrite(self, f: &mut dyn FnMut(Expr) -> Expr) -> Expr {
        let e = crate::stack::grow(|| self.map_children(&mut |c| Ok(c.rewrite(f))));
        f(e.expect("an infallible rewrite"))
    }

    /// Rewrite bottom-up.
    pub fn transform(self, f: &mut dyn FnMut(Expr) -> Result<Expr>) -> Result<Expr> {
        let e = crate::stack::guard(|| self.map_children(&mut |c| c.transform(f)))?;
        f(e)
    }

    /// A sort or grouping key's expression as it was written: below the relabellings and the
    /// collations the binder put around it to compare by (a COLLATE of the query's stays: it
    /// makes another expression).
    pub fn uncollated(&self) -> &Expr {
        let mut e = self;
        while let Expr::Collate(x, _, ..=-1) | Expr::Relabel(x, _) = e {
            e = x;
        }
        e
    }

    /// A key with a sub-select in it made the one of `seen` that is the same query, or it is
    /// added there: the parser reads both as one column (findTargetlistEntrySQL99).
    pub fn one_of(&mut self, seen: &mut Vec<Expr>) {
        let mut e = self;
        while let Expr::Collate(x, _, ..=-1) | Expr::Relabel(x, _) = e {
            e = x;
        }
        if e.has_query() {
            match seen.iter().find(|s| s.same_query_as(e)) {
                Some(s) => *e = s.clone(),
                None => seen.push(e.clone()),
            }
        }
    }

    /// What there is to compute of a key: what a COLLATE of the query's is over.
    pub fn unwritten(&self) -> &Expr {
        match self {
            Expr::Collate(x, ..) => x,
            e => e,
        }
    }

    /// The expression with every part equal to one of `made` read as the column that holds
    /// it, `made[i]` (its `unwritten`) at `at + i` (set_upper_references, over a target list
    /// with more than columns).
    pub fn read_as(self, made: &[Expr], at: usize) -> Expr {
        fn go(e: Expr, made: &[Expr], at: usize) -> Expr {
            if let Some(i) = made.iter().position(|m| m.same_as(&e)) {
                let col = Expr::Col(at + i, e.ty());
                return match e {
                    Expr::Collate(_, c, l) => Expr::Collate(Box::new(col), c, l),
                    _ => col,
                };
            }
            crate::stack::grow(|| e.map_children(&mut |c| Ok(go(c, made, at)))).expect("nothing here fails")
        }
        go(self, made, at)
    }

    /// Columns of the current row this expression reads.
    pub fn columns(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.walk(&mut |e| {
            if let Expr::Col(i, _) = e {
                out.push(*i);
            }
        });
        out
    }

    pub fn has_outer_refs(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| {
            if let Expr::Outer(..) = e {
                found = true
            }
        });
        found
    }

    pub fn is_volatile(&self) -> bool {
        let mut v = false;
        self.walk(&mut |e| match e {
            Expr::Call(d, ..) if d.volatility == 'v' => v = true,
            // A function call (run as its body): its declared volatility.
            Expr::Subquery(s) if matches!(s.func, Some('i' | 's')) => {}
            Expr::Subquery(_) => v = true,
            _ => {}
        });
        v
    }

    /// Whether the value depends only on the inputs (index expressions, generated columns).
    pub fn is_immutable(&self) -> bool {
        let mut ok = true;
        self.walk(&mut |e| match e {
            // JSON_EXISTS / JSON_VALUE / JSON_QUERY: as their path (contain_mutable_functions).
            Expr::Call(d, args, _) if crate::sql::func::sqljson::is_query_func(d) => {
                if crate::sql::func::sqljson::path_mutable(args) {
                    ok = false
                }
            }
            Expr::Call(d, ..) if d.volatility != 'i' => ok = false,
            Expr::Subquery(s) if s.func != Some('i') => ok = false,
            Expr::Cast(_, from, to, _) if !cast_immutable(from, to) => ok = false,
            _ => {}
        });
        ok
    }

    /// Whether a constant in it is converted by a setting (`('2024-01-06'::date)::text`): builds before took that for immutable.
    pub fn converts_by_a_setting(&self) -> bool {
        let mut any = false;
        self.walk(&mut |e| any |= matches!(e, Expr::Cast(x, from, to, _) if x.is_const() && !cast_immutable(from, to)));
        any
    }

    /// contain_mutable_functions_after_planning: as `is_immutable`, but a SQL function call
    /// the planner inlines counts as its body, not its declared volatility.
    pub fn is_immutable_after_planning(&self) -> bool {
        let mut ok = true;
        self.walk(&mut |e| match e {
            // (Its arguments are walked as the subquery's params.)
            Expr::Subquery(s)
                if s.func.is_some() && s.call.as_ref().is_some_and(|c| c.inline) =>
            {
                ok &= body_immutable(&s.plan).unwrap_or(s.func == Some('i'));
            }
            e => ok &= e.is_immutable_self(),
        });
        ok
    }

    /// Whether something in it may give a value for a NULL (contain_nonstrict_functions), of an expression as it is planned.
    fn answers_null(&self) -> bool {
        match self {
            Expr::Call(d, ..) if !d.strict => true,
            Expr::Subquery(s) if s.call.as_ref().is_some_and(|c| !c.def.strict) => true,
            Expr::ArrayOp { op, .. } if !op.strict => true,
            Expr::And(_)
            | Expr::Or(_)
            | Expr::IsNull(..)
            | Expr::BoolTest(..)
            | Expr::IsDistinct(..)
            | Expr::Case { .. }
            | Expr::Coalesce(..)
            | Expr::MinMax(..)
            | Expr::NullIf(..)
            | Expr::Array(..)
            | Expr::Row(..)
            | Expr::RowCompare(_)
            | Expr::Xml(_) => true,
            e => e.children().into_iter().any(Expr::answers_null),
        }
    }

    /// Whether it is a constant NULL, under casts and a domain maybe, which give NULL for it too or raise.
    fn only_null(&self) -> bool {
        match self {
            Expr::Const(v, _) => v.is_null(),
            Expr::Cast(x, ..) | Expr::Relabel(x, _) | Expr::Collate(x, ..) | Expr::CoerceToDomain(x, _) => x.only_null(),
            _ => false,
        }
    }

    /// contain_nonstrict_functions finds none: of an expression as it was written (`Binder::deparse`), whose calls are calls.
    pub fn calls_only_strict(&self) -> bool {
        let mut ok = true;
        self.walk(&mut |e| {
            ok &= match e {
                Expr::Call(d, ..) => d.strict,
                Expr::ArrayOp { op, .. } => op.strict,
                Expr::Const(..)
                | Expr::Col(..)
                | Expr::Outer(..)
                | Expr::Param(..)
                | Expr::Cast(..)
                | Expr::Not(_)
                | Expr::Subscript(..)
                | Expr::Field(..)
                | Expr::CoerceToDomain(..)
                | Expr::Relabel(..)
                | Expr::SqlSyntax(_)
                | Expr::Collate(..) => true,
                _ => false,
            }
        });
        ok
    }

    /// `is_immutable` for this node alone.
    fn is_immutable_self(&self) -> bool {
        match self {
            Expr::Call(d, args, _) if crate::sql::func::sqljson::is_query_func(d) => {
                !crate::sql::func::sqljson::path_mutable(args)
            }
            Expr::Call(d, ..) => d.volatility == 'i',
            Expr::Subquery(s) => s.func == Some('i'),
            Expr::Cast(_, from, to, _) => cast_immutable(from, to),
            _ => true,
        }
    }

    /// Whether the two are one expression, as PostgreSQL's equal() has it: of the same shape,
    /// and naming the same functions, operators, types and collations by what they are (their
    /// oids), not by how they print. (`impl Debug` writes the same identity out, for the keys
    /// made of it: the two are held together here.)
    pub fn same_as(&self, other: &Expr) -> bool {
        let same = crate::stack::grow(|| same(self, other));
        debug_assert_eq!(same, self.same_text(other), "same({self:?}, {other:?})");
        same
    }

    fn same_text(&self, other: &Expr) -> bool {
        // (Once it differs it stays so, should a Debug impl write on past an error.)
        struct Rest<'a>(Option<&'a str>);
        impl std::fmt::Write for Rest<'_> {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                self.0 = self.0.and_then(|r| r.strip_prefix(s));
                self.0.map(|_| ()).ok_or(std::fmt::Error)
            }
        }
        let a = format!("{self:?}");
        let mut rest = Rest(Some(&a));
        std::fmt::Write::write_fmt(&mut rest, format_args!("{other:?}")).is_ok() && rest.0 == Some("")
    }

    /// `same_as`, where two sublinks are equal when their queries are (Postgres's equal()
    /// of SubLinks: a GROUP BY key written twice).
    pub fn same_query_as(&self, other: &Expr) -> bool {
        if self.same_as(other) {
            return true;
        }
        match (self, other) {
            (Expr::Subquery(a), Expr::Subquery(b)) => {
                a.kind == b.kind
                    && a.ty == b.ty
                    && a.params.len() == b.params.len()
                    && a.params.iter().zip(&b.params).all(|(x, y)| x.same_query_as(y))
                    && a.left.len() == b.left.len()
                    && a.left.iter().zip(&b.left).all(|(x, y)| x.same_query_as(y))
                    && a.ops.len() == b.ops.len()
                    && a.ops.iter().zip(&b.ops).all(|(f, g)| same_fn(f, g))
                    // (A function's call: of that function, whatever its body is.)
                    && match (&a.call, &b.call) {
                        (Some(f), Some(g)) => same_fn(&f.def, &g.def) && f.oper == g.oper,
                        (f, g) => f.is_none() && g.is_none(),
                    }
                    && as_written(&a.plan) == as_written(&b.plan)
            }
            // (Sublinks below a call or a cast: `abs((SELECT 1))`.)
            (Expr::Call(d, a, t), Expr::Call(e, b, u)) => {
                same_call(d, t, e, u)
                    && a.len() == b.len()
                    && a.iter().zip(b).all(|(x, y)| x.same_query_as(y))
            }
            (Expr::Cast(x, f, t, k), Expr::Cast(y, g, u, l)) => f == g && t == u && k == l && x.same_query_as(y),
            // (Anywhere in another one: `CASE WHEN a < (SELECT 5) THEN 1 END`.)
            _ if std::mem::discriminant(self) != std::mem::discriminant(other) || !self.has_query() => false,
            _ => {
                let (a, xs) = self.without_queries();
                let (b, ys) = other.without_queries();
                !xs.is_empty() && xs.len() == ys.len() && a.same_as(&b) && xs.iter().zip(&ys).all(|(x, y)| x.same_query_as(y))
            }
        }
    }

    pub fn has_query(&self) -> bool {
        let mut any = false;
        self.walk(&mut |x| any |= matches!(x, Expr::Subquery(_)));
        any
    }

    /// The expression with a NULL in each sublink's place, and the sublinks.
    fn without_queries(&self) -> (Expr, Vec<Expr>) {
        let mut out = Vec::new();
        let e = self.clone().rewrite(&mut |x| match x {
            x @ Expr::Subquery(_) => {
                let t = x.ty();
                out.push(x);
                Expr::Const(Value::Null, t)
            }
            x => x,
        });
        (e, out)
    }

    /// Shift column references by `delta` (when an expression moves over a join's right side).
    pub fn shift_cols(self, delta: isize) -> Expr {
        self.transform(&mut |e| {
            Ok(match e {
                Expr::Col(i, t) => Expr::Col((i as isize + delta) as usize, t),
                e => e,
            })
        })
        .unwrap()
    }

    /// Replace column references through a mapping.
    pub fn remap_cols(self, map: &dyn Fn(usize) -> usize) -> Expr {
        self.transform(&mut |e| {
            Ok(match e {
                Expr::Col(i, t) => Expr::Col(map(i), t),
                e => e,
            })
        })
        .unwrap()
    }
}

/// A query's plan as text, with those of the sublinks in it: the numbers sublinks and CTEs are
/// told apart by, which differ each time a query is bound, in the order they are met.
fn as_written(p: &crate::sql::plan::Plan) -> Vec<String> {
    use crate::sql::plan::Plan;
    fn go(p: &mut Plan, ctes: &mut Vec<usize>, out: &mut Vec<String>) {
        let mut renumber = |id: &mut usize| {
            *id = ctes.iter().position(|x| x == id).unwrap_or_else(|| {
                ctes.push(*id);
                ctes.len() - 1
            })
        };
        match p {
            Plan::With { ctes, .. } => ctes.iter_mut().for_each(|(id, _)| renumber(id)),
            Plan::CteScan { id, .. } | Plan::Recursive { id, .. } | Plan::WorkScan { id, .. } => renumber(id),
            _ => {}
        }
        crate::sql::nodeexprs::each_expr_mut(p, crate::sql::nodeexprs::Held::All, &mut |e| {
            if !e.has_query() {
                return;
            }
            *e = std::mem::replace(e, Expr::Const(Value::Null, DataType::Unknown)).rewrite(&mut |x| match x {
                Expr::Subquery(mut s) => {
                    let q = std::sync::Arc::make_mut(&mut s.plan);
                    go(q, ctes, out);
                    let ops: Vec<_> = s.ops.iter().map(|f| (f.oid, f.name)).collect();
                    let call = s.call.as_ref().map(|c| (c.def.oid, c.def.name, c.oper));
                    out.push(format!("{:?} {:?} {:?} {ops:?} {call:?} {q:?}", s.kind, s.params, s.left));
                    s.id = 0;
                    Expr::Subquery(s)
                }
                x => x,
            });
        });
        crate::sql::explain::plan_inputs_mut(p).into_iter().for_each(|c| go(std::sync::Arc::make_mut(c), ctes, out));
    }
    let (mut p, mut out) = (p.clone(), Vec::new());
    go(&mut p, &mut Vec::new(), &mut out);
    out.push(format!("{p:?}"));
    out
}

/// `same_as`. (Every kind is named, with every field it holds: a new one doesn't compile
/// until it is said whether two expressions may differ in it.)
fn same(a: &Expr, b: &Expr) -> bool {
    use Expr::*;
    let all = |xs: &[Expr], ys: &[Expr]| xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same(x, y));
    let some = |x: &Option<Expr>, y: &Option<Expr>| match (x, y) {
        (Some(x), Some(y)) => same(x, y),
        (None, None) => true,
        _ => false,
    };
    let boxed = |x: &Option<Box<Expr>>, y: &Option<Box<Expr>>| match (x, y) {
        (Some(x), Some(y)) => same(x, y),
        (None, None) => true,
        _ => false,
    };
    let subs = |xs: &[(Option<Expr>, Option<Expr>, bool)], ys: &[(Option<Expr>, Option<Expr>, bool)]| {
        xs.len() == ys.len() && xs.iter().zip(ys).all(|((l, u, s), (m, v, t))| s == t && some(l, m) && some(u, v))
    };
    match (a, b) {
        // (A call written in SQL syntax is that call.)
        (SqlSyntax(x), y) | (y, SqlSyntax(x)) => same(x, y),
        (Const(v, t), Const(w, u)) => same_type(t, u) && same_value(v, w),
        // (One row's column, or parameter, has one type.)
        (Col(i, _), Col(j, _)) => i == j,
        (Outer(l, i, _), Outer(m, j, _)) => l == m && i == j,
        (Param(i, _), Param(j, _)) => i == j,
        (Call(f, xs, t), Call(g, ys, u)) => same_call(f, t, g, u) && all(xs, ys),
        // (A relabeling is a cast that computes nothing. What it casts from is `e`'s type.)
        (Cast(x, _, t, k), Cast(y, _, u, l)) => same_cast((t, *k), (u, *l)) && same(x, y),
        (Cast(x, _, t, k), Relabel(y, u)) | (Relabel(y, u), Cast(x, _, t, k)) => same_cast((t, *k), (u, false)) && same(x, y),
        (Relabel(x, t), Relabel(y, u)) => same_cast((t, false), (u, false)) && same(x, y),
        (And(xs), And(ys)) | (Or(xs), Or(ys)) => all(xs, ys),
        (Not(x), Not(y)) => same(x, y),
        (IsNull(x, n), IsNull(y, m)) => n == m && same(x, y),
        (BoolTest(x, k), BoolTest(y, l)) => k == l && same(x, y),
        (IsDistinct(x, y, n, f), IsDistinct(v, w, m, g)) => n == m && same_fn(f, g) && same(x, v) && same(y, w),
        (Case { operand, whens, else_, ty }, Case { operand: o, whens: ws, else_: e, ty: t }) => {
            same_type(ty, t)
                && boxed(operand, o)
                && boxed(else_, e)
                && whens.len() == ws.len()
                && whens.iter().zip(ws).all(|((c, r), (d, q))| same(c, d) && same(r, q))
        }
        (CaseTest(_), CaseTest(_)) => true,
        (Coalesce(xs, t), Coalesce(ys, u)) | (Array(xs, t), Array(ys, u)) | (Row(xs, t), Row(ys, u)) => same_type(t, u) && all(xs, ys),
        (MinMax(xs, g, t, f), MinMax(ys, h, u, e)) => g == h && same_type(t, u) && same_fn(f, e) && all(xs, ys),
        (NullIf(x, y, f, t), NullIf(v, w, g, u)) => same_type(t, u) && same_fn(f, g) && same(x, v) && same(y, w),
        (InList(x, xs, n), InList(y, ys, m)) => {
            n == m && same(x, y) && xs.len() == ys.len() && xs.iter().zip(ys).all(|((v, f), (w, g))| same_fn(f, g) && same(v, w))
        }
        (ArrayOp { left, right, op, all }, ArrayOp { left: l, right: r, op: o, all: a }) => all == a && same_fn(op, o) && same(left, l) && same(right, r),
        (Subquery(x), Subquery(y)) => same_subquery(x, y),
        (Subscript(x, i, _), Subscript(y, j, _)) => same(x, y) && subs(i, j),
        (Field(x, i, _), Field(y, j, _)) => i == j && same(x, y),
        (
            Assign { base, subs: at, field, value, ty },
            Assign { base: b, subs: at2, field: f, value: v, ty: t },
        ) => field == f && same_type(ty, t) && same(base, b) && subs(at, at2) && same(value, v),
        (Agg(i, _), Agg(j, _)) | (Window(i, _), Window(j, _)) | (Srf(i, _), Srf(j, _)) => i == j,
        (Grouping(x), Grouping(y)) => x == y,
        (Default(_), Default(_)) => true,
        (CoerceToDomain(x, d), CoerceToDomain(y, e)) => d.oid == e.oid && d.array == e.array && under_collate(x, d) == under_collate(y, e) && same(x, y),
        (Collate(x, c, _), Collate(y, d, _)) => c == d && same(x, y),
        (Xml(x), Xml(y)) => {
            let XmlExpr { op, name, named_args, arg_names, args, document, indent, target } = &**x;
            *op == y.op
                && *name == y.name
                && *arg_names == y.arg_names
                && *document == y.document
                && *indent == y.indent
                && same_cast((target, false), (&y.target, false))
                && all(named_args, &y.named_args)
                && all(args, &y.args)
        }
        (RowCompare(x), RowCompare(y)) => {
            let self::RowCompare { op, cmps, eqs } = &**x;
            *op == y.op && all(cmps, &y.cmps) && all(eqs, &y.eqs)
        }
        (
            Const(..) | Col(..) | Outer(..) | Param(..) | Call(..) | Cast(..) | Relabel(..) | And(..) | Or(..) | Not(..) | IsNull(..)
            | BoolTest(..) | IsDistinct(..) | Case { .. } | CaseTest(..) | Coalesce(..) | Array(..) | Row(..) | MinMax(..) | NullIf(..)
            | InList(..) | ArrayOp { .. } | Subquery(..) | Subscript(..) | Field(..) | Assign { .. } | Agg(..) | Window(..) | Srf(..)
            | Grouping(..) | Default(..) | CoerceToDomain(..) | Collate(..) | Xml(..) | RowCompare(..),
            _,
        ) => false,
    }
}

/// The type itself, whatever its modifier. (Of two types with one name, a schema's each, the
/// oids tell; the engine's own have none and go by theirs.)
fn same_type(t: &DataType, u: &DataType) -> bool {
    let o = t.oid();
    o == u.oid() && (o != 0 || t.typname() == u.typname())
}

/// What a cast to `t` does, `explicit` or not: its length coercion's modifier too, and for a
/// string type whether what doesn't fit is cut or refused (varchar(varchar, int, bool)'s last). A
/// cast to an array does it to each element.
fn same_cast((t, k): (&DataType, bool), (u, l): (&DataType, bool)) -> bool {
    same_type(t, u) && t.catalog_typmod() == u.catalog_typmod() && (cuts(t, k) == cuts(u, l))
}

fn cuts(t: &DataType, explicit: bool) -> bool {
    match t {
        DataType::Array(e) => cuts(e, explicit),
        t => explicit && t.typmod() >= 0 && matches!(t, DataType::Varchar(_) | DataType::Bpchar(_) | DataType::Bit(_) | DataType::Varbit(_)),
    }
}

/// The function: of the engine's own without an oid, by its name.
fn same_fn(f: &FuncDef, g: &FuncDef) -> bool {
    f.oid == g.oid && f.name == g.name
}

/// The function called the same way for the same result type (funcresulttype, funcvariadic;
/// JSON_VALUE's RETURNING with its modifier).
fn same_call(f: &FuncDef, t: &DataType, g: &FuncDef, u: &DataType) -> bool {
    same_fn(f, g) && f.spread == g.spread && same_type(t, u) && (f.oid != 0 || t.catalog_typmod() == u.catalog_typmod())
}

/// Whether `x` cast to `d` is of the COLLATE written there rather than of the domain's collation: `(c COLLATE "x")::d` isn't
/// `(f(c COLLATE "x"))::d`, also once f is merged.
fn under_collate(x: &Expr, d: &DomainCoerce) -> bool {
    d.coll.is_some() && crate::sql::binder::collate_under_casts(x).is_some()
}

/// Equal values, of one variant and written alike (datumIsEqual: -0.0 isn't 0.0, 1.0 isn't 1.00).
fn same_value(v: &Value, w: &Value) -> bool {
    use crate::types::Value as V;
    if std::mem::discriminant(v) != std::mem::discriminant(w) {
        return false;
    }
    match (v, w) {
        (V::Null, V::Null) => true,
        (V::Bool(a), V::Bool(b)) => a == b,
        (V::Int2(a), V::Int2(b)) => a == b,
        (V::Int4(a), V::Int4(b)) => a == b,
        (V::Int8(a), V::Int8(b)) => a == b,
        (V::Oid(a), V::Oid(b)) => a == b,
        (V::Char(a), V::Char(b)) => a == b,
        (V::Text(a), V::Text(b)) => a == b,
        _ => format!("{v:?}") == format!("{w:?}"),
    }
}

/// A user's function called is that call (the body it runs as is the function's); any other
/// sub-select is itself alone (`same_query_as` compares two).
fn same_subquery(a: &Subquery, b: &Subquery) -> bool {
    match (&a.call, &b.call) {
        (Some(c), Some(d)) => {
            same_fn(&c.def, &d.def) && same_type(&a.ty, &b.ty) && a.params.len() == b.params.len() && a.params.iter().zip(&b.params).all(|(x, y)| same(x, y))
        }
        (None, None) => a.id == b.id,
        _ => false,
    }
}

/// The expression's identity written out: what two expressions `same_as` each other agree on,
/// for keys and comparisons made of text. EXPLAIN and the other deparsers have writers of
/// their own; nothing shown to a user is taken from here.
impl fmt::Debug for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /// `same_type`.
        struct Ty<'a>(&'a DataType);
        impl fmt::Display for Ty<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0.typname())?;
                match self.0.oid() {
                    o if o >= crate::catalog::FIRST_USER_OID => write!(f, "@{o}"),
                    _ => Ok(()),
                }
            }
        }
        /// `same_cast`.
        struct To<'a>(&'a DataType, bool);
        impl fmt::Display for To<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", Ty(self.0))?;
                match self.0.catalog_typmod() {
                    m if m >= 0 => write!(f, "({m}{})", if cuts(self.0, self.1) { "!" } else { "" }),
                    _ => Ok(()),
                }
            }
        }
        /// `same_fn`.
        struct Fun<'a>(&'a FuncDef);
        impl fmt::Display for Fun<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}@{}", self.0.name, self.0.oid)
            }
        }
        fn subscripts(f: &mut fmt::Formatter<'_>, subs: &[(Option<Expr>, Option<Expr>, bool)]) -> fmt::Result {
            subs.iter().try_for_each(|(lo, hi, slice)| match slice {
                true => write!(f, "[{lo:?}:{hi:?}]"),
                false => write!(f, "[{lo:?}, {hi:?}]"),
            })
        }
        match self {
            Expr::Const(v, t) => write!(f, "{v:?}::{}", Ty(t)),
            Expr::Col(i, _) => write!(f, "#{i}"),
            Expr::Outer(l, i, _) => write!(f, "^{l}#{i}"),
            Expr::Param(i, _) => write!(f, "${}", i + 1),
            Expr::Call(d, args, t) => {
                write!(f, "{}{}({args:?}):{}", Fun(d), if d.spread { " VARIADIC" } else { "" }, Ty(t))?;
                match t.catalog_typmod() {
                    m if d.oid == 0 && m >= 0 => write!(f, "({m})"),
                    _ => Ok(()),
                }
            }
            Expr::Cast(e, _, t, k) => write!(f, "({e:?})::{}", To(t, *k)),
            Expr::Relabel(e, t) => write!(f, "({e:?})::{}", To(t, false)),
            Expr::SqlSyntax(e) => e.fmt(f),
            Expr::Collate(e, c, _) => write!(f, "({e:?} COLLATE {c})"),
            Expr::Xml(x) => write!(
                f,
                "XML{:?}{}{}:{}({:?}, {:?}, {:?}, {:?})",
                x.op,
                if x.document { " DOCUMENT" } else { "" },
                if x.indent { " INDENT" } else { "" },
                To(&x.target, false),
                x.name,
                x.arg_names,
                x.named_args,
                x.args
            ),
            Expr::RowCompare(rc) => write!(f, "ROWCMP{}({:?}, {:?})", rc.op, rc.cmps, rc.eqs),
            Expr::And(a) => write!(f, "AND{a:?}"),
            Expr::Or(a) => write!(f, "OR{a:?}"),
            Expr::Not(e) => write!(f, "NOT({e:?})"),
            Expr::IsNull(e, n) => write!(f, "({e:?}) IS {}NULL", if *n { "NOT " } else { "" }),
            Expr::BoolTest(e, k) => write!(f, "({e:?}) {k:?}"),
            Expr::IsDistinct(a, b, n, eq) => write!(f, "({a:?}) IS {}DISTINCT {} FROM ({b:?})", if *n { "NOT " } else { "" }, Fun(eq)),
            Expr::Case { operand, whens, else_, ty } => write!(f, "CASE:{} {operand:?} {whens:?} ELSE {else_:?}", Ty(ty)),
            Expr::CaseTest(_) => write!(f, "CASETEST"),
            Expr::Coalesce(a, t) => write!(f, "COALESCE:{}{a:?}", Ty(t)),
            Expr::MinMax(a, g, t, less) => write!(f, "{}:{} {}{a:?}", if *g { "GREATEST" } else { "LEAST" }, Ty(t), Fun(less)),
            Expr::NullIf(a, b, eq, t) => write!(f, "NULLIF:{} {}({a:?},{b:?})", Ty(t), Fun(eq)),
            Expr::InList(e, l, n) => {
                write!(f, "({e:?}) {}IN [", if *n { "NOT " } else { "" })?;
                l.iter().try_for_each(|(x, eq)| write!(f, "{} {x:?}, ", Fun(eq)))?;
                write!(f, "]")
            }
            Expr::ArrayOp { left, right, op, all } => write!(f, "({left:?}) {} {}({right:?})", Fun(op), if *all { "ALL" } else { "ANY" }),
            Expr::Subquery(s) => match &s.call {
                Some(c) => write!(f, "CALL {}({:?}):{}", Fun(&c.def), s.params, Ty(&s.ty)),
                None if crate::sql::binder::decisions::checking() => {
                    write!(f, "SUBQUERY#{} {:?} {:?} {:?} {:?} {:?}", s.id, s.kind, s.params, s.left, s.ops.iter().map(|o| Fun(o).to_string()).collect::<Vec<_>>(), s.plan)
                }
                None => write!(f, "SUBQUERY#{}", s.id),
            },
            Expr::Array(a, t) => write!(f, "ARRAY:{}{a:?}", Ty(t)),
            Expr::Row(a, t) => write!(f, "ROW:{}{a:?}", Ty(t)),
            Expr::Subscript(e, i, _) => {
                write!(f, "({e:?})")?;
                subscripts(f, i)
            }
            Expr::Field(e, i, _) => write!(f, "({e:?}).{i}"),
            Expr::Assign { base, subs, field, value, ty } => {
                write!(f, "ASSIGN:{}({base:?}, ", Ty(ty))?;
                subscripts(f, subs)?;
                write!(f, ", {field:?}, {value:?})")
            }
            Expr::Agg(i, _) => write!(f, "AGG#{i}"),
            Expr::Window(i, _) => write!(f, "WIN#{i}"),
            Expr::Grouping(c) => write!(f, "GROUPING{c:?}"),
            Expr::Srf(i, _) => write!(f, "SRF#{i}"),
            Expr::Default(_) => write!(f, "DEFAULT"),
            Expr::CoerceToDomain(e, d) => {
                write!(f, "({e:?})::{}@{}{}{}", d.name, d.oid, if d.array { "[]" } else { "" }, if under_collate(e, d) { " COLLATE" } else { "" })
            }
        }
    }
}

fn truthy(v: &Value) -> Option<bool> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(*b),
        _ => Some(false),
    }
}

/// A call of a variadic built-in with `VARIADIC arr`: the array's elements (of any
/// dimensions) become the trailing arguments. A NULL array gives NULL, except that format()
/// treats it as no arguments.
fn eval_spread(
    def: &FuncDef,
    args: &[Expr],
    ty: &DataType,
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<Value> {
    let fixed = args.len() - 1;
    let mut vals = Vec::with_capacity(args.len());
    let mut null_arg = false;
    for a in &args[..fixed] {
        let v = eval(a, row, ctx)?;
        null_arg |= def.strict && v.is_null();
        vals.push(v);
    }
    if null_arg {
        let _ = eval(&args[fixed], row, ctx)?;
        return Ok(Value::Null);
    }
    let elem = args[fixed].ty().elem().cloned().unwrap_or(DataType::Text);
    if def.name == "satisfies_hash_partition" {
        let items = match eval(&args[fixed], row, ctx)? {
            Value::Array(a) => Some(a.items.clone()),
            _ => None,
        };
        let types = args[..fixed].to_vec();
        return crate::sql::func::system::satisfies_hash_partition_variadic(
            &vals,
            items,
            &elem,
            &FnCtx {
                exec: ctx,
                ret: ty,
                args: &types,
                coll: def.coll.as_deref(),
            },
        );
    }
    let items = match eval(&args[fixed], row, ctx)? {
        Value::Array(a) => a.items.clone(),
        Value::Null if def.name == "format" => Vec::new(),
        Value::Null => return Ok(Value::Null),
        v => {
            return Err(crate::error::internal(format!(
                "VARIADIC argument {v:?} is not an array"
            )));
        }
    };
    let mut types = args[..fixed].to_vec();
    types.extend(std::iter::repeat_n(
        Expr::Const(Value::Null, elem),
        items.len(),
    ));
    vals.extend(items);
    asked(def, ctx)?;
    (def.imp)(
        &vals,
        &FnCtx {
            exec: ctx,
            ret: ty,
            args: &types,
            coll: def.coll.as_deref(),
        },
    )
}

/// Whether the current user may run `def`, if it isn't everybody's (`FuncDef::closed`).
#[inline]
pub(crate) fn asked(def: &FuncDef, ctx: &ExecCtx) -> Result<()> {
    if def.closed && !ctx.closed_asked.borrow().contains(&def.oid) {
        crate::sql::binder::perms::may_run(def.oid, ctx)?;
    }
    Ok(())
}

/// `eval` of what the binder or the planner computes early. That is run time, too: a name in a value
/// (`'sq'::text::regclass`) is looked for by the path there is now, also in a stored definition.
pub(crate) fn eval_now(e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
    let _open = crate::catalog::seal::seal(false);
    eval(e, row, ctx)
}

/// Evaluate `e` over `row`.
#[inline]
pub fn eval(e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
    // (Expressions nest as deep as the statement does.)
    crate::stack::guard(|| eval_here(e, row, ctx))
}

fn eval_here(e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
    match e {
        Expr::Const(v, _) => Ok(v.clone()),
        Expr::Col(i, _) => row
            .get(*i)
            .cloned()
            .ok_or_else(|| crate::error::internal(format!("column #{i} out of range"))),
        Expr::Relabel(e, _) | Expr::SqlSyntax(e) | Expr::Collate(e, ..) => eval(e, row, ctx),
        Expr::Xml(x) => crate::sql::func::xml::eval_xml_expr(x, row, ctx),
        Expr::RowCompare(rc) => {
            // ExecEvalRowCompare: the first pair not equal decides.
            let n = rc.cmps.len();
            for i in 0..n {
                if i + 1 < n {
                    match eval(&rc.eqs[i], row, ctx)? {
                        Value::Bool(true) => continue,
                        Value::Bool(false) => {}
                        _ => return Ok(Value::Null),
                    }
                }
                return eval(&rc.cmps[i], row, ctx);
            }
            Ok(Value::Null)
        }
        Expr::Outer(level, i, _) => ctx.outer_value(*level, *i),
        Expr::Param(i, _) => ctx.param(*i),
        Expr::Call(def, args, ty) if def.spread => eval_spread(def, args, ty, row, ctx),
        Expr::Call(def, args, ty) => {
            // (Up to four arguments on the stack: no allocation per call.)
            let mut buf: [Value; 4] = [Value::Null, Value::Null, Value::Null, Value::Null];
            let mut heap = Vec::new();
            let n = args.len();
            if n > buf.len() {
                heap.reserve(n);
            }
            // (A strict function's arguments are all evaluated before a NULL one makes the
            // call NULL, as ExecInterpExpr's EEOP_FUNCEXPR_STRICT: a later one's error still
            // happens.)
            let mut null_arg = false;
            for (i, a) in args.iter().enumerate() {
                let mut v = eval(a, row, ctx)?;
                if def.strict && v.is_null() {
                    null_arg = true;
                    continue;
                }
                // An extension type's value passed to a built-in function over its
                // representation (citext's `AS 'texticlike'`): the built-in's value.
                if matches!(v, Value::Ext(..)) && def.args.get(i).is_some_and(crate::ext::types::wants_builtin) {
                    v = crate::ext::types::to_builtin(v);
                }
                if n > buf.len() {
                    heap.push(v);
                } else {
                    buf[i] = v;
                }
            }
            if null_arg {
                return Ok(Value::Null);
            }
            let vals: &[Value] = if n > buf.len() { &heap } else { &buf[..n] };
            // Range bounds compare under the collation the call carries.
            let _g = def
                .coll
                .as_ref()
                .filter(|_| {
                    matches!(ty, DataType::Range(_) | DataType::Multirange(_))
                        || vals
                            .iter()
                            .any(|v| matches!(v, Value::Range(_) | Value::Multirange(_)))
                })
                .map(|c| crate::types::range::under(Some(c.clone())));
            asked(def, ctx)?;
            let v = (def.imp)(
                vals,
                &FnCtx {
                    exec: ctx,
                    ret: ty,
                    args,
                    coll: def.coll.as_deref(),
                },
            )?;
            // A void result is a non-null empty value, as in Postgres.
            if matches!(ty, DataType::Void) && v.is_null() {
                return Ok(Value::Text(Arc::from("")));
            }
            // A built-in's result declared as an extension's native type (citext(bpchar) AS
            // 'rtrim1'): that type's value.
            if let DataType::Base(b) = ty
                && b.ext != 0
            {
                return Ok(crate::ext::types::from_builtin(b.ext, v));
            }
            Ok(v)
        }
        Expr::Cast(inner, from, to, explicit) => {
            let v = eval(inner, row, ctx)?;
            if v.is_null() {
                return Ok(Value::Null);
            }
            cast_value(v, from, to, ctx.fmt(), *explicit).map_err(|e| ctx.cast_error(e, from, to))
        }
        Expr::And(args) => {
            let mut saw_null = false;
            for a in args {
                match truthy(&eval(a, row, ctx)?) {
                    Some(false) => return Ok(Value::Bool(false)),
                    None => saw_null = true,
                    Some(true) => {}
                }
            }
            Ok(if saw_null {
                Value::Null
            } else {
                Value::Bool(true)
            })
        }
        Expr::Or(args) => {
            let mut saw_null = false;
            for a in args {
                match truthy(&eval(a, row, ctx)?) {
                    Some(true) => return Ok(Value::Bool(true)),
                    None => saw_null = true,
                    Some(false) => {}
                }
            }
            Ok(if saw_null {
                Value::Null
            } else {
                Value::Bool(false)
            })
        }
        Expr::Not(a) => Ok(match truthy(&eval(a, row, ctx)?) {
            Some(b) => Value::Bool(!b),
            None => Value::Null,
        }),
        Expr::IsNull(a, negated) => {
            let v = eval(a, row, ctx)?;
            // ROW(...) IS NULL is true only if every field is null.
            let is_null = match &v {
                Value::Record(fields) => {
                    if *negated {
                        return Ok(Value::Bool(fields.iter().all(|f| !f.is_null())));
                    }
                    fields.iter().all(Value::is_null)
                }
                v => v.is_null(),
            };
            Ok(Value::Bool(is_null != *negated))
        }
        Expr::BoolTest(a, kind) => {
            let v = truthy(&eval(a, row, ctx)?);
            Ok(Value::Bool(match kind {
                BoolTest::IsTrue => v == Some(true),
                BoolTest::IsNotTrue => v != Some(true),
                BoolTest::IsFalse => v == Some(false),
                BoolTest::IsNotFalse => v != Some(false),
                BoolTest::IsUnknown => v.is_none(),
                BoolTest::IsNotUnknown => v.is_some(),
            }))
        }
        Expr::IsDistinct(a, b, negated, eq) => {
            let x = eval(a, row, ctx)?;
            let y = eval(b, row, ctx)?;
            let distinct = match (x.is_null(), y.is_null()) {
                (true, true) => false,
                (true, false) | (false, true) => true,
                _ => {
                    let aty = a.ty();
                    let r = if matches!(&aty, DataType::Row(rt) if rt.oid == 0) {
                        crate::sql::func::call2_typed(eq, x, y, &aty, &b.ty(), ctx)?
                    } else {
                        crate::sql::func::call2(eq, x, y, &aty, ctx)?
                    };
                    r != Value::Bool(true)
                }
            };
            Ok(Value::Bool(distinct != *negated))
        }
        Expr::Case {
            operand,
            whens,
            else_,
            ..
        } => {
            let test = match operand {
                Some(o) => Some(eval(o, row, ctx)?),
                None => None,
            };
            for (cond, result) in whens {
                let c = match &test {
                    Some(t) => ctx.with_case_value(t.clone(), || eval(cond, row, ctx))?,
                    None => eval(cond, row, ctx)?,
                };
                if truthy(&c) == Some(true) {
                    return eval(result, row, ctx);
                }
            }
            match else_ {
                Some(e) => eval(e, row, ctx),
                None => Ok(Value::Null),
            }
        }
        Expr::CaseTest(_) => ctx.case_value(),
        Expr::Coalesce(args, _) => {
            for a in args {
                let v = eval(a, row, ctx)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Ok(Value::Null)
        }
        Expr::MinMax(args, greatest, _, cmp) => {
            let mut best: Option<Value> = None;
            for a in args {
                let v = eval(a, row, ctx)?;
                if v.is_null() {
                    continue;
                }
                best = Some(match best {
                    None => v,
                    Some(b) => {
                        // cmp is the type's `>` (greatest) or `<` (least).
                        if call2(cmp, v.clone(), b.clone(), &a.ty(), ctx)? == Value::Bool(true) {
                            v
                        } else {
                            b
                        }
                    }
                });
            }
            let _ = greatest;
            Ok(best.unwrap_or(Value::Null))
        }
        Expr::NullIf(a, b, eq, _) => {
            let x = eval(a, row, ctx)?;
            let y = eval(b, row, ctx)?;
            if !x.is_null()
                && !y.is_null()
                && call2(eq, x.clone(), y, &a.ty(), ctx)? == Value::Bool(true)
            {
                return Ok(Value::Null);
            }
            Ok(x)
        }
        Expr::InList(e, list, negated) => {
            let x = eval(e, row, ctx)?;
            if x.is_null() {
                return Ok(Value::Null);
            }
            let mut saw_null = false;
            // (The left side's type once; an item's own only for anonymous records, whose fields'
            // collations the comparison checks.)
            let ety = e.ty();
            let rows = matches!(&ety, DataType::Row(rt) if rt.oid == 0);
            for (item, eq) in list {
                let y = eval(item, row, ctx)?;
                if y.is_null() {
                    saw_null = true;
                    continue;
                }
                let r = if rows {
                    crate::sql::func::call2_typed(eq, x.clone(), y, &ety, &item.ty(), ctx)?
                } else {
                    crate::sql::func::call2(eq, x.clone(), y, &ety, ctx)?
                };
                if r == Value::Bool(true) {
                    return Ok(Value::Bool(!*negated));
                }
            }
            Ok(if saw_null {
                Value::Null
            } else {
                Value::Bool(*negated)
            })
        }
        Expr::ArrayOp {
            left,
            right,
            op,
            all,
        } => {
            let x = eval(left, row, ctx)?;
            let arr = eval(right, row, ctx)?;
            if arr.is_null() {
                return Ok(Value::Null);
            }
            let Value::Array(a) = arr else {
                bail!(
                    DATATYPE_MISMATCH,
                    "op ANY/ALL (array) requires array on right side"
                );
            };
            array_op(&x, &a.items, op, &left.ty(), *all, ctx)
        }
        Expr::Subquery(s) => ctx.eval_subquery(s, row),
        Expr::Array(items, ty) => {
            let elem = ty.elem().cloned().unwrap_or(DataType::Text);
            let mut vals = Vec::with_capacity(items.len());
            for i in items {
                vals.push(eval(i, row, ctx)?);
            }
            let nested = items.first().is_some_and(|e| e.ty().is_array());
            build_array(elem, vals, nested)
        }
        Expr::Row(items, _) => {
            let mut vals = Vec::with_capacity(items.len());
            for i in items {
                vals.push(eval(i, row, ctx)?);
            }
            Ok(Value::Record(Arc::new(vals)))
        }
        Expr::Subscript(base, idx, _) => {
            let v = eval(base, row, ctx)?;
            let Value::Array(a) = v else {
                return Ok(match v {
                    Value::Null => Value::Null,
                    Value::Jsonb(j) => {
                        // jsonb subscripting (jsonb_subscript_fetch): the subscripts as a
                        // text path, as #> takes it; a NULL one gives NULL.
                        let mut path = Vec::with_capacity(idx.len());
                        for (lo, _, _) in idx {
                            let k = match lo {
                                Some(e) => eval(e, row, ctx)?,
                                None => Value::Null,
                            };
                            path.push(match k {
                                Value::Null => None,
                                Value::Text(s) => Some(s.to_string()),
                                k => k.as_i64().map(|i| i.to_string()),
                            });
                        }
                        match crate::sql::func::json::jsonb_path_get(&j, &path) {
                            Some(j) => Value::Jsonb(Arc::new(j)),
                            None => Value::Null,
                        }
                    }
                    Value::Text(t) if matches!(base.ty(), DataType::Name) => {
                        // name: one 0-based subscript into its NAMEDATALEN bytes (NUL-padded),
                        // else NULL.
                        let [(Some(e), _, false)] = &idx[..] else {
                            return Ok(Value::Null);
                        };
                        match eval(e, row, ctx)?.as_i64() {
                            Some(i @ 0..NAMEDATALEN) => {
                                Value::Char(t.as_bytes().get(i as usize).copied().unwrap_or(0))
                            }
                            _ => Value::Null,
                        }
                    }
                    Value::Geo(g) => {
                        // Fixed-length: one 0-based subscript, else NULL.
                        let [(Some(e), _, false)] = &idx[..] else {
                            return Ok(Value::Null);
                        };
                        match eval(e, row, ctx)?.as_i64() {
                            Some(i) => crate::types::geo::subscript(&g, i).unwrap_or(Value::Null),
                            None => Value::Null,
                        }
                    }
                    _ => bail!(
                        DATATYPE_MISMATCH,
                        "cannot subscript type because it does not support subscripting"
                    ),
                });
            };
            let mut bounds = Vec::with_capacity(idx.len());
            let mut any_slice = false;
            for (lo, hi, slice) in idx {
                let l = match lo {
                    Some(e) => match eval(e, row, ctx)? {
                        Value::Null => return Ok(Value::Null),
                        v => Some(v.as_i64().ok_or_else(|| {
                            err!(DATATYPE_MISMATCH, "array subscript must have type integer")
                        })?),
                    },
                    None => None,
                };
                let h = match hi {
                    Some(e) => match eval(e, row, ctx)? {
                        Value::Null => return Ok(Value::Null),
                        v => Some(v.as_i64().ok_or_else(|| {
                            err!(DATATYPE_MISMATCH, "array subscript must have type integer")
                        })?),
                    },
                    None => None,
                };
                any_slice |= *slice;
                bounds.push((l, h, *slice));
            }
            if any_slice {
                return Ok(array_slice(&a, &bounds));
            }
            let idx: Vec<i64> = bounds.iter().map(|b| b.0.unwrap_or(1)).collect();
            Ok(a.get(&idx))
        }
        Expr::Assign {
            base,
            subs,
            field,
            value,
            ty,
        } => {
            let cur = eval(base, row, ctx)?;
            let v = eval(value, row, ctx)?;
            if let Some(i) = field {
                let mut fields = match cur {
                    Value::Record(f) => (*f).clone(),
                    _ => vec![
                        Value::Null;
                        if let DataType::Row(f) = ty {
                            f.len()
                        } else {
                            i + 1
                        }
                    ],
                };
                fields[*i] = v;
                return Ok(Value::Record(Arc::new(fields)));
            }
            if matches!(ty, DataType::Jsonb) {
                return jsonb_assign(cur, subs, v, row, ctx);
            }
            let mut bounds = Vec::with_capacity(subs.len());
            for (lo, hi, slice) in subs {
                let int = |e: &Option<Expr>| -> Result<Option<i64>> {
                    match e {
                        Some(e) => match eval(e, row, ctx)? {
                            Value::Null => bail!(
                                NULL_VALUE_NOT_ALLOWED,
                                "array subscript in assignment must not be null"
                            ),
                            v => Ok(Some(v.as_i64().ok_or_else(|| {
                                err!(DATATYPE_MISMATCH, "array subscript must have type integer")
                            })?)),
                        },
                        None => Ok(None),
                    }
                };
                bounds.push((int(lo)?, int(hi)?, *slice));
            }
            if matches!(ty, DataType::Name) {
                return name_assign(cur, &bounds, v);
            }
            if ty.fixed_elem().is_some() {
                let Value::Geo(g) = cur else { return Ok(cur) };
                if bounds.len() != 1 {
                    bail!(ARRAY_SUBSCRIPT_ERROR, "wrong number of array subscripts");
                }
                // A NULL element leaves a fixed-length value as it was.
                if v.is_null() {
                    return Ok(Value::Geo(g));
                }
                return crate::types::geo::assign(&g, bounds[0].0.unwrap_or(0), &v);
            }
            let elem = match ty {
                DataType::Array(e) => (**e).clone(),
                _ => DataType::Unknown,
            };
            let cur = match cur {
                Value::Array(a) => (*a).clone(),
                _ => ArrayValue::empty(elem),
            };
            array_assign(cur, &bounds, v)
        }
        Expr::Field(e, i, _) => match eval(e, row, ctx)? {
            Value::Record(fields) => Ok(fields.get(*i).cloned().unwrap_or(Value::Null)),
            Value::Null => Ok(Value::Null),
            _ => bail!(
                WRONG_OBJECT_TYPE,
                "column notation .f applied to a non-composite value"
            ),
        },
        Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::Grouping(_) => Err(
            crate::error::internal(format!("unplanned placeholder {e:?}")),
        ),
        Expr::Default(_) => Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            "DEFAULT is not allowed in this context",
        )),
        Expr::CoerceToDomain(e, d) => {
            let v = eval(e, row, ctx)?;
            d.check(&v, ctx)?;
            Ok(v)
        }
    }
}

/// Whether a row passes the quals `e`: conjunct by conjunct up to the first that isn't true. A NULL ends
/// it as false does, and what follows isn't evaluated (ExecQual), as it is of an AND's value.
/// (**Whatever decides on a row asks this, never `eval` for true**: a policy's condition stands before the
/// statement's own. What is one expression to PostgreSQL isn't a list: a CHECK, a FILTER, a publication's.)
pub fn eval_bool(e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<bool> {
    if let Expr::And(quals) = e {
        for q in quals {
            if !eval_bool(q, row, ctx)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    Ok(truthy(&eval(e, row, ctx)?) == Some(true))
}

/// Whether the value of `e` is true, a FILTER's: one expression, no list of quals.
pub fn eval_true(e: &Expr, row: &[Value], ctx: &ExecCtx) -> Result<bool> {
    Ok(truthy(&eval(e, row, ctx)?) == Some(true))
}

/// `x op ANY/ALL (items)` with SQL null semantics.
pub fn array_op(
    x: &Value,
    items: &[Value],
    op: &FuncDef,
    ty: &DataType,
    all: bool,
    ctx: &ExecCtx,
) -> Result<Value> {
    if items.is_empty() {
        return Ok(Value::Bool(all));
    }
    if x.is_null() {
        return Ok(Value::Null);
    }
    let mut saw_null = false;
    for y in items {
        if y.is_null() {
            saw_null = true;
            continue;
        }
        let r = call2(op, x.clone(), y.clone(), ty, ctx)?;
        match (r, all) {
            (Value::Bool(true), false) => return Ok(Value::Bool(true)),
            (Value::Bool(false), true) => return Ok(Value::Bool(false)),
            (Value::Null, _) => saw_null = true,
            _ => {}
        }
    }
    Ok(if saw_null {
        Value::Null
    } else {
        Value::Bool(all)
    })
}

/// ARRAY[...]: nested arrays of equal shape become a multi-dimensional array.
pub fn build_array(elem: DataType, vals: Vec<Value>, nested: bool) -> Result<Value> {
    if vals.is_empty() {
        return Ok(Value::Array(Arc::new(ArrayValue::empty(elem))));
    }
    // (int2vector and oidvector values are elements, not sub-arrays)
    if !nested || elem.is_array() || matches!(elem, DataType::Int2Vector | DataType::OidVector) {
        return Ok(Value::Array(Arc::new(ArrayValue::from_vec(elem, vals))));
    }
    // A constructor made entirely of NULL or empty subarrays is empty.
    if vals.iter().all(|v| v.is_null() || matches!(v, Value::Array(a) if a.is_empty())) {
        return Ok(Value::Array(Arc::new(ArrayValue::empty(elem))));
    }
    // Multi-dimensional: all sub-arrays must have the same dimensions.
    let mut dims: Option<Vec<(usize, i32)>> = None;
    let mut items = Vec::new();
    for v in &vals {
        match v {
            Value::Array(a) => {
                match &dims {
                    None => dims = Some(a.dims.clone()),
                    Some(d) if *d != a.dims => {
                        bail!(
                            ARRAY_SUBSCRIPT_ERROR,
                            "multidimensional arrays must have array expressions with matching dimensions"
                        )
                    }
                    _ => {}
                }
                items.extend(a.items.iter().cloned());
            }
            Value::Null => {
                bail!(
                    ARRAY_SUBSCRIPT_ERROR,
                    "multidimensional arrays must have array expressions with matching dimensions"
                )
            }
            _ => bail!(
                DATATYPE_MISMATCH,
                "cannot mix arrays and scalars in ARRAY constructor"
            ),
        }
    }
    let inner = dims.unwrap_or_default();
    let mut all_dims = vec![(vals.len(), 1)];
    all_dims.extend(inner);
    if all_dims.len() > 6 {
        bail!(
            PROGRAM_LIMIT_EXCEEDED,
            "number of array dimensions ({}) exceeds the maximum allowed (6)",
            all_dims.len()
        );
    }
    Ok(Value::Array(Arc::new(ArrayValue {
        elem,
        dims: all_dims,
        items,
    })))
}

/// `j[...] = v` on jsonb (jsonb_subscript_assign).
fn jsonb_assign(
    cur: Value,
    subs: &[(Option<Expr>, Option<Expr>, bool)],
    v: Value,
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<Value> {
    let mut path = Vec::with_capacity(subs.len());
    let mut expect_array = false;
    for (i, (s, _, _)) in subs.iter().enumerate() {
        let Some(s) = s else { continue };
        let x = eval(s, row, ctx)?;
        if x.is_null() {
            bail!(
                NULL_VALUE_NOT_ALLOWED,
                "jsonb subscript in assignment must not be null"
            );
        }
        if i == 0 {
            expect_array = x.as_i64().is_some() && !matches!(x, Value::Text(_));
        }
        path.push(match &x {
            Value::Text(t) => t.to_string(),
            other => other.as_i64().map(|n| n.to_string()).unwrap_or_default(),
        });
    }
    let value = match v {
        Value::Jsonb(j) => (*j).clone(),
        _ => crate::types::json::Jsonb::Null,
    };
    let root = match &cur {
        Value::Jsonb(j) => Some(&**j),
        _ => None,
    };
    let out = crate::types::json::set_element(root, &path, value, expect_array)?;
    Ok(Value::Jsonb(Arc::new(out)))
}

/// Postgres's MaxArraySize.
const MAX_ARRAY_ITEMS: i64 = 134_217_727;

/// `a[subs] = v`: replace an element or a slice. One-dimensional arrays grow (padding with
/// NULLs); others must already cover the target.
fn array_assign(
    mut a: ArrayValue,
    bounds: &[(Option<i64>, Option<i64>, bool)],
    v: Value,
) -> Result<Value> {
    let slice = bounds.iter().any(|b| b.2);
    // Per dimension: the target range [lo, hi].
    let mut ranges: Vec<(i64, i64)> = Vec::with_capacity(bounds.len());
    for (d, (l, h, s)) in bounds.iter().enumerate() {
        let r = if !slice {
            (l.unwrap(), l.unwrap())
        } else if !s {
            (1, l.unwrap())
        } else {
            let cur = a
                .dims
                .get(d)
                .map(|(len, lb)| (*lb as i64, *lb as i64 + *len as i64 - 1));
            match (l, h, cur) {
                (Some(l), Some(h), _) => (*l, *h),
                (l, h, Some((clo, chi))) => (l.unwrap_or(clo), h.unwrap_or(chi)),
                _ => {
                    return Err(Error::new(code::ARRAY_SUBSCRIPT_ERROR, "array slice subscript must provide both boundaries").detail(
                        "When assigning to a slice of an empty array value, slice boundaries must be fully specified.",
                    ));
                }
            }
        };
        if r.0 > r.1 {
            return Err(Error::new(
                code::ARRAY_SUBSCRIPT_ERROR,
                "upper bound cannot be less than lower bound",
            ));
        }
        ranges.push(r);
    }
    let src: Vec<Value> = if slice {
        match v {
            Value::Null => return Ok(Value::Array(Arc::new(a))),
            Value::Array(s) => s.items.clone(),
            other => vec![other],
        }
    } else {
        vec![v]
    };
    let count: i64 = ranges
        .iter()
        .map(|(l, h)| h - l + 1)
        .fold(1i64, |a, b| a.saturating_mul(b));
    if a.dims.is_empty() && count > MAX_ARRAY_ITEMS {
        return Err(Error::new(
            code::PROGRAM_LIMIT_EXCEEDED,
            format!("array size exceeds the maximum allowed ({MAX_ARRAY_ITEMS})"),
        ));
    }
    if (src.len() as i64) < count {
        return Err(Error::new(
            code::ARRAY_SUBSCRIPT_ERROR,
            "source array too small",
        ));
    }
    let out_of_range = || Error::new(code::ARRAY_SUBSCRIPT_ERROR, "array subscript out of range");
    if a.dims.is_empty() {
        let mut dims = Vec::with_capacity(ranges.len());
        for (l, h) in &ranges {
            let lb = i32::try_from(*l).map_err(|_| out_of_range())?;
            dims.push(((h - l + 1) as usize, lb));
        }
        a.dims = dims;
        a.items = src.into_iter().take(count as usize).collect();
        return Ok(Value::Array(Arc::new(a)));
    }
    if ranges.len() != a.dims.len() && !(slice && ranges.len() < a.dims.len()) {
        return Err(Error::new(
            code::ARRAY_SUBSCRIPT_ERROR,
            "wrong number of array subscripts",
        ));
    }
    for d in ranges.len()..a.dims.len() {
        let (len, lb) = a.dims[d];
        ranges.push((lb as i64, lb as i64 + len as i64 - 1));
    }
    if a.dims.len() == 1 {
        // Grow to cover the range, padding with NULLs.
        let (len, lb) = a.dims[0];
        let (lo, hi) = ranges[0];
        let (cur_lo, cur_hi) = (lb as i64, lb as i64 + len as i64 - 1);
        let new_lo = lo.min(cur_lo);
        let new_hi = hi.max(cur_hi);
        if new_hi - new_lo + 1 > MAX_ARRAY_ITEMS {
            return Err(Error::new(
                code::PROGRAM_LIMIT_EXCEEDED,
                format!("array size exceeds the maximum allowed ({MAX_ARRAY_ITEMS})"),
            ));
        }
        let mut items = vec![Value::Null; (new_hi - new_lo + 1) as usize];
        for (i, v) in a.items.drain(..).enumerate() {
            items[(cur_lo - new_lo) as usize + i] = v;
        }
        for (k, v) in src.into_iter().take(count as usize).enumerate() {
            items[(lo - new_lo) as usize + k] = v;
        }
        a.dims = vec![(
            items.len(),
            i32::try_from(new_lo).map_err(|_| out_of_range())?,
        )];
        a.items = items;
        return Ok(Value::Array(Arc::new(a)));
    }
    for ((l, h), (len, lb)) in ranges.iter().zip(&a.dims) {
        if *l < *lb as i64 || *h > *lb as i64 + *len as i64 - 1 {
            return Err(out_of_range());
        }
    }
    let strides: Vec<usize> = (0..a.dims.len())
        .map(|d| a.dims[d + 1..].iter().map(|x| x.0).product())
        .collect();
    let mut src = src.into_iter();
    fn rec(
        a: &mut ArrayValue,
        ranges: &[(i64, i64)],
        strides: &[usize],
        d: usize,
        off: usize,
        src: &mut std::vec::IntoIter<Value>,
    ) {
        let lb = a.dims[d].1 as i64;
        for i in ranges[d].0..=ranges[d].1 {
            let o = off + (i - lb) as usize * strides[d];
            if d + 1 == ranges.len() {
                a.items[o] = src.next().unwrap_or(Value::Null);
            } else {
                rec(a, ranges, strides, d + 1, o, src);
            }
        }
    }
    rec(&mut a, &ranges, &strides, 0, 0, &mut src);
    Ok(Value::Array(Arc::new(a)))
}

/// The bytes a name holds (with its terminating NUL).
const NAMEDATALEN: i64 = 64;

/// `name_col[i] := c` (raw_array_subscript_handler): one 0-based subscript into the name's
/// NAMEDATALEN bytes; a NULL element (or a NULL name) leaves it as it was.
fn name_assign(cur: Value, bounds: &[(Option<i64>, Option<i64>, bool)], v: Value) -> Result<Value> {
    if bounds.len() != 1 {
        bail!(ARRAY_SUBSCRIPT_ERROR, "wrong number of array subscripts");
    }
    let (Value::Text(t), Value::Char(c)) = (&cur, &v) else {
        return Ok(cur);
    };
    let i = bounds[0].0.unwrap_or(0);
    if !(0..NAMEDATALEN).contains(&i) {
        bail!(ARRAY_SUBSCRIPT_ERROR, "array subscript out of range");
    }
    let mut b = t.as_bytes().to_vec();
    b.resize(NAMEDATALEN as usize, 0);
    b[i as usize] = *c;
    // A name ends at its first NUL.
    let end = b.iter().position(|&x| x == 0).unwrap_or(b.len());
    b.truncate(end);
    Ok(Value::text(String::from_utf8_lossy(&b).into_owned()))
}

fn array_slice(a: &ArrayValue, bounds: &[(Option<i64>, Option<i64>, bool)]) -> Value {
    if a.dims.is_empty() || bounds.len() > a.dims.len() {
        return Value::Array(Arc::new(ArrayValue::empty(a.elem.clone())));
    }
    // Per dimension: clamp [lo, hi] to the array's bounds.
    let mut ranges = Vec::new();
    for (d, (len, lb)) in a.dims.iter().enumerate() {
        let (lo, hi) = match bounds.get(d) {
            Some((l, h, slice)) => {
                if *slice {
                    (
                        l.unwrap_or(*lb as i64),
                        h.unwrap_or(*lb as i64 + *len as i64 - 1),
                    )
                } else {
                    // A non-slice subscript in a slice expression means 1..n.
                    (1, l.unwrap_or(1))
                }
            }
            None => (*lb as i64, *lb as i64 + *len as i64 - 1),
        };
        let lo = lo.max(*lb as i64);
        let hi = hi.min(*lb as i64 + *len as i64 - 1);
        if lo > hi {
            return Value::Array(Arc::new(ArrayValue::empty(a.elem.clone())));
        }
        ranges.push(((lo - *lb as i64) as usize, (hi - *lb as i64) as usize));
    }
    let mut items = Vec::new();
    let strides: Vec<usize> = (0..a.dims.len())
        .map(|d| a.dims[d + 1..].iter().map(|x| x.0).product())
        .collect();
    fn rec(
        a: &ArrayValue,
        ranges: &[(usize, usize)],
        strides: &[usize],
        d: usize,
        off: usize,
        out: &mut Vec<Value>,
    ) {
        for i in ranges[d].0..=ranges[d].1 {
            let o = off + i * strides[d];
            if d + 1 == ranges.len() {
                out.push(a.items[o].clone());
            } else {
                rec(a, ranges, strides, d + 1, o, out);
            }
        }
    }
    rec(a, &ranges, &strides, 0, 0, &mut items);
    let dims = ranges.iter().map(|(l, h)| (h - l + 1, 1)).collect();
    Value::Array(Arc::new(ArrayValue {
        elem: a.elem.clone(),
        dims,
        items,
    }))
}

/// Whether a cast runs only immutable functions: Postgres's casts through stable I/O or
/// conversion functions (text to date, timestamp to timestamptz, an enum to text) aren't.
pub fn cast_immutable(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    if matches!(from, T::Unknown) || from.same_base(to) {
        return true;
    }
    let text = |t: &DataType| {
        matches!(
            t,
            T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Char
        )
    };
    // Types whose output (`out`) or input function is stable.
    let stable_out = |t: &DataType| {
        matches!(
            t,
            T::Date
                | T::Timestamp(_)
                | T::Timestamptz(_)
                | T::Interval(_)
                | T::Money
                | T::Range(_)
                | T::Multirange(_)
                | T::Enum(..)
                | T::Record
                | T::Row(_)
                | T::Array(_)
        )
    };
    let stable_in = |t: &DataType| {
        stable_out(t) || matches!(t, T::Time(_) | T::Timetz(_) | T::Xml | T::Regclass)
    };
    match (from, to) {
        (T::Array(a), T::Array(b)) => cast_immutable(a, b),
        (T::Int4 | T::Int8 | T::Numeric(_), T::Money) | (T::Money, T::Numeric(_)) => false,
        (T::Date | T::Timestamp(_), T::Timestamptz(_)) | (T::Time(_), T::Timetz(_)) => false,
        (T::Timestamptz(_), T::Date | T::Time(_) | T::Timestamp(_) | T::Timetz(_)) => false,
        (f, t) if text(t) && !text(f) => !stable_out(f),
        (f, t) if text(f) && !text(t) => !stable_in(t),
        _ => true,
    }
}

/// Whether a constant's cast may be worked out once for all (eval_const_expressions): not one by a stable function, which is run by each
/// execution. Beside `cast_immutable`'s, those by a reg* type's name or an aclitem's, which the catalog and the search path give.
pub fn cast_folds(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    let named = |t: &DataType| {
        matches!(
            t,
            T::Regclass | T::Regtype | T::Regproc | T::Regprocedure | T::Regnamespace | T::Regrole | T::Regconfig | T::Regdictionary
                | T::Regoper | T::Regoperator | T::Regcollation | T::Aclitem
        )
    };
    let text = |t: &DataType| matches!(t, T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Char);
    if let (T::Array(a), T::Array(b)) = (from, to) {
        return cast_folds(a, b);
    }
    cast_immutable(from, to) && (matches!(from, T::Unknown) || !(named(from) && text(to) || text(from) && named(to)))
}

/// Whether `e` is a `raising` expression.
pub fn is_raising(e: &Expr) -> bool {
    matches!(e, Expr::Call(f, _, _) if f.oid == 0 && f.name == "raise_error")
}

/// A column of a multiple-column assignment's subquery (`SET (a, b) = (SELECT …)`): a field
/// of a scalar subquery returning several columns (a MULTIEXPR SubPlan, run once per row).
pub fn multi_assign_field(e: &Expr) -> Option<(&Subquery, usize)> {
    match e {
        Expr::Field(base, k, _) => match &**base {
            Expr::Subquery(sq)
                if sq.kind == SubqueryKind::Scalar
                    && sq.call.is_none()
                    && crate::sql::binder::plan_width(&sq.plan) > 1 =>
            {
                Some((sq, *k))
            }
            _ => None,
        },
        _ => None,
    }
}

/// What `get_rte_attribute_name` calls a column dropped since a stored query read it.
pub const DROPPED_COLUMN: &str = "?dropped?column?";

/// A stored view's reference to column `attnum` of a function's composite result, dropped
/// since, as printing the view sees it: `sibling` is another column of the same relation
/// (named `sibling_name`), which says how its relation's columns are qualified. Evaluated, it
/// fails as the view's execution does.
pub fn dropped_column(attnum: i16, sibling: Expr, sibling_name: &str, ty: DataType) -> Expr {
    fn raise(args: &[Value], _: &FnCtx) -> Result<Value> {
        let n = args.get(2).and_then(Value::as_str).unwrap_or_default().to_string();
        Err(Error::new(
            code::UNDEFINED_COLUMN,
            format!("attribute {n} of type record has been dropped"),
        ))
    }
    let def = FuncDef {
        oid: 0,
        name: DROPPED_COLUMN,
        args: vec![sibling.ty(), DataType::Text, DataType::Text],
        variadic: false,
        spread: false,
        ret: super::func::Ret::Fixed(ty.clone()),
        strict: false,
        closed: false,
        volatility: 'v',
        imp: raise,
        min_args: 3,
        srf: None,
        out_cols: Vec::new(),
        arg_names: Vec::new(),
        defaults: Vec::new(),
        coll: None,
        ret_coll: None,
        ret_domain: None,
    };
    let args = vec![
        sibling,
        Expr::Const(Value::text(sibling_name.to_string()), DataType::Text),
        Expr::Const(Value::text(attnum.to_string()), DataType::Text),
    ];
    Expr::Call(Arc::new(def), args, ty)
}

/// `raising`, shown by EXPLAIN as `shown` (a dropped column a stored view still reads, by
/// its name there).
pub fn raising_shown(err: Error, ty: DataType, shown: Option<String>) -> Expr {
    let e = raising(err, ty);
    match (e, shown) {
        (Expr::Call(d, mut args, t), Some(n)) => {
            args.push(Expr::Const(Value::text(n), DataType::Text));
            Expr::Call(d, args, t)
        }
        (e, _) => e,
    }
}

/// An expression of type `ty` failing with `err` when it is evaluated (an error Postgres
/// raises when it initializes or runs the expression, not when it plans it).
pub fn raising(err: Error, ty: DataType) -> Expr {
    let code = match err.code {
        c @ (code::UNDEFINED_COLUMN | code::STATEMENT_TOO_COMPLEX) => c,
        _ => code::DATATYPE_MISMATCH,
    };
    raising_as(err, code, ty)
}

/// `raising`, with SQLSTATE `code`.
pub fn raising_as(err: Error, code: &'static str, ty: DataType) -> Expr {
    raising_within(err, code, ty, false)
}

/// `raising_as`; `whole`: `err` was raised where it is raised again, and lists all that runs there in its CONTEXT.
pub fn raising_within(err: Error, code: &'static str, ty: DataType, whole: bool) -> Expr {
    fn raise(args: &[Value], _: &FnCtx) -> Result<Value> {
        let text = |i: usize| args.get(i).and_then(Value::as_str).map(str::to_string);
        let code = match text(0).as_deref() {
            Some(code::STATEMENT_TOO_COMPLEX) => return Err(crate::stack::depth_error()),
            Some(c) => crate::plpgsql::intern_sqlstate(c),
            None => code::DATATYPE_MISMATCH,
        };
        let mut e = Error::new(code, text(1).unwrap_or_default());
        if let Some(d) = text(2) {
            e = e.detail(d);
        }
        // (3 is what EXPLAIN shows, `raising_shown`.)
        if let Some(h) = text(4) {
            e = e.hint(h);
        }
        e.context = text(5).map(String::into_boxed_str);
        if let (Some(q), Some(at)) = (text(6), text(7).and_then(|p| p.parse().ok())) {
            e.objects_mut().internal = Some((at, q));
        }
        e.stacked = args.len() > 8;
        Err(e)
    }
    let def = FuncDef {
        oid: 0,
        name: "raise_error",
        args: vec![DataType::Text, DataType::Text, DataType::Text],
        variadic: false,
        spread: false,
        ret: super::func::Ret::Fixed(ty.clone()),
        strict: false,
        closed: false,
        volatility: 'v',
        imp: raise,
        min_args: 3,
        srf: None,
        out_cols: Vec::new(),
        arg_names: Vec::new(),
        defaults: Vec::new(),
        coll: None,
        ret_coll: None,
        ret_domain: None,
    };
    let text = |s: Option<String>| match s {
        Some(s) => Expr::Const(Value::text(s), DataType::Text),
        None => Expr::Const(Value::Null, DataType::Text),
    };
    let err = err.into_data();
    let internal = err.objects.and_then(|o| o.internal);
    let mut args = vec![
        text(Some(code.to_string())),
        text(Some(err.message)),
        text(err.detail),
    ];
    if whole || err.hint.is_some() || err.context.is_some() || internal.is_some() {
        args.extend([None, err.hint.map(String::from), err.context.map(String::from)].map(text));
        let (at, query) = internal.unzip();
        args.extend([query, at.map(|p| p.to_string())].map(text));
    }
    if whole {
        args.push(text(None));
    }
    Expr::Call(Arc::new(def), args, ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(oid: u32, name: &str) -> Arc<FuncDef> {
        let mut d = (*super::super::func::display_op(name, vec![DataType::Int4], DataType::Int4)).clone();
        d.oid = oid;
        Arc::new(d)
    }

    fn domain(oid: u32, array: bool) -> Arc<DomainCoerce> {
        Arc::new(DomainCoerce {
            oid,
            name: "d".into(),
            shown: "d".into(),
            schema: "s".into(),
            array,
            not_null: false,
            checks: Vec::new(),
            tag: false,
            base: None,
            fields: Vec::new(),
            coll: None,
        })
    }

    /// Expressions that print alike but name different things, or do them another way, aren't
    /// the same, and don't make the same key.
    #[test]
    fn expressions_are_told_apart_by_what_they_name() {
        let i = || Expr::Col(0, DataType::Int4);
        let b = |e: Expr| Box::new(e);
        let call = |d: Arc<FuncDef>, t: DataType| Expr::Call(d, vec![i()], t);
        let spread = |oid: u32| {
            let mut d = (*def(oid, "f")).clone();
            d.spread = true;
            Arc::new(d)
        };
        let cast = |t: DataType, k: bool| Expr::Cast(b(i()), DataType::Text, t, k);
        let all = [
            call(def(16400, "f"), DataType::Int4),
            call(def(16401, "f"), DataType::Int4),
            call(def(16400, "f"), DataType::Text),
            call(spread(16400), DataType::Int4),
            call(def(0, "JSON_VALUE"), DataType::Varchar(5)),
            call(def(0, "JSON_VALUE"), DataType::Varchar(6)),
            cast(DataType::Varchar(-1), true),
            cast(DataType::Varchar(7), true),
            cast(DataType::Varchar(7), false),
            cast(DataType::Varchar(8), true),
            Expr::CoerceToDomain(b(i()), domain(16500, false)),
            Expr::CoerceToDomain(b(i()), domain(16501, false)),
            Expr::CoerceToDomain(b(i()), domain(16500, true)),
            Expr::Array(vec![], DataType::Array(Box::new(DataType::Int4))),
            Expr::Array(vec![], DataType::Array(Box::new(DataType::Text))),
            Expr::InList(b(i()), vec![(i(), def(16402, "="))], false),
            Expr::InList(b(i()), vec![(i(), def(16403, "="))], false),
            Expr::IsDistinct(b(i()), b(i()), false, def(16402, "=")),
            Expr::IsDistinct(b(i()), b(i()), false, def(16403, "=")),
            Expr::ArrayOp { left: b(i()), right: b(i()), op: def(16402, "="), all: false },
            Expr::ArrayOp { left: b(i()), right: b(i()), op: def(16403, "="), all: false },
        ];
        for (x, a) in all.iter().enumerate() {
            for (y, b) in all.iter().enumerate() {
                assert_eq!(a.same_as(b), x == y, "{a:?} and {b:?}");
                assert_eq!(format!("{a:?}") == format!("{b:?}"), x == y);
            }
        }
        // What casts nothing is the relabeling it is in PostgreSQL; the flag matters only
        // where it says what is cut.
        assert!(cast(DataType::Text, true).same_as(&cast(DataType::Text, false)));
        assert!(cast(DataType::Text, true).same_as(&Expr::Relabel(b(i()), DataType::Text)));
    }
}
